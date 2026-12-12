//! The encoder as the indexer sees it: a trait, so the flow can be tested with a fake that counts what it was given,
//! and the real one, which is `llama::TextEncoder`.

use crate::error::{Error, Result};
use std::path::PathBuf;
use std::time::Duration;

/// The text model's file in the models folder (the text part only: 252 MB against 882 MB for the whole model).
pub const MODEL_FILE: &str = "embeddinggemma-2-Q8_0.gguf";

/// What one batch gave back.
#[derive(Debug)]
pub struct Embedded {
    /// One vector (768 numbers, length 1) per text, in order.
    pub vectors: Vec<Vec<f32>>,
    /// Tokens in the batch.
    pub tokens: usize,
    /// How long the model took (what the governor's share is measured on).
    pub process_time: Duration,
}

/// Why a batch failed. `text` is which of the texts it was about, when it was about one.
#[derive(Debug)]
pub struct EncodeFailure {
    /// The text the failure belongs to.
    pub text: Option<usize>,
    /// What went wrong.
    pub message: String,
}

/// A text and its tokens, made once by [`Encoder::tokenize`], on their way into a batch.
#[derive(Debug, Clone, Copy)]
pub struct Prepared<'a> {
    /// The text the tokens were made from (for what is only told about the text, and for fakes).
    pub text: &'a str,
    /// What [`Encoder::tokenize`] gave for `text`.
    pub tokens: &'a [i32],
}

/// A loaded model.
pub trait Encoder {
    /// The tokens the text takes in a batch (cut to the context size): their number is what packing counts, and the
    /// list itself goes to [`Encoder::embed_tokens`], so a text is tokenised once.
    fn tokenize(&self, text: &str) -> std::result::Result<Vec<i32>, EncodeFailure>;
    /// The vectors of `texts`, which the caller has packed to be one batch.
    fn embed(&mut self, texts: &[&str]) -> std::result::Result<Embedded, EncodeFailure>;
    /// The vectors of texts that were tokenised by [`Encoder::tokenize`], packed by the caller to be one batch. The
    /// same vectors `embed` gives for their texts.
    fn embed_tokens(
        &mut self,
        batch: &[Prepared<'_>],
    ) -> std::result::Result<Embedded, EncodeFailure>;
    /// Processor threads for the batches that follow.
    fn set_threads(&mut self, threads: u32) -> Result<()>;
    /// Most texts one batch holds.
    fn max_texts(&self) -> usize;
}

/// Where encoders come from. Opening one is the expensive thing the indexer puts off.
pub trait EncoderSource {
    /// The encoder it makes.
    type Enc: Encoder;
    /// Whether the model is there to be opened (it is downloaded).
    fn available(&self) -> bool;
    /// Loads the model.
    fn open(&mut self) -> Result<Self::Enc>;
}

/// The real source: `llama`'s text encoder from a models folder.
pub struct LlamaSource {
    models: PathBuf,
    processor_only: bool,
    /// Context tokens and texts per batch; the encoder's own defaults (2048 and 16, for documents) when `None`.
    shape: Option<(u32, u32)>,
}

/// What a query encoder holds: Swift's `LlamaEmbedder` reserves less for queries and cuts them at 512 tokens ("queries
/// are short"). It embeds one text at a time, so one sequence.
pub const QUERY_CONTEXT_TOKENS: u32 = 512;

impl LlamaSource {
    /// A source for the model in `models`, sized for documents. `processor_only` keeps the graphics chip out of it.
    pub fn new(models: PathBuf, processor_only: bool) -> LlamaSource {
        LlamaSource {
            models,
            processor_only,
            shape: None,
        }
    }

    /// A source for the search service and the one-shot search: one query at a time, cut at
    /// [`QUERY_CONTEXT_TOKENS`] tokens as the Swift engine cuts them. The smaller context saves no measurable memory for
    /// one query (about 180 MB peak either way, 2026-12-12, M1 Max): it is here for parity.
    pub fn for_queries(models: PathBuf, processor_only: bool) -> LlamaSource {
        LlamaSource {
            shape: Some((QUERY_CONTEXT_TOKENS, 1)),
            ..LlamaSource::new(models, processor_only)
        }
    }

    /// The model file.
    pub fn file(&self) -> PathBuf {
        self.models.join(MODEL_FILE)
    }
}

/// `llama::TextEncoder` as an [`Encoder`].
pub struct LlamaEncoder {
    inner: llama::TextEncoder,
    max_texts: usize,
}

impl EncoderSource for LlamaSource {
    type Enc = LlamaEncoder;

    fn available(&self) -> bool {
        self.file().is_file()
    }

    fn open(&mut self) -> Result<LlamaEncoder> {
        let file = self.file();
        if !file.is_file() {
            return Err(Error::ModelMissing(file));
        }
        let mut options = llama::Options {
            device: if self.processor_only {
                llama::Device::Processor
            } else {
                llama::Device::Metal
            },
            ..llama::Options::default()
        };
        if let Some((context_tokens, max_sequences)) = self.shape {
            options.context_tokens = context_tokens;
            options.max_sequences = max_sequences;
        }
        let max_texts = options.max_sequences as usize;
        let inner = llama::TextEncoder::open(&file, &options)?;
        Ok(LlamaEncoder { inner, max_texts })
    }
}

fn failure(e: llama::Error) -> EncodeFailure {
    EncodeFailure {
        text: e.text_index(),
        message: e.to_string(),
    }
}

/// The one batch that a caller packed, as `Embedded`.
fn only_batch(
    mut batches: llama::Batches<'_>,
    texts: usize,
) -> std::result::Result<Embedded, EncodeFailure> {
    // The caller packed exactly one batch: one step of the iterator is all of it.
    let first = match batches.next() {
        Some(Ok(batch)) => batch,
        Some(Err(e)) => return Err(failure(e)),
        None => {
            return Err(EncodeFailure {
                text: None,
                message: "no batch came back".into(),
            });
        }
    };
    if first.range != (0..texts) {
        return Err(EncodeFailure {
            text: None,
            message: format!(
                "the encoder took {} of {} texts as one batch",
                first.range.len(),
                texts
            ),
        });
    }
    Ok(Embedded {
        vectors: first
            .vectors
            .iter()
            .map(|v| v.as_slice().to_vec())
            .collect(),
        tokens: first.tokens,
        process_time: first.process_time,
    })
}

impl Encoder for LlamaEncoder {
    fn tokenize(&self, text: &str) -> std::result::Result<Vec<i32>, EncodeFailure> {
        self.inner.tokens(text).map_err(failure)
    }

    fn embed(&mut self, texts: &[&str]) -> std::result::Result<Embedded, EncodeFailure> {
        only_batch(self.inner.embed_batches(texts), texts.len())
    }

    fn embed_tokens(
        &mut self,
        batch: &[Prepared<'_>],
    ) -> std::result::Result<Embedded, EncodeFailure> {
        let sequences: Vec<&[i32]> = batch.iter().map(|p| p.tokens).collect();
        only_batch(self.inner.embed_tokens(&sequences), batch.len())
    }

    fn set_threads(&mut self, threads: u32) -> Result<()> {
        let n = std::num::NonZeroU32::new(threads.max(1))
            .ok_or_else(|| Error::Encoder("no threads".into()))?;
        Ok(self.inner.set_threads(n)?)
    }

    fn max_texts(&self) -> usize {
        self.max_texts
    }
}
