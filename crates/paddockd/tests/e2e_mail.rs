//! End-to-end: the mail catcher's viewer data, spam score, link checker and
//! forwarding, against a real `paddockd` sink inside a scratch HOME (see
//! `common` for the isolation rules). Link targets and the "real" SMTP server
//! are tiny in-test servers on loopback.
#![cfg(unix)]

mod common;
use common::*;

use base64::Engine as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Pre-isolate the sandbox: forwarding must use the file secret store (never
/// the developer's Keychain) and spam scoring the built-in scorer (so the
/// assertions do not depend on SpamAssassin being installed).
fn sandbox(label: &str) -> Sandbox {
    let sb = Sandbox::new(label);
    sb.set_env("PADDOCK_SECRETS", "file");
    sb.set_env("PADDOCK_SPAM_ENGINE", "builtin");
    sb
}

/// Hand a raw message to the sink over SMTP (as an app would).
fn smtp_into_sink(sb: &Sandbox, mailbox: Option<&str>, message: &str) {
    let s = TcpStream::connect(("127.0.0.1", sb.ports.smtp)).expect("connect sink");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut w = s;
    let mut line = String::new();
    let mut expect = |r: &mut BufReader<TcpStream>, code: &str| loop {
        line.clear();
        r.read_line(&mut line).unwrap();
        assert!(line.starts_with(code), "sink said {line:?}, wanted {code}");
        if line.as_bytes().get(3) != Some(&b'-') {
            break;
        }
    };
    expect(&mut r, "220");
    write!(w, "EHLO test\r\n").unwrap();
    expect(&mut r, "250");
    if let Some(m) = mailbox {
        write!(w, "AUTH PLAIN {}\r\n", B64.encode(format!("\0{m}\0x"))).unwrap();
        expect(&mut r, "235");
    }
    write!(
        w,
        "MAIL FROM:<app@shop.test>\r\nRCPT TO:<ada@example.test>\r\n"
    )
    .unwrap();
    expect(&mut r, "250");
    expect(&mut r, "250");
    write!(w, "DATA\r\n").unwrap();
    expect(&mut r, "354");
    for l in message.lines() {
        let l = if l.starts_with('.') {
            format!(".{l}")
        } else {
            l.to_string()
        };
        write!(w, "{l}\r\n").unwrap();
    }
    write!(w, ".\r\n").unwrap();
    expect(&mut r, "250");
    write!(w, "QUIT\r\n").unwrap();
}

/// Id of the (single) captured message with this subject.
fn id_of(sb: &Sandbox, subject: &str) -> String {
    for _ in 0..50 {
        let list = sb.json(&["mail", "list"]);
        if let Some(m) = list
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["subject"] == subject)
        {
            return m["id"].as_str().unwrap().to_string();
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("message `{subject}` never arrived");
}

// A 1x1 transparent PNG.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

fn rich_message(links_html: &str) -> String {
    format!(
        "From: Shop <app@shop.test>\n\
To: ada@example.test\n\
Subject: Your receipt\n\
Date: Tue, 1 Dec 2026 10:00:00 +0000\n\
Message-ID: <receipt-1@shop.test>\n\
MIME-Version: 1.0\n\
Content-Type: multipart/mixed; boundary=\"mix\"\n\
\n\
--mix\n\
Content-Type: multipart/related; boundary=\"rel\"\n\
\n\
--rel\n\
Content-Type: multipart/alternative; boundary=\"alt\"\n\
\n\
--alt\n\
Content-Type: text/plain; charset=utf-8\n\
\n\
Thanks for your order. Receipt attached.\n\
--alt\n\
Content-Type: text/html; charset=utf-8\n\
\n\
<html><body><h1>Thanks</h1><img src=\"cid:logo@shop\"> {links_html}</body></html>\n\
--alt--\n\
--rel\n\
Content-Type: image/png; name=\"logo.png\"\n\
Content-Transfer-Encoding: base64\n\
Content-ID: <logo@shop>\n\
Content-Disposition: inline; filename=\"logo.png\"\n\
\n\
{PNG_B64}\n\
--rel--\n\
--mix\n\
Content-Type: application/pdf; name=\"receipt.pdf\"\n\
Content-Transfer-Encoding: base64\n\
Content-Disposition: attachment; filename=\"receipt.pdf\"\n\
\n\
JVBERi0xLjQKJSVFT0YK\n\
--mix--\n"
    )
}

#[test]
fn show_json_exposes_html_text_headers_and_resolved_inline_images() {
    let sb = sandbox("mailshow");
    sb.start_daemon();
    smtp_into_sink(
        &sb,
        Some("shop"),
        &rich_message("<a href=\"https://shop.test/r/1\">View</a>"),
    );
    let id = id_of(&sb, "Your receipt");

    let m = sb.json(&["mail", "show", &id]);
    assert_eq!(m["raw_available"], true);
    assert!(m["text"]
        .as_str()
        .unwrap()
        .contains("Thanks for your order"));
    let html = m["html"].as_str().unwrap();
    assert!(html.contains("<h1>Thanks</h1>"), "{html}");
    assert!(
        html.contains("data:image/png;base64,"),
        "cid must resolve: {html}"
    );
    assert!(!html.contains("cid:"), "{html}");
    let headers = m["headers"].as_array().unwrap();
    assert!(headers.iter().any(|h| h[0] == "Message-ID"), "{headers:?}");
    assert_eq!(m["mailbox"], "shop");
    // Both parts are reported, only the PDF is a download.
    let atts = m["attachments"].as_array().unwrap();
    assert!(
        atts.iter()
            .any(|a| a["name"] == "receipt.pdf" && a["inline"] == false),
        "{atts:?}"
    );
    assert!(atts.iter().any(|a| a["inline"] == true), "{atts:?}");
    // The source is available on demand and is the original message.
    let raw = sb.paddock_ok(&["mail", "show", &id, "--part", "raw"]);
    assert!(raw.contains("Content-ID: <logo@shop>"), "{raw}");
}

#[test]
fn a_message_id_cannot_reach_outside_the_mail_directory() {
    let sb = sandbox("mailtrav");
    sb.start_daemon();
    std::fs::write(sb.root.join("secret.eml"), "Subject: secret\n\nnope\n").unwrap();
    let out = sb.paddock(&["mail", "show", "../../../secret", "--json"]);
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("nope"));
}

#[test]
fn spam_estimate_flags_template_mistakes_and_passes_a_clean_message() {
    let sb = sandbox("mailspam");
    sb.start_daemon();
    smtp_into_sink(
        &sb,
        None,
        "From: promo@x.test\nSubject: FREE MONEY NOW!!!\nContent-Type: text/html\n\n\
         <a href=\"https://bit.ly/abc\">https://paypal.test/login</a>\n",
    );
    smtp_into_sink(
        &sb,
        None,
        &rich_message("<a href=\"https://shop.test/r/1\">View</a>"),
    );

    let bad = sb.json(&["mail", "spam", &id_of(&sb, "FREE MONEY NOW!!!")]);
    assert_eq!(bad["engine"], "builtin");
    assert_eq!(bad["estimate"], true);
    assert_eq!(bad["spam"], true, "{bad}");
    let names: Vec<&str> = bad["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    for want in [
        "MISSING_DATE",
        "MISSING_MID",
        "SUBJECT_ALL_CAPS",
        "HTML_ONLY",
        "URL_SHORTENER",
        "HREF_MISMATCH",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }

    let good = sb.json(&["mail", "spam", &id_of(&sb, "Your receipt")]);
    assert_eq!(good["spam"], false, "{good}");
    assert!(good["score"].as_f64().unwrap() < 5.0);

    let text = sb.paddock_ok(&["mail", "spam", &id_of(&sb, "Your receipt")]);
    assert!(text.contains("estimate"), "{text}");
}

/// A loopback HTTP server for link checking. `/ok` 200, `/gone` 404, `/hop`
/// redirects to `/ok`, `/slow` never answers. Records whether any request
/// carried a cookie or credentials.
fn link_server() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let log = log.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                log.lock().unwrap().push(head.clone());
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let reply = match path.as_str() {
                    "/ok" => "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    "/hop" => format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        s.local_addr().unwrap().port()
                    ),
                    "/slow" => {
                        std::thread::sleep(Duration::from_secs(9));
                        return;
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = s.write_all(reply.as_bytes());
            });
        }
    });
    (port, seen)
}

