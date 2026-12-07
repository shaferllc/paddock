//! Terminal shims: `php`, `composer`, `node`, `npm`... that follow the site you
//! are standing in.
//!
//! `~/.paddock/bin` holds one tiny launcher per tool. Each launcher hands the
//! command line to `paddock __shim <tool> ...`, which calls [`plan`] to decide
//! what to run for the current directory and then execs it. Nothing here talks
//! to the daemon: the answer comes from `config.toml` and the project's own
//! files, so a shim costs one process start plus a few stats.
//!
//! PHP resolution order for a directory (first that names an installed
//! version wins; an uninstalled pin warns and falls through):
//! 1. the registered site's pin (`link.php`, `paddock php use`),
//! 2. a `.php-version` file, nearest first,
//! 3. the newest installed PHP satisfying `composer.json` `require.php`,
//! 4. `default_php` from the config,
//! 5. whatever `php` the system `PATH` finds (never a shim: [`crate::tools`]
//!    skips this directory).
//!
//! Node tools follow the project's `.nvmrc`/`.node-version`/`engines.node`.
//! A version Paddock installed itself (`paddock runtime install node 22`) wins;
//! otherwise the user's own fnm/nvm switches; with no manager or no pin they
//! run as `PATH` finds them.
//!
//! Go, Rust and Ruby tools (`go gofmt`, `cargo rustc rustup`, `ruby gem bundle
//! rails`) follow [`crate::runtimes`]: the project's pin (`paddock.toml`,
//! `go.mod`, `rust-toolchain.toml`, `.ruby-version`...), else Paddock's default
//! for the language, else `PATH`. The chosen install's `bin` leads `PATH` for
//! the command, so `cargo` finds its `rustc` and a Rails binstub finds `ruby`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::LocalConfig;
use crate::constraint::{Dialect, Version};
use crate::error::{CoreError, Result};
use crate::php::PhpVersion;
use crate::runtimes::{self, Installed, Lang};

/// Tools whose binary is chosen by PHP version.
pub const PHP_TOOLS: &[&str] = &["php", "php-config", "phpize", "composer", "laravel"];
/// Tools whose binary is chosen by Node version.
pub const NODE_TOOLS: &[&str] = &["node", "npm", "npx", "pnpm", "yarn", "corepack"];

/// Tools whose binary is chosen by Go version.
pub const GO_TOOLS: &[&str] = &["go", "gofmt"];
/// Tools whose binary is chosen by Rust toolchain. `rustup` is never managed
/// by Paddock; it resolves to the one on `PATH`.
pub const RUST_TOOLS: &[&str] = &["cargo", "rustc", "rustup"];
/// Tools whose binary is chosen by Ruby version.
pub const RUBY_TOOLS: &[&str] = &["ruby", "gem", "bundle", "rails"];

/// Tools whose binary is chosen by Python version. Inside a project with a
/// `.venv`, the venv's own copies win.
pub const PYTHON_TOOLS: &[&str] = &["python", "python3", "pip", "pip3"];
/// Bun (`bunx` is `bun x`).
pub const BUN_TOOLS: &[&str] = &["bun", "bunx"];
pub const DENO_TOOLS: &[&str] = &["deno"];
/// Tools whose binary is chosen by Java version.
pub const JAVA_TOOLS: &[&str] = &["java", "javac", "jar", "jshell"];
pub const DOTNET_TOOLS: &[&str] = &["dotnet"];
/// Elixir's own tools; the bundled Erlang (`erl`, `escript`) leads `PATH` for them.
pub const ELIXIR_TOOLS: &[&str] = &["elixir", "iex", "mix", "elixirc"];

/// Which version axis a tool follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Php,
    Node,
    Go,
    Rust,
    Ruby,
    Python,
    Bun,
    Deno,
    Java,
    Dotnet,
    Elixir,
}

impl Family {
    /// The managed-runtime language, for the families Paddock installs itself.
    pub fn lang(self) -> Option<Lang> {
        match self {
            Family::Php => None,
            Family::Node => Some(Lang::Node),
            Family::Go => Some(Lang::Go),
            Family::Rust => Some(Lang::Rust),
            Family::Ruby => Some(Lang::Ruby),
            Family::Python => Some(Lang::Python),
            Family::Bun => Some(Lang::Bun),
            Family::Deno => Some(Lang::Deno),
            Family::Java => Some(Lang::Java),
            Family::Dotnet => Some(Lang::Dotnet),
            Family::Elixir => Some(Lang::Elixir),
        }
    }
}

/// The family of a shimmed tool, `None` if `tool` is not one we shim.
pub fn family(tool: &str) -> Option<Family> {
    if PHP_TOOLS.contains(&tool) {
        Some(Family::Php)
    } else if NODE_TOOLS.contains(&tool) {
        Some(Family::Node)
    } else if GO_TOOLS.contains(&tool) {
        Some(Family::Go)
    } else if RUST_TOOLS.contains(&tool) {
        Some(Family::Rust)
    } else if RUBY_TOOLS.contains(&tool) {
        Some(Family::Ruby)
    } else if PYTHON_TOOLS.contains(&tool) {
        Some(Family::Python)
    } else if BUN_TOOLS.contains(&tool) {
        Some(Family::Bun)
    } else if DENO_TOOLS.contains(&tool) {
        Some(Family::Deno)
    } else if JAVA_TOOLS.contains(&tool) {
        Some(Family::Java)
    } else if DOTNET_TOOLS.contains(&tool) {
        Some(Family::Dotnet)
    } else if ELIXIR_TOOLS.contains(&tool) {
        Some(Family::Elixir)
    } else {
        None
    }
}

/// Every shimmed tool name.
pub fn all_tools() -> impl Iterator<Item = &'static str> {
    PHP_TOOLS
        .iter()
        .chain(NODE_TOOLS.iter())
        .chain(GO_TOOLS.iter())
        .chain(RUST_TOOLS.iter())
        .chain(RUBY_TOOLS.iter())
        .chain(PYTHON_TOOLS.iter())
        .chain(BUN_TOOLS.iter())
        .chain(DENO_TOOLS.iter())
        .chain(JAVA_TOOLS.iter())
        .chain(DOTNET_TOOLS.iter())
        .chain(ELIXIR_TOOLS.iter())
        .copied()
}

/// `~/.paddock/bin`: where the shims live.
pub fn shims_dir(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("bin"))
}

/// Why a binary was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// The registered site pins a PHP version.
    SitePin,
    /// A `.php-version` file.
    PhpVersionFile,
    /// `composer.json` `require.php`.
    ComposerConstraint,
    /// `default_php` in the Paddock config.
    Default,
    /// Nothing pinned: the system `PATH`.
    Path,
    /// A Node pin file (`.nvmrc`, `.node-version`, `package.json`).
    NodePin,
    /// A Go/Rust/Ruby/Node pin that names a Paddock-managed install
    /// (`paddock.toml`, `go.mod`, `rust-toolchain.toml`, `.ruby-version`...).
    RuntimePin,
    /// The project's own `.venv`.
    Venv,
}

