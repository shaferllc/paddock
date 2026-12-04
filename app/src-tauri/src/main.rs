//! Paddock desktop shell.
//!
//! No dply logic lives here. Every command shells out to the `paddock` binary
//! (with `--json` for reads), exactly like the SwiftUI app's `PaddockCLI`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

mod walkthrough;

const DUMPS_ADDR: &str = "127.0.0.1:9912";

/// A real file, not the empty placeholder dev builds drop in for externalBin.
fn usable(p: &std::path::Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "paddock.exe" } else { "paddock" }
}

/// Order: `$PADDOCK_BIN` -> beside this executable (bundled) -> newest workspace
/// build (dev checkouts) -> `paddock` on PATH.
fn resolve_binary() -> Result<PathBuf, String> {
    let mut tried = vec![];
    // `DPL_BIN` is the pre-rename name; still honoured.
    if let Ok(p) = std::env::var("PADDOCK_BIN").or_else(|_| std::env::var("DPL_BIN")) {
        let p = PathBuf::from(p);
        if usable(&p) {
            return Ok(p);
        }
        tried.push(format!("{} (PADDOCK_BIN)", p.display()));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        let p = dir.join(exe_name());
        if usable(&p) {
            return Ok(p);
        }
        tried.push(p.display().to_string());
    }
    // GUI apps don't inherit the shell PATH, so look in the places paddock actually lives:
    // a sibling Helpers dir (macOS bundle), the Paddock app's bundled copy, and the usual install dirs.
    let mut spots: Vec<PathBuf> = vec![];
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        spots.push(dir.join("../Helpers").join(exe_name()));
    }
    spots.push(PathBuf::from("/Applications/Paddock.app/Contents/Helpers").join(exe_name()));
    // Home-relative spots only when HOME is a real absolute path; never fall back to "".
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) {
        spots.push(home.join(".paddock/bin").join(exe_name()));
        spots.push(home.join(".cargo/bin").join(exe_name()));
    }
    for d in ["/opt/homebrew/bin", "/usr/local/bin"] {
        spots.push(PathBuf::from(d).join(exe_name()));
    }
    spots.retain(|p| p.is_absolute());
    if let Some(p) = spots.iter().find(|p| usable(p)) {
        return Ok(p.clone());
    }
    tried.extend(spots.iter().map(|p| p.display().to_string()));
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let newest = ["release", "debug"]
        .iter()
        .map(|d| ws.join(d).join(exe_name()))
        .filter_map(|p| {
            let m = std::fs::metadata(&p).ok()?.modified().ok()?;
            Some((p, m))
        })
        .max_by_key(|(_, m): &(PathBuf, SystemTime)| *m);
    if let Some((p, _)) = newest {
        return Ok(p);
    }
    tried.push(format!("{}/{{release,debug}}/{}", ws.display(), exe_name()));
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let p = dir.join(exe_name());
            if usable(&p) {
                return Ok(p);
            }
        }
    }
    Err(format!(
        "Couldn't find the `paddock` binary. Tried:\n{}\n\nInstall paddock, build it with `cargo build`, or set PADDOCK_BIN.",
        tried.join("\n")
    ))
}

/// Run `paddock <args>`; returns stdout. paddock's own "error: ..." stderr becomes the message.
fn run_raw(args: &[String]) -> Result<Vec<u8>, String> {
    let bin = resolve_binary()?;
    let out = Command::new(bin).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = msg.strip_prefix("error: ").unwrap_or(&msg).to_string();
    Err(if msg.is_empty() {
        format!("`paddock {}` failed ({})", args.join(" "), out.status)
    } else {
        msg
    })
}

