//! End-to-end tests of the per-site features (queue, schedule, Reverb,
//! snapshots, request capture, env profiles, export/import, templates,
//! worktrees, device, health, wire, MCP) against a real `paddockd` in a
//! sandbox. Real Laravel projects are too heavy, so each test builds a tiny
//! fake one: a directory with `composer.json` and an `artisan` PHP script that
//! implements only what the feature under test needs. See `common` for the
//! sandbox safety rules.
#![cfg(unix)]

mod common;
use common::*;

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

/// The fake `artisan`. It logs every invocation to `artisan.log`, and:
/// * `queue:work` records its pid in `worker.pid` and idles;
/// * `queue:failed|retry|flush` operate on `failed.json`;
/// * `schedule:run|list` print canned lines;
/// * `reverb:start --port=N` listens on N, answers a WebSocket handshake with
///   101 and echoes bytes back, and answers plain HTTP with the path.
const ARTISAN: &str = r#"<?php
$d = __DIR__;
$a = array_slice($argv, 1);
file_put_contents("$d/artisan.log", getmypid() . ' ' . implode(' ', $a) . "\n", FILE_APPEND);
$cmd = $a[0] ?? '';
function opt($a, $n) { foreach ($a as $x) { if (strpos($x, "--$n=") === 0) return substr($x, strlen($n) + 3); } return null; }
function jobs($d) { return json_decode(@file_get_contents("$d/failed.json") ?: '[]', true); }
switch ($cmd) {
case 'queue:work':
    file_put_contents("$d/worker.pid", getmypid());
    while (true) { sleep(1); }
case 'schedule:run':
    echo "Running scheduled command: fake-task\n";
    break;
case 'schedule:list':
    echo "  * * * * *  php artisan fake-task ........ Next Due: 54 seconds from now\n";
    break;
case 'queue:failed':
    echo json_encode(jobs($d));
    break;
case 'queue:retry':
    $ids = array_values(array_filter(array_slice($a, 1), fn($x) => strpos($x, '--') !== 0 && $x !== 'all'));
    $q = opt($a, 'queue');
    $keep = array_values(array_filter(jobs($d), function ($j) use ($ids, $q) {
        if ($ids) return !in_array($j['id'], $ids);
        return $q !== null && $j['queue'] !== $q;
    }));
    file_put_contents("$d/failed.json", json_encode($keep));
    echo "Pushed\n";
    break;
case 'queue:flush':
    $q = opt($a, 'queue');
    $keep = array_values(array_filter(jobs($d), fn($j) => $q !== null && $j['queue'] !== $q));
    file_put_contents("$d/failed.json", json_encode($keep));
    echo "All failed jobs deleted successfully.\n";
    break;
case 'reverb:start':
    $port = (int) opt($a, 'port');
    $srv = stream_socket_server("tcp://127.0.0.1:$port", $en, $es);
    if (!$srv) { fwrite(STDERR, "bind failed: $es\n"); exit(1); }
    file_put_contents("$d/reverb.pid", getmypid());
    $clients = []; $ws = [];
    while (true) {
        $r = array_merge([$srv], $clients); $w = $e = null;
        if (stream_select($r, $w, $e, 1) < 1) continue;
        foreach ($r as $s) {
            if ($s === $srv) { $c = stream_socket_accept($srv, 0); if ($c) $clients[(int) $c] = $c; continue; }
            $buf = fread($s, 65536);
            if ($buf === '' || $buf === false) { fclose($s); unset($clients[(int) $s], $ws[(int) $s]); continue; }
            if (!empty($ws[(int) $s])) { fwrite($s, "echo:" . $buf); continue; }
            file_put_contents("$d/reverb.requests", strtok($buf, "\r\n") . "\n", FILE_APPEND);
            if (stripos($buf, 'upgrade: websocket') !== false && preg_match('/sec-websocket-key:\s*(\S+)/i', $buf, $m)) {
                $acc = base64_encode(sha1($m[1] . '258EAFA5-E914-47DA-95CA-C5AB0DC85B11', true));
                fwrite($s, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: $acc\r\n\r\n");
                $ws[(int) $s] = true;
            } else {
                $path = explode(' ', strtok($buf, "\r\n"))[1] ?? '/';
                $body = "reverb-http $path";
                fwrite($s, "HTTP/1.1 200 OK\r\nContent-Length: " . strlen($body) . "\r\nConnection: close\r\n\r\n$body");
                fclose($s); unset($clients[(int) $s]);
            }
        }
    }
default:
    echo "fake artisan: unknown command $cmd\n";
}
"#;

/// A fake Laravel project inside the sandbox.
struct Fake {
    dir: PathBuf,
    name: String,
}

impl Fake {
    fn new(sb: &Sandbox, name: &str) -> Fake {
        let dir = sb.root.join("sites").join(name);
        std::fs::create_dir_all(dir.join("public")).unwrap();
        std::fs::write(
            dir.join("composer.json"),
            r#"{"name":"fake/app","require":{"php":"^8.2","laravel/framework":"^11.0","laravel/reverb":"^1.0"}}"#,
        )
        .unwrap();
        std::fs::write(dir.join("artisan"), ARTISAN).unwrap();
        std::fs::write(dir.join("public/index.php"), "<?php echo 'fake-app';").unwrap();
        std::fs::write(dir.join(".env"), "APP_NAME=Fake\nAPP_KEY=base64:abc\n").unwrap();
        Fake {
            dir,
            name: name.into(),
        }
    }

    fn link(&self, sb: &Sandbox) {
        sb.paddock_ok(&["link", self.dir.to_str().unwrap(), "--name", &self.name]);
    }

    fn pid(&self, file: &str) -> Option<i32> {
        std::fs::read_to_string(self.dir.join(file))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn artisan_log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("artisan.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn set_failed(&self, jobs: &[(&str, &str)]) {
        let v: Vec<Value> = jobs
            .iter()
            .map(|(id, q)| {
                serde_json::json!({"id": id, "connection": "database", "queue": q,
                "class": "App\\Jobs\\Boom", "failed_at": "2026-01-01 00:00:00"})
            })
            .collect();
        std::fs::write(self.dir.join("failed.json"), Value::Array(v).to_string()).unwrap();
    }
}

impl Drop for Fake {
    /// Workers run in their own process group, so the sandbox sweep (which
    /// matches on the command line) can't see them: kill them by pid file.
    fn drop(&mut self) {
        for f in ["worker.pid", "reverb.pid"] {
            if let Some(p) = self.pid(f) {
                kill(p);
            }
        }
    }
}

fn kill(pid: i32) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status();
}

fn alive(pid: i32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    f()
}

/// The queue status row for a site.
fn queue_row(sb: &Sandbox, site: &str) -> Value {
    let v = sb.json(&["queue", "status", site]);
    let row = match &v {
        Value::Array(a) => a.first().cloned(),
        Value::Object(o) => o
            .get("queues")
            .and_then(|q| q.as_array())
            .and_then(|a| a.first().cloned())
            .or(Some(v.clone())),
        _ => None,
    };
    row.unwrap_or_else(|| panic!("queue status {v}"))
}

fn need_php() -> bool {
    if have("php") {
        return true;
    }
    skip("php not installed");
    false
}

#[test]
fn queue_supervision_failed_jobs_and_no_orphans() {
    if !need_php() {
        return;
    }
    let sb = Sandbox::new("queue");
    sb.start_daemon();
    let app = Fake::new(&sb, "qapp");
    app.link(&sb);

    sb.paddock_ok(&["queue", "on", "qapp"]);
    assert!(
        wait_until(30, || app.pid("worker.pid").is_some_and(alive)),
        "worker never started\n{}\n{:?}",
        sb.log_tail(),
        app.artisan_log()
    );
    let first = app.pid("worker.pid").unwrap();
    let row = queue_row(&sb, "qapp");
    assert_eq!(row["enabled"], true, "{row}");
    assert_eq!(row["running"], true, "{row}");
    assert_eq!(row["kind"], "queue:work", "{row}");
    assert!(
        app.artisan_log()
            .iter()
            .any(|l| l.contains("queue:work") && l.contains("--tries=")),
        "{:?}",
        app.artisan_log()
    );

    // A killed worker is restarted by the supervisor.
    kill(first);
    assert!(
        wait_until(30, || app
            .pid("worker.pid")
            .is_some_and(|p| p != first && alive(p))),
        "worker was not restarted\n{}",
        sb.log_tail()
    );
    let second = app.pid("worker.pid").unwrap();

    // Failed-job operations go through the fake artisan.
    app.set_failed(&[("a1", "default"), ("b2", "mail"), ("c3", "mail")]);
    let failed = sb.json(&["queue", "failed", "qapp"]);
    let ids: Vec<&str> = failed
        .as_array()
        .expect("failed is an array")
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a1", "b2", "c3"], "{failed}");

    sb.paddock_ok(&["queue", "retry", "qapp", "--id", "a1"]);
    assert_eq!(
        sb.json(&["queue", "failed", "qapp"])
            .as_array()
            .unwrap()
            .len(),
        2
    );
    sb.paddock_ok(&["queue", "flush", "qapp", "--queue", "mail"]);
    assert!(sb
        .json(&["queue", "failed", "qapp"])
        .as_array()
        .unwrap()
        .is_empty());
    app.set_failed(&[("z9", "default")]);
    sb.paddock_ok(&["queue", "retry", "qapp"]);
    assert!(sb
        .json(&["queue", "failed", "qapp"])
        .as_array()
        .unwrap()
        .is_empty());

    // Off stops it (SIGTERM; the fake worker has no handler so it dies at once).
    sb.paddock_ok(&["queue", "off", "qapp"]);
    assert!(
        wait_until(30, || !alive(second)),
        "worker survived `queue off`"
    );
    assert_eq!(queue_row(&sb, "qapp")["enabled"], false);

    // Back on, then the daemon exits: the worker must not outlive it.
    sb.paddock_ok(&["queue", "on", "qapp"]);
    assert!(wait_until(30, || app
        .pid("worker.pid")
        .is_some_and(|p| p != second && alive(p))));
    let third = app.pid("worker.pid").unwrap();
    sb.term_daemon();
    assert!(
        wait_until(30, || !alive(third)),
        "queue worker {third} orphaned after the daemon exited\n{}",
        sb.log_tail()
    );
}

#[test]
fn schedule_on_off_run_now_and_status() {
    if !need_php() {
        return;
    }
    let sb = Sandbox::new("sched");
    sb.start_daemon();
    let app = Fake::new(&sb, "sapp");
    app.link(&sb);

    let st = sb.json(&["schedule", "status", "sapp"]);
    assert_eq!(st["schedule"]["enabled"], false, "{st}");
    assert_eq!(st["schedule"]["last"], Value::Null, "never run yet: {st}");

    // The scheduler stays off while runs are counted: once on, its wall-clock
    // minute tick would add a run whenever the test crosses a minute boundary.
    // run-now invokes schedule:run exactly once and reports what it printed.
    let runs = |app: &Fake| {
        app.artisan_log()
            .iter()
            .filter(|l| l.contains(" schedule:run"))
            .count()
    };
    let before = runs(&app);
    let out = sb.paddock_ok(&["schedule", "run-now", "sapp"]);
    assert!(
        out.contains("Running scheduled command: fake-task"),
        "{out}"
    );
    assert_eq!(runs(&app), before + 1, "{:?}", app.artisan_log());
    let st = sb.json(&["schedule", "status", "sapp"]);
    let last = &st["schedule"]["last"];
    assert_eq!(last["exit"], 0, "{st}");
    assert!(last.to_string().contains("fake-task"), "{st}");

    // The cron monitor shows the run (with its output), the task list, and its
    // token-gated "run now" starts another one.
    let job = || {
        let (_, body) = viewer_req(&sb, "GET", "/cron.json", None, "");
        serde_json::from_str::<Value>(&body).unwrap()["jobs"]
            .as_array()
            .and_then(|j| j.iter().find(|j| j["id"] == "sched:sapp").cloned())
            .unwrap_or(Value::Null)
    };
    // The monitor is fed on the daemon's tick, so the job may lag the run.
    wait_until(30, || job()["total"] == 1);
    let j = job();
    assert_eq!(
        (
            j["last"]["status"].as_str(),
            j["last"]["source"].as_str(),
            j["total"].as_u64()
        ),
        (Some("ok"), Some("manual"), Some(1)),
        "{j}"
    );
    let (_, body) = viewer_req(&sb, "GET", "/cron/runs.json?job=sched%3Asapp", None, "");
    assert!(body.contains("fake-task"), "{body}");
    assert_eq!(
        viewer_req(&sb, "POST", "/cron/run", None, r#"{"site":"sapp"}"#).0,
        403
    );
    let token =
        std::fs::read_to_string(sb.root.join("r/paddock/tinker-token")).expect("token file");
    assert_eq!(
        viewer_req(
            &sb,
            "POST",
            "/cron/run",
            Some(token.trim()),
            r#"{"site":"sapp"}"#
        )
        .0,
        200
    );
    assert!(
        wait_until(30, || job()["total"] == 2),
        "run-now from the page never ran: {}",
        job()
    );
    assert_eq!(runs(&app), before + 2, "{:?}", app.artisan_log());
    // A disabled site is listed when the page asks for it, as that run did.
    assert!(
        wait_until(30, || job()["tasks"].to_string().contains("fake-task")),
        "tasks never listed: {}",
        job()
    );

    sb.paddock_ok(&["schedule", "on", "sapp"]);
    let st = sb.json(&["schedule", "status", "sapp"]);
    assert_eq!(st["schedule"]["enabled"], true, "{st}");
    // `schedule:list` is how status shows the defined tasks.
    assert!(
        st["tasks"].to_string().contains("fake-task"),
        "task list missing: {st}"
    );

    sb.paddock_ok(&["schedule", "off", "sapp"]);
    let st = sb.json(&["schedule", "status", "sapp"]);
    assert_eq!(st["schedule"]["enabled"], false, "{st}");
}

/// One request to the viewer listener as the page would send it: (status, body).
fn viewer_req(
    sb: &Sandbox,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", sb.ports.dumps)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let tok = token
        .map(|t| format!("x-paddock-tinker: {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nSec-Fetch-Site: same-origin\r\n{tok}Content-Length: {}\r\n\r\n{body}",
        sb.ports.dumps,
        body.len()
    )
    .unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw).into_owned();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        text.split("\r\n\r\n").nth(1).unwrap_or("").to_string(),
    )
}

/// An HTTP/1.1 WebSocket-style Upgrade through the proxy. Returns the stream
/// and the response head.
fn upgrade(sb: &Sandbox, host: &str, path: &str) -> (std::net::TcpStream, String) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", sb.ports.http)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
    )
    .unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if s.read(&mut b).unwrap_or(0) == 0 {
            break;
        }
        head.push(b[0]);
    }
    (s, String::from_utf8_lossy(&head).into_owned())
}

