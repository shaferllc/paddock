//! Tinker languages other than PHP. Every one speaks the PHP runner's NDJSON
//! protocol, so no UI needs per-language rendering.
//!
//! Three shapes: *scripts* (a runner piped on stdin), *compiled* (a temp program
//! built outside the project, then run) and *host* (bash, sql: this process
//! synthesises the events).
//!
//! Project code (framework boot, imports, build scripts, a project venv) only
//! runs once the project is trusted (`paddock tinker trust`); until then the run
//! happens in an empty scratch directory.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use serde::Serialize;

use super::events::{Event, Frame};
use super::transport::{Spawn, Transport, REQ_ENV};
use super::{
    build_cache, complete, execute, magic, request, sql, trust, ExecOptions, Outcome, Request,
    Target,
};

mod csharp;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Language {
    pub id: &'static str,
    pub label: &'static str,
    /// The program that must be on the site's PATH.
    pub tool: &'static str,
    pub starter: &'static str,
}

macro_rules! lang {
    ($id:literal, $label:literal, $tool:literal, $starter:expr) => {
        Language {
            id: $id,
            label: $label,
            tool: $tool,
            starter: $starter,
        }
    };
}

pub const LANGUAGES: &[Language] = &[
    lang!("php", "PHP", "php", "PHP_VERSION"),
    lang!("python", "Python", "python3", "import sys\nsys.version"),
    lang!("javascript", "JavaScript", "node", "const os = await import('node:os')\n({ platform: os.platform(), cpus: os.cpus().length })"),
    lang!("typescript", "TypeScript", "node", "type User = { id: number; name: string }\nconst users: User[] = [{ id: 1, name: 'Ada' }]\nusers"),
    lang!("ruby", "Ruby", "ruby", "[RUBY_VERSION, (1..5).map { |n| n * n }]"),
    lang!("go", "Go", "go", "words := strings.Fields(\"hello from go\")\nwords"),
    lang!("rust", "Rust", "cargo", "let squares: Vec<u32> = (1..=5).map(|n| n * n).collect();\nsquares"),
    lang!("java", "Java", "javac", "var list = List.of(\"hello\", \"from\", \"java\");\nlist"),
    lang!("csharp", "C#", "dotnet", "var squares = Enumerable.Range(1, 5).Select(n => n * n).ToList();\nsquares"),
    lang!("elixir", "Elixir", "elixir", "Enum.map(1..5, &(&1 * &1))"),
    lang!("swift", "Swift", "swiftc", "let squares = (1...5).map { $0 * $0 }\nsquares"),
    lang!("lua", "Lua", "lua", "local t = {}\nfor i = 1, 5 do t[i] = i * i end\nt"),
    lang!("perl", "Perl", "perl", "my %h = (name => 'perl', n => [1, 2, 3]);\n\\%h"),
    lang!("bash", "Bash", "bash", "echo \"$SHELL\"\npwd"),
    lang!("sql", "SQL", "", "select 1 as one, 'two' as two;"),
];

pub fn get(id: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.id == id)
}

/// The language a project directory is written in, from marker files only
/// (nothing is executed). PHP wins ties: a Laravel app also has package.json.
pub fn detect(dir: &Path) -> &'static str {
    let has = |f: &str| dir.join(f).exists();
    let any = |fs: &[&str]| fs.iter().any(|f| has(f));
    if any(&[
        "composer.json",
        "artisan",
        "wp-load.php",
        "wp-config.php",
        "index.php",
        "public/index.php",
    ]) {
        "php"
    } else if has("Gemfile") {
        "ruby"
    } else if any(&[
        "manage.py",
        "pyproject.toml",
        "requirements.txt",
        "Pipfile",
        "setup.py",
    ]) {
        "python"
    } else if has("mix.exs") {
        "elixir"
    } else if has("go.mod") {
        "go"
    } else if has("Cargo.toml") {
        "rust"
    } else if any(&["pom.xml", "build.gradle", "build.gradle.kts"]) {
        "java"
    } else if has("global.json") || crate::runtimes::has_dotnet_project(dir) {
        "csharp"
    } else if has("Package.swift") {
        "swift"
    } else if any(&["tsconfig.json", "deno.json", "deno.jsonc"]) {
        "typescript"
    } else if has("package.json") {
        "javascript"
    } else {
        "php"
    }
}

/// Removes the directory when dropped, so a failed, killed or cancelled build
/// never leaves files behind.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<TempDir> {
        let p = std::env::temp_dir().join(format!("paddock-run-{}", request::new_nonce()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut b = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&p)
            .with_context(|| format!("creating {}", p.display()))?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Everything one run needs.
pub(super) struct Ctx<'a> {
    pub home: Option<&'a str>,
    /// Where the code runs: the project when trusted, else an empty directory.
    pub cwd: PathBuf,
    /// The project directory, trusted or not (only for reading config).
    pub project: PathBuf,
    pub trusted: bool,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub path: Vec<PathBuf>,
    /// Nothing under this directory may be executed.
    guard: Option<PathBuf>,
    pub nonce: String,
    pub cancel: Option<Arc<AtomicBool>>,
    pub started: Instant,
    pub req: Request,
    /// Set when the code runs on a saved connection. `cwd` is then a directory
    /// *there*, and nothing local is read or searched.
    pub remote: Option<Box<dyn Transport>>,
}

/// Run `"$@"` under the target's own `timeout` (`$0` seconds) when it has one:
/// killing the local client does not stop a process on the other side.
const REMOTE_LIMIT: &str =
    r#"command -v timeout >/dev/null 2>&1 && exec timeout "$0" "$@"; exec "$@""#;

impl Ctx<'_> {
    /// The process for `argv`: here, or on the connection.
    pub fn launch(&self, argv: Vec<String>, cwd: &Path, env: &[(&str, String)]) -> Result<Spawn> {
        let Some(remote) = &self.remote else {
            return Ok(self.spawn(argv, cwd, env));
        };
        let t = self.req.options.timeout_ms;
        if t == 0 {
            return remote.program(env, &argv);
        }
        let mut wrapped = vec![
            "sh".into(),
            "-c".into(),
            REMOTE_LIMIT.into(),
            (t / 1000 + 3).to_string(),
        ];
        wrapped.extend(argv);
        remote.program(env, &wrapped)
    }

    pub fn tool(&self, name: &str) -> Option<PathBuf> {
        if self.remote.is_some() {
            return Some(name.into()); // the target's PATH decides
        }
        find_tool(&self.path, name, self.guard.as_deref())
    }

    fn need(&self, name: &str) -> Result<PathBuf> {
        self.tool(name).with_context(|| {
            format!("`{name}` is not installed (or not on this site's PATH). Install it, or see `paddock runtime`.")
        })
    }

    /// Milliseconds left of the run's time limit (0 = no limit).
    fn remaining(&self) -> u64 {
        let t = self.req.options.timeout_ms;
        if t == 0 {
            return 0;
        }
        (t + 3_000)
            .saturating_sub(self.started.elapsed().as_millis() as u64)
            .max(1)
    }

    pub fn spawn(&self, argv: Vec<String>, cwd: &Path, extra: &[(&str, String)]) -> Spawn {
        let mut env = self.env.clone();
        env.extend(extra.iter().map(|(k, v)| (k.to_string(), v.clone())));
        Spawn {
            argv,
            env,
            cwd: Some(cwd.to_path_buf()),
            stdin_script: false,
        }
    }

    pub fn exec(
        &self,
        spawn: &Spawn,
        script: Option<String>,
        raw: bool,
        on_event: &mut dyn FnMut(Event, String),
    ) -> Result<Outcome> {
        execute(
            spawn,
            &ExecOptions {
                wall_timeout_ms: self.remaining(),
                cancel: self.cancel.clone(),
                nonce: Some(self.nonce.clone()),
                script,
                env_remove: self.env_remove.clone(),
                raw,
            },
            on_event,
        )
    }
}

