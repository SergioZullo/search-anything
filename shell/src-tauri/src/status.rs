//! What DigUp is doing, in the words the tray, the window and the panel use: the index helper's events and the model's
//! download turned into one line, a progress and a caveat for results (the Mac app's AppModel and EngineStatus).

use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Activity {
    /// The index helper hasn't reported yet.
    #[default]
    Starting,
    /// The helper is walking the chosen folders (the `scanning` events, every 250 ms); a sync ends it.
    Scanning,
    Idle,
    /// A pass over new or changed files: `done` of `total`.
    Indexing { done: u64, total: u64 },
    /// The rest of long PDFs and documents: `done` of the `total` pages and chunks this pass reads, `files` unfinished.
    Finishing { done: u64, total: u64, files: u64 },
    Failed(String),
}

/// What an engine's index holds, in the engine's own terms.
#[derive(Clone, Copy, Debug, Default)]
struct Counts {
    files: u64,
    searchable: u64,
    pending: u64,
    unfinished: u64,
}

/// What one engine says. The Rust engine has two indexes (text and code); the Swift one, one.
#[derive(Clone, Debug)]
struct Part {
    activity: Activity,
    /// An engine with nothing to do (no folder it could read) counts as up to date.
    enabled: bool,
    main: Counts,
    code: Counts,
    missing: Vec<String>,
    unreadable: Vec<String>,
    left_out: Vec<(bool, Value)>,
}

impl Default for Part {
    fn default() -> Part {
        Part { activity: Activity::Starting, enabled: true, main: Counts::default(), code: Counts::default(), missing: Vec::new(),
               unreadable: Vec::new(), left_out: Vec::new() }
    }
}

/// What both engines are doing, as one set of numbers. The fields below are the whole's: they follow the two engines'
/// events (`apply_from`), and "up to date" is said only when both are.
#[derive(Clone, Debug)]
pub struct Status {
    pub activity: Activity,
    /// Files in the indexes, in any state.
    pub files: u64,
    /// Done or partly read: what search finds by what's in it.
    pub searchable: u64,
    /// Waiting to be read.
    pub pending: u64,
    /// Long files with pages or chunks still to read.
    pub unfinished: u64,
    /// Chosen folders that aren't there now (an unplugged drive), and ones RayDex can't read: skipped, files kept.
    pub missing: Vec<String>,
    /// What the last sync left out under each chosen folder, by reason (the helper's `left_out`), for Settings.
    pub left_out: Value,
    pub unreadable: Vec<String>,
    /// The speed check before the first index is running.
    pub measuring: bool,
    /// Indexing is paused (Pause Indexing): nothing is read until it's resumed; search goes on.
    pub paused: bool,
    /// Outside the set hours (Settings → Folders): when they begin ("01:00").
    pub held_until: Option<String>,
    /// The Rust engine is waiting, and why (Low Power Mode, a hot computer, the battery, its hours), in its words.
    pub held_why: Option<String>,
    /// Folders that look empty now and whose files are kept until a second look agrees.
    pub held_folders: Vec<String>,
    /// What the Rust engine changed in the limits it was given to make them fit.
    pub limits_changed: Vec<String>,
    /// The Rust engine's indexes by side (`index_state` of its status: "ready", "none", "unreadable"; absent is ready).
    pub index_state: [String; 2],
    swift: Part,
    rust: Part,
}

impl Default for Status {
    /// The Swift engine is waited for; the Rust one only once it has been started or has spoken.
    fn default() -> Status {
        Status {
            activity: Activity::Starting,
            files: 0,
            searchable: 0,
            pending: 0,
            unfinished: 0,
            missing: Vec::new(),
            left_out: Value::Null,
            unreadable: Vec::new(),
            measuring: false,
            paused: false,
            held_until: None,
            held_why: None,
            held_folders: Vec::new(),
            limits_changed: Vec::new(),
            index_state: ["ready".into(), "ready".into()],
            swift: Part::default(),
            rust: Part { enabled: false, ..Part::default() },
        }
    }
}

/// Which engine said it.
pub use crate::engines::Engine;

