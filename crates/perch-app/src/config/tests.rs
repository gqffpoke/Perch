use super::*;
use std::io;
use tempfile::tempdir;

#[test]
fn validate_shortcut_settings() {
    let dir = tempdir().unwrap();
    let ui = ConfigSet::load(dir.path()).unwrap().config.ui;
    assert!(ui.confirm_quit);
    assert_eq!(ui.keybindings.guide_delay, "300ms");
    assert_eq!(ui.keybindings.timeout, "10s");
    for (guide, timeout, valid) in [
        ("0s", "0s", true),
        ("1s", "0s", true),
        ("1s", "2s", true),
        ("1s", "1s", false),
        ("3s", "1s", false),
        ("-1s", "0s", false),
    ] {
        fs::write(dir.path().join("config.toml"), format!("[ui]\nconfirm_quit=false\n[ui.keybindings]\nguide_delay='{guide}'\ntimeout='{timeout}'")).unwrap();
        assert_eq!(
            ConfigSet::load(dir.path()).is_ok(),
            valid,
            "{guide} {timeout}"
        );
    }
}

#[test]
fn parse_units_exactly() {
    for (value, expected) in [
        ("1ms", 1),
        ("1s", 1000),
        ("2m", 120_000),
        ("3h", 10_800_000),
        ("1d", 86_400_000),
        ("1w", 604_800_000),
    ] {
        assert_eq!(duration_ms(value).unwrap(), expected);
    }
    for s in [
        "",
        "1",
        "1W",
        "4s2",
        "s",
        "-1m",
        "1.5m",
        "9999999999999999999w",
    ] {
        assert!(duration_ms(s).is_err(), "{s}");
    }
    assert_eq!(size_bytes("500MiB").unwrap(), 524_288_000);
    assert!(size_bytes("9999999999999GiB").is_err());
    assert!(size_bytes("20mb").is_err());
}

#[test]
fn list_scroll_is_independent_of_legacy_body_scroll() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("config.toml");
    fs::write(&file, "[ui.mouse]\nscroll_lines=5").unwrap();
    let ui = ConfigSet::load(dir.path()).unwrap().config.ui;
    assert_eq!((ui.mouse.list_scroll_lines, ui.mouse.scroll_lines), (1, 5));
    assert_eq!(ui.datetime.article_detail, "%Y-%m-%d %H:%M:%S");
    fs::write(file, "[ui.mouse]\nlist_scroll_lines=0").unwrap();
    assert!(ConfigSet::load(dir.path()).is_err());
}

#[test]
fn auto_mark_read_defaults_match_legacy_profiles_schema_and_generated_toml() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let articles = ConfigSet::load(p).unwrap().config.ui.articles;
    assert!(articles.auto_mark_read);
    assert_eq!(articles.auto_mark_read_delay, "3s");
    assert_eq!(articles.auto_mark_read_delay(), Duration::from_secs(3));
    assert!(!p.join("config.toml").exists());

    let schema = schema();
    let fields = &schema["$defs"]["Articles"]["properties"];
    assert_eq!(fields["auto_mark_read"]["type"], "boolean");
    assert_eq!(fields["auto_mark_read"]["default"], true);
    assert_eq!(fields["auto_mark_read_delay"]["type"], "string");
    assert_eq!(fields["auto_mark_read_delay"]["default"], "3s");
    let full: toml::Table = toml::from_str(&defaults().unwrap()).unwrap();
    assert_eq!(
        full["ui"]["articles"]["auto_mark_read"].as_bool(),
        Some(true)
    );
    assert_eq!(
        full["ui"]["articles"]["auto_mark_read_delay"].as_str(),
        Some("3s")
    );

    // Profiles from before the feature have neither key, including full configs.
    fs::write(
        p.join("config.toml"),
        "[ui.articles]\ndensity='comfortable'",
    )
    .unwrap();
    let config = ConfigSet::load(p).unwrap().config;
    assert!(config.ui.articles.auto_mark_read);
    assert_eq!(
        config.ui.articles.auto_mark_read_delay(),
        Duration::from_secs(3)
    );
    assert!(!config.diff().unwrap().contains("auto_mark_read"));
}