pub(super) fn emit(on_event: &mut dyn FnMut(Event, String), ev: Event) {
    let raw = serde_json::to_string(&ev).unwrap_or_default();
    on_event(ev, raw);
}

pub(super) fn start(
    on_event: &mut dyn FnMut(Event, String),
    language: &str,
    driver: &str,
    runtime: &str,
    cwd: &Path,
) {
    emit(
        on_event,
        Event::Start {
            driver: driver.into(),
            php: String::new(),
            sapi: String::new(),
            cwd: cwd.to_string_lossy().into_owned(),
            framework_version: None,
            language: Some(language.into()),
            runtime: Some(runtime.into()),
        },
    );
}

pub(super) fn error(
    on_event: &mut dyn FnMut(Event, String),
    class: &str,
    message: &str,
    line: u32,
) {
    emit(
        on_event,
        Event::Error {
            class: class.into(),
            message: message.trim().into(),
            file: if line > 0 {
                "tinker".into()
            } else {
                String::new()
            },
            line,
            trace: Vec::<Frame>::new(),
        },
    );
}

pub(super) fn finish(
    on_event: &mut dyn FnMut(Event, String),
    started: Instant,
    queries: u64,
    ok: bool,
) {
    emit(
        on_event,
        Event::End {
            ms: started.elapsed().as_secs_f64() * 1000.0,
            memory_peak: 0,
            queries,
            ok,
        },
    );
}

fn warn(on_event: &mut dyn FnMut(Event, String), message: String) {
    emit(
        on_event,
        Event::Warning {
            severity: "Paddock".into(),
            message,
            file: String::new(),
            line: 0,
        },
    );
}

/// Variables that make an interpreter or client load extra code or config.
/// Dropped whenever project code may not run: a shell hook (direnv and friends)
/// can point any of them into the project.
const INJECTORS: &[&str] = &[
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "VIRTUAL_ENV",
    "NODE_PATH",
    "NODE_OPTIONS",
    "RUBYLIB",
    "RUBYOPT",
    "BUNDLE_GEMFILE",
    "PERL5LIB",
    "PERL5OPT",
    "PERLLIB",
    "LUA_PATH",
    "LUA_CPATH",
    "LUA_INIT",
    "LUA_INIT_5_1",
    "LUA_INIT_5_3",
    "LUA_INIT_5_4",
    "CLASSPATH",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "_JAVA_OPTIONS",
    "BASH_ENV",
    "ENV",
    "GOFLAGS",
    "GOWORK",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "ERL_LIBS",
    "ERL_AFLAGS",
    "ERL_ZFLAGS",
    "MIX_EXS",
    "DOTNET_STARTUP_HOOKS",
    "DOTNET_ADDITIONAL_DEPS",
    "CORECLR_ENABLE_PROFILING",
    "CORECLR_PROFILER",
    "CORECLR_PROFILER_PATH",
    "MSBuildExtensionsPath",
    "MSBuildSDKsPath",
    "MSBUILD_EXE_PATH",
    "ERL_FLAGS",
    "ELIXIR_ERL_OPTIONS",
    "PSQLRC",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGSYSCONFDIR",
    "MYSQL_HOME",
    "SQLITE_HISTORY",
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
];

/// What an untrusted C# build may inherit. MSBuild turns *every* environment
/// variable into a property (case-insensitively), and dozens of properties name
/// a file to import, so a deny list cannot cover it.
const MSBUILD_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "DOTNET_ROOT",
    "DOTNET_CLI_HOME",
    "DOTNET_CLI_TELEMETRY_OPTOUT",
    "NUGET_PACKAGES",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SystemRoot",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramFiles",
];

/// The inherited variables an untrusted C# build must not see.
fn msbuild_strip(names: impl Iterator<Item = std::ffi::OsString>) -> Vec<String> {
    names
        .filter_map(|n| n.into_string().ok())
        .filter(|n| !MSBUILD_ENV.contains(&n.as_str()))
        .collect()
}

/// The canonical directory nothing may be executed from. `None` for `/`, the
/// home directory and their parents: they are not a project, and excluding them
/// would exclude every installed tool.
fn guarded(dir: &Path) -> Option<PathBuf> {
    let dir = fs::canonicalize(dir).ok()?;
    let home = std::env::var_os("HOME").and_then(|h| fs::canonicalize(h).ok());
    (dir.parent().is_some() && !home.is_some_and(|h| h.starts_with(&dir))).then_some(dir)
}

/// Does `p`, or what it links to, live under `guard`?
fn within(p: &Path, guard: Option<&Path>) -> bool {
    guard.is_some_and(|g| p.starts_with(g) || fs::canonicalize(p).is_ok_and(|c| c.starts_with(g)))
}

fn find_tool(path: &[PathBuf], name: &str, guard: Option<&Path>) -> Option<PathBuf> {
    path.iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file() && !within(p, guard))
}

struct Environment {
    set: Vec<(String, String)>,
    remove: Vec<String>,
    path: Vec<PathBuf>,
    /// Set when project code may not run.
    guard: Option<PathBuf>,
}

/// The environment of a run for `dir`. `project_code` says whether anything
/// from the project may execute (it is trusted, and the language wants it).
fn environment(
    home: Option<&str>,
    dir: &Path,
    project_code: bool,
    base: Option<std::ffi::OsString>,
) -> Environment {
    // The site's pinned runtimes (read from files, nothing executed).
    let site = crate::runtimes::site_env(home, dir, Some(dir), base.as_deref());
    let mut path: Vec<PathBuf> = std::env::split_paths(
        &site
            .path
            .clone()
            .map(Into::into)
            .or(base)
            .unwrap_or_default(),
    )
    .collect();
    // The daemon's launchd PATH is minimal.
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    path.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    path.extend([".cargo/bin", ".bun/bin", ".deno/bin"].map(|d| user_home.join(d)));
    let mut set = site.set.clone();
    let mut remove = site.remove.clone();
    let guard = if project_code { None } else { guarded(dir) };
    // A relative entry resolves against whatever directory the run is in.
    path.retain(|p| p.is_absolute() && !within(p, guard.as_deref()));
    if !project_code {
        // A venv is a project-supplied interpreter.
        set.retain(|(k, _)| !INJECTORS.contains(&k.as_str()));
        remove.extend(INJECTORS.iter().map(|k| k.to_string()));
    }
    if let Ok(joined) = std::env::join_paths(&path) {
        set.push(("PATH".into(), joined.to_string_lossy().into_owned()));
    }
    Environment {
        set,
        remove,
        path,
        guard,
    }
}

/// What a UI needs for its language picker. Reads files only.
pub fn catalogue(home: Option<&str>, dir: Option<&Path>) -> serde_json::Value {
    let dir = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let env = environment(home, &dir, false, std::env::var_os("PATH"));
    let languages: Vec<serde_json::Value> = LANGUAGES
        .iter()
        .map(|l| {
            let available =
                l.tool.is_empty() || find_tool(&env.path, l.tool, env.guard.as_deref()).is_some();
            serde_json::json!({"id": l.id, "label": l.label, "starter": l.starter, "available": available})
        })
        .collect();
    serde_json::json!({
        "detected": detect(&dir),
        "trusted": trust::project_trusted(home, &dir),
        "languages": languages,
    })
}

/// Languages that can run on a connection: their runner (or the code itself)
/// travels on stdin, so nothing is written or built on the target.
const REMOTE: &[&str] = &[
    "python",
    "javascript",
    "typescript",
    "ruby",
    "lua",
    "perl",
    "bash",
    "sql",
];

