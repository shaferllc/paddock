use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn connect_targets_parse() {
    assert_eq!(
        parse_authority("api.stripe.com:443"),
        Ok(("api.stripe.com".into(), 443))
    );
    assert_eq!(
        parse_authority("API.Stripe.com.:8443"),
        Ok(("api.stripe.com".into(), 8443))
    );
    assert_eq!(
        parse_authority("[2606:4700::1]:443"),
        Ok(("2606:4700::1".into(), 443))
    );
    for bad in [
        "api.stripe.com",
        "a:0",
        "a:99999",
        ":443",
        "[::1:443",
        "ex ample.com:443",
        "a/b:443",
        "user@a.com:443",
    ] {
        assert!(parse_authority(bad).is_err(), "{bad}");
    }
}

#[test]
fn only_public_addresses_pass() {
    for ok in ["8.8.8.8", "93.184.216.34", "2606:4700:4700::1111"] {
        assert!(public_ip(ip(ok)), "{ok}");
    }
    for bad in [
        "127.0.0.1",
        "127.9.9.9",
        "10.0.0.5",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "0.0.0.0",
        "100.64.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "198.18.0.1",
        "::1",
        "::",
        "fe80::1",
        "fd00::1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "2001:db8::1",
    ] {
        assert!(!public_ip(ip(bad)), "{bad}");
    }
}

#[test]
fn resolve_overrides_parse() {
    let m = parse_resolve("API.fake.example=127.0.0.1:9955, junk, b.example=[::1]:1");
    assert_eq!(m.len(), 2);
    assert_eq!(m["api.fake.example"], "127.0.0.1:9955".parse().unwrap());
}

#[test]
fn headers_urls_and_bodies_are_masked() {
    let mut h = HeaderMap::new();
    h.insert("authorization", "Bearer sk_live_abc".parse().unwrap());
    h.insert("x-api-key", "k".parse().unwrap());
    h.insert("content-type", "application/json".parse().unwrap());
    let m = masked_headers(&h);
    assert!(m.contains(&("authorization".into(), REDACTED.into())));
    assert!(m.contains(&("x-api-key".into(), REDACTED.into())));
    assert!(m.contains(&("content-type".into(), "application/json".into())));

    let rec = Rec {
        method: "POST".into(),
        kind: "https",
        host: "api.stripe.com".into(),
        port: 443,
        target: reqlog::redact_target("/v1/charges?api_key=sk_live_1&page=2"),
        req_headers: m,
        req_ct: "application/json".into(),
        req_body: r#"{"amount":5,"client_secret":"s3cr3t"}"#.into(),
        ..Default::default()
    };
    let curl = rec.curl();
    assert!(
        curl.contains("https://api.stripe.com/v1/charges?api_key=[REDACTED]&page=2"),
        "{curl}"
    );
    assert!(
        !curl.contains("sk_live") && !curl.contains("s3cr3t"),
        "{curl}"
    );
    assert!(!rec.view().to_string().contains("s3cr3t"));
}

#[test]
fn bodies_need_the_switch_text_and_no_compression() {
    let mut h = HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    assert_eq!(kept_body(false, &h, b"{}"), "");
    assert_eq!(kept_body(true, &h, b"{}"), "{}");
    h.insert("content-encoding", "gzip".parse().unwrap());
    assert_eq!(kept_body(true, &h, b"{}"), "");
    let mut bin = HeaderMap::new();
    bin.insert("content-type", "image/png".parse().unwrap());
    assert_eq!(kept_body(true, &bin, b"\x89PNG"), "");
    h.remove("content-encoding");
    assert_eq!(
        kept_body(true, &h, &vec![b'a'; BODY_KEEP * 2]).len(),
        BODY_KEEP
    );
}

#[test]
fn site_comes_from_the_proxy_user_and_nothing_odd() {
    let mut h = HeaderMap::new();
    let b = |s: &str| {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(s)
        )
    };
    h.insert("proxy-authorization", b("shop:").parse().unwrap());
    assert_eq!(site_name(&h), "shop");
    h.insert("proxy-authorization", b("a b<script>:x").parse().unwrap());
    assert_eq!(site_name(&h), "");
    assert_eq!(site_name(&HeaderMap::new()), "");
}

// ---- harness ---------------------------------------------------------------------------

