//! What a command is told about the folders and the limits: one JSON argument (or a file) each, as the brief has it,
//! with the Swift program's own words (`--code-root`, a folder as a word) added on top for people and scripts.

use crate::args::Args;
use crate::error::{Error, Result};
use crawl::{CodeFolder, Config};
use governor::Limits;
use std::path::PathBuf;

/// The text of a JSON option: the option's value when it starts with `{`, else the file it names.
fn json_text(name: &str, value: &str) -> Result<String> {
    let trimmed = value.trim_start();
    if trimmed.starts_with('{') {
        return Ok(value.to_owned());
    }
    std::fs::read_to_string(value).map_err(|e| Error::io(format!("reading {name} {value}"), e))
}

/// The folders and filters: `--config` (JSON or a file, as `crawl::Config`), then `--code-root` folders, then plain
/// words as main folders.
pub fn crawl_config(args: &Args) -> Result<Config> {
    let mut config: Config = match args.value("--config") {
        Some(value) => serde_json::from_str(&json_text("--config", value)?)
            .map_err(|e| Error::Settings(format!("--config isn't a crawl configuration: {e}")))?,
        None => Config::default(),
    };
    for root in args.list("--code-root") {
        let path = PathBuf::from(root);
        if !config.code.iter().any(|c| c.path == path) {
            let mut folder = CodeFolder::new(path);
            folder.excluded_folders = args
                .list("--code-exclude")
                .iter()
                .map(PathBuf::from)
                .collect();
            config.code.push(folder);
        }
    }
    for word in &args.positional {
        let path = PathBuf::from(word);
        if !config.main.contains(&path) {
            config.main.push(path);
        }
    }
    for ext in args.list("--main-type") {
        if !config.main_types.contains(ext) {
            config.main_types.push(ext.clone());
        }
    }
    Ok(config)
}

/// The limits: `--limits` (JSON or a file, as `governor::Limits`), with `--memory-limit` (MB) and `--threads` over it.
pub fn limits(args: &Args) -> Result<Limits> {
    let mut limits: Limits = match args.value("--limits") {
        Some(value) => serde_json::from_str(&json_text("--limits", value)?)
            .map_err(|e| Error::Settings(format!("--limits isn't a set of limits: {e}")))?,
        None => Limits::default(),
    };
    if let Some(mb) = args.number::<u32>("--memory-limit")? {
        limits.memory_mb = mb;
    }
    if let Some(threads) = args.number::<u32>("--threads")? {
        limits.threads = threads;
    }
    Ok(limits)
}

/// The person's home folder: where a repo's search stops and where folder names for keywords are cut.
pub fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Args {
        Args::parse(&items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn config_comes_from_json_and_from_words() {
        let a = args(&[
            "/notes",
            "--code-root",
            "/code",
            "--config",
            r#"{"main":["/docs"]}"#,
        ]);
        let c = crawl_config(&a).unwrap();
        assert_eq!(c.main, [PathBuf::from("/docs"), PathBuf::from("/notes")]);
        assert_eq!(c.code[0].path, PathBuf::from("/code"));
    }

    #[test]
    fn limits_come_from_json_and_flags_win() {
        let a = args(&[
            "--limits",
            r#"{"memoryMb": 500, "share": "full"}"#,
            "--memory-limit",
            "600",
        ]);
        let l = limits(&a).unwrap();
        assert_eq!(l.memory_mb, 600);
        assert_eq!(l.share, governor::GraphicsShare::Full);
    }

    #[test]
    fn a_limit_nobody_knows_is_refused_not_dropped() {
        let a = args(&["--limits", r#"{"speed": 11}"#]);
        assert!(matches!(limits(&a), Err(Error::Settings(_))));
    }

    #[test]
    fn a_file_named_instead_of_json_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("limits.json");
        std::fs::write(&file, r#"{"threads": 1}"#).unwrap();
        let a = args(&["--limits", file.to_str().unwrap()]);
        assert_eq!(limits(&a).unwrap().threads, 1);
    }
}
