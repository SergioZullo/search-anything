//! The helper processes (DigUp's engine, `digup`, still), which do all the work: `digup search-service` answers the panel (a JSON request per line
//! in, the reply on a line out with the request's id; lines without an id are events), and `digup index-service` keeps
//! the index current (commands in, events out) and exits when it's done. Sources/digup has both protocols. Each one's
//! output is read on a thread of its own, which waits for the process when its output ends, so none is left a zombie.

use crate::engines::Engine;
use crate::options::Options;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

type EventSink = Arc<dyn Fn(Value) + Send + Sync>;

/// The one place the helper's command lines are made, for the services (`launch`) and for the runs that wait for the
/// helper's answer (`command`). Each is told `--index` and the model's folder, always: the helper's own defaults are
/// DigUp's index and DigUp's models, and this app must never reach them.
#[derive(Clone)]
pub struct Helper {
    program: PathBuf,
    index: PathBuf,
    models: PathBuf,
    /// The model runs on the processor (Settings): `DIGUP_DEVICE=cpu`.
    processor_only: bool,
    /// Where PDFium is, told to the Rust engine (`--pdfium`) for the workers that read PDFs. The Swift helper has its own.
    pdfium: Option<PathBuf>,
}

impl Helper {
    /// The Swift helper, `digup`, in the app's own index folder.
    pub fn new(options: &Options, processor_only: bool) -> Helper {
        Helper::for_engine(options, Engine::Swift, processor_only)
    }

    /// An engine's helper. The Rust engine keeps its indexes in `text/` below the app's index folder, so the two never
    /// share a file; both are always told `--index` and where the model is.
    pub fn for_engine(options: &Options, engine: Engine, processor_only: bool) -> Helper {
        let (program, index, pdfium) = match engine {
            Engine::Swift => (options.helper.clone(), options.index.clone(), None),
            Engine::Rust => (options.engine.clone(), crate::options::text_index(&options.index), Some(options.pdfium.clone())),
        };
        Helper { program, index, models: options.models.folder.clone(), processor_only, pdfium }
    }

    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    /// `args` (the helper's command first) with `--index <folder>` after the command.
    pub fn arguments(&self, args: Vec<String>) -> Vec<String> {
        let mut args = args.into_iter();
        let mut all: Vec<String> = args.next().into_iter().collect();
        all.extend(["--index".to_string(), self.index.display().to_string()]);
        if let Some(pdfium) = &self.pdfium {
            all.extend(["--pdfium".to_string(), pdfium.display().to_string()]);
        }
        all.extend(args);
        all
    }

    /// What every helper gets: where the model is, and `DIGUP_DEVICE=cpu` when the person chose the processor.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![("DIGUP_MODELS".to_string(), self.models.display().to_string())];
        if self.processor_only {
            env.push(("DIGUP_DEVICE".to_string(), "cpu".to_string()));
        }
        env
    }

    /// A service or a download, to run in `background` (below the person's own programs for the processor).
    pub fn launch(&self, args: Vec<String>, log: PathBuf, background: bool) -> Launch {
        Launch { program: self.program.clone(), args: self.arguments(args), env: self.env(), log: Some(log), background, stamp: String::new() }
    }

    /// A run that ends with its answer (`estimate`, `speed`), for the caller to start and wait on.
    pub fn command(&self, args: Vec<String>) -> Command {
        let mut command = Command::new(&self.program);
        command.args(self.arguments(args)).envs(self.env());
        command
    }
}

/// How a helper is started (made by `Helper::launch`).
#[derive(Clone)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Where its standard error goes (llama.cpp and the helper write their warnings there).
    pub log: Option<PathBuf>,
    /// Work in the background (indexing, the download): below the person's own programs for the processor.
    pub background: bool,
    /// What else decides whether a running helper is the one wanted: the contents of the files its arguments name (the
    /// Rust engine reads its filters and limits from files, so the same arguments can mean different work).
    pub stamp: String,
}

impl Launch {
    /// The same launch under `taskpolicy -c utility` (a Mac): the whole program, the threads llama.cpp makes included,
    /// runs capped at the utility class (DECISIONS 10). Elsewhere it is returned as it is. `--index` is still among the
    /// arguments, which `spawn` insists on.
    pub fn at_utility(self) -> Launch {
        if !cfg!(target_os = "macos") {
            return self;
        }
        let mut args = vec!["-c".to_string(), "utility".to_string(), self.program.display().to_string()];
        args.extend(self.args);
        Launch { program: PathBuf::from("/usr/sbin/taskpolicy"), args, background: false, ..self }
    }

