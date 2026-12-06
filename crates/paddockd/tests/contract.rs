//! Contract tests: what the UI expects from `paddock <cmd> --json` is what the
//! real CLI and daemon emit.
//!
//! One sandbox daemon (scratch HOME, free ports, see `common`) is given
//! realistic state (a static site, a Laravel-looking project with a fake
//! `artisan`, a SQLite `.env`, captured requests, a delivered email, ...), then
//! every JSON surface the app reads is run for real. Each output is
//! normalised (machine paths, ids, timestamps, long lists) and written to
//! `app/tests/contracts/<name>.json`; `app/tests/contracts.spec.ts` then holds
//! the dev-mode mocks (`app/src/lib/mock*.ts`) to the same keys and types.
//!
//! * Missing golden file: written. `UPDATE_CONTRACTS=1`: rewritten.
//! * Otherwise the live output must still have the golden's shape (keys and
//!   types), so a CLI change that is not reflected in the goldens (and so in
//!   the mock check) fails here.
//! * Surfaces that need an engine, PHP or git that isn't installed are skipped
//!   and their golden is left alone.
#![cfg(unix)]

mod common;
use common::*;

use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- goldens

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../app/tests/contracts")
}

fn update_mode() -> bool {
    std::env::var("UPDATE_CONTRACTS").is_ok_and(|v| v == "1")
}

/// Keys whose numeric value changes run to run (the type is what matters).
const VOLATILE: &[&str] = &[
    "ts",
    "at_ms",
    "created_unix",
    "pid",
    "pgid",
    "port",
    "up_secs",
    "window_secs",
    "expires_in_secs",
    "accepted_conn",
    "uptime",
    "duration_ms",
    "ms",
    "delta_ms",
    "original_ms",
    "replay_ms",
    "size",
    "raw_size",
    "bytes",
    "percent",
    "started",
    "next_run",
    "listen_queue",
    "total",
    "idle",
    "active",
    "load",
];

/// Free-form maps: only "is an object" is part of the contract.
const OPAQUE: &[&str] = &["env"];

struct Norm {
    roots: Vec<String>,
    real_home: Option<String>,
    lan_ip: std::cell::RefCell<Option<String>>,
    /// The sandbox's listener ports, as they appear in URLs (`http://shop.test:61032`).
    ports: Vec<u16>,
}

impl Norm {
    fn string(&self, key: &str, s: &str) -> String {
        if key == "lan_ip" {
            return "<LAN_IP>".into();
        }
        let mut out = s.to_string();
        for r in &self.roots {
            out = out.replace(r.as_str(), "<SANDBOX>");
        }
        if let Some(h) = &self.real_home {
            out = out.replace(h.as_str(), "<HOME>");
        }
        if let Some(ip) = self.lan_ip.borrow().as_ref() {
            out = out.replace(ip.as_str(), "<LAN_IP>");
        }
        // Ports on the LAN address (the device helper and its per-site legs) are picked per run.
        let mut res = String::new();
        let mut rest = out.as_str();
        while let Some(i) = rest.find("<LAN_IP>:") {
            res.push_str(&rest[..i + 9]);
            let tail = &rest[i + 9..];
            let n = tail.bytes().take_while(u8::is_ascii_digit).count();
            if n > 0 {
                res.push_str("<PORT>");
            }
            rest = &tail[n..];
        }
        res.push_str(rest);
        out = res;
        for p in &self.ports {
            out = out.replace(&format!(":{p}"), ":<PORT>");
        }
        // ISO-8601 timestamps.
        let b = out.as_bytes();
        if b.len() >= 19 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' && b[13] == b':' {
            return "<TIMESTAMP>".into();
        }
        // Snapshot ids: 20261203T191007Z[-label].
        if b.len() >= 16
            && b[8] == b'T'
            && b[15] == b'Z'
            && b[..8].iter().all(u8::is_ascii_digit)
            && b[9..15].iter().all(u8::is_ascii_digit)
        {
            return format!("<TIMESTAMP>Z{}", &out[16..]);
        }
        // Mail ids: <epoch-nanos>-<n>.
        if let Some((a, c)) = out.split_once('-') {
            if a.len() >= 10
                && a.bytes().all(|x| x.is_ascii_digit())
                && c.bytes().all(|x| x.is_ascii_digit())
            {
                return "<MAILID>".into();
            }
        }
        // Per-run token in the device helper's LAN URLs.
        if let Some(i) = out.find("/__paddock/") {
            out.truncate(i + "/__paddock/".len());
            out.push_str("<TOKEN>");
        }
        // `recent_access` lines start with a wall-clock time.
        let b = out.as_bytes();
        if b.len() > 9 && b[2] == b':' && b[5] == b':' && b[8] == b' ' {
            out = format!("<HH:MM:SS> {}", &out[9..]);
        }
        out
    }

    fn value(&self, key: &str, v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let mut o = Map::new();
                for (k, x) in m {
                    o.insert(k.clone(), self.value(k, x));
                }
                Value::Object(o)
            }
            // Three elements keep the shape (and any optional keys) without
            // bloating the fixtures with whatever this machine has installed.
            Value::Array(a) => Value::Array(a.iter().take(3).map(|x| self.value(key, x)).collect()),
            Value::String(s) => Value::String(self.string(key, s)),
            Value::Number(n) if VOLATILE.contains(&key) => {
                if n.is_f64() {
                    json!(0.0)
                } else {
                    json!(0)
                }
            }
            other => other.clone(),
        }
    }
}

