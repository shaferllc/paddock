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

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;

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
        std::io::Write::write_all(&mut f, text.as_bytes())
            .map_err(|e| format!("couldn't write {}: {e}", p.display()))?;
        sink(Event::Output {
            id,
            line: format!("created {}", p.display()),
        });
    }
    Ok(())
}

fn run_command(
    step: &Step,
    path: &str,
    sink: &mut dyn FnMut(Event),
) -> std::result::Result<(), String> {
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

/// Remove the folder we may have created, only if nothing was written into it.
/// `remove_dir` refuses a non-empty directory, which is the whole point.
pub fn cleanup_empty(target: &Path, existed_before: bool) -> bool {
    !existed_before && target.is_dir() && std::fs::remove_dir(target).is_ok()
}

fn hint_for(id: &str) -> &'static str {
    match id {
        "database" => "Check that the database service is running: paddock services",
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
        parts.extend(std::env::split_paths(&p));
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
        .map(|s| json!({"id": s.id, "label": s.label}))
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
    let path = tool_path(&home);
    let machine = Machine::detect(&path, Some(&home), !paddock_core::php::detect().is_empty());
    let env = Env {
        paddock: std::env::current_exe().context("finding the paddock binary")?,
        config_dir: a.config_dir.clone(),
        path: path.clone(),
        machine: machine.clone(),
        services: f.services.clone(),
        tld: f.tld.clone(),
        dir_exists,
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
            let removed = cleanup_empty(&plan.target, existed_before);
            let hint = hint_for(fail.id);
            let kept = if removed {
                "The empty folder it created was removed."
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
            eprintln!(
                "{kept} Pick up where it stopped with: paddock new {} --from {}  (same options)",
                a.name, fail.id
            );
            std::process::exit(1);
        }
    }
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
    fn cleanup_only_removes_an_empty_folder_we_made() {
        let root = scratch("clean");
        let mine = root.join("mine");
        std::fs::create_dir(&mine).unwrap();
        assert!(!cleanup_empty(&mine, true), "pre-existing folders are kept");
        assert!(mine.exists());
        std::fs::write(mine.join("f"), "x").unwrap();
        assert!(!cleanup_empty(&mine, false), "a folder with files is kept");
        assert!(mine.join("f").exists());
        std::fs::remove_file(mine.join("f")).unwrap();
        assert!(cleanup_empty(&mine, false));
        assert!(!mine.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ansi_is_stripped() {
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m done"), "ok done");
    }
}
