//! dply local desktop shell.
//!
//! No dply logic lives here. Every command shells out to the `dpl` binary
//! (with `--json` for reads), exactly like the SwiftUI app's `DplyCLI`.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

use serde_json::Value;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Manager, WindowEvent};

const DUMPS_ADDR: &str = "127.0.0.1:9912";

/// A real file, not the empty placeholder dev builds drop in for externalBin.
fn usable(p: &std::path::Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false)
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "dpl.exe" } else { "dpl" }
}

/// Order: `$DPL_BIN` -> beside this executable (bundled) -> newest workspace
/// build (dev checkouts) -> `dpl` on PATH.
fn resolve_binary() -> Result<PathBuf, String> {
    let mut tried = vec![];
    if let Ok(p) = std::env::var("DPL_BIN") {
        let p = PathBuf::from(p);
        if usable(&p) {
            return Ok(p);
        }
        tried.push(format!("{} (DPL_BIN)", p.display()));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        let p = dir.join(exe_name());
        if usable(&p) {
            return Ok(p);
        }
        tried.push(p.display().to_string());
    }
    // GUI apps don't inherit the shell PATH, so look in the places dpl actually lives:
    // a sibling Helpers dir (macOS bundle), the DplyLocal app's bundled copy, and the usual install dirs.
    let mut spots: Vec<PathBuf> = vec![];
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.to_path_buf())) {
        spots.push(dir.join("../Helpers").join(exe_name()));
    }
    spots.push(PathBuf::from("/Applications/DplyLocal.app/Contents/Helpers").join(exe_name()));
    // Home-relative spots only when HOME is a real absolute path; never fall back to "".
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) {
        spots.push(home.join(".dpl/bin").join(exe_name()));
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
        "Couldn't find the `dpl` binary. Tried:\n{}\n\nInstall dpl, build it with `cargo build`, or set DPL_BIN.",
        tried.join("\n")
    ))
}

/// Run `dpl <args>`; returns stdout. dpl's own "error: ..." stderr becomes the message.
fn run_raw(args: &[String]) -> Result<Vec<u8>, String> {
    let bin = resolve_binary()?;
    let out = Command::new(bin).args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let msg = msg.strip_prefix("error: ").unwrap_or(&msg).to_string();
    Err(if msg.is_empty() {
        format!("`dpl {}` failed ({})", args.join(" "), out.status)
    } else {
        msg
    })
}

/// Read command: `dpl <args> --json`, decoded.
#[tauri::command]
async fn dpl_json(args: Vec<String>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut a = args;
        a.push("--json".into());
        let data = run_raw(&a)?;
        serde_json::from_slice(&data).map_err(|e| format!("Couldn't parse JSON from `dpl {}`: {e}", a.join(" ")))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Write command: `dpl <args>`; returns trimmed stdout.
#[tauri::command]
async fn dpl_run(args: Vec<String>) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        run_raw(&args).map(|b| String::from_utf8_lossy(&b).trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Does this `dpl` build have the subcommand? (The UI hides features the CLI lacks, e.g. `import`.)
#[tauri::command]
async fn dpl_has(name: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || {
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
        run_raw(&[name, "--help".into()]).is_ok()
    })
    .await
    .unwrap_or(false)
}

/// Where `dpl` lives, so the UI can show copy-pasteable `sudo <path> setup` commands.
#[tauri::command]
fn dpl_path() -> Result<String, String> {
    resolve_binary().map(|p| p.display().to_string())
}

/// Apply a doctor fix. Only plain `dpl ...` commands run here; sudo, placeholder
/// and non-dpl fixes are refused so the UI can copy them instead.
#[tauri::command]
async fn run_fix(command: String, sudo: bool, placeholder: bool) -> Result<String, String> {
    let parts: Vec<String> = command.split_whitespace().map(String::from).collect();
    if sudo || placeholder || command.contains('<') {
        return Err("This fix needs a terminal or editing first; copy it instead.".into());
    }
    if parts.first().map(String::as_str) != Some("dpl") {
        return Err("Only dpl fixes run in-app; copy this one to a terminal.".into());
    }
    dpl_run(parts[1..].to_vec()).await
}

/// Snapshot of the daemon's dump stream (dpld serves it at :9912): read for a
/// short window, return the JSON lines seen. The UI polls and de-dupes by id.
#[tauri::command]
async fn dumps_snapshot() -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let addr = DUMPS_ADDR.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
            .map_err(|_| "dpld isn't serving dumps (is the daemon running?)".to_string())?;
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

fn show_main(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![dpl_json, dpl_run, run_fix, dpl_has, dpl_path, dumps_snapshot])
        .setup(|app| {
            let show = MenuItem::with_id(app, "show", "Show dply local", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &quit])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("dply local")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, e| match e.id.as_ref() {
                    "show" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, e| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                        show_main(tray.app_handle());
                    }
                });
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
        .expect("error while running dply local app");
}