/// Run a non-PHP request, locally or on `remote`.
pub(super) fn run(
    home: Option<&str>,
    target: &Target,
    remote: Option<Box<dyn Transport>>,
    mut req: Request,
    cancel: Option<Arc<AtomicBool>>,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    let lang = get(&req.language).with_context(|| {
        let ids: Vec<&str> = LANGUAGES.iter().map(|l| l.id).collect();
        format!(
            "unknown language `{}`. Known: {}.",
            req.language,
            ids.join(", ")
        )
    })?;
    let completing = req.mode.as_deref() == Some("complete");
    // The completers are only wired for this machine; a connection gets an empty list.
    if completing && (remote.is_some() || complete::script(lang.id).is_none()) {
        emit(
            on_event,
            Event::Completions {
                items: vec![],
                prefix: String::new(),
            },
        );
        finish(on_event, Instant::now(), 0, true);
        return Ok(Outcome {
            ok: true,
            exit_code: Some(0),
            ..Default::default()
        });
    }
    if remote.is_some() && !REMOTE.contains(&lang.id) {
        bail!(
            "{} cannot run over a connection (it would have to be written or built on the target). Run it on this machine.",
            lang.label
        );
    }
    if !completing && req.options.magic_comments {
        req.code = magic::rewrite(lang.id, &req.code);
    }
    let scratch = TempDir::new()?;
    // Go compares paths textually, and macOS temp dirs are symlinks.
    let scratch_dir = fs::canonicalize(&scratch.0).unwrap_or_else(|_| scratch.0.clone());
    // SQL only reads the project's connection settings, so it needs no trust,
    // and for the same reason nothing from the project may ever run for it.
    let sql = lang.id == "sql";
    let trusted = !sql && trust::project_trusted(home, &target.dir);
    let cwd = if trusted {
        target.dir.clone()
    } else {
        scratch.0.clone()
    };
    let mut project = target.dir.clone();
    let (mut cwd, mut trusted) = (cwd, trusted);
    let mut env = match &remote {
        None => environment(home, &target.dir, trusted, std::env::var_os("PATH")),
        Some(t) => {
            // Like PHP: a connection is the user's own choice, so the app in its
            // directory boots without local trust. Without a directory, nothing
            // does. Local files and the local environment play no part.
            let dir = t.remote_cwd();
            trusted = !sql && dir.is_some();
            cwd = PathBuf::from(dir.as_deref().unwrap_or("."));
            project = scratch.0.clone();
            Environment {
                set: vec![],
                remove: vec![],
                path: vec![],
                guard: None,
            }
        }
    };
    // MSBuild reads every variable as a setting, so an untrusted C# build keeps few.
    if remote.is_none() && lang.id == "csharp" && !trusted {
        env.remove
            .extend(msbuild_strip(std::env::vars_os().map(|(k, _)| k)));
    }
    req.cwd = cwd.to_string_lossy().into_owned();
    req.project = trusted;

    let ctx = Ctx {
        home,
        cwd,
        project,
        trusted,
        remote,
        env: env.set,
        env_remove: env.remove,
        path: env.path,
        guard: env.guard,
        nonce: request::new_nonce(),
        cancel,
        started: Instant::now(),
        req,
    };
    if completing {
        return complete::run(ctx, &scratch.0, on_event);
    }
    // The protocol promises `start` first, so the notice follows it.
    let mut notice = (ctx.remote.is_none() && !trusted && !sql && detect(&target.dir) != "php").then(|| {
        let name = target
            .site
            .clone()
            .unwrap_or_else(|| target.dir.display().to_string());
        format!(
            "This project is not trusted, so the code ran outside it (no framework boot, no project imports). Run `paddock tinker trust {name}` to allow it."
        )
    });
    let mut forward = |ev: Event, raw: String| {
        let started = matches!(ev, Event::Start { .. });
        // A run that dies before `start` still gets the notice, ahead of `end`.
        let ending = matches!(ev, Event::End { .. });
        if ending {
            if let Some(m) = notice.take() {
                warn(on_event, m);
            }
        }
        on_event(ev, raw);
        if started {
            if let Some(m) = notice.take() {
                warn(on_event, m);
            }
        }
    };
    let on_event: &mut dyn FnMut(Event, String) = &mut forward;
    match lang.id {
        "sql" => sql::run(&ctx, &scratch.0, on_event),
        "bash" => bash(&ctx, on_event),
        "go" => go(&ctx, &scratch_dir, on_event),
        "rust" => rust(&ctx, &scratch.0, on_event),
        "java" => java(&ctx, &scratch.0, on_event),
        "csharp" => csharp::run(&ctx, &scratch_dir, on_event),
        "swift" => swift(&ctx, &scratch.0, on_event),
        _ => script(&ctx, &scratch.0, on_event),
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

pub(super) fn script(
    ctx: &Ctx,
    tmp: &Path,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    let mut req = ctx.req.clone();
    req.nonce = Some(ctx.nonce.clone());
    let reqenv = [(REQ_ENV, req.to_base64())];
    let plain = [
        ("PADDOCK_TINKER_NONCE", ctx.nonce.clone()),
        ("PADDOCK_TINKER_CODE", ctx.req.code.clone()),
    ];
    // Lua's code travels in the script itself: an environment variable would
    // have to be written into the remote command line.
    let lua_env = [("PADDOCK_TINKER_NONCE", ctx.nonce.clone())];
    let has = |f: &str| ctx.trusted && ctx.project.join(f).exists();
    if ctx.req.options.read_only
        && !matches!(
            req.language.as_str(),
            "python" | "ruby" | "javascript" | "typescript"
        )
    {
        bail!("read-only runs are not supported for {}", req.language);
    }
    let ruby_env;
    let elixir_env;
    let (argv, runner, extra): (Vec<String>, &str, &[(&str, String)]) = match req.language.as_str()
    {
        "python" if ctx.remote.is_some() => {
            // Fixed text: the app's own virtualenv when it has one.
            let pick = if ctx.trusted {
                "[ -x .venv/bin/python ] && exec .venv/bin/python -; exec python3 -"
            } else {
                "exec python3 -"
            };
            (
                vec!["sh".into(), "-c".into(), pick.into()],
                include_str!("runners/runner.py"),
                &reqenv,
            )
        }
        "python" => {
            let venv = ctx
                .trusted
                .then(|| crate::runtimes::find_venv(&ctx.project, Some(&ctx.project)))
                .flatten();
            let py = match venv {
                Some(v) => v.join("bin/python"),
                None => ctx
                    .tool("python3")
                    .or_else(|| ctx.tool("python"))
                    .context("`python3` is not installed.")?,
            };
            // -P: the scratch cwd is not an import source (the runner adds the project itself).
            (
                vec![s(&py), "-".into()],
                include_str!("runners/runner.py"),
                &reqenv,
            )
        }
        "javascript" | "typescript" => {
            let deno = (has("deno.json") || has("deno.jsonc") || has("deno.lock"))
                .then(|| ctx.tool("deno"))
                .flatten();
            let bun = (has("bun.lock") || has("bun.lockb") || has("bunfig.toml"))
                .then(|| ctx.tool("bun"))
                .flatten();
            let argv = if let Some(d) = deno {
                vec![s(&d), "run".into(), "-A".into(), "-".into()]
            } else if let Some(b) = bun {
                vec![s(&b), "run".into(), "-".into()]
            } else {
                vec![
                    s(&ctx.need("node")?),
                    "--no-warnings".into(),
                    "--input-type=module".into(),
                ]
            };
            (argv, include_str!("runners/runner.mjs"), &reqenv)
        }
        "ruby" => {
            let mut env = reqenv.to_vec();
            if ctx.remote.is_some() && ctx.trusted {
                // The runner looks for the Gemfile on the target.
                env.push(("PADDOCK_TINKER_BUNDLE", "auto".into()));
            } else if has("Gemfile") {
                env.push(("PADDOCK_TINKER_BUNDLE", "1".into()));
            }
            ruby_env = env;
            (
                vec![s(&ctx.need("ruby")?), "-".into()],
                include_str!("runners/runner.rb"),
                &ruby_env,
            )
        }
        "perl" => (
            vec![s(&ctx.need("perl")?), "-".into()],
            include_str!("runners/runner.pl"),
            &reqenv,
        ),
        "lua" => {
            let lua = ctx
                .tool("lua")
                .or_else(|| ctx.tool("luajit"))
                .context("`lua` is not installed.")?;
            (
                vec![s(&lua), "-".into()],
                include_str!("runners/runner.lua"),
                &lua_env,
            )
        }
        "elixir" => {
            let file = tmp.join("runner.exs");
            fs::write(&file, include_str!("runners/runner.exs"))?;
            let mut env = plain.to_vec();
            let argv = if has("mix.exs") {
                let mix = s(&ctx.need("mix")?);
                // `_build` goes to Paddock's cache, not into the project.
                let key = format!("elixir-{}", cache_key(&ctx.project));
                env.push(("MIX_BUILD_PATH", s(&build_cache::dir(ctx.home, &key)?)));
                let compile = ctx.spawn(vec![mix.clone(), "compile".into()], &ctx.cwd, &env);
                if let Some((text, out)) = build(ctx, &compile)? {
                    return Ok(build_failed(ctx, "elixir", &text, out, 0, on_event));
                }
                vec![mix, "run".into(), "--no-compile".into(), s(&file)]
            } else {
                vec![s(&ctx.need("elixir")?), s(&file)]
            };
            elixir_env = env;
            (argv, "", &elixir_env)
        }
        other => bail!("no runner for `{other}`"),
    };
    let completion = (ctx.req.mode.as_deref() == Some("complete"))
        .then(|| complete::script(&ctx.req.language))
        .flatten();
    let spawn = ctx.launch(argv, &ctx.cwd, extra)?;
    let script = match req.language.as_str() {
        "lua" => format!(
            "local PADDOCK_CODE = {}\n{runner}",
            lua_string(&ctx.req.code)
        ),
        _ => completion.unwrap_or_else(|| runner.to_string()),
    };
    ctx.exec(&spawn, Some(script), false, on_event)
}

/// A Lua string literal of exactly these bytes: every one a decimal escape, so
/// no content can end the literal.
fn lua_string(code: &str) -> String {
    let body: String = code.bytes().map(|b| format!("\\{b:03}")).collect();
    format!("\"{body}\"")
}

fn no_read_only(ctx: &Ctx) -> Result<()> {
    if ctx.req.options.read_only {
        bail!("read-only runs are not supported for {}", ctx.req.language);
    }
    Ok(())
}

fn first_number_after(text: &str, marker: &str) -> Option<u32> {
    text.split(marker).skip(1).find_map(|rest| {
        let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
        n.parse().ok()
    })
}

fn bash(ctx: &Ctx, on_event: &mut dyn FnMut(Event, String)) -> Result<Outcome> {
    no_read_only(ctx)?;
    let spawn = ctx.launch(
        vec![
            s(&ctx.need("bash")?),
            "--noprofile".into(),
            "--norc".into(),
            "-s".into(),
        ],
        &ctx.cwd,
        &[],
    )?;
    start(on_event, "bash", "plain", "Bash", &ctx.cwd);
    let out = ctx.exec(&spawn, Some(ctx.req.code.clone()), true, on_event)?;
    let ok = out.exit_code == Some(0) && !out.timed_out && !out.cancelled;
    let line = first_number_after(&out.stderr, "line ").unwrap_or(0);
    if !ok {
        stopped(ctx, &out, on_event, || {
            let mut m = out.stderr.trim().to_string();
            if m.is_empty() {
                m = format!("exited with status {}", out.exit_code.unwrap_or(-1));
            }
            ("ExitStatus", m, line)
        });
    } else if !out.stderr.trim().is_empty() {
        emit(
            on_event,
            Event::Log {
                level: "stderr".into(),
                message: out.stderr.trim().into(),
                context: None,
            },
        );
    }
    finish(on_event, ctx.started, 0, ok);
    Ok(Outcome { ok, ..out })
}

/// The error event for a raw process that did not succeed.
fn stopped(
    ctx: &Ctx,
    out: &Outcome,
    on_event: &mut dyn FnMut(Event, String),
    other: impl FnOnce() -> (&'static str, String, u32),
) {
    if out.cancelled {
        error(on_event, "Cancelled", "The run was cancelled.", 0);
    } else if out.timed_out {
        let m = format!(
            "The run exceeded {} ms and was killed.",
            ctx.req.options.timeout_ms
        );
        error(on_event, "Timeout", &m, 0);
    } else {
        let (class, message, line) = other();
        error(on_event, class, &message, line);
    }
}

/// Run a compiler. `Ok(None)` on success, otherwise its output and outcome.
fn build(ctx: &Ctx, spawn: &Spawn) -> Result<Option<(String, Outcome)>> {
    let mut text = String::new();
    let out = ctx.exec(spawn, None, true, &mut |ev, _| {
        if let Event::Stdout { text: t, .. } = ev {
            text.push_str(&t);
        }
    })?;
    if out.exit_code == Some(0) && !out.timed_out && !out.cancelled {
        return Ok(None);
    }
    text.push_str(&out.stderr);
    Ok(Some((text, out)))
}

fn build_failed(
    ctx: &Ctx,
    language: &str,
    text: &str,
    out: Outcome,
    line: u32,
    on_event: &mut dyn FnMut(Event, String),
) -> Outcome {
    start(on_event, language, "plain", language, &ctx.cwd);
    stopped(ctx, &out, on_event, || {
        ("CompileError", text.chars().take(8000).collect(), line)
    });
    finish(on_event, ctx.started, 0, false);
    Outcome { ok: false, ..out }
}

/// The trailing expression of a block of statements: `(1-based first line,
/// byte offset, expression without a trailing `;`)`. A guess; the compiler has
/// the final say (the caller falls back to the code as written).
pub(super) fn tail_expr(code: &str) -> Option<(u32, usize, String)> {
    let lines: Vec<&str> = code.split_inclusive('\n').collect();
    let skip = |l: &str| l.trim().is_empty() || l.trim_start().starts_with("//");
    let end = lines.iter().rposition(|l| !skip(l))? + 1;
    let balance = |t: &str| {
        t.chars().fold(0i32, |n, c| match c {
            '(' | '[' | '{' => n + 1,
            ')' | ']' | '}' => n - 1,
            _ => n,
        })
    };
    let mut start = end - 1;
    while start > 0
        && (balance(&lines[start..end].concat()) < 0 || lines[start].trim_start().starts_with('.'))
    {
        start -= 1;
    }
    let mut offset: usize = lines[..start].iter().map(|l| l.len()).sum();
    let mut text = lines[start..end].concat();
    // `a := 1; a` on one line: only the part after the last statement break.
    if end - start == 1 {
        if let Some(i) = text.trim_end().trim_end_matches(';').rfind("; ") {
            if balance(&text[..i]) == 0 && !text.trim_start().starts_with("for") {
                offset += i + 2;
                text = text[i + 2..].to_string();
            }
        }
    }
    let expr = text.trim().trim_end_matches(';').trim_end().to_string();
    let word: String = expr
        .chars()
        .take_while(|c| c.is_alphanumeric() || "_.!".contains(*c))
        .collect();
    const STATEMENTS: &[&str] = &[
        "if",
        "for",
        "while",
        "return",
        "let",
        "var",
        "func",
        "fn",
        "struct",
        "type",
        "import",
        "use",
        "class",
        "enum",
        "switch",
        "defer",
        "go",
        "const",
        "println!",
        "print!",
        "eprintln!",
        "print",
        "fmt.Println",
        "fmt.Printf",
        "fmt.Print",
        "System.out.println",
        "System.out.print",
        "System.out.printf",
        "dump",
        "dump!",
        "using",
        "foreach",
        "record",
        "namespace",
        "Console.WriteLine",
        "Console.Write",
    ];
    if expr.is_empty() || expr.starts_with('}') || STATEMENTS.contains(&word.as_str()) {
        return None;
    }
    Some((start as u32 + 1, offset, expr))
}

/// `code` with its trailing expression wrapped as `{prefix}{line}, expr{suffix}`.
fn wrap_tail(code: &str, prefix: &str, suffix: &str) -> Option<String> {
    let (line, offset, expr) = tail_expr(code)?;
    Some(format!("{}{prefix}{line}, {expr}{suffix}", &code[..offset]))
}

// ---------------------------------------------------------------- build cache

/// Builds kept for the next identical run.
// ponytail: a count, not a size (Go and Rust binaries are a few MB each).
const KEPT_BUILDS: usize = 32;

/// Variables of our own environment that change what a compiler produces.
const BUILD_ENV: &[&str] = &[
    "CGO_ENABLED",
    "DEVELOPER_DIR",
    "GOARCH",
    "GOOS",
    "GOROOT",
    "GOTOOLCHAIN",
    "JAVA_HOME",
    "RUSTFLAGS",
    "RUSTUP_TOOLCHAIN",
    "SDKROOT",
];

/// Where the build of exactly these sources by this toolchain is kept. Only for
/// self-contained programs: one that links the project would go stale silently.
fn slot(ctx: &Ctx, tool: &str, sources: &[&str]) -> Option<PathBuf> {
    let tool = fs::canonicalize(tool).ok()?;
    let meta = fs::metadata(&tool).ok()?;
    let ours: Vec<_> = BUILD_ENV.iter().map(std::env::var_os).collect();
    let key = format!(
        "{:?}",
        (
            env!("CARGO_PKG_VERSION"),
            &tool,
            meta.modified().ok(),
            meta.len(),
            &ctx.env,
            ours,
            sources
        )
    );
    let hash = crate::snapshot::sha256_hex(key.as_bytes());
    let name = format!("{}-{}", ctx.req.language, &hash[..32]);
    Some(super::dir(ctx.home).ok()?.join("build/cache").join(name))
}

/// The kept build, marked as recently used.
fn reuse(slot: Option<&Path>) -> Option<PathBuf> {
    let slot = slot.filter(|s| s.is_dir())?;
    let _ = fs::File::open(slot).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    Some(slot.to_path_buf())
}

/// Keep `outputs` in `slot` and drop the least recently used builds. The slot
/// appears in one rename, so a concurrent run never sees half of it.
fn keep(slot: Option<&Path>, outputs: &[PathBuf]) -> Option<PathBuf> {
    let slot = slot?;
    let root = slot.parent()?;
    let part = root.join(format!(".part-{}", request::new_nonce()));
    // Builds hold the user's code, so the cache is private like the temp dirs.
    fs::create_dir_all(root).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).ok()?;
    }
    let copied = fs::create_dir(&part).is_ok()
        && outputs.iter().all(|f| {
            f.file_name()
                .is_some_and(|n| fs::copy(f, part.join(n)).is_ok())
        });
    if !copied || fs::rename(&part, slot).is_err() {
        let _ = fs::remove_dir_all(&part);
    }
    let mut all: Vec<_> = fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    all.sort_by(|a, b| b.cmp(a));
    for (_, old) in all.into_iter().skip(KEPT_BUILDS) {
        let _ = fs::remove_dir_all(old);
    }
    slot.is_dir().then(|| slot.to_path_buf())
}

/// Held while one run builds in a shared target directory and copies the result
/// out, so another cannot swap the binary in between. Dropping it unlocks.
fn lock(dir: &Path) -> Result<fs::File> {
    fs::create_dir_all(dir)?;
    let file = fs::File::create(dir.join("paddock.lock"))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: plain syscall on a descriptor we own.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    }
    Ok(file)
}

