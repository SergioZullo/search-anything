//! How outline values are written into columns and read back. Exact: what comes out is what went in, byte for byte.
//!
//! `Kind` and `Incomplete` are numbers stored by `match` with no wildcard arm, so a variant added in `outline` stops this
//! crate from compiling until it is given a number here. Numbers are never reused.

use crate::error::{Error, Result};
use outline::{Incomplete, Kind};

pub(crate) fn kind_code(kind: Kind) -> i64 {
    match kind {
        Kind::Namespace => 0,
        Kind::Module => 1,
        Kind::Class => 2,
        Kind::Struct => 3,
        Kind::Interface => 4,
        Kind::Trait => 5,
        Kind::Impl => 6,
        Kind::Enum => 7,
        Kind::EnumMember => 8,
        Kind::Record => 9,
        Kind::Delegate => 10,
        Kind::Method => 11,
        Kind::Constructor => 12,
        Kind::Destructor => 13,
        Kind::Property => 14,
        Kind::Indexer => 15,
        Kind::Event => 16,
        Kind::Operator => 17,
        Kind::Field => 18,
        Kind::Constant => 19,
        Kind::Function => 20,
        Kind::Component => 21,
        Kind::LocalFunction => 22,
        Kind::TopLevel => 23,
        Kind::TypeAlias => 24,
        Kind::Macro => 25,
        Kind::Region => 26,
    }
}

pub(crate) fn kind_from(code: i64) -> Result<Kind> {
    Ok(match code {
        0 => Kind::Namespace,
        1 => Kind::Module,
        2 => Kind::Class,
        3 => Kind::Struct,
        4 => Kind::Interface,
        5 => Kind::Trait,
        6 => Kind::Impl,
        7 => Kind::Enum,
        8 => Kind::EnumMember,
        9 => Kind::Record,
        10 => Kind::Delegate,
        11 => Kind::Method,
        12 => Kind::Constructor,
        13 => Kind::Destructor,
        14 => Kind::Property,
        15 => Kind::Indexer,
        16 => Kind::Event,
        17 => Kind::Operator,
        18 => Kind::Field,
        19 => Kind::Constant,
        20 => Kind::Function,
        21 => Kind::Component,
        22 => Kind::LocalFunction,
        23 => Kind::TopLevel,
        24 => Kind::TypeAlias,
        25 => Kind::Macro,
        26 => Kind::Region,
        _ => return Err(Error::Corrupt(format!("a symbol has kind {code}"))),
    })
}

pub(crate) fn why_code(why: Incomplete) -> i64 {
    match why {
        Incomplete::TextTooLong => 0,
        Incomplete::TooManySymbols => 1,
        Incomplete::TooDeep => 2,
        Incomplete::ParseTimeout => 3,
        Incomplete::WalkTimeout => 4,
        Incomplete::Cancelled => 5,
        Incomplete::NoParser => 6,
    }
}

pub(crate) fn why_from(code: i64) -> Result<Incomplete> {
    Ok(match code {
        0 => Incomplete::TextTooLong,
        1 => Incomplete::TooManySymbols,
        2 => Incomplete::TooDeep,
        3 => Incomplete::ParseTimeout,
        4 => Incomplete::WalkTimeout,
        5 => Incomplete::Cancelled,
        6 => Incomplete::NoParser,
        _ => return Err(Error::Corrupt(format!("an outline has reason {code}"))),
    })
}

/// Whether an outline with this reason depends on the clock or the caller, so it must never be stored.
pub(crate) fn is_clock_bound(why: Incomplete) -> bool {
    matches!(
        why,
        Incomplete::ParseTimeout | Incomplete::WalkTimeout | Incomplete::Cancelled
    )
}

/// A list of strings as bytes: each one as its length (4 bytes, little-endian) and its bytes. `[]` is no bytes and
/// `[""]` is four, so the two stay apart, and no string can hold a separator that breaks the list.
pub(crate) fn encode_list(items: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(items.iter().map(|s| s.len() + 4).sum());
    for s in items {
        // A string over 4 GB can't be here: `put` refuses text far shorter than that.
        out.extend_from_slice(&(s.len() as u32).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    out
}

pub(crate) fn decode_list(mut bytes: &[u8]) -> Result<Vec<String>> {
    let bad = || Error::Corrupt("a list of strings is cut short".into());
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (head, rest) = bytes.split_at_checked(4).ok_or_else(bad)?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let (text, rest) = rest.split_at_checked(len).ok_or_else(bad)?;
        out.push(
            std::str::from_utf8(text)
                .map_err(|_| Error::Corrupt("a list holds text that is not UTF-8".into()))?
                .to_owned(),
        );
        bytes = rest;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_keeps_empty_strings_and_empty_lists_apart() {
        for list in [
            vec![],
            vec![String::new()],
            vec![String::new(), String::new()],
            vec!["a\u{1f}b".to_owned(), "日本".to_owned(), String::new()],
        ] {
            assert_eq!(decode_list(&encode_list(&list)).unwrap(), list);
        }
        assert_ne!(encode_list(&[]), encode_list(&[String::new()]));
    }

    #[test]
    fn a_cut_list_is_damage_not_a_shorter_list() {
        let bytes = encode_list(&["abcdef".to_owned()]);
        assert!(decode_list(&bytes[..bytes.len() - 1]).is_err());
        assert!(decode_list(&bytes[..2]).is_err());
    }

    #[test]
    fn every_kind_and_reason_round_trips() {
        for code in 0..=26 {
            assert_eq!(kind_code(kind_from(code).unwrap()), code);
        }
        assert!(kind_from(27).is_err());
        for code in 0..=6 {
            assert_eq!(why_code(why_from(code).unwrap()), code);
        }
        assert!(why_from(7).is_err());
    }
}