// ----------------------------------------------------------------- shapes

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Merge two values keeping only what both have (keys present in both, the
/// non-null side of a null). Collapses an array to its common element shape.
fn common(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Null, x) | (x, Value::Null) => x.clone(),
        (Value::Object(x), Value::Object(y)) => {
            let mut o = Map::new();
            for (k, v) in x {
                if let Some(w) = y.get(k) {
                    o.insert(k.clone(), common(v, w));
                }
            }
            Value::Object(o)
        }
        (Value::Array(x), Value::Array(y)) => match (x.first(), y.first()) {
            (Some(p), Some(q)) => Value::Array(vec![common(p, q)]),
            (Some(_), None) => a.clone(),
            _ => b.clone(),
        },
        _ => a.clone(),
    }
}

fn collapse(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            Value::Object(m.iter().map(|(k, x)| (k.clone(), collapse(x))).collect())
        }
        Value::Array(a) => {
            let mut it = a.iter().map(collapse);
            match it.next() {
                None => Value::Array(vec![]),
                Some(first) => Value::Array(vec![it.fold(first, |acc, x| common(&acc, &x))]),
            }
        }
        x => x.clone(),
    }
}

/// `exp` must be satisfied by `act`: every key in `exp` exists in `act` with
/// the same JSON type. Null on either side and empty arrays are not judged.
fn compat(exp: &Value, act: &Value, path: &str, errs: &mut Vec<String>) {
    if exp.is_null() || act.is_null() {
        return;
    }
    if kind(exp) != kind(act) {
        errs.push(format!("{path}: expected {}, got {}", kind(exp), kind(act)));
        return;
    }
    match (exp, act) {
        (Value::Object(e), Value::Object(a)) => {
            if OPAQUE.iter().any(|o| path.ends_with(&format!(".{o}"))) {
                return;
            }
            for (k, v) in e {
                match a.get(k) {
                    None => errs.push(format!("{path}.{k}: missing")),
                    Some(w) => compat(v, w, &format!("{path}.{k}"), errs),
                }
            }
        }
        (Value::Array(e), Value::Array(a)) => {
            if let (Some(p), Some(q)) = (e.first(), a.first()) {
                compat(p, q, &format!("{path}[]"), errs);
            }
        }
        _ => {}
    }
}

fn check_both_ways(golden: &Value, live: &Value, name: &str) {
    let (g, l) = (collapse(golden), collapse(live));
    let mut errs = Vec::new();
    compat(&g, &l, "$", &mut errs);
    let mut new_keys = Vec::new();
    compat(&l, &g, "$", &mut new_keys);
    assert!(
        errs.is_empty() && new_keys.is_empty(),
        "app/tests/contracts/{name}.json no longer matches what the CLI emits.\n\
         golden has but CLI lacks: {errs:?}\nCLI has but golden lacks: {new_keys:?}\n\
         Update the mocks/UI as needed, then run with UPDATE_CONTRACTS=1."
    );
}

// ---------------------------------------------------- what the UI reads

/// `path:type` where path is dot-separated keys and `[]` fans out over an
/// array. A trailing `?` on the type allows null. Elements of an empty array
/// are not checked (nothing to read).
fn need(v: &Value, name: &str, specs: &[&str]) {
    for spec in specs {
        let (path, ty) = spec.rsplit_once(':').expect("spec is path:type");
        let (ty, nullable) = ty.strip_suffix('?').map_or((ty, false), |t| (t, true));
        let mut cur: Vec<&Value> = vec![v];
        for part in path.split('.') {
            let (mut key, mut depth) = (part, 0);
            while let Some(k) = key.strip_suffix("[]") {
                key = k;
                depth += 1;
            }
            let mut next = Vec::new();
            for c in cur {
                let child = if key.is_empty() {
                    c
                } else {
                    c.get(key).unwrap_or_else(|| {
                        panic!("{name}: the UI reads `{path}` but `{key}` is missing in {c}")
                    })
                };
                let mut level = vec![child];
                for _ in 0..depth {
                    level = level
                        .into_iter()
                        .flat_map(|x| {
                            x.as_array()
                                .unwrap_or_else(|| panic!("{name}: `{path}`: not an array"))
                                .iter()
                        })
                        .collect();
                }
                next.extend(level);
            }
            cur = next;
        }
        for c in cur {
            if c.is_null() && nullable {
                continue;
            }
            assert!(
                ty == "any" || kind(c) == ty,
                "{name}: the UI reads `{path}` as {ty}, the CLI gave {} ({c})",
                kind(c)
            );
        }
    }
}

// ---------------------------------------------------------------- helpers

struct Rec<'a> {
    sb: &'a Sandbox,
    norm: Norm,
    wrote: std::cell::RefCell<Vec<String>>,
    skipped: std::cell::RefCell<Vec<String>>,
}