fn tmp(tag: &str) -> std::path::PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let d = std::env::temp_dir().join(format!(
        "pdk-outbound-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn client_config(ca_pem: &std::path::Path) -> Arc<rustls::ClientConfig> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    for c in rustls_pemfile::certs(&mut std::fs::read(ca_pem).unwrap().as_slice()) {
        roots.add(c.unwrap()).unwrap();
    }
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

async fn start(
    resolve: &[(&str, SocketAddr)],
    max_conns: usize,
) -> (Arc<Shared>, SocketAddr, Arc<LocalCa>, std::path::PathBuf) {
    let dir = tmp("ca");
    let ca = Arc::new(LocalCa::in_dir(&dir).unwrap());
    let sh = Shared::new(Cfg {
        registry: None,
        http_port: 0,
        resolve: resolve.iter().map(|(h, a)| (h.to_string(), *a)).collect(),
        ca: Some(ca.clone()),
        up_tls: client_config(&dir.join("ca.pem")),
        max_conns,
    });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    sh.port.store(addr.port() as u64, Ordering::Relaxed);
    tokio::spawn(run(l, sh.clone()));
    (sh, addr, ca, dir)
}

/// Plain upstream: answers every request with a small JSON body, remembering the heads it saw.
async fn fake_upstream() -> (SocketAddr, Arc<StdMutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut c, _)) = l.accept().await else {
                return;
            };
            let seen = s2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = c.read(&mut buf).await.unwrap_or(0);
                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                let body = r#"{"id":"ch_1","paid":true}"#;
                let _ = c
                    .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes())
                    .await;
            });
        }
    });
    (addr, seen)
}

async fn raw(proxy: SocketAddr, req: &str) -> String {
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    let _ = timeout(Duration::from_secs(5), s.read_to_string(&mut out)).await;
    out
}

fn find(sh: &Shared, f: impl Fn(&Rec) -> bool) -> Rec {
    sh.st()
        .ring
        .iter()
        .rev()
        .find(|r| f(r))
        .cloned()
        .expect("record")
}

// ---- end to end -----------------------------------------------------------------------------

