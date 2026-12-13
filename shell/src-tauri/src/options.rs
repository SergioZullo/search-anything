//! What the shell is told at launch. The folders and the hotkey come from the command line until onboarding and the
//! settings window exist.

use crate::places::{self, Env, Models, Os};
use std::path::PathBuf;

/// The panel's hotkey unless told otherwise: ⇧⌘Space on a Mac (the Mac app's), Ctrl+Shift+Space elsewhere.
pub const DEFAULT_HOTKEY: &str = "CommandOrControl+Shift+Space";

pub struct Options {
    /// The helper, `digup` (default: beside this program, where the installers put it).
    pub helper: PathBuf,
    /// The Rust engine, `search-anything-engine` (default: beside the helper, where the installers put it; `--engine`).
    /// It owns code and plain text; a program that isn't there is said so and the Swift helper goes on alone.
    pub engine: PathBuf,
    /// The folder with PDFium, which the Rust engine is told (`--pdfium`) to read PDFs with: in the Mac app `Contents/Frameworks`,
    /// beside the helpers elsewhere, in a dev run `Vendor/pdfium/lib` of the repository (scripts/fetch-pdfium.sh).
    pub pdfium: PathBuf,
    /// The index folder: `--index`, else this app's own (places.rs). Every helper is told it, so none can fall back to
    /// DigUp's.
    pub index: PathBuf,
    /// `--index` was given: a dev run.
    pub index_given: bool,
    /// Where the model files are (DIGUP_MODELS for the helpers) and where a download goes (places.rs).
    pub models: Models,
    /// This app's own models folder: where the descriptions' model (which engines are given by its path) is kept and fetched
    /// even when `models` is DigUp's, which is only read. The same as `models.folder` unless that is borrowed.
    pub own_models: PathBuf,
    /// DigUp's Models folder, read only, where a descriptions' model that an earlier version wrote there may be (it is used in
    /// place once its SHA-256 has been checked, and never written to). None with `--models`.
    pub digup_models: Option<PathBuf>,
    /// The folders to search and keep indexed, instead of the settings' (dev runs; setup is then skipped).
    pub roots: Vec<PathBuf>,
    /// Code search's folders, instead of the settings' (dev runs).
    pub code_roots: Vec<PathBuf>,
    /// The hotkey, instead of the settings'.
    pub hotkey: Option<String>,
    /// The settings file, instead of the one in the app's config folder (a fresh first launch in tests).
    pub settings: Option<PathBuf>,
    /// The folders setup offers. None by default: the person adds every folder with the picker. Dev runs give some.
    pub offered: Option<Vec<PathBuf>>,
    /// The folders with code that Settings offers. None by default: the person adds them. Dev runs give some.
    pub offered_code: Option<Vec<PathBuf>>,
    /// Debug runs: setup clicks through by itself (all offered folders, the default hotkey).
    pub debug_setup: bool,
    /// Debug runs: the panel types this query in when it loads and reports what it showed (`debug_report`), hidden
    /// unless `debug_show`: a panel on screen takes the keyboard.
    pub debug_query: Option<String>,
    /// Debug runs: quit once the report is in.
    pub debug_quit: bool,
    /// Debug runs: show the panel at launch and keep it up when it loses focus.
    pub debug_show: bool,
    /// Debug runs: the window opens (hidden unless `debug_show`) with this query typed in ("" for its home) and reports
    /// what it showed.
    pub debug_window: Option<String>,
    /// Debug runs with `debug_window`: the window then opens Settings as its button does, and Settings reports instead.
    pub debug_settings: bool,
    /// Debug runs with `debug_window`: after its report the window copies its selected result, as Ctrl+C does.
    pub debug_copy: bool,
    /// A desktop shortcut's command (hotkey.rs): show or hide the panel of the DigUp already running, or start DigUp
    /// with the panel up.
    pub toggle: bool,
    /// Started at login (the autostart entry says so): DigUp waits in the tray. Opened by hand, it shows its window.
    pub at_login: bool,
    /// Debug runs: check for updates at once (in a dev run too), once.
    pub debug_update_check: bool,
    /// Debug runs with `debug_update_check`: install the update found without asking.
    pub debug_update_install: bool,
}