#[test]
fn check_links_reports_ok_missing_redirect_and_timeout() {
    let sb = sandbox("maillinks");
    sb.start_daemon();
    let (port, seen) = link_server();
    let b = format!("http://127.0.0.1:{port}");
    let links = format!(
        "<a href=\"{b}/ok\">ok</a> <a href=\"{b}/gone\">gone</a> <a href=\"{b}/hop\">hop</a> \
         <a href=\"{b}/slow\">slow</a> <a href=\"mailto:a@b.test\">mail</a> \
         <a href=\"file:///etc/passwd\">file</a> <a href=\"javascript:alert(1)\">js</a>"
    );
    smtp_into_sink(&sb, None, &rich_message(&links));
    let id = id_of(&sb, "Your receipt");

    // Nothing visits a link until we ask: viewing and scoring are offline.
    sb.json(&["mail", "show", &id]);
    sb.json(&["mail", "spam", &id]);
    assert!(
        seen.lock().unwrap().is_empty(),
        "links were visited without being asked"
    );

    // By default a loopback target is refused, and nothing is sent to it.
    let blocked = sb.json(&["mail", "check-links", &id]);
    for r in blocked["results"].as_array().unwrap() {
        assert_eq!(r["blocked"], true, "{r}");
        assert_eq!(r["error"], "blocked: private address");
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "a blocked target was contacted"
    );

    let started = std::time::Instant::now();
    let rep = sb.json(&["mail", "check-links", &id, "--allow-private"]);
    let took = started.elapsed();
    let rs = rep["results"].as_array().unwrap();
    assert_eq!(rs.len(), 4, "only the four http links are checked: {rep}");
    let by = |p: &str| {
        rs.iter()
            .find(|r| r["url"] == format!("{b}{p}"))
            .unwrap_or_else(|| panic!("{p} in {rep}"))
    };

    assert_eq!(by("/ok")["status"], 200);
    assert_eq!(by("/ok")["ok"], true);
    assert_eq!(by("/gone")["status"], 404);
    assert_eq!(by("/gone")["ok"], false);
    assert_eq!(by("/hop")["status"], 200);
    assert_eq!(by("/hop")["final_url"], format!("{b}/ok"));
    assert_eq!(by("/hop")["redirects"], 1);
    assert!(by("/slow")["status"].is_null());
    assert!(
        by("/slow")["error"].as_str().unwrap().contains("timed out"),
        "{rep}"
    );
    assert!(by("/ok")["ms"].is_u64());
    // Concurrent, and bounded by the 5 s timeout rather than the 9 s sleep.
    assert!(took < Duration::from_secs(8), "took {took:?}");

    for head in seen.lock().unwrap().iter() {
        let h = head.to_lowercase();
        assert!(
            !h.contains("cookie") && !h.contains("authorization"),
            "{head}"
        );
    }
}

