//! `search-anything-engine`: the program that joins the crates (`crawl`, `store`, `governor`, `llama`, `engine`) into
//! indexing and searching, speaking the JSON lines the shell already speaks to the Swift engine.
#![deny(missing_docs)]

pub mod args;
pub mod describe;
pub mod docchunk;
pub mod docworker;
pub mod emit;
pub mod encoder;
pub mod error;
pub mod exit;
pub mod host;
pub mod identity;
pub mod index_view;
pub mod indexer;
pub mod lines;
pub mod meaning;
pub mod oneshot;
pub mod pictures;
pub mod purpose;
pub mod read;
pub mod search;
pub mod search_service;
pub mod service;
pub mod settings;
pub mod stretch;
pub mod structure;
pub mod supervise;
pub mod sync;
