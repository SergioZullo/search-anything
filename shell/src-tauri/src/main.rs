// DigUp's shell for Windows and Linux (tried out on the Mac first): the tray icon, the hotkey, the search panel, the
// window, and the setup and settings windows. The work is DigUp's helper, `digup`, run as processes speaking JSON lines
// (helper.rs): `search-service` answers the panel and the window, `index-service` keeps the index current,
// `download-model` fetches the model, `estimate` sizes up folders. The Mac app (Sources/DigUpApp) is the reference for
// behavior.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// A guard in an `if let` or `match` scrutinee lives to the end of the whole statement, so a lock taken there is held across
// its body (a lock held for a slow stop, or asked for again in it, freezes the program). Take the value out first (locks.rs).
#![deny(clippy::significant_drop_in_scrutinee)]

mod access;
mod clipboard;
mod coalesce;
mod editors;
mod engines;
mod helper;
mod hotkey;
mod hours;
mod launch;
mod locks;
mod mac;
mod merge;
mod model_choices;
mod models;
mod moments;
mod options;
mod places;
mod preview;
mod preview_worker;
mod razor;
mod searchers;
mod settings;
mod status;
mod tray_icon;
mod updates;
mod watcher;
mod wayland;

use engines::{Engine, Turn, Turns};
use helper::{Helper, IndexService, Launch, SearchService};
use searchers::{Folders, Searchers};
use hotkey::Method;
use locks::Ordered;
use options::{Options, DEFAULT_HOTKEY};
use serde_json::{json, Value};
use settings::Settings;
use status::Status;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::menu::{IsMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
use watcher::FolderWatcher;

const PANEL_WIDTH: f64 = 780.0;
/// The panel's window, under one name or the other: made anew when the person turns centering on or off.
const PANEL: &str = "panel";
const CENTERED_PANEL: &str = "panel-centered";
const FIELD_HEIGHT: f64 = 56.0;
/// The window's label.
const WINDOW: &str = "main";

/// One start of the descriptions' model download: its own stop flag and number. A new download gets new ones and leaves the
/// old flag as it is (set, if the old download was stopped), so a download that was let go still hears its stop and never
/// takes the new one's place.
#[derive(Clone, Default)]
struct DownloadRun {
    stop: Arc<AtomicBool>,
    generation: u64,
}

impl DownloadRun {
    /// The run that starts now (this one is kept in `self`).
    fn begin(&mut self) -> DownloadRun {
        self.generation += 1;
        self.stop = Arc::new(AtomicBool::new(false));
        self.clone()
    }
}

/// What the commands and events share. Its locks have an order, which locks.rs writes down and, in a debug build, checks:
/// `run_lock`, `save_lock`, `turns`, `status`, `settings`, then the rest, and none of them is held while the main thread
/// is waited for (a menu item, the tray icon, a window's size).
struct Shell {
    options: Options,
    settings: Ordered<Settings>,
    settings_path: PathBuf,
    /// One save at a time, in the order the changes were made (`update_settings`).
    save_lock: Ordered<()>,
    /// How the panel's shortcut reaches DigUp on this desktop (hotkey.rs).
    shortcut: Method,
    /// The desktop places windows itself (GTK on Wayland), so the panel sits where it puts it unless the person has it
    /// centered (Settings): its window then fills the screen and the page places the panel (wayland.rs).
    wayland: bool,
    /// The panel's window now: PANEL, or CENTERED_PANEL when it fills the screen.
    panel_label: Ordered<&'static str>,
    /// The two searchers behind one `ask` (searchers.rs).
    searchers: Searchers,
    /// The two indexing helpers: the Swift engine's (documents and media) and the Rust engine's (code and plain text).
    swift_index: IndexService,
    rust_index: IndexService,
    /// Whose turn it is to index: never both at once (engines.rs).
    turns: Ordered<Turns>,
    /// One start of indexing at a time: working out what the Swift engine has to read walks folders.
    run_lock: Ordered<()>,
    /// What the Swift engine would be started with, once the Rust engine has said idle.
    swift_launch_ready: Ordered<Option<Launch>>,
    /// Files the Swift engine's index holds, as its events say: its searcher isn't started while there are none.
    swift_files: Arc<AtomicU64>,
    /// When the Rust engine's indexing process died lately (not by its own exits, which its supervisor answers).
    rust_crashes: Ordered<Vec<Instant>>,
    /// A count of what the filters keep that is running (a newer one, or 30 seconds, ends it).
    count_cancel: Ordered<Option<Arc<AtomicBool>>>,
    /// The Rust engine's program is missing, and that was said.
    engine_said: AtomicBool,
    /// The search model's two halves are fetched by one thread, in order, with the downloader the descriptions' model uses
    /// (models.rs). Its stop flag and generation, the thread, and where it is.
    search_run: Ordered<DownloadRun>,
    search_thread: Ordered<Option<std::thread::JoinHandle<()>>>,
    /// One start of the search model's download at a time (`start_search_download`).
    search_start: Ordered<()>,
    /// DigUp's Models folder is being looked at for model files to take into ours (`adopt_digups_models`): no download starts
    /// yet, so that nothing is fetched that is already on this computer.
    adopting: AtomicBool,
    /// Set at quit: the check and the copy of an adoption stop between their pieces (`stop_helpers`).
    adopt_stop: AtomicBool,
    search_progress: Ordered<model_choices::SearchProgress>,
    /// A download is running (either): the next waits for it, so that there is one at a time (models::Turn).
    download_busy: AtomicBool,
    /// The descriptions' model (purpose_model.rs): {"state": "none|downloading|ready|failed", …}, and the stop flag of a
    /// download that is running.
    purpose_model: Ordered<Value>,
    purpose_run: Ordered<DownloadRun>,
    /// The thread that downloads it, while one does (ended and waited for when the program quits or the level goes off).
    purpose_thread: Ordered<Option<std::thread::JoinHandle<()>>>,
    /// Held while "does anyone want the model?" is asked and answered by fetching or discarding it, so that the two don't
    /// interleave (a fetch decided on the old answer after a discard decided on the new one).
    purpose_decide: Ordered<()>,
    /// The model for the setup window and the tray: {"state": "checking|downloading|waiting|ready|failed", …}.
    model_state: Ordered<Value>,
    /// What indexing is doing, from the index helper's events (status.rs).
    status: Ordered<Status>,
    watcher: Ordered<Option<FolderWatcher>>,
    /// The Rust engine's watchers: plain text in the main folders, and code.
    rust_main_watcher: Ordered<Option<FolderWatcher>>,
    /// Code search's folders, watched apart: their changes reach the code index a minute after the code goes quiet.
    code_watcher: Ordered<Option<FolderWatcher>>,
    /// The tray menu's first line (what's going on), Index Now, and Pause or Resume Indexing.
    status_item: Ordered<Option<MenuItem<Wry>>>,
    index_item: Ordered<Option<MenuItem<Wry>>>,
    pause_item: Ordered<Option<MenuItem<Wry>>>,
    /// The tray's menu, and the waiting update's line in it with a line under it (while one waits).
    tray_menu: Ordered<Option<Menu<Wry>>>,
    update_item: Ordered<Option<(MenuItem<Wry>, PredefinedMenuItem<Wry>)>>,
    /// In-app updates (updates.rs).
    updates: updates::Updates,
    /// What the tray icon shows now (tray_icon.rs): redrawn only when that changes.
    tray_look: Ordered<Option<tray_icon::Look>>,
    /// Whether something draws the tray icon (Linux: a StatusNotifier host on the bus), and when that was last asked.
    #[allow(dead_code)]
    tray_host: Ordered<Option<(bool, std::time::Instant)>>,
    /// When the search service last reloaded the index (while indexing, at most every few seconds).
    reloaded: Ordered<Instant>,
    /// When the tray and the pages were last refreshed for an indexed file, and whether one is owed (coalesce.rs).
    change_gate: Ordered<coalesce::Gate>,
    /// When the index helper's watchdog ended it lately (on a file whose reading ran away).
    watchdog_stops: Ordered<Vec<Instant>>,
    /// The window's size inside its frame, as its page last reported it (GTK's own counts its title bar and shadow).
    window_inner: Ordered<Option<(f64, f64)>>,
    /// A search the panel hands the window (its query, and the kind of results to show): taken when the window opens.
    window_search: Ordered<Option<(String, Option<String>)>>,
    /// Debug runs with setup: the panel's query waits until the first index is in.
    debug_query_sent: AtomicBool,
    /// Quit was chosen: no helper starts again (an index event arriving meanwhile would start the search service).
    quitting: AtomicBool,
    /// The speed check is running (`measure_then_index`): indexing waits for it, so that the two don't share the
    /// processor.
    measuring: AtomicBool,
    /// Folder estimates running (setup's list): the speed check waits for them, for the same reason.
    estimating: AtomicUsize,
    /// A folder was taken out: the next index helper drops its files from the index (`--prune`).
    prune: AtomicBool,
    logs: PathBuf,
}

impl Shell {
    /// The folders searched: the launch arguments' in dev runs, else the settings'.
    fn folders(&self) -> Vec<String> {
        if !self.options.roots.is_empty() {
            return self.options.roots.iter().map(|root| root.display().to_string()).collect();
        }
        self.settings.lock().unwrap().folders.clone()
    }

    /// Code search's folders: the launch arguments' in dev runs, else the settings'.
    fn code_folders(&self) -> Vec<String> {
        code_folders_of(&self.options, &self.settings)
    }

    /// Like `update_settings`; the closure also says whether it changed anything, and if not nothing is written.
    fn update_settings_if_changed<R>(&self, change: impl FnOnce(&mut Settings) -> Result<(R, bool), String>) -> Result<R, String> {
        update_settings_if_changed_in(&self.save_lock, &self.settings, &self.settings_path, change)
    }

    /// Changes the settings and writes them: the one way the settings are saved (a test reads the sources for any other).
    /// See `update_settings_in`.
    fn update_settings<R>(&self, change: impl FnOnce(&mut Settings) -> Result<R, String>) -> Result<R, String> {
        update_settings_in(&self.save_lock, &self.settings, &self.settings_path, change)
    }

    fn is_set_up(&self) -> bool {
        !self.options.roots.is_empty() || self.settings.lock().unwrap().set_up
    }

    fn hotkey(&self) -> String {
        let chosen = self.settings.lock().unwrap().hotkey.clone();
        self.options.hotkey.clone().unwrap_or(if chosen.is_empty() { DEFAULT_HOTKEY.to_string() } else { chosen })
    }

    /// The shortcut as people read it: the desktop's, once DigUp's is there (it may have been changed there).
    fn hotkey_text(&self) -> String {
        #[cfg(target_os = "linux")]
        match self.shortcut {
            Method::Gnome => {
                if let Some(binding) = hotkey::gnome::binding() {
                    return hotkey::gnome::shown(&binding);
                }
            }
            Method::Kde => {
                if let Some(key) = hotkey::kde::current() {
                    return key;
                }
            }
            _ => {}
        }
        shortcut_text(&self.hotkey())
    }

    /// The descriptions' model as the window shows it. A file in the models folder that is whole counts as ready.
    fn purpose_model_state(&self) -> Value {
        let state = self.purpose_model.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if state["state"] == "none" && models::present(&self.options.own_models, models::purpose()).is_some() {
            return json!({"state": "ready"});
        }
        state
    }

    /// The model file when it is whole and is the pinned one (its SHA-256 is checked once for the file as it is). A file of the
    /// right size that isn't it is said, so that the page shows it, and is not handed to the engine.
    fn verified_purpose_model(&self) -> Option<PathBuf> {
        // The descriptions' model is kept in the app's own folder, even when the search model is DigUp's (only read), or used
        // in place from DigUp's when that is where an earlier version put it.
        let folder = &self.options.own_models;
        models::present(folder, models::purpose())?;
        // Not stoppable: this is called off the page's thread, as `verified` was.
        let (found, why) = match models::verify(folder, models::purpose(), &AtomicBool::new(false)) {
            models::Check::Good(file) => (Some(file), String::new()),
            models::Check::NotTheModel => (None, "the file in the models folder isn't the model this version uses".to_string()),
            models::Check::Unreadable(reason) => (None, format!("the model in the models folder can't be read: {reason}")),
            models::Check::Stopped => (None, "the model in the models folder wasn't checked".to_string()),
        };
        if found.is_none() {
            *self.purpose_model.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = json!({"state": "failed", "why": why});
        }
        found
    }

    /// The helper's command lines (helper.rs): every one carries `--index` and the model's folder.
    fn helper(&self) -> Helper {
        // The setting first: asked for in the same statement, `used_models` would wait for the lock this one holds.
        let processor_only = self.settings.lock().unwrap().processor_only;
        Helper::new(&self.options, processor_only).in_models(self.used_models())
    }

    /// `run` is the newest download of its kind (older ones, let go when the wait for them ran out, say nothing).
    fn is_newest(&self, current: &Ordered<DownloadRun>, run: &DownloadRun) -> bool {
        current.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation == run.generation
    }

    /// Which downloads are wanted, as the choices, the files and what needs the descriptions' model say now.
    fn model_wants(&self) -> model_choices::Wants {
        wants_now(&self.settings, &self.options)
    }

    /// The folder the helpers are told to read models from: the models folder, or while the search model is off an empty
    /// place, because the engines find a model only by its file there and the file is kept (DECISIONS 17).
    fn used_models(&self) -> PathBuf {
        used_models_folder(self.model_wants(), &self.options.own_models)
    }

    /// The Rust engine's filters and limits are files beside the settings (never in the index folder).
    fn config_files(&self) -> (PathBuf, PathBuf) {
        let folder = self.settings_path.parent().map(Path::to_path_buf).unwrap_or_default();
        (folder.join("engine-config.json"), folder.join("engine-limits.json"))
    }

    /// `index-service` of the Rust engine for the folders and filters as they are now: its config and limits are written
    /// first, whole and atomically, and a running one is told apart by their contents (`Launch::stamp`). `Err` says why it
    /// can't start.
    fn rust_launch(&self, prune: bool) -> Result<Launch, String> {
        if !self.options.engine.is_file() {
            return Err(format!("the engine for code and text files isn't there ({})", self.options.engine.display()));
        }
        let settings = self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let wants = self.model_wants();
        // The descriptions' switches are given as they are, and with the model off none is handed over: the engine then waits
        // for it and keeps what it wrote (given the levels off it would delete the descriptions, model_choices.rs).
        let mut engine_config = engines::rust_config(&settings, &self.folders(), &self.code_folders());
        // Only a whole model is handed over: a part that is still arriving is not a model. And only a wanted one.
        engine_config.purpose_model = if wants.purpose { self.verified_purpose_model() } else { None };
        let config = serde_json::to_vec_pretty(&engine_config).map_err(|error| error.to_string())?;
        let limits = serde_json::to_vec_pretty(&engines::rust_limits(&settings)).map_err(|error| error.to_string())?;
        let (config_file, limits_file) = self.config_files();
        for (file, bytes) in [(&config_file, &config), (&limits_file, &limits)] {
            if std::fs::read(file).ok().as_deref() != Some(bytes.as_slice()) {
                engines::write_atomic(file, bytes).map_err(|error| format!("can't write {}: {error}", file.display()))?;
            }
        }
        let args = engines::rust_index_arguments(&config_file, &limits_file, prune);
        // Its supervisor puts the real work under `taskpolicy` itself.
        let models = self.used_models();
        let mut launch = Helper::for_engine(&self.options, Engine::Rust, settings.processor_only)
            .in_models(models.clone())
            .launch(args, self.logs.join("engine-index.log"), false);
        // The folder it reads models from is part of what a running one is told apart by: the same arguments with the search
        // model switched off or on again are different work.
        launch.stamp = format!("{}\n{}\n{}", String::from_utf8_lossy(&config), String::from_utf8_lossy(&limits), models.display());
        Ok(launch)
    }

    /// `index-service` of the Swift engine: the main folders, with what is left out and what the Rust engine owns. None when
    /// no file in them could be the Swift engine's (it isn't started then), or there are no main folders.
    fn swift_launch(&self, prune: bool) -> Option<Launch> {
        let main = self.folders();
        if main.is_empty() {
            return None;
        }
        let settings = self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let lines = engines::ignore_lines(&settings);
        let roots: Vec<PathBuf> = main.iter().map(PathBuf::from).collect();
        if !engines::swift_could_have_files(&lines, &roots, engines::Owners::of(&settings)) {
            return None;
        }
        let listed = engines::left_out_folders(&lines, &roots);
        let args = engines::swift_index_arguments(&settings, &main, prune, &listed);
        Some(Helper::new(&self.options, settings.processor_only).in_models(self.used_models()).launch(args, self.logs.join("index.log"), true).at_utility())
    }

    /// Where the code index is (deleted when code search is turned off).
    fn code_index_files(&self) -> Vec<PathBuf> {
        vec![options::text_index(&self.options.index).join("code")]
    }


    /// The panel sits centered in a window that fills the screen (Settings, on Wayland only).
    fn centers_panel(&self) -> bool {
        self.wayland && self.settings.lock().unwrap().center_panel
    }

    /// A dev run: its own index, folders or settings file. It leaves alone what an installed app keeps outside its
    /// settings (the entry that opens it at login, GNOME's shortcut), which would otherwise point at the dev build.
    fn dev_run(&self) -> bool {
        self.options.dev_run()
    }

    /// The app may open at login (on a Mac too: its login item is its own): not in a dev run.
    fn opens_at_login(&self) -> bool {
        !self.dev_run()
    }

    /// What the pages show about indexing and the model (status.rs).
    fn snapshot(&self) -> Value {
        let model = self.model_state.lock().unwrap().clone();
        let mut snapshot = self.status.lock().unwrap().snapshot(!self.folders().is_empty(), &model);
        snapshot["hasCode"] = json!(!self.code_folders().is_empty());
        snapshot["update"] = self.updates.snapshot();
        snapshot["updatesHere"] = json!(self.updates.here());
        snapshot
    }
}

/// What the searchers search, from the settings (or the launch arguments' folders in dev runs).
fn search_folders(shell: &Shell) -> Folders {
    let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    Folders {
        roots: shell.folders(),
        skipped: settings.skipped.clone(),
        types: settings.skip_types.clone(),
        code_roots: shell.code_folders(),
        code_skipped: settings.code_skipped.clone(),
        ignore: engines::ignore_lines(&settings),
        documents: settings.documents_engine,
        pdf: settings.pdf_engine,
        purpose: purpose_on(&settings, &shell.code_folders()) && shell.model_wants().purpose,
    }
}

/// Changes the settings and writes them. The lock on the settings is held for the change only: the file is written from a
/// copy, after it is let go, so that a slow disk doesn't hold up everything that reads a setting. Saves wait for each
/// other (`save_lock`, which `Settings::save`'s one temporary file needs), so that the file always ends as the last change
/// left it. If the change fails nothing is written.
fn update_settings_in<R>(
    save_lock: &Ordered<()>, settings: &Ordered<Settings>, path: &Path, change: impl FnOnce(&mut Settings) -> Result<R, String>,
) -> Result<R, String> {
    update_settings_if_changed_in(save_lock, settings, path, |settings| Ok((change(settings)?, true)))
}

/// `update_settings_in` for a change that may turn out to be none: the closure also says whether it changed anything, and
/// when it didn't the file is not written (still under `save_lock`, so it can't overtake a save in progress).
fn update_settings_if_changed_in<R>(
    save_lock: &Ordered<()>, settings: &Ordered<Settings>, path: &Path,
    change: impl FnOnce(&mut Settings) -> Result<(R, bool), String>,
) -> Result<R, String> {
    let _saving = save_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // The change is made to a copy, which is saved first and takes the place of the settings only if that worked: a save that
    // fails leaves the settings in memory as they were, matching the file.
    let (done, copy) = {
        let mut copy = settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let (done, changed) = change(&mut copy)?;
        (done, changed.then_some(copy))
    };
    if let Some(copy) = copy {
        copy.save(path).map_err(|error| format!("can't save the settings: {error}"))?;
        *settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = copy;
    }
    Ok(done)
}

/// Code search's folders: the launch arguments' in dev runs, else the settings'.
fn code_folders_of(options: &Options, settings: &Ordered<Settings>) -> Vec<String> {
    if !options.code_roots.is_empty() {
        return options.code_roots.iter().map(|root| root.display().to_string()).collect();
    }
    settings.lock().unwrap().code_folders.clone()
}

/// Whether the descriptions' model is wanted, as the choices, the files and the settings are now: chosen in Settings → Models,
/// or needed by a code folder's descriptions or the documents' (`describeDocuments`), and never without the text half it
/// needs. One file serves both uses, so the download ends only when neither wants it.
fn purpose_wanted(settings: &Ordered<Settings>, options: &Options) -> bool {
    wants_now(settings, options).purpose
}

/// What is on disk of each model, whole (by size).
fn on_disk(folder: &Path) -> model_choices::OnDisk {
    let has = |id| models::present(folder, models::pin(id)).is_some();
    model_choices::OnDisk { text: has(models::Id::Text), media: has(models::Id::Media), purpose: has(models::Id::Purpose) }
}

/// What is on disk of each model, in the app's own models folder.
fn on_disk_in(options: &Options) -> model_choices::OnDisk {
    let search = on_disk(&options.own_models);
    model_choices::OnDisk { purpose: models::present(&options.own_models, models::purpose()).is_some(), ..search }
}

/// Something that needs the descriptions' model is switched on (the documents', or a code folder's method descriptions).
fn dependents_want_purpose_now(shell: &Shell) -> bool {
    model_choices::dependents_want_purpose(&shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Which downloads are wanted, as the settings and the files say. The files are looked at after the settings are let go.
fn wants_now(settings: &Ordered<Settings>, options: &Options) -> model_choices::Wants {
    let (choices, dependents) = {
        let settings = settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (settings.models, model_choices::dependents_want_purpose(&settings))
    };
    model_choices::wants(&choices, on_disk_in(options), dependents)
}

/// The name of a folder that is never made. With the search model switched off the helpers are told to look for models there:
/// the model files stay where they are, untouched, and no engine finds one.
const NOT_IN_USE: &str = "not-in-use";

/// The folder the helpers are told to read models from.
fn used_models_folder(wants: model_choices::Wants, folder: &Path) -> PathBuf {
    if wants.text { folder.to_path_buf() } else { folder.join(NOT_IN_USE) }
}

/// Some code folder has descriptions on (with the structure level on, which they need): searches then ask for the re-rank.
fn purpose_on(settings: &Settings, code_folders: &[String]) -> bool {
    code_folders.iter().any(|folder| settings.code_enhance.get(folder).is_some_and(|on| on.structure && on.purpose))
}

// MARK: Commands

/// The panel's and the window's questions for `search-service`.
#[tauri::command]
async fn ask(shell: State<'_, Arc<Shell>>, request: Value) -> Result<Value, String> {
    let op = request.get("op").and_then(Value::as_str).unwrap_or_default();
    if !["search", "embed_ahead", "text", "render", "prewarm", "status", "summaries", "purpose_count"].contains(&op) {
        return Err(format!("not a question the panel asks: {op}"));
    }
    shell.searchers.ask(request).await
}

/// What indexing these folders would take, one answer per folder (`digup estimate --json`): files by kind, the first
/// pass's seconds, the rest of long files, subfolders. For setup.
#[tauri::command]
async fn estimate(shell: State<'_, Arc<Shell>>, folders: Vec<String>, code: Option<bool>) -> Result<Vec<Value>, String> {
    let helper = shell.helper();
    // Code folders: what the code index would read in them (its time and size, repository by repository).
    let code = if code == Some(true) { vec!["--code".to_string()] } else { Vec::new() };
    shell.estimating.fetch_add(1, Ordering::SeqCst);
    let answers = tauri::async_runtime::spawn_blocking(move || {
        // With --index (added by the helper's command line): the index's costs.json, what indexing costs on this
        // computer, once it has indexed enough.
        let mut command = helper.command(["estimate".to_string()].into_iter().chain(folders).chain(code).chain(["--json".to_string()]).collect());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = command.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn()
            .map_err(|error| format!("can't run {}: {error}", helper.program().display()))?;
        helper::adopt(&child);
        let output = child.wait_with_output().map_err(|error| format!("can't run {}: {error}", helper.program().display()))?;
        Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
    })
    .await;
    shell.estimating.fetch_sub(1, Ordering::SeqCst);
    answers.map_err(|error| error.to_string())?
}

/// Whether each of these folders can be read now (`access.rs`), for Settings and setup: the system refusing is told apart
/// from a folder that is gone. Only folders the person chose or added are passed in (a protected folder that nobody picked
/// would make macOS ask for it).
#[tauri::command]
async fn folders_access(folders: Vec<String>) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || access::report(&folders)).await.map_err(|error| error.to_string())
}

/// Opens the System Settings pane that lets this folder be read (Files & Folders, or Full Disk Access).
#[tauri::command]
fn open_privacy_settings(app: AppHandle, folder: String) -> Result<(), String> {
    let pane = access::pane_for(&folder).ok_or("This computer has no privacy setting to open for a folder.")?;
    launch::open_url(&app, pane)
}

/// What the setup window starts from: the folders it offers (none, unless a dev run gives some), the hotkey, the model,
/// the folders already chosen. The person adds every folder with the picker, so macOS never asks for one nobody picked.
#[tauri::command]
fn setup_info(shell: State<'_, Arc<Shell>>) -> Value {
    let offered: Vec<PathBuf> = shell.options.offered.clone().unwrap_or_default();
    // One lock at a time (code_folders takes the settings' lock too).
    let code_folders = shell.code_folders();
    let code_skipped = shell.settings.lock().unwrap().code_skipped.clone();
    json!({
        "offered": offered.iter().map(|folder| folder.display().to_string()).collect::<Vec<_>>(),
        "chosen": shell.folders(),
        "skipped": shell.settings.lock().unwrap().skipped.clone(),
        // Code folders are added in Settings, never suggested at first launch, so none are offered here unless a dev
        // run gives some.
        "codeOffered": if shell.is_set_up() { Vec::new() } else { offered_code(&shell) },
        "saved": saved_code_json(code_folders, code_skipped),
        "setUp": shell.is_set_up(),
        "hotkey": shell.hotkey_text(),
        "shortcut": {"method": shell.shortcut.name(), "command": hotkey::toggle_command()},
        "model": shell.model_state.lock().unwrap().clone(),
        "state": shell.snapshot(),
        "auto": shell.options.debug_setup,
    })
}

/// The folder picker's title: setup's "Add Code Folders…" button says so.
fn picker_title(code: bool) -> &'static str {
    if code { "Add Code Folders" } else { "Add Folders" }
}

