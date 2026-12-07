//! Runtime adapters: a site type expressed as *data*.
//!
//! PHP sites are served over FastCGI and Octane sites are an HTTP server paddock
//! knows how to start. Everything else — a Rust app, a Go binary, a Django
//! project, a Bun server — is the same shape: "run this command, wait until it
//! listens on a port, forward the `.test` host to it, stop it when nobody has
//! visited for a while". An [`Adapter`] is that shape written down, so adding a
//! language is a few lines of TOML rather than a new supervisor.
//!
//! Adapters come from two places, merged with the user's winning by name:
//!
//! * the built-in presets in [`BUILTIN`], themselves plain adapter config, and
//! * `[adapters.<name>]` tables in `~/.paddock/config.toml`.
//!
//! This module is pure (no process spawning, no network) so the detection and
//! parsing rules can be unit-tested; `paddockd` does the supervising.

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
        let found = paths_matching(project, &self.file);
        match &self.text {
            None => !found.is_empty(),
            Some(needle) => found.iter().any(|p| {
                std::fs::read_to_string(p)
                    .map(|t| t.to_lowercase().contains(&needle.to_lowercase()))
                    .unwrap_or(false)
            }),
        }
    }
}

/// The files a marker path names. A plain path is itself (when it exists); a
/// last segment with one `*` (`*.csproj`) matches the files of that folder, so
/// projects named after the app (.NET) can be recognised. Nothing else is
/// glob-like: no `**`, no `?`, and the folder part is literal.
fn paths_matching(project: &Path, pat: &str) -> Vec<std::path::PathBuf> {
    let full = project.join(pat);
    let Some((pre, post)) = full
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.split_once('*'))
    else {
        return if full.exists() { vec![full] } else { vec![] };
    };
    if post.contains('*') {
        return vec![];
    }
    let Ok(rd) = std::fs::read_dir(full.parent().unwrap_or(project)) else {
        return vec![];
    };
    rd.flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.len() >= pre.len() + post.len() && n.starts_with(pre) && n.ends_with(post)
        })
        .map(|e| e.path())
        .collect()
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
    /// `go build` diagnostics (`file.go:12:3: ...`) and `go: downloading` lines.
    Go,
}

impl Progress {
    pub fn parse(s: &str) -> Progress {
        match s.trim().to_lowercase().as_str() {
            "cargo" | "rust" => Progress::Cargo,
            "go" | "golang" => Progress::Go,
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
    /// `none` (default), `cargo` or `go`.
    pub progress: String,
    /// Default database engine, informational (`postgres`, `mysql`, …).
    pub db: Option<String>,
    /// How to get the tooling this adapter needs, shown when it is missing.
    pub install: Option<String>,
    /// How to hand the site a local database: empty (never), `dotenv`
    /// (`DB_*`), `url` (`DATABASE_URL`) or `url+conn` (`DATABASE_URL` plus
    /// `DB_CONNECTION`). Only applied when the project's `.env` has no database
    /// of its own; see [`wants_db_env`].
    pub db_env: String,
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
            db_env: String::new(),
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
    let mut out = s
        .replace("{port}", &port.to_string())
        .replace("{site}", site)
        .replace("{path}", &project.to_string_lossy());
    // `{pm}`, `{pm_run}` and `{pm_sep}` follow the project's package manager
    // (npm, pnpm, yarn or bun), so one Node preset serves all four.
    if out.contains("{pm") {
        let agent = crate::node::detect_agent(project).agent;
        // npm needs `--` before flags meant for the script; the others do not.
        let sep = if agent == crate::node::Agent::Npm {
            "--"
        } else {
            ""
        };
        out = out
            .replace("{pm_run}", &format!("{} run", agent.as_str()))
            .replace("{pm_sep}", sep)
            .replace("{pm}", agent.as_str());
    }
    out
}

/// The built-in presets, as adapter config. A new language is a table here;
/// nothing else in the workspace knows about Go or Ruby.
///
/// Verified against the official docs (laravel.com/go/docs, laravel.com/rust/docs,
/// both beta): `laravel dev` runs server + queue worker + Vite; the app listens
/// on `SERVER_HOST`/`SERVER_PORT` (default 127.0.0.1:8000) and answers `/up`;
/// the installer puts the CLI in `~/.laravel/bin`, which Herd's and Composer's
/// `laravel` can shadow, so the preset names that path explicitly. Community
/// presets: Goravel (goravel.dev: `APP_HOST`/`APP_PORT`, `air`, `go run . artisan`),
/// Ruskit (`cargo kit dev`, README) and Renox (`rnx serve`, 127.0.0.1:3000).
pub const BUILTIN: &str = r#"
# Official Laravel for Go (beta). Without the CLI it falls back to plain
# `go run .`, which serves the app but not the queue worker or Vite.
[laravel-go]
label = "Laravel Go"
priority = 100
command = 'if [ -x "$HOME/.laravel/bin/laravel" ]; then exec "$HOME/.laravel/bin/laravel" dev; else exec go run .; fi'
idle_timeout = 3600
ready = "http:/up"
progress = "go"
db = "postgres"
db_env = "url"
install = "paddock laravel install"
[laravel-go.detect]
files = ["go.mod", "main.go", "bootstrap/app.go"]
any = [{ file = "main.go", text = "laravel.Run" }]
[laravel-go.env]
SERVER_HOST = "127.0.0.1"
SERVER_PORT = "{port}"
APP_URL = "http://{site}.test"

# Official Laravel for Rust (beta).
[laravel-rust]
label = "Laravel Rust"
priority = 100
command = 'if [ -x "$HOME/.laravel/bin/laravel" ]; then exec "$HOME/.laravel/bin/laravel" dev; else exec cargo run; fi'
idle_timeout = 3600
ready = "http:/up"
progress = "cargo"
db = "postgres"
db_env = "url+conn"
install = "paddock laravel install"
[laravel-rust.detect]
files = ["Cargo.toml", "src/app.rs"]
any = [{ file = "Cargo.toml", text = "laravel-rust" }]
[laravel-rust.env]
SERVER_HOST = "127.0.0.1"
SERVER_PORT = "{port}"
APP_URL = "http://{site}.test"

# Goravel (community, Laravel-inspired). `air` reloads on save when it is
# installed and the project has its .air.toml; otherwise `go run .`.
[goravel]
label = "Goravel"
priority = 50
command = 'if [ -f .air.toml ] && command -v air >/dev/null 2>&1; then exec air; else exec go run .; fi'
progress = "go"
db = "postgres"
db_env = "dotenv"
install = "paddock go install"
[goravel.detect]
files = ["go.mod", "main.go"]
any = [{ file = "go.mod", text = "github.com/goravel/framework" }]
[goravel.env]
APP_HOST = "127.0.0.1"
APP_PORT = "{port}"
APP_URL = "http://{site}.test"

# Ruskit (community). `cargo kit dev` is its documented hot-reload server; how
# it picks its port is not documented, so PORT/SERVER_PORT are exported and
# the site may need `port = ...` in a custom adapter if it ignores them.
[ruskit]
label = "Ruskit"
priority = 50
command = "cargo kit dev"
progress = "cargo"
db = "postgres"
db_env = "url"
install = "paddock rust install --with ruskit"
[ruskit.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "ruskit" }]
[ruskit.env]
SERVER_PORT = "{port}"

# Renox (community, Axum). `rnx serve` rebuilds on change and listens on
# 127.0.0.1:3000 by default; its port setting is not documented, so the port is
# pinned to that default (one Renox site at a time).
[renox]
label = "Renox"
priority = 50
command = "rnx serve"
port = 3000
progress = "cargo"
install = "paddock rust install --with renox"
[renox.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "renox" }]

