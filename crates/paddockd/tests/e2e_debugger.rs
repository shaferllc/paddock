//! The browser step debugger against a real `paddockd`: `paddock debug on`, a fake Xdebug that
//! speaks DBGp over TCP (break, step, variables, breakpoints, queueing, idle detach), and every
//! refusal (no token, cross-site, outside the site root, code in a watch or condition).
#![cfg(unix)]

mod common;
use common::*;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

// ------------------------------------------------------------------ viewer client

fn viewer(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    site: &str,
    body: Option<&Value>,
) -> (u16, Value) {
    let port = sb.ports.dumps;
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    let origin = if method == "POST" {
        format!("Origin: http://127.0.0.1:{port}\r\n")
    } else {
        String::new()
    };
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nSec-Fetch-Site: {site}\r\n{origin}{tok}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        serde_json::from_str(rest).unwrap_or(Value::String(rest.to_string())),
    )
}

struct Api<'a> {
    sb: &'a Sandbox,
    token: String,
}

impl Api<'_> {
    fn post(&self, path: &str, body: Value) -> Value {
        let (st, v) = viewer(
            self.sb,
            "POST",
            path,
            Some(&self.token),
            "same-origin",
            Some(&body),
        );
        assert_eq!(st, 200, "{path}: {v}\n{}", self.sb.log_tail());
        v
    }
    fn state(&self) -> Value {
        viewer(self.sb, "GET", "/debugger.json", None, "same-origin", None).1
    }
    fn wait(&self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let s = self.state();
            if f(&s) {
                return s;
            }
            assert!(
                Instant::now() < end,
                "timed out waiting for {what}: {s}\n{}",
                self.sb.log_tail()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    fn act(&self, cmd: &str) {
        assert_eq!(
            self.post("/debugger/action", json!({"cmd": cmd}))["ok"],
            true,
            "{cmd}"
        );
    }
    fn at_line(&self, line: u64) -> Value {
        self.wait(&format!("a break at line {line}"), |s| {
            s["session"]["state"] == "break" && s["session"]["line"] == line
        })
    }
}

// ------------------------------------------------------------------ fake Xdebug

struct Stop {
    line: u32,
    stack: Vec<(u32, &'static str)>,
}

struct Fake {
    log: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn saw(&self, prefix: &str) -> bool {
        self.log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with(prefix))
    }
    fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
    fn wait_saw(&self, prefix: &str) {
        let end = Instant::now() + Duration::from_secs(15);
        while !self.saw(prefix) {
            assert!(
                Instant::now() < end,
                "the fake Xdebug never received `{prefix}`: {:?}",
                self.lines()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn frame(xml: &str) -> Vec<u8> {
    let full = format!("<?xml version=\"1.0\" encoding=\"iso-8859-1\"?>\n{xml}");
    let mut v = format!("{}\0{full}\0", full.len()).into_bytes();
    v.shrink_to_fit();
    v
}

fn arg<'a>(cmd: &'a str, flag: &str) -> Option<&'a str> {
    let mut it = cmd.split(' ');
    while let Some(t) = it.next() {
        if t == flag {
            return it.next();
        }
    }
    None
}

/// Connect like Xdebug does and play `stops` back as the debugger steps through them.
fn fake_xdebug(port: u16, file: &str, stops: Vec<Stop>) -> Fake {
    let log = Arc::new(Mutex::new(Vec::new()));
    let (l2, file) = (log.clone(), file.to_string());
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(&frame(&format!(
        "<init xmlns=\"urn:debugger_protocol_v1\" fileuri=\"file://{file}\" language=\"PHP\" protocol_version=\"1.0\" idekey=\"PADDOCK\"><engine version=\"3.3.0\"><![CDATA[Xdebug]]></engine></init>"
    )))
    .unwrap();
    std::thread::spawn(move || {
        let (mut idx, mut bps, mut buf): (Option<usize>, Vec<u32>, Vec<u8>) =
            (None, vec![], vec![]);
        let mut tmp = [0u8; 4096];
        loop {
            let Some(nul) = buf.iter().position(|b| *b == 0) else {
                match s.read(&mut tmp) {
                    Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                    _ => return,
                }
                continue;
            };
            let cmd = String::from_utf8_lossy(&buf[..nul]).into_owned();
            buf.drain(..=nul);
            l2.lock().unwrap().push(cmd.clone());
            let (name, tx) = (
                cmd.split(' ').next().unwrap_or("").to_string(),
                arg(&cmd, "-i").unwrap_or("0").to_string(),
            );
            let head = format!("<response xmlns=\"urn:debugger_protocol_v1\" command=\"{name}\" transaction_id=\"{tx}\"");
            let next_stop = |from: Option<usize>, only_bps: bool, bps: &[u32]| {
                (from.map_or(0, |i| i + 1)..stops.len())
                    .find(|i| !only_bps || bps.contains(&stops[*i].line))
            };
            let xml = match name.as_str() {
                "breakpoint_set" => {
                    bps.push(arg(&cmd, "-n").unwrap().parse().unwrap());
                    format!("{head} id=\"{}\" state=\"enabled\"/>", 1000 + bps.len())
                }
                "run" | "step_into" | "step_over" | "step_out" => {
                    idx = next_stop(idx, name == "run" && !bps.is_empty(), &bps);
                    let st = if idx.is_some() { "break" } else { "stopping" };
                    if idx.is_none() {
                        idx = Some(stops.len());
                    }
                    format!("{head} status=\"{st}\" reason=\"ok\"/>")
                }
                "stack_get" => {
                    let frames: String = stops[idx.unwrap()]
                        .stack
                        .iter()
                        .enumerate()
                        .map(|(i, (ln, w))| format!("<stack where=\"{w}\" level=\"{i}\" type=\"file\" filename=\"file://{file}\" lineno=\"{ln}\"/>"))
                        .collect();
                    format!("{head}>{frames}</response>")
                }
                "context_get" if arg(&cmd, "-c") == Some("0") => format!(
                    "{head} context=\"0\"><property name=\"$name\" fullname=\"$name\" type=\"string\" size=\"5\" encoding=\"base64\"><![CDATA[{}]]></property>\
                     <property name=\"$n\" fullname=\"$n\" type=\"int\"><![CDATA[{}]]></property>\
                     <property name=\"$items\" fullname=\"$items\" type=\"array\" children=\"1\" numchildren=\"3\" page=\"0\" pagesize=\"32\">\
                     <property name=\"0\" fullname=\"$items[0]\" type=\"int\"><![CDATA[10]]></property></property></response>",
                    b64("world"),
                    stops[idx.unwrap()].line
                ),
                "context_get" => format!("{head} context=\"1\"/>"),
                "property_get" => match arg(&cmd, "-n") {
                    Some("$items") => format!(
                        "{head}><property name=\"$items\" fullname=\"$items\" type=\"array\" children=\"1\" numchildren=\"3\">{}</property></response>",
                        (0..3).map(|i| format!("<property name=\"{i}\" fullname=\"$items[{i}]\" type=\"int\"><![CDATA[{}]]></property>", 10 + i)).collect::<String>()
                    ),
                    _ => format!("{head}><error code=\"300\"><message><![CDATA[can not get property]]></message></error></response>"),
                },
                "detach" | "stop" => {
                    let _ = s.write_all(&frame(&format!("{head} status=\"stopped\" reason=\"ok\"/>")));
                    return;
                }
                _ => format!("{head} success=\"1\"/>"),
            };
            if s.write_all(&frame(&xml)).is_err() {
                return;
            }
        }
    });
    Fake { log }
}

const INDEX: &str = "<?php\n$name = 'world';\n$items = [10, 11, 12];\nfunction greet($who) {\n    return \"hi $who\";\n}\n$out = greet($name);\necho $out;\n";

fn stops() -> Vec<Stop> {
    vec![
        Stop {
            line: 2,
            stack: vec![(2, "{main}")],
        },
        Stop {
            line: 3,
            stack: vec![(3, "{main}")],
        },
        Stop {
            line: 7,
            stack: vec![(7, "{main}")],
        },
        Stop {
            line: 5,
            stack: vec![(5, "greet"), (7, "{main}")],
        },
        Stop {
            line: 8,
            stack: vec![(8, "{main}")],
        },
    ]
}

#[test]
fn step_debug_session_end_to_end() {
    let sb = Sandbox::new("dbgr");
    sb.set_env("PADDOCK_DEBUG_IDLE_SECS", "4");
    sb.start_daemon();
    let dir = sb.static_site("dbg", "x");
    std::fs::write(dir.join("index.php"), INDEX).unwrap();
    std::fs::write(dir.join(".env"), "APP_KEY=secret").unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "dbg"]);
    let index = dir
        .canonicalize()
        .unwrap()
        .join("index.php")
        .to_string_lossy()
        .into_owned();
    let token = std::fs::read_to_string(sb.root.join("r/paddock/tinker-token"))
        .expect("token file")
        .trim()
        .to_string();
    let api = Api {
        sb: &sb,
        token: token.clone(),
    };

    // Off by default; the page is served and the state is readable without a token.
    assert!(sb.paddock_ok(&["debug", "status"]).contains("Off"));
    assert_eq!(api.state()["listening"], false);
    assert_eq!(
        viewer(&sb, "GET", "/debugger", None, "same-origin", None).0,
        200
    );

    // A port that is taken is reported, with an alternative to use instead.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    let out = sb.paddock(&["debug", "on", "--port", &busy.to_string()]);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        !out.status.success() && err.contains("in use") && err.contains("paddock debug on --port"),
        "{err}"
    );
    assert_eq!(api.state()["listening"], false);
    drop(taken);

    let port = free_port();
    let out = sb.paddock_ok(&["debug", "on", "--port", &port.to_string()]);
    assert!(out.contains(&format!("127.0.0.1:{port}")), "{out}");
    let st = api.state();
    assert_eq!(
        (st["listening"].clone(), st["port"].clone()),
        (json!(true), json!(port))
    );
    assert!(sb
        .paddock_ok(&["debug", "status"])
        .contains(&format!("Listening on 127.0.0.1:{port}")));

    // Guards: every action needs the token and a same-origin browser.
    for (m, p) in [
        ("POST", "/debugger/action"),
        ("POST", "/debugger/listen"),
        ("POST", "/debugger/breakpoint"),
        ("POST", "/debugger/prop"),
        ("GET", "/debugger/source?file=/etc/hosts"),
    ] {
        assert_eq!(
            viewer(&sb, m, p, None, "same-origin", Some(&json!({}))).0,
            403,
            "{p} without a token"
        );
        assert_eq!(
            viewer(&sb, m, p, Some(&token), "cross-site", Some(&json!({}))).0,
            403,
            "{p} cross-site"
        );
        assert_eq!(
            viewer(&sb, m, p, Some("0000"), "same-origin", Some(&json!({}))).0,
            403,
            "{p} wrong token"
        );
    }

    // Source reads stay inside the site and skip dotfiles and non-source extensions.
    let src = |f: &str| {
        let enc: String = f.bytes().map(|b| format!("%{b:02X}")).collect();
        viewer(
            &sb,
            "GET",
            &format!("/debugger/source?file={enc}"),
            Some(&token),
            "same-origin",
            None,
        )
        .1
    };
    let ok = src(&index);
    assert!(
        ok["ok"] == true
            && ok["text"].as_str().unwrap().contains("greet($name)")
            && ok["site"] == "dbg",
        "{ok}"
    );
    for bad in [
        dir.join(".env").to_string_lossy().into_owned(),
        "/etc/hosts".into(),
        "/etc/passwd".into(),
        format!("{}/../../etc/hosts", dir.display()),
        "index.php".into(),
    ] {
        assert_eq!(src(&bad)["ok"], false, "{bad}");
    }

    // Breakpoints: code in a condition, files outside the site and bad lines are refused.
    let bp = |v: Value| api.post("/debugger/breakpoint", v);
    assert_eq!(
        bp(json!({"op": "add", "file": "/etc/hosts", "line": 1}))["ok"],
        false
    );
    assert_eq!(
        bp(json!({"op": "add", "file": index, "line": 0}))["ok"],
        false
    );
    assert_eq!(
        bp(json!({"op": "add", "file": index, "line": 7, "cond": "system('id') == 1"}))["ok"],
        false
    );
    assert_eq!(
        bp(json!({"op": "add", "file": index, "line": 7, "cond": "$n > 1"}))["ok"],
        true
    );
    assert_eq!(api.state()["breakpoints"][0]["cond"], "$n > 1");

    // A session: runs to the breakpoint at line 7 (conditional, sent as base64 data).
    let x1 = fake_xdebug(port, &index, stops());
    let s = api.at_line(7);
    assert_eq!(s["session"]["file"], json!(index));
    assert_eq!(s["session"]["site"], "dbg");
    assert_eq!(s["session"]["locals"][0]["name"], "$name");
    assert_eq!(s["session"]["locals"][0]["value"], "world");
    assert_eq!(s["session"]["locals"][2]["num"], 3);
    let set = x1
        .lines()
        .into_iter()
        .find(|l| l.starts_with("breakpoint_set"))
        .expect("breakpoint_set sent");
    assert!(
        set.contains("-t conditional")
            && set.contains("-n 7")
            && set.ends_with(&format!("-- {}", b64("$n > 1"))),
        "{set}"
    );

    // Variables: lazy lookup by validated path; code is refused before it reaches Xdebug.
    let p = api.post(
        "/debugger/prop",
        json!({"name": "$items", "ctx": 0, "depth": 0, "page": 0}),
    );
    assert_eq!(
        p["props"][0]["children"].as_array().unwrap().len(),
        3,
        "{p}"
    );
    for bad in [
        "system('id')",
        "$a->b()",
        "$a; phpinfo()",
        "$a b",
        "`ls`",
        "$a[$b]",
    ] {
        assert_eq!(
            api.post(
                "/debugger/prop",
                json!({"name": bad, "ctx": 0, "depth": 0, "page": 0})
            )["ok"],
            false,
            "{bad}"
        );
    }
    assert_eq!(
        api.post(
            "/debugger/prop",
            json!({"name": "$nope", "ctx": 0, "depth": 0, "page": 0})
        )["ok"],
        false
    );
    assert!(
        !x1.lines().iter().any(|l| l.contains("system")
            || l.contains("phpinfo")
            || l.starts_with("eval")
            || l.starts_with("property_set")),
        "{:?}",
        x1.lines()
    );

    // Step into the function, out, then continue to the end.
    api.act("into");
    let s = api.at_line(5);
    assert_eq!(s["session"]["stack"].as_array().unwrap().len(), 2);
    assert_eq!(s["session"]["stack"][0]["where"], "greet");
    api.act("out");
    api.at_line(8);
    api.act("continue");
    let s = api.wait("the request to finish", |s| {
        s["session"]["state"] == "ended"
    });
    assert!(
        s["session"]["reason"]
            .as_str()
            .unwrap()
            .contains("finished"),
        "{s}"
    );
    assert_eq!(
        api.post("/debugger/action", json!({"cmd": "continue"}))["ok"],
        false,
        "no session to act on"
    );

    // Queue: a second request waits while the first is driven, then takes over on Stop.
    let id = api.state()["breakpoints"][0]["id"].clone();
    assert_eq!(bp(json!({"op": "remove", "id": id}))["ok"], true);
    let a = fake_xdebug(port, &index, stops());
    api.at_line(2);
    let b = fake_xdebug(port, &index, stops());
    api.wait("one queued session", |s| s["queue"] == 1);
    api.act("over");
    api.at_line(3);
    api.act("stop");
    a.wait_saw("stop");
    api.wait("the queued session to start", |s| {
        s["queue"] == 0 && s["session"]["state"] == "break"
    });
    api.at_line(2);
    assert!(b.saw("step_into"));

    // Idle: nobody acts for the limit, so the session is detached and PHP can finish.
    b.wait_saw("detach");
    let s = api.wait("the idle detach", |s| s["session"]["state"] == "ended");
    assert!(
        s["session"]["reason"].as_str().unwrap().contains("idle"),
        "{s}"
    );

    // A connection that is not DBGp, and a hostile length, are dropped; the listener survives.
    let mut junk = TcpStream::connect(("127.0.0.1", port)).unwrap();
    junk.write_all(b"99999999999\0<init/>\0").unwrap();
    let mut huge = TcpStream::connect(("127.0.0.1", port)).unwrap();
    huge.write_all(b"<init/>").unwrap();
    api.wait("the junk to be logged", |s| {
        s["events"].to_string().contains("did not speak DBGp")
    });
    let c = fake_xdebug(port, &index, stops());
    api.at_line(2);
    api.act("detach");
    c.wait_saw("detach");

    // Off: the port is free again for an IDE.
    api.wait("the session to end", |s| s["session"]["state"] == "ended");
    sb.paddock_ok(&["debug", "off"]);
    assert_eq!(api.state()["listening"], false);
    assert!(
        TcpListener::bind(("127.0.0.1", port)).is_ok(),
        "the port is released"
    );
}