    fn spawn(&self) -> Result<(Child, ChildStdin, ChildStdout), String> {
        // A launch made some other way would fall back to DigUp's index: it doesn't start.
        if !self.args.iter().any(|arg| arg == "--index") {
            return Err("the helper was not told which index to use".to_string());
        }
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .envs(self.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(match self.log.as_ref().and_then(|path| open_log(path)) {
                Some(file) => Stdio::from(file),
                None => Stdio::null(),
            });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW (no console flashes up), and BELOW_NORMAL_PRIORITY_CLASS for background work.
            command.creation_flags(0x0800_0000 | if self.background { 0x0000_4000 } else { 0 });
        }
        #[cfg(unix)]
        if self.background {
            use std::os::unix::process::CommandExt;
            // SAFETY: nice() only changes the new process's own priority, between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    libc::nice(10);
                    Ok(())
                });
            }
        }
        let mut child = command.spawn().map_err(|error| format!("can't start {}: {error}", self.program.display()))?;
        #[cfg(windows)]
        job::add(&child);
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        Ok((child, stdin, stdout))
    }
}

/// A log file grows to this and is then moved to `<name>.old` (the one before that is deleted) at the next start of what
/// writes it: 5 MB, so a log and its `.old` are at most 10 MB, plus what one run writes after it is opened.
pub const LOG_LIMIT: u64 = 5 << 20;

