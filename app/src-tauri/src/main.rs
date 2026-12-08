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
        let _ = Command::new("kill").args(["-TERM", "--", &format!("-{pid}")]).status();
    }
}

/// Native folder picker without a plugin: `osascript` on macOS, `zenity` elsewhere.
/// Returns `None` when the user cancels.
#[tauri::command]
async fn pick_folder(start: Option<String>) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let out = if cfg!(target_os = "macos") {
            let script = match start.as_deref().filter(|s| std::path::Path::new(s).is_dir()) {
                Some(d) => format!("POSIX path of (choose folder with prompt \"Choose a folder\" default location POSIX file \"{}\")", d.replace(['\\', '"'], "")),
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
        // The saved default editor (or the first installed one), if the CLI can.
        if cfg!(target_os = "macos") && run_raw(&["open".into(), "--dir".into(), path.clone(), "--in".into(), "editor".into()]).is_ok() {
            return Ok(());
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

/* ---- WordPress panel ---------------------------------------------------------------- */

/// A site name as `paddock` knows it: lowercase letters, digits, `.`, `-`, `_`; never a flag.
fn valid_site(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && !s.starts_with(['-', '.']) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// The only wp-cli commands the "Run wp" box runs. Each is read-only.
const WP_READ_ONLY: &[&[&str]] = &[&["plugin", "list"], &["theme", "list"], &["core", "version"], &["cron", "event", "list"], &["user", "list"], &["option", "get"]];

/// `plugin list --format=json`-style flags that may follow an allowed command.
fn wp_flag_ok(cmd: &[&str], f: &str) -> bool {
    let word = |v: &str, max: usize, extra: &[char]| !v.is_empty() && v.len() <= max && v.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c));
    match f.split_once('=') {
        Some(("--format", v)) => matches!(v, "table" | "json" | "csv" | "yaml" | "count" | "ids"),
        Some(("--fields", v)) => word(v, 120, &['_', ',', '.']),
        Some(("--status" | "--role", v)) => word(v, 30, &['_', '-']),
        None => f == "--extra" && cmd == ["core", "version"],
        _ => false,
    }
}

/// `line` is what the person typed after `wp`. Returns the argv for `paddock` (no shell is involved).
/// Anything outside the allow-list, any extra word and any other flag (`--exec`, `--path`, `--ssh`, `--require`) is refused.
fn wp_read_args(site: &str, line: &str) -> Result<Vec<String>, String> {
    if !valid_site(site) {
        return Err("Not a valid site name".into());
    }
    if line.len() > 200 || line.chars().any(char::is_control) {
        return Err("That command is too long".into());
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    let cmd = WP_READ_ONLY.iter().find(|c| words.starts_with(c)).ok_or_else(|| {
        let ok: Vec<String> = WP_READ_ONLY.iter().map(|c| c.join(" ")).collect();
        format!("Only read-only commands run here: {}", ok.join(", "))
    })?;
    let mut rest = &words[cmd.len()..];
    if *cmd == ["option", "get"] {
        let name = rest.first().ok_or("option get needs an option name")?;
        if name.len() > 100 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-')) || name.starts_with('-') {
            return Err("That isn't a valid option name".into());
        }
        rest = &rest[1..];
    }
    if let Some(bad) = rest.iter().find(|f| !wp_flag_ok(cmd, f)) {
        return Err(format!("`{bad}` isn't allowed here"));
    }
    let mut argv: Vec<String> = vec!["wp".into(), site.into(), "--".into()];
    argv.extend(words.iter().map(|w| w.to_string()));
    Ok(argv)
}

/// The only wp-cli commands that change something and may run from the WordPress screen. Each is its own
/// named action (never free text), and the screen asks first.
const WP_ACTIONS: &[(&str, &[&str])] = &[("plugin-update-all", &["plugin", "update", "--all"])];

/// argv for `paddock wp <site> -- <fixed wp-cli words>` for a named action; unknown actions and bad site names are refused.
fn wp_act_args(site: &str, action: &str) -> Result<Vec<String>, String> {
    if !valid_site(site) {
        return Err("Not a valid site name".into());
    }
    let (_, words) = WP_ACTIONS.iter().find(|(a, _)| *a == action).ok_or("That isn't an action the WordPress screen can run")?;
    let mut argv: Vec<String> = vec!["wp".into(), site.into(), "--".into()];
    argv.extend(words.iter().map(|w| w.to_string()));
    Ok(argv)
}

/// Is `site` a name in `paddock sites --json`?
fn site_registered(sites: &Value, site: &str) -> bool {
    sites.as_array().is_some_and(|l| l.iter().any(|s| s["name"].as_str() == Some(site)))
}

/// Run one named, confirmed-in-the-UI wp-cli action (e.g. `plugin-update-all`) for a registered WordPress site.
/// Output is capped at 256 KB and the run stops after 10 minutes.
#[tauri::command]
async fn wp_act(site: String, action: String) -> Result<String, String> {
    let args = wp_act_args(&site, &action)?;
    tauri::async_runtime::spawn_blocking(move || {
        let list = run_raw(&["sites".into(), "--json".into()])?;
        let list: Value = serde_json::from_slice(&list).map_err(|e| e.to_string())?;
        if !site_registered(&list, &site) {
            return Err(format!("No site named `{site}`"));
        }
        run_capped(&args, 256 * 1024, Duration::from_secs(600))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// `paddock wp import <site> <file> [--from <old URL>]`, validated. The file must be an existing
/// absolute `.sql` / `.sql.gz` path; the URL is `http(s)://host...` with no quotes, spaces or leading dash.
fn wp_import_args(site: &str, file: &str, from: Option<&str>) -> Result<Vec<String>, String> {
    if !valid_site(site) {
        return Err("Not a valid site name".into());
    }
    let p = std::path::Path::new(file);
    let lower = file.to_lowercase();
    if !p.is_absolute() || !(lower.ends_with(".sql") || lower.ends_with(".sql.gz")) {
        return Err("Choose a .sql or .sql.gz dump".into());
    }
    if !p.is_file() {
        return Err(format!("{file} isn't a file"));
    }
    let mut argv: Vec<String> = vec!["wp".into(), "import".into(), site.into(), file.into()];
    if let Some(u) = from.map(str::trim).filter(|u| !u.is_empty()) {
        let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://")).unwrap_or("");
        if u.len() > 300 || rest.is_empty() || rest.starts_with(['-', '/']) || !rest.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '\\')) {
            return Err("The old URL should look like https://example.com".into());
        }
        argv.extend(["--from".into(), u.to_string()]);
    }
    Ok(argv)
}

/// The wp-admin address the panel may open: http(s), no credentials, no spaces, ends in `/wp-admin/`.
fn wp_admin_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) else { return false };
    url.len() <= 300 && rest.ends_with("/wp-admin/") && !rest.starts_with(['-', '/']) && !rest.contains('@') && rest.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\'' | '`' | '\\'))
}

