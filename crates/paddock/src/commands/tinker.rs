//! `paddock tinker run|complete|drivers|history|snippet|trust|untrust` — the
//! Paddock Tinker engine's CLI. The bare `paddock tinker` REPL lives in
//! `local.rs` and is untouched.

use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use paddock_core::tinker::{
    self, drivers, events::render_value, history, lang, snippets, trust, Event, Request, Target,
};
use serde_json::{json, Value};

use crate::cli::{TinkerCmd, TinkerRunArgs, TinkerSnippetCmd};

pub fn run(home: Option<&str>, cmd: TinkerCmd, json: bool) -> Result<()> {
    match cmd {
        TinkerCmd::Conn { command } => crate::commands::tinker_conn::run(home, command, json),
        TinkerCmd::Ai { cmd } => crate::commands::tinker_ai::run(home, cmd),
        TinkerCmd::Run(a) => run_code(home, a, json),
        TinkerCmd::Complete {
            site,
            conn,
            code,
            cursor,
            lang,
        } => complete(home, site, conn, code, cursor, &lang),
        TinkerCmd::Languages { site } => languages_cmd(home, site, json),
        TinkerCmd::Drivers { site } => drivers_cmd(home, site, json),
        TinkerCmd::History { site, limit } => history_cmd(home, site, limit, json),
        TinkerCmd::Snippet { cmd } => snippet_cmd(home, cmd, json),
        TinkerCmd::Trust { site, yes, .. } => trust_cmd(home, site, yes),
        TinkerCmd::Untrust { site } => {
            let t = tinker::locate(home, site.as_deref())?;
            if trust::untrust(home, &t.dir)? {
                println!("No longer trusting {}.", t.dir.display());
            } else {
                println!("{} was not trusted.", t.dir.display());
            }
            Ok(())
        }
    }
}

fn read_code(code: Option<String>, file: Option<String>) -> Result<String> {
    if let Some(c) = code {
        return Ok(c);
    }
    if let Some(f) = file {
        return std::fs::read_to_string(&f).with_context(|| format!("reading {f}"));
    }
    if std::io::stdin().is_terminal() {
        bail!("no code: pass --code, --file, or pipe it on stdin");
    }
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s)?;
    Ok(s)
}

fn language_for(lang_id: &str, remote: bool, target: &Target) -> Result<String> {
    Ok(match lang_id {
        // Remote connections run PHP.
        "auto" if remote => "php".into(),
        "auto" => lang::detect(&target.dir).into(),
        other if lang::get(other).is_some() => other.into(),
        other => bail!("unknown language `{other}`. See `paddock tinker languages`."),
    })
}

fn run_code(home: Option<&str>, a: TinkerRunArgs, json: bool) -> Result<()> {
    let code = read_code(a.code, a.file)?;
    let target = tinker::locate(home, a.site.as_deref())?;
    let mut req = Request::run(code.clone(), target.dir.to_string_lossy());
    req.driver = a.driver;
    if !drivers::is_known(&req.driver) {
        bail!(
            "unknown driver `{}`. See `paddock tinker drivers`.",
            req.driver
        );
    }
    req.language = language_for(&a.lang, a.conn.is_some(), &target)?;
    let language = (req.language != "php").then(|| req.language.clone());
    req.options.allow_write = a.write;
    req.options.trace_queries = !a.no_queries;
    req.options.read_only = a.read_only;
    if let Some(t) = a.timeout {
        req.options.timeout_ms = t;
    }
    tinker::cancel_on_signals();

    let mut events: Vec<Value> = Vec::new();
    let (mut ok, mut ms, mut driver, mut error) = (false, 0.0, String::new(), None::<String>);
    let stream = a.stream;
    let stdout = std::io::stdout();
    let outcome = tinker::run(
        home,
        &target,
        a.conn.as_deref(),
        req,
        None,
        &mut |ev, raw| {
            match &ev {
                Event::Start { driver: d, .. } => driver = d.clone(),
                Event::End { ok: o, ms: m, .. } => {
                    ok = *o;
                    ms = *m;
                }
                Event::Error { class, message, .. } if error.is_none() => {
                    error = Some(format!("{class}: {}", message.lines().next().unwrap_or("")));
                }
                _ => {}
            }
            if stream {
                let mut o = stdout.lock();
                let _ = writeln!(o, "{raw}");
                let _ = o.flush();
            } else if json {
                events.push(serde_json::from_str(&raw).unwrap_or(Value::Null));
            } else {
                print_event(&ev);
            }
        },
    )?;

    if !a.no_history {
        let _ = history::append(
            home,
            &history::Entry {
                ts: chrono::Utc::now().to_rfc3339(),
                site: target.site.clone(),
                conn: a.conn.clone(),
                driver,
                language,
                code,
                ok,
                ms,
                error,
                source: a.source.clone().filter(|s| s != "cli"),
            },
        );
    }
    if json && !stream {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "ok": ok, "events": events }))?
        );
    }
    if !stream && !ok {
        std::process::exit(1);
    }
    if stream && !ok && outcome.exit_code.is_some_and(|c| c != 0) && outcome.stderr.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