#[test]
fn auto_mark_read_checks_the_duration_even_when_disabled() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let file = p.join("config.toml");
    for (literal, milliseconds) in [
        ("100ms", 100),
        ("500ms", 500),
        ("1s", 1_000),
        ("10s", 10_000),
        ("1m", 60_000),
        ("600000ms", 600_000),
        ("10m", 600_000),
    ] {
        fs::write(
            &file,
            format!("[ui.articles]\nauto_mark_read_delay='{literal}'"),
        )
        .unwrap();
        let a = ConfigSet::load(p).unwrap().config.ui.articles;
        assert_eq!(
            a.auto_mark_read_delay(),
            Duration::from_millis(milliseconds)
        );
    }
    for literal in [
        "",
        "0ms",
        "99ms",
        "600001ms",
        "11m",
        "-1s",
        "1.5s",
        "3",
        "1sec",
        "manual",
        "18446744073709551615w",
        "9223372036854775808ms",
    ] {
        let draft =
            format!("[ui.articles]\nauto_mark_read=false\nauto_mark_read_delay='{literal}'");
        fs::write(&file, &draft).unwrap();
        let error = ConfigSet::load(p).unwrap_err().to_string();
        assert!(
            error.contains("ui.articles.auto_mark_read_delay"),
            "{error}"
        );
        // Direct deserialization bypasses the profile's semantic validation.
        let unchecked: Config = toml::from_str(&draft).unwrap();
        assert_eq!(
            unchecked.ui.articles.auto_mark_read_delay(),
            Duration::from_secs(3)
        );
    }
    for invalid in ["auto_mark_read_delay=3000", "auto_mark_read='false'"] {
        fs::write(&file, format!("[ui.articles]\n{invalid}")).unwrap();
        let error = ConfigSet::load(p).unwrap_err().to_string();
        assert!(error.contains("config.toml:2:"), "{error}");
    }
}

#[test]
fn auto_mark_read_profile_inheritance_edit_and_hot_reload_are_atomic() {
    let dir = tempdir().unwrap();
    let profile = Paths::resolve(&Options {
        config_dir: Some(dir.path().join("config")),
        data_dir: Some(dir.path().join("data")),
        profile: Some("work".into()),
        ..Options::default()
    })
    .unwrap();
    let p = &profile.config;
    fs::create_dir_all(p).unwrap();
    let base = p.join("base.toml");
    let local = p.join("config.toml");
    fs::write(
        &base,
        "[ui.articles]\nauto_mark_read=true\nauto_mark_read_delay='500ms'",
    )
    .unwrap();
    let original = "extends='base.toml'\n[ui.articles]\nauto_mark_read=false\n";
    fs::write(&local, original).unwrap();
    let mut live = LiveConfig::open(p);
    let set = live.current();
    assert!(!set.config.ui.articles.auto_mark_read);
    assert_eq!(
        set.config.ui.articles.auto_mark_read_delay(),
        Duration::from_millis(500)
    );
    assert_eq!(
        set.source_of("ui.articles.auto_mark_read"),
        local.to_string_lossy()
    );
    assert_eq!(
        set.source_of("ui.articles.auto_mark_read_delay"),
        base.to_string_lossy()
    );
    let diff = set.config.diff().unwrap();
    assert!(
        diff.contains("auto_mark_read = false")
            && diff.contains("auto_mark_read_delay = \"500ms\"")
    );
    assert!(
        ConfigSet::load(&dir.path().join("config"))
            .unwrap()
            .config
            .ui
            .articles
            .auto_mark_read
    );

    let initial = live.generation();
    let at = live.checked_at;
    let tick = |live: &mut LiveConfig, ms| live.poll_at(at + Duration::from_millis(ms));
    // Reject invalid edits before writing, and retain the last good pair when an
    // external editor publishes an invalid configuration.
    let invalid = "[ui.articles]\nauto_mark_read=true\nauto_mark_read_delay='0ms'";
    assert!(Edit::open(p, "config.toml").unwrap().save(invalid).is_err());
    assert_eq!(fs::read_to_string(&local).unwrap(), original);
    fs::write(&local, invalid).unwrap();
    assert!(!tick(&mut live, 100).unwrap());
    assert!(tick(&mut live, 400).is_err());
    assert_eq!(live.generation(), initial);
    assert!(!live.current().config.ui.articles.auto_mark_read);
    assert_eq!(
        live.current().config.ui.articles.auto_mark_read_delay(),
        Duration::from_millis(500)
    );

    Edit::open(p, "config.toml")
        .unwrap()
        .save("[ui.articles]\nauto_mark_read=true\nauto_mark_read_delay='10s'")
        .unwrap();
    assert!(!tick(&mut live, 500).unwrap());
    assert!(tick(&mut live, 800).unwrap());
    assert_eq!(live.generation(), initial + 1);
    assert!(live.error().is_none());
    assert!(live.current().config.ui.articles.auto_mark_read);
    assert_eq!(
        live.current().config.ui.articles.auto_mark_read_delay(),
        Duration::from_secs(10)
    );
}

