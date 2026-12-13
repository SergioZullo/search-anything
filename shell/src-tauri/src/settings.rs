//! What the person chose: the folders RayDex searches, what it skips in them, the hotkey, the app each file type
//! opens in, and whether setup is done. A JSON file in the app's config folder (the identifier's: %APPDATA%\ on Windows,
//! ~/.config/ on Linux, ~/Library/Application Support/ on a Mac). Launch arguments (`--roots`, `--hotkey`) stand in for it
//! in dev runs.

use crate::hours::Hours;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// How many file types may have an app chosen: the file is read whole at every launch.
pub const MOST_OPEN_WITH: usize = 200;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// The folders searched and kept indexed.
    pub folders: Vec<String>,
    /// Folders inside them that aren't (`FolderSelection` in the engine).
    pub skipped: Vec<String>,
    /// File extensions left out ("heic", "txt").
    pub skip_types: Vec<String>,
    /// The panel's hotkey (Tauri's accelerator form); empty: the default.
    pub hotkey: String,
    /// Onboarding is done: the shell starts in the tray.
    pub set_up: bool,
    /// The panel sits centered where the desktop places windows itself (Wayland), in a window that fills the screen.
    pub center_panel: bool,
    /// Index only between these times of day (hours.rs); the times are kept while it's off.
    pub index_hours_on: bool,
    pub index_hours: Hours,
    /// Code search: its folders (an index of its own, code.sqlite), the folders skipped inside them, and the editor its
    /// results open in (editors.rs: an editor's id, "" for the first one found, "default" for the file's default app).
    pub code_folders: Vec<String>,
    pub code_skipped: Vec<String>,
    /// What is made of each code folder's code beyond the normal index (the crawl's `Enhance`), by the folder's path. A
    /// folder with no entry has everything off.
    pub code_enhance: BTreeMap<String, crawl::Enhance>,
    pub code_editor: String,
    /// Code search was turned off and its index is still to be deleted (Windows won't delete a file a helper has open).
    pub delete_code_index: bool,
    /// Where the window was left, for the next time it opens.
    pub window: Option<WindowPlace>,
    /// How wide the preview beside the results was left (logical pixels); None: the window's own default. Kept apart from
    /// the place so that choosing it never invents a window place.
    pub preview_width: Option<f64>,
    /// A click on the tray icon (Windows): "panel" shows the search panel, anything else opens the window.
    pub tray_click: String,
    /// The daily check for updates was turned off (Settings → General; it's on by default).
    pub update_checks_off: bool,
    /// The model runs on the processor even where the graphics card measured faster (Settings → General): for a card
    /// whose results come back wrong or empty. The helpers get `DIGUP_DEVICE=cpu`.
    pub processor_only: bool,
    /// When the app last checked for updates (seconds since 1970).
    pub update_checked: u64,
    /// The app a file type opens in, by its extension (lowercase, no dot): an app's bundle path, or a code editor's id
    /// (editors.rs). A type with none opens in the system's default.
    pub open_with: BTreeMap<String, String>,
    /// The app-wide ignore list: `.gitignore` lines, for every folder and everything below it (DECISIONS 11).
    pub ignore: String,
    /// Which of the crawl's presets are on, as the crawl names them and with its defaults.
    pub presets: crawl::Presets,
    /// Which files code folders give (the crawl's `CodeTypes`): all, or only these extensions.
    pub code_types: CodeTypes,
    /// Which engine reads Office files, web pages and rich text (`crawl::DOCUMENT_TYPES`): the Rust one by default. "swift"
    /// gives them back to the original engine. In the settings file as `documentsEngine`. No control for it yet; it would
    /// sit in Settings → Folders, beside the file types to leave out, and call `set_documents_engine`.
    pub documents_engine: DocumentsEngine,
    /// Which engine reads PDFs: "rust" (the default: the Rust engine reads their words, with the Mac's OCR for scans)
    /// or "swift" (the original engine, which also embeds the pictures of pages). In the settings file as `pdfEngine`; a
    /// file without the key gets Rust. The switch in Settings → Folders calls `set_pdf_engine`.
    pub pdf_engine: PdfEngine,
    /// Write a short description of each document the Rust engine reads, with the small language model of the code folders'
    /// descriptions (the same 1.3 GB file: fetched once, only when this or a code folder's descriptions are switched on).
    /// Off by default. In the settings file as `describeDocuments`. No control for it yet; it would sit in Settings → Folders,
    /// under the list of file types to leave out, with the same cost line as the code folders' ("1.3 GB, once"), and call
    /// `set_describe_documents`.
    pub describe_documents: bool,
    /// Which model downloads the person chose (Settings → Models). A choice never made is absent: see `model_choices`.
    pub models: ModelChoices,
    /// What indexing may use (memory, speed, threads, when the person is active, low power, battery), as the governor
    /// names them. The hours stay in `index_hours` above; the engine is given them from there.
    pub limits: governor::Limits,
}

