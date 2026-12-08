//! The engines a box can run on.

use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use super::{box_env, Meta, Net};
use crate::containers::{self, Engine};

const GATEWAY: &str = include_str!("gateway.py");
const MAX_EXPORT: u64 = 4 << 30;
const GATEWAY_IMAGE: &str = "python:3.13-alpine";

pub trait Backend {
    fn name(&self) -> &'static str;
    /// Refuse a network mode this engine cannot enforce from outside the guest.
    fn supports(&self, net: Net) -> Result<()>;
    /// Build and start the box from `<dir>/stage`. Returns the host port of the app.
    fn up(&self, m: &Meta, dir: &Path, ingest: Option<&(String, u16)>) -> Result<u16>;
    /// Start a stopped box. Returns the (new) host port.
    fn start(&self, m: &Meta) -> Result<u16>;
    /// The kill switch: everything of this box stops now.
    fn stop(&self, m: &Meta) -> Result<()>;
    fn remove(&self, m: &Meta) -> Result<()>;
    fn running(&self, m: &Meta) -> bool;
    /// The argv that runs `cmd` in the box. `pass` names host variables to hand
    /// to this one process; their values never appear in the argv.
    fn exec_argv(&self, m: &Meta, cmd: &[String], pass: &[String], tty: bool) -> Vec<String>;
    /// A tar of `/work` (entries under `work/`), written to `dest`.
    fn export(&self, m: &Meta, dest: &Path) -> Result<()>;
    fn logs(&self, m: &Meta, gateway: bool, lines: usize) -> Result<String>;
    /// Replace the box's database with the seed.
    fn db_load(&self, m: &Meta, seed: &Path) -> Result<()>;
}

pub fn backend(name: &str) -> Result<Box<dyn Backend>> {
    Ok(match name {
        "docker" => Box::new(Docker::new(Engine::Docker)),
        "podman" => Box::new(Docker::new(Engine::Podman)),
        "apple" => Box::new(Apple),
        other => bail!("unknown backend `{other}` (docker, podman, apple)"),
    })
}

/// The engine for a box created without `--backend`: the configured one, else
/// Docker, and Podman only when it is the only engine installed.
pub fn default_backend(configured: Option<&str>) -> &str {
    let installed = |e| containers::find(e).is_some();
    pick(
        configured,
        installed(Engine::Docker),
        installed(Engine::Podman),
    )
}

fn pick(configured: Option<&str>, docker: bool, podman: bool) -> &str {
    match configured {
        Some(name) => name,
        None if podman && !docker => "podman",
        None => "docker",
    }
}

/// Apple's `container` (a VM per box). Its `--internal` network is documented as
/// *host-only*: the guest can still reach the host, so no mode is enforceable yet.
pub struct Apple;

impl Backend for Apple {
    fn name(&self) -> &'static str {
        "apple"
    }
    fn supports(&self, net: Net) -> Result<()> {
        bail!(
            "network `{}` can't be enforced with Apple `container`: its internal network is \
             host-only, so a box could reach services on this Mac. Use --backend docker \
             (Docker or OrbStack).",
            net.as_str()
        )
    }
    fn up(&self, m: &Meta, _: &Path, _: Option<&(String, u16)>) -> Result<u16> {
        self.supports(m.net).map(|()| 0)
    }
    fn start(&self, m: &Meta) -> Result<u16> {
        self.supports(m.net).map(|()| 0)
    }
    fn stop(&self, _: &Meta) -> Result<()> {
        Ok(())
    }
    fn remove(&self, _: &Meta) -> Result<()> {
        Ok(())
    }
    fn running(&self, _: &Meta) -> bool {
        false
    }
    fn exec_argv(&self, _: &Meta, _: &[String], _: &[String], _: bool) -> Vec<String> {
        vec!["false".into()]
    }
    fn export(&self, m: &Meta, _: &Path) -> Result<()> {
        self.supports(m.net)
    }
    fn logs(&self, _: &Meta, _: bool, _: usize) -> Result<String> {
        Ok(String::new())
    }
    fn db_load(&self, m: &Meta, _: &Path) -> Result<()> {
        self.supports(m.net)
    }
}