// ----------------------------------------------------------------- forwarding

/// What a fake SMTP server received.
#[derive(Default, Clone)]
struct Received {
    transcript: String,
}

fn read_line_raw<R: Read>(r: &mut R) -> Option<String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        match r.read(&mut b) {
            Ok(1) => {
                out.push(b[0]);
                if b[0] == b'\n' {
                    return Some(String::from_utf8_lossy(&out).into_owned());
                }
            }
            _ => {
                return if out.is_empty() {
                    None
                } else {
                    Some(String::from_utf8_lossy(&out).into_owned())
                }
            }
        }
    }
}

/// Speak SMTP on `s` until QUIT. `caps` are the EHLO lines. Returns `true`
/// when the client asked for STARTTLS (so the caller can upgrade and continue).
fn session<S: Read + Write>(s: &mut S, caps: &[&str], rec: &mut Received, greet: bool) -> bool {
    if greet {
        let _ = s.write_all(b"220 fake-relay ready\r\n");
    }
    let mut in_data = false;
    while let Some(line) = read_line_raw(s) {
        rec.transcript.push_str(&line);
        if in_data {
            if line == ".\r\n" {
                in_data = false;
                s.write_all(b"250 2.0.0 queued as FWD123\r\n").unwrap();
            }
            continue;
        }
        let u = line.to_ascii_uppercase();
        if u.starts_with("EHLO") {
            for (i, c) in caps.iter().enumerate() {
                let sep = if i + 1 < caps.len() { '-' } else { ' ' };
                write!(s, "250{sep}{c}\r\n").unwrap();
            }
        } else if u.starts_with("STARTTLS") {
            s.write_all(b"220 go ahead\r\n").unwrap();
            return true;
        } else if u.starts_with("AUTH PLAIN") {
            s.write_all(b"235 2.7.0 ok\r\n").unwrap();
        } else if u.starts_with("DATA") {
            in_data = true;
            s.write_all(b"354 go\r\n").unwrap();
        } else if u.starts_with("QUIT") {
            s.write_all(b"221 bye\r\n").unwrap();
            break;
        } else {
            s.write_all(b"250 ok\r\n").unwrap();
        }
    }
    false
}

