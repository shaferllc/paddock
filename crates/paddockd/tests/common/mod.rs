//! Harness for the end-to-end tests: a sandbox that owns a scratch HOME, a
//! real `paddockd` running inside it, and the real `paddock` CLI driving it.
//!
//! SAFETY: a production daemon may be running on the machine this executes on
//! (:80/:443/:53xx/:1025/:9912, `~/.paddock`). Everything here is built so a
//! test can never reach it:
//!
//! * The child environment is `env_clear`ed and rebuilt: `HOME`, every XDG dir
//!   and `TMPDIR` point into the sandbox; inherited `PADDOCK_*`/`DPL_*`
//!   variables never leak in. (`XDG_RUNTIME_DIR` matters: the control socket
//!   and the Octane/queue process-group files live under it on Linux.)
//! * Every listener has an explicit port from a `:0` bind, never a default.
//! * `PADDOCKD_ISOLATED=1` turns off the daemon's machine-wide sweeps and its
//!   sudo/helper calls; what is left (`pkill -f <home>/.paddock/php`, recorded
//!   process groups) is scoped to the sandbox path.
//! * Teardown kills only processes whose command line contains the sandbox
//!   root, which is unique per test.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// True when an executable called `name` is on `PATH`.
pub fn have(name: &str) -> bool {
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
        .unwrap_or(false)
}

/// Print a skip notice (visible with `--nocapture`, and in CI logs on failure).
pub fn skip(why: &str) {
    eprintln!("SKIP: {why}");
}

pub struct Ports {
    pub http: u16,
    pub https: u16,
    pub dns: u16,
    pub smtp: u16,
    pub sms: u16,
    pub dumps: u16,
}

fn free_tcp() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The `paddock` CLI next to `paddockd`, built on demand: `cargo test` only
/// builds the binaries of the package under test, so the sibling may be stale
/// or missing. A no-op rebuild when it is current.
fn paddock_bin() -> &'static PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let daemon = PathBuf::from(env!("CARGO_BIN_EXE_paddockd"));
        let dir = daemon.parent().unwrap().to_path_buf();
        let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cmd.args(["build", "-p", "paddock"]);
        if dir.file_name().is_some_and(|n| n == "release") {
            cmd.arg("--release");
        }
        let st = cmd.status().expect("run cargo build -p paddock");
        assert!(st.success(), "building the paddock CLI failed");
        let bin = dir.join("paddock");
        assert!(bin.is_file(), "{} missing after build", bin.display());
        bin
    })
}

pub struct Sandbox {
    pub root: PathBuf,
    pub home: PathBuf,
    pub ports: Ports,
    children: Mutex<Vec<Child>>,
    extra_env: Mutex<Vec<(String, String)>>,
}