impl Options {
    pub fn from_args() -> Result<Options, String> {
        Options::parse(std::env::args().skip(1), Os::current(), &Env::current())
    }

    /// The arguments (without the program's name) on this system (`os`, `env`): where its data is comes from them.
    pub fn parse(args: impl IntoIterator<Item = String>, os: Os, env: &Env) -> Result<Options, String> {
        let mut index: Option<PathBuf> = None;
        let mut models: Option<PathBuf> = None;
        let mut options = Options {
            helper: default_helper(),
            engine: default_engine(),
            pdfium: default_pdfium(),
            index: PathBuf::new(),
            index_given: false,
            models: Models { folder: PathBuf::new(), borrowed: false },
            own_models: PathBuf::new(),
            digup_models: None,
            roots: Vec::new(),
            code_roots: Vec::new(),
            hotkey: None,
            settings: None,
            offered: None,
            offered_code: None,
            debug_setup: false,
            debug_query: None,
            debug_quit: false,
            debug_show: false,
            debug_window: None,
            debug_settings: false,
            debug_copy: false,
            toggle: false,
            at_login: false,
            debug_update_check: false,
            debug_update_install: false,
        };
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--helper" => options.helper = value()?.into(),
                "--engine" => options.engine = value()?.into(),
                "--pdfium" => options.pdfium = value()?.into(),
                "--index" => index = Some(value()?.into()),
                "--models" => models = Some(value()?.into()),
                // Separated as PATH is: ":" here, ";" on Windows.
                "--roots" => options.roots = std::env::split_paths(&value()?).collect(),
                "--code-roots" => options.code_roots = std::env::split_paths(&value()?).collect(),
                "--hotkey" => options.hotkey = Some(value()?),
                "--settings" => options.settings = Some(value()?.into()),
                "--offer" => options.offered = Some(std::env::split_paths(&value()?).collect()),
                "--offer-code" => options.offered_code = Some(std::env::split_paths(&value()?).collect()),
                "--debug-setup" => options.debug_setup = true,
                "--debug-query" => options.debug_query = Some(value()?),
                "--debug-quit" => options.debug_quit = true,
                "--debug-show" => options.debug_show = true,
                "--debug-window" => options.debug_window = Some(value()?),
                "--debug-settings" => options.debug_settings = true,
                "--debug-copy" => options.debug_copy = true,
                "--toggle" => options.toggle = true,
                "--at-login" => options.at_login = true,
                "--debug-update-check" => options.debug_update_check = true,
                "--debug-update-install" => options.debug_update_install = true,
                _ => return Err(format!("unknown argument {arg}")),
            }
        }
        options.index_given = index.is_some();
        // The helper is always told which index: with none given and no home to put one in, the shell doesn't start (the
        // helper's own default is DigUp's).
        options.index = match index {
            Some(index) => index,
            None => places::default_index(os, env)
                .ok_or("can't tell where the index goes: pass --index, or set HOME (LOCALAPPDATA on Windows)")?,
        };
        options.models = match models {
            Some(folder) => {
                options.own_models = folder.clone();
                Models { folder, borrowed: false }
            }
            None => {
                let ours = places::data_folder(os, env).map(|data| data.join("Models"));
                let ours = ours.ok_or("can't tell where the model goes: pass --models, or set HOME")?;
                options.own_models = ours.clone();
                let digup = places::digup_folder(os, env).map(|data| data.join("Models"));
                options.digup_models = digup.clone();
                places::choose_models(None, &ours, digup.as_deref())
            }
        };
        Ok(options)
    }

    /// Where the helpers' and the shell's logs go: beside the index when one was asked for (a run on scratch data leaves
    /// nothing in the app's real log folder), else `default`, the system's place for this app's logs.
    pub fn logs(&self, default: PathBuf) -> PathBuf {
        if self.index_given { self.index.join("logs") } else { default }
    }

    /// A dev run: its own index, folders or settings file. It leaves alone what an installed app keeps outside its
    /// settings (the entry that opens it at login, GNOME's shortcut), which would otherwise point at the dev build.
    pub fn dev_run(&self) -> bool {
        self.index_given || !self.roots.is_empty() || self.settings.is_some()
    }
}

