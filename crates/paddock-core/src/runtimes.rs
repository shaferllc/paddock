//! Managed language runtimes: several versions of Go, Rust, Ruby and Node side
//! by side under `~/.paddock/runtimes/<lang>/<version>`.
//!
//! This module is the whole story except the network and the process table:
//!
//! * where versions live, which are installed, the default, removal;
//! * reading a project's pin (`paddock.toml`, `go.mod`, `rust-toolchain.toml`,
//!   `.ruby-version`, `.nvmrc`...) and matching it to an installed version;
//! * turning the vendors' published listings (go.dev JSON, Rust channel
//!   manifests, Node `index.json` + `SHASUMS256.txt`, Ruby `index.txt`) into an
//!   install plan with a **published sha256**;
//! * installing a plan through a [`Fetcher`] seam: HTTPS only, hash verified
//!   before anything is unpacked, staged beside the destination and renamed
//!   into place, so a failed or tampered download leaves nothing behind.
//!
//! Nothing here runs a remote script. The only code executed during an install
//! is what ships *inside* an archive whose hash was just verified: Rust's own
//! `install.sh`, or a Ruby source tree's `configure && make` (or `ruby-build`,
//! when the user already has it). Tests use a local [`Fetcher`] fake.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};

fn msg(s: impl Into<String>) -> CoreError {
    CoreError::Message(s.into())
}

// ---- languages -------------------------------------------------------------

/// A runtime Paddock manages itself (PHP has its own machinery).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Go,
    Rust,
    Ruby,
    Node,
}

impl Lang {
    pub const ALL: [Lang; 4] = [Lang::Go, Lang::Rust, Lang::Ruby, Lang::Node];

    pub fn parse(s: &str) -> Option<Lang> {
        match s.trim().to_lowercase().as_str() {
            "go" | "golang" => Some(Lang::Go),
            "rust" | "rustc" | "cargo" => Some(Lang::Rust),
            "ruby" | "rails" => Some(Lang::Ruby),
            "node" | "nodejs" | "node.js" => Some(Lang::Node),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Go => "go",
            Lang::Rust => "rust",
            Lang::Ruby => "ruby",
            Lang::Node => "node",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Lang::Go => "Go",
            Lang::Rust => "Rust",
            Lang::Ruby => "Ruby",
            Lang::Node => "Node.js",
        }
    }

    /// The executable whose presence marks a directory as a working install.
    pub fn probe_tool(self) -> &'static str {
        match self {
            Lang::Go => "go",
            Lang::Rust => "rustc",
            Lang::Ruby => "ruby",
            Lang::Node => "node",
        }
    }
}

/// `go.exe` on Windows, `go` elsewhere.
pub fn exe_name(tool: &str) -> String {
    if cfg!(windows) {
        format!("{tool}.exe")
    } else {
        tool.to_string()
    }
}

// ---- layout ----------------------------------------------------------------

pub fn runtimes_dir(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("runtimes"))
}

pub fn lang_dir(home: Option<&str>, lang: Lang) -> Result<PathBuf> {
    Ok(runtimes_dir(home)?.join(lang.as_str()))
}

/// A version string that is safe to use as a directory name.
pub fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 40
        && v.chars().next().is_some_and(|c| c.is_ascii_digit())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        && !v.contains("..")
}

/// One installed version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Installed {
    pub lang: Lang,
    pub version: String,
    pub dir: PathBuf,
    pub bin_dir: PathBuf,
}

impl Installed {
    pub fn tool(&self, tool: &str) -> PathBuf {
        self.bin_dir.join(exe_name(tool))
    }
}

/// Where the executables of an install directory live: `bin/`, except Node on
/// Windows, which keeps `node.exe` at the top.
fn bin_dir_of(lang: Lang, dir: &Path) -> Option<PathBuf> {
    let probe = exe_name(lang.probe_tool());
    [dir.join("bin"), dir.to_path_buf()]
        .into_iter()
        .find(|d| d.join(&probe).is_file())
}

/// Every working install of `lang`, newest first. Staging directories
/// (`.staging-*`) and half-made installs are skipped.
pub fn installed(home: Option<&str>, lang: Lang) -> Vec<Installed> {
    let Ok(root) = lang_dir(home, lang) else {
        return vec![];
    };
    installed_in(&root, lang)
}

pub fn installed_in(root: &Path, lang: Lang) -> Vec<Installed> {
    let Ok(rd) = std::fs::read_dir(root) else {
        return vec![];
    };
    let mut out: Vec<Installed> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !valid_version(&name) || !e.path().is_dir() {
                return None;
            }
            let bin_dir = bin_dir_of(lang, &e.path())?;
            Some(Installed {
                lang,
                version: name,
                dir: e.path(),
                bin_dir,
            })
        })
        .collect();
    out.sort_by(|a, b| version_key(&b.version).cmp(&version_key(&a.version)));
    out
}

// ---- versions --------------------------------------------------------------

/// Sort key: numeric components, then "is a release" (so `1.23` > `1.23rc1`).
pub fn version_key(v: &str) -> (Vec<u64>, bool) {
    let v = normalize(v);
    let mut nums = Vec::new();
    let mut release = true;
    for part in v.split('.') {
        let digits: String = part.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() {
            release = false;
            break;
        }
        nums.push(digits.parse().unwrap_or(0));
        if digits.len() != part.len() {
            release = false;
            break;
        }
    }
    (nums, release)
}

/// Strip the prefixes tools write in front of a version: `v20.1`, `go1.22`,
/// `ruby-3.3.0`, `node-v20`.
pub fn normalize(v: &str) -> String {
    let mut s = v.trim();
    for p in ["ruby-", "node-", "go", "v"] {
        if let Some(rest) = s.strip_prefix(p) {
            if rest.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                s = rest;
            }
        }
    }
    s.to_string()
}

/// Does installed `have` satisfy the pin text `want`? `1.22` matches `1.22.5`;
/// `20` matches `20.11.1`; an exact string matches itself.
fn matches_line(have: &str, want: &str) -> bool {
    have == want || have.strip_prefix(want).is_some_and(|r| r.starts_with('.'))
}

/// The installed version a pin asks for. `at_least` (Go's `go 1.21` line, a
/// minimum rather than a choice) accepts the newest install that is not older.
pub fn pick<'a>(installed: &'a [Installed], want: &str, at_least: bool) -> Option<&'a Installed> {
    let mut want = normalize(want);
    // Rust: `stable`, or a channel with a host triple (`1.82.0-aarch64-apple-darwin`).
    if want == "stable" || want == "lts" || want == "lts/*" || want == "latest" || want == "node"
    {
        return installed.first();
    }
    if let Some((head, tail)) = want.split_once('-') {
        if tail.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
            want = head.to_string();
        }
    }
    if want.is_empty() {
        return None;
    }
    if let Some(hit) = installed.iter().find(|i| matches_line(&i.version, &want)) {
        return Some(hit);
    }
    if at_least {
        let k = version_key(&want);
        return installed.iter().find(|i| version_key(&i.version) >= k);
    }
    None
}

