//! One JSON object per line on stdout, written straight to the file descriptor so nothing waits in a buffer, and a
//! closed pipe is something to note and carry on from (the program's parent may be gone), never a panic.

use serde_json::{Map, Value};
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// A place events go.
pub trait Sink: Send + Sync {
    /// One event or reply, as a line.
    fn emit(&self, value: &Value);

    /// Asks to be told, once, when nobody reads what is written any more (a closed pipe). A sink that can't lose its
    /// reader never calls it.
    fn on_closed(&self, _call: Box<dyn Fn() + Send + Sync>) {}
}

/// Standard output.
#[derive(Default)]
pub struct Stdout {
    lock: Mutex<()>,
    gone: AtomicBool,
    told: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl Stdout {
    /// Whether the other end closed.
    pub fn closed(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }
}

impl Sink for Stdout {
    fn emit(&self, value: &Value) {
        let mut line = match serde_json::to_vec(value) {
            Ok(line) => line,
            Err(_) => return,
        };
        line.push(b'\n');
        // A poisoned lock only means another thread died while writing a line: the next line is still whole.
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = std::io::stdout().lock();
        if out.write_all(&line).and_then(|()| out.flush()).is_err() {
            let first = !self.gone.swap(true, Ordering::Relaxed);
            drop(out);
            if first
                && let Ok(told) = self.told.lock()
                && let Some(call) = told.as_ref()
            {
                call();
            }
        }
    }

    fn on_closed(&self, call: Box<dyn Fn() + Send + Sync>) {
        if let Ok(mut told) = self.told.lock() {
            *told = Some(call);
        }
    }
}

/// Events kept in memory, for tests.
#[derive(Default)]
pub struct Recorder {
    /// Every event, in order.
    pub events: Mutex<Vec<Value>>,
}

impl Recorder {
    /// A copy of the events so far.
    pub fn all(&self) -> Vec<Value> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// The events with this name.
    pub fn named(&self, name: &str) -> Vec<Value> {
        self.all()
            .into_iter()
            .filter(|e| e["event"] == name)
            .collect()
    }
}

impl Sink for Recorder {
    fn emit(&self, value: &Value) {
        if let Ok(mut events) = self.events.lock() {
            events.push(value.clone());
        }
    }
}

/// An event: `{"event": name, ...fields}`.
pub fn event(name: &str, fields: Value) -> Value {
    let mut map = match fields {
        Value::Object(map) => map,
        Value::Null => Map::new(),
        other => {
            let mut map = Map::new();
            map.insert("value".into(), other);
            map
        }
    };
    map.insert("event".into(), Value::String(name.into()));
    Value::Object(map)
}