/// The helper in the `helper` folder beside this program (Windows: "DigUp.exe" and "digup.exe" can't share a folder),
/// or where the Linux packages put it (lib/DigUp/helper beside their bin folder), else beside this program.
fn default_helper() -> PathBuf {
    let name = if cfg!(windows) { "digup.exe" } else { "digup" };
    let Some(folder) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) else {
        return PathBuf::from(name);
    };
    [folder.join("helper").join(name), folder.join("../lib/DigUp/helper").join(name)]
        .into_iter()
        .find(|helper| helper.is_file())
        .unwrap_or_else(|| folder.join(name))
}

/// The Rust engine's program: where the helper is looked for, else where a dev build leaves it
/// (`rust/target/release`, found by walking up from this program until a folder holds it).
fn default_engine() -> PathBuf {
    let name = if cfg!(windows) { "search-anything-engine.exe" } else { "search-anything-engine" };
    let Some(folder) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) else {
        return PathBuf::from(name);
    };
    let installed = [folder.join("helper").join(name), folder.join("../lib/DigUp/helper").join(name), folder.join(name)];
    if let Some(found) = installed.iter().find(|engine| engine.is_file()) {
        return found.clone();
    }
    // A dev run: shell/src-tauri/target/<profile>/digup-shell, and rust/target/release/<engine> beside the shell's.
    folder.ancestors().take(6).map(|up| up.join("rust/target/release").join(name)).find(|engine| engine.is_file())
        .unwrap_or_else(|| folder.join(name))
}

/// Where PDFium is: the Mac app's `Contents/Frameworks` (this program is in `Contents/MacOS`), the folder of the helpers
/// where the Linux and Windows packages put it, else a dev build's `Vendor/pdfium/lib`, found by walking up from this
/// program. When it is nowhere the app's folder is named anyway: the engine then says PDFium isn't there, and a PDF waits.
fn default_pdfium() -> PathBuf {
    let name = pdfium_file_name();
    let Some(folder) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) else {
        return PathBuf::from("Frameworks");
    };
    let installed = [folder.join("../Frameworks"), folder.join("helper"), folder.join("../lib/DigUp/helper"), folder.clone()];
    if let Some(found) = installed.iter().find(|dir| dir.join(name).is_file()) {
        return found.clone();
    }
    folder.ancestors().take(6).map(|up| up.join("Vendor/pdfium/lib")).find(|dir| dir.join(name).is_file())
        .unwrap_or_else(|| folder.join("../Frameworks"))
}

fn pdfium_file_name() -> &'static str {
    if cfg!(windows) { "pdfium.dll" } else if cfg!(target_os = "macos") { "libpdfium.dylib" } else { "libpdfium.so" }
}

