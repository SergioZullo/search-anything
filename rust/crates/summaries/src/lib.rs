//! Where the one-sentence summaries of methods are kept, with their vectors: the **purpose** level of the enhanced index
//! (ARCHITECTURE.md). The model that writes them and the encoder that embeds them are not here; this is the file.
//!
//! One SQLite file of its own, `summaries.sqlite`, beside a side's `engine.sqlite` and `symbols.sqlite`, with its own
//! lock file (`summaries.lock`). It never opens, reads or writes the other two, and nothing in them points at it, so
//! switching the level off is deleting the file.
//!
//! * **Keyed by what the text depends on**: the content's hash and language ([`ContentKey`], the structure level's),
//!   the outline version the lines belong to, the model's SHA-256 and the prompt's version, then the method (its place
//!   in the outline and its lines). Rows of another model, prompt or version are never seen by a reader and are taken
//!   out by a collection.
//! * **In two steps**: a summary is stored first, without its vector ([`Writer::put`]), and given one later
//!   ([`Writer::set_vectors`]), because the model that writes and the encoder that embeds are never loaded together.
//!   [`Writer::unembedded`] says what waits. Only a row with a vector is found by [`Reader::overlapping`].
//! * **Resumable**: a content is done when its last method is stored ([`Finish::Done`], in the same commit);
//!   [`Reader::have`] says what a content stopped half way already has. A content whose model fails three times
//!   ([`Writer::failed`]) is given up on until the model, the prompt or the outline version changes.
//! * **One writer, many readers**, in any process (WAL). A second writer gets [`Error::WriterBusy`]. A damaged file, or
//!   one of an older schema, is moved aside by [`Writer::open`] and a new one made at once; a newer one is left alone.
//!
//! # Limits
//!
//! See [`limits`]: the constants are exported and each sits next to what it limits.
#![deny(missing_docs)]

mod error;
pub mod limits;
mod lock;
mod reader;
mod schema;
mod types;
mod writer;

pub use error::{Error, Result};
pub use limits::*;
pub use reader::Reader;
pub use schema::SCHEMA_VERSION;
pub use types::{
    CollectReport, Config, ContentKey, Finish, NewSummary, OpenReport, Put, Stats, Waiting,
};
pub use writer::{CollectStep, Writer};

/// The file's name, in the folder given to [`Writer::open`] and [`Reader::open`].
pub const DB_FILE: &str = "summaries.sqlite";