// ---------------------------------------------------------------- Go

const GO_AUTO: &[(&str, &str)] = &[
    ("fmt", "fmt"),
    ("strings", "strings"),
    ("strconv", "strconv"),
    ("time", "time"),
    ("os", "os"),
    ("math", "math"),
    ("sort", "sort"),
    ("json", "encoding/json"),
    ("slices", "slices"),
    ("maps", "maps"),
    ("errors", "errors"),
    ("context", "context"),
    ("http", "net/http"),
    ("runtime", "runtime"),
];

/// `(imports, top-level declarations, main body)`. Lines keep their numbers.
fn go_split(code: &str) -> (Vec<String>, String, String) {
    let (mut imports, mut decls, mut body) = (Vec::new(), String::new(), String::new());
    let (mut in_import, mut depth) = (false, 0i32);
    for (i, line) in code.lines().enumerate() {
        let braces = line.matches('{').count() as i32 - line.matches('}').count() as i32;
        if in_import {
            if line.trim() == ")" {
                in_import = false;
            } else if !line.trim().is_empty() {
                imports.push(line.trim().to_string());
            }
            body.push('\n');
        } else if depth > 0 {
            depth += braces;
            decls.push_str(line);
            decls.push('\n');
            body.push('\n');
        } else if line.starts_with("import (") {
            in_import = true;
            body.push('\n');
        } else if let Some(r) = line.strip_prefix("import ") {
            imports.push(r.trim().to_string());
            body.push('\n');
        } else if line.starts_with("func ") || line.starts_with("type ") {
            depth = braces.max(0);
            decls.push_str(&format!("//line tinker:{}:1\n{line}\n", i + 1));
            body.push('\n');
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    (imports, decls, body)
}

fn go_source(code: &str, blanks: &[String]) -> String {
    let (mut imports, decls, body) = go_split(code);
    for (name, path) in GO_AUTO {
        let used = code.match_indices(&format!("{name}.")).any(|(i, _)| {
            !code[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
        });
        let quoted = format!("\"{path}\"");
        if used && !imports.iter().any(|i| i.ends_with(&quoted)) {
            imports.push(quoted);
        }
    }
    let imports: String = imports.iter().map(|i| format!("\t{i}\n")).collect();
    let blanks: String = blanks.iter().map(|v| format!("_ = {v}\n")).collect();
    format!(
        "package main\n\nimport (\n{imports})\n\n{decls}\n//line paddock_gen:1:1\nfunc main() {{\n\tpdBegin()\n\tdefer pdFinish()\n//line tinker:1:1\n{body}{blanks}}}\n"
    )
}

fn go(ctx: &Ctx, tmp: &Path, on_event: &mut dyn FnMut(Event, String)) -> Result<Outcome> {
    no_read_only(ctx)?;
    let go = s(&ctx.need("go")?);
    let gomod = fs::read_to_string(ctx.project.join("go.mod"))
        .ok()
        .filter(|_| ctx.trusted);
    let version = gomod
        .as_deref()
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("go ")))
        .map(str::trim)
        .filter(|v| crate::runtimes::version_key(v).0 >= vec![1, 22])
        .unwrap_or("1.22")
        .to_string();
    fs::write(
        tmp.join("go.mod"),
        format!("module paddocktinker\n\ngo {version}\n"),
    )?;
    // A workspace in the temp dir lets the code import the project without writing to it.
    let gowork = if gomod.is_some() {
        let project = fs::canonicalize(&ctx.project)?;
        let dir = serde_json::to_string(&s(&project))?;
        fs::write(
            tmp.join("go.work"),
            format!("go {version}\n\nuse (\n\t.\n\t{dir}\n)\n"),
        )?;
        s(&tmp.join("go.work"))
    } else {
        "off".into()
    };
    fs::write(tmp.join("rt.go"), include_str!("runners/rt.go"))?;
    let bin = tmp.join("paddock-bin");
    let env = [
        ("GOWORK", gowork),
        ("GOFLAGS", "-buildvcs=false".to_string()),
    ];
    let compile = ctx.spawn(
        vec![go, "build".into(), "-o".into(), s(&bin), ".".into()],
        tmp,
        &env,
    );

    let mut attempts: Vec<String> = Vec::new();
    attempts.extend(wrap_tail(&ctx.req.code, "pdResult(", ")"));
    attempts.push(ctx.req.code.clone());
    let slot = gomod.is_none().then(|| {
        let source = go_source(&ctx.req.code, &[]);
        slot(
            ctx,
            &compile.argv[0],
            &[&source, include_str!("runners/rt.go"), &version],
        )
    });
    let slot = slot.flatten();
    let hit = reuse(slot.as_deref());
    if hit.is_some() {
        attempts.clear();
    }
    let mut failure = None;
    'attempts: for code in &attempts {
        let mut blanks: Vec<String> = Vec::new();
        for _ in 0..6 {
            fs::write(tmp.join("main.go"), go_source(code, &blanks))?;
            let Some((text, out)) = build(ctx, &compile)? else {
                failure = None;
                break 'attempts;
            };
            // A scratchpad should not insist that every variable is used.
            let unused: HashSet<String> = text
                .lines()
                .filter_map(|l| l.split("declared and not used: ").nth(1))
                .map(|v| v.trim().to_string())
                .filter(|v| !blanks.contains(v))
                .collect();
            let stop = out.timed_out || out.cancelled;
            failure = Some((text, out));
            if stop {
                break 'attempts;
            }
            if unused.is_empty() {
                break;
            }
            blanks.extend(unused);
        }
    }
    if let Some((text, out)) = failure {
        let line = first_number_after(&text, "tinker:").unwrap_or(0);
        return Ok(build_failed(ctx, "go", &text, out, line, on_event));
    }
    let driver = if gomod.is_some() {
        "go module"
    } else {
        "plain"
    };
    let kept = hit.or_else(|| keep(slot.as_deref(), std::slice::from_ref(&bin)));
    let bin = kept.map_or(bin, |d| d.join("paddock-bin"));
    let spawn = ctx.spawn(
        vec![s(&bin)],
        &ctx.cwd,
        &[
            ("PADDOCK_TINKER_NONCE", ctx.nonce.clone()),
            ("PADDOCK_TINKER_DRIVER", driver.into()),
        ],
    );
    ctx.exec(&spawn, None, false, on_event)
}