// ---- defaults --------------------------------------------------------------

fn defaults_file(home: Option<&str>) -> Result<PathBuf> {
    Ok(runtimes_dir(home)?.join("defaults.toml"))
}

fn read_defaults(home: Option<&str>) -> BTreeMap<String, String> {
    defaults_file(home)
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| toml::from_str(&t).ok())
        .unwrap_or_default()
}

/// The default version of `lang` (what runs outside any pinned project).
pub fn default_of(home: Option<&str>, lang: Lang) -> Option<String> {
    read_defaults(home).remove(lang.as_str())
}

/// Set (or with `None`, clear) the default. The version must be installed.
pub fn set_default(home: Option<&str>, lang: Lang, version: Option<&str>) -> Result<()> {
    let mut map = read_defaults(home);
    match version {
        Some(v) => {
            let all = installed(home, lang);
            let hit = pick(&all, v, false)
                .ok_or_else(|| msg(format!("{} {v} is not installed", lang.label())))?;
            map.insert(lang.as_str().into(), hit.version.clone());
        }
        None => {
            map.remove(lang.as_str());
        }
    }
    let path = defaults_file(home)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }
    let body = toml::to_string(&map)?;
    std::fs::write(&path, body).map_err(|e| CoreError::io(&path, e))
}

/// Remove one installed version (clears the default if it was that one).
pub fn remove(home: Option<&str>, lang: Lang, version: &str) -> Result<()> {
    let all = installed(home, lang);
    let hit = all
        .iter()
        .find(|i| i.version == normalize(version))
        .ok_or_else(|| msg(format!("{} {version} is not installed", lang.label())))?;
    std::fs::remove_dir_all(&hit.dir).map_err(|e| CoreError::io(&hit.dir, e))?;
    if default_of(home, lang).as_deref() == Some(hit.version.as_str()) {
        // Fall back to the newest remaining install, if any.
        let next = installed(home, lang).first().map(|i| i.version.clone());
        set_default(home, lang, next.as_deref())?;
    }
    Ok(())
}

// ---- pins ------------------------------------------------------------------

/// What a project asks for, and where it said so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pin {
    pub version: String,
    /// File name for display: `paddock.toml`, `go.mod`, `rust-toolchain.toml`...
    pub file: String,
    /// A minimum (`go 1.21`), not an exact choice.
    pub at_least: bool,
}

