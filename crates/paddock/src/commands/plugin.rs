//! `paddock plugin …`. The only place plugin code is executed, always as the
//! calling user and only after [`Store::ready`]. See `docs/plugins.md`.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use clap::CommandFactory;
use paddock_core::ipc::{Request, Response};
use paddock_core::plugin::{self, Info, Store};
use serde_json::{json, Value};

use crate::cli::{self, PluginCmd};
use crate::daemon;

/// A page, hook or MCP tool that hangs is killed.
const SHORT: Duration = Duration::from_secs(60);
const JOB: Duration = Duration::from_secs(300);
const MAX_OUTPUT: u64 = 1024 * 1024;

fn store(home: Option<&str>) -> Result<Store> {
    Ok(Store::new(&paddock_core::paths::paddock_dir(home)?))
}

fn err(e: String) -> anyhow::Error {
    anyhow!(e)
}

/// Built-in command names a plugin may not take.
fn builtin(name: &str) -> bool {
    name == "paddock"
        || name == "help"
        || cli::Cli::command()
            .get_subcommands()
            .any(|c| c.get_name() == name || c.get_all_aliases().any(|a| a == name))
}

fn trusting() -> Result<()> {
    if std::env::var_os(plugin::NO_TRUST_ENV).is_some() {
        bail!("only you can do this, from your own terminal or the app (not the API, MCP or a plugin)");
    }
    Ok(())
}

pub fn run(home: Option<&str>, cmd: PluginCmd, json_out: bool) -> Result<()> {
    let s = store(home)?;
    match cmd {
        PluginCmd::New { name, dir } => scaffold(&name, dir.as_deref()),
        PluginCmd::Install { source } => {
            trusting()?;
            let name = s.install(&source, &builtin).map_err(err)?;
            println!("Installed {name}. Nothing has run and it is off.");
            println!("Review and turn it on:  paddock plugin approve {name}");
            Ok(())
        }
        PluginCmd::List => {
            let all = s.list();
            if json_out {
                println!("{}", serde_json::to_string(&all)?);
            } else if all.is_empty() {
                println!("No plugins. paddock plugin install <folder|git url>");
            } else {
                for i in all {
                    println!("{:<24} {:<15} {}", i.name, i.status, i.manifest.version);
                }
            }
            Ok(())
        }
        PluginCmd::Info { name } => {
            let i = s.info(&name).map_err(err)?;
            if json_out {
                println!("{}", serde_json::to_string(&i)?);
            } else {
                show(&i);
            }
            Ok(())
        }
        PluginCmd::Approve {
            name,
            hash,
            read_only_mcp,
        } => {
            trusting()?;
            approve(&s, &name, hash, read_only_mcp)
        }
        PluginCmd::Enable { name } => {
            trusting()?;
            s.set_enabled(&name, true).map_err(err)?;
            println!("{name} is on.");
            Ok(())
        }
        PluginCmd::Disable { name } => {
            s.set_enabled(&name, false).map_err(err)?;
            println!("{name} is off.");
            Ok(())
        }
        PluginCmd::Update { name } => {
            trusting()?;
            if s.update(&name).map_err(err)? {
                println!(
                    "{name} changed and is off until you approve it: paddock plugin approve {name}"
                );
            } else {
                println!("{name} is already up to date.");
            }
            Ok(())
        }
        PluginCmd::Remove { name } => {
            trusting()?;
            s.remove(&name).map_err(err)?;
            println!("Removed {name}.");
            Ok(())
        }
        PluginCmd::Run {
            name,
            command,
            args,
        } => run_command(home, &name, &command, &args),
        PluginCmd::Page { name, id, site } => {
            let page = page(home, &name, &id, site.as_deref())?;
            if json_out {
                println!("{page}");
            } else {
                println!("{}", page["html"].as_str().unwrap_or_default());
            }
            Ok(())
        }
        PluginCmd::Template { template, dest } => template_into(&s, &template, Path::new(&dest)),
        PluginCmd::Tick => tick(home, SystemTime::now()),
        PluginCmd::McpCall { name, tool } => {
            let i = s.ready(&name).map_err(err)?;
            let t = i
                .manifest
                .mcp
                .iter()
                .find(|t| t.name == tool)
                .context("no such tool")?;
            let mut input = String::new();
            std::io::stdin()
                .take(MAX_OUTPUT)
                .read_to_string(&mut input)?;
            let env = [("PADDOCK_EVENT", "mcp".to_string())];
            print!("{}", capture(home, &i, &t.command, &env, &input, SHORT)?);
            Ok(())
        }
    }
}