/// The same with the real Xdebug: a request is paused, stepped and finished,
/// and Paddock's own warm-up request never reaches the debugger.
#[test]
fn a_real_xdebug_session_pauses_the_site_not_the_warm_up() {
    let sb = Sandbox::new("dbgreal");
    sb.start_daemon();
    let dir = sb.static_site("real", "x");
    std::fs::remove_file(dir.join("index.html")).unwrap();
    std::fs::write(
        dir.join("index.php"),
        "<?php\n$a = 1;\n$b = $a + 1;\necho $b;\n",
    )
    .unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "real"]);
    if sb.json(&["sites"])[0]["xdebug_installed"] != true {
        return skip("Xdebug is not installed for the default PHP");
    }
    let token = std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).unwrap();
    let api = Api {
        sb: &sb,
        token: token.trim().to_string(),
    };
    let port = free_port().to_string();
    sb.paddock_ok(&["xdebug", "port", &port]);
    sb.paddock_ok(&["debug", "on", "--port", &port]);
    // Starts a new php-fpm master, which is warmed up straight away.
    sb.paddock_ok(&["xdebug", "on", "real"]);
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(api.state()["session"], Value::Null, "{}", api.state());

    std::thread::scope(|s| {
        let request = s.spawn(|| sb.get("real.test", "/"));
        let paused = api.at_line(2);
        let file = paused["session"]["file"].as_str().unwrap();
        assert!(file.ends_with("index.php"), "{paused}");
        api.act("over");
        api.at_line(3);
        api.act("over");
        let at = api.at_line(4);
        assert!(at["session"]["locals"].to_string().contains("$b"), "{at}");
        api.act("continue");
        assert_eq!(request.join().unwrap().0, 200);
    });
}
