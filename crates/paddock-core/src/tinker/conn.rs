//! Tinker connections: where the runner executes.
//!
//! A [`Connection`] is a saved target (SSH host, Docker container, Sail
//! project, Kubernetes pod, Vapor/Cloud environment). [`Connection::transport`]
//! turns it into a [`Transport`] that plans the process to start; the runner
//! script is piped to that process's stdin and nothing else is ever run on the
//! target.
//!
//! # Safety model
//!
//! * Remote runs execute **arbitrary code by design**: whatever the user types
//!   in Tinker runs on the target with that host's credentials. The only thing
//!   Paddock itself ever runs there is the runner pipeline
//!   (`cd <dir> && PADDOCK_TINKER_REQ=<b64> php … -`); `test` uses the same
//!   pipeline with a fixed probe script. The non-PHP languages use
//!   [`Transport::program`]: an interpreter or database client instead of php,
//!   with user code on stdin or base64 in the request, never in a shell string.
//! * Every value interpolated into a remote shell string goes through
//!   [`shell_quote`]. Values that become argv entries (not shell text) are
//!   validated instead (no leading `-`, restricted charset).
//! * Auto-evaluate (running code as you type) must never fire against remote
//!   targets: see [`Connection::allows_auto_eval`].
//! * No secret is stored in `connections.toml`. SSH relies on the system `ssh`
//!   and agent (`BatchMode=yes`, host-key checking untouched). The Forge API
//!   token lives in the OS keychain ([`SecretStore`]).
//! * The request (user code, base64) is visible in the target's/local process
//!   list by design; do not paste secrets into snippets run on shared hosts.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::transport::{Spawn, Transport};
use crate::containers::Engine;

/// Name of the env var carrying the base64 request.
pub const REQ_ENV: &str = "PADDOCK_TINKER_REQ";
/// Where Sail's app container keeps the project.
pub const SAIL_WORKDIR: &str = "/var/www/html";
/// Default Sail compose service.
pub const SAIL_DEFAULT_SERVICE: &str = "laravel.test";
/// Default php arguments (the engine passes its own; this is for `test`).
pub fn default_php_args() -> Vec<String> {
    ["-d", "display_errors=0", "-d", "error_reporting=-1"]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

// ---------------------------------------------------------------- quoting

/// Quote one value for a POSIX shell. The single shared helper for everything
/// interpolated into a remote command string. Words made only of safe
/// characters are left bare; everything else (including the empty string) is
/// wrapped in single quotes with embedded `'` written as `'\''`.
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty()
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '%' | '+' | ':' | ',' | '.' | '/' | '-')
        });
    if safe {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

fn is_b64(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
}

/// `[cd <dir> && ]PADDOCK_TINKER_REQ=<b64> <php> <args…> -`
pub fn remote_command(
    dir: Option<&str>,
    req_b64: &str,
    php: &str,
    php_args: &[String],
) -> Result<String> {
    if !is_b64(req_b64) {
        bail!("request is not base64");
    }
    let mut s = String::new();
    if let Some(d) = dir {
        s.push_str("cd ");
        s.push_str(&shell_quote(d));
        s.push_str(" && ");
    }
    s.push_str(REQ_ENV);
    s.push('=');
    s.push_str(req_b64);
    s.push(' ');
    s.push_str(&shell_quote(php));
    for a in php_args {
        s.push(' ');
        s.push_str(&shell_quote(a));
    }
    // No trailing `-`: php reads the runner from the piped stdin by itself, and
    // `php -` fails with "Could not open input file: -" on PHP 8.0-8.5.
    Ok(s)
}

/// `[cd <dir> && ]env K=V … prog args…`, every word quoted.
fn program_command(dir: Option<&str>, env: &[(&str, String)], argv: &[String]) -> Result<String> {
    let mut words = vec!["env".to_string()];
    for (k, v) in env {
        check_env_name_chars(k)?;
        words.push(format!("{k}={}", shell_quote(v)));
    }
    words.extend(argv.iter().map(|a| shell_quote(a)));
    let cd = dir.map_or_else(String::new, |d| format!("cd {} && ", shell_quote(d)));
    Ok(cd + &words.join(" "))
}

/// The `-e K=V` pairs of `docker exec` (argv entries, no shell involved).
fn docker_env(argv: &mut Vec<String>, env: &[(&str, String)]) -> Result<()> {
    for (k, v) in env {
        check_env_name_chars(k)?;
        argv.push("-e".into());
        argv.push(format!("{k}={v}"));
    }
    Ok(())
}

fn piped(argv: Vec<String>, env: Vec<(String, String)>, cwd: Option<PathBuf>) -> Spawn {
    Spawn {
        argv,
        env,
        cwd,
        stdin_script: false,
    }
}

// ------------------------------------------------------------- validation

fn no_control(s: &str) -> bool {
    !s.chars().any(|c| c.is_control())
}

fn check_text(what: &str, s: &str) -> Result<()> {
    if s.is_empty() {
        bail!("{what} must not be empty");
    }
    if !no_control(s) {
        bail!("{what} must not contain control characters");
    }
    Ok(())
}

/// A name that becomes an argv entry: `[A-Za-z0-9][A-Za-z0-9_.-]*`.
fn check_name(what: &str, s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 253
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    if !ok {
        bail!("{what} {s:?} may only contain letters, digits, '_', '.', '-' and must start with a letter or digit");
    }
    Ok(())
}

pub fn validate_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if !ok {
        bail!(
            "id {id:?} must be 1-64 chars of a-z, 0-9, '-' or '_', starting with a letter or digit"
        );
    }
    Ok(())
}

fn check_host(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 255
        && !s.starts_with('-')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']' | '%')
        });
    if !ok {
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("host must not contain whitespace or control characters");
        }
        bail!("host {s:?} is not a valid host name or address");
    }
    Ok(())
}

