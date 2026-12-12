//! The encoder: a text model that turns texts into vectors, one bounded batch at a time.
use crate::error::Error;
use crate::ffi::{Batch, Context, ContextConfig, Model};
use crate::plan::{
    Packer, byte_budget, cut_to_budget, enough_tokens, first_limit, next_limit, truncate,
};
use crate::vector::{DIM, Vector};
use std::borrow::Cow;
use std::num::NonZeroU32;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

/// Most texts in one batch this crate allows (`Options::max_sequences`).
pub const MAX_SEQUENCES_LIMIT: u32 = 256;

/// Most threads: ggml's `GGML_MAX_N_THREADS` (ggml.h). More aborts the process inside ggml-cpu.
pub const MAX_THREADS: u32 = 512;

fn check_threads(threads: NonZeroU32) -> Result<i32, Error> {
    if threads.get() > MAX_THREADS {
        return Err(Error::InvalidOptions(
            "threads must be at most MAX_THREADS (512)",
        ));
    }
    // At most 512, so it fits.
    Ok(threads.get() as i32)
}

/// What the warm-up embeds: the Swift engine's query prefix and "warm up".
const WARM_UP_TEXT: &str = "task: search result | query: warm up";

/// Where the model runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// On the GPU when llama.cpp has one (Metal on a Mac), with every layer offloaded. With no GPU it runs on the
    /// processor. Only Metal has been tried.
    Metal,
    /// On the processor only. No GPU memory is set up and no work goes to the GPU.
    Processor,
}

/// How a [`TextEncoder`] is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Tokens the context holds, which is also the longest text: a longer one is cut to this many (the first
    /// `context_tokens - 1` and the end token). At least `max_sequences`, a multiple of it (llama.cpp aborts the
    /// process otherwise), and at most what the model was trained for (`Error::ContextTooLarge`). Default 2048,
    /// the Swift engine's size for documents (it uses 512 for queries).
    pub context_tokens: u32,
    /// Most texts in one batch, from 1 to [`MAX_SEQUENCES_LIMIT`]. Default 16, as in the Swift engine.
    pub max_sequences: u32,
    /// Where the model runs. Default [`Device::Metal`].
    pub device: Device,
    /// Threads for the processor's share of the work, on every system including macOS (the Swift engine leaves
    /// macOS at llama.cpp's own number). Default `None`: llama.cpp's own number. Can be changed later with
    /// [`TextEncoder::set_threads`].
    pub threads: Option<NonZeroU32>,
    /// Whether `open` runs the model twice on a short text so that the first real batch does not pay for building the
    /// GPU pipelines (the Swift engine does this). Default true. It runs in `open`, outside any batch a caller measures.
    pub warm_up: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            context_tokens: 2048,
            max_sequences: 16,
            device: Device::Metal,
            threads: None,
            warm_up: true,
        }
    }
}

impl Options {
    fn validate(&self) -> Result<(), Error> {
        if self.context_tokens < 2 || i32::try_from(self.context_tokens).is_err() {
            return Err(Error::InvalidOptions(
                "context_tokens must be from 2 to i32::MAX",
            ));
        }
        if self.max_sequences == 0 || self.max_sequences > MAX_SEQUENCES_LIMIT {
            return Err(Error::InvalidOptions("max_sequences must be from 1 to 256"));
        }
        // llama.cpp asserts, and aborts the process, when the context is smaller than the number of sequences, or is
        // not a multiple of it (found by trying: 2048 with 3 sequences, 2049 with 16 and 1000 with 16 all abort in
        // the pooling graph, 2048 with 16 and 100 with 5 do not).
        if self.context_tokens < self.max_sequences {
            return Err(Error::InvalidOptions(
                "context_tokens must be at least max_sequences",
            ));
        }
        if !self.context_tokens.is_multiple_of(self.max_sequences) {
            return Err(Error::InvalidOptions(
                "context_tokens must be a multiple of max_sequences",
            ));
        }
        if let Some(threads) = self.threads {
            check_threads(threads)?;
        }
        Ok(())
    }
}

