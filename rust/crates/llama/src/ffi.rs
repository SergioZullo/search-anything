//! All the calls into llama.cpp. Each handle has one owner and is freed once, by its `Drop`.
//!
//! The handles hold a `NonNull` of a C type, which makes them neither `Send` nor `Sync`: a llama.cpp context may only
//! be used by one thread, and the compiler holds the rest of the code to it. Nothing here promises the compiler that a handle may cross threads.
//!
//! The handles do not borrow each other, so the order they are dropped in matters: a batch before its context, a context
//! before its model. `TextEncoder` is the only place that holds them together and orders its fields that way.
use crate::error::Error;
use llama_sys as sys;
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::Once;

/// llama.cpp's process-wide set-up, once: the log callback first, so that nothing is missed, then the backend.
pub(crate) fn init_backend() {
    static BACKEND: Once = Once::new();
    BACKEND.call_once(|| {
        // SAFETY: runs once, before any other llama.cpp call from this crate (every handle is made after calling this).
        // `log_callback` has the signature `llama_log_set` wants and ignores its user data, and it lives for the whole
        // program, as the callback must (llama.cpp keeps the pointer).
        unsafe {
            sys::llama_log_set(Some(log_callback), std::ptr::null_mut());
            sys::llama_backend_init();
        }
    });
}

/// Whether llama.cpp has a graphics device (a GPU, or an integrated one) to run a model on: the Metal device on a Mac.
/// With none, `Device::Metal` runs on the processor, which is not what a caller that asks for graphics wants.
pub(crate) fn gpu_available() -> bool {
    init_backend();
    // SAFETY: needs only the backend initialised above; returns NULL when no device of the type exists, and a pointer to a
    // device owned by ggml's registry, which this function does not keep or use.
    let found = |kind| !unsafe { sys::ggml_backend_dev_by_type(kind) }.is_null();
    found(sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU)
        || found(sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU)
}

/// llama.cpp's log callback. It may be called from any thread llama.cpp or ggml uses, and no panic may leave it.
unsafe extern "C" fn log_callback(
    level: sys::ggml_log_level,
    text: *const c_char,
    _user_data: *mut c_void,
) {
    if text.is_null() {
        return;
    }
    // SAFETY: llama.cpp passes a NUL-terminated string that stays valid for the length of this call; it is copied
    // before the call returns.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    let outcome = std::panic::catch_unwind(|| crate::log::dispatch(level, &text));
    if outcome.is_err() {
        use std::io::Write;
        // Nowhere left to report a failed write to stderr.
        let _ = writeln!(
            std::io::stderr(),
            "llama: the log hook panicked; a line was dropped"
        );
    }
}

/// A loaded model.
pub(crate) struct Model {
    ptr: NonNull<sys::llama_model>,
    vocab: NonNull<sys::llama_vocab>,
    /// Bytes of the longest token in the vocabulary, as the vocabulary spells it.
    max_piece_bytes: usize,
}

impl Model {
    /// Loads the file. `processor_only` leaves every device but the processor out, so no GPU memory is set up.
    pub(crate) fn load(path: &Path, processor_only: bool) -> Result<Model, Error> {
        init_backend();
        let c_path = path_to_c(path)?;
        // SAFETY: returns a plain struct by value; no pointers in it belong to us.
        let mut params = unsafe { sys::llama_model_default_params() };
        // NULL-terminated device list. llama.cpp reads it during the load call only, so it must outlive that call.
        let mut devices: [sys::ggml_backend_dev_t; 2] = [std::ptr::null_mut(); 2];
        if processor_only {
            params.n_gpu_layers = 0;
            // SAFETY: needs only the backend initialised above; returns NULL when the device type is absent.
            let cpu = unsafe {
                sys::ggml_backend_dev_by_type(
                    sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_CPU,
                )
            };
            if cpu.is_null() {
                return Err(Error::NoProcessorDevice);
            }
            devices[0] = cpu;
            params.devices = devices.as_mut_ptr();
        } else {
            // More layers than the model has means all of them.
            params.n_gpu_layers = 999;
        }
        // SAFETY: `c_path` is a NUL-terminated path that outlives the call; `params` came from the default-params
        // function, and its `devices` is either NULL or points into `devices`, which is alive until after this call.
        let raw = unsafe { sys::llama_model_load_from_file(c_path.as_ptr(), params) };
        let ptr = NonNull::new(raw).ok_or_else(|| Error::ModelUnreadable {
            path: path.to_path_buf(),
            reason: "llama.cpp could not load it as a model (its log says why)".into(),
        })?;
        // SAFETY: `ptr` is the live model just made; the vocabulary it returns lives as long as the model does.
        let vocab = unsafe { sys::llama_model_get_vocab(ptr.as_ptr()) };
        let vocab = NonNull::new(vocab.cast_mut());
        // A vocabulary of type NONE (`tokenizer.ggml.model` is `none` or `no_vocab`) makes llama.cpp abort the process
        // in `GGML_ASSERT` at the first call that reads a token's text or attributes, so it is looked for before any.
        // SAFETY: `vocab` is the vocabulary of the live model `ptr`, which is alive while this is read.
        let no_vocabulary = vocab.is_none_or(|v| unsafe {
            sys::llama_vocab_type(v.as_ptr()) == sys::llama_vocab_type_LLAMA_VOCAB_TYPE_NONE
        });
        match vocab {
            Some(vocab) if !no_vocabulary => {
                let max_piece_bytes = longest_piece(vocab);
                Ok(Model {
                    ptr,
                    vocab,
                    max_piece_bytes,
                })
            }
            _ => {
                // SAFETY: `ptr` was just made and nothing else holds it; it is freed here and not used again.
                unsafe { sys::llama_model_free(ptr.as_ptr()) };
                Err(Error::NoVocabulary {
                    path: path.to_path_buf(),
                })
            }
        }
    }