fn check_user(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if !ok {
        if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("user must not contain whitespace or control characters");
        }
        bail!("user {s:?} may only contain letters, digits, '.', '-', '_'");
    }
    Ok(())
}

fn check_jump(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '.' | '-' | '_' | ':' | '@' | '[' | ']' | '%' | ',')
        });
    if !ok {
        bail!(
            "jump host {s:?} must look like [user@]host[:port] (comma separated for several hops)"
        );
    }
    Ok(())
}

/// Expand a leading `~/` using `home`. `~user` forms are rejected.
pub fn expand_tilde(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    if raw == "~" || raw.starts_with("~/") {
        let h = home.ok_or_else(|| anyhow!("cannot expand '~': no home directory"))?;
        let rest = raw.trim_start_matches('~').trim_start_matches('/');
        return Ok(if rest.is_empty() {
            h.to_path_buf()
        } else {
            h.join(rest)
        });
    }
    if raw.starts_with('~') {
        bail!("identity {raw:?}: '~user' expansion is not supported, use an absolute path");
    }
    Ok(PathBuf::from(raw))
}

/// Resolve and check an SSH identity file path: must end up absolute.
pub fn resolve_identity(raw: &str, home: Option<&Path>) -> Result<PathBuf> {
    check_text("identity", raw)?;
    let p = expand_tilde(raw, home)?;
    if !p.is_absolute() {
        bail!("identity path {raw:?} must be absolute (or start with ~/)");
    }
    Ok(p)
}

fn check_env_name(s: &str) -> Result<()> {
    check_env_name_chars(s)?;
    if s == REQ_ENV {
        bail!("env name {REQ_ENV} is reserved");
    }
    Ok(())
}

fn check_env_name_chars(s: &str) -> Result<()> {
    let ok = !s.is_empty()
        && s.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        bail!("env name {s:?} must match [A-Za-z_][A-Za-z0-9_]*");
    }
    Ok(())
}

// ------------------------------------------------------------- connection

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Ssh,
    Docker,
    Sail,
    Kubectl,
    Vapor,
    Cloud,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Ssh => "ssh",
            Kind::Docker => "docker",
            Kind::Sail => "sail",
            Kind::Kubectl => "kubectl",
            Kind::Vapor => "vapor",
            Kind::Cloud => "cloud",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        Ok(match s {
            "ssh" => Kind::Ssh,
            "docker" => Kind::Docker,
            "sail" => Kind::Sail,
            "kubectl" | "k8s" => Kind::Kubectl,
            "vapor" => Kind::Vapor,
            "cloud" => Kind::Cloud,
            other => bail!(
                "unknown connection kind {other:?} (ssh, docker, sail, kubectl, vapor, cloud)"
            ),
        })
    }
}

/// One saved target. Holds no secret values: SSH uses the agent / an identity
/// *path*, `env_names` lists variable names only.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Absolute path to a private key (ssh). `~/` is expanded when saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump: Option<String>,
    /// docker/sail: `docker` (default, also OrbStack) or `podman`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<Engine>,
    /// docker: container name; kubectl: container within the pod.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// sail: compose service (default `laravel.test`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// vapor/cloud: CLI binary override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    /// vapor/cloud: environment name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// App directory on the target (sail: the project dir on this machine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// PHP binary on the target (default `php`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_version: Option<String>,
    /// Names (never values) of extra variables to forward (docker/sail only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    /// Where this came from, e.g. `forge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

fn opt<'a>(v: &'a Option<String>, what: &str) -> Result<&'a str> {
    v.as_deref().ok_or_else(|| anyhow!("{what} is required"))
}

impl Connection {
    pub fn validate(&self) -> Result<()> {
        validate_id(&self.id)?;
        check_text("label", &self.label)?;
        if self.label.len() > 200 {
            bail!("label is too long");
        }
        if let Some(h) = &self.host {
            check_host(h)?;
        }
        if let Some(u) = &self.user {
            check_user(u)?;
        }
        if self.port == Some(0) {
            bail!("port must be between 1 and 65535");
        }
        if let Some(i) = &self.identity {
            // Home is not known here; `~/` is acceptable and expanded on use.
            check_text("identity", i)?;
            if !(i.starts_with("~/") || Path::new(i).is_absolute()) {
                bail!("identity path {i:?} must be absolute (or start with ~/)");
            }
        }
        if let Some(j) = &self.jump {
            check_jump(j)?;
        }
        for (what, v) in [
            ("container", &self.container),
            ("service", &self.service),
            ("pod", &self.pod),
            ("namespace", &self.namespace),
            ("environment", &self.environment),
        ] {
            if let Some(v) = v {
                check_name(what, v)?;
            }
        }
        if let Some(c) = &self.cli {
            check_text("cli", c)?;
        }
        if let Some(p) = &self.path {
            check_text("path", p)?;
            if p.contains('\0') {
                bail!("path must not contain NUL");
            }
            if self.kind != Kind::Sail && !p.starts_with('/') {
                bail!("path {p:?} must be an absolute path on the target");
            }
        }
        if let Some(p) = &self.php {
            check_text("php", p)?;
        }
        if let Some(v) = &self.php_version {
            if v.is_empty() || !v.chars().all(|c| c.is_ascii_digit() || c == '.') {
                bail!("php_version {v:?} must look like 8.3 or 8.3.1");
            }
        }
        for n in &self.env_names {
            check_env_name(n)?;
        }
        if self.engine.is_some() && !matches!(self.kind, Kind::Docker | Kind::Sail) {
            bail!("engine only applies to docker and sail connections");
        }
        match self.kind {
            Kind::Ssh => {
                opt(&self.host, "host")?;
            }
            Kind::Docker => {
                opt(&self.container, "container")?;
            }
            Kind::Sail => {
                opt(&self.path, "path (the Sail project directory)")?;
            }
            Kind::Kubectl => {
                opt(&self.pod, "pod")?;
            }
            Kind::Vapor | Kind::Cloud => {
                opt(&self.environment, "environment")?;
            }
        }
        Ok(())
    }

