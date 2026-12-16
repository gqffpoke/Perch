use std::io::{self, ErrorKind};
use std::process::{Command, Stdio};
use url::Url;

fn validated_url(url: &str) -> io::Result<Url> {
    let parsed = Url::parse(url).map_err(|_| ErrorKind::InvalidInput)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || url.chars().any(char::is_control)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "not a browser-safe web URL",
        ));
    }
    Ok(parsed)
}

/// Ask the system browser to open an HTTP(S) URL with no embedded credentials.
/// Success indicates dispatch, not successful page loading.
///
/// # Errors
/// Returns an error on unsupported schemes or browser dispatch failure.
pub fn open_url(url: &str) -> io::Result<()> {
    webbrowser::open(validated_url(url)?.as_str())
        .map_err(|_| io::Error::other("could not open the browser"))
}

/// Launch a configured executable, substituting `{url}` per argument without a shell.
/// Append the URL if no placeholder was supplied.
///
/// # Errors
/// Returns an error on bad URLs, unsupported launcher scripts or launch failure.
pub fn open_with(program: &str, args: &[String], url: &str) -> io::Result<()> {
    let url = validated_url(url)?;
    let executable = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if executable.is_empty()
        || executable.ends_with(".cmd")
        || executable.ends_with(".bat")
        || matches!(
            executable.trim_end_matches(".exe"),
            "cmd" | "pwsh" | "powershell" | "sh" | "bash" | "zsh" | "fish"
        )
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "a browser executable is required",
        ));
    }
    let mut command = Command::new(program);
    command.args(args.iter().map(|a| a.replace("{url}", url.as_str())));
    if !args.iter().any(|a| a.contains("{url}")) {
        command.arg(url.as_str());
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| io::Error::other("could not launch the configured browser"))?;
    std::thread::Builder::new()
        .name("perch-browser".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// Copy text using the platform clipboard. A Linux clipboard owner is kept
/// alive while the application runs.
///
/// # Errors
/// Returns a local error if clipboard integration is unavailable or busy.
pub fn copy(text: &str) -> io::Result<()> {
    static CLIPBOARD: std::sync::Mutex<Option<arboard::Clipboard>> = std::sync::Mutex::new(None);
    let mut clipboard = CLIPBOARD
        .lock()
        .map_err(|_| io::Error::other("clipboard unavailable"))?;
    if clipboard.is_none() {
        *clipboard =
            Some(arboard::Clipboard::new().map_err(|_| io::Error::other("clipboard unavailable"))?);
    }
    if let Some(clipboard) = clipboard.as_mut() {
        clipboard
            .set_text(text)
            .map_err(|_| io::Error::other("copy failed"))
    } else {
        Err(ErrorKind::Unsupported.into())
    }
}

/// Show a notification after the application's opt-in and suppression checks.
///
/// # Errors
/// Returns an error when the desktop or feature is unavailable.
pub fn notify(title: &str, body: &str) -> io::Result<()> {
    #[cfg(feature = "desktop-notifications")]
    {
        notification(title, body)
            .show()
            .map_err(|_| io::Error::other("desktop notifications unavailable"))?;
        Ok(())
    }
    #[cfg(not(feature = "desktop-notifications"))]
    {
        let _ = (title, body);
        Err(ErrorKind::Unsupported.into())
    }
}

#[cfg(feature = "desktop-notifications")]
fn notification(title: &str, body: &str) -> notify_rust::Notification {
    // Treat feed-supplied strings as text, never desktop notification markup.
    let safe = |s: &str| {
        let text = s
            .chars()
            .filter(|c| !c.is_control())
            .take(512)
            .collect::<String>();
        #[cfg(unix)]
        return text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        // WinRT's XML template binds this as node text already.
        #[cfg(not(unix))]
        text
    };
    let mut notification = notify_rust::Notification::new();
    notification
        .appname("Perch")
        .summary(&safe(title))
        .body(&safe(body))
        .timeout(10_000);
    notification
}

/// Show a notification with a callback for default activation or Open.
/// The callback must queue changes on the application owner and mark an
/// article read only after browser dispatch succeeds.
///
/// # Errors
/// Returns an error if unavailable or too many callbacks are outstanding.
pub fn notify_with_click(
    title: &str,
    body: &str,
    on_click: impl FnOnce() + Send + 'static,
) -> io::Result<()> {
    #[cfg(feature = "desktop-notifications")]
    {
        use notify_rust::NotificationResponse;
        static LIMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);
        let permit = LIMIT.try_acquire().map_err(|_| ErrorKind::WouldBlock)?;
        let handle = notification(title, body)
            .action("open", "Open")
            .show()
            .map_err(|_| io::Error::other("desktop notifications unavailable"))?;
        std::thread::Builder::new()
            .name("perch-notification".into())
            .spawn(move || {
                let _permit = permit;
                let callback = move |response: &NotificationResponse| {
                    let open = matches!(
                        response,
                        NotificationResponse::Action(id) if id == "open" || id == "default"
                    );
                    if response.is_default_action() || open {
                        on_click();
                    }
                };
                #[cfg(target_os = "linux")]
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                {
                    // Some daemons omit a dismissal signal. Release our slot
                    // rather than wait forever on a notification no longer shown.
                    runtime.block_on(async {
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(120),
                            handle.wait_for_action_async(callback),
                        )
                        .await;
                    });
                }
                #[cfg(not(target_os = "linux"))]
                let _ = handle.wait_for_response(callback);
            })?;
        Ok(())
    }
    #[cfg(not(feature = "desktop-notifications"))]
    {
        let _ = (title, body, on_click);
        Err(ErrorKind::Unsupported.into())
    }
}