/// Does `{{json .Mounts}}` list only what we expect? That is nothing, except for
/// a database: the anonymous volume its image declares at its data folder.
fn mounts_ok(json: &str, data: &[&str]) -> bool {
    let Ok(serde_json::Value::Array(mounts)) = serde_json::from_str(json) else {
        return false;
    };
    mounts.len() <= usize::from(!data.is_empty())
        && mounts.iter().all(|m| {
            m["Type"] == "volume"
                && m["Destination"].as_str().is_some_and(|d| data.contains(&d))
                && m["Name"]
                    .as_str()
                    .is_some_and(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}

/// Docker (or OrbStack) and Podman share a command line; `engine` says which, and
/// the few places they differ look at it.
pub struct Docker {
    pub engine: Engine,
    pub bin: String,
    /// An extra label on everything created (tests use it to clean up).
    pub label: Option<String>,
}

impl Default for Docker {
    fn default() -> Self {
        Docker::new(Engine::Docker)
    }
}

impl Docker {
    pub fn new(engine: Engine) -> Self {
        let var = match engine {
            Engine::Docker => "PADDOCK_DOCKER",
            Engine::Podman => "PADDOCK_PODMAN",
        };
        // The daemon and the app run with a short PATH.
        let found = || containers::find(engine).map(|p| p.display().to_string());
        Docker {
            engine,
            bin: crate::env::var(var)
                .or_else(found)
                .unwrap_or_else(|| engine.as_str().into()),
            label: crate::env::var("PADDOCK_BOX_LABEL"),
        }
    }
}

/// These repoint the Podman client. A box must stay on the default connection:
/// that is the one that was checked, and where `stop` has to find it.
const PODMAN_REPOINT: [&str; 3] = ["CONTAINER_HOST", "CONTAINER_CONNECTION", "CONTAINER_SSHKEY"];

/// Podman only: every container on a box's networks. netavark leaves an IPv6
/// link-local address on the VM's side of the bridge, where sshd listens, so
/// IPv6 is off inside (the box cannot turn it back on). `containers.conf` proxy
/// settings, which may hold credentials, stay out.
const PODMAN_SEALED: [&str; 5] = [
    "--sysctl",
    "net.ipv6.conf.all.disable_ipv6=1",
    "--sysctl",
    "net.ipv6.conf.default.disable_ipv6=1",
    "--http-proxy=false",
];

/// Fixed addresses on a Podman box's internal network, which has no DNS.
const DB_HOST: u8 = 10;
const BOX_HOST: u8 = 11;
const GW_HOST: u8 = 12;

fn at(base: Ipv4Addr, host: u8) -> Ipv4Addr {
    let [a, b, c, _] = base.octets();
    Ipv4Addr::new(a, b, c, host)
}

/// The base address of a Podman network that cannot reach the VM or this Mac:
/// internal, no DNS server, and no address of the VM's on it.
fn sealed_subnet(inspect: &str) -> Result<Ipv4Addr> {
    let v: serde_json::Value = serde_json::from_str(inspect).context("reading the network")?;
    let n = &v[0];
    let subnets = n["subnets"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let base = match subnets {
        [one] if one.get("gateway").is_none() => one["subnet"]
            .as_str()
            .and_then(|s| s.split_once('/'))
            .filter(|(_, bits)| bits.parse::<u8>().is_ok_and(|b| b <= 24))
            .and_then(|(ip, _)| ip.parse::<Ipv4Addr>().ok()),
        _ => None,
    };
    match base {
        Some(ip)
            if n["internal"] == true && n["dns_enabled"] == false && n["ipv6_enabled"] == false =>
        {
            Ok(ip)
        }
        _ => bail!("Podman did not create a sealed network, so the box could reach this machine"),
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn version_ok(v: &str) -> bool {
    !v.is_empty() && v.len() < 16 && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// The box image. Built from this text alone: no build context, no credentials.
pub fn dockerfile(m: &Meta) -> Result<String> {
    if m.runtime != "base" && !version_ok(&m.version) {
        bail!("`{}` is not a runtime version", m.version);
    }
    let from = match m.runtime.as_str() {
        "php" => format!("php:{}-cli-alpine", m.version),
        "node" => format!("node:{}-alpine", m.version),
        "python" => format!("python:{}-alpine", m.version),
        "ruby" => format!("ruby:{}-alpine", m.version),
        "go" => format!("golang:{}-alpine", m.version),
        "rust" => format!("rust:{}-alpine", m.version),
        "base" => "alpine:3".into(),
        other => bail!("boxes have no runtime `{other}`"),
    };
    let mut f = format!("FROM {from}\nRUN apk add --no-cache bash git tmux curl ca-certificates\n");
    if m.runtime == "php" {
        f.push_str(
            "RUN apk add --no-cache libpq && apk add --no-cache --virtual .b postgresql-dev \
             $PHPIZE_DEPS && docker-php-ext-install pdo_pgsql pdo_mysql && apk del .b\n\
             COPY --from=composer:2 /usr/bin/composer /usr/local/bin/composer\n",
        );
    }
    if matches!(m.runtime.as_str(), "ruby" | "go" | "rust") {
        // Native extensions and cgo need a compiler.
        f.push_str("RUN apk add --no-cache build-base\n");
    }
    if !m.agents.is_empty() {
        if m.runtime != "node" {
            f.push_str("RUN apk add --no-cache nodejs npm\n");
        }
        f.push_str("RUN apk add --no-cache libgcc libstdc++ ripgrep\n");
        for a in &m.agents {
            let pkg = match a.as_str() {
                "claude" => "@anthropic-ai/claude-code",
                "codex" => "@openai/codex",
                other => bail!("no installer for agent `{other}` (claude, codex)"),
            };
            f.push_str(&format!("RUN npm install -g {pkg}\n"));
        }
    }
    f.push_str("RUN mkdir -p /work /home/box && chown 1000:1000 /work /home/box\nWORKDIR /work\n");
    Ok(f)
}

impl Docker {
    fn cmd(&self) -> Command {
        let mut c = Command::new(&self.bin);
        if self.engine == Engine::Podman {
            for v in PODMAN_REPOINT {
                c.env_remove(v);
            }
        }
        c
    }

    /// `containers.conf` can add mounts to every Podman container: checked on
    /// each one after `create` and before it first runs.
    fn check_mounts(&self, container: &str, data: &[&str]) -> Result<()> {
        if self.engine != Engine::Podman {
            return Ok(());
        }
        let mounts = self.run(&s(&["inspect", "-f", "{{json .Mounts}}", container]))?;
        if !mounts_ok(&mounts, data) {
            bail!(
                "your Podman configuration mounts folders into every container ({container}); \
                 boxes refuse that"
            );
        }
        Ok(())
    }

    /// Short image names need a terminal to resolve on Podman.
    fn image_name(&self, name: &str) -> String {
        match self.engine {
            Engine::Docker => name.into(),
            Engine::Podman => format!("docker.io/library/{name}"),
        }
    }

    /// How a container joins the box's internal network. Docker resolves names
    /// there; a Podman box gets fixed addresses and `/etc/hosts` entries.
    fn join(&self, m: &Meta, base: Option<Ipv4Addr>, host: u8, alias: &str) -> Vec<String> {
        let int = format!("{}-int", m.id());
        let Some(base) = base else {
            return s(&["--network", &int, "--network-alias", alias]);
        };
        let mut a = s(&["--network", &format!("{int}:ip={}", at(base, host))]);
        a.extend(s(&PODMAN_SEALED));
        // Don't copy this machine's search domains into the box.
        a.extend(s(&["--dns-search", "."]));
        a
    }

    fn run(&self, args: &[String]) -> Result<String> {
        let out = self
            .cmd()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {} (is it installed?)", self.bin))?;
        if !out.status.success() {
            bail!(
                "{} {}: {}",
                self.engine.as_str(),
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    /// Only what was verified: Podman 6+ with netavark, in a rootful Podman
    /// machine on macOS.
    fn podman_supported(&self) -> Result<()> {
        if !cfg!(target_os = "macos") {
            bail!("Podman boxes are only verified on macOS; use Docker here");
        }
        let v = self
            .run(&s(&["version", "-f", "{{.Server.Version}}"]))
            .context("Podman is not running (`paddock podman start`)")?;
        let major: u32 = v
            .split('.')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if major < 6 {
            bail!("boxes need Podman 6 or newer (this is {v})");
        }
        let how = self.run(&s(&[
            "info",
            "-f",
            "{{.Host.Security.Rootless}} {{.Host.NetworkBackend}}",
        ]))?;
        if how != "false netavark" {
            bail!(
                "boxes are only verified on a rootful Podman machine with netavark. Make the \
                 root connection the default: `podman system connection default \
                 podman-machine-default-root`"
            );
        }
        let connections = self.run(&s(&["system", "connection", "list", "--format", "json"]))?;
        let connections: serde_json::Value = serde_json::from_str(&connections)?;
        let local = connections.as_array().is_some_and(|all| {
            all.iter().any(|c| {
                c["Default"] == true
                    && c["URI"]
                        .as_str()
                        .is_some_and(|u| u.contains("@127.0.0.1:") || u.contains("@localhost:"))
            })
        });
        if !local {
            bail!("the default Podman connection is not a machine on this Mac");
        }
        Ok(())
    }

    fn labels(&self, m: &Meta) -> Vec<String> {
        let mut v = vec!["--label".to_string(), format!("paddock.box={}", m.name)];
        if let Some(l) = &self.label {
            v.extend(["--label".to_string(), l.clone()]);
        }
        v
    }

    fn image(&self, m: &Meta) -> Result<String> {
        let mut text = dockerfile(m)?;
        if self.engine == Engine::Podman {
            text = text
                .replacen("FROM ", "FROM docker.io/library/", 1)
                .replace("--from=composer:", "--from=docker.io/library/composer:");
        }
        let hash = crate::snapshot::sha256_hex(text.as_bytes());
        let tag = format!("paddock-box:{}", &hash[..12]);
        if self
            .run(&s(&["image", "inspect", "-f", "{{.Id}}", &tag]))
            .is_ok()
        {
            return Ok(tag);
        }
        eprintln!("Building the box image (first time for this runtime)...");
        let mut args = s(&["build", "-q", "-t", &tag]);
        if self.engine == Engine::Podman {
            args.push("--http-proxy=false".into());
        }
        if let Some(l) = &self.label {
            args.extend(["--label".to_string(), l.clone()]);
        }
        args.push("-".into());
        let mut child = self
            .cmd()
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        child
            .stdin
            .take()
            .context("no stdin")?
            .write_all(text.as_bytes())?;
        if !child.wait()?.success() {
            bail!("building the box image failed");
        }
        Ok(tag)
    }

    /// `tar -C dir . | docker cp - container:/work`, owned by the box user.
    fn copy_in(&self, container: &str, dir: &Path) -> Result<()> {
        let bsd = Command::new("tar")
            .arg("--version")
            .output()
            .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("bsdtar"));
        let owner: &[&str] = if bsd {
            &[
                "--uid",
                "1000",
                "--gid",
                "1000",
                "--numeric-owner",
                "--no-xattrs",
                "--no-mac-metadata",
            ]
        } else {
            &["--owner=1000", "--group=1000", "--numeric-owner"]
        };
        let mut tar = Command::new("tar")
            .args(owner)
            .arg("-C")
            .arg(dir)
            .args(["-cf", "-", "."])
            .env("COPYFILE_DISABLE", "1")
            .stdout(Stdio::piped())
            .spawn()
            .context("running tar")?;
        let cp = self
            .cmd()
            .args(["cp", "-a", "-", &format!("{container}:/work")])
            .stdin(tar.stdout.take().context("no stdout")?)
            .status()?;
        if !tar.wait()?.success() || !cp.success() {
            bail!("copying the code into the box failed");
        }
        Ok(())
    }

    fn port(&self, m: &Meta) -> Result<u16> {
        let out = self.run(&s(&["port", &format!("{}-gw", m.id()), "8000/tcp"]))?;
        out.lines()
            .find_map(|l| l.strip_prefix("127.0.0.1:")?.parse().ok())
            .context("the gateway published no port")
    }

    /// Everything the box runs with. No mounts, no capabilities, hard limits.
    pub fn box_args(&self, m: &Meta, image: &str, base: Option<Ipv4Addr>) -> Vec<String> {
        let mut a = s(&[
            "create",
            "--name",
            &m.id(),
            "--init",
            "--user",
            "1000:1000",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--cpus",
            &m.cpus,
            "--memory",
            &m.memory,
            "--memory-swap",
            &m.memory,
            "--pids-limit",
            "1024",
        ]);
        a.extend(self.join(m, base, BOX_HOST, "box"));
        if let Some(base) = base {
            for (name, host) in [("paddock-gw", GW_HOST), ("db", DB_HOST)] {
                a.extend([
                    "--add-host".to_string(),
                    format!("{name}:{}", at(base, host)),
                ]);
            }
        }
        a.extend(self.labels(m));
        for (k, v) in box_env(m) {
            a.extend(["-e".to_string(), format!("{k}={v}")]);
        }
        let serve = m.serve.as_deref().unwrap_or("true");
        let boot = format!(
            "cd /work; [ -d .git ] || {{ git init -q && git add -A && \
             git -c user.name=box -c user.email=box@paddock.invalid commit -qm baseline; }}; \
             ({serve}) 2>&1; exec sleep infinity"
        );
        a.extend(s(&[image, "sh", "-c", &boot]));
        a
    }

    fn db_up(&self, m: &Meta, seed: &Path, base: Option<Ipv4Addr>) -> Result<()> {
        let Some(db) = m.db.as_ref().filter(|d| d.engine != "sqlite") else {
            return Ok(());
        };
        let name = format!("{}-db", m.id());
        let pg_major = db.version.as_deref().filter(|v| version_ok(v));
        let pg_image = format!("postgres:{}-alpine", pg_major.unwrap_or("17"));
        let (image, env): (&str, &[&str]) = match db.engine.as_str() {
            "postgres" => (
                &pg_image,
                &[
                    "POSTGRES_USER=box",
                    "POSTGRES_PASSWORD=box",
                    "POSTGRES_DB=box",
                ],
            ),
            "mysql" => (
                "mysql:8.4",
                &[
                    "MYSQL_USER=box",
                    "MYSQL_PASSWORD=box",
                    "MYSQL_DATABASE=box",
                    "MYSQL_ROOT_PASSWORD=box",
                ],
            ),
            "mariadb" => (
                "mariadb:11",
                &[
                    "MARIADB_USER=box",
                    "MARIADB_PASSWORD=box",
                    "MARIADB_DATABASE=box",
                    "MARIADB_ROOT_PASSWORD=box",
                ],
            ),
            other => bail!("no box database for engine `{other}`"),
        };
        let mut a = s(&[
            "create",
            "--name",
            &name,
            "--security-opt",
            "no-new-privileges",
            "--cap-drop",
            "NET_RAW",
            "--memory",
            "1g",
            "--pids-limit",
            "512",
        ]);
        a.extend(self.join(m, base, DB_HOST, "db"));
        a.extend(self.labels(m));
        for e in env {
            a.extend(["-e".to_string(), e.to_string()]);
        }
        a.push(self.image_name(image));
        self.run(&a)?;
        let data: &[&str] = match db.engine.as_str() {
            // Postgres 18 moved the volume up a level.
            "postgres" => &["/var/lib/postgresql/data", "/var/lib/postgresql"],
            _ => &["/var/lib/mysql"],
        };
        self.check_mounts(&name, data)?;
        self.run(&s(&["start", &name]))?;
        self.db_load(m, seed)
    }

    fn gateway_up(
        &self,
        m: &Meta,
        ingest: Option<&(String, u16)>,
        base: Option<Ipv4Addr>,
    ) -> Result<()> {
        let name = format!("{}-gw", m.id());
        let mut a = s(&[
            "create",
            "--name",
            &name,
            "--network",
            &format!("{}-out", m.id()),
            "--add-host",
            "host.docker.internal:host-gateway",
            "-p",
            "127.0.0.1::8000",
            "--user",
            "65534:65534",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--memory",
            "256m",
            "--pids-limit",
            "512",
        ]);
        a.extend(self.labels(m));
        if let Some(base) = base {
            a.extend(s(&PODMAN_SEALED));
            a.extend([
                "--add-host".to_string(),
                format!("box:{}", at(base, BOX_HOST)),
            ]);
        }
        let mut env = vec![
            format!("PBX_MODE={}", m.net.as_str()),
            format!("PBX_ALLOW={}", m.allow.join(",")),
            format!("PBX_MODEL_PORT={}", m.model_port.unwrap_or(0)),
        ];
        if let Some((token, port)) = ingest {
            env.push(format!("PBX_INGEST_TOKEN={token}"));
            env.push(format!("PBX_INGEST_PORT={port}"));
        }
        for e in env {
            a.extend(["-e".to_string(), e]);
        }
        a.push(self.image_name(GATEWAY_IMAGE));
        a.extend(s(&["python", "-u", "-c", GATEWAY]));
        self.run(&a)?;
        self.check_mounts(&name, &[])?;
        let int = format!("{}-int", m.id());
        let mut connect = s(&["network", "connect"]);
        match base {
            Some(base) => connect.extend(["--ip".to_string(), at(base, GW_HOST).to_string()]),
            None => connect.extend(s(&["--alias", "paddock-gw"])),
        }
        connect.extend([int, name.clone()]);
        self.run(&connect)?;
        self.run(&s(&["start", &name]))?;
        Ok(())
    }
}

impl Backend for Docker {
    fn name(&self) -> &'static str {
        self.engine.as_str()
    }

    fn supports(&self, _: Net) -> Result<()> {
        if self.engine == Engine::Podman {
            return self.podman_supported();
        }
        let v = self
            .run(&s(&["version", "-f", "{{.Server.Version}}"]))
            .context("Docker is not running (`open -g -a OrbStack`, or start Docker Desktop)")?;
        // Older engines silently ignore the isolated-gateway option, leaving a path to the host.
        let major: u32 = v
            .split('.')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        if major < 28 {
            bail!(
                "Docker Engine {v} can't isolate a box from this machine; boxes need 28 or newer"
            );
        }
        Ok(())
    }

    fn up(&self, m: &Meta, dir: &Path, ingest: Option<&(String, u16)>) -> Result<u16> {
        let image = self.image(m)?;
        let mut int = s(&["network", "create", "--internal"]);
        int.extend(match self.engine {
            Engine::Docker => s(&["-o", "com.docker.network.bridge.gateway_mode_ipv4=isolated"]),
            // With DNS, the VM holds an address on the bridge, and its sshd answers there.
            Engine::Podman => s(&["--disable-dns"]),
        });
        int.extend(self.labels(m));
        int.push(format!("{}-int", m.id()));
        self.run(&int)?;
        let mut out = s(&["network", "create"]);
        out.extend(self.labels(m));
        out.push(format!("{}-out", m.id()));
        self.run(&out)?;
        let base = match self.engine {
            Engine::Docker => None,
            Engine::Podman => Some(sealed_subnet(&self.run(&s(&[
                "network",
                "inspect",
                &format!("{}-int", m.id()),
            ]))?)?),
        };
        if let Some(db) = &m.db {
            self.db_up(m, &dir.join(db.seed_name()), base)?;
        }
        self.run(&self.box_args(m, &image, base))?;
        self.check_mounts(&m.id(), &[])?;
        self.copy_in(&m.id(), &dir.join("stage"))?;
        self.run(&s(&["start", &m.id()]))?;
        self.gateway_up(m, ingest, base)?;
        self.port(m)
    }

    fn start(&self, m: &Meta) -> Result<u16> {
        if m.db.as_ref().is_some_and(|d| d.engine != "sqlite") {
            self.run(&s(&["start", &format!("{}-db", m.id())]))?;
        }
        self.run(&s(&["start", &m.id()]))?;
        self.run(&s(&["start", &format!("{}-gw", m.id())]))?;
        self.port(m)
    }

    fn stop(&self, m: &Meta) -> Result<()> {
        for suffix in ["", "-gw", "-db"] {
            // Not running or never created is fine.
            let _ = self.run(&s(&["kill", &format!("{}{suffix}", m.id())]));
        }
        if self.running(m) {
            bail!("`{}` is still running", m.name);
        }
        Ok(())
    }

    fn remove(&self, m: &Meta) -> Result<()> {
        let gone = |r: Result<String>| match r {
            Err(e) => {
                let text = e.to_string().to_lowercase();
                if text.contains("no such") || text.contains("not found") {
                    Ok(())
                } else {
                    Err(e)
                }
            }
            Ok(_) => Ok(()),
        };
        for suffix in ["", "-gw", "-db"] {
            gone(self.run(&s(&["rm", "-f", "-v", &format!("{}{suffix}", m.id())])))?;
        }
        for suffix in ["-int", "-out"] {
            gone(self.run(&s(&["network", "rm", &format!("{}{suffix}", m.id())])))?;
        }
        Ok(())
    }

    fn running(&self, m: &Meta) -> bool {
        self.run(&s(&["inspect", "-f", "{{.State.Running}}", &m.id()]))
            .is_ok_and(|v| v == "true")
    }

    fn exec_argv(&self, m: &Meta, cmd: &[String], pass: &[String], tty: bool) -> Vec<String> {
        let mut a = Vec::new();
        if self.engine == Engine::Podman {
            // The caller runs this argv itself, so drop the variables there too.
            let set = PODMAN_REPOINT
                .iter()
                .filter(|v| std::env::var_os(v).is_some());
            for v in set {
                a.extend(s(&["-u", v]));
            }
            if !a.is_empty() {
                a.insert(0, "/usr/bin/env".into());
            }
        }
        a.extend([self.bin.clone(), "exec".into()]);
        if tty {
            a.push("-it".into());
        }
        a.extend(s(&["-w", "/work"]));
        for name in pass {
            // Name only: docker reads the value from its own environment.
            a.extend(["-e".to_string(), name.clone()]);
        }
        a.push(m.id());
        a.extend_from_slice(cmd);
        a
    }

    fn export(&self, m: &Meta, dest: &Path) -> Result<()> {
        let mut file = std::fs::File::create(dest)?;
        let mut child = self
            .cmd()
            .args(["cp", &format!("{}:/work", m.id()), "-"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut out = child.stdout.take().context("no stdout")?;
        let copied = std::io::copy(&mut (&mut out).take(MAX_EXPORT + 1), &mut file)?;
        if copied > MAX_EXPORT {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "the box's files are over {} GB; remove build output first",
                MAX_EXPORT >> 30
            );
        }
        if !child.wait()?.success() {
            bail!("reading the box's files failed");
        }
        Ok(())
    }

    fn logs(&self, m: &Meta, gateway: bool, lines: usize) -> Result<String> {
        let name = if gateway {
            format!("{}-gw", m.id())
        } else {
            m.id()
        };
        let out = self
            .cmd()
            .args(["logs", "--tail", &lines.to_string(), &name])
            .output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok(text)
    }

    fn db_load(&self, m: &Meta, seed: &Path) -> Result<()> {
        let Some(db) = &m.db else {
            bail!("this box has no database");
        };
        if db.engine == "sqlite" {
            let rel = db.file.as_deref().unwrap_or("database/database.sqlite");
            // Written by the box user from stdin: the box may have swapped the path
            // for a symlink, and this way it can only hit what the box already can.
            let status = self
                .cmd()
                .args(["exec", "-i", &m.id(), "sh", "-c"])
                .args(["cat > \"$1\"", "sh", &format!("/work/{rel}")])
                .stdin(std::fs::File::open(seed)?)
                .status()?;
            if !status.success() {
                bail!("restoring the SQLite file failed (is the box running?)");
            }
            return Ok(());
        }
        let name = format!("{}-db", m.id());
        let pg = db.engine == "postgres";
        let (ready, reset, load) = if pg {
            (
                "pg_isready -h 127.0.0.1 -U box",
                "psql -q -U box -d postgres -c 'DROP DATABASE IF EXISTS box WITH (FORCE)' -c 'CREATE DATABASE box'",
                "psql -q -U box -d box",
            )
        } else {
            (
                "$(command -v mysqladmin || command -v mariadb-admin) -h127.0.0.1 -uroot -pbox ping",
                "$(command -v mysql || command -v mariadb) -uroot -pbox -e 'DROP DATABASE IF EXISTS box; CREATE DATABASE box'",
                "$(command -v mysql || command -v mariadb) -ubox -pbox box",
            )
        };
        // The first start initialises the data folder; wait for the real server (TCP).
        let wait = format!(
            "for i in $(seq 1 90); do {ready} >/dev/null 2>&1 && exit 0; sleep 1; done; exit 1"
        );
        self.run(&s(&["exec", &name, "sh", "-c", &wait]))
            .context("the box database did not start")?;
        self.run(&s(&["exec", &name, "sh", "-c", reset]))?;
        let out = self
            .cmd()
            .args(["exec", "-i", &name, "sh", "-c", load])
            .stdin(std::fs::File::open(seed)?)
            .stdout(Stdio::null())
            .output()?;
        let errors = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            bail!("loading the database copy failed: {}", errors.trim());
        }
        // psql carries on past failures (a missing extension, say): say so.
        let failed: Vec<&str> = errors.lines().filter(|l| l.contains("ERROR:")).collect();
        if let Some(first) = failed.first() {
            eprintln!(
                "warning: {} statement(s) failed while loading the database copy, so it may be incomplete. First: {first}",
                failed.len()
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod podman_tests {
    use super::*;

    #[test]
    fn podman_is_picked_only_when_asked_or_alone() {
        assert_eq!(pick(None, true, true), "docker");
        assert_eq!(pick(None, false, false), "docker");
        assert_eq!(pick(None, false, true), "podman");
        assert_eq!(pick(Some("podman"), true, true), "podman");
        assert_eq!(pick(Some("docker"), false, true), "docker");
    }

    #[test]
    fn only_a_sealed_network_is_accepted() {
        let good = r#"[{"internal":true,"dns_enabled":false,"ipv6_enabled":false,"subnets":[{"subnet":"10.89.3.0/24"}]}]"#;
        let base = sealed_subnet(good).unwrap();
        assert_eq!(at(base, BOX_HOST).to_string(), "10.89.3.11");
        for (from, to) in [
            (r#""internal":true"#, r#""internal":false"#),
            (r#""dns_enabled":false"#, r#""dns_enabled":true"#),
            (r#""ipv6_enabled":false"#, r#""ipv6_enabled":true"#),
            (r#"/24""#, r#"/24","gateway":"10.89.3.1""#),
            (r#"/24""#, r#"/28""#),
        ] {
            assert!(sealed_subnet(&good.replace(from, to)).is_err(), "{to}");
        }
    }

    #[test]
    fn every_podman_container_on_a_box_network_has_ipv6_off() {
        let be = Docker {
            engine: Engine::Podman,
            bin: "podman".into(),
            label: None,
        };
        let m: Meta = serde_json::from_value(serde_json::json!({
            "name": "shop--a", "scope": "t", "root": "/x", "backend": "podman", "net": "off",
            "allow": [], "runtime": "base", "version": "", "agents": [], "cpus": "1",
            "memory": "1g", "created": 0
        }))
        .unwrap();
        // The box, the database and (the same constant) the gateway.
        for join in [
            be.join(&m, Some(Ipv4Addr::new(10, 89, 0, 0)), DB_HOST, "db"),
            be.box_args(&m, "img", Some(Ipv4Addr::new(10, 89, 0, 0))),
        ] {
            let all = join.join(" ");
            assert!(all.contains("net.ipv6.conf.all.disable_ipv6=1"), "{all}");
            assert!(all.contains("--http-proxy=false"), "{all}");
            assert!(!all.contains("--network-alias"), "{all}");
        }
    }

    #[test]
    fn only_a_database_may_have_its_own_anonymous_volume() {
        let name = "a".repeat(64);
        let volume = |dest: &str, name: &str| {
            format!(r#"{{"Type":"volume","Name":"{name}","Destination":"{dest}"}}"#)
        };
        let data = ["/var/lib/mysql"];
        let own = volume("/var/lib/mysql", &name);
        assert!(mounts_ok("[]", &[]));
        assert!(mounts_ok("[]", &data));
        assert!(mounts_ok(&format!("[{own}]"), &data));
        assert!(!mounts_ok(&format!("[{own}]"), &[]));
        assert!(!mounts_ok(&format!("[{own},{own}]"), &data));
        for bad in [
            volume("/root", &name),
            volume("/var/lib/mysql", "shared"),
            r#"{"Type":"bind","Source":"/Users","Destination":"/var/lib/mysql"}"#.into(),
        ] {
            assert!(!mounts_ok(&format!("[{bad}]"), &data), "{bad}");
        }
        assert!(!mounts_ok("null", &[]));
        assert!(!mounts_ok("", &data));
    }

    /// A stand-in `podman` that reports a mount on one container of the box.
    #[cfg(unix)]
    #[test]
    fn a_mount_on_any_of_the_three_containers_stops_it_before_it_runs() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir(dir.join("stage")).unwrap();
        std::fs::write(dir.join("seed.sql"), "").unwrap();
        let m: Meta = serde_json::from_value(serde_json::json!({
            "name": "shop--a", "scope": "t", "root": "/x", "backend": "podman", "net": "off",
            "allow": [], "runtime": "base", "version": "", "agents": [], "cpus": "1",
            "memory": "1g", "created": 0,
            "db": { "engine": "postgres", "redacted": true }
        }))
        .unwrap();
        for bad in ["-db", "", "-gw"] {
            let bad = format!("{}{bad}", m.id());
            let log = dir.join(format!("{bad}.log"));
            let bin = dir.join(format!("{bad}.sh"));
            let script = format!(
                r#"#!/bin/sh
echo "$@" >> '{log}'
case "$1 $2" in
"network inspect") echo '[{{"internal":true,"dns_enabled":false,"ipv6_enabled":false,"subnets":[{{"subnet":"10.89.0.0/24"}}]}}]' ;;
"inspect -f") for last; do :; done
  if [ "$last" = '{bad}' ]; then echo '[{{"Type":"bind","Source":"/Users","Destination":"/mnt"}}]'; else echo '[]'; fi ;;
"cp -a") cat >/dev/null ;;
esac
"#,
                log = log.display()
            );
            std::fs::write(&bin, script).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            let be = Docker {
                engine: Engine::Podman,
                bin: bin.display().to_string(),
                label: None,
            };
            let e = be.up(&m, dir, None).unwrap_err().to_string();
            assert!(e.contains("mounts folders") && e.contains(&bad), "{e}");
            let calls = std::fs::read_to_string(&log).unwrap();
            let started = format!("start {bad}");
            assert!(!calls.lines().any(|l| l == started), "{calls}");
        }
    }
}
