//! Runtime adapters: a site type expressed as *data*.
//!
//! PHP sites are served over FastCGI and Octane sites are an HTTP server dpl
//! knows how to start. Everything else — a Rust app, a Go binary, a Django
//! project, a Bun server — is the same shape: "run this command, wait until it
//! listens on a port, forward the `.test` host to it, stop it when nobody has
//! visited for a while". An [`Adapter`] is that shape written down, so adding a
//! language is a few lines of TOML rather than a new supervisor.
//!
//! Adapters come from two places, merged with the user's winning by name:
//!
//! * the built-in presets in [`BUILTIN`], themselves plain adapter config, and
//! * `[adapters.<name>]` tables in `~/.dpl/config.toml`.
//!
//! This module is pure (no process spawning, no network) so the detection and
//! parsing rules can be unit-tested; `dpld` does the supervising.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// The `runtime` prefix that marks a linked site as adapter-served, e.g.
/// `adapter:rust`.
pub const RUNTIME_PREFIX: &str = "adapter:";

/// Default idle timeout: a dev server nobody has visited in half an hour is
/// just holding memory.
pub const DEFAULT_IDLE_SECS: u64 = 1800;

/// One file-based marker. With `text`, the file must also contain it
/// (case-insensitive); without, the file merely has to exist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marker {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Marker {
    fn matches(&self, project: &Path) -> bool {
        let path = project.join(&self.file);
        match &self.text {
            None => path.exists(),
            Some(needle) => std::fs::read_to_string(&path)
                .map(|t| t.to_lowercase().contains(&needle.to_lowercase()))
                .unwrap_or(false),
        }
    }
}

/// How a project is recognised as this site type.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Detect {
    /// Files that must *all* exist.
    pub files: Vec<String>,
    /// If non-empty, at least one of these must hold.
    pub any: Vec<Marker>,
}

impl Detect {
    pub fn matches(&self, project: &Path) -> bool {
        // An empty detector would match every folder; that is never intended
        // (it is how a half-written user adapter would hijack every site).
        if self.files.is_empty() && self.any.is_empty() {
            return false;
        }
        self.files.iter().all(|f| project.join(f).exists())
            && (self.any.is_empty() || self.any.iter().any(|m| m.matches(project)))
    }
}

/// How the daemon decides the process is ready to take traffic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ready {
    /// The port accepts a TCP connection (the default).
    Tcp,
    /// `GET <path>` gets any HTTP response.
    Http(String),
    /// The process printed this text since it started.
    Log(String),
}

impl Ready {
    /// `tcp`, `http:/health`, or `log:Listening on`.
    pub fn parse(s: &str) -> Ready {
        let s = s.trim();
        if let Some(p) = s.strip_prefix("http:") {
            let p = p.trim();
            return Ready::Http(if p.starts_with('/') {
                p.to_string()
            } else {
                format!("/{p}")
            });
        }
        if let Some(t) = s.strip_prefix("log:") {
            if !t.trim().is_empty() {
                return Ready::Log(t.trim().to_string());
            }
        }
        Ready::Tcp
    }
}

/// What the interim page knows how to read out of the process's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Progress {
    #[default]
    None,
    /// Cargo's `Compiling …` lines and `error[E…]` diagnostics.
    Cargo,
}

impl Progress {
    pub fn parse(s: &str) -> Progress {
        match s.trim().to_lowercase().as_str() {
            "cargo" | "rust" => Progress::Cargo,
            _ => Progress::None,
        }
    }
}

