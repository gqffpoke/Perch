use std::{
    io::{BufRead, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};

use super::*;

impl Engine {
    pub(super) fn authorize(&self, id: &str, device: bool, non_interactive: bool) -> Result<()> {
        let privacy_epoch = self.privacy_epoch();
        self.authorize_with(
            id,
            device,
            non_interactive,
            |url| self.open_web(url, privacy_epoch),
            |reference, value| {
                perch_platform::save_secret(reference, value)
                    .map_err(|_| fail(6, "Could not save OAuth tokens in the OS keyring."))
            },
        )
    }

    fn authorize_with(
        &self,
        id: &str,
        device: bool,
        non_interactive: bool,
        open_browser: impl FnOnce(&str) -> Result<()>,
        save_token: impl FnOnce(&str, &str) -> Result<()>,
    ) -> Result<()> {
        if non_interactive {
            return Err(fail(
                2,
                "OAuth authorization requires an interactive terminal.",
            ));
        }
        if self.read_only || self.in_recovery() {
            return Err(fail(
                3,
                "OAuth is unavailable in read-only or recovery mode.",
            ));
        }
        let set = {
            let live = lock(&self.live);
            if live.current().config.general.offline {
                return Err(fail(5, "Offline mode is enabled."));
            }
            if live.network_held() {
                return Err(fail(
                    6,
                    "Network changes are pending; try OAuth again after applying settings.",
                ));
            }
            live.current().clone()
        };
        let profile = set
            .config
            .auth
            .get(id)
            .filter(|auth| auth.kind == "oauth2")
            .ok_or_else(|| fail(3, "Unknown OAuth authentication profile."))?;
        if !cfg!(feature = "system-keyring") || !profile.secret.starts_with("keyring:") {
            return Err(fail(
                6,
                "Interactive OAuth authorization requires an OS keyring destination.",
            ));
        }
        let client_id = profile
            .client_id
            .as_deref()
            .ok_or_else(|| fail(3, "Missing OAuth client_id."))?;
        let token_url = profile
            .token_url
            .as_deref()
            .ok_or_else(|| fail(3, "Missing OAuth token_url."))?;
        self.check_authorization_policy(id, profile)?;
        self.allow_work(Work::Fetch)?;
        let network = &set.config.network;
        let proxy = match network.proxy.mode.as_str() {
            "off" => Some("off".into()),
            "manual" => network.proxy.url.clone(),
            _ => None,
        };
        let transport = fetch::Options {
            proxy,
            ca_file: network.tls.ca_file.clone(),
            user_agent: network.user_agent.clone(),
            connect_timeout: Duration::from_millis(
                config::duration_ms(&network.connect_timeout).unwrap_or(10_000) as u64,
            ),
            timeout: Duration::from_millis(
                config::duration_ms(&network.timeout).unwrap_or(30_000) as u64
            ),
            ..fetch::Options::default()
        };
        let client = fetch::oauth::Client::with_transport(client_id, token_url, &transport)?;
        let token = if device {
            let server = profile
                .device_url
                .as_deref()
                .ok_or_else(|| fail(3, "Missing OAuth device_url."))?;
            let flow = self
                .runtime
                .block_on(client.begin_device(server, &profile.scopes))?;
            eprintln!(
                "In your browser, open {} and enter {}.",
                flow.verification_uri, flow.user_code
            );
            self.check_authorization_policy(id, profile)?;
            match self
                .runtime
                .block_on(client.finish_device_with_policy(flow, || {
                    self.check_authorization_policy(id, profile).is_ok()
                })) {
                Ok(token) => token,
                Err(error) => {
                    self.check_authorization_policy(id, profile)?;
                    return Err(error.into());
                }
            }
        } else {
            let server = profile
                .authorization_url
                .as_deref()
                .ok_or_else(|| fail(3, "Missing OAuth authorization_url."))?;
            let redirect = profile
                .redirect_uri
                .as_deref()
                .ok_or_else(|| fail(3, "Missing OAuth redirect_uri."))?;
            let callback =
                url::Url::parse(redirect).map_err(|_| fail(3, "Invalid OAuth redirect_uri."))?;
            // Restrict the callback server to the explicitly configured loopback IP.
            if callback.scheme() != "http"
                || callback.host_str() != Some("127.0.0.1")
                || callback.query().is_some()
                || callback.fragment().is_some()
            {
                return Err(fail(
                    3,
                    "Use a loopback redirect such as http://127.0.0.1:41184/callback.",
                ));
            }
            let port = callback
                .port()
                .ok_or_else(|| fail(3, "The OAuth loopback redirect must specify a TCP port."))?;
            let listener = TcpListener::bind(("127.0.0.1", port))
                .context("Could not bind the local OAuth callback port.")?;
            listener.set_nonblocking(true)?;
            let flow = client.begin_code(server, redirect, &profile.scopes)?;
            open_browser(&flow.url)?;
            eprintln!(
                "Complete authorization in the browser. Perch is waiting for the local redirect."
            );
            let input = wait_callback(&listener, &callback)?;
            self.check_authorization_policy(id, profile)?;
            self.runtime.block_on(client.finish_code(flow, &input))?
        };
        let value =
            serde_json::to_string(&token).map_err(|_| fail(6, "Could not encode OAuth tokens."))?;
        {
            let live = lock(&self.live);
            self.verify_authorization_policy(&live, id, profile)?;
            save_token(&profile.secret, &value)?;
        }
        Ok(())
    }

    fn check_authorization_policy(&self, id: &str, profile: &config::Auth) -> Result<()> {
        self.verify_authorization_policy(&lock(&self.live), id, profile)
    }

    fn verify_authorization_policy(
        &self,
        live: &LiveConfig,
        id: &str,
        profile: &config::Auth,
    ) -> Result<()> {
        let changed = || {
            fail(
                6,
                "Authentication policy changed; the returned OAuth tokens were not stored.",
            )
        };
        let expected = serde_json::to_value(profile)?;
        let current = live.current();
        // A standalone auth command has no TUI poll loop. Observe restrictive
        // edits to its policy without applying any DB side effects across the
        // interactive reader's profile ownership.
        let disk = ConfigSet::load(&self.paths.config).map_err(|_| changed())?;
        if current.config.general.offline || disk.config.general.offline {
            return Err(fail(5, "Offline mode is enabled."));
        }
        if live.network_held()
            || live.is_recovery()
            || serde_json::to_value(current.config.auth.get(id))? != expected
            || serde_json::to_value(disk.config.auth.get(id))? != expected
        {
            return Err(changed());
        }
        Ok(())
    }
}

fn wait_callback(listener: &TcpListener, callback: &url::Url) -> Result<String> {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(180) {
        let (mut stream, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            Err(err) => return Err(err.into()),
        };
        // Winsock can transfer the listener's nonblocking flag to a new
        // connection. Read the browser's bounded response using the timeout.
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(1)))?;
        let expected = listener.local_addr()?;
        let mut request = String::new();
        let mut host = String::new();
        let mut lines = std::io::BufReader::new(&mut stream).take(16_384);
        if lines.read_line(&mut request).unwrap_or(0) == 0 {
            continue;
        }
        loop {
            let mut line = String::new();
            if lines.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("host")
            {
                host = value.trim().into();
            }
        }
        let mut parts = request.split_ascii_whitespace();
        if parts.next() == Some("GET")
            && host == expected.to_string()
            && let Some(target) = parts
                .next()
                .filter(|s| s.starts_with('/') && !s.starts_with("//"))
            && let Ok(candidate) = callback.join(target)
            && candidate.path() == callback.path()
            && candidate.origin() == callback.origin()
            && candidate.query().is_some()
        {
            let text = "Authorization response received. Return to Perch to see the result.";
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
            return Ok(candidate.to_string());
        }
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    Err(fail(
        6,
        "Timed out waiting for the OAuth redirect. Try again.",
    ))
}