// ---------------------------------------------------------------- Rust

/// `(package name, library crate name)` when the project has a library target.
fn rust_lib(project: &Path) -> Option<(String, String)> {
    let manifest: toml::Value =
        toml::from_str(&fs::read_to_string(project.join("Cargo.toml")).ok()?).ok()?;
    let package = manifest.get("package")?.get("name")?.as_str()?.to_string();
    let lib = manifest.get("lib");
    if lib.is_none() && !project.join("src/lib.rs").is_file() {
        return None;
    }
    let name = lib
        .and_then(|l| l.get("name"))
        .and_then(|n| n.as_str())
        .map(String::from)
        .unwrap_or_else(|| package.replace('-', "_"));
    Some((package, name))
}

fn cache_key(dir: &Path) -> String {
    crate::snapshot::sha256_hex(s(dir).as_bytes())[..16].to_string()
}

/// The newest version of `name` in a `Cargo.lock`.
fn locked(lock: &toml::Value, name: &str) -> Option<String> {
    lock.get("package")?
        .as_array()?
        .iter()
        .filter(|p| p.get("name").and_then(|n| n.as_str()) == Some(name))
        .filter_map(|p| p.get("version")?.as_str())
        .max_by_key(|v| crate::runtimes::version_key(v))
        .map(String::from)
}