/// A site type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Adapter {
    /// Human label, e.g. `Laravel for Rust`.
    pub label: String,
    /// Higher wins when several adapters match a project.
    pub priority: i32,
    pub detect: Detect,
    /// Shell command to start the app. `{port}`, `{site}` and `{path}` are
    /// substituted; `PORT` is always exported too.
    pub command: String,
    /// Fixed upstream port. `None` = the daemon picks a free one.
    pub port: Option<u16>,
    /// Seconds without a request before the process is stopped. `0` = never.
    pub idle_timeout: u64,
    /// Environment for the process (same substitutions as `command`).
    pub env: BTreeMap<String, String>,
    /// `tcp` (default), `http:/path`, or `log:text`.
    pub ready: String,
    /// `none` (default) or `cargo`.
    pub progress: String,
    /// Default database engine, informational (`postgres`, `mysql`, …).
    pub db: Option<String>,
    /// How to get the tooling this adapter needs, shown when it is missing.
    pub install: Option<String>,
}

impl Default for Adapter {
    fn default() -> Self {
        Adapter {
            label: String::new(),
            priority: 0,
            detect: Detect::default(),
            command: String::new(),
            port: None,
            idle_timeout: DEFAULT_IDLE_SECS,
            env: BTreeMap::new(),
            ready: "tcp".into(),
            progress: "none".into(),
            db: None,
            install: None,
        }
    }
}

impl Adapter {
    pub fn readiness(&self) -> Ready {
        Ready::parse(&self.ready)
    }

    pub fn progress_kind(&self) -> Progress {
        Progress::parse(&self.progress)
    }

    /// `None` when the adapter never idles out.
    pub fn idle(&self) -> Option<std::time::Duration> {
        (self.idle_timeout > 0).then(|| std::time::Duration::from_secs(self.idle_timeout))
    }

    /// The command with placeholders filled in.
    pub fn render_command(&self, site: &str, project: &Path, port: u16) -> String {
        expand(&self.command, site, project, port)
    }

    /// The environment with placeholders filled in, plus `PORT`.
    pub fn render_env(&self, site: &str, project: &Path, port: u16) -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), expand(v, site, project, port)))
            .collect();
        env.entry("PORT".into()).or_insert_with(|| port.to_string());
        env
    }

    /// Problems that would make the adapter useless; reported when parsing
    /// user config rather than discovered on first visit.
    pub fn validate(&self, name: &str) -> Result<(), String> {
        if self.command.trim().is_empty() {
            return Err(format!("adapter `{name}` has no `command`"));
        }
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "adapter name `{name}` must be letters, digits, `-` or `_`"
            ));
        }
        Ok(())
    }
}

fn expand(s: &str, site: &str, project: &Path, port: u16) -> String {
    s.replace("{port}", &port.to_string())
        .replace("{site}", site)
        .replace("{path}", &project.to_string_lossy())
}

/// The built-in presets, as adapter config. A new language is a table here;
/// nothing else in the workspace knows about Go or Ruby.
pub const BUILTIN: &str = r#"
# Laravel for Rust: `laravel dev` runs the server, queue worker and Vite
# together. Postgres is the default database for this stack.
[rust]
label = "Laravel for Rust"
priority = 100
command = "laravel dev"
idle_timeout = 3600
progress = "cargo"
db = "postgres"
install = "dpl rust install"
[rust.detect]
files = ["Cargo.toml"]
any = [
  { file = "Cargo.toml", text = "laravel" },
  { file = "laravel.toml" },
  { file = "config/laravel.toml" },
]
[rust.env]
APP_URL = "http://{site}.test"
DB_CONNECTION = "pgsql"
DB_HOST = "127.0.0.1"
DB_PORT = "5432"
DB_DATABASE = "{site}"

[go]
label = "Go"
command = "go run ."
install = "brew install go"
[go.detect]
files = ["go.mod"]

[django]
label = "Django"
command = "python3 manage.py runserver 127.0.0.1:{port}"
install = "brew install python"
[django.detect]
files = ["manage.py"]

[fastapi]
label = "FastAPI"
command = "python3 -m uvicorn main:app --reload --port {port}"
install = "pip install uvicorn"
[fastapi.detect]
files = ["main.py"]
any = [
  { file = "requirements.txt", text = "fastapi" },
  { file = "pyproject.toml", text = "fastapi" },
]

[rails]
label = "Ruby on Rails"
command = "bundle exec rails server -p {port}"
install = "brew install ruby"
[rails.detect]
files = ["Gemfile", "config/application.rb"]

