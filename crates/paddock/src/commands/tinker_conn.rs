//! `paddock tinker conn …` — where Tinker runs: ssh, docker, sail, kubectl,
//! Vapor/Cloud, plus Forge import.
//!
//! Remote runs execute arbitrary code on the target by design. Nothing else is
//! ever run there; `test` uses the same runner pipeline with a fixed probe.

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};
use paddock_core::tinker::conn::{
    self, check_token, default_secret_store, forge_api_base, forge_fetch, plan_import, ConnStore,
    Connection, ImportAction, Kind, SecretStore, FORGE_KEY,
};
use serde_json::json;

/// Subcommands of `paddock tinker` owned by the connections workstream.
#[derive(Subcommand, Debug)]
pub enum TinkerSub {
    /// Manage the places Tinker can run code (ssh, docker, sail, kubectl, ...).
    Conn {
        #[command(subcommand)]
        command: ConnCmd,
    },
}

#[derive(Subcommand, Debug)]
pub enum ConnCmd {
    /// List saved connections.
    List,
    /// Show one connection and the command it would run.
    Show { id: String },
    /// Save a connection (no secrets are stored; ssh uses your agent).
    Add(AddArgs),
    /// Delete a connection.
    Remove { id: String },
    /// Check a connection: PHP version, app directory, framework, eval.
    Test {
        id: String,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// Import Laravel Forge sites as ssh connections (dry run unless --apply).
    ImportForge {
        /// Write the connections (otherwise just show what would change).
        #[arg(long)]
        apply: bool,
    },
    /// Store or remove the Forge API token (read from stdin, never argv).
    ForgeToken {
        #[command(subcommand)]
        command: ForgeTokenCmd,
    },
}

#[derive(Subcommand, Debug)]
pub enum ForgeTokenCmd {
    /// Read the token from stdin (or prompt) and keep it in the OS keychain.
    Set,
    /// Forget the stored token.
    Clear,
    /// Say whether a token is stored (never prints it).
    Status,
}

#[derive(Args, Debug)]
pub struct AddArgs {
    /// Short id: a-z, 0-9, '-', '_'.
    pub id: String,
    /// ssh | docker | sail | kubectl | vapor | cloud
    #[arg(long)]
    pub kind: String,
    #[arg(long)]
    pub label: Option<String>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub user: Option<String>,
    #[arg(long)]
    pub port: Option<u16>,
    /// Absolute path to a private key (`~/` is expanded).
    #[arg(long)]
    pub identity: Option<String>,
    /// ssh jump host, [user@]host[:port].
    #[arg(long)]
    pub jump: Option<String>,
    /// docker container (or the container within a kubectl pod).
    #[arg(long)]
    pub container: Option<String>,
    /// sail compose service (default laravel.test).
    #[arg(long)]
    pub service: Option<String>,
    #[arg(long)]
    pub pod: Option<String>,
    #[arg(long)]
    pub namespace: Option<String>,
    /// vapor/cloud environment.
    #[arg(long)]
    pub environment: Option<String>,
    /// vapor/cloud CLI binary override.
    #[arg(long)]
    pub cli: Option<String>,
    /// App directory (sail: the project directory on this machine).
    #[arg(long)]
    pub path: Option<String>,
    /// PHP binary on the target.
    #[arg(long)]
    pub php: Option<String>,
    #[arg(long)]
    pub php_version: Option<String>,
    /// Name of an env var to forward (docker/sail; value is read at run time).
    #[arg(long = "env")]
    pub env_names: Vec<String>,
    /// Overwrite an existing connection with this id.
    #[arg(long)]
    pub replace: bool,
}

fn home_path(home: Option<&str>) -> Option<PathBuf> {
    paddock_core::paths::home(home).ok()
}

pub fn run(home: Option<&str>, cmd: ConnCmd, json: bool) -> Result<()> {
    let store = ConnStore::open(home)?;
    match cmd {
        ConnCmd::List => list(&store, json),
        ConnCmd::Show { id } => show(&store, home, &id, json),
        ConnCmd::Add(a) => add(&store, home, a, json),
        ConnCmd::Remove { id } => {
            let removed = store.remove(&id)?;
            if json {
                println!("{}", json!({ "id": id, "removed": removed }));
            } else if removed {
                println!("Removed connection {id}.");
            } else {
                bail!("no connection with id {id:?}");
            }
            Ok(())
        }
        ConnCmd::Test { id, timeout } => test(&store, home, &id, timeout, json),
        ConnCmd::ImportForge { apply } => {
            let secrets = default_secret_store(home)?;
            import_forge(&store, secrets.as_ref(), &forge_api_base(), apply, json)
        }
        ConnCmd::ForgeToken { command } => {
            let secrets = default_secret_store(home)?;
            forge_token(secrets.as_ref(), command, json)
        }
    }
}

fn target(c: &Connection) -> String {
    match c.kind {
        Kind::Ssh => format!(
            "{}{}{}",
            c.user
                .as_deref()
                .map(|u| format!("{u}@"))
                .unwrap_or_default(),
            c.host.as_deref().unwrap_or("?"),
            c.port.map(|p| format!(":{p}")).unwrap_or_default()
        ),
        Kind::Docker => c.container.clone().unwrap_or_default(),
        Kind::Sail => c.path.clone().unwrap_or_default(),
        Kind::Kubectl => format!(
            "{}{}",
            c.namespace
                .as_deref()
                .map(|n| format!("{n}/"))
                .unwrap_or_default(),
            c.pod.as_deref().unwrap_or("?")
        ),
        Kind::Vapor | Kind::Cloud => c.environment.clone().unwrap_or_default(),
    }
}

fn list(store: &ConnStore, json: bool) -> Result<()> {
    let items = store.list()?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "connections": items }))?
        );
        return Ok(());
    }
    if items.is_empty() {
        println!("No connections. Add one:  paddock tinker conn add <id> --kind ssh --host example.com --path /var/www/app");
        println!("Or import from Forge:     paddock tinker conn forge-token set; paddock tinker conn import-forge");
        return Ok(());
    }
    println!("{:<22} {:<8} {:<34} PATH", "ID", "KIND", "TARGET");
    for c in &items {
        println!(
            "{:<22} {:<8} {:<34} {}",
            c.id,
            c.kind.as_str(),
            target(c),
            c.path.as_deref().unwrap_or("")
        );
    }
    Ok(())
}