/// The text model of EmbeddingGemma 2, loaded, with its context and batch.
///
/// It owns all three handles. They are dropped in the order the fields are declared: the batch, then the context,
/// then the model, which is the order llama.cpp needs. It is neither `Send` nor `Sync` (it holds raw handles through
/// `NonNull`): one thread owns it for its whole life, and the compiler checks that.
pub struct TextEncoder {
    // Fields are dropped in declaration order, so these three must stay in this order: batch, context, model.
    batch: Batch,
    context: Context,
    pub(crate) model: Model,
    max_tokens: usize,
    max_sequences: usize,
    /// Bytes of a text that can matter; the rest is cut off before tokenising (see `plan::byte_budget`).
    byte_budget: usize,
}

impl std::fmt::Debug for TextEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEncoder")
            .field("max_tokens", &self.max_tokens)
            .field("max_sequences", &self.max_sequences)
            .finish_non_exhaustive()
    }
}

/// One `llama_process` call's worth of vectors.
#[derive(Debug)]
pub struct EmbeddedBatch {
    /// Which of the input texts these vectors belong to, in order.
    pub range: Range<usize>,
    /// One vector per text in `range`.
    pub vectors: Vec<Vector>,
    /// Tokens in the batch (what the call processed).
    pub tokens: usize,
    /// How long the model took on this batch: the `llama_process` call and the wait for its first result (the GPU
    /// works on after the call returns). No tokenising, no copying. This is what the governor measures to decide
    /// how long to rest.
    pub process_time: Duration,
}