/// The code folders already saved, for setup to start from (a first setup interrupted earlier keeps them: the code
/// folders it saves later replace the whole list).
fn saved_code_json(folders: Vec<String>, skipped: Vec<String>) -> Value {
    json!({"codeChosen": folders, "codeSkipped": skipped})
}

/// Folders chosen in the system's folder picker (none when it's cancelled).
#[tauri::command]
async fn pick_folders(app: AppHandle, code: Option<bool>) -> Vec<String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog().file().set_title(picker_title(code == Some(true))).pick_folders(move |folders| {
        let _ = sender.send(folders);
    });
    let picked = receiver.await.ok().flatten().unwrap_or_default();
    picked.into_iter().filter_map(|folder| folder.into_path().ok()).map(|path| path.display().to_string()).collect()
}

/// Setup's folders, kept on leaving its folders step (or on Save, choosing folders later): indexing starts on them at
/// once (once the model is in), while the rest of setup goes on, as on the Mac. `skipped`: folders inside them that
/// aren't searched.
#[tauri::command]
fn apply_setup_folders(app: AppHandle, shell: State<'_, Arc<Shell>>, folders: Vec<String>, skipped: Vec<String>)
    -> Result<(), String> {
    shell.update_settings(|settings| {
        settings.folders = folders;
        settings.skipped = skipped;
        Ok(())
    })?;
    apply_folders(&app);
    Ok(())
}

/// Setup's last step, Done (indexing has started already): the first time, DigUp opens at login from now on, gets its
/// shortcut on GNOME, and its window comes up.
#[tauri::command]
fn finish_setup(app: AppHandle, shell: State<'_, Arc<Shell>>) -> Result<(), String> {
    let first = !shell.is_set_up();
    if first {
        shell.update_settings(|settings| {
            settings.set_up = true;
            Ok(())
        })?;
    }
    // The first setup has DigUp open at login (it lives in the tray; Settings turns that off), as the Mac app does.
    if first && shell.opens_at_login() {
        if let Err(error) = app.autolaunch().enable() {
            eprintln!("digup-shell: can't open at login: {error}");
        }
        #[cfg(target_os = "linux")]
        repair_login_entry(&app);
    }
    // The first setup adds the shortcut to GNOME's settings; a later one (Choose Folders…) leaves it as the person has
    // it there.
    #[cfg(target_os = "linux")]
    if first && shell.shortcut == Method::Gnome && !shell.dev_run() {
        if let Err(error) = hotkey::gnome::bind(&shell.hotkey(), &hotkey::toggle_command()) {
            set_status(&app, &format!("The shortcut couldn't be added to GNOME's settings: {error}"));
        }
    }
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.close();
    }
    // The first time, the window comes up: searching starts there while indexing goes on.
    if first && !shell.options.debug_setup {
        later(&app, |app| {
            let _ = show_window(app);
        });
    }
    Ok(())
}

/// Opens a result in the app chosen for its type (Settings), else in its default app: at `page` (a PDF's, from 1) or at
/// `seconds` (a recording's or video's) when that app can be told where.
#[tauri::command]
fn open_path(app: AppHandle, shell: State<'_, Arc<Shell>>, path: String, page: Option<u32>, seconds: Option<f64>) -> Result<(), String> {
    hide_panel(app.clone());
    if open_in_chosen(&shell, &path, None, false) {
        return Ok(());
    }
    if (page.is_some() || seconds.is_some()) && moments::open_at(&path, page, seconds) {
        return Ok(());
    }
    launch::open(&app, &path)
}

/// Opens a code result at its line: in the app chosen for its type, else in the editor chosen in Settings (or the first
/// one installed), else in its default app. An app that has gone is passed over.
#[tauri::command]
fn open_code(app: AppHandle, shell: State<'_, Arc<Shell>>, path: String, line: u32) -> Result<(), String> {
    hide_panel(app.clone());
    if open_in_chosen(&shell, &path, Some(line.max(1)), true) {
        return Ok(());
    }
    launch::open(&app, &path)
}

/// Tries the choices for this file in order (editors::ways) until one starts; false when only the system's default is
/// left, which the caller opens.
fn open_in_chosen(shell: &Shell, path: &str, line: Option<u32>, code: bool) -> bool {
    let (choice, editor) = {
        let settings = shell.settings.lock().unwrap();
        (settings.open_with_for(path).map(str::to_owned), code.then(|| settings.code_editor.clone()))
    };
    for way in editors::ways(choice.as_deref(), editor.as_deref(), &editors::installed(), &editors::app_is_there,
                             &mac::bundle_for_id) {
        if way == editors::Way::System {
            break;
        }
        match editors::start(&way, path, line) {
            Ok(()) => return true,
            Err(error) => eprintln!("digup-shell: {way:?} didn't start: {error}"),
        }
    }
    false
}

/// The apps the system can open this file with, its default first (at most 30; none on Windows and Linux for now), and
/// after them the apps of ours that are offered for this type when installed (editors.rs `COMPANIONS`: EazyMD for
/// Markdown, text and csv), each once:
/// `[{"id": "com.apple.Preview", "name": "Preview", "path": "/System/Applications/Preview.app"}, …]`.
/// Off the main thread: the system is asked, and each app's bundle is read.
#[tauri::command]
async fn apps_for(path: String, code: Option<bool>) -> Result<Vec<mac::App>, String> {
    tauri::async_runtime::spawn_blocking(move || listed_apps(&path, code == Some(true))).await.map_err(|error| error.to_string())
}

/// What `apps_for` lists, and what `open_with` accepts: the system's apps, the companions offered for the type and, for a
/// code file, the code editors found.
fn listed_apps(path: &str, code: bool) -> Vec<mac::App> {
    let apps = editors::with_companions(mac::apps_for(Path::new(path)), path, &mac::bundle_for_id);
    if code { editors::with_editors(apps, &editors::installed()) } else { apps }
}

/// The app that has an action of its own for this file ("Open in EazyMD" for Markdown), when it's installed.
#[tauri::command]
async fn direct_app_for(path: String) -> Result<Option<mac::App>, String> {
    tauri::async_runtime::spawn_blocking(move || editors::direct_app(&path, &mac::bundle_for_id)).await.map_err(|error| error.to_string())
}

/// "Open With…": opens `path` in `app` (an id or a path from `apps_for`, or a code editor's id from Settings' list), at
/// `line` when it's an editor. An app that wasn't listed is refused, and so is a path that isn't absolute. When the app
/// won't start the file opens in the system's default instead.
#[tauri::command]
async fn open_with(handle: AppHandle, path: String, app: String, line: Option<u32>) -> Result<(), String> {
    if !Path::new(&path).is_absolute() {
        return Err("That file's path isn't complete.".to_string());
    }
    let (opening, file) = (handle.clone(), path.clone());
    let result = tauri::async_runtime::spawn_blocking(move || {
        let listed = listed_apps(&file, false);
        let target = editors::resolve_app(&app, &editors::installed(), &listed).ok_or_else(|| "That app can't open this file.".to_string())?;
        Ok::<_, String>(editors::open_target(&target, &file, line.map(|line| line.max(1))))
    })
    .await
    .map_err(|error| error.to_string())??;
    hide_panel(handle);
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            eprintln!("digup-shell: the app didn't start ({error}); opening in the default app");
            launch::open(&opening, &path).map_err(|error| format!("The app didn't start: {error}"))
        }
    }
}

/// A link in a Markdown preview, clicked: opened in the person's browser or mail app. Only http, https and mailto: the
/// page is told nothing else is followable, and this is asked again here.
#[tauri::command]
fn open_link(app: AppHandle, url: String) -> Result<(), String> {
    let url = preview::safe_href(&url).ok_or("That link can't be opened from here.")?;
    launch::open_url(&app, &url)
}

/// The text of a file with its colors, for the previews (preview.rs): only a regular file inside the folders searched. The
/// file is read here; its colors come from a worker process that can be killed (preview_worker.rs), one request at a time.
/// The reply has a `ticket`: the page passes it back with `full: true` to ask for the colors of the whole file when the first
/// reply didn't finish (a larger budget, and cancelled if the window asked for another preview meanwhile).
#[tauri::command]
async fn preview_text(window: tauri::Window, shell: State<'_, Arc<Shell>>, path: String, around: Option<u32>, format: Option<bool>,
                      full: Option<bool>, ticket: Option<u64>) -> Result<Value, String> {
    let roots: Vec<PathBuf> = shell.folders().into_iter().chain(shell.code_folders()).map(PathBuf::from).collect();
    let skipped: Vec<PathBuf> = {
        let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        settings.skipped.iter().chain(&settings.code_skipped).map(PathBuf::from).collect()
    };
    let options = preview::Options { around: around.map(|line| line as usize), format: format.unwrap_or(false) };
    let label = window.label().to_string();
    let full = full.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || preview_worker::preview(&label, &path, &roots, &skipped, &options, full, ticket))
        .await
        .map_err(|error| error.to_string())?
}

/// The page chose something that isn't a text preview (or another one): the coloring for this window stops.
#[tauri::command]
fn preview_cancel(window: tauri::Window) {
    preview_worker::pool().ticket(window.label());
}

/// The apps chosen for file types, as Settings lists them: `[{"extension": "pdf", "app": <bundle path or editor id>,
/// "name": "Preview", "available": true}]`, by extension. An app that has gone is listed with `available: false`.
fn open_with_list(settings: &Settings) -> Vec<Value> {
    let installed = editors::installed();
    settings
        .open_with
        .iter()
        .map(|(extension, app)| {
            let editor = installed.iter().map(|found| found.editor).chain(editors::EDITORS).find(|editor| editor.id == app);
            let companion = editors::COMPANIONS.iter().find(|companion| companion.id == app);
            let available = installed.iter().any(|found| found.editor.id == app)
                || editors::companion_bundle(app, &mac::bundle_for_id).is_some() || editors::app_is_there(Path::new(app));
            let name = editor.map(|editor| editor.name.to_string()).or(companion.map(|companion| companion.name.to_string()))
                .unwrap_or_else(|| mac::App::named_by(Path::new(app)));
            json!({"extension": extension, "app": app, "name": name, "available": available})
        })
        .collect()
}

/// Settings → file types: `app` now opens files with this extension. Accepted only when it is an installed code editor or
/// companion app (an id), or an app the system lists for a file of this type: `path` is such a file, as the page has it.
/// Replies with the list as `settings_info`'s `openWith`. Off the main thread, and the settings are locked only for the
/// change, not for asking the system or writing the file.
#[tauri::command]
async fn set_open_with(shell: State<'_, Arc<Shell>>, extension: String, app: String, path: String) -> Result<Vec<Value>, String> {
    let shell = shell.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        if !Path::new(&path).is_absolute() || settings::extension_of(&path) != settings::extension_key(&extension) {
            return Err("That file isn't of this type.".to_string());
        }
        let listed = listed_apps(&path, false);
        if !editors::may_choose(&app, &editors::installed(), &listed, &mac::bundle_for_id) {
            return Err("That app isn't one this file type can be opened with.".to_string());
        }
        shell.update_settings(|settings| settings.set_open_with(&extension, &app))?;
        let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        Ok(open_with_list(&settings))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Settings → file types: this extension opens in the system's default again. Replies as `set_open_with` does.
#[tauri::command]
async fn clear_open_with(shell: State<'_, Arc<Shell>>, extension: String) -> Result<Vec<Value>, String> {
    let shell = shell.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        shell.update_settings(|settings| {
            settings.clear_open_with(&extension);
            Ok(())
        })?;
        let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        Ok(open_with_list(&settings))
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Ctrl+C on a result: the file on the clipboard, to paste in a file manager, a mail or a chat.
#[tauri::command]
fn copy_file(window: tauri::WebviewWindow, path: String) -> Result<(), String> {
    clipboard::copy_file(&window, Path::new(&path)).inspect_err(|error| eprintln!("digup-shell: can't copy {path}: {error}"))
}

/// A result dragged out of the window (to a file manager, a mail, a chat) on Windows and the Mac: the system's own drag
/// of the file, with its thumbnail (`icon`, a picture already rendered) or DigUp's icon under the pointer, started while
/// the button is down. On Linux the page drags it itself (WebKit's drag starts from the press, as Wayland wants).
#[cfg(target_os = "linux")]
#[tauri::command]
fn drag_out() {}

#[cfg(not(target_os = "linux"))]
#[tauri::command]
fn drag_out(window: tauri::WebviewWindow, path: String, icon: Option<String>) -> Result<(), String> {
    let file = PathBuf::from(if cfg!(windows) { path.replace('/', "\\") } else { path });
    let image = match icon {
        Some(icon) => drag::Image::File(icon.into()),
        None => drag::Image::Raw(include_bytes!("../icons/128x128.png").to_vec()),
    };
    let source = window.clone();
    window
        .run_on_main_thread(move || {
            let started = drag::start_drag(&source, drag::DragItem::Files(vec![file]), image, |_, _| {},
                                           drag::Options::default());
            if let Err(error) = started {
                eprintln!("digup-shell: can't drag the file out: {error}");
            }
        })
        .map_err(|error| error.to_string())
}

/// The licenses of what DigUp ships (THIRD-PARTY-NOTICES.txt, which the packages put beside the app; dev builds
/// have none).
fn licenses_file(app: &AppHandle) -> Option<PathBuf> {
    let file = app.path().resource_dir().ok()?.join("THIRD-PARTY-NOTICES.txt");
    file.is_file().then_some(file)
}

/// Settings → Storage → Licenses: the notices, in the system's text viewer.
#[tauri::command]
fn open_licenses(app: AppHandle) -> Result<(), String> {
    let file = licenses_file(&app).ok_or("this build has no license notices")?;
    launch::open(&app, &file.display().to_string())
}

/// Shows a result in the file manager, selected.
#[tauri::command]
fn reveal(app: AppHandle, path: String) -> Result<(), String> {
    hide_panel(app.clone());
    launch::reveal(&app, &path)
}

#[tauri::command]
fn hide_panel(app: AppHandle) {
    if let Some(panel) = panel_window(&app) {
        let _ = panel.hide();
    }
}

/// The panel grows to show results and shrinks back to its field.
#[tauri::command]
fn panel_height(app: AppHandle, height: f64) {
    if let Some(panel) = panel_window(&app) {
        let _ = panel.set_size(LogicalSize::new(PANEL_WIDTH, height.clamp(FIELD_HEIGHT, 640.0)));
    }
}

/// Where the page drew the panel in a window that fills the screen (wayland.rs): only there does it take the pointer.
#[tauri::command]
fn panel_area(app: AppHandle, x: f64, y: f64, width: f64, height: f64) {
    #[cfg(target_os = "linux")]
    if let Some(panel) = panel_window(&app) {
        let area = (x.floor() as i32, y.floor() as i32, width.ceil() as i32, height.ceil() as i32);
        wayland::set_area(&panel, area);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (app, x, y, width, height);
}

/// Debug runs: the query the panel types in when it loads (with setup, it comes later as a "debug-query" event).
#[tauri::command]
fn debug_query(shell: State<'_, Arc<Shell>>) -> Option<String> {
    if shell.options.debug_setup {
        return None;
    }
    shell.options.debug_query.clone()
}

/// Debug runs: what the page showed for the debug query, printed (and the shell quits, if asked).
#[tauri::command]
fn debug_report(app: AppHandle, shell: State<'_, Arc<Shell>>, report: Value) {
    println!("{report}");
    if shell.options.debug_quit {
        quit(&app);
    }
}

// MARK: Filters and limits (the Settings page's commands)

/// What the filters page edits before it saves.
#[derive(serde::Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct FiltersDraft {
    ignore: String,
    presets: Option<crawl::Presets>,
    code_types: Option<settings::CodeTypes>,
}

fn presets_json(presets: &crawl::Presets) -> Value {
    json!(crawl::ALL_PRESETS.iter().map(|preset| {
        let info = crawl::preset_info(*preset);
        json!({"name": preset, "on": presets.is_on(*preset), "default": info.default_on, "reason": info.reason, "patterns": info.patterns})
    }).collect::<Vec<_>>())
}

/// The filters now: the ignore list, the presets (as the crawl names them, with their defaults) and the code file types.
#[tauri::command]
fn filters_get(shell: State<'_, Arc<Shell>>) -> Value {
    let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    json!({"ignore": settings.ignore, "presets": presets_json(&settings.presets), "codeTypes": settings.code_types.0,
           "skipTypes": settings.skip_types, "mostLines": crawl::MAX_LINES})
}

/// The problems of the ignore list's lines, by line: `[{"line": 3, "text": "…", "problem": "…"}]`.
#[tauri::command]
fn filters_check(ignore: String) -> Vec<Value> {
    let lines: Vec<String> = ignore.lines().map(str::to_string).collect();
    crawl::check_lines(&lines).into_iter().map(|problem| {
        let (kind, message) = match &problem.kind {
            crawl::LineProblemKind::Invalid { message } => ("invalid", message.clone()),
            crawl::LineProblemKind::NeverBroughtBack { under } => ("never_brought_back", format!("{under} is left out above it, so this can't bring it back")),
            crawl::LineProblemKind::TooMany => ("too_many", format!("only the first {} lines are used", crawl::MAX_LINES)),
        };
        json!({"line": problem.line, "text": problem.text, "kind": kind, "problem": message})
    }).collect()
}

/// How many files the draft keeps and leaves out, by reason and by extension, per folder. Off the main thread; a newer
/// count ends this one, and 30 seconds is the most it runs.
#[tauri::command]
async fn filters_count(shell: State<'_, Arc<Shell>>, draft: FiltersDraft) -> Result<Value, String> {
    const LONGEST: Duration = Duration::from_secs(30);
    let cancel = Arc::new(AtomicBool::new(false));
    let older = shell.count_cancel.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(cancel.clone());
    if let Some(older) = older {
        older.store(true, Ordering::SeqCst);
    }
    let mut settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    settings.ignore = draft.ignore;
    if let Some(presets) = draft.presets { settings.presets = presets; }
    if let Some(types) = draft.code_types { settings.code_types = types; }
    let config = engines::rust_config(&settings, &shell.folders(), &shell.code_folders());
    let timer = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(LONGEST);
        timer.store(true, Ordering::SeqCst);
    });
    let report = tauri::async_runtime::spawn_blocking(move || {
        crawl::Plan::new(&config).count(crawl::CountLimits { max_time: LONGEST, ..crawl::CountLimits::default() }, &cancel)
    })
    .await
    .map_err(|error| error.to_string())?;
    let roots: Vec<Value> = report.roots.iter().map(|root| json!({
        "root": root.root.display().to_string(), "kept": root.kept, "keptByType": root.kept_by_type,
        "removed": root.removed.iter().map(|(reason, removed)| (reason.to_string(), json!({"files": removed.files, "byType": removed.by_type}))).collect::<serde_json::Map<_, _>>(),
    })).collect();
    Ok(json!({"roots": roots, "atLeast": report.at_least, "unavailable": report.unavailable.iter().map(|place| place.path.display().to_string()).collect::<Vec<_>>()}))
}

/// Saves the draft. Indexing restarts only when something changed, and what the filters now leave out leaves the index.
#[tauri::command]
fn filters_save(app: AppHandle, shell: State<'_, Arc<Shell>>, draft: FiltersDraft) -> Result<bool, String> {
    let changed = shell.update_settings(|settings| {
        let before = (settings.ignore.clone(), settings.presets, settings.code_types.clone());
        settings.ignore = draft.ignore.clone();
        if let Some(presets) = draft.presets { settings.presets = presets; }
        if let Some(types) = draft.code_types.clone() { settings.code_types = types; }
        Ok(before != (settings.ignore.clone(), settings.presets, settings.code_types.clone()))
    })?;
    if changed {
        shell.prune.store(true, Ordering::SeqCst);
        apply_folders(&app);
    }
    Ok(changed)
}

fn limits_view(limits: &governor::Limits, changes: &[String]) -> Value {
    json!({"limits": limits, "defaults": governor::Limits::default(), "changes": changes,
           "ranges": {"memoryMb": [governor::MIN_MEMORY_MB, governor::MAX_MEMORY_MB], "minBatteryPercent": [0, governor::MAX_MIN_BATTERY],
                      "threads": [1, governor::System::new().perf_cores()]}})
}

#[tauri::command]
fn limits_get(shell: State<'_, Arc<Shell>>) -> Value {
    let settings = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    limits_view(&engines::rust_limits(&settings), &[])
}

/// Saves the limits (the hours stay where they are); what didn't fit is brought into range and said. The Rust engine
/// restarts only when the limits it was given differ.
#[tauri::command]
fn limits_save(app: AppHandle, shell: State<'_, Arc<Shell>>, draft: governor::Limits) -> Result<Value, String> {
    let clamped = draft.clamped(governor::System::new().perf_cores());
    let mut limits = clamped.limits;
    let changes: Vec<String> = clamped.changes.iter().map(ToString::to_string).collect();
    let changed = shell.update_settings(|settings| {
        // The hours are the shell's own fields.
        limits.index_hours_on = settings.index_hours_on;
        limits.index_hours = governor::Hours { start: settings.index_hours.start, end: settings.index_hours.end };
        let before = settings.limits;
        settings.limits = limits;
        Ok(before != limits)
    })?;
    if changed {
        run_index(&app);
    }
    Ok(limits_view(&limits, &changes))
}

// MARK: The window's commands