#[test]
fn init_validate_schema_and_diff() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    assert_eq!(ConfigSet::load(p).unwrap().config.diff().unwrap(), "");
    init(p, true).unwrap();
    let mut set = ConfigSet::load(p).unwrap();
    assert_eq!(set.config.storage.retention, "90d");
    set.config.ui.icons = "ascii".into();
    let diff = set.config.diff().unwrap();
    assert!(diff.contains("ascii") && !diff.contains("retention"));
    assert_eq!(schemas().len(), 5);
    assert_eq!(schema()["properties"]["schema_version"]["default"], 1);
    assert!(init(p, false).is_err());
}
#[test]
fn never_overwrite_prior_rules() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("rules.toml"), "# custom").unwrap();
    assert!(init(dir.path(), true).is_err());
    assert!(!dir.path().join("config.toml").exists());
    assert_eq!(
        fs::read_to_string(dir.path().join("rules.toml")).unwrap(),
        "# custom"
    );
}
#[test]
fn round_trip_typical_settings() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    fs::write(
        p.join("common.toml"),
        "[refresh]\ninterval='2h'\n[ui.datetime]\ntimezone='Asia/Tokyo'",
    )
    .unwrap();
    fs::write(p.join("config.toml"),"extends='common.toml'\n[ui]\ntheme='personal'\n[auth.work]\nkind='bearer'\norigins=['https://example.test']\nsecret='env:EXAMPLE_TOKEN'\nurl_ref='keyring:private-url'").unwrap();
    fs::create_dir(p.join("themes")).unwrap();
    fs::write(
        p.join("themes/personal.toml"),
        "inherits='dark'\n[palette]\naccent='#A0B098'\n[styles.focus]\nfg='accent'\nbold=true",
    )
    .unwrap();
    fs::write(p.join("rules.toml"),"[[rules]]\nid='r'\nname='Rust releases'\ncondition='title:Rust title:Announcing'\nactions=[{type='add_tag',tag='release'},{type='add_score',value=100}]").unwrap();
    fs::write(
        p.join("searches.toml"),
        "[[searches]]\nid='s'\nname='Virt'\nquery='title:Rust is:unread'",
    )
    .unwrap();
    fs::write(
        p.join("keymap.toml"),
        "[articles]\n'Alt+s'=[{command='star'},{command='move_next'}]\nx='unbind'",
    )
    .unwrap();
    let set = ConfigSet::load(p).unwrap();
    assert_eq!(set.config.refresh.interval_ms(), Some(7_200_000));
    assert!(!set.config.auth["work"].store_content);
    assert_eq!(set.config.ui.datetime.timezone, "Asia/Tokyo");
    assert_eq!(set.rules.len(), 1);
    assert_eq!(set.keymap["articles"].len(), 2);
    assert_eq!(set.searches[0].id, "s");
    assert!(set.themes["personal"].styles["focus"].bold);
}
#[test]
fn rejects_invalid_and_secret_values_without_echo() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    for bad in [
        "[auth.x]\nkind='bearer'\nsecret='PRIVATE-KEY'\norigins=['https://example.org']",
        "[auth.x]\nkind='bearer'\nsecret='env:TOKEN'\norigins=['https://user:PRIVATE-KEY@example.org']",
        "[network.proxy]\nmode='manual'\nurl='http://user:PRIVATE-KEY@localhost'",
        "schema_version='PRIVATE-KEY'",
        "extends='config.toml'",
        "[ui.datetime]\ntimezone='Nowhere/Bad'",
        "[storage]\nretention='manual'",
        "[refresh]\ninterval='5s'",
        "[commands.aliases]\na='b'\nb='a'",
        "schema_version=2",
        "[notifications]\nquiet_start='21:00'",
    ] {
        fs::write(p.join("config.toml"), bad).unwrap();
        let msg = ConfigSet::load(p).unwrap_err().to_string();
        assert!(!msg.contains("PRIVATE-KEY"));
    }
    fs::write(p.join("config.toml"), "[refresh]\nintervl='5m'").unwrap();
    let diagnostic = ConfigSet::load(p).unwrap_err().to_string();
    assert!(
        diagnostic.contains(":2:") && diagnostic.contains("interval"),
        "{diagnostic}"
    );
}
#[test]
fn stable_generation_only_and_first_error_recovery() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let path = p.join("config.toml");
    let rules = p.join("rules.toml");
    fs::write(&path, "!").unwrap();
    let mut live = LiveConfig::open(p);
    assert!(live.current().config.general.offline && live.error().is_some());
    assert!(live.is_recovery());
    let at = live.checked_at;
    let tick = |live: &mut LiveConfig, ms| live.poll_at(at + Duration::from_millis(ms));
    fs::write(&path, "[refresh]\ninterval='5m'").unwrap();
    assert!(!tick(&mut live, 100).unwrap());
    assert!(tick(&mut live, 400).unwrap());
    assert!(live.error().is_none());
    fs::write(&path, "[refresh]\ninterval='10m'").unwrap();
    assert!(!tick(&mut live, 500).unwrap());
    fs::write(&rules, "[[rules]]\nid='incomplete'").unwrap();
    assert!(!tick(&mut live, 700).unwrap());
    assert!(!tick(&mut live, 800).unwrap());
    assert!(tick(&mut live, 1000).is_err());
    assert!(!live.is_recovery());
    assert_eq!(live.current().config.refresh.interval, "5m");
    fs::write(&rules, "rules=[]").unwrap();
    assert!(!tick(&mut live, 1100).unwrap());
    assert!(tick(&mut live, 1400).unwrap());
    assert_eq!(live.current().config.refresh.interval, "10m");
}
#[test]
fn edit_conflicts_and_validation_leave_disk_intact() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let path = p.join("config.toml");
    fs::write(&path, "# preserve me\n[refresh]\ninterval='2h'").unwrap();
    let old = Edit::open(p, "config.toml").unwrap();
    let new = Edit::open(p, "config.toml").unwrap();
    let mut doc = new.document().unwrap();
    doc["refresh"]["interval"] = toml_edit::value("3h");
    new.save(&doc.to_string()).unwrap();
    assert!(matches!(old.save(""), Err(Error::Conflict)));
    assert!(edit_with(p, "config.toml", |file| fs::write(file, "bad")).is_err());
    assert!(edit_with(p, "config.toml", |_| Err(io::Error::other("cancelled"))).is_err());
    assert!(fs::read_to_string(&path).unwrap().contains("# preserve me"));
    assert_eq!(ConfigSet::load(p).unwrap().config.refresh.interval, "3h");
    assert!(Edit::open(p, "../config.toml").is_err());
    edit_with(p, "config.toml", |file| {
        fs::write(file, "[refresh]\ninterval='manual'")
    })
    .unwrap();
    assert_eq!(
        ConfigSet::load(p).unwrap().config.refresh.interval_ms(),
        None
    );
}