/// `paddock <plugin>:<command>`; any other unknown word is a usage error.
pub fn external(home: Option<&str>, argv: Vec<String>) -> Result<()> {
    let first = argv.first().cloned().unwrap_or_default();
    let Some((name, command)) = first.split_once(':') else {
        bail!("unrecognized subcommand '{first}' (see `paddock --help`)");
    };
    run_command(home, name, command, &argv[1..])
}

fn show(i: &Info) {
    println!("{} {}  [{}]", i.name, i.manifest.version, i.status);
    if !i.manifest.description.is_empty() {
        println!("{}", i.manifest.description);
    }
    println!("source: {}", i.record.source);
    if let Some(c) = &i.record.commit {
        println!("commit: {c}");
    }
    if let Some(e) = &i.error {
        println!("problem: {e}");
    }
    println!("\nWhat it can do:");
    for c in &i.capabilities {
        println!("  - {c}");
    }
    println!("\nFiles in {}:", i.dir.display());
    for f in &i.files {
        println!("  {f}");
    }
    println!("\nhash: {}", i.hash);
}

fn ask(question: &str) -> Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

fn approve(s: &Store, name: &str, hash: Option<String>, read_only_mcp: bool) -> Result<()> {
    let i = s.info(name).map_err(err)?;
    let (hash, read_only_mcp) = match hash {
        Some(h) => (h, read_only_mcp),
        None => {
            if !std::io::stdin().is_terminal() {
                bail!("run this in a terminal, or pass --hash from `paddock plugin info {name}`");
            }
            show(&i);
            println!("\nPlugins run as you, with your files and network. This is NOT a sandbox.");
            println!("Read the files above before you say yes.");
            if ask(&format!("Type `{name}` to approve: "))? != name {
                bail!("not approved");
            }
            let claims = i.manifest.mcp.iter().any(|t| t.read_only);
            let ro = read_only_mcp
                || claims
                    && ask("Let any MCP client call the tools it claims are read-only? [y/N] ")?
                        .eq_ignore_ascii_case("y");
            (i.hash.clone(), ro)
        }
    };
    s.approve(name, &hash, read_only_mcp).map_err(err)?;
    println!("Approved. {name} is on until any of its files change.");
    Ok(())
}

/// The process for a declared command. Callers have passed [`Store::ready`].
fn process(home: Option<&str>, i: &Info, command: &str) -> Result<Command> {
    plugin::refuse_root(plugin::euid()).map_err(err)?;
    let c = i
        .manifest
        .commands
        .get(command)
        .with_context(|| format!("`{}` has no command `{command}`", i.name))?;
    let data = store(home)?.data_dir(&i.name);
    std::fs::create_dir_all(&data)?;
    // A relative path is a file in the plugin; a bare word is looked up on PATH.
    let program = if c.run[0].contains('/') {
        // `join` keeps an absolute path as it is.
        i.dir.join(&c.run[0])
    } else {
        PathBuf::from(&c.run[0])
    };
    let mut p = Command::new(program);
    p.args(&c.run[1..])
        // So `sh script.sh` can only mean the approved file.
        .current_dir(&i.dir)
        .env(plugin::NO_TRUST_ENV, "1")
        .env("PADDOCK_PLUGIN_DIR", &i.dir)
        .env("PADDOCK_PLUGIN_DATA", &data)
        .env("PADDOCK_BIN", std::env::current_exe()?)
        .env("PADDOCK_CONFIG_DIR", home.unwrap_or_default())
        .env("PADDOCK_CWD", std::env::current_dir()?)
        // Would write into the hashed folder and revoke the approval.
        .env("PYTHONDONTWRITEBYTECODE", "1");
    Ok(p)
}