    /// Auto-evaluate (run on every keystroke) is refused for anything that is
    /// not a local container: ssh, kubectl, Vapor and Cloud reach real hosts.
    pub fn allows_auto_eval(&self) -> bool {
        matches!(self.kind, Kind::Docker | Kind::Sail)
    }

    fn php_bin(&self) -> String {
        self.php.clone().unwrap_or_else(|| "php".to_string())
    }

    /// Build the transport for this connection. `home` is used for `~/` in
    /// identity paths.
    pub fn transport(&self, home: Option<&Path>) -> Result<Box<dyn Transport>> {
        self.validate()?;
        Ok(match self.kind {
            Kind::Ssh => Box::new(Ssh {
                host: self.host.clone().unwrap_or_default(),
                user: self.user.clone(),
                port: self.port,
                identity: match &self.identity {
                    Some(i) => Some(resolve_identity(i, home)?),
                    None => None,
                },
                jump: self.jump.clone(),
                dir: self.path.clone(),
                php: self.php_bin(),
            }),
            Kind::Docker => Box::new(Docker {
                engine: self.engine.unwrap_or_default(),
                container: self.container.clone().unwrap_or_default(),
                dir: self.path.clone(),
                php: self.php_bin(),
                env_names: self.env_names.clone(),
            }),
            Kind::Sail => Box::new(Sail {
                engine: self.engine.unwrap_or_default(),
                project: self.path.clone().map(PathBuf::from).unwrap_or_default(),
                service: self
                    .service
                    .clone()
                    .unwrap_or_else(|| SAIL_DEFAULT_SERVICE.to_string()),
                php: self.php_bin(),
                env_names: self.env_names.clone(),
            }),
            Kind::Kubectl => Box::new(Kubectl {
                pod: self.pod.clone().unwrap_or_default(),
                namespace: self.namespace.clone(),
                container: self.container.clone(),
                dir: self.path.clone(),
                php: self.php_bin(),
            }),
            Kind::Vapor | Kind::Cloud => Box::new(Delegate {
                kind: self.kind,
                cli: self.cli.clone(),
                environment: self.environment.clone().unwrap_or_default(),
            }),
        })
    }
}

// ------------------------------------------------------------- transports

/// `ssh` through the system client and agent.
#[derive(Debug, Clone)]
pub struct Ssh {
    pub host: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// Must be absolute.
    pub identity: Option<PathBuf>,
    pub jump: Option<String>,
    pub dir: Option<String>,
    pub php: String,
}

impl Transport for Ssh {
    fn remote_cwd(&self) -> Option<String> {
        self.dir.clone()
    }

    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn> {
        let mut argv = self.client()?;
        argv.push(tagged(&remote_command(
            self.dir.as_deref(),
            req_b64,
            &self.php,
            php_args,
        )?));
        Ok(Spawn {
            argv,
            env: vec![],
            cwd: None,
            stdin_script: true,
        })
    }

    fn program(&self, env: &[(&str, String)], program: &[String]) -> Result<Spawn> {
        let mut argv = self.client()?;
        argv.push(tagged(&program_command(self.dir.as_deref(), env, program)?));
        Ok(piped(argv, vec![], None))
    }
}

impl Ssh {
    /// `ssh <options> -- [user@]host`, ready for the command string.
    fn client(&self) -> Result<Vec<String>> {
        check_host(&self.host)?;
        if let Some(u) = &self.user {
            check_user(u)?;
        }
        if let Some(j) = &self.jump {
            check_jump(j)?;
        }
        let mut argv: Vec<String> = ["ssh", "-T"].iter().map(|s| s.to_string()).collect();
        for o in [
            "BatchMode=yes",
            "ConnectTimeout=10",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
        ] {
            argv.push("-o".into());
            argv.push(o.into());
        }
        if let Some(i) = &self.identity {
            if !i.is_absolute() {
                bail!("ssh identity path must be absolute");
            }
            let i = i
                .to_str()
                .ok_or_else(|| anyhow!("identity path is not UTF-8"))?;
            check_text("identity", i)?;
            argv.push("-o".into());
            argv.push("IdentitiesOnly=yes".into());
            argv.push("-i".into());
            argv.push(i.to_string());
        }
        if let Some(p) = self.port {
            if p == 0 {
                bail!("port must be between 1 and 65535");
            }
            argv.push("-p".into());
            argv.push(p.to_string());
        }
        if let Some(j) = &self.jump {
            argv.push("-J".into());
            argv.push(j.clone());
        }
        argv.push("--".into());
        argv.push(match &self.user {
            Some(u) => format!("{u}@{}", self.host),
            None => self.host.clone(),
        });
        Ok(argv)
    }
}

fn env_forward(names: &[String]) -> (Vec<String>, Vec<(String, String)>) {
    // `-e NAME` makes docker read the value from its own environment, so the
    // value never appears in argv.
    let mut args = Vec::new();
    let mut env = Vec::new();
    for n in names {
        if let Ok(v) = std::env::var(n) {
            args.push("-e".to_string());
            args.push(n.clone());
            env.push((n.clone(), v));
        }
    }
    (args, env)
}

/// Tags one run's processes inside a container. Must be the last option before
/// the container (or service) name: [`reap`] reads the command line that way.
const RUN_ENV: &str = "PADDOCK_TINKER_RUN=";

fn mark(argv: &mut Vec<String>) {
    argv.push("-e".into());
    argv.push(format!("{RUN_ENV}{}", super::request::new_nonce()));
}

/// Names one ssh run on the remote command line. The shell stays alive as the
/// parent (`exit $?`), so the name stays findable while the program runs.
const SSH_TAG: &str = "paddock-run-";

