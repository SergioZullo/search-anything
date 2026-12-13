//! The two searchers behind one `ask`. The Rust engine's answers code and plain text; the Swift engine's, every other
//! document and media type. A code question goes to the Rust one alone; a document question goes to both and is merged
//! (merge.rs); the rest go to the owner of the file, or to both and are merged field by field.
//!
//! Neither is started for nothing: the Swift searcher is 800 MB, so it isn't started while its index holds no files, and
//! `reload` and `folders` are told only to a searcher that is running (a new one starts with the folders). The Rust
//! searcher ends by itself when idle; the next question starts it again.

use crate::engines::{self, Engine};
use crate::helper::SearchService;
use crate::merge::{self, Outcome};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the slower engine may take after the quicker one has answered.
pub const GRACE: Duration = Duration::from_secs(2);
/// The least size of the Swift engine's index file with files in it. A new, empty one is 57 KB (`digup status` on a new
/// folder, 2026-12-11); any with files is past this.
const SWIFT_INDEX_EMPTY_BYTES: u64 = 100_000;

/// What the searchers search, as Settings has it.
#[derive(Clone, Debug, Default)]
pub struct Folders {
    pub roots: Vec<String>,
    pub skipped: Vec<String>,
    pub types: Vec<String>,
    pub code_roots: Vec<String>,
    pub code_skipped: Vec<String>,
    /// The ignore list: a hit of the Swift engine in what it leaves out isn't shown.
    pub ignore: Vec<String>,
    /// Who reads the document types the Rust engine has readers for.
    pub documents: crate::settings::DocumentsEngine,
    /// Who reads PDFs.
    pub pdf: crate::settings::PdfEngine,
    /// Some code folder has descriptions on: code searches ask for the re-rank they allow.
    pub purpose: bool,
}

impl Folders {
    /// Who reads what, as the person chose.
    pub fn owners(&self) -> engines::Owners {
        engines::Owners { documents: self.documents, pdf: self.pdf }
    }

    /// The `folders` request each searcher understands (the Swift one wants no code folders).
    pub fn request(&self, engine: Engine) -> Value {
        let mut types = self.types.clone();
        if engine == Engine::Swift {
            types.extend(engines::left_to_rust(self.owners()));
        } else {
            types.extend(engines::left_to_swift(self.owners()));
        }
        let code = engine == Engine::Rust;
        json!({"op": "folders", "roots": self.roots, "skipped": self.skipped, "types": types,
               "code_roots": if code { self.code_roots.clone() } else { Vec::new() },
               "code_skipped": if code { self.code_skipped.clone() } else { Vec::new() }})
    }
}

pub struct Searchers {
    pub rust: Arc<SearchService>,
    pub swift: Arc<SearchService>,
    pub folders: Arc<Mutex<Folders>>,
    /// The Swift engine's index folder, and the files it is known to hold (from its events).
    swift_index: PathBuf,
    swift_files: Arc<AtomicU64>,
    grace: Duration,
}

impl Searchers {
    pub fn new(rust: SearchService, swift: SearchService, folders: Arc<Mutex<Folders>>, swift_index: PathBuf,
               swift_files: Arc<AtomicU64>) -> Searchers {
        Searchers { rust: Arc::new(rust), swift: Arc::new(swift), folders, swift_index, swift_files, grace: GRACE }
    }

    #[cfg(test)]
    pub fn with_grace(mut self, grace: Duration) -> Searchers {
        self.grace = grace;
        self
    }

    /// Whether the Swift engine's index may hold files: it has said so, or its index file is past an empty one's size.
    pub fn swift_may_have_files(&self) -> bool {
        self.swift_files.load(Ordering::Relaxed) > 0
            || std::fs::metadata(self.swift_index.join("index.sqlite")).is_ok_and(|file| file.len() > SWIFT_INDEX_EMPTY_BYTES)
    }

    pub fn stop(&self) {
        self.rust.stop();
        self.swift.stop();
    }

    /// Settings changed what is searched: a running searcher is told; one that starts later is told as it starts.
    pub async fn set_folders(&self, folders: Folders) {
        *self.folders.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = folders.clone();
        for (engine, service) in [(Engine::Rust, &*self.rust), (Engine::Swift, &*self.swift)] {
            if service.is_running() {
                let _ = service.ask(folders.request(engine)).await;
            }
        }
    }

    /// The panel opened: the Rust searcher starts and loads its model while the person types.
    pub async fn warm(&self) {
        let _ = self.rust.ask(json!({"op": "prewarm"})).await;
    }