/// What the window shows besides results: the folders searched, the shortcut (none where the person has to add one),
/// indexing, and a search the panel handed over (taken once).
#[tauri::command]
fn window_info(shell: State<'_, Arc<Shell>>) -> Value {
    let search = shell.window_search.lock().unwrap().take();
    json!({
        "folders": shell.folders(),
        "hotkey": (shell.shortcut != Method::ByHand).then(|| shell.hotkey_text()),
        "state": shell.snapshot(),
        "search": search.map(|(query, kind)| json!({"query": query, "kind": kind})),
        "hasCode": !shell.code_folders().is_empty(),
        "previewWidth": shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).preview_width,
        "debugQuery": shell.options.debug_window,
        "debugSettings": shell.options.debug_settings,
        "debugCopy": shell.options.debug_copy,
    })
}

/// Indexing and the model, as the pages show them (also sent as "state" events when they change).
#[tauri::command]
fn app_state(shell: State<'_, Arc<Shell>>) -> Value {
    shell.snapshot()
}

/// The panel's search in the window, for a bigger look (Ctrl+O, "Show all…"); `kind` limits it to one group.
#[tauri::command]
fn open_window(app: AppHandle, shell: State<'_, Arc<Shell>>, query: String, kind: Option<String>) {
    hide_panel(app.clone());
    *shell.window_search.lock().unwrap() = Some((query, kind));
    later(&app, |app| {
        let _ = show_window(app);
    });
}

#[tauri::command]
fn open_settings(app: AppHandle) {
    later(&app, |app| {
        let _ = show_settings(app);
    });
}

#[tauri::command]
fn choose_folders(app: AppHandle) {
    later(&app, |app| {
        let _ = show_setup(app);
    });
}

#[tauri::command]
fn index_now(app: AppHandle) {
    run_index(&app);
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit(&app);
}

#[tauri::command]
fn pause_indexing(app: AppHandle, paused: bool) {
    set_paused(&app, paused);
}

/// The window's page, at its size now (its inside, in logical pixels).
#[tauri::command]
fn window_resized(shell: State<'_, Arc<Shell>>, width: f64, height: f64) {
    *shell.window_inner.lock().unwrap() = Some((width, height));
}

/// Ctrl+W in a window.
#[tauri::command]
fn close_window(window: tauri::WebviewWindow) {
    let _ = window.close();
}

/// Runs `work` on the main thread from its event loop, after whatever called this has returned. It's asked from another
/// thread: asked on the main thread, `run_on_main_thread` runs it at once, and a window made inside a page's command or
/// inside the message a second launch sends deadlocks WebView2 on Windows (a blank window and a frozen DigUp).
fn later(app: &AppHandle, work: impl FnOnce(&AppHandle) + Send + 'static) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let main = handle.clone();
        let _ = handle.run_on_main_thread(move || work(&main));
    });
}

/// The window, or setup while DigUp isn't set up (the tray's Open DigUp, a click on the tray icon, a second launch).
fn show_window_or_setup(app: &AppHandle) {
    later(app, |app| {
        let _ = if app.state::<Arc<Shell>>().is_set_up() { show_window(app) } else { show_setup(app) };
    });
}

fn main() {
    // The preview's worker: the same program, started to color text and nothing else. First, before Tauri, the single-instance
    // check or any window.
    if std::env::args().nth(1).as_deref() == Some(preview_worker::ARG) {
        preview_worker::run();
        return;
    }
    let options = match Options::from_args() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("digup-shell: {error}");
            std::process::exit(2);
        }
    };
    // A desktop shortcut's `--toggle` while DigUp runs goes to it before this process starts GTK (hotkey.rs).
    #[cfg(target_os = "linux")]
    if options.toggle && hotkey::hand_over() {
        return;
    }
    let app = tauri::Builder::default()
        // A second launch (DigUp opened again from the app grid or the Start menu) shows the window, as on the Mac; a
        // desktop shortcut's `--toggle` shows or hides the panel. The window is made once the second launch's message
        // has been answered: on Windows it comes as a message the other process waits on.
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if args.iter().any(|arg| arg == "--toggle") {
                toggle_panel(app)
            } else {
                show_window_or_setup(app);
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // The launch at login says so: DigUp then waits in the tray instead of showing its window.
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--at-login"])))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _, event| {
                    if event.state == ShortcutState::Pressed {
                        toggle_panel(app);
                    }
                })
                .build(),
        )
        .setup(move |app| setup(app, options))
        .invoke_handler(tauri::generate_handler![
            ask, estimate, folders_access, open_privacy_settings, filters_get, filters_check, filters_count, filters_save, limits_get, limits_save, setup_info, pick_folders, apply_setup_folders, finish_setup, open_path, open_code, reveal, hide_panel, panel_height,
            panel_area, settings_info, set_open_at_login, set_center_panel, set_processor_only, debug_query, debug_report, window_info,
            app_state, open_window, open_settings, choose_folders, index_now, quit_app, close_window, pause_indexing,
            remove_folder, set_skipped, set_skip_types, set_documents_engine, set_pdf_engine, set_index_hours, code_setup_info, set_code_folders, choose_code_folders,
            remove_code_folder, turn_off_code, set_code_editor, set_structure, set_purpose, set_describe_documents, retry_purpose_model, models_info, set_model, delete_model, retry_model, window_resized, set_preview_width, copy_file, drag_out, set_hotkey, hold_hotkey,
            set_tray_click, check_for_updates, offer_update, set_update_checks, open_licenses, apps_for, open_with,
            set_open_with, clear_open_with, direct_app_for, open_link, preview_text, preview_cancel
        ])
        .build(tauri::generate_context!())
        .expect("RayDex couldn't start");
    app.run(|app, event| match event {
        tauri::RunEvent::Exit => {
            stop_helpers(app);
            #[cfg(target_os = "linux")]
            if app.state::<Arc<Shell>>().shortcut == Method::Kde {
                hotkey::kde::stop();
            }
        }
        // Closing the last window isn't quitting: DigUp lives in the tray.
        tauri::RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        _ => {}
    });
}

fn setup(app: &mut tauri::App, options: Options) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    app.set_activation_policy(tauri::ActivationPolicy::Accessory); // the menu bar only, no Dock icon

    let handle = app.handle().clone();
    let logs = options.logs(app.path().app_log_dir()?);
    std::fs::create_dir_all(&logs)?;
    let settings_path = match &options.settings {
        Some(path) => path.clone(),
        None => app.path().app_config_dir()?.join("settings.json"),
    };
    let settings = Settings::load(&settings_path);
    let roots: Vec<String> = if options.roots.is_empty() {
        settings.folders.clone()
    } else {
        options.roots.iter().map(|root| root.display().to_string()).collect()
    };
    let code_folders: Vec<String> = if options.code_roots.is_empty() {
        settings.code_folders.clone()
    } else {
        options.code_roots.iter().map(|root| root.display().to_string()).collect()
    };
    let shared_folders = Arc::new(Mutex::new(Folders {
        roots: roots.clone(),
        skipped: settings.skipped.clone(),
        types: settings.skip_types.clone(),
        code_roots: code_folders.clone(),
        code_skipped: settings.code_skipped.clone(),
        ignore: engines::ignore_lines(&settings),
        documents: settings.documents_engine,
        pdf: settings.pdf_engine,
        purpose: purpose_on(&settings, &code_folders),
    }));
    // The Swift searcher: the main folders and what is left out, no code folder (code is the Rust engine's).
    let mut swift_args = engines::swift_index_arguments(&settings, &roots, false, &[]);
    swift_args[0] = "search-service".to_string();
    swift_args.retain(|arg| arg != "--backfill");
    // The Rust searcher: its folders come as a `folders` request each time it starts (it ends by itself when idle).
    let mut rust_args = vec!["search-service".to_string()];
    if settings.processor_only {
        rust_args.extend(["--device".to_string(), "cpu".to_string()]);
    }
    let told = |engine: Engine| {
        let shared = shared_folders.clone();
        move || vec![shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).request(engine)]
    };
    // The search model switched off: the searchers are told to look for it where none is (see `used_models_folder`).
    let used = used_models_folder(
        model_choices::wants(&settings.models, on_disk_in(&options), model_choices::dependents_want_purpose(&settings)),
        &options.own_models,
    );
    let rust_search = SearchService::new(
        Helper::for_engine(&options, Engine::Rust, settings.processor_only).in_models(used.clone()).launch(rust_args, logs.join("engine-search.log"), false),
        {
            let app = handle.clone();
            move |event| search_event(&app, Engine::Rust, event)
        },
    )
    .told_on_start(told(Engine::Rust));
    let swift_search = SearchService::new(
        // Not in the background: it answers typing.
        Helper::new(&options, settings.processor_only).in_models(used.clone()).launch(swift_args, logs.join("search.log"), false),
        {
            let app = handle.clone();
            move |event| search_event(&app, Engine::Swift, event)
        },
    )
    .told_on_start(told(Engine::Swift));
    let swift_files = Arc::new(AtomicU64::new(0));
    let searchers = Searchers::new(rust_search, swift_search, shared_folders, options.index.clone(), swift_files.clone());
    let swift_index = IndexService::new({
        let app = handle.clone();
        move |event| index_event(&app, Engine::Swift, event)
    });
    let rust_index = IndexService::new({
        let app = handle.clone();
        move |event| index_event(&app, Engine::Rust, event)
    });
    // Previews show files from the chosen folders (and the helper's renders, once it says where the index is).
    for root in &settings.folders {
        let _ = app.asset_protocol_scope().allow_directory(root, true);
    }
    for root in &options.roots {
        let _ = app.asset_protocol_scope().allow_directory(root, true);
    }
    let shell = Arc::new(Shell {
        options,
        settings: Ordered::new(locks::SETTINGS, "settings", settings),
        settings_path,
        save_lock: Ordered::new(locks::SAVE, "save_lock", ()),
        shortcut: hotkey::method(),
        wayland: wayland::active(),
        panel_label: Ordered::new(locks::LEAF, "panel_label", PANEL),
        searchers,
        swift_index,
        rust_index,
        turns: Ordered::new(locks::TURNS, "turns", Default::default()),
        run_lock: Ordered::new(locks::RUN, "run_lock", ()),
        swift_launch_ready: Ordered::new(locks::LEAF, "swift_launch_ready", None),
        swift_files,
        rust_crashes: Ordered::new(locks::LEAF, "rust_crashes", Default::default()),
        engine_said: AtomicBool::new(false),
        count_cancel: Ordered::new(locks::LEAF, "count_cancel", None),
        search_run: Ordered::new(locks::LEAF, "search_run", DownloadRun::default()),
        search_thread: Ordered::new(locks::LEAF, "search_thread", None),
        search_start: Ordered::new(locks::SEARCH_START, "search_start", ()),
        adopting: AtomicBool::new(true),
        adopt_stop: AtomicBool::new(false),
        search_progress: Ordered::new(locks::LEAF, "search_progress", model_choices::SearchProgress::default()),
        download_busy: AtomicBool::new(false),
        purpose_model: Ordered::new(locks::LEAF, "purpose_model", json!({"state": "none"})),
        purpose_run: Ordered::new(locks::LEAF, "purpose_run", DownloadRun::default()),
        purpose_thread: Ordered::new(locks::LEAF, "purpose_thread", None),
        purpose_decide: Ordered::new(locks::DECIDE, "purpose_decide", ()),
        model_state: Ordered::new(locks::LEAF, "model_state", json!({"state": "checking"})),
        watcher: Ordered::new(locks::LEAF, "watcher", None),
        rust_main_watcher: Ordered::new(locks::LEAF, "rust_main_watcher", None),
        code_watcher: Ordered::new(locks::LEAF, "code_watcher", None),
        status: Ordered::new(locks::STATUS, "status", Status::default()),
        status_item: Ordered::new(locks::LEAF, "status_item", None),
        index_item: Ordered::new(locks::LEAF, "index_item", None),
        pause_item: Ordered::new(locks::LEAF, "pause_item", None),
        tray_menu: Ordered::new(locks::LEAF, "tray_menu", None),
        update_item: Ordered::new(locks::LEAF, "update_item", None),
        updates: updates::Updates::new(updates::available_here(&handle)),
        tray_look: Ordered::new(locks::LEAF, "tray_look", None),
        tray_host: Ordered::new(locks::LEAF, "tray_host", None),
        reloaded: Ordered::new(locks::LEAF, "reloaded", Instant::now()),
        change_gate: Ordered::new(locks::LEAF, "change_gate", coalesce::Gate::default()),
        watchdog_stops: Ordered::new(locks::LEAF, "watchdog_stops", Default::default()),
        window_inner: Ordered::new(locks::LEAF, "window_inner", None),
        window_search: Ordered::new(locks::LEAF, "window_search", None),
        debug_query_sent: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        measuring: AtomicBool::new(false),
        estimating: AtomicUsize::new(0),
        prune: AtomicBool::new(false),
        logs,
    });
    app.manage(shell.clone());
    if shell.settings.lock().unwrap().delete_code_index {
        delete_code_index(&shell);
    }

    make_panel(&handle, shell.centers_panel())?;
    // No tray (a session without a taskbar, a Linux desktop without one): the hotkey and the panel still work.
    if let Err(error) = make_tray(&handle, &shell) {
        eprintln!("digup-shell: no tray icon: {error}");
    }
    match shell.shortcut {
        Method::Grab => {
            let hotkey = shell.hotkey();
            if let Err(error) = app.global_shortcut().register(hotkey.as_str()) {
                set_status(&handle, &format!("The shortcut {} is taken", shortcut_text(&hotkey)));
                eprintln!("digup-shell: can't use {hotkey} as the shortcut: {error}");
            }
        }
        // GNOME runs DigUp's custom shortcut (added at setup); its command follows DigUp when DigUp moves.
        #[cfg(target_os = "linux")]
        Method::Gnome if shell.is_set_up() && !shell.dev_run() => hotkey::gnome::refresh(&hotkey::toggle_command()),
        // KDE signals DigUp while it runs.
        #[cfg(target_os = "linux")]
        Method::Kde => {
            let pressed = handle.clone();
            if let Err(error) = hotkey::kde::listen(&shell.hotkey(), move || toggle_panel(&pressed)) {
                set_status(&handle, &format!("The shortcut couldn't be added to KDE's settings: {error}"));
                eprintln!("digup-shell: can't add the shortcut to KDE's: {error}");
            }
        }
        _ => {}
    }

    // The search service starts now (the first search is then quick); the model is checked (and fetched if it's
    // missing: on first launch that runs while setup is open, as on the Mac); indexing waits for both.
    let warm = shell.clone();
    let counted = handle.clone();
    tauri::async_runtime::spawn(async move {
        let (rust, swift) = warm.searchers.status_parts().await;
        if let Some(state) = rust.as_ref().map(|reply| reply["index_state"].clone()) {
            warm.status.lock().unwrap().set_index_state(&state);
        }
        {
            // What's indexed already, before any index helper says (none runs while indexing is held or paused).
            let mut status = warm.status.lock().unwrap();
            if status.files == 0 {
                for (engine, reply) in [(Engine::Rust, rust), (Engine::Swift, swift)] {
                    let Some(reply) = reply.filter(|reply| reply["files"].is_u64()) else { continue };
                    status.apply_from(engine, &json!({"event": "counts", "files": reply["files"], "searchable": reply["searchable"],
                                                      "pending": reply["pending"], "unfinished": reply["unfinished"]}));
                }
                if status.activity == status::Activity::Starting && (status.paused || status.held_until.is_some()) {
                    status.activity = status::Activity::Idle;
                }
            }
        }
        warm.swift_files.store(warm.status.lock().unwrap().engine_files(Engine::Swift), Ordering::Relaxed);
        changed(&counted);
    });
    // What a copy of DigUp's has of the models is taken into ours first; then what the person chose to have (Settings → Models)
    // is fetched, or said to be here. Off this thread: it says it with the app's other start-up news, after setup has returned.
    adopt_digups_models(&handle);
    if !shell.folders().is_empty() || !shell.code_folders().is_empty() {
        watch_folders(&handle);
    } else {
        changed(&handle);
    }
    if !shell.is_set_up() {
        show_setup(&handle)?;
    }
    let options = &shell.options;
    if options.toggle || options.debug_show && options.debug_window.is_none() {
        // Started by the shortcut (DigUp wasn't running): the panel comes up as it would have.
        show_panel(&handle);
    } else if options.debug_window.is_some() || shell.is_set_up() && !options.at_login && options.debug_query.is_none() {
        // Opened by hand: the window, so opening DigUp never looks like nothing happened (at login it waits in the
        // tray).
        if let Err(error) = show_window(&handle) {
            eprintln!("digup-shell: can't open the window: {error}");
        }
    }
    watch_hours(&handle);
    updates::start(&handle);
    resume_purpose_model(&handle);
    // The entry that opens DigUp at login is written again: it follows DigUp if it moved, and older ones didn't say
    // `--at-login`.
    if shell.opens_at_login() && app.autolaunch().is_enabled().unwrap_or(false) {
        if let Err(error) = app.autolaunch().enable() {
            eprintln!("digup-shell: can't renew opening at login: {error}");
        }
        #[cfg(target_os = "linux")]
        repair_login_entry(app);
    }
    Ok(())
}

/// After setup or a change of folders: the search service, the watcher and indexing follow the new folders.
fn apply_folders(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let folders = shell.folders();
    for folder in &folders {
        let _ = app.asset_protocol_scope().allow_directory(folder, true);
    }
    let (folders, search) = (search_folders(&shell), shell.clone());
    tauri::async_runtime::spawn(async move {
        search.searchers.set_folders(folders).await;
    });
    watch_folders(app);
}

/// Watches the folders and code search's, and indexes them now when the model is in. The Swift engine is woken by changes
/// to the files it owns (not plain text); the Rust engine's watchers use the crawl's own judgement of what could matter
/// and pass the paths on (`changed`).
fn watch_folders(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let folders: Vec<PathBuf> = shell.folders().iter().map(PathBuf::from).collect();
    let code_folders: Vec<PathBuf> = shell.code_folders().iter().map(PathBuf::from).collect();
    let skipped: Vec<PathBuf> = shell.settings.lock().unwrap().skipped.iter().map(PathBuf::from).collect();
    let owners = engines::Owners::of(&shell.settings.lock().unwrap());
    changed(app);
    let index = Some(shell.options.index.clone());
    *shell.watcher.lock().unwrap() = (!folders.is_empty()).then(|| {
        let app = app.clone();
        FolderWatcher::start_dropping(&folders, skipped, index.clone(), Duration::from_secs(2), watcher::LONGEST_WAIT,
                                      move |path| engines::rust_owns_extension(settings::extension_of(&path.to_string_lossy()).as_deref().unwrap_or(""), owners),
                                      move || run_swift(&app))
    });
    // The Rust engine: one watcher for the plain text in the main folders (soon after a change), one for code (a minute
    // after the code goes quiet, as before), each over the same config the engine is given.
    let settings = shell.settings.lock().unwrap().clone();
    let config = engines::rust_config(&settings, &shell.folders(), &shell.code_folders());
    let (mut main_config, mut code_config) = (config.clone(), config);
    main_config.code.clear();
    code_config.main.clear();
    *shell.rust_main_watcher.lock().unwrap() = (!folders.is_empty()).then(|| {
        let app = app.clone();
        FolderWatcher::start_planned(main_config, index.clone().map(|index| options::text_index(&index)), Duration::from_secs(2),
                                     watcher::LONGEST_WAIT, move |paths| run_rust(&app, paths))
    });
    *shell.code_watcher.lock().unwrap() = (!code_folders.is_empty()).then(|| {
        let app = app.clone();
        FolderWatcher::start_planned(code_config, index.clone().map(|index| options::text_index(&index)), Duration::from_secs(60),
                                     Duration::from_secs(600), move |paths| run_rust(&app, paths))
    });
    // Also with no folder left: a helper still running is ended there, and nothing is started.
    run_index(app);
}

/// Indexing may run for `engine`: there's a model and a folder (from setup's folders step on), the speed check isn't
/// running, and indexing isn't paused. The Swift engine also waits for its hours; the Rust engine is given the hours in
/// its limits and holds itself, so they aren't asked twice.
fn may_index(shell: &Shell, engine: Engine) -> bool {
    // Removing a folder needs a helper to prune the index, even without a model; with no folder at all, nothing starts.
    engines::may_start(!shell.folders().is_empty() || !shell.code_folders().is_empty(), shell.prune.load(Ordering::SeqCst),
                       engine_has_its_models(shell, engine))
        && !shell.measuring.load(Ordering::SeqCst) && !shell.quitting.load(Ordering::SeqCst) && {
            let status = shell.status.lock().unwrap();
            !status.paused && (engine == Engine::Rust || status.held_until.is_none())
        }
}

/// The models `engine` needs are in, or it needs none. The Rust engine indexes words with none and adds meaning when the text
/// half is there; the Swift engine loads both halves together (`LlamaModels.complete`) and does nothing without them, so it
/// is not started at all unless both are chosen and in. What it would have read is listed (`model_choices::left_out`).
fn engine_has_its_models(shell: &Shell, engine: Engine) -> bool {
    engine_models_ready(shell.model_wants(), on_disk_in(&shell.options), engine)
}

fn engine_models_ready(wants: model_choices::Wants, there: model_choices::OnDisk, engine: Engine) -> bool {
    match engine {
        Engine::Rust => !wants.text || there.text,
        Engine::Swift => wants.text && wants.media && there.text && there.media,
    }
}

/// What a start of indexing is for.
enum Work {
    /// Everything: the Rust engine first, the Swift engine when it has said idle.
    All,
    /// These paths changed in the Rust engine's folders (none: look at everything).
    Rust(Vec<PathBuf>),
    /// Something changed in the Swift engine's files.
    Swift,
}

/// Has the engines sync and index, the Rust engine first. Off the calling thread: stopping the other engine and
/// working out what the Swift engine has to read can take a while.
fn run_index(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || start_indexing(&app, Work::All));
}

fn run_rust(app: &AppHandle, paths: Vec<PathBuf>) {
    let app = app.clone();
    std::thread::spawn(move || start_indexing(&app, Work::Rust(paths)));
}

fn run_swift(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || start_indexing(&app, Work::Swift));
}

/// Does what the turns say: the Swift helper stops (its present stop) or starts.
fn take_turns(shell: &Shell, app: &AppHandle, turns: Vec<Turn>) {
    for turn in turns {
        match turn {
            Turn::StopSwift => shell.swift_index.stop(),
            Turn::SwiftBackfill(on) => {
                // A helper that has just gone: nothing to tell, and its next start begins with the backfill on.
                let _ = shell.swift_index.command(if on { "backfill on" } else { "backfill off" });
            }
            Turn::StartSwift => {
                let launch = shell.swift_launch_ready.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
                if let Some(launch) = launch {
                    if let Err(error) = shell.swift_index.run(&launch) {
                        set_status(app, &format!("Indexing couldn't start: {error}"));
                    }
                }
            }
        }
    }
}

fn start_indexing(app: &AppHandle, work: Work) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let _one = shell.run_lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let prune = matches!(work, Work::All) && shell.prune.load(Ordering::SeqCst) && may_index(&shell, Engine::Rust);
    if prune {
        shell.prune.store(false, Ordering::SeqCst);
    }
    if matches!(work, Work::All | Work::Rust(_)) {
        start_rust(&shell, app, &work, prune);
    }
    if matches!(work, Work::All | Work::Swift) {
        want_swift(&shell, app, prune);
    }
}

/// The Rust engine isn't started now: it counts as on for the status when there is something for it and indexing isn't
/// paused.
fn rust_waits(status: &Ordered<Status>, wanted: bool) {
    // One lock for both the reading and the change: asked for twice in one statement, the second wait is on the first's guard.
    let mut status = status.lock().unwrap();
    let paused = status.paused;
    status.set_enabled(Engine::Rust, wanted && !paused);
}