fn tagged(command: &str) -> String {
    format!(
        "sh -c {} {SSH_TAG}{}",
        shell_quote(&format!("{command}; exit $?")),
        super::request::new_nonce()
    )
}

/// Killing the local `ssh` or `docker exec` leaves the program running on the
/// other side. This is the command that kills what one run started there.
pub(super) fn reap(argv: &[String]) -> Option<Vec<String>> {
    if argv.first().map(String::as_str) == Some("ssh") {
        return reap_ssh(argv);
    }
    const KILL: &str = r#"for e in /proc/[0-9]*/environ; do grep -qa "$1" "$e" 2>/dev/null && { p=${e%/environ}; kill -9 "${p#/proc/}" 2>/dev/null; }; done; true"#;
    if !matches!(argv.first().map(String::as_str), Some("docker" | "podman")) {
        return None;
    }
    let i = argv.iter().position(|a| a.starts_with(RUN_ENV))?;
    let mut out = argv[..i.checked_sub(1)?].to_vec();
    out.push(argv.get(i + 1)?.clone());
    out.extend(["sh", "-c", KILL, "sh", &argv[i]].map(String::from));
    Some(out)
}

/// Kill the process group of the tagged shell. `/proc` covers hosts without
/// `pgrep`; `ps` covers ones without `/proc`.
const SSH_KILL: &str = r#"for p in $(pgrep -f "$1" 2>/dev/null || grep -l "$1" /proc/[0-9]*/cmdline 2>/dev/null | cut -d/ -f3); do g=$(ps -o pgid= -p "$p" 2>/dev/null || cut -d" " -f5 "/proc/$p/stat" 2>/dev/null); g=$(echo $g); [ -n "$g" ] && kill -9 "-$g" 2>/dev/null; kill -9 "$p" 2>/dev/null; done; true"#;

fn reap_ssh(argv: &[String]) -> Option<Vec<String>> {
    let (command, client) = argv.split_last()?;
    let (_, nonce) = command.rsplit_once(SSH_TAG)?;
    if nonce.is_empty() || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // `abc[d]` matches the run's `abcd` but not this command's own text.
    let (head, last) = nonce.split_at(nonce.len() - 1);
    let mut out = client.to_vec();
    out.push(format!(
        "sh -c {} sh {}",
        shell_quote(SSH_KILL),
        shell_quote(&format!("{SSH_TAG}{head}[{last}]"))
    ));
    Some(out)
}

/// `docker|podman exec -i [-w dir] container php …`
#[derive(Debug, Clone)]
pub struct Docker {
    pub engine: Engine,
    pub container: String,
    pub dir: Option<String>,
    pub php: String,
    pub env_names: Vec<String>,
}

impl Transport for Docker {
    fn remote_cwd(&self) -> Option<String> {
        self.dir.clone()
    }

    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn> {
        check_name("container", &self.container)?;
        if !is_b64(req_b64) {
            bail!("request is not base64");
        }
        let mut argv: Vec<String> = [self.engine.as_str(), "exec", "-i"]
            .map(String::from)
            .to_vec();
        if let Some(d) = &self.dir {
            check_text("path", d)?;
            argv.push("-w".into());
            argv.push(d.clone());
        }
        argv.push("-e".into());
        argv.push(format!("{REQ_ENV}={req_b64}"));
        let (extra, env) = env_forward(&self.env_names);
        argv.extend(extra);
        mark(&mut argv);
        argv.push(self.container.clone());
        argv.push(self.php.clone());
        argv.extend(php_args.iter().cloned());
        Ok(Spawn {
            argv,
            env,
            cwd: None,
            stdin_script: true,
        })
    }

    fn program(&self, env: &[(&str, String)], program: &[String]) -> Result<Spawn> {
        check_name("container", &self.container)?;
        let mut argv: Vec<String> = [self.engine.as_str(), "exec", "-i"]
            .map(String::from)
            .to_vec();
        if let Some(d) = &self.dir {
            check_text("path", d)?;
            argv.extend(["-w".into(), d.clone()]);
        }
        docker_env(&mut argv, env)?;
        let (extra, forwarded) = env_forward(&self.env_names);
        argv.extend(extra);
        mark(&mut argv);
        argv.push(self.container.clone());
        argv.extend_from_slice(program);
        Ok(piped(argv, forwarded, None))
    }
}

/// Walk up from `start` to the nearest directory holding a compose file.
pub fn detect_compose_dir(start: &Path) -> Option<PathBuf> {
    const NAMES: [&str; 4] = [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ];
    start
        .ancestors()
        .find(|d| NAMES.iter().any(|n| d.join(n).is_file()))
        .map(Path::to_path_buf)
}

/// Laravel Sail: `docker|podman compose exec -T -w /var/www/html <service> php …`
#[derive(Debug, Clone)]
pub struct Sail {
    pub engine: Engine,
    pub project: PathBuf,
    pub service: String,
    pub php: String,
    pub env_names: Vec<String>,
}

impl Transport for Sail {
    fn remote_cwd(&self) -> Option<String> {
        Some(SAIL_WORKDIR.to_string())
    }

    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn> {
        check_name("service", &self.service)?;
        if !is_b64(req_b64) {
            bail!("request is not base64");
        }
        let cwd = detect_compose_dir(&self.project).unwrap_or_else(|| self.project.clone());
        let engine = self.engine.as_str();
        let mut argv: Vec<String> = [engine, "compose", "exec", "-T", "-w", SAIL_WORKDIR]
            .map(String::from)
            .to_vec();
        argv.push("-e".into());
        argv.push(format!("{REQ_ENV}={req_b64}"));
        let (extra, env) = env_forward(&self.env_names);
        argv.extend(extra);
        mark(&mut argv);
        argv.push(self.service.clone());
        argv.push(self.php.clone());
        argv.extend(php_args.iter().cloned());
        Ok(Spawn {
            argv,
            env,
            cwd: Some(cwd),
            stdin_script: true,
        })
    }