#[cfg(all(test, feature = "system-keyring"))]
mod tests {
    use super::*;
    use std::{
        net::{SocketAddr, TcpStream},
        sync::mpsc,
    };

    fn fixture_config(
        root: &std::path::Path,
        provider: SocketAddr,
        callback: SocketAddr,
    ) -> Result<Engine> {
        let data = root.join("data");
        let config = root.join("config");
        fs::create_dir_all(&config)?;
        fs::write(
            config.join("config.toml"),
            format!(
                r#"
[auth.fixture]
kind = "oauth2"
origins = ["http://{provider}"]
secret = "keyring:perch-oauth-fixture"
client_id = "synthetic-client"
authorization_url = "http://{provider}/authorize"
token_url = "http://{provider}/token"
device_url = "http://{provider}/device"
redirect_uri = "http://{callback}/callback"
scopes = ["read"]
[network.proxy]
mode = "off"
"#
            ),
        )?;
        Engine::new(
            Paths {
                profile: "default".into(),
                config,
                db: data.join("perch.db"),
                cache: data.join("cache"),
                state: data.join("state"),
                logs: data.join("logs"),
                backups: data.join("backups"),
                data,
            },
            false,
        )
    }

    fn http_expect(listener: &TcpListener, endpoint: &str, expects: &[&str], response: &str) {
        http_reply(listener, endpoint, expects, 200, response);
    }