    /// Both engines' counts (a missing or failing one counts as none), for the status line before indexing speaks.
    pub async fn status_parts(&self) -> (Option<Value>, Option<Value>) {
        let rust = self.rust.ask(json!({"op": "status"})).await.ok();
        let swift = if self.swift_may_have_files() { self.swift.ask(json!({"op": "status"})).await.ok() } else { None };
        (rust, swift)
    }

    /// Searchers that are running read their index again (indexing added to it).
    pub async fn reload(&self) {
        for service in [&*self.rust, &*self.swift] {
            if service.is_running() {
                let _ = service.ask(json!({"op": "reload"})).await;
            }
        }
    }

    /// The panel's and the window's questions.
    pub async fn ask(&self, request: Value) -> Result<Value, String> {
        let op = request["op"].as_str().unwrap_or_default().to_string();
        let code = request["code"].as_bool().unwrap_or(false);
        match op.as_str() {
            "search" if code => {
                let mut request = request;
                if self.folders.lock().unwrap_or_else(std::sync::PoisonError::into_inner).purpose {
                    request["purpose"] = json!(true);
                }
                self.rust.ask(request).await.map(|reply| merge::tagged(Engine::Rust, reply))
            }
            "purpose_count" => self.rust.ask(request).await,
            "search" => self.search(request).await,
            "text" => {
                let tagged = request["segment"].as_i64().ok_or("which segment?")?;
                let (engine, id) = merge::untag_segment(tagged);
                let mut request = request;
                request["segment"] = json!(id);
                match engine {
                    Engine::Rust => self.rust.ask(request).await,
                    Engine::Swift => self.swift.ask(request).await,
                }
            }
            // A page of a PDF the Rust engine reads is drawn by the Rust engine (the PDF reader program, one at a time, within
            // its limits), so the Swift searcher, 800 MB, is not started for a preview. A page that cannot be drawn is an error
            // here, and the panel and the window show the page's words (the passage) as they do for any hit without a picture.
            "render" if request["kind"] == "pdf" && self.folders.lock().unwrap_or_else(std::sync::PoisonError::into_inner).pdf == crate::settings::PdfEngine::Rust => {
                self.rust.ask(request).await
            }
            // Pictures and video, and the pages of PDFs the Swift engine reads, are the Swift engine's.
            "render" => self.swift.ask(request).await,
            "embed_ahead" | "prewarm" if code => self.rust.ask(request).await,
            "embed_ahead" | "prewarm" => {
                let (rust_service, swift_service) = (self.rust.clone(), self.swift.clone());
                let (first, second) = (request.clone(), request);
                let swift = if self.swift_may_have_files() { Some(async move { swift_service.ask(second).await }) } else { None };
                let rust = async move { rust_service.ask(first).await };
                let (rust, swift) = match swift {
                    Some(swift) => {
                        let (rust, swift) = tokio_join(rust, swift).await;
                        (rust, Some(swift))
                    }
                    None => (rust.await, None),
                };
                match (rust, swift) {
                    (Err(error), None) | (Err(error), Some(Err(_))) => Err(error),
                    (rust, swift) => {
                        let mut reply = rust.or_else(|_| swift.unwrap_or_else(|| Ok(json!({"ok": true}))))?;
                        reply["ok"] = json!(true);
                        Ok(reply)
                    }
                }
            }
            "summaries" if code => self.rust.ask(request).await,
            "summaries" => {
                let swift = self.swift_may_have_files().then(|| self.swift.ask(request.clone()));
                let rust = self.rust.ask(request).await.ok();
                let swift = match swift {
                    Some(swift) => swift.await.ok(),
                    None => None,
                };
                Ok(merge::merge_summaries(rust, swift))
            }
            "status" => {
                let (rust, swift) = self.status_parts().await;
                Ok(merge::merge_status(rust, swift))
            }
            "reload" => {
                self.reload().await;
                Ok(json!({"ok": true}))
            }
            other => Err(format!("not a question the panel asks: {other}")),
        }
    }