impl TextEncoder {
    /// Loads the text model at `model_path` (the text GGUF only) and makes a context and a batch for it.
    pub fn open(model_path: impl AsRef<Path>, options: &Options) -> Result<TextEncoder, Error> {
        let path = model_path.as_ref();
        options.validate()?;
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return Err(Error::ModelUnreadable {
                    path: path.to_path_buf(),
                    reason: "it is not a file".into(),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::ModelMissing {
                    path: path.to_path_buf(),
                });
            }
            Err(e) => {
                return Err(Error::ModelUnreadable {
                    path: path.to_path_buf(),
                    reason: e.to_string(),
                });
            }
        }
        let processor = options.device == Device::Processor;
        let model = Model::load(path, processor)?;
        let found = model.n_embd_out();
        if found != DIM {
            return Err(Error::WrongEmbeddingSize {
                expected: DIM,
                found,
            });
        }
        // A longer context than the model was trained for gives worse vectors and, far past it, an allocation that fails
        // or aborts (the memory of a context grows with its size).
        let trained = model.n_ctx_train();
        if options.context_tokens as usize > trained {
            return Err(Error::ContextTooLarge {
                requested: options.context_tokens,
                trained,
            });
        }
        let config = ContextConfig {
            n_ctx: options.context_tokens,
            n_seq_max: options.max_sequences,
            threads: options.threads.map(check_threads).transpose()?,
            offload: !processor,
        };
        let context = Context::new(&model, &config)?;
        let batch = context.new_batch()?;
        let byte_budget = byte_budget(model.max_piece_bytes(), options.context_tokens as usize);
        let mut encoder = TextEncoder {
            batch,
            context,
            model,
            max_tokens: options.context_tokens as usize,
            max_sequences: options.max_sequences as usize,
            byte_budget,
        };
        if options.warm_up {
            for _ in 0..2 {
                encoder.embed(&[WARM_UP_TEXT])?;
            }
        }
        Ok(encoder)
    }

    /// Changes the processor threads for the batches that follow.
    pub fn set_threads(&mut self, threads: NonZeroU32) -> Result<(), Error> {
        self.context.set_threads(check_threads(threads)?);
        Ok(())
    }

    /// How many tokens `text` takes in a batch: `<bos>`, the text and `<eos>`, cut to the context size as `embed`
    /// cuts it, so never more than [`TextEncoder::max_tokens`]. A text longer than that is not tokenised whole (only
    /// the first bytes that can matter are, which takes time in proportion to the context, not to the text) and
    /// gives exactly `max_tokens`: callers learn "it fits" or "it is cut", not how long the rest was.
    pub fn token_count(&self, text: &str) -> Result<usize, Error> {
        Ok(self.tokens(text)?.len())
    }

    /// The most tokens one text takes (the context size).
    pub fn max_tokens(&self) -> usize {
        self.max_tokens
    }

    /// The vectors of all `texts`, in order, as many batches as it takes. For a caller that must rest between GPU
    /// batches, use [`TextEncoder::embed_batches`] instead. The first failure ends it; see that function.
    pub fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vector>, Error> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in self.embed_batches(texts) {
            vectors.extend(batch?.vectors);
        }
        Ok(vectors)
    }

    /// Embeds `texts` one batch per step, and does no work between steps. Texts are packed as the Swift engine packs
    /// them: in order, until a batch holds [`Options::max_sequences`] texts or the next would not fit in the context.
    /// Each `next()` tokenises what it needs, makes exactly one `llama_process` call and returns its vectors, so a
    /// caller can measure that batch and rest before asking for the next:
    ///
    /// ```text
    /// for batch in encoder.embed_batches(&texts) {
    ///     let batch = batch?;
    ///     store(batch.range, batch.vectors);
    ///     governor.rest_after(batch.process_time);
    /// }
    /// ```
    ///
    /// After an error the iterator ends. The error names the text when it is about one ([`Error::text_index`]); the
    /// encoder is still usable, and a caller may leave that text out and ask again. Dropping the iterator early is
    /// fine.
    pub fn embed_batches<'a>(&'a mut self, texts: &'a [&'a str]) -> Batches<'a> {
        Batches {
            encoder: self,
            input: Input::Texts(texts),
            next: 0,
            carry: None,
            done: false,
        }
    }

    /// Like [`TextEncoder::embed_batches`] for texts already tokenised with [`TextEncoder::tokens`]: the same packing,
    /// the same batches, no tokenising. Each sequence must be from 1 to [`TextEncoder::max_tokens`] tokens, all of them
    /// in the vocabulary; one that is not is an error naming its index ([`Error::text_index`]), as for a text.
    pub fn embed_tokens<'a>(&'a mut self, sequences: &'a [&'a [i32]]) -> Batches<'a> {
        Batches {
            encoder: self,
            input: Input::Tokens(sequences),
            next: 0,
            carry: None,
            done: false,
        }
    }

    /// Whether `tokens` can go into a batch as one text.
    fn check_tokens(&self, tokens: &[i32]) -> Result<(), Error> {
        if tokens.is_empty() {
            return Err(Error::InvalidTokens("no tokens"));
        }
        if tokens.len() > self.max_tokens {
            return Err(Error::InvalidTokens("more tokens than the context holds"));
        }
        match tokens.iter().find(|&&t| !self.model.has_token(t)) {
            Some(&token) => Err(Error::InvalidToken { token }),
            None => Ok(()),
        }
    }

    /// The tokens of `text` as they go into a batch: tokenised, then cut to the context size. They are exactly what
    /// [`TextEncoder::embed`] would make of the text, so a caller that wants to know their number first, or to keep
    /// them, can tokenise once and hand them to [`TextEncoder::embed_tokens`].
    ///
    /// Only a prefix of a long text is tokenised, because llama.cpp's time grows faster than the text does (a million
    /// `<eos>` took minutes). It starts small and doubles until the prefix gives `max_tokens` plus a margin of tokens
    /// or reaches the byte budget (`plan::byte_budget`), so the kept tokens end well before the cut.
    pub fn tokens(&self, text: &str) -> Result<Vec<i32>, Error> {
        let mut limit = first_limit(self.max_tokens, self.byte_budget);
        loop {
            let prefix = cut_to_budget(text, limit);
            let mut tokens = self.model.tokenize(prefix)?;
            let whole = prefix.len() == text.len();
            if whole || limit >= self.byte_budget || enough_tokens(tokens.len(), self.max_tokens) {
                truncate(&mut tokens, self.max_tokens, self.model.eos());
                return Ok(tokens);
            }
            limit = next_limit(limit, self.byte_budget);
        }
    }
}

/// What a [`Batches`] was given.
#[derive(Clone, Copy)]
enum Input<'a> {
    Texts(&'a [&'a str]),
    Tokens(&'a [&'a [i32]]),
}