/// What a shim will run for a directory, and why.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub tool: String,
    pub source: Source,
    /// PHP `major.minor` or the Node pin as written; `None` when unpinned.
    pub version: Option<String>,
    /// The real binary behind the tool, when it is known up front (Node via a
    /// manager is resolved by the manager at run time, so `None`).
    pub binary: Option<PathBuf>,
    /// What is exec'd...
    pub program: PathBuf,
    /// ...with these arguments before the user's own.
    pub prefix: Vec<String>,
    /// The user's arguments are already inside `prefix` (nvm); do not append.
    #[serde(skip)]
    pub args_embedded: bool,
    /// Environment to set for the command (`PATH` led by a managed install's
    /// `bin`, `GOTOOLCHAIN=local` for Go).
    #[serde(skip)]
    pub env: Vec<(String, String)>,
    /// Variables to drop from the command's environment (a stale
    /// `RUSTUP_TOOLCHAIN`, another Ruby's `GEM_PATH`).
    #[serde(skip)]
    pub env_remove: Vec<String>,
    /// Registered site containing the directory, if any.
    pub site: Option<String>,
    /// The project directory the answer came from.
    pub project: Option<PathBuf>,
    /// One sentence explaining the choice.
    pub reason: String,
    /// Things worth telling the user (a pin that is not installed).
    pub warnings: Vec<String>,
}

/// Environment lookups, injectable for tests.
pub struct Env<'a> {
    pub config: &'a LocalConfig,
    /// Installed PHP versions, queried only when a version is wanted.
    pub installed: &'a dyn Fn() -> Vec<PhpVersion>,
    /// Cheap exact lookup of one `major.minor` (no process spawned), tried
    /// before the full `installed` scan.
    pub keg: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Find an executable on the system `PATH` (never a shim).
    pub find: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Node manager and pin handling; `None` manager = run as PATH finds it.
    pub node_manager: Option<crate::node::Manager>,
    pub nvm_script: Option<PathBuf>,
    /// Paddock-managed installs of a language (`~/.paddock/runtimes`).
    pub managed: &'a dyn Fn(Lang) -> Vec<Installed>,
    /// Paddock's default version of a language.
    pub defaults: &'a dyn Fn(Lang) -> Option<String>,
    /// The user's own arguments. Only nvm needs them (its command runs
    /// inside a shell line, so they must be quoted into it); everything else
    /// appends them at exec time.
    pub user_args: &'a [String],
}

/// The registered site whose project root contains `cwd` (deepest wins).
pub fn find_site(config: &LocalConfig, cwd: &Path) -> Option<crate::sites::ResolvedSite> {
    let cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut best: Option<(usize, crate::sites::ResolvedSite)> = None;
    for site in crate::sites::resolve(config) {
        let root = site
            .path
            .canonicalize()
            .unwrap_or_else(|_| site.path.clone());
        if cwd.starts_with(&root) {
            let depth = root.components().count();
            if best.as_ref().is_none_or(|(d, _)| depth > *d) {
                best = Some((depth, site));
            }
        }
    }
    best.map(|(_, s)| s)
}

/// Parse a `.php-version` body: first non-blank, non-comment line, optional
/// leading `v`, reduced to `major.minor` (or `major`).
pub fn parse_php_version_file(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    let line = line.strip_prefix('v').unwrap_or(line);
    let mut parts = line.split('.');
    let major = parts.next()?;
    if major.is_empty() || !major.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    match parts.next() {
        Some(minor) if !minor.is_empty() && minor.chars().all(|c| c.is_ascii_digit()) => {
            Some(format!("{major}.{minor}"))
        }
        Some(_) => None,
        None => Some(major.to_string()),
    }
}

/// Newest installed version matching `wanted` (`8.3` exact line, or `8` any 8.x).
fn pick_installed<'a>(installed: &'a [PhpVersion], wanted: &str) -> Option<&'a PhpVersion> {
    let mut hits: Vec<&PhpVersion> = installed
        .iter()
        .filter(|p| {
            p.version == wanted
                || (!wanted.contains('.') && p.version.split('.').next() == Some(wanted))
        })
        .collect();
    hits.sort_by_key(|p| std::cmp::Reverse(Version::parse(&p.version)));
    hits.into_iter().next()
}

/// Looks versions up lazily: an exact `N.N` first by keg name (a few stats),
/// and only when that misses does it scan everything (spawning probes).
struct Finder<'e, 'a> {
    env: &'e Env<'a>,
    all: Option<Vec<PhpVersion>>,
}

impl Finder<'_, '_> {
    fn all(&mut self) -> &Vec<PhpVersion> {
        let env = self.env;
        self.all.get_or_insert_with(|| (env.installed)())
    }

    fn find(&mut self, wanted: &str) -> Option<PhpVersion> {
        if self.all.is_none() {
            if let Some(binary) = (self.env.keg)(wanted) {
                return Some(PhpVersion {
                    version: wanted.to_string(),
                    binary,
                    source: "homebrew".into(),
                });
            }
        }
        pick_installed(self.all(), wanted).cloned()
    }
}

/// Directories from `cwd` up to and including `top` (or the filesystem root).
fn ancestors_to<'a>(cwd: &'a Path, top: Option<&'a Path>) -> impl Iterator<Item = &'a Path> {
    let mut done = false;
    cwd.ancestors().take_while(move |d| {
        if done {
            return false;
        }
        if Some(*d) == top {
            done = true;
        }
        true
    })
}

