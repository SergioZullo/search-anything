//! `search-anything-engine`: indexing and searching, one program. See `app::service` and `app::search_service` for the
//! protocols and `app::exit` for the exit codes.

use app::args::Args;
use app::emit::{Sink, Stdout, event};
use app::error::{Error, Result};
use app::{exit, oneshot, search_service, service, supervise};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "search-anything-engine <command> --index <folder> [options]

commands:
  index-service   the indexing helper: commands on stdin, JSON events on stdout (--supervise: restarts itself)
  search-service  the searcher: JSON requests on stdin, JSON replies on stdout
  index           one sync and all the indexing it needs
  search          one query: [--json] [-n N] [--kind a,b] words (\"code: ...\" for code)
  count           what a crawl would keep, as JSON
  estimate        files to index and a rough time, as JSON
folders: words after the command are folders; --code-root, --config <json|file>, --limits <json|file>
every command needs --index; the model comes from --models or DIGUP_MODELS; --pdfium <folder> says where PDFium is
(default: Vendor/pdfium/lib above the program)";

fn run() -> Result<i32> {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = raw.first().cloned() else {
        println!("{USAGE}");
        return Ok(2);
    };
    let rest = &raw[1..];
    // The hidden worker that reads one document (`docworker`): no options, no index, nothing from the person's files.
    if command == app::docworker::COMMAND {
        return Ok(app::docworker::serve(rest));
    }
    let args = Args::parse(rest)?;
    // Where PDFium is, for the workers that read PDFs (`docworker`).
    if let Some(dir) = args.value("--pdfium") {
        app::docworker::set_pdfium_dir(dir.into());
    }
    let sink: Arc<dyn Sink> = Arc::new(Stdout::default());
    match command.as_str() {
        "index-service" => {
            args.index()?;
            // Bad options are a usage error here, once, not a child that fails three times.
            app::service::Options::from_args(&args)?;
            if args.flag("--supervise") {
                return supervise::run(rest, sink);
            }
            let code = service::run(&args, sink.clone());
            match code {
                Ok(code) => Ok(code),
                Err(e @ Error::Usage(_)) => Err(e),
                Err(e) => {
                    sink.emit(&event(
                        "error",
                        json!({"message": e.to_string(), "fatal": true}),
                    ));
                    sink.emit(&event(
                        "exit",
                        json!({"reason": "error", "status": exit::FAILED}),
                    ));
                    Ok(exit::FAILED)
                }
            }
        }
        "search-service" => {
            let options = search_service::Options {
                index: args.index()?,
                encoder_idle: args
                    .seconds("--encoder-idle")?
                    .unwrap_or(Duration::from_secs(60)),
                idle: args
                    .seconds("--idle-seconds")?
                    .unwrap_or(Duration::from_secs(120)),
            };
            let device = args.value("--device") == Some("cpu");
            let source = app::encoder::LlamaSource::for_queries(args.models()?, device);
            // Utility, not background: a person waits for the answer (measured 2026-12-11: background made later
            // questions about five times slower, utility as fast as no lowering at all).
            if let Err(e) = governor::lower_priority(governor::Scope::ThreadUtility) {
                eprintln!("couldn't lower this program's priority: {e}");
            }
            let mut service = search_service::SearchService::new(options, source, sink)?;
            let requests = search_service::read_requests();
            Ok(service.serve(&requests))
        }
        "index" => oneshot::index(&args),
        "search" => oneshot::search(&args),
        "count" => oneshot::count(&args),
        "estimate" => oneshot::estimate(&args),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            Ok(0)
        }
        other => Err(Error::Usage(format!("unknown command {other}\n{USAGE}"))),
    }
}

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            if matches!(e, Error::Usage(_)) {
                2
            } else {
                exit::FAILED
            }
        }
    };
    // Not `exit` from the library: the stdin reader thread may be blocked in a read, and nothing is left to flush.
    std::process::exit(code);
}
