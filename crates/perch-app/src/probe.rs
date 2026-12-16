//! Opt-in, bounded process-local startup observations. No URL, file path, query,
//! user input or article content is recorded.
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use serde::Serialize;

const LIMIT: usize = 256;
static PROBE: OnceLock<Recorder> = OnceLock::new();

#[derive(Serialize)]
struct Event {
    name: &'static str,
    elapsed_ns: u128,
    duration_ns: Option<u128>,
}

struct Recorder {
    epoch_ns: u128,
    entry: Instant,
    events: Mutex<Vec<Event>>,
}

impl Recorder {
    fn new(entry: Instant, wall: SystemTime) -> Self {
        Self {
            epoch_ns: wall
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            entry,
            events: Mutex::new(Vec::new()),
        }
    }

    fn record(&self, name: &'static str, elapsed: Instant, duration: Option<Duration>) {
        let Ok(mut events) = self.events.lock() else {
            return;
        };
        if events.len() < LIMIT {
            events.push(Event {
                name,
                elapsed_ns: elapsed.saturating_duration_since(self.entry).as_nanos(),
                duration_ns: duration.map(|d| d.as_nanos()),
            });
        }
    }

    fn write(&self, path: &std::path::Path) -> io::Result<()> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let Ok(events) = self.events.lock() else {
            return Err(io::Error::other("Startup trace unavailable"));
        };
        let mut output = io::BufWriter::new(file);
        serde_json::to_writer(
            &mut output,
            &serde_json::json!({
                "entry_epoch_ns": self.epoch_ns,
                "events": &*events,
            }),
        )?;
        output.flush()
    }
}

/// Flush the opt-in timings on process shutdown, never overwriting old evidence.
pub struct StartupGuard(Option<PathBuf>);

impl Drop for StartupGuard {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Some(recorder) = PROBE.get()
        {
            let _ = recorder.write(path);
        }
    }
}

/// Enable one bounded trace if the named environment variable specifies a
/// new file. The caller retains the guard until process exit. No I/O occurs
/// while timed stages are running.
pub fn startup(var: &str, entry: Instant, wall: SystemTime) -> StartupGuard {
    let file = std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    if file.is_some() && PROBE.set(Recorder::new(entry, wall)).is_ok() {
        PROBE
            .get()
            .expect("initialized recorder")
            .record("rust_entry", entry, None);
        StartupGuard(file)
    } else {
        StartupGuard(None)
    }
}

/// Whether startup observation has been enabled by the application.
pub fn active() -> bool {
    PROBE.get().is_some()
}

/// Record a single stage boundary relative to the Rust entry point.
pub fn mark(name: &'static str) {
    if let Some(probe) = PROBE.get() {
        probe.record(name, Instant::now(), None);
    }
}

/// Record a measured duration supplied by an independently observed stage.
pub fn duration(name: &'static str, value: Duration) {
    if let Some(probe) = PROBE.get() {
        probe.record(name, Instant::now(), Some(value));
    }
}

/// Record the elapsed time in a scope on drop. A disabled probe is a no-op.
pub fn span(name: &'static str) -> impl Drop {
    struct Span {
        name: &'static str,
        start: Option<Instant>,
    }
    impl Drop for Span {
        fn drop(&mut self) {
            if let Some(start) = self.start {
                duration(self.name, start.elapsed());
            }
        }
    }
    Span {
        name,
        start: active().then(Instant::now),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_is_bounded_and_refuses_to_overwrite() {
        let now = Instant::now();
        let recorder = Recorder::new(now, SystemTime::now());
        for _ in 0..LIMIT * 2 {
            recorder.record("test", now, Some(Duration::from_nanos(1)));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.json");
        recorder.write(&path).unwrap();
        let content: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(content["events"].as_array().unwrap().len(), LIMIT);
        assert_eq!(content["events"][0]["name"], "test");
        assert_eq!(content["events"][0]["duration_ns"], 1);
        assert_eq!(
            recorder.write(&path).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }
}