#[tokio::test]
async fn plain_http_is_relayed_recorded_and_masked() {
    let (up, seen) = fake_upstream().await;
    let (sh, proxy, _ca, _d) = start(&[("api.stripe.example", up)], 16).await;
    sh.bodies.store(true, Ordering::Relaxed);
    let auth = base64::engine::general_purpose::STANDARD.encode("shop:");
    let body = r#"{"amount":42}"#;
    let out = raw(
        proxy,
        &format!(
            "POST http://api.stripe.example/v1/charges?api_key=sk_live_9&x=1 HTTP/1.1\r\nHost: api.stripe.example\r\nProxy-Authorization: Basic {auth}\r\nAuthorization: Bearer sk_live_9\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    )
    .await;
    assert!(out.starts_with("HTTP/1.1 200"), "{out}");
    assert!(out.contains(r#"{"id":"ch_1","paid":true}"#), "{out}");
    // The upstream got the real (unmasked) request, origin-form, without proxy headers.
    let head = seen.lock().unwrap()[0].clone();
    assert!(
        head.starts_with("POST /v1/charges?api_key=sk_live_9&x=1 HTTP/1.1"),
        "{head}"
    );
    assert!(
        head.contains("Bearer sk_live_9") && !head.to_lowercase().contains("proxy-authorization"),
        "{head}"
    );

    let r = find(&sh, |r| r.kind == "http");
    assert_eq!(
        (
            r.site.as_str(),
            r.method.as_str(),
            r.host.as_str(),
            r.status
        ),
        ("shop", "POST", "api.stripe.example", 200)
    );
    assert_eq!(r.target, "/v1/charges?api_key=[REDACTED]&x=1");
    assert!(r
        .req_headers
        .contains(&("authorization".into(), REDACTED.into())));
    assert_eq!(r.req_body, body);
    assert!(r.res_body.contains("ch_1") && r.bytes_in > 0 && r.bytes_out == body.len() as u64);
    // Mock this: the response becomes a route.
    let route = mock_route(&r, "/v1/charges").unwrap();
    assert_eq!((route.method.as_str(), route.status), ("POST", 200));
}

#[tokio::test]
async fn bodies_are_not_kept_unless_switched_on() {
    let (up, _) = fake_upstream().await;
    let (sh, proxy, _ca, _d) = start(&[("api.stripe.example", up)], 16).await;
    raw(proxy, "GET http://api.stripe.example/x HTTP/1.1\r\nHost: api.stripe.example\r\nConnection: close\r\n\r\n").await;
    let r = find(&sh, |r| r.kind == "http");
    assert!(r.res_body.is_empty() && r.bytes_in > 0);
    assert!(mock_route(&r, "/x")
        .unwrap_err()
        .contains("no response body"));
}

#[tokio::test]
async fn loopback_and_private_targets_are_refused() {
    let (up, seen) = fake_upstream().await;
    let (sh, proxy, _ca, _d) = start(&[], 16).await;
    let url = format!("http://{up}/secret");
    let out = raw(
        proxy,
        &format!("GET {url} HTTP/1.1\r\nHost: {up}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert!(out.starts_with("HTTP/1.1 403"), "{out}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "the upstream must never be contacted"
    );
    for target in [
        "127.0.0.1:22",
        "localhost:5432",
        "10.0.0.1:443",
        "169.254.169.254:80",
        "[::1]:80",
        "192.168.1.1:80",
    ] {
        let out = raw(
            proxy,
            &format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n"),
        )
        .await;
        assert!(out.starts_with("HTTP/1.1 403"), "{target}: {out}");
    }
    let r = find(&sh, |r| r.host == "localhost");
    assert!(
        r.error.as_deref().unwrap().contains("refused"),
        "{:?}",
        r.error
    );
    // Not a proxy request at all.
    assert!(raw(
        proxy,
        "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
    )
    .await
    .starts_with("HTTP/1.1 400"));
}

#[tokio::test]
async fn connect_tunnels_bytes_and_counts_them() {
    let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let eaddr = echo.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = echo.accept().await {
            tokio::spawn(async move {
                let mut b = [0u8; 64];
                while let Ok(n) = c.read(&mut b).await {
                    if n == 0 || c.write_all(&b[..n]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let (sh, proxy, _ca, _d) = start(&[("pay.example", eaddr)], 16).await;
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(b"CONNECT pay.example:443 HTTP/1.1\r\nHost: pay.example:443\r\n\r\n")
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    assert!(String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"));
    s.write_all(b"hello tunnel").await.unwrap();
    let mut echoed = Vec::new();
    while echoed.len() < 12 {
        let mut b = [0u8; 32];
        let n = timeout(Duration::from_secs(5), s.read(&mut b))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0);
        echoed.extend_from_slice(&b[..n]);
    }
    assert!(String::from_utf8_lossy(&echoed).ends_with("hello tunnel"));
    drop(s);
    for _ in 0..50 {
        if !find(&sh, |r| r.kind == "tunnel").open {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let r = find(&sh, |r| r.kind == "tunnel");
    assert!(
        !r.open && r.status == 200 && r.bytes_out == 12 && r.bytes_in == 12,
        "{:?} {} {}",
        r.open,
        r.bytes_out,
        r.bytes_in
    );
}

#[tokio::test]
async fn over_the_connection_cap_is_dropped() {
    let (_sh, proxy, _ca, _d) = start(&[], 1).await;
    let _hold = TcpStream::connect(proxy).await.unwrap(); // takes the only slot
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut s = TcpStream::connect(proxy).await.unwrap();
    let _ = s
        .write_all(b"GET http://x/ HTTP/1.1\r\nHost: x\r\n\r\n")
        .await;
    let mut out = Vec::new();
    let n = timeout(Duration::from_secs(3), s.read_to_end(&mut out))
        .await
        .expect("dropped, not hung");
    assert!(n.is_err() || out.is_empty(), "no answer expected: {out:?}");
}

#[tokio::test]
async fn an_oversized_request_body_is_refused() {
    let (up, seen) = fake_upstream().await;
    let (_sh, proxy, _ca, _d) = start(&[("big.example", up)], 16).await;
    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(format!("POST http://big.example/ HTTP/1.1\r\nHost: big.example\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", MAX_BODY + 1).as_bytes()).await.unwrap();
    let chunk = vec![b'a'; 64 * 1024];
    for _ in 0..(MAX_BODY / chunk.len() + 2) {
        if s.write_all(&chunk).await.is_err() {
            break;
        }
    }
    let mut out = String::new();
    let _ = timeout(Duration::from_secs(10), s.read_to_string(&mut out)).await;
    assert!(
        out.is_empty() || out.starts_with("HTTP/1.1 413"),
        "{}",
        &out[..out.len().min(80)]
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn inspecting_a_host_decrypts_only_that_host() {
    // A TLS upstream whose certificate comes from the same test CA.
    let (sh, proxy, ca, dir) = start(&[], 16).await;
    let (cert, key) = ca.issue("secure.example").unwrap();
    let mut scfg = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
    scfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(scfg));
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((c, _)) = l.accept().await {
            let a = acceptor.clone();
            tokio::spawn(async move {
                let Ok(mut t) = a.accept(c).await else { return };
                let mut b = vec![0u8; 4096];
                let _ = t.read(&mut b).await;
                let body = r#"{"secret_santa":"ok"}"#;
                let _ = t.write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                let _ = t.shutdown().await;
            });
        }
    });
    // `secure.example` resolves to the TLS upstream (resolve map is part of Cfg; rebuild via a second proxy).
    let sh2 = Shared::new(Cfg {
        registry: None,
        http_port: 0,
        resolve: [("secure.example".to_string(), up)].into(),
        ca: Some(ca.clone()),
        up_tls: client_config(&dir.join("ca.pem")),
        max_conns: 16,
    });
    drop(sh);
    let _ = proxy;
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = l2.local_addr().unwrap();
    tokio::spawn(run(l2, sh2.clone()));
    sh2.bodies.store(true, Ordering::Relaxed);
    assert!(
        sh2.set_inspect("203.0.113.9", true).is_err(),
        "IP literals can't be inspected"
    );
    sh2.set_inspect("secure.example", true).unwrap();

    let mut s = TcpStream::connect(proxy).await.unwrap();
    s.write_all(b"CONNECT secure.example:443 HTTP/1.1\r\nHost: secure.example:443\r\n\r\n")
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(s.read_u8().await.unwrap());
    }
    assert!(String::from_utf8_lossy(&head).starts_with("HTTP/1.1 200"));
    let cc = client_config(&dir.join("ca.pem"));
    let mut tls = tokio_rustls::TlsConnector::from(cc)
        .connect(ServerName::try_from("secure.example").unwrap(), s)
        .await
        .expect("leaf minted by the local CA");
    tls.write_all(b"GET /v1/thing?token=abc HTTP/1.1\r\nHost: secure.example\r\nAuthorization: Bearer zzz\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut out = String::new();
    let _ = timeout(Duration::from_secs(5), tls.read_to_string(&mut out)).await;
    assert!(
        out.starts_with("HTTP/1.1 200") && out.contains("secret_santa"),
        "{out}"
    );
    let r = find(&sh2, |r| r.kind == "https");
    assert!(
        r.inspected && r.status == 200 && r.target == "/v1/thing?token=[REDACTED]",
        "{}",
        r.target
    );
    assert!(r
        .req_headers
        .contains(&("authorization".into(), REDACTED.into())));
    assert!(r.res_body.contains("secret_santa"));
    assert!(r
        .curl()
        .starts_with("curl -X 'GET' 'https://secure.example/v1/thing?token=[REDACTED]'"));
    // Turning inspection off makes the next CONNECT an opaque tunnel again.
    sh2.set_inspect("secure.example", false).unwrap();
    assert!(!sh2.st().inspect.contains("secure.example"));
}

#[tokio::test]
async fn env_is_injected_for_opted_in_sites_only() {
    let (sh, _proxy, _ca, _d) = start(&[], 16).await;
    assert!(sh.params("shop").is_empty(), "off by default");
    sh.ctl(&json!({"action": "site", "site": "shop", "on": true}))
        .unwrap();
    let p: HashMap<_, _> = sh.params("shop").into_iter().collect();
    let url = format!("http://shop@127.0.0.1:{}", sh.port());
    assert_eq!(p["PADDOCK_OUTBOUND_PROXY"], url);
    assert_eq!(p["HTTPS_PROXY"], url);
    assert_eq!(p["https_proxy"], url);
    assert!(p["NO_PROXY"].contains("127.0.0.1"));
    assert!(sh.params("blog").is_empty(), "other sites are untouched");
    sh.ctl(&json!({"action": "site", "site": "shop", "on": false}))
        .unwrap();
    assert!(sh.params("shop").is_empty());
    assert!(sh.ctl(&json!({"action": "nope"})).is_err());
}

#[test]
fn routes_are_scoped() {
    assert!(handles("/outbound") && handles("/outbound.json") && handles("/outbound/ctl"));
    assert!(!handles("/outboundx"));
}