#[cfg(unix)]
#[test]
fn atomic_save_preserves_symlink() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let target = dir.path().join("dotsettings");
    let link = dir.path().join("config.toml");
    fs::write(&target, "").unwrap();
    symlink(&target, &link).unwrap();
    Edit::open(dir.path(), "config.toml")
        .unwrap()
        .save("schema_version=1")
        .unwrap();
    assert!(link.is_symlink());
    assert_eq!(fs::read_to_string(&target).unwrap(), "schema_version=1");
}

#[test]
fn guarded_sizes_and_provenance_follow_layers() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    fs::write(
        p.join("base.toml"),
        "[cache]\nmax_size='2MiB'\n[search]\ndebounce='150ms'\nhistory_limit=250",
    )
    .unwrap();
    fs::write(
        p.join("config.toml"),
        "extends='base.toml'\n[search]\ndebounce='250ms'\n[backup]\nmax_size='0B'",
    )
    .unwrap();
    let set = ConfigSet::load(p).unwrap();
    assert_eq!(set.config.cache.max_size_bytes().unwrap(), 2 * (1 << 20));
    assert_eq!(set.config.backup.max_size_bytes().unwrap(), Some(0));
    assert_eq!(set.config.search.debounce_ms().unwrap(), 250);
    assert_eq!(
        set.source_of("cache.max_size"),
        p.join("base.toml").to_string_lossy()
    );
    assert_eq!(
        set.source_of("search.debounce"),
        p.join("config.toml").to_string_lossy()
    );
    assert_eq!(
        set.source_of("search.history_limit"),
        p.join("base.toml").to_string_lossy()
    );
    assert_eq!(set.source_of("storage.retention"), "built-in defaults");
    assert!(serde_json::to_value(set).unwrap().get("sources").is_none());
    assert_eq!(Cache::default().max_size_bytes().unwrap(), 500 * (1 << 20));
    assert_eq!(Backup::default().max_size_bytes().unwrap(), None);
    assert!(size_bytes("18446744073709551615GiB").is_err());
    assert!(duration_ms("18446744073709551615w").is_err());
}

