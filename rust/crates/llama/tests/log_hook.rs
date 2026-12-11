//! The log hook and a model file that is not a model. Needs no model.
use llama::{Error, LogLevel, Options, TextEncoder, set_log_hook};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn garbage_file(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    // The right to write here is cargo's own scratch folder for tests.
    std::fs::write(&path, b"this is not a GGUF file, only text")
        .map(|()| path)
        .unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn the_hook_gets_llama_cpps_errors_and_a_panicking_hook_is_survived() {
    let seen: Arc<Mutex<Vec<(LogLevel, String)>>> = Arc::default();
    let sink = Arc::clone(&seen);
    set_log_hook(move |level, text| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((level, text.to_string()));
    });
    let file = garbage_file("not-a-model.gguf");
    let result = TextEncoder::open(&file, &Options::default());
    assert!(
        matches!(result, Err(Error::ModelUnreadable { .. })),
        "{result:?}"
    );
    {
        let lines = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            lines.iter().any(|(level, _)| *level == LogLevel::Error),
            "no error line in {lines:?}"
        );
        assert!(
            lines
                .iter()
                .all(|(level, _)| matches!(level, LogLevel::Warn | LogLevel::Error))
        );
    }

    // A hook that panics must not take llama.cpp's thread down with it: the next open still reports its error.
    set_log_hook(|_, _| panic!("a hook that panics"));
    let again = TextEncoder::open(&file, &Options::default());
    assert!(
        matches!(again, Err(Error::ModelUnreadable { .. })),
        "{again:?}"
    );
}