fn first_line(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

fn spec_pin(lang: Lang, dir: &Path) -> Option<String> {
    let (path, _) = crate::spec::locate(dir)?;
    let text = std::fs::read_to_string(path).ok()?;
    let v: toml::Value = toml::from_str(&text).ok()?;
    v.get(lang.as_str())?
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `toolchain go1.22.3` and `go 1.21` out of a `go.mod`. The `toolchain` line
/// is the exact choice; the `go` line is a minimum.
pub fn parse_go_mod(text: &str) -> Option<(String, bool)> {
    let mut go = None;
    let mut toolchain = None;
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        let mut it = line.split_whitespace();
        match (it.next(), it.next()) {
            (Some("toolchain"), Some(v)) if v != "default" => toolchain = Some(v.to_string()),
            (Some("go"), Some(v)) => go = Some(v.to_string()),
            _ => {}
        }
    }
    toolchain
        .map(|t| (normalize(&t), false))
        .or(go.map(|g| (normalize(&g), true)))
}

/// The channel out of a `rust-toolchain.toml` (`[toolchain] channel = "1.82.0"`)
/// or the legacy one-line `rust-toolchain` file.
pub fn parse_rust_toolchain(text: &str) -> Option<String> {
    if let Ok(v) = toml::from_str::<toml::Value>(text) {
        if let Some(c) = v
            .get("toolchain")
            .and_then(|t| t.get("channel"))
            .and_then(|c| c.as_str())
        {
            return Some(c.trim().to_string());
        }
    }
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#') && !l.contains('='))
        .map(str::to_string)
}

/// `ruby "3.3.0"` out of a Gemfile.
pub fn parse_gemfile_ruby(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("ruby ") {
            let v: String = rest
                .trim()
                .trim_start_matches(['"', '\''])
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// What `dir` itself pins for `lang` (no walking up). `paddock.toml` first,
/// then the language's own files.
pub fn read_pin(lang: Lang, dir: &Path) -> Option<Pin> {
    if let Some(v) = spec_pin(lang, dir) {
        return Some(Pin {
            version: normalize(&v),
            file: crate::spec::FILE_NAME.into(),
            at_least: false,
        });
    }
    match lang {
        Lang::Go => {
            let text = std::fs::read_to_string(dir.join("go.mod")).ok()?;
            let (version, at_least) = parse_go_mod(&text)?;
            Some(Pin {
                version,
                file: "go.mod".into(),
                at_least,
            })
        }
        Lang::Rust => ["rust-toolchain.toml", "rust-toolchain"]
            .iter()
            .find_map(|f| {
                let text = std::fs::read_to_string(dir.join(f)).ok()?;
                Some(Pin {
                    version: parse_rust_toolchain(&text)?,
                    file: (*f).into(),
                    at_least: false,
                })
            }),
        Lang::Ruby => {
            if let Some(v) = first_line(&dir.join(".ruby-version")) {
                return Some(Pin {
                    version: normalize(&v),
                    file: ".ruby-version".into(),
                    at_least: false,
                });
            }
            let text = std::fs::read_to_string(dir.join("Gemfile")).ok()?;
            Some(Pin {
                version: parse_gemfile_ruby(&text)?,
                file: "Gemfile".into(),
                at_least: false,
            })
        }
        Lang::Node => crate::node::read_pin(dir).map(|p| Pin {
            version: p.version,
            file: p.source.as_str().into(),
            at_least: p.source == crate::node::PinSource::PackageJson,
        }),
    }
}

/// Write a project pin in the language's own file. Go goes in `paddock.toml`
/// (editing `go.mod` is the Go tool's business).
pub fn write_pin(lang: Lang, dir: &Path, version: &str) -> Result<PathBuf> {
    let v = normalize(version);
    if !valid_version(&v) {
        return Err(msg(format!("`{version}` is not a version")));
    }
    let write = |name: &str, body: String| -> Result<PathBuf> {
        let p = dir.join(name);
        std::fs::write(&p, body).map_err(|e| CoreError::io(&p, e))?;
        Ok(p)
    };
    match lang {
        Lang::Ruby => write(".ruby-version", format!("{v}\n")),
        Lang::Node => write(".nvmrc", format!("{v}\n")),
        Lang::Rust => {
            // Keep any other keys (components, targets) in an existing file.
            let path = dir.join("rust-toolchain.toml");
            let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .parse()
                .map_err(|e| msg(format!("{}: {e}", path.display())))?;
            doc["toolchain"]["channel"] = toml_edit::value(v);
            write("rust-toolchain.toml", doc.to_string())
        }
        Lang::Go => {
            let (path, _) = crate::spec::locate(dir)
                .unwrap_or_else(|| (dir.join(crate::spec::FILE_NAME), false));
            let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .parse()
                .map_err(|e| msg(format!("{}: {e}", path.display())))?;
            doc["go"] = toml_edit::value(v);
            std::fs::write(&path, doc.to_string()).map_err(|e| CoreError::io(&path, e))?;
            Ok(path)
        }
    }
}

// ---- resolution ------------------------------------------------------------

/// Why a version was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    /// A project file pinned it.
    Pin(Pin),
    /// Paddock's default for the language.
    Default,
}

#[derive(Debug, Clone)]
pub struct Resolved {
    pub install: Option<Installed>,
    pub why: Option<Why>,
    /// The directory the pin came from, or the walk's top.
    pub project: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// Choose the install for `cwd`: the nearest pin (walking up to `top`, the site
/// root, or the filesystem root outside any site) that names an installed
/// version, else the default. A pin that names something not installed warns
/// and falls through, like PHP's.
pub fn resolve(
    lang: Lang,
    cwd: &Path,
    top: Option<&Path>,
    all: &[Installed],
    default: Option<&str>,
) -> Resolved {
    let mut warnings = Vec::new();
    let mut project = top.map(Path::to_path_buf);
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if let Some(pin) = read_pin(lang, d) {
            project = Some(d.to_path_buf());
            match pick(all, &pin.version, pin.at_least) {
                Some(i) => {
                    return Resolved {
                        install: Some(i.clone()),
                        why: Some(Why::Pin(pin)),
                        project,
                        warnings,
                    }
                }
                None => warnings.push(format!(
                    "{} asks for {} {}, which is not installed; falling back (paddock runtime install {} {})",
                    pin.file,
                    lang.label(),
                    pin.version,
                    lang.as_str(),
                    pin.version
                )),
            }
            break;
        }
        if Some(d) == top {
            break;
        }
        dir = d.parent();
    }
    if let Some(def) = default {
        match pick(all, def, false) {
            Some(i) => {
                return Resolved {
                    install: Some(i.clone()),
                    why: Some(Why::Default),
                    project,
                    warnings,
                }
            }
            None => warnings.push(format!(
                "the default {} {def} is not installed",
                lang.label()
            )),
        }
    }
    Resolved {
        install: None,
        why: None,
        project,
        warnings,
    }
}

/// Environment that makes `install` the toolchain a process sees: its `bin`
/// first on `PATH`, and for Go no silent toolchain download.
pub fn env_for(install: &Installed, path_now: Option<&std::ffi::OsStr>) -> Vec<(String, String)> {
    let mut parts = vec![install.bin_dir.clone()];
    if let Some(p) = path_now {
        parts.extend(std::env::split_paths(p));
    }
    let mut env = Vec::new();
    if let Ok(joined) = std::env::join_paths(parts) {
        env.push(("PATH".to_string(), joined.to_string_lossy().into_owned()));
    }
    if install.lang == Lang::Go {
        env.push(("GOTOOLCHAIN".into(), "local".into()));
    }
    env
}

/// `bin` directories of the runtimes `project` resolves to, for supervised
/// processes (the daemon prepends them to `PATH`). Reads the project's pin
/// files and the defaults file only.
pub fn project_bin_dirs(home: Option<&str>, project: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for lang in Lang::ALL {
        let all = installed(home, lang);
        if all.is_empty() {
            continue;
        }
        let r = resolve(lang, project, Some(project), &all, default_of(home, lang).as_deref());
        if let Some(i) = r.install {
            out.push(i.bin_dir);
        }
    }
    out
}

// ---- remote listings -> install plans ---------------------------------------

/// The host triple-ish names the vendors use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Platform {
    pub os: &'static str,
    pub arch: &'static str,
}

impl Platform {
    pub fn current() -> Platform {
        Platform {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
        }
    }
    /// go.dev naming: `darwin`/`linux`/`windows`, `arm64`/`amd64`.
    fn go(self) -> (&'static str, &'static str) {
        (
            match self.os {
                "macos" => "darwin",
                o => o,
            },
            match self.arch {
                "aarch64" => "arm64",
                "x86_64" => "amd64",
                a => a,
            },
        )
    }
    /// nodejs.org naming: `darwin`/`linux`/`win`, `arm64`/`x64`.
    fn node(self) -> (&'static str, &'static str) {
        (
            match self.os {
                "macos" => "darwin",
                "windows" => "win",
                o => o,
            },
            match self.arch {
                "aarch64" => "arm64",
                "x86_64" => "x64",
                a => a,
            },
        )
    }
    /// The Rust host triple.
    pub fn rust_triple(self) -> Option<String> {
        let arch = match self.arch {
            "aarch64" => "aarch64",
            "x86_64" => "x86_64",
            _ => return None,
        };
        match self.os {
            "macos" => Some(format!("{arch}-apple-darwin")),
            "linux" => Some(format!("{arch}-unknown-linux-gnu")),
            _ => None,
        }
    }
}

/// How to unpack the download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Relocatable archive whose single top directory is the install (Go, Node).
    Prebuilt,
    /// Rust's combined installer: unpack, then run the `install.sh` inside it.
    RustInstaller,
    /// Ruby source: configure, make, install into the final directory.
    RubySource,
}

/// Everything needed to fetch, verify and unpack one version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub lang: Lang,
    pub version: String,
    pub url: String,
    /// Published sha256, lowercase hex.
    pub sha256: String,
    pub kind: Kind,
    /// Extra: Rust target triple (for `--components`).
    pub triple: Option<String>,
}

fn hex64(s: &str) -> Option<String> {
    let s = s.trim().to_lowercase();
    (s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s)
}

#[derive(Deserialize)]
struct GoRelease {
    version: String,
    #[serde(default)]
    stable: bool,
    #[serde(default)]
    files: Vec<GoFile>,
}

#[derive(Deserialize)]
struct GoFile {
    filename: String,
    os: String,
    arch: String,
    sha256: String,
    kind: String,
}

pub const GO_LIST_URL: &str = "https://go.dev/dl/?mode=json&include=all";

/// Stable Go versions in a go.dev listing, newest first.
pub fn go_versions(json: &str) -> Result<Vec<String>> {
    let rel: Vec<GoRelease> = serde_json::from_str(json)?;
    let mut v: Vec<String> = rel
        .into_iter()
        .filter(|r| r.stable)
        .map(|r| normalize(&r.version))
        .collect();
    v.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    v.dedup();
    Ok(v)
}

/// Plan the Go install of `version` (`1.23`, or an exact `1.23.4`).
pub fn go_plan(json: &str, version: &str, platform: Platform) -> Result<Plan> {
    let rel: Vec<GoRelease> = serde_json::from_str(json)?;
    let want = normalize(version);
    let (os, arch) = platform.go();
    let pool: Vec<&GoRelease> = rel.iter().filter(|r| r.stable).collect();
    let hit = pool
        .iter()
        .filter(|r| matches_line(&normalize(&r.version), &want))
        .max_by_key(|r| version_key(&r.version))
        .ok_or_else(|| msg(format!("go.dev lists no Go {version}")))?;
    let file = hit
        .files
        .iter()
        .find(|f| f.kind == "archive" && f.os == os && f.arch == arch)
        .ok_or_else(|| msg(format!("Go {} has no {os}/{arch} archive", hit.version)))?;
    let sha256 = hex64(&file.sha256).ok_or_else(|| msg("go.dev gave no usable sha256"))?;
    if file.filename.contains('/') || file.filename.contains("..") {
        return Err(msg("go.dev listing has an odd file name"));
    }
    Ok(Plan {
        lang: Lang::Go,
        version: normalize(&hit.version),
        url: format!("https://go.dev/dl/{}", file.filename),
        sha256,
        kind: Kind::Prebuilt,
        triple: None,
    })
}

