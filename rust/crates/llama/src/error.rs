//! Everything that can go wrong, with enough in each variant to say what and where.
use std::path::PathBuf;

/// Why a vector could not be made. Kept apart from [`Error`] so `Vector::from_raw` can be used without a model.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum VectorFault {
    /// The row has a different number of values than the 768 that a vector holds.
    #[error("{found} values where a vector has {expected}")]
    WrongSize {
        /// Values in a vector.
        expected: usize,
        /// Values in the row given.
        found: usize,
    },
    /// A value is NaN or infinite.
    #[error("a value is not a finite number")]
    NonFinite,
    /// Every value is zero (or so small the length rounds to zero), so there is no direction to normalise.
    #[error("the vector has no length, so it cannot be normalised")]
    ZeroNorm,
}

/// The errors of this crate. Nothing panics and nothing is turned into a default: each failure comes back as one of these.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The model file is not there.
    #[error("the model file is missing: {}", .path.display())]
    ModelMissing {
        /// Where it was looked for.
        path: PathBuf,
    },
    /// The model file is there but cannot be used: not readable, not a file, or not a model llama.cpp accepts.
    #[error("the model file cannot be read: {} ({reason})", .path.display())]
    ModelUnreadable {
        /// The file.
        path: PathBuf,
        /// What was found out about it.
        reason: String,
    },
    /// The path cannot be passed to llama.cpp (it holds a NUL byte, or is not valid text on this system).
    #[error("the model path cannot be passed to llama.cpp: {}", .path.display())]
    InvalidPath {
        /// The path.
        path: PathBuf,
    },
    /// An option has a value that cannot work.
    #[error("invalid option: {0}")]
    InvalidOptions(&'static str),
    /// The processor device was asked for and llama.cpp has none.
    #[error("llama.cpp has no processor device")]
    NoProcessorDevice,
    /// The context asked for is longer than the model was trained for.
    #[error(
        "a context of {requested} tokens is longer than the {trained} the model was trained for"
    )]
    ContextTooLarge {
        /// `Options::context_tokens`.
        requested: u32,
        /// The model's training context.
        trained: usize,
    },
    /// The model gives vectors of another size than this crate's 768.
    #[error("the model gives vectors of {found} values, not {expected}")]
    WrongEmbeddingSize {
        /// Values the crate needs.
        expected: usize,
        /// Values the model gives.
        found: usize,
    },
    /// llama.cpp could not make a context (not enough memory, or the options do not suit the model).
    #[error("llama.cpp could not create a context")]
    ContextCreationFailed,
    /// llama.cpp could not make a batch.
    #[error("llama.cpp could not create a batch")]
    BatchCreationFailed,
    /// The batch refused a token (it is full, or the sequence is out of range).
    #[error("the batch refused a token (code {code})")]
    BatchRejected {
        /// What llama.cpp returned.
        code: i32,
    },
    /// The batch took a token but not its position or its request for output.
    #[error("the batch could not take the position of token {index}")]
    TokenPlacementFailed {
        /// Index of the token in the batch.
        index: i32,
    },
    /// The text is too long for llama.cpp's tokeniser, which counts in 32-bit integers.
    #[error("a text of {len} bytes is too long to tokenise")]
    TextTooLong {
        /// Bytes in the text.
        len: usize,
    },
    /// llama.cpp could not turn the text into tokens.
    #[error("tokenisation failed (code {code})")]
    TokenisationFailed {
        /// What llama.cpp returned.
        code: i32,
    },
    /// Running the model failed.
    #[error("llama.cpp failed to encode the batch (code {code})")]
    EncodeFailed {
        /// What `llama_process` returned.
        code: i32,
    },
    /// llama.cpp has no pooled output for a sequence it just ran.
    #[error("no output for sequence {sequence}")]
    MissingOutput {
        /// Position of the text in its batch.
        sequence: usize,
    },
    /// The model's output for a text cannot be a vector.
    #[error("no usable vector: {0}")]
    InvalidVector(VectorFault),
    /// The file does not start with the GGUF magic, so llama.cpp is not asked to read it.
    #[error("the model file is not a GGUF file: {}", .path.display())]
    NotGguf {
        /// The file.
        path: PathBuf,
    },
    /// The model file has no vocabulary (its tokenizer is `none` or `no_vocab`), so there is nothing to turn text into
    /// tokens with; llama.cpp aborts the process when asked to try.
    #[error("the model has no vocabulary: {}", .path.display())]
    NoVocabulary {
        /// The file.
        path: PathBuf,
    },
    /// A text spells a special token in a way that cannot be made into plain text, so it would reach the model as a
    /// structure word of its own.
    #[error("the text holds a special token ({token}) that cannot be made into plain text")]
    SpecialTokenInText {
        /// The token.
        token: i32,
    },
    /// A fault of this crate, not of the caller's request or the model: something that cannot happen did.
    #[error("internal error in the llama crate: {0}")]
    Internal(&'static str),
    /// The model cannot be used to answer a chat: it has an encoder, no chat template, or a template or special tokens this
    /// crate does not know.
    #[error("the model cannot be used as a chat model: {0}")]
    NotAChatModel(&'static str),
    /// A request value is out of range or empty where it may not be.
    #[error("invalid request: {0}")]
    InvalidRequest(&'static str),
    /// The prompt (the template, the system text and the user text) does not fit and the request said not to cut it.
    #[error("the prompt is {tokens} tokens and only {allowed} fit")]
    PromptTooLong {
        /// Tokens the user text takes (at least, when the text was too long to count whole).
        tokens: usize,
        /// Tokens that were free for it.
        allowed: usize,
    },
    /// The template and the system text leave no room for the user text.
    #[error(
        "the system text and the template take {fixed} tokens of the {budget} the prompt may use"
    )]
    PromptHasNoRoom {
        /// Tokens the fixed part takes.
        fixed: usize,
        /// Tokens the prompt may use.
        budget: usize,
    },
    /// llama.cpp could not run a batch of the prompt or a token of the answer.
    #[error("llama.cpp failed to decode (code {code})")]
    DecodeFailed {
        /// What `llama_decode` returned.
        code: i32,
    },
    /// llama.cpp has no memory (key-value cache) for this context, or could not empty it.
    #[error("the context's memory could not be emptied")]
    MemoryNotCleared,
    /// llama.cpp has no scores for the last token it ran.
    #[error("no scores for the last token")]
    LogitsUnavailable,
    /// The scores cannot be used to pick a token.
    #[error("the scores cannot be used: {0}")]
    LogitsNotUsable(&'static str),
    /// A token number the vocabulary does not have.
    #[error("token {token} is not in the vocabulary")]
    InvalidToken {
        /// The number.
        token: i32,
    },
    /// A token list given to `embed_tokens` that cannot be a text's tokens (empty, or longer than the context).
    #[error("the tokens cannot be used: {0}")]
    InvalidTokens(&'static str),
    /// llama.cpp could not spell a token.
    #[error("could not spell token {token} (code {code})")]
    PieceFailed {
        /// The token.
        token: i32,
        /// What `llama_token_to_piece` returned.
        code: i32,
    },
    /// What went wrong with one text of the list: `source` says what, `index` says which.
    #[error("text {index}: {source}")]
    Text {
        /// Index of the text in the list given.
        index: usize,
        /// What went wrong with it.
        #[source]
        source: Box<Error>,
    },
}

impl Error {
    /// Marks an error as belonging to text number `index`.
    pub(crate) fn at(index: usize, source: Error) -> Error {
        Error::Text {
            index,
            source: Box::new(source),
        }
    }

    /// The index of the text this error is about, when it is about one.
    pub fn text_index(&self) -> Option<usize> {
        match self {
            Error::Text { index, .. } => Some(*index),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_missing_names_the_path() {
        let e = Error::ModelMissing {
            path: PathBuf::from("/m/x.gguf"),
        };
        assert_eq!(e.to_string(), "the model file is missing: /m/x.gguf");
    }

    #[test]
    fn encode_failed_carries_the_code() {
        assert_eq!(
            Error::EncodeFailed { code: -3 }.to_string(),
            "llama.cpp failed to encode the batch (code -3)"
        );
    }

    #[test]
    fn invalid_vector_names_text_and_fault() {
        let e = Error::at(4, Error::InvalidVector(VectorFault::ZeroNorm));
        assert_eq!(
            e.to_string(),
            "text 4: no usable vector: the vector has no length, so it cannot be normalised"
        );
    }

    #[test]
    fn text_index_is_there_for_a_text_error() {
        assert_eq!(
            Error::at(7, Error::TextTooLong { len: 1 }).text_index(),
            Some(7)
        );
    }

    #[test]
    fn text_index_is_absent_for_a_batch_error() {
        assert_eq!(Error::EncodeFailed { code: 1 }.text_index(), None);
    }

    #[test]
    fn wrong_embedding_size_says_both_sizes() {
        let e = Error::WrongEmbeddingSize {
            expected: 768,
            found: 1024,
        };
        assert_eq!(
            e.to_string(),
            "the model gives vectors of 1024 values, not 768"
        );
    }

    #[test]
    fn tokenisation_failed_carries_the_code() {
        assert_eq!(
            Error::TokenisationFailed { code: i32::MIN }.to_string(),
            "tokenisation failed (code -2147483648)"
        );
    }
}
