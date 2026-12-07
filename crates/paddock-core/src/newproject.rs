//! `paddock new`: the pure plan builder behind one-click project creation.
//!
//! Nothing here touches the disk (except the read-only [`dir_check`]) or runs a
//! process. Given what the user asked for ([`Options`]) and what the machine has
//! ([`Machine`]), [`build`] returns an ordered list of [`Step`]s that the `paddock`
//! binary executes. Every step is either an external command or one of a few
//! tiny in-process file actions, so the whole recipe can be unit tested, shown
//! as a dry run, and rendered as a progress checklist by the desktop app.
//!
//! Flags used below were checked against each tool's own `--help` where the
//! tool exists locally: `laravel new` (installer 5.x: `--react|--vue|--livewire`,
//! `--database`, `--npm`, `--no-boost`, `--force`, `-n`), `composer
//! create-project`, `wp core download --path`, `wp config create ... --skip-check`.
//! Not verified (tool absent): `laravel new --go|--rust` (taken from the existing
//! `paddock laravel new` helper). The JavaScript scaffolders' flags are each
//! tool's own `--help` (create-next-app, create-vite, create-nuxt, `sv create`,
//! create-astro, `nest new`), and `uvx fastapi-new` is the FastAPI team's.
//! Flask, Go and Axum ship no scaffolder: their few files are written here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::adapter;

// ---------------------------------------------------------------- vocabulary

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Stack {
    Laravel,
    LaravelGo,
    LaravelRust,
    Wordpress,
    Php,
    Static,
    Node,
    Rails,
    Symfony,
    Bedrock,
    Nextjs,
    Nuxt,
    Sveltekit,
    Astro,
    Vite,
    Nestjs,
    Django,
    Fastapi,
    Flask,
    Phoenix,
    Go,
    Axum,
    Dotnet,
}

impl Stack {
    pub const ALL: [&'static str; 23] = [
        "laravel",
        "laravel-go",
        "laravel-rust",
        "wordpress",
        "php",
        "static",
        "node",
        "rails",
        "symfony",
        "bedrock",
        "nextjs",
        "nuxt",
        "sveltekit",
        "astro",
        "vite-react",
        "nestjs",
        "django",
        "fastapi",
        "flask",
        "phoenix",
        "go",
        "axum",
        "dotnet",
    ];

    pub fn parse(s: &str) -> Result<Stack, String> {
        Ok(match s.to_lowercase().as_str() {
            "laravel" => Stack::Laravel,
            "laravel-go" => Stack::LaravelGo,
            "laravel-rust" => Stack::LaravelRust,
            "wordpress" | "wp" => Stack::Wordpress,
            "php" => Stack::Php,
            "static" => Stack::Static,
            "node" => Stack::Node,
            "rails" | "ruby-on-rails" => Stack::Rails,
            "symfony" => Stack::Symfony,
            "bedrock" => Stack::Bedrock,
            "nextjs" | "next" => Stack::Nextjs,
            "nuxt" => Stack::Nuxt,
            "sveltekit" | "svelte" => Stack::Sveltekit,
            "astro" => Stack::Astro,
            "vite-react" | "vite" => Stack::Vite,
            "nestjs" | "nest" => Stack::Nestjs,
            "django" => Stack::Django,
            "fastapi" => Stack::Fastapi,
            "flask" => Stack::Flask,
            "phoenix" => Stack::Phoenix,
            "go" | "go-api" => Stack::Go,
            "axum" | "rust" => Stack::Axum,
            "dotnet" | "aspnet" => Stack::Dotnet,
            other => {
                return Err(format!(
                    "unknown stack `{other}` (choose one of: {})",
                    Stack::ALL.join(", ")
                ))
            }
        })
    }