pub fn rust_manifest_url(channel: &str) -> String {
    format!("https://static.rust-lang.org/dist/channel-rust-{channel}.toml")
}

/// Plan a Rust install from a channel manifest (`channel-rust-1.82.0.toml` or
/// `channel-rust-stable.toml`): the combined `rust` package for the host.
pub fn rust_plan(manifest: &str, platform: Platform) -> Result<Plan> {
    let triple = platform
        .rust_triple()
        .ok_or_else(|| msg("managed Rust installs support macOS and Linux (x86_64, aarch64); use rustup on this platform"))?;
    let v: toml::Value = toml::from_str(manifest).map_err(|e| msg(format!("bad Rust manifest: {e}")))?;
    let pkg = v
        .get("pkg")
        .and_then(|p| p.get("rust"))
        .ok_or_else(|| msg("Rust manifest has no `rust` package"))?;
    let version = pkg
        .get("version")
        .and_then(|x| x.as_str())
        .and_then(|s| s.split_whitespace().next())
        .ok_or_else(|| msg("Rust manifest has no version"))?
        .to_string();
    let t = pkg
        .get("target")
        .and_then(|t| t.get(&triple))
        .ok_or_else(|| msg(format!("Rust {version} has no build for {triple}")))?;
    if t.get("available").and_then(|a| a.as_bool()) == Some(false) {
        return Err(msg(format!("Rust {version} is not available for {triple}")));
    }
    let url = t
        .get("xz_url")
        .or_else(|| t.get("url"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| msg("Rust manifest has no download URL"))?
        .to_string();
    let hash = t
        .get("xz_hash")
        .or_else(|| t.get("hash"))
        .and_then(|u| u.as_str())
        .and_then(hex64)
        .ok_or_else(|| msg("Rust manifest has no usable sha256"))?;
    Ok(Plan {
        lang: Lang::Rust,
        version,
        url,
        sha256: hash,
        kind: Kind::RustInstaller,
        triple: Some(triple),
    })
}

#[derive(Deserialize)]
struct NodeRelease {
    version: String,
    #[serde(default)]
    lts: serde_json::Value,
}

pub const NODE_INDEX_URL: &str = "https://nodejs.org/dist/index.json";

/// Node versions in `index.json`, newest first.
pub fn node_versions(json: &str) -> Result<Vec<String>> {
    let rel: Vec<NodeRelease> = serde_json::from_str(json)?;
    let mut v: Vec<String> = rel.into_iter().map(|r| normalize(&r.version)).collect();
    v.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    Ok(v)
}

/// Resolve `version` (`22`, `22.11`, `lts`, `latest`) against `index.json` to
/// an exact `22.11.0`. Needed before fetching `SHASUMS256.txt`.
pub fn node_resolve(json: &str, version: &str) -> Result<String> {
    let rel: Vec<NodeRelease> = serde_json::from_str(json)?;
    let want = normalize(version);
    let mut cands: Vec<(String, bool)> = rel
        .iter()
        .map(|r| (normalize(&r.version), r.lts.is_string()))
        .collect();
    cands.sort_by(|a, b| version_key(&b.0).cmp(&version_key(&a.0)));
    let hit = match want.as_str() {
        "latest" | "node" | "current" => cands.first(),
        "lts" | "lts/*" => cands.iter().find(|c| c.1),
        w => cands.iter().find(|c| matches_line(&c.0, w)),
    };
    hit.map(|c| c.0.clone())
        .ok_or_else(|| msg(format!("nodejs.org lists no Node {version}")))
}

pub fn node_shasums_url(version: &str) -> String {
    format!("https://nodejs.org/dist/v{version}/SHASUMS256.txt")
}

/// Plan the Node install of an exact `version` from its `SHASUMS256.txt`.
pub fn node_plan(shasums: &str, version: &str, platform: Platform) -> Result<Plan> {
    let (os, arch) = platform.node();
    let ext = if os == "win" { "zip" } else { "tar.gz" };
    let file = format!("node-v{version}-{os}-{arch}.{ext}");
    let sha = shasums
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?, it.next()?))
        })
        .find(|(_, name)| *name == file)
        .and_then(|(h, _)| hex64(h))
        .ok_or_else(|| msg(format!("SHASUMS256.txt has no checksum for {file}")))?;
    Ok(Plan {
        lang: Lang::Node,
        version: version.to_string(),
        url: format!("https://nodejs.org/dist/v{version}/{file}"),
        sha256: sha,
        kind: Kind::Prebuilt,
        triple: None,
    })
}

pub const RUBY_INDEX_URL: &str = "https://cache.ruby-lang.org/pub/ruby/index.txt";

/// Released (non-preview) Ruby versions in `index.txt`, newest first.
pub fn ruby_versions(index: &str) -> Vec<String> {
    let mut v: Vec<String> = index
        .lines()
        .filter_map(|l| {
            let name = l.split('\t').next()?;
            let ver = name.strip_prefix("ruby-")?;
            (ver.chars().all(|c| c.is_ascii_digit() || c == '.')
                && l.split('\t').nth(1)?.ends_with(".tar.gz"))
            .then(|| ver.to_string())
        })
        .collect();
    v.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    v.dedup();
    v
}

/// Plan the Ruby source build of `version` (`3.3` picks the newest 3.3.x).
pub fn ruby_plan(index: &str, version: &str) -> Result<Plan> {
    let want = normalize(version);
    let hit = ruby_versions(index)
        .into_iter()
        .find(|v| matches_line(v, &want))
        .ok_or_else(|| msg(format!("ruby-lang.org lists no Ruby {version}")))?;
    let row = index
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .find(|c| c.len() >= 4 && c[0] == format!("ruby-{hit}") && c[1].ends_with(".tar.gz"))
        .ok_or_else(|| msg("ruby-lang.org listing is missing the tarball"))?;
    let sha256 = hex64(row[3]).ok_or_else(|| msg("ruby-lang.org gave no usable sha256"))?;
    Ok(Plan {
        lang: Lang::Ruby,
        version: hit,
        url: row[1].to_string(),
        sha256,
        kind: Kind::RubySource,
        triple: None,
    })
}

/// Hosts a download may come from, per language. A listing is not trusted to
/// point somewhere else.
pub fn allowed_host(lang: Lang, url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', ':', '?']).next().unwrap_or("");
    let ok: &[&str] = match lang {
        Lang::Go => &["go.dev", "dl.google.com"],
        Lang::Rust => &["static.rust-lang.org"],
        Lang::Node => &["nodejs.org"],
        Lang::Ruby => &["cache.ruby-lang.org"],
    };
    ok.contains(&host)
}