fn print_event(ev: &Event) {
    match ev {
        Event::Stdout { text, .. } => {
            print!("{text}");
            let _ = std::io::stdout().flush();
        }
        Event::Result {
            value, magic, expr, ..
        } => {
            let v = render_value(&serde_json::to_value(value).unwrap_or(Value::Null), 0);
            match (magic, expr) {
                (Some(_), Some(e)) => println!("// {e}: {}", v.trim_matches('"')),
                _ => println!("=> {v}"),
            }
        }
        Event::Dump { value, .. } => {
            println!(
                "dump: {}",
                render_value(&serde_json::to_value(value).unwrap_or(Value::Null), 0)
            )
        }
        Event::Query { sql, ms, .. } => eprintln!("query ({ms} ms): {sql}"),
        Event::Mail { subject, to, .. } => {
            eprintln!("mail (not sent): {subject:?} -> {}", to.join(", "))
        }
        Event::Log { level, message, .. } => eprintln!("log.{level}: {message}"),
        Event::Warning {
            severity,
            message,
            line,
            ..
        } => eprintln!("{severity}: {message} (line {line})"),
        Event::Error {
            class,
            message,
            line,
            trace,
            ..
        } => {
            eprintln!("{class}: {message} (line {line})");
            for f in trace {
                eprintln!("  at {} ({}:{})", f.call, f.file, f.line);
            }
        }
        _ => {}
    }
}

fn complete(
    home: Option<&str>,
    site: Option<String>,
    conn: Option<String>,
    code: Option<String>,
    cursor: Option<usize>,
    lang_id: &str,
) -> Result<()> {
    let code = read_code(code, None)?;
    let target = tinker::locate(home, site.as_deref())?;
    let cursor = cursor.unwrap_or(code.len());
    let mut req = Request::complete(code, cursor, target.dir.to_string_lossy());
    req.language = language_for(lang_id, conn.is_some(), &target)?;
    let out = std::io::stdout();
    tinker::run(home, &target, conn.as_deref(), req, None, &mut |_, raw| {
        let mut o = out.lock();
        let _ = writeln!(o, "{raw}");
    })?;
    Ok(())
}

fn languages_cmd(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let t = tinker::locate(home, site.as_deref())?;
    let c = lang::catalogue(home, Some(&t.dir));
    if json {
        println!("{}", serde_json::to_string_pretty(&c)?);
        return Ok(());
    }
    for l in c["languages"].as_array().into_iter().flatten() {
        println!(
            "{} {:<12} {}",
            if l["id"] == c["detected"] { "*" } else { " " },
            l["id"].as_str().unwrap_or(""),
            if l["available"] == true {
                ""
            } else {
                "(not installed)"
            }
        );
    }
    if c["trusted"] != true {
        println!("Project not trusted: non-PHP runs happen outside it (`paddock tinker trust`).");
    }
    Ok(())
}

fn custom_label(home: Option<&str>, dir: &std::path::Path) -> &'static str {
    match trust::state(home, dir) {
        trust::State::Absent => "absent",
        trust::State::Untrusted | trust::State::Changed => "untrusted",
        trust::State::Trusted => "trusted",
    }
}

fn drivers_cmd(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let targets: Vec<Target> = match site {
        Some(s) => vec![tinker::locate(home, Some(&s))?],
        None => {
            let cfg =
                paddock_core::config::LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
            paddock_core::sites::resolve(&cfg)
                .into_iter()
                .filter_map(|s| tinker::locate(home, Some(&s.name)).ok())
                .collect()
        }
    };
    let mut rows = Vec::new();
    for t in &targets {
        let local = tinker::Local {
            php: t.php.clone(),
            cwd: t.dir.clone(),
        };
        let det = drivers::detect(&local, &t.dir.to_string_lossy());
        let custom = custom_label(home, &t.dir);
        rows.push(match det {
            Ok(d) => json!({
                "site": t.site, "dir": t.dir, "selected": d.selected,
                "custom": custom,
                "drivers": d.drivers.iter().filter(|x| x.id != "custom").map(|x| json!({"id": x.id, "label": x.label, "detected": x.detected})).collect::<Vec<_>>(),
            }),
            Err(e) => json!({"site": t.site, "dir": t.dir, "error": e.to_string(), "custom": custom}),
        });
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "catalogue": drivers::DRIVERS.iter().map(|(i, l)| json!({"id": i, "label": l})).collect::<Vec<_>>(),
                "sites": rows,
            }))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!(
            "Drivers: {}",
            drivers::DRIVERS
                .iter()
                .map(|(i, _)| *i)
                .collect::<Vec<_>>()
                .join(", ")
        );
        return Ok(());
    }
    for r in rows {
        let name = r["site"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| r["dir"].to_string());
        match r["error"].as_str() {
            Some(e) => println!("{name:<24} error: {e}"),
            None => {
                let custom = match r["custom"].as_str() {
                    Some("absent") | None => String::new(),
                    Some(c) => format!("   custom ({c})"),
                };
                println!(
                    "{name:<24} {}{custom}",
                    r["selected"].as_str().unwrap_or("plain")
                );
            }
        }
    }
    Ok(())
}