/// Choose the PHP for `cwd`. Pure given its inputs; the heart of the shims.
fn choose_php(env: &Env, cwd: &Path) -> PhpChoice {
    let site = find_site(env.config, cwd);
    // Walk in the lexical cwd, bounded by the site root as registered.
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let top = site
        .as_ref()
        .map(|s| s.path.canonicalize().unwrap_or_else(|_| s.path.clone()));
    let mut warnings = Vec::new();
    let mut finder = Finder { env, all: None };

    // 1. site pin
    if let Some(s) = &site {
        if let Some(pin) = env.config.links.get(&s.name).and_then(|l| l.php.clone()) {
            match finder.find(&pin) {
                Some(p) => {
                    return PhpChoice {
                        source: Source::SitePin,
                        reason: format!("site \"{}\" is pinned to PHP {pin}", s.name),
                        php: Some(p),
                        site,
                        project: top,
                        warnings,
                    }
                }
                None => warnings.push(format!(
                    "site \"{}\" is pinned to PHP {pin}, which is not installed; falling back",
                    s.name
                )),
            }
        }
    }

    // 2. .php-version, nearest first
    for dir in ancestors_to(&canon, top.as_deref()) {
        let file = dir.join(".php-version");
        let Some(wanted) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| parse_php_version_file(&t))
        else {
            continue;
        };
        match finder.find(&wanted) {
            Some(p) => {
                return PhpChoice {
                    source: Source::PhpVersionFile,
                    reason: format!("{} says PHP {wanted}", file.display()),
                    php: Some(p),
                    site,
                    project: Some(dir.to_path_buf()),
                    warnings,
                }
            }
            None => warnings.push(format!(
                "{} asks for PHP {wanted}, which is not installed; falling back",
                file.display()
            )),
        }
        break;
    }

    // 3. composer.json require.php: nearest composer.json decides
    for dir in ancestors_to(&canon, top.as_deref()) {
        if !dir.join("composer.json").is_file() {
            continue;
        }
        if let Some(constraint) = crate::sites::detect_required_php(dir) {
            let mut all = finder.all().clone();
            all.sort_by_key(|p| std::cmp::Reverse(Version::parse(&p.version)));
            if let Some(p) = all.iter().find(|p| {
                crate::constraint::satisfies(&p.version, &constraint, Dialect::Composer)
                    == Some(true)
            }) {
                return PhpChoice {
                    source: Source::ComposerConstraint,
                    reason: format!(
                        "{}/composer.json requires php {constraint}; newest installed match",
                        dir.display()
                    ),
                    php: Some(p.clone()),
                    site,
                    project: Some(dir.to_path_buf()),
                    warnings,
                };
            }
            warnings.push(format!(
                "{}/composer.json requires php {constraint}; no installed version satisfies it",
                dir.display()
            ));
        }
        break;
    }

    // 4. default_php
    if let Some(def) = &env.config.default_php {
        match finder.find(def) {
            Some(p) => {
                return PhpChoice {
                    source: Source::Default,
                    reason: format!("no pin here; Paddock's default PHP is {def}"),
                    php: Some(p),
                    site,
                    project: top,
                    warnings,
                }
            }
            None => warnings.push(format!(
                "the default PHP {def} is not installed; using the system php"
            )),
        }
    }

    // 5. system PATH
    PhpChoice {
        source: Source::Path,
        reason: "nothing pins a version here; using the php on PATH".into(),
        php: None,
        site,
        project: top,
        warnings,
    }
}

struct PhpChoice {
    source: Source,
    reason: String,
    php: Option<PhpVersion>,
    site: Option<crate::sites::ResolvedSite>,
    project: Option<PathBuf>,
    warnings: Vec<String>,
}

/// Is `path` a script whose shebang runs php (composer, laravel installer)?
fn php_script(path: &Path) -> bool {
    use std::io::Read;
    let mut buf = [0u8; 128];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let n = f.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("#!") && head.lines().next().is_some_and(|l| l.contains("php"))
}

/// Decide what `tool` should run in `cwd`.
pub fn plan(tool: &str, cwd: &Path, env: &Env) -> Result<Plan> {
    match family(tool) {
        Some(Family::Php) => plan_php(tool, cwd, env),
        Some(Family::Node) => plan_node(tool, cwd, env),
        Some(Family::Go) => plan_managed(Lang::Go, tool, cwd, env),
        Some(Family::Rust) => plan_managed(Lang::Rust, tool, cwd, env),
        Some(Family::Ruby) => plan_managed(Lang::Ruby, tool, cwd, env),
        Some(Family::Python) => plan_managed(Lang::Python, tool, cwd, env),
        Some(Family::Bun) => plan_managed(Lang::Bun, tool, cwd, env),
        Some(Family::Deno) => plan_managed(Lang::Deno, tool, cwd, env),
        Some(Family::Java) => plan_managed(Lang::Java, tool, cwd, env),
        Some(Family::Dotnet) => plan_managed(Lang::Dotnet, tool, cwd, env),
        Some(Family::Elixir) => plan_managed(Lang::Elixir, tool, cwd, env),
        None => Err(CoreError::Message(format!(
            "`{tool}` is not a tool Paddock shims (try: {})",
            all_tools().collect::<Vec<_>>().join(", ")
        ))),
    }
}

fn plan_php(tool: &str, cwd: &Path, env: &Env) -> Result<Plan> {
    let choice = choose_php(env, cwd);
    let php_bin = match &choice.php {
        Some(p) => Some(p.binary.clone()),
        None => (env.find)("php"),
    };
    let missing = |what: &str| {
        CoreError::Message(format!(
            "paddock: {what} not found. Install PHP (`paddock php install 8.4`) or fix PATH."
        ))
    };

    let (program, prefix, binary) = match tool {
        "php" => {
            let b = php_bin.ok_or_else(|| missing("php"))?;
            (b.clone(), vec![], b)
        }
        "php-config" | "phpize" => {
            // Siblings of the chosen php (same keg), else whatever PATH has.
            let sibling = php_bin
                .as_ref()
                .and_then(|b| b.parent().map(|d| d.join(tool)))
                .filter(|p| p.is_file());
            let b = sibling
                .or_else(|| (env.find)(tool))
                .ok_or_else(|| missing(tool))?;
            (b.clone(), vec![], b)
        }
        _ => {
            // composer, laravel: scripts that start with `#!/usr/bin/env php`.
            // Run them through the chosen php explicitly, so the choice does
            // not depend on this shim directory being on PATH.
            let real = (env.find)(tool).ok_or_else(|| missing(tool))?;
            match (&php_bin, php_script(&real)) {
                (Some(php), true) => (php.clone(), vec![real.to_string_lossy().into_owned()], real),
                _ => (real.clone(), vec![], real),
            }
        }
    };

    Ok(Plan {
        tool: tool.into(),
        source: choice.source,
        version: choice.php.as_ref().map(|p| p.version.clone()),
        binary: Some(binary),
        program,
        prefix,
        args_embedded: false,
        env: vec![],
        env_remove: vec![],
        site: choice.site.map(|s| s.name),
        project: choice.project,
        reason: choice.reason,
        warnings: choice.warnings,
    })
}

fn plan_node(tool: &str, cwd: &Path, env: &Env) -> Result<Plan> {
    let site = find_site(env.config, cwd);
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let top = site
        .as_ref()
        .map(|s| s.path.canonicalize().unwrap_or_else(|_| s.path.clone()));
    let found = ancestors_to(&canon, top.as_deref())
        .find_map(|d| crate::node::read_pin(d).map(|p| (d.to_path_buf(), p)));
    let (project, pin) = match found {
        Some((d, p)) => (Some(d), Some(p)),
        None => (top.clone(), None),
    };
    // A Node Paddock installed itself wins when it satisfies the pin (or there
    // is no pin and a default is set). A pin it cannot satisfy goes to the
    // user's manager, if they have one.
    let all = (env.managed)(Lang::Node);
    if !all.is_empty() {
        let r = runtimes::resolve(
            Lang::Node,
            &canon,
            top.as_deref(),
            &all,
            (env.defaults)(Lang::Node).as_deref(),
        );
        if r.install.is_some() && (r.warnings.is_empty() || env.node_manager.is_none()) {
            return managed_plan(Lang::Node, tool, env, r, site);
        }
    }
    let embed = env.node_manager == Some(crate::node::Manager::Nvm);
    // Pass the version by value unless the pin file is right here.
    let explicit = project.as_deref() != Some(canon.as_path());
    let inv = crate::node::pinned_invocation_with(
        env.node_manager,
        env.nvm_script.as_deref(),
        pin.as_ref(),
        tool,
        if embed { env.user_args } else { &[] },
        explicit,
    );
    let wrapped = inv.program != tool;
    let (program, prefix, binary) = if wrapped {
        // `fnm`/`sh` themselves are looked up as PATH finds them.
        let prog = (env.find)(&inv.program).unwrap_or_else(|| PathBuf::from(&inv.program));
        (prog, inv.args, None)
    } else {
        let real = (env.find)(tool).ok_or_else(|| {
            CoreError::Message(format!(
                "paddock: {tool} not found. Install Node (`fnm install --lts`) or fix PATH."
            ))
        })?;
        (real.clone(), vec![], Some(real))
    };

    let (source, version, reason) = match (&pin, wrapped) {
        (Some(p), true) => (
            Source::NodePin,
            Some(p.version.clone()),
            format!("{} says Node {}", p.source.as_str(), p.version),
        ),
        (Some(p), false) => (
            Source::Path,
            Some(p.version.clone()),
            format!(
                "{} says Node {}, but no Node manager (fnm/nvm) is available; using PATH",
                p.source.as_str(),
                p.version
            ),
        ),
        (None, _) => (
            Source::Path,
            None,
            "nothing pins Node here; using the node on PATH".to_string(),
        ),
    };
    Ok(Plan {
        tool: tool.into(),
        source,
        version,
        binary,
        program,
        prefix,
        args_embedded: wrapped && embed,
        env: vec![],
        env_remove: vec![],
        site: site.map(|s| s.name),
        project,
        reason,
        warnings: vec![],
    })
}

