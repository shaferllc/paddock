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
        sb.json(&["queue", "failed", "qapp"]).as_array().unwrap().len(),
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

    sb.paddock_ok(&["schedule", "on", "sapp"]);
    let st = sb.json(&["schedule", "status", "sapp"]);
    assert_eq!(st["schedule"]["enabled"], true, "{st}");
    // `schedule:list` is how status shows the defined tasks.
    assert!(
        st["tasks"].to_string().contains("fake-task"),
        "task list missing: {st}"
    );

    // run-now invokes schedule:run exactly once and reports what it printed.
    let runs = |app: &Fake| {
        app.artisan_log()
            .iter()
            .filter(|l| l.contains(" schedule:run"))
            .count()
    };
    let before = runs(&app);
    let out = sb.paddock_ok(&["schedule", "run-now", "sapp"]);
    assert!(out.contains("Running scheduled command: fake-task"), "{out}");
    assert_eq!(runs(&app), before + 1, "{:?}", app.artisan_log());
    let st = sb.json(&["schedule", "status", "sapp"]);
    let last = &st["schedule"]["last"];
    assert_eq!(last["exit"], 0, "{st}");
    assert!(last.to_string().contains("fake-task"), "{st}");

    sb.paddock_ok(&["schedule", "off", "sapp"]);
    let st = sb.json(&["schedule", "status", "sapp"]);
    assert_eq!(st["schedule"]["enabled"], false, "{st}");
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
    let env_before = "APP_NAME=Fake\n# a comment\nREVERB_APP_KEY=mykey\nREVERB_PORT=8080\nZ_LAST=1\n";
    std::fs::write(app.dir.join(".env"), env_before).unwrap();
    app.link(&sb);

    let out = sb.paddock_ok(&["reverb", "on", "rvb"]);
    assert!(out.contains("Reverb on"), "{out}");
    let env = std::fs::read_to_string(app.dir.join(".env")).unwrap();
    assert!(env.starts_with("APP_NAME=Fake\n# a comment\n"), "{env}");
    assert!(env.contains("REVERB_APP_KEY=mykey\n"), "key kept: {env}");
    assert!(env.contains("Z_LAST=1\n"), "{env}");
    assert!(env.contains("REVERB_APP_ID=") && env.contains("REVERB_APP_SECRET="), "{env}");
    assert!(env.contains("REVERB_HOST=rvb.test\n"), "{env}");
    assert!(env.contains("REVERB_SCHEME=http\n"), "{env}");
    assert!(!env.contains("REVERB_PORT=8080"), "stale port replaced: {env}");
    let st = sb.json(&["reverb", "status", "rvb"]);
    assert_eq!(st["sites"][0]["enabled"], true, "{st}");
    assert_eq!(st["sites"][0]["credentials"], true, "{st}");
    // Re-running is a no-op on .env.
    sb.paddock_ok(&["reverb", "on", "rvb"]);
    assert_eq!(env, std::fs::read_to_string(app.dir.join(".env")).unwrap());

    // /apps is always Reverb's: it starts (lazily) and answers.
    let (status, body) = sb.get("rvb.test", "/apps/1/events");
    assert_eq!((status, body.as_str()), (200, "reverb-http /apps/1/events"), "{}", sb.log_tail());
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
    assert!(head.contains("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="), "accept key: {head}");
    ws.write_all(b"ping-1").unwrap();
    let mut buf = [0u8; 64];
    let n = ws.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"echo:ping-1");
    drop(ws);

    // Off stops the server and removes the routes; .env is left alone.
    let env_on = std::fs::read_to_string(app.dir.join(".env")).unwrap();
    sb.paddock_ok(&["reverb", "off", "rvb"]);
    assert!(wait_until(30, || !alive(rpid)), "reverb survived `reverb off`");
    assert_eq!(env_on, std::fs::read_to_string(app.dir.join(".env")).unwrap());
    let (_, body) = sb.get("rvb.test", "/apps/1/events");
    assert!(!body.contains("reverb-http"), "{body}");
    assert_eq!(sb.json(&["reverb", "status", "rvb"])["sites"][0]["enabled"], false);
}

// @@APPEND@@
