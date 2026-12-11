//! Raw bindings to the pinned, patched llama.cpp in `Vendor/llama` (built by `scripts/build-llama.sh`).
//!
//! Generated at build time by bindgen from the headers; only what the `llama` crate uses is let through (see
//! `build.rs`). Nothing here is safe to call: use the `llama` crate.
#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    dead_code,
    missing_docs,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    clippy::pedantic
)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