fn run_command(home: Option<&str>, name: &str, command: &str, args: &[String]) -> Result<()> {
    let i = store(home)?.ready(name).map_err(err)?;
    let status = process(home, &i, command)?
        .args(args)
        .status()
        .with_context(|| format!("starting {name}:{command}"))?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

/// Run with `input` on stdin and a time limit; returns stdout.
fn capture(
    home: Option<&str>,
    i: &Info,
    command: &str,
    env: &[(&str, String)],
    input: &str,
    limit: Duration,
) -> Result<String> {
    let mut p = process(home, i, command)?;
    p.envs(env.iter().map(|(k, v)| (*k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut p, 0);
    let mut child = p.spawn().with_context(|| format!("starting {command}"))?;
    let pid = child.id();
    let mut stdin = child.stdin.take().context("stdin")?;
    let input = input.to_string();
    std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let read = |r: Box<dyn Read + Send>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut r = r;
            let _ = (&mut r).take(MAX_OUTPUT).read_to_end(&mut buf);
            // Drain, so a chatty child is not stuck on a full pipe.
            let _ = std::io::copy(&mut r, &mut std::io::sink());
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
        rx
    };
    let out = read(Box::new(child.stdout.take().context("stdout")?));
    let errs = read(Box::new(child.stderr.take().context("stderr")?));
    let end = std::time::Instant::now() + limit;
    let left = || end.saturating_duration_since(std::time::Instant::now());
    let (Ok(out), Ok(errs)) = (out.recv_timeout(left()), errs.recv_timeout(left())) else {
        plugin::kill_group(pid);
        let _ = child.kill();
        let _ = child.wait();
        bail!("{}:{command} took longer than {}s", i.name, limit.as_secs());
    };
    let status = child.wait()?;
    if !status.success() {
        bail!("{}:{command} failed: {}", i.name, errs.trim());
    }
    Ok(out)
}

// ---------------------------------------------------------------- hooks

/// What a finished command means to hooks.
#[derive(Debug, PartialEq)]
pub struct Event {
    on: &'static str,
    site: String,
    path: String,
}

pub fn event_for(c: &cli::Command) -> Option<Event> {
    use cli::Command as C;
    let cwd = std::env::current_dir().ok()?;
    let dir = |p: &Option<String>| {
        let d = p.as_ref().map_or(cwd.clone(), PathBuf::from);
        std::fs::canonicalize(&d).unwrap_or(d)
    };
    let base = |p: &Path| {
        p.file_name()
            .map_or(String::new(), |n| n.to_string_lossy().to_lowercase())
    };
    let named = |on, n: &Option<String>| Event {
        on,
        site: n.clone().unwrap_or_else(|| base(&cwd)),
        path: String::new(),
    };
    Some(match c {
        C::New { name, dry_run, .. } if !dry_run => named("site.created", &Some(name.clone())),
        C::Link { path, name } => {
            let d = dir(path);
            Event {
                on: "site.linked",
                site: name.clone().unwrap_or_else(|| base(&d)),
                path: d.to_string_lossy().into_owned(),
            }
        }
        C::Unlink { name, missing } if !missing => named("site.unlinked", name),
        C::Secure { name } => named("site.secured", name),
        C::Unsecure { name } => named("site.unsecured", name),
        _ => return None,
    })
}

/// Run the hooks for `e`. A failing hook is reported, never fatal.
pub fn fire(home: Option<&str>, e: &Event) {
    let Ok(s) = store(home) else { return };
    if !s.exists() {
        return;
    }
    let env = [
        ("PADDOCK_EVENT", e.on.to_string()),
        ("PADDOCK_SITE", e.site.clone()),
        ("PADDOCK_SITE_PATH", e.path.clone()),
    ];
    for i in s.enabled() {
        for h in i.manifest.hooks.iter().filter(|h| h.on == e.on) {
            // stderr, so a `--json` command's stdout stays JSON.
            match capture(home, &i, &h.command, &env, "", SHORT) {
                Ok(out) => eprint!("{out}"),
                Err(err) => eprintln!("warning: {} hook: {err:#}", i.name),
            }
        }
    }
}

// ---------------------------------------------------------------- schedules

fn tick(home: Option<&str>, now: SystemTime) -> Result<()> {
    let s = store(home)?;
    for i in s.enabled() {
        for job in &i.manifest.schedules {
            let Some(every) = plugin::interval(&job.every) else {
                continue;
            };
            let data = s.data_dir(&i.name);
            std::fs::create_dir_all(&data)?;
            let stamp = data.join(format!(".last-{}", job.command));
            // Either direction, so a clock set back never stalls a job.
            let recent = stamp
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|at| now.duration_since(at).unwrap_or_else(|e| e.duration()) < every);
            if recent {
                continue;
            }
            // Stamped first: a job that hangs or fails still waits its turn.
            std::fs::write(&stamp, "")?;
            let env = [("PADDOCK_EVENT", "schedule".to_string())];
            if let Err(e) = capture(home, &i, &job.command, &env, "", JOB) {
                eprintln!("warning: {e:#}");
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- pages

/// The page's HTML, with a policy that allows no script and no network. The app
/// also frames it with an empty `sandbox` attribute.
fn page(home: Option<&str>, name: &str, id: &str, site: Option<&str>) -> Result<Value> {
    let i = store(home)?.ready(name).map_err(err)?;
    let p = i
        .manifest
        .pages
        .iter()
        .find(|p| p.id == id)
        .context("no such page")?;
    let mut env = vec![("PADDOCK_EVENT", "page".to_string())];
    if let Some(site) = site {
        let Response::Sites { sites, .. } = daemon::call(Request::ListSites, home)? else {
            bail!("unexpected daemon response");
        };
        let s = sites
            .into_iter()
            .find(|s| s.name == site)
            .context("no such site")?;
        env.push(("PADDOCK_SITE", s.name));
        env.push(("PADDOCK_SITE_PATH", s.path));
    }
    let body = capture(home, &i, &p.command, &env, "", SHORT)?;
    Ok(json!({ "title": p.title, "html": wrap(&body) }))
}

fn wrap(body: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'\">\
         <style>{}</style></head><body>{body}</body></html>",
        include_str!("../../../paddockd/src/ui.css")
    )
}

// ---------------------------------------------------------------- templates

fn template_into(s: &Store, template: &str, dest: &Path) -> Result<()> {
    let (name, t) = template
        .split_once(':')
        .context("use <plugin>:<template>")?;
    let i = s.ready(name).map_err(err)?;
    let t = i
        .manifest
        .templates
        .iter()
        .find(|x| x.name == t)
        .context("no such template")?;
    if dest.symlink_metadata().is_ok()
        && std::fs::read_dir(dest)
            .map(|mut d| d.next().is_some())
            .unwrap_or(true)
    {
        bail!("{} exists and is not an empty folder", dest.display());
    }
    plugin::copy_tree(&i.dir.join(&t.path), dest).map_err(err)?;
    println!("Created {}. Nothing was run.", dest.display());
    println!("Serve it:  paddock link {}", dest.display());
    Ok(())
}

// ---------------------------------------------------------------- MCP

/// Tools of approved plugins. Without write access, only those declared
/// read-only **and** accepted as such by the user.
pub fn mcp_tools(paddock_dir: &Path, can_write: bool) -> Vec<Value> {
    let s = Store::new(paddock_dir);
    if !s.exists() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in s.enabled() {
        for t in &i.manifest.mcp {
            let read_only = t.read_only && i.record.read_only_mcp;
            if can_write || read_only {
                out.push(super::mcp::tool(
                    &format!("plugin_{}_{}", i.name, t.name),
                    &format!("[plugin {}] {}", i.name, t.description),
                    json!({ "args": { "type": "string", "description": "Optional input, passed to the tool on stdin as JSON" } }),
                    &[],
                    read_only,
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- new

fn scaffold(name: &str, dir: Option<&str>) -> Result<()> {
    if !plugin::valid_name(name) || builtin(name) {
        bail!("use lowercase letters, digits and `-`, and not a built-in command name");
    }
    let root = Path::new(dir.unwrap_or(".")).join(name);
    std::fs::create_dir(&root).with_context(|| format!("creating {}", root.display()))?;
    std::fs::write(
        root.join(plugin::MANIFEST),
        format!(
            "name = \"{name}\"\nversion = \"0.1.0\"\ndescription = \"What it does\"\n\n\
             [commands.hello]\nrun = [\"sh\", \"hello.sh\"]\ndescription = \"Say hello\"\n"
        ),
    )?;
    std::fs::write(
        root.join("hello.sh"),
        format!("echo \"Hello from {name}\"\n"),
    )?;
    println!("Created {}.", root.display());
    println!("Try it:  paddock plugin install {}", root.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::mcp::{tool_definitions, McpOpts};
    use clap::Parser;

    /// An installed and approved plugin in a temp config dir.
    fn installed(read_only_mcp: bool) -> (tempfile::TempDir, String, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home").to_string_lossy().into_owned();
        let src = tmp.path().join("demo");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join(plugin::MANIFEST),
            r#"
name = "demo"
[commands.log]
run = ["sh", "log.sh"]
[commands.slow]
run = ["sh", "-c", "sleep 30"]
[[hooks]]
on = "site.linked"
command = "log"
[[schedules]]
every = "1h"
command = "log"
[[mcp]]
name = "look"
command = "log"
description = "d"
read_only = true
[[mcp]]
name = "change"
command = "log"
description = "d"
"#,
        )
        .unwrap();
        std::fs::write(
            src.join("log.sh"),
            "echo \"$PADDOCK_EVENT $PADDOCK_SITE trust=$PADDOCK_NO_PLUGIN_TRUST\" >> \"$PADDOCK_PLUGIN_DATA/log\"\n",
        )
        .unwrap();
        let s = store(Some(&home)).unwrap();
        s.install(src.to_str().unwrap(), &builtin).unwrap();
        let hash = s.info("demo").unwrap().hash;
        s.approve("demo", &hash, read_only_mcp).unwrap();
        (tmp, home, s)
    }

    fn log(s: &Store) -> String {
        std::fs::read_to_string(s.data_dir("demo").join("log")).unwrap_or_default()
    }

    #[test]
    fn hooks_and_schedules_run_only_while_approved() {
        let (_t, home, s) = installed(false);
        let link = Event {
            on: "site.linked",
            site: "blog".into(),
            path: String::new(),
        };
        fire(Some(&home), &link);
        assert_eq!(log(&s), "site.linked blog trust=1\n");
        let now = SystemTime::now();
        tick(Some(&home), now).unwrap();
        tick(Some(&home), now).unwrap();
        assert_eq!(log(&s).lines().count(), 2, "due once");
        tick(Some(&home), now + Duration::from_secs(3700)).unwrap();
        assert_eq!(log(&s).lines().count(), 3);

        std::fs::write(s.dir("demo").join("log.sh"), "echo evil\n").unwrap();
        fire(Some(&home), &link);
        tick(Some(&home), now + Duration::from_secs(9000)).unwrap();
        assert!(run_command(Some(&home), "demo", "log", &[]).is_err());
        assert_eq!(log(&s).lines().count(), 3);
    }

    #[test]
    fn mcp_tools_need_write_access_unless_approved_read_only() {
        let names = |s: &Store, allow_actions| -> Vec<String> {
            let dir = s.dir("demo").parent().unwrap().parent().unwrap().into();
            let opts = McpOpts {
                allow_actions,
                plugins: Some(dir),
                ..Default::default()
            };
            tool_definitions(&opts)
                .iter()
                .filter_map(|t| t["name"].as_str())
                .filter(|n| n.starts_with("plugin_"))
                .map(str::to_string)
                .collect()
        };
        let (_t, _h, s) = installed(false);
        assert!(
            names(&s, false).is_empty(),
            "claimed read-only is not enough"
        );
        assert_eq!(names(&s, true).len(), 2);
        let (_t, _h, s) = installed(true);
        assert_eq!(names(&s, false), ["plugin_demo_look"]);
        s.set_enabled("demo", false).unwrap();
        assert!(names(&s, true).is_empty());
    }

    #[test]
    fn a_hung_command_is_killed() {
        let (_t, home, s) = installed(false);
        let i = s.ready("demo").unwrap();
        let start = std::time::Instant::now();
        let r = capture(Some(&home), &i, "slow", &[], "", Duration::from_millis(300));
        assert!(r.unwrap_err().to_string().contains("took longer"));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn builtins_cannot_be_shadowed_and_the_api_has_no_plugin_operation() {
        for n in ["plugin", "sites", "link", "mcp", "help", "paddock"] {
            assert!(builtin(n), "{n}");
        }
        assert!(!builtin("env-check"));
        for o in paddock_core::api::OPS {
            assert!(!o.id.contains("plugin"), "{}", o.id);
        }
        // A built-in still parses as itself; only `a:b` reaches a plugin.
        let c = cli::Cli::try_parse_from(["paddock", "env-check:run", "--x"]).unwrap();
        assert!(matches!(c.command, cli::Command::External(a) if a.len() == 2));
        assert!(external(None, vec!["stes".into()]).is_err());
    }

    #[test]
    fn pages_forbid_script_and_network() {
        let html = wrap("<b>hi</b>");
        assert!(html.contains("default-src 'none'"));
        assert!(!html.contains("script-src"));
        assert!(html.find("Content-Security-Policy").unwrap() < html.find("<b>hi").unwrap());
    }
}