    /// Values in one output vector.
    pub(crate) fn n_embd_out(&self) -> usize {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        let n = unsafe { sys::llama_model_n_embd_out(self.ptr.as_ptr()) };
        usize::try_from(n).unwrap_or(0)
    }

    /// Tokens of context the model was trained for.
    pub(crate) fn n_ctx_train(&self) -> usize {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        let n = unsafe { sys::llama_model_n_ctx_train(self.ptr.as_ptr()) };
        usize::try_from(n).unwrap_or(0)
    }

    /// Bytes in the longest token of the vocabulary (measured when the model was loaded).
    pub(crate) fn max_piece_bytes(&self) -> usize {
        self.max_piece_bytes
    }

    /// The end-of-sequence token.
    pub(crate) fn eos(&self) -> i32 {
        // SAFETY: `self.vocab` is the live vocabulary of the model owned by `self`.
        unsafe { sys::llama_vocab_eos(self.vocab.as_ptr()) }
    }

    /// `<bos> text <eos>` as ids, not cut. The text is passed with its length, so a NUL inside it is just a character.
    pub(crate) fn tokenize(&self, text: &str) -> Result<Vec<i32>, Error> {
        // Every token is at least one byte, so this is room for the text and both special tokens. The call says how
        // much it needs if that was too little.
        let too_long = || Error::TextTooLong { len: text.len() };
        let len = i32::try_from(text.len()).map_err(|_| too_long())?;
        let room = i32::try_from(text.len() + 8).map_err(|_| too_long())?;
        let mut buf = vec![0i32; usize::try_from(room).map_err(|_| too_long())?];
        let mut n = self.tokenize_into(text, len, &mut buf);
        if n < 0 {
            let needed = n
                .checked_neg()
                .ok_or(Error::TokenisationFailed { code: n })?;
            buf = vec![
                0i32;
                usize::try_from(needed).map_err(|_| Error::TokenisationFailed { code: n })?
            ];
            n = self.tokenize_into(text, len, &mut buf);
        }
        match usize::try_from(n) {
            Ok(count) if count > 0 && count <= buf.len() => {
                buf.truncate(count);
                Ok(buf)
            }
            _ => Err(Error::TokenisationFailed { code: n }),
        }
    }

    fn tokenize_into(&self, text: &str, len: i32, buf: &mut [i32]) -> i32 {
        self.tokenize_with(text, len, buf, true, true)
    }

    fn tokenize_with(
        &self,
        text: &str,
        len: i32,
        buf: &mut [i32],
        add_special: bool,
        parse_special: bool,
    ) -> i32 {
        // `buf.len()` came from an i32 in the caller, so it fits.
        let capacity = i32::try_from(buf.len()).unwrap_or(i32::MAX);
        // SAFETY: the text pointer and `len` describe the bytes of the live `&str` (llama.cpp reads exactly `len` bytes,
        // never to a NUL); `buf` has `capacity` writable i32 slots, which is the maximum passed; the vocabulary is live
        // because `self` owns its model.
        unsafe {
            sys::llama_tokenize(
                self.vocab.as_ptr(),
                text.as_ptr().cast::<c_char>(),
                len,
                buf.as_mut_ptr(),
                capacity,
                add_special,
                parse_special,
            )
        }
    }