/// The Rust engine's turn: the Swift one stops first, then it is started, or told what changed.
fn start_rust(shell: &Arc<Shell>, app: &AppHandle, work: &Work, prune: bool) {
    // A prune alone is no reason to start: with no folder the engine would only say `prune_skipped`.
    let wanted = !shell.folders().is_empty() || !shell.code_folders().is_empty();
    if !wanted {
        // The last folder is gone: a running helper ends and none starts (it would only say `prune_skipped`).
        shell.rust_index.stop();
        let turns = shell.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).rust_said(&json!({"event": "ended"}));
        take_turns(shell, app, turns);
    }
    if !wanted || !may_index(shell, Engine::Rust) {
        rust_waits(&shell.status, wanted);
        changed(app);
        return;
    }
    let launch = match shell.rust_launch(prune) {
        Ok(launch) => launch,
        Err(error) => {
            // The Swift part goes on, and the person is told.
            shell.status.lock().unwrap().set_enabled(Engine::Rust, false);
            if !shell.engine_said.swap(true, Ordering::SeqCst) {
                eprintln!("digup-shell: {error}");
            }
            set_status(app, &format!("Code and text files can't be indexed: {error}"));
            return;
        }
    };
    shell.status.lock().unwrap().set_enabled(Engine::Rust, true);
    let turns = shell.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).rust_commanded();
    take_turns(shell, app, turns);
    let told = match work {
        Work::Rust(paths) if shell.rust_index.is_running_as(&launch) => {
            let line = if paths.is_empty() || paths.len() > watcher::MOST_PATHS {
                "sync".to_string()
            } else {
                format!("changed {}", json!(paths.iter().map(|path| path.display().to_string()).collect::<Vec<_>>()))
            };
            shell.rust_index.tell(&line)
        }
        _ => shell.rust_index.run(&launch),
    };
    if let Err(error) = told {
        set_status(app, &format!("Indexing couldn't start: {error}"));
    }
}

/// The Swift engine wants a turn (or no longer has anything to read): it starts once the Rust engine has said idle.
fn want_swift(shell: &Arc<Shell>, app: &AppHandle, prune: bool) {
    let launch = if may_index(shell, Engine::Swift) { shell.swift_launch(prune) } else { None };
    shell.status.lock().unwrap().set_enabled(Engine::Swift, launch.is_some());
    *shell.swift_launch_ready.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = launch.clone();
    let (turns, running) = {
        let mut turns = shell.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let actions = turns.want_swift(launch.is_some());
        (actions, turns.swift_running())
    };
    let none_to_take = turns.is_empty();
    take_turns(shell, app, turns);
    // Already running: the same folders sync again, other ones start it anew.
    if none_to_take && running {
        if let Some(launch) = launch {
            if let Err(error) = shell.swift_index.run(&launch) {
                set_status(app, &format!("Indexing couldn't start: {error}"));
            }
        }
    }
    changed(app);
}

/// Deletes the code index once code search is off (the helpers have let it go: the search service closes it when its
/// code folders go, an index helper without code folders never opens it). Tried for a while (Windows won't delete a
/// file still open), then at the next start.
fn delete_code_index(shell: &Arc<Shell>) {
    let shell = shell.clone();
    std::thread::spawn(move || {
        for _ in 0..30 {
            if !shell.code_folders().is_empty() {
                return;   // turned on again meanwhile
            }
            let files = shell.code_index_files();
            if files.iter().all(|file| !file.exists() || std::fs::remove_dir_all(file).is_ok()) {
                let _ = shell.update_settings(|settings| {
                    settings.delete_code_index = false;
                    Ok(())
                });
                return;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

fn stop_helpers(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>();
    shell.adopt_stop.store(true, Ordering::SeqCst);
    stop_download(&shell.search_run, &shell.search_thread);
    shell.swift_index.stop();
    shell.rust_index.stop();
    shell.searchers.stop();
    stop_purpose_download(&shell);
}

/// Ends the descriptions' model download, if one runs, and waits for it: its curl is killed, so none outlives the program.
fn stop_purpose_download(shell: &Shell) {
    stop_download(&shell.purpose_run, &shell.purpose_thread);
}

fn stop_download(run: &Ordered<DownloadRun>, thread: &Ordered<Option<std::thread::JoinHandle<()>>>) {
    /// The longest the caller (which may be the main thread) waits for the download's thread. It looks at the stop flag every
    /// 250 ms while curl runs and between the 8 MB pieces of a checksum, so it is gone in well under this; past it the
    /// thread is let go (curl is already killed, and the thread ends when it next looks).
    const LONGEST_WAIT: Duration = Duration::from_secs(2);
    run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).stop.store(true, Ordering::SeqCst);
    let thread = thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(thread) = thread {
        let began = Instant::now();
        while !thread.is_finished() && began.elapsed() < LONGEST_WAIT {
            std::thread::sleep(Duration::from_millis(10));
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Ends the download and tells the page there is none. What it had fetched (`.part`, which can be most of 1.3 GB) and a whole
/// model file are left: only the delete command throws bytes away, and a part is picked up where it stopped if the model is
/// switched on again. For when nobody wants the model any more.
fn discard_download(
    folder: &Path,
    run: &Ordered<DownloadRun>,
    thread: &Ordered<Option<std::thread::JoinHandle<()>>>,
    state: &Ordered<Value>,
) {
    stop_download(run, thread);
    let part = folder.join(format!("{}.part", models::purpose().file));
    // A curl a dead program left on the part would go on writing it: ended (only its id file goes, not the part).
    models::end_orphan(&part);
    *state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = json!({"state": "none"});
}

/// After any change to the settings that can end the want for descriptions (a folder's levels switched, a folder removed, code
/// search turned off): when no folder has them on, the download goes.
fn discard_unwanted_purpose_download(shell: &Shell) {
    let _deciding = shell.purpose_decide.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !purpose_wanted(&shell.settings, &shell.options) {
        discard_download(&shell.options.own_models, &shell.purpose_run, &shell.purpose_thread, &shell.purpose_model);
    }
}

/// Fetches the model when descriptions are wanted (and, with `only_if_absent`, when it isn't whole here), deciding under the
/// same lock as `discard_unwanted_purpose_download`.
fn fetch_purpose_model_if_wanted(app: &AppHandle, only_if_absent: bool) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    // Not before DigUp's folder has been looked at (`adopt_digups_models`, which asks again when it is done).
    if shell.adopting.load(Ordering::SeqCst) {
        return;
    }
    let _deciding = shell.purpose_decide.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let wanted = purpose_wanted(&shell.settings, &shell.options);
    if wanted && (!only_if_absent || models::present(&shell.options.own_models, models::purpose()).is_none()) {
        fetch_purpose_model(app);
    }
}

/// Runs a download's body so that a panic ends in a failed state (and a new download may start: the start refuses while the
/// state says "checking" or "downloading") instead of leaving it as it was. Only the newest download writes the state. Gives
/// back whether the body panicked. (A release build aborts on a panic, as its profile says; this holds in builds that unwind.)
fn guarded_download(state: &Ordered<Value>, run: &Ordered<DownloadRun>, generation: u64, body: impl FnOnce()) -> bool {
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).is_err();
    if panicked {
        let current = run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation == generation;
        if current {
            *state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                json!({"state": "failed", "why": "the download stopped without saying why"});
        }
    }
    panicked
}

fn quit(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW) {
        remember_place(&window);
    }
    app.state::<Arc<Shell>>().quitting.store(true, Ordering::SeqCst);
    stop_helpers(app);
    app.exit(0);
}

// MARK: Windows

/// The panel's window, hidden: fitted to the panel, or filling the screen with the panel centered in it.
fn make_panel(app: &AppHandle, centered: bool) -> tauri::Result<()> {
    let (label, page) = if centered { (CENTERED_PANEL, "index.html?fills") } else { (PANEL, "index.html") };
    let panel = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .title("RayDex")
        .inner_size(PANEL_WIDTH, FIELD_HEIGHT)
        .decorations(false)
        .transparent(true)
        .shadow(true)
        // GTK 3 makes a window that can't be resized at least 200 px tall when its content has no height of its own (a
        // web view's), so the field alone wouldn't fit; resizable, it takes the size asked for. It has no edges to drag.
        .resizable(cfg!(target_os = "linux"))
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .visible_on_all_workspaces(true)
        .skip_taskbar(true)
        .visible(false)
        .build()?;
    #[cfg(target_os = "linux")]
    if centered {
        wayland::track(&panel);
    }
    *app.state::<Arc<Shell>>().panel_label.lock().unwrap() = label;
    let app = app.clone();
    panel.on_window_event(move |event| {
        // Like Spotlight: it steps away when you click elsewhere.
        if let WindowEvent::Focused(false) = event {
            if !app.state::<Arc<Shell>>().options.debug_show {
                hide_panel(app.clone());
            }
        }
    });
    Ok(())
}

fn panel_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    let label = *app.state::<Arc<Shell>>().panel_label.lock().unwrap();
    app.get_webview_window(label)
}

/// Settings turned centering on or off: the panel's window is made the other way (a window can't change between the
/// two), then the old one goes.
fn remake_panel(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let old = panel_window(app);
    if old.as_ref().is_some_and(|panel| (panel.label() == CENTERED_PANEL) == shell.centers_panel()) {
        return;
    }
    if let Err(error) = make_panel(app, shell.centers_panel()) {
        eprintln!("digup-shell: can't make the panel: {error}");
        return;
    }
    if let Some(old) = old {
        let _ = old.destroy();
    }
}

fn show_panel(app: &AppHandle) {
    if !app.state::<Arc<Shell>>().is_set_up() {
        later(app, |app| {
            let _ = show_setup(app);
        });
        return;
    }
    let Some(panel) = panel_window(app) else { return };
    // On the screen with the pointer, centered, a fifth of the way down: the page puts it there in a window that fills
    // the screen (GTK keeps the window maximized while it's hidden). Elsewhere on Wayland the desktop places it.
    if panel.label() == CENTERED_PANEL {
        let _ = panel.maximize();
    } else if let Ok(pointer) = app.cursor_position() {
        if let Ok(Some(screen)) = app.monitor_from_point(pointer.x, pointer.y) {
            let width = (PANEL_WIDTH * screen.scale_factor()) as i32;
            let x = screen.position().x + (screen.size().width as i32 - width) / 2;
            let y = screen.position().y + (screen.size().height as f64 * 0.2) as i32;
            let _ = panel.set_position(PhysicalPosition::new(x, y));
        }
    }
    let _ = panel.show();
    let _ = panel.set_focus();
    let _ = panel.emit("panel-shown", ());
    // The Rust searcher starts and loads its model now, while the person types.
    let shell = app.state::<Arc<Shell>>().inner().clone();
    if !shell.quitting.load(Ordering::SeqCst) && shell.model_wants().text && (!shell.code_folders().is_empty() || !shell.folders().is_empty()) {
        tauri::async_runtime::spawn(async move { shell.searchers.warm().await });
    }
    if cfg!(debug_assertions) {
        println!("panel: shown");
    }
}

fn toggle_panel(app: &AppHandle) {
    match panel_window(app) {
        Some(panel) if panel.is_visible().unwrap_or(false) => hide_panel(app.clone()),
        _ => show_panel(app),
    }
}

/// The window: searches bigger than the panel (kind filters, a grid of pictures, the preview beside it), the home
/// DigUp opens to by hand, and its menu (Choose Folders, Index Now, Settings, Quit) where a desktop has no tray. It's
/// made when it opens and gone when it closes, so a closed window costs nothing. A search the panel hands over is in
/// `window_search`: a new window takes it as it loads, an open one is told.
fn show_window(app: &AppHandle) -> tauri::Result<()> {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    if let Some(window) = app.get_webview_window(WINDOW) {
        let search = shell.window_search.lock().unwrap().take();
        if let Some((query, kind)) = search {
            let _ = window.emit("window-search", json!({"query": query, "kind": kind}));
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    // Debug runs look at it hidden: a window on screen takes the keyboard.
    let hidden = shell.options.debug_window.is_some() && !shell.options.debug_show;
    let mut builder = WebviewWindowBuilder::new(app, WINDOW, WebviewUrl::App("window.html".into()))
        .title("RayDex")
        .min_inner_size(820.0, 520.0)
        .visible(false);
    // Where it was left, at the size it had, while that's still on a screen; else sized to this screen, centered.
    let place = shell.settings.lock().unwrap().window.clone().filter(|place| place.width >= 820.0 && place.height >= 520.0);
    let position = place.as_ref().and_then(|place| place.x.zip(place.y)).filter(|&(x, y)| {
        app.monitor_from_point(f64::from(x) + 40.0, f64::from(y) + 20.0).ok().flatten().is_some()
    });
    match &place {
        Some(place) => builder = builder.inner_size(place.width, place.height).maximized(place.maximized),
        None => {
            let (width, height) = window_size(app);
            builder = builder.inner_size(width, height);
        }
    }
    if position.is_none() {
        builder = builder.center();
    }
    let window = builder.build()?;
    if let Some((x, y)) = position {
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
    if !hidden {
        let _ = window.show();
        let _ = window.set_focus();
    }
    let closing = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { .. } = event {
            remember_place(&closing);
        }
    });
    Ok(())
}

/// Keeps the window's place as it closes (and as DigUp quits with it open), for the next time; not a hidden debug
/// run's.
fn remember_place(window: &tauri::WebviewWindow) {
    let shell = window.state::<Arc<Shell>>();
    if !window.is_visible().unwrap_or(false) {
        return;
    }
    // What the window says is asked before the settings' lock is taken: some of it is the main thread's to answer
    // (locks.rs).
    let maximized = window.is_maximized().unwrap_or(false);
    let reported = *shell.window_inner.lock().unwrap();
    let size = if maximized {
        None
    } else {
        reported.or_else(|| {
            window.inner_size().ok().zip(window.scale_factor().ok())
                .map(|(size, scale)| size.to_logical::<f64>(scale)).map(|size| (size.width, size.height))
        })
    };
    let position = if maximized || shell.wayland { None } else { window.outer_position().ok() };
    // A window's place that can't be written is not worth an error: the next move writes it again.
    let _ = shell.update_settings(|settings| {
        let mut place = settings.window.clone().unwrap_or_default();
        place.maximized = maximized;
        // A maximized window keeps the size and place it comes back to.
        if let Some((width, height)) = size {
            (place.width, place.height) = (width, height);
        }
        if let Some(position) = position {
            (place.x, place.y) = (Some(position.x), Some(position.y));
        }
        settings.window = Some(place);
        Ok(())
    });
}

/// The window's size: 1040 × 700, or less on a small screen (a laptop's 1366 × 768 at 125% has 1093 × 614 to show
/// it in), but never under its least, 820 × 520.
fn window_size(app: &AppHandle) -> (f64, f64) {
    let screen = app.cursor_position().ok().and_then(|pointer| app.monitor_from_point(pointer.x, pointer.y).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(screen) = screen else { return (1040.0, 700.0) };
    let area = screen.work_area().size.to_logical::<f64>(screen.scale_factor());
    ((area.width * 0.9).clamp(820.0, 1040.0), (area.height * 0.9).clamp(520.0, 700.0))
}

/// Code search's folders: setup's folder list for code, with Save.
fn show_code_folders(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("code-folders") {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(app, "code-folders", WebviewUrl::App("setup.html?code".into()))
        .title("Code Folders")
        .inner_size(720.0, 600.0)
        .resizable(false)
        .maximizable(false)
        .center()
        .build()?;
    Ok(())
}

/// The setup window (first launch, and Choose Folders… later). Debug runs that click through it keep it hidden.
fn show_setup(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("setup") {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let hidden = app.state::<Arc<Shell>>().options.debug_setup;
    WebviewWindowBuilder::new(app, "setup", WebviewUrl::App("setup.html".into()))
        .title("Set up RayDex")
        .inner_size(720.0, 600.0)
        .resizable(false)
        .maximizable(false)
        .center()
        .visible(!hidden)
        .build()?;
    Ok(())
}

/// Settings: opening at login, centering the panel (where the desktop places windows), and where the shortcut is.
fn show_settings(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("settings") {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    let options = &app.state::<Arc<Shell>>().options;
    WebviewWindowBuilder::new(app, "settings", WebviewUrl::App("settings.html".into()))
        .title("RayDex Settings")
        .inner_size(660.0, 620.0)
        .resizable(false)
        .maximizable(false)
        .center()
        .visible(!options.debug_settings || options.debug_show)
        .build()?;
    Ok(())
}

/// What the Settings window shows.
#[tauri::command]
fn settings_info(app: AppHandle, shell: State<'_, Arc<Shell>>) -> Value {
    let settings = shell.settings.lock().unwrap().clone();
    json!({
        "openAtLogin": shell.opens_at_login() && app.autolaunch().is_enabled().unwrap_or(false),
        "canOpenAtLogin": shell.opens_at_login(),
        "centered": shell.settings.lock().unwrap().center_panel,
        "processorOnly": settings.processor_only,
        // Windows' tray reports clicks (Linux's open the menu, a Mac's too).
        "canChooseTrayClick": cfg!(windows),
        "trayClick": if settings.tray_click == "panel" { "panel" } else { "window" },
        "canCenter": shell.wayland,
        "hotkey": shell.hotkey_text(),
        "shortcut": {"method": shell.shortcut.name(), "command": hotkey::toggle_command()},
        "folders": shell.folders(),
        "skipped": settings.skipped,
        "skipTypes": settings.skip_types,
        "indexHours": {"on": settings.index_hours_on, "start": settings.index_hours.start, "end": settings.index_hours.end},
        "storage": storage(&shell),
        "describeDocuments": settings.describe_documents,
        "pdfEngine": settings.pdf_engine,
        "code": {
            "folders": shell.code_folders(),
            "skipped": settings.code_skipped,
            "structure": settings.code_enhance.iter().filter(|(_, on)| on.structure).map(|(folder, _)| folder.clone()).collect::<Vec<_>>(),
            "purpose": settings.code_enhance.iter().filter(|(_, on)| on.structure && on.purpose).map(|(folder, _)| folder.clone()).collect::<Vec<_>>(),
            "purposeModel": shell.purpose_model_state(),
            "editor": if settings.code_editor == "default" { "default" } else {
                editors::chosen(&settings.code_editor).map(|found| found.editor.id).unwrap_or("default")
            },
            "editors": editors::installed().iter().map(|found| json!({"id": found.editor.id, "name": found.editor.name}))
                .collect::<Vec<_>>(),
        },
        "openWith": open_with_list(&settings),
        "state": shell.snapshot(),
        "updateChecks": !settings.update_checks_off,
        "installsUpdates": updates::installs_itself(),
        "version": app.package_info().version.to_string(),
        "licenses": licenses_file(&app).is_some(),
        "debug": shell.options.debug_settings,
    })
}

/// The most folders and files `folder_bytes` looks at: the engine's folders hold a handful of files.
const MOST_STORAGE_ENTRIES: usize = 10_000;
/// How deep `folder_bytes` goes below the folder.
const MOST_STORAGE_DEPTH: usize = 4;

/// What the files in `folder` and below it take on disk (their sizes, links not followed). A folder that is not there is 0.
fn folder_bytes(folder: &Path) -> u64 {
    let mut total = 0;
    let mut seen = 0;
    let mut pending = vec![(folder.to_path_buf(), 0usize)];
    while let Some((folder, depth)) = pending.pop() {
        let Ok(listing) = std::fs::read_dir(&folder) else { continue };
        for entry in listing.flatten() {
            seen += 1;
            if seen > MOST_STORAGE_ENTRIES {
                return total;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_file() {
                total += entry.metadata().map_or(0, |file| file.len());
            } else if kind.is_dir() && depth < MOST_STORAGE_DEPTH {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    total
}

/// What the two indexes take: (documents, code). Documents are the Swift engine's `index.sqlite` (with its log and shared
/// memory file, beside it in the index folder) and the Rust engine's `text/main` folder; code is the Rust engine's
/// `text/code` folder. Whatever is in those folders counts.
fn storage_bytes(index: &Path) -> (u64, u64) {
    let swift: u64 = std::fs::read_dir(index)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| name.starts_with("index.sqlite")))
        .filter_map(|entry| entry.metadata().ok())
        .filter(|file| file.is_file())
        .map(|file| file.len())
        .sum();
    let text = options::text_index(index);
    (swift + folder_bytes(&text.join("main")), folder_bytes(&text.join("code")))
}

/// Where the model and the index are, and how big the index is on disk.
fn storage(shell: &Shell) -> Value {
    let index = &shell.options.index;
    let (documents, code) = storage_bytes(index);
    json!({
        "index": index.display().to_string(),
        "indexBytes": documents,
        "codeBytes": code,
        "models": shell.options.own_models.display().to_string(),
    })
}

/// Settings → General, recording a new shortcut: the current one is let go meanwhile (`held`), so that pressing it
/// reaches the page instead of opening the panel, and taken again after.
#[tauri::command]
fn hold_hotkey(app: AppHandle, shell: State<'_, Arc<Shell>>, held: bool) {
    if shell.shortcut != Method::Grab {
        return;
    }
    let hotkey = shell.hotkey();
    let shortcuts = app.global_shortcut();
    if held {
        let _ = shortcuts.unregister(hotkey.as_str());
    } else if !shortcuts.is_registered(hotkey.as_str()) {
        let _ = shortcuts.register(hotkey.as_str());
    }
}

/// Settings → General: a new shortcut for the panel, where DigUp grabs it itself (Windows, X11; GNOME and KDE keep it in
/// their own settings). The new one is registered before the old one goes, so one another app holds is refused and the
/// old one stays. Returns the shortcut as it's shown.
#[tauri::command]
fn set_hotkey(app: AppHandle, shell: State<'_, Arc<Shell>>, hotkey: String) -> Result<String, String> {
    if shell.shortcut != Method::Grab {
        return Err("This desktop keeps the shortcut in its own settings.".into());
    }
    let old = shell.hotkey();
    if hotkey != old {
        let shortcuts = app.global_shortcut();
        shortcuts.register(hotkey.as_str())
            .map_err(|_| format!("{} can't be used: another app may have it.", shortcut_text(&hotkey)))?;
        // Saved before the old one goes: if the save fails the new one is let go again, and the old one is still the shortcut.
        let new = hotkey.clone();
        if let Err(error) = shell.update_settings(|settings| {
            settings.hotkey = hotkey;
            Ok(())
        }) {
            let _ = shortcuts.unregister(new.as_str());
            return Err(error);
        }
        if shortcuts.is_registered(old.as_str()) {
            let _ = shortcuts.unregister(old.as_str());
        }
    }
    Ok(shell.hotkey_text())
}

/// Settings → Folders: stops searching a folder (and what's skipped inside it); its files leave the index.
#[tauri::command]
fn remove_folder(app: AppHandle, shell: State<'_, Arc<Shell>>, folder: String) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            let inside = |path: &str| Path::new(path).starts_with(&folder);
            settings.folders.retain(|path| path != &folder);
            settings.skipped.retain(|path| !inside(path));
            Ok(())
        })?;
    }
    shell.prune.store(true, Ordering::SeqCst);
    apply_folders(&app);
    Ok(())
}

/// The folders with code offered for code search: only `--offer-code`'s, none otherwise. Nothing is suggested from the
/// home folder, so macOS never asks for a folder nobody picked.
fn offered_code(shell: &Shell) -> Vec<String> {
    shell.options.offered_code.iter().flatten().map(|folder| folder.display().to_string()).collect()
}

/// The code folders window (setup's folder list for code): the folders with code it offers, those chosen, and the
/// folders skipped in them.
#[tauri::command]
async fn code_setup_info(shell: State<'_, Arc<Shell>>) -> Result<Value, String> {
    let shell = shell.inner().clone();
    let offered = offered_code(&shell);
    Ok(json!({
        "code": true,
        "setUp": true,
        "offered": offered,
        "chosen": shell.code_folders(),
        "skipped": shell.settings.lock().unwrap().code_skipped.clone(),
    }))
}

/// The code folders window's Save: the folders whose code is searched (code search starts with the first; none turns
/// it off), and the folders skipped in them.
#[tauri::command]
async fn set_code_folders(app: AppHandle, shell: State<'_, Arc<Shell>>, folders: Vec<String>, skipped: Vec<String>)
    -> Result<(), String> {
    if folders.is_empty() {
        return turn_off_code(app, shell).await;
    }
    {
        shell.update_settings(|settings| {
            if settings.code_folders.iter().any(|folder| !folders.contains(folder)) {
                shell.prune.store(true, Ordering::SeqCst);
            }
            settings.code_folders = folders;
            settings.forget_enhance_of_removed_folders();
            settings.code_skipped = skipped;
            settings.delete_code_index = false;
            Ok(())
        })?;
    }
    // A folder that had descriptions on may be gone: no folder wanting them ends the download.
    discard_unwanted_purpose_download(&shell);
    apply_folders(&app);
    Ok(())
}

#[tauri::command]
fn choose_code_folders(app: AppHandle) {
    later(&app, |app| {
        let _ = show_code_folders(app);
    });
}

/// Settings → Code: stops searching the code in a folder (its files leave the code index).
#[tauri::command]
async fn remove_code_folder(app: AppHandle, shell: State<'_, Arc<Shell>>, folder: String) -> Result<(), String> {
    let off = shell.update_settings(|settings| {
        settings.remove_code_folder(&folder);
        Ok(settings.code_folders.is_empty())
    })?;
    if off {
        return turn_off_code(app, shell).await;
    }
    discard_unwanted_purpose_download(&shell);
    shell.prune.store(true, Ordering::SeqCst);
    apply_folders(&app);
    Ok(())
}

/// Settings → Code → Turn Off Code Search: no code folders, and the code index is deleted once the helpers let it go
/// (the search service closes it on hearing there are none; the index helper starts again without it).
#[tauri::command]
async fn turn_off_code(app: AppHandle, shell: State<'_, Arc<Shell>>) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            settings.code_folders.clear();
            settings.code_skipped.clear();
            settings.code_enhance.clear();
            settings.delete_code_index = true;
            Ok(())
        })?;
    }
    let shell = shell.inner().clone();
    discard_unwanted_purpose_download(&shell);
    let folders = search_folders(&shell);
    tauri::async_runtime::spawn(async move {
        shell.searchers.set_folders(folders).await;
        // The searcher lets go of the code index; and the Rust indexer is stopped rather than asked to sync, because one
        // still reading code holds the code index until it's done.
        shell.searchers.reload().await;
        shell.rust_index.stop();
        watch_folders(&app);
        delete_code_index(&shell);
    });
    Ok(())
}

/// The window's divider: how wide the preview was left (None: the default).
#[tauri::command]
fn set_preview_width(shell: State<'_, Arc<Shell>>, width: Option<f64>) -> Result<(), String> {
    shell.update_settings(|settings| settings.set_preview_width(width))
}

/// Settings → General: what a click on the tray icon does ("window" or "panel").
#[tauri::command]
fn set_tray_click(shell: State<'_, Arc<Shell>>, click: String) -> Result<(), String> {
    shell.update_settings(|settings| {
        settings.tray_click = if click == "panel" { click } else { String::new() };
        Ok(())
    })
}

/// Check for Updates… (the tray, the window's ⋯, Settings): the answer is shown, and an update found is offered.
#[tauri::command]
async fn check_for_updates(app: AppHandle) {
    updates::check(&app, true).await;
}

/// "Update to RayDex X…" (the tray, the window's status bar and ⋯): what's new, then Install and Restart.
#[tauri::command]
fn offer_update(app: AppHandle) {
    updates::offer(&app);
}

/// Settings → General: "Check for updates automatically".
#[tauri::command]
fn set_update_checks(shell: State<'_, Arc<Shell>>, on: bool) -> Result<(), String> {
    shell.update_settings(|settings| {
        settings.update_checks_off = !on;
        Ok(())
    })
}

/// Settings → Code: the editor code results open in (an editor's id, or "default" for the file's default app).
#[tauri::command]
fn set_code_editor(shell: State<'_, Arc<Shell>>, editor: String) -> Result<(), String> {
    shell.update_settings(|settings| {
        settings.code_editor = editor;
        Ok(())
    })
}

/// Settings → Code: "Understand classes and methods" for one code folder. The engine is given the new choice at once.
#[tauri::command]
async fn set_structure(app: AppHandle, shell: State<'_, Arc<Shell>>, folder: String, on: bool) -> Result<(), String> {
    if !shell.code_folders().contains(&folder) {
        return Err(format!("{folder} isn't one of the code folders"));
    }
    let changed = shell.update_settings(|settings| {
        let before = settings.code_enhance.get(&folder).copied().unwrap_or_default();
        let mut now = before;
        now.structure = on;
        // The descriptions need the structure level: they go when it does.
        if !on {
            now.purpose = false;
        }
        if now == crawl::Enhance::default() {
            settings.code_enhance.remove(&folder);
        } else {
            settings.code_enhance.insert(folder.clone(), now);
        }
        Ok(before != now)
    })?;
    if changed {
        // Switching the structure level off switches the descriptions off with it.
        discard_unwanted_purpose_download(&shell);
        tell_searchers(&app);
        run_index(&app);
    }
    Ok(())
}

/// Settings → Code: "Describe what each method does" for one code folder. Only where the structure level is on. Switching it
/// on fetches the model first if it isn't here (1.3 GB, once, from the pinned address); the engine is told when it is.
/// Switching it off needs nothing more: the engine deletes its file when no folder has the level on.
#[tauri::command]
async fn set_purpose(app: AppHandle, shell: State<'_, Arc<Shell>>, folder: String, on: bool) -> Result<(), String> {
    if !shell.code_folders().contains(&folder) {
        return Err(format!("{folder} isn't one of the code folders"));
    }
    let changed = shell.update_settings(|settings| {
        let before = settings.code_enhance.get(&folder).copied().unwrap_or_default();
        if on && !before.structure {
            return Err("Understand classes and methods has to be on first".to_string());
        }
        let mut now = before;
        now.purpose = on;
        if now == crawl::Enhance::default() {
            settings.code_enhance.remove(&folder);
        } else {
            settings.code_enhance.insert(folder.clone(), now);
        }
        Ok(before != now)
    })?;
    if changed {
        if on {
            descriptions_switched_on(&app, &shell)?;
        } else {
            // Nobody wants the model any more: the download ends and what it had fetched goes (it can be most of 1.3 GB).
            discard_unwanted_purpose_download(&shell);
        }
        tell_searchers(&app);
        run_index(&app);
    }
    Ok(())
}

/// Something that needs the descriptions' model was switched on: the model is wanted (and the text half it needs), as if it
/// had been switched on in Settings → Models, and is fetched if it isn't here (1.3 GB, once, from the pinned address).
fn descriptions_switched_on(app: &AppHandle, shell: &Shell) -> Result<(), String> {
    let there = on_disk_in(&shell.options);
    let changes = shell.update_settings_if_changed(|settings| {
        let before = settings.models;
        let changes = model_choices::dependents_switched_on(settings, there);
        let changed = settings.models != before;
        Ok((changes, changed))
    })?;
    if changes.iter().any(|(id, _)| *id != models::Id::Purpose) {
        // The text half came on with it: the helpers and the downloads follow.
        models_applied(app);
    } else {
        fetch_purpose_model_if_wanted(app, false);
        emit_models(app);
    }
    Ok(())
}

/// Settings → Folders: "Describe documents". The Rust engine writes one or two sentences on what each document it reads is
/// about, with the model the code folders' descriptions use, and a search by gist finds the document by them. Off by default.
/// Switching it on fetches the model first if it isn't here (1.3 GB, once, from the pinned address, as `set_purpose` does);
/// the engine is given the new choice at once and writes the descriptions at low priority once the words and the meaning are
/// done. Switching it off takes the descriptions out of the index (the engine does that when it starts with the level off)
/// and, when no code folder wants the model either, ends the download and deletes what it had. A control for it would go in
/// Settings → Folders, under the list of file types to leave out.
#[tauri::command]
async fn set_describe_documents(app: AppHandle, shell: State<'_, Arc<Shell>>, on: bool) -> Result<(), String> {
    let changed = set_describe_documents_in(&shell.save_lock, &shell.settings, &shell.settings_path, on)?;
    if changed {
        if on {
            descriptions_switched_on(&app, &shell)?;
        } else {
            discard_unwanted_purpose_download(&shell);
        }
        // The engine reads its config at its start: it is started again with the new choice, as for a code folder's levels.
        run_index(&app);
    }
    Ok(())
}

/// Saves `describeDocuments` as `on` through the one way settings are saved, and says whether it changed (an unchanged
/// choice writes nothing).
fn set_describe_documents_in(save_lock: &Ordered<()>, settings: &Ordered<Settings>, path: &Path, on: bool) -> Result<bool, String> {
    update_settings_if_changed_in(save_lock, settings, path, |settings| {
        if settings.describe_documents == on {
            return Ok((false, false));
        }
        settings.describe_documents = on;
        Ok((true, true))
    })
}

/// Settings → Code: the model's download again, after it failed or was left unfinished.
#[tauri::command]
fn retry_purpose_model(app: AppHandle, shell: State<'_, Arc<Shell>>) {
    // Descriptions are on and the model was switched off in Models: the button there reads "Switch on", and does.
    let (dependents, wanted) = (dependents_want_purpose_now(&shell), shell.model_wants().purpose);
    if dependents && !wanted {
        let _ = descriptions_switched_on(&app, &shell);
        return;
    }
    fetch_purpose_model_if_wanted(&app, false);
}

/// The searchers are told what is searched as it is now (the flag for the re-rank is part of it).
fn tell_searchers(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let folders = search_folders(&shell);
    tauri::async_runtime::spawn(async move { shell.searchers.set_folders(folders).await });
}

/// A model download that was left unfinished (the program quit, the network failed) goes on a minute after the program
/// starts, for as long as a code folder has descriptions on and the model isn't whole. Never for a person who has not asked
/// for them: with no folder switched on this does nothing, so a first launch downloads nothing.
fn resume_purpose_model(app: &AppHandle) {
    const AFTER: Duration = Duration::from_secs(60);
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(AFTER);
        let shell = app.state::<Arc<Shell>>().inner().clone();
        if shell.quitting.load(Ordering::SeqCst) {
            return;
        }
        fetch_purpose_model_if_wanted(&app, true);
    });
}

/// The descriptions' model is fetched when it is wanted and not here, one download at a time, on a thread of its own. The
/// engine gets it (a new config) when it is whole.
fn fetch_purpose_model(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let folder = shell.options.own_models.clone();
    {
        let mut state = shell.purpose_model.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(state["state"].as_str(), Some("downloading" | "checking" | "queued")) {
            return;
        }
        *state = json!({"state": "checking"});
    }
    let run = shell.purpose_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).begin();
    let app = app.clone();
    let handle = std::thread::spawn(move || {
        let shell = app.state::<Arc<Shell>>().inner().clone();
        if guarded_download(&shell.purpose_model, &shell.purpose_run, run.generation, || download_purpose_model(&app, &shell, &folder, &run)) {
            let _ = app.emit("purpose-model", shell.purpose_model_state());
        }
    });
    *shell.purpose_thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
}

/// The download thread's work: check what is here, or fetch it, and say how it went.
fn download_purpose_model(app: &AppHandle, shell: &Arc<Shell>, folder: &Path, run: &DownloadRun) {
    // A download that was let go (the wait for it ran out) and a newer one may run together for a moment: only the
    // newest says anything, so an old end can't write over what the new one is doing.
    let say = |state: Value| -> bool {
        let current = shell.is_newest(&shell.purpose_run, run);
        if current {
            *shell.purpose_model.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = state;
            let _ = app.emit("purpose-model", shell.purpose_model_state());
        }
        current
    };
    let pin = models::purpose();
    // `folder` is the app's own (`Options::own_models`), never DigUp's: that one is only read (an earlier version wrote the
    // model there when the search model was DigUp's).
    // Only ever our own folder: DigUp's is read by `models::adopt_from` and nothing here may write there.
    debug_assert_eq!(folder, shell.options.own_models);
    // A model that is here and is the right one is only said to be ready (its sum is worked out here, off the page's thread).
    if models::verified_unless_stopped(folder, pin, &run.stop).is_some() {
        if say(json!({"state": "ready"})) {
            run_index(app);
        }
        return;
    }
    // The check was ended by a stop (or gave up waiting): nothing is known against the file, and a download must not start
    // on top of a model that may be whole.
    if run.stop.load(Ordering::SeqCst) {
        say(json!({"state": "none"}));
        return;
    }
    // One download at a time: this waits for the search model's, and says so.
    let Some(_turn) = models::Turn::take(&shell.download_busy, &run.stop, || {
        say(json!({"state": "queued"}));
    }) else {
        say(json!({"state": "none"}));
        return;
    };
    if !say(json!({"state": "downloading", "bytes": 0, "total": pin.bytes})) {
        return;
    }
    let url = pin.url();
    let fetch = models::Fetch { file: pin.file, url: &url, proto: "=https", bytes: pin.bytes, sha256: pin.sha256 };
    let told = std::sync::atomic::AtomicU64::new(0);
    let outcome = models::download_retrying(
        folder,
        &fetch,
        &run.stop,
        |bytes| {
            // At most about every 16 MB, and the last: the window asks nothing more often.
            if bytes == pin.bytes || bytes.saturating_sub(told.load(Ordering::Relaxed)) >= (16 << 20) {
                told.store(bytes, Ordering::Relaxed);
                say(json!({"state": "downloading", "bytes": bytes, "total": pin.bytes}));
            }
        },
        |why, _, offline| {
            let problem = if offline { format!("Waiting for the network: {why}") } else { why.to_string() };
            say(json!({"state": "downloading", "bytes": told.load(Ordering::Relaxed), "total": pin.bytes, "problem": problem}));
        },
        |wait| models::wait_unless_stopped(wait, &run.stop),
    );
    let state = match outcome {
        models::Outcome::Done => json!({"state": "ready"}),
        models::Outcome::Stopped => json!({"state": "none"}),
        // `download_retrying` ends only with these three: a break is waited out or becomes a `Failed`.
        models::Outcome::Failed(why) | models::Outcome::Dropped(why) | models::Outcome::Offline(why) | models::Outcome::Throttled(why, _) => json!({"state": "failed", "why": why}),
    };
    let ready = state["state"] == "ready";
    if say(state) && ready {
        run_index(app);
    }
}

// MARK: Models (Settings → Models, DECISIONS 17)

/// Everything the page shows about the models: each download, whether it is on, its state, and what is not indexed while the
/// Swift engine can't run.
fn models_view(shell: &Shell) -> Value {
    let wants = shell.model_wants();
    let folder = &shell.options.own_models;
    let there = on_disk_in(&shell.options);
    let progress = shell.search_progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let running = shell.search_thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|thread| !thread.is_finished());
    let purpose = shell.purpose_model_state();
    let items: Vec<Value> = models::TABLE
        .iter()
        .map(|pin| {
            let (on, present) = (wants.get(pin.id), there.get(pin.id));
            let shown = if pin.id == models::Id::Purpose {
                // The descriptions' model has its own download and its own state.
                let state = match purpose["state"].as_str() {
                    Some("none") | None => if present { "ready" } else { "none" },
                    Some(other) => other,
                };
                let state = if present && state != "downloading" { "ready" } else { state };
                model_choices::Shown {
                    state: ["none", "queued", "downloading", "checking", "ready", "failed"].into_iter().find(|known| *known == state).unwrap_or("none"),
                    bytes: purpose["bytes"].as_u64().unwrap_or(0),
                    why: purpose["why"].as_str().map(str::to_string),
                    problem: purpose["problem"].as_str().map(str::to_string),
                }
            } else {
                model_choices::shown_half(pin.id, present, on, running, &progress)
            };
            json!({
                "id": pin.id.key(), "title": pin.title, "enables": pin.enables, "size": pin.size_shown, "total": pin.bytes,
                "on": on, "present": present, "state": shown.state, "bytes": shown.bytes, "why": shown.why, "problem": shown.problem,
                "needs": pin.requires.map(|id| models::pin(id).title),
                "needsId": pin.requires.map(models::Id::key),
                // A file (or what a download left of one) may be deleted when nothing uses it. A link to another program's copy
                // is ours to remove: that takes our name for the file away and leaves the other's alone.
                "canDelete": (present || has_part(&shell.options.own_models, pin)) && check_delete(&shell.options, pin.id, on).is_ok(),
            })
        })
        .collect();
    let left: Vec<Value> = model_choices::left_out(wants, engines::Owners::of(&shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner)))
        .into_iter()
        .map(|left| {
            let title = models::pin(left.needs).title;
            let note = format!("Not indexed: {}. They need “{title}”.", left.what);
            json!({"what": left.what, "needs": left.needs.key(), "note": note})
        })
        .collect();
    json!({
        "folder": folder.display().to_string(), "items": items, "left": left,
        // Nothing chosen: only the words in files are searched.
        "basic": !wants.text,
    })
}