// ---- installing -----------------------------------------------------------

/// The network, as a seam. The real one lives in the `paddock` binary.
pub trait Fetcher {
    /// GET a small text document.
    fn text(&self, url: &str) -> Result<String>;
    /// GET a (large) file to `dest`.
    fn file(&self, url: &str, dest: &Path) -> Result<()>;
}

/// Fetch the vendor listing for `lang` and plan `version`.
pub fn plan_for(
    lang: Lang,
    version: &str,
    platform: Platform,
    fetcher: &dyn Fetcher,
) -> Result<Plan> {
    let plan = match lang {
        Lang::Go => go_plan(&fetcher.text(GO_LIST_URL)?, version, platform)?,
        Lang::Rust => {
            let v = normalize(version);
            let channel = if v.is_empty() || v == "stable" { "stable".to_string() } else { v };
            rust_plan(&fetcher.text(&rust_manifest_url(&channel))?, platform)?
        }
        Lang::Node => {
            let exact = node_resolve(&fetcher.text(NODE_INDEX_URL)?, version)?;
            node_plan(&fetcher.text(&node_shasums_url(&exact))?, &exact, platform)?
        }
        Lang::Ruby => ruby_plan(&fetcher.text(RUBY_INDEX_URL)?, version)?,
    };
    if !allowed_host(lang, &plan.url) {
        return Err(msg(format!(
            "refusing to download {}: only HTTPS from the vendor's own host is allowed",
            plan.url
        )));
    }
    if !valid_version(&plan.version) {
        return Err(msg("the vendor listing gave an odd version string"));
    }
    Ok(plan)
}

/// Versions the vendor offers, newest first (at most `limit`).
pub fn available(lang: Lang, fetcher: &dyn Fetcher, limit: usize) -> Result<Vec<String>> {
    let mut v = match lang {
        Lang::Go => go_versions(&fetcher.text(GO_LIST_URL)?)?,
        Lang::Node => node_versions(&fetcher.text(NODE_INDEX_URL)?)?,
        Lang::Ruby => ruby_versions(&fetcher.text(RUBY_INDEX_URL)?),
        // Rust publishes no listing: `stable` or any exact version works.
        Lang::Rust => {
            let m = fetcher.text(&rust_manifest_url("stable"))?;
            vec![rust_plan(&m, Platform::current())
                .map(|p| p.version)
                .unwrap_or_else(|_| "stable".into())]
        }
    };
    v.truncate(limit);
    Ok(v)
}

/// Unpack `archive` into `dest`, dropping `strip` leading path components. Uses
/// the system `tar` (bsdtar reads `.zip` too, which is what Windows ships).
fn extract(archive: &Path, dest: &Path, strip: u32) -> Result<()> {
    std::fs::create_dir_all(dest).map_err(|e| CoreError::io(dest, e))?;
    run(
        std::process::Command::new("tar")
            .arg("-xf")
            .arg(archive)
            .arg("-C")
            .arg(dest)
            .arg(format!("--strip-components={strip}")),
        "tar",
    )
}

fn run(cmd: &mut std::process::Command, what: &str) -> Result<()> {
    let out = cmd
        .output()
        .map_err(|e| msg(format!("could not run {what}: {e}")))?;
    if out.status.success() {
        return Ok(());
    }
    let mut text = String::from_utf8_lossy(&out.stderr).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&out.stdout).into_owned();
    }
    let tail: Vec<&str> = text.lines().rev().take(8).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    Err(msg(format!("{what} failed: {}", tail.join("\n"))))
}

/// Knobs for [`install`]: seams for the tests, and the Ruby builder.
pub struct InstallOpts<'a> {
    pub fetcher: &'a dyn Fetcher,
    /// `ruby-build`, when the user has it: used instead of building from the
    /// tarball ourselves.
    pub ruby_build: Option<PathBuf>,
    pub progress: &'a dyn Fn(&str),
}

