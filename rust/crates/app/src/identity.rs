//! What an index made by this program is made of, in one line. Everything that changes the stretches or their vectors is
//! in it: the model, the cutters and their sizes. An index with another line is set aside and made again.

use crate::docchunk;
use crate::encoder::MODEL_FILE;

/// The version of how files are cut here. A change to a cutter is a new number, and every index is read again.
pub const CUT_VERSION: u32 = 1;

/// The fingerprint stored in the index and in its vector file.
pub fn fingerprint() -> String {
    let cut = engine::cut::Options::default();
    format!(
        "{MODEL_FILE} text 768 | rs-cut{CUT_VERSION} code{} doc{}/{}",
        cut.code_stretch,
        docchunk::SIZE,
        docchunk::OVERLAP
    )
}

/// The store's configuration for an index here.
pub fn store_config(home: &str) -> store::Config {
    store::Config {
        fingerprint: fingerprint(),
        home: (!home.is_empty()).then(|| home.to_owned()),
    }
}

/// The two indexes under one index folder, as the original keeps them: one for code, one for everything else. Each has
/// its own store, so the scale a query is measured on (the mean and spread of all the cosines) is its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    /// Documents and the rest.
    Main,
    /// Code.
    Code,
}

impl Side {
    /// Both, main first.
    pub const BOTH: [Side; 2] = [Side::Main, Side::Code];

    /// The folder of this index inside the index folder.
    pub fn dir(self, index: &std::path::Path) -> std::path::PathBuf {
        index.join(match self {
            Side::Main => "main",
            Side::Code => "code",
        })
    }

    /// Whether this is the code index.
    pub fn is_code(self) -> bool {
        self == Side::Code
    }

    /// The side a search of code or of the rest looks at.
    pub fn of(code: bool) -> Side {
        if code { Side::Code } else { Side::Main }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_side_has_its_own_folder() {
        let root = std::path::Path::new("/i");
        assert_eq!(Side::Main.dir(root), std::path::Path::new("/i/main"));
        assert_eq!(Side::Code.dir(root), std::path::Path::new("/i/code"));
        assert_eq!(Side::of(true), Side::Code);
    }
}
