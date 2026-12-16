//! Reconfigurable structured logging without feed content or credentials.
//! A prepared policy is committed by one atomic store after durable settings.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use perch_app::config::Logging;
use tracing::{Event, Level, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    Layer,
    filter::dynamic_filter_fn,
    fmt::{
        FmtContext, FormatEvent, FormatFields,
        format::{Format, Writer},
    },
    layer::SubscriberExt as _,
    registry::LookupSpan,
    util::SubscriberInitExt as _,
};

const JSON: u8 = 0b1000;

#[derive(Clone, Copy)]
pub(crate) struct Policy(u8);

impl Policy {
    fn from_settings(settings: &Logging) -> io::Result<Self> {
        let level = match settings.level.as_str() {
            "off" => 0,
            "error" => 1,
            "warn" => 2,
            "info" => 3,
            "debug" => 4,
            "trace" => 5,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid log level",
                ));
            }
        };
        Ok(Self(level | if settings.json { JSON } else { 0 }))
    }

    fn allows(self, level: &Level) -> bool {
        let ordinal = match *level {
            Level::ERROR => 1,
            Level::WARN => 2,
            Level::INFO => 3,
            Level::DEBUG => 4,
            _ => 5,
        };
        self.0 & 0b111 >= ordinal
    }
}

struct Output(Arc<AtomicU8>);
impl<S, N> FormatEvent<S, N> for Output
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, N>,
        writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let output = Format::default().with_ansi(false);
        let policy = self.0.load(Ordering::Acquire);
        if policy & JSON != 0 {
            output
                .json()
                .with_current_span(false)
                .with_span_list(false)
                .format_event(ctx, writer, event)
        } else {
            output.format_event(ctx, writer, event)
        }
    }
}

pub struct Control {
    policy: Arc<AtomicU8>,
    dir: PathBuf,
}

impl Control {
    pub fn activate(dir: &Path, preferences: &Logging) -> Option<(Self, WorkerGuard)> {
        let initial = Policy::from_settings(preferences).ok()?;
        let log = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("perch")
            .filename_suffix("log")
            .max_log_files(7)
            .build(dir)
            .ok()?;
        let (writer, guard) = tracing_appender::non_blocking(log);
        let policy = Arc::new(AtomicU8::new(initial.0));
        let filter = policy.clone();
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .event_format(Output(policy.clone()))
                    .with_writer(writer)
                    .with_filter(dynamic_filter_fn(move |meta, _| {
                        Policy(filter.load(Ordering::Acquire)).allows(meta.level())
                    })),
            )
            .try_init()
            .ok()?;
        Some((
            Self {
                policy,
                dir: dir.into(),
            },
            guard,
        ))
    }

    /// Parse and check the log destination before any durable settings update.
    /// Dropping a prepared policy leaves the current writer unchanged.
    pub(crate) fn prepare(&self, preferences: &Logging) -> io::Result<Policy> {
        let staged = Policy::from_settings(preferences)?;
        if staged.0 & 0b111 != 0 {
            // Check creation as well as opening an existing log handle: the
            // active appender may only discover denial on its next rotation.
            tempfile::Builder::new()
                .prefix(".perch-log-probe-")
                .tempfile_in(&self.dir)?;
        }
        Ok(staged)
    }

    /// Infallible. A subsequent OS write failure cannot be retroactively
    /// included in this transaction; logging remains best-effort afterward.
    pub(crate) fn apply(&self, policy: Policy) {
        self.policy.store(policy.0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn logging_preflight_failure_does_not_change_live_level_or_format() {
        let root = tempfile::tempdir().unwrap();
        let old = Logging::default();
        let current = Policy::from_settings(&old).unwrap();
        let control = Control {
            policy: Arc::new(AtomicU8::new(current.0)),
            dir: root.path().join("not-a-dir"),
        };
        std::fs::write(&control.dir, b"fixture").unwrap();
        let next = Logging {
            level: "trace".into(),
            json: true,
        };
        assert!(control.prepare(&next).is_err());
        assert_eq!(control.policy.load(Ordering::Acquire), current.0);
        std::fs::remove_file(&control.dir).unwrap();
        std::fs::create_dir(&control.dir).unwrap();
        let ready = control.prepare(&next).unwrap();
        assert_eq!(control.policy.load(Ordering::Acquire), current.0);
        control.apply(ready);
        assert!(Policy(control.policy.load(Ordering::Acquire)).allows(&Level::TRACE));
        assert_ne!(control.policy.load(Ordering::Acquire) & JSON, 0);
    }
}