fn emit_models(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let _ = app.emit("models", models_view(&shell));
}

/// Once, off the page's thread, before any download may start: every model file of the pins table that ours lacks and DigUp's
/// Models folder has, and that the person has not switched off, is taken into OUR folder by `models::adopt_from`: a hard link
/// when that can be made (no space used, nothing fetched), else a copy, either one only after the file there has passed its
/// pinned SHA-256. DigUp's folder is only read. Afterwards the models are always ours: engines, downloads, Delete. A file that
/// is not the pinned model is not taken, and is downloaded as if it weren't there. `adopting` holds the downloads back until
/// this is done; at its end what was taken is applied (`models_applied`), or the downloads are asked for as chosen.
fn adopt_digups_models(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let shell = app.state::<Arc<Shell>>().inner().clone();
        let taken = take_digups_models(&shell);
        shell.adopting.store(false, Ordering::SeqCst);
        after_adoption(
            taken,
            || models_applied(&app),
            || {
                start_search_download(&app);
                fetch_purpose_model_if_wanted(&app, true);
            },
        );
    });
}

/// Whether `id` may be taken from DigUp's folder: not when the person has switched it off (a model that was deleted, or kept
/// apart, is not brought back: the folder is theirs from then on). The descriptions' model follows the text half, as
/// everywhere (`model_choices::wants`).
fn wanted_for_adoption(id: models::Id, wants: model_choices::Wants, choices: &settings::ModelChoices) -> bool {
    match id {
        models::Id::Purpose => wants.text && choices.purpose != Some(false),
        id => wants.get(id),
    }
}

/// What happens when the adoption is over: what was taken is applied to the helpers, the downloads and indexing; with none the
/// downloads are only asked for as chosen. Taken apart so that a test can say which.
fn after_adoption(taken: bool, apply: impl FnOnce(), ask: impl FnOnce()) {
    if taken { apply() } else { ask() }
}

/// Whether anything was taken. The leftovers of an earlier adoption go first (`models::take_from`).
fn take_digups_models(shell: &Shell) -> bool {
    let pins: Vec<&models::Pin> = models::TABLE.iter().collect();
    let Some(theirs) = shell.options.digup_models.as_deref() else {
        models::remove_adopt_leftovers(&shell.options.own_models, &pins);
        return false;
    };
    // Asked again by `take_from` just before each file is linked or copied, with what the person has chosen by then.
    let wanted = |pin: &models::Pin| {
        let choices = shell.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).models;
        wanted_for_adoption(pin.id, shell.model_wants(), &choices)
    };
    // The check of each file is one read of all of it (865 MB and 1.3 GB), read only, on this thread.
    let done = models::take_from(theirs, &shell.options.own_models, &pins, &shell.adopt_stop, wanted, |from, to| std::fs::hard_link(from, to));
    for (id, result) in &done {
        match result {
            models::Adopted::Failed(why) => eprintln!("digup-shell: {} wasn't taken from the other copy: {why}", models::pin(*id).file),
            models::Adopted::NotTheModel => eprintln!("digup-shell: {} in the other copy isn't the pinned model: not taken", models::pin(*id).file),
            _ => {}
        }
    }
    models::any_taken(&done)
}

/// Whether Delete may remove `id`'s files: not through a symbolic link, not while it is switched on. Gives the folder they are
/// in. A model that was taken from DigUp's is a second name for its file: removing ours leaves theirs as it is.
fn check_delete(options: &Options, id: models::Id, wanted: bool) -> Result<PathBuf, String> {
    let pin = models::pin(id);
    let folder = options.own_models.clone();
    if folder.join(pin.file).symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(format!("“{}” is a link, which RayDex won't delete. Remove it yourself.", pin.title));
    }
    if wanted {
        return Err(format!("“{}” is switched on. Switch it off first.", pin.title));
    }
    Ok(folder)
}

/// A download of `pin` left a part in `folder`.
fn has_part(folder: &Path, pin: &models::Pin) -> bool {
    folder.join(format!("{}.part", pin.file)).is_file() || folder.join(format!("{}.partial", pin.file)).is_file()
}

/// Removes what a download of `pin` left (its part, the id of its curl, the Swift helper's partial, an adoption's copy). The whole file is not
/// touched: only the delete command removes that.
fn remove_partial_files(folder: &Path, pin: &models::Pin) {
    let part = folder.join(format!("{}.part", pin.file));
    // A curl a dead program left on the part would write it again after it is removed.
    models::end_orphan(&part);
    let _ = std::fs::remove_file(&part);
    let _ = std::fs::remove_file(format!("{}.pid", part.display()));
    let _ = std::fs::remove_file(folder.join(format!("{}.partial", pin.file)));
    // A copy of an adoption that was cut short (see `models::adopt_from`): ours, so it goes with the rest.
    let _ = std::fs::remove_file(folder.join(format!("{}.adopt", pin.file)));
}

/// (Re)starts the thread that fetches the search model's halves that are chosen and not here, one after the other, and says
/// the state (`model_event`). What a half that is no longer chosen had fetched goes; a whole file stays.
fn start_search_download(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    // Not before DigUp's folder has been looked at (`adopt_digups_models`, which asks again when it is done).
    if shell.adopting.load(Ordering::SeqCst) {
        return;
    }
    // One start at a time: two that overlapped could each begin a run and one would lose its stop flag.
    let starting = shell.search_start.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let wants = shell.model_wants();
    let folder = shell.options.own_models.clone();
    // A half switched off keeps what it had fetched, as it keeps a whole file: only the delete command removes either.
    let missing: Vec<models::Id> =
        models::SEARCH_HALVES.into_iter().filter(|id| wants.get(*id) && models::present(&folder, models::pin(*id)).is_none()).collect();
    let running = shell.search_thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|thread| !thread.is_finished());
    // What it was started for and is not here yet: a half that has arrived since is no longer what it is fetching.
    let target: Vec<models::Id> = shell.search_progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner).target.iter()
        .copied().filter(|id| models::present(&folder, models::pin(*id)).is_none()).collect();
    // A download that is fetching just what is missing is not stopped for a change of something else.
    let plan = model_choices::plan_search_download(&missing, running.then_some(target.as_slice()));
    if plan == model_choices::Plan::Keep {
        drop(starting);
        emit_models(app);
        return;
    }
    stop_download(&shell.search_run, &shell.search_thread);
    *shell.search_progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        model_choices::SearchProgress { target: missing.clone(), ..model_choices::SearchProgress::default() };
    if plan == model_choices::Plan::Nothing {
        drop(starting);
        model_event(app, json!({"event": if wants.text { "done" } else { "off" }}));
        emit_models(app);
        return;
    }
    let run = shell.search_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).begin();
    let thread_app = app.clone();
    let handle = std::thread::spawn(move || {
        let shell = thread_app.state::<Arc<Shell>>().inner().clone();
        let body = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| download_search_halves(&thread_app, &shell, &folder, &run)));
        if body.is_err() && shell.is_newest(&shell.search_run, &run) {
            model_event(&thread_app, json!({"event": "error", "message": "the download stopped without saying why"}));
            emit_models(&thread_app);
        }
    });
    *shell.search_thread.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle);
    drop(starting);
    emit_models(app);
}