# Generic presets: any Go module / Cargo package.
[go]
label = "Go"
command = "go run ."
progress = "go"
install = "paddock go install"
[go.detect]
files = ["go.mod"]

[rust]
label = "Rust (cargo run)"
command = "cargo run"
progress = "cargo"
install = "paddock rust install"
[rust.detect]
files = ["Cargo.toml"]

# Python. A project `.venv` is used when it has one. Django answers 400 to a
# Host it does not allow, and `.test` is not in its development default, so the
# site's host goes in DJANGO_ALLOWED_HOSTS (the name django-environ style
# settings read); a project that hard-codes ALLOWED_HOSTS needs ".test" there.
[django]
label = "Django"
priority = 30
command = 'PY=python3; [ -x .venv/bin/python ] && PY=.venv/bin/python; exec $PY manage.py runserver 127.0.0.1:{port}'
install = "brew install python"
db = "postgres"
[django.detect]
files = ["manage.py"]
[django.env]
PYTHONUNBUFFERED = "1"
DJANGO_ALLOWED_HOSTS = "{site}.test,127.0.0.1,localhost"

# uvicorn does not check Host. `main:app` is the convention; `app/main.py` too.
[fastapi]
label = "FastAPI (uvicorn)"
priority = 30
command = 'PY=python3; [ -x .venv/bin/python ] && PY=.venv/bin/python; M=main; [ -f main.py ] || M=app.main; exec $PY -m uvicorn $M:app --reload --host 127.0.0.1 --port {port}'
install = "pip install fastapi uvicorn"
[fastapi.detect]
any = [
  { file = "requirements.txt", text = "fastapi" },
  { file = "pyproject.toml", text = "fastapi" },
  { file = "Pipfile", text = "fastapi" },
]
[fastapi.env]
PYTHONUNBUFFERED = "1"

# `flask run` finds app.py / wsgi.py by itself. Flask only checks Host when
# SERVER_NAME or TRUSTED_HOSTS is configured.
[flask]
label = "Flask"
priority = 25
command = 'PY=python3; [ -x .venv/bin/python ] && PY=.venv/bin/python; exec $PY -m flask run --host 127.0.0.1 --port {port}'
install = "pip install flask"
[flask.detect]
any = [
  { file = "requirements.txt", text = "flask" },
  { file = "pyproject.toml", text = "flask" },
  { file = "Pipfile", text = "flask" },
]
[flask.env]
FLASK_DEBUG = "1"
PYTHONUNBUFFERED = "1"

# Rails runs Puma (Rails' own default server) on the allocated port, behind
# the proxy as <site>.test. `.test` is on Rails' development allow-list, so
# `config.hosts` needs no change. A stale server.pid from a killed run would
# make Rails refuse to boot, so it is cleared first. The database comes from
# DATABASE_URL (`db_env = "rails"`), only when the Gemfile uses pg or mysql2.
[rails]
label = "Ruby on Rails"
priority = 60
command = 'rm -f tmp/pids/server.pid; if [ -x bin/rails ]; then exec bin/rails server -b 127.0.0.1 -p {port}; else exec bundle exec rails server -b 127.0.0.1 -p {port}; fi'
idle_timeout = 3600
ready = "tcp"
db = "postgres"
db_env = "rails"
install = "paddock runtime install ruby 3.3"
[rails.detect]
files = ["Gemfile", "config/application.rb"]
any = [{ file = "Gemfile", text = "rails" }]
[rails.env]
RAILS_ENV = "development"
RAILS_LOG_TO_STDOUT = "1"
RAILS_DEVELOPMENT_HOSTS = "{site}.test"

[rack]
label = "Rack"
command = "bundle exec rackup --host 127.0.0.1 -p {port}"
install = "paddock runtime install ruby 3.3"
[rack.detect]
files = ["Gemfile", "config.ru"]