/// Opens a log to append to, after moving one that has reached `LOG_LIMIT` aside (`.old`). None when it can't be opened:
/// the process then runs without a log, as it did.
pub fn open_log(path: &Path) -> Option<std::fs::File> {
    {
        // One at a time: the look at the size and the rename are one step, or a second thread would find the big log gone,
        // take the fresh one for it and move that over the `.old`.
        static ROTATING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ROTATING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if std::fs::metadata(path).is_ok_and(|meta| meta.len() >= LOG_LIMIT) {
            let mut old = path.as_os_str().to_owned();
            old.push(".old");
            // A rename over an older `.old` replaces it; if it fails the log goes on growing, which is the lesser harm.
            let _ = std::fs::rename(path, old);
        }
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

/// A process started apart from the helpers here (the speed check, folder estimates): on Windows it joins their job, so it
/// ends with DigUp, and with them before an update's installer runs.
pub fn adopt(child: &Child) {
    #[cfg(windows)]
    job::add(child);
    #[cfg(not(windows))]
    let _ = child;
}

/// Before an update's installer replaces the helper's files (Windows, where a running program's files can't be
/// replaced): every process in the job ends, and is gone, within five seconds.
pub fn end_all() {
    #[cfg(windows)]
    job::end_all();
}

/// Asks the process to stop (`farewell` on stdin, then stdin closed), and ends it if it hasn't within two seconds.
fn stop(mut child: Child, mut stdin: ChildStdin, farewell: &str) {
    let _ = writeln!(stdin, "{farewell}").and_then(|_| stdin.flush());
    drop(stdin);
    for _ in 0..40 {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Each helper started gets a number, so the thread reading it knows whether its slot still holds it or a newer one.
static STARTED: AtomicU64 = AtomicU64::new(1);

/// A helper whose output ended is on its way out: waits for it (up to five seconds) and gives its exit code.
fn reap(child: &mut Child) -> Option<i32> {
    for _ in 0..100 {
        match child.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => return None,
        }
    }
    None
}

/// `digup search-service`: started on the first request, and again after it died.
pub struct SearchService {
    launch: Launch,
    running: Arc<Mutex<Option<Searching>>>,
    next_id: AtomicU64,
    on_event: EventSink,
    /// What a new process is told first (the Rust searcher forgets its folders when it ends by itself, which is
    /// normal when idle).
    on_start: Option<Arc<dyn Fn() -> Vec<Value> + Send + Sync>>,
}

struct Searching {
    child: Child,
    stdin: ChildStdin,
    number: u64,
    /// Replies still to come, by request id. Each process has its own, so one that dies fails only its own requests.
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
}

impl SearchService {
    pub fn new(launch: Launch, on_event: impl Fn(Value) + Send + Sync + 'static) -> SearchService {
        SearchService {
            launch,
            running: Arc::default(),
            next_id: AtomicU64::new(1),
            on_event: Arc::new(on_event),
            on_start: None,
        }
    }

    /// Requests sent to every process as it starts, before anything else.
    pub fn told_on_start(mut self, requests: impl Fn() -> Vec<Value> + Send + Sync + 'static) -> SearchService {
        self.on_start = Some(Arc::new(requests));
        self
    }

    /// Whether a process is running now: whoever only wants to tell it something doesn't start one.
    pub fn is_running(&self) -> bool {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(searching) = running.as_mut() {
            if !matches!(searching.child.try_wait(), Ok(None)) {
                *running = None;
            }
        }
        running.is_some()
    }

    /// Sends a request and waits for its reply.
    pub async fn ask(&self, mut request: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        request["id"] = json!(id);
        let reply = self.send(id, &request)?;
        let reply = reply.await.map_err(|_| "the search helper stopped".to_string())?;
        match reply.get("ok") {
            Some(Value::Bool(false)) => Err(reply["error"].as_str().unwrap_or("the helper failed").to_string()),
            _ => Ok(reply),
        }
    }

    fn send(&self, id: u64, request: &Value) -> Result<oneshot::Receiver<Value>, String> {
        let mut running = self.running.lock().unwrap();
        if let Some(searching) = running.as_mut() {
            if !matches!(searching.child.try_wait(), Ok(None)) {
                *running = None;
            }
        }
        if running.is_none() {
            let mut started = self.start()?;
            if let Some(requests) = &self.on_start {
                for mut request in requests() {
                    request["id"] = json!(self.next_id.fetch_add(1, Ordering::Relaxed));
                    let _ = writeln!(started.stdin, "{request}").and_then(|_| started.stdin.flush());
                }
            }
            *running = Some(started);
        }
        let searching = running.as_mut().unwrap();
        let (sender, receiver) = oneshot::channel();
        searching.pending.lock().unwrap().insert(id, sender);
        if let Err(error) = writeln!(searching.stdin, "{request}").and_then(|_| searching.stdin.flush()) {
            searching.pending.lock().unwrap().remove(&id);
            *running = None;
            return Err(format!("the search helper isn't answering: {error}"));
        }
        Ok(receiver)
    }

    fn start(&self) -> Result<Searching, String> {
        let (child, stdin, stdout) = self.launch.spawn()?;
        let number = STARTED.fetch_add(1, Ordering::Relaxed);
        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> = Arc::default();
        let (replies, on_event, slot) = (pending.clone(), self.on_event.clone(), self.running.clone());
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                match message.get("id").and_then(Value::as_u64) {
                    Some(id) => {
                        let waiting = replies.lock().unwrap().remove(&id);
                        if let Some(sender) = waiting {
                            let _ = sender.send(message);
                        }
                    }
                    None => on_event(message),
                }
            }
            // Gone: its waiting requests fail (their senders drop here), and the next request starts another.
            replies.lock().unwrap().clear();
            let mut slot = slot.lock().unwrap();
            if slot.as_ref().is_some_and(|searching| searching.number == number) {
                if let Some(mut searching) = slot.take() {
                    reap(&mut searching.child);
                }
            }
            drop(slot);
            on_event(json!({"event": "exit"}));
        });
        Ok(Searching { child, stdin, number, pending })
    }

    pub fn stop(&self) {
        // Taken out first: stopping waits up to two seconds, and the lock isn't held for that.
        let running = self.running.lock().unwrap().take();
        if let Some(searching) = running {
            stop(searching.child, searching.stdin, &json!({"op": "quit"}).to_string());
        }
    }
}

/// `digup index-service`: syncs the index with the folders, indexes what's new, and exits once it's done (after a
/// minute with nothing to do). `run` starts it, asks the running one to sync again, or, when the folders changed (another
/// launch), starts it over with them. When it ends by itself, `on_event` gets {"event": "ended", "status": its exit
/// code, "owed": whether a sync asked of it never started}; one stopped here doesn't report.
pub struct IndexService {
    running: Arc<Mutex<Option<Indexing>>>,
    /// Held by `run` from the look at `running` to the new helper being in it (so the stop of an old one is not under
    /// `running`).
    starting: Mutex<()>,
    /// `stop` was called since the start in progress began: what that start installs is stopped too (the stop would
    /// otherwise find the old helper gone and the new one not there yet).
    stopping: AtomicBool,
    on_event: EventSink,
}

