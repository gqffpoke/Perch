//! One declaration for editable per-feed overrides and their persisted keys.

use anyhow::Result;
use perch_app::config::{self, ConfigSet};
use perch_storage::Feed;
use serde_json::{Value, json};

use super::fail;

#[derive(Clone, Copy)]
enum Kind {
    Interval,
    Boolean,
    Signed,
    Cap,
    Encoding,
    Proxy,
    Stale,
    Surge,
}

macro_rules! feed_settings {
    ($($kind:ident: $key:literal => $stored:literal / $ty:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(super) enum Setting { $($kind),+ }

        impl Setting {
            const ALL: &[Self] = &[$(Self::$kind),+];

            const fn name(self) -> &'static str {
                match self { $(Self::$kind => $key),+ }
            }

            const fn stored(self) -> &'static str {
                match self { $(Self::$kind => $stored),+ }
            }

            const fn kind(self) -> Kind {
                match self { $(Self::$kind => Kind::$ty),+ }
            }
        }
    };
}

feed_settings! {
    Interval: "interval" => "interval" / Interval,
    Persist: "persist_content" => "persist_content_override" / Boolean,
    Priority: "priority" => "priority" / Signed,
    Score: "score" => "score" / Signed,
    MarkUnread: "mark_unread_on_update" => "mark_unread_on_update" / Boolean,
    IgnoreId: "ignore_external_id" => "ignore_external_id" / Boolean,
    FixedUrl: "fixed_url" => "fixed_url" / Boolean,
    Encoding: "encoding" => "encoding" / Encoding,
    Retention: "retention_days" => "retention_days" / Cap,
    MaxArticles: "max_articles" => "max_articles" / Cap,
    Proxy: "proxy" => "proxy" / Proxy,
    AutoMove: "auto_move" => "auto_move" / Boolean,
    Stale: "stale_after" => "stale_after" / Stale,
    Surge: "surge_threshold" => "surge_threshold" / Surge,
}

impl Setting {
    fn find(key: &str) -> Result<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.name() == key)
            .ok_or_else(|| fail(2, "Unknown per-feed setting."))
    }

    pub(super) fn get(self, feed: &Feed) -> Option<&Value> {
        feed.settings.get(self.stored())
    }

    fn validate(self, value: &Value) -> Result<()> {
        let valid = match self.kind() {
            Kind::Interval => value.as_str().is_some_and(|s| {
                s == "manual" || config::duration_ms(s).is_ok_and(|ms| ms >= 60_000)
            }),
            Kind::Boolean => value.is_boolean(),
            Kind::Signed => value.as_i64().is_some_and(|n| i32::try_from(n).is_ok()),
            Kind::Cap => {
                value.is_null()
                    || value
                        .as_u64()
                        .is_some_and(|n| n > 0 && i64::try_from(n).is_ok())
            }
            Kind::Encoding => {
                value.is_null()
                    || value
                        .as_str()
                        .is_some_and(|s| s.len() <= 40 && perch_fetch::supports_encoding(s))
            }
            Kind::Proxy => {
                value.is_null()
                    || value.as_str().is_some_and(|s| {
                        matches!(s, "system" | "off")
                            || url::Url::parse(s).is_ok_and(|u| {
                                matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h")
                                    && u.host().is_some()
                                    && u.username().is_empty()
                                    && u.password().is_none()
                                    && u.query().is_none()
                                    && u.fragment().is_none()
                                    && matches!(u.path(), "" | "/")
                            })
                    })
            }
            Kind::Stale => value
                .as_str()
                .is_some_and(|s| s == "off" || config::duration_ms(s).is_ok_and(|ms| ms > 0)),
            // Zero disables the feed's surge diagnostic.
            Kind::Surge => value.as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
        };
        if !valid {
            return Err(fail(2, format!("Invalid value for {}.", self.name())));
        }
        Ok(())
    }
}

pub(super) fn edit(feed: &mut Feed, assignment: &str) -> Result<Setting> {
    let (key, value) = assignment
        .split_once('=')
        .ok_or_else(|| fail(2, "Expected a feed setting as KEY=JSON or KEY=inherit."))?;
    let setting = Setting::find(key.trim())?;
    if !feed.settings.is_object() {
        feed.settings = json!({});
    }
    let map = feed
        .settings
        .as_object_mut()
        .expect("normalised setting object");
    if value.trim() == "inherit" {
        map.remove(setting.stored());
    } else {
        let value: Value = serde_json::from_str(value)
            .map_err(|_| fail(2, "The feed setting is not valid JSON."))?;
        setting.validate(&value)?;
        map.insert(setting.stored().to_string(), value);
    }
    Ok(setting)
}

pub(super) fn interval(feed: &Feed, set: &ConfigSet) -> Option<i64> {
    match Setting::Interval.get(feed).and_then(Value::as_str) {
        Some("manual") => None,
        Some(value) => config::duration_ms(value)
            .ok()
            .filter(|ms| *ms >= 60_000)
            .or_else(|| set.config.refresh.interval_ms()),
        None => set.config.refresh.interval_ms(),
    }
}