# Node dev servers. `{pm_run}` is `npm run`, `pnpm run`, `yarn run` or `bun run`,
# whichever the project uses, and `{pm_sep}` is npm's `--`. Each one gets its own
# port and a `<site>.test` host. Vite refuses hosts it does not know, so the
# site name is added to its allow-list.
[nextjs]
label = "Next.js"
priority = 50
command = "{pm_run} dev {pm_sep} --port {port} --hostname 127.0.0.1"
idle_timeout = 3600
install = "paddock runtime install node lts"
[nextjs.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"next"' }]

[nuxt]
label = "Nuxt"
priority = 50
command = "{pm_run} dev {pm_sep} --port {port} --host 127.0.0.1"
idle_timeout = 3600
install = "paddock runtime install node lts"
[nuxt.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"nuxt"' }]
[nuxt.env]
__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS = "{site}.test"

[vite]
label = "Vite"
priority = 40
command = "{pm_run} dev {pm_sep} --host 127.0.0.1 --port {port} --strictPort"
idle_timeout = 3600
install = "paddock runtime install node lts"
[vite.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"vite"' }]
[vite.env]
__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS = "{site}.test"

# A plain Node server (Express, Fastify, Koa...) that reads PORT.
[node-server]
label = "Node server"
priority = 30
command = 'if grep -q "\"dev\"[[:space:]]*:" package.json; then exec {pm_run} dev; else exec {pm_run} start; fi'
idle_timeout = 3600
install = "paddock runtime install node lts"
[node-server.detect]
files = ["package.json"]
any = [
  { file = "package.json", text = '"express"' },
  { file = "package.json", text = '"fastify"' },
  { file = "package.json", text = '"koa"' },
  { file = "package.json", text = '"hono"' },
]
[node-server.env]
HOST = "127.0.0.1"

[bun]
label = "Bun"
command = "bun run dev"
install = "brew install oven-sh/bun/bun"
[bun.detect]
any = [{ file = "bun.lockb" }, { file = "bun.lock" }, { file = "bunfig.toml" }]

# Sinatra (4.1+ allows `.test` in development; older ones do not check Host).
[sinatra]
label = "Sinatra"
priority = 45
command = 'if [ -f config.ru ]; then exec bundle exec rackup --host 127.0.0.1 -p {port}; else exec bundle exec ruby app.rb -o 127.0.0.1 -p {port}; fi'
install = "paddock runtime install ruby 3.3"
[sinatra.detect]
files = ["Gemfile"]
any = [{ file = "Gemfile", text = "sinatra" }]
[sinatra.env]
APP_ENV = "development"

# More Node frameworks. SvelteKit, Astro, Remix and React Router are Vite
# apps, so the Vite host allow-list variable covers them.
[sveltekit]
label = "SvelteKit"
priority = 55
command = "{pm_run} dev {pm_sep} --host 127.0.0.1 --port {port} --strictPort"
idle_timeout = 3600
install = "paddock runtime install node lts"
[sveltekit.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"@sveltejs/kit"' }]
[sveltekit.env]
__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS = "{site}.test"

[astro]
label = "Astro"
priority = 55
command = "{pm_run} dev {pm_sep} --host 127.0.0.1 --port {port}"
idle_timeout = 3600
install = "paddock runtime install node lts"
[astro.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"astro"' }]
[astro.env]
__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS = "{site}.test"

[remix]
label = "Remix / React Router"
priority = 55
command = "{pm_run} dev {pm_sep} --host 127.0.0.1 --port {port}"
idle_timeout = 3600
install = "paddock runtime install node lts"
[remix.detect]
files = ["package.json"]
any = [
  { file = "package.json", text = '"@remix-run/dev"' },
  { file = "package.json", text = '"@react-router/dev"' },
]
[remix.env]
__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS = "{site}.test"

# NestJS: `start:dev` is the watch mode every Nest project ships. The app reads
# PORT in main.ts (`app.listen(process.env.PORT ?? 3000)`).
[nestjs]
label = "NestJS"
priority = 40
command = "{pm_run} start:dev"
idle_timeout = 3600
install = "paddock runtime install node lts"
[nestjs.detect]
files = ["package.json"]
any = [{ file = "package.json", text = '"@nestjs/core"' }]
[nestjs.env]
HOST = "127.0.0.1"

# Deno. Deno apps read PORT with `Deno.serve({ port })`; Fresh 1.x ignores it
# and needs `port = 8000` in a custom adapter (not verified here).
[deno]
label = "Deno"
priority = 20
command = "deno task dev"
idle_timeout = 3600
install = "brew install deno"
[deno.detect]
any = [{ file = "deno.json" }, { file = "deno.jsonc" }]
[deno.env]
HOST = "127.0.0.1"

[fresh]
label = "Fresh (Deno)"
priority = 40
command = "deno task dev"
idle_timeout = 3600
install = "brew install deno"
[fresh.detect]
any = [
  { file = "deno.json", text = "fresh" },
  { file = "deno.jsonc", text = "fresh" },
]
[fresh.env]
HOST = "127.0.0.1"

# Go web frameworks: `go run .` (or `air` when the project has .air.toml). They
# choose their own address, so every common name for it is exported.
[gin]
label = "Gin"
priority = 20
command = 'if [ -f .air.toml ] && command -v air >/dev/null 2>&1; then exec air; else exec go run .; fi'
progress = "go"
install = "paddock go install"
[gin.detect]
files = ["go.mod"]
any = [{ file = "go.mod", text = "github.com/gin-gonic/gin" }]
[gin.env]
GIN_MODE = "debug"
HOST = "127.0.0.1"
ADDR = "127.0.0.1:{port}"

[echo]
label = "Echo"
priority = 20
command = 'if [ -f .air.toml ] && command -v air >/dev/null 2>&1; then exec air; else exec go run .; fi'
progress = "go"
install = "paddock go install"
[echo.detect]
files = ["go.mod"]
any = [{ file = "go.mod", text = "github.com/labstack/echo" }]
[echo.env]
HOST = "127.0.0.1"
ADDR = "127.0.0.1:{port}"

[fiber]
label = "Fiber"
priority = 20
command = 'if [ -f .air.toml ] && command -v air >/dev/null 2>&1; then exec air; else exec go run .; fi'
progress = "go"
install = "paddock go install"
[fiber.detect]
files = ["go.mod"]
any = [{ file = "go.mod", text = "github.com/gofiber/fiber" }]
[fiber.env]
HOST = "127.0.0.1"
ADDR = "127.0.0.1:{port}"

[chi]
label = "Chi"
priority = 20
command = 'if [ -f .air.toml ] && command -v air >/dev/null 2>&1; then exec air; else exec go run .; fi'
progress = "go"
install = "paddock go install"
[chi.detect]
files = ["go.mod"]
any = [{ file = "go.mod", text = "github.com/go-chi/chi" }]
[chi.env]
HOST = "127.0.0.1"
ADDR = "127.0.0.1:{port}"

# Rust web frameworks. Rocket reads ROCKET_ADDRESS / ROCKET_PORT itself; Axum
# and Actix take their address from the app, so the common names are exported.
[axum]
label = "Axum"
priority = 20
command = "cargo run"
progress = "cargo"
db = "postgres"
db_env = "url"
idle_timeout = 3600
install = "paddock rust install"
[axum.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "axum" }]
[axum.env]
BIND_ADDR = "127.0.0.1:{port}"
HOST = "127.0.0.1"

[actix]
label = "Actix Web"
priority = 20
command = "cargo run"
progress = "cargo"
db = "postgres"
db_env = "url"
idle_timeout = 3600
install = "paddock rust install"
[actix.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "actix-web" }]
[actix.env]
BIND_ADDR = "127.0.0.1:{port}"
HOST = "127.0.0.1"

[rocket]
label = "Rocket"
priority = 20
command = "cargo run"
progress = "cargo"
db = "postgres"
db_env = "url"
idle_timeout = 3600
install = "paddock rust install"
[rocket.detect]
files = ["Cargo.toml"]
any = [{ file = "Cargo.toml", text = "rocket =" }]
[rocket.env]
ROCKET_ADDRESS = "127.0.0.1"
ROCKET_PORT = "{port}"

# Phoenix. A fresh app's config/dev.exs pins port 4000 and ignores PORT; change
# it to `port: String.to_integer(System.get_env("PORT") || "4000")` (see
# docs/site-types.md). dev.exs ships `check_origin: false`, so the .test host
# and the live-reload websocket work.
[phoenix]
label = "Phoenix"
priority = 40
command = "mix phx.server"
db = "postgres"
db_env = "url"
idle_timeout = 3600
install = "brew install elixir"
[phoenix.detect]
files = ["mix.exs"]
any = [{ file = "mix.exs", text = ":phoenix" }]
[phoenix.env]
MIX_ENV = "dev"
PHX_HOST = "{site}.test"

# Spring Boot: relaxed binding turns SERVER_PORT / SERVER_ADDRESS into
# server.port / server.address. Wrapper scripts win over a system Maven/Gradle.
[spring-boot]
label = "Spring Boot"
priority = 40
command = 'if [ -x ./mvnw ]; then exec ./mvnw spring-boot:run; elif [ -f pom.xml ]; then exec mvn spring-boot:run; elif [ -x ./gradlew ]; then exec ./gradlew bootRun; else exec gradle bootRun; fi'
idle_timeout = 3600
install = "brew install openjdk maven"
[spring-boot.detect]
any = [
  { file = "pom.xml", text = "spring-boot" },
  { file = "build.gradle", text = "spring-boot" },
  { file = "build.gradle.kts", text = "spring-boot" },
]
[spring-boot.env]
SERVER_PORT = "{port}"
SERVER_ADDRESS = "127.0.0.1"
SERVER_FORWARD_HEADERS_STRATEGY = "framework"

# ASP.NET Core. `--no-launch-profile` keeps launchSettings.json from
# overriding ASPNETCORE_URLS. AllowedHosts is `*` in the default template.
[aspnet]
label = "ASP.NET Core"
priority = 40
command = "dotnet watch run --no-launch-profile"
idle_timeout = 3600
install = "brew install dotnet"
[aspnet.detect]
any = [{ file = "*.csproj", text = "Microsoft.NET.Sdk.Web" }]
[aspnet.env]
ASPNETCORE_URLS = "http://127.0.0.1:{port}"
ASPNETCORE_ENVIRONMENT = "Development"
DOTNET_WATCH_SUPPRESS_LAUNCH_BROWSER = "1"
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

/// What `paddock rust install` runs. rustup itself is bootstrapped only when it is
/// missing; the toolchain is then installed through it, so paddock never vendors a
/// compiler. `cli_crate` is a community framework's CLI crate (`ruskit`,
/// `renox-cli`); the official `laravel` CLI is not a crate, see
/// [`LARAVEL_INSTALL_SH`].
pub fn rust_install_steps(
    have_rustup: bool,
    toolchain: &str,
    cli_crate: Option<&str>,
) -> Vec<Step> {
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
    if let Some(c) = cli_crate {
        steps.push(Step {
            label: format!("Install the {c} CLI"),
            program: "cargo".into(),
            args: vec!["install".into(), "--locked".into(), c.into()],
        });
    }
    steps
}

/// The community Rust framework CLIs `paddock rust install --with` knows, as
/// `(name, crate)`. Crate names are from docs.rs (`ruskit` ships the
/// `cargo-kit` binary; `renox-cli` ships `rnx`).
pub const RUST_CLI_CRATES: &[(&str, &str)] = &[("ruskit", "ruskit"), ("renox", "renox-cli")];

/// The official installer for the `laravel` CLI (laravel.com/go/docs/installation).
/// paddock shows this and asks before running it; it never pipes it silently.
pub const LARAVEL_INSTALL_SH: &str = "curl -fsSL https://laravel.com/install.sh | sh";

/// Where the official installer puts the CLI. Herd and the old Composer
/// installer also provide a `laravel`, so paddock names this path explicitly.
pub fn laravel_cli_path(home: &Path) -> std::path::PathBuf {
    home.join(".laravel/bin/laravel")
}

/// What `paddock go install` runs: air (hot reload) through the Go toolchain.
/// `github.com/air-verse/air` is the repo Goravel's docs point at.
pub fn go_install_steps(want_air: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    if want_air {
        steps.push(Step {
            label: "Install air (hot reload)".into(),
            program: "go".into(),
            args: vec!["install".into(), "github.com/air-verse/air@latest".into()],
        });
    }
    steps
}

/// A `major.minor` out of `go version go1.27.1 darwin/arm64` or
/// `rustc 1.99.0 (...)`.
pub fn parse_version(out: &str) -> Option<(u32, u32)> {
    let tok = out.split_whitespace().find_map(|t| {
        let t = t.strip_prefix("go").unwrap_or(t);
        let mut it = t.split('.');
        let a = it.next()?.parse::<u32>().ok()?;
        let b = it.next()?.parse::<u32>().ok()?;
        Some((a, b))
    })?;
    Some(tok)
}

/// Minimum toolchain per official framework, from its installation page.
pub fn min_toolchain(adapter: &str) -> Option<(&'static str, (u32, u32))> {
    match adapter {
        "laravel-go" => Some(("Go", (1, 27))),
        "laravel-rust" => Some(("Rust", (1, 99))),
        _ => None,
    }
}

/// A Rails command to run in the project directory, through the project's
/// binstub when it has one, else Bundler (`bundle exec rails`). The caller puts
/// the project's managed Ruby on `PATH`.
pub fn rails_step(project: &Path, args: &[String]) -> Step {
    let binstub = project.join("bin").join("rails");
    let (program, mut a) = if binstub.is_file() {
        ("bin/rails".to_string(), vec![])
    } else {
        (
            "bundle".to_string(),
            vec!["exec".to_string(), "rails".to_string()],
        )
    };
    a.extend(args.iter().cloned());
    Step {
        label: format!("{program} {}", a.join(" ")),
        program,
        args: a,
    }
}

/// `rails db <task>` helpers: the friendly names `paddock rails db` accepts and
/// the rake task each runs.
pub fn rails_db_task(name: &str) -> Option<&'static str> {
    match name {
        "create" => Some("db:create"),
        "migrate" => Some("db:migrate"),
        "rollback" => Some("db:rollback"),
        "seed" => Some("db:seed"),
        "setup" => Some("db:setup"),
        "reset" => Some("db:reset"),
        "drop" => Some("db:drop"),
        "prepare" => Some("db:prepare"),
        "status" => Some("db:migrate:status"),
        "schema" => Some("db:schema:load"),
        _ => None,
    }
}

/// The framework's own console, as a command to run in the project directory:
/// `laravel <args>` through the official CLI when installed (the docs: run
/// console commands "through `laravel`"), else the documented fallback
/// (`go run . <args>` / `cargo run -- <args>`). Community frameworks use their
/// own front ends. `None` for adapters with no console.
pub fn console_step(adapter: &str, laravel_cli: Option<&Path>, args: &[String]) -> Option<Step> {
    let step = |program: &str, pre: &[&str]| {
        let mut a: Vec<String> = pre.iter().map(|s| s.to_string()).collect();
        a.extend(args.iter().cloned());
        Step {
            label: format!("{program} {}", a.join(" ")),
            program: program.to_string(),
            args: a,
        }
    };
    match adapter {
        "laravel-go" | "laravel-rust" => Some(match laravel_cli {
            Some(cli) => step(&cli.to_string_lossy(), &[]),
            None if adapter == "laravel-go" => step("go", &["run", "."]),
            None => step("cargo", &["run", "--"]),
        }),
        // Goravel: `go run . artisan list` (goravel.dev artisan docs).
        "goravel" => Some(step("go", &["run", ".", "artisan"])),
        // Ruskit: `cargo kit migrate`, `cargo kit make:model Post`, ...
        "ruskit" => Some(step("cargo", &["kit"])),
        // Renox: `rnx route:list`, `rnx migrate`, ...
        "renox" => Some(step("rnx", &[])),
        _ => None,
    }
}

// ---- .env and database wiring ----

/// A value from a project's `.env` (last assignment wins, quotes stripped).
pub fn dotenv_get(project: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(project.join(".env")).ok()?;
    let mut found = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == key {
                let v = v.trim().trim_matches(|c| c == '"' || c == '\'');
                found = Some(v.to_string());
            }
        }
    }
    found
}