    pub fn id(self) -> &'static str {
        Stack::ALL[self as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Stack::Laravel => "Laravel",
            Stack::LaravelGo => "Laravel Go",
            Stack::LaravelRust => "Laravel Rust",
            Stack::Wordpress => "WordPress",
            Stack::Php => "PHP",
            Stack::Static => "Static site",
            Stack::Node => "Node / Vite",
            Stack::Rails => "Ruby on Rails",
            Stack::Symfony => "Symfony",
            Stack::Bedrock => "Bedrock",
            Stack::Nextjs => "Next.js",
            Stack::Nuxt => "Nuxt",
            Stack::Sveltekit => "SvelteKit",
            Stack::Astro => "Astro",
            Stack::Vite => "Vite + React",
            Stack::Nestjs => "NestJS",
            Stack::Django => "Django",
            Stack::Fastapi => "FastAPI",
            Stack::Flask => "Flask",
            Stack::Phoenix => "Phoenix",
            Stack::Go => "Go API",
            Stack::Axum => "Rust (Axum)",
            Stack::Dotnet => ".NET",
        }
    }

    /// Whether the site is served by PHP (so a PHP pin and `.test` PHP apply).
    pub fn is_php(self) -> bool {
        matches!(
            self,
            Stack::Laravel | Stack::Wordpress | Stack::Php | Stack::Symfony | Stack::Bedrock
        )
    }

    fn adapter(self) -> Option<&'static str> {
        match self {
            Stack::LaravelGo => Some("laravel-go"),
            Stack::LaravelRust => Some("laravel-rust"),
            Stack::Rails => Some("rails"),
            Stack::Nextjs => Some("nextjs"),
            Stack::Nuxt => Some("nuxt"),
            Stack::Sveltekit => Some("sveltekit"),
            Stack::Astro => Some("astro"),
            Stack::Vite => Some("vite"),
            Stack::Nestjs => Some("nestjs"),
            Stack::Django => Some("django"),
            Stack::Fastapi => Some("fastapi"),
            Stack::Flask => Some("flask"),
            Stack::Phoenix => Some("phoenix"),
            Stack::Go => Some("go"),
            Stack::Axum => Some("axum"),
            Stack::Dotnet => Some("aspnet"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Starter {
    React,
    Vue,
    Livewire,
    None,
}

impl Starter {
    pub fn parse(s: &str) -> Result<Starter, String> {
        Ok(match s.to_lowercase().as_str() {
            "react" => Starter::React,
            "vue" => Starter::Vue,
            "livewire" => Starter::Livewire,
            "none" => Starter::None,
            other => {
                return Err(format!(
                    "unknown starter `{other}` (choose react, vue, livewire or none)"
                ))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Db {
    Postgres,
    Mysql,
    Mariadb,
    Sqlite,
    None,
}

impl Db {
    pub fn parse(s: &str) -> Result<Db, String> {
        Ok(match s.to_lowercase().as_str() {
            "postgres" | "postgresql" | "pgsql" => Db::Postgres,
            "mysql" => Db::Mysql,
            "mariadb" => Db::Mariadb,
            "sqlite" => Db::Sqlite,
            "none" => Db::None,
            other => {
                return Err(format!(
                    "unknown database `{other}` (choose postgres, mysql, mariadb, sqlite or none)"
                ))
            }
        })
    }

    /// The catalog engine behind a server database; `None` for sqlite/none.
    pub fn engine(self) -> Option<&'static str> {
        match self {
            Db::Postgres => Some("postgres"),
            Db::Mysql => Some("mysql"),
            Db::Mariadb => Some("mariadb"),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Db::Postgres => "postgres",
            Db::Mysql => "mysql",
            Db::Mariadb => "mariadb",
            Db::Sqlite => "sqlite",
            Db::None => "none",
        }
    }
}

/// A running SQL service the project can use (from `paddock services`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DbService {
    pub name: String,
    pub engine: String,
    pub port: u16,
}

/// What is installed. `PATH` lookups happen once, in [`Machine::detect`], so the
/// plan builder itself stays deterministic.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Machine {
    pub composer: bool,
    /// The Composer-global Laravel installer (`laravel` on `PATH`).
    pub laravel_installer: bool,
    /// The official `~/.laravel/bin/laravel` (needed for Go and Rust apps).
    pub laravel_cli: Option<PathBuf>,
    pub wp_cli: bool,
    pub php: bool,
    pub node: bool,
    pub npm: bool,
    pub git: bool,
    pub go: bool,
    pub cargo: bool,
    /// The `rails` generator (a Ruby with the rails gem).
    pub rails: bool,
    /// A managed Ruby is in use and has no rails gem yet (set by the caller).
    #[serde(skip)]
    pub rails_gem_needed: bool,
    pub python: bool,
    pub uvx: bool,
    pub mix: bool,
    /// The `phx_new` Mix archive (set by the caller: it lives in `MIX_HOME`).
    pub phx_new: bool,
    pub dotnet: bool,
}

/// Find `name` in the directories of `path` (no fallback directories: tests and
/// the executor rely on `path` being exactly what they passed).
pub fn find_in(path: &str, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|d| d.join(name))
        .find(|p| is_exec(p))
}

fn is_exec(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

impl Machine {
    pub fn detect(path: &str, home: Option<&Path>, php: bool) -> Machine {
        let has = |n: &str| find_in(path, n).is_some();
        Machine {
            composer: has("composer"),
            laravel_installer: has("laravel"),
            laravel_cli: home.map(adapter::laravel_cli_path).filter(|p| is_exec(p)),
            wp_cli: has("wp"),
            php,
            node: has("node"),
            npm: has("npm"),
            git: has("git"),
            go: has("go"),
            cargo: has("cargo"),
            rails: has("rails"),
            rails_gem_needed: false,
            python: has("python3"),
            uvx: has("uvx"),
            mix: has("mix"),
            phx_new: false,
            dotnet: has("dotnet"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub name: String,
    pub stack: Stack,
    pub starter: Starter,
    pub php: Option<String>,
    /// `None` = "decide for me" (see [`resolve_db`]).
    pub db: Option<Db>,
    /// Parent directory; the project goes in `dir/name`.
    pub dir: PathBuf,
    pub secure: bool,
    pub open: bool,
}

/// Everything environmental the builder needs.
#[derive(Debug, Clone)]
pub struct Env {
    /// Absolute path of the `paddock` binary (steps call back into it).
    pub paddock: PathBuf,
    /// `--config-dir` to forward to every child `paddock`, if the user gave one.
    pub config_dir: Option<String>,
    /// `PATH` every step runs with.
    pub path: String,
    pub machine: Machine,
    pub services: Vec<DbService>,
    pub tld: String,
    /// Whether the project directory already exists (and is empty).
    pub dir_exists: bool,
    /// The daemon proxy's plain-http port (the "start it" step knocks there).
    pub http_port: u16,
}

// -------------------------------------------------------------- name and dir

/// A name that works as both a `.test` host label and a directory name.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("give the project a name".into());
    }
    if name.len() > 63 {
        return Err("the name is too long (63 characters at most)".into());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(format!(
            "`{name}` can only use lowercase letters, numbers and hyphens (it becomes {name}.test)"
        ));
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err("the name can't start or end with a hyphen".into());
    }
    Ok(())
}

/// Why the target directory can't be used, or `Ok(exists)`.
pub fn dir_check(target: &Path) -> Result<bool, String> {
    match std::fs::metadata(target) {
        Err(_) => Ok(false),
        Ok(m) if !m.is_dir() => Err(format!("{} exists and is not a folder", target.display())),
        Ok(_) => {
            let empty = std::fs::read_dir(target)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
            if empty {
                Ok(true)
            } else {
                Err(format!(
                    "{} already has files in it. Pick a different name or folder; paddock won't write over an existing project",
                    target.display()
                ))
            }
        }
    }
}

// ------------------------------------------------------------------- the plan

/// What a step does besides (or instead of) running a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Run `command args` in `cwd` with `env`.
    Run,
    /// Merge `vars` into `path` (a `.env` file) without touching other keys.
    MergeEnv {
        path: PathBuf,
        vars: Vec<(String, String)>,
    },
    /// Create these files (parent folders included); never overwrite.
    WriteFiles { files: Vec<(PathBuf, String)> },
    /// Write these files, replacing what the scaffolder just generated.
    Replace { files: Vec<(PathBuf, String)> },
    /// Add `text` right after `after`, which must appear exactly once.
    Insert {
        path: PathBuf,
        after: &'static str,
        text: String,
    },
    /// Add `text` to the end of a generated file.
    Append { path: PathBuf, text: String },
    /// Ask the proxy for `host` until the app behind it answers.
    Start { host: String, port: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: &'static str,
    pub label: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub action: Action,
}

/// The step ids that make the project folder. A failure in one of these leaves
/// nothing worth resuming, so a folder Paddock created is removed again.
pub const CREATE_STEPS: [&str; 6] = ["create", "venv", "deps", "scaffold", "configure", "files"];

impl Step {
    /// What the step does, as a line a person can read (and mostly re-run).
    pub fn command_line(&self) -> String {
        let names = |files: &[(PathBuf, String)]| {
            files
                .iter()
                .map(|(p, _)| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" ")
        };
        match &self.action {
            Action::Run => std::iter::once(&self.command)
                .chain(&self.args)
                .map(|w| {
                    let plain = !w.is_empty()
                        && w.chars()
                            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+".contains(c));
                    if plain {
                        w.clone()
                    } else {
                        crate::shims::sh_quote(w)
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
            Action::MergeEnv { path, vars } => format!(
                "set {} in {}",
                vars.iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                path.display()
            ),
            Action::WriteFiles { files } => format!("write {}", names(files)),
            Action::Replace { files } => format!("rewrite {}", names(files)),
            Action::Insert { path, .. } => format!("add a setting to {}", path.display()),
            Action::Append { path, .. } => format!("append to {}", path.display()),
            Action::Start { host, port } => format!("GET http://{host}/ via 127.0.0.1:{port}"),
        }
    }

    fn run(id: &'static str, label: impl Into<String>, command: impl Into<String>) -> Step {
        Step {
            id,
            label: label.into(),
            command: command.into(),
            args: vec![],
            cwd: None,
            env: vec![],
            action: Action::Run,
        }
    }
    fn args<I: IntoIterator<Item = S>, S: Into<String>>(mut self, a: I) -> Step {
        self.args = a.into_iter().map(Into::into).collect();
        self
    }
    fn cwd(mut self, c: &Path) -> Step {
        self.cwd = Some(c.to_path_buf());
        self
    }
    fn action(id: &'static str, label: impl Into<String>, action: Action) -> Step {
        Step {
            action,
            ..Step::run(id, label, "")
        }
    }
}

/// A tool that is needed and not there, with the exact command that installs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub tool: String,
    pub why: String,
    pub install: String,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    pub stack: Stack,
    /// `dir/name`.
    pub target: PathBuf,
    /// The folder the site is linked to (differs from `target` for WordPress via Composer).
    pub docroot: PathBuf,
    pub url: String,
    /// The database that will be used.
    pub db: Db,
    pub db_name: Option<String>,
    pub steps: Vec<Step>,
    pub missing: Vec<Missing>,
    pub notes: Vec<String>,
}

fn miss(tool: &str, why: &str, install: &str) -> Missing {
    Missing {
        tool: tool.into(),
        why: why.into(),
        install: install.into(),
    }
}

/// `my-app` -> `my_app`: hyphens are not safe in an unquoted SQL identifier.
pub fn db_name_for(name: &str) -> String {
    name.replace('-', "_")
}

/// Choose the database: an explicit choice wins, else the only running SQL
/// service, else SQLite. WordPress can only use MySQL or MariaDB.
pub fn resolve_db(
    stack: Stack,
    requested: Option<Db>,
    services: &[DbService],
) -> Result<(Db, Option<DbService>), String> {
    let wp = matches!(stack, Stack::Wordpress | Stack::Bedrock);
    let eligible = |s: &&DbService| match stack {
        Stack::Wordpress | Stack::Bedrock => matches!(s.engine.as_str(), "mysql" | "mariadb"),
        _ => matches!(s.engine.as_str(), "postgres" | "mysql" | "mariadb"),
    };
    let to_db = |engine: &str| match engine {
        "mysql" => Db::Mysql,
        "mariadb" => Db::Mariadb,
        _ => Db::Postgres,
    };
    match requested {
        Some(d @ (Db::Postgres | Db::Mysql | Db::Mariadb)) => {
            if wp && d == Db::Postgres {
                return Err("WordPress needs MySQL or MariaDB, not PostgreSQL".into());
            }
            let engine = d.engine().unwrap_or_default();
            match services.iter().find(|s| s.engine == engine) {
                Some(s) => Ok((d, Some(s.clone()))),
                None => Err(format!(
                    "no running {engine} service. Create and start one first: `paddock service create {engine}1 --engine {engine}` then `paddock service start {engine}1`, or pick another database"
                )),
            }
        }
        Some(Db::Sqlite) if wp => Err("WordPress needs MySQL or MariaDB, not SQLite".into()),
        Some(d) => Ok((d, None)),
        None => {
            let ok: Vec<&DbService> = services.iter().filter(eligible).collect();
            if ok.len() == 1 {
                Ok((to_db(&ok[0].engine), Some(ok[0].clone())))
            } else if wp {
                Err("WordPress needs a running MySQL or MariaDB service (or pass --db). Create one: `paddock service create mysql1 --engine mysql`".into())
            } else {
                Ok((Db::Sqlite, None))
            }
        }
    }
}

/// Merge `vars` into `.env` text. Existing active `KEY=` lines are replaced in
/// place, a commented `# KEY=` line is replaced where it stands, anything else is
/// appended. No other line is touched.
pub fn merge_env(existing: &str, vars: &[(String, String)]) -> String {
    let mut lines: Vec<String> = existing.lines().map(String::from).collect();
    for (k, v) in vars {
        let value = quote_env(v);
        let new = format!("{k}={value}");
        let key_of = |l: &str, commented: bool| -> bool {
            let mut t = l.trim_start();
            if commented {
                match t.strip_prefix('#') {
                    Some(r) => t = r.trim_start(),
                    None => return false,
                }
            } else if t.starts_with('#') {
                return false;
            }
            let t = t.strip_prefix("export ").unwrap_or(t);
            t.split_once('=')
                .map(|(a, _)| a.trim() == k)
                .unwrap_or(false)
        };
        if let Some(i) = lines.iter().position(|l| key_of(l, false)) {
            lines[i] = new;
        } else if let Some(i) = lines.iter().position(|l| key_of(l, true)) {
            lines[i] = new;
        } else {
            lines.push(new);
        }
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn quote_env(v: &str) -> String {
    if v.is_empty() || !v.chars().any(|c| c.is_whitespace() || c == '#' || c == '"') {
        v.to_string()
    } else {
        format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// A step that calls back into this `paddock` binary.
fn pdk(env: &Env, id: &'static str, label: impl Into<String>, args: &[&str]) -> Step {
    let mut a: Vec<String> = Vec::new();
    if let Some(c) = &env.config_dir {
        a.push("--config-dir".into());
        a.push(c.clone());
    }
    a.extend(args.iter().map(|s| s.to_string()));
    Step::run(id, label, env.paddock.to_string_lossy()).args(a)
}

fn url_for(env: &Env, name: &str, secure: bool) -> String {
    format!(
        "{}://{name}.{}",
        if secure { "https" } else { "http" },
        env.tld
    )
}

/// Build the whole recipe. `Err` is a problem with the request itself (bad
/// name, directory in the way, impossible database choice); missing tools are
/// reported in [`Plan::missing`] so the caller can show every install command at
/// once.
pub fn build(opts: &Options, env: &Env) -> Result<Plan, String> {
    validate_name(&opts.name)?;
    let name = opts.name.as_str();
    let stack = opts.stack;
    if opts.starter != Starter::None {
        let ok = match stack {
            Stack::Laravel => true,
            Stack::Node => matches!(opts.starter, Starter::React | Starter::Vue),
            _ => false,
        };
        if !ok {
            return Err(format!(
                "--starter {} doesn't apply to {}",
                match opts.starter {
                    Starter::React => "react",
                    Starter::Vue => "vue",
                    Starter::Livewire => "livewire",
                    Starter::None => "none",
                },
                stack.label()
            ));
        }
    }
    if let Some(v) = &opts.php {
        if !stack.is_php() {
            return Err(format!("--php doesn't apply to {}", stack.label()));
        }
        let ok = v.split('.').count() == 2
            && v.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !ok {
            return Err(format!("`{v}` isn't a PHP version like 8.3"));
        }
    }

    let target = opts.dir.join(name);
    let m = &env.machine;
    let mut notes = Vec::new();
    let mut missing = Vec::new();

    let letter_first = name.starts_with(|c: char| c.is_ascii_lowercase());
    if !letter_first && matches!(stack, Stack::Rails | Stack::Phoenix | Stack::Axum) {
        return Err(format!(
            "{} needs a name that starts with a letter",
            stack.label()
        ));
    }

    // Database. Templates that keep their own database (or none) never get a
    // server wired in behind their back.
    let own_db = match stack {
        Stack::Django | Stack::Phoenix => Some(Db::Sqlite),
        Stack::Symfony
        | Stack::Nextjs
        | Stack::Nuxt
        | Stack::Sveltekit
        | Stack::Astro
        | Stack::Vite
        | Stack::Nestjs
        | Stack::Fastapi
        | Stack::Flask
        | Stack::Go
        | Stack::Axum
        | Stack::Dotnet => Some(Db::None),
        _ => None,
    };
    let requested = match (own_db, opts.db) {
        (Some(own), Some(d)) if d != own && d != Db::None => {
            return Err(format!(
                "--db {} isn't wired up for {}; leave it off and set the database up in the project",
                d.id(),
                stack.label()
            ));
        }
        (Some(own), d) => Some(d.unwrap_or(own)),
        (None, d) => d,
    };
    let (mut db, mut service) = resolve_db(stack, requested, &env.services)?;
    if matches!(stack, Stack::Static) && db != Db::None {
        db = Db::None;
        service = None;
    }
    if matches!(stack, Stack::LaravelGo | Stack::LaravelRust) && db == Db::Sqlite {
        notes.push("Laravel Go/Rust apps use a database server, so no database was set up. Pick PostgreSQL or MySQL to wire one in.".to_string());
        db = Db::None;
    }
    if stack == Stack::Node && db == Db::Sqlite {
        db = Db::None;
    }
    let db_name = service.as_ref().map(|_| db_name_for(name));

    if matches!(stack, Stack::Flask | Stack::Go | Stack::Axum) {
        notes.push(format!(
            "{} has no official scaffolder, so Paddock writes a minimal starter itself.",
            stack.label()
        ));
    }

    // Preflight.
    let composer_hint = "brew install composer   (or see https://getcomposer.org/download/)";
    let php_hint = "paddock php install 8.4";
    let node_hint = "brew install node   (or `paddock runtime install node lts`)";
    let python_hint = "brew install python   (or `paddock runtime install python 3.13`)";
    match stack {
        Stack::Laravel => {
            if opts.starter != Starter::None && !m.npm {
                missing.push(miss("npm", "builds the starter kit's assets", node_hint));
            }
            if !m.laravel_installer && !m.composer {
                missing.push(miss(
                    "composer",
                    "creates the Laravel project",
                    composer_hint,
                ));
            }
            if !m.php {
                missing.push(miss("php", "runs Laravel", php_hint));
            }
        }
        Stack::LaravelGo | Stack::LaravelRust => {
            if m.laravel_cli.is_none() {
                missing.push(miss(
                    "laravel",
                    "the official Laravel CLI creates Go and Rust apps",
                    "paddock laravel install   (runs the official installer after you confirm)",
                ));
            }
            if stack == Stack::LaravelGo && !m.go {
                missing.push(miss("go", "builds Laravel Go", "paddock go install"));
            }
            if stack == Stack::LaravelRust && !m.cargo {
                missing.push(miss("cargo", "builds Laravel Rust", "paddock rust install"));
            }
        }
        Stack::Wordpress => {
            if !m.wp_cli && !m.composer {
                missing.push(miss(
                    "wp",
                    "downloads WordPress (or install Composer instead)",
                    "brew install wp-cli",
                ));
            }
            if !m.php {
                missing.push(miss("php", "runs WordPress", php_hint));
            }
        }
        Stack::Php => {
            if !m.php {
                missing.push(miss("php", "runs your site", php_hint));
            }
        }
        Stack::Static => {}
        Stack::Rails => {
            if !m.rails {
                missing.push(miss(
                    "rails",
                    "the official generator creates the project",
                    "paddock runtime install ruby 3.4",
                ));
            }
        }
        Stack::Node => {
            if !m.npm {
                missing.push(miss(
                    "npm",
                    "installs your packages",
                    "brew install node   (or `paddock node install`)",
                ));
            }
        }
        Stack::Symfony | Stack::Bedrock => {
            if !m.composer {
                missing.push(miss("composer", "creates the project", composer_hint));
            }
            if !m.php {
                missing.push(miss("php", "runs the site", php_hint));
            }
        }
        Stack::Nextjs
        | Stack::Nuxt
        | Stack::Sveltekit
        | Stack::Astro
        | Stack::Vite
        | Stack::Nestjs => {
            if !m.npm {
                missing.push(miss("npm", "runs the official scaffolder", node_hint));
            }
        }
        Stack::Django | Stack::Flask => {
            if !m.python {
                missing.push(miss(
                    "python3",
                    "creates the project's virtualenv",
                    python_hint,
                ));
            }
        }
        Stack::Fastapi => {
            if !m.uvx {
                missing.push(miss(
                    "uvx",
                    "runs FastAPI's `fastapi-new` scaffolder",
                    "brew install uv",
                ));
            }
        }
        Stack::Phoenix => {
            if !m.mix {
                missing.push(miss(
                    "mix",
                    "creates and runs Phoenix apps",
                    "brew install elixir   (or `paddock runtime install elixir latest`)",
                ));
            }
            if !m.phx_new {
                missing.push(miss(
                    "phx_new",
                    "is the official Phoenix generator",
                    "mix local.hex --force && mix archive.install hex phx_new --force",
                ));
            }
        }
        Stack::Go => {
            if !m.go {
                missing.push(miss("go", "builds your API", "paddock go install"));
            }
        }
        Stack::Axum => {
            if !m.cargo {
                missing.push(miss("cargo", "builds your API", "paddock rust install"));
            }
        }
        Stack::Dotnet => {
            if !m.dotnet {
                missing.push(miss(
                    "dotnet",
                    "creates and runs the app",
                    "brew install dotnet   (or `paddock runtime install dotnet lts`)",
                ));
            }
        }
    }

    // Steps.
    let mut steps: Vec<Step> = Vec::new();
    let mut docroot = target.clone();
    let secure_url = url_for(env, name, opts.secure);

    // 1. Create the project.
    match stack {
        // The official starter kits are Composer projects themselves, so a
        // machine without the global installer needs nothing new.
        Stack::Laravel if !m.laravel_installer && opts.starter != Starter::None => {
            let kit = match opts.starter {
                Starter::React => "laravel/react-starter-kit",
                Starter::Vue => "laravel/vue-starter-kit",
                _ => "laravel/livewire-starter-kit",
            };
            steps.push(composer_create(
                kit,
                name,
                &opts.dir,
                "Create the Laravel project",
            ));
        }
        Stack::Laravel => {
            if m.laravel_installer {
                let mut a = vec!["new".to_string(), name.to_string()];
                a.push("--no-interaction".into());
                a.push("--no-boost".into());
                match opts.starter {
                    Starter::React => a.push("--react".into()),
                    Starter::Vue => a.push("--vue".into()),
                    Starter::Livewire => a.push("--livewire".into()),
                    Starter::None => {}
                }
                if opts.starter != Starter::None {
                    a.push("--npm".into()); // install + build assets in one go
                }
                if db == Db::Sqlite {
                    a.push("--database=sqlite".into());
                }
                if env.dir_exists {
                    a.push("--force".into()); // the installer refuses an existing (empty) folder
                }
                steps.push(
                    Step::run("create", "Create the Laravel project", "laravel")
                        .args(a)
                        .cwd(&opts.dir),
                );
            } else {
                steps.push(
                    Step::run("create", "Create the Laravel project", "composer")
                        .args([
                            "create-project",
                            "laravel/laravel",
                            name,
                            "--no-interaction",
                            "--prefer-dist",
                        ])
                        .cwd(&opts.dir),
                );
            }
        }
        Stack::LaravelGo | Stack::LaravelRust => {
            let cli = m
                .laravel_cli
                .clone()
                .unwrap_or_else(|| PathBuf::from("laravel"));
            steps.push(
                Step::run(
                    "create",
                    format!("Create the {} project", stack.label()),
                    cli.to_string_lossy(),
                )
                .args([
                    "new",
                    name,
                    if stack == Stack::LaravelGo {
                        "--go"
                    } else {
                        "--rust"
                    },
                ])
                .cwd(&opts.dir),
            );
        }
        Stack::Wordpress => {
            if m.wp_cli {
                steps.push(
                    Step::run("create", "Download WordPress", "wp")
                        .args(["core", "download", &format!("--path={}", target.display())])
                        .cwd(&opts.dir),
                );
            } else {
                // johnpbloch/wordpress keeps core in a `wordpress/` subfolder.
                docroot = target.join("wordpress");
                steps.push(
                    Step::run("create", "Download WordPress", "composer")
                        .args([
                            "create-project",
                            "johnpbloch/wordpress",
                            name,
                            "--no-interaction",
                            "--prefer-dist",
                        ])
                        .cwd(&opts.dir),
                );
                notes.push("WordPress came from Composer, so the site root is the `wordpress` folder inside the project.".to_string());
            }
        }
        Stack::Rails => {
            // A thin wrapper of `rails new`; it runs `bundle install` itself.
            let mut a = vec!["new".to_string(), name.to_string()];
            match db {
                Db::Postgres => a.push("--database=postgresql".into()),
                Db::Mysql | Db::Mariadb => a.push("--database=mysql".into()),
                Db::Sqlite => a.push("--database=sqlite3".into()),
                Db::None => a.push("--skip-active-record".into()),
            }
            if env.dir_exists {
                a.push("--force".into());
            }
            if env.machine.rails_gem_needed {
                // Into that Ruby's own GEM_HOME, never the system's gems.
                steps.push(
                    Step::run("deps", "Install the rails gem", "gem")
                        .args(["install", "rails", "--no-document"])
                        .cwd(&opts.dir),
                );
            }
            steps.push(
                Step::run("create", "Create the Rails project", "rails")
                    .args(a)
                    .cwd(&opts.dir),
            );
        }
        Stack::Symfony => steps.push(composer_create(
            "symfony/skeleton",
            name,
            &opts.dir,
            "Create the Symfony project",
        )),
        Stack::Bedrock => {
            steps.push(composer_create(
                "roots/bedrock",
                name,
                &opts.dir,
                "Create the Bedrock project",
            ));
            // Bedrock leaves `.env` to you; everything it requires is in the example.
            steps.push(
                Step::run("configure", "Start .env from the example", "php")
                    .args(["-r", "exit(copy('.env.example', '.env') ? 0 : 1);"])
                    .cwd(&target),
            );
            notes.push(
                "Set the security keys in .env before going further: https://roots.io/salts.html"
                    .to_string(),
            );
        }
        Stack::Nextjs
        | Stack::Nuxt
        | Stack::Sveltekit
        | Stack::Astro
        | Stack::Vite
        | Stack::Nestjs
        | Stack::Django
        | Stack::Fastapi
        | Stack::Flask
        | Stack::Phoenix
        | Stack::Go
        | Stack::Axum
        | Stack::Dotnet => steps.extend(scaffold(stack, name, db, &opts.dir, &target)),
        Stack::Php => steps.push(Step::action(
            "create",
            "Create the starter files",
            Action::WriteFiles {
                files: vec![(target.join("index.php"), PHP_INDEX.replace("{name}", name))],
            },
        )),
        Stack::Static => steps.push(Step::action(
            "create",
            "Create the starter files",
            Action::WriteFiles {
                files: vec![(
                    target.join("index.html"),
                    STATIC_INDEX.replace("{name}", name),
                )],
            },
        )),
        Stack::Node => match opts.starter {
            Starter::React | Starter::Vue => {
                let t = if opts.starter == Starter::React {
                    "react"
                } else {
                    "vue"
                };
                steps.push(
                    Step::run("create", "Create the Vite project", "npm")
                        .args(["create", "vite@latest", name, "--", "--template", t])
                        .cwd(&opts.dir),
                );
            }
            _ => steps.push(Step::action(
                "create",
                "Create the starter files",
                Action::WriteFiles {
                    files: vec![
                        (
                            target.join("package.json"),
                            NODE_PACKAGE.replace("{name}", name),
                        ),
                        (
                            target.join("server.js"),
                            NODE_SERVER.replace("{name}", name),
                        ),
                    ],
                },
            )),
        },
    }

    // 2. Database + .env.
    if let (Some(svc), Some(dbn)) = (&service, &db_name) {
        steps.push(pdk(
            env,
            "database",
            format!("Create the {dbn} database"),
            &["services", "create-db", &svc.name, dbn],
        ));
        let style = match stack.adapter() {
            Some(a) => adapter::builtin()
                .get(a)
                .map(|x| x.db_env.clone())
                .unwrap_or_else(|| "url".into()),
            None => "dotenv".into(),
        };
        match stack {
            Stack::Bedrock => steps.push(Step::action(
                "env",
                "Point .env at the database",
                Action::MergeEnv {
                    path: target.join(".env"),
                    vars: [
                        ("DB_NAME", dbn.clone()),
                        ("DB_USER", "root".into()),
                        ("DB_PASSWORD", String::new()),
                        ("DB_HOST", format!("127.0.0.1:{}", svc.port)),
                    ]
                    .map(|(k, v)| (k.to_string(), v))
                    .to_vec(),
                },
            )),
            Stack::Wordpress => {
                if m.wp_cli {
                    steps.push(
                        Step::run("env", "Write wp-config.php", "wp")
                            .args([
                                "config".to_string(),
                                "create".into(),
                                format!("--dbname={dbn}"),
                                "--dbuser=root".into(),
                                "--dbhost=127.0.0.1".to_string() + &format!(":{}", svc.port),
                                "--skip-check".into(),
                                format!("--path={}", target.display()),
                            ])
                            .cwd(&target),
                    );
                } else {
                    notes.push(format!("Finish the database in the browser: host 127.0.0.1:{}, user root, no password, database {dbn}.", svc.port));
                }
            }
            // Rails reads DATABASE_URL from the process environment, not .env:
            // Paddock hands it over when the site starts (adapter `db_env`).
            Stack::Rails => notes.push(format!(
                "Rails will get DATABASE_URL for {dbn} from Paddock when the site starts; there is no .env to edit."
            )),
            _ => {
                let mut vars: Vec<(String, String)> =
                    adapter::db_env_vars(&style, &svc.engine, svc.port, dbn)
                        .into_iter()
                        .collect();
                vars.sort_by_key(|(k, _)| match k.as_str() {
                    "DB_CONNECTION" | "DATABASE_URL" => 0,
                    _ => 1,
                });
                steps.push(Step::action(
                    "env",
                    "Point .env at the database",
                    Action::MergeEnv {
                        path: target.join(".env"),
                        vars,
                    },
                ));
            }
        }
    }

    // 3. Link, PHP, HTTPS.
    steps.push(pdk(
        env,
        "link",
        format!("Add {name}.{} to Paddock", env.tld),
        &["link", &docroot.to_string_lossy(), "--name", name],
    ));
    if let Some(a) = stack.adapter() {
        steps.push(pdk(
            env,
            "adapter",
            format!("Run it as a {} app", stack.label()),
            &["adapter", "set", name, a],
        ));
    }
    if let (Some(v), true) = (&opts.php, stack.is_php()) {
        steps.push(pdk(env, "php", format!("Use PHP {v}"), &["use", v, name]));
    }
    // HTTPS, and the address the app should call itself. A site with its own
    // process gets these after it has been started, so that check stays a plain
    // request to the proxy.
    let mut https = Vec::new();
    if opts.secure {
        https.push(pdk(env, "secure", "Turn on HTTPS", &["secure", name]));
    }
    let url_key = match stack {
        Stack::Laravel if opts.secure => Some("APP_URL"),
        Stack::Bedrock => Some("WP_HOME"),
        _ => None,
    };
    if let Some(key) = url_key {
        https.push(Step::action(
            "appurl",
            format!("Set {key}"),
            Action::MergeEnv {
                path: target.join(".env"),
                vars: vec![(key.into(), secure_url.clone())],
            },
        ));
    }
    if stack.adapter().is_none() {
        steps.append(&mut https);
    }

    // 4. Migrations and the first build.
    match stack {
        Stack::Laravel if db != Db::None => steps.push(
            Step::run("migrate", "Set up the database tables", "php")
                .args(["artisan", "migrate", "--force"])
                .cwd(&target),
        ),
        Stack::LaravelGo | Stack::LaravelRust if db != Db::None => {
            let cli = m.laravel_cli.clone();
            if let Some(s) = stack
                .adapter()
                .and_then(|a| adapter::console_step(a, cli.as_deref(), &["migrate".to_string()]))
            {
                steps.push(
                    Step::run("migrate", "Set up the database tables", s.program)
                        .args(s.args)
                        .cwd(&target),
                );
            }
        }
        _ => {}
    }
    if stack == Stack::Rails && db != Db::None {
        let mut s = Step::run("migrate", "Set up the database", "rails")
            .args(["db:prepare"])
            .cwd(&target);
        if let (Some(svc), Some(dbn)) = (&service, &db_name) {
            s.env = adapter::db_env_vars("rails", &svc.engine, svc.port, dbn)
                .into_iter()
                .collect();
        }
        steps.push(s);
    }
    if stack == Stack::Django && db != Db::None {
        steps.push(
            Step::run(
                "migrate",
                "Set up the database tables",
                target.join(".venv/bin/python").to_string_lossy(),
            )
            .args(["manage.py", "migrate"])
            .cwd(&target),
        );
    }
    if stack == Stack::Phoenix && db != Db::None {
        steps.push(
            Step::run("migrate", "Set up the database", "mix")
                .args(["ecto.create"])
                .cwd(&target),
        );
    }
    let first_build = |command: &str| {
        Step::run("build", "Build the app for the first time", command).cwd(&target)
    };
    match stack {
        Stack::Laravel if !m.laravel_installer && opts.starter != Starter::None => {
            steps.push(
                Step::run("build", "Install packages", "npm")
                    .args(["install"])
                    .cwd(&target),
            );
            steps.push(
                Step::run("assets", "Build the assets", "npm")
                    .args(["run", "build"])
                    .cwd(&target),
            );
        }
        Stack::Vite => steps.push(
            Step::run("build", "Install packages", "npm")
                .args(["install"])
                .cwd(&target),
        ),
        Stack::Go => steps.push(first_build("go").args(["build", "./..."])),
        Stack::Axum => steps.push(first_build("cargo").args(["build"])),
        Stack::Dotnet => steps.push(first_build("dotnet").args(["build"])),
        Stack::LaravelGo => steps.push(
            Step::run("build", "Build the app for the first time", "go")
                .args(["build", "./..."])
                .cwd(&target),
        ),
        Stack::LaravelRust => steps.push(
            Step::run("build", "Build the app for the first time", "cargo")
                .args(["build"])
                .cwd(&target),
        ),
        Stack::Node => steps.push(
            Step::run("build", "Install packages", "npm")
                .args(["install"])
                .cwd(&target),
        ),
        _ => {}
    }

    // 5. Start it, then HTTPS.
    if stack.adapter().is_some() {
        steps.push(Step::action(
            "start",
            "Start it and wait for an answer",
            Action::Start {
                host: format!("{name}.{}", env.tld),
                port: env.http_port,
            },
        ));
        steps.append(&mut https);
    }

    // 6. Open.
    if opts.open {
        steps.push(pdk(env, "open", "Open it in your browser", &["open", name]));
    }

    Ok(Plan {
        name: name.to_string(),
        stack,
        target,
        docroot,
        url: secure_url,
        db,
        db_name,
        steps,
        missing,
        notes,
    })
}

fn composer_create(package: &str, name: &str, dir: &Path, label: &str) -> Step {
    Step::run("create", label, "composer")
        .args([
            "create-project",
            package,
            name,
            "--no-interaction",
            "--prefer-dist",
        ])
        .cwd(dir)
}

/// The steps that make a non-PHP template's folder.
fn scaffold(stack: Stack, name: &str, db: Db, parent: &Path, target: &Path) -> Vec<Step> {
    let label = format!("Create the {} project", stack.label());
    let run = |command: &str, args: &[&str]| {
        Step::run("create", label.clone(), command)
            .args(args.iter().copied())
            .cwd(parent)
    };
    let files = |id, label: &str, list: &[(&str, &str)]| {
        Step::action(
            id,
            label,
            Action::WriteFiles {
                files: list
                    .iter()
                    .map(|(p, t)| (target.join(p), t.replace("{name}", name)))
                    .collect(),
            },
        )
    };
    let replace = |path: &str, text: &str| {
        Step::action(
            "configure",
            "Adjust the generated files",
            Action::Replace {
                files: vec![(target.join(path), text.replace("{name}", name))],
            },
        )
    };
    // One setting added to the scaffolder's own config, the rest left as it is.
    let allow_host = |path: &str, after: &'static str, setting: &str| {
        Step::action(
            "configure",
            "Allow the .test host",
            Action::Insert {
                path: target.join(path),
                after,
                text: format!("\n  {}", setting.replace("{name}", name)),
            },
        )
    };
    let venv = || {
        Step::run("venv", "Create the project's virtualenv", "python3")
            .args(["-m", "venv", &target.join(".venv").to_string_lossy()])
            .cwd(parent)
    };
    let pip = |package: &str| {
        Step::run(
            "deps",
            format!("Install {package} into the virtualenv"),
            target.join(".venv/bin/pip").to_string_lossy(),
        )
        .args(["install", package])
        .cwd(target)
    };
    match stack {
        Stack::Nextjs => vec![
            run(
                "npm",
                &[
                    "create",
                    "next-app@latest",
                    name,
                    "--",
                    "--ts",
                    "--tailwind",
                    "--eslint",
                    "--app",
                    "--no-src-dir",
                    "--no-react-compiler",
                    "--import-alias",
                    "@/*",
                    "--use-npm",
                    "--disable-git",
                    "--yes",
                ],
            ),
            allow_host(
                "next.config.ts",
                "const nextConfig: NextConfig = {",
                "allowedDevOrigins: [\"{name}.test\"],",
            ),
        ],
        Stack::Nuxt => vec![
            run(
                "npm",
                &[
                    "create",
                    "nuxt@latest",
                    name,
                    "--",
                    "--template",
                    "minimal",
                    "--packageManager",
                    "npm",
                    "--no-gitInit",
                    "--no-modules",
                ],
            ),
            allow_host(
                "nuxt.config.ts",
                "defineNuxtConfig({",
                "vite: { server: { allowedHosts: ['.test'] } },",
            ),
        ],
        Stack::Sveltekit => vec![run(
            "npx",
            &[
                "--yes",
                "sv@latest",
                "create",
                name,
                "--template",
                "minimal",
                "--types",
                "ts",
                "--no-add-ons",
                "--install",
                "npm",
            ],
        )],
        Stack::Astro => vec![run(
            "npm",
            &[
                "create",
                "astro@latest",
                name,
                "--",
                "--template",
                "minimal",
                "--install",
                "--no-git",
                "--no-ai",
                "--skip-houston",
                "--yes",
            ],
        )],
        Stack::Vite => vec![run(
            "npm",
            &[
                "create",
                "vite@latest",
                name,
                "--",
                "--template",
                "react-ts",
                "--no-interactive",
                "--no-immediate",
            ],
        )],
        Stack::Nestjs => vec![run(
            "npx",
            &[
                "--yes",
                "@nestjs/cli@latest",
                "new",
                name,
                "--package-manager",
                "npm",
                "--skip-git",
                "--no-interactive",
                "--no-observe",
                "--skip-skills",
            ],
        )],
        Stack::Django => vec![
            venv(),
            pip("django"),
            Step::run(
                "scaffold",
                label.clone(),
                target.join(".venv/bin/django-admin").to_string_lossy(),
            )
            .args(["startproject", "config", "."])
            .cwd(target),
            // startproject writes `ALLOWED_HOSTS = []`, which refuses name.test.
            Step::action(
                "configure",
                "Allow the .test host",
                Action::Append {
                    path: target.join("config/settings.py"),
                    text: "\nALLOWED_HOSTS = [\".test\", \"localhost\", \"127.0.0.1\"]\n".into(),
                },
            ),
            files(
                "files",
                "Write requirements.txt",
                &[("requirements.txt", "django\n")],
            ),
        ],
        Stack::Flask => vec![
            venv(),
            pip("flask"),
            files(
                "scaffold",
                "Write the starter app",
                &[("app.py", FLASK_APP), ("requirements.txt", "flask\n")],
            ),
        ],
        Stack::Fastapi => vec![run("uvx", &["fastapi-new", name])],
        Stack::Phoenix => {
            let app = db_name_for(name);
            let mut a = vec!["phx.new", name, "--app", &app, "--install"];
            match db {
                Db::Sqlite => a.extend(["--database", "sqlite3"]),
                _ => a.push("--no-ecto"),
            }
            vec![run("mix", &a)]
        }
        Stack::Go => vec![
            files("create", "Write the starter API", &[("main.go", GO_MAIN)]),
            Step::run("scaffold", "Create the Go module", "go")
                .args(["mod", "init", name])
                .cwd(target),
        ],
        Stack::Axum => vec![
            run("cargo", &["new", name, "--vcs", "none"]),
            Step::run("deps", "Add axum and tokio", "cargo")
                .args(["add", "axum", "tokio", "--features", "tokio/full"])
                .cwd(target),
            replace("src/main.rs", AXUM_MAIN),
        ],
        Stack::Dotnet => vec![run("dotnet", &["new", "web", "--output", name])],
        _ => vec![],
    }
}

const FLASK_APP: &str = r#"from flask import Flask

app = Flask(__name__)


@app.route("/")
def index():
    return "<h1>{name} is running</h1>"
"#;

const GO_MAIN: &str = r#"package main

import (
	"encoding/json"
	"log"
	"net/http"
	"os"
)

func main() {
	port := os.Getenv("PORT")
	if port == "" {
		port = "8080"
	}
	http.HandleFunc("/", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		json.NewEncoder(w).Encode(map[string]string{"app": "{name}", "status": "ok"})
	})
	log.Fatal(http.ListenAndServe("127.0.0.1:"+port, nil))
}
"#;

const AXUM_MAIN: &str = r#"use axum::{routing::get, Router};

#[tokio::main]
async fn main() {
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());
    let app = Router::new().route("/", get(|| async { "{name} is running" }));
    let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{port}"))
        .await
        .expect("bind");
    axum::serve(listener, app).await.expect("serve");
}
"#;

const PHP_INDEX: &str = r#"<?php ?>
<!doctype html>
<meta charset="utf-8">
<title>{name}</title>
<body style="font-family: system-ui, sans-serif; max-width: 40rem; margin: 4rem auto">
<h1>{name} is running</h1>
<p>PHP <?= PHP_VERSION ?> is serving this page. Edit <code>index.php</code> and refresh.</p>
</body>
"#;

const STATIC_INDEX: &str = r#"<!doctype html>
<meta charset="utf-8">
<title>{name}</title>
<body style="font-family: system-ui, sans-serif; max-width: 40rem; margin: 4rem auto">
<h1>{name} is running</h1>
<p>Edit <code>index.html</code> and refresh.</p>
</body>
"#;

const NODE_PACKAGE: &str = r#"{
  "name": "{name}",
  "private": true,
  "type": "module",
  "scripts": {
    "dev": "node server.js",
    "start": "node server.js"
  }
}
"#;

const NODE_SERVER: &str = r#"import http from "node:http";

const port = Number(process.env.PORT) || 3000;
http
  .createServer((_req, res) => {
    res.setHeader("content-type", "text/html; charset=utf-8");
    res.end("<h1>{name} is running</h1>");
  })
  .listen(port, "127.0.0.1", () => console.log(`listening on http://127.0.0.1:${port}`));
"#;

/// Everything a front end needs to pre-fill a form, in one place.
pub fn summary(plan: &Plan) -> BTreeMap<&'static str, serde_json::Value> {
    use serde_json::json;
    let mut m = BTreeMap::new();
    m.insert("name", json!(plan.name));
    m.insert("stack", json!(plan.stack.id()));
    m.insert("dir", json!(plan.target));
    m.insert("url", json!(plan.url));
    m.insert("db", json!(plan.db.id()));
    m.insert("db_name", json!(plan.db_name));
    m.insert("missing", json!(plan.missing));
    m.insert("notes", json!(plan.notes));
    m.insert(
        "steps",
        json!(plan
            .steps
            .iter()
            .map(|s| json!({"id": s.id, "label": s.label, "cmd": s.command_line()}))
            .collect::<Vec<_>>()),
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        Machine {
            composer: true,
            laravel_installer: true,
            laravel_cli: Some("/h/.laravel/bin/laravel".into()),
            wp_cli: true,
            php: true,
            node: true,
            npm: true,
            git: true,
            go: true,
            cargo: true,
            rails: true,
            rails_gem_needed: false,
            python: true,
            uvx: true,
            mix: true,
            phx_new: true,
            dotnet: true,
        }
    }

    fn env() -> Env {
        Env {
            paddock: "/bin/paddock".into(),
            config_dir: None,
            path: "/bin".into(),
            machine: machine(),
            services: vec![],
            tld: "test".into(),
            dir_exists: false,
            http_port: 80,
        }
    }

    fn opts(stack: Stack) -> Options {
        Options {
            name: "blog".into(),
            stack,
            starter: Starter::None,
            php: None,
            db: None,
            dir: "/Sites".into(),
            secure: true,
            open: true,
        }
    }

    fn pg() -> DbService {
        DbService {
            name: "pg".into(),
            engine: "postgres".into(),
            port: 5433,
        }
    }

    fn ids(p: &Plan) -> Vec<&'static str> {
        p.steps.iter().map(|s| s.id).collect()
    }

    #[test]
    fn names_must_be_dns_labels() {
        for ok in ["blog", "my-app", "a1", "x"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "", "My-App", "-a", "a-", "a_b", "a b", "a/b", "..", ".hidden", "é", "a.b",
        ] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
        assert!(validate_name(&"a".repeat(64)).is_err());
        assert!(validate_name(&"a".repeat(63)).is_ok());
    }

    #[test]
    fn dir_safety() {
        let d = std::env::temp_dir().join(format!("pdk-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert_eq!(dir_check(&d), Ok(false));
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(dir_check(&d), Ok(true));
        std::fs::write(d.join("x"), "1").unwrap();
        assert!(dir_check(&d).unwrap_err().contains("already has files"));
        assert!(dir_check(&d.join("x"))
            .unwrap_err()
            .contains("not a folder"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn laravel_default_plan() {
        let p = build(&opts(Stack::Laravel), &env()).unwrap();
        assert_eq!(
            ids(&p),
            ["create", "link", "secure", "appurl", "migrate", "open"]
        );
        let c = &p.steps[0];
        assert_eq!(c.command, "laravel");
        assert_eq!(
            c.args,
            [
                "new",
                "blog",
                "--no-interaction",
                "--no-boost",
                "--database=sqlite"
            ]
        );
        assert_eq!(c.cwd.as_deref(), Some(Path::new("/Sites")));
        assert_eq!(p.db, Db::Sqlite);
        assert_eq!(p.url, "https://blog.test");
        assert!(p.missing.is_empty());
        let link = &p.steps[1];
        assert_eq!(link.args, ["link", "/Sites/blog", "--name", "blog"]);
    }

    #[test]
    fn laravel_starter_database_and_existing_dir() {
        let mut o = opts(Stack::Laravel);
        o.starter = Starter::React;
        o.db = Some(Db::Postgres);
        o.php = Some("8.4".into());
        let mut e = env();
        e.services = vec![pg()];
        e.dir_exists = true;
        let p = build(&o, &e).unwrap();
        assert_eq!(
            ids(&p),
            ["create", "database", "env", "link", "php", "secure", "appurl", "migrate", "open"]
        );
        let c = &p.steps[0];
        assert!(c.args.contains(&"--react".to_string()));
        assert!(c.args.contains(&"--npm".to_string()));
        assert!(c.args.contains(&"--force".to_string()));
        assert!(!c.args.iter().any(|a| a.starts_with("--database")));
        assert_eq!(p.steps[1].args, ["services", "create-db", "pg", "blog"]);
        match &p.steps[2].action {
            Action::MergeEnv { vars, path } => {
                assert_eq!(path, Path::new("/Sites/blog/.env"));
                assert!(vars.contains(&("DB_CONNECTION".into(), "pgsql".into())));
                assert!(vars.contains(&("DB_PORT".into(), "5433".into())));
                assert!(vars.contains(&("DB_DATABASE".into(), "blog".into())));
            }
            a => panic!("{a:?}"),
        }
        assert_eq!(p.steps[4].args, ["use", "8.4", "blog"]);
    }

    #[test]
    fn laravel_falls_back_to_composer_and_asks_for_the_installer_for_starters() {
        let mut e = env();
        e.machine.laravel_installer = false;
        let p = build(&opts(Stack::Laravel), &e).unwrap();
        assert_eq!(p.steps[0].command, "composer");
        assert_eq!(
            p.steps[0].args[..3],
            ["create-project", "laravel/laravel", "blog"]
        );
        let mut o = opts(Stack::Laravel);
        o.starter = Starter::Vue;
        let p = build(&o, &e).unwrap();
        assert!(p.missing.is_empty());
        assert_eq!(p.steps[0].args[1], "laravel/vue-starter-kit");
        assert!(ids(&p).contains(&"assets"));
        e.machine.composer = false;
        let p = build(&opts(Stack::Laravel), &e).unwrap();
        assert_eq!(p.missing[0].tool, "composer");
    }

    #[test]
    fn db_name_loses_hyphens_and_sole_service_is_chosen() {
        let mut o = opts(Stack::Laravel);
        o.name = "my-blog".into();
        let mut e = env();
        e.services = vec![pg()];
        let p = build(&o, &e).unwrap();
        assert_eq!(p.db, Db::Postgres);
        assert_eq!(p.db_name.as_deref(), Some("my_blog"));
        // Two services -> no guess, SQLite.
        e.services.push(DbService {
            name: "my".into(),
            engine: "mysql".into(),
            port: 3307,
        });
        assert_eq!(build(&o, &e).unwrap().db, Db::Sqlite);
        // A redis service is not a SQL service.
        e.services = vec![DbService {
            name: "r".into(),
            engine: "redis".into(),
            port: 6379,
        }];
        assert_eq!(build(&o, &e).unwrap().db, Db::Sqlite);
    }

    #[test]
    fn explicit_db_needs_a_running_service() {
        let mut o = opts(Stack::Laravel);
        o.db = Some(Db::Mysql);
        let err = build(&o, &env()).unwrap_err();
        assert!(err.contains("no running mysql service"), "{err}");
    }

    #[test]
    fn rails_is_a_thin_wrapper_of_rails_new() {
        let mut fresh = env();
        fresh.machine.rails_gem_needed = true;
        let p = build(&opts(Stack::Rails), &fresh).unwrap();
        assert_eq!(p.steps[0].command, "gem");
        assert_eq!(p.steps[0].args, ["install", "rails", "--no-document"]);
        assert_eq!(p.steps[1].command, "rails");

        let p = build(&opts(Stack::Rails), &env()).unwrap();
        assert_eq!(
            ids(&p),
            ["create", "link", "adapter", "migrate", "start", "secure", "open"]
        );
        assert_eq!(
            (p.steps[0].command.as_str(), p.steps[0].cwd.as_deref()),
            ("rails", Some(Path::new("/Sites")))
        );
        assert_eq!(p.steps[0].args, ["new", "blog", "--database=sqlite3"]);
        assert_eq!(p.steps[2].args, ["adapter", "set", "blog", "rails"]);
        let mig = p.steps.iter().find(|s| s.id == "migrate").unwrap();
        assert_eq!(mig.args, ["db:prepare"]);
        assert!(mig.env.is_empty(), "SQLite needs no DATABASE_URL");

        // A running Postgres: its URL goes to the migration step, never to .env.
        let mut e = env();
        e.services = vec![pg()];
        let p = build(&opts(Stack::Rails), &e).unwrap();
        assert_eq!(p.steps[0].args, ["new", "blog", "--database=postgresql"]);
        assert!(p
            .steps
            .iter()
            .all(|s| !matches!(s.action, Action::MergeEnv { .. })));
        let mig = p.steps.iter().find(|s| s.id == "migrate").unwrap();
        assert!(mig.env.contains(&(
            "DATABASE_URL".into(),
            "postgresql://postgres@127.0.0.1:5433/blog".into()
        )));

        // Missing generator is reported with its install command; bad requests fail.
        let mut e = env();
        e.machine.rails = false;
        let p = build(&opts(Stack::Rails), &e).unwrap();
        assert_eq!(p.missing[0].tool, "rails");
        let mut o = opts(Stack::Rails);
        o.starter = Starter::React;
        assert!(build(&o, &env()).is_err());
        o.starter = Starter::None;
        o.php = Some("8.3".into());
        assert!(build(&o, &env()).is_err());
        assert_eq!(Stack::parse("rails").unwrap().id(), "rails");
    }

    #[test]
    fn go_and_rust_use_the_official_cli_and_the_adapter() {
        let mut e = env();
        e.services = vec![pg()];
        let p = build(&opts(Stack::LaravelRust), &e).unwrap();
        assert_eq!(
            ids(&p),
            [
                "create", "database", "env", "link", "adapter", "migrate", "build", "start",
                "secure", "open"
            ]
        );
        assert_eq!(p.steps[0].command, "/h/.laravel/bin/laravel");
        assert_eq!(p.steps[0].args, ["new", "blog", "--rust"]);
        match &p.steps[2].action {
            Action::MergeEnv { vars, .. } => {
                assert!(vars.contains(&(
                    "DATABASE_URL".into(),
                    "postgres://postgres@127.0.0.1:5433/blog".into()
                )));
                assert!(vars.contains(&("DB_CONNECTION".into(), "postgres".into())));
            }
            a => panic!("{a:?}"),
        }
        assert_eq!(p.steps[4].args, ["adapter", "set", "blog", "laravel-rust"]);
        let mig = p.steps.iter().find(|s| s.id == "migrate").unwrap();
        assert_eq!(mig.command, "/h/.laravel/bin/laravel");
        assert_eq!(mig.args, ["migrate"]);
        let go = build(&opts(Stack::LaravelGo), &e).unwrap();
        assert_eq!(go.steps[0].args[2], "--go");
        assert_eq!(
            go.steps.iter().find(|s| s.id == "build").unwrap().command,
            "go"
        );
        // Without the official CLI: say how to get it.
        e.machine.laravel_cli = None;
        let p = build(&opts(Stack::LaravelGo), &e).unwrap();
        assert!(p.missing[0].install.contains("paddock laravel install"));
    }

    #[test]
    fn go_without_a_database_server_skips_the_db() {
        let p = build(&opts(Stack::LaravelGo), &env()).unwrap();
        assert_eq!(p.db, Db::None);
        assert!(!ids(&p).contains(&"migrate"));
        assert!(!p.notes.is_empty());
    }

    #[test]
    fn wordpress_needs_mysql_and_prefers_wp_cli() {
        let mut e = env();
        let err = build(&opts(Stack::Wordpress), &e).unwrap_err();
        assert!(err.contains("MySQL or MariaDB"), "{err}");
        e.services = vec![pg()];
        assert!(build(&opts(Stack::Wordpress), &e).is_err());
        e.services = vec![DbService {
            name: "my".into(),
            engine: "mariadb".into(),
            port: 3308,
        }];
        let p = build(&opts(Stack::Wordpress), &e).unwrap();
        assert_eq!(p.steps[0].command, "wp");
        assert_eq!(p.steps[0].args[..2], ["core", "download"]);
        let cfg = p.steps.iter().find(|s| s.id == "env").unwrap();
        assert!(cfg.args.contains(&"--dbhost=127.0.0.1:3308".to_string()));
        assert!(cfg.args.contains(&"--skip-check".to_string()));
        assert_eq!(p.docroot, Path::new("/Sites/blog"));
        // Composer only: core lives in wordpress/.
        e.machine.wp_cli = false;
        let p = build(&opts(Stack::Wordpress), &e).unwrap();
        assert_eq!(p.steps[0].command, "composer");
        assert_eq!(p.docroot, Path::new("/Sites/blog/wordpress"));
        assert!(p
            .steps
            .iter()
            .any(|s| s.args.contains(&"/Sites/blog/wordpress".to_string())));
        // Neither: report what is missing.
        e.machine.composer = false;
        let p = build(&opts(Stack::Wordpress), &e).unwrap();
        assert_eq!(p.missing[0].tool, "wp");
    }

    #[test]
    fn skeleton_stacks() {
        let mut o = opts(Stack::Static);
        o.secure = false;
        o.open = false;
        let p = build(&o, &env()).unwrap();
        assert_eq!(ids(&p), ["create", "link"]);
        match &p.steps[0].action {
            Action::WriteFiles { files } => {
                assert_eq!(files[0].0, Path::new("/Sites/blog/index.html"));
                assert!(files[0].1.contains("blog is running"));
            }
            a => panic!("{a:?}"),
        }
        let p = build(&opts(Stack::Php), &env()).unwrap();
        assert!(ids(&p).starts_with(&["create", "link"]));
        let p = build(&opts(Stack::Node), &env()).unwrap();
        assert_eq!(
            p.steps.iter().find(|s| s.id == "build").unwrap().args,
            ["install"]
        );
        let mut o = opts(Stack::Node);
        o.starter = Starter::React;
        let p = build(&o, &env()).unwrap();
        assert_eq!(
            p.steps[0].args,
            ["create", "vite@latest", "blog", "--", "--template", "react"]
        );
    }

    #[test]
    fn requests_that_make_no_sense_are_refused() {
        let mut o = opts(Stack::Static);
        o.starter = Starter::React;
        assert!(build(&o, &env()).is_err());
        let mut o = opts(Stack::Node);
        o.php = Some("8.3".into());
        assert!(build(&o, &env()).is_err());
        let mut o = opts(Stack::Php);
        o.php = Some("eight".into());
        assert!(build(&o, &env()).is_err());
        let mut o = opts(Stack::Php);
        o.name = "Bad Name".into();
        assert!(build(&o, &env()).is_err());
    }

    #[test]
    fn every_template_builds_a_runnable_plan() {
        let mut e = env();
        e.services = vec![DbService {
            name: "my".into(),
            engine: "mysql".into(),
            port: 3307,
        }];
        for id in Stack::ALL {
            let stack = Stack::parse(id).unwrap();
            assert_eq!(stack.id(), id);
            let p = build(&opts(stack), &e).unwrap_or_else(|x| panic!("{id}: {x}"));
            assert!(p.missing.is_empty(), "{id}: {:?}", p.missing);
            let ids = ids(&p);
            assert!(CREATE_STEPS.contains(&ids[0]), "{id}: {ids:?}");
            assert!(ids.contains(&"link"), "{id}");
            // Resuming finds a step by id, so ids must be unique.
            let mut u = ids.clone();
            u.sort_unstable();
            u.dedup();
            assert_eq!(u.len(), ids.len(), "{id}: {ids:?}");
            // A site with its own process is started, with an adapter that exists.
            if let Some(a) = stack.adapter() {
                assert!(adapter::builtin().contains_key(a), "{id}: {a}");
                assert!(ids.contains(&"start"), "{id}");
            }
        }
        // Nothing installed: every template with a toolchain says how to get it.
        e.machine = Machine::default();
        for id in Stack::ALL.iter().filter(|i| **i != "static") {
            let p = build(&opts(Stack::parse(id).unwrap()), &e).unwrap();
            assert!(!p.missing.is_empty(), "{id}");
            assert!(p.missing.iter().all(|m| !m.install.is_empty()), "{id}");
        }
    }

    #[test]
    fn templates_keep_their_own_database_and_name_rules() {
        let mut e = env();
        e.services = vec![pg()];
        assert_eq!(build(&opts(Stack::Nextjs), &e).unwrap().db, Db::None);
        assert_eq!(build(&opts(Stack::Django), &e).unwrap().db, Db::Sqlite);
        let mut o = opts(Stack::Django);
        o.db = Some(Db::Postgres);
        assert!(build(&o, &e).unwrap_err().contains("isn't wired up"));
        let mut o = opts(Stack::Axum);
        o.name = "1api".into();
        assert!(build(&o, &e).unwrap_err().contains("starts with a letter"));
        let mut o = opts(Stack::Phoenix);
        o.name = "my-app".into();
        let p = build(&o, &e).unwrap();
        assert!(p.steps[0].command_line().contains("--app my_app"));
    }

    #[test]
    fn config_dir_is_forwarded_to_child_paddock_calls() {
        let mut e = env();
        e.config_dir = Some("/scratch".into());
        let p = build(&opts(Stack::Static), &e).unwrap();
        assert_eq!(p.steps[1].args[..2], ["--config-dir", "/scratch"]);
    }

    #[test]
    fn env_merge_replaces_in_place_and_keeps_other_keys() {
        let src = "APP_NAME=Laravel\n# DB_HOST=127.0.0.1\nDB_CONNECTION=sqlite\nAPP_KEY=base64:abc\n# DB_DATABASE=laravel\nDB_PORT=3306\n";
        let out = merge_env(
            src,
            &[
                ("DB_CONNECTION".into(), "pgsql".into()),
                ("DB_HOST".into(), "127.0.0.1".into()),
                ("DB_DATABASE".into(), "blog".into()),
                ("DB_USERNAME".into(), "postgres".into()),
                ("DB_PASSWORD".into(), String::new()),
            ],
        );
        assert_eq!(
            out,
            "APP_NAME=Laravel\nDB_HOST=127.0.0.1\nDB_CONNECTION=pgsql\nAPP_KEY=base64:abc\nDB_DATABASE=blog\nDB_PORT=3306\nDB_USERNAME=postgres\nDB_PASSWORD=\n"
        );
        // Idempotent, and an empty file works.
        assert_eq!(
            merge_env(&out, &[("DB_DATABASE".into(), "blog".into())]),
            out
        );
        assert_eq!(merge_env("", &[("A".into(), "b c".into())]), "A=\"b c\"\n");
    }
}