/// What the project's lock file lets the runtime do: extra dependencies (pinned
/// to the project's versions so they unify), source for `pd.rs`, and the calls
/// that switch query capture on.
fn rust_extras(lock: &str, trace_queries: bool, sqlx: bool) -> (String, String, String) {
    let (mut deps, mut pd, mut hooks) = (String::new(), String::new(), String::new());
    let Ok(lock) = toml::from_str::<toml::Value>(lock) else {
        return (deps, "pub trait ViaSerde {}\n".into(), hooks);
    };
    let dep = |deps: &mut String, name: &str, v: &str, extra: &str| {
        deps.push_str(&format!(
            "{name} = {{ version = \"={v}\", default-features = false{extra} }}\n"
        ));
    };
    match (locked(&lock, "serde"), locked(&lock, "serde_json")) {
        (Some(serde), Some(json)) => {
            dep(&mut deps, "serde", &serde, ", features = [\"std\"]");
            dep(&mut deps, "serde_json", &json, ", features = [\"std\"]");
            pd.push_str(include_str!("runners/rt_serde.rs.txt"));
        }
        _ => pd.push_str("pub trait ViaSerde {}\n"),
    }
    if !trace_queries {
        return (deps, pd, hooks);
    }
    let diesel =
        locked(&lock, "diesel").filter(|v| crate::runtimes::version_key(v).0 >= vec![2, 2]);
    if let Some(v) = diesel {
        dep(&mut deps, "diesel", &v, "");
        pd.push_str(include_str!("runners/rt_diesel.rs.txt"));
        hooks.push_str("pd::watch_diesel();\n");
    }
    let sqlx = sqlx && locked(&lock, "sqlx-core").is_some();
    if let (true, Some(v)) = (sqlx, locked(&lock, "log")) {
        dep(&mut deps, "log", &v, ", features = [\"std\"]");
        pd.push_str(include_str!("runners/rt_sqlx.rs.txt"));
        hooks.push_str("pd::watch_sqlx();\n");
    }
    (deps, pd, hooks)
}