    fn program(&self, env: &[(&str, String)], program: &[String]) -> Result<Spawn> {
        check_name("service", &self.service)?;
        let cwd = detect_compose_dir(&self.project).unwrap_or_else(|| self.project.clone());
        let engine = self.engine.as_str();
        let mut argv: Vec<String> = [engine, "compose", "exec", "-T", "-w", SAIL_WORKDIR]
            .map(String::from)
            .to_vec();
        docker_env(&mut argv, env)?;
        let (extra, forwarded) = env_forward(&self.env_names);
        argv.extend(extra);
        mark(&mut argv);
        argv.push(self.service.clone());
        argv.extend_from_slice(program);
        Ok(piped(argv, forwarded, Some(cwd)))
    }
}

/// `kubectl exec -i [-n ns] pod [-c c] -- …`
#[derive(Debug, Clone)]
pub struct Kubectl {
    pub pod: String,
    pub namespace: Option<String>,
    pub container: Option<String>,
    pub dir: Option<String>,
    pub php: String,
}

impl Transport for Kubectl {
    fn remote_cwd(&self) -> Option<String> {
        self.dir.clone()
    }

    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn> {
        let mut argv = self.client()?;
        match &self.dir {
            // A directory needs a shell for `cd`.
            Some(d) => {
                argv.push("sh".into());
                argv.push("-c".into());
                argv.push(remote_command(Some(d), req_b64, &self.php, php_args)?);
            }
            None => {
                if !is_b64(req_b64) {
                    bail!("request is not base64");
                }
                argv.push("env".into());
                argv.push(format!("{REQ_ENV}={req_b64}"));
                argv.push(self.php.clone());
                argv.extend(php_args.iter().cloned());
            }
        }
        Ok(Spawn {
            argv,
            env: vec![],
            cwd: None,
            stdin_script: true,
        })
    }

    fn program(&self, env: &[(&str, String)], program: &[String]) -> Result<Spawn> {
        let mut argv = self.client()?;
        let command = program_command(self.dir.as_deref(), env, program)?;
        argv.extend(["sh".into(), "-c".into(), command]);
        Ok(piped(argv, vec![], None))
    }
}

impl Kubectl {
    /// `kubectl exec -i [-n ns] pod [-c c] --`
    fn client(&self) -> Result<Vec<String>> {
        check_name("pod", &self.pod)?;
        let mut argv: Vec<String> = ["kubectl", "exec", "-i"].map(String::from).to_vec();
        if let Some(n) = &self.namespace {
            check_name("namespace", n)?;
            argv.push("-n".into());
            argv.push(n.clone());
        }
        argv.push(self.pod.clone());
        if let Some(c) = &self.container {
            check_name("container", c)?;
            argv.push("-c".into());
            argv.push(c.clone());
        }
        argv.push("--".into());
        Ok(argv)
    }
}

/// Vapor / Laravel Cloud: delegate to the vendor CLI's tinker, piping the
/// runner into it. The request travels in the spawned CLI's environment; the
/// CLI decides whether that reaches the remote side (unverified, see docs).
#[derive(Debug, Clone)]
pub struct Delegate {
    pub kind: Kind,
    pub cli: Option<String>,
    pub environment: String,
}

impl Delegate {
    fn install_hint(&self) -> &'static str {
        match self.kind {
            Kind::Vapor => "the Laravel Vapor CLI is not installed: run `composer global require laravel/vapor-cli` and put Composer's global bin directory on PATH",
            _ => "the Laravel Cloud CLI is not installed: run `composer global require laravel/cloud-cli` (see the Laravel Cloud docs) and put Composer's global bin directory on PATH",
        }
    }
}

pub fn find_on_path(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

impl Transport for Delegate {
    fn spawn_plan(&self, req_b64: &str, _php_args: &[String]) -> Result<Spawn> {
        check_name("environment", &self.environment)?;
        if !is_b64(req_b64) {
            bail!("request is not base64");
        }
        let default = if self.kind == Kind::Vapor {
            "vapor"
        } else {
            "cloud"
        };
        let cli = self.cli.clone().unwrap_or_else(|| default.to_string());
        if find_on_path(&cli).is_none() {
            bail!("{}", self.install_hint());
        }
        Ok(Spawn {
            argv: vec![cli, "tinker".into(), self.environment.clone()],
            env: vec![(REQ_ENV.into(), req_b64.into())],
            cwd: None,
            stdin_script: true,
        })
    }
}

// ------------------------------------------------------------------ store

#[derive(Debug, Default, Serialize, Deserialize)]
struct StoreFile {
    #[serde(default, rename = "connection")]
    connections: Vec<Connection>,
}

/// `~/.paddock/tinker/connections.toml`
pub struct ConnStore {
    path: PathBuf,
}

pub fn tinker_dir(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("tinker"))
}

