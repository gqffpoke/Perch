//! All network probes use local fixtures and synthetic credentials.
use perch_fetch::{
    Auth, Error, Options, fetch, fetch_image,
    oauth::{Client, Tokens},
};
use std::{io::Write, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::mpsc,
};
use url::Url;

const RSS: &str = r#"<rss version="2.0"><channel><title>日本語</title><item><title>記事</title></item></channel></rss>"#;

fn reply(status: u16, headers: &str, body: impl AsRef<[u8]>) -> Vec<u8> {
    let body = body.as_ref();
    let mut bytes = format!(
        "HTTP/1.1 {status} Result\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

async fn serve(responses: Vec<Vec<u8>>) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel(responses.len().max(1));
    tokio::spawn(async move {
        for response in responses {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = Vec::new();
            let mut buf = [0u8; 2048];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
                if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                    let size = headers
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0usize);
                    if data.len() >= end + 4 + size {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&data).into_owned()).await;
            let _ = stream.write_all(&response).await;
        }
    });
    (format!("http://{addr}"), rx)
}

fn options() -> Options {
    Options {
        proxy: Some("off".into()),
        ..Options::default()
    }
}

#[tokio::test]
async fn conditional_get_cache_and_force() {
    let (url, mut requests) = serve(vec![
        reply(
            304,
            "ETag: \"old\"\r\nCache-Control: max-age=600\r\nAge: 21\r\n",
            "",
        ),
        reply(
            200,
            "ETag: \"new\"\r\nLast-Modified: Tue, 02 Jan 2024 12:00:00 GMT\r\n",
            RSS,
        ),
    ])
    .await;
    let mut opts = Options {
        etag: Some("\"old\"".into()),
        last_modified: Some("Tue, 02 Jan 2024 12:00:00 GMT".into()),
        ..options()
    };
    let result = fetch(&url, &opts).await.unwrap();
    assert_eq!(result.status, 304);
    assert_eq!(result.fresh_for, Some(579));
    assert!(result.feed.is_none());
    let req = requests.recv().await.unwrap().to_ascii_lowercase();
    assert!(req.contains("if-none-match: \"old\"") && req.contains("if-modified-since:"));
    assert!(req.contains("chrome/") && !req.contains("perch/"));
    opts.force = true;
    let result = fetch(&url, &opts).await.unwrap();
    assert_eq!(result.feed.unwrap().title, "日本語");
    assert_eq!(result.etag.as_deref(), Some("\"new\""));
    let req = requests.recv().await.unwrap().to_ascii_lowercase();
    assert!(!req.contains("if-none-match:") && !req.contains("if-modified-since:"));
}

#[tokio::test]
async fn cached_metadata_not_inherited_by_a_redirect_or_no_store() {
    let (url, mut requests) = serve(vec![
        reply(302, "Location: /moved\r\n", ""),
        reply(200, "ETag: \"new-uri\"\r\n", RSS),
        reply(
            304,
            "Cache-Control: max-age=3600, no-store\r\nETag: \"drop\"\r\n",
            "",
        ),
        reply(
            200,
            "Cache-Control: max-age=3600, no-cache=\"etag\"\r\n",
            RSS,
        ),
    ])
    .await;
    let opts = Options {
        etag: Some("\"previous\"".into()),
        ..options()
    };
    let response = fetch(&url, &opts).await.unwrap();
    assert!(response.feed.is_some());
    assert_eq!(response.etag, None);
    assert!(
        requests
            .recv()
            .await
            .unwrap()
            .to_ascii_lowercase()
            .contains("if-none-match: \"previous\"")
    );
    assert!(
        !requests
            .recv()
            .await
            .unwrap()
            .to_ascii_lowercase()
            .contains("if-none-match")
    );
    let response = fetch(&url, &opts).await.unwrap();
    assert!(response.no_store);
    assert_eq!(response.etag, None);
    assert_eq!(response.fresh_for, Some(0));
    let response = fetch(&url, &opts).await.unwrap();
    assert!(!response.no_store);
    assert_eq!(response.fresh_for, Some(0));
}

