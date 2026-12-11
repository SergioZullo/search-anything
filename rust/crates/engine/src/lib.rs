//! The engine for code and plain text. This part is the pure text logic of the Swift engine, ported as it is (bugs
//! included) and checked against the original: see `rust/DECISIONS.md` #8.

pub mod cut;
pub mod kinds;
pub mod lookup;
pub mod query;
pub mod rank;
pub mod swift;
pub mod text;