/// Read command: `paddock <args> --json`, decoded.
#[tauri::command]
async fn paddock_json(args: Vec<String>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut a = args;
        a.push("--json".into());
        let data = run_raw(&a)?;
        serde_json::from_slice(&data).map_err(|e| format!("Couldn't parse JSON from `paddock {}`: {e}", a.join(" ")))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Write command: `paddock <args>`; returns trimmed stdout.
#[tauri::command]
async fn paddock_run(args: Vec<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        run_raw(&args).map(|b| String::from_utf8_lossy(&b).trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Run `paddock <args>` and forward every stdout line to the webview as a `paddock-stream`
/// event `{id, line}`, then `{id, done: true, code}`. Used by the New site wizard so progress is live.
/// Stderr is forwarded too, as `{id, line, stderr: true}`.
#[tauri::command]
async fn paddock_stream(app: tauri::AppHandle, id: String, args: Vec<String>, stdin: Option<String>) -> Result<i32, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let bin = resolve_binary()?;
        let mut cmd = Command::new(bin);
        cmd.args(&args)
            .stdin(if stdin.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        // Own process group so Cancel can stop the whole tree (php, ssh, ...), not just the CLI.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
            // A writer thread: a big request must not deadlock against a child that is writing output.
            std::thread::spawn(move || { let _ = std::io::Write::write_all(&mut si, text.as_bytes()); });
        }
        STREAMS.lock().unwrap().insert(id.clone(), child.id());
        let err = child.stderr.take();
        let (app2, id2) = (app.clone(), id.clone());
        let t = std::thread::spawn(move || {
            if let Some(e) = err {
                for line in std::io::BufRead::lines(std::io::BufReader::new(e)).map_while(Result::ok) {
                    let _ = app2.emit("paddock-stream", serde_json::json!({"id": id2, "line": line, "stderr": true}));
                }
            }
        });
        if let Some(o) = child.stdout.take() {
            for line in std::io::BufRead::lines(std::io::BufReader::new(o)).map_while(Result::ok) {
                let _ = app.emit("paddock-stream", serde_json::json!({"id": id, "line": line}));
            }
        }
        let _ = t.join();
        let code = child.wait().map_err(|e| e.to_string())?.code().unwrap_or(-1);
        STREAMS.lock().unwrap().remove(&id);
        let _ = app.emit("paddock-stream", serde_json::json!({"id": id, "done": true, "code": code}));
        Ok(code)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Live `paddock_stream` children by stream id (their pid is also their process-group id).
static STREAMS: std::sync::Mutex<std::collections::BTreeMap<String, u32>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Stop a running `paddock_stream` (SIGTERM to its whole process group). Unknown ids are ignored.
#[tauri::command]
fn paddock_cancel(id: String) {
    let pid = STREAMS.lock().unwrap().get(&id).copied();
    if let Some(pid) = pid {
        let _ = Command::new("kill").args(["-TERM", &format!("-{pid}")]).status();
    }
}

/// Native folder picker without a plugin: `osascript` on macOS, `zenity` elsewhere.
/// Returns `None` when the user cancels.
#[tauri::command]
async fn pick_folder(start: Option<String>) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let out = if cfg!(target_os = "macos") {
            let script = match start.as_deref().filter(|s| std::path::Path::new(s).is_dir()) {
                Some(d) => format!("POSIX path of (choose folder with prompt \"Choose a folder\" default location POSIX file \"{}\")", d.replace('\\', "").replace('"', "")),
                None => "POSIX path of (choose folder with prompt \"Choose a folder\")".to_string(),
            };
            Command::new("osascript").args(["-e", &script]).output()
        } else {
            Command::new("zenity").args(["--file-selection", "--directory"]).output()
        }
        .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Ok(None); // cancelled (osascript exits 1)
        }
        let p = String::from_utf8_lossy(&out.stdout).trim().trim_end_matches('/').to_string();
        Ok(if p.is_empty() { None } else { Some(p) })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Open a project folder in the file manager (`folder`) or in the first editor found (`editor`).
#[tauri::command]
async fn open_path(kind: String, path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !std::path::Path::new(&path).is_dir() {
            return Err(format!("{path} doesn't exist"));
        }
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        if kind == "folder" {
            return Command::new(opener).arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string());
        }
        // Editors: CLI launchers first, then macOS app names.
        for cli in ["cursor", "code", "zed", "subl", "phpstorm"] {
            if Command::new(cli).arg(&path).spawn().is_ok() {
                return Ok(());
            }
        }
        if cfg!(target_os = "macos") {
            for app in ["Cursor", "Visual Studio Code", "Zed", "PhpStorm", "Sublime Text"] {
                if Command::new("open").args(["-a", app, &path]).status().map(|s| s.success()).unwrap_or(false) {
                    return Ok(());
                }
            }
        }
        Err("No editor found. Install VS Code, Cursor, Zed or PhpStorm, or open the folder instead.".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Does this `paddock` build have the subcommand? (The UI hides features the CLI lacks, e.g. `import`.)
#[tauri::command]
async fn paddock_has(name: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
        run_raw(&[name, "--help".into()]).is_ok()
    })
    .await
    .unwrap_or(false)
}

/// Where `paddock` lives, so the UI can show copy-pasteable `sudo <path> setup` commands.
#[tauri::command]
fn paddock_path() -> Result<String, String> {
    resolve_binary().map(|p| p.display().to_string())
}

// Pre-rename IPC command names. The web frontend (app/src) still invokes
// `dpl_json`/`dpl_run`/`dpl_has`/`dpl_path`; keep them as thin aliases of the
// `paddock_*` commands until it is switched over.
#[tauri::command]
async fn dpl_json(args: Vec<String>) -> Result<Value, String> {
    paddock_json(args).await
}
#[tauri::command]
async fn dpl_run(args: Vec<String>) -> Result<String, String> {
    paddock_run(args).await
}
#[tauri::command]
async fn dpl_has(name: String) -> bool {
    paddock_has(name).await
}
#[tauri::command]
fn dpl_path() -> Result<String, String> {
    paddock_path()
}

/// Apply a doctor fix. Only plain `paddock ...` commands run here; sudo, placeholder
/// and non-paddock fixes are refused so the UI can copy them instead.
#[tauri::command]
async fn run_fix(command: String, sudo: bool, placeholder: bool) -> Result<String, String> {
    let parts: Vec<String> = command.split_whitespace().map(String::from).collect();
    if sudo || placeholder || command.contains('<') {
        return Err("This fix needs a terminal or editing first; copy it instead.".into());
    }
    // `dpl` is what an un-upgraded CLI still prints in its fix commands.
    if !matches!(parts.first().map(String::as_str), Some("paddock" | "dpl")) {
        return Err("Only paddock fixes run in-app; copy this one to a terminal.".into());
    }
    // A fix string is text from a CLI, never a reason to deploy: only the Deploy
    // tab's own confirm dialog runs `paddock deploy run --confirm`.
    if parts.get(1).map(String::as_str) == Some("deploy") {
        return Err("Deploys are only started from the Deploy tab; copy this one to a terminal.".into());
    }
    paddock_run(parts[1..].to_vec()).await
}

/// Snapshot of the daemon's dump stream (paddockd serves it at :9912): read for a
/// short window, return the JSON lines seen. The UI polls and de-dupes by id.
#[tauri::command]
async fn dumps_snapshot() -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let addr = DUMPS_ADDR.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
            .map_err(|_| "paddockd isn't serving dumps (is the daemon running?)".to_string())?;
        s.set_read_timeout(Some(Duration::from_millis(600))).ok();
        s.write_all(format!("GET /dumps/stream HTTP/1.1\r\nHost: {DUMPS_ADDR}\r\nConnection: close\r\n\r\n").as_bytes())
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        // Timeout/EOF ends the window; whatever arrived is the backfill.
        while buf.len() < 8 * 1024 * 1024 {
            match s.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let text = String::from_utf8_lossy(&buf);
        let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
        // Non-JSON lines (chunk sizes) are skipped.
        Ok(body.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).filter(|v| v.is_object()).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Turn the daemon's `type:"alert"` events (failed job, N+1, slow route) into
/// macOS notifications. The daemon runs under launchd, outside the GUI session, so
/// the app — which is in it — tails the dump stream and posts them. Only alerts
/// from the last 30 s notify: every (re)connect backfills the daemon's ring.
fn spawn_alert_notifier() {
    std::thread::spawn(|| loop {
        if let Some(addr) = DUMPS_ADDR.to_socket_addrs().ok().and_then(|mut a| a.next()) {
            if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
                let req = format!("GET /dumps/stream HTTP/1.1\r\nHost: {DUMPS_ADDR}\r\n\r\n");
                if s.write_all(req.as_bytes()).is_ok() {
                    use std::io::BufRead;
                    // Chunk-size lines and headers aren't JSON and are skipped.
                    for line in std::io::BufReader::new(s).lines().map_while(Result::ok) {
                        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                        if v["type"] != "alert" {
                            continue;
                        }
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as f64)
                            .unwrap_or(0.0);
                        if now_ms - v["received_at"].as_f64().unwrap_or(0.0) < 30_000.0 {
                            notify(v["title"].as_str().unwrap_or("Paddock"), v["body"].as_str().unwrap_or(""));
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
    });
}

/// Post one notification. The text travels as `argv` items, never spliced into
/// the script, so a hostile job name or SQL string can't inject AppleScript.
fn notify(title: &str, body: &str) {
    // A leading `-` could be read as an osascript option; clip length too.
    let clean = |s: &str| format!(" {}", s.chars().take(200).collect::<String>());
    let (title, body) = (clean(title), clean(body));
    let _ = std::process::Command::new("osascript")
        .args([
            "-e", "on run argv",
            "-e", "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e", "end run",
            &title, &body,
        ])
        .status();
}

/* ---- daemon debug tools (served by paddockd as web pages) ------------------------------ */

/// (name, window title, path, needs the Web Tinker token). The only tools `open_tool` will open.
const TOOLS: &[(&str, &str, &str, bool)] = &[
    ("queries", "Query inspector", "/queries", false),
    ("exceptions", "Exceptions", "/exceptions", false),
    ("logs", "Live logs", "/logs", false),
    ("performance", "Performance", "/performance", false),
    ("webhooks", "Webhooks", "/webhooks", true),
    ("mocks", "API mocks", "/mocks", false),
    ("requests", "Requests", "/requests", true),
    ("timeline", "Request timeline", "/timeline", false),
    ("queues", "Queues", "/queues", true),
    ("dumps-view", "Dumps", "/dumps-view", true),
    ("mail", "Mail", "/mail", true),
    ("frontend", "Frontend", "/frontend", true),
    ("loadtest", "Load test", "/loadtest", true),
    ("traces", "Traces", "/traces", true),
    ("cron", "Cron monitor", "/cron", true),
    ("pulse", "Pulse", "/pulse", false),
    ("lighthouse", "Page speed", "/lighthouse", true),
    ("api", "API client", "/api", true),
    ("processes", "Processes", "/processes", true),
    ("flags", "Feature flags", "/flags", true),
    ("snapshots", "Snapshots", "/snapshots", true),
    ("database", "Database", "/database", true),
    ("storage", "Storage", "/storage", true),
    ("outbound", "Outbound", "/outbound", true),
    ("redis", "Redis", "/redis", true),
    ("tinker", "Web Tinker", "/tinker", true),
];

/// Allow-list lookup plus URL building. The token rides in the fragment, which is never sent
/// to the server or logged; anything but hex is refused so it can't alter the URL.
fn tool_url(tool: &str, token: Option<&str>) -> Result<(&'static str, String), String> {
    let &(_, title, path, secret) = TOOLS.iter().find(|t| t.0 == tool).ok_or_else(|| "Unknown tool".to_string())?;
    let mut url = format!("http://{DUMPS_ADDR}{path}");
    if secret {
        let t = token.map(str::trim).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit()));
        url.push('#');
        url.push_str(t.ok_or("The access token isn't available yet. Restart paddockd and try again.")?);
    }
    Ok((title, url))
}

/// `$XDG_RUNTIME_DIR/paddock/tinker-token`, else `~/.paddock/run/tinker-token` (mirrors paddock-core).
fn read_token() -> Option<String> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x).join("paddock"),
        None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".paddock/run"),
    };
    std::fs::read_to_string(dir.join("tinker-token")).ok()
}