#[test]
fn reverb_on_off_routes_app_and_apps_and_splices_upgrades() {
    use std::io::{Read, Write};
    if !need_php() {
        return;
    }
    let sb = Sandbox::new("reverb");
    sb.start_daemon();
    let app = Fake::new(&sb, "rvb");
    let env_before =
        "APP_NAME=Fake\n# a comment\nREVERB_APP_KEY=mykey\nREVERB_PORT=8080\nZ_LAST=1\n";
    std::fs::write(app.dir.join(".env"), env_before).unwrap();
    app.link(&sb);

    let out = sb.paddock_ok(&["reverb", "on", "rvb"]);
    assert!(out.contains("Reverb on"), "{out}");
    let env = std::fs::read_to_string(app.dir.join(".env")).unwrap();
    assert!(env.starts_with("APP_NAME=Fake\n# a comment\n"), "{env}");
    assert!(env.contains("REVERB_APP_KEY=mykey\n"), "key kept: {env}");
    assert!(env.contains("Z_LAST=1\n"), "{env}");
    assert!(
        env.contains("REVERB_APP_ID=") && env.contains("REVERB_APP_SECRET="),
        "{env}"
    );
    assert!(env.contains("REVERB_HOST=rvb.test\n"), "{env}");
    assert!(env.contains("REVERB_SCHEME=http\n"), "{env}");
    assert!(
        !env.contains("REVERB_PORT=8080"),
        "stale port replaced: {env}"
    );
    let st = sb.json(&["reverb", "status", "rvb"]);
    assert_eq!(st["sites"][0]["enabled"], true, "{st}");
    assert_eq!(st["sites"][0]["credentials"], true, "{st}");
    // Re-running is a no-op on .env.
    sb.paddock_ok(&["reverb", "on", "rvb"]);
    assert_eq!(env, std::fs::read_to_string(app.dir.join(".env")).unwrap());

    // /apps is always Reverb's: it starts (lazily) and answers.
    let (status, body) = sb.get("rvb.test", "/apps/1/events");
    assert_eq!(
        (status, body.as_str()),
        (200, "reverb-http /apps/1/events"),
        "{}",
        sb.log_tail()
    );
    assert!(wait_until(10, || app.pid("reverb.pid").is_some_and(alive)));
    let rpid = app.pid("reverb.pid").unwrap();
    let st = sb.json(&["reverb", "status", "rvb"]);
    assert_eq!(st["sites"][0]["running"], true, "{st}");

    // A plain /app page belongs to the Laravel app, not Reverb.
    let (_, body) = sb.get("rvb.test", "/app/dashboard");
    assert!(!body.contains("reverb-http"), "{body}");

    // An Upgrade on /app is spliced to the Reverb server, bytes both ways.
    let (mut ws, head) = upgrade(&sb, "rvb.test", "/app/mykey?protocol=7");
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert!(
        head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        "accept key: {head}"
    );
    ws.write_all(b"ping-1").unwrap();
    let mut buf = [0u8; 64];
    let n = ws.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"echo:ping-1");
    drop(ws);

    // Off stops the server and removes the routes; .env is left alone.
    let env_on = std::fs::read_to_string(app.dir.join(".env")).unwrap();
    sb.paddock_ok(&["reverb", "off", "rvb"]);
    assert!(
        wait_until(30, || !alive(rpid)),
        "reverb survived `reverb off`"
    );
    assert_eq!(
        env_on,
        std::fs::read_to_string(app.dir.join(".env")).unwrap()
    );
    let (_, body) = sb.get("rvb.test", "/apps/1/events");
    assert!(!body.contains("reverb-http"), "{body}");
    assert_eq!(
        sb.json(&["reverb", "status", "rvb"])["sites"][0]["enabled"],
        false
    );
}