impl ConnStore {
    pub fn open(home: Option<&str>) -> Result<Self> {
        Ok(Self {
            path: tinker_dir(home)?.join("connections.toml"),
        })
    }
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn list(&self) -> Result<Vec<Connection>> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(toml::from_str::<StoreFile>(&s)
                .with_context(|| format!("parsing {}", self.path.display()))?
                .connections),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(e).with_context(|| format!("reading {}", self.path.display())),
        }
    }

    pub fn get(&self, id: &str) -> Result<Option<Connection>> {
        Ok(self.list()?.into_iter().find(|c| c.id == id))
    }

    fn save(&self, list: Vec<Connection>) -> Result<()> {
        let body = toml::to_string_pretty(&StoreFile { connections: list })?;
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("toml.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(body.as_bytes())?;
        }
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    /// Insert; errors on a duplicate id unless `replace`.
    pub fn add(&self, c: Connection, replace: bool) -> Result<()> {
        c.validate()?;
        let mut list = self.list()?;
        match list.iter().position(|x| x.id == c.id) {
            Some(_) if !replace => bail!("connection {:?} already exists (use --replace)", c.id),
            Some(i) => list[i] = c,
            None => list.push(c),
        }
        self.save(list)
    }

    pub fn remove(&self, id: &str) -> Result<bool> {
        let mut list = self.list()?;
        let before = list.len();
        list.retain(|c| c.id != id);
        if list.len() == before {
            return Ok(false);
        }
        self.save(list)?;
        Ok(true)
    }

    /// Write many at once (forge import).
    pub fn upsert_all(&self, items: Vec<Connection>) -> Result<()> {
        let mut list = self.list()?;
        for c in items {
            c.validate()?;
            match list.iter().position(|x| x.id == c.id) {
                Some(i) => list[i] = c,
                None => list.push(c),
            }
        }
        self.save(list)
    }
}

// ----------------------------------------------------------- running plans

#[derive(Debug)]
pub struct RunOutput {
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn kill_group(_pid: u32) {}

/// Execute a planned spawn, feeding `stdin` (the runner script) when the plan
/// asks for it. Never includes argv in error text.
pub fn run_plan(plan: &Spawn, stdin: &[u8], timeout: Duration) -> Result<RunOutput> {
    let (prog, args) = plan
        .argv
        .split_first()
        .ok_or_else(|| anyhow!("empty command"))?;
    let mut cmd = crate::containers::command(prog);
    cmd.args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if plan.stdin_script {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    for (k, v) in &plan.env {
        cmd.env(k, v);
    }
    if let Some(c) = &plan.cwd {
        cmd.current_dir(c);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // so a timeout can take the whole tree down
    }
    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("`{prog}` was not found on PATH (or the working directory does not exist)")
        } else {
            anyhow!("could not start `{prog}`: {e}")
        }
    })?;
    let stdin_thread = child.stdin.take().map(|mut si| {
        let data = stdin.to_vec();
        std::thread::spawn(move || {
            let _ = si.write_all(&data);
        })
    });
    let mut so = child.stdout.take().unwrap();
    let mut se = child.stderr.take().unwrap();
    let (tx_o, rx_o) = std::sync::mpsc::channel();
    let (tx_e, rx_e) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        let _ = tx_o.send(b);
    });
    std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        let _ = tx_e.send(b);
    });
    let start = Instant::now();
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s.code();
        }
        if start.elapsed() > timeout {
            timed_out = true;
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // After a kill a grandchild may still hold the pipes: wait only briefly.
    let grace = if timed_out {
        Duration::from_secs(1)
    } else {
        Duration::from_secs(30)
    };
    if let Some(t) = stdin_thread.filter(|_| !timed_out) {
        let _ = t.join();
    }
    let stdout =
        String::from_utf8_lossy(&rx_o.recv_timeout(grace).unwrap_or_default()).into_owned();
    let stderr =
        String::from_utf8_lossy(&rx_e.recv_timeout(grace).unwrap_or_default()).into_owned();
    Ok(RunOutput {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

// -------------------------------------------------------------------- test

// The probe is a fixed script of ours; its single `eval` runs the fixed
// request `return 6*7;` to prove the request env var and PHP both work.
const PROBE_SCRIPT: &str = r#"<?php
$req = json_decode((string) base64_decode((string) getenv('PADDOCK_TINKER_REQ')), true);
$files = [];
foreach (['artisan', 'bootstrap/app.php', 'wp-load.php', 'vendor/autoload.php'] as $f) {
    $files[$f] = file_exists($f);
}
$out = ['php' => PHP_VERSION, 'sapi' => PHP_SAPI, 'cwd' => getcwd(), 'files' => $files, 'eval' => null];
if (is_array($req) && isset($req['code'])) {
    $out['eval'] = eval($req['code']);
}
echo 'PADDOCK_PROBE ', json_encode($out), "\n";
"#;

/// The fixed request the probe evaluates (`6*7`, expecting 42).
pub const PROBE_REQUEST_JSON: &str = r#"{"v":1,"code":"return 6*7;"}"#;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TestReport {
    pub ok: bool,
    pub php_version: Option<String>,
    /// `None` when the connection has no `path`.
    pub dir_exists: Option<bool>,
    pub framework: Option<String>,
    pub files: BTreeMap<String, bool>,
    pub eval_ok: bool,
    pub ms: u64,
    pub error: Option<String>,
}

fn detect_framework(files: &BTreeMap<String, bool>) -> Option<String> {
    let has = |k: &str| files.get(k).copied().unwrap_or(false);
    if has("artisan") {
        Some("laravel".into())
    } else if has("wp-load.php") {
        Some("wordpress".into())
    } else if has("vendor/autoload.php") {
        Some("composer".into())
    } else {
        None
    }
}

/// Parse the probe's stdout (tolerating MOTD noise before it).
pub fn parse_probe(stdout: &str, has_path: bool) -> Result<TestReport> {
    let line = stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("PADDOCK_PROBE "))
        .ok_or_else(|| anyhow!("the probe produced no result (is PHP installed there?)"))?;
    let v: serde_json::Value = serde_json::from_str(line).context("bad probe output")?;
    let files: BTreeMap<String, bool> = v["files"]
        .as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false)))
                .collect()
        })
        .unwrap_or_default();
    Ok(TestReport {
        ok: true,
        php_version: v["php"].as_str().map(str::to_string),
        dir_exists: has_path.then_some(true),
        framework: detect_framework(&files),
        files,
        eval_ok: v["eval"].as_i64() == Some(42),
        ms: 0,
        error: None,
    })
}