[rack]
label = "Rack"
command = "bundle exec rackup -p {port}"
install = "brew install ruby"
[rack.detect]
files = ["Gemfile", "config.ru"]

[bun]
label = "Bun"
command = "bun run dev"
install = "brew install oven-sh/bun/bun"
[bun.detect]
any = [{ file = "bun.lockb" }, { file = "bun.lock" }, { file = "bunfig.toml" }]
"#;

/// Parse a TOML document of `[name]` tables into adapters. Invalid adapters are
/// an error naming the offender, so a typo in user config is visible.
pub fn parse(text: &str) -> Result<BTreeMap<String, Adapter>, String> {
    let adapters: BTreeMap<String, Adapter> = toml::from_str(text).map_err(|e| e.to_string())?;
    for (name, a) in &adapters {
        a.validate(name)?;
    }
    Ok(adapters)
}

/// The built-in presets.
pub fn builtin() -> BTreeMap<String, Adapter> {
    parse(BUILTIN).expect("built-in adapter presets must parse")
}

/// Built-ins overlaid with the user's own (same name replaces).
pub fn all(user: &BTreeMap<String, Adapter>) -> BTreeMap<String, Adapter> {
    let mut all = builtin();
    for (k, v) in user {
        all.insert(k.clone(), v.clone());
    }
    all
}

/// Look up an adapter from a `runtime` value such as `adapter:rust`.
pub fn from_runtime<'a>(
    runtime: &str,
    adapters: &'a BTreeMap<String, Adapter>,
) -> Option<(&'a str, &'a Adapter)> {
    let name = runtime.strip_prefix(RUNTIME_PREFIX)?;
    adapters.get_key_value(name).map(|(k, v)| (k.as_str(), v))
}

/// Which adapter, if any, a project directory is. Highest priority wins; ties
/// go to the alphabetically first name so the answer is stable.
pub fn detect<'a>(
    project: &Path,
    adapters: &'a BTreeMap<String, Adapter>,
) -> Option<(&'a str, &'a Adapter)> {
    let mut hits: Vec<(&String, &Adapter)> = adapters
        .iter()
        .filter(|(_, a)| a.detect.matches(project))
        .collect();
    hits.sort_by(|a, b| b.1.priority.cmp(&a.1.priority).then_with(|| a.0.cmp(b.0)));
    hits.first().map(|(k, v)| (k.as_str(), *v))
}

// ---- generic proxy target ----

/// Turn `3000`, `:3000`, `localhost:3000` or a full URL into a base URL.
pub fn normalize_target(target: &str) -> Result<String, String> {
    let t = target.trim();
    if t.is_empty() {
        return Err("empty proxy target".into());
    }
    let t = t.strip_prefix(':').unwrap_or(t);
    if t.chars().all(|c| c.is_ascii_digit()) {
        let port: u16 = t.parse().map_err(|_| format!("invalid port: {target}"))?;
        if port == 0 {
            return Err(format!("invalid port: {target}"));
        }
        return Ok(format!("http://127.0.0.1:{port}"));
    }
    let t = if t.contains("://") {
        t.to_string()
    } else {
        format!("http://{t}")
    };
    match t.split("://").nth(1) {
        Some(h) if !h.is_empty() => Ok(t.trim_end_matches('/').to_string()),
        _ => Err(format!("invalid proxy target: {target}")),
    }
}

/// The port in a base URL, when it names one (`http://127.0.0.1:3000`).
pub fn port_of(url: &str) -> Option<u16> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split('/').next()?;
    authority.rsplit_once(':')?.1.parse().ok()
}

// ---- cargo output ----