fn read(p: &std::path::Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

#[test]
fn snapshots_create_list_restore_prune_and_detect_tampering() {
    let sb = Sandbox::new("snap");
    sb.start_daemon();
    let dir = sb.static_site("snap", "x");
    let db = dir.join("database.sqlite");
    std::fs::write(&db, "db-version-1").unwrap();
    // Relative, like a real project: restore refuses a path that is not
    // inside the (canonical) project, and /var is a symlink on macOS.
    let env1 = "APP_KEY=base64:supersecret1\nDB_CONNECTION=sqlite\nDB_DATABASE=database.sqlite\n"
        .to_string();
    std::fs::write(dir.join(".env"), &env1).unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "snap"]);

    let m1 = sb.json(&["snapshot", "create", "snap", "--label", "one"]);
    let id1 = m1["id"].as_str().unwrap().to_string();
    let kinds = m1["entries"].to_string().to_lowercase();
    assert!(kinds.contains("database") || kinds.contains("db"), "{m1}");
    assert!(
        kinds.contains("env"),
        "include_env: .env is in the snapshot: {m1}"
    );
    let sdir = sb.paddock_dir().join("snapshots/snap").join(&id1);
    assert!(sdir.is_dir(), "{}", sdir.display());

    // Change both the database and .env, then snapshot again.
    std::fs::write(&db, "db-version-2").unwrap();
    let env2 = env1.replace("supersecret1", "supersecret2");
    std::fs::write(dir.join(".env"), &env2).unwrap();
    let m2 = sb.json(&["snapshot", "create", "snap", "--label", "two"]);
    let id2 = m2["id"].as_str().unwrap().to_string();
    assert_ne!(id1, id2);

    let list = sb.json(&["snapshot", "list", "snap"]);
    let ids: Vec<&str> = list["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&id1.as_str()) && ids.contains(&id2.as_str()),
        "{list}"
    );

    // Restore snapshot one: database and .env roll back; the state it replaced
    // is kept as a pre-restore snapshot.
    let r = sb.json(&["snapshot", "restore", "snap", &id1, "--yes"]);
    assert!(r["pre_restore"].is_string(), "{r}");
    assert_eq!(read(&db), "db-version-1");
    assert_eq!(read(&dir.join(".env")), env1);
    let list = sb.json(&["snapshot", "list", "snap"]);
    assert_eq!(list["snapshots"].as_array().unwrap().len(), 3, "{list}");

    // --db-only leaves .env alone.
    std::fs::write(dir.join(".env"), &env2).unwrap();
    sb.paddock_ok(&["snapshot", "restore", "snap", &id2, "--db-only", "--yes"]);
    assert_eq!(read(&db), "db-version-2");
    assert_eq!(read(&dir.join(".env")), env2);

    // Prune keeps the newest N.
    let p = sb.json(&["snapshot", "prune", "snap", "--keep", "2"]);
    let left = sb.json(&["snapshot", "list", "snap"]);
    let n = left["snapshots"].as_array().unwrap().len();
    assert_eq!(n, 2, "pruned {p}, left {left}");

    // A tampered snapshot file fails checksum verification; nothing changes.
    let newest = left["snapshots"][0]["id"].as_str().unwrap().to_string();
    let newest_dir = sb.paddock_dir().join("snapshots/snap").join(&newest);
    let victim = std::fs::read_dir(&newest_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file() && p.file_name().is_some_and(|n| n != "manifest.json"))
        .expect("a payload file");
    let mut bytes = std::fs::read(&victim).unwrap();
    bytes.extend_from_slice(b"tampered");
    std::fs::write(&victim, bytes).unwrap();
    std::fs::write(&db, "db-live").unwrap();
    let out = sb.paddock(&["snapshot", "restore", "snap", &newest, "--yes"]);
    assert!(!out.status.success(), "tampered restore must fail");
    let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
    assert!(err.contains("checksum") || err.contains("verif"), "{err}");
    assert_eq!(
        read(&db),
        "db-live",
        "a failed verify must not touch the database"
    );
}