fn history_cmd(home: Option<&str>, site: Option<String>, limit: usize, json: bool) -> Result<()> {
    if site.as_deref() == Some("clear") {
        history::clear(home)?;
        println!("History cleared.");
        return Ok(());
    }
    let entries = history::list(home, site.as_deref(), limit)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&entries)?);
        return Ok(());
    }
    if entries.is_empty() {
        println!("No history yet.");
    }
    for e in entries {
        let first = e.code.lines().next().unwrap_or("");
        println!(
            "{} {:<14} {} {:>8.1} ms  {}",
            e.ts.get(..19).unwrap_or(&e.ts),
            e.site.as_deref().unwrap_or("-"),
            if e.ok { "ok " } else { "ERR" },
            e.ms,
            first
        );
    }
    Ok(())
}

fn snippet_cmd(home: Option<&str>, cmd: TinkerSnippetCmd, json: bool) -> Result<()> {
    match cmd {
        TinkerSnippetCmd::List { site } => {
            let all = snippets::list(home, site.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&all)?);
            } else if all.is_empty() {
                println!("No snippets saved.");
            } else {
                for s in all {
                    println!("{:<28} {}", s.name, s.tags.join(","));
                }
            }
        }
        TinkerSnippetCmd::Save {
            name,
            code,
            file,
            tags,
            site,
            lang: language,
        } => {
            if let Some(l) = language.as_deref().filter(|l| lang::get(l).is_none()) {
                bail!("unknown language `{l}`. See `paddock tinker languages`.");
            }
            let code = read_code(code, file)?;
            snippets::save(
                home,
                &snippets::Snippet {
                    name: name.clone(),
                    code,
                    language,
                    tags,
                    site,
                    updated: String::new(),
                },
            )?;
            println!("Saved snippet {name}.");
        }
        TinkerSnippetCmd::Show { name } => {
            let s =
                snippets::get(home, &name)?.with_context(|| format!("no snippet named {name}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&s)?);
            } else {
                println!("{}", s.code);
            }
        }
        TinkerSnippetCmd::Delete { name } => {
            if !snippets::delete(home, &name)? {
                bail!("no snippet named {name}");
            }
            println!("Deleted {name}.");
        }
        TinkerSnippetCmd::Import { file } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            let list = snippets::parse_import(&text)?;
            for s in &list {
                snippets::save(home, s)?;
            }
            println!("Imported {} snippet(s).", list.len());
        }
        TinkerSnippetCmd::Export { file } => {
            let text = snippets::export_json(&snippets::list(home, None)?)?;
            match file {
                Some(f) => {
                    std::fs::write(&f, text).with_context(|| format!("writing {f}"))?;
                    println!("Exported to {f}.");
                }
                None => print!("{text}"),
            }
        }
    }
    Ok(())
}

fn trust_cmd(home: Option<&str>, site: Option<String>, yes: bool) -> Result<()> {
    let t = tinker::locate(home, site.as_deref())?;
    let file: PathBuf = t.dir.join(trust::DRIVER_FILE);
    let driver = file.is_file();
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("refusing to trust without confirmation: run this in a terminal, or pass --yes.");
        }
        println!(
            "Trusting {} lets Tinker run its code: framework boot, imports, build scripts and its virtualenv.",
            t.dir.display()
        );
        if driver {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            println!(
                "{} also runs whenever you use `--driver custom`. First lines:",
                file.display()
            );
            for l in text.lines().take(15) {
                println!("  | {l}");
            }
            println!("Editing that file later revokes its approval.");
        }
        print!("Trust this project? [y/N] ");
        std::io::stdout().flush()?;
        let mut a = String::new();
        std::io::stdin().read_line(&mut a)?;
        if !matches!(a.trim().to_lowercase().as_str(), "y" | "yes") {
            bail!("not trusted.");
        }
    }
    trust::trust_project(home, &t.dir)?;
    if driver {
        trust::trust(home, &t.dir)?;
    }
    println!("Trusted {}.", t.dir.display());
    Ok(())
}