impl Status {
    /// An event of the Swift engine's `index-service`.
    #[cfg(test)]
    pub fn apply(&mut self, event: &Value) {
        self.apply_from(Engine::Swift, event);
    }

    /// What a `status` reply says of the indexes: `{"main": …, "code": …}`. Absent means ready.
    pub fn set_index_state(&mut self, state: &Value) {
        for (slot, side) in self.index_state.iter_mut().zip(["main", "code"]) {
            *slot = state[side].as_str().unwrap_or("ready").to_string();
        }
    }

    /// Files an engine's indexes hold, as its events said.
    pub fn engine_files(&self, engine: Engine) -> u64 {
        let part = match engine {
            Engine::Swift => &self.swift,
            Engine::Rust => &self.rust,
        };
        part.main.files + part.code.files
    }

    /// An engine that has nothing it could read isn't waited for.
    pub fn set_enabled(&mut self, engine: Engine, enabled: bool) {
        self.part(engine).enabled = enabled;
        self.recompute();
    }

    fn part(&mut self, engine: Engine) -> &mut Part {
        match engine {
            Engine::Swift => &mut self.swift,
            Engine::Rust => &mut self.rust,
        }
    }

    /// An `index-service` event of `engine`. The Swift engine's events about code don't count: its code index is no more.
    pub fn apply_from(&mut self, engine: Engine, event: &Value) {
        let code = event["code"] == true;
        if code && engine == Engine::Swift {
            return;
        }
        let name = event["event"].as_str().unwrap_or_default();
        let count = |key: &str| event[key].as_u64().unwrap_or(0);
        if engine == Engine::Rust {
            self.rust.enabled = true;
        }
        if engine == Engine::Rust && !matches!(name, "held" | "limits") {
            self.held_why = None;
        }
        let part = self.part(engine);
        let counts = if code { &mut part.code } else { &mut part.main };
        if event["files"].is_u64() {
            *counts = Counts { files: count("files"), searchable: count("searchable"), pending: count("pending"), unfinished: count("unfinished") };
        }
        match name {
            "scanning" if !matches!(part.activity, Activity::Failed(_)) => part.activity = Activity::Scanning,
            "sync" if count("new") > 0 => part.activity = Activity::Indexing { done: 0, total: count("new") },
            "sync" if event["left_out"].is_object() => {
                part.left_out.retain(|(was_code, _)| *was_code != code);
                part.left_out.push((code, event["left_out"].clone()));
                if matches!(part.activity, Activity::Scanning) { part.activity = Activity::Idle; }
            }
            // A sync after a failure, or after a scan: the helper works again, or has found nothing new.
            "sync" if matches!(part.activity, Activity::Failed(_) | Activity::Scanning) => part.activity = Activity::Idle,
            "file" => {
                part.activity = Activity::Indexing { done: count("done"), total: count("total") };
                // The counts come with a sync; each file read since leaves "waiting".
                counts.pending = counts.pending.saturating_sub(1);
                if matches!(event["state"].as_str(), Some("done" | "partial")) {
                    counts.searchable += 1;
                }
            }
            "rest" => {
                part.activity = Activity::Finishing { done: count("done"), total: count("total"), files: count("files") }
            }
            "idle" | "waiting" => part.activity = Activity::Idle,
            "missing" => {
                let paths = |key: &str| -> Vec<String> {
                    event[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect()
                };
                part.missing = paths("folders");
                part.unreadable = paths("unreadable");
            }
            "error" if event["fatal"] == true => part.activity = Activity::Failed("Indexing stopped".into()),
            // The Rust engine will not go on until the limit is changed (exit 77): its words.
            "stop" if engine == Engine::Rust => {
                let why = event["why"].as_str().unwrap_or("it can't go on with these limits");
                part.activity = Activity::Failed(format!("Indexing stopped: {why}"));
            }
            // The helper is gone: whatever it was doing is over. Not the Rust engine's exits 75 and 76, which its
            // supervisor answers with a new process: no error, and the work goes on.
            "exit" | "ended" if matches!(event["status"].as_i64(), Some(75 | 76)) => {}
            "exit" | "ended" => {
                if matches!(part.activity, Activity::Starting | Activity::Scanning | Activity::Indexing { .. } | Activity::Finishing { .. }) {
                    part.activity = Activity::Idle;
                }
            }
            _ => {}
        }
        match (engine, name) {
            (Engine::Rust, "held") => self.held_why = event["why"].as_str().map(str::to_string),
            (Engine::Rust, "held_folders") => {
                self.held_folders = event["folders"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            }
            (Engine::Rust, "limits") => {
                self.limits_changed = event["changes"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
            }
            _ => {}
        }
        self.recompute();
    }

    /// The whole from the two engines.
    fn recompute(&mut self) {
        let parts = [&self.swift, &self.rust];
        let sum = |pick: fn(&Counts) -> u64| parts.iter().map(|part| pick(&part.main) + pick(&part.code)).sum::<u64>();
        self.files = sum(|c| c.files);
        self.searchable = sum(|c| c.searchable);
        self.pending = sum(|c| c.pending);
        self.unfinished = sum(|c| c.unfinished);
        let mut missing: Vec<String> = parts.iter().flat_map(|part| part.missing.iter().cloned()).collect();
        missing.sort();
        missing.dedup();
        self.missing = missing;
        let mut unreadable: Vec<String> = parts.iter().flat_map(|part| part.unreadable.iter().cloned()).collect();
        unreadable.sort();
        unreadable.dedup();
        self.unreadable = unreadable;
        let mut left_out = serde_json::Map::new();
        for (_, value) in parts.iter().flat_map(|part| part.left_out.iter()) {
            // Folder → reason → count. Both engines can report the same folder, so their counts add up.
            let Some(folders) = value.as_object() else { continue };
            for (folder, reasons) in folders {
                let total = left_out.entry(folder.clone()).or_insert_with(|| Value::Object(serde_json::Map::new()));
                let (Some(total), Some(reasons)) = (total.as_object_mut(), reasons.as_object()) else { continue };
                for (reason, count) in reasons {
                    let sum = total.get(reason).and_then(Value::as_u64).unwrap_or(0) + count.as_u64().unwrap_or(0);
                    total.insert(reason.clone(), Value::from(sum));
                }
            }
        }
        self.left_out = if left_out.is_empty() && parts.iter().all(|part| part.left_out.is_empty()) { Value::Null } else { Value::Object(left_out) };
        // Failed anywhere is failed; else the busiest; up to date (Idle) only when every engine that has work is.
        let mut ordered: Vec<&Part> = vec![&self.rust, &self.swift];
        ordered.retain(|part| part.enabled);
        self.activity = if let Some(Activity::Failed(problem)) = ordered.iter().map(|part| &part.activity).find(|a| matches!(a, Activity::Failed(_))) {
            Activity::Failed(problem.clone())
        } else if let Some(busy) = ordered.iter().map(|part| &part.activity)
            .find(|a| matches!(a, Activity::Indexing { .. } | Activity::Finishing { .. })) {
            busy.clone()
        } else if ordered.iter().any(|part| part.activity == Activity::Scanning) {
            Activity::Scanning
        } else if ordered.iter().any(|part| part.activity == Activity::Starting) {
            Activity::Starting
        } else {
            Activity::Idle
        };
    }

    /// One line for the tray and the window: "Indexing 42% · 120 of 306", "306 files indexed".
    pub fn line(&self, has_folders: bool, model: &Value) -> String {
        if !has_folders {
            return "No folders chosen yet".into();
        }
        if let Activity::Failed(problem) = &self.activity {
            return format!("⚠︎ {problem}");
        }
        // Nothing is read before the model is in (file names are searchable once indexing starts).
        if let Some(line) = download_line(model) {
            return line;
        }
        if self.measuring {
            return "Checking this computer's speed…".into();
        }
        // The Rust engine is waiting for a reason of its own (Low Power Mode, the battery, a hot computer, its hours).
        if let (Some(why), false) = (&self.held_why, self.paused) {
            return format!("Waiting · {why}");
        }
        // An index that isn't there or can't be read is not "0 files indexed".
        if self.files == 0 && self.index_state.iter().any(|state| state == "unreadable") {
            return "⚠︎ The index can't be read".into();
        }
        if self.files == 0 && self.index_state.iter().any(|state| state == "none") && self.activity == Activity::Idle {
            return "Not indexed yet".into();
        }
        match self.activity {
            // Held or paused, no index helper runs to say it has started: what's indexed stands.
            Activity::Starting if !self.paused && self.held_until.is_none() => "Starting…".into(),
            Activity::Scanning => "Checking folders…".into(),
            Activity::Indexing { done, total } => format!("Indexing {}% · {} of {}", percent(done, total), number(done), number(total)),
            Activity::Finishing { done, total, files } => {
                let which = if files > 0 { format!("{} long {}", number(files), plural(files, "file", "files")) } else { "long files".into() };
                format!("Reading the rest of {which} · {}%", percent(done, total))
            }
            _ if self.pending > 0 => {
                let waiting = format!("{} {} waiting", number(self.pending), plural(self.pending, "file", "files"));
                match &self.held_until {
                    _ if self.paused => format!("Paused · {waiting}"),
                    Some(start) => format!("{waiting} · indexing from {start}"),
                    None => format!("{waiting} to be indexed"),
                }
            }
            _ => {
                let indexed = format!("{} {} indexed", number(self.searchable), plural(self.searchable, "file", "files"));
                match &self.held_until {
                    _ if self.paused => format!("{indexed} · paused"),
                    Some(start) => format!("{indexed} · indexing from {start}"),
                    None => indexed,
                }
            }
        }
    }

    /// A few words beside the panel's field while results may be incomplete: "Indexing 42%", "Downloading model · 42%".
    pub fn badge(&self, model: &Value) -> Option<String> {
        if model["state"] == "downloading" {
            return Some(format!("Downloading model · {}%", (fraction(model) * 100.0) as u64));
        }
        if self.paused && self.pending > 0 {
            return Some("Indexing paused".into());
        }
        match self.activity {
            Activity::Indexing { done, total } if total > 0 => Some(format!("Indexing {}%", percent(done, total))),
            _ => None,
        }
    }

    /// Something is under way or can't start: Index Now has nothing to add.
    pub fn busy(&self, model: &Value) -> bool {
        !matches!(model["state"].as_str(), Some("ready" | "off")) || self.measuring || self.paused || self.held_until.is_some()
            || matches!(self.activity, Activity::Indexing { .. } | Activity::Finishing { .. })
    }

    /// 0…1 while something is under way (the download, then an indexing pass or the rest of long files).
    pub fn progress(&self, model: &Value) -> Option<f64> {
        if model["state"] == "downloading" {
            return Some(fraction(model));
        }
        match self.activity {
            Activity::Indexing { done, total } | Activity::Finishing { done, total, .. } if total > 0 => {
                Some(done as f64 / total as f64)
            }
            _ => None,
        }
    }

    /// Why results may be incomplete right now: the model isn't in yet, or files aren't read yet.
    pub fn caveat(&self, model: &Value) -> Option<String> {
        match model["state"].as_str() {
            Some("downloading") => {
                return Some(format!("Matching words only until the model has downloaded ({}%)", (fraction(model) * 100.0) as u64))
            }
            Some("waiting" | "failed") => return Some("Matching words only: the model isn't downloaded".into()),
            Some("queued") => return Some("Matching words only until the model has downloaded".into()),
            // Nothing is downloaded by choice (Settings → Models): not a problem, but results are by words.
            Some("off") => return Some("Matching words only: the search model is off".into()),
            _ => {}
        }
        if let Activity::Indexing { done, total } = self.activity {
            if total > 0 {
                return Some(format!("Still indexing ({}%): some files aren't in yet", percent(done, total)));
            }
        }
        (self.pending > 0).then(|| {
            format!("{} {} indexed yet", number(self.pending), plural(self.pending, "file isn't", "files aren't"))
        })
    }

    /// What the pages show: the line, the progress, the caveat, and the counts.
    pub fn snapshot(&self, has_folders: bool, model: &Value) -> Value {
        let indexing = match self.activity {
            Activity::Indexing { done, total } => json!({"done": done, "total": total}),
            _ => Value::Null,
        };
        json!({
            "line": self.line(has_folders, model),
            "progress": self.progress(model),
            "caveat": self.caveat(model),
            "indexing": indexing,
            "files": self.files,
            "searchable": self.searchable,
            "pending": self.pending,
            "unfinished": self.unfinished,
            "measuring": self.measuring,
            "paused": self.paused,
            "heldUntil": self.held_until,
            "indexState": {"main": self.index_state[0], "code": self.index_state[1]},
            "heldWhy": self.held_why,
            "heldFolders": self.held_folders,
            "limitsChanged": self.limits_changed,
            "leftOut": self.left_out,
            "badge": self.badge(model),
            "busy": self.busy(model),
            "activity": match self.activity {
                Activity::Starting => "starting",
                Activity::Scanning => "syncing",
                Activity::Idle => "idle",
                Activity::Indexing { .. } => "indexing",
                Activity::Finishing { .. } => "finishing",
                Activity::Failed(_) => "failed",
            },
            "model": model,
        })
    }
}

/// While the model isn't there, how its download goes.
fn download_line(model: &Value) -> Option<String> {
    match model["state"].as_str()? {
        "downloading" => Some(format!("Downloading the model · {}%", (fraction(model) * 100.0) as u64)),
        "checking" => Some("Checking the model download…".into()),
        "waiting" => Some("Model download: waiting for the network".into()),
        "queued" => Some("Waiting for another download to finish".into()),
        "failed" => Some("⚠︎ The model download stopped".into()),
        _ => None,
    }
}

fn fraction(model: &Value) -> f64 {
    let (bytes, total) = (model["bytes"].as_f64().unwrap_or(0.0), model["total"].as_f64().unwrap_or(0.0));
    if total > 0.0 { (bytes / total).clamp(0.0, 1.0) } else { 0.0 }
}

/// Rounded down, so 100% means done.
fn percent(done: u64, total: u64) -> u64 {
    (done * 100).checked_div(total).unwrap_or(0)
}

fn plural(count: u64, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// "1,204"
pub fn number(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_the_search_model_off_words_are_searched_and_indexing_is_not_held_up() {
        let off = json!({"state": "off"});
        let status = Status::default();
        assert_eq!(status.caveat(&off).as_deref(), Some("Matching words only: the search model is off"));
        assert!(!status.busy(&off), "Index Now has something to do: the words");
        assert_eq!(status.line(true, &off), "Starting…", "no download line for a download nobody asked for");
        assert!(status.busy(&json!({"state": "queued"})));
        assert_eq!(status.line(true, &json!({"state": "queued"})), "Waiting for another download to finish");
    }

    /// The events a real basic-mode run of the Rust engine gave (no model: `index-service --supervise --backfill`, two text
    /// files and a picture it doesn't own), as the status reads them with the search model off.
    #[test]
    fn a_basic_mode_run_reads_as_done_and_not_as_waiting_or_indexing() {
        let off = json!({"state": "off"});
        let mut status = Status::default();
        let said = |status: &mut Status, event: Value| status.apply_from(Engine::Rust, &event);
        said(&mut status, json!({"event": "sync", "files": 2, "new": 2, "pending": 2, "searchable": 0, "vectors": 0, "meaning_waiting": 0,
                                  "left_out": {"/docs": {"other type": 1}}}));
        assert_eq!(status.line(true, &off), "Indexing 0% · 0 of 2");
        said(&mut status, json!({"event": "file", "done": 1, "total": 2}));
        said(&mut status, json!({"event": "file", "done": 2, "total": 2}));
        said(&mut status, json!({"event": "summary", "new": false}));
        said(&mut status, json!({"event": "waiting", "for": "model", "files": 2, "pending": 0, "searchable": 2, "vectors": 0, "meaning_waiting": 2}));
        said(&mut status, json!({"event": "exit", "reason": "model", "status": 0}));
        assert_eq!(status.caveat(&off).as_deref(), Some("Matching words only: the search model is off"));
        assert!(!status.busy(&off), "nothing under way, and Index Now has something to look at");
        assert_eq!(status.progress(&off), None);
        let line = status.line(true, &off);
        assert!(!line.contains("Indexing") && !line.contains('⚠'), "{line}");
    }

    #[test]
    fn lines() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        assert_eq!(status.line(false, &ready), "No folders chosen yet");
        assert_eq!(status.line(true, &ready), "Starting…");
        assert_eq!(status.line(true, &json!({"state": "downloading", "bytes": 432.0, "total": 865.0})),
                   "Downloading the model · 49%");
        status.apply(&json!({"event": "sync", "new": 306, "files": 306, "searchable": 0, "pending": 306}));
        assert_eq!(status.line(true, &ready), "Indexing 0% · 0 of 306");
        status.apply(&json!({"event": "file", "done": 129, "total": 306}));
        assert_eq!(status.line(true, &ready), "Indexing 42% · 129 of 306");
        assert_eq!(status.progress(&ready), Some(129.0 / 306.0));
        assert_eq!(status.caveat(&ready).as_deref(), Some("Still indexing (42%): some files aren't in yet"));
        status.apply(&json!({"event": "file", "done": 1, "total": 1, "code": true}));
        assert_eq!(status.line(true, &ready), "Indexing 42% · 129 of 306");
        status.apply(&json!({"event": "rest", "done": 40, "total": 100, "files": 3}));
        assert_eq!(status.line(true, &ready), "Reading the rest of 3 long files · 40%");
        status.apply(&json!({"event": "idle", "files": 1306, "searchable": 1306, "pending": 0, "unfinished": 0}));
        assert_eq!(status.line(true, &ready), "1,306 files indexed");
        assert_eq!(status.progress(&ready), None);
        assert_eq!(status.caveat(&ready), None);
        status.apply(&json!({"event": "error", "message": "worker died", "fatal": true}));
        assert_eq!(status.line(true, &ready), "⚠︎ Indexing stopped");

        let mut held = Status { held_until: Some("01:00".into()), ..Status::default() };
        held.apply(&json!({"event": "counts", "files": 70, "searchable": 66, "pending": 4, "unfinished": 0}));
        assert_eq!(held.line(true, &ready), "4 files waiting · indexing from 01:00");
        assert!(held.busy(&ready));
        held.held_until = None;
        held.paused = true;
        assert_eq!(held.line(true, &ready), "Paused · 4 files waiting");
    }

    fn rust(status: &mut Status, event: Value) {
        status.apply_from(Engine::Rust, &event);
    }

    #[test]
    fn the_numbers_are_both_engines_added_and_up_to_date_only_when_both_are() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        rust(&mut status, json!({"event": "idle", "files": 10, "searchable": 10, "pending": 0, "unfinished": 0}));
        assert_eq!(status.files, 10);
        assert_ne!(status.activity, Activity::Idle, "Swift hasn't said anything");
        assert_eq!(status.line(true, &ready), "Starting…");
        status.apply(&json!({"event": "idle", "files": 5, "searchable": 4, "pending": 1, "unfinished": 0}));
        assert_eq!((status.files, status.searchable, status.pending), (15, 14, 1));
        assert_eq!(status.activity, Activity::Idle);
        rust(&mut status, json!({"event": "file", "done": 1, "total": 4, "state": "done"}));
        assert_eq!(status.line(true, &ready), "Indexing 25% · 1 of 4");
        status.apply(&json!({"event": "file", "done": 3, "total": 3, "code": true}));
        assert_eq!(status.line(true, &ready), "Indexing 25% · 1 of 4", "the Swift engine's code is no more");
    }

    #[test]
    fn the_rust_engines_code_and_text_counts_both_count() {
        let mut status = Status::default();
        rust(&mut status, json!({"event": "idle", "files": 7, "searchable": 7, "pending": 0, "unfinished": 0, "code": false}));
        rust(&mut status, json!({"event": "idle", "files": 100, "searchable": 90, "pending": 10, "unfinished": 0, "code": true}));
        assert_eq!((status.files, status.searchable, status.pending), (107, 97, 10));
    }

    #[test]
    fn an_engine_with_nothing_to_read_is_not_waited_for() {
        let mut status = Status::default();
        rust(&mut status, json!({"event": "idle", "files": 1, "searchable": 1, "pending": 0, "unfinished": 0}));
        status.set_enabled(Engine::Swift, false);
        assert_eq!(status.activity, Activity::Idle);
        status.set_enabled(Engine::Swift, true);
        assert_eq!(status.activity, Activity::Starting);
    }

    #[test]
    fn a_hold_is_shown_with_its_reason_and_ends_with_the_next_word() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "sync", "new": 4, "files": 4, "searchable": 0, "pending": 4}));
        rust(&mut status, json!({"event": "held", "why": "Low Power Mode is on", "model": false}));
        assert_eq!(status.line(true, &ready), "Waiting · Low Power Mode is on");
        assert_eq!(status.snapshot(true, &ready)["heldWhy"], "Low Power Mode is on");
        rust(&mut status, json!({"event": "file", "done": 1, "total": 4, "state": "done"}));
        assert_eq!(status.snapshot(true, &ready)["heldWhy"], Value::Null);
    }

    #[test]
    fn the_supervised_exits_75_and_76_are_not_an_error_and_a_stop_is_shown_in_its_words() {
        let ready = json!({"state": "ready"});
        for code in [75, 76] {
            let mut status = Status::default();
            status.set_enabled(Engine::Swift, false);
            rust(&mut status, json!({"event": "sync", "new": 4, "files": 4, "searchable": 0, "pending": 4}));
            rust(&mut status, json!({"event": "exit", "status": code}));
            rust(&mut status, json!({"event": "restarting", "after": code, "restarted": code == 75}));
            assert_eq!(status.activity, Activity::Indexing { done: 0, total: 4 }, "{code}");
            rust(&mut status, json!({"event": "ended", "status": code, "owed": false}));
            assert!(!matches!(status.activity, Activity::Failed(_)), "{code}");
        }
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "stop", "why": "the memory limit is too low for this folder"}));
        rust(&mut status, json!({"event": "ended", "status": 77, "owed": false}));
        assert_eq!(status.line(true, &ready), "⚠︎ Indexing stopped: the memory limit is too low for this folder");
    }

    #[test]
    fn limits_changed_and_folders_held_are_kept_for_the_pages() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        rust(&mut status, json!({"event": "limits", "changes": ["threads: 9 is not allowed (1 to the number of performance cores); using 4"]}));
        rust(&mut status, json!({"event": "held_folders", "folders": ["/mnt/x"], "message": "This folder looks empty"}));
        let snapshot = status.snapshot(true, &ready);
        assert_eq!(snapshot["heldFolders"], json!(["/mnt/x"]));
        assert_eq!(snapshot["limitsChanged"].as_array().map(Vec::len), Some(1));
    }

    #[test]
    fn an_index_not_made_yet_or_unreadable_is_not_zero_files_indexed() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 0, "searchable": 0, "pending": 0, "unfinished": 0}));
        assert_eq!(status.line(true, &ready), "0 files indexed");
        status.set_index_state(&json!({"main": "none", "code": "ready"}));
        assert_eq!(status.line(true, &ready), "Not indexed yet");
        status.set_index_state(&json!({"main": "ready", "code": "unreadable"}));
        assert_eq!(status.line(true, &ready), "⚠︎ The index can't be read");
        status.set_index_state(&json!({}));
        assert_eq!(status.snapshot(true, &ready)["indexState"], json!({"main": "ready", "code": "ready"}));
    }

    #[test]
    fn the_folders_left_out_add_up_when_both_engines_report_the_same_folder() {
        let mut status = Status::default();
        status.apply_from(Engine::Swift, &json!({"event": "sync", "left_out": {
            "/Docs/drafts": {"hidden": 3, "rule": 2},
            "/Docs/old": {"rule": 5}
        }}));
        rust(&mut status, json!({"event": "sync", "left_out": {
            "/Docs/drafts": {"hidden": 4, "size": 1},
            "/Docs/old": {"rule": 1}
        }}));
        assert_eq!(status.left_out, json!({
            "/Docs/drafts": {"hidden": 7, "rule": 2, "size": 1},
            "/Docs/old": {"rule": 6}
        }));
    }

    #[test]
    fn numbers() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1000), "1,000");
        assert_eq!(number(1234567), "1,234,567");
    }
}