    fn http_reply(
        listener: &TcpListener,
        endpoint: &str,
        expects: &[&str],
        status: u16,
        response: &str,
    ) {
        let started = Instant::now();
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        started.elapsed() < Duration::from_secs(8),
                        "{endpoint} was not called"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0; 1024];
        loop {
            let n = stream.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            bytes.extend_from_slice(&buf[..n]);
            assert!(bytes.len() <= 8192);
            if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let header = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let len = header
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length: "))
                    .map_or(0, |n| n.parse::<usize>().unwrap());
                if bytes.len() >= end + 4 + len {
                    break;
                }
            }
        }
        let request = String::from_utf8(bytes).unwrap();
        assert!(
            request.starts_with(&format!("POST {endpoint} ")),
            "{request}"
        );
        assert!(
            expects.iter().all(|text| request.contains(text)),
            "{request}"
        );
        write!(
            stream,
            "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{response}",
            response.len()
        ).unwrap();
    }

    #[test]
    fn app_device_and_browser_oauth_reach_only_the_synthetic_store() -> Result<()> {
        const TOKEN: &str = r#"{"access_token":"synthetic-access","refresh_token":"synthetic-refresh","token_type":"Bearer"}"#;
        for device in [true, false] {
            let provider = TcpListener::bind("127.0.0.1:0")?;
            let address = provider.local_addr()?;
            provider.set_nonblocking(true)?;
            let port_reservation = TcpListener::bind("127.0.0.1:0")?;
            let callback = port_reservation.local_addr()?;
            drop(port_reservation);
            let temp = tempfile::tempdir()?;
            let engine = fixture_config(temp.path(), address, callback)?;
            let provider = thread::spawn(move || {
                if device {
                    http_expect(
                        &provider,
                        "/device",
                        &["client_id=synthetic-client", "scope=read"],
                        &format!(
                            r#"{{"device_code":"fixture-device","user_code":"TEST","verification_uri":"http://{address}/visit","expires_in":6,"interval":1}}"#
                        ),
                    );
                    http_expect(
                        &provider,
                        "/token",
                        &["device_code=fixture-device", "client_id=synthetic-client"],
                        TOKEN,
                    );
                } else {
                    http_expect(
                        &provider,
                        "/token",
                        &[
                            "code=synthetic-callback",
                            "code_verifier=",
                            "client_id=synthetic-client",
                        ],
                        TOKEN,
                    );
                }
            });
            let (sender, receipts) = mpsc::channel();
            let mut browser = None;
            let expected_callback = callback;
            engine.authorize_with(
                "fixture", device, false,
                |url| {
                    assert!(!device);
                    let url = url::Url::parse(url)?;
                    assert_eq!(url.path(), "/authorize");
                    let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
                    browser = Some(thread::spawn(move || {
                        let mut stream = TcpStream::connect(expected_callback).unwrap();
                        // Exercise the accepted socket timeout: the payload
                        // does not arrive together with the connection.
                        thread::sleep(Duration::from_millis(90));
                        write!(stream, "GET /callback?state={state}&code=synthetic-callback HTTP/1.1\r\nHost: {expected_callback}\r\nConnection: close\r\n\r\n").unwrap();
                        let mut reply = String::new();
                        stream.read_to_string(&mut reply).unwrap();
                        assert!(reply.starts_with("HTTP/1.1 200 OK"));
                    }));
                    Ok(())
                },
                move |reference, value| {
                    assert_eq!(reference, "keyring:perch-oauth-fixture");
                    let token: serde_json::Value = serde_json::from_str(value)?;
                    sender.send(token)?;
                    Ok(())
                }
            )?;
            let result = receipts.recv_timeout(Duration::from_secs(2))?;
            assert_eq!(result["access_token"], "synthetic-access");
            assert_eq!(result["refresh_token"], "synthetic-refresh");
            if let Some(browser) = browser {
                browser.join().unwrap();
            }
            provider.join().unwrap();
        }
        Ok(())
    }

    #[test]
    fn browser_auth_rechecks_disk_policy_before_exchange() -> Result<()> {
        let provider = TcpListener::bind("127.0.0.1:0")?;
        provider.set_nonblocking(true)?;
        let reserved = TcpListener::bind("127.0.0.1:0")?;
        let callback = reserved.local_addr()?;
        drop(reserved);
        let temp = tempfile::tempdir()?;
        let engine = fixture_config(temp.path(), provider.local_addr()?, callback)?;
        let mut response = None;
        let error = engine.authorize_with(
            "fixture", false, false,
            |url| {
                let state = url::Url::parse(url)?.query_pairs()
                    .find(|(key, _)| key == "state").unwrap().1.into_owned();
                fs::write(engine.paths.config.join("config.toml"), "[general]\noffline=true\n")?;
                response = Some(thread::spawn(move || {
                    let mut socket = TcpStream::connect(callback).unwrap();
                    write!(socket, "GET /callback?state={state}&code=not-exchanged HTTP/1.1\r\nHost: {callback}\r\nConnection: close\r\n\r\n").unwrap();
                    let mut reply = String::new();
                    socket.read_to_string(&mut reply).unwrap();
                    assert!(reply.starts_with("HTTP/1.1 200 OK"));
                }));
                Ok(())
            },
            |_, _| panic!("no tokens may be saved after offline edit"),
        ).unwrap_err();
        assert_eq!(error_code(&error), 5);
        response.unwrap().join().unwrap();
        assert!(
            provider
                .accept()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        );
        Ok(())
    }

    #[test]
    fn device_auth_stops_retrying_when_the_configured_policy_changes() -> Result<()> {
        let provider = TcpListener::bind("127.0.0.1:0")?;
        let address = provider.local_addr()?;
        provider.set_nonblocking(true)?;
        let temp = tempfile::tempdir()?;
        let engine = fixture_config(temp.path(), address, "127.0.0.1:11".parse()?)?;
        let path = engine.paths.config.join("config.toml");
        let daemon = thread::spawn(move || {
            http_expect(
                &provider,
                "/device",
                &["client_id=synthetic-client"],
                &format!(
                    r#"{{"device_code":"fixture-device","user_code":"TEST","verification_uri":"http://{address}/visit","expires_in":6,"interval":1}}"#
                ),
            );
            http_reply(
                &provider,
                "/token",
                &["device_code=fixture-device"],
                400,
                r#"{"error":"authorization_pending"}"#,
            );
            fs::write(path, "[general]\noffline=true\n").unwrap();
            provider
        });
        let error = engine
            .authorize_with(
                "fixture",
                true,
                false,
                |_| panic!("device mode only shows a verification message"),
                |_, _| panic!("no tokens may be saved after offline edit"),
            )
            .unwrap_err();
        assert_eq!(error_code(&error), 5);
        assert!(
            daemon
                .join()
                .unwrap()
                .accept()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        );
        Ok(())
    }

    #[test]
    fn rejected_oauth_entry_does_not_invoke_the_browser_or_sink() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let engine = fixture_config(
            temp.path(),
            "127.0.0.1:10".parse()?,
            "127.0.0.1:11".parse()?,
        )?;
        let invoke = |id, non_interactive| {
            engine.authorize_with(
                id,
                false,
                non_interactive,
                |_| panic!("unexpected browser"),
                |_, _| panic!("unexpected token sink"),
            )
        };
        assert_eq!(error_code(&invoke("fixture", true).unwrap_err()), 2);
        assert_eq!(error_code(&invoke("unknown", false).unwrap_err()), 3);
        fs::write(
            engine.paths.config.join("config.toml"),
            "[general]\noffline=true\n",
        )?;
        // A standalone command must see a restrictive edit even when no
        // TUI/staging poll has run since the file changed.
        assert_eq!(error_code(&invoke("fixture", false).unwrap_err()), 5);
        Ok(())
    }
}
