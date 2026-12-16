use std::cmp::Ordering;

use chrono::{DateTime, Local, NaiveDate, Utc};
use chrono_tz::Tz;

use super::ParseError;

/// Frozen evaluation time and civil time zone, shared by all deliveries in a query.
/// Relative durations are elapsed time; calendar conditions use the configured zone.
#[derive(Debug, Clone, Copy)]
pub struct Clock {
    now_ms: i64,
    // None means OS local time (including historic offset transitions).
    zone: Option<Tz>,
}

impl Clock {
    /// Resolve "local", "UTC" or an IANA zone name without changing the process timezone.
    ///
    /// # Errors
    /// Returns a diagnostic for an unknown time zone.
    ///
    /// ```
    /// let now = perch_core::Clock::new(0, "Asia/Tokyo")?;
    /// # Ok::<(), perch_core::ParseError>(())
    /// ```
    pub fn new(now_ms: i64, timezone: &str) -> Result<Self, ParseError> {
        let zone = if timezone.eq_ignore_ascii_case("local") {
            None
        } else {
            Some(
                timezone
                    .parse()
                    .map_err(|_| ParseError::at(0, "unknown time zone"))?,
            )
        };
        Ok(Self { now_ms, zone })
    }

    /// Freeze the current operating-system time zone with the supplied Unix time.
    pub fn local(now_ms: i64) -> Self {
        Self { now_ms, zone: None }
    }

    /// UTC milliseconds shared by all terms of this evaluation.
    pub fn now_ms(self) -> i64 {
        self.now_ms
    }

    fn date(self, value: i64) -> Option<NaiveDate> {
        let utc = DateTime::<Utc>::from_timestamp_millis(value)?;
        let local = match self.zone {
            Some(zone) => utc.with_timezone(&zone).fixed_offset(),
            None => utc.with_timezone(&Local).fixed_offset(),
        };
        let offset = chrono::TimeDelta::seconds(i64::from(local.offset().local_minus_utc()));
        Some(utc.naive_utc().checked_add_signed(offset)?.date())
    }
}

#[derive(Debug, Clone, Copy)]
enum Bound {
    Exact(i64),
    Day(NaiveDate),
    Today,
    Yesterday,
    Elapsed(i64),
}

impl Bound {
    fn date(text: &str) -> Option<Self> {
        match text {
            "today" => return Some(Self::Today),
            "yesterday" => return Some(Self::Yesterday),
            "now" => return Some(Self::Elapsed(0)),
            _ => {}
        }
        if let Ok(timestamp) = DateTime::parse_from_rfc3339(text) {
            return Some(Self::Exact(timestamp.timestamp_millis()));
        }
        if let Ok(day) = text.parse::<NaiveDate>() {
            return Some(Self::Day(day));
        }
        if !text.starts_with(['-', '+']) {
            return text.parse::<i64>().ok().map(Self::Exact);
        }
        let suffix = text.find(char::is_alphabetic)?;
        let scale = match &text[suffix..] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            "w" => 604_800_000,
            _ => return None,
        };
        let value = text[..suffix].parse::<i64>().ok()?;
        value.checked_mul(scale).map(Self::Elapsed)
    }

    fn score(text: &str) -> Option<Self> {
        text.parse::<i32>()
            .ok()
            .map(|score| Self::Exact(i64::from(score)))
    }

    fn compare(self, input: i64, clock: Clock) -> Option<Ordering> {
        let date = match self {
            Self::Exact(target) => return Some(input.cmp(&target)),
            Self::Elapsed(delta) => return Some(input.cmp(&clock.now_ms.checked_add(delta)?)),
            Self::Day(day) => day,
            Self::Today => clock.date(clock.now_ms)?,
            Self::Yesterday => clock.date(clock.now_ms)?.pred_opt()?,
        };
        Some(clock.date(input)?.cmp(&date))
    }
}

#[derive(Debug, Clone, Copy)]
enum Operator {
    Equal,
    NotEqual,
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
    Range(Bound),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Comparison {
    op: Operator,
    first: Bound,
}

impl Comparison {
    pub(super) fn parse(text: &str, score: bool) -> Option<Self> {
        let parse = if score { Bound::score } else { Bound::date };
        if let Some((from, to)) = text.split_once("..") {
            return Some(Self {
                first: parse(from)?,
                op: Operator::Range(parse(to)?),
            });
        }
        for (prefix, op) in [
            (">=", Operator::GreaterOrEqual),
            ("<=", Operator::LessOrEqual),
            ("!=", Operator::NotEqual),
            (">", Operator::Greater),
            ("<", Operator::Less),
            ("=", Operator::Equal),
            ("", Operator::Equal),
        ] {
            if let Some(operand) = text.strip_prefix(prefix) {
                return Some(Self {
                    first: parse(operand)?,
                    op,
                });
            }
        }
        None
    }

    pub(super) fn accepts(self, input: i64, clock: Clock) -> bool {
        let Some(order) = self.first.compare(input, clock) else {
            return false;
        };
        match self.op {
            Operator::Equal => order.is_eq(),
            Operator::NotEqual => !order.is_eq(),
            Operator::Greater => order.is_gt(),
            Operator::GreaterOrEqual => order.is_ge(),
            Operator::Less => order.is_lt(),
            Operator::LessOrEqual => order.is_le(),
            Operator::Range(end) => {
                order.is_ge() && end.compare(input, clock).is_some_and(|r| r.is_le())
            }
        }
    }
}