fn fake_smtp() -> (u16, std::thread::JoinHandle<Received>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let h = std::thread::spawn(move || {
        let mut rec = Received::default();
        // One connection per CLI call: `smtp test`, then `forward`.
        for _ in 0..2 {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            session(&mut s, &["fake-relay", "AUTH PLAIN LOGIN"], &mut rec, true);
        }
        rec
    });
    (port, h)
}

const PASSWORD: &str = "pw-Zx9!qL-not-in-output";

fn add_profile(sb: &Sandbox, port: u16, tls: &str) {
    let out = sb.paddock_with_stdin(
        &[
            "mail",
            "smtp",
            "add",
            "work",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--tls",
            tls,
            "--username",
            "ada",
            "--from",
            "relay@example.test",
            "--password-stdin",
        ],
        &format!("{PASSWORD}\n"),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Neither the password nor its wire encodings may appear in anything the CLI
/// printed or anything it wrote under the config directory (other than the
/// dedicated 0600 secret file).
fn assert_no_leak(sb: &Sandbox, outputs: &[&std::process::Output]) {
    let wire = B64.encode(format!("\0ada\0{PASSWORD}"));
    let needles = [PASSWORD.to_string(), B64.encode(PASSWORD), wire];
    for o in outputs {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        for n in &needles {
            assert!(
                !text.contains(n.as_str()),
                "secret leaked into CLI output: {text}"
            );
        }
    }
    for f in ["config.toml", "mail-smtp.toml"] {
        if let Ok(t) = std::fs::read_to_string(sb.paddock_dir().join(f)) {
            for n in &needles {
                assert!(!t.contains(n.as_str()), "secret written to {f}");
            }
        }
    }
}

#[test]
fn forwarding_resends_the_message_through_an_smtp_profile_without_leaking_the_password() {
    let sb = sandbox("mailfwd");
    sb.start_daemon();
    smtp_into_sink(
        &sb,
        Some("shop"),
        &rich_message("<a href=\"https://shop.test/r/1\">View</a>"),
    );
    let id = id_of(&sb, "Your receipt");
    let (port, server) = fake_smtp();

    add_profile(&sb, port, "none");
    let list = sb.paddock(&["mail", "smtp", "list", "--json"]);
    let listed: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(listed[0]["name"], "work");
    assert_eq!(listed[0]["has_password"], true);
    assert_eq!(listed[0]["tls"], "none");
    assert!(listed[0].get("password").is_none());

    let test = sb.paddock(&["mail", "smtp", "test", "work"]);
    assert!(
        test.status.success(),
        "{}",
        String::from_utf8_lossy(&test.stderr)
    );

    let fwd = sb.paddock(&[
        "mail",
        "forward",
        &id,
        "--to",
        "real@dest.test",
        "--smtp-profile",
        "work",
        "--json",
    ]);
    assert!(
        fwd.status.success(),
        "{}",
        String::from_utf8_lossy(&fwd.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&fwd.stdout).unwrap();
    assert_eq!(v["forwarded"], true);
    assert_eq!(v["to"][0], "real@dest.test");

    let rec = server.join().unwrap();
    let t = &rec.transcript;
    assert!(t.contains("MAIL FROM:<relay@example.test>\r\n"), "{t}");
    assert!(t.contains("RCPT TO:<real@dest.test>\r\n"), "{t}");
    assert!(t.contains("X-Forwarded-By: paddock"), "{t}");
    assert!(t.contains("Subject: Your receipt\r\n"), "{t}");
    assert!(
        t.contains("Content-ID: <logo@shop>"),
        "original parts preserved: {t}"
    );
    assert!(t.contains("JVBERi0xLjQK"), "attachment preserved: {t}");
    // The sink's own bookkeeping headers are not forwarded.
    assert!(!t.to_lowercase().contains("x-paddock-mailbox"), "{t}");
    assert!(!t.to_lowercase().contains("x-envelope-to"), "{t}");
    // The credential did go to the relay, and only there.
    assert!(
        t.contains(&format!(
            "AUTH PLAIN {}",
            B64.encode(format!("\0ada\0{PASSWORD}"))
        )),
        "{t}"
    );

    assert_no_leak(&sb, &[&list, &test, &fwd]);

    // Removing the profile removes the stored password too.
    let rm = sb.paddock(&["mail", "smtp", "remove", "work"]);
    assert!(rm.status.success());
    assert!(!sb.paddock_dir().join("secrets/smtp-work").exists());
}

#[test]
fn forwarding_needs_a_profile_and_a_valid_recipient() {
    let sb = sandbox("mailfwd2");
    sb.start_daemon();
    smtp_into_sink(&sb, None, &rich_message(""));
    let id = id_of(&sb, "Your receipt");

    let none = sb.paddock(&["mail", "forward", &id, "--to", "a@b.test"]);
    assert!(!none.status.success());
    assert!(String::from_utf8_lossy(&none.stderr).contains("SMTP profile"));

    let (port, _server) = fake_smtp();
    add_profile(&sb, port, "none");
    let bad = sb.paddock(&[
        "mail",
        "forward",
        &id,
        "--to",
        "a@b.test\r\nRCPT TO:<x@y.test>",
        "--smtp-profile",
        "work",
    ]);
    assert!(!bad.status.success());
    let bad = sb.paddock(&[
        "mail",
        "forward",
        &id,
        "--to",
        "not-an-address",
        "--smtp-profile",
        "work",
    ]);
    assert!(!bad.status.success());
    assert_no_leak(&sb, &[&none, &bad]);
}

#[test]
fn a_failed_login_does_not_echo_the_password() {
    let sb = sandbox("mailfwd3");
    sb.start_daemon();
    // A relay that rejects AUTH and (badly) echoes what it was sent.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.write_all(b"220 hi\r\n").unwrap();
        while let Some(line) = read_line_raw(&mut s) {
            if line.to_ascii_uppercase().starts_with("EHLO") {
                s.write_all(b"250-hi\r\n250 AUTH PLAIN\r\n").unwrap();
            } else if line.to_ascii_uppercase().starts_with("AUTH") {
                write!(s, "535 5.7.8 bad credentials: {}", line.trim_end()).unwrap();
                s.write_all(b"\r\n").unwrap();
                break;
            }
        }
    });
    add_profile(&sb, port, "none");
    let t = sb.paddock(&["mail", "smtp", "test", "work"]);
    assert!(!t.status.success());
    assert!(
        String::from_utf8_lossy(&t.stderr).contains("535"),
        "{}",
        String::from_utf8_lossy(&t.stderr)
    );
    assert_no_leak(&sb, &[&t]);
}

// -------------------------------------------------------------------- TLS

fn tls_material() -> (
    String,
    rustls::pki_types::CertificateDer<'static>,
    rustls::pki_types::PrivateKeyDer<'static>,
) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&leaf_key, &ca, &ca_key)
        .unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(leaf_key.serialize_der()).unwrap();
    (ca.pem(), leaf.der().clone(), key)
}