/// The folder the Rust engine's indexes are in: below the app's own index folder, never beside it, so that no file is
/// in both engines' hands.
pub fn text_index(index: &std::path::Path) -> PathBuf {
    index.join("text")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_engine_may_be_named_and_has_a_program_of_its_own_by_default() {
        let options = parse(Os::Mac, &["--engine", "/x/engine"]).unwrap();
        assert_eq!(options.engine, PathBuf::from("/x/engine"));
        assert_ne!(parse(Os::Mac, &[]).unwrap().engine, parse(Os::Mac, &[]).unwrap().helper);
    }

    #[test]
    fn pdfium_may_be_named_and_the_default_names_a_folder_either_way() {
        assert_eq!(parse(Os::Mac, &["--pdfium", "/x/lib"]).unwrap().pdfium, PathBuf::from("/x/lib"));
        assert!(!parse(Os::Mac, &[]).unwrap().pdfium.as_os_str().is_empty());
    }

    #[test]
    fn the_engines_indexes_are_below_the_apps_index_folder() {
        assert_eq!(text_index(Path::new("/i")), PathBuf::from("/i/text"));
    }

    fn env() -> Env {
        Env { home: Some("/home/me".into()), local_app_data: Some(r"C:\Users\me\AppData\Local".into()), xdg_data_home: None }
    }

    fn parse(os: Os, args: &[&str]) -> Result<Options, String> {
        Options::parse(args.iter().map(|arg| arg.to_string()), os, &env())
    }

    #[test]
    fn with_no_arguments_a_mac_uses_its_own_index() {
        let options = parse(Os::Mac, &[]).unwrap();
        assert_eq!(options.index, PathBuf::from("/home/me/Library/Application Support/RayDex/index.noindex"));
        assert!(!options.index_given);
    }

    #[test]
    fn with_no_arguments_windows_and_linux_use_their_own_index() {
        assert_eq!(parse(Os::Windows, &[]).unwrap().index,
                   Path::new(r"C:\Users\me\AppData\Local").join("RayDex").join("index"));
        assert_eq!(parse(Os::Linux, &[]).unwrap().index, PathBuf::from("/home/me/.local/share/raydex/index"));
    }

    #[test]
    fn the_index_asked_for_is_used_and_marks_a_dev_run() {
        let options = parse(Os::Mac, &["--index", ".dev/x"]).unwrap();
        assert_eq!(options.index, PathBuf::from(".dev/x"));
        assert!(options.index_given && options.dev_run());
    }

    #[test]
    fn roots_and_settings_alone_also_mark_a_dev_run_and_nothing_else_does() {
        assert!(parse(Os::Mac, &["--roots", "/a"]).unwrap().dev_run());
        assert!(parse(Os::Mac, &["--settings", "/s.json"]).unwrap().dev_run());
        assert!(!parse(Os::Mac, &[]).unwrap().dev_run());
        assert!(!parse(Os::Mac, &["--hotkey", "Alt+X", "--at-login"]).unwrap().dev_run());
    }

    #[test]
    fn without_a_home_there_is_no_default_and_no_start() {
        let none = Env::default();
        assert!(Options::parse(Vec::new(), Os::Mac, &none).is_err());
        assert!(Options::parse(["--index".to_string(), "i".to_string()], Os::Mac, &none).is_err(), "the model has no place either");
        assert!(Options::parse(["--index", "i", "--models", "m"].map(String::from), Os::Mac, &none).is_ok());
    }

    #[test]
    fn models_given_are_used_as_they_are() {
        let options = parse(Os::Linux, &["--models", "/m"]).unwrap();
        assert_eq!(options.models, Models { folder: "/m".into(), borrowed: false });
        assert_eq!(options.own_models, PathBuf::from("/m"));
    }

    #[test]
    fn the_models_folder_is_ours_when_digups_is_not_there() {
        let options = parse(Os::Linux, &[]).unwrap();
        assert_eq!(options.models.folder, PathBuf::from("/home/me/.local/share/raydex/Models"));
        assert_eq!(options.own_models, options.models.folder);
    }

    #[test]
    fn a_run_with_its_own_index_keeps_its_logs_beside_it_and_others_in_the_apps_place() {
        let apps = PathBuf::from("/home/me/Library/Logs/app");
        assert_eq!(parse(Os::Mac, &["--index", ".dev/x"]).unwrap().logs(apps.clone()), PathBuf::from(".dev/x/logs"));
        assert_eq!(parse(Os::Mac, &[]).unwrap().logs(apps.clone()), apps);
    }
}
