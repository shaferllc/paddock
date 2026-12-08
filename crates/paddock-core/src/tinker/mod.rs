//! Paddock Tinker engine: runner script, request/event types, execution,
//! history and snippets. Wire contract: `docs/tinker-protocol.md`.

mod build_cache;
mod complete;
pub mod conn;
pub mod drivers;
pub mod events;
pub mod history;
pub mod lang;
mod magic;
pub mod request;
pub mod snippets;
mod sql;
pub mod transport;
pub mod trust;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

pub use events::{parse_line, Event, Line, Node};
pub use request::{Options, Request};
pub use transport::{Local, Spawn, Transport};

/// The runner script, piped to php on stdin.
pub const RUNNER: &str = include_str!("runner.php");

/// Most output one run may stream before it is killed.
const MAX_STREAM_BYTES: usize = 8 * 1024 * 1024;

/// `~/.paddock/tinker`.
pub fn dir(home: Option<&str>) -> crate::Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("tinker"))
}

/// Pick the transport for a connection id. `None` means "run locally"; callers
/// that know the site's php binary and directory build [`Local`] themselves
/// (see [`run`]). A saved connection (`~/.paddock/tinker/connections.toml`)
/// becomes its ssh/docker/sail/kubectl transport.
pub fn transport_for(conn_id: Option<&str>) -> Result<Box<dyn Transport>> {
    transport_for_home(None, conn_id)
}

pub fn transport_for_home(home: Option<&str>, conn_id: Option<&str>) -> Result<Box<dyn Transport>> {
    match conn_id {
        None => Ok(Box::new(Local {
            php: PathBuf::from("php"),
            cwd: std::env::current_dir()?,
        })),
        Some(id) => {
            let store = conn::ConnStore::open(home)?;
            let c = store.get(id)?.with_context(|| {
                format!("no connection `{id}` (see `paddock tinker conn list`)")
            })?;
            let h = crate::paths::paddock_dir(home).ok();
            c.transport(h.as_deref().and_then(|d| d.parent()))
        }
    }
}

/// php arguments for the runner. No trailing `-`: see [`transport::Transport`].
pub fn php_args(opts: &Options) -> Vec<String> {
    let mut a: Vec<String> = ["-d", "display_errors=0", "-d", "error_reporting=-1"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    if !opts.xdebug {
        a.extend(["-d".into(), "xdebug.mode=off".into()]);
    }
    a
}

/// Where a local run happens.
#[derive(Debug, Clone)]
pub struct Target {
    pub dir: PathBuf,
    pub php: PathBuf,
    pub site: Option<String>,
}

/// Resolve a site name (or a directory path, or the current directory) to its
/// project directory and pinned PHP binary.
pub fn locate(home: Option<&str>, site: Option<&str>) -> Result<Target> {
    let cfg = crate::config::LocalConfig::load(&crate::paths::local_config(home)?)?;
    let (dir, version, name) = match site {
        Some(s) if std::path::Path::new(s).is_dir() && s.contains(['/', '\\', '.']) => {
            (PathBuf::from(s), cfg.default_php.clone(), None)
        }
        Some(s) => {
            let n = s.to_lowercase();
            let found = crate::sites::resolve(&cfg)
                .into_iter()
                .find(|x| x.name == n)
                .with_context(|| format!("no local site named {n}. See `paddock sites`."))?;
            (found.path, found.php, Some(n))
        }
        None => (
            std::env::current_dir().context("resolving the current directory")?,
            cfg.default_php.clone(),
            None,
        ),
    };
    let php = version
        .as_deref()
        .and_then(crate::php::resolve)
        .unwrap_or_else(crate::php::default_binary);
    Ok(Target {
        dir,
        php,
        site: name,
    })
}

#[derive(Debug, Default, Clone)]
pub struct ExecOptions {
    /// Hard wall-clock limit for the whole process; 0 disables it.
    pub wall_timeout_ms: u64,
    /// Set from another thread to kill the run.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Per-run secret; only events stamped with it are accepted.
    pub nonce: Option<String>,
    /// What to write to stdin when the spawn plan does not ask for the PHP runner.
    pub script: Option<String>,
    pub env_remove: Vec<String>,
    /// A plain program (compiler, shell, database client): every line is output
    /// and no `error`/`end` is synthesised.
    pub raw: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Outcome {
    /// The runner sent `end` with `ok: true`.
    pub ok: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub exit_code: Option<i32>,
    pub stderr: String,
}

static SIGNALLED: AtomicBool = AtomicBool::new(false);

/// Make SIGINT/SIGTERM/SIGHUP kill the php process group instead of orphaning
/// it (the GUI's Cancel signals the CLI). Call once from a CLI entry point.
#[cfg(unix)]
pub fn cancel_on_signals() {
    extern "C" fn handler(_: i32) {
        SIGNALLED.store(true, Ordering::SeqCst);
    }
    extern "C" {
        fn signal(sig: i32, h: extern "C" fn(i32)) -> usize;
    }
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        signal(1, handler);
        signal(2, handler);
        signal(15, handler);
    }
}

#[cfg(not(unix))]
pub fn cancel_on_signals() {}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        // SAFETY: plain syscall; negative pid targets the child's own process group.
        unsafe {
            kill(-(pid as i32), 9);
            kill(pid as i32, 9);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .output();
    }
}

