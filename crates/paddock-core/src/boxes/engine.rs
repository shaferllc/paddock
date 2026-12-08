//! The engines a box can run on.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

use super::{box_env, Meta, Net};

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
        "docker" => Box::new(Docker::default()),
        "apple" => Box::new(Apple),
        other => bail!("unknown backend `{other}` (docker, apple)"),
    })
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

pub struct Docker {
    pub bin: String,
    /// An extra label on everything created (tests use it to clean up).
    pub label: Option<String>,
}

impl Default for Docker {
    fn default() -> Self {
        Docker {
            bin: crate::env::var("PADDOCK_DOCKER").unwrap_or_else(find_docker),
            label: crate::env::var("PADDOCK_BOX_LABEL"),
        }
    }
}

/// The daemon and the app run with a short PATH; look where Docker installs itself.
fn find_docker() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let on_path = std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("docker").is_file()));
    if !on_path {
        for p in [
            "/usr/local/bin/docker".to_string(),
            "/opt/homebrew/bin/docker".to_string(),
            format!("{home}/.orbstack/bin/docker"),
        ] {
            if Path::new(&p).is_file() {
                return p;
            }
        }
    }
    "docker".into()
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
        Command::new(&self.bin)
    }

    fn run(&self, args: &[String]) -> Result<String> {
        let out = self
            .cmd()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running {} (is Docker or OrbStack installed?)", self.bin))?;
        if !out.status.success() {
            bail!(
                "docker {}: {}",
                args.first().map(String::as_str).unwrap_or(""),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }

    fn labels(&self, m: &Meta) -> Vec<String> {
        let mut v = vec!["--label".to_string(), format!("paddock.box={}", m.name)];
        if let Some(l) = &self.label {
            v.extend(["--label".to_string(), l.clone()]);
        }
        v
    }

    fn image(&self, m: &Meta) -> Result<String> {
        let text = dockerfile(m)?;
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
    pub fn box_args(&self, m: &Meta, image: &str) -> Vec<String> {
        let mut a = s(&[
            "create",
            "--name",
            &m.id(),
            "--init",
            "--network",
            &format!("{}-int", m.id()),
            "--network-alias",
            "box",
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

    fn db_up(&self, m: &Meta, seed: &Path) -> Result<()> {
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
            "run",
            "-d",
            "--name",
            &name,
            "--network",
            &format!("{}-int", m.id()),
            "--network-alias",
            "db",
            "--security-opt",
            "no-new-privileges",
            "--cap-drop",
            "NET_RAW",
            "--memory",
            "1g",
            "--pids-limit",
            "512",
        ]);
        a.extend(self.labels(m));
        for e in env {
            a.extend(["-e".to_string(), e.to_string()]);
        }
        a.push(image.into());
        self.run(&a)?;
        self.db_load(m, seed)
    }

    fn gateway_up(&self, m: &Meta, ingest: Option<&(String, u16)>) -> Result<()> {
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
            "127.0.0.1:0:8000",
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
        a.extend(s(&[GATEWAY_IMAGE, "python", "-u", "-c", GATEWAY]));
        self.run(&a)?;
        let int = format!("{}-int", m.id());
        self.run(&s(&[
            "network",
            "connect",
            "--alias",
            "paddock-gw",
            &int,
            &name,
        ]))?;
        self.run(&s(&["start", &name]))?;
        Ok(())
    }
}

impl Backend for Docker {
    fn name(&self) -> &'static str {
        "docker"
    }

    fn supports(&self, _: Net) -> Result<()> {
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
        let mut int = s(&[
            "network",
            "create",
            "--internal",
            "-o",
            "com.docker.network.bridge.gateway_mode_ipv4=isolated",
        ]);
        int.extend(self.labels(m));
        int.push(format!("{}-int", m.id()));
        self.run(&int)?;
        let mut out = s(&["network", "create"]);
        out.extend(self.labels(m));
        out.push(format!("{}-out", m.id()));
        self.run(&out)?;
        if let Some(db) = &m.db {
            self.db_up(m, &dir.join(db.seed_name()))?;
        }
        self.run(&self.box_args(m, &image))?;
        self.copy_in(&m.id(), &dir.join("stage"))?;
        self.run(&s(&["start", &m.id()]))?;
        self.gateway_up(m, ingest)?;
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
        let mut a = vec![self.bin.clone(), "exec".into()];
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
