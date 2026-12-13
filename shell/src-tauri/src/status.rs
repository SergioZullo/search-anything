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
    /// Every file is read; what is added to them goes on: `done` of `total` contents of this `stage`.
    Adding { stage: Stage, done: u64, total: u64 },
    Failed(String),
}

/// The work that goes on after the words of a file are in, each with its own progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The vectors that let search find by meaning.
    Meaning,
    /// Class and method names of code.
    Structure,
    /// What each method does, in words.
    Purpose,
    /// What each document is about, in words.
    Describe,
}

impl Stage {
    /// The line for the window and the tray: what is going on and how far.
    fn line(self, percent: u64, words_ready: bool) -> String {
        match self {
            Stage::Meaning if words_ready => format!("Words ready · adding meaning {percent}%"),
            Stage::Meaning => format!("Adding meaning · {percent}%"),
            Stage::Structure => format!("Reading code structure · {percent}%"),
            Stage::Purpose => format!("Describing code · {percent}%"),
            Stage::Describe => format!("Describing documents · {percent}%"),
        }
    }

    /// What results lack until it is done.
    fn caveat(self, percent: u64) -> String {
        match self {
            Stage::Meaning => format!("Meaning isn't added to some files yet ({percent}%)"),
            Stage::Structure => format!("Class and method names aren't in yet ({percent}%)"),
            Stage::Purpose => format!("Code descriptions aren't in yet ({percent}%)"),
            Stage::Describe => format!("Document descriptions aren't in yet ({percent}%)"),
        }
    }

    fn badge(self) -> &'static str {
        match self {
            Stage::Meaning => "Adding meaning",
            Stage::Structure => "Reading code structure",
            Stage::Purpose => "Describing code",
            Stage::Describe => "Describing documents",
        }
    }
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
    /// Files this engine set aside since its last sync (a reader that couldn't be started, no room for one): they are
    /// tried again at the next sync. Counted from the `file` events that say `pending`; a sync starts the count over.
    parked: u64,
}