/// Go, Rust and Ruby tools: the pinned or default managed install, else `PATH`.
fn plan_managed(lang: Lang, tool: &str, cwd: &Path, env: &Env) -> Result<Plan> {
    let site = find_site(env.config, cwd);
    let canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let top = site
        .as_ref()
        .map(|s| s.path.canonicalize().unwrap_or_else(|_| s.path.clone()));
    // A project's own virtualenv beats any interpreter we could pick.
    // Only inside a registered site: a `.venv` in some other checkout is not ours to run.
    if lang == Lang::Python && top.is_some() {
        if let Some(venv) = runtimes::find_venv(&canon, top.as_deref()) {
            let bin = venv.join("bin").join(tool);
            if bin.is_file() {
                let path_now = std::env::var_os("PATH");
                let mut path_env = Vec::new();
                if let Ok(p) = std::env::join_paths(
                    std::iter::once(venv.join("bin"))
                        .chain(path_now.iter().flat_map(std::env::split_paths)),
                ) {
                    path_env.push(("PATH".to_string(), p.to_string_lossy().into_owned()));
                }
                path_env.push(("VIRTUAL_ENV".into(), venv.to_string_lossy().into_owned()));
                return Ok(Plan {
                    tool: tool.into(),
                    source: Source::Venv,
                    version: runtimes::venv_version(&venv),
                    binary: Some(bin.clone()),
                    program: bin,
                    prefix: vec![],
                    args_embedded: false,
                    env: path_env,
                    env_remove: vec!["PYTHONHOME".into()],
                    site: site.map(|s| s.name),
                    project: venv.parent().map(Path::to_path_buf),
                    reason: format!("{} is the project's virtualenv", venv.display()),
                    warnings: vec![],
                });
            }
        }
    }
    // rustup manages toolchains itself; Paddock never stands in for it.
    let all = if tool == "rustup" {
        vec![]
    } else {
        (env.managed)(lang)
    };
    let r = runtimes::resolve(
        lang,
        &canon,
        top.as_deref(),
        &all,
        (env.defaults)(lang).as_deref(),
    );
    managed_plan(lang, tool, env, r, site)
}

fn managed_plan(
    lang: Lang,
    tool: &str,
    env: &Env,
    r: runtimes::Resolved,
    site: Option<crate::sites::ResolvedSite>,
) -> Result<Plan> {
    let site_name = site.map(|s| s.name);
    let missing = |what: &str| {
        CoreError::Message(format!(
            "paddock: {what} not found. Install one with `paddock runtime install {} <version>` or fix PATH.",
            lang.as_str()
        ))
    };
    let path_now = std::env::var_os("PATH");
    let Some(inst) = r.install else {
        let real = (env.find)(tool).ok_or_else(|| missing(tool))?;
        return Ok(Plan {
            tool: tool.into(),
            source: Source::Path,
            version: None,
            binary: Some(real.clone()),
            program: real,
            prefix: vec![],
            args_embedded: false,
            env: vec![],
            env_remove: vec![],
            site: site_name,
            project: r.project,
            reason: format!(
                "nothing pins {} here and no default is set; using the {tool} on PATH",
                lang.label()
            ),
            warnings: r.warnings,
        });
    };
    let source = match r.why {
        Some(runtimes::Why::Pin(_)) => Source::RuntimePin,
        _ => Source::Default,
    };
    let reason = match &r.why {
        Some(runtimes::Why::Pin(p)) => {
            format!("{} says {} {}", p.file, lang.label(), p.version)
        }
        _ => format!(
            "no pin here; Paddock's default {} is {}",
            lang.label(),
            inst.version
        ),
    };
    let mut prefix: Vec<String> = vec![];
    let mut own = if tool == "bunx" {
        prefix.push("x".into());
        inst.tool("bun")
    } else {
        inst.tool(tool)
    };
    // `gem install rails` puts its executable in the per-Ruby GEM_HOME.
    if lang == Lang::Ruby && !own.is_file() {
        let gem_bin = inst.dir.join("gems-home/bin").join(tool);
        if gem_bin.is_file() {
            own = gem_bin;
        }
    }
    let corepack = inst.tool("corepack");
    // A project that names its package manager (`"packageManager": "pnpm@9"`)
    // gets exactly that, through the Node's own corepack.
    let via_corepack = lang == Lang::Node
        && matches!(tool, "pnpm" | "yarn")
        && corepack.is_file()
        && r.project
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p.join("package.json")).ok())
            .and_then(|t| runtimes::parse_package_manager(&t, tool))
            .is_some();
    let program = if own.is_file() {
        own
    } else if via_corepack {
        prefix.push(tool.into());
        corepack
    } else if tool == "rails" {
        // A Rails project's own binstub, run with the chosen Ruby first on PATH.
        let stub = r.project.as_ref().map(|p| p.join("bin").join("rails"));
        match stub.filter(|p| p.is_file()) {
            Some(p) => p,
            None => {
                return Err(CoreError::Message(format!(
                    "paddock: rails is not installed for Ruby {}. Run `gem install rails` (it installs into that Ruby), or use the project's bin/rails.",
                    inst.version
                )))
            }
        }
    } else if let Some(p) = (env.find)(tool) {
        p
    } else if lang == Lang::Node && matches!(tool, "pnpm" | "yarn") && corepack.is_file() {
        // No pnpm/yarn anywhere: corepack ships with Node and fetches it.
        prefix.push(tool.into());
        corepack
    } else {
        return Err(missing(tool));
    };
    Ok(Plan {
        tool: tool.into(),
        source,
        version: Some(inst.version.clone()),
        binary: Some(program.clone()),
        program,
        prefix,
        args_embedded: false,
        env: runtimes::env_for(&inst, path_now.as_deref()),
        env_remove: runtimes::env_remove_for(&inst),
        site: site_name,
        project: r.project,
        reason,
        warnings: r.warnings,
    })
}