    /// Tokens of `text` alone: no `<bos>` or `<eos>`, and with `parse_special` false a special token's spelling in the
    /// text is ordinary text. An empty text has no tokens (and llama.cpp is not asked).
    pub(crate) fn tokenize_text(&self, text: &str, parse_special: bool) -> Result<Vec<i32>, Error> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let too_long = || Error::TextTooLong { len: text.len() };
        let len = i32::try_from(text.len()).map_err(|_| too_long())?;
        // Room for the worst case of one token a byte; the call says how much it needs if that was too little.
        let room = i32::try_from(text.len() + 8).map_err(|_| too_long())?;
        let mut buf = vec![0i32; usize::try_from(room).map_err(|_| too_long())?];
        let mut n = self.tokenize_with(text, len, &mut buf, false, parse_special);
        if n < 0 {
            let needed = n
                .checked_neg()
                .ok_or(Error::TokenisationFailed { code: n })?;
            buf = vec![
                0i32;
                usize::try_from(needed).map_err(|_| Error::TokenisationFailed { code: n })?
            ];
            n = self.tokenize_with(text, len, &mut buf, false, parse_special);
        }
        match usize::try_from(n) {
            Ok(count) if count <= buf.len() => {
                buf.truncate(count);
                Ok(buf)
            }
            _ => Err(Error::TokenisationFailed { code: n }),
        }
    }

    /// The text a token is spelled with in the vocabulary, when it is a number the vocabulary has and the text is UTF-8.
    fn token_spelling(&self, token: i32) -> Option<String> {
        if !self.has_token(token) {
            return None;
        }
        // SAFETY: `token` is below the vocabulary's size (checked above) and the vocabulary is live; the result is NULL
        // or a NUL-terminated string owned by the vocabulary, copied before the next call.
        let raw = unsafe { sys::llama_vocab_get_text(self.vocab.as_ptr(), token) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is non-NULL and NUL-terminated, see above.
        String::from_utf8(unsafe { CStr::from_ptr(raw) }.to_bytes().to_vec()).ok()
    }

    /// Tokens of a person's text, every one of which stands for plain text (see [`Model::is_plain`]).
    ///
    /// With `parse_special` false llama.cpp still matches the spelling of user-defined tokens (`<think>`, `<tool_call>`
    /// in Qwen's vocabularies): it skips only control and unknown ones. So where the first pass finds such a token, the
    /// text is cut inside every spelling of it (after its first character), the pieces are tokenised apart and put
    /// together. The word is then made of ordinary tokens, as it is for any other text. A spelling that cannot be
    /// broken up that way (one character long, or not found in the text) is an error, never a special token passed on.
    pub(crate) fn tokenize_plain(&self, text: &str) -> Result<Vec<i32>, Error> {
        let tokens = self.tokenize_text(text, false)?;
        let mut special: Vec<i32> = tokens
            .iter()
            .copied()
            .filter(|&t| !self.is_plain(t))
            .collect();
        if special.is_empty() {
            return Ok(tokens);
        }
        special.sort_unstable();
        special.dedup();
        let mut cuts: Vec<usize> = Vec::new();
        for &token in &special {
            let spelling = self
                .token_spelling(token)
                .filter(|s| !s.is_empty())
                .ok_or(Error::SpecialTokenInText { token })?;
            let first = spelling.chars().next().map_or(0, char::len_utf8);
            cuts.extend(
                text.match_indices(spelling.as_str())
                    .map(|(at, _)| at + first),
            );
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out = Vec::with_capacity(tokens.len() + cuts.len());
        let mut from = 0;
        for cut in cuts.into_iter().chain(std::iter::once(text.len())) {
            if cut > from {
                out.extend(self.tokenize_text(&text[from..cut], false)?);
                from = cut;
            }
        }
        match out.iter().find(|&&t| !self.is_plain(t)) {
            None => Ok(out),
            Some(&token) => Err(Error::SpecialTokenInText { token }),
        }
    }

    /// Tokens in the vocabulary.
    pub(crate) fn n_vocab(&self) -> usize {
        // SAFETY: `self.vocab` is the live vocabulary of the model owned by `self`.
        let n = unsafe { sys::llama_vocab_n_tokens(self.vocab.as_ptr()) };
        usize::try_from(n).unwrap_or(0)
    }

    /// Parameters, as llama.cpp counts them.
    pub(crate) fn n_params(&self) -> u64 {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        unsafe { sys::llama_model_n_params(self.ptr.as_ptr()) }
    }

    /// Bytes of the weights, as llama.cpp counts them.
    pub(crate) fn size_bytes(&self) -> u64 {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        unsafe { sys::llama_model_size(self.ptr.as_ptr()) }
    }

    /// Whether the model has an encoder (a model that answers needs only a decoder).
    pub(crate) fn has_encoder(&self) -> bool {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        unsafe { sys::llama_model_has_encoder(self.ptr.as_ptr()) }
    }

    /// Whether the model has a decoder.
    pub(crate) fn has_decoder(&self) -> bool {
        // SAFETY: `self.ptr` is a live model owned by `self`.
        unsafe { sys::llama_model_has_decoder(self.ptr.as_ptr()) }
    }

    /// The chat template written in the model file (Jinja source), when there is one.
    pub(crate) fn chat_template(&self) -> Option<String> {
        // SAFETY: `self.ptr` is a live model; a NULL name asks for the default template. The result is NULL or a
        // NUL-terminated string owned by the model, which is copied before the model can change.
        let raw = unsafe { sys::llama_model_chat_template(self.ptr.as_ptr(), std::ptr::null()) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: `raw` is non-NULL and NUL-terminated, see above.
        Some(
            unsafe { CStr::from_ptr(raw) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    /// llama.cpp's own rendering of a chat with `tmpl` (a template's source), ending with the start of the
    /// assistant's turn. `None` when llama.cpp does not know the template.
    pub(crate) fn apply_chat_template(tmpl: &str, messages: &[(&str, &str)]) -> Option<String> {
        let tmpl = std::ffi::CString::new(tmpl).ok()?;
        let owned: Vec<(std::ffi::CString, std::ffi::CString)> = messages
            .iter()
            .map(|(role, content)| {
                Some((
                    std::ffi::CString::new(*role).ok()?,
                    std::ffi::CString::new(*content).ok()?,
                ))
            })
            .collect::<Option<_>>()?;
        let chat: Vec<sys::llama_chat_message> = owned
            .iter()
            .map(|(role, content)| sys::llama_chat_message {
                role: role.as_ptr(),
                content: content.as_ptr(),
            })
            .collect();
        let mut buf = vec![0u8; 4096];
        for _ in 0..2 {
            let capacity = i32::try_from(buf.len()).ok()?;
            // SAFETY: `tmpl` is a NUL-terminated string; `chat` holds `chat.len()` messages whose strings are
            // NUL-terminated and outlive the call (`owned`); `buf` has `capacity` writable bytes, which is the length
            // passed. The call never reads past a NUL and writes at most `capacity` bytes.
            let needed = unsafe {
                sys::llama_chat_apply_template(
                    tmpl.as_ptr(),
                    chat.as_ptr(),
                    chat.len(),
                    true,
                    buf.as_mut_ptr().cast::<c_char>(),
                    capacity,
                )
            };
            let needed = usize::try_from(needed).ok()?;
            if needed <= buf.len() {
                buf.truncate(needed);
                return String::from_utf8(buf).ok();
            }
            buf = vec![0u8; needed];
        }
        None
    }

    /// Whether `token` is a number the vocabulary has.
    pub(crate) fn has_token(&self, token: i32) -> bool {
        usize::try_from(token).is_ok_and(|t| t < self.n_vocab())
    }

    /// The kinds a token has (`llama_token_attr` bits), `None` for a number the vocabulary does not have: llama.cpp
    /// throws an exception for one, and nothing may throw through the C interface.
    pub(crate) fn attr(&self, token: i32) -> Option<u32> {
        if !self.has_token(token) {
            return None;
        }
        // SAFETY: `token` is below the vocabulary's size (checked above) and the vocabulary is live.
        Some(unsafe { sys::llama_vocab_get_attr(self.vocab.as_ptr(), token) })
    }

    /// Whether the model ends its turn or its text with `token`. False for a number the vocabulary does not have.
    pub(crate) fn is_end_of_generation(&self, token: i32) -> bool {
        // SAFETY: the vocabulary is live; llama.cpp answers false for a number it does not know (a set lookup).
        self.has_token(token) && unsafe { sys::llama_vocab_is_eog(self.vocab.as_ptr(), token) }
    }

    /// Whether `token` is a control token (`<|im_end|>` and the like).
    pub(crate) fn is_control(&self, token: i32) -> bool {
        self.attr(token)
            .is_some_and(|a| a & sys::llama_token_attr_LLAMA_TOKEN_ATTR_CONTROL != 0)
    }

    /// Whether `token` stands for plain text: an ordinary piece or a byte, and not a control, unknown, unused or
    /// user-defined token (`<think>` and `<tool_call>` are user-defined in Qwen's vocabularies).
    pub(crate) fn is_plain(&self, token: i32) -> bool {
        const TEXT: u32 = sys::llama_token_attr_LLAMA_TOKEN_ATTR_NORMAL
            | sys::llama_token_attr_LLAMA_TOKEN_ATTR_BYTE;
        const NOT_TEXT: u32 = sys::llama_token_attr_LLAMA_TOKEN_ATTR_CONTROL
            | sys::llama_token_attr_LLAMA_TOKEN_ATTR_UNKNOWN
            | sys::llama_token_attr_LLAMA_TOKEN_ATTR_UNUSED
            | sys::llama_token_attr_LLAMA_TOKEN_ATTR_USER_DEFINED;
        self.attr(token)
            .is_some_and(|a| a & TEXT != 0 && a & NOT_TEXT == 0)
    }

    /// Appends the bytes `token` stands for to `out`. A control token adds nothing. The bytes may end in the middle of a
    /// character: that is for the caller to put together.
    pub(crate) fn append_piece(&self, token: i32, out: &mut Vec<u8>) -> Result<(), Error> {
        if !self.has_token(token) {
            return Err(Error::InvalidToken { token });
        }
        let mut stack = [0u8; 64];
        let n = self.piece_into(token, &mut stack);
        if let Ok(count) = usize::try_from(n)
            && count <= stack.len()
        {
            out.extend_from_slice(&stack[..count]);
            return Ok(());
        }
        // Too small: llama.cpp says how much it needs, as a negative number. A token is not longer than the
        // vocabulary's longest, so anything larger than a megabyte is not an answer to believe.
        let needed = n
            .checked_neg()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&needed| needed > 0 && needed <= (1 << 20))
            .ok_or(Error::PieceFailed { token, code: n })?;
        let mut heap = vec![0u8; needed];
        let n = self.piece_into(token, &mut heap);
        match usize::try_from(n) {
            Ok(count) if count <= heap.len() => {
                out.extend_from_slice(&heap[..count]);
                Ok(())
            }
            _ => Err(Error::PieceFailed { token, code: n }),
        }
    }

    /// One call of `llama_token_to_piece` into `buf`. `token` must be in the vocabulary (the caller checks).
    fn piece_into(&self, token: i32, buf: &mut [u8]) -> i32 {
        // At most a megabyte, see the caller.
        let length = i32::try_from(buf.len()).unwrap_or(i32::MAX);
        // SAFETY: `token` is below the vocabulary's size (the caller checked); `buf` has `length` writable bytes; the
        // vocabulary is live. The call writes at most `length` bytes and no NUL.
        unsafe {
            sys::llama_token_to_piece(
                self.vocab.as_ptr(),
                token,
                buf.as_mut_ptr().cast::<c_char>(),
                length,
                0,
                false,
            )
        }
    }
}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is the only handle to this model and is freed once, here. Contexts made from it are dropped
        // first, because `TextEncoder` declares its context before its model.
        unsafe { sys::llama_model_free(self.ptr.as_ptr()) }
    }
}

/// The longest token text in the vocabulary, in bytes. The vocabulary spells a space as "▁" (3 bytes) and a raw byte as
/// `<0x0A>` (6 bytes), which is longer than the input they stand for, so this never under-counts input bytes per token.
fn longest_piece(vocab: NonNull<sys::llama_vocab>) -> usize {
    // SAFETY: `vocab` is the live vocabulary of a model that is alive for the whole function.
    let count = unsafe { sys::llama_vocab_n_tokens(vocab.as_ptr()) };
    (0..count)
        .map(|token| {
            // SAFETY: `token` is below the vocabulary's size; the call returns a NUL-terminated string owned by the
            // vocabulary (or NULL), valid while the model lives, and it is measured before the next call.
            let text = unsafe { sys::llama_vocab_get_text(vocab.as_ptr(), token) };
            if text.is_null() {
                0
            } else {
                // SAFETY: `text` is non-NULL and NUL-terminated, see above.
                unsafe { CStr::from_ptr(text) }.to_bytes().len()
            }
        })
        .max()
        .unwrap_or(0)
        // A vocabulary of nothing would make the budget zero and every text empty.
        .max(1)
}

#[cfg(unix)]
fn path_to_c(path: &Path) -> Result<std::ffi::CString, Error> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::InvalidPath {
        path: path.to_path_buf(),
    })
}