#[test]
fn bounds_aggregate_toml_family_and_rejects_non_regular_path() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let themes = p.join("themes");
    fs::create_dir(&themes).unwrap();
    fs::create_dir(themes.join("directory.toml")).unwrap();
    assert!(ConfigSet::load(p).is_err());
    fs::remove_dir(themes.join("directory.toml")).unwrap();
    let block = "#".repeat(MAX_FILE as usize);
    for i in 0..=4 {
        fs::write(themes.join(format!("t{i}.toml")), &block).unwrap();
    }
    let err = ConfigSet::load(p).unwrap_err().to_string();
    assert!(err.contains("16 MiB"));
}

#[test]
fn local_oauth_endpoints_and_strict_callback_are_validated() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let cfg = |endpoint: &str, redirect: &str| {
        format!(
            r#"[auth.test]
kind = "oauth2"
origins = ["http://127.0.0.1:9100"]
secret = "keyring:test"
client_id = "client"
token_url = "{endpoint}"
redirect_uri = "{redirect}"
"#
        )
    };
    fs::write(
        &file,
        cfg("http://[::1]:9100/token", "http://127.0.0.1:41184/callback"),
    )
    .unwrap();
    assert!(ConfigSet::load(dir.path()).is_ok());
    for (endpoint, redirect) in [
        (
            "http://oauth.example/token",
            "http://127.0.0.1:41184/callback",
        ),
        ("https://oauth.example/token", "http://127.0.0.1/callback"),
        ("https://oauth.example/token", "http://127.0.0.1:0/callback"),
        (
            "https://oauth.example/token",
            "http://localhost:41184/callback",
        ),
        (
            "https://oauth.example/token",
            "http://127.0.0.1:41184/callback?password=PRIVATE-KEY",
        ),
        (
            "https://PRIVATE-KEY@oauth.example/token",
            "http://127.0.0.1:41184/callback",
        ),
    ] {
        fs::write(&file, cfg(endpoint, redirect)).unwrap();
        assert!(
            !ConfigSet::load(dir.path())
                .unwrap_err()
                .to_string()
                .contains("PRIVATE-KEY")
        );
    }
}