/// `paddock <args>` with stdout capped and a deadline, for output a person typed a command for.
fn run_capped(args: &[String], cap: usize, limit: Duration) -> Result<String, String> {
    let mut child = Command::new(resolve_binary()?)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            if let Some(mut r) = r {
                let _ = (&mut r).take(cap as u64).read_to_end(&mut kept);
                // Keep reading (and dropping) so a chatty child isn't blocked on a full pipe.
                let _ = std::io::copy(&mut r, &mut std::io::sink());
            }
            kept
        })
    };
    let (o, e) = (
        drain(child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
        drain(child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
    );
    let deadline = std::time::Instant::now() + limit;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(s) => break s,
            None if std::time::Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Stopped after {} seconds", limit.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let (out, err) = (o.join().unwrap_or_default(), e.join().unwrap_or_default());
    if status.success() {
        return Ok(String::from_utf8_lossy(&out).into_owned());
    }
    let msg = String::from_utf8_lossy(&err).trim().to_string();
    Err(msg.strip_prefix("error: ").unwrap_or(&msg).to_string())
}

/// Run one allow-listed, read-only wp-cli command for a WordPress site; returns its output (capped at 256 KB).
#[tauri::command]
async fn wp_read(site: String, line: String) -> Result<String, String> {
    let args = wp_read_args(&site, &line)?;
    tauri::async_runtime::spawn_blocking(move || run_capped(&args, 256 * 1024, Duration::from_secs(30)))
        .await
        .map_err(|e| e.to_string())?
}

/// `paddock wp import` with progress as `paddock-stream` events (same protocol as `paddock_stream`).
#[tauri::command]
async fn wp_import(app: tauri::AppHandle, id: String, site: String, file: String, from: Option<String>) -> Result<i32, String> {
    let args = wp_import_args(&site, &file, from.as_deref())?;
    paddock_stream(app, id, args, None).await
}

/// Open a site's wp-admin in the default browser.
#[tauri::command]
async fn open_wp_admin(url: String) -> Result<(), String> {
    if !wp_admin_ok(&url) {
        return Err("That isn't a wp-admin address".into());
    }
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(opener).arg(&url).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Native file picker for a database dump (`osascript` / `zenity`). `None` when cancelled.
#[tauri::command]
async fn pick_dump() -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let out = if cfg!(target_os = "macos") {
            Command::new("osascript").args(["-e", "POSIX path of (choose file with prompt \"Choose a database dump (.sql or .sql.gz)\")"]).output()
        } else {
            Command::new("zenity").args(["--file-selection", "--title=Choose a database dump"]).output()
        }
        .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Ok(None);
        }
        let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(if p.is_empty() { None } else { Some(p) })
    })
    .await
    .map_err(|e| e.to_string())?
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
    ("debugger", "Debugger", "/debugger", true),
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