    /// A document question: both engines, one list. Hits of the Swift engine that the ignore list leaves out are dropped
    /// (it doesn't know the list).
    async fn search(&self, request: Value) -> Result<Value, String> {
        let limit = request["limit"].as_u64().map_or(40, |limit| usize::try_from(limit).unwrap_or(500)).clamp(1, 500);
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(Engine, Outcome)>();
        let mut asked = Vec::new();
        let mut ask = |engine: Engine, service: &Arc<SearchService>| {
            asked.push(engine);
            let (sender, service, request) = (sender.clone(), service.clone(), request.clone());
            tauri::async_runtime::spawn(async move {
                let outcome = match service.ask(request).await {
                    Ok(reply) => Outcome::Answered(reply),
                    Err(error) => Outcome::Failed(error),
                };
                let _ = sender.send((engine, outcome));
            });
        };
        ask(Engine::Rust, &self.rust);
        if self.swift_may_have_files() {
            ask(Engine::Swift, &self.swift);
        }
        drop(sender);
        let (mut rust, mut swift) = (Outcome::NotAsked, Outcome::NotAsked);
        let mut waiting = asked.len();
        let mut first_answered = false;
        while waiting > 0 {
            // After one has answered the other has the grace time; before that, as long as it takes (a failing one
            // ends the wait itself).
            let next = if first_answered {
                match tokio::time::timeout(self.grace, receiver.recv()).await {
                    Ok(next) => next,
                    Err(_) => {
                        for engine in &asked {
                            let slot = if *engine == Engine::Rust { &mut rust } else { &mut swift };
                            if *slot == Outcome::NotAsked {
                                *slot = Outcome::TooSlow;
                            }
                        }
                        break;
                    }
                }
            } else {
                receiver.recv().await
            };
            let Some((engine, outcome)) = next else { break };
            first_answered |= matches!(outcome, Outcome::Answered(_));
            if engine == Engine::Rust { rust = outcome } else { swift = outcome }
            waiting -= 1;
        }
        if let Outcome::Answered(reply) = &mut swift {
            self.drop_hidden(reply);
        }
        // Plain text is "not indexed yet" only while there are main folders that could hold it.
        if let Outcome::Answered(reply) = &mut rust {
            let none = reply["index_state"] == "none";
            if none && self.folders.lock().unwrap_or_else(std::sync::PoisonError::into_inner).roots.is_empty() {
                reply["index_state"] = json!("ready");
            }
        }
        let reply = merge::merge(rust, swift, limit);
        if reply["ok"] == false {
            return Err(reply["error"].as_str().unwrap_or("search failed").to_string());
        }
        Ok(reply)
    }

    fn drop_hidden(&self, reply: &mut Value) {
        let folders = self.folders.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Some(hits) = reply["hits"].as_array_mut() else { return };
        let paths: Vec<String> = hits.iter().map(|hit| hit["path"].as_str().unwrap_or_default().to_string()).collect();
        let roots: Vec<PathBuf> = folders.roots.iter().map(PathBuf::from).collect();
        let hidden = engines::hidden_by_list(&folders.ignore, &roots, &paths);
        let mut hidden = hidden.into_iter();
        hits.retain(|_| !hidden.next().unwrap_or(false));
    }
}