impl Sandbox {
    pub fn new(label: &str) -> Sandbox {
        // Short path: the control socket lives under it and unix sockets cap at
        // ~104 bytes on macOS.
        let root = std::env::temp_dir().join(format!(
            "pdk{}-{}-{label}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["h", "r", "t", "cfg", "data", "cache"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let home = root.join("h");
        assert!(
            home.starts_with(std::env::temp_dir()),
            "sandbox escaped the temp dir"
        );
        let sb = Sandbox {
            home,
            root,
            ports: Ports {
                http: free_tcp(),
                https: free_tcp(),
                dns: free_udp(),
                smtp: free_tcp(),
                sms: free_tcp(),
                dumps: free_tcp(),
            },
            children: Mutex::new(Vec::new()),
            extra_env: Mutex::new(Vec::new()),
        };
        // Pre-create ~/.paddock so a CLI run before the daemon never migrates.
        std::fs::create_dir_all(sb.home.join(".paddock")).unwrap();
        sb
    }

    pub fn paddock_dir(&self) -> PathBuf {
        self.home.join(".paddock")
    }

    pub fn events_file(&self) -> PathBuf {
        self.paddock_dir().join("state/events.jsonl")
    }

    pub fn log_file(&self) -> PathBuf {
        self.root.join("daemon.log")
    }

    fn apply_env(&self, cmd: &mut Command) {
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &self.home)
            .env("USER", "paddock-e2e")
            .env("XDG_RUNTIME_DIR", self.root.join("r"))
            .env("XDG_CONFIG_HOME", self.root.join("cfg"))
            .env("XDG_DATA_HOME", self.root.join("data"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("TMPDIR", self.root.join("t"))
            .env("PADDOCKD_ISOLATED", "1")
            .env("PADDOCK_NO_UPDATE_CHECK", "1")
            .env("PADDOCK_HTTP_PORT", self.ports.http.to_string())
            .env("PADDOCK_HTTPS_PORT", self.ports.https.to_string())
            .env("PADDOCK_DNS_PORT", self.ports.dns.to_string())
            .env("PADDOCK_SMTP_PORT", self.ports.smtp.to_string())
            .env("PADDOCK_SMS_PORT", self.ports.sms.to_string())
            .env("PADDOCK_DUMPS_PORT", self.ports.dumps.to_string())
            .env("PADDOCK_DEVICE_PORT", free_tcp().to_string())
            // Unset, these fall back to 4318 and 9913: the ports of the user's own daemon.
            .env("PADDOCK_TRACES_PORT", free_tcp().to_string())
            .env("PADDOCK_HOOKS_PORT", free_tcp().to_string())
            .env("PADDOCKD_LOG", "info");
        for (k, v) in self.extra_env.lock().unwrap().iter() {
            cmd.env(k, v);
        }
    }

    /// Extra environment for every process started after this call.
    pub fn set_env(&self, key: &str, val: &str) {
        self.extra_env
            .lock()
            .unwrap()
            .push((key.to_string(), val.to_string()));
    }

    /// Run the real CLI against this sandbox.
    pub fn paddock(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(paddock_bin());
        cmd.args(args).current_dir(&self.root);
        self.apply_env(&mut cmd);
        cmd.output().expect("run paddock")
    }

    /// Alias of [`Self::paddock_with_stdin`] (secrets are stdin-only).
    pub fn paddock_stdin(&self, args: &[&str], input: &str) -> Output {
        self.paddock_with_stdin(args, input)
    }

    /// Run the real CLI with `input` piped to its stdin.
    pub fn paddock_with_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut cmd = Command::new(paddock_bin());
        cmd.args(args)
            .current_dir(&self.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.apply_env(&mut cmd);
        let mut child = cmd.spawn().expect("spawn paddock");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().expect("run paddock")
    }

    /// CLI run that must succeed; returns stdout.
    pub fn paddock_ok(&self, args: &[&str]) -> String {
        let out = self.paddock(args);
        assert!(
            out.status.success(),
            "paddock {args:?} failed: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// `paddock <args> --json`, parsed.
    pub fn json(&self, args: &[&str]) -> serde_json::Value {
        let mut a = args.to_vec();
        a.push("--json");
        let out = self.paddock_ok(&a);
        serde_json::from_str(&out)
            .unwrap_or_else(|e| panic!("paddock {a:?}: bad JSON ({e}): {out}"))
    }

    /// Start the daemon and wait until it answers on its control socket.
    /// Returns the time startup took (initial reconcile included).
    pub fn start_daemon(&self) -> Duration {
        let t0 = Instant::now();
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_file())
            .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_paddockd"));
        self.apply_env(&mut cmd);
        cmd.current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        let mut child = cmd.spawn().expect("spawn paddockd");
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(st) = child.try_wait().unwrap() {
                panic!("paddockd exited during startup ({st})\n{}", self.log_tail());
            }
            if self.paddock(&["ping"]).status.success() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "paddockd never became ready\n{}",
                self.log_tail()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let took = t0.elapsed();
        self.children.lock().unwrap().push(child);
        took
    }

    /// SIGKILL the daemon (a crash: no shutdown hooks, marker left behind).
    pub fn kill9_daemon(&self) {
        let mut kids = self.children.lock().unwrap();
        for c in kids.iter_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        kids.clear();
        drop(kids);
        self.sweep();
    }

    /// Kill anything whose command line mentions this sandbox's root (php-fpm
    /// masters and the like). The root is unique to this test.
    fn sweep(&self) {
        let needle = self.root.to_string_lossy().into_owned();
        let me = std::process::id().to_string();
        let Ok(out) = Command::new("ps")
            .args(["-A", "-o", "pid=,command="])
            .output()
        else {
            return;
        };
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if !line.contains(&needle) {
                continue;
            }
            let pid = line.split_whitespace().next().unwrap_or("");
            if pid.is_empty() || pid == me || pid == "1" {
                continue;
            }
            let _ = Command::new("/bin/kill").args(["-KILL", pid]).status();
        }
    }

    pub fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(self.log_file()).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let from = lines.len().saturating_sub(60);
        format!("--- paddockd log (tail) ---\n{}", lines[from..].join("\n"))
    }

    /// Create a static site directory under the sandbox.
    pub fn static_site(&self, name: &str, body: &str) -> PathBuf {
        let dir = self.root.join("sites").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), body).unwrap();
        dir
    }

    /// One HTTP/1.1 GET against the proxy with a Host header: (status, body).
    pub fn get(&self, host: &str, path: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.ports.http)).expect("connect proxy");
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (status, body)
    }

    /// Events recorded in events.jsonl, as `(kind, message)`.
    pub fn events(&self) -> Vec<(String, String)> {
        std::fs::read_to_string(self.events_file())
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .map(|v| {
                (
                    v["kind"].as_str().unwrap_or("").to_string(),
                    v["msg"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        {
            let mut kids = self.children.lock().unwrap_or_else(|e| e.into_inner());
            for c in kids.iter_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if std::thread::panicking() {
            eprintln!(
                "{}\nsandbox kept at {}",
                self.log_tail(),
                self.root.display()
            );
            self.sweep();
        } else {
            self.sweep();
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Make sure a path exists relative to the sandbox (helper for assertions).
pub fn exists(p: &Path) -> bool {
    p.exists()
}

impl Sandbox {
    /// An unspawned `paddock <args>` command in this sandbox's environment,
    /// for tests that need to hold stdin/stdout open (the MCP server).
    pub fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(paddock_bin());
        cmd.args(args).current_dir(&self.root);
        self.apply_env(&mut cmd);
        cmd
    }

    /// SIGTERM the daemon and wait for it to exit: the clean-shutdown path
    /// (supervised children are stopped), as opposed to `kill9_daemon`.
    pub fn term_daemon(&self) {
        let mut kids = self.children.lock().unwrap();
        for c in kids.iter_mut() {
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &c.id().to_string()])
                .status();
            let end = Instant::now() + Duration::from_secs(30);
            while Instant::now() < end && c.try_wait().unwrap().is_none() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
        kids.clear();
    }
}