impl Rec<'_> {
    /// Run `paddock <args> --json`; None when the command fails.
    fn try_run(&self, args: &[&str]) -> Option<Value> {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.sb.paddock(&a);
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        Some(serde_json::from_str(text.trim()).unwrap_or_else(|e| {
            panic!("paddock {a:?}: not JSON ({e}): {text}");
        }))
    }

    fn run(&self, args: &[&str]) -> Value {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.sb.paddock(&a);
        assert!(
            out.status.success(),
            "paddock {a:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        serde_json::from_str(text.trim())
            .unwrap_or_else(|e| panic!("paddock {a:?}: not JSON ({e}): {text}"))
    }

    fn save(&self, name: &str, live: &Value) {
        let normed = self.norm.value("", live);
        let path = golden_dir().join(format!("{name}.json"));
        if update_mode() || !path.exists() {
            std::fs::create_dir_all(golden_dir()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&normed).unwrap() + "\n").unwrap();
            self.wrote.borrow_mut().push(name.to_string());
        } else {
            let golden: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            check_both_ways(&golden, &normed, name);
        }
    }

    /// Capture a surface that must work here.
    fn capture(&self, name: &str, args: &[&str]) -> Value {
        let v = self.run(args);
        self.save(name, &v);
        v
    }

    /// Capture a surface that may legitimately be unavailable (no engine, no
    /// PHP...): skipped, golden untouched.
    fn capture_opt(&self, name: &str, args: &[&str], why: &str) -> Option<Value> {
        match self.try_run(args) {
            Some(v) => {
                self.save(name, &v);
                Some(v)
            }
            None => {
                skip(&format!("{name}: {why}"));
                self.skipped.borrow_mut().push(name.to_string());
                None
            }
        }
    }
}

/// Deliver one message to the sandbox's SMTP sink.
fn send_mail(port: u16, subject: &str) {
    let mut s = TcpStream::connect(("127.0.0.1", port)).expect("smtp connect");
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut reply = || loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 || line.as_bytes().get(3) == Some(&b' ') {
            break;
        }
    };
    reply(); // 220 greeting
    for cmd in [
        "EHLO contract.test\r\n".to_string(),
        "MAIL FROM:<app@shop.test>\r\n".to_string(),
        "RCPT TO:<ada@example.com>\r\n".to_string(),
        "DATA\r\n".to_string(),
        format!(
            "From: app@shop.test\r\nTo: ada@example.com\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\nSubject: {subject}\r\n\r\nReset: https://shop.test/reset/abc\r\n.\r\n"
        ),
        "QUIT\r\n".to_string(),
    ] {
        s.write_all(cmd.as_bytes()).unwrap();
        reply();
    }
}