fn server_tls(
    cert: rustls::pki_types::CertificateDer<'static>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> Arc<rustls::ServerConfig> {
    Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap(),
    )
}

/// `implicit`: TLS from the first byte; otherwise STARTTLS.
fn tls_forward_roundtrip(implicit: bool, label: &str) {
    let sb = sandbox(label);
    sb.start_daemon();
    smtp_into_sink(&sb, None, &rich_message(""));
    let id = id_of(&sb, "Your receipt");

    let (ca_pem, cert, key) = tls_material();
    let ca_path = sb.root.join("ca.pem");
    std::fs::write(&ca_path, ca_pem).unwrap();
    sb.set_env("PADDOCK_SMTP_CA_FILE", ca_path.to_str().unwrap());
    let cfg = server_tls(cert, key);

    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let mut rec = Received::default();
        let (mut tcp, _) = l.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        if implicit {
            let conn = rustls::ServerConnection::new(cfg).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            session(&mut tls, &["relay", "AUTH PLAIN"], &mut rec, true);
        } else {
            let upgrade = session(&mut tcp, &["relay", "STARTTLS"], &mut rec, true);
            assert!(upgrade, "client never asked for STARTTLS");
            let conn = rustls::ServerConnection::new(cfg).unwrap();
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            session(&mut tls, &["relay", "AUTH PLAIN"], &mut rec, false);
        }
        rec
    });

    add_profile(&sb, port, if implicit { "tls" } else { "starttls" });
    let fwd = sb.paddock(&[
        "mail",
        "forward",
        &id,
        "--to",
        "real@dest.test",
        "--smtp-profile",
        "work",
    ]);
    assert!(
        fwd.status.success(),
        "{}",
        String::from_utf8_lossy(&fwd.stderr)
    );
    let t = server.join().unwrap().transcript;
    assert!(t.contains("RCPT TO:<real@dest.test>"), "{t}");
    assert!(t.contains("X-Forwarded-By: paddock"), "{t}");
    assert!(t.contains("AUTH PLAIN"), "{t}");
    assert_no_leak(&sb, &[&fwd]);
}