/// Which model downloads were chosen, by `models::Id`: `Some(true)` on, `Some(false)` off, `None` never chosen (a settings
/// file from before the choice existed has none). What `None` means is decided in `model_choices::wants`, from what is on
/// disk, so an install that has its models keeps using them and nothing is deleted or fetched by the change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ModelChoices {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<bool>,
}

impl ModelChoices {
    pub fn set(&mut self, id: crate::models::Id, choice: Option<bool>) {
        match id {
            crate::models::Id::Text => self.text = choice,
            crate::models::Id::Media => self.media = choice,
            crate::models::Id::Purpose => self.purpose = choice,
        }
    }
}

/// Who reads the document types that have a reader in Rust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocumentsEngine {
    #[default]
    Rust,
    Swift,
}

/// Who reads PDFs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfEngine {
    Swift,
    /// The default (the owner's decision, 2026-12-13): the app must not depend on the Swift engine to read PDFs.
    #[default]
    Rust,
}

/// `crawl::CodeTypes` with a default of its own (all), so that a settings file without it loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CodeTypes(pub crawl::CodeTypes);

impl Default for CodeTypes {
    fn default() -> CodeTypes {
        CodeTypes(crawl::CodeTypes::All)
    }
}

/// The window's size inside its frame (logical pixels), where it was (physical; Wayland doesn't tell), and whether it
/// filled the screen.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WindowPlace {
    pub width: f64,
    pub height: f64,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub maximized: bool,
}

/// The least and most a kept preview width may be (the page fits it to the window; this keeps a damaged value out).
pub const PREVIEW_WIDTH: std::ops::RangeInclusive<f64> = 200.0..=4000.0;

impl Settings {
    /// Keeps the preview's width (None: back to the default).
    pub fn set_preview_width(&mut self, width: Option<f64>) -> Result<(), String> {
        if let Some(width) = width.filter(|width| !PREVIEW_WIDTH.contains(width)) {
            return Err(format!("a preview width of {width} is out of range"));
        }
        self.preview_width = width;
        Ok(())
    }
}

/// An extension as it is kept: lowercase, no dot. None when it isn't one (empty, too long, or holding a "/" or a space).
pub fn extension_key(extension: &str) -> Option<String> {
    let key = extension.trim().trim_start_matches('.').to_lowercase();
    let fits = !key.is_empty() && key.len() <= 16 && key.chars().all(|c| c.is_ascii_alphanumeric() || "+-_".contains(c));
    fits.then_some(key)
}

/// The extension of a file's path as `open_with` keys it.
pub fn extension_of(path: &str) -> Option<String> {
    Path::new(path).extension().and_then(|extension| extension.to_str()).and_then(extension_key)
}

impl Settings {
    /// A code folder is no longer searched: it and what was inside it leave the lists, and so does its `code_enhance`
    /// entry, so adding the folder again starts with everything off.
    /// The folders window saved a new list: choices for folders not in it go.
    pub fn forget_enhance_of_removed_folders(&mut self) {
        let folders = &self.code_folders;
        self.code_enhance.retain(|folder, _| folders.contains(folder));
    }

    pub fn remove_code_folder(&mut self, folder: &str) {
        let inside = |path: &str| std::path::Path::new(path).starts_with(folder);
        self.code_folders.retain(|path| path != folder);
        self.code_skipped.retain(|path| !inside(path));
        self.code_enhance.remove(folder);
    }

    /// Chooses `app` for the files with this extension.
    pub fn set_open_with(&mut self, extension: &str, app: &str) -> Result<(), String> {
        let key = extension_key(extension).ok_or_else(|| format!("{extension:?} isn't a file extension"))?;
        if app.is_empty() {
            return Err("no app given".to_string());
        }
        if !self.open_with.contains_key(&key) && self.open_with.len() >= MOST_OPEN_WITH {
            return Err(format!("apps are chosen for {MOST_OPEN_WITH} file types already"));
        }
        self.open_with.insert(key, app.to_string());
        Ok(())
    }

    /// Back to the system's default for this extension (none is not an error).
    pub fn clear_open_with(&mut self, extension: &str) {
        if let Some(key) = extension_key(extension) {
            self.open_with.remove(&key);
        }
    }

    /// The app chosen for the file at `path`, by its extension.
    pub fn open_with_for(&self, path: &str) -> Option<&str> {
        extension_of(path).and_then(|key| self.open_with.get(&key)).map(String::as_str)
    }

