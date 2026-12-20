//! Cross-file checks and unit parsing.
use super::*;
use chrono::format::{Item, StrftimeItems};
use std::collections::BTreeSet;
use url::Url;

fn measure(s: &str, units: &[(&str, u64)]) -> Result<u64> {
    let pos = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| Error::invalid("expected an integer followed by a unit"))?;
    let (digits, suffix) = s.split_at(pos);
    units
        .iter()
        .find(|(unit, _)| *unit == suffix)
        .and_then(|(_, factor)| digits.parse::<u64>().ok()?.checked_mul(*factor))
        .ok_or_else(|| Error::invalid("invalid unit or amount outside supported range"))
}
/// Parse whole ms, s, m, h, d, or w.
///
/// # Errors
/// Rejects negative, missing-unit, and overflowing durations.
///
///     assert_eq!(perch_app::config::duration_ms("15m").unwrap(),900_000);
pub fn duration_ms(s: &str) -> Result<i64> {
    let n = measure(
        s,
        &[
            ("ms", 1),
            ("s", 1000),
            ("m", 60_000),
            ("h", 3_600_000),
            ("d", 86_400_000),
            ("w", 604_800_000),
        ],
    )?;
    i64::try_from(n).map_err(|_| Error::invalid("duration overflow"))
}
/// Parse whole B, KiB, MiB, or GiB.
///
/// # Errors
/// Returns an error for invalid units or overflow.
pub fn size_bytes(s: &str) -> Result<u64> {
    measure(
        s,
        &[("B", 1), ("KiB", 1024), ("MiB", 1 << 20), ("GiB", 1 << 30)],
    )
}
fn one_of(label: &str, s: &str, choices: &[&str]) -> Result<()> {
    ensure(
        choices.contains(&s),
        format!("{label}: expected one of {}", choices.join(", ")),
    )
}
fn sort_order(sort: &str, order: &str) -> Result<()> {
    one_of(
        "sort",
        sort,
        &["fetched", "published", "updated", "score", "title", "feed"],
    )?;
    one_of("order", order, &["asc", "desc"])
}
fn safe_string(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}
fn public_host(u: &Url) -> bool {
    u.has_host()
        && u.username().is_empty()
        && u.password().is_none()
        && u.fragment().is_none()
        && u.query().is_none()
}
fn auth_setup(a: &Auth) -> Result<()> {
    one_of(
        "auth.kind",
        &a.kind,
        &[
            "basic",
            "bearer",
            "header",
            "cookie",
            "cookie-file",
            "oauth2",
        ],
    )?;
    let reference = |s: &str| {
        s.split_once(':').is_some_and(|(kind, value)| {
            safe_string(value)
                && match kind {
                    "keyring" => paths::safe_component(value),
                    "env" => value
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || c == b'_'),
                    "file" => true,
                    _ => false,
                }
        })
    };
    ensure(
        reference(&a.secret) && a.url_ref.as_deref().is_none_or(reference),
        "auth.secret: use a keyring:, env:, or file: reference, not a literal credential",
    )?;
    ensure(
        !a.origins.is_empty()
            && a.origins.iter().all(|s| {
                Url::parse(s).is_ok_and(|u| {
                    public_host(&u) && matches!(u.scheme(), "http" | "https") && u.path() == "/"
                })
            }),
        "auth.origins must contain only explicit HTTP(S) origins",
    )?;
    if a.kind == "basic" {
        ensure(
            a.username.as_deref().is_some_and(safe_string),
            "auth.username required for basic authentication",
        )?;
    }
    if a.kind == "header" {
        ensure(
            a.header.as_deref().is_some_and(|s| {
                !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }),
            "auth.header must be a valid header name",
        )?;
    }
    if a.kind == "oauth2" {
        ensure(
            a.token_url.is_some() && a.client_id.as_deref().is_some_and(safe_string),
            "OAuth requires token_url and client_id",
        )?;
        for endpoint in [&a.token_url, &a.device_url, &a.authorization_url]
            .into_iter()
            .flatten()
        {
            ensure(
                safe_string(endpoint)
                    && Url::parse(endpoint).is_ok_and(|u| {
                        public_host(&u)
                            && (u.scheme() == "https"
                                || (u.scheme() == "http"
                                    && matches!(
                                        u.host_str(),
                                        Some("127.0.0.1" | "[::1]" | "localhost")
                                    )))
                    }),
                "OAuth endpoints must use HTTPS or explicit loopback HTTP, without credentials or query",
            )?;
        }
        if let Some(redirect) = &a.redirect_uri {
            ensure(
                safe_string(redirect)
                    && Url::parse(redirect).is_ok_and(|u| {
                        public_host(&u)
                            && u.scheme() == "http"
                            && u.host_str() == Some("127.0.0.1")
                            && redirect.starts_with("http://127.0.0.1:")
                            && u.port().is_some_and(|port| port > 0)
                    }),
                "OAuth redirect_uri must be an HTTP 127.0.0.1 URL with an explicit port and no credentials, query or fragment",
            )?;
        }
        ensure(
            a.scopes.iter().all(|scope| {
                !scope.is_empty()
                    && scope
                        .bytes()
                        .all(|c| matches!(c, b'!' | b'#'..=b'[' | b']'..=b'~'))
            }),
            "OAuth scopes must be separate space-free scope tokens",
        )?;
    }
    Ok(())
}
fn valid_width(s: &str) -> bool {
    if let Some(n) = s.strip_suffix('%') {
        n.parse::<u16>().is_ok_and(|v| (1..100).contains(&v))
    } else {
        s.parse::<u16>().is_ok_and(|v| v > 0)
    }
}
fn is_color(s: &str) -> bool {
    matches!(
        s,
        "black"
            | "red"
            | "green"
            | "yellow"
            | "blue"
            | "magenta"
            | "cyan"
            | "white"
            | "gray"
            | "grey"
            | "dark-gray"
            | "bright-black"
            | "bright-red"
            | "bright-green"
            | "bright-yellow"
            | "bright-blue"
            | "bright-magenta"
            | "bright-cyan"
            | "bright-white"
            | "reset"
            | "default"
    ) || s.parse::<u8>().is_ok()
        || s.strip_prefix('#')
            .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
}
fn valid_binding(b: &Binding) -> bool {
    let valid = |cmd: &Command| {
        safe_string(&cmd.command)
            && cmd
                .args
                .iter()
                .all(|arg| !arg.chars().any(char::is_control))
    };
    match b {
        Binding::Name(s) => safe_string(s),
        Binding::Command(c) => valid(c),
        Binding::Sequence(sequence) => !sequence.is_empty() && sequence.iter().all(valid),
    }
}
const THEMES: &[&str] = &["terminal", "dark", "light", "monochrome", "high-contrast"];
impl ConfigSet {
    /// Validate the entire candidate set, including rule and search expressions.
    ///
    /// # Errors
    /// Returns a diagnostic without embedding credentials or search terms.
    pub fn validate(&self) -> Result<()> {
        let c = &self.config;
        ensure(
            c.schema_version == 1,
            "unsupported schema_version (expected 1)",
        )?;
        let ui = &c.ui;
        let guide = duration_ms(&ui.keybindings.guide_delay)?;
        let timeout = duration_ms(&ui.keybindings.timeout)?;
        ensure(
            timeout == 0 || guide < timeout,
            "ui.keybindings.guide_delay must be shorter than timeout unless timeout is zero",
        )?;
        one_of(
            "ui.layout.mode",
            &ui.layout.mode,
            &["horizontal", "stacked", "two-pane", "single"],
        )?;
        one_of("ui.icons", &ui.icons, &["unicode", "ascii", "nerd"])?;
        one_of(
            "ui.articles.density",
            &ui.articles.density,
            &["compact", "comfortable", "expanded"],
        )?;
        one_of(
            "reader.images.protocol",
            &c.reader.images.protocol,
            &["auto", "halfblocks", "sixel"],
        )?;
        one_of(
            "logging.level",
            &c.logging.level,
            &["off", "error", "warn", "info", "debug", "trace"],
        )?;
        ensure(
            ui.mouse.scroll_lines > 0 && ui.mouse.list_scroll_lines > 0,
            "ui.mouse.scroll_lines and ui.mouse.list_scroll_lines must be positive",
        )?;
        sort_order(&ui.articles.sort, &ui.articles.order)?;
        ensure(
            ui.articles.checked_auto_mark_read_delay().is_some(),
            "ui.articles.auto_mark_read_delay: use 100ms to 10m (e.g. 3s), even when auto_mark_read is false",
        )?;
        ensure(
            valid_width(&ui.layout.sidebar_width) && valid_width(&ui.layout.preview_width),
            "pane widths must be positive columns or percentages below 100%",
        )?;
        ensure(
            ui.datetime.timezone == "local"
                || ui.datetime.timezone.parse::<chrono_tz::Tz>().is_ok(),
            "ui.datetime.timezone must be local, UTC or an IANA time zone",
        )?;
        for f in [&ui.datetime.article_list, &ui.datetime.article_detail] {
            ensure(
                safe_string(f)
                    && !f.contains("%n")
                    && !f.contains("%t")
                    && !StrftimeItems::new(f).any(|x| matches!(x, Item::Error)),
                "invalid absolute datetime format",
            )?;
        }
        let refresh = &c.refresh;
        ensure(
            refresh.interval == "manual" || duration_ms(&refresh.interval)? >= 60_000,
            "refresh.interval must be at least 1m or manual",
        )?;
        ensure(
            (1..=256).contains(&refresh.concurrency) && (1..=256).contains(&refresh.per_host),
            "request concurrency must be between 1 and 256",
        )?;
        duration_ms(&refresh.host_interval)?;
        duration_ms(&refresh.stale_after)?;
        let network = &c.network;
        ensure(
            duration_ms(&network.connect_timeout)? > 0 && duration_ms(&network.timeout)? > 0,
            "network timeouts must be positive",
        )?;
        ensure(
            network
                .user_agent
                .as_ref()
                .is_none_or(|s| s.is_ascii() && safe_string(s)),
            "invalid network.user_agent",
        )?;
        one_of(
            "network.proxy.mode",
            &network.proxy.mode,
            &["system", "off", "manual"],
        )?;
        ensure(
            network.proxy.mode != "manual" || network.proxy.url.is_some(),
            "manual proxy requires a URL",
        )?;
        if let Some(proxy) = &network.proxy.url {
            ensure(
                Url::parse(proxy).is_ok_and(|u| {
                    public_host(&u)
                        && matches!(u.scheme(), "http" | "https" | "socks5" | "socks5h")
                        && matches!(u.path(), "" | "/")
                }),
                "invalid proxy URL or embedded credentials",
            )?;
        }
        for (name, auth) in &c.auth {
            ensure(
                paths::safe_component(name),
                "invalid authentication profile name",
            )?;
            auth_setup(auth)?;
        }
        ensure(
            c.storage.retention == "unlimited" || duration_ms(&c.storage.retention)? > 0,
            "invalid storage.retention",
        )?;
        ensure(
            c.storage.max_entries != Some(0),
            "storage.max_entries must be positive",
        )?;
        c.search.debounce_ms()?;
        let n = &c.notifications;
        ensure(
            n.aggregate_count > 0 && duration_ms(&n.aggregate_window)? >= 0,
            "invalid notification aggregation policy",
        )?;
        ensure(
            n.quiet_days.iter().all(|day| (1..=7).contains(day)),
            "notifications.quiet_days: use ISO weekdays 1 to 7",
        )?;
        ensure(
            n.quiet_start.is_some() == n.quiet_end.is_some(),
            "specify both quiet_start and quiet_end",
        )?;
        for t in [&n.quiet_start, &n.quiet_end].into_iter().flatten() {
            ensure(
                t.len() == 5 && chrono::NaiveTime::parse_from_str(t, "%H:%M").is_ok(),
                "invalid local quiet time (expected HH:MM)",
            )?;
        }
        ensure(
            c.backup.generations > 0,
            "backup.generations must be positive",
        )?;
        c.backup.max_size_bytes()?;
        c.cache.max_size_bytes()?;
        ensure(
            c.external
                .editor
                .iter()
                .chain(&c.browser.command)
                .all(|s| safe_string(s)),
            "invalid external command argument",
        )?;
        ensure(
            THEMES.contains(&ui.theme.as_str()) || self.themes.contains_key(&ui.theme),
            "theme not found",
        )?;
        for (name, t) in &self.themes {
            ensure(
                !THEMES.contains(&name.as_str()) && paths::safe_component(name),
                "cannot override a built-in theme or use an invalid theme name",
            )?;
            one_of("theme.inherits", &t.inherits, THEMES)?;
            ensure(
                t.palette.values().all(|s| is_color(s)),
                "invalid palette color",
            )?;
            for style in t.styles.values() {
                ensure(
                    [&style.fg, &style.bg]
                        .into_iter()
                        .flatten()
                        .all(|s| t.palette.contains_key(s) || is_color(s)),
                    "invalid theme color or palette reference",
                )?;
            }
        }
        for (context, bindings) in &self.keymap {
            one_of(
                "keymap context",
                context,
                &[
                    "global", "normal", "feeds", "articles", "preview", "reader", "visual",
                    "search", "dialog", "command", "help", "input",
                ],
            )?;
            for (key, binding) in bindings {
                ensure(
                    !key.is_empty() && !key.chars().any(char::is_control) && valid_binding(binding),
                    "invalid key binding",
                )?;
            }
        }
        for (name, binding) in &c.commands.aliases {
            ensure(
                safe_string(name) && valid_binding(binding),
                "invalid command alias",
            )?;
            check_alias(name, &c.commands.aliases, &mut BTreeSet::new(), &mut 0)?;
        }
        let mut ids = BTreeSet::new();
        for saved in &self.searches {
            ensure(
                ids.insert(&saved.id)
                    && paths::safe_component(&saved.id)
                    && safe_string(&saved.name),
                "searches.toml: invalid or duplicate saved search",
            )?;
            ensure(
                saved
                    .group
                    .as_ref()
                    .is_none_or(|s| paths::safe_component(s)),
                "searches.toml: only one group level is allowed",
            )?;
            sort_order(
                saved.sort.as_deref().unwrap_or("published"),
                saved.order.as_deref().unwrap_or("desc"),
            )?;
            ensure(
                !saved.query.trim().is_empty() && perch_core::Query::parse(&saved.query).is_ok(),
                format!("searches.toml: malformed query for {}", saved.id),
            )?;
        }
        let mut ids = BTreeSet::new();
        for rule in &self.rules {
            ensure(
                ids.insert(&rule.id) && paths::safe_component(&rule.id) && safe_string(&rule.name),
                "rules.toml: invalid or duplicate rule",
            )?;
        }
        perch_core::RuleSet::compile(&self.rules)
            .map_err(|_| Error::invalid("rules.toml: invalid rule definition or expression"))?;
        Ok(())
    }
}
fn check_alias(
    name: &str,
    map: &BTreeMap<String, Binding>,
    stack: &mut BTreeSet<String>,
    visited: &mut usize,
) -> Result<()> {
    *visited += 1;
    ensure(*visited <= 1024, "too many commands in alias expansion")?;
    let Some(binding) = map.get(name) else {
        return Ok(());
    };
    ensure(
        stack.len() < 16 && stack.insert(name.into()),
        "recursive command alias",
    )?;
    match binding {
        Binding::Name(name) => check_alias(name, map, stack, visited)?,
        Binding::Command(cmd) => check_alias(&cmd.command, map, stack, visited)?,
        Binding::Sequence(list) => {
            for cmd in list {
                check_alias(&cmd.command, map, stack, visited)?;
            }
        }
    }
    stack.remove(name);
    Ok(())
}