#[tokio::test]
async fn http_charset_is_honored_even_when_bytes_are_also_valid_utf8() {
    let rss = "<rss version=\"2.0\"><channel><title>Â£</title></channel></rss>";
    let (bytes, _, bad) = encoding_rs::WINDOWS_1252.encode(rss);
    assert!(!bad && std::str::from_utf8(&bytes).is_ok());
    let headers = "Content-Type: application/rss+xml; charset=\"windows-1252\"\r\n";
    let (url, _) = serve(vec![
        reply(200, headers, &bytes),
        reply(200, headers, &bytes),
    ])
    .await;
    let actual = fetch(&url, &options()).await.unwrap().feed.unwrap();
    assert_eq!(actual.title, "Â£");
    let override_utf8 = Options {
        encoding: Some("utf-8".into()),
        ..options()
    };
    let actual = fetch(&url, &override_utf8).await.unwrap().feed.unwrap();
    assert_eq!(actual.title, "£");
}

#[tokio::test]
async fn query_secrets_remove_inherited_query_without_breaking_relative_paths() {
    let incoming = r#"<rss version="2.0"><channel><item><title>Test</title><link>part</link></item><item><title>Other</title><link>#link</link></item></channel></rss>"#;
    let (url, _) = serve(vec![reply(200, "", incoming)]).await;
    let response = fetch(&format!("{url}/path/feed?access_token=fake"), &options())
        .await
        .unwrap();
    assert_eq!(response.final_url, format!("{url}/"));
    let items = response.feed.unwrap().entries;
    assert_eq!(
        items[0].url.as_deref(),
        Some(format!("{url}/path/part").as_str())
    );
    assert_eq!(
        items[1].url.as_deref(),
        Some(format!("{url}/path/feed#link").as_str())
    );
}

#[tokio::test]
async fn sensitive_redirect_uses_origin_allow_list() {
    let (url, mut requests) = serve(vec![
        reply(301, "Location: /rss\r\n", ""),
        reply(200, "", RSS),
        reply(200, "", RSS),
    ])
    .await;
    let auth = Auth::new(
        std::slice::from_ref(&url),
        "bearer",
        None,
        None,
        "test-secret",
    )
    .unwrap();
    let result = fetch(
        &format!("{url}/start?token=dummy"),
        &Options {
            auth: Some(auth),
            ..options()
        },
    )
    .await
    .unwrap();
    assert_eq!(result.redirects[0].status, 301);
    assert!(result.redirects[0].sensitive);
    assert!(!result.final_url.contains("dummy"));
    assert!(!format!("{result:?}").contains("dummy"));
    for _ in 0..2 {
        let headers = requests.recv().await.unwrap().to_ascii_lowercase();
        assert!(
            headers.contains("authorization: bearer test-secret") && !headers.contains("referer:")
        );
    }
    let auth = Auth::new(
        &["https://feed.test".into()],
        "bearer",
        None,
        None,
        "test-secret",
    )
    .unwrap();
    fetch(
        &url,
        &Options {
            auth: Some(auth),
            ..options()
        },
    )
    .await
    .unwrap();
    let headers = requests.recv().await.unwrap().to_ascii_lowercase();
    assert!(!headers.contains("test-secret") && !headers.contains("authorization:"));
}

#[tokio::test]
async fn custom_auth_cookie_and_basic_are_origin_scoped() {
    let (url, mut requests) = serve(vec![reply(200, "", RSS); 5]).await;
    let host = std::slice::from_ref(&url);
    let inputs = [
        (
            "basic",
            Some("user"),
            None,
            "pass",
            "authorization: Basic dXNlcjpwYXNz",
        ),
        ("cookie", None, None, "sid=demo", "cookie: sid=demo"),
        ("header", None, Some("X-Feed"), "marker", "x-feed: marker"),
        (
            "cookie-file",
            None,
            None,
            "127.0.0.1\tFALSE\t/rss\tFALSE\t0\tsid\tdemo\n127.0.0.1\tFALSE\t/\tTRUE\t0\tb\tprivate",
            "cookie: sid=demo",
        ),
        (
            "oauth2",
            None,
            None,
            r#"{"access_token":"token"}"#,
            "authorization: Bearer token",
        ),
    ];
    for (kind, user, name, value, expected) in inputs {
        let auth = Auth::new(host, kind, user, name, value).unwrap();
        fetch(
            &format!("{url}/rss"),
            &Options {
                auth: Some(auth),
                ..options()
            },
        )
        .await
        .unwrap();
        let request = requests.recv().await.unwrap();
        assert!(request.contains(expected));
        assert!(!request.contains("private"));
    }
    for header in [
        "Host",
        "Proxy-Authorization",
        "Content-Length",
        "Connection",
    ] {
        assert!(Auth::new(host, "header", None, Some(header), "x").is_err());
    }
    assert!(Auth::new(host, "bearer", None, None, "x\r\nbad").is_err());
}