/// The download thread's work: each chosen half that is missing, with the shell's downloader, one transfer at a time (this
/// waits for the descriptions' model's if that is running). A half that arrives is used at once: the Rust engine starts
/// meaning with the text half, the Swift engine when both are in.
fn download_search_halves(app: &AppHandle, shell: &Arc<Shell>, folder: &Path, run: &DownloadRun) {
    let newest = || shell.is_newest(&shell.search_run, run);
    let progress = |change: &dyn Fn(&mut model_choices::SearchProgress)| {
        if newest() {
            change(&mut shell.search_progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        }
    };
    let say = |event: Value| {
        if newest() {
            model_event(app, event);
            emit_models(app);
        }
    };
    let wants = shell.model_wants();
    let chosen: Vec<models::Id> = models::SEARCH_HALVES.into_iter().filter(|id| wants.get(*id)).collect();
    let total: u64 = chosen.iter().map(|id| models::pin(*id).bytes).sum();
    let have = |chosen: &[models::Id]| -> u64 {
        chosen.iter().filter(|id| models::present(folder, models::pin(**id)).is_some()).map(|id| models::pin(*id).bytes).sum()
    };
    let Some(_turn) = models::Turn::take(&shell.download_busy, &run.stop, || {
        progress(&|state| state.waiting_for_turn = true);
        say(json!({"event": "queued"}));
    }) else {
        return;
    };
    progress(&|state| state.waiting_for_turn = false);
    for id in chosen.iter().copied() {
        let pin = models::pin(id);
        if models::present(folder, pin).is_some() {
            continue;
        }
        progress(&|state| state.current = Some((id, 0)));
        let before = have(&chosen);
        say(json!({"event": "progress", "all_bytes": before, "all_total": total}));
        let url = pin.url();
        let fetch = models::Fetch { file: pin.file, url: &url, proto: "=https", bytes: pin.bytes, sha256: pin.sha256 };
        let told = std::sync::atomic::AtomicU64::new(0);
        let outcome = models::download_retrying(
            folder,
            &fetch,
            &run.stop,
            |bytes| {
                // At most about every 8 MB, and the last: the pages ask nothing more often.
                if bytes == pin.bytes || bytes.saturating_sub(told.load(Ordering::Relaxed)) >= (8 << 20) {
                    told.store(bytes, Ordering::Relaxed);
                    progress(&|state| {
                        state.current = Some((id, bytes));
                        state.problem = None;
                    });
                    say(json!({"event": "progress", "all_bytes": before + bytes, "all_total": total}));
                }
            },
            |why, _, offline| {
                let problem = if offline { format!("Waiting for the network: {why}") } else { why.to_string() };
                progress(&|state| state.problem = Some(problem.clone()));
                say(json!({"event": if offline { "offline" } else { "retry" }, "message": problem}));
            },
            |wait| models::wait_unless_stopped(wait, &run.stop),
        );
        match outcome {
            models::Outcome::Done => {
                progress(&|state| state.current = None);
                emit_models(app);
                // A service that started before this file was here keeps saying "no model" until it ends: start it afresh.
                shell.searchers.stop();
                run_index(app);
            }
            // Stopped by a change of choice (the one that stopped it says the new state) or by quitting.
            models::Outcome::Stopped => return,
            models::Outcome::Failed(why) | models::Outcome::Dropped(why) | models::Outcome::Offline(why) | models::Outcome::Throttled(why, _) => {
                progress(&|state| {
                    state.failed = Some((id, why.clone()));
                    state.current = None;
                });
                say(json!({"event": "error", "message": why}));
                return;
            }
        }
    }
    say(json!({"event": "done"}));
}

/// After any change of the model choices: the helpers read the models folder (or none) as the choices now say, the downloads
/// follow what is wanted, and indexing starts again with it. Off the page's thread: stopping a search helper can take a while.
fn models_applied(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let shell = app.state::<Arc<Shell>>().inner().clone();
        let used = shell.used_models();
        shell.searchers.rust.set_models(&used);
        shell.searchers.swift.set_models(&used);
        // Each service starts again at its next question: one that found no model would go on saying so, and one that holds a
        // model that is switched off must let go of it.
        shell.searchers.stop();
        discard_unwanted_purpose_download(&shell);
        start_search_download(&app);
        fetch_purpose_model_if_wanted(&app, true);
        tell_searchers(&app);
        run_index(&app);
        emit_models(&app);
    });
}

/// Settings → Models: everything about the downloads.
#[tauri::command]
fn models_info(shell: State<'_, Arc<Shell>>) -> Value {
    models_view(&shell)
}

/// Settings → Models: a download switched on or off. On also switches on what it needs (the text half), and says so in the
/// answer's items; off also switches off what needs it (the text half: the pictures half and the descriptions' model), and leaves what uses the descriptions' model as it was. Off never deletes a
/// file: `delete_model` does, when the person asks.
#[tauri::command]
fn set_model(app: AppHandle, shell: State<'_, Arc<Shell>>, id: String, on: bool) -> Result<Value, String> {
    let id = models::Id::from_key(&id).ok_or_else(|| format!("{id} isn't a model"))?;
    let there = on_disk_in(&shell.options);
    // Saved first: the choices in memory change only if the file did.
    let changes = shell.update_settings_if_changed(|settings| {
        let before = settings.models;
        let changes = model_choices::turn(settings, id, on, there);
        let changed = settings.models != before;
        Ok((changes, changed))
    })?;
    if !changes.is_empty() {
        models_applied(&app);
    }
    Ok(models_view(&shell))
}

/// Settings → Models: the file of a model that is switched off, deleted to give its space back. Only when nothing wants it.
#[tauri::command]
async fn delete_model(app: AppHandle, shell: State<'_, Arc<Shell>>, id: String) -> Result<Value, String> {
    let id = models::Id::from_key(&id).ok_or_else(|| format!("{id} isn't a model"))?;
    let shell = shell.inner().clone();
    // The wait for the downloads' turn can take seconds: not on an async worker.
    tauri::async_runtime::spawn_blocking(move || delete_model_now(&app, &shell, id)).await.map_err(|error| error.to_string())?
}

fn delete_model_now(app: &AppHandle, shell: &Arc<Shell>, id: models::Id) -> Result<Value, String> {
    let pin = models::pin(id);
    let folder = check_delete(&shell.options, id, shell.model_wants().get(id))?;
    // Whatever is fetching it stops first, and no download starts while the files go (a switch on at the same moment waits
    // for the turn); a download that is still ending is waited for a few seconds.
    if id == models::Id::Purpose {
        stop_purpose_download(shell);
    } else {
        stop_download(&shell.search_run, &shell.search_thread);
    }
    let Some(_turn) = models::Turn::take_within(&shell.download_busy, Duration::from_secs(10)) else {
        return Err("Another model is downloading. Try again when it has finished, or switch it off.".to_string());
    };
    check_delete(&shell.options, id, shell.model_wants().get(id))?;
    remove_partial_files(&folder, pin);
    match std::fs::remove_file(folder.join(pin.file)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("can't delete {}: {error}", pin.file)),
    }
    if id == models::Id::Purpose {
        *shell.purpose_model.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = json!({"state": "none"});
    }
    drop(_turn);
    if id != models::Id::Purpose {
        // The other half may have been fetching: stopping the thread stopped it too.
        let app = app.clone();
        std::thread::spawn(move || start_search_download(&app));
    }
    let _ = app.emit("models", models_view(shell));
    Ok(models_view(shell))
}

/// Settings → Models: a download that failed or was left unfinished, again.
#[tauri::command]
fn retry_model(app: AppHandle, id: String) -> Result<(), String> {
    let id = models::Id::from_key(&id).ok_or_else(|| format!("{id} isn't a model"))?;
    if id == models::Id::Purpose {
        fetch_purpose_model_if_wanted(&app, false);
    } else {
        let app = app.clone();
        std::thread::spawn(move || start_search_download(&app));
    }
    Ok(())
}

/// Settings → Folders: the folders skipped inside the ones searched.
#[tauri::command]
fn set_skipped(app: AppHandle, shell: State<'_, Arc<Shell>>, skipped: Vec<String>) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            settings.skipped = skipped;
            Ok(())
        })?;
    }
    apply_folders(&app);
    Ok(())
}

/// Settings → Folders: file types to leave out, as typed ("heic, .txt").
#[tauri::command]
fn set_skip_types(app: AppHandle, shell: State<'_, Arc<Shell>>, types: String) -> Result<Vec<String>, String> {
    let mut list: Vec<String> = types
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|kind| kind.trim().trim_start_matches('.').to_lowercase())
        .filter(|kind| !kind.is_empty())
        .collect();
    list.dedup();
    let changed = shell.update_settings_if_changed(|settings| {
        if settings.skip_types == list {
            return Ok((false, false));
        }
        settings.skip_types = list.clone();
        Ok((true, true))
    })?;
    if !changed {
        return Ok(list);
    }
    apply_folders(&app);
    Ok(list)
}

/// Which engine reads Office files, web pages and rich text ("rust" or "swift"). Both engines plan again: the Rust engine's
/// config (its types) and the Swift engine's arguments (`--exclude-ext`) are rebuilt by `apply_folders`, and a running one
/// whose own differ is restarted. A control for it would go in Settings → Folders, beside `set_skip_types`.
#[tauri::command]
fn set_documents_engine(app: AppHandle, shell: State<'_, Arc<Shell>>, engine: settings::DocumentsEngine) -> Result<(), String> {
    let changed = shell.update_settings_if_changed(|settings| {
        if settings.documents_engine == engine {
            return Ok((false, false));
        }
        settings.documents_engine = engine;
        Ok((true, true))
    })?;
    if changed {
        apply_folders(&app);
    }
    Ok(())
}

/// Which engine reads PDFs ("swift", the default, or "rust"). Both engines plan again, as for `set_documents_engine`.
#[tauri::command]
fn set_pdf_engine(app: AppHandle, shell: State<'_, Arc<Shell>>, engine: settings::PdfEngine) -> Result<(), String> {
    let changed = shell.update_settings_if_changed(|settings| {
        if settings.pdf_engine == engine {
            return Ok((false, false));
        }
        settings.pdf_engine = engine;
        Ok((true, true))
    })?;
    if changed {
        apply_folders(&app);
    }
    Ok(())
}

/// Settings → Folders: "Index only at set hours".
#[tauri::command]
fn set_index_hours(app: AppHandle, shell: State<'_, Arc<Shell>>, on: bool, start: u32, end: u32) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            settings.index_hours_on = on;
            settings.index_hours = hours::Hours { start: start % 1440, end: end % 1440 };
            Ok(())
        })?;
    }
    held_now(&app);
    Ok(())
}

#[tauri::command]
fn set_open_at_login(app: AppHandle, shell: State<'_, Arc<Shell>>, on: bool) -> Result<(), String> {
    if !shell.opens_at_login() {
        return Err("not in a dev run".into());
    }
    let autolaunch = app.autolaunch();
    (if on { autolaunch.enable() } else { autolaunch.disable() }).map_err(|error| error.to_string())?;
    #[cfg(target_os = "linux")]
    if on {
        repair_login_entry(&app);
    }
    Ok(())
}

/// An AppImage unpacked with `--appimage-extract` and started through its AppRun has no $APPIMAGE, so the login entry
/// the autostart plugin writes names the inner binary. Started that way at login, WebKit can't find its helper
/// programs (their path is relative to the folder AppRun changes into) and DigUp dies before showing anything. The
/// entry is made to run AppRun instead.
#[cfg(target_os = "linux")]
fn repair_login_entry<M: Manager<Wry>>(app: &M) {
    if std::env::var_os("APPIMAGE").is_some() {
        return;
    }
    let Some(appdir) = std::env::var_os("APPDIR") else { return };
    let apprun = PathBuf::from(appdir).join("AppRun");
    if !apprun.is_file() {
        return;
    }
    let Ok(config) = app.path().config_dir() else { return };
    let path = config.join("autostart").join(format!("{}.desktop", app.package_info().name));
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    let fixed = with_exec(&text, &format!("\"{}\" --at-login", apprun.display()));
    if fixed != text {
        if let Err(error) = std::fs::write(&path, fixed) {
            eprintln!("digup-shell: can't fix the login entry: {error}");
        }
    }
}

/// A desktop entry with its Exec line replaced.
#[cfg(any(target_os = "linux", test))]
fn with_exec(text: &str, exec: &str) -> String {
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| if line.starts_with("Exec=") { format!("Exec={exec}") } else { line.to_string() })
        .collect();
    lines.push(String::new());
    lines.join("\n")
}

/// The model on the processor from now on (the running search service and indexing helper are ended; they start
/// again with the new environment when next needed).
#[tauri::command]
fn set_processor_only(app: AppHandle, shell: State<'_, Arc<Shell>>, on: bool) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            settings.processor_only = on;
            Ok(())
        })?;
    }
    shell.searchers.stop();
    shell.swift_index.stop();
    shell.rust_index.stop();
    later(&app, run_index);
    Ok(())
}

#[tauri::command]
fn set_center_panel(app: AppHandle, shell: State<'_, Arc<Shell>>, on: bool) -> Result<(), String> {
    {
        shell.update_settings(|settings| {
            settings.center_panel = on;
            Ok(())
        })?;
    }
    later(&app, remake_panel);
    Ok(())
}

/// "CommandOrControl+Shift+Space" as people read it here: "Ctrl+Shift+Space", or "⇧⌘Space" on a Mac.
fn shortcut_text(accelerator: &str) -> String {
    let parts: Vec<&str> = accelerator.split('+').collect();
    if cfg!(target_os = "macos") {
        let mut text = String::new();
        for (name, sign) in [("Ctrl", "⌃"), ("Control", "⌃"), ("Alt", "⌥"), ("Option", "⌥"), ("Shift", "⇧"),
                             ("CommandOrControl", "⌘"), ("CmdOrCtrl", "⌘"), ("Cmd", "⌘"), ("Command", "⌘"),
                             ("Super", "⌘")] {
            if parts.iter().any(|part| part.eq_ignore_ascii_case(name)) && !text.contains(sign) {
                text.push_str(sign);
            }
        }
        return text + parts.last().copied().unwrap_or_default();
    }
    parts
        .iter()
        .map(|part| match *part {
            "CommandOrControl" | "CmdOrCtrl" | "Control" => "Ctrl",
            "Super" if cfg!(windows) => "Win",
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+")
}

// MARK: The tray

fn make_tray(app: &AppHandle, shell: &Arc<Shell>) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "status", "Starting…", false, None::<&str>)?;
    // The shortcut beside Search… only where DigUp grabs it: elsewhere the desktop has it, maybe changed there.
    let accelerator = (shell.shortcut == Method::Grab).then(|| shell.hotkey());
    let search = MenuItem::with_id(app, "search", "Search…", true, accelerator.as_deref())?;
    let open = MenuItem::with_id(app, "open", "Open RayDex", true, None::<&str>)?;
    let folders = MenuItem::with_id(app, "folders", "Choose Folders…", true, None::<&str>)?;
    let index = MenuItem::with_id(app, "index", "Index Now", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Pause Indexing", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, None::<&str>)?;
    // No "Check for Updates…" in a build without an update feed (updates::available_here).
    let check = shell.updates.here().then(|| MenuItem::with_id(app, "check", "Check for Updates…", true, None::<&str>)).transpose()?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit RayDex", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let closing = PredefinedMenuItem::separator(app)?;
    let mut items: Vec<&dyn IsMenuItem<Wry>> = vec![&status, &separator, &search, &open, &folders, &index, &pause, &settings];
    if let Some(check) = &check {
        items.push(check);
    }
    items.extend_from_slice(&[&closing, &quit_item]);
    let menu = Menu::with_items(app, &items)?;
    // DigUp's logo, in its colors (tray_icon.rs).
    let look = tray_icon::Look::new(None, false);
    *shell.tray_look.lock().unwrap() = Some(look);
    TrayIconBuilder::with_id("digup")
        .icon(tray_icon::image(look))
        .tooltip("RayDex")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| match event.id().as_ref() {
            "search" => show_panel(app),
            "open" => show_window_or_setup(app),
            "folders" => later(app, |app| {
                let _ = show_setup(app);
            }),
            "index" => run_index(app),
            "pause" => {
                let paused = app.state::<Arc<Shell>>().status.lock().unwrap().paused;
                set_paused(app, !paused);
            }
            "settings" => later(app, |app| {
                let _ = show_settings(app);
            }),
            "update" => updates::offer(app),
            "check" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move { updates::check(&app, true).await });
            }
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // Windows (and trays on Linux that report clicks): a click opens DigUp's window, as a click on an app's
            // tray icon does there, or shows the search panel if the person chose that (Settings → General); the menu
            // is on the other button.
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                if !cfg!(target_os = "macos") {
                    let app = tray.app_handle();
                    if app.state::<Arc<Shell>>().settings.lock().unwrap().tray_click == "panel" {
                        toggle_panel(app);
                    } else {
                        show_window_or_setup(app);
                    }
                }
            }
        })
        .build(app)?;
    *shell.status_item.lock().unwrap() = Some(status);
    *shell.index_item.lock().unwrap() = Some(index);
    *shell.pause_item.lock().unwrap() = Some(pause);
    *shell.tray_menu.lock().unwrap() = Some(menu);
    Ok(())
}

/// "Index only at set hours": every half minute, whether indexing may run now. Leaving the hours stops the index helper
/// (what it was reading is read again later); entering them starts one.
fn watch_hours(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || loop {
        held_now(&app);
        std::thread::sleep(Duration::from_secs(30));
    });
}

/// Brings the hold up to date with the clock and the setting.
fn held_now(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let held = {
        let settings = shell.settings.lock().unwrap();
        (settings.index_hours_on && !settings.index_hours.contains(hours::now())).then(|| hours::clock(settings.index_hours.start))
    };
    let before = std::mem::replace(&mut shell.status.lock().unwrap().held_until, held.clone());
    if before == held {
        return;
    }
    // Only the Swift engine is stopped for the hours (its present behavior): the Rust engine has them in its limits and
    // waits by itself.
    if held.is_some() {
        let stopping = shell.clone();
        std::thread::spawn(move || {
            stopping.swift_index.stop();
            stopping.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).want_swift(false);
        });
    }
    changed(app);
    if held.is_none() {
        run_index(app);
    }
}

/// Pause Indexing stops the index helper (what it was reading is read again later) and starts none until Resume; search
/// goes on. As on the Mac, a new launch isn't paused.
fn set_paused(app: &AppHandle, paused: bool) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    shell.status.lock().unwrap().paused = paused;
    if paused {
        // They may take a moment to leave (up to two seconds each): not on the main thread.
        let stopping = shell.clone();
        std::thread::spawn(move || {
            stopping.swift_index.stop();
            stopping.rust_index.stop();
            stopping.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).want_swift(false);
        });
    }
    changed(app);
    if !paused {
        run_index(app);
    }
}

/// A problem to see in the tray's first line (the shortcut is taken…), until indexing next has news.
fn set_status(app: &AppHandle, text: &str) {
    locks::none_held("set_status");
    let (shell, text) = (app.state::<Arc<Shell>>().inner().clone(), text.to_string());
    // On the main thread, where the tray's items live: from any other a menu call waits for it, and a lock held meanwhile
    // that the main thread then asks for is a freeze (locks.rs).
    let _ = app.run_on_main_thread(move || {
        if let Some(status) = shell.status_item.lock().unwrap().as_ref() {
            let _ = status.set_text(&text);
        }
    });
}

/// Indexing or the model moved on: the tray's first line and items, and every page, follow (status.rs has the words).
/// Callable from any thread, with no lock held: the work is posted to the main thread and this doesn't wait for it. The state
/// is read there, when the work runs, so that two threads posting in opposite orders can't leave an older state showing.
fn changed(app: &AppHandle) {
    locks::none_held("changed");
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let snapshot = shell.snapshot();
        let folders = !shell.folders().is_empty();
        // The ring when it moves a step, the bars when paused, a dot while an update waits.
        let look = tray_icon::Look::new(snapshot["progress"].as_f64(), snapshot["paused"] == true)
            .with_update(!snapshot["update"].is_null());
        if let Some(status) = shell.status_item.lock().unwrap().as_ref() {
            let _ = status.set_text(snapshot["line"].as_str().unwrap_or_default());
        }
        if let Some(index) = shell.index_item.lock().unwrap().as_ref() {
            let _ = index.set_enabled(folders && snapshot["busy"] == false);
        }
        if let Some(pause) = shell.pause_item.lock().unwrap().as_ref() {
            let _ = pause.set_text(if snapshot["paused"] == true { "Resume Indexing" } else { "Pause Indexing" });
            let _ = pause.set_enabled(folders);
        }
        update_line(&handle, &shell);
        let differs = {
            let shown = shell.tray_look.lock().unwrap();
            shown.is_some() && *shown != Some(look)
        };
        // On Linux this asks the bus (at most every 30 s), and only when the icon would be redrawn.
        if differs && tray_host_present(&shell) {
            let mut shown = shell.tray_look.lock().unwrap();
            if let Some(tray) = handle.tray_by_id("digup") {
                if tray.set_icon(Some(tray_icon::image(look))).is_ok() {
                    *shown = Some(look);
                }
            }
        }
        let _ = handle.emit("state", snapshot);
    });
}

/// Whether something will draw the tray icon. On Linux libappindicator needs a StatusNotifier host (a bar with a
/// tray); without one (Hyprland without a bar's tray, a bare session) every redraw logs a Gtk-CRITICAL, so the icon is
/// left as it is until a host shows up, asked again every 30 s. Elsewhere there's always one.
fn tray_host_present(shell: &Shell) -> bool {
    #[cfg(target_os = "linux")]
    {
        let mut known = shell.tray_host.lock().unwrap();
        if let Some((present, asked)) = *known {
            if present || asked.elapsed() < std::time::Duration::from_secs(30) {
                return present;
            }
        }
        let present = (|| -> zbus::Result<bool> {
            let connection = zbus::blocking::Connection::session()?;
            let bus = zbus::blocking::fdo::DBusProxy::new(&connection)?;
            Ok(bus.name_has_owner("org.kde.StatusNotifierWatcher".try_into()?)?)
        })()
        .unwrap_or(true);   // can't tell: draw as before
        if known.map_or(true, |(was, _)| was != present) {
            eprintln!("digup-shell: tray host {}", if present { "found" } else { "not found: the icon isn't redrawn" });
        }
        *known = Some((present, std::time::Instant::now()));
        present
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = shell;
        true
    }
}

/// The waiting update's line in the tray menu, under the status line: added when one is found, its words following the
/// download, gone when there's none. On the main thread (`changed`), where the menu's calls don't wait for anything.
fn update_line(app: &AppHandle, shell: &Shell) {
    // A copy of the menu, so that its lock is let go before the other one is taken (locks.rs: no two of these together).
    let menu = shell.tray_menu.lock().unwrap().clone();
    let Some(menu) = menu else { return };
    let mut shown = shell.update_item.lock().unwrap();
    match (shell.updates.menu_text(), shown.as_ref()) {
        (Some((text, enabled)), Some((item, _))) => {
            let _ = item.set_text(text);
            let _ = item.set_enabled(enabled);
        }
        (Some((text, enabled)), None) => {
            let made = MenuItem::with_id(app, "update", text, enabled, None::<&str>)
                .and_then(|item| Ok((item, PredefinedMenuItem::separator(app)?)));
            if let Ok((item, line)) = made {
                if menu.insert(&item, 2).is_ok() && menu.insert(&line, 3).is_ok() {
                    *shown = Some((item, line));
                }
            }
        }
        (None, Some((item, line))) => {
            let _ = menu.remove(item);
            let _ = menu.remove(line);
            *shown = None;
        }
        (None, None) => {}
    }
}

// MARK: The helpers' events

fn search_event(app: &AppHandle, engine: Engine, event: Value) {
    if cfg!(debug_assertions) {
        println!("search ({}): {event}", engine.name());
    }
    if event["event"] == "ready" {
        if let Some(index) = event["index"].as_str() {
            let _ = app.asset_protocol_scope().allow_directory(Path::new(index).join("previews"), false);
        }
    }
    let _ = app.emit("helper", json!({"from": "search", "engine": engine.name(), "event": event}));
}