fn rust(ctx: &Ctx, tmp: &Path, on_event: &mut dyn FnMut(Event, String)) -> Result<Outcome> {
    no_read_only(ctx)?;
    let cargo = s(&ctx.need("cargo")?);
    let lib = ctx.trusted.then(|| rust_lib(&ctx.project)).flatten();
    // The sqlx hook takes the process's one logger; code that installs its own
    // would panic, so leave it alone then.
    let own_logger = [
        "env_logger",
        "tracing_subscriber",
        "set_logger",
        "set_boxed_logger",
        "log4rs",
        "fern",
    ]
    .iter()
    .any(|n| ctx.req.code.contains(n));
    let mut manifest = String::from(
        "[package]\nname = \"paddock_tinker\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\n",
    );
    let mut uses = String::new();
    let (mut pd_extra, mut hooks) = ("pub trait ViaSerde {}\n".to_string(), String::new());
    if let Some((package, name)) = &lib {
        manifest.push_str(&format!(
            "{package} = {{ path = {} }}\n",
            toml::Value::String(s(&ctx.project))
        ));
        uses = format!("use {name}::*;\n");
        // Same versions as the project, without touching its lock file.
        let _ = fs::copy(ctx.project.join("Cargo.lock"), tmp.join("Cargo.lock"));
        let lock = fs::read_to_string(ctx.project.join("Cargo.lock")).unwrap_or_default();
        let (deps, pd, calls) = rust_extras(&lock, ctx.req.options.trace_queries, !own_logger);
        manifest.push_str(&deps);
        (pd_extra, hooks) = (pd, calls);
    }
    fs::create_dir_all(tmp.join("src"))?;
    fs::write(tmp.join("Cargo.toml"), &manifest)?;
    fs::write(
        tmp.join("src/pd.rs"),
        format!("{}{pd_extra}", include_str!("runners/rt.rs.txt")),
    )?;
    // A persistent target dir keeps dependency builds between runs.
    // ponytail: runs of one project queue on a lock while they build; per-run
    // target dirs if that ever bites (at the cost of rebuilding dependencies).
    let key = if ctx.trusted {
        cache_key(&ctx.cwd)
    } else {
        "scratch".into()
    };
    let target = build_cache::dir(ctx.home, &format!("rust-{key}"))?;
    let driver = lib.as_ref().map_or("plain", |_| "cargo lib");
    let head = format!(
        "#![allow(unused, clippy::all)]\nmod pd;\n{uses}macro_rules! pd_node {{ ($v:expr) => {{{{ #[allow(unused_imports)] use pd::{{ViaDebug, ViaSerde}}; (&pd::Wrap($v)).pd_node() }}}}; }}\nmacro_rules! dump {{ ($v:expr) => {{ pd::dump(line!() - OFFSET, pd_node!(&$v)) }}; }}\nfn main() {{\nlet t0 = std::time::Instant::now();\npd::emit(\"start\", \"\\\"driver\\\":\\\"{driver}\\\",\\\"language\\\":\\\"rust\\\",\\\"runtime\\\":\\\"Rust\\\"\");\nstd::panic::set_hook(Box::new(|p| {{\nlet line = p.location().filter(|l| l.file().ends_with(\"main.rs\")).map_or(0, |l| l.line().saturating_sub(OFFSET));\nlet msg = p.payload().downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.payload().downcast_ref::<String>().cloned()).unwrap_or_default();\npd::emit(\"error\", &format!(\"\\\"class\\\":\\\"panic\\\",\\\"message\\\":{{}},\\\"file\\\":\\\"tinker\\\",\\\"line\\\":{{line}},\\\"trace\\\":[]\", pd::q(&msg)));\npd::emit(\"end\", \"\\\"ms\\\":0,\\\"memory_peak\\\":0,\\\"queries\\\":0,\\\"ok\\\":false\");\nstd::process::exit(0);\n}}));\n{hooks}"
    );
    // `const OFFSET` is appended after main, so this is every line above the user's.
    let offset = head.matches('\n').count() as u32;
    let source = |code: &str| {
        format!(
            "{head}{code}\n;pd::emit(\"end\", &format!(\"\\\"ms\\\":{{}},\\\"memory_peak\\\":0,\\\"queries\\\":{{}},\\\"ok\\\":true\", t0.elapsed().as_millis(), pd::queries()));\n}}\nconst OFFSET: u32 = {offset};\n"
        )
    };
    let compile = ctx.spawn(
        vec![
            cargo,
            "build".into(),
            "--quiet".into(),
            "--message-format=short".into(),
        ],
        tmp,
        &[("CARGO_TARGET_DIR", s(&target))],
    );
    let mut attempts: Vec<String> = Vec::new();
    // `match &(expr)`: borrow, so showing a value never moves it.
    if let Some((line, at, expr)) = tail_expr(&ctx.req.code) {
        attempts.push(format!(
            "{}match &({expr}) {{ pd_value => pd::result({line}, pd_value, || pd_node!(pd_value)) }};",
            &ctx.req.code[..at]
        ));
    }
    attempts.push(ctx.req.code.clone());
    // `include!` and `env!` read things the key cannot see.
    let reads_outside = ["include", "env!"].iter().any(|m| ctx.req.code.contains(m));
    let slot = (lib.is_none() && !reads_outside)
        .then(|| {
            let program = source(&ctx.req.code);
            let sources = [
                program.as_str(),
                &manifest,
                include_str!("runners/rt.rs.txt"),
            ];
            slot(ctx, &compile.argv[0], &sources)
        })
        .flatten();
    let hit = reuse(slot.as_deref());
    let building = match hit {
        Some(_) => {
            attempts.clear();
            None
        }
        None => Some(lock(&target)?),
    };
    let mut failure = None;
    for code in &attempts {
        fs::write(tmp.join("src/main.rs"), source(code))?;
        failure = build(ctx, &compile)?;
        match &failure {
            Some((_, out)) if !out.timed_out && !out.cancelled => {}
            _ => break,
        }
    }
    if let Some((text, out)) = failure {
        let line =
            first_number_after(&text, "src/main.rs:").map_or(0, |l| l.saturating_sub(offset));
        return Ok(build_failed(ctx, "rust", &text, out, line, on_event));
    }
    let built = target.join("debug/paddock_tinker");
    let kept = hit.or_else(|| keep(slot.as_deref(), std::slice::from_ref(&built)));
    let bin = match kept {
        Some(d) => d.join("paddock_tinker"),
        // Not kept: run a private copy, made while the lock is still held.
        None => {
            let own = tmp.join("paddock-bin");
            fs::copy(&built, &own)?;
            own
        }
    };
    drop(building);
    let spawn = ctx.spawn(
        vec![s(&bin)],
        &ctx.cwd,
        &[("PADDOCK_TINKER_NONCE", ctx.nonce.clone())],
    );
    ctx.exec(&spawn, None, false, on_event)
}

// ---------------------------------------------------------------- Java

fn java_classpath(project: &Path) -> Vec<String> {
    let mut cp: Vec<String> = [
        "target/classes",
        "build/classes/java/main",
        "build/classes/kotlin/main",
    ]
    .iter()
    .map(|d| project.join(d))
    .filter(|d| d.is_dir())
    .map(|d| s(&d))
    .collect();
    for d in ["lib", "target/dependency", "build/libs"] {
        if project.join(d).is_dir() {
            cp.push(format!("{}/*", s(&project.join(d))));
        }
    }
    cp
}

fn java(ctx: &Ctx, tmp: &Path, on_event: &mut dyn FnMut(Event, String)) -> Result<Outcome> {
    no_read_only(ctx)?;
    let (javac, java) = (s(&ctx.need("javac")?), s(&ctx.need("java")?));
    let project_cp = if ctx.trusted {
        java_classpath(&ctx.project)
    } else {
        vec![]
    };
    let mut cp = vec![s(tmp)];
    cp.extend(project_cp.clone());
    let cp = cp.join(if cfg!(windows) { ";" } else { ":" });
    fs::write(
        tmp.join("PaddockRt.java"),
        include_str!("runners/PaddockRt.java"),
    )?;
    // `import` lines must sit above the class; blank them where they were.
    let (mut imports, mut body) = (String::new(), String::new());
    for line in ctx.req.code.lines() {
        if line.trim_start().starts_with("import ") {
            imports.push_str(line.trim());
            body.push('\n');
        } else {
            body.push_str(line);
            body.push('\n');
        }
    }
    let head = format!(
        "import java.util.*;\nimport java.util.stream.*;\nimport java.time.*;\n{imports}\npublic class Main {{\nstatic void dump(Object o) {{ PaddockRt.dump(o); }}\npublic static void main(String[] args) {{\nPaddockRt.begin();\ntry {{ run(); PaddockRt.end(true); }} catch (Throwable e) {{ PaddockRt.fail(e); PaddockRt.end(false); }}\n}}\nstatic void run() throws Throwable {{\n"
    );
    let offset = head.matches('\n').count() as u32;
    let compile = ctx.spawn(
        vec![
            javac,
            "-d".into(),
            s(tmp),
            "-cp".into(),
            cp.clone(),
            "Main.java".into(),
            "PaddockRt.java".into(),
        ],
        tmp,
        &[],
    );
    let mut attempts: Vec<String> = Vec::new();
    attempts.extend(wrap_tail(&body, "PaddockRt.result(", ");"));
    attempts.push(body.clone());
    let source = |code: &str| format!("{head}{code}\n}}\n}}\n");
    let slot = project_cp
        .is_empty()
        .then(|| {
            let program = source(&body);
            let sources = [program.as_str(), include_str!("runners/PaddockRt.java")];
            slot(ctx, &compile.argv[0], &sources)
        })
        .flatten();
    let hit = reuse(slot.as_deref());
    if hit.is_some() {
        attempts.clear();
    }
    let mut failure = None;
    for code in &attempts {
        fs::write(tmp.join("Main.java"), source(code))?;
        failure = build(ctx, &compile)?;
        match &failure {
            Some((_, out)) if !out.timed_out && !out.cancelled => {}
            _ => break,
        }
    }
    if let Some((text, out)) = failure {
        let line = first_number_after(&text, "Main.java:").map_or(0, |l| l.saturating_sub(offset));
        return Ok(build_failed(ctx, "java", &text, out, line, on_event));
    }
    let driver = if project_cp.is_empty() {
        "plain"
    } else {
        "classpath"
    };
    let kept = hit.or_else(|| {
        let classes: Vec<PathBuf> = fs::read_dir(tmp)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "class"))
            .collect();
        keep(slot.as_deref(), &classes)
    });
    // `kept` stands in for the temp directory, which is all a plain run needs.
    let cp = kept.map_or(cp, |d| s(&d));
    let spawn = ctx.spawn(
        vec![java, "-cp".into(), cp, "Main".into()],
        &ctx.cwd,
        &[
            ("PADDOCK_TINKER_NONCE", ctx.nonce.clone()),
            ("PADDOCK_TINKER_DRIVER", driver.into()),
            ("PADDOCK_TINKER_OFFSET", offset.to_string()),
        ],
    );
    ctx.exec(&spawn, None, false, on_event)
}

