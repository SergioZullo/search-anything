//! The command line, read as the Swift program reads it (`Arguments` in main.swift): a few options that take a value,
//! a few that may repeat, flags, and everything else in order.

use crate::error::{Error, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

/// Options that take one value.
const VALUED: &[&str] = &[
    "--index",
    "--models",
    "--config",
    "--limits",
    "--limit",
    "--linger",
    "--idle-seconds",
    "--encoder-idle",
    "--wait-with-model",
    "--device",
    "-n",
    "--kind",
    "--zgate",
    "--word-weight",
    "--new-limit",
    "--memory-limit",
    "--time-limit",
    "--roots",
    "--threads",
    "--max-restarts",
    "--pdfium",
];
/// Options that may repeat.
const REPEATED: &[&str] = &[
    "--code-root",
    "--code-exclude",
    "--exclude",
    "--exclude-ext",
    "--main-type",
];

/// A command line.
#[derive(Debug, Default, Clone)]
pub struct Args {
    /// Words that are no option, in order.
    pub positional: Vec<String>,
    values: BTreeMap<String, String>,
    lists: BTreeMap<String, Vec<String>>,
    flags: BTreeSet<String>,
}

impl Args {
    /// Reads `raw` (everything after the command).
    pub fn parse(raw: &[String]) -> Result<Args> {
        let mut out = Args::default();
        let mut i = 0;
        while i < raw.len() {
            let a = &raw[i];
            // `--linger=1e300` would be a flag of an unknown name, and the number would never be looked at.
            if let Some((name, value)) = a.split_once('=')
                && (VALUED.contains(&name) || REPEATED.contains(&name))
            {
                return Err(Error::Usage(format!(
                    "write {name} {value}, with a space: {name}=... is not understood"
                )));
            }
            if VALUED.contains(&a.as_str()) || REPEATED.contains(&a.as_str()) {
                let value = raw
                    .get(i + 1)
                    .ok_or_else(|| Error::Usage(format!("{a} needs a value")))?;
                if REPEATED.contains(&a.as_str()) {
                    out.lists.entry(a.clone()).or_default().push(value.clone());
                } else {
                    out.values.insert(a.clone(), value.clone());
                }
                i += 2;
            } else if a.starts_with("--") || a == "-h" {
                out.flags.insert(a.clone());
                i += 1;
            } else {
                out.positional.push(a.clone());
                i += 1;
            }
        }
        Ok(out)
    }

    /// A value option.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// A value option read as a number.
    pub fn number<T: std::str::FromStr>(&self, name: &str) -> Result<Option<T>> {
        match self.value(name) {
            None => Ok(None),
            Some(text) => text
                .parse()
                .map(Some)
                .map_err(|_| Error::Usage(format!("{name} wants a number, not \"{text}\""))),
        }
    }

    /// A value option read as a time in seconds: finite, 0 to a day. Anything else is a usage error (it would be a
    /// panic or a wait for ever later).
    pub fn seconds(&self, name: &str) -> Result<Option<Duration>> {
        let Some(seconds) = self.finite(name)? else {
            return Ok(None);
        };
        if !(0.0..=MAX_SECONDS).contains(&seconds) {
            return Err(Error::Usage(format!(
                "{name} wants seconds from 0 to {MAX_SECONDS}, not {seconds}"
            )));
        }
        Ok(Some(Duration::from_secs_f64(seconds)))
    }

    /// A value option read as a number that is not infinite and not nan.
    pub fn finite(&self, name: &str) -> Result<Option<f64>> {
        match self.number::<f64>(name)? {
            Some(n) if !n.is_finite() => Err(Error::Usage(format!(
                "{name} wants a number, not {}",
                self.value(name).unwrap_or("")
            ))),
            other => Ok(other),
        }
    }

    /// Every value of a repeated option.
    pub fn list(&self, name: &str) -> &[String] {
        self.lists.get(name).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether a flag is there.
    pub fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
    }

    /// `--index`, which every command needs: none is an error, never a default (the original's default is somebody
    /// else's index).
    pub fn index(&self) -> Result<PathBuf> {
        match self.value("--index") {
            Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
            _ => Err(Error::Usage(
                "--index <folder> is needed: this program has no default index".into(),
            )),
        }
    }

    /// Where the model files are: `--models`, else `DIGUP_MODELS`. Never a default.
    pub fn models(&self) -> Result<PathBuf> {
        if let Some(path) = self.value("--models") {
            return Ok(PathBuf::from(path));
        }
        match std::env::var_os("DIGUP_MODELS") {
            Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
            _ => Err(Error::Usage(
                "--models <folder> (or DIGUP_MODELS) is needed: this program has no default model folder".into(),
            )),
        }
    }

    /// Without the flags and options in `names`, back to a command line (for the supervisor, which starts the same
    /// program again).
    pub fn without_flags(raw: &[String], names: &[&str]) -> Vec<String> {
        raw.iter()
            .filter(|a| !names.contains(&a.as_str()))
            .cloned()
            .collect()
    }
}

/// The longest time an option may name: a day.
const MAX_SECONDS: f64 = 86_400.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(items: &[&str]) -> Result<Args> {
        Args::parse(&items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn no_index_is_an_error_not_a_default() {
        let args = parse(&["/folder"]).unwrap();
        assert!(matches!(args.index(), Err(Error::Usage(_))));
    }

    #[test]
    fn values_lists_flags_and_words_are_told_apart() {
        let args = parse(&[
            "a",
            "--index",
            "/ix",
            "--code-root",
            "/c1",
            "--code-root",
            "/c2",
            "--backfill",
            "b",
        ])
        .unwrap();
        assert_eq!(args.positional, ["a", "b"]);
        assert_eq!(args.value("--index"), Some("/ix"));
        assert_eq!(args.list("--code-root"), ["/c1", "/c2"]);
        assert!(args.flag("--backfill"));
    }

    #[test]
    fn an_option_without_its_value_is_refused() {
        assert!(parse(&["--index"]).is_err());
    }

    #[test]
    fn a_time_must_be_finite_and_between_nothing_and_a_day() {
        for bad in ["inf", "-inf", "nan", "-1", "1e300", "", "86400.5", "soon"] {
            let args = parse(&["--linger", bad]).unwrap();
            assert!(
                matches!(args.seconds("--linger"), Err(Error::Usage(_))),
                "{bad:?}"
            );
        }
        let args = parse(&["--linger", "0.5"]).unwrap();
        assert_eq!(
            args.seconds("--linger").unwrap(),
            Some(std::time::Duration::from_millis(500))
        );
        assert_eq!(args.seconds("--idle").unwrap(), None);
    }

    #[test]
    fn a_fraction_must_be_finite() {
        for bad in ["inf", "nan", "1e999", ""] {
            let args = parse(&["--zgate", bad]).unwrap();
            assert!(args.finite("--zgate").is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_number_that_is_none_is_refused() {
        let args = parse(&["--linger", "soon"]).unwrap();
        assert!(args.number::<u64>("--linger").is_err());
    }

    #[test]
    fn the_equals_form_of_every_option_that_takes_a_value_is_refused_naming_the_right_form() {
        for name in VALUED.iter().chain(REPEATED) {
            let given = format!("{name}=1e300");
            let Err(Error::Usage(message)) = parse(&[&given]) else {
                panic!("{given} was accepted");
            };
            assert!(
                message.contains(&format!("{name} 1e300")),
                "{given}: {message}"
            );
        }
    }

    #[test]
    fn a_flag_with_an_equals_sign_that_is_no_option_of_ours_is_still_a_flag() {
        let args = parse(&["--something=else", "word"]).unwrap();
        assert!(args.flag("--something=else"));
        assert_eq!(args.positional, ["word"]);
    }
}