// ---- shim files -----------------------------------------------------------

/// Single-quote a word for `sh`.
pub fn sh_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Body of the unix launcher for `tool`, pointing at the `paddock` binary.
pub fn unix_shim(tool: &str, paddock: &Path) -> String {
    format!(
        "#!/bin/sh\n# Paddock shim for {tool}. Rewritten by `paddock shims sync`; do not edit.\nexec {} __shim {tool} \"$@\"\n",
        sh_quote(&paddock.to_string_lossy())
    )
}

/// Body of the Windows `.cmd` launcher for `tool`.
pub fn cmd_shim(tool: &str, paddock: &Path) -> String {
    // `"` cannot appear in a Windows path; `%` is doubled for batch.
    let exe = paddock.to_string_lossy().replace('%', "%%");
    format!("@echo off\r\nrem Paddock shim for {tool}. Rewritten by `paddock shims sync`.\r\n\"{exe}\" __shim {tool} %*\r\nexit /b %ERRORLEVEL%\r\n")
}

/// File name of the launcher for `tool` on this platform.
pub fn shim_file_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.cmd")
    } else {
        tool.to_string()
    }
}

/// What [`sync`] did to one shim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncEntry {
    pub tool: String,
    pub path: PathBuf,
    /// `created`, `updated` or `unchanged`.
    pub action: &'static str,
}

/// Create or refresh every shim in `dir` so each points at `paddock`. Only
/// files Paddock owns are touched; idempotent.
pub fn sync(dir: &Path, paddock: &Path) -> Result<Vec<SyncEntry>> {
    std::fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
    let mut out = Vec::new();
    for tool in all_tools() {
        let path = dir.join(shim_file_name(tool));
        let body = if cfg!(windows) {
            cmd_shim(tool, paddock)
        } else {
            unix_shim(tool, paddock)
        };
        let existing = std::fs::read_to_string(&path).ok();
        let action = match existing {
            Some(ref e) if *e == body => "unchanged",
            Some(_) => "updated",
            None => "created",
        };
        if action != "unchanged" {
            std::fs::write(&path, &body).map_err(|e| CoreError::io(&path, e))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                    .map_err(|e| CoreError::io(&path, e))?;
            }
        }
        out.push(SyncEntry {
            tool: tool.into(),
            path,
            action,
        });
    }
    write_cli_launcher(dir, paddock)?;
    Ok(out)
}