fn daemon_up() -> bool {
    DUMPS_ADDR.to_socket_addrs().ok().and_then(|mut a| a.next()).is_some_and(|a| TcpStream::connect_timeout(&a, Duration::from_millis(500)).is_ok())
}

/// Open (or focus) the tool's own window. Shared by the command and the tray menu.
fn open_tool_window(app: &tauri::AppHandle, tool: &str) -> Result<(), String> {
    if !daemon_up() {
        return Err("paddockd isn't running".into());
    }
    let (title, url) = tool_url(tool, read_token().as_deref())?;
    let label = format!("tool-{tool}");
    if let Some(w) = app.get_webview_window(&label) {
        let _ = w.show();
        let _ = w.unminimize();
        return w.set_focus().map_err(|e| e.to_string());
    }
    let url = url.parse().map_err(|_| "bad tool url".to_string())?;
    WebviewWindowBuilder::new(app, label, WebviewUrl::External(url))
        .title(format!("Paddock · {title}"))
        .inner_size(1000.0, 700.0)
        .min_inner_size(640.0, 420.0)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Async + blocking thread so the window is built off the main thread (sync commands can deadlock on Windows).
#[tauri::command]
async fn open_tool(app: tauri::AppHandle, tool: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || open_tool_window(&app, &tool)).await.map_err(|e| e.to_string())?
}