/// The `DATABASE_URL` a fresh Laravel Go/Rust app ships with (installation docs).
pub const INSTALLER_DATABASE_URL: &str = "postgres://postgres@127.0.0.1/laravel";

/// Whether paddock should provide the database env: only when the project has not
/// chosen one. A `.env` that is missing the setting, blank, or still the
/// installer default is paddock's to fill in; a real URL (or SQLite) is the user's.
pub fn wants_db_env(style: &str, project: &Path) -> bool {
    match style {
        "url" | "url+conn" => match dotenv_get(project, "DATABASE_URL") {
            None => true,
            Some(v) => v.is_empty() || v == INSTALLER_DATABASE_URL,
        },
        // Rails reads DATABASE_URL from the process environment, not `.env`,
        // and only wires up when the Gemfile has a server database gem (a
        // SQLite app must be left on SQLite).
        "rails" => {
            rails_engine(project).is_some()
                && dotenv_get(project, "DATABASE_URL").is_none_or(|v| v.is_empty())
        }
        "dotenv" => dotenv_get(project, "DB_HOST")
            .map(|v| v.is_empty())
            .unwrap_or(true),
        _ => false,
    }
}

/// Which local engine a Rails project's Gemfile asks for: `pg` is Postgres,
/// `mysql2`/`trilogy` is MySQL. `None` for SQLite or anything else.
pub fn rails_engine(project: &Path) -> Option<&'static str> {
    let text = std::fs::read_to_string(project.join("Gemfile")).ok()?;
    let has = |gem: &str| {
        text.lines().any(|l| {
            let l = l.trim();
            !l.starts_with('#')
                && (l.contains(&format!("gem \"{gem}\"")) || l.contains(&format!("gem '{gem}'")))
        })
    };
    if has("pg") {
        Some("postgres")
    } else if has("mysql2") || has("trilogy") {
        Some("mysql")
    } else {
        None
    }
}

