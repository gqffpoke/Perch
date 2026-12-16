//! Isolated profile and transport contract tests; no live desktop integration.
use perch_platform::{
    ProfileLock, available_space, ipc, open_url, open_with, read_secret, save_secret,
};
use std::{io, process::Command};
use tempfile::tempdir;

#[test]
fn exclusive_lock_releases_on_close() {
    let dir = tempdir().unwrap();
    let first = ProfileLock::try_acquire(dir.path()).unwrap().unwrap();
    assert!(ProfileLock::try_acquire(dir.path()).unwrap().is_none());
    drop(first);
    assert!(ProfileLock::try_acquire(dir.path()).unwrap().is_some());
}

#[test]
fn profile_owner_probe_never_creates_or_changes_the_lock_file() {
    let root = tempdir().unwrap();
    let data = root.path().join("test-profile");
    let lock_file = data.join("perch.lock");
    assert!(!ProfileLock::is_owned(&data).unwrap());
    assert!(!data.exists());
    std::fs::create_dir(&data).unwrap();
    assert!(!ProfileLock::is_owned(&data).unwrap());
    assert!(!lock_file.exists());
    let first = ProfileLock::try_acquire(&data).unwrap().unwrap();
    assert!(ProfileLock::is_owned(&data).unwrap());
    drop(first);
    std::fs::write(&lock_file, b"opaque sentinel").unwrap();
    assert!(!ProfileLock::is_owned(&data).unwrap());
    assert_eq!(std::fs::read(&lock_file).unwrap(), b"opaque sentinel");
}

#[test]
fn filesystem_space_reports_an_existing_unicode_directory_only() {
    let dir = tempdir().unwrap();
    let nested = dir.path().join("領域🪶");
    assert!(available_space(&nested).is_err());
    std::fs::create_dir(&nested).unwrap();
    assert!(available_space(&nested).is_ok());
    let file = nested.join("not-a-directory");
    std::fs::write(&file, b"x").unwrap();
    assert!(available_space(&file).is_err());
}

#[test]
fn absent_service_does_not_fall_back() {
    let dir = tempdir().unwrap();
    assert!(ipc::request(dir.path(), "list").is_err());
}

#[test]
fn separate_process_same_profile_and_clean_shutdown() {
    let dir = tempdir().unwrap();
    let _lock = ProfileLock::try_acquire(dir.path()).unwrap().unwrap();
    let server = ipc::serve(dir.path(), |request| format!("seen: {request}")).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "profile_child"])
        .env("PERCH_TEST_RPC_CLIENT", dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        ipc::request(dir.path(), "再送しない").unwrap(),
        "seen: 再送しない"
    );
    drop(server);
    assert!(ipc::request(dir.path(), "closed").is_err());
}

#[test]
fn profile_child() {
    if let Some(path) = std::env::var_os("PERCH_TEST_RPC_CLIENT") {
        let dir = std::path::Path::new(&path);
        assert!(ProfileLock::try_acquire(dir).unwrap().is_none());
        assert_eq!(
            ipc::request(dir, "日本語\nlines").unwrap(),
            "seen: 日本語\nlines"
        );
    }
}

#[test]
fn oversized_request_does_not_reach_handler() {
    let dir = tempdir().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let _server = ipc::serve(dir.path(), move |msg| {
        tx.send(()).unwrap();
        msg
    })
    .unwrap();
    let err = ipc::request(dir.path(), &"x".repeat(1024 * 1024 + 1)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(rx.try_recv().is_err());
    assert_eq!(ipc::request(dir.path(), "ok").unwrap(), "ok");
}

#[test]
fn credential_references_do_not_fall_back_to_plaintext() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("dummy-mount");
    std::fs::write(&file, b"demo-secret\r\n").unwrap();
    let reference = format!("file:{}", file.display());
    assert_eq!(read_secret(&reference).unwrap(), "demo-secret");
    assert!(save_secret(&reference, "new-secret").is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"demo-secret\r\n");
    assert!(read_secret("env:").is_err());
    let failure = read_secret("plain:do-not-print").unwrap_err();
    assert!(!format!("{failure:?}").contains("do-not-print"));
    assert!(read_secret("env:PERCH_TEST_ABSENT_CREDENTIAL_087D50").is_err());
}

#[test]
fn browser_rejects_non_web_and_command_interpreters_without_launching() {
    for url in [
        "file:///tmp/somewhere",
        "javascript:alert(1)",
        "data:text/html,hi",
        "https://secret@example.org/",
        "https://host/\nx",
    ] {
        assert_eq!(
            open_url(url).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
    for exe in ["cmd.exe", "/bin/bash", "app.bat", "powershell.exe"] {
        assert_eq!(
            open_with(exe, &[], "https://example.org/")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}

#[cfg(not(feature = "desktop-notifications"))]
#[test]
fn disabled_notifications_are_explicitly_unavailable() {
    assert_eq!(
        perch_platform::notify("test", "body").unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}

#[cfg(not(feature = "system-keyring"))]
#[test]
fn disabled_keyring_is_not_a_mock() {
    assert_eq!(
        read_secret("keyring:test").unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(
        save_secret("keyring:test", "dummy").unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
}

#[test]
fn graceful_shutdown_drains_accepted_requests() {
    let dir = tempdir().unwrap();
    let (started, accepted) = std::sync::mpsc::channel();
    let (resume, gate) = std::sync::mpsc::channel();
    let gate = std::sync::Mutex::new(gate);
    let server = ipc::serve(dir.path(), move |text| {
        started.send(()).unwrap();
        gate.lock().unwrap().recv().unwrap();
        text
    })
    .unwrap();
    std::thread::scope(|threads| {
        let req = threads.spawn(|| ipc::request(dir.path(), "queued"));
        accepted
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        let close = threads.spawn(move || drop(server));
        std::thread::sleep(std::time::Duration::from_millis(30));
        resume.send(()).unwrap();
        assert_eq!(req.join().unwrap().unwrap(), "queued");
        close.join().unwrap();
    });
}