/// Download, verify and install `plan`. The archive's sha256 is checked before
/// a single file is unpacked; the version appears in `runtimes/<lang>/` only
/// when it is complete.
pub fn install(home: Option<&str>, plan: &Plan, opts: &InstallOpts) -> Result<Installed> {
    if !allowed_host(plan.lang, &plan.url) {
        return Err(msg(format!("refusing to download {}", plan.url)));
    }
    if !valid_version(&plan.version) {
        return Err(msg("invalid version"));
    }
    let root = lang_dir(home, plan.lang)?;
    let final_dir = root.join(&plan.version);
    if installed_in(&root, plan.lang)
        .iter()
        .any(|i| i.version == plan.version)
    {
        return Err(msg(format!(
            "{} {} is already installed",
            plan.lang.label(),
            plan.version
        )));
    }
    std::fs::create_dir_all(&root).map_err(|e| CoreError::io(&root, e))?;
    let stage = root.join(format!(".staging-{}-{}", plan.version, std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| CoreError::io(&stage, e))?;
    let result = install_into(plan, &stage, &final_dir, opts);
    let _ = std::fs::remove_dir_all(&stage);
    if result.is_err() && plan.kind == Kind::RubySource {
        // Ruby builds in place (it bakes its prefix in); never leave a stub.
        let _ = std::fs::remove_dir_all(&final_dir);
    }
    result?;
    let all = installed_in(&root, plan.lang);
    all.into_iter()
        .find(|i| i.version == plan.version)
        .ok_or_else(|| {
            msg(format!(
                "{} {} installed, but no `{}` was found in it",
                plan.lang.label(),
                plan.version,
                plan.lang.probe_tool()
            ))
        })
}

fn install_into(plan: &Plan, stage: &Path, final_dir: &Path, opts: &InstallOpts) -> Result<()> {
    let say = opts.progress;
    // Ruby through ruby-build: it downloads and verifies by itself.
    if plan.kind == Kind::RubySource {
        if let Some(rb) = &opts.ruby_build {
            say(&format!("Building Ruby {} with ruby-build", plan.version));
            return run(
                std::process::Command::new(rb).arg(&plan.version).arg(final_dir),
                "ruby-build",
            );
        }
    }
    let name = plan
        .url
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty() && !n.contains(['\\', ':']))
        .unwrap_or("download");
    let archive = stage.join(name);
    say(&format!("Downloading {}", plan.url));
    opts.fetcher.file(&plan.url, &archive)?;
    say("Verifying sha256");
    let got = crate::snapshot::sha256_file(&archive).map_err(msg)?;
    if got != plan.sha256 {
        return Err(msg(format!(
            "checksum mismatch for {name}: expected {}, got {got}. Nothing was installed.",
            plan.sha256
        )));
    }
    let unpacked = stage.join("unpacked");
    say("Unpacking");
    extract(&archive, &unpacked, 1)?;
    match plan.kind {
        Kind::Prebuilt => {
            std::fs::rename(&unpacked, final_dir).map_err(|e| CoreError::io(final_dir, e))
        }
        Kind::RustInstaller => {
            let script = unpacked.join("install.sh");
            if !script.is_file() {
                return Err(msg("the Rust archive has no install.sh"));
            }
            let triple = plan.triple.as_deref().unwrap_or("");
            let prefix = stage.join("prefix");
            say("Installing the toolchain from the verified archive");
            run(
                std::process::Command::new("sh")
                    .arg(&script)
                    .arg(format!("--prefix={}", prefix.display()))
                    .arg("--disable-ldconfig")
                    .arg("--without=rust-docs,rust-docs-json-preview")
                    .env("RUST_TRIPLE", triple)
                    .current_dir(&unpacked),
                "the Rust installer",
            )?;
            std::fs::rename(&prefix, final_dir).map_err(|e| CoreError::io(final_dir, e))
        }
        Kind::RubySource => {
            say("Configuring Ruby (this builds from source and takes a few minutes)");
            run(
                std::process::Command::new("./configure")
                    .arg(format!("--prefix={}", final_dir.display()))
                    .arg("--disable-install-doc")
                    .current_dir(&unpacked),
                "./configure",
            )?;
            say("Compiling");
            run(
                std::process::Command::new("make")
                    .arg("-j4")
                    .current_dir(&unpacked),
                "make",
            )?;
            run(
                std::process::Command::new("make")
                    .arg("install")
                    .current_dir(&unpacked),
                "make install",
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-rt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    fn fake_install(home: &Path, lang: Lang, version: &str) {
        let bin = home
            .join(".paddock/runtimes")
            .join(lang.as_str())
            .join(version)
            .join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(exe_name(lang.probe_tool())), "#!/bin/sh\n").unwrap();
    }

    fn h(home: &Path) -> Option<&str> {
        home.to_str()
    }

    const DARWIN: Platform = Platform {
        os: "macos",
        arch: "aarch64",
    };

    #[test]
    fn version_keys_and_matching() {
        assert!(version_key("1.23.4") > version_key("1.9.9"));
        assert!(version_key("1.23") > version_key("1.23rc1"));
        assert_eq!(normalize("go1.22.3"), "1.22.3");
        assert_eq!(normalize("v20.1.0"), "20.1.0");
        assert_eq!(normalize("ruby-3.3.0"), "3.3.0");
        let h = scratch("pick");
        for v in ["1.21.9", "1.22.3", "1.22.5"] {
            fake_install(&h, Lang::Go, v);
        }
        let all = installed(h.to_str(), Lang::Go);
        assert_eq!(all[0].version, "1.22.5", "newest first");
        assert_eq!(pick(&all, "1.22", false).unwrap().version, "1.22.5");
        assert_eq!(pick(&all, "1.22.3", false).unwrap().version, "1.22.3");
        assert!(pick(&all, "1.20", false).is_none());
        assert_eq!(pick(&all, "1.20", true).unwrap().version, "1.22.5");
        assert_eq!(pick(&all, "stable", false).unwrap().version, "1.22.5");
        // A Rust channel with a host triple still matches its version.
        assert_eq!(
            pick(&all, "1.21.9-aarch64-apple-darwin", false)
                .unwrap()
                .version,
            "1.21.9"
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn default_remove_and_listing_skip_staging() {
        let h = scratch("defaults");
        fake_install(&h, Lang::Ruby, "3.2.4");
        fake_install(&h, Lang::Ruby, "3.3.0");
        std::fs::create_dir_all(h.join(".paddock/runtimes/ruby/.staging-9")).unwrap();
        assert_eq!(installed(h.to_str(), Lang::Ruby).len(), 2);
        assert!(set_default(h.to_str(), Lang::Ruby, Some("9.9")).is_err());
        set_default(h.to_str(), Lang::Ruby, Some("3.3")).unwrap();
        assert_eq!(default_of(h.to_str(), Lang::Ruby).as_deref(), Some("3.3.0"));
        remove(h.to_str(), Lang::Ruby, "3.3.0").unwrap();
        assert_eq!(default_of(h.to_str(), Lang::Ruby).as_deref(), Some("3.2.4"));
        assert!(remove(h.to_str(), Lang::Ruby, "3.3.0").is_err());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn pins_from_each_language_file() {
        let d = scratch("pins");
        std::fs::write(
            d.join("go.mod"),
            "module x\n\ngo 1.21\n\ntoolchain go1.22.3 // pinned\n",
        )
        .unwrap();
        let p = read_pin(Lang::Go, &d).unwrap();
        assert_eq!((p.version.as_str(), p.at_least), ("1.22.3", false));
        std::fs::write(d.join("go.mod"), "module x\n\ngo 1.21.4\n").unwrap();
        let p = read_pin(Lang::Go, &d).unwrap();
        assert_eq!((p.version.as_str(), p.at_least), ("1.21.4", true));
        // paddock.toml beats go.mod.
        std::fs::write(d.join("paddock.toml"), "go = \"1.20.1\"\n").unwrap();
        let p = read_pin(Lang::Go, &d).unwrap();
        assert_eq!((p.version.as_str(), p.file.as_str()), ("1.20.1", "paddock.toml"));

        std::fs::write(
            d.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.82.0\"\ncomponents = [\"clippy\"]\n",
        )
        .unwrap();
        assert_eq!(read_pin(Lang::Rust, &d).unwrap().version, "1.82.0");
        std::fs::remove_file(d.join("rust-toolchain.toml")).unwrap();
        std::fs::write(d.join("rust-toolchain"), "# c\nstable\n").unwrap();
        assert_eq!(read_pin(Lang::Rust, &d).unwrap().version, "stable");

        std::fs::write(d.join(".ruby-version"), "ruby-3.3.1\n").unwrap();
        assert_eq!(read_pin(Lang::Ruby, &d).unwrap().version, "3.3.1");
        std::fs::remove_file(d.join(".ruby-version")).unwrap();
        std::fs::write(d.join("Gemfile"), "source 'x'\nruby \"3.2.2\"\n").unwrap();
        assert_eq!(read_pin(Lang::Ruby, &d).unwrap().version, "3.2.2");

        std::fs::write(d.join(".node-version"), "v20.11.0\n").unwrap();
        assert_eq!(read_pin(Lang::Node, &d).unwrap().version, "v20.11.0");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_pin_keeps_other_keys() {
        let d = scratch("writepin");
        std::fs::write(
            d.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.70.0\"\ncomponents = [\"clippy\"]\n",
        )
        .unwrap();
        write_pin(Lang::Rust, &d, "1.82.0").unwrap();
        let t = std::fs::read_to_string(d.join("rust-toolchain.toml")).unwrap();
        assert!(t.contains("1.82.0") && t.contains("clippy"));
        std::fs::write(d.join("paddock.toml"), "name = \"blog\"\n").unwrap();
        write_pin(Lang::Go, &d, "go1.23.4").unwrap();
        let t = std::fs::read_to_string(d.join("paddock.toml")).unwrap();
        assert!(t.contains("name = \"blog\"") && t.contains("go = \"1.23.4\""));
        assert!(write_pin(Lang::Ruby, &d, "../x").is_err());
        write_pin(Lang::Ruby, &d, "3.3.0").unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join(".ruby-version")).unwrap(),
            "3.3.0\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn resolve_prefers_nearest_pin_then_default_and_warns() {
        let h = scratch("resolve");
        fake_install(&h, Lang::Go, "1.21.9");
        fake_install(&h, Lang::Go, "1.23.4");
        let all = installed(h.to_str(), Lang::Go);
        let site = h.join("site");
        let deep = site.join("cmd/api");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(h.join("go.mod"), "module above\ngo 1.21\n").unwrap();
        std::fs::write(site.join("go.mod"), "module s\ngo 1.21\ntoolchain go1.21.9\n").unwrap();
        let r = resolve(Lang::Go, &deep, Some(&site), &all, Some("1.23.4"));
        assert_eq!(r.install.unwrap().version, "1.21.9");
        assert!(matches!(r.why, Some(Why::Pin(_))));
        // Pin not installed: warn, fall to the default.
        std::fs::write(site.join("go.mod"), "module s\ngo 1.19\ntoolchain go1.19.2\n").unwrap();
        let r = resolve(Lang::Go, &deep, Some(&site), &all, Some("1.23.4"));
        assert_eq!(r.install.unwrap().version, "1.23.4");
        assert_eq!(r.why, Some(Why::Default));
        assert_eq!(r.warnings.len(), 1);
        // Nothing above the site root leaks in.
        std::fs::remove_file(site.join("go.mod")).unwrap();
        let r = resolve(Lang::Go, &deep, Some(&site), &all, None);
        assert!(r.install.is_none());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn env_prepends_bin_and_pins_go_toolchain() {
        let i = Installed {
            lang: Lang::Go,
            version: "1.23.4".into(),
            dir: "/r/go/1.23.4".into(),
            bin_dir: "/r/go/1.23.4/bin".into(),
        };
        let env = env_for(&i, Some(std::ffi::OsStr::new("/usr/bin")));
        assert!(env[0].1.starts_with("/r/go/1.23.4/bin"));
        assert!(env.contains(&("GOTOOLCHAIN".into(), "local".into())));
    }

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn go_listing_to_plan() {
        let json = format!(
            r#"[{{"version":"go1.24rc1","stable":false,"files":[]}},
{{"version":"go1.23.4","stable":true,"files":[
 {{"filename":"go1.23.4.darwin-arm64.tar.gz","os":"darwin","arch":"arm64","sha256":"{SHA_A}","kind":"archive"}},
 {{"filename":"go1.23.4.darwin-arm64.pkg","os":"darwin","arch":"arm64","sha256":"{SHA_A}","kind":"installer"}}]}},
{{"version":"go1.22.9","stable":true,"files":[]}}]"#
        );
        assert_eq!(go_versions(&json).unwrap(), ["1.23.4", "1.22.9"]);
        let p = go_plan(&json, "1.23", DARWIN).unwrap();
        assert_eq!(p.version, "1.23.4");
        assert_eq!(p.url, "https://go.dev/dl/go1.23.4.darwin-arm64.tar.gz");
        assert_eq!(p.sha256, SHA_A);
        assert!(go_plan(&json, "1.24", DARWIN).is_err(), "rc is not stable");
        assert!(go_plan(&json, "1.22", DARWIN).is_err(), "no archive for host");
    }

    #[test]
    fn rust_manifest_to_plan() {
        let m = format!(
            r#"[pkg.rust]
version = "1.82.0 (f6e511eec 2024-10-15)"
[pkg.rust.target.aarch64-apple-darwin]
available = true
xz_url = "https://static.rust-lang.org/dist/2024-10-17/rust-1.82.0-aarch64-apple-darwin.tar.xz"
xz_hash = "{SHA_A}"
[pkg.rust.target.x86_64-apple-darwin]
available = false
"#
        );
        let p = rust_plan(&m, DARWIN).unwrap();
        assert_eq!(p.version, "1.82.0");
        assert_eq!(p.triple.as_deref(), Some("aarch64-apple-darwin"));
        assert!(allowed_host(Lang::Rust, &p.url));
        assert!(rust_plan(
            &m,
            Platform {
                os: "macos",
                arch: "x86_64"
            }
        )
        .is_err());
        assert!(rust_plan(
            &m,
            Platform {
                os: "windows",
                arch: "x86_64"
            }
        )
        .is_err());
    }

    #[test]
    fn node_and_ruby_listings() {
        let idx = r#"[{"version":"v22.11.0","lts":"Jod"},{"version":"v23.1.0","lts":false},{"version":"v20.18.0","lts":"Iron"}]"#;
        assert_eq!(node_resolve(idx, "22").unwrap(), "22.11.0");
        assert_eq!(node_resolve(idx, "lts").unwrap(), "22.11.0");
        assert_eq!(node_resolve(idx, "latest").unwrap(), "23.1.0");
        assert!(node_resolve(idx, "18").is_err());
        let sums = format!("{SHA_A}  node-v22.11.0-darwin-arm64.tar.gz\nbad  node-v22.11.0-linux-x64.tar.gz\n");
        let p = node_plan(&sums, "22.11.0", DARWIN).unwrap();
        assert_eq!(
            p.url,
            "https://nodejs.org/dist/v22.11.0/node-v22.11.0-darwin-arm64.tar.gz"
        );
        assert!(node_plan(&sums, "22.11.0", Platform { os: "linux", arch: "x86_64" }).is_err());

        let rb = format!(
            "name\turl\tsha1\tsha256\tsha512\nruby-3.3.0\thttps://cache.ruby-lang.org/pub/ruby/3.3/ruby-3.3.0.tar.gz\tx\t{SHA_A}\ty\nruby-3.3.0\thttps://cache.ruby-lang.org/pub/ruby/3.3/ruby-3.3.0.zip\tx\t{SHA_A}\ty\nruby-3.4.0-preview1\thttps://cache.ruby-lang.org/pub/ruby/3.4/ruby-3.4.0-preview1.tar.gz\tx\t{SHA_A}\ty\nruby-3.2.4\thttps://cache.ruby-lang.org/pub/ruby/3.2/ruby-3.2.4.tar.gz\tx\t{SHA_A}\ty\n"
        );
        assert_eq!(ruby_versions(&rb), ["3.3.0", "3.2.4"]);
        let p = ruby_plan(&rb, "3.3").unwrap();
        assert_eq!(p.version, "3.3.0");
        assert!(p.url.ends_with(".tar.gz"));
    }

    #[test]
    fn https_and_host_allowlist() {
        assert!(allowed_host(Lang::Go, "https://go.dev/dl/x.tar.gz"));
        assert!(allowed_host(Lang::Go, "https://dl.google.com/go/x.tar.gz"));
        assert!(!allowed_host(Lang::Go, "http://go.dev/dl/x.tar.gz"));
        assert!(!allowed_host(Lang::Go, "https://go.dev.evil.example/x"));
        assert!(!allowed_host(Lang::Node, "https://go.dev/x"));
    }

    /// A fetcher that serves a local file and counts calls: no real network.
    struct Fake {
        archive: PathBuf,
        texts: BTreeMap<String, String>,
        files: RefCell<Vec<String>>,
    }
    impl Fetcher for Fake {
        fn text(&self, url: &str) -> Result<String> {
            self.texts
                .get(url)
                .cloned()
                .ok_or_else(|| msg(format!("fake: no text for {url}")))
        }
        fn file(&self, url: &str, dest: &Path) -> Result<()> {
            self.files.borrow_mut().push(url.to_string());
            std::fs::copy(&self.archive, dest).map_err(|e| CoreError::io(dest, e))?;
            Ok(())
        }
    }

    /// A `.tar.gz` with a single top directory, built with the system tar.
    fn make_tarball(work: &Path, top: &str, files: &[(&str, &str, bool)]) -> PathBuf {
        let root = work.join("src");
        let _ = std::fs::remove_dir_all(&root);
        for (rel, body, exec) in files {
            let p = root.join(top).join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            #[cfg(unix)]
            if *exec {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let _ = exec;
        }
        let out = work.join(format!("{top}.tar.gz"));
        let st = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&out)
            .arg("-C")
            .arg(&root)
            .arg(top)
            .status()
            .unwrap();
        assert!(st.success());
        out
    }

    fn no_progress(_: &str) {}

    #[test]
    fn installs_a_verified_archive_and_refuses_a_bad_one() {
        let w = scratch("install");
        let tar = make_tarball(&w, "go", &[("bin/go", "#!/bin/sh\necho go\n", true)]);
        let sha = crate::snapshot::sha256_file(&tar).unwrap();
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let fake = Fake {
            archive: tar,
            texts: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = Plan {
            lang: Lang::Go,
            version: "1.23.4".into(),
            url: "https://go.dev/dl/go1.23.4.darwin-arm64.tar.gz".into(),
            sha256: sha,
            kind: Kind::Prebuilt,
            triple: None,
        };
        let inst = install(h(&home), &plan, &opts).unwrap();
        assert_eq!(inst.version, "1.23.4");
        assert!(inst.tool("go").is_file());
        assert!(install(h(&home), &plan, &opts).is_err(), "already installed");

        // A wrong published hash: nothing is unpacked or left behind.
        let bad = Plan {
            version: "1.24.0".into(),
            sha256: SHA_A.into(),
            ..plan.clone()
        };
        let err = install(h(&home), &bad, &opts).unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
        let left: Vec<String> = std::fs::read_dir(home.join(".paddock/runtimes/go"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["1.23.4"], "no staging or stub left: {left:?}");

        // Plain http and foreign hosts never reach the fetcher.
        let calls = fake.files.borrow().len();
        for url in ["http://go.dev/dl/x.tar.gz", "https://evil.example/x.tar.gz"] {
            let p = Plan {
                url: url.into(),
                version: "1.25.0".into(),
                ..plan.clone()
            };
            assert!(install(h(&home), &p, &opts).is_err());
        }
        assert_eq!(fake.files.borrow().len(), calls);
        let _ = std::fs::remove_dir_all(&w);
    }

    #[cfg(unix)]
    #[test]
    fn rust_install_runs_the_installer_inside_the_verified_archive() {
        let w = scratch("rustinst");
        let script = "#!/bin/sh\nfor a in \"$@\"; do case $a in --prefix=*) p=${a#--prefix=};; esac; done\nmkdir -p \"$p/bin\" && printf '#!/bin/sh\\n' > \"$p/bin/rustc\" && chmod +x \"$p/bin/rustc\"\n";
        let tar = make_tarball(&w, "rust-1.82.0", &[("install.sh", script, true)]);
        let sha = crate::snapshot::sha256_file(&tar).unwrap();
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let fake = Fake {
            archive: tar,
            texts: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = Plan {
            lang: Lang::Rust,
            version: "1.82.0".into(),
            url: "https://static.rust-lang.org/dist/rust-1.82.0.tar.xz".into(),
            sha256: sha,
            kind: Kind::RustInstaller,
            triple: Some("aarch64-apple-darwin".into()),
        };
        let inst = install(h(&home), &plan, &opts).unwrap();
        assert!(inst.tool("rustc").is_file());
        let _ = std::fs::remove_dir_all(&w);
    }

    #[cfg(unix)]
    #[test]
    fn ruby_builds_from_source_or_through_ruby_build() {
        let w = scratch("rubyinst");
        let configure = "#!/bin/sh\nfor a in \"$@\"; do case $a in --prefix=*) p=${a#--prefix=};; esac; done\nprintf 'all:\\n\\t@true\\ninstall:\\n\\tmkdir -p %s/bin\\n\\tprintf \"#!/bin/sh\\\\n\" > %s/bin/ruby\\n\\tchmod +x %s/bin/ruby\\n' \"$p\" \"$p\" \"$p\" > Makefile\n";
        let tar = make_tarball(&w, "ruby-3.3.0", &[("configure", configure, true)]);
        let sha = crate::snapshot::sha256_file(&tar).unwrap();
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let fake = Fake {
            archive: tar,
            texts: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let plan = Plan {
            lang: Lang::Ruby,
            version: "3.3.0".into(),
            url: "https://cache.ruby-lang.org/pub/ruby/3.3/ruby-3.3.0.tar.gz".into(),
            sha256: sha,
            kind: Kind::RubySource,
            triple: None,
        };
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let inst = install(h(&home), &plan, &opts).unwrap();
        assert!(inst.tool("ruby").is_file());

        // ruby-build present: it is used, and the fetcher is not.
        let rb = w.join("ruby-build");
        std::fs::write(
            &rb,
            "#!/bin/sh\nmkdir -p \"$2/bin\" && printf '#!/bin/sh\\n' > \"$2/bin/ruby\" && chmod +x \"$2/bin/ruby\"\n",
        )
        .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&rb, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let before = fake.files.borrow().len();
        let plan2 = Plan {
            version: "3.2.4".into(),
            ..plan
        };
        let opts2 = InstallOpts {
            fetcher: &fake,
            ruby_build: Some(rb),
            progress: &no_progress,
        };
        let inst = install(h(&home), &plan2, &opts2).unwrap();
        assert_eq!(inst.version, "3.2.4");
        assert_eq!(fake.files.borrow().len(), before);
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn plan_for_goes_through_the_fetcher_only() {
        let json = format!(
            r#"[{{"version":"go1.23.4","stable":true,"files":[{{"filename":"go1.23.4.darwin-arm64.tar.gz","os":"darwin","arch":"arm64","sha256":"{SHA_A}","kind":"archive"}}]}}]"#
        );
        let mut texts = BTreeMap::new();
        texts.insert(GO_LIST_URL.to_string(), json);
        let fake = Fake {
            archive: PathBuf::new(),
            texts,
            files: RefCell::new(vec![]),
        };
        let p = plan_for(Lang::Go, "1.23", DARWIN, &fake).unwrap();
        assert_eq!(p.version, "1.23.4");
        assert_eq!(available(Lang::Go, &fake, 5).unwrap(), ["1.23.4"]);
    }
}