fn index_event(app: &AppHandle, engine: Engine, event: Value) {
    if cfg!(debug_assertions) {
        println!("index ({}): {event}", engine.name());
    }
    let shell = app.state::<Arc<Shell>>().inner().clone();
    {
        let mut status = shell.status.lock().unwrap();
        status.apply_from(engine, &event);
        shell.swift_files.store(status.engine_files(Engine::Swift), Ordering::Relaxed);
    }
    // The turns: the Rust engine's words decide when the Swift one may start or must stop.
    let turns = {
        let mut turns = shell.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match engine {
            Engine::Rust => turns.rust_said(&event),
            Engine::Swift => {
                if event["event"] == "ended" {
                    turns.swift_ended();
                    Vec::new()
                } else {
                    turns.swift_said(&event)
                }
            }
        }
    };
    take_turns(&shell, app, turns);
    match event["event"].as_str().unwrap_or_default() {
        "file" | "rest" => reload(app, false),
        "idle" => {
            reload(app, true);
            // A debug run through setup searches once the first index is in.
            if let Some(query) = &shell.options.debug_query {
                if shell.options.debug_setup && !shell.debug_query_sent.swap(true, Ordering::SeqCst) {
                    let label = *shell.panel_label.lock().unwrap();
                    let _ = app.emit_to(label, "debug-query", query.clone());
                }
            }
        }
        "exit" => reload(app, true),
        "ended" => index_ended(app, engine, &event),
        _ => {}
    }
    // Every event is in the status by now; only the refresh of the tray and the pages is spaced out, and only for `file`.
    changed_soon(app, event["event"] != "file");
    // Only the setup window reads the index helper's events (its tally of files by kind); no other page does.
    if matches!(event["event"].as_str(), Some("sync" | "file" | "rest")) && app.get_webview_window("setup").is_some() {
        let _ = app.emit_to("setup", "helper", json!({"from": "index", "engine": engine.name(), "event": event}));
    }
}

/// `changed`, but a `file` event's refresh is at most every quarter of a second, the last one always landing (coalesce.rs).
/// Callable from any thread with no lock held, like `changed`. One timer at most waits at a time.
fn changed_soon(app: &AppHandle, urgent: bool) {
    locks::none_held("changed_soon");
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let ask = shell.change_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).ask(Instant::now(), urgent);
    match ask {
        coalesce::Ask::Now => changed(app),
        coalesce::Ask::Waiting => {}
        coalesce::Ask::Wait(wait) => {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(wait).await;
                shell.change_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner).fire(Instant::now());
                changed(&app);
            });
        }
    }
}

/// An index helper ended by itself (helper.rs's "ended"). A sync asked of it as it was leaving (it exits a minute after
/// it's done) still has to happen. The Swift engine's watchdog exit (75: a file whose reading ran away, which the next
/// helper skips) starts another, though not over and over if something else is wrong (as the Mac app's
/// `Engine.helperExited`). The Rust engine's own exits 75 and 76 are answered by its supervisor and are no news here; a
/// stop (77) waits for the person to change the limit; any other end is a crash, answered the same way as the Swift one's.
fn index_ended(app: &AppHandle, engine: Engine, event: &Value) {
    const STOPPED_ON_FILE: i64 = 75;
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let status = event["status"].as_i64();
    let crashed = |stops: &Ordered<Vec<Instant>>| {
        let mut stops = stops.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        stops.retain(|stop| stop.elapsed() < Duration::from_secs(600));
        stops.push(Instant::now());
        if stops.len() > 3 {
            eprintln!("digup-shell: indexing stopped 4 times in 10 min");
        }
        stops.len() <= 3
    };
    let again = match engine {
        Engine::Swift if status == Some(STOPPED_ON_FILE) => crashed(&shell.watchdog_stops),
        Engine::Swift => event["owed"] == true && status == Some(0),
        Engine::Rust => match status {
            Some(0) => event["owed"] == true,
            Some(77) => false,
            Some(75 | 76) => true,
            _ => crashed(&shell.rust_crashes),
        },
    };
    if again {
        match engine {
            Engine::Swift => run_swift(app),
            Engine::Rust => run_rust(app, Vec::new()),
        }
    }
}

/// What the search model's download says, as the state the setup window, the tray and Settings show (`model_state`):
/// `progress` and `file` and `retry` while it runs, `queued` behind another download, `done` when what is chosen is here, `off`
/// when none of it is chosen, `error` when it gave up.
fn model_event(app: &AppHandle, event: Value) {
    if cfg!(debug_assertions) && event["event"] != "progress" {
        println!("model: {event}");
    }
    let shell = app.state::<Arc<Shell>>().inner().clone();
    let before = shell.model_state.lock().unwrap().clone();
    let state = match event["event"].as_str().unwrap_or_default() {
        "progress" => {
            let (bytes, total) = (event["all_bytes"].as_f64().unwrap_or(0.0), event["all_total"].as_f64().unwrap_or(1.0));
            json!({"state": "downloading", "bytes": bytes, "total": total})
        }
        "file" => json!({"state": "downloading", "bytes": before["bytes"], "total": before["total"]}),
        "queued" => json!({"state": "queued"}),
        // Where it got to stays shown while it waits to try again.
        // No network: the same bytes, and the state the setup window and the tray say "waiting for the network" for.
        "offline" => json!({"state": "waiting", "bytes": before["bytes"], "total": before["total"], "problem": event["message"]}),
        "retry" => json!({"state": "downloading", "bytes": before["bytes"], "total": before["total"], "problem": event["message"]}),
        "done" => json!({"state": "ready"}),
        "off" => json!({"state": "off"}),
        "error" => json!({"state": "failed", "message": event["message"]}),
        _ => return,
    };
    let ready = matches!(state["state"].as_str(), Some("ready" | "off"));
    *shell.model_state.lock().unwrap() = state.clone();
    let _ = app.emit("model", state);
    changed(app);
    if ready {
        measure_then_index(app);
    }
}

/// Once the model is in: this computer's speed with the model (`digup speed --model --if-needed`: once, kept beside
/// the index; estimates on Linux and Windows go by it until indexing has measured enough itself), then indexing.
fn measure_then_index(app: &AppHandle) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    // A Mac times itself without the model (Metal, and Vision for the OCR that indexing runs there). The check times the whole
    // model, both halves, so without them there is nothing to time and the estimates stay on the fixed costs.
    let wants = shell.model_wants();
    if cfg!(target_os = "macos") || !(wants.text && wants.media) {
        return run_index(app);
    }
    if shell.measuring.swap(true, Ordering::SeqCst) {
        return;
    }
    shell.status.lock().unwrap().measuring = true;
    changed(app);
    let app = app.clone();
    std::thread::spawn(move || {
        // Setup's folder estimates (walking folders, reading PDFs and media) would slow the check, and DigUp would then
        // take this computer for slower than it is: they go first (two minutes at most).
        let waiting = Instant::now();
        while shell.estimating.load(Ordering::SeqCst) > 0 && waiting.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(250));
        }
        // The check itself waits (a minute at most) for other programs to settle: just after the model's download a
        // virus scanner reads the new files, and at a login everything starts at once.
        let mut command = shell.helper().command(
            ["speed", "--model", "--if-needed", "--when-quiet", "60", "--json"].map(String::from).to_vec());
        // Its reply goes to speed.log after what it said on the way (the model's own lines go to the index's worker.log).
        let log = helper::open_log(&shell.logs.join("speed.log"));
        if let Some(log) = log.as_ref().and_then(|log| log.try_clone().ok()) {
            command.stderr(log);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let started = hours::clock(hours::now());
        command.stdout(std::process::Stdio::piped());
        let output = command.spawn().and_then(|child| {
            helper::adopt(&child);
            child.wait_with_output()
        });
        let reply = match output {
            Ok(output) => String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| serde_json::from_str(line).ok())
                .next_back().unwrap_or_else(|| json!({"event": "speed", "error": format!("exit {}", output.status)})),
            Err(error) => json!({"event": "speed", "error": error.to_string()}),
        };
        if let Some(mut log) = log {
            use std::io::Write;
            let _ = writeln!(log, "speed check from {started}: {reply}");
        }
        if cfg!(debug_assertions) {
            println!("speed: {reply}");
        }
        shell.measuring.store(false, Ordering::SeqCst);
        shell.status.lock().unwrap().measuring = false;
        let _ = app.emit("speed", reply);
        changed(&app);
        run_index(&app);
    });
}

/// Has the search service read the index again: at once when indexing settles, else at most every three seconds.
fn reload(app: &AppHandle, now: bool) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    if shell.quitting.load(Ordering::SeqCst) {
        return;
    }
    {
        let mut reloaded = shell.reloaded.lock().unwrap();
        if !now && reloaded.elapsed() < Duration::from_secs(3) {
            return;
        }
        *reloaded = Instant::now();
    }
    tauri::async_runtime::spawn(async move {
        shell.searchers.reload().await;
    });
}