/// Trim and bound stderr for display.
fn short(s: &str) -> String {
    let t = s.trim();
    let mut out: String = t.chars().take(1500).collect();
    if t.chars().count() > 1500 {
        out.push_str("...");
    }
    out
}

/// Run the probe through the connection's own transport.
pub fn test_connection(c: &Connection, home: Option<&Path>, timeout: Duration) -> TestReport {
    test_connection_with(c, home, timeout, |_| {})
}

/// [`test_connection`] with a hook to adjust the planned spawn (tests use it to
/// point at shim executables).
pub fn test_connection_with(
    c: &Connection,
    home: Option<&Path>,
    timeout: Duration,
    tweak: impl FnOnce(&mut Spawn),
) -> TestReport {
    use base64_lite::encode;
    let start = Instant::now();
    let mut report = TestReport::default();
    let result = (|| -> Result<RunOutput> {
        let mut plan = c
            .transport(home)?
            .spawn_plan(&encode(PROBE_REQUEST_JSON.as_bytes()), &default_php_args())?;
        tweak(&mut plan);
        run_plan(&plan, PROBE_SCRIPT.as_bytes(), timeout)
    })();
    report.ms = start.elapsed().as_millis() as u64;
    match result {
        Err(e) => report.error = Some(format!("{e:#}")),
        Ok(out) if out.timed_out => {
            report.error = Some(format!("timed out after {}s", timeout.as_secs()))
        }
        Ok(out) if out.status != Some(0) => {
            let err = short(&out.stderr);
            // bash says "No such file or directory", dash (Ubuntu's sh) "can't cd to".
            let low = err.to_lowercase();
            if c.path.is_some() && (low.contains("no such file") || low.contains("can't cd to")) {
                report.dir_exists = Some(false);
            }
            report.error = Some(if err.is_empty() {
                format!("exited with status {:?}", out.status)
            } else {
                err
            });
        }
        Ok(out) => match parse_probe(&out.stdout, c.path.is_some()) {
            Ok(mut r) => {
                r.ms = report.ms;
                if !r.eval_ok {
                    r.ok = false;
                    r.error = Some("the eval probe did not return the expected value".into());
                }
                report = r;
            }
            Err(e) => report.error = Some(format!("{e:#}")),
        },
    }
    report
}

/// Minimal base64 encoder (core has no base64 dependency).
pub mod base64_lite {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    pub fn encode(data: &[u8]) -> String {
        let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
        for ch in data.chunks(3) {
            let n = (ch[0] as u32) << 16
                | (*ch.get(1).unwrap_or(&0) as u32) << 8
                | *ch.get(2).unwrap_or(&0) as u32;
            out.push(T[(n >> 18) as usize & 63] as char);
            out.push(T[(n >> 12) as usize & 63] as char);
            out.push(if ch.len() > 1 {
                T[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if ch.len() > 2 {
                T[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }
}

// ---------------------------------------------------------------- secrets

/// Where secrets live. Implementations never log values.
pub trait SecretStore {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
}

fn check_secret_key(k: &str) -> Result<()> {
    if k.is_empty()
        || !k
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        bail!("bad secret key");
    }
    Ok(())
}

/// Tokens are written through `security -i` stdin, so keep them to a charset
/// that needs no quoting there (JWT/base64url/hex all fit).
pub fn check_token(t: &str) -> Result<()> {
    let ok = t.len() >= 8
        && t.len() <= 8192
        && t.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '~' | '+' | '/' | '=')
        });
    if !ok {
        bail!("that does not look like an API token (expected 8+ characters of letters, digits and . _ - ~ + / =)");
    }
    Ok(())
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemorySecretStore(Mutex<BTreeMap<String, String>>);

impl SecretStore for MemorySecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.0.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

/// A 0600 file per key under a directory (non-macOS fallback).
pub struct FileSecretStore {
    pub dir: PathBuf,
}

impl SecretStore for FileSecretStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        check_secret_key(key)?;
        match std::fs::read_to_string(self.dir.join(key)) {
            Ok(s) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        check_secret_key(key)?;
        std::fs::create_dir_all(&self.dir)?;
        let p = self.dir.join(key);
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&p)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(value.as_bytes())?;
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        check_secret_key(key)?;
        match std::fs::remove_file(self.dir.join(key)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

/// macOS login keychain through `security`. The token is never put in argv:
/// writes go through `security -i` (commands on stdin).
pub struct MacKeychain {
    pub service: String,
}

impl MacKeychain {
    fn account(key: &str) -> Result<String> {
        check_secret_key(key)?;
        Ok(key.to_string())
    }
}

impl SecretStore for MacKeychain {
    fn get(&self, key: &str) -> Result<Option<String>> {
        let acct = Self::account(key)?;
        let out = Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                &self.service,
                "-a",
                &acct,
                "-w",
            ])
            .stdin(Stdio::null())
            .output()
            .context("running `security`")?;
        if !out.status.success() {
            return Ok(None); // not found (exit 44) or locked/denied
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Ok(Some(s).filter(|s| !s.is_empty()))
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        let acct = Self::account(key)?;
        check_token(value)?;
        check_name("service", self.service.trim_start_matches('-'))?;
        let mut child = Command::new("security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("running `security`")?;
        let script = format!(
            "add-generic-password -U -s {} -a {} -w {}\n",
            self.service, acct, value
        );
        child.stdin.take().unwrap().write_all(script.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!(
                "the macOS keychain refused the token (security exited {:?})",
                out.status.code()
            );
        }
        // `security -i` exits 0 even when a command failed: read it back.
        if self.get(key)?.as_deref() != Some(value) {
            bail!("the macOS keychain did not store the token (is the login keychain locked?)");
        }
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        let acct = Self::account(key)?;
        // Exit 44 (not found) is fine.
        Command::new("security")
            .args(["delete-generic-password", "-s", &self.service, "-a", &acct])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .context("running `security`")?;
        Ok(())
    }
}

pub const FORGE_SERVICE: &str = "paddock-forge";
pub const FORGE_KEY: &str = "forge-token";

/// The OS keychain on macOS; elsewhere a 0600 file under `~/.paddock/tinker/`.
pub fn default_secret_store(home: Option<&str>) -> Result<Box<dyn SecretStore>> {
    #[cfg(target_os = "macos")]
    {
        let _ = home;
        Ok(Box::new(MacKeychain {
            service: FORGE_SERVICE.into(),
        }))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(Box::new(FileSecretStore {
            dir: tinker_dir(home)?,
        }))
    }
}

// ------------------------------------------------------------------ forge

pub const DEFAULT_FORGE_API: &str = "https://forge.laravel.com/api/v1";

/// `PADDOCK_FORGE_API` override (tests), else the real API.
pub fn forge_api_base() -> String {
    std::env::var("PADDOCK_FORGE_API")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_FORGE_API.to_string())
}

fn redact(s: &str, token: &str) -> String {
    if token.is_empty() {
        s.to_string()
    } else {
        s.replace(token, "[token]")
    }
}

/// GET a Forge API path. The bearer header goes to curl on stdin (`-H @-`), so
/// the token never appears in argv.
pub fn forge_get(base: &str, path: &str, token: &str) -> Result<serde_json::Value> {
    check_token(token)?;
    let local = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|p| base.starts_with(p));
    if !(base.starts_with("https://") || local) {
        bail!("the Forge API base URL must be https (http is allowed only for localhost)");
    }
    if base.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("bad Forge API base URL");
    }
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "--max-time",
            "30",
            "-A",
            "paddock-tinker",
            "-H",
            "@-",
            &url,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("`curl` is required for the Forge import but was not found on PATH")
            } else {
                anyhow!("could not start curl: {e}")
            }
        })?;
    let hdr = format!("Authorization: Bearer {token}\nAccept: application/json\n");
    child.stdin.take().unwrap().write_all(hdr.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let err = redact(&String::from_utf8_lossy(&out.stderr), token);
        let hint = if err.contains("401") || err.contains("403") {
            " (is the Forge token valid? set a new one with `paddock tinker conn forge-token set`)"
        } else {
            ""
        };
        bail!("Forge API request failed: {}{hint}", short(&err));
    }
    serde_json::from_slice(&out.stdout).context("the Forge API returned something that is not JSON")
}