#[tokio::test]
async fn indirect_private_destinations_and_downgrades_fail_closed() {
    let (other, mut rx) = serve(vec![reply(200, "", RSS)]).await;
    let (url, _) = serve(vec![reply(302, &format!("Location: {other}/rss\r\n"), "")]).await;
    let auth = Auth::new(
        std::slice::from_ref(&url),
        "bearer",
        None,
        None,
        "test-secret",
    )
    .unwrap();
    assert_eq!(
        fetch(
            &url,
            &Options {
                auth: Some(auth),
                ..options()
            }
        )
        .await
        .unwrap_err(),
        Error::PrivateAddress
    );
    assert_eq!(
        fetch_image(&other, &options()).await.unwrap_err(),
        Error::PrivateAddress
    );
    assert!(rx.try_recv().is_err());
    for address in [
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://169.254.169.254/",
        "http://192.168.0.1/",
        "http://localhost/",
        "http://router/",
    ] {
        assert_eq!(
            fetch(
                address,
                &Options {
                    untrusted: true,
                    ..options()
                }
            )
            .await
            .unwrap_err(),
            Error::PrivateAddress
        );
    }
    let (url, _) = serve(vec![reply(307, "Location: /loop\r\n", ""); 2]).await;
    assert_eq!(
        fetch(
            &url,
            &Options {
                max_redirects: 1,
                ..options()
            }
        )
        .await
        .unwrap_err(),
        Error::Redirect
    );
}

#[tokio::test]
async fn failures_preserve_validators_and_retry_headers() {
    let (url, _) = serve(vec![
        reply(429, "Retry-After: 90\r\nETag: invalid\r\n", "no"),
        reply(503, "", "server error"),
        reply(401, "", "login"),
        reply(
            200,
            "ETag: \"partial\"\r\nLast-Modified: Tue, 02 Jan 2024 12:00:00 GMT\r\n",
            RSS.replace(
                "</channel>",
                "<item><title>bad & text</title></item></channel>",
            ),
        ),
        reply(
            200,
            "Content-Type: text/html\r\n",
            r#"<link rel="alternate" type="application/rss+xml" href="feed"/>"#,
        ),
        b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\n<rss>".to_vec(),
    ])
    .await;
    for code in [429, 503, 401] {
        let result = fetch(&url, &options()).await.unwrap();
        assert_eq!(result.status, code);
        assert_eq!(result.etag, None);
        if code == 429 {
            assert_eq!(result.retry_after, Some(90));
        }
    }
    let result = fetch(&url, &options()).await.unwrap();
    assert_eq!(result.feed.unwrap().skipped, 1);
    assert_eq!((result.etag, result.last_modified), (None, None));
    let result = fetch(&url, &options()).await.unwrap();
    assert_eq!(result.candidates[0].url, format!("{url}/feed"));
    assert_eq!(fetch(&url, &options()).await.unwrap_err(), Error::Network);
}