fn raw_stdout(text: &str) -> String {
    serde_json::json!({"t":"stdout","line":null,"text":text}).to_string()
}

/// Start the planned process, pipe the runner to it, and feed every event to
/// `on_event` as it arrives (with its raw JSON, `n` stamp removed). Always
/// finishes the stream with an `end` event, synthesising an `error` + `end`
/// when the runner died, timed out or was cancelled.
pub fn execute(
    spawn: &Spawn,
    opts: &ExecOptions,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    let (prog, args) = spawn.argv.split_first().context("empty command")?;
    let mut cmd = crate::containers::command(prog);
    // Removals first: the plan may set a variable the caller's value was stripped from.
    for k in &opts.env_remove {
        cmd.env_remove(k);
    }
    cmd.args(args)
        .envs(spawn.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = &spawn.cwd {
        cmd.current_dir(d);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().with_context(|| format!("starting {prog}"))?;
    let pid = child.id();

    let mut stdin = child.stdin.take().context("stdin")?;
    let script = if spawn.stdin_script {
        RUNNER.to_string()
    } else {
        opts.script.clone().unwrap_or_default()
    };
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(script.as_bytes());
    });
    let mut stderr = child.stderr.take().context("stderr")?;
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut buf);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        String::from_utf8_lossy(&buf).into_owned()
    });

    // 0 running, 1 timed out, 2 cancelled, 255 finished
    let state = Arc::new(AtomicU8::new(0));
    let watchdog = {
        let state = state.clone();
        let cancel = opts.cancel.clone();
        let limit = (opts.wall_timeout_ms > 0).then(|| Duration::from_millis(opts.wall_timeout_ms));
        std::thread::spawn(move || {
            let start = Instant::now();
            while state.load(Ordering::SeqCst) == 0 {
                let cancelled = SIGNALLED.load(Ordering::SeqCst)
                    || cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst));
                let late = limit.is_some_and(|l| start.elapsed() >= l);
                if cancelled || late {
                    let _ = state.compare_exchange(
                        0,
                        if cancelled { 2 } else { 1 },
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    );
                    kill_group(pid);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    let mut ended = false;
    let mut ok = false;
    let stdout = child.stdout.take().context("stdout")?;
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    let mut total = 0usize;
    let mut flooded = false;
    loop {
        buf.clear();
        match (&mut reader)
            .take(MAX_STREAM_BYTES as u64)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
        if total >= MAX_STREAM_BYTES {
            flooded = true;
            kill_group(pid);
            break;
        }
        if ended {
            continue; // anything after `end` (destructors) is not part of the run
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        // `print` without a newline glues its text in front of the next event.
        let text = match opts.nonce.as_deref().filter(|_| !opts.raw) {
            Some(n) if text.contains(n) => match text
                .match_indices("{\"")
                .map(|(i, _)| i)
                .find(|&i| matches!(parse_line(&text[i..], Some(n)), Line::Event(..)))
            {
                Some(i) if i > 0 => {
                    let head = text[..i].to_string();
                    let raw = raw_stdout(&head);
                    on_event(
                        Event::Stdout {
                            line: None,
                            text: head,
                        },
                        raw,
                    );
                    text[i..].to_string()
                }
                _ => text,
            },
            _ => text,
        };
        // A raw program's lines are never events: no line can carry this nonce.
        let nonce = if opts.raw {
            Some("\0raw")
        } else {
            opts.nonce.as_deref()
        };
        match parse_line(&text, nonce) {
            Line::Event(ev, raw) => {
                if let Event::End { ok: o, .. } = &ev {
                    ended = true;
                    ok = *o;
                }
                on_event(ev, raw);
            }
            Line::Output(o) => {
                let t = format!("{o}\n");
                on_event(
                    Event::Stdout {
                        line: None,
                        text: t.clone(),
                    },
                    raw_stdout(&t),
                );
            }
        }
    }
    let status = child.wait().ok();
    let final_state = state.swap(255, Ordering::SeqCst);
    let _ = watchdog.join();
    let _ = writer.join();
    let stderr_text = err_reader.join().unwrap_or_default();
    if flooded || matches!(final_state, 1 | 2) {
        if let Some(argv) = conn::reap(&spawn.argv) {
            let mut cmd = crate::containers::command(&argv[0]);
            cmd.args(&argv[1..])
                .envs(spawn.env.iter().map(|(k, v)| (k, v)))
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if let Some(dir) = &spawn.cwd {
                cmd.current_dir(dir);
            }
            let _ = cmd.status();
        }
    }

    let mut outcome = Outcome {
        ok,
        timed_out: final_state == 1,
        cancelled: final_state == 2,
        exit_code: status.and_then(|s| s.code()),
        stderr: stderr_text,
    };
    if !ended && !opts.raw {
        let (class, message) = if flooded {
            (
                "OutputLimit",
                "The run printed too much and was killed.".to_string(),
            )
        } else if outcome.cancelled {
            ("Cancelled", "The run was cancelled.".to_string())
        } else if outcome.timed_out {
            (
                "Timeout",
                format!(
                    "The run exceeded {} ms and was killed.",
                    opts.wall_timeout_ms
                ),
            )
        } else {
            let e = outcome.stderr.trim();
            (
                "RunnerError",
                if e.is_empty() {
                    format!(
                        "{prog} exited with status {:?} without finishing the run.",
                        outcome.exit_code
                    )
                } else {
                    e.to_string()
                },
            )
        };
        let err = Event::Error {
            class: class.into(),
            message,
            file: String::new(),
            line: 0,
            trace: vec![],
        };
        let raw = serde_json::to_string(&err)?;
        on_event(err, raw);
        let end = Event::End {
            ms: 0.0,
            memory_peak: 0,
            queries: 0,
            ok: false,
        };
        let raw = serde_json::to_string(&end)?;
        on_event(end, raw);
        outcome.ok = false;
    }
    Ok(outcome)
}

/// Run one request: stamps a nonce, applies the transport, executes.
/// `conn` selects a non-local transport via [`transport_for`]; the caller
/// `req.options.custom_driver_trusted` is always recomputed from the trust store.
pub fn run(
    home: Option<&str>,
    target: &Target,
    conn: Option<&str>,
    mut req: Request,
    cancel: Option<Arc<AtomicBool>>,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    if req.language != "php" {
        let remote = conn
            .map(|c| transport_for_home(home, Some(c)))
            .transpose()?;
        return lang::run(home, target, remote, req, cancel, on_event);
    }
    let transport: Box<dyn Transport> = match conn {
        None => Box::new(Local {
            php: target.php.clone(),
            cwd: target.dir.clone(),
        }),
        Some(_) => transport_for_home(home, conn)?,
    };
    if let Some(c) = transport.remote_cwd() {
        req.cwd = c;
    }
    // Only the host decides trust, never the caller: the project's driver file
    // loads for an explicit `custom` driver on a local, approved, unchanged file.
    req.options.custom_driver_trusted =
        conn.is_none() && req.driver == "custom" && trust::is_trusted(home, &target.dir);
    let nonce = request::new_nonce();
    req.nonce = Some(nonce.clone());
    let spawn = transport.spawn_plan(&req.to_base64(), &php_args(&req.options))?;
    let t = req.options.timeout_ms;
    let wall = if req.mode.as_deref() == Some("complete") {
        15_000
    } else if t > 0 {
        t + 3_000
    } else {
        0
    };
    execute(
        &spawn,
        &ExecOptions {
            wall_timeout_ms: wall,
            cancel,
            nonce: Some(nonce),
            ..Default::default()
        },
        on_event,
    )
}