#[cfg(not(unix))]
fn path_to_c(path: &Path) -> Result<std::ffi::CString, Error> {
    let text = path.to_str().ok_or_else(|| Error::InvalidPath {
        path: path.to_path_buf(),
    })?;
    std::ffi::CString::new(text).map_err(|_| Error::InvalidPath {
        path: path.to_path_buf(),
    })
}

/// What a context is made with.
pub(crate) struct ContextConfig {
    /// Tokens the context holds; also the largest batch and micro-batch.
    pub(crate) n_ctx: u32,
    /// Texts in one batch.
    pub(crate) n_seq_max: u32,
    /// Threads for the processor, or llama.cpp's own number when `None`.
    pub(crate) threads: Option<i32>,
    /// Whether work may go to the GPU (false: everything stays on the processor).
    pub(crate) offload: bool,
}

/// An inference context for mean-pooled embeddings.
pub(crate) struct Context {
    ptr: NonNull<sys::llama_context>,
    dim: usize,
}

impl Context {
    pub(crate) fn new(model: &Model, config: &ContextConfig) -> Result<Context, Error> {
        // SAFETY: returns a plain struct by value.
        let mut params = unsafe { sys::llama_context_default_params() };
        params.n_ctx = config.n_ctx;
        params.n_batch = config.n_ctx;
        params.n_ubatch = config.n_ctx;
        params.n_seq_max = config.n_seq_max;
        // Each text may use the whole context, as in llama-embedding.
        params.kv_unified = true;
        params.embeddings = true;
        params.pooling_type = sys::llama_pooling_type::LLAMA_POOLING_TYPE_MEAN;
        params.op_offload = config.offload;
        params.offload_kqv = config.offload;
        if let Some(threads) = config.threads {
            params.n_threads = threads;
            params.n_threads_batch = threads;
        }
        // SAFETY: `model.ptr` is a live model; `params` came from the default-params function and has only plain values.
        let raw = unsafe { sys::llama_init_from_model(model.ptr.as_ptr(), params) };
        let ptr = NonNull::new(raw).ok_or(Error::ContextCreationFailed)?;
        Ok(Context {
            ptr,
            dim: model.n_embd_out(),
        })
    }