fn write(path: PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

// ------------------------------------------------------------------ test

#[test]
fn ui_json_contracts() {
    let sb = Sandbox::new("contract");

    // Fixtures on disk, before the daemon starts.
    let docs = sb.static_site("docs", "<h1>docs</h1>");
    let shop = sb.root.join("sites/shop");
    write(
        shop.join("composer.json"),
        r#"{"name":"acme/shop","require":{"php":"^8.2","laravel/framework":"^12.0"}}"#,
    );
    write(shop.join("public/index.php"), "<?php echo 'ok';\n");
    write(shop.join("paddock-preload.php"), "<?php\n");
    write(
        shop.join(".env"),
        "APP_NAME=Shop\nDB_CONNECTION=sqlite\nQUEUE_CONNECTION=database\n",
    );
    write(shop.join("database/database.sqlite"), "");
    std::fs::create_dir_all(shop.join("vendor/laravel/reverb")).unwrap();
    // A stand-in `artisan` that answers the two commands the daemon asks, in
    // the formats a real Laravel 12/13 app prints.
    write(
        shop.join("artisan"),
        r#"<?php
$c = $argv[1] ?? '';
if ($c === 'queue:failed') { echo '[{"id":"c2d80d0a-8687-4028-b9a9-1640277043b3","connection":"database","queue":"emails","class":"App\\\\Jobs\\\\Boom","failed_at":"2026-12-02 23:13:00"}]'; exit(0); }
if ($c === 'schedule:list') { echo '[{"expression":"* * * * *","command":"php artisan inspire","description":null,"next_due_date":"2026-12-02 23:14:00 +00:00","next_due_date_human":"28 seconds from now","timezone":"UTC","has_mutex":false,"repeat_seconds":null,"environments":[],"on_one_server":false}]'; exit(0); }
exit(0);
"#,
    );
    // A project that is missing its .env, for a health finding with a fix.
    let bare = sb.root.join("sites/bare");
    write(
        bare.join("composer.json"),
        r#"{"require":{"laravel/framework":"^12.0"}}"#,
    );
    write(bare.join("public/index.php"), "<?php echo 'ok';\n");
    write(bare.join("artisan"), "<?php\n");
    write(bare.join(".env.example"), "APP_NAME=Bare\n");
    let parked = sb.root.join("parked");
    std::fs::create_dir_all(&parked).unwrap();
    // A user-defined environment profile (config is read before the daemon starts).
    std::fs::write(
        sb.paddock_dir().join("config.toml"),
        "[env_profiles.ci]\nphp = \"8.3\"\nxdebug = \"off\"\nprofile = false\npreload = true\n",
    )
    .unwrap();
    let has_git = have("git");
    if has_git {
        let ok = Command::new("git")
            .args(["init", "-q"])
            .arg(&shop)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &sb.home)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "git init");
    }

    sb.start_daemon();
    sb.paddock_ok(&["link", docs.to_str().unwrap(), "--name", "docs"]);
    sb.paddock_ok(&["link", shop.to_str().unwrap(), "--name", "shop"]);
    sb.paddock_ok(&["link", bare.to_str().unwrap(), "--name", "bare"]);

    let mut roots = vec![sb.root.to_string_lossy().into_owned()];
    if let Ok(c) = sb.root.canonicalize() {
        roots.push(c.to_string_lossy().into_owned());
    }
    roots.sort_by_key(|r| std::cmp::Reverse(r.len())); // longest first
    roots.dedup();
    let rec = Rec {
        sb: &sb,
        norm: Norm {
            roots,
            real_home: std::env::var("HOME").ok().filter(|h| h.len() > 1),
            lan_ip: Default::default(),
            ports: vec![
                sb.ports.http,
                sb.ports.https,
                sb.ports.dns,
                sb.ports.smtp,
                sb.ports.sms,
                sb.ports.dumps,
            ],
        },
        wrote: Default::default(),
        skipped: Default::default(),
    };
    let have_php = have("php");

    // ---- sites -------------------------------------------------------------
    let sites = rec.capture("sites", &["sites"]);
    need(
        &sites,
        "sites",
        &[
            "[].name:string",
            "[].host:string",
            "[].url:string",
            "[].path:string",
            "[].docroot:string",
            "[].source:string",
            "[].kind:string",
            "[].framework:string?",
            "[].secure:boolean",
            "[].serving:boolean",
            "[].tags:array",
            "[].project:string?",
            "[].group:string?",
            "[].links:object",
            "[].watch:boolean",
            "[].xdebug:string",
            "[].xdebug_installed:boolean",
            "[].profile:boolean",
            "[].profile_installed:boolean",
            "[].dev_running:boolean",
            "[].env_profile_modified:boolean",
            "[].reverb.enabled:boolean",
            "[].reverb.running:boolean",
            "[].health.ok:boolean",
            "[].health.errors:number",
            "[].health.warnings:number",
        ],
    );
    let shop_row = sites
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "shop")
        .expect("shop in sites");
    assert!(shop_row["queue"].is_object() && shop_row["schedule"].is_object());
    need(
        shop_row,
        "sites[shop]",
        &[
            "queue.enabled:boolean",
            "queue.running:boolean",
            "queue.gave_up:boolean",
            "queue.idle:boolean",
            "queue.failures:number",
            "queue.kind:string",
            "queue.mode:string",
            "queue.command:string",
            "queue.log:string",
            "schedule.enabled:boolean",
            "schedule.runs:number",
            "schedule.skipped:number",
            "schedule.timeout_secs:number",
        ],
    );

    // ---- health ------------------------------------------------------------
    let health = rec.capture("health", &["health"]);
    need(
        &health,
        "health",
        &[
            "sites[].name:string",
            "sites[].path:string",
            "sites[].summary.ok:boolean",
            "sites[].summary.errors:number",
            "sites[].summary.warnings:number",
            "sites[].findings[].id:string",
            "sites[].findings[].severity:string",
            "sites[].findings[].message:string",
        ],
    );
    let all_findings: Vec<&Value> = health["sites"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["findings"].as_array().unwrap())
        .collect();
    for f in &all_findings {
        assert!(
            ["error", "warning", "info"].contains(&f["severity"].as_str().unwrap()),
            "severity: {f}"
        );
        if let Some(fix) = f.get("fix") {
            need(fix, "finding.fix", &["argv[]:string", "auto:boolean"]);
            assert_eq!(fix["argv"][0], "paddock", "fix argv starts with paddock");
        }
    }
    rec.capture("health-site", &["health", "shop"]);
    let fixed = rec.capture("health-fix", &["health", "bare", "--fix"]);
    need(&fixed, "health --fix", &["applied:array", "sites:array"]);

    // ---- queue, scheduler, reverb ------------------------------------------
    let q = rec.capture("queue-status", &["queue", "status"]);
    need(
        &q,
        "queue status",
        &["queues[].site:string", "queues[].enabled:boolean"],
    );
    if have_php {
        let failed = rec.capture("queue-failed", &["queue", "failed", "shop"]);
        let first = &failed.as_array().expect("queue failed is a bare array")[0];
        need(
            first,
            "queue failed",
            &[
                "id:string",
                "connection:string",
                "queue:string",
                "class:string",
                "failed_at:string",
            ],
        );
        let sched = rec.capture("schedule-status", &["schedule", "status", "shop"]);
        need(
            &sched,
            "schedule status",
            &[
                "schedule.enabled:boolean",
                "schedule.running:boolean",
                "schedule.runs:number",
                "tasks[].expression:string",
                "tasks[].command:string",
                "tasks[].next_due:string",
                "list_error:string?",
            ],
        );
    } else {
        skip("queue-failed, schedule-status: no php on PATH");
    }
    let rv = rec.capture("reverb", &["reverb"]);
    need(
        &rv,
        "reverb",
        &[
            "sites[].site:string",
            "sites[].enabled:boolean",
            "sites[].running:boolean",
            "sites[].supported:boolean",
            "sites[].config_published:boolean",
            "sites[].credentials:boolean",
            "sites[].url:string",
            "sites[].log:string",
            "sites[].detail:string?",
            "sites[].port:number?",
        ],
    );

    // ---- environment profiles & wire ---------------------------------------
    let envl = rec.capture("env-list", &["env", "list"]);
    need(
        &envl,
        "env list",
        &[
            "profiles[].name:string",
            "profiles[].builtin:boolean",
            "profiles[].xdebug:string?",
            "profiles[].profile:boolean?",
            "profiles[].preload:boolean?",
            "sites:array",
        ],
    );
    let plan = rec.capture(
        "env-use-dry-run",
        &["env", "use", "ci", "shop", "--dry-run"],
    );
    need(
        &plan,
        "env use --dry-run",
        &[
            "site:string",
            "profile:string",
            "dry_run:boolean",
            "steps[].verb:string",
            "steps[].argv[]:string",
            "warnings:array",
        ],
    );
    assert!(
        !plan["steps"].as_array().unwrap().is_empty(),
        "the `ci` profile should plan at least one step: {plan}"
    );
    let wire = rec.capture("wire", &["wire", "shop"]);
    need(
        &wire,
        "wire",
        &[
            "site:string",
            "framework:string",
            "env_file:string",
            "env_exists:boolean",
            "dry_run:boolean",
            "applied:boolean",
            "backup:string?",
            "changes[].target:string",
            "changes[].key:string",
            "changes[].status:string",
            "changes[].secret:boolean",
            "changes[].old:string?",
            "changes[].new:string?",
            "notes:array",
        ],
    );

    // ---- requests, device --------------------------------------------------
    sb.paddock_ok(&["requests", "on", "shop"]);
    let (code, _) = sb.get("shop.test", "/login");
    let status = rec.capture("requests-status", &["requests", "status"]);
    need(
        &status,
        "requests status",
        &[
            "sites:array",
            "sites[].site:string",
            "sites[].captured:number",
            "sites[].persist:boolean",
        ],
    );
    if have_php && code == 200 {
        let list = rec.capture("requests-list", &["requests", "list", "shop", "-n", "50"]);
        need(
            &list,
            "requests list",
            &[
                "site:string",
                "capture:boolean",
                "requests[].id:number",
                "requests[].method:string",
                "requests[].target:string",
                "requests[].host:string",
                "requests[].status:number",
                "requests[].duration_ms:number",
                "requests[].at_ms:number",
                "requests[].https:boolean",
                "requests[].replay:boolean",
                "requests[].redacted:boolean",
            ],
        );
        let id = list["requests"][0]["id"].as_u64().unwrap().to_string();
        let show = rec.capture("requests-show", &["requests", "show", "shop", &id]);
        need(
            &show,
            "requests show",
            &[
                "request.id:number",
                "request.request_headers[][]:string",
                "request.response_headers[][]:string",
                "request.request_body:string",
                "request.body_bytes:number",
                "request.body_complete:boolean",
            ],
        );
        let replay = rec.capture("requests-replay", &["requests", "replay", "shop", &id]);
        need(
            &replay,
            "requests replay",
            &[
                "original.id:number",
                "original.method:string",
                "original.target:string",
                "diff.original_status:number",
                "diff.replay_status:number",
                "diff.status_changed:boolean",
                "diff.original_ms:number",
                "diff.replay_ms:number",
                "diff.delta_ms:number",
                "replay.headers[][]:string",
                "replay.body_bytes:number",
                "replay.body_truncated:boolean",
                "replay.body_preview:string",
            ],
        );
    } else {
        skip(&format!(
            "requests-list/show/replay: shop didn't answer 200 (php={have_php}, status={code})"
        ));
    }
    sb.paddock_ok(&["requests", "off", "shop"]);

    // The LAN helper listens on the machine's LAN address for as long as it is
    // on; keep that to the instant needed to read its state.
    if rec.try_run(&["device"]).is_some() {
        if let Some(on) = rec.try_run(&["device", "on"]) {
            *rec.norm.lan_ip.borrow_mut() = on["lan_ip"].as_str().map(str::to_string);
            rec.save("device", &on);
            need(
                &on,
                "device (on)",
                &[
                    "enabled:boolean",
                    "lan_ip:string",
                    "port:number",
                    "url:string",
                    "expires_in_secs:number",
                    "sites:array",
                    "lan_proxy_notice:string?",
                    "warning:string",
                    "recent_access[]:string",
                    "tlds[]:string",
                ],
            );
            sb.paddock(&["device", "off"]);
            let off = rec.run(&["device"]);
            need(
                &off,
                "device (off)",
                &["enabled:boolean", "warning:string", "tlds:array"],
            );
            assert_eq!(off["enabled"], false);
            rec.save("device-off", &off);
        }
    }

    // ---- backups: snapshots, templates, setup import/export ----------------
    sb.paddock_ok(&["snapshot", "create", "shop", "--label", "before-migrate"]);
    let snaps = rec.capture("snapshot-list", &["snapshot", "list"]);
    need(
        &snaps,
        "snapshot list",
        &[
            "snapshots[].id:string",
            "snapshots[].site:string",
            "snapshots[].label:string?",
            "snapshots[].created:string",
            "snapshots[].size:number",
            "snapshots[].compression:string",
            "snapshots[].notes:array",
            "snapshots[].entries[].kind:string",
            "snapshots[].entries[].file:string",
            "snapshots[].entries[].size:number",
        ],
    );
    sb.paddock_ok(&["template", "save", "shop", "client-starter"]);
    let tpl = rec.capture("template-list", &["template", "list"]);
    need(
        &tpl,
        "template list",
        &[
            "templates[].name:string",
            "templates[].source_site:string",
            "templates[].framework:string?",
            "templates[].files:number",
            "templates[].bytes:number",
            "templates[].created:string",
            "templates[].skipped_symlinks:number",
            "templates[].env_excluded:boolean",
        ],
    );
    let setup = format!(
        "format = 1\npaddock_version = \"0.5.3\"\nexported_at = \"2026-12-01T00:00:00+00:00\"\n\
         tlds = [\"localhost\"]\nparked = [\"{}\"]\nphp = [\"5.6\"]\n\n[tags]\ndocs = [\"client\"]\n\n\
         [[proxies]]\nname = \"api\"\ntarget = \"http://localhost:4000\"\nsecure = false\n\n\
         [tools]\nnot-a-real-tool = \"1.0\"\n",
        parked.display()
    );
    let setup_file = sb.root.join("setup.toml");
    std::fs::write(&setup_file, setup).unwrap();
    let sf = setup_file.to_str().unwrap();
    let ip = rec.capture("import-setup", &["import-setup", sf]);
    need(
        &ip,
        "import-setup",
        &[
            "applied:boolean",
            "actions[].do:string",
            "missing[]:string",
            "notes:array",
            "results:array",
        ],
    );
    let ipa = rec.capture("import-setup-apply", &["import-setup", sf, "--apply"]);
    need(
        &ipa,
        "import-setup --apply",
        &[
            "applied:boolean",
            "results[].action:string",
            "results[].ok:boolean",
            "results[].detail:string",
        ],
    );

    // ---- history, updates, changelog ---------------------------------------
    let hist = rec.capture("history", &["history", "--since", "24h"]);
    need(
        &hist,
        "history",
        &[
            "uptime.percent:number",
            "uptime.restarts:number",
            "uptime.crashes:number",
            "uptime.summary:string",
            "events[].ts:number",
            "events[].kind:string",
            "events[].msg:string",
        ],
    );
    let upd = rec.capture("update-check", &["update", "check"]);
    need(
        &upd,
        "update check",
        &["status:string", "current:string", "channel:string"],
    );
    let ch = rec.capture("update-channel", &["update", "channel"]);
    need(&ch, "update channel", &["channel:string"]);
    let log = rec.capture("changelog", &["changelog"]);
    need(
        &log,
        "changelog",
        &[
            "[].version:string",
            "[].date:string?",
            "[].sections[].name:string",
            "[].sections[].items[]:string",
        ],
    );

    // ---- sites screen extras -------------------------------------------------
    rec.capture("proxies", &["proxies"]);
    let tld = rec.capture("tld", &["tld"]);
    need(&tld, "tld", &["[]:string"]);
    let share = rec.capture("share", &["share"]);
    need(&share, "share", &["shares:array"]);
    // ---- deploy tab (offline: no token in the sandbox, so remote checks skip)
    sb.paddock_ok(&[
        "deploy",
        "add",
        "production",
        "--site",
        "shop",
        "--provider",
        "dply-edge",
        "--remote",
        "my-site",
        "--branch",
        "main",
    ]);
    let dt = rec.capture("deploy-targets", &["deploy", "targets", "--site", "shop"]);
    need(
        &dt,
        "deploy targets",
        &[
            "site:string",
            "providers[].id:string",
            "providers[].label:string",
            "targets[].name:string",
            "targets[].provider:string",
            "targets[].provider_label:string",
            "targets[].remote:string",
            "targets[].branch:string?",
            "targets[].signed_in:boolean",
        ],
    );
    let dp = rec.capture(
        "deploy-run-plan",
        &["deploy", "run", "--site", "shop", "--to", "production"],
    );
    need(
        &dp,
        "deploy run plan",
        &[
            "dry_run:boolean",
            "confirm_required:boolean",
            "plan.site:string",
            "plan.provider_label:string",
            "plan.branch:string?",
            "plan.commit:string?",
            "plan.steps[]:string",
            "plan.blocked:boolean",
            "plan.preflight.ok:boolean",
            "plan.preflight.checks[].id:string",
            "plan.preflight.checks[].label:string",
            "plan.preflight.checks[].status:string",
            "plan.preflight.checks[].detail:string",
        ],
    );
    let dh = rec.capture("deploy-history", &["deploy", "history"]);
    need(&dh, "deploy history", &["deploys:array"]);
    let mcp = rec.capture("mcp-status", &["mcp", "status"]);
    need(
        &mcp,
        "mcp status",
        &[
            "[].client:string",
            "[].config:string",
            "[].installed:boolean",
        ],
    );
    if has_git {
        let wt = rec.capture("worktree-list", &["worktree", "list", "--site", "shop"]);
        need(
            &wt,
            "worktree list",
            &[
                "[].branch:string?",
                "[].locked:boolean",
                "[].main:boolean",
                "[].path:string",
                "[].site:string?",
                "[].url:string?",
            ],
        );
    } else {
        skip("worktree-list: no git");
    }
    let valet = rec.capture("valet-list", &["valet", "list"]);
    need(
        &valet,
        "valet list",
        &[
            "installed:boolean",
            "tld:string",
            "parked:array",
            "linked:array",
        ],
    );
    for tool in ["herd", "valet"] {
        let imp = rec.capture(&format!("import-{tool}"), &["import", tool]);
        need(
            &imp,
            "import <tool>",
            &[
                "tool:string",
                "installed:boolean",
                "parked:array",
                "links:array",
                "settings:array",
                "notes:array",
            ],
        );
    }

    // ---- runtimes ----------------------------------------------------------
    let php = rec.capture("php", &["php"]);
    need(
        &php,
        "php",
        &[
            "[].version:string",
            "[].binary:string",
            "[].default:boolean",
            "[].source:string",
        ],
    );
    let avail = rec.capture("php-available", &["php", "available"]);
    need(
        &avail,
        "php available",
        &[
            "[].version:string",
            "[].formula:string",
            "[].installed:boolean",
            "[].broken:boolean",
            "[].active:boolean",
            "[].installed_version:string?",
        ],
    );
    if let Some(v) = php.as_array().and_then(|a| a.first()) {
        let ver = v["version"].as_str().unwrap_or("8.4").to_string();
        // The catalog comes from a Homebrew tap and is empty when it isn't
        // there; an empty list has no shape to record.
        match rec.try_run(&["php", "ext-available", &ver]) {
            Some(e) if e.as_array().is_some_and(|a| !a.is_empty()) => {
                rec.save("php-ext-available", &e);
                need(&e, "php ext-available", &["[].name:string"]);
            }
            _ => skip("php-ext-available: no extension catalog on this machine"),
        }
    }
    let node = rec.capture("node", &["node"]);
    need(
        &node,
        "node",
        &[
            "manager:string?",
            "sites[].name:string",
            "sites[].path:string",
            "sites[].source:string?",
            "sites[].version:string?",
        ],
    );
    // Managed language runtimes: two fake Pythons, and `shop` pins the older one.
    for v in ["3.12.7", "3.11.9"] {
        let bin = sb.paddock_dir().join("runtimes/python").join(v).join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("python3"), "#!/bin/sh\n").unwrap();
    }
    std::fs::write(shop.join(".python-version"), "3.11\n").unwrap();
    let rl = rec.capture("runtime-list", &["runtime", "list"]);
    need(
        &rl,
        "runtime-list",
        &[
            "[].lang:string",
            "[].label:string",
            "[].default:string?",
            "[].installed[].version:string",
            "[].installed[].dir:string",
            "[].installed[].default:boolean",
            "[].available:array?",
        ],
    );
    let rw = rec.capture("runtime-which", &["runtime", "which", "--site", "shop"]);
    need(
        &rw,
        "runtime-which",
        &[
            "path:string",
            "site:string?",
            "langs[].lang:string",
            "langs[].label:string",
            "langs[].detected:boolean",
            "langs[].version:string?",
            "langs[].dir:string?",
            "langs[].why:string",
            "langs[].file:string?",
            "langs[].pin:string?",
            "langs[].at_least:boolean",
            "langs[].range:boolean",
            "langs[].installed:array",
            "langs[].default:string?",
            "langs[].venv:string?",
            "langs[].warnings:array",
        ],
    );
    let ad = rec.capture("adapters", &["adapters"]);
    need(
        &ad,
        "adapters",
        &[
            "[].name:string",
            "[].label:string",
            "[].command:string",
            "[].custom:boolean",
            "[].idle_timeout:number",
            "[].ready:string",
        ],
    );
    if have_php {
        // The pool starts on the first PHP request (the requests step made one), and its
        // stats arrive with the next status scrape, so wait for both.
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut fpm = rec.run(&["fpm"]);
        while fpm["pools"]
            .as_array()
            .is_some_and(|p| p.is_empty() || p.iter().any(|x| x["stats"].is_null()))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(300));
            sb.get("shop.test", "/");
            fpm = rec.run(&["fpm"]);
        }
        rec.save("fpm", &fpm);
        need(
            &fpm,
            "fpm",
            &[
                "pools[].php:string",
                "pools[].running:boolean",
                "pools[].mode:string",
                "pools[].sites:number",
                "pools[].pid:number?",
                "pools[].port:number?",
                "pools[].stats.active:number",
                "pools[].stats.idle:number",
                "pools[].stats.total:number",
                "pools[].stats.listen_queue:number",
                "pools[].stats.max_listen_queue:number",
                "pools[].stats.max_children_reached:number",
                "pools[].stats.slow_requests:number",
                "pools[].stats.accepted_conn:number",
                "pools[].stats.uptime:number",
            ],
        );
    } else {
        skip("fpm: no php on PATH");
    }
    let oct = rec.capture("octane", &["octane"]);
    need(&oct, "octane", &["servers:array"]);
    let dev = rec.capture("dev", &["dev"]);
    need(&dev, "dev", &["servers:array"]);
    let xd = rec.capture("xdebug", &["xdebug"]);
    need(
        &xd,
        "xdebug",
        &[
            "client_port:number",
            "ide_key:string",
            "sites[].name:string",
            "sites[].mode:string",
            "sites[].installed:boolean",
        ],
    );
    let pr = rec.capture("profile", &["profile"]);
    need(
        &pr,
        "profile",
        &[
            "sites[].name:string",
            "sites[].installed:boolean",
            "sites[].profiling:boolean",
            "sites[].url:string",
        ],
    );
    let pl = rec.capture("preload", &["preload"]);
    need(
        &pl,
        "preload",
        &["sites[].name:string", "sites[].preload:string?"],
    );

    // ---- mail --------------------------------------------------------------
    send_mail(sb.ports.smtp, "Reset your password");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut list = rec.run(&["mail", "list"]);
    while list.as_array().is_some_and(|l| l.is_empty()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
        list = rec.run(&["mail", "list"]);
    }
    rec.save("mail-list", &list);
    need(
        &list,
        "mail list",
        &[
            "[].id:string",
            "[].mailbox:string",
            "[].subject:string",
            "[].from:string",
            "[].to:string",
            "[].date:string?",
            "[].size:number",
            "[].preview:string",
            "[].has_html:boolean",
            "[].attachments:number",
        ],
    );
    let boxes = rec.capture("mail-mailboxes", &["mail", "mailboxes"]);
    need(
        &boxes,
        "mail mailboxes",
        &["[].name:string", "[].count:number"],
    );
    let id = list[0]["id"].as_str().unwrap().to_string();
    let m = rec.capture("mail-show", &["mail", "show", &id]);
    need(
        &m,
        "mail show",
        &[
            "id:string",
            "mailbox:string",
            "subject:string",
            "from:string",
            "to:string",
            "date:string?",
            "text:string?",
            "html:string?",
            "links[]:string",
            "attachments:array",
            "headers[][]:string",
        ],
    );

    // ---- sms ---------------------------------------------------------------
    rec.run(&["sms", "send", "--body", "Your code is 482913"]);
    let sms = rec.capture("sms-list", &["sms", "list"]);
    need(
        &sms,
        "sms list",
        &[
            "[].id:string",
            "[].provider:string",
            "[].provider_id:string?",
            "[].to:string",
            "[].from:string",
            "[].body:string",
            "[].media_urls[]:string",
            "[].status:string",
            "[].error_code:number?",
            "[].error_message:string?",
            "[].received_at:number",
            "[].date:string",
        ],
    );
    let sid = sms[0]["id"].as_str().unwrap().to_string();
    rec.capture("sms-show", &["sms", "show", &sid]);
    let cfg = rec.capture("sms-config", &["sms", "config"]);
    need(
        &cfg,
        "sms config",
        &[
            "port:number",
            "base_url:string",
            "endpoints.twilio:string",
            "endpoints.generic:string",
            "env:object",
        ],
    );

    // ---- doctor, services, new ---------------------------------------------
    let doc = rec.capture("doctor", &["doctor"]);
    need(
        &doc,
        "doctor",
        &[
            "title:string",
            "ok:boolean",
            "summary.pass:number",
            "summary.warn:number",
            "summary.fail:number",
            "summary.info:number",
            "categories[]:string",
            "checks[].id:string",
            "checks[].category:string",
            "checks[].title:string",
            "checks[].status:string",
            "checks[].detail:string",
        ],
    );
    let svcs = rec.capture("services", &["services"]);
    need(
        &svcs,
        "services",
        &[
            "[].engine:string",
            "[].name:string",
            "[].port:number",
            "[].installed:boolean",
            "[].running:boolean",
            "[].external:boolean",
            "[].adopted:boolean",
            "[].autostart:boolean",
            "[].version:string",
            "[].env:object",
        ],
    );
    let vers = rec.capture("service-versions", &["service", "versions"]);
    need(
        &vers,
        "service versions",
        &["[].engine:string", "[].source:string", "[].version:string"],
    );
    let cat = rec.capture("service-catalog", &["service", "catalog", "postgres"]);
    need(
        &cat,
        "service catalog",
        &["[].engine:string", "[].source:string", "[].version:string"],
    );
    if let Some(first) = svcs.as_array().and_then(|a| a.first()) {
        let name = first["name"].as_str().unwrap().to_string();
        let conn = rec.capture("service-connection", &["service", "connection", &name]);
        need(
            &conn,
            "service connection",
            &[
                "name:string",
                "engine:string",
                "version:string",
                "running:boolean",
                "external:boolean",
                "adopted:boolean",
                "autostart:boolean",
                "host:string",
                "port:number",
                "username:string",
                "password:string",
                "database:string",
                "url:string",
                "cli:string",
                "env:object",
                "env_text:string",
                "can_dump:boolean",
                "data_dir:string?",
                "size_bytes:number?",
                "clients[].id:string",
                "clients[].label:string",
                "clients[].installed:boolean",
            ],
        );
        // Backups exist only for instances Paddock manages; external ones
        // answer with an error, so there is nothing to record.
        rec.capture_opt(
            "service-backups",
            &["service", "backups", &name],
            "needs a managed engine instance",
        );
    } else {
        skip("service-connection, service-backups: no database service on this machine");
    }
    let np = rec.capture("new-dry-run", &["new", "contract-probe", "--dry-run"]);
    need(
        &np,
        "new --dry-run",
        &[
            "event:string",
            "name:string",
            "stack:string",
            "stack_label:string",
            "dir:string",
            "docroot:string",
            "url:string",
            "db:string",
            "db_name:string?",
            "missing:array",
            "notes:array",
            "steps[].id:string",
            "steps[].label:string",
            "defaults.dir:string",
            "defaults.parked:string",
            "defaults.db:string",
            "defaults.tld:string",
            "machine.composer:boolean",
            "machine.git:boolean",
            "machine.node:boolean",
            "services[].name:string",
            "services[].engine:string",
            "services[].port:number",
            "daemon_up:boolean",
        ],
    );

    // ---- workflow ----------------------------------------------------------
    let wf = rec.capture(
        "workflow-status",
        &["workflow", "status", "shop", "--no-probe"],
    );
    need(
        &wf,
        "workflow status",
        &[
            "site:string",
            "path:string",
            "url:string",
            "workflow.installed:boolean",
            "workflow.horizon:boolean",
            "workflow.queue_connection:string?",
            "workflow.migrations_available:boolean",
            "waterline_url:string?",
            "waterline_install_steps[]:string",
            "worker.running:boolean",
            "worker.pids:array",
            "worker.plan.argv[]:string",
            "worker.plan.connection:string",
            "worker.plan.queue:string",
            "worker.plan.timeout_secs:number",
            "redis_running:boolean",
            "pending_migrations:number?",
            "env_plan.changes:array",
            "env_plan.diff:string",
            "env_plan.notes:array",
        ],
    );

    // ---- reverb enabled, last (it starts a process in the sandbox) ---------
    if have_php && rec.try_run(&["health"]).is_some() {
        let out = sb.paddock(&["reverb", "on", "shop"]);
        if out.status.success() {
            let on = rec.capture("reverb-on", &["reverb"]);
            need(&on, "reverb (on)", &["sites[].port:number?"]);
            sb.paddock(&["reverb", "off", "shop"]);
        }
    }

    eprintln!(
        "contracts written: {:?}\nskipped: {:?}",
        rec.wrote.borrow(),
        rec.skipped.borrow()
    );
}
