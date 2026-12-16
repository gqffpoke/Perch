use super::*;

fn synthetic_backup_profile() -> Result<(tempfile::TempDir, Engine, ConfigSet)> {
    let temp = tempfile::tempdir()?;
    let paths = Paths::resolve(&config::Options {
        config_dir: Some(temp.path().join("config")),
        data_dir: Some(temp.path().join("data")),
        ..Default::default()
    })?;
    fs::create_dir_all(&paths.config)?;
    fs::write(
        paths.config.join("config.toml"),
        "[general]\noffline=true\n[ui.datetime]\ntimezone=\"UTC\"\n[backup]\ndaily=true\n",
    )?;
    let engine = Engine::new(paths.clone(), false)?;
    engine.ensure_database()?;
    engine.write(|db| {
        db.add_feed(&Feed {
            url: "https://backup-fixture.invalid/public-feed".into(),
            ..Feed::default()
        })?;
        Ok(())
    })?;
    Ok((temp, engine, ConfigSet::load(&paths.config)?))
}

#[test]
fn automatic_backup_rotates_real_generations_and_keeps_latest_over_capacity() -> Result<()> {
    let (_temp, engine, mut settings) = synthetic_backup_profile()?;
    engine.daily_backups(&settings)?;

    let dir = engine.paths.backups.join("automatic");
    let today = profile_date("UTC");
    let current = dir.join(format!("auto-{today}.db"));
    let latest_bytes = fs::read(&current)?;
    let first_old = dir.join(format!("auto-{}.db", today - chrono::Days::new(1)));
    let last_old = dir.join(format!("auto-{}.db", today - chrono::Days::new(2)));
    let future = dir.join(format!("auto-{}.db", today + chrono::Days::new(2)));
    let unrelated = dir.join("auto-unrelated.db");
    let manual = engine.paths.backups.join("manual.db");
    let migration = engine.paths.data.join("perch.db.before-v4.db");
    for file in [
        &first_old, &last_old, &future, &unrelated, &manual, &migration,
    ] {
        fs::copy(&current, file)?;
    }

    // Repeated maintenance on the same day does not replace that day's snapshot.
    // The oldest legitimate generation is removed, not surrounding data files.
    settings.config.backup.generations = 2;
    engine.daily_backups(&settings)?;
    assert_eq!(fs::read(&current)?, latest_bytes);
    assert_eq!(fs::read(&first_old)?, latest_bytes);
    assert!(!last_old.try_exists()?);

    // A capacity smaller than a single valid backup retains the latest one.
    settings.config.backup.generations = 100;
    settings.config.backup.max_size = "1B".into();
    engine.daily_backups(&settings)?;
    assert_eq!(fs::read(&current)?, latest_bytes);
    assert!(!first_old.try_exists()?);
    for file in [&future, &unrelated, &manual, &migration] {
        assert_eq!(fs::read(file)?, latest_bytes);
    }
    let db = Store::reader(&current)?;
    db.check()?;
    assert_eq!(
        db.feeds()?[0].url,
        "https://backup-fixture.invalid/public-feed"
    );
    Ok(())
}

#[test]
fn corrupt_today_does_not_rotate_the_previous_valid_automatic_backup() -> Result<()> {
    let (_temp, engine, mut settings) = synthetic_backup_profile()?;
    engine.daily_backups(&settings)?;
    let dir = engine.paths.backups.join("automatic");
    let today = profile_date("UTC");
    let corrupt = dir.join(format!("auto-{today}.db"));
    let previous = dir.join(format!("auto-{}.db", today - chrono::Days::new(1)));
    fs::copy(&corrupt, &previous)?;
    let old_bytes = fs::read(&previous)?;
    fs::write(&corrupt, "synthetic invalid SQLite")?;

    settings.config.backup.generations = 1;
    settings.config.backup.max_size = "1B".into();
    assert!(engine.daily_backups(&settings).is_err());
    assert_eq!(fs::read(&previous)?, old_bytes);
    assert_eq!(fs::read(&corrupt)?, b"synthetic invalid SQLite");
    Store::reader(&previous)?.check()?;
    Ok(())
}

#[test]
fn invalid_or_inactive_config_cannot_publish_or_rotate_restorable_backups() -> Result<()> {
    let (temp, engine, mut settings) = synthetic_backup_profile()?;
    engine.daily_backups(&settings)?;
    let dir = engine.paths.backups.join("automatic");
    let today = profile_date("UTC");
    let current = dir.join(format!("auto-{today}.db"));
    let previous = dir.join(format!("auto-{}.db", today - chrono::Days::new(1)));
    let previous_bytes = fs::read(&current)?;
    fs::rename(&current, &previous)?;
    let file = engine.paths.config.join("config.toml");
    let original = fs::read_to_string(&file)?;
    settings.config.backup.generations = 1;
    let manual = temp.path().join("manual.db");

    for (edit, diagnostic) in [
        ("\n[refresh]\ninterval='1ns'\n", "invalid"),
        ("\n[refresh]\ninterval='30m'\n", "active"),
    ] {
        fs::write(&file, format!("{original}{edit}"))?;
        let error = engine
            .backup_snapshot(&manual, storage::ProfileBackupOptions::default(), None)
            .unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error:#}");
        assert!(!manual.exists());
        assert!(engine.daily_backups(&settings).is_err());
        assert!(!current.exists());
        assert_eq!(fs::read(&previous)?, previous_bytes);
    }

    // A prior release could publish a structurally sound but unrecoverable
    // archive. It must not displace the preceding valid generation.
    fs::write(&file, format!("{original}\n[refresh]\ninterval='1ns'\n"))?;
    Store::reader(&engine.paths.db)?.backup_profile(&current, &engine.paths.config)?;
    Store::reader(&current)?.check()?;
    assert!(engine.daily_backups(&settings).is_err());
    assert!(current.is_file(), "leave suspect artifacts for inspection");
    assert_eq!(fs::read(&previous)?, previous_bytes);

    fs::write(&file, original)?;
    engine.backup_snapshot(&manual, storage::ProfileBackupOptions::default(), None)?;
    let recovered = Store::open(temp.path().join("recovered.db"))?;
    recovered.restore_profile_checked(
        &manual,
        temp.path().join("recovered-config"),
        Engine::validate_archived_settings,
    )?;
    recovered.check()?;
    Ok(())
}