fn get(store: &ConnStore, id: &str) -> Result<Connection> {
    store
        .get(id)?
        .with_context(|| format!("no connection with id {id:?} (see `paddock tinker conn list`)"))
}

fn show(store: &ConnStore, home: Option<&str>, id: &str, json: bool) -> Result<()> {
    let c = get(store, id)?;
    // Preview with a placeholder request; this is exactly what a run executes.
    let preview = c
        .transport(home_path(home).as_deref())
        .and_then(|t| t.spawn_plan("REQUEST", &conn::default_php_args()))
        .map(|p| p.argv.join(" ").replace("REQUEST", "<REQUEST>"));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "connection": c,
                "allows_auto_eval": c.allows_auto_eval(),
                "command": preview.as_ref().ok(),
                "command_error": preview.as_ref().err().map(|e| format!("{e:#}")),
            }))?
        );
        return Ok(());
    }
    println!("{}", serde_json::to_string_pretty(&c)?);
    println!(
        "auto-evaluate: {}",
        if c.allows_auto_eval() {
            "allowed"
        } else {
            "refused (remote target)"
        }
    );
    match preview {
        Ok(cmd) => println!("command: {cmd}"),
        Err(e) => println!("command: unavailable ({e:#})"),
    }
    Ok(())
}

fn add(store: &ConnStore, home: Option<&str>, a: AddArgs, json: bool) -> Result<()> {
    let kind: Kind = a.kind.parse()?;
    let c = Connection {
        label: a.label.unwrap_or_else(|| a.id.clone()),
        id: a.id,
        kind,
        host: a.host,
        user: a.user,
        port: a.port,
        // Expand `~/` now so the stored path is absolute and unambiguous.
        identity: match a.identity {
            Some(i) => Some(
                conn::resolve_identity(&i, home_path(home).as_deref())?
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => None,
        },
        jump: a.jump,
        container: a.container,
        service: a.service,
        pod: a.pod,
        namespace: a.namespace,
        cli: a.cli,
        environment: a.environment,
        path: a.path,
        php: a.php,
        php_version: a.php_version,
        env_names: a.env_names,
        source: None,
    };
    store.add(c.clone(), a.replace)?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "connection": c }))?
        );
    } else {
        println!(
            "Saved connection {}. Try it:  paddock tinker conn test {}",
            c.id, c.id
        );
    }
    Ok(())
}

fn test(store: &ConnStore, home: Option<&str>, id: &str, timeout: u64, json: bool) -> Result<()> {
    let c = get(store, id)?;
    let r = conn::test_connection(&c, home_path(home).as_deref(), Duration::from_secs(timeout));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "id": id, "report": r }))?
        );
    } else if r.ok {
        println!("{id}: ok ({} ms)", r.ms);
        println!("  php:       {}", r.php_version.as_deref().unwrap_or("?"));
        if let Some(d) = r.dir_exists {
            println!("  directory: {}", if d { "exists" } else { "missing" });
        }
        println!(
            "  framework: {}",
            r.framework.as_deref().unwrap_or("none detected")
        );
        println!("  eval:      ok");
    } else {
        println!("{id}: FAILED");
        if let Some(d) = r.dir_exists {
            println!("  directory: {}", if d { "exists" } else { "missing" });
        }
        println!("  {}", r.error.as_deref().unwrap_or("unknown error"));
        if c.kind == Kind::Ssh {
            println!("  (ssh runs with BatchMode: add the key to your agent, and connect once by hand so the host key is trusted)");
        }
    }
    if r.ok {
        Ok(())
    } else {
        // The report is already printed; exit non-zero without a second message.
        std::process::exit(1)
    }
}

