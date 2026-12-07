//! `paddock new`: gathers the machine's facts, asks [`paddock_core::newproject`] for
//! a plan, and executes it step by step, streaming progress.
//!
//! Output is plain lines for people, or with `--json` one JSON object per line
//! (what the desktop app reads):
//!
//! - `{"event":"plan", ...}` first: name, url, dir, `steps:[{id,label}]`, notes
//! - `{"event":"start","id","label","index","total"}` as each step begins
//! - `{"event":"output","id","line"}` for each line a step prints
//! - `{"event":"done","id"}` (with `"skipped":true` when resuming)
//! - `{"event":"fail","id","label","message","hint","completed":[ids],"remaining":[ids],"dir"}`
//! - `{"event":"finished","name","url","dir","docroot"}`
//!
//! A failure before anything ran (missing tools, bad request) is a `fail` event
//! with `"stage":"preflight"` and, for tools, `"missing":[{tool,why,install}]`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use paddock_core::newproject::{
    self as np, find_in, Action, Db, DbService, Env, Machine, Options, Plan, Stack, Starter, Step,
};
use serde_json::{json, Value};

use crate::daemon;

pub struct Args {
    pub name: String,
    pub stack: String,
    pub starter: String,
    pub php: Option<String>,
    pub db: Option<String>,
    pub dir: Option<String>,
    pub secure: bool,
    pub open: bool,
    pub dry_run: bool,
    pub from: Option<String>,
    pub json: bool,
    pub config_dir: Option<String>,
}

// ------------------------------------------------------------------- events

pub enum Event {
    Plan(Value),
    Start {
        id: &'static str,
        label: String,
        index: usize,
        total: usize,
    },
    Output {
        id: &'static str,
        line: String,
    },
    Done {
        id: &'static str,
        skipped: bool,
    },
}

impl Event {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Event::Plan(v) => v.clone(),
            Event::Start {
                id,
                label,
                index,
                total,
            } => json!({"event":"start","id":id,"label":label,"index":index,"total":total}),
            Event::Output { id, line } => json!({"event":"output","id":id,"line":line}),
            Event::Done { id, skipped } => {
                if *skipped {
                    json!({"event":"done","id":id,"skipped":true})
                } else {
                    json!({"event":"done","id":id})
                }
            }
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Failure {
    pub id: &'static str,
    pub label: String,
    pub message: String,
    pub completed: Vec<&'static str>,
    pub remaining: Vec<&'static str>,
}

// ----------------------------------------------------------------- executor

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                for n in it.by_ref() {
                    if n.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Run `steps` in order with `path` as the only `PATH`. Stops at the first
/// failure. `skip_until` resumes: steps before that id are reported as skipped.
pub fn execute(
    steps: &[Step],
    path: &str,
    skip_until: Option<&str>,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), Failure> {
    let total = steps.len();
    let mut completed: Vec<&'static str> = Vec::new();
    let mut skipping = skip_until.is_some();
    for (i, step) in steps.iter().enumerate() {
        if skipping && Some(step.id) == skip_until {
            skipping = false;
        }
        if skipping {
            completed.push(step.id);
            sink(Event::Done {
                id: step.id,
                skipped: true,
            });
            continue;
        }
        sink(Event::Start {
            id: step.id,
            label: step.label.clone(),
            index: i + 1,
            total,
        });
        let result = match &step.action {
            Action::Run => run_command(step, path, sink),
            Action::MergeEnv { path: p, vars } => merge_env_file(p, vars, step.id, sink),
            Action::WriteFiles { files } => write_files(files, step.id, sink),
            Action::Replace { files } => replace_files(files, step.id, sink),
            Action::Insert {
                path: p,
                after,
                text,
            } => insert_after(p, after, text, step.id, sink),
            Action::Append { path: p, text } => append_file(p, text, step.id, sink),
            Action::Start { host, port } => wait_for_site(host, *port, START_WAIT, step.id, sink),
        };
        match result {
            Ok(()) => {
                completed.push(step.id);
                sink(Event::Done {
                    id: step.id,
                    skipped: false,
                });
            }
            Err(message) => {
                return Err(Failure {
                    id: step.id,
                    label: step.label.clone(),
                    message,
                    completed,
                    remaining: steps[i + 1..].iter().map(|s| s.id).collect(),
                });
            }
        }
    }
    Ok(())
}

fn merge_env_file(
    path: &Path,
    vars: &[(String, String)],
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    let existing = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
    };
    std::fs::write(path, np::merge_env(&existing, vars))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    for (k, _) in vars {
        sink(Event::Output {
            id,
            line: format!("set {k} in {}", path.display()),
        });
    }
    Ok(())
}

fn write_files(
    files: &[(PathBuf, String)],
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    for (p, text) in files {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)
                .map_err(|e| format!("couldn't create {}: {e}", d.display()))?;
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true) // never overwrite
            .open(p)
            .map_err(|e| format!("couldn't create {}: {e}", p.display()))?;
        f.write_all(text.as_bytes())
            .map_err(|e| format!("couldn't write {}: {e}", p.display()))?;
        sink(Event::Output {
            id,
            line: format!("created {}", p.display()),
        });
    }
    Ok(())
}