#[test]
fn forwards_over_implicit_tls() {
    tls_forward_roundtrip(true, "mailtls");
}

#[test]
fn forwards_over_starttls() {
    tls_forward_roundtrip(false, "mailstarttls");
}

#[test]
fn an_untrusted_certificate_is_refused_before_credentials_are_sent() {
    let sb = sandbox("mailtlsbad");
    sb.start_daemon();
    smtp_into_sink(&sb, None, &rich_message(""));
    let id = id_of(&sb, "Your receipt");
    let (_ca, cert, key) = tls_material(); // CA deliberately not trusted
    let cfg = server_tls(cert, key);
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (tcp, _) = l.accept().unwrap();
        tcp.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let conn = rustls::ServerConnection::new(cfg).unwrap();
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        let mut rec = Received::default();
        session(&mut tls, &["relay", "AUTH PLAIN"], &mut rec, true);
        rec
    });
    add_profile(&sb, port, "tls");
    let fwd = sb.paddock(&[
        "mail",
        "forward",
        &id,
        "--to",
        "real@dest.test",
        "--smtp-profile",
        "work",
    ]);
    assert!(!fwd.status.success());
    let rec = server.join().unwrap();
    assert!(!rec.transcript.contains("AUTH"), "{}", rec.transcript);
    assert_no_leak(&sb, &[&fwd]);
}