impl Input<'_> {
    fn len(&self) -> usize {
        match self {
            Input::Texts(texts) => texts.len(),
            Input::Tokens(sequences) => sequences.len(),
        }
    }
}

/// The batches of one [`TextEncoder::embed_batches`] call. Each item is one `llama_process` call.
///
/// Like the encoder it borrows, it is neither `Send` nor `Sync`.
pub struct Batches<'a> {
    encoder: &'a mut TextEncoder,
    input: Input<'a>,
    /// Index of the next text to take.
    next: usize,
    /// Tokens of `texts[next]`, when it was tokenised and did not fit the batch just closed.
    carry: Option<Vec<i32>>,
    done: bool,
}

impl Batches<'_> {
    /// Packs the next texts into the batch, runs it once and reads the vectors.
    fn step(&mut self) -> Result<EmbeddedBatch, Error> {
        let encoder = &mut *self.encoder;
        encoder.batch.clear();
        let start = self.next;
        let mut packer = Packer::new(encoder.max_tokens, encoder.max_sequences);
        let input = self.input;
        while self.next < input.len() {
            let index = self.next;
            let tokens: Cow<'_, [i32]> = match input {
                Input::Texts(texts) => Cow::Owned(match self.carry.take() {
                    Some(tokens) => tokens,
                    None => encoder
                        .tokens(texts[index])
                        .map_err(|e| Error::at(index, e))?,
                }),
                Input::Tokens(sequences) => {
                    let tokens = sequences[index];
                    encoder
                        .check_tokens(tokens)
                        .map_err(|e| Error::at(index, e))?;
                    Cow::Borrowed(tokens)
                }
            };
            if packer.sequences() > 0 && !packer.fits(tokens.len()) {
                // Only tokens made here are kept; given tokens are read again from the caller's list.
                if let Cow::Owned(tokens) = tokens {
                    self.carry = Some(tokens);
                }
                break;
            }
            let sequence = packer.push(tokens.len());
            // At most 256 sequences and `context_tokens` tokens each, both validated to fit an i32.
            let seq = sequence as i32;
            for (position, &token) in tokens.iter().enumerate() {
                encoder
                    .batch
                    .add(seq, token, position as i32)
                    .map_err(|e| Error::at(index, e))?;
            }
            self.next += 1;
        }
        let result = Self::run(encoder, start, packer.sequences(), packer.tokens());
        encoder.batch.clear();
        result
    }

    fn run(
        encoder: &mut TextEncoder,
        start: usize,
        sequences: usize,
        tokens: usize,
    ) -> Result<EmbeddedBatch, Error> {
        let started = Instant::now();
        encoder.context.process(&mut encoder.batch)?;
        // `llama_process` returns while the GPU may still be working; asking for a result is what waits for it. So the
        // clock stops after the first result is there, which is when the GPU is done with the batch (measured
        // 2026-12-11: without this the figure was a tenth of the real time).
        let first_result_is_there = encoder.context.pooled(0).is_some();
        let process_time = started.elapsed();
        debug_assert!(first_result_is_there || sequences == 0);
        let mut vectors = Vec::with_capacity(sequences);
        for sequence in 0..sequences {
            let index = start + sequence;
            // `sequence < 256`, see `step`.
            let row = encoder
                .context
                .pooled(sequence as i32)
                .ok_or_else(|| Error::at(index, Error::MissingOutput { sequence }))?;
            let vector = Vector::from_raw(row)
                .map_err(|fault| Error::at(index, Error::InvalidVector(fault)))?;
            vectors.push(vector);
        }
        Ok(EmbeddedBatch {
            range: start..start + sequences,
            vectors,
            tokens,
            process_time,
        })
    }
}

