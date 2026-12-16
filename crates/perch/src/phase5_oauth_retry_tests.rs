use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
};

const OLD: &str =
    r#"{"access_token":"fixture-expired","refresh_token":"fixture-old-refresh","expires_at":null}"#;
const TOKEN: &str = r#"{"access_token":"fixture-renewed","refresh_token":"fixture-new-refresh","token_type":"bearer"}"#;
const INVALID: &str = r#"{"error":"invalid_grant"}"#;
const RSS: &str = "<rss version='2.0'><channel><title>Isolated</title><item><title>Renewed</title><guid>entry</guid></item></channel></rss>";

fn exchange(
    listener: &TcpListener,
    starts_with: &str,
    expected_auth: Option<&str>,
    reply: (&str, &str, &str),
) {
    let mut socket: TcpStream = {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < until,
                        "fixture did not receive {starts_with}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("isolated listener: {error}"),
            }
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut request = BufReader::new(&mut socket);
    let mut line = String::new();
    request.read_line(&mut line).unwrap();
    assert!(line.starts_with(starts_with));
    let mut auth = None;
    let mut length = 0;
    loop {
        line.clear();
        if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
            break;
        }
        let (name, value) = line.split_once(':').unwrap_or_default();
        if name.eq_ignore_ascii_case("authorization") {
            auth = Some(value.trim().to_owned());
        } else if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().unwrap();
            assert!(length <= 8192);
        }
    }
    assert_eq!(auth.as_deref(), expected_auth);
    if starts_with.starts_with("POST") {
        let mut form = vec![0; length];
        request.read_exact(&mut form).unwrap();
        let form = String::from_utf8(form).unwrap();
        assert!(form.contains("grant_type=refresh_token"));
        assert!(form.contains("refresh_token=fixture-old-refresh"));
    }
    let (status, headers, body) = reply;
    write!(
        socket,
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

#[test]
fn oauth_401_refreshes_once_unless_a_server_floor_or_reauthentication_applies() {
    for (floor, refresh_succeeds, feed_succeeds) in [
        (true, false, false),
        (false, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&config::Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Default::default()
        })
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(
            paths.config.join("config.toml"),
            format!(
                r#"
[network]
timeout="2s"
[network.proxy]
mode="off"
[auth.fixture]
kind="oauth2"
secret="keyring:phase-five-isolated-not-a-real-service"
origins=[{origin:?}]
client_id="isolated-rss"
token_url="{origin}/token"
"#
            ),
        )
        .unwrap();
        let engine = Engine::new(paths, false).unwrap();
        engine.ensure_database().unwrap();
        let mut feed = engine
            .write(|db| {
                let id = db.add_feed(&Feed {
                    url: format!("{origin}/feed"),
                    auth: Some("fixture".into()),
                    ..Default::default()
                })?;
                Ok(db.feed(id)?)
            })
            .unwrap();
        let simulated = Mutex::new(OLD.to_owned());
        let read_secret = |reference: &str| {
            assert_eq!(reference, "keyring:phase-five-isolated-not-a-real-service");
            Ok(lock(&simulated).clone())
        };
        let save_secret = |reference: &str, new: &str| {
            assert_eq!(reference, "keyring:phase-five-isolated-not-a-real-service");
            *lock(&simulated) = new.to_owned();
            Ok(())
        };
        let mut wire = Some(listener);
        std::thread::scope(|threads| {
            let socket = wire.take().unwrap();
            let server = threads.spawn(move || {
                let headers = if floor { "Retry-After: 3600\r\n" } else { "" };
                exchange(
                    &socket,
                    "GET /feed ",
                    Some("Bearer fixture-expired"),
                    ("401 Unauthorized", headers, ""),
                );
                if !floor {
                    let (status, body) = if refresh_succeeds {
                        ("200 OK", TOKEN)
                    } else {
                        ("400 Bad Request", INVALID)
                    };
                    exchange(
                        &socket,
                        "POST /token ",
                        None,
                        (status, "Content-Type: application/json\r\n", body),
                    );
                    if refresh_succeeds {
                        let reply = if feed_succeeds {
                            ("200 OK", "Content-Type: application/rss+xml\r\n", RSS)
                        } else {
                            ("401 Unauthorized", "", "")
                        };
                        exchange(&socket, "GET /feed ", Some("Bearer fixture-renewed"), reply);
                    }
                }
                socket
            });
            let context = engine.job_context();
            let policy = feed_schedule::transport_policy(&context.config, &feed);
            let result = engine.runtime.block_on(fetch_with_credentials(
                &context,
                &feed,
                false,
                false,
                false,
                read_secret,
                save_secret,
            ));
            let listener = server.join().unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock,
                "must not make another credential or feed request"
            );
            let at = now();
            if !floor && !refresh_succeeds {
                let error = result.unwrap_err();
                assert_eq!(error_code(&error), 6);
                let report = engine
                    .record_error(&mut feed, at, 0, &error, policy)
                    .unwrap();
                assert_eq!(report.code, 6);
                assert!(report.notice.contains("Authentication required"));
                assert_eq!(lock(&simulated).as_str(), OLD);
            } else {
                let response = result.unwrap();
                assert_eq!(response.retry_after, floor.then_some(3600));
                let report = engine
                    .accept_timed(&mut feed, response, at, 0, false, policy)
                    .unwrap();
                assert_eq!(report.code, if feed_succeeds { 0 } else { 6 });
                if floor {
                    assert_eq!(feed_schedule::retry_deadline(&feed), at + 3_600_000);
                    assert_eq!(lock(&simulated).as_str(), OLD);
                } else {
                    let saved: perch_fetch::oauth::Tokens =
                        serde_json::from_str(&lock(&simulated)).unwrap();
                    assert_eq!(saved.access_token, "fixture-renewed");
                    assert_eq!(saved.refresh_token.as_deref(), Some("fixture-new-refresh"));
                }
            }
            let history = engine.read(|db| Ok(db.history(feed.id)?)).unwrap();
            assert_eq!(history.len(), 1);
            assert_eq!(
                history[0].status,
                if feed_succeeds {
                    "200"
                } else if !floor && !refresh_succeeds {
                    "failed"
                } else {
                    "401"
                }
            );
            assert_eq!(feed.failures, u32::from(!feed_succeeds));
        });
    }
}