fn truthy(v: &serde_json::Value) -> bool {
    v.as_bool().unwrap_or(false) || v.as_i64() == Some(1)
}

/// Map one Forge site on one server to an ssh connection.
pub fn forge_site_to_connection(
    server: &serde_json::Value,
    site: &serde_json::Value,
) -> Option<Connection> {
    let sid = server["id"].as_i64()?;
    let wid = site["id"].as_i64()?;
    let ip = server["ip_address"].as_str().filter(|s| !s.is_empty())?;
    let domain = site["name"].as_str()?;
    if domain == "default"
        || domain.starts_with('-')
        || !domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return None;
    }
    let user = site["username"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("forge");
    let zdd = truthy(&site["zero_downtime_deployments"])
        || site["deployment_strategy"].as_str() == Some("zero_downtime");
    let path = if zdd {
        format!("/home/{user}/{domain}/current")
    } else {
        format!("/home/{user}/{domain}")
    };
    let sname = server["name"].as_str().unwrap_or("server");
    let port = server["ssh_port"]
        .as_u64()
        .filter(|p| *p != 22 && *p > 0 && *p <= 65535);
    let c = Connection {
        id: format!("forge-{sid}-{wid}"),
        label: format!("{domain} ({sname})"),
        kind: Kind::Ssh,
        host: Some(ip.to_string()),
        user: Some(user.to_string()),
        port: port.map(|p| p as u16),
        path: Some(path),
        source: Some("forge".into()),
        ..Default::default()
    };
    c.validate().ok()?; // skip anything Forge sends that we would not accept
    Some(c)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportAction {
    New,
    Update,
    Unchanged,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportItem {
    pub action: ImportAction,
    pub connection: Connection,
}

/// Decide new/update/unchanged against what is stored. Updates keep the
/// user's own `identity`, `jump`, `php`, `php_version`, `env_names`.
pub fn plan_import(found: Vec<Connection>, existing: &[Connection]) -> Vec<ImportItem> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for mut c in found {
        if !seen.insert(c.id.clone()) {
            continue;
        }
        match existing.iter().find(|e| e.id == c.id) {
            None => out.push(ImportItem {
                action: ImportAction::New,
                connection: c,
            }),
            Some(e) => {
                c.identity = e.identity.clone();
                c.jump = e.jump.clone();
                c.php = e.php.clone();
                c.php_version = e.php_version.clone();
                c.env_names = e.env_names.clone();
                let action = if &c == e {
                    ImportAction::Unchanged
                } else {
                    ImportAction::Update
                };
                out.push(ImportItem {
                    action,
                    connection: c,
                });
            }
        }
    }
    out
}

/// Fetch every server's sites from Forge and map them to connections.
pub fn forge_fetch(base: &str, token: &str) -> Result<Vec<Connection>> {
    let servers = forge_get(base, "/servers", token)?;
    let mut out = Vec::new();
    for s in servers["servers"].as_array().cloned().unwrap_or_default() {
        let Some(id) = s["id"].as_i64() else { continue };
        if matches!(
            s["type"].as_str(),
            Some("database" | "cache" | "loadbalancer" | "meilisearch")
        ) {
            continue;
        }
        let sites = forge_get(base, &format!("/servers/{id}/sites"), token)?;
        for site in sites["sites"].as_array().cloned().unwrap_or_default() {
            out.extend(forge_site_to_connection(&s, &site));
        }
    }
    Ok(out)
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests;