#[test]
fn staged_save_failure_and_new_cross_file_conflict_do_not_replace() {
    let dir = tempdir().unwrap();
    let p = dir.path();
    let config_path = p.join("config.toml");
    let original = "# keep comments\n[refresh]\ninterval='2h'\n";
    fs::write(&config_path, original).unwrap();
    let candidate = "[refresh]\ninterval='3h'\n";
    let result = Edit::open(p, "config.toml")
        .unwrap()
        .save_before_commit(candidate, || {
            Err(io::Error::other("simulated failed write"))
        });
    assert!(matches!(result, Err(Error::Io(_))));
    assert_eq!(fs::read_to_string(&config_path).unwrap(), original);
    let rules = p.join("rules.toml");
    let result = Edit::open(p, "config.toml")
        .unwrap()
        .save_before_commit(candidate, || fs::write(&rules, "rules=[]"));
    assert!(matches!(result, Err(Error::Conflict)));
    assert_eq!(fs::read_to_string(&config_path).unwrap(), original);
    assert_eq!(fs::read_to_string(&rules).unwrap(), "rules=[]");
    assert_eq!(fs::read_dir(p).unwrap().count(), 2);
}

#[test]
fn opting_into_snapshot_history_and_view_state_is_explicit() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let defaults = ConfigSet::load(dir.path()).unwrap();
    assert!(!defaults.config.backup.include_history);
    assert!(!defaults.config.backup.include_ui_state);
    fs::write(
        &path,
        "[backup]\ninclude_history = true\ninclude_ui_state = true\n",
    )
    .unwrap();
    let set = ConfigSet::load(dir.path()).unwrap();
    assert!(set.config.backup.include_history);
    assert!(set.config.backup.include_ui_state);
    fs::write(&path, "[backup]\ninclude_history = 'yes'\n").unwrap();
    assert!(ConfigSet::load(dir.path()).is_err());
}

#[test]
fn staged_generation_retries_without_publishing_failed_application() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("config.toml");
    fs::write(&path, "[refresh]\ninterval='5m'").unwrap();
    let mut live = LiveConfig::open(temp.path());

    let base = Instant::now() - Duration::from_secs(2);
    live.checked_at = base;
    let tick = |live: &mut LiveConfig, ms| live.observe_at(base + Duration::from_millis(ms));
    let before = live.generation();
    fs::write(&path, "[refresh]\ninterval='10m'").unwrap();
    assert!(
        !tick(&mut live, 100).unwrap(),
        "the first sample only starts settling"
    );
    assert!(
        !tick(&mut live, 399).unwrap(),
        "the full settle interval is required"
    );
    assert!(!live.has_pending());
    assert!(tick(&mut live, 500).unwrap());
    assert_eq!(
        live.ready_candidate().unwrap().config.refresh.interval,
        "10m"
    );
    assert!(live.candidate_still_on_disk().unwrap());
    assert_eq!(live.current().config.refresh.interval, "5m");
    assert_eq!(live.generation(), before);

    for delay in [250, 500, 1_000, 2_000, 4_000, 4_000] {
        let lower = Instant::now() + Duration::from_millis(delay);
        let first = live.application_failed("synthetic failure".into());
        let upper = Instant::now() + Duration::from_millis(delay);
        assert_eq!(first, delay == 250, "identical failures are surfaced once");
        let pending = live.pending.as_ref().unwrap();
        assert!((lower..=upper).contains(&pending.retry_at));
    }
    assert_eq!(live.error(), Some("synthetic failure"));
    assert!(live.ready_candidate().is_none());
    assert!(!tick(&mut live, 660).unwrap(), "the files did not change");
    assert!(
        live.has_pending(),
        "unchanged files must not discard a failed attempt"
    );
    assert_eq!(live.generation(), before);

    // Advance the retry clock by making its recorded deadline elapsed, without
    // making the test sleep or modifying the input files a second time.
    live.pending.as_mut().unwrap().retry_at = base + Duration::from_millis(660);
    assert!(live.ready_candidate().is_some());
    assert!(live.activate_candidate());
    assert_eq!(live.current().config.refresh.interval, "10m");
    assert_eq!(live.generation(), before + 1);
    assert!(live.error().is_none() && !live.has_pending());
    assert!(
        !live.activate_candidate(),
        "a candidate cannot commit twice"
    );
}