#[test]
fn pre_drop_hook_snapshot_never_reads_dotenv() {
    use paddock_core::snapshot::{self, CreateOpts, DbOps, DbTarget, Site};
    struct Ops;
    impl DbOps for Ops {
        fn dump(&self, _: &DbTarget, out: &std::path::Path) -> snapshot::Res<()> {
            std::fs::write(out, "-- dump").map_err(|e| e.to_string())
        }
        fn restore(&self, _: &DbTarget, _: &std::path::Path) -> snapshot::Res<String> {
            Err("no".into())
        }
    }
    let root = std::env::temp_dir().join(format!("pdk-predrop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join(".env"), "APP_KEY=CANARY-SECRET-9f3a\n").unwrap();
    let store = root.join("snaps");
    // The hook (`paddock worktree remove --drop-db`) points `project` at a
    // placeholder and sets include_env = false.
    let m = snapshot::create(
        &store,
        &Site {
            name: "wt",
            project: &proj,
            db: Some(DbTarget {
                engine: "postgres".into(),
                name: "wt_feature".into(),
                port: Some(5432),
            }),
        },
        &CreateOpts {
            label: Some("pre-drop-wt_feature"),
            include_storage: false,
            include_env: false,
            include_files: false,
            max_bytes: 0,
            now_unix: snapshot::now_unix(),
        },
        &Ops,
    )
    .unwrap();
    assert!(
        m.entries
            .iter()
            .all(|e| !format!("{:?}", e.kind).to_lowercase().contains("env")),
        "{:?}",
        m.entries
    );
    for e in walk(&store) {
        let bytes = std::fs::read(&e).unwrap_or_default();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("CANARY-SECRET"),
            "{} leaked .env",
            e.display()
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

fn walk(p: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// A recording HTTP upstream: answers 200 `upstream-ok` and keeps every raw
/// request it receives.
struct Upstream {
    port: u16,
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

fn upstream() -> Upstream {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let s2 = seen.clone();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut c) = conn else { continue };
            let s3 = s2.clone();
            std::thread::spawn(move || {
                c.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut raw = Vec::new();
                let mut b = [0u8; 4096];
                while let Ok(n) = c.read(&mut b) {
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&b[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let want = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if body.len() >= want {
                            break;
                        }
                    }
                }
                s3.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).into_owned());
                let _ = c.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nupstream-ok",
                );
            });
        }
    });
    Upstream { port, seen }
}