#[tokio::test]
async fn decompressed_size_and_total_deadline() {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(&vec![b'x'; 10240]).unwrap();
    let (url, _) = serve(vec![reply(
        200,
        "Content-Encoding: gzip\r\n",
        gzip.finish().unwrap(),
    )])
    .await;
    assert_eq!(
        fetch(
            &url,
            &Options {
                max_bytes: 512,
                ..options()
            }
        )
        .await
        .unwrap_err(),
        Error::TooLarge
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    assert_eq!(
        fetch(
            &url,
            &Options {
                timeout: Duration::from_millis(150),
                ..options()
            }
        )
        .await
        .unwrap_err(),
        Error::Timeout
    );
}

fn json(body: &str) -> Vec<u8> {
    reply(200, "Content-Type: application/json\r\n", body)
}

#[tokio::test]
async fn pkce_state_check_rotation_and_no_auth_redirects() {
    let (url,mut requests)=serve(vec![
        json(r#"{"access_token":"one","token_type":"bearer","refresh_token":"refresh","expires_in":7200}"#),
        json(r#"{"access_token":"two","token_type":"bearer"}"#),
        reply(307,"Location: /other\r\n","")
    ]).await;
    let client = Client::new("app", &format!("{url}/token")).unwrap();
    let redirect = "http://127.0.0.1:40333/oauth";
    let start = || {
        client
            .begin_code(&format!("{url}/authorize"), redirect, &["read".to_string()])
            .unwrap()
    };
    let bad = start();
    assert!(
        client
            .finish_code(bad, &format!("{redirect}?code=invalid&state=bad"))
            .await
            .is_err()
    );
    assert!(requests.try_recv().is_err());
    let flow = start();
    let authorize = Url::parse(&flow.url).unwrap();
    assert!(flow.url.contains("code_challenge_method=S256"));
    let state = authorize
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1;
    let tokens = client
        .finish_code(flow, &format!("{redirect}?code=valid&state={state}"))
        .await
        .unwrap();
    assert_eq!(tokens.access_token, "one");
    let request = requests.recv().await.unwrap();
    assert!(request.contains("code_verifier=") && request.contains("code=valid"));
    let new = client.refresh(&tokens).await.unwrap();
    assert_eq!(new.access_token, "two");
    assert_eq!(new.refresh_token.as_deref(), Some("refresh"));
    assert!(
        requests
            .recv()
            .await
            .unwrap()
            .contains("grant_type=refresh_token")
    );
    assert!(client.refresh(&new).await.is_err());
    assert!(Client::new("app", "http://untrusted.test/token").is_err());
}

#[tokio::test]
async fn oauth_loopback_always_bypasses_proxy_and_feed_authorization() {
    let (server, mut recorded) = serve(vec![json(
        r#"{"access_token":"new","token_type":"bearer"}"#,
    )])
    .await;
    let (proxy, mut forwarded) = serve(vec![reply(500, "", "")]).await;
    let auth = Auth::new(
        std::slice::from_ref(&server),
        "bearer",
        None,
        None,
        "do-not-send",
    )
    .unwrap();
    let client = Client::with_transport(
        "app",
        &format!("{server}/oauth"),
        &Options {
            proxy: Some(proxy),
            auth: Some(auth),
            etag: Some("unused".into()),
            user_agent: Some("Perch fixture agent".into()),
            ..options()
        },
    )
    .unwrap();
    let tokens = client
        .refresh(&Tokens {
            access_token: "old".into(),
            refresh_token: Some("old-refresh".into()),
            expires_at: None,
        })
        .await
        .unwrap();
    assert_eq!(tokens.access_token, "new");
    let request = recorded.recv().await.unwrap();
    assert!(request.contains("refresh_token=old-refresh"));
    assert!(request.contains("Perch fixture agent"));
    assert!(!request.contains("do-not-send") && !request.contains("unused"));
    assert!(forwarded.try_recv().is_err());
}

#[tokio::test]
async fn socks5_transport_uses_the_explicit_proxy() {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = proxy.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = proxy.accept().await.unwrap();
        let mut greet = [0; 2];
        stream.read_exact(&mut greet).await.unwrap();
        assert_eq!(greet[0], 5);
        let mut methods = vec![0; usize::from(greet[1])];
        stream.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&0));
        stream.write_all(&[5, 0]).await.unwrap();
        let mut request = [0; 10];
        stream.read_exact(&mut request).await.unwrap();
        assert_eq!(request, [5, 1, 0, 1, 127, 0, 0, 1, 0x11, 0x5c]);
        stream
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        let mut input = Vec::new();
        while !input.ends_with(b"\r\n\r\n") {
            assert!(input.len() < 4096);
            input.push(stream.read_u8().await.unwrap());
        }
        assert!(input.starts_with(b"GET /simulated HTTP/1.1"));
        stream.write_all(&reply(200, "", RSS)).await.unwrap();
    });
    let response = fetch(
        "http://127.0.0.1:4444/simulated",
        &Options {
            proxy: Some(format!("socks5://{address}")),
            timeout: Duration::from_secs(3),
            ..options()
        },
    )
    .await
    .unwrap();
    assert_eq!(response.feed.unwrap().title, "日本語");
    server.await.unwrap();
}