/// Item count of a JSON array body; anything else is `None`.
fn count_json(body: &str) -> Option<usize> {
    serde_json::from_str::<Value>(body.trim()).ok()?.as_array().map(Vec::len)
}

/// Body of a 200 response, de-chunked when needed.
fn http_body(raw: &str) -> Option<String> {
    let (head, body) = raw.split_once("\r\n\r\n")?;
    if head.lines().next()?.split_whitespace().nth(1) != Some("200") {
        return None;
    }
    if !head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        return Some(body.to_string());
    }
    let (mut out, mut rest) = (String::new(), body);
    loop {
        let (size, tail) = rest.split_once("\r\n")?;
        let n = usize::from_str_radix(size.split(';').next()?.trim(), 16).ok()?;
        if n == 0 {
            return Some(out);
        }
        out.push_str(tail.get(..n)?);
        rest = tail.get(n..)?.strip_prefix("\r\n")?;
    }
}

fn fetch_count(path: &str) -> Option<usize> {
    let addr = DUMPS_ADDR.to_socket_addrs().ok()?.next()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(600)).ok()?;
    s.set_read_timeout(Some(Duration::from_millis(600))).ok()?;
    s.set_write_timeout(Some(Duration::from_millis(600))).ok()?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {DUMPS_ADDR}\r\nConnection: close\r\n\r\n").as_bytes()).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    while buf.len() < 4 * 1024 * 1024 {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    count_json(&http_body(&String::from_utf8_lossy(&buf))?)
}