/// What a `cargo` build has said so far, for the interim page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CargoProgress {
    /// Crates compiled or checked so far.
    pub compiled: usize,
    /// The crate being built now (the last `Compiling` line).
    pub current: Option<String>,
    pub finished: bool,
    pub warnings: usize,
    /// Each compiler error, with its source snippet.
    pub errors: Vec<String>,
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for n in chars.by_ref() {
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

/// Read cargo's progress and diagnostics out of captured output.
pub fn cargo_progress(output: &str) -> CargoProgress {
    let text = strip_ansi(output);
    let mut p = CargoProgress::default();
    let mut block: Option<String> = None;

    fn flush(block: &mut Option<String>, p: &mut CargoProgress) {
        if let Some(b) = block.take() {
            let b = b.trim_end().to_string();
            // The trailing "could not compile" lines summarise errors already
            // collected; listing them as errors of their own is noise.
            if !b.starts_with("error: could not compile") && !b.starts_with("error: aborting") {
                p.errors.push(b);
            }
        }
    }

    for line in text.lines() {
        let t = line.trim_start();
        if let Some(rest) = t
            .strip_prefix("Compiling ")
            .or_else(|| t.strip_prefix("Checking "))
        {
            flush(&mut block, &mut p);
            p.compiled += 1;
            p.current = Some(rest.trim().to_string());
            p.finished = false;
        } else if t.starts_with("Finished ") {
            flush(&mut block, &mut p);
            p.finished = true;
            // A successful build supersedes any earlier diagnostics.
            p.errors.clear();
        } else if line.starts_with("error") {
            flush(&mut block, &mut p);
            block = Some(line.to_string());
        } else if line.starts_with("warning") {
            flush(&mut block, &mut p);
            p.warnings += 1;
        } else if line.trim().is_empty() {
            flush(&mut block, &mut p);
        } else if let Some(b) = block.as_mut() {
            b.push('\n');
            b.push_str(line);
        }
    }
    flush(&mut block, &mut p);
    p
}

// ---- rustup ----

/// One command of the Rust toolchain install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
}