/// One raw HTTP request through the proxy; returns the status code.
fn send(sb: &Sandbox, raw: &str) -> u16 {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", sb.ports.http)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    s.write_all(raw.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out)
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0)
}

#[test]
fn request_capture_redacts_secrets_and_replays_to_the_upstream() {
    let sb = Sandbox::new("reqs");
    sb.start_daemon();
    let up = upstream();
    sb.paddock_ok(&["proxy", "cap", &up.port.to_string()]);

    // Off by default: nothing is captured.
    assert_eq!(
        send(
            &sb,
            "GET /before HTTP/1.1\r\nHost: cap.test\r\nConnection: close\r\n\r\n"
        ),
        200
    );
    sb.paddock_ok(&["requests", "on", "cap"]);
    let status = sb.paddock_ok(&["requests", "status"]);
    assert!(status.contains("cap"), "{status}");

    let body = r#"{"name":"tom","password":"hunter2-body"}"#;
    let post = format!(
        "POST /login?token=qs-secret&page=2 HTTP/1.1\r\nHost: cap.test\r\nConnection: close\r\n\
         Authorization: Bearer sk-live-abc123\r\nCookie: laravel_session=sess-xyz\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    assert_eq!(send(&sb, &post), 200);
    assert_eq!(
        send(
            &sb,
            "GET /plain HTTP/1.1\r\nHost: cap.test\r\nConnection: close\r\n\r\n"
        ),
        200
    );

    let listed = sb.json(&["requests", "list", "cap"]);
    let text = listed.to_string();
    assert!(text.contains("/login"), "{listed}");
    assert!(text.contains("/plain"), "{listed}");
    assert!(!text.contains("/before"), "capture was off then: {listed}");
    for secret in ["sk-live-abc123", "sess-xyz", "hunter2-body", "qs-secret"] {
        assert!(!text.contains(secret), "{secret} leaked in list: {listed}");
    }
    assert!(text.contains("page=2"), "non-secret query kept: {listed}");
    let plain = sb.paddock_ok(&["requests", "list", "cap"]);
    assert!(!plain.contains("sk-live-abc123"), "{plain}");

    // Find the POST's id, show it redacted and raw.
    let rows = listed
        .as_array()
        .cloned()
        .or_else(|| listed["requests"].as_array().cloned())
        .unwrap_or_else(|| panic!("list shape: {listed}"));
    let post_row = rows
        .iter()
        .find(|r| r.to_string().contains("/login"))
        .expect("POST captured");
    let id = post_row["id"].as_u64().expect("numeric id").to_string();
    let shown = sb.json(&["requests", "show", "cap", &id]).to_string();
    for secret in ["sk-live-abc123", "sess-xyz", "hunter2-body", "qs-secret"] {
        assert!(!shown.contains(secret), "{secret} leaked in show: {shown}");
    }
    assert!(shown.contains("[REDACTED]"), "{shown}");
    let raw = sb
        .json(&["requests", "show", "cap", &id, "--raw"])
        .to_string();
    assert!(
        raw.contains("sk-live-abc123") && raw.contains("hunter2-body"),
        "{raw}"
    );

    // Replay: the upstream sees the original request (real secrets), flagged.
    let before = up.seen.lock().unwrap().len();
    let rep = sb.json(&["requests", "replay", "cap", &id]);
    assert!(
        !rep.to_string().contains("sk-live-abc123"),
        "replay output must stay redacted: {rep}"
    );
    let seen = up.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), before + 1, "{seen:?}");
    let last = seen.last().unwrap().to_lowercase();
    assert!(last.starts_with("post /login?"), "{last}");
    assert!(
        last.contains("authorization: bearer sk-live-abc123"),
        "{last}"
    );
    assert!(last.contains("x-paddock-replay: 1"), "{last}");
    assert!(last.contains("hunter2-body"), "{last}");

    sb.paddock_ok(&["requests", "off", "cap"]);
    let n = up.seen.lock().unwrap().len();
    assert_eq!(
        send(
            &sb,
            "GET /after HTTP/1.1\r\nHost: cap.test\r\nConnection: close\r\n\r\n"
        ),
        200
    );
    assert_eq!(up.seen.lock().unwrap().len(), n + 1);
}