    /// The file's settings. No file: the defaults, as a first run. A file that can't be read or understood is not thrown
    /// away: it is renamed to `settings.json.damaged-<seconds>` (the last `DAMAGED_KEPT` stay), every field that still
    /// reads is kept, and the rest are the defaults. Without this the next save would overwrite the person's choices with
    /// the defaults.
    pub fn load(path: &Path) -> Settings {
        let data = match std::fs::read(path) {
            Ok(data) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Settings::default(),
            Err(error) => {
                eprintln!("digup-shell: can't read {}: {error}", path.display());
                set_aside(path);
                return Settings::default();
            }
        };
        if let Ok(settings) = serde_json::from_slice::<Settings>(&data) {
            return settings;
        }
        eprintln!("digup-shell: {} is damaged; keeping a copy and what can be read from it", path.display());
        set_aside(path);
        recover(&data)
    }

    /// Written whole to a temporary file first, so a crash never leaves half of it.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let temporary = path.with_extension("json.new");
        std::fs::write(&temporary, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temporary, path)
    }
}

/// How many damaged copies of the settings are kept.
pub const DAMAGED_KEPT: usize = 3;

const DAMAGED_PREFIX: &str = "damaged-";

/// Moves the settings file to a name of its own, and drops the oldest copies past `DAMAGED_KEPT`.
fn set_aside(path: &Path) {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let Some(name) = path.file_name().map(|name| name.to_string_lossy().into_owned()) else { return };
    let kept = path.with_file_name(format!("{name}.{DAMAGED_PREFIX}{seconds:012}"));
    if let Err(error) = std::fs::rename(path, &kept) {
        eprintln!("digup-shell: can't keep a copy of {}: {error}", path.display());
        return;
    }
    let Some(folder) = path.parent() else { return };
    let prefix = format!("{name}.{DAMAGED_PREFIX}");
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let mut copies: Vec<String> = entries
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|entry| entry.starts_with(&prefix))
        .collect();
    copies.sort();
    let extra = copies.len().saturating_sub(DAMAGED_KEPT);
    for old in copies.into_iter().take(extra) {
        let _ = std::fs::remove_file(folder.join(old));
    }
}