#[tokio::test]
async fn device_authorization_uses_provider_response() {
    let (url,mut rx)=serve(vec![
        json(r#"{"device_code":"dummy-id","user_code":"AB-CD","verification_uri":"https://auth.test/authorize","expires_in":180,"interval":1}"#),
        json(r#"{"access_token":"good","token_type":"bearer","refresh_token":"rotate"}"#)
    ]).await;
    let client = Client::new("app", &format!("{url}/token")).unwrap();
    let flow = client
        .begin_device(&format!("{url}/device"), &[])
        .await
        .unwrap();
    assert_eq!(flow.user_code, "AB-CD");
    assert_eq!(flow.verification_uri, "https://auth.test/authorize");
    let tokens: Tokens = client.finish_device(flow).await.unwrap();
    assert_eq!(tokens.access_token, "good");
    assert!(rx.recv().await.unwrap().contains("client_id=app"));
    assert!(rx.recv().await.unwrap().contains("device_code=dummy-id"));
}

#[tokio::test]
async fn proxy_and_ca_settings_do_not_disclose_credential_values() {
    let (proxy, mut recorded) = serve(vec![reply(200, "", RSS)]).await;
    let options = Options {
        proxy: Some(proxy.clone()),
        ..options()
    };
    assert!(
        fetch("http://site.test/feed", &options)
            .await
            .unwrap()
            .feed
            .is_some()
    );
    assert!(
        recorded
            .recv()
            .await
            .unwrap()
            .starts_with("GET http://site.test/feed HTTP/1.1")
    );
    let invalid = Options {
        proxy: Some("http://user:dummy-secret@127.0.0.1:12345".into()),
        ..options
    };
    let error = fetch(&proxy, &invalid).await.unwrap_err();
    assert_eq!(error, Error::InvalidOptions);
    assert!(!format!("{error:?}").contains("dummy-secret"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.pem");
    std::fs::write(&path, "invalid").unwrap();
    assert_eq!(
        fetch(
            &proxy,
            &Options {
                proxy: Some("off".into()),
                ca_file: Some(path),
                ..Options::default()
            }
        )
        .await
        .unwrap_err(),
        Error::InvalidOptions
    );
}

#[tokio::test]
async fn custom_root_is_scoped_to_one_client() {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };
    use rustls::{ServerConfig, ServerConnection, StreamOwned, pki_types::PrivatePkcs8KeyDer};
    use std::{io::Read, net::TcpListener, sync::Arc};
    // Generate a throwaway PKI per test. The root is never installed into
    // a system store, and a second independent client must reject this leaf.
    let mut ca = CertificateParams::new(vec![]).unwrap();
    ca.distinguished_name
        .push(DnType::CommonName, "Perch fixture CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let private = KeyPair::generate().unwrap();
    let cert = ca.self_signed(&private).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ca.pem");
    std::fs::write(&path, cert.pem()).unwrap();
    let issuer = Issuer::new(ca, private);
    let mut leaf = CertificateParams::new(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
    leaf.distinguished_name
        .push(DnType::CommonName, "localhost");
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    leaf.use_authority_key_identifier_extension = true;
    let key = KeyPair::generate().unwrap();
    let leaf = leaf.signed_by(&key, &issuer).unwrap();
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone(), cert.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "https://localhost:{}/rss",
        listener.local_addr().unwrap().port()
    );
    let server = std::thread::spawn(move || {
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut tls = StreamOwned::new(ServerConnection::new(config.clone()).unwrap(), stream);
            let mut bytes = [0; 8192];
            if tls.read(&mut bytes).is_ok_and(|n| n > 0) {
                tls.write_all(&reply(200, "", RSS)).unwrap();
                tls.conn.send_close_notify();
                let _ = tls.flush();
            }
        }
    });
    let trusted = Options {
        ca_file: Some(path),
        ..options()
    };
    let result = fetch(&url, &trusted).await.unwrap();
    assert_eq!(result.feed.unwrap().title, "日本語");
    assert_eq!(fetch(&url, &options()).await.unwrap_err(), Error::Tls);
    server.join().unwrap();
}