/// Two requests to completion together, without a macro from tokio.
async fn tokio_join<T: Send + 'static>(
    a: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
    b: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
) -> (Result<T, String>, Result<T, String>) {
    let first = tauri::async_runtime::spawn(a);
    let second = tauri::async_runtime::spawn(b);
    let said = |done: Result<Result<T, String>, tauri::Error>| done.unwrap_or_else(|error| Err(error.to_string()));
    (said(first.await), said(second.await))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::helper::Launch;

    /// A stand-in searcher: answers each request line with the hits it is given, after `delay` seconds; `bad` ends it at
    /// the first line instead.
    fn stand_in(name: &str, hits: &str, delay: &str, bad: bool) -> Launch {
        let script = if bad {
            "read line; exit 3".to_string()
        } else {
            format!(r#"while read line; do id=$(echo "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); op=$(echo "$line" | sed -n 's/.*"op":"\([a-z_]*\)".*/\1/p');
                sleep {delay}; echo '{{"id":'$id',"op":"'$op'","hits":[{hits}],"strong":1,"meaning":false,"files":3}}'; done"#)
        };
        Launch { program: "/bin/sh".into(), args: vec!["-c".into(), script, name.into(), "--index".into()], env: Vec::new(), log: None,
                 background: false, stamp: String::new() }
    }

    fn searchers(rust: Launch, swift: Launch, swift_files: u64) -> Searchers {
        let files = Arc::new(AtomicU64::new(swift_files));
        Searchers::new(SearchService::new(rust, |_| {}), SearchService::new(swift, |_| {}), Arc::default(), "/nonexistent".into(), files)
            .with_grace(Duration::from_millis(600))
    }

    const MD: &str = r#"{"path":"/a/x.md","score":0.9,"segment_id":1,"kind":"doc"}"#;
    const PDF: &str = r#"{"path":"/a/y.pdf","score":0.7,"segment_id":1,"kind":"pdf"}"#;
    fn question(code: bool) -> Value {
        json!({"op": "search", "q": "x", "limit": 10, "code": code})
    }
    fn run<T>(future: impl std::future::Future<Output = T>) -> T {
        tauri::async_runtime::block_on(future)
    }

    #[test]
    fn a_document_question_is_answered_by_both_and_merged() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        let reply = run(both.ask(question(false))).unwrap();
        let paths: Vec<&str> = reply["hits"].as_array().unwrap().iter().filter_map(|hit| hit["path"].as_str()).collect();
        assert_eq!(paths, ["/a/x.md", "/a/y.pdf"]);
        assert!(reply.get("partial").is_none());
        both.stop();
    }

    #[test]
    fn a_code_question_goes_to_the_rust_engine_alone() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        let reply = run(both.ask(question(true))).unwrap();
        assert_eq!(reply["hits"].as_array().map(Vec::len), Some(1));
        assert!(!both.swift.is_running());
        both.stop();
    }

    #[test]
    fn the_picture_of_a_page_of_a_pdf_the_rust_engine_reads_is_asked_of_the_rust_engine_alone() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        both.folders.lock().unwrap().pdf = crate::settings::PdfEngine::Rust;
        let reply = run(both.ask(json!({"op": "render", "path": "/a/y.pdf", "kind": "pdf", "loc": 3, "pixels": 1024}))).unwrap();
        assert_eq!(reply["op"], "render");
        assert!(both.rust.is_running() && !both.swift.is_running(), "a Rust PDF's preview must not start the Swift engine");
        both.stop();
    }

    #[test]
    fn the_picture_of_a_page_of_a_pdf_the_swift_engine_reads_is_asked_of_the_swift_engine() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        both.folders.lock().unwrap().pdf = crate::settings::PdfEngine::Swift;
        let reply = run(both.ask(json!({"op": "render", "path": "/a/y.pdf", "kind": "pdf", "loc": 3, "pixels": 1024}))).unwrap();
        assert_eq!(reply["op"], "render");
        assert!(both.swift.is_running() && !both.rust.is_running());
        both.stop();
    }

    #[test]
    fn a_picture_the_rust_engine_cannot_make_is_an_error_and_not_an_empty_answer() {
        let both = searchers(stand_in("r", MD, "0", true), stand_in("s", PDF, "0", false), 5);
        both.folders.lock().unwrap().pdf = crate::settings::PdfEngine::Rust;
        assert!(run(both.ask(json!({"op": "render", "path": "/a/y.pdf", "kind": "pdf", "loc": 3}))).is_err());
        both.stop();
    }

    #[test]
    fn a_picture_of_a_video_is_asked_of_the_swift_engine_whoever_reads_pdfs() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        both.folders.lock().unwrap().pdf = crate::settings::PdfEngine::Rust;
        run(both.ask(json!({"op": "render", "path": "/a/v.mp4", "kind": "video", "loc": 3}))).unwrap();
        assert!(both.swift.is_running() && !both.rust.is_running());
        both.stop();
    }

    #[test]
    fn the_swift_searcher_is_not_started_while_its_index_holds_no_files() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 0);
        let reply = run(both.ask(question(false))).unwrap();
        assert_eq!(reply["hits"].as_array().map(Vec::len), Some(1));
        assert!(reply.get("partial").is_none(), "an engine not asked isn't missing");
        assert!(!both.swift.is_running());
        both.stop();
    }

    #[test]
    fn an_engine_that_fails_leaves_the_others_answer_and_a_note() {
        let both = searchers(stand_in("r", MD, "0", true), stand_in("s", PDF, "0", false), 5);
        let reply = run(both.ask(question(false))).unwrap();
        assert_eq!(reply["hits"].as_array().map(Vec::len), Some(1));
        assert_eq!(reply["partial"]["engines"], json!(["rust"]));
        both.stop();
    }

    #[test]
    fn an_engine_slower_than_the_grace_time_is_left_behind_with_a_note() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "3", false), 5);
        let started = std::time::Instant::now();
        let reply = run(both.ask(question(false))).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(reply["hits"].as_array().map(Vec::len), Some(1));
        assert_eq!(reply["partial"]["engines"], json!(["swift"]));
        both.stop();
    }

    #[test]
    fn both_failing_is_an_error_and_never_an_empty_list() {
        let both = searchers(stand_in("r", MD, "0", true), stand_in("s", PDF, "0", true), 5);
        assert!(run(both.ask(question(false))).is_err());
        both.stop();
    }

    #[test]
    fn text_goes_to_the_engine_the_segment_came_from_without_its_tag() {
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", PDF, "0", false), 5);
        let reply = run(both.ask(json!({"op": "text", "segment": merge::tag_segment(Engine::Swift, 41), "code": false}))).unwrap();
        assert_eq!(reply["op"], "text");
        assert!(both.swift.is_running() && !both.rust.is_running());
        both.stop();
    }

    /// A document of a type the Rust engine reads (a docx): its hit comes from the Rust engine as `doc`, a chunk, and the
    /// old preview's `text` goes to that engine, with its own segment number, and not to the Swift one.
    #[test]
    fn a_docx_hit_of_the_rust_engine_is_asked_for_its_text_from_the_rust_engine() {
        let docx = r#"{"path":"/a/minutes.docx","score":0.95,"segment_id":7,"kind":"doc","segment":"chunk","loc":2}"#;
        let both = searchers(stand_in("r", docx, "0", false), stand_in("s", PDF, "0", false), 5);
        let reply = run(both.ask(question(false))).unwrap();
        let hits = reply["hits"].as_array().unwrap();
        let hit = hits.iter().find(|hit| hit["path"] == "/a/minutes.docx").unwrap();
        assert_eq!((hit["engine"].as_str(), hit["kind"].as_str(), hit["segment"].as_str()), (Some("rust"), Some("doc"), Some("chunk")));
        let tagged = hit["segment_id"].as_i64().unwrap();
        assert_eq!(merge::untag_segment(tagged), (Engine::Rust, 7));
        both.swift.stop();
        let text = run(both.ask(json!({"op": "text", "segment": tagged, "code": false}))).unwrap();
        assert_eq!(text["op"], "text");
        assert!(!both.swift.is_running(), "the text of a docx hit must not ask the Swift engine");
        both.stop();
    }

    #[test]
    fn what_the_ignore_list_leaves_out_is_not_shown_from_the_swift_engine() {
        let root = std::env::temp_dir().join(format!("search-anything-hidden-{}", std::process::id()));
        std::fs::create_dir_all(root.join("drafts")).unwrap();
        let hidden = format!(r#"{{"path":"{}","score":0.8,"segment_id":2,"kind":"pdf"}}"#, root.join("drafts/z.pdf").display());
        let both = searchers(stand_in("r", MD, "0", false), stand_in("s", &format!("{PDF},{hidden}"), "0", false), 5);
        *both.folders.lock().unwrap() = Folders { roots: vec![root.display().to_string()], ignore: vec!["drafts/".into()], ..Folders::default() };
        let reply = run(both.ask(question(false))).unwrap();
        let paths: Vec<&str> = reply["hits"].as_array().unwrap().iter().filter_map(|hit| hit["path"].as_str()).collect();
        assert_eq!(paths, ["/a/x.md", "/a/y.pdf"]);
        both.stop();
        let _ = std::fs::remove_dir_all(root);
    }

    /// A stand-in that says in the path of its one hit whether the request it was given carried `"purpose":true`.
    fn echoing_purpose() -> Launch {
        let script = r#"while read line; do id=$(echo "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p'); op=$(echo "$line" | sed -n 's/.*"op":"\([a-z_]*\)".*/\1/p');
            case "$line" in *'"purpose":true'*) p=asked;; *) p=plain;; esac;
            echo '{"id":'$id',"op":"'$op'","hits":[{"path":"/a/'$p'.cs","score":0.9,"segment_id":1,"kind":"code"}],"strong":1,"meaning":false,"files":3}'; done"#;
        Launch { program: "/bin/sh".into(), args: vec!["-c".into(), script.into(), "r".into(), "--index".into()], env: Vec::new(), log: None,
                 background: false, stamp: String::new() }
    }

    #[test]
    fn a_code_search_asks_for_the_re_rank_only_while_a_code_folder_has_descriptions_on() {
        let both = searchers(echoing_purpose(), stand_in("s", PDF, "0", false), 0);
        let path = |reply: Value| reply["hits"][0]["path"].as_str().unwrap_or_default().to_string();
        assert!(path(run(both.ask(question(true))).unwrap()).ends_with("plain.cs"));
        both.folders.lock().unwrap().purpose = true;
        assert!(path(run(both.ask(question(true))).unwrap()).ends_with("asked.cs"));
        both.folders.lock().unwrap().purpose = false;
        assert!(path(run(both.ask(question(true))).unwrap()).ends_with("plain.cs"));
        both.stop();
    }
}