struct Indexing {
    child: Child,
    stdin: ChildStdin,
    args: Vec<String>,
    stamp: String,
    number: u64,
    /// Asked to sync, and it hasn't started that sync yet: owed if it exits first (it was leaving as it was asked).
    owed: bool,
}

impl IndexService {
    pub fn new(on_event: impl Fn(Value) + Send + Sync + 'static) -> IndexService {
        IndexService { running: Arc::default(), starting: Mutex::new(()), stopping: AtomicBool::new(false), on_event: Arc::new(on_event) }
    }

    pub fn run(&self, launch: &Launch) -> Result<(), String> {
        // Starts and restarts take turns here, so that `running` needn't be held while an old helper is stopped (up to two
        // seconds): whoever asks about the helper, and its reader threads, aren't kept waiting for that.
        let _starting = self.starting.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.stopping.store(false, Ordering::SeqCst);
        let old = {
            let mut running = self.running.lock().unwrap();
            if let Some(indexing) = running.as_mut() {
                if matches!(indexing.child.try_wait(), Ok(None)) && indexing.args == launch.args && indexing.stamp == launch.stamp {
                    indexing.owed = true;
                    return writeln!(indexing.stdin, "sync").and_then(|_| indexing.stdin.flush()).map_err(|e| e.to_string());
                }
            }
            // Gone, or other folders: (stop it and) start anew.
            running.take()
        };
        if let Some(Indexing { child, stdin, .. }) = old {
            stop(child, stdin, "stop");
        }
        let (child, stdin, stdout) = launch.spawn()?;
        let number = STARTED.fetch_add(1, Ordering::Relaxed);
        let (on_event, slot) = (self.on_event.clone(), self.running.clone());
        // Taken before the reader starts, so that it finds its own entry when it looks for it.
        *self.running.lock().unwrap() = Some(Indexing { child, stdin, args: launch.args.clone(), stamp: launch.stamp.clone(), number, owed: false });
        // A `stop` that came while the old one was being stopped found nothing to stop: it is done now.
        if self.stopping.load(Ordering::SeqCst) {
            let installed = self.running.lock().unwrap().take();
            if let Some(Indexing { child, stdin, .. }) = installed {
                stop(child, stdin, "stop");
            }
        }
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(event) = serde_json::from_str::<Value>(&line) else { continue };
                if event["event"] == "sync" {
                    let mut slot = slot.lock().unwrap();
                    if let Some(indexing) = slot.as_mut().filter(|indexing| indexing.number == number) {
                        indexing.owed = false;
                    }
                }
                on_event(event);
            }
            let mut slot = slot.lock().unwrap();
            if slot.as_ref().is_some_and(|indexing| indexing.number == number) {
                if let Some(mut indexing) = slot.take() {
                    drop(slot);
                    let status = reap(&mut indexing.child);
                    on_event(json!({"event": "ended", "status": status, "owed": indexing.owed}));
                }
            }
        });
        Ok(())
    }

    /// Whether a helper is running with exactly this launch: only then can it be told something (a `changed` list).
    pub fn is_running_as(&self, launch: &Launch) -> bool {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        running.as_mut().is_some_and(|indexing| {
            matches!(indexing.child.try_wait(), Ok(None)) && indexing.args == launch.args && indexing.stamp == launch.stamp
        })
    }

    /// One command line to the running helper (`changed ["/a"]`, `sync`). It counts as asked to sync, so one that is
    /// leaving as it is told is started again (`owed`).
    pub fn tell(&self, line: &str) -> Result<(), String> {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(indexing) = running.as_mut() else { return Err("no helper is running".to_string()) };
        if !matches!(indexing.child.try_wait(), Ok(None)) {
            return Err("no helper is running".to_string());
        }
        indexing.owed = true;
        writeln!(indexing.stdin, "{line}").and_then(|_| indexing.stdin.flush()).map_err(|error| error.to_string())
    }

    /// One command line to the running helper that is not a request to sync (`backfill off`).
    pub fn command(&self, line: &str) -> Result<(), String> {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(indexing) = running.as_mut() else { return Err("no helper is running".to_string()) };
        writeln!(indexing.stdin, "{line}").and_then(|_| indexing.stdin.flush()).map_err(|error| error.to_string())
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let running = self.running.lock().unwrap().take();
        if let Some(indexing) = running {
            stop(indexing.child, indexing.stdin, "stop");
        }
    }
}