    pub(crate) fn set_threads(&mut self, threads: i32) {
        // SAFETY: `self.ptr` is a live context, exclusively borrowed.
        unsafe { sys::llama_set_n_threads(self.ptr.as_ptr(), threads, threads) }
    }

    pub(crate) fn new_batch(&self) -> Result<Batch, Error> {
        // SAFETY: `self.ptr` is a live context.
        let raw = unsafe { sys::llama_batch_ext_init(self.ptr.as_ptr()) };
        NonNull::new(raw)
            .map(|ptr| Batch { ptr })
            .ok_or(Error::BatchCreationFailed)
    }

    /// Runs the model over the batch (`llama_process`, encode). One call, the GPU's unit of work.
    pub(crate) fn process(&mut self, batch: &mut Batch) -> Result<(), Error> {
        // SAFETY: the context is live and exclusively borrowed; the batch is live and was made from a context of this
        // crate's `TextEncoder` (the only caller pairs them).
        let status = unsafe {
            sys::llama_process(
                self.ptr.as_ptr(),
                sys::llama_process_type::LLAMA_PROCESS_TYPE_ENCODE,
                batch.ptr.as_ptr(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(Error::EncodeFailed { code: status })
        }
    }

    /// The pooled row of sequence `seq` from the last `process`. It borrows the context, so no other call can
    /// invalidate it while it is held.
    pub(crate) fn pooled(&self, seq: i32) -> Option<&[f32]> {
        // SAFETY: the context is live; an unknown sequence gives NULL.
        let row = unsafe { sys::llama_get_embeddings_seq(self.ptr.as_ptr(), seq) };
        if row.is_null() {
            return None;
        }
        // SAFETY: with mean pooling llama.cpp owns `dim` (n_embd_out) floats at `row`, valid until the next `process` or
        // until the context is freed. The slice borrows `&self`, and `process` needs `&mut self`, so neither can happen
        // while it exists.
        Some(unsafe { std::slice::from_raw_parts(row, self.dim) })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is the only handle to this context and is freed once, here. Its batch is dropped first and
        // its model after, by the field order of `TextEncoder`.
        unsafe { sys::llama_free(self.ptr.as_ptr()) }
    }
}

/// An extended batch: tokens with a sequence, a position and a request for output each.
pub(crate) struct Batch {
    ptr: NonNull<sys::llama_batch_ext>,
}

impl Batch {
    pub(crate) fn clear(&mut self) {
        // SAFETY: `self.ptr` is a live batch, exclusively borrowed.
        unsafe { sys::llama_batch_ext_clear(self.ptr.as_ptr()) }
    }

    /// Adds `token` as position `pos` of sequence `seq`, wanting its output (the pooling needs it).
    pub(crate) fn add(&mut self, seq: i32, token: i32, pos: i32) -> Result<(), Error> {
        // SAFETY: `self.ptr` is a live batch, exclusively borrowed; a full batch or a sequence out of range returns a
        // negative index, which is checked below.
        let index = unsafe { sys::llama_batch_ext_add_token(self.ptr.as_ptr(), seq, token) };
        if index < 0 {
            return Err(Error::BatchRejected { code: index });
        }
        // Four positions, as the Swift engine passes: the header says M-RoPE models read several, text models one.
        let positions: [sys::llama_pos; 4] = [pos, 0, 0, 0];
        // SAFETY: `index` was just returned by `add_token` on this batch; `positions` is 4 readable i32 that llama.cpp
        // copies during the call.
        let placed =
            unsafe { sys::llama_batch_ext_set_pos(self.ptr.as_ptr(), index, positions.as_ptr()) };
        // SAFETY: the same batch and index.
        let output =
            unsafe { sys::llama_batch_ext_set_output_embd(self.ptr.as_ptr(), index, true) };
        if placed && output {
            Ok(())
        } else {
            Err(Error::TokenPlacementFailed { index })
        }
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is the only handle to this batch and is freed once, here, while its context is still alive
        // (`TextEncoder` declares the batch first).
        unsafe { sys::llama_batch_ext_free(self.ptr.as_ptr()) }
    }
}

/// What a generation context is made with.
pub(crate) struct GenConfig {
    /// Tokens the context holds.
    pub(crate) n_ctx: u32,
    /// Most tokens in one call to decode; also the physical batch, which sizes llama.cpp's compute buffers.
    pub(crate) n_batch: u32,
    /// Threads for the processor, or llama.cpp's own number when `None`.
    pub(crate) threads: Option<i32>,
    /// Whether work may go to the GPU (false: everything stays on the processor).
    pub(crate) offload: bool,
}

/// What `llama_decode` said, apart from a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decoded {
    /// The tokens are in the context's memory.
    Done,
    /// The memory has no room for them (llama.cpp's return value 1). Nothing was changed.
    NoRoom,
}

/// An inference context for one sequence of generated text.
pub(crate) struct GenContext {
    ptr: NonNull<sys::llama_context>,
    /// The context's memory (key-value cache and recurrent state): owned by the context, freed with it.
    memory: sys::llama_memory_t,
    n_ctx: usize,
    n_batch: usize,
    n_vocab: usize,
}

impl GenContext {
    pub(crate) fn new(model: &Model, config: &GenConfig) -> Result<GenContext, Error> {
        // SAFETY: returns a plain struct by value.
        let mut params = unsafe { sys::llama_context_default_params() };
        params.n_ctx = config.n_ctx;
        params.n_batch = config.n_batch;
        params.n_ubatch = config.n_batch;
        // One text at a time: the sequence is always 0.
        params.n_seq_max = 1;
        params.embeddings = false;
        params.op_offload = config.offload;
        params.offload_kqv = config.offload;
        if let Some(threads) = config.threads {
            params.n_threads = threads;
            params.n_threads_batch = threads;
        }
        // SAFETY: `model.ptr` is a live model; `params` came from the default-params function and has only plain values.
        let raw = unsafe { sys::llama_init_from_model(model.ptr.as_ptr(), params) };
        let ptr = NonNull::new(raw).ok_or(Error::ContextCreationFailed)?;
        let context = GenContext {
            ptr,
            // SAFETY: `ptr` is the live context just made.
            memory: unsafe { sys::llama_get_memory(ptr.as_ptr()) },
            n_ctx: config.n_ctx as usize,
            n_batch: config.n_batch as usize,
            n_vocab: model.n_vocab(),
        };
        // From here `context` frees the handle if one of these fails.
        if context.memory.is_null() {
            return Err(Error::NotAChatModel(
                "the context has no memory to keep text in",
            ));
        }
        // llama.cpp rounds a context up to a multiple of 256 and a batch down to the context: what it made must be
        // what this crate counts with, or the checks against it are worth nothing.
        // SAFETY: `ptr` is live.
        let (n_ctx, n_batch) = unsafe {
            (
                sys::llama_n_ctx(ptr.as_ptr()),
                sys::llama_n_batch(ptr.as_ptr()),
            )
        };
        if n_ctx != config.n_ctx || n_batch != config.n_batch {
            return Err(Error::ContextCreationFailed);
        }
        Ok(context)
    }