pub(super) fn stale_limit(feed: &Feed, set: &ConfigSet) -> Option<i64> {
    match Setting::Stale.get(feed).and_then(Value::as_str) {
        Some("off") => None,
        Some(value) => config::duration_ms(value).ok(),
        None => config::duration_ms(&set.config.refresh.stale_after).ok(),
    }
}

pub(super) fn stale(feed: &Feed, set: &ConfigSet, now: i64) -> bool {
    !feed.paused
        && !feed.archived
        && stale_limit(feed, set)
            .zip(
                feed.settings
                    .get("last_new_article_at")
                    .and_then(Value::as_i64)
                    .or(feed.last_fetch),
            )
            .is_some_and(|(max_idle, last)| now.saturating_sub(last) >= max_idle)
}

pub(super) fn surge_limit(feed: &Feed, set: &ConfigSet) -> u32 {
    Setting::Surge
        .get(feed)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(set.config.refresh.surge_threshold)
}

pub(super) fn proxy(feed: &Feed, set: &ConfigSet) -> Option<String> {
    Setting::Proxy
        .get(feed)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| match set.config.network.proxy.mode.as_str() {
            "off" => Some("off".into()),
            "manual" => set.config.network.proxy.url.clone(),
            _ => None,
        })
}

pub(super) fn effective(feed: &Feed, set: &ConfigSet) -> Value {
    let cfg = &set.config;
    let mut result = serde_json::Map::new();
    for key in Setting::ALL.iter().copied() {
        let explicit = key.get(feed);
        let fallback = match key {
            Setting::Interval => json!(cfg.refresh.interval),
            Setting::Persist => json!(true),
            Setting::Retention => json!(cfg.storage.retention),
            Setting::MaxArticles => json!(cfg.storage.max_entries),
            Setting::MarkUnread => json!(cfg.storage.unread_on_update),
            Setting::Stale => json!(cfg.refresh.stale_after),
            Setting::Surge => json!(cfg.refresh.surge_threshold),
            Setting::Proxy => json!(proxy(feed, set).as_deref().unwrap_or("system")),
            Setting::Score | Setting::Priority => json!(0),
            Setting::IgnoreId | Setting::FixedUrl | Setting::AutoMove => json!(false),
            Setting::Encoding => Value::Null,
        };
        let mut value = explicit.cloned().unwrap_or(fallback);
        let mut source = if explicit.is_some() {
            "feed"
        } else {
            "inherited"
        };
        if key == Setting::Proxy && value.is_null() {
            value = json!(proxy(feed, set).as_deref().unwrap_or("system"));
            source = "inherited";
        }
        if key == Setting::Persist
            && feed
                .auth
                .as_ref()
                .is_some_and(|id| cfg.auth.get(id).is_none_or(|a| !a.store_content))
        {
            value = json!(false);
            source = "authentication policy";
        }
        result.insert(key.name().into(), json!({"value": value, "source": source}));
    }
    result.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_accept_inline_proxy_passwords() {
        assert!(
            Setting::Proxy
                .validate(&json!("http://user:private@localhost"))
                .is_err()
        );
        assert!(
            Setting::Proxy
                .validate(&json!("socks5://localhost:8080"))
                .is_ok()
        );
        assert!(
            Setting::Proxy
                .validate(&json!("https://localhost/path"))
                .is_err()
        );
    }

    #[test]
    fn types_unlimited_disable_and_unset_stay_distinct() {
        let mut feed = Feed::default();
        for (key, value) in [
            ("interval", "\"manual\""),
            ("persist_content", "false"),
            ("priority", "-2"),
            ("score", "-5"),
            ("mark_unread_on_update", "false"),
            ("ignore_external_id", "true"),
            ("fixed_url", "true"),
            ("encoding", "\"UTF-8\""),
            ("retention_days", "null"),
            ("max_articles", "null"),
            ("proxy", "\"off\""),
            ("auto_move", "false"),
            ("stale_after", "\"off\""),
            ("surge_threshold", "0"),
        ] {
            let setting = edit(&mut feed, &format!("{key}={value}")).unwrap();
            assert_eq!(
                setting.get(&feed),
                Some(&serde_json::from_str(value).unwrap())
            );
            assert!(edit(&mut feed, &format!("{key}=inherit")).is_ok());
            assert!(setting.get(&feed).is_none());
        }
        for invalid in [
            "interval=\"59s\"",
            "stale_after=\"-1d\"",
            "stale_after=\"0ms\"",
            "stale_after=2",
            "surge_threshold=-1",
            "surge_threshold=4294967296",
            "surge_threshold=\"4\"",
            "score=2147483648",
            "priority=false",
            "max_articles=0",
            "not_known=true",
            "persist_content=null",
            "fixed_url=0",
            "encoding=\"unknown-xyz\"",
        ] {
            assert!(edit(&mut feed, invalid).is_err(), "{invalid}");
        }
        for valid in [
            "interval=\"60s\"",
            "stale_after=\"1ms\"",
            "surge_threshold=4294967295",
        ] {
            assert!(edit(&mut feed, valid).is_ok(), "{valid}");
        }
    }
}
