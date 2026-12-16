//! Quiet-hours and aggregation policy independent of the notification backend.

use chrono::{Datelike, NaiveTime, TimeZone, Timelike};

use crate::config::{Notifications, duration_ms};

/// Conditions under which a notification must not be deferred or sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suppression {
    /// Notifications are off.
    Disabled,
    /// The terminal is focused.
    Focused,
    /// Within a configured quiet interval.
    Quiet,
}

impl Suppression {
    /// Machine-readable reason for history.
    pub fn reason(self) -> &'static str {
        match self {
            Self::Disabled => "notifications disabled",
            Self::Focused => "terminal focused",
            Self::Quiet => "quiet hours",
        }
    }
}

/// Compute suppression using the same local/IANA clock as article presentation.
/// A quiet window crossing midnight belongs to the weekday on which it starts.
pub fn suppressed(
    settings: &Notifications,
    focused: bool,
    now_ms: i64,
    timezone: &str,
) -> Option<Suppression> {
    if !settings.enabled {
        return Some(Suppression::Disabled);
    }
    if focused && settings.suppress_focused {
        return Some(Suppression::Focused);
    }
    let (start, end) = settings
        .quiet_start
        .as_deref()
        .zip(settings.quiet_end.as_deref())?;
    let start = NaiveTime::parse_from_str(start, "%H:%M")
        .ok()?
        .num_seconds_from_midnight();
    let end = NaiveTime::parse_from_str(end, "%H:%M")
        .ok()?
        .num_seconds_from_midnight();
    let utc = chrono::Utc.timestamp_millis_opt(now_ms).single()?;
    let (seconds, day) = if let Ok(tz) = timezone.parse::<chrono_tz::Tz>() {
        let time = utc.with_timezone(&tz);
        (
            time.num_seconds_from_midnight(),
            time.weekday().number_from_monday() as u8,
        )
    } else {
        let time = utc.with_timezone(&chrono::Local);
        (
            time.num_seconds_from_midnight(),
            time.weekday().number_from_monday() as u8,
        )
    };
    let on = |d| settings.quiet_days.contains(&d);
    let previous = if day == 1 { 7 } else { day - 1 };
    let muted = if start < end {
        (start..end).contains(&seconds) && on(day)
    } else if start > end {
        (seconds >= start && on(day)) || (seconds < end && on(previous))
    } else {
        false
    };
    muted.then_some(Suppression::Quiet)
}

/// Determine whether this collection window should be flushed.
pub fn ready(settings: &Notifications, queued: usize, oldest_ms: i64, now_ms: i64) -> bool {
    queued != 0
        && (queued >= settings.aggregate_count.clamp(1, 100)
            || now_ms.saturating_sub(oldest_ms)
                >= duration_ms(&settings.aggregate_window).unwrap_or(30_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};
    #[test]
    fn crossing_midnight_uses_start_weekday_and_timezone() {
        let n = Notifications {
            enabled: true,
            quiet_start: Some("22:00".into()),
            quiet_end: Some("07:00".into()),
            quiet_days: vec![1],
            ..Notifications::default()
        };
        let mon = Utc
            .with_ymd_and_hms(2026, 12, 14, 14, 0, 0)
            .unwrap()
            .timestamp_millis();
        let tue = Utc
            .with_ymd_and_hms(2026, 12, 14, 21, 0, 0)
            .unwrap()
            .timestamp_millis();
        let wed = Utc
            .with_ymd_and_hms(2026, 12, 15, 21, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(
            suppressed(&n, false, mon, "Asia/Tokyo"),
            Some(Suppression::Quiet)
        );
        assert_eq!(
            suppressed(&n, false, tue, "Asia/Tokyo"),
            Some(Suppression::Quiet)
        );
        assert_eq!(suppressed(&n, false, wed, "Asia/Tokyo"), None);
        assert_eq!(
            suppressed(&n, true, wed, "Asia/Tokyo"),
            Some(Suppression::Focused)
        );
    }
    #[test]
    fn batch_flushes_on_count_or_age() {
        let n = Notifications::default();
        assert!(!ready(&n, 0, 0, 50_000));
        assert!(!ready(&n, 1, 1, 30_000));
        assert!(ready(&n, 1, 0, 30_000));
        assert!(ready(&n, 5, 0, 0));
    }
}