#[test]
fn superseding_invalid_bundle_keeps_safety_holds_without_publishing() {
    let temp = tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let auth = "[auth.fixture]\nkind='bearer'\norigins=['https://fixture.invalid']\nsecret='env:FIXTURE_VALUE'\n";
    fs::write(&path, format!("{auth}store_content=true\n")).unwrap();
    let mut live = LiveConfig::open(temp.path());

    let base = Instant::now() - Duration::from_secs(4);
    live.checked_at = base;
    let tick = |live: &mut LiveConfig, ms| live.observe_at(base + Duration::from_millis(ms));
    let old = live.generation();
    let restrictive = format!("[general]\noffline=true\n{auth}store_content=false\n");
    fs::write(&path, &restrictive).unwrap();
    assert!(!tick(&mut live, 100).unwrap());
    assert!(tick(&mut live, 400).unwrap());
    assert!(live.network_held() && live.privacy_held() && live.needs_privacy_write());
    assert!(live.current().config.auth["fixture"].store_content);
    assert_eq!(live.generation(), old);
    assert!(live.candidate_still_on_disk().unwrap());
    live.application_failed("temporarily busy".into());

    // Another file invalidates the entire observed set before commit even
    // when the original candidate's config.toml has not changed.
    let rules = temp.path().join("rules.toml");
    fs::write(&rules, "rules=10").unwrap();
    assert!(!live.candidate_still_on_disk().unwrap());
    assert!(!tick(&mut live, 600).unwrap());
    assert!(tick(&mut live, 900).is_err());
    assert!(live.network_held() && live.privacy_held());
    assert!(!live.has_pending() && !live.activate_candidate());
    assert!(live.error().is_some());
    assert_eq!(live.generation(), old);
    assert!(live.current().config.auth["fixture"].store_content);
    assert!(!live.current().config.general.offline);

    fs::write(&rules, "rules=[]").unwrap();
    assert!(!tick(&mut live, 1000).unwrap());
    assert!(tick(&mut live, 1300).unwrap());
    assert!(live.candidate_still_on_disk().unwrap());
    assert!(live.needs_privacy_write());
    assert!(live.activate_candidate());
    assert!(!live.privacy_held() && !live.network_held());
    assert!(!live.current().config.auth["fixture"].store_content);
    assert!(live.current().config.general.offline);
    assert_eq!(live.generation(), old + 1);
}

#[test]
fn default_detail_format_is_explicit_only_when_set() {
    let dir = tempdir().unwrap();
    let key = "ui.datetime.article_detail";
    let implicit = ConfigSet::load(dir.path()).unwrap();
    assert!(!implicit.sources().contains_key(key));
    fs::write(
        dir.path().join("config.toml"),
        format!("{key}='{}'", implicit.config.ui.datetime.article_detail),
    )
    .unwrap();
    let explicit = ConfigSet::load(dir.path()).unwrap();
    assert!(explicit.sources().contains_key(key));
    assert_eq!(
        explicit.config.ui.datetime.article_detail,
        implicit.config.ui.datetime.article_detail
    );
}