/// Database variables for a local service. `engine` is the catalog engine
/// (`postgres`, `mysql`, `mariadb`); credentials match `paddock services --json`
/// (`postgres`/`root`, no password).
pub fn db_env_vars(
    style: &str,
    engine: &str,
    port: u16,
    database: &str,
) -> BTreeMap<String, String> {
    let (scheme, user, laravel_conn, rust_conn) = match engine {
        "mysql" => ("mysql", "root", "mysql", "mysql"),
        "mariadb" => ("mysql", "root", "mariadb", "mysql"),
        _ => ("postgres", "postgres", "pgsql", "postgres"),
    };
    let mut m = BTreeMap::new();
    let mut put = |k: &str, v: String| {
        m.insert(k.to_string(), v);
    };
    match style {
        "dotenv" => {
            put("DB_CONNECTION", laravel_conn.into());
            put("DB_HOST", "127.0.0.1".into());
            put("DB_PORT", port.to_string());
            put("DB_DATABASE", database.into());
            put("DB_USERNAME", user.into());
            put("DB_PASSWORD", String::new());
        }
        // Rails' own scheme names (`postgresql://`, `mysql2://`).
        "rails" => {
            let scheme = if scheme == "mysql" {
                "mysql2"
            } else {
                "postgresql"
            };
            put(
                "DATABASE_URL",
                format!("{scheme}://{user}@127.0.0.1:{port}/{database}"),
            );
        }
        "url" | "url+conn" => {
            put(
                "DATABASE_URL",
                format!("{scheme}://{user}@127.0.0.1:{port}/{database}"),
            );
            if style == "url+conn" {
                put("DB_CONNECTION", rust_conn.into());
            }
        }
        _ => {}
    }
    m
}

// ---- go output ----

/// What a Go build has said so far, for the interim page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoProgress {
    /// `go: downloading` lines seen (modules being fetched).
    pub downloading: usize,
    /// The module or package most recently mentioned.
    pub current: Option<String>,
    /// Compiler diagnostics, each with its `# package` heading.
    pub errors: Vec<String>,
    /// The server (or air) said it is running.
    pub running: bool,
}