/// Every field of `data` (a JSON object) that reads as the field it is, on the defaults. Whatever isn't JSON, or isn't an
/// object, gives the defaults.
fn recover(data: &[u8]) -> Settings {
    let Ok(serde_json::Value::Object(found)) = serde_json::from_slice::<serde_json::Value>(data) else { return Settings::default() };
    let Ok(serde_json::Value::Object(mut kept)) = serde_json::to_value(Settings::default()) else { return Settings::default() };
    for (key, value) in found {
        let before = kept.insert(key.clone(), value);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(kept.clone())).is_err() {
            match before {
                Some(before) => kept.insert(key, before),
                None => kept.remove(&key),
            };
        }
    }
    serde_json::from_value(serde_json::Value::Object(kept)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file written before `open_with` existed, as a first beta wrote it.
    const BEFORE: &str = r#"{
        "folders": ["/Users/me/Documents"], "skipped": ["/Users/me/Documents/tmp"], "skipTypes": ["heic"],
        "hotkey": "Alt+Space", "setUp": true, "codeFolders": ["/Users/me/code"], "codeEditor": "rider",
        "window": {"width": 900.0, "height": 600.0, "x": 10, "y": 20, "maximized": false},
        "trayClick": "panel", "updateChecked": 1700000000
    }"#;

    fn temp_file(name: &str, text: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("search-anything-settings-{}-{name}.json", std::process::id()));
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn the_preview_width_is_kept_beside_the_window_place_and_can_be_cleared() {
        let mut settings = Settings::load(&temp_file("width", BEFORE));
        settings.set_preview_width(Some(512.0)).unwrap();
        let window = settings.window.as_ref().unwrap();
        assert_eq!((settings.preview_width, window.width, window.x), (Some(512.0), 900.0, Some(10)));
        settings.set_preview_width(None).unwrap();
        assert_eq!(settings.preview_width, None);
    }

    #[test]
    fn a_preview_width_out_of_range_is_refused_and_nothing_changes() {
        let mut settings = Settings::default();
        assert!(settings.set_preview_width(Some(f64::NAN)).is_err());
        assert!(settings.set_preview_width(Some(50.0)).is_err());
        assert!(settings.set_preview_width(Some(1.0e9)).is_err());
        assert_eq!(settings.preview_width, None);
    }

    #[test]
    fn keeping_a_preview_width_with_no_window_place_does_not_invent_one() {
        let mut settings = Settings::default();
        settings.set_preview_width(Some(480.0)).unwrap();
        assert!(settings.window.is_none(), "a 0 x 0 place would be read back as a window left that small");
        assert_eq!(settings.preview_width, Some(480.0));
    }

    #[test]
    fn a_settings_file_from_before_the_preview_width_loads_without_one() {
        let settings = Settings::load(&temp_file("nowidth", BEFORE));
        assert_eq!(settings.preview_width, None);
        assert_eq!(settings.window.map(|window| window.width), Some(900.0));
    }

    #[test]
    fn a_kept_preview_width_survives_a_save_and_a_load() {
        let path = std::env::temp_dir().join(format!("search-anything-settings-{}-roundtrip.json", std::process::id()));
        let mut settings = Settings::default();
        settings.set_preview_width(Some(512.0)).unwrap();
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).preview_width, Some(512.0));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_settings_file_from_before_open_with_loads_with_everything_it_had() {
        let path = temp_file("before", BEFORE);
        let settings = Settings::load(&path);
        assert_eq!(settings.folders, ["/Users/me/Documents"]);
        assert_eq!(settings.hotkey, "Alt+Space");
        assert!(settings.set_up);
        assert_eq!(settings.code_editor, "rider");
        assert_eq!(settings.window.as_ref().map(|window| window.width), Some(900.0));
        assert_eq!(settings.update_checked, 1_700_000_000);
        assert!(settings.open_with.is_empty());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_file_from_before_the_filters_and_limits_loads_with_their_defaults() {
        let path = temp_file("filters-before", BEFORE);
        let settings = Settings::load(&path);
        assert_eq!(settings.ignore, "");
        assert_eq!(settings.presets, crawl::Presets::default());
        assert_eq!(settings.code_types, CodeTypes(crawl::CodeTypes::All));
        assert_eq!(settings.limits, governor::Limits::default());
        assert_eq!(settings.folders, ["/Users/me/Documents"]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_file_from_before_the_enhanced_index_has_every_folder_off_and_the_switches_are_kept() {
        let path = temp_file("enhance-before", BEFORE);
        assert!(Settings::load(&path).code_enhance.is_empty());
        std::fs::remove_file(&path).unwrap();
        let path = temp_file("enhance-kept", r#"{"codeEnhance": {"/code/a": {"structure": true}}}"#);
        let settings = Settings::load(&path);
        assert_eq!(settings.code_enhance["/code/a"], crawl::Enhance { structure: true, purpose: false });
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).code_enhance, settings.code_enhance);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_removed_code_folder_takes_its_enhance_choice_and_adding_it_again_starts_off() {
        let mut settings = Settings {
            code_folders: vec!["/code/a".into(), "/code/b".into()],
            ..Settings::default()
        };
        settings.code_enhance.insert("/code/a".into(), crawl::Enhance { structure: true, purpose: false });
        settings.code_enhance.insert("/code/b".into(), crawl::Enhance { structure: true, purpose: false });
        settings.remove_code_folder("/code/a");
        assert!(!settings.code_enhance.contains_key("/code/a"));
        assert!(settings.code_enhance.contains_key("/code/b"));
        // The folders window replaces the whole list: what is no longer in it goes too.
        settings.code_folders = vec!["/code/c".into()];
        settings.forget_enhance_of_removed_folders();
        assert!(settings.code_enhance.is_empty());
    }

    #[test]
    fn filters_and_limits_are_kept_and_a_limit_left_out_keeps_its_default() {
        let path = temp_file("filters-kept", r#"{"ignore": "*.tmp\nbuild/", "presets": {"generatedCode": false}, "codeTypes": {"only": ["cs"]},
            "limits": {"threads": 1, "share": "quiet"}}"#);
        let settings = Settings::load(&path);
        assert_eq!(settings.ignore, "*.tmp\nbuild/");
        assert_eq!(settings.code_types, CodeTypes(crawl::CodeTypes::Only(vec!["cs".into()])));
        assert_eq!((settings.limits.threads, settings.limits.share), (1, governor::GraphicsShare::Quiet));
        assert_eq!(settings.limits.memory_mb, 400);
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).limits, settings.limits);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn open_with_is_kept_and_read_back() {
        let path = temp_file("kept", "{}");
        let mut settings = Settings::load(&path);
        settings.set_open_with(".PDF", "/Applications/Preview.app").unwrap();
        settings.save(&path).unwrap();
        let again = Settings::load(&path);
        assert_eq!(again.open_with.get("pdf").map(String::as_str), Some("/Applications/Preview.app"));
        assert_eq!(again.open_with_for("/Users/me/Reports/Q3.Pdf"), Some("/Applications/Preview.app"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn clearing_goes_back_to_the_default_and_clearing_nothing_is_fine() {
        let mut settings = Settings::default();
        settings.set_open_with("md", "vscode").unwrap();
        settings.clear_open_with("MD");
        settings.clear_open_with("nothing");
        assert_eq!(settings.open_with_for("/a/b.md"), None);
    }

    #[test]
    fn only_file_extensions_are_taken_and_no_more_than_the_limit() {
        let mut settings = Settings::default();
        for bad in ["", ".", "a/b", "has space", "waytoolongforanextension"] {
            assert!(settings.set_open_with(bad, "vscode").is_err(), "{bad:?}");
        }
        assert!(settings.set_open_with("rs", "").is_err());
        for number in 0..MOST_OPEN_WITH {
            settings.set_open_with(&format!("t{number}"), "vscode").unwrap();
        }
        assert!(settings.set_open_with("one-more", "vscode").is_err());
        assert!(settings.set_open_with("t0", "rider").is_ok(), "a type already chosen may change");
    }

    fn damaged_copies(path: &std::path::Path) -> Vec<String> {
        let folder = path.parent().unwrap();
        let prefix = format!("{}.damaged-", path.file_name().unwrap().to_string_lossy());
        let mut found: Vec<String> = std::fs::read_dir(folder).unwrap().filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(&prefix)).collect();
        found.sort();
        found
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("search-anything-settings-folder-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_missing_file_is_a_first_run_and_leaves_no_damaged_copy() {
        let folder = folder("first");
        let path = folder.join("settings.json");
        assert!(!Settings::load(&path).set_up);
        assert!(damaged_copies(&path).is_empty());
    }

    #[test]
    fn a_damaged_file_is_kept_aside_and_the_next_save_does_not_destroy_it() {
        let folder = folder("damaged");
        let path = folder.join("settings.json");
        std::fs::write(&path, "{\"folders\": [\"/Users/me/Documents\"], \"hotkey\": \"Alt+Sp").unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.folders, Vec::<String>::new());
        let copies = damaged_copies(&path);
        assert_eq!(copies.len(), 1);
        settings.save(&path).unwrap();
        let kept = std::fs::read_to_string(folder.join(&copies[0])).unwrap();
        assert!(kept.contains("/Users/me/Documents"), "{kept}");
    }

    #[test]
    fn every_field_that_still_reads_is_recovered() {
        let folder = folder("partial");
        let path = folder.join("settings.json");
        std::fs::write(&path, r#"{"folders": ["/a"], "hotkey": 5, "setUp": true, "codeEditor": "rider", "openWith": {"md": "vscode"}, "window": "wide"}"#).unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.folders, ["/a"]);
        assert!(settings.set_up);
        assert_eq!(settings.code_editor, "rider");
        assert_eq!(settings.open_with.get("md").map(String::as_str), Some("vscode"));
        assert_eq!(settings.hotkey, "");
        assert!(settings.window.is_none());
        assert_eq!(damaged_copies(&path).len(), 1);
    }

    #[test]
    fn only_the_last_three_damaged_copies_stay() {
        let folder = folder("many");
        let path = folder.join("settings.json");
        for at in 0..5 {
            std::fs::write(folder.join(format!("settings.json.damaged-{at:012}")), "old").unwrap();
        }
        std::fs::write(&path, "not json").unwrap();
        Settings::load(&path);
        let copies = damaged_copies(&path);
        assert_eq!(copies.len(), DAMAGED_KEPT, "{copies:?}");
        assert!(!copies.contains(&"settings.json.damaged-000000000000".to_string()));
    }

    #[test]
    fn saving_leaves_no_temporary_file_and_replaces_the_old_one_whole() {
        let folder = folder("atomic");
        let path = folder.join("settings.json");
        let mut settings = Settings { hotkey: "Alt+K".into(), ..Settings::default() };
        settings.save(&path).unwrap();
        settings.hotkey = "Alt+L".into();
        settings.save(&path).unwrap();
        assert_eq!(Settings::load(&path).hotkey, "Alt+L");
        let names: Vec<String> = std::fs::read_dir(&folder).unwrap().filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect();
        assert_eq!(names, ["settings.json"]);
    }

    #[test]
    fn a_file_with_no_extension_or_a_dot_name_has_no_type() {
        assert_eq!(extension_of("/a/Makefile"), None);
        assert_eq!(extension_of("/a/.bashrc"), None);
        assert_eq!(extension_of("/a/archive.tar.GZ"), Some("gz".to_string()));
    }
}