fn import_forge(
    store: &ConnStore,
    secrets: &dyn SecretStore,
    api: &str,
    apply: bool,
    json: bool,
) -> Result<()> {
    let token = secrets.get(FORGE_KEY)?.context(
        "no Forge API token stored: create one at https://forge.laravel.com/user-profile/api and run `paddock tinker conn forge-token set`",
    )?;
    let found = forge_fetch(api, &token)?;
    let existing = store.list()?;
    let plan = plan_import(found, &existing);
    let writes: Vec<Connection> = plan
        .iter()
        .filter(|i| i.action != ImportAction::Unchanged)
        .map(|i| i.connection.clone())
        .collect();
    if apply {
        store.upsert_all(writes.clone())?;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "applied": apply, "items": plan }))?
        );
        return Ok(());
    }
    for i in &plan {
        let tag = match i.action {
            ImportAction::New => "new",
            ImportAction::Update => "update",
            ImportAction::Unchanged => "same",
        };
        println!("{tag:<7} {:<22} {}", i.connection.id, i.connection.label);
    }
    if plan.is_empty() {
        println!("Forge returned no sites.");
    } else if apply {
        println!("Wrote {} connection(s).", writes.len());
    } else if writes.is_empty() {
        println!("Nothing to change.");
    } else {
        println!(
            "Dry run. Re-run with --apply to write {} connection(s).",
            writes.len()
        );
    }
    Ok(())
}

fn read_token_from_stdin() -> Result<String> {
    let stdin = std::io::stdin();
    let tty = stdin.is_terminal();
    let mut s = String::new();
    if tty {
        eprint!("Forge API token (input hidden): ");
        // Best effort: hide the typing. If stty is missing the token echoes.
        let _ = std::process::Command::new("stty").arg("-echo").status();
        let r = stdin.read_line(&mut s);
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
        r?;
    } else {
        stdin.lock().take(16 * 1024).read_to_string(&mut s)?;
    }
    Ok(s.trim().to_string())
}

fn forge_token(secrets: &dyn SecretStore, cmd: ForgeTokenCmd, json: bool) -> Result<()> {
    match cmd {
        ForgeTokenCmd::Set => {
            let t = read_token_from_stdin()?;
            check_token(&t)?;
            secrets.set(FORGE_KEY, &t)?;
            say(json, "set", "Forge token saved to the OS keychain.");
        }
        ForgeTokenCmd::Clear => {
            secrets.delete(FORGE_KEY)?;
            say(json, "cleared", "Forge token removed.");
        }
        ForgeTokenCmd::Status => {
            let has = secrets.get(FORGE_KEY)?.is_some();
            if json {
                println!("{}", json!({ "stored": has }));
            } else {
                println!(
                    "{}",
                    if has {
                        "A Forge token is stored."
                    } else {
                        "No Forge token stored."
                    }
                );
            }
        }
    }
    Ok(())
}

fn say(json: bool, state: &str, text: &str) {
    if json {
        println!("{}", json!({ "status": state }));
    } else {
        println!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paddock_core::tinker::conn::MemorySecretStore;

    #[test]
    fn forge_token_roundtrip_never_prints_the_token() {
        let m = MemorySecretStore::default();
        m.set(FORGE_KEY, "tok.en-123456").unwrap();
        forge_token(&m, ForgeTokenCmd::Status, true).unwrap();
        forge_token(&m, ForgeTokenCmd::Clear, true).unwrap();
        assert!(m.get(FORGE_KEY).unwrap().is_none());
    }

    #[test]
    fn import_without_token_explains_how() {
        let m = MemorySecretStore::default();
        let dir = std::env::temp_dir().join(format!("paddock-cli-conn-{}", std::process::id()));
        let store = ConnStore::at(dir.join("c.toml"));
        let e = import_forge(&store, &m, "http://127.0.0.1:1", false, false).unwrap_err();
        assert!(format!("{e:#}").contains("forge-token set"));
    }

    #[test]
    fn add_rejects_relative_identity() {
        let dir = std::env::temp_dir().join(format!("paddock-cli-conn2-{}", std::process::id()));
        let store = ConnStore::at(dir.join("c.toml"));
        let a = AddArgs {
            id: "x".into(),
            kind: "ssh".into(),
            label: None,
            host: Some("h".into()),
            user: None,
            port: None,
            identity: Some("rel/key".into()),
            jump: None,
            container: None,
            service: None,
            pod: None,
            namespace: None,
            environment: None,
            cli: None,
            path: None,
            php: None,
            php_version: None,
            env_names: vec![],
            replace: false,
        };
        assert!(add(&store, None, a, true).is_err());
        assert!(store.list().unwrap().is_empty());
    }
}