#[test]
fn env_profiles_device_health_and_wire_on_one_site() {
    let sb = Sandbox::new("tools");
    sb.start_daemon();
    let dir = sb.static_site("ex", "hi");
    // A project that declares a PHP nobody has and an extension nobody has.
    std::fs::write(
        dir.join("composer.json"),
        r#"{"require":{"php":"^99.1","ext-nonexistentext":"*"}}"#,
    )
    .unwrap();
    let env0 = "APP_NAME=x\nMAIL_MAILER=log\nMAIL_HOST=old\nSTRIPE_SECRET=sk_keep_me\n";
    std::fs::write(dir.join(".env"), env0).unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "ex"]);

    // ---- env profiles
    let list = sb.json(&["env", "list"]);
    let names: Vec<&str> = list["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    for n in ["fast", "debug", "profile"] {
        assert!(names.contains(&n), "{list}");
    }
    let dbg = sb.json(&["env", "use", "debug", "ex", "--dry-run"]);
    assert_eq!(dbg["dry_run"], true, "{dbg}");
    assert_eq!(dbg["steps"][0]["verb"], "xdebug", "{dbg}");
    assert_eq!(dbg["steps"][0]["mode"], "debug", "{dbg}");
    let prof = sb.json(&["env", "use", "profile", "ex", "--dry-run"]);
    assert_eq!(prof["steps"][0]["verb"], "profile", "{prof}");
    assert_eq!(prof["steps"][0]["on"], true, "{prof}");
    let sites = sb.json(&["sites"]);
    assert!(
        sites[0]["env_profile"].is_null(),
        "a dry run must not record a profile: {sites}"
    );
    // `fast` needs no change on a fresh site, so applying it only records it.
    let fast = sb.json(&["env", "use", "fast", "ex"]);
    assert_eq!(fast["dry_run"], false, "{fast}");
    assert!(fast["steps"].as_array().unwrap().is_empty(), "{fast}");
    assert_eq!(sb.json(&["sites"])[0]["env_profile"], "fast");
    let bad = sb.paddock(&["env", "use", "nonesuch", "ex"]);
    assert!(!bad.status.success());

    // ---- device: off by default, no LAN URL until switched on for the site
    let dev = sb.json(&["device"]);
    assert_eq!(dev["enabled"], false, "{dev}");
    assert!(dev["sites"].as_array().unwrap().is_empty(), "{dev}");
    let url = sb.paddock(&["device", "url", "ex"]);
    assert!(!url.status.success());
    let err = String::from_utf8_lossy(&url.stderr);
    assert!(err.contains("paddock device on ex"), "{err}");

    // ---- health: the declared requirements the machine can't meet
    let h = sb.json(&["health", "ex"]);
    let row = &h["sites"][0];
    assert_eq!(row["name"], "ex", "{h}");
    assert_eq!(row["summary"]["ok"], false, "{h}");
    let ids: Vec<&str> = row["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"php.version"), "{ids:?}");
    assert!(ids.contains(&"php.ext.nonexistentext"), "{ids:?}");
    let msg = row["findings"].to_string();
    assert!(
        msg.contains("^99.1") && msg.contains("nonexistentext"),
        "{msg}"
    );
    // The same findings reach `sites --json` as a badge.
    assert_eq!(sb.json(&["sites"])[0]["health"]["ok"], false);

    // ---- wire: a dry run changes nothing; --apply backs up first
    let dry = sb.paddock_ok(&["wire", "ex", "mail"]);
    assert!(dry.contains("MAIL_HOST"), "{dry}");
    assert_eq!(read(&dir.join(".env")), env0, "dry run wrote .env");
    assert!(!dir.join(".env.paddock.bak").exists());
    sb.paddock_ok(&["wire", "ex", "mail", "--apply"]);
    assert_eq!(
        read(&dir.join(".env.paddock.bak")),
        env0,
        "backup is the old .env"
    );
    let env = read(&dir.join(".env"));
    assert!(env.contains("MAIL_MAILER=smtp\n"), "{env}");
    assert!(env.contains("MAIL_HOST=127.0.0.1\n"), "{env}");
    assert!(
        env.contains(&format!("MAIL_PORT={}\n", sb.ports.smtp)),
        "{env}"
    );
    assert!(
        env.contains("APP_NAME=x\n") && env.contains("STRIPE_SECRET=sk_keep_me\n"),
        "{env}"
    );
    assert!(
        !dry.contains("sk_keep_me") && !env.contains("old"),
        "{dry}\n{env}"
    );
}

