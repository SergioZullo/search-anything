//! llama.cpp's log: warnings and errors only, handed to a closure.
use llama_sys as sys;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, RwLock};

/// How bad a line from llama.cpp is. Lower levels (info, debug) are dropped: it logs a lot while loading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// Something is off but work goes on.
    Warn,
    /// Something failed.
    Error,
}

type Hook = dyn Fn(LogLevel, &str) + Send + Sync;

/// `None` means the default: the line goes to stderr.
static HOOK: RwLock<Option<Arc<Hook>>> = RwLock::new(None);

/// Where llama.cpp's warnings and errors go, from now on (until set again). Without a call they go to stderr.
///
/// llama.cpp may write from threads of its own, so the closure must be `Send + Sync`, and it should not block. Text
/// arrives in pieces as llama.cpp writes it: a piece may be part of a line, and a line ends with `\n`. A panic in the
/// closure is caught and reported on stderr; it never reaches llama.cpp.
pub fn set_log_hook(hook: impl Fn(LogLevel, &str) + Send + Sync + 'static) {
    {
        let mut slot = HOOK
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(Arc::new(hook));
    }
    // So that llama.cpp's own set-up messages already reach the hook.
    crate::ffi::init_backend();
}

/// Which level a piece of text has. A continuation (`CONT`) has the level of the piece before it, as in the Swift
/// engine; `last` remembers that level between calls.
pub(crate) fn classify(level: u32, last: &AtomicU32) -> Option<LogLevel> {
    let level = if level == sys::ggml_log_level_GGML_LOG_LEVEL_CONT {
        last.load(Ordering::Relaxed)
    } else {
        last.store(level, Ordering::Relaxed);
        level
    };
    match level {
        sys::ggml_log_level_GGML_LOG_LEVEL_WARN => Some(LogLevel::Warn),
        sys::ggml_log_level_GGML_LOG_LEVEL_ERROR => Some(LogLevel::Error),
        _ => None,
    }
}

static LAST_LEVEL: AtomicU32 = AtomicU32::new(sys::ggml_log_level_GGML_LOG_LEVEL_INFO);

/// Called from the C callback with the raw level and text. A panic in the hook goes up to the callback, which stops it.
pub(crate) fn dispatch(level: u32, text: &str) {
    let Some(level) = classify(level, &LAST_LEVEL) else {
        return;
    };
    let hook = HOOK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    match hook {
        Some(hook) => hook(level, text),
        None => {
            // Nowhere left to report a failed write to stderr.
            let _ = std::io::stderr().write_all(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEBUG: u32 = sys::ggml_log_level_GGML_LOG_LEVEL_DEBUG;
    const INFO: u32 = sys::ggml_log_level_GGML_LOG_LEVEL_INFO;
    const WARN: u32 = sys::ggml_log_level_GGML_LOG_LEVEL_WARN;
    const ERROR: u32 = sys::ggml_log_level_GGML_LOG_LEVEL_ERROR;
    const CONT: u32 = sys::ggml_log_level_GGML_LOG_LEVEL_CONT;

    fn last() -> AtomicU32 {
        AtomicU32::new(INFO)
    }

    #[test]
    fn warnings_pass() {
        assert_eq!(classify(WARN, &last()), Some(LogLevel::Warn));
    }

    #[test]
    fn errors_pass() {
        assert_eq!(classify(ERROR, &last()), Some(LogLevel::Error));
    }

    #[test]
    fn info_is_dropped() {
        assert_eq!(classify(INFO, &last()), None);
    }

    #[test]
    fn debug_is_dropped() {
        assert_eq!(classify(DEBUG, &last()), None);
    }

    #[test]
    fn a_continuation_of_an_error_is_an_error() {
        let l = last();
        classify(ERROR, &l);
        assert_eq!(classify(CONT, &l), Some(LogLevel::Error));
    }

    #[test]
    fn a_continuation_of_info_is_dropped() {
        let l = last();
        classify(INFO, &l);
        assert_eq!(classify(CONT, &l), None);
    }

    #[test]
    fn a_continuation_does_not_change_the_level() {
        let l = last();
        classify(WARN, &l);
        classify(CONT, &l);
        assert_eq!(l.load(Ordering::Relaxed), WARN);
    }

    #[test]
    fn a_continuation_before_anything_is_dropped() {
        assert_eq!(classify(CONT, &last()), None);
    }
}