/// Put a `paddock` launcher beside the shims, so the one PATH entry added by
/// `shell-init` also exposes the CLI that lives inside the app bundle.
fn write_cli_launcher(dir: &Path, paddock: &Path) -> Result<()> {
    let path = dir.join(if cfg!(windows) {
        "paddock.cmd"
    } else {
        "paddock"
    });
    let body = if cfg!(windows) {
        let exe = paddock.to_string_lossy().replace('%', "%%");
        format!("@echo off\r\n\"{exe}\" %*\r\nexit /b %ERRORLEVEL%\r\n")
    } else {
        format!(
            "#!/bin/sh\nexec {} \"$@\"\n",
            sh_quote(&paddock.to_string_lossy())
        )
    };
    if std::fs::read_to_string(&path).ok().as_deref() == Some(body.as_str()) {
        return Ok(());
    }
    std::fs::write(&path, &body).map_err(|e| CoreError::io(&path, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| CoreError::io(&path, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Link;
    use std::cell::Cell;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-shims-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn php(version: &str) -> PhpVersion {
        PhpVersion {
            version: version.into(),
            binary: PathBuf::from(format!("/fake/php@{version}/bin/php")),
            source: "test".into(),
        }
    }

    fn run(config: &LocalConfig, cwd: &Path, tool: &str, installed: Vec<PhpVersion>) -> Plan {
        let inst = move || installed.clone();
        let find = |name: &str| Some(PathBuf::from(format!("/usr/bin/{name}")));
        let env = Env {
            config,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        plan(tool, cwd, &env).unwrap()
    }

    fn link(dir: &Path, pin: Option<&str>) -> Link {
        serde_json::from_value(serde_json::json!({"path": dir, "php": pin})).unwrap()
    }

    fn linked(dir: &Path, name: &str, pin: Option<&str>) -> LocalConfig {
        let mut c = LocalConfig::default();
        c.links.insert(name.into(), link(dir, pin));
        c
    }

    #[test]
    fn site_pin_beats_php_version_file_and_composer() {
        let d = scratch("order");
        std::fs::write(d.join(".php-version"), "8.2\n").unwrap();
        std::fs::write(d.join("composer.json"), r#"{"require":{"php":"^8.4"}}"#).unwrap();
        let mut c = linked(&d, "blog", Some("8.3"));
        c.default_php = Some("8.4".into());
        let all = vec![php("8.4"), php("8.3"), php("8.2")];
        let p = run(&c, &d, "php", all.clone());
        assert_eq!(p.source, Source::SitePin);
        assert_eq!(p.version.as_deref(), Some("8.3"));
        assert_eq!(p.program, PathBuf::from("/fake/php@8.3/bin/php"));
        assert_eq!(p.site.as_deref(), Some("blog"));

        // Without the pin: .php-version, then composer, then default.
        let c2 = linked(&d, "blog", None);
        assert_eq!(
            run(&c2, &d, "php", all.clone()).source,
            Source::PhpVersionFile
        );
        std::fs::remove_file(d.join(".php-version")).unwrap();
        let p = run(&c2, &d, "php", all.clone());
        assert_eq!(p.source, Source::ComposerConstraint);
        assert_eq!(p.version.as_deref(), Some("8.4"));
        std::fs::remove_file(d.join("composer.json")).unwrap();
        let mut c3 = linked(&d, "blog", None);
        c3.default_php = Some("8.2".into());
        let p = run(&c3, &d, "php", all.clone());
        assert_eq!(
            (p.source, p.version.as_deref()),
            (Source::Default, Some("8.2"))
        );
        let p = run(&linked(&d, "blog", None), &d, "php", all);
        assert_eq!(p.source, Source::Path);
        assert_eq!(p.program, PathBuf::from("/usr/bin/php"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn composer_picks_newest_satisfying_not_just_newest() {
        let d = scratch("composer");
        std::fs::write(
            d.join("composer.json"),
            r#"{"require":{"php":"^8.1 <8.4"}}"#,
        )
        .unwrap();
        let p = run(
            &LocalConfig::default(),
            &d,
            "php",
            vec![php("8.4"), php("8.3"), php("8.1")],
        );
        assert_eq!(p.version.as_deref(), Some("8.3"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn walks_up_from_a_subdirectory_and_stops_at_the_site_root() {
        let d = scratch("walk");
        let site = d.join("site");
        let deep = site.join("app/Http");
        std::fs::create_dir_all(&deep).unwrap();
        // A .php-version above the site must not leak in.
        std::fs::write(d.join(".php-version"), "7.4").unwrap();
        std::fs::write(site.join(".php-version"), "8.2").unwrap();
        let c = linked(&site, "site", None);
        let p = run(&c, &deep, "php", vec![php("8.2"), php("7.4")]);
        assert_eq!(p.version.as_deref(), Some("8.2"));
        assert_eq!(p.site.as_deref(), Some("site"));
        std::fs::remove_file(site.join(".php-version")).unwrap();
        let p = run(&c, &deep, "php", vec![php("8.2"), php("7.4")]);
        assert_eq!(p.source, Source::Path, "must not read {}", d.display());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_pin_warns_and_falls_through() {
        let d = scratch("missing");
        let mut c = linked(&d, "x", Some("8.0"));
        c.default_php = Some("8.3".into());
        let p = run(&c, &d, "php", vec![php("8.3")]);
        assert_eq!(p.source, Source::Default);
        assert_eq!(p.warnings.len(), 1);
        assert!(p.warnings[0].contains("8.0"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn installed_probe_runs_only_when_a_version_is_wanted() {
        let d = scratch("lazy");
        let calls = Cell::new(0);
        let inst = || {
            calls.set(calls.get() + 1);
            vec![]
        };
        let find = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));
        let c = LocalConfig::default();
        let env = Env {
            config: &c,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        plan("php", &d, &env).unwrap();
        assert_eq!(calls.get(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hostile_site_names_and_paths_are_just_data() {
        let d = scratch("hostile");
        let site = d.join("it's a \"site\" $(x) `y`");
        std::fs::create_dir_all(&site).unwrap();
        let c = linked(&site, "it's a \"site\" $(x)", Some("8.3"));
        let p = run(&c, &site, "php", vec![php("8.3")]);
        assert_eq!(p.site.as_deref(), Some("it's a \"site\" $(x)"));
        assert_eq!(p.version.as_deref(), Some("8.3"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn deepest_registered_site_wins() {
        let d = scratch("nested");
        let inner = d.join("packages/inner");
        std::fs::create_dir_all(&inner).unwrap();
        let mut c = linked(&d, "outer", Some("8.2"));
        c.links.insert("inner".into(), link(&inner, Some("8.4")));
        let all = vec![php("8.4"), php("8.2")];
        assert_eq!(
            run(&c, &inner, "php", all.clone()).version.as_deref(),
            Some("8.4")
        );
        assert_eq!(run(&c, &d, "php", all).version.as_deref(), Some("8.2"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn php_version_file_parsing() {
        assert_eq!(parse_php_version_file("8.3\n").as_deref(), Some("8.3"));
        assert_eq!(parse_php_version_file("v8.3.12").as_deref(), Some("8.3"));
        assert_eq!(
            parse_php_version_file("# hi\n\n 8.1 \n").as_deref(),
            Some("8.1")
        );
        assert_eq!(parse_php_version_file("8").as_deref(), Some("8"));
        assert_eq!(parse_php_version_file("latest"), None);
        assert_eq!(parse_php_version_file(""), None);
    }

    #[test]
    fn major_only_pin_picks_newest_of_that_major() {
        let all = vec![php("8.4"), php("8.2"), php("7.4")];
        assert_eq!(pick_installed(&all, "8").unwrap().version, "8.4");
        assert_eq!(pick_installed(&all, "7").unwrap().version, "7.4");
        assert!(pick_installed(&all, "8.3").is_none());
    }

    #[test]
    fn node_without_a_manager_runs_path_node() {
        let d = scratch("node");
        std::fs::write(d.join(".nvmrc"), "20\n").unwrap();
        let p = run(&LocalConfig::default(), &d, "node", vec![]);
        assert_eq!(p.source, Source::Path);
        assert_eq!(p.version.as_deref(), Some("20"));
        assert_eq!(p.program, PathBuf::from("/usr/bin/node"));
        assert!(p.reason.contains(".nvmrc"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn node_with_fnm_wraps_the_command() {
        let d = scratch("fnm");
        std::fs::write(d.join(".nvmrc"), "20\n").unwrap();
        let c = LocalConfig::default();
        let inst = Vec::new;
        let find = |n: &str| Some(PathBuf::from(format!("/bin/{n}")));
        let env = Env {
            config: &c,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: Some(crate::node::Manager::Fnm),
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        let p = plan("npm", &d, &env).unwrap();
        assert_eq!(p.source, Source::NodePin);
        assert_eq!(p.program, PathBuf::from("/bin/fnm"));
        assert_eq!(p.prefix, ["exec", "--using-file", "--", "npm"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn composer_script_runs_through_the_chosen_php() {
        let d = scratch("composerbin");
        let fake = d.join("composer");
        std::fs::write(&fake, "#!/usr/bin/env php\n<?php\n").unwrap();
        let c = linked(&d, "s", Some("8.3"));
        let inst = || vec![php("8.3")];
        let fake2 = fake.clone();
        let find = move |_: &str| Some(fake2.clone());
        let env = Env {
            config: &c,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        let p = plan("composer", &d, &env).unwrap();
        assert_eq!(p.program, PathBuf::from("/fake/php@8.3/bin/php"));
        assert_eq!(p.prefix, [fake.to_string_lossy().to_string()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_exact_pin_found_by_keg_name_skips_the_full_scan() {
        let d = scratch("keg");
        let c = linked(&d, "k", Some("8.3"));
        let calls = Cell::new(0);
        let inst = || {
            calls.set(calls.get() + 1);
            vec![]
        };
        let keg = |v: &str| Some(PathBuf::from(format!("/brew/php@{v}/bin/php")));
        let find = |n: &str| Some(PathBuf::from(format!("/usr/bin/{n}")));
        let env = Env {
            config: &c,
            installed: &inst,
            keg: &keg,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        let p = plan("php", &d, &env).unwrap();
        assert_eq!(p.program, PathBuf::from("/brew/php@8.3/bin/php"));
        assert_eq!(calls.get(), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unknown_tool_is_rejected() {
        let c = LocalConfig::default();
        let inst = Vec::new;
        let find = |_: &str| None;
        let env = Env {
            config: &c,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &|_| vec![],
            defaults: &|_| None,
            user_args: &[],
        };
        assert!(plan("python", Path::new("/"), &env).is_err());
    }

    fn managed_install(root: &Path, lang: Lang, version: &str, tools: &[&str]) -> Installed {
        let dir = root.join(lang.as_str()).join(version);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for t in tools {
            std::fs::write(bin.join(t), "#!/bin/sh\n").unwrap();
        }
        Installed {
            lang,
            version: version.into(),
            dir,
            bin_dir: bin,
        }
    }

    fn run_managed(
        config: &LocalConfig,
        cwd: &Path,
        tool: &str,
        managed: Vec<Installed>,
        default: Option<&str>,
    ) -> Result<Plan> {
        let inst = Vec::new;
        let find = |name: &str| Some(PathBuf::from(format!("/usr/bin/{name}")));
        let m = move |l: Lang| {
            managed
                .iter()
                .filter(|i| i.lang == l)
                .cloned()
                .collect::<Vec<_>>()
        };
        let d = |_: Lang| default.map(str::to_string);
        let env = Env {
            config,
            installed: &inst,
            keg: &|_| None,
            find: &find,
            node_manager: None,
            nvm_script: None,
            managed: &m,
            defaults: &d,
            user_args: &[],
        };
        plan(tool, cwd, &env)
    }

    #[test]
    fn go_rust_ruby_follow_pins_then_defaults_then_path() {
        let d = scratch("managed");
        let root = d.join("rt");
        let go = vec![
            managed_install(&root, Lang::Go, "1.23.4", &["go", "gofmt"]),
            managed_install(&root, Lang::Go, "1.21.9", &["go", "gofmt"]),
        ];
        let site = d.join("api");
        std::fs::create_dir_all(&site).unwrap();
        let c = linked(&site, "api", None);

        // go.mod `toolchain` pin -> that exact install, with its bin first on PATH.
        std::fs::write(
            site.join("go.mod"),
            "module a\ngo 1.21\ntoolchain go1.21.9\n",
        )
        .unwrap();
        let p = run_managed(&c, &site, "gofmt", go.clone(), Some("1.23.4")).unwrap();
        assert_eq!(p.source, Source::RuntimePin);
        assert_eq!(p.version.as_deref(), Some("1.21.9"));
        assert_eq!(p.program, root.join("go/1.21.9/bin/gofmt"));
        assert!(p.env.iter().any(|(k, v)| k == "PATH"
            && v.starts_with(&root.join("go/1.21.9/bin").to_string_lossy().to_string())));
        assert!(p.env.contains(&("GOTOOLCHAIN".into(), "local".into())));

        // No pin: the default. No default: PATH.
        std::fs::remove_file(site.join("go.mod")).unwrap();
        let p = run_managed(&c, &site, "go", go.clone(), Some("1.23.4")).unwrap();
        assert_eq!(
            (p.source, p.version.as_deref()),
            (Source::Default, Some("1.23.4"))
        );
        let p = run_managed(&c, &site, "go", go.clone(), None).unwrap();
        assert_eq!(p.source, Source::Path);
        assert_eq!(p.program, PathBuf::from("/usr/bin/go"));

        // Pin that is not installed warns and uses the default.
        std::fs::write(
            site.join("go.mod"),
            "module a\ngo 1.19\ntoolchain go1.19.2\n",
        )
        .unwrap();
        let p = run_managed(&c, &site, "go", go, Some("1.23.4")).unwrap();
        assert_eq!(p.version.as_deref(), Some("1.23.4"));
        assert_eq!(p.warnings.len(), 1);

        // Rust: rust-toolchain.toml; `rustup` is never ours.
        let rust = vec![managed_install(
            &root,
            Lang::Rust,
            "1.82.0",
            &["cargo", "rustc"],
        )];
        std::fs::write(
            site.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.82.0\"\n",
        )
        .unwrap();
        let p = run_managed(&c, &site, "cargo", rust.clone(), None).unwrap();
        assert_eq!(p.program, root.join("rust/1.82.0/bin/cargo"));
        let p = run_managed(&c, &site, "rustup", rust, None).unwrap();
        assert_eq!(p.source, Source::Path);
        assert_eq!(p.program, PathBuf::from("/usr/bin/rustup"));

        // Ruby: .ruby-version; `rails` needs the gem or the project's binstub.
        let ruby = vec![managed_install(
            &root,
            Lang::Ruby,
            "3.3.0",
            &["ruby", "bundle"],
        )];
        std::fs::write(site.join(".ruby-version"), "3.3\n").unwrap();
        let p = run_managed(&c, &site, "bundle", ruby.clone(), None).unwrap();
        assert_eq!(p.version.as_deref(), Some("3.3.0"));
        let err = run_managed(&c, &site, "rails", ruby.clone(), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("rails is not installed"), "{err}");
        std::fs::create_dir_all(site.join("bin")).unwrap();
        std::fs::write(site.join("bin/rails"), "#!/usr/bin/env ruby\n").unwrap();
        let p = run_managed(&c, &site, "rails", ruby, None).unwrap();
        assert_eq!(p.program, site.join("bin/rails"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn managed_node_beats_the_manager_only_when_it_satisfies_the_pin() {
        let d = scratch("mnode");
        let root = d.join("rt");
        let node = vec![managed_install(
            &root,
            Lang::Node,
            "22.11.0",
            &["node", "npm"],
        )];
        std::fs::write(d.join(".nvmrc"), "22\n").unwrap();
        let c = LocalConfig::default();
        let p = run_managed(&c, &d, "npm", node.clone(), None).unwrap();
        assert_eq!(p.source, Source::RuntimePin);
        assert_eq!(p.program, root.join("node/22.11.0/bin/npm"));
        // `.nvmrc` asks for 18, which is not installed: fall back to PATH node.
        std::fs::write(d.join(".nvmrc"), "18\n").unwrap();
        let p = run_managed(&c, &d, "node", node.clone(), None).unwrap();
        assert_eq!(p.source, Source::Path);
        // With no pin at all, the managed default runs.
        std::fs::remove_file(d.join(".nvmrc")).unwrap();
        let p = run_managed(&c, &d, "node", node, Some("22")).unwrap();
        assert_eq!(p.source, Source::Default);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn every_new_tool_has_a_family() {
        for t in [
            "go", "gofmt", "cargo", "rustc", "rustup", "ruby", "gem", "bundle", "rails",
        ] {
            assert!(family(t).is_some(), "{t}");
        }
        assert_eq!(family("cargo").and_then(Family::lang), Some(Lang::Rust));
    }

    #[test]
    fn python_bun_deno_java_shims_follow_pins_venvs_and_env() {
        let d = scratch("newlangs");
        let root = d.join("rt");
        let site = d.join("app");
        std::fs::create_dir_all(&site).unwrap();
        let c = linked(&site, "app", None);
        for t in [
            "python", "python3", "pip", "pip3", "bun", "bunx", "deno", "java", "javac", "jar",
            "jshell", "corepack",
        ] {
            assert!(family(t).is_some(), "{t}");
            assert!(all_tools().any(|a| a == t), "{t}");
        }
        let py = vec![
            managed_install(&root, Lang::Python, "3.11.9", &["python3", "pip3"]),
            managed_install(&root, Lang::Python, "3.12.7", &["python3", "pip3"]),
        ];
        std::fs::write(site.join(".python-version"), "3.11\n").unwrap();
        let p = run_managed(&c, &site, "python3", py.clone(), Some("3.12.7")).unwrap();
        assert_eq!(
            (p.source, p.version.as_deref()),
            (Source::RuntimePin, Some("3.11.9"))
        );
        assert!(p.env_remove.contains(&"PYTHONHOME".to_string()));
        // A project .venv beats the pin: its python, VIRTUAL_ENV, no PYTHONHOME.
        std::fs::create_dir_all(site.join(".venv/bin")).unwrap();
        std::fs::write(site.join(".venv/pyvenv.cfg"), "version = 3.10.1\n").unwrap();
        std::fs::write(site.join(".venv/bin/python"), "").unwrap();
        std::fs::write(site.join(".venv/bin/pip"), "").unwrap();
        let p = run_managed(&c, &site, "pip", py.clone(), None).unwrap();
        assert_eq!(
            (p.source, p.version.as_deref()),
            (Source::Venv, Some("3.10.1"))
        );
        assert_eq!(p.program, site.join(".venv/bin/pip"));
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "VIRTUAL_ENV" && *v == site.join(".venv").to_string_lossy()));
        // `python3` is not in the venv here, so the pinned interpreter runs.
        let p = run_managed(&c, &site, "python3", py, None).unwrap();
        assert_eq!(p.source, Source::RuntimePin);

        // Bun: `bunx` is `bun x`.
        let bun = vec![managed_install(&root, Lang::Bun, "1.4.5", &["bun"])];
        std::fs::write(site.join(".bun-version"), "1.4\n").unwrap();
        let p = run_managed(&c, &site, "bunx", bun, None).unwrap();
        assert_eq!(p.program, root.join("bun/1.4.5/bin/bun"));
        assert_eq!(p.prefix, ["x"]);

        // Java: JAVA_HOME follows the version.
        let java = vec![managed_install(&root, Lang::Java, "21.0.5", &["java"])];
        std::fs::write(site.join(".java-version"), "21\n").unwrap();
        let p = run_managed(&c, &site, "java", java, None).unwrap();
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "JAVA_HOME" && v.ends_with("java/21.0.5")));

        // Elixir: the bundled Erlang leads PATH, Mix and Hex live in the install.
        let ex = vec![managed_install(
            &root,
            Lang::Elixir,
            "1.18.4",
            &["elixir", "mix", "iex"],
        )];
        std::fs::write(site.join("mix.exs"), "[elixir: \"~> 1.17\"]").unwrap();
        let p = run_managed(&c, &site, "mix", ex, None).unwrap();
        assert_eq!(p.program, root.join("elixir/1.18.4/bin/mix"));
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "MIX_HOME" && v.ends_with("elixir/1.18.4/mix-home")));
        let path = &p.env.iter().find(|(k, _)| k == "PATH").unwrap().1;
        assert!(path.contains("elixir/1.18.4/otp/bin"), "{path}");
        assert_eq!(family("iex").and_then(Family::lang), Some(Lang::Elixir));

        // .NET: global.json picks the SDK; DOTNET_ROOT follows it.
        let net = vec![managed_install(&root, Lang::Dotnet, "9.0.321", &["dotnet"])];
        std::fs::write(
            site.join("global.json"),
            r#"{"sdk": {"version": "9.0.321"}}"#,
        )
        .unwrap();
        let p = run_managed(&c, &site, "dotnet", net, None).unwrap();
        assert_eq!(p.version.as_deref(), Some("9.0.321"));
        assert!(p.env.iter().any(|(k, _)| k == "DOTNET_ROOT"));
        assert!(p.env_remove.contains(&"DOTNET_ROOT_ARM64".to_string()));

        // Rust and Ruby drop the variables that would point another toolchain at it.
        let rust = vec![managed_install(&root, Lang::Rust, "1.82.0", &["cargo"])];
        std::fs::write(
            site.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.82.0\"\n",
        )
        .unwrap();
        let p = run_managed(&c, &site, "cargo", rust, None).unwrap();
        assert!(p.env_remove.contains(&"RUSTUP_TOOLCHAIN".to_string()));
        let ruby = vec![managed_install(&root, Lang::Ruby, "3.3.0", &["ruby"])];
        std::fs::write(site.join(".ruby-version"), "3.3\n").unwrap();
        let p = run_managed(&c, &site, "ruby", ruby, None).unwrap();
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "GEM_HOME" && v.contains("ruby/3.3.0")));
        assert!(p.env_remove.contains(&"GEM_PATH".to_string()));

        // pnpm: a project that names it goes through the Node's corepack.
        let node = vec![managed_install(
            &root,
            Lang::Node,
            "22.11.0",
            &["node", "npm", "corepack"],
        )];
        std::fs::write(site.join(".nvmrc"), "22\n").unwrap();
        let p = run_managed(&c, &site, "pnpm", node.clone(), None).unwrap();
        assert_eq!(
            p.program,
            PathBuf::from("/usr/bin/pnpm"),
            "no packageManager: PATH's pnpm"
        );
        std::fs::write(
            site.join("package.json"),
            r#"{"packageManager":"pnpm@9.1.0"}"#,
        )
        .unwrap();
        let p = run_managed(&c, &site, "pnpm", node, None).unwrap();
        assert_eq!(p.program, root.join("node/22.11.0/bin/corepack"));
        assert_eq!(p.prefix, ["pnpm"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_gem_installed_into_the_per_ruby_gem_home_is_found() {
        let d = scratch("gemhome");
        let root = d.join("rt");
        let ruby = vec![managed_install(&root, Lang::Ruby, "3.3.0", &["ruby"])];
        let site = d.join("app");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join(".ruby-version"), "3.3\n").unwrap();
        let c = linked(&site, "app", None);
        assert!(run_managed(&c, &site, "rails", ruby.clone(), None).is_err());
        // `gem install rails` with GEM_HOME set puts the executable here.
        std::fs::create_dir_all(root.join("ruby/3.3.0/gems-home/bin")).unwrap();
        std::fs::write(root.join("ruby/3.3.0/gems-home/bin/rails"), "#!/bin/sh\n").unwrap();
        let p = run_managed(&c, &site, "rails", ruby, None).unwrap();
        assert_eq!(p.program, root.join("ruby/3.3.0/gems-home/bin/rails"));
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "GEM_HOME" && v.ends_with("ruby/3.3.0/gems-home")));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn unix_shim_quotes_hostile_paths() {
        let s = unix_shim("php", Path::new("/Users/o'neil/My Apps/paddock"));
        assert!(s.starts_with("#!/bin/sh\n"));
        assert!(s.contains(r#"exec '/Users/o'\''neil/My Apps/paddock' __shim php "$@""#));
    }

    #[test]
    fn cmd_shim_shape() {
        let s = cmd_shim("npm", Path::new(r"C:\Program Files\Paddock\paddock.exe"));
        assert!(s.contains(r#""C:\Program Files\Paddock\paddock.exe" __shim npm %*"#));
        assert!(s.contains("\r\n"));
    }

    #[cfg(unix)]
    #[test]
    fn sync_is_idempotent_and_executable() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("sync");
        let bin = d.join("bin");
        let exe = Path::new("/opt/paddock/paddock");
        let first = sync(&bin, exe).unwrap();
        assert!(first.iter().all(|e| e.action == "created"));
        assert_eq!(first.len(), all_tools().count());
        let mode = std::fs::metadata(bin.join("php"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        let again = sync(&bin, exe).unwrap();
        assert!(again.iter().all(|e| e.action == "unchanged"));
        let moved = sync(&bin, Path::new("/elsewhere/paddock")).unwrap();
        assert!(moved.iter().all(|e| e.action == "updated"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