#[test]
fn export_import_round_trip_keeps_secrets_out() {
    let a = Sandbox::new("expa");
    a.start_daemon();
    let site = a.home.join("Sites/alpha");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "alpha").unwrap();
    std::fs::write(
        site.join(".env"),
        "APP_KEY=base64:ENV-SECRET-111\nDB_PASSWORD=ENV-SECRET-222\n",
    )
    .unwrap();
    a.paddock_ok(&["link", site.to_str().unwrap(), "--name", "alpha"]);
    a.paddock_ok(&["tags", "add", "alpha", "client", "wip"]);
    a.paddock_ok(&[
        "proxy",
        "api",
        "http://admin:URL-SECRET-333@localhost:39999/v1?token=QS-SECRET-444",
        "--command",
        "API_TOKEN=CMD-SECRET-555 node server.js --port {port}",
    ]);

    let plain = a.root.join("setup.toml");
    let with_cmds = a.root.join("setup-cmds.toml");
    a.paddock_ok(&["export", "--out", plain.to_str().unwrap()]);
    a.paddock_ok(&[
        "export",
        "--out",
        with_cmds.to_str().unwrap(),
        "--include-commands",
    ]);
    for f in [&plain, &with_cmds] {
        let text = read(f);
        assert!(text.contains("~/Sites/alpha"), "home-relative path: {text}");
        assert!(text.contains("alpha") && text.contains("client"), "{text}");
        for secret in ["ENV-SECRET", "URL-SECRET", "QS-SECRET", "CMD-SECRET"] {
            assert!(
                !text.contains(secret),
                "{secret} leaked into {}: {text}",
                f.display()
            );
        }
        assert!(
            !text.contains(&a.home.to_string_lossy().into_owned()),
            "absolute home leaked: {text}"
        );
    }
    assert!(
        read(&with_cmds).contains("node server.js"),
        "commands included when asked"
    );
    assert!(
        !read(&plain).contains("node server.js"),
        "commands omitted by default"
    );

    // A second, fresh machine (its own HOME) with the same folder layout.
    let b = Sandbox::new("expb");
    b.start_daemon();
    let site_b = b.home.join("Sites/alpha");
    std::fs::create_dir_all(&site_b).unwrap();
    std::fs::write(site_b.join("index.html"), "alpha-b").unwrap();
    let dry = b.json(&["import-setup", plain.to_str().unwrap()]);
    assert_eq!(dry["applied"], false, "{dry}");
    assert!(!dry["actions"].as_array().unwrap().is_empty(), "{dry}");
    assert!(
        b.json(&["sites"]).as_array().unwrap().is_empty(),
        "a dry run changes nothing"
    );
    let done = b.json(&["import-setup", plain.to_str().unwrap(), "--apply"]);
    assert!(
        done["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["ok"] == true),
        "{done}"
    );
    let sites = b.json(&["sites"]);
    let alpha = sites
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "alpha")
        .unwrap_or_else(|| panic!("alpha not imported: {sites}"));
    assert!(
        alpha["path"].as_str().unwrap().ends_with("Sites/alpha"),
        "{alpha}"
    );
    let tags = alpha["tags"].to_string();
    assert!(tags.contains("client") && tags.contains("wip"), "{alpha}");
    let (status, body) = b.get("alpha.test", "/");
    assert_eq!((status, body.as_str()), (200, "alpha-b"));
    // Nothing from machine A's .env made it across.
    assert!(!site_b.join(".env").exists());
}

#[test]
fn templates_save_without_secrets_and_apply_into_a_new_folder() {
    let sb = Sandbox::new("tpl");
    sb.start_daemon();
    let dir = sb.static_site("starter", "<h1>starter</h1>");
    std::fs::write(dir.join(".env"), "APP_KEY=TPL-SECRET-1\n").unwrap();
    std::fs::write(dir.join(".env.example"), "APP_KEY=\n").unwrap();
    std::fs::create_dir_all(dir.join("node_modules/x")).unwrap();
    std::fs::write(dir.join("node_modules/x/i.js"), "x").unwrap();
    std::fs::create_dir_all(dir.join("vendor")).unwrap();
    std::fs::write(dir.join("vendor/a.php"), "x").unwrap();
    std::fs::write(dir.join("server.pem"), "TPL-SECRET-2").unwrap();
    std::fs::create_dir_all(dir.join("css")).unwrap();
    std::fs::write(dir.join("css/app.css"), "body{}").unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "starter"]);

    sb.paddock_ok(&["template", "save", "starter", "client-starter"]);
    let list = sb.paddock_ok(&["template", "list"]);
    assert!(list.contains("client-starter"), "{list}");
    let again = sb.paddock(&["template", "save", "starter", "client-starter"]);
    assert!(
        !again.status.success(),
        "saving over an existing template needs --force"
    );
    sb.paddock_ok(&["template", "save", "starter", "client-starter", "--force"]);

    let store = sb.paddock_dir().join("templates/client-starter");
    assert!(store.join("index.html").is_file() && store.join("css/app.css").is_file());
    for f in walk(&store) {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
        assert!(
            !text.contains("TPL-SECRET"),
            "{} holds a secret",
            f.display()
        );
    }
    assert!(!store.join(".env").exists());
    assert!(
        store.join(".env.example").is_file(),
        "the example env is kept"
    );
    assert!(!store.join("node_modules").exists() && !store.join("vendor").exists());
    assert!(!store.join("server.pem").exists());

    // `paddock new --template` is not wired into the CLI yet, so exercise the
    // library entry point it is meant to call.
    let dest = sb.root.join("sites/from-tpl");
    let n =
        paddock_core::template::apply(&sb.paddock_dir().join("templates"), "client-starter", &dest)
            .unwrap();
    assert!(n >= 3, "copied {n} files");
    assert_eq!(read(&dest.join("index.html")), "<h1>starter</h1>");
    assert!(!dest.join(paddock_core::template::META_FILE).exists());
    assert!(
        paddock_core::template::apply(&sb.paddock_dir().join("templates"), "client-starter", &dest)
            .is_err(),
        "non-empty destination refused"
    );
    // And the new folder serves like any other static site.
    sb.paddock_ok(&["link", dest.to_str().unwrap(), "--name", "from-tpl"]);
    assert_eq!(sb.get("from-tpl.test", "/").1, "<h1>starter</h1>");

    sb.paddock_ok(&["template", "delete", "client-starter"]);
    assert!(!store.exists());
}