impl Default for Part {
    fn default() -> Part {
        Part { activity: Activity::Starting, enabled: true, main: Counts::default(), code: Counts::default(), missing: Vec::new(),
               unreadable: Vec::new(), left_out: Vec::new(), parked: 0 }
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
    /// Waiting files that are set aside until the next sync (a part of `pending`).
    pub parked: u64,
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
            parked: 0,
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
        let read = |prefix: &str| Counts {
            files: count(&format!("{prefix}files")),
            searchable: count(&format!("{prefix}searchable")),
            pending: count(&format!("{prefix}pending")),
            unfinished: count(&format!("{prefix}unfinished")),
        };
        // The Rust engine's `sync` and `idle` carry both indexes' counts, the code ones as `code_files` and the like,
        // whichever index the event is about; the unprefixed ones are the text index's. An index whose count failed has no
        // keys in the event (service.rs `counts`): its last good numbers stand, not zeros.
        if event["files"].is_u64() {
            part.main = read("");
        }
        if event["code_files"].is_u64() {
            part.code = read("code_");
        }
        let counts = if code { &mut part.code } else { &mut part.main };
        if matches!(name, "sync" | "scanning") {
            part.parked = 0;
        }
        // Whether a stage's event says it has work left: the stage then runs, and a finished one ends what it began.
        let stage_event = |stage: Stage, done: u64, waiting: u64, running: bool, activity: &mut Activity| {
            if matches!(activity, Activity::Failed(_)) {
                return;
            }
            if running && waiting > 0 {
                *activity = Activity::Adding { stage, done, total: done + waiting };
            } else if matches!(activity, Activity::Adding { stage: was, .. } if *was == stage) {
                *activity = Activity::Idle;
            }
        };
        match name {
            "scanning" if !matches!(part.activity, Activity::Failed(_)) => part.activity = Activity::Scanning,
            "meaning" if matches!(event["state"].as_str(), Some("started" | "progress" | "done")) => {
                let running = event["state"] != "done";
                stage_event(Stage::Meaning, count("done"), count("waiting"), running, &mut part.activity);
            }
            "structure" => {
                let running = event["complete"] != true;
                stage_event(Stage::Structure, count("done"), count("waiting"), running, &mut part.activity);
            }
            "purpose" => {
                let running = event["complete"] != true;
                stage_event(Stage::Purpose, count("done"), count("waiting"), running, &mut part.activity);
            }
            // Said once at the end of a pass: what is left is for the next one.
            "describe" => stage_event(Stage::Describe, count("done"), count("waiting"), true, &mut part.activity),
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
                // The counts come with a sync; each file read since leaves "waiting". A file set aside stays in it.
                if event["state"] == "pending" {
                    part.parked += 1;
                } else {
                    counts.pending = counts.pending.saturating_sub(1);
                }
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
                if matches!(part.activity, Activity::Starting | Activity::Scanning | Activity::Indexing { .. } | Activity::Finishing { .. } | Activity::Adding { .. }) {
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
        // Set-aside files that are read leave the count with the last of the waiting ones, not only with the next sync.
        let part = self.part(engine);
        if part.main.pending + part.code.pending == 0 {
            part.parked = 0;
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
        self.parked = parts.iter().map(|part| part.parked).sum();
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
            .find(|a| matches!(a, Activity::Indexing { .. } | Activity::Finishing { .. }))
            // Reading files comes before what is added to them: that is what the person waits for.
            .or_else(|| ordered.iter().map(|part| &part.activity).find(|a| matches!(a, Activity::Adding { .. }))) {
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
            // Every file read and the pass not over yet: the next stage hasn't said so. Not "100%" while work is left.
            Activity::Indexing { done, total } if total > 0 && done >= total => "Finishing up…".into(),
            Activity::Indexing { done, total } => format!("Indexing {}% · {} of {}", percent(done, total), number(done), number(total)),
            Activity::Adding { stage, done, total } => stage.line(running_percent(done, total), self.pending == 0 && self.unfinished == 0),
            Activity::Finishing { done, total, files } => {
                let which = if files > 0 { format!("{} long {}", number(files), plural(files, "file", "files")) } else { "long files".into() };
                format!("Reading the rest of {which} · {}%", percent(done, total))
            }
            _ if self.pending > 0 => {
                let waiting = format!("{} {} waiting", number(self.pending), plural(self.pending, "file", "files"));
                match &self.held_until {
                    _ if self.paused => format!("Paused · {waiting}"),
                    Some(start) => format!("{waiting} · indexing from {start}"),
                    // Set aside, not forgotten: say that they come back, and when.
                    None if self.parked > 0 => format!("{waiting} · {} tried again at the next check", number(self.parked.min(self.pending))),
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
            Activity::Indexing { done, total } if total > 0 && done < total => Some(format!("Indexing {}%", percent(done, total))),
            Activity::Indexing { total, .. } if total > 0 => Some("Finishing up".into()),
            Activity::Adding { stage, .. } => Some(stage.badge().into()),
            _ => None,
        }
    }

    /// Something is under way or can't start: Index Now has nothing to add.
    pub fn busy(&self, model: &Value) -> bool {
        !matches!(model["state"].as_str(), Some("ready" | "off")) || self.measuring || self.paused || self.held_until.is_some()
            || matches!(self.activity, Activity::Indexing { .. } | Activity::Finishing { .. } | Activity::Adding { .. })
    }

    /// 0…1 while something is under way (the download, then an indexing pass or the rest of long files).
    pub fn progress(&self, model: &Value) -> Option<f64> {
        if model["state"] == "downloading" {
            return Some(fraction(model));
        }
        match self.activity {
            // Never a full ring while the pass isn't over.
            Activity::Indexing { done, total } | Activity::Finishing { done, total, .. } | Activity::Adding { done, total, .. } if total > 0 => {
                Some((done as f64 / total as f64).min(0.99))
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
        match self.activity {
            // Files still to read. Once all are read the pass isn't "missing files": what is left says so itself.
            Activity::Indexing { done, total } if total > 0 && done < total => {
                return Some(format!("Still indexing ({}%): some files aren't in yet", percent(done, total)));
            }
            Activity::Adding { stage, done, total } => {
                // Files not read yet are still said, beside what the stage lacks.
                let caveat = stage.caveat(running_percent(done, total));
                return Some(self.not_read(true).map_or(caveat.clone(), |left| format!("{caveat}; {left}")));
            }
            _ => {}
        }
        self.not_read(false)
    }

    /// Files that are waiting or half read, as the right side of the footer says them.
    fn not_read(&self, with_unfinished: bool) -> Option<String> {
        let mut parts = Vec::new();
        if self.pending > 0 {
            let mut left = format!("{} {} indexed yet", number(self.pending), plural(self.pending, "file isn't", "files aren't"));
            if self.parked.min(self.pending) > 0 {
                left = format!("{left} ({} tried again at the next check)", number(self.parked.min(self.pending)));
            }
            parts.push(left);
        }
        if with_unfinished && self.unfinished > 0 {
            parts.push(format!("{} long {} not read to the end", number(self.unfinished), plural(self.unfinished, "file is", "files are")));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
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
            "parked": self.parked,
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
                Activity::Adding { .. } => "adding",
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

/// For a pass that is under way: rounded down and never 100, because at 100 the pass would be over.
fn running_percent(done: u64, total: u64) -> u64 {
    percent(done, total).min(99)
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
        rust(&mut status, json!({"event": "idle", "code_files": 100, "code_searchable": 90, "code_pending": 10, "code_unfinished": 0, "code": true}));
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

    /// The window shows `line` on the left and `caveat` on the right at the same moment: they may not tell two stories.
    /// Nothing says "100%" while a stage runs, and a caveat is there only while something is left.
    fn story(status: &Status, ready: &Value) -> (String, Option<String>) {
        let (line, caveat) = (status.line(true, ready), status.caveat(ready));
        if status.busy(ready) {
            assert!(!line.contains("100%"), "{line}");
            assert!(!caveat.clone().unwrap_or_default().contains("100%"), "{caveat:?}");
            assert!(status.progress(ready).is_none_or(|p| p < 1.0), "{:?}", status.progress(ready));
        } else {
            // Nothing under way: no stage left running, and no caveat that tells of one.
            assert_ne!(status.snapshot(true, ready)["activity"], "adding", "{line}");
            assert_eq!(caveat.as_ref().filter(|c| c.starts_with("Still") || c.contains("added") || c.contains("in yet")), None, "{line} / {caveat:?}");
        }
        (line, caveat)
    }

    /// The owner's report: "Indexing 100% · 2,305 of 2,305" on the left and "Still indexing (100%): some files aren't in
    /// yet" on the right, while the Rust engine had read every file and was adding the meaning.
    #[test]
    fn all_files_read_and_meaning_running_says_so_on_both_sides() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "sync", "new": 2305, "files": 2305, "pending": 2305, "searchable": 0, "code": false,
                                  "code_files": 0, "code_pending": 0, "code_searchable": 0}));
        // The real run: one `file` event for each, the last one at 2305 of 2305, then the meaning stage.
        for done in 1..=2305 {
            rust(&mut status, json!({"event": "file", "done": done, "total": 2305, "state": "done"}));
        }
        assert_eq!((status.pending, status.searchable), (0, 2305));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "Finishing up…");
        assert_eq!(caveat, None, "every file is read: nothing 'isn't in yet' on the words' side");
        rust(&mut status, json!({"event": "meaning", "state": "started", "done": 0, "waiting": 2305, "code": false}));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 1450, "waiting": 855, "code": false}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "Words ready · adding meaning 62%");
        assert_eq!(caveat.as_deref(), Some("Meaning isn't added to some files yet (62%)"));
        assert_eq!(status.snapshot(true, &ready)["activity"], "adding");
        assert_eq!(status.progress(&ready), Some(1450.0 / 2305.0));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 2304, "waiting": 1, "code": false}));
        assert_eq!(story(&status, &ready).0, "Words ready · adding meaning 99%", "rounded down: 100 would mean over");
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 2305, "waiting": 0, "code": false}));
        assert_eq!(story(&status, &ready).0, "2,305 files indexed", "nothing waits for its meaning: nothing is said");
        rust(&mut status, json!({"event": "meaning", "state": "done", "done": 2305, "waiting": 0, "code": false}));
        rust(&mut status, json!({"event": "idle", "files": 2305, "searchable": 2305, "pending": 0, "unfinished": 0, "code_files": 0,
                                  "code_searchable": 0, "code_pending": 0, "code_unfinished": 0}));
        assert_eq!(story(&status, &ready), ("2,305 files indexed".to_string(), None));
    }

    #[test]
    fn words_done_with_nothing_pending_reads_words_ready_while_meaning_runs() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "sync", "new": 0, "files": 100, "pending": 0, "searchable": 100, "code": false, "code_files": 0}));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 63, "waiting": 37, "code": false}));
        assert_eq!(story(&status, &ready).0, "Words ready · adding meaning 63%");
        assert_eq!(status.badge(&ready).as_deref(), Some("Adding meaning"));
    }

    #[test]
    fn a_file_set_aside_is_counted_and_said_to_come_back_and_leaves_with_the_next_sync() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "sync", "new": 3, "files": 10, "pending": 3, "searchable": 7, "code": false, "code_files": 0}));
        rust(&mut status, json!({"event": "file", "state": "done", "done": 1, "total": 3}));
        rust(&mut status, json!({"event": "file", "state": "pending", "note": "no room for a reader", "done": 1, "total": 3, "path": "/a.pdf"}));
        rust(&mut status, json!({"event": "file", "state": "pending", "note": "no room for a reader", "done": 1, "total": 3, "path": "/b.pdf"}));
        assert_eq!((status.pending, status.parked), (2, 2), "a file set aside is still waiting");
        rust(&mut status, json!({"event": "idle", "files": 10, "pending": 2, "searchable": 8, "code": false, "code_files": 0}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "2 files waiting · 2 tried again at the next check");
        assert_eq!(caveat.as_deref(), Some("2 files aren't indexed yet (2 tried again at the next check)"));
        rust(&mut status, json!({"event": "sync", "new": 0, "files": 10, "pending": 2, "searchable": 8, "code": false, "code_files": 0}));
        assert_eq!(status.parked, 0);
        assert_eq!(story(&status, &ready).0, "2 files waiting to be indexed");
    }

    #[test]
    fn the_code_index_levels_each_say_what_they_do_and_end_when_complete() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 40, "code_searchable": 40,
                                  "code_pending": 0}));
        assert_eq!((status.files, status.searchable), (45, 45), "each index counted once");
        rust(&mut status, json!({"event": "structure", "done": 10, "waiting": 30, "complete": false, "code": true}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!((line.as_str(), caveat.as_deref()), ("Reading code structure · 25%", Some("Class and method names aren't in yet (25%)")));
        rust(&mut status, json!({"event": "structure", "done": 40, "waiting": 0, "complete": true, "code": true}));
        assert_eq!(status.activity, Activity::Idle);
        rust(&mut status, json!({"event": "purpose", "done": 4, "waiting": 12, "complete": false, "code": true}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!((line.as_str(), caveat.as_deref()), ("Describing code · 25%", Some("Code descriptions aren't in yet (25%)")));
        rust(&mut status, json!({"event": "purpose", "done": 16, "waiting": 0, "complete": true, "code": true}));
        rust(&mut status, json!({"event": "describe", "described": 1, "done": 3, "waiting": 1}));
        assert_eq!(story(&status, &ready).0, "Describing documents · 75%");
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 40, "code_searchable": 40, "code_pending": 0}));
        assert_eq!(story(&status, &ready), ("45 files indexed".to_string(), None));
    }

    #[test]
    fn with_both_engines_reading_files_come_before_what_the_other_adds() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 10, "waiting": 90, "code": false}));
        status.apply(&json!({"event": "sync", "new": 200, "files": 200, "pending": 200, "searchable": 0}));
        status.apply(&json!({"event": "file", "done": 50, "total": 200}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "Indexing 25% · 50 of 200");
        assert_eq!(caveat.as_deref(), Some("Still indexing (25%): some files aren't in yet"));
        status.apply(&json!({"event": "idle", "files": 200, "searchable": 200, "pending": 0, "unfinished": 0}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "Words ready · adding meaning 10%", "the Swift engine is done, the Rust one adds meaning");
        assert_eq!(caveat.as_deref(), Some("Meaning isn't added to some files yet (10%)"));
        rust(&mut status, json!({"event": "exit", "status": 0}));
        assert_eq!(story(&status, &ready).1, None);
    }


    /// What the pages receive: the footer's left (`line`, `progress`), right (`caveat`), the panel's `badge`, setup's `activity`,
    /// and Settings' `parked`, in the snapshot's JSON.
    #[test]
    fn the_snapshot_the_pages_get_carries_the_stage_and_the_parked_files() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 100, "searchable": 98, "pending": 2, "code_files": 0}));
        rust(&mut status, json!({"event": "file", "state": "pending", "done": 0, "total": 0}));
        rust(&mut status, json!({"event": "file", "state": "pending", "done": 0, "total": 0}));
        let idle = status.snapshot(true, &ready);
        assert_eq!((idle["parked"].clone(), idle["pending"].clone()), (json!(2), json!(2)));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 63, "waiting": 37, "code": false}));
        let adding = status.snapshot(true, &ready);
        assert_eq!(adding["activity"], "adding");
        assert_eq!(adding["badge"], "Adding meaning");
        assert_eq!(adding["caveat"], "Meaning isn't added to some files yet (63%); 2 files aren't indexed yet (2 tried again at the next check)");
        assert_eq!(adding["progress"], 0.63);
        assert_eq!(adding["indexing"], Value::Null);
        assert!(!adding["line"].as_str().unwrap_or_default().contains("100%"));
    }

    #[test]
    fn a_count_that_failed_leaves_the_last_good_numbers_and_never_text_counts_in_the_code_index() {
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 7, "searchable": 7, "pending": 0, "code_files": 40, "code_searchable": 39, "code_pending": 1}));
        assert_eq!((status.files, status.pending), (47, 1));
        // The code index's count failed: its keys are not in the event.
        rust(&mut status, json!({"event": "sync", "code": true, "new": 0, "files": 8, "searchable": 8, "pending": 0, "unfinished": 0, "meaning_waiting": 0}));
        assert_eq!((status.files, status.searchable, status.pending), (48, 47, 1), "code stays 40 files, 1 waiting");
        // The text index's count failed.
        rust(&mut status, json!({"event": "sync", "code": false, "new": 0, "code_files": 41, "code_searchable": 41, "code_pending": 0}));
        assert_eq!((status.files, status.searchable, status.pending), (49, 49, 0), "text stays 8 files");
    }

    #[test]
    fn the_caveat_while_a_stage_runs_still_says_files_that_are_not_in() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 10, "searchable": 6, "pending": 3, "unfinished": 1, "code_files": 0}));
        rust(&mut status, json!({"event": "file", "state": "pending", "done": 0, "total": 0}));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 63, "waiting": 37, "code": false}));
        let (line, caveat) = story(&status, &ready);
        assert_eq!(line, "Adding meaning · 63%", "not 'Words ready': files wait and one is half read");
        assert_eq!(caveat.as_deref(), Some("Meaning isn't added to some files yet (63%); 3 files aren't indexed yet (1 tried again at the next check); 1 long file is not read to the end"));
        // The Swift backlog counts too.
        let mut both = Status::default();
        both.apply(&json!({"event": "idle", "files": 5, "searchable": 2, "pending": 3, "unfinished": 0}));
        rust(&mut both, json!({"event": "meaning", "state": "progress", "done": 1, "waiting": 9, "code": false}));
        assert_eq!(story(&both, &ready).1.as_deref(), Some("Meaning isn't added to some files yet (10%); 3 files aren't indexed yet"));
    }

    #[test]
    fn set_aside_files_that_are_read_leave_the_count_before_the_next_sync() {
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "sync", "new": 1, "files": 1, "pending": 1, "searchable": 0, "code_files": 0}));
        rust(&mut status, json!({"event": "file", "state": "pending", "done": 0, "total": 1}));
        assert_eq!(status.parked, 1);
        rust(&mut status, json!({"event": "idle", "files": 1, "pending": 0, "searchable": 1, "code_files": 0}));
        assert_eq!(status.parked, 0);
    }

    #[test]
    fn a_failed_meaning_for_one_file_does_not_start_or_end_the_stage() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 0}));
        rust(&mut status, json!({"event": "meaning", "state": "failed", "path": "/a.txt", "note": "refused", "code": false}));
        assert_eq!(story(&status, &ready).0, "5 files indexed");
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 1, "waiting": 3, "code": false}));
        rust(&mut status, json!({"event": "meaning", "state": "failed", "path": "/a.txt", "note": "refused", "code": false}));
        assert_eq!(story(&status, &ready).0, "Words ready · adding meaning 25%");
    }

    #[test]
    fn an_interrupted_stage_is_cleared_by_the_next_idle_and_a_restart_exit_keeps_it() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 0}));
        rust(&mut status, json!({"event": "meaning", "state": "progress", "done": 1, "waiting": 3, "code": false}));
        // Exit 75 and 76 are answered with a new process: the work goes on, no error.
        for code in [75, 76] {
            rust(&mut status, json!({"event": "exit", "status": code}));
            assert_eq!(status.snapshot(true, &ready)["activity"], "adding", "{code}");
            assert!(!matches!(status.activity, Activity::Failed(_)));
        }
        // No `meaning done`: the stage was interrupted (a sync, a stop). The idle that follows ends it.
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 0}));
        assert_eq!(story(&status, &ready), ("5 files indexed".to_string(), None));
        // A helper that ends while a stage runs ends it too.
        rust(&mut status, json!({"event": "structure", "done": 1, "waiting": 3, "complete": false, "code": true}));
        rust(&mut status, json!({"event": "exit", "status": 0}));
        assert_eq!(story(&status, &ready).1, None);
    }

    #[test]
    fn a_describe_report_without_counts_ends_nothing_and_starts_nothing() {
        let ready = json!({"state": "ready"});
        let mut status = Status::default();
        status.set_enabled(Engine::Swift, false);
        rust(&mut status, json!({"event": "idle", "files": 5, "searchable": 5, "pending": 0, "code_files": 0}));
        rust(&mut status, json!({"event": "describe", "described": 0, "marked": 0, "wrote": 0, "done": null, "waiting": null}));
        assert_eq!(story(&status, &ready), ("5 files indexed".to_string(), None));
    }

    #[test]
    fn numbers() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1000), "1,000");
        assert_eq!(number(1234567), "1,234,567");
    }
}
