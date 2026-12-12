//! Text to vectors with llama.cpp: EmbeddingGemma 2's text model, 768 numbers per text, length 1. And text to text: a
//! small chat model that writes a sentence or two ([`Generator`]).
//!
//! This crate holds all of the project's FFI to llama.cpp, and none of its types leaks a pointer. A
//! [`TextEncoder`] owns its model, context and batch, and is used by one thread: it is neither `Send` nor `Sync`. So is
//! a [`Generator`].
//!
//! # What can abort the process on the generation path, and what closes it
//!
//! Found by reading llama.cpp's source (the pinned build, 2026-12-11; `Vendor/llama.cpp/src`) and by trying. A
//! `GGML_ASSERT` or `GGML_ABORT` ends the whole process; a C++ exception that leaves the C interface does too.
//!
//! | Where in llama.cpp | What happens | Closed by |
//! |---|---|---|
//! | `llama_context::decode`: `GGML_ASSERT(n_tokens_all <= n_batch)` | abort | `GenContext::decode` refuses a batch over the size the context was made with; prompt chunks are at most that |
//! | `decode`: a batch of 0 tokens | returns -1 | refused before the call |
//! | `llama_batch_allocr::init`: token number < 0 or >= vocabulary | returns -1 (`invalid token`) | every token is range-checked before the call (`Error::InvalidToken`) |
//! | `init`: positions not consecutive with the memory | returns -1 | positions are left to llama.cpp (`llama_batch_get_one`), and the memory is emptied before each answer |
//! | `decode` returns 1: no slot in the memory | memory unchanged | prompt budget leaves room; in the answer it is [`FinishReason::ContextFull`], in the prompt `Error::DecodeFailed` |
//! | `decode` returns 2 (aborted), -2 (memory or allocation), -3 (compute) | memory partly changed | `Error::DecodeFailed`; the memory is emptied at the next start and when a run is dropped; no abort callback is set |
//! | `llama_get_logits_ith`: no output for the row | NULL in a release build; `GGML_ABORT` in a debug one. The vendored build is `Release` (`-DNDEBUG`, `scripts/build-llama.sh`) | `Error::LogitsUnavailable`; the row asked for is always the last of a batch, which always has an output |
//! | `llama_token_to_piece`, `llama_vocab_get_attr`: `id_to_token.at(id)` / `cache.at(id)` | `std::out_of_range`, uncaught: terminate | token number range-checked first (`Model::has_token`) |
//! | `token_to_piece`: a piece larger than the buffer | returns the size, negative | one retry with that size (at most 1 MiB), else `Error::PieceFailed` |
//! | `token_to_piece`: a control token with `special` false | writes nothing | right: `<|im_end|>` is never text |
//! | A token's bytes end in the middle of a UTF-8 character (byte-level BPE) | not an error in llama.cpp | `gen_text::Filter` joins the bytes of the next token; bytes that can never be a character become U+FFFD; nothing invalid reaches a `String` |
//! | `llama_tokenize`: text that needs more room | returns minus the size; `INT32_MIN` on overflow | one retry with the size; a text over `i32::MAX` bytes is `Error::TextTooLong` |
//! | `llama_tokenize` with `parse_special` | with it on, special words in the text become control tokens; with it off, llama.cpp still matches the spelling of *user-defined* tokens (`<think>`, `</think>`, `<tool_call>` in Qwen3.5), because it skips only control and unknown ones | user and system text are tokenised with it off, and then every token must be plain text: where one is not, the text is cut inside each spelling of it and tokenised in pieces, or the call is `Error::SpecialTokenInText`; only the template's own words are tokenised with it on |
//! | The tokenizer on a very long text (regex fallbacks use `std::regex`, which throws on large input; time grows faster than the text) | terminate, or minutes | the user text is cut by bytes to `room * MAX_BYTES_PER_TOKEN` (at most 256 KiB) before it is tokenised; the system text is at most 16 KiB; the public `tokenize` and `token_count` take at most `MAX_TEXT_BYTES` (256 KiB) or return `Error::TextTooLong` |
//! | `llama_init_from_model`: `n_ctx` rounded up to 256, `n_batch` clamped to it | what is counted differs from what exists | `context_tokens` must be a multiple of 256 and the made context is read back and compared |
//! | `llama_init_from_model`: buffer allocation fails (`std::runtime_error`) | caught inside, NULL | `Error::ContextCreationFailed`; the context size is also capped at 16,384 (the model's own limit is 262,144) |
//! | ggml's thread pool: more than `GGML_MAX_N_THREADS` (512) threads | abort | `threads` is checked against 512 |
//! | `llama_memory_*` with a sequence number out of range | `GGML_ASSERT` | only sequence 0 is used (`n_seq_max` 1) |
//! | A model whose vocabulary type is NONE (`tokenizer.ggml.model` is `none` or `no_vocab`): `GGML_ASSERT(type != LLAMA_VOCAB_TYPE_NONE)` in `llama_vocab_get_text`, `get_attr`, `tokenize` and others (`llama-vocab.cpp`). It loads when the file also gives `<arch>.vocab_size`; the encoder's load calls them too | abort | `Model::load` (the encoder's and the generator's) asks `llama_vocab_type` before any other vocabulary call and refuses with `Error::NoVocabulary`; tested with a copy of a real model patched to say `none` |
//! | `llama_decode` has no `try`/`catch`: a `std::bad_alloc` or `std::runtime_error` from `llama_batch_allocr`, `output_reserve`, the graph build or the memory's `init_batch` leaves C++ across the C interface | terminate | **not closed.** Nothing in this process can catch it; only a child process could. What makes it unlikely: sizes are bounded (context 16,384, batch 2048, threads 512), the context is created, and its buffers sized, by `llama_init_from_model` (which is caught inside) before the first decode, and the models are pinned by SHA-256, so a file made to provoke it is not a case. Memory pressure remains possible |
//! | `llama_model_load_from_file` on a file that is not a model | NULL (exceptions caught inside), or a long read | the first four bytes must be `GGUF` (`Error::NotGguf`); the same file checks as the encoder |
//! | `llama_model_chat_template` NULL; `llama_chat_apply_template` -1 for a template it does not know | no template | `Error::NotAChatModel`; our words are also compared with what llama.cpp renders from the model's template, once, when the model is opened |
//! | The grammar sampler: `GGML_ASSERT(!stacks.empty())`, `GGML_ABORT` in `llama-grammar.cpp`, and C++ exceptions in the grammar parser that `llama-sampler.cpp` does not catch | abort | **not used**: the token is picked in Rust (greedy with a repeat penalty); the answer is kept short by stop strings and a sentence limit |
//! | The qwen35 graph: `GGML_ASSERT(n_tokens == 1)` in the single-token delta-net path, `ubatch.equal_seqs()` | abort if the batch were split unevenly | one sequence only, so batches are always even; llama.cpp picks the path from the batch size itself |
//!
//! Not closed by this crate, only measured: the first call after a model is opened builds GPU pipelines (the encoder
//! warms up for it; the generator's first step is slower, see the numbers in `examples/summarize.rs`).
//!
//! ```no_run
//! use llama::{Options, TextEncoder};
//!
//! # fn main() -> Result<(), llama::Error> {
//! let mut encoder = TextEncoder::open("embeddinggemma-2-Q8_0.gguf", &Options::default())?;
//! let texts = ["task: search result | query: invoice from last march"];
//! for batch in encoder.embed_batches(&texts) {
//!     let batch = batch?;
//!     // one `llama_process` call has run: measure `batch.process_time` and rest here if the governor says so
//!     let stored: [u8; llama::F16_BYTES] = batch.vectors[0].to_f16_le_bytes();
//!     # let _ = stored;
//! }
//! # Ok(())
//! # }
//! ```
#![deny(missing_docs)]
mod encoder;
mod error;
mod ffi;
mod gen_plan;
mod gen_text;
mod generator;
mod log;
mod plan;
mod vector;

#[cfg(test)]
mod cut_tests;

pub use encoder::{Batches, Device, EmbeddedBatch, MAX_SEQUENCES_LIMIT, Options, TextEncoder};
pub use error::{Error, VectorFault};
pub use gen_plan::{
    MAX_ANSWER_BYTES, MAX_BATCH_TOKENS, MAX_BYTES_PER_TOKEN, MAX_CONTEXT_TOKENS, MAX_OUTPUT_TOKENS,
    MAX_STOP_BYTES, MAX_STOP_STRINGS, MAX_SYSTEM_BYTES, MAX_TEXT_BYTES, MIN_USER_TOKENS, Overflow,
};
pub use generator::{
    Event, FinishReason, Flow, Generation, Generator, GeneratorOptions, Prompt, Request, Run,
};
pub use log::{LogLevel, set_log_hook};

/// Whether llama.cpp has a graphics device to run a model on (a Mac's Metal device). See [`Device::Metal`].
pub fn gpu_available() -> bool {
    ffi::gpu_available()
}
pub use vector::{DIM, F16_BYTES, Vector};