/// Badge numbers for the Debug tools cards. A count the daemon can't give is null, never an error.
#[tauri::command]
async fn tool_counts() -> Value {
    tauri::async_runtime::spawn_blocking(|| {
        let (e, w, m, r) = std::thread::scope(|sc| {
            let e = sc.spawn(|| fetch_count("/exceptions.json"));
            let w = sc.spawn(|| fetch_count("/webhooks.json"));
            let m = sc.spawn(|| fetch_count("/mocks.json"));
            let r = fetch_count("/redis/instances.json");
            (e.join().ok().flatten(), w.join().ok().flatten(), m.join().ok().flatten(), r)
        });
        serde_json::json!({"exceptions": e, "webhooks": w, "mocks": m, "redis": r})
    })
    .await
    .unwrap_or(Value::Null)
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            paddock_json, paddock_run, paddock_stream, paddock_cancel, pick_folder, open_path, run_fix, paddock_has, paddock_path, dumps_snapshot, open_tool, tool_counts,
            dpl_json, dpl_run, dpl_has, dpl_path,
            walkthrough::walkthrough_action, walkthrough::walkthrough_check, walkthrough::walkthrough_save, walkthrough::walkthrough_load
        ])
        .setup(|app| {
            spawn_alert_notifier();
            let show = MenuItem::with_id(app, "show", "Show Paddock", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let items = TOOLS
                .iter()
                .map(|t| MenuItem::with_id(app, format!("tool:{}", t.0), t.1, true, None::<&str>))
                .collect::<Result<Vec<_>, _>>()?;
            let refs: Vec<&dyn tauri::menu::IsMenuItem<_>> = items.iter().map(|i| i as _).collect();
            let tools = Submenu::with_items(app, "Debug tools", true, &refs)?;
            let menu = Menu::with_items(app, &[&show, &tools, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("Paddock")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "show" => show_main(app),
                    "quit" => app.exit(0),
                    id => {
                        if let Some(tool) = id.strip_prefix("tool:") {
                            // Off the menu's thread; there's no toast from the tray, so failures notify.
                            let (app, tool) = (app.clone(), tool.to_string());
                            std::thread::spawn(move || {
                                if let Err(e) = open_tool_window(&app, &tool) {
                                    notify("Paddock", &e);
                                }
                            });
                        }
                    }
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show_main(tray.app_handle());
                    }
                });
            // The menu bar wants a monochrome template image (macOS tints it for light/dark);
            // elsewhere the full-colour window icon reads better.
            #[cfg(target_os = "macos")]
            {
                tray = tray.icon_templated(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/trayTemplate@2x.png"
                ))?);
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        // Closing the window hides to the tray; Quit lives in the tray menu.
        .on_window_event(|w, e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Paddock app");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_urls() {
        assert_eq!(tool_url("queries", None).unwrap().1, "http://127.0.0.1:9912/queries");
        // No token leaks into pages that don't need one.
        assert_eq!(tool_url("exceptions", Some("abc")).unwrap().1, "http://127.0.0.1:9912/exceptions");
        assert_eq!(tool_url("tinker", Some("  0aF9\n")).unwrap().1, "http://127.0.0.1:9912/tinker#0aF9");
        assert!(tool_url("redis", Some("ab/../c")).is_err());
        assert!(tool_url("webhooks", None).is_err());
        assert!(tool_url("webhooks", Some("")).is_err());
        assert!(tool_url("../etc", None).is_err());
        assert!(tool_url("tool-queries", None).is_err());
        assert!(TOOLS.iter().all(|t| t.2.starts_with('/') && tool_url(t.0, Some("ab")).is_ok()));
    }

    #[test]
    fn counts() {
        assert_eq!(count_json("[{\"a\":1},{}]"), Some(2));
        assert_eq!(count_json(" [] "), Some(0));
        for bad in ["", "null", "{\"a\":[1]}", "<html>", "[1,"] {
            assert_eq!(count_json(bad), None, "{bad}");
        }
    }

    #[test]
    fn bodies() {
        assert_eq!(http_body("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]").as_deref(), Some("[]"));
        assert_eq!(http_body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2\r\n2]\r\n0\r\n\r\n").as_deref(), Some("[1,2]"));
        assert_eq!(http_body("HTTP/1.1 403 Forbidden\r\n\r\nforbidden"), None);
        assert_eq!(http_body("garbage"), None);
        assert_eq!(http_body("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n"), None);
    }
}
