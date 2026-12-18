//! Opt-in Linux native D-Bus probe. Never connects to the user's desktop.
//! Run with nextest --run-ignored ignored-only for this test binary. Requires
//! dbus-run-session, gdbus and Python GObject. Optionally provide an absolute
//! path to gnome-keyring-daemon via PERCH_TEST_KEYRING_BIN (and dependency
//! library path via PERCH_TEST_KEYRING_LIB for an unpacked package).
#![cfg(all(
    target_os = "linux",
    feature = "desktop-notifications",
    feature = "system-keyring"
))]

use perch_platform::{copy, notify, notify_with_click, read_secret, save_secret};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn check_owner(name: &str) -> bool {
    let result = Command::new("/usr/bin/gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.NameHasOwner",
            name,
        ])
        .output()
        .unwrap();
    result.status.success() && result.stdout.starts_with(b"(true,")
}

fn private_session() {
    assert!(std::env::var("DISPLAY").is_err() && std::env::var("WAYLAND_DISPLAY").is_err());
    let home = std::env::var_os("HOME").unwrap();
    let home = std::path::Path::new(&home);
    assert!(home.join("private-desktop-test").is_file());
    assert!(
        std::env::var("DBUS_SESSION_BUS_ADDRESS")
            .unwrap()
            .starts_with("unix:")
    );
    assert!(!check_owner("org.freedesktop.Notifications"));
    assert!(!check_owner("org.freedesktop.secrets"));
    assert!(copy("synthetic text").is_err());
    assert!(notify("no service", "synthetic").is_err());
    assert!(read_secret("keyring:missing-fixture-item").is_err());

    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/notification_service.py");
    let mut mock = Fixture(
        Command::new("/usr/bin/python3")
            .arg(source)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut ready = String::new();
    BufReader::new(mock.0.stdout.take().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready.trim(), "READY");
    assert!(check_owner("org.freedesktop.Notifications"));
    let (click, clicked) = mpsc::channel();
    notify_with_click("<dummy>", "synthetic", move || click.send(()).unwrap()).unwrap();
    clicked.recv_timeout(Duration::from_secs(4)).unwrap();
    let (closed, accidentally_clicked) = mpsc::channel();
    notify_with_click("close", "synthetic", move || closed.send(()).unwrap()).unwrap();
    assert_eq!(
        accidentally_clicked.recv_timeout(Duration::from_secs(4)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );

    if let Some(binary) = std::env::var_os("PERCH_TEST_KEYRING_BIN") {
        let mut command = Command::new(binary);
        command
            .args([
                "--foreground",
                "--unlock",
                "--components=secrets",
                "--control-directory",
            ])
            .arg(home.join("keyring-socket"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        if let Some(lib) = std::env::var_os("PERCH_TEST_KEYRING_LIB") {
            command.env("LD_LIBRARY_PATH", lib);
        }
        let mut keyring = Fixture(command.spawn().unwrap());
        keyring
            .0
            .stdin
            .take()
            .unwrap()
            .write_all(b"synthetic-session-password")
            .unwrap();
        for _ in 0..100 {
            if check_owner("org.freedesktop.secrets") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(check_owner("org.freedesktop.secrets"));
        let reference = "keyring:private-perch-probe";
        assert!(read_secret(reference).is_err());
        save_secret(reference, "synthetic-secret-one").unwrap();
        assert_eq!(read_secret(reference).unwrap(), "synthetic-secret-one");
        save_secret(reference, "synthetic-secret-rotated").unwrap();
        assert_eq!(read_secret(reference).unwrap(), "synthetic-secret-rotated");
        let store: std::sync::Arc<keyring_core::CredentialStore> =
            zbus_secret_service_keyring_store::Store::new().unwrap();
        keyring_core::Entry::new_in_store(&store, "Perch", "private-perch-probe")
            .unwrap()
            .delete_credential()
            .unwrap();
        assert!(read_secret(reference).is_err());
        println!("Private Secret Service create, read, rotate and delete verified.");
    } else {
        println!("Secret Service provider not requested; only absent-provider behavior checked.");
    }
}

#[test]
#[ignore = "requires a private D-Bus session and a GIO test service"]
fn isolated_desktop_on_private_bus() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["data", "config", "runtime", "keyring-socket"] {
        let folder = path.join(name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::write(path.join("private-desktop-test"), b"synthetic fixture").unwrap();
    let mut command = Command::new("/usr/bin/dbus-run-session");
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", path)
        .env("XDG_DATA_HOME", path.join("data"))
        .env("XDG_CONFIG_HOME", path.join("config"))
        .env("XDG_RUNTIME_DIR", path.join("runtime"))
        .env(
            "DBUS_SYSTEM_BUS_ADDRESS",
            format!("unix:path={}", path.join("no-system-bus").display()),
        )
        .arg("--")
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "private_bus_child", "--ignored", "--nocapture"]);
    for name in ["PERCH_TEST_KEYRING_BIN", "PERCH_TEST_KEYRING_LIB"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    assert!(command.status().unwrap().success());
}

#[test]
#[ignore = "internal child of isolated_desktop_on_private_bus"]
fn private_bus_child() {
    if !std::env::var_os("HOME").is_some_and(|home| {
        std::path::Path::new(&home)
            .join("private-desktop-test")
            .is_file()
    }) {
        return;
    }
    private_session();
}