/// Daemon pages only the guided tour opens: the front page and the dashboard (which asks for its own token).
const TOUR_PAGES: &[(&str, &str, &str)] = &[("hub", "Tool hub", "/"), ("dashboard", "Dashboard", "/dashboard")];

fn tour_url(tool: &str, token: Option<&str>) -> Result<(&'static str, String), String> {
    match TOUR_PAGES.iter().find(|p| p.0 == tool) {
        Some(&(_, title, path)) => Ok((title, format!("http://{DUMPS_ADDR}{path}"))),
        None => tool_url(tool, token),
    }
}

/// The part of the main window (logical x, y, width, height) that the tour panel leaves free.
fn beside_panel((x, y, w, h): (f64, f64, f64, f64), side: &str, panel: f64) -> (f64, f64, f64, f64) {
    match side {
        "left" => (x + panel, y, (w - panel).max(200.0), h),
        "bottom" => (x, y, w, (h - panel).max(200.0)),
        _ => (x, y, (w - panel).max(200.0), h),
    }
}

/// Close the tour's window and, when `tool` is given, open that page over the app but beside the panel.
/// A child of the main window, so it stays in front while the person types in the panel.
#[tauri::command]
async fn tour_window(app: tauri::AppHandle, tool: Option<String>, side: String, panel: f64) -> Result<(), String> {
    for (label, w) in app.webview_windows() {
        if label.starts_with("tour-") {
            let _ = w.destroy();
        }
    }
    let Some(tool) = tool else { return Ok(()) };
    if !daemon_up() {
        return Err("paddockd isn't running, so this page can't be shown.".into());
    }
    let (title, url) = tour_url(&tool, read_token().as_deref())?;
    let main = app.get_webview_window("main").ok_or("no main window")?;
    let scale = main.scale_factor().map_err(|e| e.to_string())?;
    let at = main.inner_position().map_err(|e| e.to_string())?.to_logical::<f64>(scale);
    let size = main.inner_size().map_err(|e| e.to_string())?.to_logical::<f64>(scale);
    let (x, y, w, h) = beside_panel((at.x, at.y, size.width, size.height), &side, panel);
    // A fresh label each time: the destroyed window may not be gone yet.
    let stamp = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let url = url.parse().map_err(|_| "bad tool url".to_string())?;
    WebviewWindowBuilder::new(&app, format!("tour-{tool}-{stamp}"), WebviewUrl::External(url))
        .title(format!("Paddock · {title}"))
        .inner_size(w, h)
        .position(x, y)
        .focused(false)
        .parent(&main)
        .map_err(|e| e.to_string())?
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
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
            dpl_json, dpl_run, dpl_has, dpl_path, wp_read, wp_act, wp_import, open_wp_admin, pick_dump,
            walkthrough::walkthrough_action, walkthrough::walkthrough_check, walkthrough::walkthrough_save, walkthrough::walkthrough_load,
            walkthrough::tour_save, walkthrough::tour_load, tour_window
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
    fn tour_covers_every_daemon_page() {
        let stops = include_str!("../../src/screens/tour-stops.ts");
        for id in TOOLS.iter().map(|t| t.0).chain(TOUR_PAGES.iter().map(|p| p.0)) {
            assert!(stops.contains(&format!("tool(\"{id}\"")), "no tour stop for the daemon page `{id}`");
        }
        // A new page in the daemon needs a way for the tour to open it.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/paddockd/src");
        for f in std::fs::read_dir(dir).unwrap() {
            let path = f.unwrap().path();
            if path.extension().is_some_and(|e| e == "html") {
                let name = path.file_stem().unwrap().to_str().unwrap();
                let id = if name == "dumpview" { "dumps-view" } else { name };
                assert!(tour_url(id, Some("ab")).is_ok(), "daemon page {name}.html isn't in TOOLS or TOUR_PAGES");
            }
        }
    }

    #[test]
    fn tour_window_leaves_the_panel_uncovered() {
        let main = (10.0, 20.0, 900.0, 560.0);
        assert_eq!(beside_panel(main, "right", 300.0), (10.0, 20.0, 600.0, 560.0));
        assert_eq!(beside_panel(main, "left", 300.0), (310.0, 20.0, 600.0, 560.0));
        assert_eq!(beside_panel(main, "bottom", 230.0), (10.0, 20.0, 900.0, 330.0));
    }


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
    fn wp_read_only_allow_list() {
        let ok = |l: &str| wp_read_args("blog", l).unwrap();
        assert_eq!(ok("plugin list"), ["wp", "blog", "--", "plugin", "list"]);
        assert_eq!(ok("  plugin   list --format=json --status=active "), ["wp", "blog", "--", "plugin", "list", "--format=json", "--status=active"]);
        assert_eq!(ok("option get siteurl").last().unwrap(), "siteurl");
        assert_eq!(ok("core version --extra").len(), 6);
        for l in ["theme list", "cron event list --format=count", "user list --role=administrator --fields=ID,user_login"] {
            assert!(wp_read_args("blog", l).is_ok(), "{l}");
        }
        for bad in [
            "", "plugin", "plugin install akismet", "plugin list; rm -rf /", "plugin list && id", "plugin list `id`", "plugin list $(id)", "plugin list | cat",
            "plugin list --exec=die()", "plugin list --path=/etc", "plugin list --ssh=x", "plugin list --require=/tmp/x.php", "plugin list --format=json,evil",
            "plugin list --format", "plugin list extra", "plugin  deactivate akismet", "db query SELECT 1", "eval 1", "shell", "option update a b", "option get",
            "option get --exec=x", "option get a b", "option get a;b", "user list --fields=a b;c", "core version --extra=1", "plugin list --extra", "theme list\nplugin list",
            "core update", "cron event run --due-now", "user create x y@z.test", "PLUGIN LIST",
        ] {
            assert!(wp_read_args("blog", bad).is_err(), "should refuse {bad:?}");
        }
        assert!(wp_read_args("--blog", "plugin list").is_err());
        assert!(wp_read_args("a b", "plugin list").is_err());
        assert!(wp_read_args("", "plugin list").is_err());
        assert!(wp_read_args("blog", &"plugin list ".repeat(30)).is_err());
    }

    #[test]
    fn wp_acting_actions() {
        assert_eq!(wp_act_args("blog", "plugin-update-all").unwrap(), ["wp", "blog", "--", "plugin", "update", "--all"]);
        for bad in ["", "plugin update --all", "plugin-update-all; id", "core-update", "PLUGIN-UPDATE-ALL"] {
            assert!(wp_act_args("blog", bad).is_err(), "{bad:?}");
        }
        for site in ["", "-x", "a b", "a;b", ".hidden"] {
            assert!(wp_act_args(site, "plugin-update-all").is_err(), "{site:?}");
        }
        let sites = serde_json::json!([{ "name": "blog" }, { "name": "shop" }]);
        assert!(site_registered(&sites, "blog"));
        assert!(!site_registered(&sites, "nope"));
        assert!(!site_registered(&serde_json::json!({ "name": "blog" }), "blog"));
    }

    #[test]
    fn wp_import_arguments() {
        let dir = std::env::temp_dir().join(format!("paddock-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sql = dir.join("dump.sql");
        let gz = dir.join("DUMP.SQL.GZ");
        let txt = dir.join("notes.txt");
        for f in [&sql, &gz, &txt] {
            std::fs::write(f, "x").unwrap();
        }
        let s = sql.to_str().unwrap();
        assert_eq!(wp_import_args("blog", s, None).unwrap(), ["wp", "import", "blog", s]);
        assert_eq!(wp_import_args("blog", s, Some("  ")).unwrap().len(), 4);
        assert_eq!(wp_import_args("blog", s, Some("https://old.example.com/blog")).unwrap()[4..], ["--from", "https://old.example.com/blog"]);
        assert!(wp_import_args("blog", gz.to_str().unwrap(), None).is_ok());
        assert!(wp_import_args("blog", txt.to_str().unwrap(), None).is_err());
        assert!(wp_import_args("blog", "relative.sql", None).is_err());
        assert!(wp_import_args("blog", dir.join("missing.sql").to_str().unwrap(), None).is_err());
        assert!(wp_import_args("blog", "https://x.test/d.sql", None).is_err());
        assert!(wp_import_args("-x", s, None).is_err());
        for bad in ["old.example.com", "ftp://x", "https://", "https:///x", "https://-x", "https://a b", "https://a\"b", "https://a'b", "javascript:alert(1)", "--from"] {
            assert!(wp_import_args("blog", s, Some(bad)).is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wp_admin_urls() {
        assert!(wp_admin_ok("https://blog.test/wp-admin/"));
        assert!(wp_admin_ok("http://blog.test:8080/sub/wp-admin/"));
        for bad in ["https://blog.test/", "file:///etc/passwd", "https://a@evil.test/wp-admin/", "https://blog.test/wp-admin/ x", "javascript:wp-admin/", "https://", "-https://blog.test/wp-admin/", "https:///wp-admin/"] {
            assert!(!wp_admin_ok(bad), "{bad}");
        }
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