fn replace_files(
    files: &[(PathBuf, String)],
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    for (p, text) in files {
        std::fs::write(p, text).map_err(|e| format!("couldn't write {}: {e}", p.display()))?;
        sink(Event::Output {
            id,
            line: format!("wrote {}", p.display()),
        });
    }
    Ok(())
}

fn insert_after(
    path: &Path,
    after: &str,
    text: &str,
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    let old = std::fs::read_to_string(path)
        .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    if old.matches(after).count() != 1 {
        return Err(format!(
            "{} isn't laid out as expected (no single `{after}`)",
            path.display()
        ));
    }
    std::fs::write(path, old.replacen(after, &format!("{after}{text}"), 1))
        .map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    sink(Event::Output {
        id,
        line: format!("updated {}", path.display()),
    });
    Ok(())
}

fn append_file(
    path: &Path,
    text: &str,
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    // No `create`: a missing file means the scaffolder did not do its part.
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("couldn't update {}: {e}", path.display()))?;
    sink(Event::Output {
        id,
        line: format!("updated {}", path.display()),
    });
    Ok(())
}

/// First requests compile (Next, Nest, Go), so be patient.
const START_WAIT: Duration = Duration::from_secs(240);

/// The status of `GET /`, and the start of what came with it.
fn http_get(host: &str, port: u16) -> Option<(u16, String)> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(60))).ok()?;
    // One write: a server that reads once must see the whole request.
    let request =
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nAccept: text/html\r\nConnection: close\r\n\r\n");
    s.write_all(request.as_bytes()).ok()?;
    let mut reader = BufReader::new(s);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let status = line.split_whitespace().nth(1)?.parse().ok()?;
    let mut rest = Vec::new();
    // A slow or endless body must not turn a good status into a failure.
    let _ = reader.take(4096).read_to_end(&mut rest);
    Some((status, String::from_utf8_lossy(&rest).into_owned()))
}