#[cfg(test)]
mod tests {
    /// The code of a source file as statements: comments gone, string and character literals emptied (a `//` or a `{` inside
    /// one is no code), `#[cfg(test)] mod` blocks left out (found by their braces), cut at `;`, `{` and `}`.
    fn statements(source: &str) -> Vec<String> {
        let chars: Vec<char> = source.chars().collect();
        let (mut code, mut at) = (String::new(), 0);
        while at < chars.len() {
            let rest = |from: usize, text: &str| chars[from..].iter().take(text.chars().count()).copied().eq(text.chars());
            if rest(at, "//") {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            } else if rest(at, "/*") {
                let mut depth = 0;
                while at < chars.len() {
                    if rest(at, "/*") {
                        depth += 1;
                        at += 2;
                    } else if rest(at, "*/") {
                        depth -= 1;
                        at += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        at += 1;
                    }
                }
            } else if chars[at] == 'r' && (rest(at + 1, "\"") || rest(at + 1, "#")) && !chars.get(at.wrapping_sub(1)).is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                // A raw string: r"…", r#"…"#.
                let mut hashes = 0;
                let mut end = at + 1;
                while chars.get(end) == Some(&'#') {
                    hashes += 1;
                    end += 1;
                }
                if chars.get(end) != Some(&'"') {
                    code.push('r');
                    at += 1;
                    continue;
                }
                let close: String = std::iter::once('"').chain(std::iter::repeat_n('#', hashes)).collect();
                end += 1;
                while end < chars.len() && !rest(end, &close) {
                    end += 1;
                }
                code.push_str("\"\"");
                at = end + close.chars().count();
            } else if chars[at] == '"' {
                at += 1;
                while at < chars.len() && chars[at] != '"' {
                    at += if chars[at] == '\\' { 2 } else { 1 };
                }
                code.push_str("\"\"");
                at += 1;
            } else if chars[at] == '\'' && (rest(at + 2, "'") || (chars.get(at + 1) == Some(&'\\') && chars[at + 2..].iter().take(8).any(|c| *c == '\''))) {
                // A character literal ('x', '\n', '\u{…}'), not a lifetime.
                at += 2;
                while at < chars.len() && chars[at] != '\'' {
                    at += 1;
                }
                code.push_str("''");
                at += 1;
            } else if rest(at, "#[cfg(test)]") && {
                let after: String = chars[at + 12..].iter().take(40).collect();
                after.trim_start().starts_with("mod ") || after.trim_start().starts_with("pub mod ")
            } {
                // A test module: to the brace that closes it.
                while at < chars.len() && chars[at] != '{' {
                    at += 1;
                }
                let mut depth = 0;
                while at < chars.len() {
                    // Strings and comments inside it may hold braces: tracked by the same rules, one level down.
                    match chars[at] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    at += 1;
                    if depth == 0 {
                        break;
                    }
                }
            } else {
                code.push(chars[at]);
                at += 1;
            }
        }
        code.split([';', '{', '}']).map(|statement| statement.split_whitespace().collect::<Vec<_>>().join(" ")).collect()
    }

    /// The methods of `Shell` that take a lock, directly or through another of them, as `.name(`. Named with a lock guard in
    /// one statement they lock again, which the text `.lock()` doesn't show. Found in the source of `impl Shell`, so a
    /// method added later is in the list without anyone remembering to put it there.
    fn locking_methods() -> Vec<String> {
        let source = include_str!("main.rs");
        let start = source.find("\nimpl Shell {").unwrap_or(0);
        let body = &source[start..start + source[start..].find("\n}\n").unwrap_or(0)];
        let methods: Vec<(String, String)> = body
            .split("\n    fn ")
            .skip(1)
            .filter_map(|text| {
                let name = text.split(['(', '<']).next()?.to_string();
                let takes_self = text.split(')').next()?.contains("self");
                takes_self.then(|| (name, text.to_string()))
            })
            .collect();
        let mut locking: Vec<String> = methods.iter().filter(|(_, text)| text.contains(".lock()") || text.contains("&self.settings") || text.contains("&self.status")).map(|(name, _)| name.clone()).collect();
        for _ in 0..4 {
            let known = locking.clone();
            for (name, text) in &methods {
                if !locking.contains(name) && known.iter().any(|other| text.contains(&format!("self.{other}("))) {
                    locking.push(name.clone());
                }
            }
        }
        locking.into_iter().map(|name| format!(".{name}(")).collect()
    }

    /// Statements that ask for a lock twice, or ask for one and call something that does. Two guards of one statement both
    /// live to its end: on one mutex that is a thread waiting for itself, on two it fixes an order that nothing checks.
    /// Clippy can't see the first (`significant_drop_in_scrutinee` is about `if let` and `match`), so this reads the sources.
    fn statements_locking_twice(source: &str) -> Vec<String> {
        let methods = locking_methods();
        statements(source)
            .into_iter()
            // The entries of a `json!({"key": value, …})` are statements of their own once the macro is expanded.
            .flat_map(|statement| statement.split(", \"\": ").map(str::to_string).collect::<Vec<_>>())
            .filter(|statement| {
                let locks = statement.matches(".lock()").count();
                let hidden = methods.iter().any(|method| statement.contains(method.as_str()));
                locks >= 2 || (locks >= 1 && hidden && !statement.contains("status.lock()"))
            })
            .collect()
    }

    /// Several threads change settings at once, through the one path every command uses. The file is whole after every
    /// save that is read meanwhile, no save fails, and it ends as the last change left the settings in memory.
    #[test]
    fn saves_from_many_threads_leave_a_whole_file_that_matches_the_last_change() {
        use crate::locks::{Ordered, SAVE, SETTINGS};
        use crate::settings::Settings;
        let folder = std::env::temp_dir().join(format!("raydex-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("settings.json");
        let (save_lock, settings) = (Ordered::new(SAVE, "save_lock", ()), Ordered::new(SETTINGS, "settings", Settings::default()));
        super::update_settings_in(&save_lock, &settings, &path, |_| Ok(())).unwrap();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut reads = 0;
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    let data = std::fs::read(&path).unwrap();
                    assert!(serde_json::from_slice::<Settings>(&data).is_ok(), "the file was read half written");
                    reads += 1;
                }
                reads
            });
            let writers: Vec<_> = (0..6)
                .map(|thread| {
                    let (save_lock, settings, path) = (&save_lock, &settings, &path);
                    scope.spawn(move || {
                        for step in 0..60 {
                            // Each of these is a command that used to save by itself, without `save_lock`.
                            let result = match thread % 3 {
                                0 => super::update_settings_in(save_lock, settings, path, |s| { s.hotkey = format!("{thread}-{step}"); Ok(()) }),
                                1 => super::update_settings_in(save_lock, settings, path, |s| { s.skipped = vec![format!("{thread}-{step}")]; Ok(()) }),
                                _ => super::update_settings_in(save_lock, settings, path, |s| { s.center_panel = step % 2 == 0; s.code_editor = format!("{thread}-{step}"); Ok(()) }),
                            };
                            result.unwrap();
                        }
                    })
                })
                .collect();
            // The reader is stopped before anything is asserted: a failed save must fail the test, not leave it waiting.
            let writers: Vec<_> = writers.into_iter().map(|writer| writer.join()).collect();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            let reads = reader.join();
            assert!(writers.iter().all(Result::is_ok), "a save failed");
            assert!(reads.unwrap() > 0);
        });
        let (on_disk, in_memory) = (Settings::load(&path), settings.lock().unwrap().clone());
        let _ = std::fs::remove_dir_all(&folder);
        assert_eq!(serde_json::to_value(&on_disk).unwrap(), serde_json::to_value(&in_memory).unwrap());
    }

    #[test]
    fn a_change_that_changes_nothing_writes_no_file() {
        use crate::locks::{Ordered, SAVE, SETTINGS};
        let folder = std::env::temp_dir().join(format!("raydex-nochange-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let path = folder.join("settings.json");
        let (save_lock, settings) = (Ordered::new(SAVE, "save_lock", ()), Ordered::new(SETTINGS, "settings", crate::settings::Settings::default()));
        super::update_settings_if_changed_in(&save_lock, &settings, &path, |_| Ok(((), false))).unwrap();
        let written = path.exists();
        super::update_settings_if_changed_in(&save_lock, &settings, &path, |_| Ok(((), true))).unwrap();
        let after_change = path.exists();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(!written && after_change);
    }

    /// `Settings::save` writes one temporary file, so two saves at once can mix. Everything saves through `update_settings_in`.
    #[test]
    fn settings_are_saved_only_by_the_one_locked_path() {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "rs") && !path.ends_with("settings.rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                found.extend(
                    statements(&source).into_iter().filter(|statement| (statement.contains(".save(") || statement.contains("Settings::save(")) && !statement.contains("copy.save(path)"))
                        .map(|statement| format!("{}: {statement}", path.display())),
                );
            }
        }
        assert!(found.is_empty(), "settings saved outside `update_settings_in`:\n{}", found.join("\n"));
    }

    #[test]
    fn a_statement_that_asks_for_the_same_lock_twice_is_found() {
        let line = "shell.status.lock().unwrap().set_enabled(Engine::Rust, wanted && !shell.status.lock().unwrap().paused);";
        assert_eq!(statements_locking_twice(line).len(), 1);
        assert!(statements_locking_twice("let paused = shell.status.lock().unwrap().paused;\nshell.status.lock().unwrap().x = 1;").is_empty());
    }

    #[test]
    fn the_methods_that_lock_are_found_in_the_source_not_listed() {
        let found = locking_methods();
        for wanted in [".folders(", ".code_folders(", ".is_set_up(", ".snapshot(", ".rust_launch(", ".swift_launch(", ".hotkey("] {
            assert!(found.iter().any(|method| method == wanted), "{wanted} missing in {found:?}");
        }
        assert!(!found.iter().any(|method| method == ".dev_run("), "a method that locks nothing is not in it: {found:?}");
    }

    #[test]
    fn the_reading_of_sources_sees_through_strings_comments_and_test_modules_only() {
        let hidden = "let url = \"http://x\"; a.lock().unwrap(); b.lock().unwrap().x(); // c.lock()\n#[cfg(test)]\nfn one_item() {} \nfn late() { s.lock().unwrap().f(t.lock().unwrap().x); }\n#[cfg(test)]\nmod tests { fn t() { s.lock().unwrap().f(t.lock().unwrap()); } }\n";
        assert_eq!(statements_locking_twice(hidden).len(), 1, "{:?}", statements_locking_twice(hidden));
        assert_eq!(statements_locking_twice("let wanted = purpose_on(&shell.settings.lock().unwrap(), &shell.code_folders());").len(), 1);
        assert!(statements_locking_twice("let a = self.status.lock().unwrap().snapshot(!self.folders().is_empty());").is_empty());
    }

    #[test]
    fn no_statement_in_the_shell_asks_for_two_locks_at_once() {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                found.extend(statements_locking_twice(&source).into_iter().map(|statement| format!("{}: {statement}", path.display())));
            }
        }
        assert!(found.is_empty(), "a statement locks twice (take the value out first):\n{}", found.join("\n"));
    }

    /// What `resume_purpose_model` (a minute after every start) and `retry_purpose_model` ask, with no `--code-roots` as in
    /// every normal run: the code folders come from the settings, which the same statement had locked already.
    #[test]
    fn asking_whether_descriptions_are_wanted_does_not_lock_the_settings_twice() {
        let options = crate::options::Options::parse(["--index", "i", "--models", "m"].map(String::from), crate::places::Os::Mac,
                                                     &crate::places::Env::default()).unwrap();
        let mut settings = crate::settings::Settings { code_folders: vec!["/code/a".to_string()], ..Default::default() };
        settings.code_enhance.insert("/code/a".into(), crawl::Enhance { structure: true, purpose: true });
        let settings = std::sync::Arc::new(super::Ordered::new(crate::locks::SETTINGS, "settings", settings));
        let asked = settings.clone();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(super::purpose_wanted(&asked, &options));
        });
        assert_eq!(finished.recv_timeout(std::time::Duration::from_secs(5)), Ok(true));
    }

    /// The documents' descriptions use the code folders' model: they want it with no code folder at all, and nothing wants it
    /// when neither is on.
    #[test]
    fn describing_documents_wants_the_model_without_any_code_folder() {
        let options = crate::options::Options::parse(["--index", "i", "--models", "m"].map(String::from), crate::places::Os::Mac,
                                                     &crate::places::Env::default()).unwrap();
        let wanted = |settings: crate::settings::Settings| {
            let settings = super::Ordered::new(crate::locks::SETTINGS, "settings", settings);
            super::purpose_wanted(&settings, &options)
        };
        assert!(!wanted(crate::settings::Settings::default()), "off by default: a first launch downloads nothing");
        assert!(wanted(crate::settings::Settings { describe_documents: true, ..Default::default() }));
    }

    /// The setting is saved through `update_settings_if_changed_in` and read back from the file; the model is wanted exactly
    /// while it is on; an unchanged choice does not write the file again. (The command itself needs a running app to fetch the
    /// model, which a test does not have, so `every_command_that_can_end_the_want_for_descriptions_discards_the_download`
    /// still reads its source for the call that throws an unwanted download away.)
    #[test]
    fn switching_describe_documents_is_saved_and_decides_whether_the_model_is_wanted() {
        let folder = Scratch::new("describe-setting");
        let path = folder.0.join("settings.json");
        let options = crate::options::Options::parse(["--index", "i", "--models", "m"].map(String::from), crate::places::Os::Mac,
                                                     &crate::places::Env::default()).unwrap();
        let settings = super::Ordered::new(crate::locks::SETTINGS, "settings", crate::settings::Settings::default());
        let save_lock = super::Ordered::new(crate::locks::SAVE, "save_lock", ());
        assert!(!super::purpose_wanted(&settings, &options));
        assert!(super::set_describe_documents_in(&save_lock, &settings, &path, true).unwrap());
        assert!(super::purpose_wanted(&settings, &options));
        assert!(crate::settings::Settings::load(&path).describe_documents, "saved, and read back from the file");
        std::fs::remove_file(&path).unwrap();
        assert!(!super::set_describe_documents_in(&save_lock, &settings, &path, true).unwrap(), "no change");
        assert!(!path.exists(), "an unchanged choice writes nothing");
        assert!(super::set_describe_documents_in(&save_lock, &settings, &path, false).unwrap());
        assert!(!super::purpose_wanted(&settings, &options), "off: nobody wants the model");
        assert!(!crate::settings::Settings::load(&path).describe_documents);
    }

    #[test]
    fn a_new_download_does_not_reset_the_stop_of_one_that_was_let_go() {
        let mut run = super::DownloadRun::default();
        let first = run.begin();
        run.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let second = run.begin();
        assert!(first.stop.load(std::sync::atomic::Ordering::SeqCst), "the old download still hears its stop");
        assert!(!second.stop.load(std::sync::atomic::Ordering::SeqCst));
        assert_ne!(first.generation, second.generation);
        assert_eq!(run.generation, second.generation, "the old one can tell it is no longer the current");
    }

    /// `start_rust` needs a running app (a tray, windows), which a test can't make without Tauri's test runtime; the line in it
    /// that waited on itself is this one.
    #[test]
    fn the_rust_engine_not_starting_does_not_wait_on_the_status_lock_it_holds() {
        let status = std::sync::Arc::new(super::Ordered::new(crate::locks::STATUS, "status", super::Status::default()));
        let (done, finished) = std::sync::mpsc::channel();
        let asked = status.clone();
        std::thread::spawn(move || {
            super::rust_waits(&asked, true);
            let _ = done.send(());
        });
        assert!(finished.recv_timeout(std::time::Duration::from_secs(5)).is_ok(), "rust_waits did not return");
    }

    #[test]
    fn descriptions_count_only_where_the_structure_level_is_on_too() {
        let mut settings = crate::settings::Settings::default();
        let folders = vec!["/code/a".to_string(), "/code/b".to_string()];
        assert!(!super::purpose_on(&settings, &folders));
        settings.code_enhance.insert("/code/a".into(), crawl::Enhance { structure: false, purpose: true });
        assert!(!super::purpose_on(&settings, &folders), "a choice without its first level is not on");
        settings.code_enhance.insert("/code/b".into(), crawl::Enhance { structure: true, purpose: true });
        assert!(super::purpose_on(&settings, &folders));
        assert!(!super::purpose_on(&settings, &folders[..1]), "only folders that are still code folders count");
    }

    fn leaf<T>(name: &'static str, value: T) -> super::Ordered<T> {
        super::Ordered::new(crate::locks::LEAF, name, value)
    }

    #[test]
    fn a_download_nobody_wants_any_more_is_stopped_and_keeps_its_part_for_delete_to_remove() {
        let folder = Scratch::new("discard");
        let part = folder.0.join(format!("{}.part", crate::models::purpose().file));
        let pid = folder.0.join(format!("{}.part.pid", crate::models::purpose().file));
        let whole = folder.0.join(crate::models::purpose().file);
        for file in [&part, &pid, &whole] {
            fs::write(file, b"x").unwrap();
        }
        let run = leaf("run", super::DownloadRun::default());
        let stop = run.lock().unwrap().begin().stop;
        let thread = leaf("thread", None);
        let state = leaf("state", serde_json::json!({"state": "downloading"}));
        super::discard_download(&folder.0, &run, &thread, &state);
        assert!(part.exists(), "the part stays: only the delete command throws bytes away");
        assert!(!pid.exists(), "the id of a curl that is gone goes");
        assert!(whole.exists(), "a whole model is not the download's to delete");
        assert!(stop.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(state.lock().unwrap()["state"], "none");
    }

    #[cfg(unix)]
    #[test]
    fn discarding_the_download_ends_a_curl_a_dead_program_left_on_the_part() {
        use std::process::{Command, Stdio};
        let folder = Scratch::new("discard-orphan");
        let part = folder.0.join(format!("{}.part", crate::models::purpose().file));
        let pipe = folder.0.join("silent");
        assert!(Command::new("/usr/bin/mkfifo").arg(&pipe).status().unwrap().success());
        let mut orphan = Command::new("curl")
            .args(["--disable", "--proto", "=file", "--output"])
            .arg(&part)
            .arg(format!("file://{}", pipe.display()))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        fs::write(format!("{}.pid", part.display()), orphan.id().to_string()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (run, thread, state) = (leaf("run", super::DownloadRun::default()), leaf("thread", None), leaf("state", serde_json::json!({})));
        super::discard_download(&folder.0, &run, &thread, &state);
        let ended = (0..40).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            orphan.try_wait().unwrap().is_some()
        });
        if !ended {
            let _ = orphan.kill();
            let _ = orphan.wait();
        }
        assert!(ended, "the orphan curl still runs");
    }

    /// The commands that change which folders want descriptions. Each ends by throwing away a download nobody wants now.
    #[test]
    fn every_command_that_can_end_the_want_for_descriptions_discards_the_download() {
        let source = include_str!("main.rs");
        for command in ["fn set_purpose(", "fn set_structure(", "fn remove_code_folder(", "fn turn_off_code(", "fn set_code_folders(", "fn set_describe_documents("] {
            let start = source.find(command).unwrap();
            let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
            assert!(body.contains("discard_unwanted_purpose_download("), "{command} does not");
        }
    }

    #[test]
    fn a_download_thread_that_panics_leaves_a_failed_state_and_not_checking() {
        let run = leaf("run", super::DownloadRun::default());
        let generation = run.lock().unwrap().begin().generation;
        let state = leaf("state", serde_json::json!({"state": "checking"}));
        let panicked = super::guarded_download(&state, &run, generation, || panic!("the hash thread broke"));
        assert!(panicked);
        assert_eq!(state.lock().unwrap()["state"], "failed");
        // An old download that panics after a newer one began does not write over the newer one's state.
        *state.lock().unwrap() = serde_json::json!({"state": "downloading"});
        run.lock().unwrap().begin();
        super::guarded_download(&state, &run, generation, || panic!("late"));
        assert_eq!(state.lock().unwrap()["state"], "downloading");
    }

    /// A models folder as an install has it: a sparse file of each pinned size (`present` goes by size), for the ones named.
    fn models_folder(name: &str, have: &[crate::models::Id]) -> Scratch {
        let folder = Scratch::new(name);
        for id in have {
            let pin = crate::models::pin(*id);
            fs::File::create(folder.0.join(pin.file)).unwrap().set_len(pin.bytes).unwrap();
        }
        folder
    }

    fn wants_for(settings: &str, folder: &Path) -> crate::model_choices::Wants {
        let settings: crate::settings::Settings = serde_json::from_str(settings).unwrap();
        crate::model_choices::wants(&settings.models, super::on_disk(folder), crate::model_choices::dependents_want_purpose(&settings))
    }

    fn options_with(digup: &Path, ours: &Path) -> crate::options::Options {
        let mut options = crate::options::Options::parse(
            ["--index", "i", "--models", "m"].map(String::from),
            crate::places::Os::Linux,
            &crate::places::Env::default(),
        )
        .unwrap();
        options.own_models = ours.to_path_buf();
        options.digup_models = Some(digup.to_path_buf());
        options
    }

    #[test]
    fn an_install_that_borrowed_digups_models_finds_none_in_its_own_folder_until_they_are_taken() {
        use crate::models::Id::{Media, Purpose, Text};
        let digup = models_folder("upgrade-digup", &[Text, Media, Purpose]);
        let ours = models_folder("upgrade-ours", &[]);
        let options = options_with(&digup.0, &ours.0);
        // Nothing of DigUp's counts as ours; only our folder is looked in, for every model.
        assert_eq!(super::on_disk_in(&options), crate::model_choices::Wants { text: false, media: false, purpose: false });
    }

    #[test]
    fn a_model_the_person_has_switched_off_is_not_wanted_for_adoption_and_one_not_chosen_is() {
        use crate::models::Id::{Media, Purpose, Text};
        let all = crate::model_choices::Wants { text: true, media: true, purpose: true };
        let none = crate::settings::ModelChoices::default();
        // A settings file from the borrowing days (no choice made): all three are taken.
        assert!([Text, Media, Purpose].into_iter().all(|id| super::wanted_for_adoption(id, all, &none)));
        let media_off = crate::model_choices::Wants { media: false, ..all };
        assert!(!super::wanted_for_adoption(Media, media_off, &none), "pictures switched off and deleted: not brought back");
        assert!(super::wanted_for_adoption(Text, media_off, &none));
        let purpose_off = crate::settings::ModelChoices { purpose: Some(false), ..none };
        assert!(!super::wanted_for_adoption(Purpose, all, &purpose_off));
        let text_off = crate::model_choices::Wants { text: false, media: false, purpose: false };
        assert!([Text, Media, Purpose].into_iter().all(|id| !super::wanted_for_adoption(id, text_off, &none)), "the search model off: nothing");
    }

    #[test]
    fn when_the_adoption_is_over_what_was_taken_is_applied_and_otherwise_the_downloads_are_asked_for() {
        let (applied, asked) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
        super::after_adoption(true, || applied.set(applied.get() + 1), || asked.set(asked.get() + 1));
        assert_eq!((applied.get(), asked.get()), (1, 0));
        super::after_adoption(false, || applied.set(applied.get() + 1), || asked.set(asked.get() + 1));
        assert_eq!((applied.get(), asked.get()), (1, 1));
    }

    #[test]
    fn a_leftover_copy_of_an_adoption_goes_with_a_models_other_leftovers_and_nothing_else_does() {
        use crate::models::Id::Media;
        let folder = models_folder("adopt-leftover", &[Media]);
        let pin = crate::models::pin(Media);
        fs::write(folder.0.join(format!("{}.adopt", pin.file)), b"half").unwrap();
        fs::write(folder.0.join("notes.txt"), b"keep").unwrap();
        super::remove_partial_files(&folder.0, pin);
        let mut left: Vec<String> = fs::read_dir(&folder.0).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let mut expected = vec!["notes.txt".to_string(), pin.file.to_string()];
        expected.sort();
        assert_eq!(left, expected);
    }

    #[test]
    fn delete_refuses_a_link_and_a_model_that_is_on_and_gives_our_folder_otherwise_for_every_model() {
        use crate::models::Id::{Media, Purpose, Text};
        let digup = models_folder("del-digup", &[Text, Media, Purpose]);
        let ours = models_folder("del-ours", &[]);
        let options = options_with(&digup.0, &ours.0);
        for id in [Text, Media, Purpose] {
            assert_eq!(super::check_delete(&options, id, false).unwrap(), ours.0);
            let on = super::check_delete(&options, id, true).unwrap_err();
            assert!(on.contains("switched on") && !on.contains("DigUp"), "{on}");
        }
        // A model that is itself a symbolic link is refused, not followed.
        #[cfg(unix)]
        {
            let file = ours.0.join(crate::models::pin(Media).file);
            std::os::unix::fs::symlink(digup.0.join(crate::models::pin(Media).file), &file).unwrap();
            let refused = super::check_delete(&options, Media, false).unwrap_err();
            assert!(refused.contains("link") && !refused.contains("DigUp"), "{refused}");
        }
    }

    #[test]
    fn deleting_a_model_that_was_taken_by_a_hard_link_leaves_the_other_copy_as_it_was() {
        use crate::models::Id::Media;
        let digup = models_folder("hard-digup", &[Media]);
        let ours = models_folder("hard-ours", &[]);
        let name = crate::models::pin(Media).file;
        fs::hard_link(digup.0.join(name), ours.0.join(name)).unwrap();
        let before = fs::metadata(digup.0.join(name)).unwrap();
        let options = options_with(&digup.0, &ours.0);
        // A hard link is a plain file as far as Delete can tell: it is ours to remove.
        let folder = super::check_delete(&options, Media, false).unwrap();
        fs::remove_file(folder.join(name)).unwrap();
        let after = fs::metadata(digup.0.join(name)).unwrap();
        assert_eq!((after.len(), after.modified().unwrap()), (before.len(), before.modified().unwrap()));
        assert!(crate::models::present(&ours.0, crate::models::pin(Media)).is_none());
    }

    /// A source check, kept because the code it looks at needs a running app (an `AppHandle`) and can't be reached in a unit
    /// test: the downloads wait for the adoption, it runs off the page's thread, and quitting stops it.
    #[test]
    fn the_downloads_wait_for_the_adoption_which_runs_off_the_page_thread_and_stops_at_quit() {
        let source = include_str!("main.rs");
        let production = &source[..source.find("#[cfg(test)]\nmod tests {").unwrap()];
        let body = |command: &str| {
            let from = production.find(command).unwrap();
            &production[from..from + production[from..].find("\n}\n").unwrap()]
        };
        assert!(body("fn start_search_download(").contains("shell.adopting.load("), "the search halves' download waits");
        assert!(body("fn fetch_purpose_model_if_wanted(").contains("shell.adopting.load("), "the descriptions' download waits");
        let adopt = body("fn adopt_digups_models(");
        assert!(adopt.contains("std::thread::spawn"), "off the page's thread");
        assert!(adopt.contains("adopting.store(false"), "and the downloads are let go when it is done");
        assert!(body("fn take_digups_models(").contains("&shell.adopt_stop"), "the check and the copy hear the quit");
        assert!(body("fn stop_helpers(").contains("adopt_stop.store(true"), "which sets it");
    }

    #[test]
    fn a_failed_save_leaves_the_settings_in_memory_as_they_were() {
        use crate::locks::{Ordered, SAVE, SETTINGS};
        use crate::settings::Settings;
        let folder = Scratch::new("failed-save");
        // The settings file's folder is a file: the save cannot be made.
        let blocker = folder.0.join("blocker");
        fs::write(&blocker, b"x").unwrap();
        let path = blocker.join("settings.json");
        let (save_lock, settings) = (Ordered::new(SAVE, "save_lock", ()), Ordered::new(SETTINGS, "settings", Settings::default()));
        let result = super::update_settings_in(&save_lock, &settings, &path, |settings| {
            settings.hotkey = "Alt+X".into();
            settings.describe_documents = true;
            Ok(())
        });
        assert!(result.is_err());
        let now = settings.lock().unwrap();
        assert_eq!(now.hotkey, Settings::default().hotkey);
        assert!(!now.describe_documents);
    }

    #[test]
    fn a_part_a_download_left_is_seen_as_a_thing_to_delete() {
        use crate::models::Id::Media;
        let folder = models_folder("part-seen", &[]);
        let pin = crate::models::pin(Media);
        assert!(!super::has_part(&folder.0, pin));
        fs::write(folder.0.join(format!("{}.part", pin.file)), b"x").unwrap();
        assert!(super::has_part(&folder.0, pin));
    }

    #[test]
    fn what_is_on_disk_is_what_is_there_whole() {
        use crate::models::Id::{Media, Purpose, Text};
        let none = models_folder("disk-none", &[]);
        assert_eq!(super::on_disk(&none.0), crate::model_choices::OnDisk::default());
        let search = models_folder("disk-search", &[Text, Media]);
        assert_eq!(super::on_disk(&search.0), crate::model_choices::Wants { text: true, media: true, purpose: false });
        // A file of the wrong size is a part, or something else: not a model.
        let wrong = Scratch::new("disk-wrong");
        fs::write(wrong.0.join(crate::models::pin(Text).file), b"short").unwrap();
        assert!(!super::on_disk(&wrong.0).text);
        let all = models_folder("disk-all", &[Text, Media, Purpose]);
        assert!(super::on_disk(&all.0).purpose);
    }

    #[test]
    fn an_existing_install_with_its_models_on_disk_and_no_choices_in_its_settings_behaves_as_before() {
        use crate::models::Id::{Media, Purpose, Text};
        let before = r#"{"folders": ["/docs"], "setUp": true}"#;
        let search = models_folder("existing-search", &[Text, Media]);
        assert_eq!(wants_for(before, &search.0), crate::model_choices::Wants { text: true, media: true, purpose: false });
        let all = models_folder("existing-all", &[Text, Media, Purpose]);
        assert_eq!(wants_for(before, &all.0), crate::model_choices::Wants { text: true, media: true, purpose: true }, "the descriptions' model it has counts as chosen");
    }

    #[test]
    fn an_existing_install_without_its_models_asks_for_the_search_halves_as_it_always_did() {
        let none = models_folder("existing-none", &[]);
        assert_eq!(wants_for(r#"{"folders": ["/docs"], "setUp": true}"#, &none.0), crate::model_choices::Wants { text: true, media: true, purpose: false });
    }

    #[test]
    fn a_new_install_wants_the_search_halves_and_not_the_big_model() {
        let none = models_folder("new-install", &[]);
        assert_eq!(wants_for("{}", &none.0), crate::model_choices::Wants { text: true, media: true, purpose: false });
    }

    #[test]
    fn with_every_model_off_the_files_stay_where_they_are_and_nothing_is_wanted() {
        use crate::models::Id::{Media, Purpose, Text};
        let all = models_folder("off-with-files", &[Text, Media, Purpose]);
        let off = r#"{"models": {"text": false, "media": false, "purpose": false}}"#;
        assert_eq!(wants_for(off, &all.0), crate::model_choices::Wants::default());
        assert!(super::on_disk(&all.0).text, "switching off took nothing off the disk");
    }

    #[test]
    fn the_helpers_read_models_from_the_folder_only_while_the_text_half_is_wanted() {
        let folder = Path::new("/m/Models");
        let on = crate::model_choices::Wants { text: true, media: true, purpose: false };
        assert_eq!(super::used_models_folder(on, folder), folder);
        let off = super::used_models_folder(crate::model_choices::Wants::default(), folder);
        assert_ne!(off, folder);
        assert!(off.starts_with(folder), "below it, a place that is never made: the files are not touched");
        assert!(!off.exists());
    }

    #[test]
    fn the_rust_engine_needs_no_model_to_start_and_the_swift_engine_needs_both_halves() {
        use crate::engines::Engine::{Rust, Swift};
        use crate::model_choices::Wants;
        let none = Wants::default();
        let both = Wants { text: true, media: true, purpose: false };
        // Basic mode: everything off. The Rust engine runs (words), the Swift engine does not.
        assert!(super::engine_models_ready(none, none, Rust));
        assert!(!super::engine_models_ready(none, none, Swift));
        // The text half is chosen and not here yet: the Rust engine waits for it (as it always waited for the model).
        assert!(!super::engine_models_ready(both, none, Rust));
        // Text here, pictures half still coming: the Rust engine goes, the Swift engine waits.
        let text = Wants { text: true, ..none };
        assert!(super::engine_models_ready(both, text, Rust));
        assert!(!super::engine_models_ready(both, text, Swift));
        assert!(super::engine_models_ready(both, both, Swift));
        // Only the text half chosen: the Swift engine is never started, whatever is on disk.
        assert!(!super::engine_models_ready(text, both, Swift));
    }

    #[test]
    fn what_a_download_leaves_goes_when_it_is_switched_off_and_the_whole_file_does_not() {
        use crate::models::Id::Media;
        let folder = models_folder("partials", &[Media]);
        let pin = crate::models::pin(Media);
        for name in [format!("{}.part", pin.file), format!("{}.part.pid", pin.file), format!("{}.partial", pin.file)] {
            fs::write(folder.0.join(name), b"x").unwrap();
        }
        super::remove_partial_files(&folder.0, pin);
        let left: Vec<String> = fs::read_dir(&folder.0).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(left, [pin.file], "only the whole file");
    }

    /// Only `delete_model` removes a model's file: switching off, discarding a download and applying choices never do.
    #[test]
    fn only_the_delete_command_removes_a_models_whole_file() {
        let source = include_str!("main.rs");
        let production = &source[..source.find("#[cfg(test)]\nmod tests {").unwrap()];
        let removals: Vec<usize> = production.match_indices("remove_file(folder.join(pin.file))").map(|(at, _)| at).collect();
        assert_eq!(removals.len(), 1, "one place removes a model's file");
        let start = production.find("fn delete_model_now(").unwrap();
        let end = start + production[start..].find("\n}\n").unwrap();
        assert!(removals[0] > start && removals[0] < end, "and it is the delete command");
        for command in ["fn set_model(", "fn models_applied(", "fn start_search_download(", "fn descriptions_switched_on("] {
            let from = production.find(command).unwrap();
            let body = &production[from..from + production[from..].find("\n}\n").unwrap()];
            assert!(!body.contains("remove_file(") || body.contains("remove_partial_files"), "{command} removes a file");
            assert!(!body.contains("folder.join(pin.file)") && !body.contains("remove_dir"), "{command} reaches for a model file");
        }
    }

    #[test]
    fn nothing_is_written_in_digups_folder_and_the_descriptions_model_is_fetched_into_ours() {
        let source = include_str!("main.rs");
        let production = &source[..source.find("#[cfg(test)]\nmod tests {").unwrap()];
        let now = production.find("fn delete_model_now(").unwrap();
        assert!(production[now..now + production[now..].find("\n}\n").unwrap()].contains("check_delete("), "deleting asks first");
        // The only code that looks at DigUp's folder is `models::take_from`, which reads it.
        assert_eq!(production.matches("digup_models").count(), 1, "only `take_digups_models` names it");
        assert!(!production.contains("known_good") && !production.contains("purpose_is_digups"));
        let method = source.find("fn verified_purpose_model(").unwrap();
        assert!(!source[method..method + source[method..].find("\n    }\n").unwrap()].contains("options.digup_models"));
        for command in ["fn fetch_purpose_model(", "fn download_purpose_model("] {
            let from = source.find(command).unwrap();
            let body = &source[from..from + source[from..].find("\n}\n").unwrap()];
            assert!(!body.contains("digup_models"), "{command} reaches for DigUp's folder");
        }
    }

    /// Every command that changes what is chosen has the helpers, the downloads and indexing follow.
    #[test]
    fn a_change_of_choice_applies_to_the_helpers_the_downloads_and_indexing() {
        let source = include_str!("main.rs");
        let from = source.find("fn models_applied(").unwrap();
        let body = &source[from..from + source[from..].find("\n}\n").unwrap()];
        for needed in ["set_models(", "searchers.stop()", "start_search_download(", "fetch_purpose_model_if_wanted(", "discard_unwanted_purpose_download(", "run_index("] {
            assert!(body.contains(needed), "{needed}");
        }
        let set = &source[source.find("fn set_model(").unwrap()..];
        assert!(set[..set.find("\n}\n").unwrap()].contains("models_applied("));
    }

    use std::fs;
    use std::path::{Path, PathBuf};

    /// A scratch folder under the system's temporary folder, removed at the end of the test.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Scratch {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_nanos());
            let path = std::env::temp_dir().join(format!("search-anything-{name}-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Scratch(path)
        }
        fn write(&self, relative: &str, bytes: usize) {
            let file = self.0.join(relative);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, vec![0u8; bytes]).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn documents_are_swifts_index_and_the_rust_main_folder_and_code_is_the_rust_code_folder() {
        let index = Scratch::new("storage");
        index.write("index.sqlite", 1000);
        index.write("index.sqlite-wal", 200);
        index.write("index.sqlite-shm", 30);
        index.write("text/main/engine.sqlite", 4000);
        index.write("text/main/engine.sqlite-wal", 500);
        index.write("text/main/vectors-0001.f16", 60_000);
        index.write("text/main/something-new", 7);
        index.write("text/code/engine.sqlite", 8000);
        index.write("text/code/engine.sqlite-shm", 9);
        index.write("text/code/vectors-0001.f16", 70_000);
        assert_eq!(super::storage_bytes(&index.0), (1230 + 64_507, 78_009));
    }

    #[test]
    fn a_missing_folder_is_nothing() {
        let index = Scratch::new("storage-missing");
        index.write("text/code/engine.sqlite", 5);
        assert_eq!(super::storage_bytes(&index.0), (0, 5));
        assert_eq!(super::storage_bytes(&index.0.join("nowhere")), (0, 0));
    }

    #[test]
    fn something_beside_the_index_in_its_folder_is_not_counted_as_documents() {
        let index = Scratch::new("storage-beside");
        index.write("index.sqlite", 10);
        index.write("Models/big.gguf", 1_000_000);
        index.write("settings.json", 99);
        assert_eq!(super::storage_bytes(Path::new(&index.0)), (10, 0));
    }

    #[test]
    fn login_entry_exec_is_replaced() {
        let entry = "[Desktop Entry]\nType=Application\nExec=/home/me/.local/opt/digup/usr/bin/digup-shell --at-login\nName=DigUp\n";
        let fixed = super::with_exec(entry, "\"/home/me/.local/opt/digup/AppRun\" --at-login");
        assert_eq!(fixed, "[Desktop Entry]\nType=Application\nExec=\"/home/me/.local/opt/digup/AppRun\" --at-login\nName=DigUp\n");
    }

    #[test]
    fn the_code_picker_is_titled_for_code() {
        assert_eq!(super::picker_title(true), "Add Code Folders");
        assert_eq!(super::picker_title(false), "Add Folders");
    }

    #[test]
    fn setup_starts_from_the_saved_code_folders() {
        let saved = super::saved_code_json(vec!["/c".into()], vec!["/c/x".into()]);
        assert_eq!(saved["codeChosen"], serde_json::json!(["/c"]));
        assert_eq!(saved["codeSkipped"], serde_json::json!(["/c/x"]));
    }
}