// ---------------------------------------------------------------- Swift

fn swift(ctx: &Ctx, tmp: &Path, on_event: &mut dyn FnMut(Event, String)) -> Result<Outcome> {
    no_read_only(ctx)?;
    let swiftc = s(&ctx.need("swiftc")?);
    fs::write(tmp.join("rt.swift"), include_str!("runners/rt.swift"))?;
    let bin = tmp.join("paddock-bin");
    let compile = ctx.spawn(
        vec![
            swiftc,
            "rt.swift".into(),
            "main.swift".into(),
            "-o".into(),
            s(&bin),
        ],
        tmp,
        &[],
    );
    let mut attempts: Vec<String> = Vec::new();
    attempts.extend(wrap_tail(&ctx.req.code, "pdResult(", ")"));
    attempts.push(ctx.req.code.clone());
    let source = |code: &str| {
        format!("import Foundation\npdBegin()\n#sourceLocation(file: \"tinker\", line: 1)\n{code}\n#sourceLocation()\npdEnd()\n")
    };
    let program = source(&ctx.req.code);
    let sources = [program.as_str(), include_str!("runners/rt.swift")];
    let slot = slot(ctx, &compile.argv[0], &sources);
    let hit = reuse(slot.as_deref());
    if hit.is_some() {
        attempts.clear();
    }
    let mut failure = None;
    for code in &attempts {
        fs::write(tmp.join("main.swift"), source(code))?;
        failure = build(ctx, &compile)?;
        match &failure {
            Some((_, out)) if !out.timed_out && !out.cancelled => {}
            _ => break,
        }
    }
    if let Some((text, out)) = failure {
        let line = first_number_after(&text, "tinker:").unwrap_or(0);
        return Ok(build_failed(ctx, "swift", &text, out, line, on_event));
    }
    let kept = hit.or_else(|| keep(slot.as_deref(), std::slice::from_ref(&bin)));
    let bin = kept.map_or(bin, |d| d.join("paddock-bin"));
    let spawn = ctx.spawn(
        vec![s(&bin)],
        &ctx.cwd,
        &[("PADDOCK_TINKER_NONCE", ctx.nonce.clone())],
    );
    ctx.exec(&spawn, None, false, on_event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_are_kept_whole_and_the_oldest_dropped() {
        let d = TempDir::new().unwrap();
        let built = d.0.join("paddock-bin");
        fs::write(&built, "x").unwrap();
        let slot = |n: usize| d.0.join("cache").join(n.to_string());
        assert!(reuse(Some(&slot(0))).is_none());
        for n in 0..KEPT_BUILDS + 3 {
            assert_eq!(
                keep(Some(&slot(n)), std::slice::from_ref(&built)),
                Some(slot(n))
            );
        }
        assert_eq!(
            fs::read_dir(d.0.join("cache")).unwrap().count(),
            KEPT_BUILDS
        );
        assert!(reuse(Some(&slot(KEPT_BUILDS + 2))).is_some());
        // A missing output leaves nothing behind.
        assert!(keep(Some(&slot(99)), &[d.0.join("absent")]).is_none());
        assert!(!slot(99).exists());
    }

    #[test]
    fn tail_expression_guess() {
        assert_eq!(tail_expr("a := 1\na + 1\n").unwrap().2, "a + 1");
        assert_eq!(tail_expr("foo(\n 1,\n 2)\n").unwrap().0, 1);
        assert_eq!(tail_expr("let a = 1; a").unwrap().2, "a");
        assert_eq!(tail_expr("x\n  .map(f)\n  .sum();").unwrap().0, 1);
        assert!(tail_expr("if x {\n y\n}").is_none());
        assert!(tail_expr("println!(\"hi\");").is_none());
        assert!(tail_expr("// only a comment").is_none());
    }

    #[test]
    fn go_declarations_are_hoisted_and_imports_added() {
        let src = go_source(
            "import \"io\"\nfunc f() int {\n return 1\n}\nfmt.Println(f())",
            &["x".into()],
        );
        assert!(src.contains("\"io\"") && src.contains("\"fmt\""));
        assert!(src.find("func f()").unwrap() < src.find("func main()").unwrap());
        assert!(src.contains("_ = x"));
    }

    #[cfg(unix)]
    #[test]
    fn nothing_from_an_untrusted_project_is_ever_resolved() {
        use std::os::unix::fs::symlink;
        let root = TempDir::new().unwrap();
        let (project, outside) = (root.0.join("project"), root.0.join("outside"));
        fs::create_dir_all(project.join("bin")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(project.join("bin/sqlite3"), "#!/bin/sh\n").unwrap();
        // A PATH directory that links into the project, and a file that does.
        symlink(project.join("bin"), root.0.join("linked")).unwrap();
        symlink(project.join("bin/sqlite3"), outside.join("sqlite3")).unwrap();
        let base = std::env::join_paths([
            project.join("bin"),
            root.0.join("linked"),
            outside.clone(),
            PathBuf::from("."),
            PathBuf::from("bin"),
            PathBuf::new(),
        ])
        .unwrap();
        let env = environment(None, &project, false, Some(base.clone()));
        assert!(env.path.iter().all(|p| p.is_absolute()));
        assert!(
            !env.path.contains(&project.join("bin")) && !env.path.contains(&root.0.join("linked"))
        );
        let found = find_tool(&env.path, "sqlite3", env.guard.as_deref());
        assert!(found.is_none_or(|f| !f.starts_with(&root.0)));
        assert!(env.remove.iter().any(|k| k == "NODE_PATH"));
        let stripped = msbuild_strip(
            [
                "PATH",
                "directorybuildpropspath",
                "CustomBeforeMicrosoftCommonProps",
            ]
            .into_iter()
            .map(Into::into),
        );
        assert_eq!(
            stripped,
            [
                "directorybuildpropspath",
                "CustomBeforeMicrosoftCommonProps"
            ]
        );
        // Trusted: the project's own directories stay, relative ones still do not.
        let env = environment(None, &project, true, Some(base));
        assert!(
            env.path.contains(&project.join("bin")) && env.path.iter().all(|p| p.is_absolute())
        );
        // `/` is not a project.
        assert!(guarded(Path::new("/")).is_none());
    }

    #[test]
    fn php_wins_over_a_front_end_package_json() {
        let d = TempDir::new().unwrap();
        fs::write(d.0.join("package.json"), "{}").unwrap();
        assert_eq!(detect(&d.0), "javascript");
        fs::write(d.0.join("composer.json"), "{}").unwrap();
        assert_eq!(detect(&d.0), "php");
    }
}