/// Read Go's module downloads and compile errors out of captured output. A
/// `# pkg` heading followed by `file.go:L:C: message` lines is one error block;
/// a later `running...` (air) or `listening` line supersedes earlier errors.
pub fn go_progress(output: &str) -> GoProgress {
    let text = strip_ansi(output);
    let mut p = GoProgress::default();
    let mut heading: Option<String> = None;
    let mut block: Option<String> = None;

    fn flush(block: &mut Option<String>, p: &mut GoProgress) {
        if let Some(b) = block.take() {
            p.errors.push(b);
        }
    }
    let is_diag = |l: &str| {
        let mut it = l.splitn(4, ':');
        match (it.next(), it.next(), it.next()) {
            (Some(f), Some(line), Some(_)) => {
                f.ends_with(".go") && line.trim().parse::<u32>().is_ok()
            }
            _ => false,
        }
    };
    for raw in text.lines() {
        let line = raw.trim_end();
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("go: downloading ") {
            p.downloading += 1;
            p.current = Some(rest.trim().to_string());
        } else if let Some(h) = t.strip_prefix("# ") {
            flush(&mut block, &mut p);
            heading = Some(h.trim().to_string());
            p.current = heading.clone();
        } else if is_diag(t) || t.starts_with("go: ") && t.contains("error") {
            let h = heading
                .clone()
                .map(|h| format!("# {h}\n"))
                .unwrap_or_default();
            match block.as_mut() {
                Some(b) => {
                    b.push('\n');
                    b.push_str(t);
                }
                None => block = Some(format!("{h}{t}")),
            }
        } else if t.starts_with("running...")
            || t.contains("listening on")
            || t.contains("Listening on")
        {
            flush(&mut block, &mut p);
            p.errors.clear();
            p.running = true;
        } else if t.starts_with("building...") {
            flush(&mut block, &mut p);
            p.errors.clear();
            p.running = false;
        } else if t.is_empty() {
            flush(&mut block, &mut p);
        } else if let Some(b) = block.as_mut() {
            // Continuation of a multi-line diagnostic.
            if line.starts_with('\t') || line.starts_with(' ') {
                b.push('\n');
                b.push_str(t);
            } else {
                flush(&mut block, &mut p);
            }
        }
    }
    flush(&mut block, &mut p);
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn project(files: &[(&str, &str)]) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "paddock-adapter-{}-{}",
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

    const LGO_MOD: &str = "module app\n\ngo 1.27\n\nrequire go.laravel.com/laravel v0.1.0\n";
    const LGO_MAIN: &str = "package main\n\nfunc main() { laravel.Run(bootstrap.Options()) }\n";

    fn laravel_go() -> Vec<(&'static str, &'static str)> {
        vec![
            ("go.mod", LGO_MOD),
            ("main.go", LGO_MAIN),
            ("bootstrap/app.go", "package bootstrap"),
        ]
    }

    #[test]
    fn builtins_parse_and_validate() {
        let b = builtin();
        for name in [
            "laravel-go",
            "laravel-rust",
            "goravel",
            "ruskit",
            "renox",
            "go",
            "rust",
            "django",
            "fastapi",
            "rails",
            "rack",
            "bun",
            "nextjs",
            "nuxt",
            "vite",
            "node-server",
            "sinatra",
            "flask",
            "gin",
            "axum",
            "phoenix",
            "spring-boot",
            "aspnet",
        ] {
            assert!(b.contains_key(name), "missing preset {name}");
        }
        let lr = &b["laravel-rust"];
        assert!(lr.command.contains("laravel\" dev"));
        assert_eq!(lr.db.as_deref(), Some("postgres"));
        assert_eq!(lr.db_env, "url+conn");
        assert_eq!(lr.progress_kind(), Progress::Cargo);
        assert_eq!(lr.readiness(), Ready::Http("/up".into()));
        assert_eq!(b["laravel-go"].progress_kind(), Progress::Go);
        assert_eq!(b["goravel"].env["APP_HOST"], "127.0.0.1");
        assert_eq!(b["renox"].port, Some(3000));
    }

    #[test]
    fn laravel_go_needs_its_structure_not_just_go_mod() {
        assert_eq!(detected(&laravel_go()).as_deref(), Some("laravel-go"));
        // Plain Go module: the generic preset, never the framework.
        assert_eq!(
            detected(&[("go.mod", "module x"), ("main.go", "package main")]).as_deref(),
            Some("go")
        );
        // main.go that does not call laravel.Run.
        let mut f = laravel_go();
        f[1] = ("main.go", "package main\nfunc main(){}");
        assert_eq!(detected(&f).as_deref(), Some("go"));
        // Missing bootstrap/app.go.
        f = laravel_go();
        f.pop();
        assert_eq!(detected(&f).as_deref(), Some("go"));
    }

    #[test]
    fn laravel_rust_needs_the_crate_and_app_rs() {
        let cargo = "[package]\nname=\"x\"\n[dependencies]\nlaravel-rust = { version = \"0.1\", features = [\"database-postgres\"] }\n";
        assert_eq!(
            detected(&[("Cargo.toml", cargo), ("src/app.rs", ""), ("build.rs", "")]).as_deref(),
            Some("laravel-rust")
        );
        // The crate without src/app.rs is not a Laravel app skeleton.
        assert_eq!(detected(&[("Cargo.toml", cargo)]).as_deref(), Some("rust"));
        assert_eq!(
            detected(&[("Cargo.toml", "[dependencies]\naxum=\"0.7\"\n")]).as_deref(),
            Some("axum")
        );
        assert_eq!(detected(&[("src/app.rs", "")]), None);
    }

    #[test]
    fn community_frameworks_are_detected_by_dependency() {
        assert_eq!(
            detected(&[
                (
                    "go.mod",
                    "module x\nrequire github.com/goravel/framework v1.18.1\n"
                ),
                ("main.go", "package main")
            ])
            .as_deref(),
            Some("goravel")
        );
        assert_eq!(
            detected(&[("Cargo.toml", "[dependencies]\nruskit = \"0.1.5\"\n")]).as_deref(),
            Some("ruskit")
        );
        assert_eq!(
            detected(&[("Cargo.toml", "[dependencies]\nrenox = \"1\"\n")]).as_deref(),
            Some("renox")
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
            detected(&[
                ("Gemfile", "gem 'rails', '~> 8.0'"),
                ("config/application.rb", "")
            ])
            .as_deref(),
            Some("rails")
        );
        assert_eq!(
            detected(&[("Gemfile", ""), ("config.ru", "")]).as_deref(),
            Some("rack")
        );
        assert_eq!(
            detected(&[("Cargo.toml", "[package]\nname=\"x\"\n")]).as_deref(),
            Some("rust")
        );
        assert_eq!(detected(&[("bun.lock", "")]).as_deref(), Some("bun"));
        assert_eq!(detected(&[("package.json", "{}")]), None);
    }

    /// One fixture project per framework: (adapter, files). Detection must pick
    /// exactly that adapter, and the adapter must bind loopback on its port.
    fn framework_fixtures() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
        let pkg = |dep: &str| -> &'static str {
            Box::leak(
                format!(r#"{{"scripts":{{"dev":"x","start":"y","start:dev":"z"}},"dependencies":{{{dep}}}}}"#)
                    .into_boxed_str(),
            )
        };
        vec![
            ("nextjs", vec![("package.json", pkg(r#""next":"15""#))]),
            (
                "nuxt",
                vec![("package.json", pkg(r#""nuxt":"3","vite":"6""#))],
            ),
            (
                "sveltekit",
                vec![("package.json", pkg(r#""@sveltejs/kit":"2","vite":"6""#))],
            ),
            (
                "remix",
                vec![("package.json", pkg(r#""@remix-run/dev":"2","vite":"6""#))],
            ),
            (
                "remix",
                vec![("package.json", pkg(r#""@react-router/dev":"7","vite":"6""#))],
            ),
            (
                "astro",
                vec![("package.json", pkg(r#""astro":"5","vite":"6""#))],
            ),
            (
                "vite",
                vec![("package.json", pkg(r#""vite":"6","react":"19""#))],
            ),
            (
                "node-server",
                vec![("package.json", pkg(r#""express":"4""#))],
            ),
            (
                "node-server",
                vec![("package.json", pkg(r#""fastify":"5""#))],
            ),
            ("node-server", vec![("package.json", pkg(r#""hono":"4""#))]),
            (
                "nestjs",
                vec![("package.json", pkg(r#""@nestjs/core":"11","express":"4""#))],
            ),
            (
                "fastapi",
                vec![("main.py", ""), ("requirements.txt", "fastapi\nuvicorn")],
            ),
            (
                "fastapi",
                vec![
                    ("app/main.py", ""),
                    ("pyproject.toml", "dependencies = [\"fastapi\"]"),
                ],
            ),
            (
                "flask",
                vec![("app.py", ""), ("requirements.txt", "Flask==3.0")],
            ),
            (
                "django",
                vec![
                    ("manage.py", ""),
                    ("requirements.txt", "django\nflask-cors"),
                ],
            ),
            (
                "gin",
                vec![
                    (
                        "go.mod",
                        "module x\nrequire github.com/gin-gonic/gin v1.10.0",
                    ),
                    ("main.go", ""),
                ],
            ),
            (
                "echo",
                vec![(
                    "go.mod",
                    "module x\nrequire github.com/labstack/echo/v4 v4.12.0",
                )],
            ),
            (
                "fiber",
                vec![(
                    "go.mod",
                    "module x\nrequire github.com/gofiber/fiber/v2 v2.52.0",
                )],
            ),
            (
                "chi",
                vec![(
                    "go.mod",
                    "module x\nrequire github.com/go-chi/chi/v5 v5.1.0",
                )],
            ),
            (
                "axum",
                vec![("Cargo.toml", "[dependencies]\naxum = \"0.8\"")],
            ),
            (
                "actix",
                vec![("Cargo.toml", "[dependencies]\nactix-web = \"4\"")],
            ),
            (
                "rocket",
                vec![("Cargo.toml", "[dependencies]\nrocket = \"0.5\"")],
            ),
            (
                "phoenix",
                vec![("mix.exs", "defp deps do [{:phoenix, \"~> 1.7\"}] end")],
            ),
            (
                "spring-boot",
                vec![(
                    "pom.xml",
                    "<parent><artifactId>spring-boot-starter-parent</artifactId></parent>",
                )],
            ),
            (
                "spring-boot",
                vec![(
                    "build.gradle.kts",
                    "id(\"org.springframework.boot\") // spring-boot",
                )],
            ),
            (
                "aspnet",
                vec![(
                    "Web.csproj",
                    "<Project Sdk=\"Microsoft.NET.Sdk.Web\"></Project>",
                )],
            ),
            (
                "rails",
                vec![("Gemfile", "gem \"rails\""), ("config/application.rb", "")],
            ),
            (
                "sinatra",
                vec![("Gemfile", "gem \"sinatra\""), ("app.rb", "")],
            ),
            ("rack", vec![("Gemfile", "gem \"rack\""), ("config.ru", "")]),
            (
                "fresh",
                vec![("deno.json", r#"{"imports":{"fresh":"jsr:@fresh/core"}}"#)],
            ),
            (
                "deno",
                vec![("deno.json", r#"{"tasks":{"dev":"deno run main.ts"}}"#)],
            ),
            ("bun", vec![("bun.lock", "")]),
            ("go", vec![("go.mod", "module x"), ("main.go", "")]),
        ]
    }

    #[test]
    fn every_framework_is_detected_and_binds_loopback_on_its_port() {
        let b = builtin();
        for (want, files) in framework_fixtures() {
            let dir = project(&files);
            let (name, a) = detect(&dir, &b).unwrap_or_else(|| panic!("{want}: nothing detected"));
            assert_eq!(name, want, "fixture for {want} detected as {name}");
            let cmd = a.render_command("shop", &dir, 4321);
            let env = a.render_env("shop", &dir, 4321);
            let all = format!("{cmd} {env:?}");
            assert!(
                !all.contains("{port}") && !all.contains("{site}") && !all.contains("{path}"),
                "{want}: placeholder left in {all}"
            );
            assert!(
                !all.contains("0.0.0.0"),
                "{want} binds every interface: {all}"
            );
            if a.port.is_none() {
                assert!(
                    all.contains("4321"),
                    "{want}: port never reaches the process: {all}"
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn dev_servers_that_check_the_host_are_told_the_site_name() {
        let b = builtin();
        let dir = project(&[("package.json", "{}")]);
        for n in ["vite", "nuxt", "sveltekit", "astro", "remix"] {
            assert_eq!(
                b[n].render_env("shop", &dir, 1)["__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS"],
                "shop.test",
                "{n}"
            );
        }
        assert_eq!(
            b["rails"].render_env("shop", &dir, 1)["RAILS_DEVELOPMENT_HOSTS"],
            "shop.test"
        );
        assert!(
            b["django"].render_env("shop", &dir, 1)["DJANGO_ALLOWED_HOSTS"].contains("shop.test")
        );
        assert_eq!(
            b["phoenix"].render_env("shop", &dir, 1)["PHX_HOST"],
            "shop.test"
        );
        assert_eq!(
            b["rocket"].render_env("shop", &dir, 1)["ROCKET_ADDRESS"],
            "127.0.0.1"
        );
        assert_eq!(
            b["aspnet"].render_env("shop", &dir, 7)["ASPNETCORE_URLS"],
            "http://127.0.0.1:7"
        );
        assert_eq!(
            b["spring-boot"].render_env("shop", &dir, 7)["SERVER_PORT"],
            "7"
        );
        assert_eq!(
            b["spring-boot"].render_env("shop", &dir, 7)["SERVER_ADDRESS"],
            "127.0.0.1"
        );
    }

    #[test]
    fn precedence_between_overlapping_frameworks() {
        let pkg = |d: &str| format!(r#"{{"dependencies":{{{d}}}}}"#);
        // A Vite-based meta-framework is that framework, not plain Vite.
        assert_eq!(
            detected(&[(
                "package.json",
                &pkg(r#""astro":"5","vite":"6","express":"4""#)
            )])
            .as_deref(),
            Some("astro")
        );
        // Django wins over a Flask mention (flask-cors) and over FastAPI.
        assert_eq!(
            detected(&[
                ("manage.py", ""),
                ("requirements.txt", "flask-cors\nfastapi")
            ])
            .as_deref(),
            Some("django")
        );
        // A community Rust framework beats the generic web-framework presets.
        assert_eq!(
            detected(&[("Cargo.toml", "renox = \"1\"\naxum = \"0.8\"")]).as_deref(),
            Some("renox")
        );
        // Rails beats Sinatra and Rack when all three are present.
        assert_eq!(
            detected(&[
                ("Gemfile", "gem \"rails\"\ngem \"sinatra\""),
                ("config/application.rb", ""),
                ("config.ru", "")
            ])
            .as_deref(),
            Some("rails")
        );
        // Not frameworks.
        assert_eq!(detected(&[("requirements.txt", "requests")]), None);
        assert_eq!(detected(&[("pom.xml", "<project/>")]), None);
        assert_eq!(
            detected(&[("Cargo.toml", "[dependencies]\nserde = \"1\"")]).as_deref(),
            Some("rust")
        );
    }

    #[test]
    fn wildcard_markers_match_one_folder_and_nothing_else() {
        let dir = project(&[
            ("App.csproj", "Microsoft.NET.Sdk.Web"),
            ("sub/Other.csproj", "x"),
        ]);
        let m = |file: &str, text: Option<&str>| {
            Marker {
                file: file.into(),
                text: text.map(Into::into),
            }
            .matches(&dir)
        };
        assert!(m("*.csproj", None));
        assert!(m("*.csproj", Some("sdk.web")));
        assert!(!m("*.csproj", Some("Worker")));
        assert!(!m("*.sln", None));
        assert!(m("sub/*.csproj", None));
        assert!(!m("**.csproj", None));
        assert!(!m("a*b*c", None));
        // Never shorter than prefix + suffix.
        assert!(!m("App*App.csproj", None));
    }

    #[test]
    fn detect_a_site_that_is_a_php_project_is_left_to_php() {
        // Symfony, Laravel Octane and FrankenPHP are PHP: served by FPM or the
        // Octane runtime, never suggested an adapter (see registry::suggest_adapter).
        let dir = project(&[(
            "composer.json",
            r#"{"require":{"symfony/framework-bundle":"7"}}"#,
        )]);
        assert!(detect(&dir, &builtin()).is_none());
    }

    #[test]
    fn detects_node_frameworks_and_renders_the_package_manager() {
        let pkg = |deps: &str| format!(r#"{{"scripts":{{"dev":"x"}},"dependencies":{{{deps}}}}}"#);
        assert_eq!(
            detected(&[("package.json", &pkg(r#""next":"15""#))]).as_deref(),
            Some("nextjs")
        );
        assert_eq!(
            detected(&[("package.json", &pkg(r#""nuxt":"3""#))]).as_deref(),
            Some("nuxt")
        );
        assert_eq!(
            detected(&[("package.json", &pkg(r#""vite":"6""#))]).as_deref(),
            Some("vite")
        );
        assert_eq!(
            detected(&[("package.json", &pkg(r#""express":"4""#))]).as_deref(),
            Some("node-server")
        );
        // A bare package.json is not a site type.
        assert_eq!(detected(&[("package.json", "{}")]), None);

        let b = builtin();
        let dir = project(&[
            ("package.json", &pkg(r#""vite":"6""#)),
            ("pnpm-lock.yaml", ""),
        ]);
        assert_eq!(
            b["vite"].render_command("web", &dir, 4123),
            "pnpm run dev  --host 127.0.0.1 --port 4123 --strictPort"
        );
        assert_eq!(
            b["vite"].render_env("web", &dir, 4123)["__VITE_ADDITIONAL_SERVER_ALLOWED_HOSTS"],
            "web.test"
        );
        let npm = project(&[("package.json", "{}")]);
        assert!(b["nextjs"]
            .render_command("web", &npm, 4000)
            .starts_with("npm run dev -- --port 4000"));
        let bun = project(&[("package.json", "{}"), ("bun.lock", "")]);
        assert!(b["node-server"]
            .render_command("api", &bun, 1)
            .contains("bun run start"));
    }

    #[test]
    fn rails_wires_a_database_only_for_server_database_gems() {
        let pg = project(&[("Gemfile", "gem \"rails\"\ngem \"pg\", \"~> 1.1\"\n")]);
        assert_eq!(rails_engine(&pg), Some("postgres"));
        assert!(wants_db_env("rails", &pg));
        let my = project(&[("Gemfile", "gem 'mysql2'\n")]);
        assert_eq!(rails_engine(&my), Some("mysql"));
        let lite = project(&[("Gemfile", "gem 'rails'\ngem 'sqlite3'\n# gem 'pg'\n")]);
        assert_eq!(rails_engine(&lite), None);
        assert!(!wants_db_env("rails", &lite));
        // A DATABASE_URL the project chose is left alone.
        let own = project(&[
            ("Gemfile", "gem 'pg'"),
            (".env", "DATABASE_URL=postgres://me@db/app\n"),
        ]);
        assert!(!wants_db_env("rails", &own));
        let v = db_env_vars("rails", "postgres", 5432, "blog");
        assert_eq!(
            v["DATABASE_URL"],
            "postgresql://postgres@127.0.0.1:5432/blog"
        );
        let v = db_env_vars("rails", "mysql", 3306, "blog");
        assert_eq!(v["DATABASE_URL"], "mysql2://root@127.0.0.1:3306/blog");
    }

    #[test]
    fn rails_steps_prefer_the_binstub() {
        let with = project(&[("bin/rails", "#!/usr/bin/env ruby\n")]);
        let s = rails_step(&with, &["db:migrate".into()]);
        assert_eq!(
            (s.program.as_str(), s.args.as_slice()),
            ("bin/rails", &["db:migrate".to_string()][..])
        );
        let without = project(&[("Gemfile", "")]);
        let s = rails_step(&without, &["console".into()]);
        assert_eq!(s.program, "bundle");
        assert_eq!(s.args, ["exec", "rails", "console"]);
        assert_eq!(rails_db_task("migrate"), Some("db:migrate"));
        assert_eq!(rails_db_task("rm -rf"), None);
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
        let a = &builtin()["laravel-go"];
        let env = a.render_env("blog", Path::new("/p"), 4100);
        assert_eq!(env["SERVER_PORT"], "4100");
        assert_eq!(env["SERVER_HOST"], "127.0.0.1");
        assert_eq!(env["APP_URL"], "http://blog.test");
        assert_eq!(env["PORT"], "4100");
        let g = builtin()["goravel"].render_env("blog", Path::new("/p"), 4101);
        assert_eq!(g["APP_PORT"], "4101");
        let django = builtin()["django"].render_command("b", Path::new("/p"), 9);
        assert!(
            django.ends_with("manage.py runserver 127.0.0.1:9"),
            "{django}"
        );
        assert!(
            django.contains(".venv/bin/python"),
            "a project venv is preferred: {django}"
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
        let with = rust_install_steps(true, "stable", None);
        assert_eq!(with[0].program, "rustup");
        assert_eq!(with.len(), 2);
        let without = rust_install_steps(false, "stable", None);
        assert_eq!(without.len(), with.len() + 1);
        assert!(without[0].args[1].contains("sh.rustup.rs"));
        let cli = rust_install_steps(true, "stable", Some("renox-cli"));
        assert_eq!(
            cli.last().unwrap().args,
            vec!["install", "--locked", "renox-cli"]
        );
    }

    #[test]
    fn go_install_and_versions() {
        let s = go_install_steps(true);
        assert_eq!(
            s[0].args,
            vec!["install", "github.com/air-verse/air@latest"]
        );
        assert!(go_install_steps(false).is_empty());
        assert_eq!(
            parse_version("go version go1.27.1 darwin/arm64"),
            Some((1, 27))
        );
        assert_eq!(
            parse_version("rustc 1.99.0 (abc 2026-01-01)"),
            Some((1, 99))
        );
        assert_eq!(parse_version("nothing"), None);
        assert_eq!(min_toolchain("laravel-go"), Some(("Go", (1, 27))));
        assert_eq!(min_toolchain("go"), None);
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn console_commands_per_framework() {
        let cli = Path::new("/h/.laravel/bin/laravel");
        let s = console_step("laravel-go", Some(cli), &args(&["route:list"])).unwrap();
        assert_eq!(
            (s.program.as_str(), s.args.clone()),
            ("/h/.laravel/bin/laravel", args(&["route:list"]))
        );
        let s = console_step("laravel-go", None, &args(&["route:list"])).unwrap();
        assert_eq!(
            (s.program.as_str(), s.args),
            ("go", args(&["run", ".", "route:list"]))
        );
        let s = console_step("laravel-rust", None, &args(&["migrate"])).unwrap();
        assert_eq!(
            (s.program.as_str(), s.args),
            ("cargo", args(&["run", "--", "migrate"]))
        );
        let s = console_step("goravel", None, &args(&["make:controller", "Demo"])).unwrap();
        assert_eq!(
            s.args,
            args(&["run", ".", "artisan", "make:controller", "Demo"])
        );
        let s = console_step("ruskit", None, &args(&["migrate"])).unwrap();
        assert_eq!(
            (s.program.as_str(), s.args),
            ("cargo", args(&["kit", "migrate"]))
        );
        let s = console_step("renox", None, &args(&["route:list"])).unwrap();
        assert_eq!((s.program.as_str(), s.args), ("rnx", args(&["route:list"])));
        assert!(console_step("django", None, &[]).is_none());
        assert_eq!(
            laravel_cli_path(Path::new("/h")),
            Path::new("/h/.laravel/bin/laravel")
        );
    }

    #[test]
    fn db_env_respects_the_projects_own_choice() {
        let none = project(&[]);
        assert!(wants_db_env("url", &none));
        let default = project(&[(
            ".env",
            "DATABASE_URL=postgres://postgres@127.0.0.1/laravel\n",
        )]);
        assert!(wants_db_env("url+conn", &default));
        let sqlite = project(&[(".env", "DATABASE_URL=\"sqlite:storage/database.sqlite\"\n")]);
        assert!(!wants_db_env("url", &sqlite));
        let blank = project(&[(".env", "DB_HOST=\nDB_PORT=\n")]);
        assert!(wants_db_env("dotenv", &blank));
        let set = project(&[(".env", "# c\nDB_HOST=db.internal\n")]);
        assert!(!wants_db_env("dotenv", &set));
        assert!(!wants_db_env("", &none));
        assert_eq!(
            dotenv_get(&sqlite, "DATABASE_URL").as_deref(),
            Some("sqlite:storage/database.sqlite")
        );
        for d in [none, default, sqlite, blank, set] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn db_env_vars_per_style() {
        let u = db_env_vars("url+conn", "postgres", 5433, "blog");
        assert_eq!(u["DATABASE_URL"], "postgres://postgres@127.0.0.1:5433/blog");
        assert_eq!(u["DB_CONNECTION"], "postgres");
        let u = db_env_vars("url", "mysql", 3307, "blog");
        assert_eq!(u["DATABASE_URL"], "mysql://root@127.0.0.1:3307/blog");
        assert!(!u.contains_key("DB_CONNECTION"));
        let d = db_env_vars("dotenv", "postgres", 5432, "blog");
        assert_eq!(d["DB_CONNECTION"], "pgsql");
        assert_eq!(d["DB_DATABASE"], "blog");
        assert!(db_env_vars("", "postgres", 1, "x").is_empty());
    }

    #[test]
    fn go_progress_reads_downloads_and_compile_errors() {
        let log = "go: downloading github.com/x/y v1.2.3\ngo: downloading z.dev/q v0.1.0\n\
# app/handlers\nhandlers/post.go:12:3: undefined: foo\n\tmore detail\nhandlers/post.go:20:1: syntax error\n\n";
        let p = go_progress(log);
        assert_eq!(p.downloading, 2);
        assert_eq!(p.errors.len(), 1);
        assert!(p.errors[0].starts_with("# app/handlers"));
        assert!(p.errors[0].contains("post.go:12:3: undefined: foo"));
        assert!(p.errors[0].contains("more detail"));
        assert!(p.errors[0].contains("post.go:20:1"));
        assert_eq!(p.current.as_deref(), Some("app/handlers"));
        assert!(!p.running);
    }

    #[test]
    fn go_progress_clears_when_air_rebuilds_and_runs() {
        let log = "# app\nmain.go:3:1: boom\n\nbuilding...\nrunning...\n";
        let p = go_progress(log);
        assert!(p.running);
        assert!(p.errors.is_empty());
        let colored = go_progress("\u{1b}[31m# app\u{1b}[0m\nmain.go:3:1: boom\n");
        assert_eq!(colored.errors.len(), 1);
        assert!(go_progress("random chatter\n").errors.is_empty());
    }
}