/// What `dpl rust install` runs. rustup itself is bootstrapped only when it is
/// missing; the toolchain and the Laravel CLI are then installed through it, so
/// dpl never vendors a compiler.
pub fn rust_install_steps(have_rustup: bool, toolchain: &str, laravel_crate: &str) -> Vec<Step> {
    let mut steps = Vec::new();
    if !have_rustup {
        steps.push(Step {
            label: "Install rustup".into(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none".into(),
            ],
        });
    }
    steps.push(Step {
        label: format!("Install the {toolchain} toolchain"),
        program: "rustup".into(),
        args: vec![
            "toolchain".into(),
            "install".into(),
            toolchain.into(),
            "--profile".into(),
            "minimal".into(),
        ],
    });
    steps.push(Step {
        label: format!("Make {toolchain} the default"),
        program: "rustup".into(),
        args: vec!["default".into(), toolchain.into()],
    });
    steps.push(Step {
        label: format!("Install the Laravel CLI ({laravel_crate})"),
        program: "cargo".into(),
        args: vec!["install".into(), "--locked".into(), laravel_crate.into()],
    });
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn project(files: &[(&str, &str)]) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dpl-adapter-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in files {
            let p = dir.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        }
        dir
    }

    fn detected(files: &[(&str, &str)]) -> Option<String> {
        let dir = project(files);
        let out = detect(&dir, &builtin()).map(|(n, _)| n.to_string());
        let _ = std::fs::remove_dir_all(&dir);
        out
    }

    #[test]
    fn builtins_parse_and_validate() {
        let b = builtin();
        for name in ["rust", "go", "django", "fastapi", "rails", "rack", "bun"] {
            assert!(b.contains_key(name), "missing preset {name}");
        }
        let rust = &b["rust"];
        assert_eq!(rust.command, "laravel dev");
        assert_eq!(rust.db.as_deref(), Some("postgres"));
        assert_eq!(rust.env["DB_CONNECTION"], "pgsql");
        assert_eq!(rust.progress_kind(), Progress::Cargo);
    }

    #[test]
    fn rust_needs_a_laravel_marker_not_just_cargo() {
        assert_eq!(
            detected(&[(
                "Cargo.toml",
                "[package]\nname=\"x\"\n[dependencies]\nlaravel = \"1\"\n"
            )])
            .as_deref(),
            Some("rust")
        );
        assert_eq!(
            detected(&[
                ("Cargo.toml", "[package]\nname=\"x\"\n"),
                ("laravel.toml", "")
            ])
            .as_deref(),
            Some("rust")
        );
        assert_eq!(
            detected(&[(
                "Cargo.toml",
                "[package]\nname=\"x\"\n[dependencies]\naxum=\"0.7\"\n"
            )]),
            None
        );
        assert_eq!(
            detected(&[("laravel.toml", "")]),
            None,
            "marker without Cargo.toml"
        );
    }

    #[test]
    fn detects_the_other_presets() {
        assert_eq!(detected(&[("go.mod", "module x")]).as_deref(), Some("go"));
        assert_eq!(detected(&[("manage.py", "")]).as_deref(), Some("django"));
        assert_eq!(
            detected(&[("main.py", ""), ("requirements.txt", "FastAPI\nuvicorn")]).as_deref(),
            Some("fastapi")
        );
        assert_eq!(
            detected(&[("main.py", ""), ("requirements.txt", "requests")]),
            None
        );
        assert_eq!(
            detected(&[("Gemfile", ""), ("config/application.rb", "")]).as_deref(),
            Some("rails")
        );
        assert_eq!(
            detected(&[("Gemfile", ""), ("config.ru", "")]).as_deref(),
            Some("rack")
        );
        assert_eq!(detected(&[("bun.lock", "")]).as_deref(), Some("bun"));
        assert_eq!(detected(&[("package.json", "{}")]), None);
    }

    #[test]
    fn priority_breaks_ties_and_empty_detectors_never_match() {
        let dir = project(&[("go.mod", ""), ("Gemfile", ""), ("config.ru", "")]);
        let mut a = builtin();
        // Equal priority: alphabetical, so `go` beats `rack`.
        assert_eq!(detect(&dir, &a).unwrap().0, "go");
        a.get_mut("rack").unwrap().priority = 5;
        assert_eq!(detect(&dir, &a).unwrap().0, "rack");
        a.insert(
            "blank".into(),
            Adapter {
                command: "x".into(),
                priority: 999,
                ..Default::default()
            },
        );
        assert_eq!(
            detect(&dir, &a).unwrap().0,
            "rack",
            "an empty detector must not match"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_laravel_go_style_preset_is_a_few_lines_of_config() {
        let user = parse(
            r#"
            [laravel-go]
            label = "Laravel Go"
            priority = 50
            command = "go run ./cmd/app"
            idle_timeout = 0
            ready = "http:/health"
            [laravel-go.detect]
            files = ["go.mod"]
            any = [{ file = "go.mod", text = "laravel" }]
            [laravel-go.env]
            DB_CONNECTION = "pgsql"
            "#,
        )
        .unwrap();
        let a = &user["laravel-go"];
        assert_eq!(a.idle(), None);
        assert_eq!(a.readiness(), Ready::Http("/health".into()));
        // Defaults fill in everything not mentioned.
        assert_eq!(a.progress_kind(), Progress::None);

        let dir = project(&[(
            "go.mod",
            "module x\nrequire github.com/laravel-go/framework v1\n",
        )]);
        let merged = all(&user);
        assert_eq!(detect(&dir, &merged).unwrap().0, "laravel-go");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_user_config_is_rejected_with_a_name() {
        assert!(parse("[x]\nlabel = \"no command\"")
            .unwrap_err()
            .contains("`x`"));
        assert!(parse("[\"bad name\"]\ncommand = \"x\"").is_err());
        assert!(parse("[x]\ncommand = 5").is_err());
    }

    #[test]
    fn user_adapter_overrides_a_preset_by_name() {
        let user = parse("[go]\ncommand = \"air\"\n[go.detect]\nfiles = [\"go.mod\"]").unwrap();
        assert_eq!(all(&user)["go"].command, "air");
    }

    #[test]
    fn placeholders_and_port_env() {
        let a = &builtin()["rust"];
        let env = a.render_env("blog", Path::new("/p"), 4100);
        assert_eq!(env["DB_DATABASE"], "blog");
        assert_eq!(env["APP_URL"], "http://blog.test");
        assert_eq!(env["PORT"], "4100");
        assert_eq!(
            builtin()["django"].render_command("b", Path::new("/p"), 9),
            "python3 manage.py runserver 127.0.0.1:9"
        );
    }

    #[test]
    fn ready_and_runtime_parsing() {
        assert_eq!(Ready::parse("tcp"), Ready::Tcp);
        assert_eq!(Ready::parse("nonsense"), Ready::Tcp);
        assert_eq!(Ready::parse("http:health"), Ready::Http("/health".into()));
        assert_eq!(
            Ready::parse("log:listening on"),
            Ready::Log("listening on".into())
        );
        assert_eq!(Ready::parse("log:"), Ready::Tcp);
        let b = builtin();
        assert_eq!(from_runtime("adapter:go", &b).unwrap().0, "go");
        assert!(from_runtime("adapter:nope", &b).is_none());
        assert!(from_runtime("octane-swoole", &b).is_none());
    }

    #[test]
    fn proxy_targets_normalise() {
        assert_eq!(normalize_target("3000").unwrap(), "http://127.0.0.1:3000");
        assert_eq!(normalize_target(":3000").unwrap(), "http://127.0.0.1:3000");
        assert_eq!(
            normalize_target("localhost:3000/").unwrap(),
            "http://localhost:3000"
        );
        assert_eq!(normalize_target("https://x.dev").unwrap(), "https://x.dev");
        assert!(normalize_target("0").is_err());
        assert!(normalize_target("99999").is_err());
        assert!(normalize_target("  ").is_err());
        assert_eq!(port_of("http://127.0.0.1:3000"), Some(3000));
        assert_eq!(port_of("http://example.com"), None);
    }

    #[test]
    fn cargo_progress_counts_and_reports_errors() {
        let log = "   Compiling serde v1.0.0\n   Compiling app v0.1.0 (/p)\n\
error[E0308]: mismatched types\n --> src/main.rs:3:5\n  |\n3 |     let x: u32 = \"a\";\n  |                  ^^^ expected `u32`\n\n\
error: could not compile `app` (bin \"app\") due to 1 previous error\n";
        let p = cargo_progress(log);
        assert_eq!(p.compiled, 2);
        assert_eq!(p.current.as_deref(), Some("app v0.1.0 (/p)"));
        assert!(!p.finished);
        assert_eq!(p.errors.len(), 1);
        assert!(p.errors[0].starts_with("error[E0308]"));
        assert!(p.errors[0].contains("src/main.rs:3:5"));
    }

    #[test]
    fn cargo_progress_clears_on_success_and_strips_color() {
        let log = "error: boom\n\n   Compiling app v0.1.0\n    Finished dev [unoptimized] target(s) in 3s\n     Running `target/debug/app`\n";
        let p = cargo_progress(log);
        assert!(p.finished);
        assert!(p.errors.is_empty());
        let colored =
            cargo_progress("\u{1b}[1;31merror[E0425]\u{1b}[0m: cannot find value\n --> a.rs:1:1\n");
        assert_eq!(colored.errors.len(), 1);
        assert!(colored.errors[0].starts_with("error[E0425]"));
    }

    #[test]
    fn rustup_steps_skip_bootstrap_when_present() {
        let with = rust_install_steps(true, "stable", "laravel");
        assert_eq!(with[0].program, "rustup");
        let without = rust_install_steps(false, "stable", "laravel");
        assert_eq!(without.len(), with.len() + 1);
        assert!(without[0].args[1].contains("sh.rustup.rs"));
        assert_eq!(
            with.last().unwrap().args,
            vec!["install", "--locked", "laravel"]
        );
    }
}