impl Iterator for Batches<'_> {
    type Item = Result<EmbeddedBatch, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.next >= self.input.len() {
            return None;
        }
        let item = self.step();
        if item.is_err() {
            self.done = true;
        }
        Some(item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_documented_ones() {
        let o = Options::default();
        assert_eq!(
            (
                o.context_tokens,
                o.max_sequences,
                o.device,
                o.threads,
                o.warm_up
            ),
            (2048, 16, Device::Metal, None, true)
        );
    }

    #[test]
    fn options_refuse_a_context_of_one_token() {
        let o = Options {
            context_tokens: 1,
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_refuse_no_sequences() {
        let o = Options {
            max_sequences: 0,
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_refuse_too_many_sequences() {
        let o = Options {
            max_sequences: MAX_SEQUENCES_LIMIT + 1,
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_refuse_fewer_context_tokens_than_sequences() {
        let o = Options {
            context_tokens: 8,
            max_sequences: 16,
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_refuse_a_context_that_is_not_a_multiple_of_the_sequences() {
        let o = Options {
            context_tokens: 2049,
            max_sequences: 16,
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_accept_a_multiple_of_the_sequences() {
        let o = Options {
            context_tokens: 2050,
            max_sequences: 2,
            ..Options::default()
        };
        assert!(o.validate().is_ok());
    }

    #[test]
    fn options_accept_as_many_context_tokens_as_sequences() {
        let o = Options {
            context_tokens: 16,
            max_sequences: 16,
            ..Options::default()
        };
        assert!(o.validate().is_ok());
    }

    #[test]
    fn options_refuse_more_threads_than_ggml_has_room_for() {
        let o = Options {
            threads: NonZeroU32::new(MAX_THREADS + 1),
            ..Options::default()
        };
        assert!(matches!(o.validate(), Err(Error::InvalidOptions(_))));
    }

    #[test]
    fn options_accept_the_most_threads() {
        let o = Options {
            threads: NonZeroU32::new(MAX_THREADS),
            ..Options::default()
        };
        assert!(o.validate().is_ok());
    }

    #[test]
    fn set_threads_refuses_what_options_refuse() {
        assert!(
            check_threads(NonZeroU32::new(MAX_THREADS + 1).unwrap_or(NonZeroU32::MIN)).is_err()
        );
    }

    #[test]
    fn set_threads_accepts_the_most() {
        assert_eq!(
            check_threads(NonZeroU32::new(MAX_THREADS).unwrap_or(NonZeroU32::MIN)).ok(),
            Some(MAX_THREADS as i32)
        );
    }

    #[test]
    fn options_accept_the_defaults() {
        assert!(Options::default().validate().is_ok());
    }

    #[test]
    fn open_reports_a_missing_file() {
        let r = TextEncoder::open("/nonexistent/model.gguf", &Options::default());
        assert!(matches!(r, Err(Error::ModelMissing { .. })));
    }

    #[test]
    fn open_reports_a_directory_as_unreadable() {
        let r = TextEncoder::open(std::env::temp_dir(), &Options::default());
        assert!(matches!(r, Err(Error::ModelUnreadable { .. })));
    }

    #[test]
    fn open_reports_a_path_with_a_nul() {
        let file = std::env::temp_dir().join("llama-test-nul");
        let r = TextEncoder::open(file.join("a\0b"), &Options::default());
        // The file does not exist, so this is reported as missing before llama.cpp is asked.
        assert!(matches!(
            r,
            Err(Error::ModelMissing { .. }) | Err(Error::ModelUnreadable { .. })
        ));
    }

    /// `T: Send` must not hold. Same method as the `static_assertions` crate: the call is ambiguous, so it does not
    /// compile, if `T` is `Send`.
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    trait AmbiguousIfSync<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for T {}

    #[test]
    fn handles_are_neither_send_nor_sync() {
        // These lines are the test: they stop compiling if one of the types becomes Send or Sync.
        <TextEncoder as AmbiguousIfSend<_>>::check();
        <TextEncoder as AmbiguousIfSync<_>>::check();
        <Batches<'static> as AmbiguousIfSend<_>>::check();
        <Batches<'static> as AmbiguousIfSync<_>>::check();
        <crate::ffi::Model as AmbiguousIfSend<_>>::check();
        <crate::ffi::Context as AmbiguousIfSend<_>>::check();
        <crate::ffi::Batch as AmbiguousIfSend<_>>::check();
    }

    #[test]
    fn vectors_and_errors_can_cross_threads() {
        fn assert_send<T: Send>() {}
        assert_send::<Vector>();
        assert_send::<Error>();
    }
}