#[test]
fn worktrees_are_served_on_their_own_hosts() {
    if !have("git") {
        return skip("git not installed");
    }
    let sb = Sandbox::new("wt");
    sb.start_daemon();
    let repo = sb.static_site("shop", "main-branch");
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &sb.home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    sb.paddock_ok(&["link", repo.to_str().unwrap(), "--name", "shop"]);

    let one = sb.root.join("wt/one");
    let two = sb.root.join("wt/two");
    sb.paddock_ok(&[
        "worktree",
        "add",
        "feat/one",
        "--site",
        "shop",
        "--path",
        one.to_str().unwrap(),
    ]);
    sb.paddock_ok(&[
        "worktree",
        "add",
        "feat/two",
        "--site",
        "shop",
        "--path",
        two.to_str().unwrap(),
    ]);
    std::fs::write(one.join("index.html"), "branch-one").unwrap();
    std::fs::write(two.join("index.html"), "branch-two").unwrap();

    let list = sb.json(&["worktree", "list", "--site", "shop"]);
    let text = list.to_string();
    assert!(
        text.contains("feat-one.shop.test") && text.contains("feat-two.shop.test"),
        "{list}"
    );
    assert_eq!(sb.get("feat-one.shop.test", "/").1, "branch-one");
    assert_eq!(sb.get("feat-two.shop.test", "/").1, "branch-two");
    assert_eq!(
        sb.get("shop.test", "/").1,
        "main-branch",
        "the parent is untouched"
    );

    sb.paddock_ok(&[
        "worktree", "remove", "feat/one", "--site", "shop", "--force",
    ]);
    assert!(!one.exists(), "worktree dir removed");
    assert_ne!(
        sb.get("feat-one.shop.test", "/").0,
        200,
        "its site is unlinked"
    );
    assert_eq!(sb.get("feat-two.shop.test", "/").1, "branch-two");
}

#[test]
fn mcp_server_speaks_jsonrpc_over_stdio_against_the_sandbox_daemon() {
    use std::io::{BufRead, BufReader, Write};
    let sb = Sandbox::new("mcp");
    sb.start_daemon();
    let dir = sb.static_site("mcpsite", "m");
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", "mcpsite"]);

    let mut child = sb
        .command(&["mcp"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let reader = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for l in BufReader::new(reader).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let mut rpc = |msg: Value| -> Value {
        if msg.get("id").is_none() {
            // A notification: no reply is expected.
            writeln!(stdin, "{msg}").unwrap();
            stdin.flush().unwrap();
            return Value::Null;
        }
        writeln!(stdin, "{msg}").unwrap();
        stdin.flush().unwrap();
        let line = rx
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|e| panic!("no reply to {msg}: {e}"));
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("not JSON ({e}): {line:?}"))
    };
    let init = rpc(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"e2e","version":"0"}}}),
    );
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 1);
    assert!(init["result"]["serverInfo"]["name"].is_string(), "{init}");
    assert!(
        init["result"]["capabilities"]["tools"].is_object(),
        "{init}"
    );
    // A notification gets no reply; the next request is answered in order.
    rpc(serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let list = rpc(serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    assert_eq!(list["id"], 2);
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert!(!tools.is_empty());
    for t in tools {
        assert!(t["name"].is_string() && t["inputSchema"].is_object(), "{t}");
    }
    assert!(tools
        .iter()
        .any(|t| t["name"] == "list_sites" && t["annotations"]["readOnlyHint"] == true));

    let call = rpc(
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"list_sites","arguments":{}}}),
    );
    assert_eq!(call["result"]["isError"], false, "{call}");
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    let sites: Value = serde_json::from_str(text).unwrap();
    assert_eq!(sites["sites"][0]["name"], "mcpsite", "{text}");
    assert_eq!(
        sites["http_port"], sb.ports.http,
        "talks to the sandbox daemon: {text}"
    );

    let bad = rpc(serde_json::json!({"jsonrpc":"2.0","id":4,"method":"nope"}));
    assert_eq!(bad["error"]["code"], -32601, "{bad}");
    drop(stdin);
    let _ = child.wait();
}

// @@APPEND@@

#[test]
fn projects_groups_and_links_round_trip_and_clean_up() {
    let a = Sandbox::new("orgs");
    a.start_daemon();
    for n in ["alpha", "beta"] {
        let d = a.home.join(format!("Sites/{n}"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("index.html"), n).unwrap();
        a.paddock_ok(&["link", d.to_str().unwrap(), "--name", n]);
    }
    a.paddock_ok(&["project", "add", "Acme Corp", "alpha", "beta"]);
    a.paddock_ok(&["group", "add", "Internal", "beta"]);
    a.paddock_ok(&["links", "set", "alpha", "prod", "https://acme.example"]);
    a.paddock_ok(&[
        "links",
        "set",
        "alpha",
        "staging",
        "https://stg.acme.example",
    ]);
    a.paddock_ok(&["links", "add", "alpha", "Figma", "https://figma.com/f"]);
    // Hostile or malformed input is refused, and nothing is stored.
    for bad in [
        "javascript:alert(1)",
        "data:text/html,x",
        "https://u:p@evil.test",
    ] {
        assert!(
            !a.paddock(&["links", "set", "alpha", "repo", bad])
                .status
                .success(),
            "{bad}"
        );
    }
    let find = |sites: &Value, n: &str| {
        sites
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == n)
            .cloned()
            .unwrap()
    };
    let alpha = find(&a.json(&["sites"]), "alpha");
    assert_eq!(alpha["project"], "acme-corp");
    assert_eq!(alpha["links"]["production"], "https://acme.example");
    assert!(alpha["links"]["repo"].is_null(), "{alpha}");
    assert_eq!(find(&a.json(&["sites"]), "beta")["group"], "internal");

    a.paddock_ok(&["project", "rename", "acme corp", "acme"]);
    assert_eq!(find(&a.json(&["sites"]), "beta")["project"], "acme");
    let pl = a.json(&["project", "list"]);
    assert_eq!(pl["projects"][0]["count"], 2, "{pl}");

    // Unlinking a site takes its project/group/links with it.
    a.paddock_ok(&["unlink", "alpha"]);
    let cfg = std::fs::read_to_string(a.home.join(".paddock/config.toml")).unwrap();
    assert!(
        !cfg.contains("stg.acme.example"),
        "links left behind: {cfg}"
    );
    assert!(cfg.contains("beta"), "{cfg}");
    a.paddock_ok(&["project", "delete", "acme"]);
    assert!(find(&a.json(&["sites"]), "beta")["project"].is_null());
}