/// `digup download-model`: the model files, from the Hugging Face cache or downloaded with resume, each checked. One at
/// a time; `run` again while it runs does nothing. Its events ("progress", "done", "error"…) go to `on_event`.
pub struct ModelDownload {
    running: Arc<Mutex<Option<(Child, u64)>>>,
    on_event: EventSink,
}

impl ModelDownload {
    pub fn new(on_event: impl Fn(Value) + Send + Sync + 'static) -> ModelDownload {
        ModelDownload { running: Arc::default(), on_event: Arc::new(on_event) }
    }

    pub fn run(&self, launch: &Launch) -> Result<(), String> {
        let mut running = self.running.lock().unwrap();
        if let Some((child, _)) = running.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                return Ok(());
            }
        }
        let (child, stdin, stdout) = launch.spawn()?;
        drop(stdin);
        let number = STARTED.fetch_add(1, Ordering::Relaxed);
        let (on_event, slot) = (self.on_event.clone(), self.running.clone());
        std::thread::spawn(move || {
            let mut ended = false;
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(event) = serde_json::from_str::<Value>(&line) {
                    ended |= event["event"] == "done" || event["event"] == "error";
                    on_event(event);
                }
            }
            let mut slot = slot.lock().unwrap();
            if slot.as_ref().is_some_and(|(_, started)| *started == number) {
                if let Some((mut child, _)) = slot.take() {
                    reap(&mut child);
                }
            }
            drop(slot);
            if !ended {
                // No final word: the helper died (after a finished file, on some Linux systems). What to make of it is
                // the app's call: the files may all be there.
                on_event(json!({"event": "stopped"}));
            }
        });
        *running = Some((child, number));
        Ok(())
    }

    pub fn stop(&self) {
        let running = self.running.lock().unwrap().take();
        if let Some((mut child, _)) = running {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// On Windows the helpers go into a job that closes with this process, so they end even if the shell crashes (on Linux
/// and macOS the helpers watch their parent themselves: `ParentWatch` in Sources/digup). Their own children follow
/// them into it.
#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        QueryInformationJobObject, SetInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    struct Job(HANDLE);
    // SAFETY: a job's handle may be used from any thread; it's never closed (the system closes it with this process).
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    fn job() -> Option<&'static Job> {
        static JOB: OnceLock<Option<Job>> = OnceLock::new();
        JOB.get_or_init(|| unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return None;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(handle, JobObjectExtendedLimitInformation,
                                              &limits as *const _ as *const _, std::mem::size_of_val(&limits) as u32);
            (set != 0).then_some(Job(handle))
        })
        .as_ref()
    }

    pub fn add(child: &std::process::Child) {
        if let Some(job) = job() {
            // SAFETY: both handles are valid: the job's for this process's life, the child's while `child` lives.
            unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as HANDLE) };
        }
    }

    pub fn end_all() {
        let Some(job) = job() else { return };
        // SAFETY: the job's handle is valid for this process's life; `info` is the size the query is told.
        unsafe {
            TerminateJobObject(job.0, 1);
            for _ in 0..100 {
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
                let asked = QueryInformationJobObject(job.0, JobObjectBasicAccountingInformation,
                                                      &mut info as *mut _ as *mut _, std::mem::size_of_val(&info) as u32,
                                                      std::ptr::null_mut());
                if asked == 0 || info.ActiveProcesses == 0 {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(processor_only: bool) -> Helper {
        Helper {
            program: "/opt/digup".into(),
            index: "/data/index".into(),
            models: "/data/Models".into(),
            processor_only,
            pdfium: None,
        }
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn every_command_the_helper_is_given_carries_index_after_its_name() {
        for name in ["search-service", "index-service", "download-model", "estimate", "speed"] {
            let launch = helper(false).launch(strings(&[name, "--x", "folder"]), "log".into(), true);
            assert_eq!(launch.args, strings(&[name, "--index", "/data/index", "--x", "folder"]), "{name}");
            let command = helper(false).command(strings(&[name, "--x"]));
            let args: Vec<String> = command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
            assert_eq!(args, strings(&[name, "--index", "/data/index", "--x"]), "{name}");
        }
    }

    #[test]
    fn every_helper_is_told_where_the_models_are() {
        let launch = helper(false).launch(strings(&["index-service"]), "log".into(), true);
        assert_eq!(launch.env, vec![("DIGUP_MODELS".to_string(), "/data/Models".to_string())]);
        let command = helper(false).command(strings(&["speed"]));
        let models = command.get_envs().find(|(key, _)| *key == "DIGUP_MODELS").and_then(|(_, value)| value);
        assert_eq!(models.map(|value| value.to_string_lossy().into_owned()), Some("/data/Models".to_string()));
    }

    #[test]
    fn the_processor_choice_reaches_every_helper() {
        let launch = helper(true).launch(strings(&["search-service"]), "log".into(), false);
        assert!(launch.env.contains(&("DIGUP_DEVICE".to_string(), "cpu".to_string())));
    }

    #[test]
    fn the_rust_engine_has_its_own_program_and_an_index_folder_below_the_apps() {
        let options = Options::parse(["--index", "/data/index", "--models", "/m", "--helper", "/h/digup", "--engine", "/h/engine"]
            .map(String::from), crate::places::Os::Mac, &crate::places::Env::default()).unwrap();
        let rust = Helper::for_engine(&options, Engine::Rust, false);
        let launch = rust.launch(strings(&["index-service", "--supervise"]), "log".into(), false);
        assert_eq!(launch.program, PathBuf::from("/h/engine"));
        // The engine is also told where PDFium is (the default is beside the program, in the app's Frameworks).
        assert_eq!(launch.args[..3], strings(&["index-service", "--index", "/data/index/text"])[..]);
        assert_eq!(launch.args[3], "--pdfium");
        assert_eq!(launch.args[5..], strings(&["--supervise"])[..]);
        let named = Options::parse(["--index", "/i", "--models", "/m", "--pdfium", "/p"].map(String::from), crate::places::Os::Mac, &crate::places::Env::default()).unwrap();
        let told = Helper::for_engine(&named, Engine::Rust, false).launch(strings(&["search-service"]), "log".into(), false);
        assert_eq!(told.args, strings(&["search-service", "--index", "/i/text", "--pdfium", "/p"]));
        let swift = Helper::for_engine(&options, Engine::Swift, false).launch(strings(&["index-service"]), "log".into(), false);
        assert_eq!(swift.program, PathBuf::from("/h/digup"));
        assert_eq!(swift.args, strings(&["index-service", "--index", "/data/index"]));
    }

    #[test]
    fn under_utility_on_a_mac_the_launch_is_taskpolicy_and_still_carries_the_index() {
        let launch = helper(false).launch(strings(&["index-service", "--x"]), "log".into(), true).at_utility();
        if cfg!(target_os = "macos") {
            assert_eq!(launch.program, PathBuf::from("/usr/sbin/taskpolicy"));
            assert_eq!(launch.args[..4], strings(&["-c", "utility", "/opt/digup", "index-service"])[..]);
            assert!(launch.args.windows(2).any(|pair| pair == ["--index", "/data/index"]));
            assert!(!launch.background, "the nice would only add to the utility cap");
        } else {
            assert_eq!(launch.program, PathBuf::from("/opt/digup"));
        }
    }

    fn stand_in_indexer(stamp: &str) -> Launch {
        Launch { program: "/bin/sh".into(), args: vec!["-c".into(), r#"echo '{"event":"started","pid":'$$'}'; while read l; do :; done"#.into(), "x".into(), "--index".into()],
                 env: Vec::new(), log: None, background: false, stamp: stamp.into() }
    }

    #[test]
    fn a_running_indexer_is_restarted_only_when_what_it_reads_changed() {
        let pids = Arc::new(Mutex::new(Vec::<u64>::new()));
        let seen = pids.clone();
        let service = IndexService::new(move |event| {
            if let Some(pid) = event["pid"].as_u64() {
                seen.lock().unwrap().push(pid);
            }
        });
        let wait = |count: usize| {
            for _ in 0..100 {
                if pids.lock().unwrap().len() >= count {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        service.run(&stand_in_indexer("filters one")).unwrap();
        wait(1);
        service.run(&stand_in_indexer("filters one")).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(pids.lock().unwrap().len(), 1, "the same filters: told to sync, not started again");
        service.run(&stand_in_indexer("filters two")).unwrap();
        wait(2);
        assert_eq!(pids.lock().unwrap().len(), 2, "other filters: a new process");
        service.stop();
    }

    /// A helper that doesn't leave when told to: stopping it takes the full two seconds, then it is killed.
    fn stubborn_indexer(stamp: &str) -> Launch {
        Launch { program: "/bin/sh".into(), args: vec!["-c".into(), "trap '' TERM; sleep 30".into(), "x".into(), "--index".into()],
                 env: Vec::new(), log: None, background: false, stamp: stamp.into() }
    }

    #[test]
    fn asking_about_the_helper_does_not_wait_while_another_launch_stops_the_old_one() {
        let service = Arc::new(IndexService::new(|_| {}));
        service.run(&stubborn_indexer("one")).unwrap();
        let starting = {
            let service = service.clone();
            std::thread::spawn(move || service.run(&stand_in_indexer("two")).unwrap())
        };
        std::thread::sleep(Duration::from_millis(300));
        let asked = std::time::Instant::now();
        let _ = service.is_running_as(&stand_in_indexer("two"));
        let waited = asked.elapsed();
        starting.join().unwrap();
        service.stop();
        assert!(waited < Duration::from_millis(500), "waited {waited:?} for the old helper's stop");
    }

    #[test]
    fn a_stop_while_a_new_helper_is_replacing_an_old_one_stops_the_new_one_too() {
        let service = Arc::new(IndexService::new(|_| {}));
        service.run(&stubborn_indexer("one")).unwrap();
        let starting = {
            let service = service.clone();
            std::thread::spawn(move || service.run(&stand_in_indexer("two")).unwrap())
        };
        std::thread::sleep(Duration::from_millis(300));
        service.stop();
        starting.join().unwrap();
        let left_running = service.is_running_as(&stand_in_indexer("two"));
        service.stop();
        assert!(!left_running, "a helper was started after the stop");
    }

    #[test]
    fn a_log_that_reached_its_limit_is_moved_aside_and_a_new_one_started() {
        let folder = std::env::temp_dir().join(format!("sa-log-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("x.log");
        std::fs::write(&log, vec![b'a'; LOG_LIMIT as usize]).unwrap();
        std::fs::write(folder.join("x.log.old"), b"older").unwrap();
        let mut file = open_log(&log).unwrap();
        std::io::Write::write_all(&mut file, b"new").unwrap();
        assert!(std::fs::read(&log).unwrap() == b"new");
        assert_eq!(std::fs::metadata(folder.join("x.log.old")).unwrap().len(), LOG_LIMIT);
        // Under the limit a log is only added to.
        drop(file);
        let again = open_log(&log).unwrap();
        drop(again);
        assert!(std::fs::read(&log).unwrap() == b"new");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn two_threads_opening_a_log_at_its_limit_leave_the_big_one_as_the_old_one() {
        for round in 0..30 {
            let folder = std::env::temp_dir().join(format!("sa-log-race-{}-{round}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            let log = folder.join("x.log");
            std::fs::write(&log, vec![b'a'; LOG_LIMIT as usize]).unwrap();
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    let log = log.clone();
                    std::thread::spawn(move || drop(open_log(&log)))
                })
                .collect();
            for thread in threads {
                thread.join().unwrap();
            }
            let old = std::fs::metadata(folder.join("x.log.old")).map(|meta| meta.len());
            let _ = std::fs::remove_dir_all(&folder);
            assert_eq!(old.ok(), Some(LOG_LIMIT), "round {round}: the big log was lost");
        }
    }

    #[test]
    fn a_launch_without_index_does_not_start() {
        let launch = Launch { program: "/bin/echo".into(), args: strings(&["search-service"]), env: Vec::new(), log: None,
                              background: false, stamp: String::new() };
        assert_eq!(launch.spawn().err(), Some("the helper was not told which index to use".to_string()));
    }
}