/// The daemon starts a site's process on the first request. It answers 503
/// while that is booting and 502 once it has failed (and is retrying). A 400 or
/// 403 is a dev server refusing the host, which Nuxt also does for the first
/// seconds while its config loads, and Paddock's own site list means the site
/// isn't linked: none of those is "up". A 404 is (Symfony's welcome page and an
/// API with no `/` both send one).
fn wait_for_site(
    host: &str,
    port: u16,
    wait: Duration,
    id: &'static str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    let began = Instant::now();
    loop {
        let answer = http_get(host, port);
        if let Some((s, rest)) = &answer {
            if ![400, 403, 502, 503].contains(s) && !rest.contains("<title>paddock</title>") {
                sink(Event::Output {
                    id,
                    line: format!("{host} answered HTTP {s}"),
                });
                return Ok(());
            }
        }
        if began.elapsed() >= wait {
            let said = match &answer {
                // A refusal explains itself in its first line.
                Some((s @ (400 | 403), rest)) => {
                    let body = rest.split("\r\n\r\n").nth(1).unwrap_or("");
                    let first = body.lines().next().unwrap_or("");
                    format!("HTTP {s} {}", first.chars().take(200).collect::<String>())
                }
                Some((s, _)) => format!("HTTP {s}"),
                None => "nothing".into(),
            };
            return Err(format!(
                "{host} didn't come up in {} seconds (last answer: {said})",
                wait.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn run_command(
    step: &Step,
    path: &str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
    // A step may bring its own `PATH` (its folder's pinned runtimes).
    let path = step
        .env
        .iter()
        .rev()
        .find(|(k, _)| k == "PATH")
        .map_or(path, |(_, v)| v);
    let program = if step.command.contains('/') {
        PathBuf::from(&step.command)
    } else {
        find_in(path, &step.command).ok_or_else(|| {
            format!(
                "`{}` isn't installed (or isn't on the PATH paddock uses)",
                step.command
            )
        })?
    };
    let mut cmd = Command::new(&program);
    cmd.args(&step.args)
        .env("PATH", path)
        // Anything that would ask a question fails fast instead of hanging a
        // window that has no keyboard to answer with.
        .env("COMPOSER_NO_INTERACTION", "1")
        .env("npm_config_yes", "true")
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &step.env {
        cmd.env(k, v);
    }
    if let Some(c) = &step.cwd {
        cmd.current_dir(c);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start `{}`: {e}", program.display()))?;
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    for pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            for line in BufReader::new(pipe).split(b'\n').map_while(|l| l.ok()) {
                let text = String::from_utf8_lossy(&line).into_owned();
                // A progress bar redraws with \r: keep the last frame.
                let last = text.rsplit('\r').next().unwrap_or("");
                let clean = strip_ansi(last).trim_end().to_string();
                if !clean.trim().is_empty() && tx.send(clean).is_err() {
                    break;
                }
            }
        }));
    }
    drop(tx);
    let mut tail: Vec<String> = Vec::new();
    for line in rx {
        tail.push(line.clone());
        if tail.len() > 6 {
            tail.remove(0);
        }
        sink(Event::Output { id: step.id, line });
    }
    for r in readers {
        let _ = r.join();
    }
    let status = child
        .wait()
        .map_err(|e| format!("lost track of `{}`: {e}", program.display()))?;
    if status.success() {
        return Ok(());
    }
    let code = status
        .code()
        .map(|c| format!("exit code {c}"))
        .unwrap_or_else(|| "it was stopped".into());
    let mut msg = format!("`{}` failed ({code})", step.command);
    if !tail.is_empty() {
        msg.push_str(":\n");
        msg.push_str(&tail.join("\n"));
    }
    Err(msg)
}

/// Remove a folder this run made. An empty one always goes; one with files only
/// when creating the project failed (`half_made`), since nothing in it is worth
/// resuming. A folder that was there before, or a symlink, is never touched.
pub fn cleanup(target: &Path, existed_before: bool, half_made: bool) -> bool {
    let real_dir = std::fs::symlink_metadata(target).is_ok_and(|m| m.is_dir());
    if existed_before || !real_dir {
        return false;
    }
    if half_made {
        std::fs::remove_dir_all(target).is_ok()
    } else {
        std::fs::remove_dir(target).is_ok()
    }
}

fn hint_for(id: &str) -> &'static str {
    match id {
        "database" => "Check that the database service is running: paddock services",
        "start" => "The project is created and linked. See what it printed: paddock logs <name>",
        "link" | "secure" | "php" | "adapter" | "open" => {
            "Check that Paddock is running: paddock status"
        }
        "migrate" => "The project is created. Fix the error, then run the migration again from the project folder.",
        _ => "",
    }
}

// -------------------------------------------------------------------- driver

fn expand_tilde(p: &str, home: &Path) -> PathBuf {
    if p == "~" {
        home.to_path_buf()
    } else if let Some(r) = p.strip_prefix("~/") {
        home.join(r)
    } else {
        PathBuf::from(p)
    }
}

/// Paddock's managed runtimes for `dir`, applied the way the shims do it: the
/// variables to drop (another Ruby's `GEM_PATH`...) leave this process too, so
/// every step inherits that.
pub(crate) fn runtime_env(
    config_dir: Option<&str>,
    dir: &Path,
    base: &str,
) -> paddock_core::runtimes::SiteEnv {
    let rt = paddock_core::runtimes::site_env(config_dir, dir, None, Some(base.as_ref()));
    for k in &rt.remove {
        std::env::remove_var(k);
    }
    rt
}

fn runs(path: &str, tool: &str) -> bool {
    find_in(path, tool).is_some_and(|p| {
        Command::new(p)
            .arg("--version")
            .env("PATH", path)
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// `PATH` for every step: the usual toolchain homes ahead of the inherited
/// one. `~/.laravel/bin` is deliberately absent so a bare `laravel` means the
/// Composer installer; the official CLI is always addressed by absolute path.
pub(crate) fn tool_path(home: &Path) -> String {
    let mut parts: Vec<PathBuf> = [
        ".cargo/bin",
        "go/bin",
        ".local/bin",
        ".composer/vendor/bin",
        ".config/composer/vendor/bin",
    ]
    .iter()
    .map(|r| home.join(r))
    .collect();
    parts.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]);
    if let Some(p) = std::env::var_os("PATH") {
        // A shell usually has `~/.laravel/bin` on `PATH`; drop it here too.
        parts.extend(std::env::split_paths(&p).filter(|d| !d.ends_with(".laravel/bin")));
    }
    std::env::join_paths(parts)
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

struct Facts {
    services: Vec<DbService>,
    tld: String,
    http_port: u16,
    daemon_up: bool,
}

fn facts(config_dir: Option<&str>) -> Facts {
    let cfg_tld = paddock_core::paths::local_config(config_dir)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .map(|c| c.primary_tld())
        .unwrap_or_else(|| "test".into());
    let mut f = Facts {
        services: vec![],
        tld: cfg_tld,
        http_port: 80,
        daemon_up: false,
    };
    if let Ok(Response::Sites { http_port, tld, .. }) = daemon::call(Request::ListSites, config_dir)
    {
        f.daemon_up = true;
        f.http_port = http_port;
        if !tld.is_empty() {
            f.tld = tld;
        }
    }
    if f.daemon_up {
        let req = Request::Service {
            action: "list".into(),
            name: None,
            engine: None,
            version: None,
            port: None,
        };
        if let Ok(Response::ServiceList { services }) = daemon::call(req, config_dir) {
            f.services = services
                .into_iter()
                .filter(|s| s.running || s.external)
                .filter(|s| {
                    paddock_core::catalog::find(&s.engine)
                        .and_then(|d| d.sql)
                        .is_some()
                })
                .map(|s| DbService {
                    name: s.name,
                    engine: s.engine,
                    port: s.port,
                })
                .collect();
        }
    }
    f
}

fn default_dir(config_dir: Option<&str>, home: &Path) -> PathBuf {
    paddock_core::paths::local_config(config_dir)
        .ok()
        .and_then(|p| paddock_core::config::LocalConfig::load(&p).ok())
        .and_then(|c| c.parked.into_iter().next())
        .unwrap_or_else(|| home.join("Sites"))
}

struct Out {
    json: bool,
}

impl Out {
    fn event(&self, e: &Event) {
        if self.json {
            println!("{}", e.to_json());
            return;
        }
        match e {
            Event::Plan(v) => {
                println!(
                    "Creating {} ({}) in {}",
                    v["name"].as_str().unwrap_or(""),
                    v["stack_label"].as_str().unwrap_or(""),
                    v["dir"].as_str().unwrap_or("")
                );
                for n in v["notes"].as_array().into_iter().flatten() {
                    println!("  note: {}", n.as_str().unwrap_or(""));
                }
                for (i, s) in v["steps"].as_array().into_iter().flatten().enumerate() {
                    println!("  {}. {}", i + 1, s["label"].as_str().unwrap_or(""));
                    println!("       $ {}", s["cmd"].as_str().unwrap_or(""));
                }
            }
            Event::Start {
                label,
                index,
                total,
                ..
            } => println!("[{index}/{total}] {label}"),
            Event::Output { line, .. } => println!("      {line}"),
            Event::Done { skipped, .. } => {
                println!("      {}", if *skipped { "(already done)" } else { "done" })
            }
        }
    }
    fn raw(&self, v: Value, plain: impl FnOnce()) {
        if self.json {
            println!("{v}");
        } else {
            plain();
        }
    }
}

fn plan_value(plan: &Plan, steps_from: &[Step]) -> Value {
    let mut v = serde_json::to_value(np::summary(plan)).unwrap_or(Value::Null);
    v["event"] = json!("plan");
    v["stack_label"] = json!(plan.stack.label());
    v["docroot"] = json!(plan.docroot);
    v["steps"] = json!(steps_from
        .iter()
        .map(|s| json!({"id": s.id, "label": s.label, "cmd": s.command_line()}))
        .collect::<Vec<_>>());
    v
}

pub fn run(a: Args) -> Result<()> {
    let out = Out { json: a.json };
    let fail_early = |message: String, extra: Value| -> anyhow::Error {
        if a.json {
            let mut v =
                json!({"event":"fail","stage":"preflight","message":message,"completed":[]});
            if let (Some(o), Some(e)) = (v.as_object_mut(), extra.as_object()) {
                o.extend(e.clone());
            }
            println!("{v}");
            // The error is already on stdout; exit non-zero without a second message.
            std::process::exit(1);
        }
        anyhow::anyhow!(message)
    };

    let stack = Stack::parse(&a.stack).map_err(|e| fail_early(e, json!({})))?;
    let starter = Starter::parse(&a.starter).map_err(|e| fail_early(e, json!({})))?;
    let db =
        a.db.as_deref()
            .map(Db::parse)
            .transpose()
            .map_err(|e| fail_early(e, json!({})))?;
    np::validate_name(&a.name).map_err(|e| fail_early(e, json!({})))?;

    let home = paddock_core::paths::home(a.config_dir.as_deref())?;
    let parent = match &a.dir {
        Some(d) => expand_tilde(d, &home),
        None => default_dir(a.config_dir.as_deref(), &home),
    };
    let target = parent.join(&a.name);
    let resuming = a.from.as_deref().filter(|f| *f != "create");
    let dir_exists = if resuming.is_some() && !a.dry_run {
        if !target.is_dir() {
            return Err(fail_early(
                format!(
                    "{} doesn't exist, so there is nothing to resume",
                    target.display()
                ),
                json!({}),
            ));
        }
        false
    } else {
        np::dir_check(&target).map_err(|e| fail_early(e, json!({})))?
    };

    let f = facts(a.config_dir.as_deref());
    // Paddock's managed runtimes (and any pin above the folder) lead `PATH`.
    let base = tool_path(&home);
    let rt = runtime_env(a.config_dir.as_deref(), &parent, &base);
    let path = rt.path.clone().unwrap_or(base);
    let mut machine = Machine::detect(&path, Some(&home), !paddock_core::php::detect().is_empty());
    machine.phx_new = has_phx_new(&rt.set, &home);
    if stack == Stack::Rails {
        match rt
            .chosen
            .iter()
            .find(|c| c.lang == paddock_core::runtimes::Lang::Ruby)
        {
            // Whatever `rails` is on `PATH` belongs to some other Ruby.
            Some(c) => {
                machine.rails = true;
                machine.rails_gem_needed = !c.install.dir.join("gems-home/bin/rails").is_file();
            }
            // A leftover binstub can exist and still crash.
            None => machine.rails = machine.rails && runs(&path, "rails"),
        }
    }
    let env = Env {
        paddock: std::env::current_exe().context("finding the paddock binary")?,
        config_dir: a.config_dir.clone(),
        path: path.clone(),
        machine: machine.clone(),
        services: f.services.clone(),
        tld: f.tld.clone(),
        dir_exists,
        http_port: f.http_port,
    };
    let opts = Options {
        name: a.name.clone(),
        stack,
        starter,
        php: a.php.clone(),
        db,
        dir: parent.clone(),
        secure: a.secure,
        open: a.open,
    };
    let mut plan = np::build(&opts, &env).map_err(|e| fail_early(e, json!({})))?;
    for step in &mut plan.steps {
        // The runtime's own variables (DOTNET_ROOT, MIX_HOME...), then the step's.
        let mut vars = rt.set.clone();
        vars.append(&mut step.env);
        step.env = vars;
    }
    if !a.secure && f.http_port != 80 {
        plan.url = format!("{}:{}", plan.url, f.http_port);
    }

    if a.dry_run {
        let mut v = plan_value(&plan, &plan.steps);
        v["event"] = json!("plan");
        v["defaults"] = json!({"dir": parent, "parked": default_dir(a.config_dir.as_deref(), &home), "db": plan.db.id(), "tld": f.tld});
        v["machine"] = serde_json::to_value(&machine)?;
        v["services"] = serde_json::to_value(&f.services)?;
        v["daemon_up"] = json!(f.daemon_up);
        out.raw(v.clone(), || {
            println!("{} -> {}", plan.name, plan.target.display());
            for (i, s) in plan.steps.iter().enumerate() {
                println!("  {}. {}", i + 1, s.label);
                println!("       $ {}", s.command_line());
            }
            print_missing(&plan);
        });
        return Ok(());
    }

    if !plan.missing.is_empty() {
        let missing = serde_json::to_value(&plan.missing)?;
        let msg = "Some tools are missing. Install them, then run this again.".to_string();
        if a.json {
            println!(
                "{}",
                json!({"event":"fail","stage":"preflight","message":msg,"missing":missing,"completed":[]})
            );
            std::process::exit(1);
        }
        print_missing(&plan);
        bail!(msg);
    }
    if !f.daemon_up {
        return Err(fail_early(
            "Paddock isn't running, so the new site can't be added. Start it with `paddock start`, then try again.".into(),
            json!({}),
        ));
    }

    out.event(&Event::Plan(plan_value(&plan, &plan.steps)));
    let existed_before = dir_exists || resuming.is_some();
    // Creating the parent folder is harmless and idempotent.
    std::fs::create_dir_all(&parent).with_context(|| format!("creating {}", parent.display()))?;
    let mut sink = |e: Event| out.event(&e);
    match execute(&plan.steps, &path, resuming, &mut sink) {
        Ok(()) => {
            out.raw(
                json!({"event":"finished","name":plan.name,"url":plan.url,"dir":plan.target,"docroot":plan.docroot}),
                || println!("\nDone. {} is ready at {}", plan.name, plan.url),
            );
            Ok(())
        }
        Err(fail) => {
            let half_made = np::CREATE_STEPS.contains(&fail.id);
            let removed = cleanup(&plan.target, existed_before, half_made);
            let hint = hint_for(fail.id).replace("<name>", &plan.name);
            let kept = if removed {
                "The unfinished folder it created was removed."
            } else if !plan.target.exists() {
                "Nothing was left behind."
            } else {
                "Your files were left where they are."
            };
            if a.json {
                println!(
                    "{}",
                    json!({"event":"fail","id":fail.id,"label":fail.label,"message":fail.message,"hint":hint,
                           "completed":fail.completed,"remaining":fail.remaining,"dir":plan.target,"removed_empty_dir":removed})
                );
                std::process::exit(1);
            }
            eprintln!("\nStopped at: {}\n{}", fail.label, fail.message);
            if !hint.is_empty() {
                eprintln!("{hint}");
            }
            let names = |ids: &[&str]| {
                ids.iter()
                    .filter_map(|i| plan.steps.iter().find(|s| s.id == *i))
                    .map(|s| s.label.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            if !fail.completed.is_empty() {
                eprintln!("Already done: {}", names(&fail.completed));
            }
            if !fail.remaining.is_empty() {
                eprintln!("Not run: {}", names(&fail.remaining));
            }
            if !plan.target.exists() {
                eprintln!("{kept} Run the same command again once that is fixed.");
            } else {
                eprintln!(
                    "{kept} Pick up where it stopped with: paddock new {} --from {}  (same options)",
                    a.name, fail.id
                );
            }
            std::process::exit(1);
        }
    }
}

/// Is the `phx_new` archive in the Mix home the steps will use?
fn has_phx_new(vars: &[(String, String)], home: &Path) -> bool {
    let mix = vars
        .iter()
        .find(|(k, _)| k == "MIX_HOME")
        .map(|(_, v)| PathBuf::from(v))
        .or_else(|| std::env::var_os("MIX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| home.join(".mix"));
    let holds = |d: PathBuf| {
        std::fs::read_dir(d.join("archives"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("phx_new"))
    };
    // Newer Mix keeps archives under a per-version folder.
    holds(mix.clone())
        || std::fs::read_dir(mix.join("elixir"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| holds(e.path()))
}

fn print_missing(plan: &Plan) {
    if plan.missing.is_empty() {
        return;
    }
    println!("\nMissing tools:");
    for m in &plan.missing {
        println!("  {} ({}): {}", m.tool, m.why, m.install);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-exec-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn stub(bin: &Path, name: &str, body: &str) {
        let p = bin.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn step(id: &'static str, cmd: &str, args: &[&str], cwd: &Path) -> Step {
        Step {
            id,
            label: format!("step {id}"),
            command: cmd.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            cwd: Some(cwd.to_path_buf()),
            env: vec![],
            action: Action::Run,
        }
    }

    #[test]
    fn runs_stubs_from_the_given_path_only_and_streams_output() {
        let root = scratch("ok");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // The fake composer leaves a marker (proves the stub ran, not a real composer)
        // and makes the project, with a .env like Laravel's.
        stub(
            &bin,
            "composer",
            "echo \"Creating $2\"; echo warn >&2; /bin/mkdir \"$3\" && printf 'APP_NAME=x\\n# DB_HOST=1\\n' > \"$3/.env\"; /usr/bin/touch \"$PWD/.stub-ran\"",
        );
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let target = work.join("blog");
        let steps = vec![
            step(
                "create",
                "composer",
                &["create-project", "laravel/laravel", "blog"],
                &work,
            ),
            Step {
                id: "env",
                label: "env".into(),
                command: String::new(),
                args: vec![],
                cwd: None,
                env: vec![],
                action: Action::MergeEnv {
                    path: target.join(".env"),
                    vars: vec![("DB_HOST".into(), "127.0.0.1".into())],
                },
            },
            Step {
                id: "files",
                label: "files".into(),
                command: String::new(),
                args: vec![],
                cwd: None,
                env: vec![],
                action: Action::WriteFiles {
                    files: vec![(target.join("public/index.php"), "<?php".into())],
                },
            },
        ];
        let mut events: Vec<String> = Vec::new();
        let mut sink = |e: Event| events.push(e.to_json().to_string());
        execute(&steps, bin.to_str().unwrap(), None, &mut sink).unwrap();
        assert!(work.join(".stub-ran").exists(), "the PATH stub did not run");
        assert_eq!(
            std::fs::read_to_string(target.join(".env")).unwrap(),
            "APP_NAME=x\nDB_HOST=127.0.0.1\n"
        );
        assert!(target.join("public/index.php").exists());
        let all = events.join("\n");
        assert!(
            all.contains(r#""line":"Creating laravel/laravel""#),
            "{all}"
        );
        assert!(all.contains(r#""line":"warn""#), "{all}");
        assert!(all.contains(r#""event":"done","id":"files""#));
        // Never overwrites.
        let again = execute(&steps[2..], bin.to_str().unwrap(), None, &mut |_| {});
        assert!(again.unwrap_err().message.contains("couldn't create"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failing_step_stops_and_says_what_ran() {
        let root = scratch("fail");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub(&bin, "good", "echo fine");
        stub(&bin, "bad", "echo 'Could not resolve host' >&2; exit 3");
        let steps = vec![
            step("a", "good", &[], &root),
            step("b", "bad", &[], &root),
            step("c", "good", &[], &root),
        ];
        let mut ran = Vec::new();
        let f = execute(&steps, bin.to_str().unwrap(), None, &mut |e| {
            if let Event::Start { id, .. } = e {
                ran.push(id)
            }
        })
        .unwrap_err();
        assert_eq!(f.id, "b");
        assert_eq!(f.completed, ["a"]);
        assert_eq!(f.remaining, ["c"]);
        assert!(f.message.contains("exit code 3"), "{}", f.message);
        assert!(f.message.contains("Could not resolve host"));
        assert_eq!(ran, ["a", "b"]);
        // Resuming from the failed step skips what already happened.
        stub(&bin, "bad", "echo recovered");
        let mut evs = Vec::new();
        execute(&steps, bin.to_str().unwrap(), Some("b"), &mut |e| {
            evs.push(e.to_json().to_string())
        })
        .unwrap();
        assert!(evs[0].contains(r#""skipped":true"#));
        assert!(evs.iter().any(|e| e.contains("recovered")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_tools_fail_with_a_name_not_a_panic() {
        let root = scratch("missing");
        let steps = vec![step("a", "composer", &[], &root)];
        let f = execute(&steps, root.to_str().unwrap(), None, &mut |_| {}).unwrap_err();
        assert!(
            f.message.contains("`composer` isn't installed"),
            "{}",
            f.message
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn start_waits_past_booting_and_gives_up_on_a_dead_site() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, c) in l.incoming().enumerate() {
                let mut c = c.unwrap();
                let _ = c.read(&mut [0; 512]);
                let status = match i {
                    0 => "503 x",
                    1 => "404 x",
                    _ => "403 x",
                };
                let _ = write!(c, "HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n");
            }
        });
        let mut lines = Vec::new();
        let mut sink = |e: Event| lines.push(e.to_json().to_string());
        wait_for_site("a.test", port, Duration::from_secs(10), "start", &mut sink).unwrap();
        assert!(lines[0].contains("answered HTTP 404"), "{lines:?}");
        let refused = wait_for_site("a.test", port, Duration::ZERO, "start", &mut |_| {});
        assert!(refused.unwrap_err().contains("HTTP 403"));
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let err = wait_for_site("a.test", closed, Duration::ZERO, "start", &mut |_| {});
        assert!(err.unwrap_err().contains("didn't come up"));
    }

    #[test]
    fn cleanup_only_removes_a_folder_we_made() {
        let root = scratch("clean");
        let mine = root.join("mine");
        std::fs::create_dir(&mine).unwrap();
        assert!(!cleanup(&mine, true, true), "pre-existing folders are kept");
        assert!(mine.exists());
        std::fs::write(mine.join("f"), "x").unwrap();
        assert!(!cleanup(&mine, false, false), "later failures keep files");
        assert!(mine.join("f").exists());
        let link = root.join("link");
        std::os::unix::fs::symlink(&mine, &link).unwrap();
        assert!(!cleanup(&link, false, true), "symlinks are never followed");
        assert!(mine.join("f").exists());
        assert!(cleanup(&mine, false, true), "a half-created project goes");
        assert!(!mine.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m done"), "ok done");
    }
}