    pub(crate) fn set_threads(&mut self, threads: i32) {
        // SAFETY: `self.ptr` is a live context, exclusively borrowed.
        unsafe { sys::llama_set_n_threads(self.ptr.as_ptr(), threads, threads) }
    }

    /// Tokens the context holds.
    pub(crate) fn n_ctx(&self) -> usize {
        self.n_ctx
    }

    /// Forgets everything in the memory, so the next text starts at position 0 with a state of zeros.
    pub(crate) fn clear(&mut self) -> Result<(), Error> {
        // SAFETY: `self.memory` belongs to the live context `self.ptr`, exclusively borrowed; `false` clears the
        // bookkeeping only (the data is overwritten as it is used).
        unsafe { sys::llama_memory_clear(self.memory, false) };
        // SAFETY: the same memory; sequence 0 is the only one this context has (n_seq_max 1).
        let last = unsafe { sys::llama_memory_seq_pos_max(self.memory, 0) };
        if last < 0 {
            Ok(())
        } else {
            Err(Error::MemoryNotCleared)
        }
    }

    /// Runs the model over `tokens`, which continue the sequence in the memory. After it the scores of the last token
    /// are there to read. The call waits for the GPU, so the time it takes is the time of the work.
    ///
    /// Everything llama.cpp asserts about the call is checked here first: it aborts the process on a batch larger than
    /// its limit, and refuses a token it does not know only with an error that leaves the memory half changed.
    pub(crate) fn decode(&mut self, tokens: &mut [i32]) -> Result<Decoded, Error> {
        if tokens.is_empty() || tokens.len() > self.n_batch {
            return Err(Error::InvalidRequest(
                "a batch of 0 tokens or more than the batch size",
            ));
        }
        let in_vocabulary = |t: i32| usize::try_from(t).is_ok_and(|t| t < self.n_vocab);
        if let Some(&token) = tokens.iter().find(|&&t| !in_vocabulary(t)) {
            return Err(Error::InvalidToken { token });
        }
        // At most `n_batch` (checked above), which was an u32.
        let count = tokens.len() as i32;
        // SAFETY: `tokens` is a live, writable array of `count` token numbers; the batch only points at it and is used
        // by the call below and then dropped. Positions and sequence are left to llama.cpp (sequence 0, next position).
        let batch = unsafe { sys::llama_batch_get_one(tokens.as_mut_ptr(), count) };
        // SAFETY: the context is live and exclusively borrowed; the batch points at `tokens`, alive for the call, and
        // holds numbers that were checked to be in the vocabulary, no more than `n_batch` of them.
        let status = unsafe { sys::llama_decode(self.ptr.as_ptr(), batch) };
        // SAFETY: the context is live and exclusively borrowed.
        unsafe { sys::llama_synchronize(self.ptr.as_ptr()) };
        match status {
            0 => Ok(Decoded::Done),
            1 => Ok(Decoded::NoRoom),
            code => Err(Error::DecodeFailed { code }),
        }
    }

    /// The scores of the last token the last `decode` ran: one per token of the vocabulary. They borrow the context,
    /// so no `decode` can change them while they are held.
    pub(crate) fn scores(&mut self) -> Result<&[f32], Error> {
        // SAFETY: the context is live and exclusively borrowed; -1 is the last output, and a batch always makes one
        // (llama.cpp outputs the last token of a batch whose outputs are not given). A context with none gives NULL.
        let row = unsafe { sys::llama_get_logits_ith(self.ptr.as_ptr(), -1) };
        if row.is_null() {
            return Err(Error::LogitsUnavailable);
        }
        // SAFETY: llama.cpp owns `n_vocab` floats at `row` (one score per token of the vocabulary, the width it uses
        // for every row), valid until the next `decode` or until the context is freed. The slice borrows `&mut self`,
        // and `decode` needs `&mut self`, so neither can happen while it exists.
        Ok(unsafe { std::slice::from_raw_parts(row, self.n_vocab) })
    }
}

impl Drop for GenContext {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is the only handle to this context and is freed once, here, before its model (the
        // `Generator` declares its context first).
        unsafe { sys::llama_free(self.ptr.as_ptr()) }
    }
}
