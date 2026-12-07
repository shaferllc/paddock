//! Managed language runtimes: several versions of Go, Rust, Ruby, Node, Python,
//! Bun, Deno and Java side by side under `~/.paddock/runtimes/<lang>/<version>`.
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
    Python,
    Bun,
    Deno,
    Java,
    Dotnet,
    Elixir,
}

impl Lang {
    pub const ALL: [Lang; 10] = [
        Lang::Go,
        Lang::Rust,
        Lang::Ruby,
        Lang::Node,
        Lang::Python,
        Lang::Bun,
        Lang::Deno,
        Lang::Java,
        Lang::Dotnet,
        Lang::Elixir,
    ];

    pub fn parse(s: &str) -> Option<Lang> {
        match s.trim().to_lowercase().as_str() {
            "go" | "golang" => Some(Lang::Go),
            "rust" | "rustc" | "cargo" => Some(Lang::Rust),
            "ruby" | "rails" => Some(Lang::Ruby),
            "node" | "nodejs" | "node.js" => Some(Lang::Node),
            "python" | "python3" | "py" | "cpython" => Some(Lang::Python),
            "bun" => Some(Lang::Bun),
            "deno" => Some(Lang::Deno),
            "java" | "jdk" | "temurin" => Some(Lang::Java),
            "dotnet" | ".net" | "dotnet-sdk" | "csharp" => Some(Lang::Dotnet),
            "elixir" | "mix" | "erlang" | "otp" => Some(Lang::Elixir),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Go => "go",
            Lang::Rust => "rust",
            Lang::Ruby => "ruby",
            Lang::Node => "node",
            Lang::Python => "python",
            Lang::Bun => "bun",
            Lang::Deno => "deno",
            Lang::Java => "java",
            Lang::Dotnet => "dotnet",
            Lang::Elixir => "elixir",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Lang::Go => "Go",
            Lang::Rust => "Rust",
            Lang::Ruby => "Ruby",
            Lang::Node => "Node.js",
            Lang::Python => "Python",
            Lang::Bun => "Bun",
            Lang::Deno => "Deno",
            Lang::Java => "Java",
            Lang::Dotnet => ".NET",
            Lang::Elixir => "Elixir",
        }
    }

    /// The executable whose presence marks a directory as a working install.
    pub fn probe_tool(self) -> &'static str {
        match self {
            Lang::Go => "go",
            Lang::Rust => "rustc",
            Lang::Ruby => "ruby",
            Lang::Node => "node",
            Lang::Python => "python3",
            Lang::Bun => "bun",
            Lang::Deno => "deno",
            Lang::Java => "java",
            Lang::Dotnet => "dotnet",
            Lang::Elixir => "elixir",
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

    /// The directory `GOROOT`/`JAVA_HOME` mean: the parent of `bin/`, or the
    /// install itself when the tools sit at its top (Bun, Deno, Node on Windows).
    pub fn home(&self) -> PathBuf {
        if self.bin_dir == self.dir {
            self.dir.clone()
        } else {
            self.bin_dir.parent().unwrap_or(&self.dir).to_path_buf()
        }
    }
}

/// Where the executables of an install directory live: `bin/`, except Node on
/// Windows, which keeps `node.exe` at the top, and Temurin on macOS, which
/// nests the JDK under `Contents/Home`.
fn bin_dir_of(lang: Lang, dir: &Path) -> Option<PathBuf> {
    let probe = exe_name(lang.probe_tool());
    [
        dir.join("bin"),
        dir.join("Contents/Home/bin"),
        dir.to_path_buf(),
    ]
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
    // `jdk-21.0.5+11` -> the build number is not part of the version.
    s = s.split('+').next().unwrap_or(s);
    for p in [
        "ruby-", "node-", "python-", "cpython-", "bun-", "deno-", "temurin-", "jdk-", "elixir-",
        "dotnet-", "go", "v",
    ] {
        if let Some(rest) = s.strip_prefix(p) {
            let digit = |r: &str| r.chars().next().is_some_and(|c| c.is_ascii_digit());
            // `bun-v1.1.30`, `node-v20`: a `v` after a word prefix goes next round.
            if digit(rest) || (p.ends_with('-') && rest.strip_prefix('v').is_some_and(digit)) {
                s = rest;
            }
        }
    }
    s.to_string()
}

/// Does installed `have` satisfy the pin text `want`? `1.22` matches `1.22.5`;
/// `20` matches `20.11.1`; an exact string matches itself.
pub(crate) fn matches_line(have: &str, want: &str) -> bool {
    have == want || have.strip_prefix(want).is_some_and(|r| r.starts_with('.'))
}

/// The installed version a pin asks for. `at_least` (Go's `go 1.21` line, a
/// minimum rather than a choice) accepts the newest install that is not older.
pub fn pick<'a>(installed: &'a [Installed], want: &str, at_least: bool) -> Option<&'a Installed> {
    let mut want = normalize(want);
    // Rust: `stable`, or a channel with a host triple (`1.82.0-aarch64-apple-darwin`).
    if want == "stable" || want == "lts" || want == "lts/*" || want == "latest" || want == "node" {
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
    /// `version` is a range expression (`>=3.11,<3.13`), matched against every
    /// installed version instead of read as a version.
    pub range: bool,
}

impl Pin {
    fn new(version: impl Into<String>, file: &str, at_least: bool) -> Pin {
        Pin {
            version: version.into(),
            file: file.into(),
            at_least,
            range: false,
        }
    }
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
        return Some(Pin::new(normalize(&v), crate::spec::FILE_NAME, false));
    }
    match lang {
        Lang::Go => {
            let text = std::fs::read_to_string(dir.join("go.mod")).ok()?;
            let (version, at_least) = parse_go_mod(&text)?;
            Some(Pin::new(version, "go.mod", at_least))
        }
        Lang::Rust => ["rust-toolchain.toml", "rust-toolchain"]
            .iter()
            .find_map(|f| {
                let text = std::fs::read_to_string(dir.join(f)).ok()?;
                Some(Pin::new(parse_rust_toolchain(&text)?, f, false))
            }),
        Lang::Ruby => {
            if let Some(v) = first_line(&dir.join(".ruby-version")) {
                return Some(Pin::new(normalize(&v), ".ruby-version", false));
            }
            let text = std::fs::read_to_string(dir.join("Gemfile")).ok()?;
            Some(Pin::new(parse_gemfile_ruby(&text)?, "Gemfile", false))
        }
        Lang::Node => crate::node::read_pin(dir).map(|p| {
            Pin::new(
                p.version,
                p.source.as_str(),
                p.source == crate::node::PinSource::PackageJson,
            )
        }),
        Lang::Python => read_python_pin(dir),
        Lang::Bun => {
            if let Some(v) = first_line(&dir.join(".bun-version")) {
                return Some(Pin::new(normalize(&v), ".bun-version", false));
            }
            let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
            let v = parse_package_manager(&text, "bun")?;
            Some(Pin::new(v, "package.json", false))
        }
        Lang::Deno => {
            let v = first_line(&dir.join(".dvmrc"))?;
            Some(Pin::new(normalize(&v), ".dvmrc", false))
        }
        Lang::Java => read_java_pin(dir),
        Lang::Dotnet => read_dotnet_pin(dir),
        Lang::Elixir => read_elixir_pin(dir),
    }
}

/// `global.json` (`{"sdk": {"version": "8.0.300", "rollForward": ...}}`). A
/// `rollForward` that allows a newer feature band, minor or major makes the
/// version a minimum; the default (`latestPatch`) is handled in [`pick_pin`].
/// The file may carry `//` comment lines.
pub fn read_dotnet_pin(dir: &Path) -> Option<Pin> {
    let text = std::fs::read_to_string(dir.join("global.json")).ok()?;
    let plain: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect();
    let v: serde_json::Value = serde_json::from_str(&plain.join("\n")).ok()?;
    let sdk = v.get("sdk")?;
    let ver = sdk.get("version")?.as_str()?.trim();
    if !starts_with_digit(ver) {
        return None;
    }
    let at_least = matches!(
        sdk.get("rollForward").and_then(|r| r.as_str()),
        Some("feature" | "minor" | "major" | "latestFeature" | "latestMinor" | "latestMajor")
    );
    Some(Pin::new(ver, "global.json", at_least))
}

/// An Elixir requirement (`~> 1.15`, `>= 1.14.0 and < 2.0.0`) as a constraint
/// [`crate::constraint`] reads (its Composer dialect has Elixir's `~>`).
fn elixir_range(req: &str) -> String {
    req.replace("~>", "~")
        .replace(" and ", " ")
        .replace(" or ", " || ")
}

/// The `elixir: "~> 1.15"` requirement in a `mix.exs` project.
pub fn read_elixir_pin(dir: &Path) -> Option<Pin> {
    let text = std::fs::read_to_string(dir.join("mix.exs")).ok()?;
    let mut rest = text.as_str();
    while let Some(i) = rest.find("elixir:") {
        let after = rest[i + "elixir:".len()..].trim_start();
        // `elixirc_paths:` and friends do not match: the key must end at the colon.
        if let Some(q) = after.strip_prefix('"') {
            let req = q.split('"').next()?.trim();
            if !starts_with_digit(req.trim_start_matches(['~', '>', '<', '=', ' '])) {
                return None;
            }
            if req.starts_with(|c: char| c.is_ascii_digit()) {
                return Some(Pin::new(req, "mix.exs", false));
            }
            return Some(Pin {
                version: req.to_string(),
                file: "mix.exs".into(),
                at_least: false,
                range: true,
            });
        }
        rest = after;
    }
    None
}

/// `"packageManager": "bun@1.1.30"` out of a `package.json`.
pub fn parse_package_manager(text: &str, manager: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    let pm = v.get("packageManager")?.as_str()?;
    let rest = pm.strip_prefix(manager)?.strip_prefix('@')?;
    let ver = rest.split(['+', '-']).next()?;
    ver.chars()
        .next()?
        .is_ascii_digit()
        .then(|| ver.to_string())
}

/// A PEP 440 / Poetry specifier made evaluable by [`crate::constraint`]:
/// `~=3.11` is `^3.11`, `==3.12.*` is `=3.12.*`. A string with no digit is None.
fn python_range(spec: &str) -> Option<String> {
    let s = spec.trim().replace("~=", "^").replace("==", "=");
    s.chars().any(|c| c.is_ascii_digit()).then_some(s)
}

fn starts_with_digit(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_digit())
}

/// `.python-version`, `runtime.txt`, then `pyproject.toml`
/// (`requires-python`, or Poetry's `python`).
pub fn read_python_pin(dir: &Path) -> Option<Pin> {
    if let Some(v) = first_line(&dir.join(".python-version")) {
        // pyenv allows `system` or a venv name; only a number is ours.
        let v = normalize(&v);
        if starts_with_digit(&v) {
            return Some(Pin::new(v, ".python-version", false));
        }
    }
    if let Some(v) = first_line(&dir.join("runtime.txt")) {
        // Heroku style: `python-3.11.4`.
        if v.starts_with("python-") {
            let v = normalize(&v);
            if starts_with_digit(&v) {
                return Some(Pin::new(v, "runtime.txt", false));
            }
        }
    }
    let text = std::fs::read_to_string(dir.join("pyproject.toml")).ok()?;
    let doc: toml::Value = toml::from_str(&text).ok()?;
    let spec = doc
        .get("project")
        .and_then(|p| p.get("requires-python"))
        .or_else(|| {
            doc.get("tool")
                .and_then(|t| t.get("poetry"))
                .and_then(|p| p.get("dependencies"))
                .and_then(|d| d.get("python"))
        })?
        .as_str()?;
    Some(Pin {
        version: python_range(spec)?,
        file: "pyproject.toml".into(),
        at_least: false,
        range: true,
    })
}

/// `.java-version`, `.sdkmanrc` (`java=21.0.5-tem`), a Gradle toolchain
/// (`JavaLanguageVersion.of(21)`), then Maven's `release`/`java.version`.
pub fn read_java_pin(dir: &Path) -> Option<Pin> {
    if let Some(v) = first_line(&dir.join(".java-version")) {
        let v = normalize(&v);
        if starts_with_digit(&v) {
            return Some(Pin::new(v, ".java-version", false));
        }
    }
    if let Ok(text) = std::fs::read_to_string(dir.join(".sdkmanrc")) {
        for line in text.lines() {
            if let Some(v) = line.trim().strip_prefix("java=") {
                // `21.0.5-tem`: the vendor suffix is not part of the version.
                let v = v.split('-').next().unwrap_or("").trim();
                if starts_with_digit(v) {
                    return Some(Pin::new(v, ".sdkmanrc", false));
                }
            }
        }
    }
    const GRADLE: &str = "JavaLanguageVersion.of(";
    for f in ["build.gradle.kts", "build.gradle"] {
        if let Ok(text) = std::fs::read_to_string(dir.join(f)) {
            if let Some(i) = text.find(GRADLE) {
                let n: String = text[i + GRADLE.len()..]
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if !n.is_empty() {
                    return Some(Pin::new(n, f, false));
                }
            }
        }
    }
    let pom = std::fs::read_to_string(dir.join("pom.xml")).ok()?;
    for tag in [
        "maven.compiler.release",
        "maven.compiler.target",
        "java.version",
    ] {
        let open = format!("<{tag}>");
        if let Some(i) = pom.find(&open) {
            let v: String = pom[i + open.len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            // `1.8` is Java 8.
            let v = v.strip_prefix("1.").unwrap_or(&v).to_string();
            if starts_with_digit(&v) {
                // A compiler target is a minimum: a newer JDK builds it.
                return Some(Pin::new(v, "pom.xml", true));
            }
        }
    }
    None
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
        Lang::Python => write(".python-version", format!("{v}\n")),
        Lang::Bun => write(".bun-version", format!("{v}\n")),
        Lang::Deno => write(".dvmrc", format!("{v}\n")),
        Lang::Java => write(".java-version", format!("{v}\n")),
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
        Lang::Dotnet
            if v.split('.').count() == 3
                && v.split('.').all(|p| p.chars().all(|c| c.is_ascii_digit())) =>
        {
            // An exact SDK goes in the tool's own `global.json`, keeping its other keys.
            let path = dir.join("global.json");
            let mut doc: serde_json::Value = match std::fs::read_to_string(&path) {
                Ok(t) => serde_json::from_str(&t).map_err(|e| {
                    msg(format!(
                        "{}: {e} (comments? set the version by hand)",
                        path.display()
                    ))
                })?,
                Err(_) => serde_json::json!({}),
            };
            doc["sdk"]["version"] = serde_json::Value::String(v);
            write("global.json", serde_json::to_string_pretty(&doc)? + "\n")
        }
        // Go, Elixir (`mix.exs` is Mix's file) and a partial .NET version.
        Lang::Go | Lang::Elixir | Lang::Dotnet => {
            let (path, _) = crate::spec::locate(dir)
                .unwrap_or_else(|| (dir.join(crate::spec::FILE_NAME), false));
            let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&path)
                .unwrap_or_default()
                .parse()
                .map_err(|e| msg(format!("{}: {e}", path.display())))?;
            doc[lang.as_str()] = toml_edit::value(v);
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

/// The installed version a [`Pin`] asks for: a range takes the newest install
/// that satisfies it, anything else goes through [`pick`].
pub fn pick_pin<'a>(installed: &'a [Installed], pin: &Pin) -> Option<&'a Installed> {
    use crate::constraint::{satisfies, Dialect};
    if pin.range {
        return installed.iter().find(|i| {
            let dialect = if i.lang == Lang::Elixir {
                Dialect::Composer
            } else {
                Dialect::Npm
            };
            let range = if i.lang == Lang::Elixir {
                elixir_range(&pin.version)
            } else {
                pin.version.clone()
            };
            satisfies(&i.version, &range, dialect) == Some(true)
        });
    }
    let hit = pick(installed, &pin.version, pin.at_least);
    if hit.is_none() && !pin.at_least && installed.first().is_some_and(|i| i.lang == Lang::Dotnet) {
        // global.json's default `latestPatch`: a later patch in the same
        // feature band (8.0.3xx) satisfies `8.0.300`.
        return installed
            .iter()
            .find(|i| dotnet_patch_of(&i.version, &pin.version));
    }
    hit
}

/// Is SDK `have` the pinned `want` or a later patch of its feature band?
fn dotnet_patch_of(have: &str, want: &str) -> bool {
    let band = |v: &str| {
        let n = version_key(v).0;
        (n.len() == 3).then(|| (n[0], n[1], n[2] / 100, n[2]))
    };
    match (band(have), band(want)) {
        (Some((a, b, c, h)), Some((x, y, z, w))) => (a, b, c) == (x, y, z) && h >= w,
        _ => false,
    }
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
            match pick_pin(all, &pin) {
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
                    if pin.range { "<version>" } else { pin.version.as_str() }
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

/// The nearest pin for `lang` from `cwd` up to `top` (installed or not), and
/// the directory it was read in.
pub fn nearest_pin(lang: Lang, cwd: &Path, top: Option<&Path>) -> Option<(PathBuf, Pin)> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        if let Some(p) = read_pin(lang, d) {
            return Some((d.to_path_buf(), p));
        }
        if Some(d) == top {
            return None;
        }
        dir = d.parent();
    }
    None
}

/// The project's own virtualenv: the nearest `.venv` (with a `pyvenv.cfg` and
/// an interpreter) from `cwd` up to `top`, or four levels up outside a site
/// (so a stray `.venv` in a home directory does not capture everything below it).
pub fn find_venv(cwd: &Path, top: Option<&Path>) -> Option<PathBuf> {
    let mut dir = Some(cwd);
    for _ in 0..if top.is_some() { 32 } else { 4 } {
        let d = dir?;
        let v = d.join(".venv");
        if v.join("pyvenv.cfg").is_file() && v.join("bin").join("python").exists() {
            return Some(v);
        }
        if Some(d) == top {
            return None;
        }
        dir = d.parent();
    }
    None
}

/// The Python a virtualenv was made with, from its `pyvenv.cfg`.
pub fn venv_version(venv: &Path) -> Option<String> {
    let text = std::fs::read_to_string(venv.join("pyvenv.cfg")).ok()?;
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "version" || k.trim() == "version_info")
            .then(|| v.trim().to_string())
            .filter(|v| starts_with_digit(v))
    })
}

/// What a runtime changes in a process's environment: directories for the
/// front of `PATH`, variables to set, variables to drop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvDelta {
    pub prepend: Vec<PathBuf>,
    pub set: Vec<(String, String)>,
    pub remove: Vec<String>,
}

impl EnvDelta {
    fn merge(&mut self, other: EnvDelta) {
        self.prepend.extend(other.prepend);
        for (k, v) in other.set {
            self.set.retain(|(sk, _)| *sk != k);
            self.set.push((k, v));
        }
        for k in other.remove {
            if !self.remove.contains(&k) {
                self.remove.push(k);
            }
        }
    }
}

/// The environment that makes `install` the toolchain a process sees.
///
/// * Go: `GOROOT` of that install and `GOTOOLCHAIN=local` (no silent download
///   of another toolchain). `GOPATH` stays the user's: the module cache and
///   `go install` binaries are not tied to a compiler version.
/// * Rust: its `bin` ahead of `~/.cargo/bin`, and `RUSTUP_TOOLCHAIN` dropped so
///   a leftover export cannot steer a rustup proxy to another toolchain.
///   `CARGO_HOME` stays the user's (the registry cache is shared).
/// * Ruby: a `GEM_HOME` inside the install, so `gem install` for one Ruby never
///   lands in another's; `GEM_PATH` dropped so the default gem dir stays.
/// * Python: `PYTHONHOME` dropped; the project's `.venv` is applied on top by
///   [`site_env`].
/// * Java: `JAVA_HOME`.
/// * .NET: `DOTNET_ROOT` (and the per-architecture ones dropped). Telemetry
///   opt-out (`DOTNET_CLI_TELEMETRY_OPTOUT`) is the user's to set.
/// * Elixir: the bundled Erlang/OTP `bin` and Elixir's `bin` on `PATH`,
///   `MIX_HOME` and `HEX_HOME` inside the install.
pub fn delta_for(install: &Installed) -> EnvDelta {
    let mut d = EnvDelta::default();
    d.prepend.push(install.bin_dir.clone());
    match install.lang {
        Lang::Go => {
            d.set.push((
                "GOROOT".into(),
                install.home().to_string_lossy().into_owned(),
            ));
            d.set.push(("GOTOOLCHAIN".into(), "local".into()));
        }
        Lang::Rust => d.remove.push("RUSTUP_TOOLCHAIN".into()),
        Lang::Ruby => {
            let gems = install.dir.join("gems-home");
            d.prepend.insert(0, gems.join("bin"));
            d.set
                .push(("GEM_HOME".into(), gems.to_string_lossy().into_owned()));
            d.remove.push("GEM_PATH".into());
        }
        Lang::Python => d.remove.push("PYTHONHOME".into()),
        Lang::Java => d.set.push((
            "JAVA_HOME".into(),
            install.home().to_string_lossy().into_owned(),
        )),
        Lang::Dotnet => {
            d.set.push((
                "DOTNET_ROOT".into(),
                install.home().to_string_lossy().into_owned(),
            ));
            // A leftover per-architecture root would win over DOTNET_ROOT.
            d.remove.push("DOTNET_ROOT_X64".into());
            d.remove.push("DOTNET_ROOT_ARM64".into());
        }
        Lang::Elixir => {
            // Erlang/OTP rides inside the install; Mix and Hex keep their
            // state there too, so one Elixir's archives never reach another's.
            let mix = install.dir.join("mix-home");
            d.prepend.insert(0, install.dir.join("otp/bin"));
            d.prepend.insert(0, mix.join("escripts"));
            d.set
                .push(("MIX_HOME".into(), mix.to_string_lossy().into_owned()));
            d.set.push((
                "HEX_HOME".into(),
                install.dir.join("hex-home").to_string_lossy().into_owned(),
            ));
        }
        Lang::Node | Lang::Bun | Lang::Deno => {}
    }
    d
}

fn join_path(prepend: &[PathBuf], path_now: Option<&std::ffi::OsStr>) -> Option<String> {
    let mut parts: Vec<PathBuf> = prepend.to_vec();
    if let Some(p) = path_now {
        parts.extend(std::env::split_paths(p));
    }
    std::env::join_paths(parts)
        .ok()
        .map(|j| j.to_string_lossy().into_owned())
}

/// Variables for one install (what a shim exports): `PATH` first, then the rest.
pub fn env_for(install: &Installed, path_now: Option<&std::ffi::OsStr>) -> Vec<(String, String)> {
    let d = delta_for(install);
    let mut env = Vec::new();
    if let Some(p) = join_path(&d.prepend, path_now) {
        env.push(("PATH".to_string(), p));
    }
    env.extend(d.set);
    env
}

/// Variables [`env_for`]'s install wants gone from the process.
pub fn env_remove_for(install: &Installed) -> Vec<String> {
    delta_for(install).remove
}

/// One language's outcome for a project.
#[derive(Debug, Clone)]
pub struct LangChoice {
    pub lang: Lang,
    pub install: Installed,
    pub why: Option<Why>,
}

/// Should a managed Node run instead of the user's fnm/nvm? The same rule the
/// terminal shim uses: when it satisfies the pin (no warning) or there is no
/// manager to defer to. A pin Paddock cannot satisfy goes to the manager, so
/// the daemon and the terminal never disagree.
pub fn managed_node_wins(warnings: &[String], manager_present: bool) -> bool {
    warnings.is_empty() || !manager_present
}

/// Everything a supervised process of `project` should run with.
#[derive(Debug, Clone, Default)]
pub struct SiteEnv {
    /// The full `PATH`: managed `bin` dirs first, then `base_path`.
    pub path: Option<String>,
    pub set: Vec<(String, String)>,
    pub remove: Vec<String>,
    pub chosen: Vec<LangChoice>,
    pub venv: Option<PathBuf>,
    pub warnings: Vec<String>,
}

impl SiteEnv {
    /// Apply to a command: `PATH` and the variables, then the removals.
    pub fn apply(&self, cmd: &mut std::process::Command) {
        if let Some(p) = &self.path {
            cmd.env("PATH", p);
        }
        cmd.envs(self.set.iter().map(|(k, v)| (k, v)));
        for k in &self.remove {
            cmd.env_remove(k);
        }
    }
}

/// The environment for a process that runs in `cwd` (a site root, or a folder
/// under it): every language with an install resolves its own version, and all
/// of their `bin` directories lead `PATH` together, ahead of `base_path`. Two
/// sites pinned to different versions therefore get different toolchains, side
/// by side. The terminal shims and the daemon's supervised processes both come
/// through here (the shims one language at a time, via [`delta_for`]).
pub fn site_env(
    home: Option<&str>,
    cwd: &Path,
    top: Option<&Path>,
    base_path: Option<&std::ffi::OsStr>,
) -> SiteEnv {
    site_env_with(
        cwd,
        top,
        base_path,
        crate::node::detect_manager().is_some(),
        &|lang| installed(home, lang),
        &|lang| default_of(home, lang),
    )
}

/// [`site_env`] with the installed list and defaults supplied (tests, shims).
pub fn site_env_with(
    cwd: &Path,
    top: Option<&Path>,
    base_path: Option<&std::ffi::OsStr>,
    node_manager: bool,
    managed: &dyn Fn(Lang) -> Vec<Installed>,
    defaults: &dyn Fn(Lang) -> Option<String>,
) -> SiteEnv {
    let mut out = SiteEnv::default();
    let mut delta = EnvDelta::default();
    // The project's own venv leads: `python`, `pip` and anything it installed.
    if let Some(venv) = find_venv(cwd, top) {
        delta.prepend.push(venv.join("bin"));
        delta
            .set
            .push(("VIRTUAL_ENV".into(), venv.to_string_lossy().into_owned()));
        delta.remove.push("PYTHONHOME".into());
        out.venv = Some(venv);
    }
    for lang in Lang::ALL {
        let all = managed(lang);
        if all.is_empty() {
            continue;
        }
        let r = resolve(lang, cwd, top, &all, defaults(lang).as_deref());
        // A Node pin Paddock cannot satisfy stays with the user's fnm/nvm.
        let defer = lang == Lang::Node && !managed_node_wins(&r.warnings, node_manager);
        out.warnings.extend(r.warnings);
        if defer {
            continue;
        }
        if let Some(i) = r.install {
            delta.merge(delta_for(&i));
            out.chosen.push(LangChoice {
                lang,
                install: i,
                why: r.why,
            });
        }
    }
    if !delta.prepend.is_empty() {
        out.path = join_path(&delta.prepend, base_path);
    }
    out.set = delta.set;
    out.remove = delta.remove;
    out
}

/// One language's answer for a directory: what it resolves to and why, what
/// is installed to choose from. The shape `paddock runtime which --json` prints
/// and the app's per-site Runtimes section reads.
#[derive(Debug, Clone, Serialize)]
pub struct LangReport {
    pub lang: &'static str,
    pub label: &'static str,
    /// Marker files or a pin say the project uses this language.
    pub detected: bool,
    /// The resolved install, if any.
    pub version: Option<String>,
    pub dir: Option<PathBuf>,
    /// `pin`, `default`, or `none`.
    pub why: &'static str,
    /// The pin file (`.python-version`, `go.mod`...) and what it says.
    pub file: Option<String>,
    pub pin: Option<String>,
    pub at_least: bool,
    pub range: bool,
    /// Installed versions, newest first, and Paddock's default.
    pub installed: Vec<String>,
    pub default: Option<String>,
    /// The project's own virtualenv (Python), which `python` uses when present.
    pub venv: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// Resolve `lang` for `dir` (a site root or a folder in it).
pub fn report_with(
    lang: Lang,
    dir: &Path,
    top: Option<&Path>,
    all: &[Installed],
    default: Option<&str>,
) -> LangReport {
    let r = resolve(lang, dir, top, all, default);
    let nearest = nearest_pin(lang, dir, top).map(|(_, p)| p);
    let detected = nearest.is_some() || detect_langs(top.unwrap_or(dir)).contains(&lang);
    let why = match (&r.why, r.install.is_some()) {
        (Some(Why::Pin(_)), _) => "pin",
        (_, true) => "default",
        _ => "none",
    };
    let (file, pin, at_least, range) = match nearest {
        Some(p) => (Some(p.file), Some(p.version), p.at_least, p.range),
        None => (None, None, false, false),
    };
    LangReport {
        lang: lang.as_str(),
        label: lang.label(),
        detected,
        version: r.install.as_ref().map(|i| i.version.clone()),
        dir: r.install.as_ref().map(|i| i.dir.clone()),
        why,
        file,
        pin,
        at_least,
        range,
        installed: all.iter().map(|i| i.version.clone()).collect(),
        default: default.map(str::to_string),
        venv: if lang == Lang::Python {
            find_venv(dir, top)
        } else {
            None
        },
        warnings: r.warnings,
    }
}

pub fn report(home: Option<&str>, lang: Lang, dir: &Path, top: Option<&Path>) -> LangReport {
    report_with(
        lang,
        dir,
        top,
        &installed(home, lang),
        default_of(home, lang).as_deref(),
    )
}

/// `bin` directories of the runtimes `project` resolves to (see [`site_env`]).
pub fn project_bin_dirs(home: Option<&str>, project: &Path) -> Vec<PathBuf> {
    site_env(home, project, Some(project), None)
        .chosen
        .into_iter()
        .map(|c| c.install.bin_dir)
        .collect()
}

/// A `.csproj`, `.fsproj`, `.vbproj` or solution file in `dir`.
pub(crate) fn has_dotnet_project(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            e.path().extension().is_some_and(|x| {
                ["csproj", "fsproj", "vbproj", "sln", "slnx"]
                    .iter()
                    .any(|k| x == *k)
            })
        })
    })
}

/// Languages a project directory looks like it uses, from marker files. A
/// project can use several (a Rails app with a Node toolchain and a Python
/// script). Pins found by [`read_pin`] count too.
pub fn detect_langs(dir: &Path) -> Vec<Lang> {
    let has = |f: &str| dir.join(f).exists();
    Lang::ALL
        .into_iter()
        .filter(|lang| {
            let markers: &[&str] = match lang {
                Lang::Go => &["go.mod", "go.work"],
                Lang::Rust => &["Cargo.toml", "rust-toolchain.toml", "rust-toolchain"],
                Lang::Ruby => &["Gemfile", ".ruby-version"],
                Lang::Node => &["package.json", ".nvmrc", ".node-version"],
                Lang::Python => &[
                    "pyproject.toml",
                    "requirements.txt",
                    "Pipfile",
                    "manage.py",
                    ".python-version",
                    "runtime.txt",
                ],
                Lang::Bun => &["bun.lockb", "bun.lock", "bunfig.toml", ".bun-version"],
                Lang::Deno => &["deno.json", "deno.jsonc", "deno.lock", ".dvmrc"],
                Lang::Java => &[
                    "pom.xml",
                    "build.gradle",
                    "build.gradle.kts",
                    ".java-version",
                    ".sdkmanrc",
                ],
                Lang::Dotnet => &["global.json"],
                Lang::Elixir => &["mix.exs", "mix.lock"],
            };
            markers.iter().any(|m| has(m))
                || (*lang == Lang::Dotnet && has_dotnet_project(dir))
                || read_pin(*lang, dir).is_some()
        })
        .collect()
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
    /// A zip of one tool: unpack (dropping `strip` leading components) into
    /// `<install>/bin` (Bun has a top directory, Deno has none).
    SingleBinary { strip: u32 },
    /// .NET SDK: a tarball with no top directory (`dotnet`, `sdk/`, `shared/`)
    /// that *is* the install.
    Dotnet,
    /// Elixir's precompiled zip (no top directory) plus an Erlang/OTP tarball
    /// ([`Plan::extra`]) unpacked into its `otp/`.
    Elixir,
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
    /// Published sha512, lowercase hex, when that is all the vendor publishes
    /// (.NET). It is checked instead of `sha256`, which is then empty.
    pub sha512: Option<String>,
    /// A second archive installed beside the first (Elixir's Erlang/OTP).
    pub extra: Option<Extra>,
}

/// A second download of a [`Plan`], unpacked into `<install>/<dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub url: String,
    pub sha256: String,
    pub dir: &'static str,
    /// The version of what it is (`27.3.4.9`), for the progress line.
    pub version: String,
}

impl Plan {
    /// `(algorithm, hex)` of the checksum this plan is verified against.
    pub fn digest(&self) -> (&'static str, &str) {
        match &self.sha512 {
            Some(h) => ("sha512", h),
            None => ("sha256", &self.sha256),
        }
    }
}

pub(crate) fn hex64(s: &str) -> Option<String> {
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
        sha512: None,
        extra: None,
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
    let v: toml::Value =
        toml::from_str(manifest).map_err(|e| msg(format!("bad Rust manifest: {e}")))?;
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
        sha512: None,
        extra: None,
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
        sha512: None,
        extra: None,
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
        sha512: None,
        extra: None,
    })
}

/// A `%2e`, `%2f` or `%5c` hides a dot, slash or backslash from the checks in
/// [`allowed_host`] while the server still reads it. (`%2B` for `+` is normal.)
fn has_dangerous_escape(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    ["%2e", "%2f", "%5c", "%00"].iter().any(|e| l.contains(e))
}

/// Where a download may come from, per language: HTTPS, the vendor's own host
/// and, for GitHub (where anyone can publish), the vendor's own repository. A
/// listing is not trusted to point somewhere else.
pub fn allowed_host(lang: Lang, url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    // No userinfo, port, query, fragment, backslash, dot-dot or whitespace.
    if rest.contains(['@', '\\', '?', '#', ' ', '\t', '\n'])
        || rest.contains("..")
        || rest.contains("/./")
        || has_dangerous_escape(rest)
    {
        return false;
    }
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    if host.contains(':') {
        return false;
    }
    let path = format!("/{path}");
    let table: &[(&str, &str)] = match lang {
        Lang::Go => &[("go.dev", "/dl/"), ("dl.google.com", "/go/")],
        Lang::Rust => &[("static.rust-lang.org", "/dist/")],
        Lang::Node => &[("nodejs.org", "/dist/")],
        Lang::Ruby => &[("cache.ruby-lang.org", "/pub/ruby/")],
        Lang::Python => &[(
            "github.com",
            "/astral-sh/python-build-standalone/releases/download/",
        )],
        Lang::Bun => &[("github.com", "/oven-sh/bun/releases/download/")],
        Lang::Deno => &[("github.com", "/denoland/deno/releases/download/")],
        Lang::Java => &[],
        // Microsoft's own CDN (its release metadata also names the older
        // dotnetcli blob host), the SDK and metadata paths only.
        Lang::Dotnet => &[
            ("builds.dotnet.microsoft.com", "/dotnet/"),
            ("dotnetcli.blob.core.windows.net", "/dotnet/"),
        ],
        Lang::Elixir => &[
            ("github.com", "/elixir-lang/elixir/releases/download/"),
            ("github.com", "/erlef/otp_builds/releases/download/"),
        ],
    };
    if lang == Lang::Java {
        // `/adoptium/temurin21-binaries/releases/download/...`
        return host == "github.com"
            && path
                .strip_prefix("/adoptium/temurin")
                .and_then(|r| r.split_once("-binaries/releases/download/"))
                .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
    }
    table.iter().any(|(h, p)| host == *h && path.starts_with(p))
}

/// Hosts a download may be *redirected* to (GitHub serves release assets from
/// its own CDN). Every hop is still HTTPS, and the archive is hash-checked.
pub fn redirect_host_ok(host: &str) -> bool {
    [
        "go.dev",
        "dl.google.com",
        "static.rust-lang.org",
        "nodejs.org",
        "cache.ruby-lang.org",
        "github.com",
        "objects.githubusercontent.com",
        "release-assets.githubusercontent.com",
        "raw.githubusercontent.com",
        "api.github.com",
        "api.adoptium.net",
        "builds.dotnet.microsoft.com",
        "dotnetcli.blob.core.windows.net",
    ]
    .contains(&host)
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
            let channel = if v.is_empty() || v == "stable" {
                "stable".to_string()
            } else {
                v
            };
            rust_plan(&fetcher.text(&rust_manifest_url(&channel))?, platform)?
        }
        Lang::Node => {
            let exact = node_resolve(&fetcher.text(NODE_INDEX_URL)?, version)?;
            node_plan(&fetcher.text(&node_shasums_url(&exact))?, &exact, platform)?
        }
        Lang::Ruby => ruby_plan(&fetcher.text(RUBY_INDEX_URL)?, version)?,
        Lang::Python => {
            use crate::runtimes_plans as p;
            let tag = p::python_tag(&fetcher.text(p::PYTHON_LATEST_URL)?)?;
            python_plan_for(
                &fetcher.text(&p::python_sums_url(&tag))?,
                &tag,
                version,
                platform,
            )?
        }
        Lang::Bun => {
            use crate::runtimes_plans as p;
            let exact = p::bun_resolve(&fetcher.text(p::BUN_LIST_URL)?, version)?;
            p::bun_plan(&fetcher.text(&p::bun_sums_url(&exact))?, &exact, platform)?
        }
        Lang::Deno => {
            use crate::runtimes_plans as p;
            let exact = p::deno_resolve(&fetcher.text(p::DENO_LIST_URL)?, version)?;
            let file = p::deno_file(&exact, platform)?;
            p::deno_plan(
                &fetcher.text(&p::deno_sum_url(&exact, &file))?,
                &exact,
                platform,
            )?
        }
        Lang::Java => {
            use crate::runtimes_plans as p;
            let major = p::java_major(version)?;
            p::java_plan(
                &fetcher.text(&p::java_assets_url(major, platform)?)?,
                version,
            )?
        }
        Lang::Dotnet => crate::runtimes_plans::dotnet_plan_for(version, platform, fetcher)?,
        Lang::Elixir => crate::runtimes_plans::elixir_plan_for(version, platform, fetcher)?,
    };
    let extra_url = plan.extra.iter().map(|e| e.url.as_str());
    for url in std::iter::once(plan.url.as_str()).chain(extra_url) {
        if !allowed_host(lang, url) {
            return Err(msg(format!(
                "refusing to download {url}: only HTTPS from the vendor's own host is allowed"
            )));
        }
    }
    if !valid_version(&plan.version) {
        return Err(msg("the vendor listing gave an odd version string"));
    }
    Ok(plan)
}

fn python_plan_for(sums: &str, tag: &str, version: &str, platform: Platform) -> Result<Plan> {
    crate::runtimes_plans::python_plan(sums, tag, version, platform)
}

/// Versions the vendor offers, newest first (at most `limit`).
pub fn available(lang: Lang, fetcher: &dyn Fetcher, limit: usize) -> Result<Vec<String>> {
    let mut v = match lang {
        Lang::Go => go_versions(&fetcher.text(GO_LIST_URL)?)?,
        Lang::Node => node_versions(&fetcher.text(NODE_INDEX_URL)?)?,
        Lang::Ruby => ruby_versions(&fetcher.text(RUBY_INDEX_URL)?),
        Lang::Python => {
            use crate::runtimes_plans as p;
            let tag = p::python_tag(&fetcher.text(p::PYTHON_LATEST_URL)?)?;
            p::python_versions(
                &fetcher.text(&p::python_sums_url(&tag))?,
                &tag,
                Platform::current(),
            )
        }
        Lang::Bun => crate::runtimes_plans::gh_versions(
            &fetcher.text(crate::runtimes_plans::BUN_LIST_URL)?,
            "bun-v",
        )?,
        Lang::Deno => crate::runtimes_plans::gh_versions(
            &fetcher.text(crate::runtimes_plans::DENO_LIST_URL)?,
            "v",
        )?,
        Lang::Java => crate::runtimes_plans::java_versions(
            &fetcher.text(crate::runtimes_plans::ADOPTIUM_RELEASES_URL)?,
        )?,
        Lang::Dotnet => crate::runtimes_plans::dotnet_versions(
            &fetcher.text(crate::runtimes_plans::DOTNET_INDEX_URL)?,
        )?,
        Lang::Elixir => crate::runtimes_plans::gh_versions(
            &fetcher.text(crate::runtimes_plans::ELIXIR_LIST_URL)?,
            "v",
        )?,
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

/// Unpack `archive` into `dest`, dropping `strip` leading path components.
/// Tarballs go through the system `tar`; a `.zip` through `unzip` (bsdtar reads
/// zips on macOS and Windows, GNU tar on Linux does not).
fn extract(archive: &Path, dest: &Path, strip: u32) -> Result<()> {
    std::fs::create_dir_all(dest).map_err(|e| CoreError::io(dest, e))?;
    let zip = archive.extension().is_some_and(|e| e == "zip");
    if zip && !cfg!(windows) {
        run(
            std::process::Command::new("unzip")
                .arg("-q")
                .arg("-o")
                .arg(archive)
                .arg("-d")
                .arg(dest),
            "unzip",
        )?;
        return hoist(dest, strip);
    }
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

/// Move the contents of the single top directory of `dest` up into it, `strip`
/// times (what `tar --strip-components` does for a zip).
fn hoist(dest: &Path, strip: u32) -> Result<()> {
    for _ in 0..strip {
        let entries: Vec<_> = std::fs::read_dir(dest)
            .map_err(|e| CoreError::io(dest, e))?
            .flatten()
            .collect();
        let [only] = entries.as_slice() else {
            return Err(msg("the archive has no single top directory"));
        };
        let top = only.path();
        if !top.is_dir() {
            return Err(msg("the archive has no single top directory"));
        }
        let tmp = dest.join(".hoist");
        std::fs::rename(&top, &tmp).map_err(|e| CoreError::io(&top, e))?;
        for e in std::fs::read_dir(&tmp)
            .map_err(|e| CoreError::io(&tmp, e))?
            .flatten()
        {
            let to = dest.join(e.file_name());
            std::fs::rename(e.path(), &to).map_err(|er| CoreError::io(&to, er))?;
        }
        std::fs::remove_dir_all(&tmp).map_err(|e| CoreError::io(&tmp, e))?;
    }
    Ok(())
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
    for url in std::iter::once(&plan.url).chain(plan.extra.iter().map(|e| &e.url)) {
        if !allowed_host(plan.lang, url) {
            return Err(msg(format!("refusing to download {url}")));
        }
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
    #[cfg(unix)]
    {
        // A private working directory: nobody else reads a half-unpacked tree.
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&stage, std::fs::Permissions::from_mode(0o700));
    }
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

/// sha512, hex, of a file (for vendors that publish nothing weaker or other,
/// .NET). Streams, so a gigabyte archive is not read into memory.
pub fn sha512_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| CoreError::io(path, e))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA512);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| CoreError::io(path, e))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Hash `archive` with `algo` (`sha256` or `sha512`) and compare to the vendor's.
fn verify_digest(archive: &Path, algo: &str, want: &str, name: &str) -> Result<()> {
    let got = if algo == "sha512" {
        sha512_file(archive)?
    } else {
        crate::snapshot::sha256_file(archive).map_err(msg)?
    };
    if got != want {
        return Err(msg(format!(
            "checksum mismatch for {name} ({algo}): expected {want}, got {got}. Nothing was installed."
        )));
    }
    Ok(())
}

fn install_into(plan: &Plan, stage: &Path, final_dir: &Path, opts: &InstallOpts) -> Result<()> {
    let say = opts.progress;
    // Ruby through ruby-build: it downloads and verifies by itself.
    if plan.kind == Kind::RubySource {
        if let Some(rb) = &opts.ruby_build {
            say(&format!("Building Ruby {} with ruby-build", plan.version));
            let mut cmd = std::process::Command::new(rb);
            cmd.arg(&plan.version).arg(final_dir);
            clean_ruby_env(&mut cmd);
            let mine = std::env::var("RUBY_CONFIGURE_OPTS").unwrap_or_default();
            if let Some(opts) = with_openssl(&mine, homebrew_openssl()) {
                cmd.env("RUBY_CONFIGURE_OPTS", opts);
            }
            return run(&mut cmd, "ruby-build");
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
    let (algo, want) = plan.digest();
    say(&format!("Verifying {algo}"));
    verify_digest(&archive, algo, want, name)?;
    // Everything is downloaded and checked before anything is unpacked.
    let otp = match &plan.extra {
        Some(x) => {
            let name = x
                .url
                .rsplit('/')
                .next()
                .filter(|n| !n.is_empty() && !n.contains(['\\', ':']))
                .unwrap_or("extra");
            let path = stage.join(format!("extra-{name}"));
            say(&format!("Downloading Erlang/OTP {}: {}", x.version, x.url));
            opts.fetcher.file(&x.url, &path)?;
            say("Verifying sha256");
            verify_digest(&path, "sha256", &x.sha256, name)?;
            Some((path, x.dir))
        }
        None => None,
    };
    let unpacked = stage.join("unpacked");
    say("Unpacking");
    match plan.kind {
        Kind::SingleBinary { strip } => extract(&archive, &unpacked.join("bin"), strip)?,
        Kind::Dotnet | Kind::Elixir => extract(&archive, &unpacked, 0)?,
        _ => extract(&archive, &unpacked, 1)?,
    }
    if let Some((path, dir)) = otp {
        extract(&path, &unpacked.join(dir), 0)?;
    }
    match plan.kind {
        Kind::Dotnet | Kind::Elixir => {
            std::fs::rename(&unpacked, final_dir).map_err(|e| CoreError::io(final_dir, e))
        }
        Kind::SingleBinary { .. } => {
            std::fs::rename(&unpacked, final_dir).map_err(|e| CoreError::io(final_dir, e))
        }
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
            let step = |program: &str, args: &[&str], what: &str| {
                let mut cmd = std::process::Command::new(program);
                cmd.args(args).current_dir(&unpacked);
                clean_ruby_env(&mut cmd);
                run(&mut cmd, what)
            };
            let prefix = format!("--prefix={}", final_dir.display());
            let ssl = with_openssl("", homebrew_openssl());
            let mut args = vec![prefix.as_str(), "--disable-install-doc"];
            args.extend(ssl.as_deref());
            step("./configure", &args, "./configure")?;
            say("Compiling");
            step("make", &["-j4"], "make")?;
            step("make", &["install"], "make install")
        }
    }
}

/// Another Ruby's gem variables (rvm, rbenv) must not steer the build, or the
/// new Ruby installs its gems into that one's.
fn clean_ruby_env(cmd: &mut std::process::Command) {
    for k in ["GEM_HOME", "GEM_PATH", "RUBYOPT", "RUBYLIB"] {
        cmd.env_remove(k);
    }
}

/// The OpenSSL of the Homebrew that matches this machine's architecture. Left
/// to itself a build can find an Intel Homebrew's headers in `/usr/local` on
/// Apple silicon, then fail to link against them.
fn homebrew_openssl() -> Option<PathBuf> {
    let prefix = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "/opt/homebrew",
        ("macos", _) => "/usr/local",
        _ => return None,
    };
    let dir = Path::new(prefix).join("opt/openssl@3");
    dir.join("include/openssl/ssl.h").is_file().then_some(dir)
}

/// `opts` plus `--with-openssl-dir`, unless it already names one.
fn with_openssl(opts: &str, dir: Option<PathBuf>) -> Option<String> {
    let dir = dir.filter(|_| !opts.contains("--with-openssl-dir"))?;
    let flag = format!("--with-openssl-dir={}", dir.display());
    Some(format!("{opts} {flag}").trim_start().to_string())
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

    #[test]
    fn ruby_builds_name_their_openssl_unless_the_user_did() {
        let dir = || Some(PathBuf::from("/opt/homebrew/opt/openssl@3"));
        let flag = "--with-openssl-dir=/opt/homebrew/opt/openssl@3";
        assert_eq!(with_openssl("", dir()).as_deref(), Some(flag));
        assert_eq!(
            with_openssl("--enable-yjit", dir()),
            Some(format!("--enable-yjit {flag}"))
        );
        assert_eq!(with_openssl("--with-openssl-dir=/mine", dir()), None);
        assert_eq!(with_openssl("", None), None);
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
        assert_eq!(
            (p.version.as_str(), p.file.as_str()),
            ("1.20.1", "paddock.toml")
        );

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
        std::fs::write(
            site.join("go.mod"),
            "module s\ngo 1.21\ntoolchain go1.21.9\n",
        )
        .unwrap();
        let r = resolve(Lang::Go, &deep, Some(&site), &all, Some("1.23.4"));
        assert_eq!(r.install.unwrap().version, "1.21.9");
        assert!(matches!(r.why, Some(Why::Pin(_))));
        // Pin not installed: warn, fall to the default.
        std::fs::write(
            site.join("go.mod"),
            "module s\ngo 1.19\ntoolchain go1.19.2\n",
        )
        .unwrap();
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
        assert!(
            go_plan(&json, "1.22", DARWIN).is_err(),
            "no archive for host"
        );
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
        let sums = format!(
            "{SHA_A}  node-v22.11.0-darwin-arm64.tar.gz\nbad  node-v22.11.0-linux-x64.tar.gz\n"
        );
        let p = node_plan(&sums, "22.11.0", DARWIN).unwrap();
        assert_eq!(
            p.url,
            "https://nodejs.org/dist/v22.11.0/node-v22.11.0-darwin-arm64.tar.gz"
        );
        assert!(node_plan(
            &sums,
            "22.11.0",
            Platform {
                os: "linux",
                arch: "x86_64"
            }
        )
        .is_err());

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
            sha512: None,
            extra: None,
        };
        let inst = install(h(&home), &plan, &opts).unwrap();
        assert_eq!(inst.version, "1.23.4");
        assert!(inst.tool("go").is_file());
        assert!(
            install(h(&home), &plan, &opts).is_err(),
            "already installed"
        );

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
            sha512: None,
            extra: None,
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
            sha512: None,
            extra: None,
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

    // ---- Python, Bun, Deno, Java -----------------------------------------------

    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const LINUX: Platform = Platform {
        os: "linux",
        arch: "x86_64",
    };

    #[test]
    fn python_pins_from_every_file() {
        let d = scratch("pypins");
        std::fs::write(d.join(".python-version"), "3.12.4\n").unwrap();
        let p = read_pin(Lang::Python, &d).unwrap();
        assert_eq!(
            (p.version.as_str(), p.file.as_str(), p.range),
            ("3.12.4", ".python-version", false)
        );
        // pyenv's `system` and venv names are not a version.
        std::fs::write(d.join(".python-version"), "system\n").unwrap();
        assert!(read_pin(Lang::Python, &d).is_none());
        std::fs::remove_file(d.join(".python-version")).unwrap();
        std::fs::write(d.join("runtime.txt"), "python-3.11.9\n").unwrap();
        assert_eq!(read_pin(Lang::Python, &d).unwrap().version, "3.11.9");
        std::fs::remove_file(d.join("runtime.txt")).unwrap();
        for (body, want) in [
            (
                "[project]\nname = \"x\"\nrequires-python = \">=3.11,<3.13\"\n",
                ">=3.11,<3.13",
            ),
            ("[project]\nrequires-python = \"~=3.10\"\n", "^3.10"),
            ("[tool.poetry.dependencies]\npython = \"^3.12\"\n", "^3.12"),
        ] {
            std::fs::write(d.join("pyproject.toml"), body).unwrap();
            let p = read_pin(Lang::Python, &d).unwrap();
            assert_eq!(
                (p.version.as_str(), p.range, p.file.as_str()),
                (want, true, "pyproject.toml"),
                "{body}"
            );
        }
        // `.python-version` beats pyproject.
        std::fs::write(d.join(".python-version"), "3.13\n").unwrap();
        assert_eq!(read_pin(Lang::Python, &d).unwrap().version, "3.13");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_python_range_picks_the_newest_install_that_satisfies_it() {
        let h = scratch("pyrange");
        for v in ["3.10.14", "3.12.7", "3.13.1"] {
            fake_install(&h, Lang::Python, v);
        }
        // fake_install writes `python3` (the probe) already.
        let all = installed(h.to_str(), Lang::Python);
        let pin = |v: &str| Pin {
            version: v.into(),
            file: "pyproject.toml".into(),
            at_least: false,
            range: true,
        };
        assert_eq!(
            pick_pin(&all, &pin(">=3.11,<3.13")).unwrap().version,
            "3.12.7"
        );
        assert_eq!(pick_pin(&all, &pin("^3.10")).unwrap().version, "3.13.1");
        assert!(pick_pin(&all, &pin(">=3.14")).is_none());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn java_bun_deno_pins() {
        let d = scratch("javapins");
        std::fs::write(d.join(".sdkmanrc"), "# c\njava=21.0.5-tem\n").unwrap();
        let p = read_pin(Lang::Java, &d).unwrap();
        assert_eq!(
            (p.version.as_str(), p.file.as_str(), p.at_least),
            ("21.0.5", ".sdkmanrc", false)
        );
        std::fs::write(d.join(".java-version"), "17\n").unwrap();
        assert_eq!(read_pin(Lang::Java, &d).unwrap().file, ".java-version");
        std::fs::remove_file(d.join(".java-version")).unwrap();
        std::fs::remove_file(d.join(".sdkmanrc")).unwrap();
        std::fs::write(
            d.join("build.gradle.kts"),
            "java { toolchain { languageVersion.set(JavaLanguageVersion.of(21)) } }\n",
        )
        .unwrap();
        assert_eq!(read_pin(Lang::Java, &d).unwrap().version, "21");
        std::fs::remove_file(d.join("build.gradle.kts")).unwrap();
        std::fs::write(
            d.join("pom.xml"),
            "<properties><maven.compiler.release>17</maven.compiler.release></properties>",
        )
        .unwrap();
        let p = read_pin(Lang::Java, &d).unwrap();
        assert_eq!(
            (p.version.as_str(), p.at_least, p.file.as_str()),
            ("17", true, "pom.xml")
        );
        std::fs::write(d.join("pom.xml"), "<java.version>1.8</java.version>").unwrap();
        assert_eq!(read_pin(Lang::Java, &d).unwrap().version, "8");

        std::fs::write(d.join(".bun-version"), "bun-v1.1.30\n").unwrap();
        assert_eq!(read_pin(Lang::Bun, &d).unwrap().version, "1.1.30");
        std::fs::remove_file(d.join(".bun-version")).unwrap();
        std::fs::write(d.join("package.json"), r#"{"packageManager":"bun@1.2.0"}"#).unwrap();
        assert_eq!(read_pin(Lang::Bun, &d).unwrap().version, "1.2.0");
        std::fs::write(d.join("package.json"), r#"{"packageManager":"pnpm@9.1.0"}"#).unwrap();
        assert!(read_pin(Lang::Bun, &d).is_none());
        std::fs::write(d.join(".dvmrc"), "v2.1.4\n").unwrap();
        assert_eq!(read_pin(Lang::Deno, &d).unwrap().version, "2.1.4");
        // Writers round-trip through the readers.
        for (lang, v, file) in [
            (Lang::Python, "3.12.7", ".python-version"),
            (Lang::Bun, "1.2.0", ".bun-version"),
            (Lang::Deno, "2.1.4", ".dvmrc"),
            (Lang::Java, "21.0.5", ".java-version"),
        ] {
            let w = scratch(&format!("wp-{}", lang.as_str()));
            assert_eq!(write_pin(lang, &w, v).unwrap(), w.join(file));
            assert_eq!(read_pin(lang, &w).unwrap().version, v);
            let _ = std::fs::remove_dir_all(&w);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lang_parse_and_marker_detection() {
        for (s, l) in [
            ("python3", Lang::Python),
            ("Java", Lang::Java),
            ("bun", Lang::Bun),
            ("deno", Lang::Deno),
            ("golang", Lang::Go),
        ] {
            assert_eq!(Lang::parse(s), Some(l));
        }
        assert_eq!(Lang::parse("elixir"), Some(Lang::Elixir));
        assert_eq!(Lang::ALL.len(), 10);
        let d = scratch("detect");
        std::fs::write(d.join("pyproject.toml"), "[project]\nname='x'\n").unwrap();
        std::fs::write(d.join("package.json"), "{}").unwrap();
        std::fs::write(d.join("pom.xml"), "<project/>").unwrap();
        assert_eq!(detect_langs(&d), [Lang::Node, Lang::Python, Lang::Java]);
        let _ = std::fs::remove_dir_all(&d);
    }

    const PY_SUMS: &str = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  cpython-3.12.16+20261201-aarch64-apple-darwin-install_only.tar.gz
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  cpython-3.12.16+20261201-aarch64-apple-darwin-install_only_stripped.tar.gz
cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc  cpython-3.13.18+20261201-aarch64-apple-darwin-freethreaded-install_only.tar.gz
dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd  cpython-3.13.18+20261201-aarch64-apple-darwin-install_only.tar.gz
eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee  cpython-3.11.18+20261201-aarch64-apple-darwin-debug-full.tar.zst
ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff  cpython-3.11.18+20261201-aarch64-apple-darwin-install_only.tar.gz
1111111111111111111111111111111111111111111111111111111111111111  cpython-3.12.16+20261201-x86_64-unknown-linux-gnu-install_only.tar.gz
not-a-hash  cpython-3.10.1+20261201-aarch64-apple-darwin-install_only.tar.gz
";

    #[test]
    fn python_listing_to_plan() {
        use crate::runtimes_plans as p;
        assert_eq!(
            p::python_tag(r#"{"version":1,"tag":"20261201"}"#).unwrap(),
            "20261201"
        );
        assert!(p::python_tag(r#"{"tag":"../../x"}"#).is_err());
        assert_eq!(
            p::python_versions(PY_SUMS, "20261201", DARWIN),
            ["3.13.18", "3.12.16", "3.11.18"]
        );
        let plan = p::python_plan(PY_SUMS, "20261201", "3.12", DARWIN).unwrap();
        assert_eq!(plan.version, "3.12.16");
        assert_eq!(
            plan.sha256, SHA_A,
            "the plain install_only build, not stripped"
        );
        assert_eq!(
            plan.url,
            "https://github.com/astral-sh/python-build-standalone/releases/download/20261201/cpython-3.12.16%2B20261201-aarch64-apple-darwin-install_only.tar.gz"
        );
        assert!(allowed_host(Lang::Python, &plan.url));
        assert_eq!(
            p::python_plan(PY_SUMS, "20261201", "latest", DARWIN)
                .unwrap()
                .version,
            "3.13.18"
        );
        assert_eq!(
            p::python_plan(PY_SUMS, "20261201", "3.12", LINUX)
                .unwrap()
                .sha256,
            "1".repeat(64)
        );
        assert!(p::python_plan(PY_SUMS, "20261201", "3.9", DARWIN).is_err());
        assert!(
            p::python_plan(PY_SUMS, "20261201", "3.10", DARWIN).is_err(),
            "bad hash line"
        );
        assert!(p::python_plan(
            PY_SUMS,
            "20261201",
            "3.12",
            Platform {
                os: "windows",
                arch: "x86_64"
            }
        )
        .is_err());
    }

    #[test]
    fn bun_and_deno_listings_to_plans() {
        use crate::runtimes_plans as p;
        let gh = r#"[{"tag_name":"canary","prerelease":true},{"tag_name":"bun-v1.4.5","prerelease":false},{"tag_name":"bun-v1.4.4","prerelease":false},{"tag_name":"bun-v1.5.0-rc1","prerelease":true},{"tag_name":"bun-v1.3.0","draft":true}]"#;
        assert_eq!(p::gh_versions(gh, "bun-v").unwrap(), ["1.4.5", "1.4.4"]);
        assert_eq!(p::bun_resolve(gh, "1.4").unwrap(), "1.4.5");
        assert_eq!(p::bun_resolve(gh, "latest").unwrap(), "1.4.5");
        assert!(p::bun_resolve(gh, "1.3").is_err(), "a draft is not offered");
        let sums =
            format!("{SHA_A}  bun-darwin-aarch64.zip\n{SHA_B}  bun-darwin-aarch64-profile.zip\n");
        let plan = p::bun_plan(&sums, "1.4.5", DARWIN).unwrap();
        assert_eq!(
            plan.url,
            "https://github.com/oven-sh/bun/releases/download/bun-v1.4.5/bun-darwin-aarch64.zip"
        );
        assert_eq!(
            (plan.sha256.as_str(), plan.kind),
            (SHA_A, Kind::SingleBinary { strip: 1 })
        );
        assert!(allowed_host(Lang::Bun, &plan.url));
        assert!(p::bun_plan(&sums, "1.4.5", LINUX).is_err(), "no linux line");

        let deno = r#"[{"tag_name":"v2.9.8"},{"tag_name":"v2.9.7"},{"tag_name":"v3.0.0-rc.1","prerelease":true}]"#;
        assert_eq!(p::deno_resolve(deno, "2.9").unwrap(), "2.9.8");
        let file = p::deno_file("2.9.8", DARWIN).unwrap();
        assert_eq!(file, "deno-aarch64-apple-darwin.zip");
        let plan = p::deno_plan(&format!("{SHA_B}  {file}\n"), "2.9.8", DARWIN).unwrap();
        assert_eq!(plan.kind, Kind::SingleBinary { strip: 0 });
        assert_eq!(plan.sha256, SHA_B);
        assert!(allowed_host(Lang::Deno, &plan.url));
        assert!(p::deno_plan("garbage", "2.9.8", DARWIN).is_err());
    }

    const JDK_JSON: &str = r#"[
 {"release_name":"jdk-21.0.13.1+2","version_data":{"semver":"21.0.13+100000002.0.LTS"},
  "binaries":[{"image_type":"jdk","package":{"name":"OpenJDK21U-jdk_aarch64_mac_hotspot_21.0.13.1_2.tar.gz","link":"https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jdk_aarch64_mac_hotspot_21.0.13.1_2.tar.gz","checksum":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}]},
 {"release_name":"jdk-21.0.12+7","version_data":{"semver":"21.0.12+7.0.LTS"},
  "binaries":[{"image_type":"jdk","package":{"name":"OpenJDK21U-jdk_aarch64_mac_hotspot_21.0.12_7.tar.gz","link":"https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.12%2B7/OpenJDK21U-jdk_aarch64_mac_hotspot_21.0.12_7.tar.gz","checksum":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}]}]"#;

    #[test]
    fn java_listing_to_plan() {
        use crate::runtimes_plans as p;
        assert_eq!(
            p::java_versions(r#"{"available_releases":[8,17,21,11]}"#).unwrap(),
            ["21", "17", "11", "8"]
        );
        for (v, major) in [
            ("21", 21),
            ("21.0.5", 21),
            ("jdk-17.0.1+12", 17),
            ("1.8", 8),
            ("temurin-11", 11),
        ] {
            assert_eq!(p::java_major(v).unwrap(), major, "{v}");
        }
        for bad in ["", "abc", "7", "0", "../21"] {
            assert!(p::java_major(bad).is_err(), "{bad}");
        }
        let url = p::java_assets_url(21, DARWIN).unwrap();
        assert!(
            url.contains("/feature_releases/21/ga?")
                && url.contains("os=mac")
                && url.contains("architecture=aarch64"),
            "{url}"
        );
        let plan = p::java_plan(JDK_JSON, "21").unwrap();
        assert_eq!(plan.version, "21.0.13.1");
        assert_eq!(plan.sha256, SHA_A);
        assert!(allowed_host(Lang::Java, &plan.url), "{}", plan.url);
        assert_eq!(
            p::java_plan(JDK_JSON, "21.0.12").unwrap().version,
            "21.0.12"
        );
        assert!(p::java_plan(JDK_JSON, "21.0.99").is_err());
        // A malicious checksum or a non-archive is refused.
        let bad = JDK_JSON.replace(SHA_A, "zz");
        assert!(p::java_plan(&bad, "21.0.13").is_err());
        let msi = JDK_JSON.replace("_2.tar.gz\"", "_2.msi\"");
        assert!(p::java_plan(&msi, "21.0.13").is_err());
    }

    #[test]
    fn downloads_are_pinned_to_the_vendors_own_repositories() {
        let ok = |l, u: &str| allowed_host(l, u);
        let py = "https://github.com/astral-sh/python-build-standalone/releases/download/20261201/x.tar.gz";
        assert!(ok(Lang::Python, py));
        for bad in [
            "https://github.com/astral-sh/python-build-standalone/releases/download/%2e%2E/%2e%2e/evil/x.tar.gz",
            "https://github.com/astral-sh/python-build-standalone/releases/download/a%2Fb/x.tar.gz",
            "https://github.com/astral-sh/python-build-standalone/releases/download/./x.tar.gz",
            "https://github.com/evil/python-build-standalone/releases/download/1/x.tar.gz",
            "https://github.com/astral-sh/python-build-standalone-evil/releases/download/1/x",
            "http://github.com/astral-sh/python-build-standalone/releases/download/1/x",
            "https://github.com@evil.example/astral-sh/python-build-standalone/releases/download/1/x",
            "https://github.com:444/astral-sh/python-build-standalone/releases/download/1/x",
            "https://github.com/astral-sh/python-build-standalone/releases/download/../../evil/x",
            "https://github.com/astral-sh/python-build-standalone/releases/download/1/x?x=1",
            "https://objects.githubusercontent.com/astral-sh/python-build-standalone/releases/download/1/x",
        ] {
            assert!(!ok(Lang::Python, bad), "{bad}");
        }
        assert!(!ok(Lang::Bun, py), "another language's repository");
        assert!(ok(
            Lang::Bun,
            "https://github.com/oven-sh/bun/releases/download/bun-v1/bun-linux-x64.zip"
        ));
        assert!(!ok(
            Lang::Bun,
            "https://github.com/oven-sh/bun-evil/releases/download/bun-v1/bun.zip"
        ));
        assert!(ok(Lang::Deno, "https://github.com/denoland/deno/releases/download/v2/deno-x86_64-unknown-linux-gnu.zip"));
        assert!(ok(Lang::Java, "https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.1%2B12/x.tar.gz"));
        for bad in [
            "https://github.com/adoptium/temurin-binaries/releases/download/x",
            "https://github.com/adoptium/temurinx17-binaries/releases/download/x",
            "https://github.com/evil/temurin17-binaries/releases/download/x",
            "https://github.com/adoptium/other/releases/download/x",
        ] {
            assert!(!ok(Lang::Java, bad), "{bad}");
        }
        // Go and Node keep their own hosts only.
        assert!(!ok(Lang::Node, "https://nodejs.org.evil.example/dist/x"));
        assert!(!ok(Lang::Go, "https://go.dev:8443/dl/x"));
        assert!(redirect_host_ok("objects.githubusercontent.com"));
        assert!(!redirect_host_ok("evil.example"));
    }

    /// A `.zip` made with the system `zip`; `None` when this machine has none.
    fn make_zip(work: &Path, name: &str, files: &[(&str, &str)]) -> Option<PathBuf> {
        let root = work.join("zsrc");
        let _ = std::fs::remove_dir_all(&root);
        for (rel, body) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let out = work.join(name);
        let st = std::process::Command::new("zip")
            .arg("-q")
            .arg("-r")
            .arg(&out)
            .arg(".")
            .current_dir(&root)
            .status()
            .ok()?;
        st.success().then_some(out)
    }

    fn fake_for(archive: PathBuf) -> Fake {
        Fake {
            archive,
            texts: BTreeMap::new(),
            files: RefCell::new(vec![]),
        }
    }

    fn plan_of(lang: Lang, version: &str, url: &str, archive: &Path, kind: Kind) -> Plan {
        Plan {
            lang,
            version: version.into(),
            url: url.into(),
            sha256: crate::snapshot::sha256_file(archive).unwrap(),
            kind,
            triple: None,
            sha512: None,
            extra: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn installs_python_and_java_from_a_verified_tarball() {
        let w = scratch("pyjava");
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        // python-build-standalone: a single `python/` directory.
        let tar = make_tarball(
            &w,
            "python",
            &[
                ("bin/python3", "#!/bin/sh\necho py\n", true),
                ("bin/pip3", "#!/bin/sh\n", true),
            ],
        );
        let fake = fake_for(tar.clone());
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = plan_of(
            Lang::Python,
            "3.12.16",
            "https://github.com/astral-sh/python-build-standalone/releases/download/20261201/cpython-3.12.16%2B20261201-aarch64-apple-darwin-install_only.tar.gz",
            &tar,
            Kind::Prebuilt,
        );
        let py = install(h(&home), &plan, &opts).unwrap();
        assert!(py.tool("python3").is_file() && py.tool("pip3").is_file());
        assert_eq!(py.version, "3.12.16");
        let d = delta_for(&py);
        assert_eq!(d.prepend, std::slice::from_ref(&py.bin_dir));
        assert!(d.remove.contains(&"PYTHONHOME".to_string()));

        // Temurin on macOS: the JDK lives under Contents/Home.
        let tar = make_tarball(
            &w,
            "jdk-21.0.13.1+2",
            &[
                ("Contents/Home/bin/java", "#!/bin/sh\n", true),
                ("Contents/Info.plist", "x", false),
            ],
        );
        let fake = fake_for(tar.clone());
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = plan_of(
            Lang::Java,
            "21.0.13.1",
            "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.13.1%2B2/OpenJDK21U-jdk_aarch64_mac_hotspot_21.0.13.1_2.tar.gz",
            &tar,
            Kind::Prebuilt,
        );
        let jdk = install(h(&home), &plan, &opts).unwrap();
        assert!(jdk.bin_dir.ends_with("Contents/Home/bin"));
        assert!(jdk.home().ends_with("Contents/Home"));
        assert!(env_for(&jdk, None).contains(&(
            "JAVA_HOME".to_string(),
            jdk.home().to_string_lossy().into_owned()
        )));
        // The pin `21` finds `21.0.13.1`.
        assert_eq!(
            pick(&installed(h(&home), Lang::Java), "21", false)
                .unwrap()
                .version,
            "21.0.13.1"
        );
        let _ = std::fs::remove_dir_all(&w);
    }

    #[cfg(unix)]
    #[test]
    fn installs_bun_and_deno_zips_with_and_without_a_top_directory() {
        let w = scratch("bundeno");
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let Some(bun_zip) = make_zip(
            &w,
            "bun.zip",
            &[("bun-darwin-aarch64/bun", "#!/bin/sh\necho bun\n")],
        ) else {
            eprintln!("skipping: no `zip` on this machine");
            return;
        };
        let fake = fake_for(bun_zip.clone());
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = plan_of(
            Lang::Bun,
            "1.4.5",
            "https://github.com/oven-sh/bun/releases/download/bun-v1.4.5/bun-darwin-aarch64.zip",
            &bun_zip,
            Kind::SingleBinary { strip: 1 },
        );
        let bun = install(h(&home), &plan, &opts).unwrap();
        assert!(bun.tool("bun").is_file(), "{:?}", bun.bin_dir);

        // Deno's zip has the binary at the top: strip 0.
        let deno_zip = make_zip(&w, "deno.zip", &[("deno", "#!/bin/sh\necho deno\n")]).unwrap();
        let fake = fake_for(deno_zip.clone());
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = plan_of(
            Lang::Deno,
            "2.9.8",
            "https://github.com/denoland/deno/releases/download/v2.9.8/deno-aarch64-apple-darwin.zip",
            &deno_zip,
            Kind::SingleBinary { strip: 0 },
        );
        let deno = install(h(&home), &plan, &opts).unwrap();
        assert!(deno.tool("deno").is_file());
        // A tampered archive installs nothing.
        let bad = Plan {
            version: "2.9.9".into(),
            sha256: SHA_B.into(),
            ..plan
        };
        assert!(install(h(&home), &bad, &opts)
            .unwrap_err()
            .to_string()
            .contains("checksum mismatch"));
        assert_eq!(installed(h(&home), Lang::Deno).len(), 1);
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn plan_for_covers_every_new_language_through_the_fetcher() {
        let mut texts = BTreeMap::new();
        use crate::runtimes_plans as p;
        texts.insert(
            p::PYTHON_LATEST_URL.to_string(),
            r#"{"tag":"20261201"}"#.to_string(),
        );
        texts.insert(p::python_sums_url("20261201"), PY_SUMS.to_string());
        texts.insert(
            p::BUN_LIST_URL.to_string(),
            r#"[{"tag_name":"bun-v1.4.5"}]"#.to_string(),
        );
        texts.insert(
            p::bun_sums_url("1.4.5"),
            format!("{SHA_A}  bun-darwin-aarch64.zip\n"),
        );
        texts.insert(
            p::DENO_LIST_URL.to_string(),
            r#"[{"tag_name":"v2.9.8"}]"#.to_string(),
        );
        texts.insert(
            p::deno_sum_url("2.9.8", "deno-aarch64-apple-darwin.zip"),
            format!("{SHA_B}  deno-aarch64-apple-darwin.zip\n"),
        );
        texts.insert(
            p::java_assets_url(21, DARWIN).unwrap(),
            JDK_JSON.to_string(),
        );
        let fake = Fake {
            archive: PathBuf::new(),
            texts,
            files: RefCell::new(vec![]),
        };
        for (lang, want, got) in [
            (Lang::Python, "3.13", "3.13.18"),
            (Lang::Bun, "latest", "1.4.5"),
            (Lang::Deno, "2", "2.9.8"),
            (Lang::Java, "21", "21.0.13.1"),
        ] {
            let plan = plan_for(lang, want, DARWIN, &fake).unwrap();
            assert_eq!((plan.version.as_str(), plan.lang), (got, lang));
        }
        // A listing that points a download elsewhere is refused.
        let mut texts = BTreeMap::new();
        texts.insert(
            p::java_assets_url(21, DARWIN).unwrap(),
            JDK_JSON.replace("github.com/adoptium", "evil.example/adoptium"),
        );
        let fake = Fake {
            archive: PathBuf::new(),
            texts,
            files: RefCell::new(vec![]),
        };
        assert!(plan_for(Lang::Java, "21", DARWIN, &fake)
            .unwrap_err()
            .to_string()
            .contains("refusing"));
    }

    // ---- per-site resolution and environment --------------------------------------

    fn path_dirs(env: &SiteEnv) -> Vec<PathBuf> {
        std::env::split_paths(env.path.as_deref().unwrap()).collect()
    }

    #[test]
    fn two_sites_resolve_different_versions_of_the_same_language_at_once() {
        let h = scratch("twosites");
        for (l, vs) in [
            (Lang::Go, ["1.21.9", "1.23.4"]),
            (Lang::Node, ["18.20.4", "22.11.0"]),
            (Lang::Ruby, ["3.2.4", "3.3.0"]),
            (Lang::Python, ["3.11.9", "3.12.7"]),
            (Lang::Java, ["17.0.9", "21.0.5"]),
            (Lang::Rust, ["1.80.0", "1.82.0"]),
        ] {
            for v in vs {
                fake_install(&h, l, v);
            }
        }
        // Defaults are the newest; site A pins the older one in each language.
        for (l, v) in [
            (Lang::Go, "1.23.4"),
            (Lang::Node, "22.11.0"),
            (Lang::Ruby, "3.3.0"),
            (Lang::Python, "3.12.7"),
            (Lang::Java, "21.0.5"),
            (Lang::Rust, "1.82.0"),
        ] {
            set_default(h.to_str(), l, Some(v)).unwrap();
        }
        let a = h.join("site-a");
        let b = h.join("site-b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("go.mod"), "module a\ngo 1.21\ntoolchain go1.21.9\n").unwrap();
        std::fs::write(a.join(".nvmrc"), "18\n").unwrap();
        std::fs::write(a.join(".ruby-version"), "3.2.4\n").unwrap();
        std::fs::write(
            a.join("pyproject.toml"),
            "[project]\nrequires-python = \">=3.10,<3.12\"\n",
        )
        .unwrap();
        std::fs::write(a.join(".java-version"), "17\n").unwrap();
        std::fs::write(
            a.join("rust-toolchain.toml"),
            "[toolchain]\nchannel = \"1.80.0\"\n",
        )
        .unwrap();
        std::fs::write(b.join("go.mod"), "module b\ngo 1.23\ntoolchain go1.23.4\n").unwrap();
        std::fs::write(b.join(".nvmrc"), "22\n").unwrap();

        let base = std::ffi::OsString::from("/usr/bin:/bin");
        let ea = site_env(h.to_str(), &a, Some(&a), Some(&base));
        let eb = site_env(h.to_str(), &b, Some(&b), Some(&base));
        let version = |e: &SiteEnv, l: Lang| {
            e.chosen
                .iter()
                .find(|c| c.lang == l)
                .map(|c| c.install.version.clone())
        };
        for (l, va, vb) in [
            (Lang::Go, "1.21.9", "1.23.4"),
            (Lang::Node, "18.20.4", "22.11.0"),
            (Lang::Ruby, "3.2.4", "3.3.0"),
            (Lang::Python, "3.11.9", "3.12.7"),
            (Lang::Java, "17.0.9", "21.0.5"),
            (Lang::Rust, "1.80.0", "1.82.0"),
        ] {
            assert_eq!(version(&ea, l).as_deref(), Some(va), "{l:?} for site a");
            assert_eq!(version(&eb, l).as_deref(), Some(vb), "{l:?} for site b");
        }
        // Each PATH leads with its own toolchains, and keeps the base PATH last.
        let (pa, pb) = (path_dirs(&ea), path_dirs(&eb));
        assert!(
            pa.iter().any(|d| d.ends_with("go/1.21.9/bin"))
                && !pa.iter().any(|d| d.ends_with("go/1.23.4/bin"))
        );
        assert!(
            pb.iter().any(|d| d.ends_with("go/1.23.4/bin"))
                && !pb.iter().any(|d| d.ends_with("go/1.21.9/bin"))
        );
        assert_eq!(pa.last().unwrap(), Path::new("/bin"));
        assert!(
            pa.iter()
                .position(|d| d.ends_with("python/3.11.9/bin"))
                .unwrap()
                < pa.iter().position(|d| d == Path::new("/usr/bin")).unwrap()
        );
        // Per-language variables follow the version, not a global.
        let get = |e: &SiteEnv, k: &str| e.set.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert!(get(&ea, "GOROOT").unwrap().ends_with("go/1.21.9"));
        assert!(get(&eb, "GOROOT").unwrap().ends_with("go/1.23.4"));
        assert_eq!(get(&ea, "GOTOOLCHAIN").as_deref(), Some("local"));
        assert!(get(&ea, "GEM_HOME").unwrap().contains("ruby/3.2.4"));
        assert!(get(&eb, "GEM_HOME").unwrap().contains("ruby/3.3.0"));
        assert!(get(&ea, "JAVA_HOME").unwrap().contains("java/17.0.9"));
        assert!(get(&eb, "JAVA_HOME").unwrap().contains("java/21.0.5"));
        for k in ["RUSTUP_TOOLCHAIN", "GEM_PATH", "PYTHONHOME"] {
            assert!(ea.remove.contains(&k.to_string()), "{k}");
        }
        assert!(ea.warnings.is_empty(), "{:?}", ea.warnings);
        // Both resolve while the other is alive: they share nothing mutable.
        let again = site_env(h.to_str(), &a, Some(&a), Some(&base));
        assert_eq!(path_dirs(&again), pa);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn a_project_venv_leads_the_path_and_a_missing_pin_warns() {
        let h = scratch("venv");
        fake_install(&h, Lang::Python, "3.12.7");
        set_default(h.to_str(), Lang::Python, Some("3.12.7")).unwrap();
        let site = h.join("site");
        let sub = site.join("src/app");
        std::fs::create_dir_all(site.join(".venv/bin")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(
            site.join(".venv/pyvenv.cfg"),
            "home = /x\nversion = 3.11.4\n",
        )
        .unwrap();
        std::fs::write(site.join(".venv/bin/python"), "").unwrap();
        std::fs::write(site.join(".python-version"), "3.9\n").unwrap();
        let e = site_env(h.to_str(), &sub, Some(&site), None);
        let dirs = path_dirs(&e);
        assert_eq!(dirs[0], site.join(".venv/bin"), "the venv is first");
        assert_eq!(
            e.set.iter().find(|(k, _)| k == "VIRTUAL_ENV").unwrap().1,
            site.join(".venv").to_string_lossy()
        );
        assert_eq!(venv_version(&site.join(".venv")).as_deref(), Some("3.11.4"));
        // 3.9 is not installed: warned, falls back to the default.
        assert_eq!(e.warnings.len(), 1);
        assert_eq!(e.chosen[0].install.version, "3.12.7");
        let r = report(h.to_str(), Lang::Python, &sub, Some(&site));
        assert_eq!(
            (r.why, r.pin.as_deref(), r.venv.is_some(), r.detected),
            ("default", Some("3.9"), true, true)
        );
        // A venv without an interpreter, or above the site root, does not count.
        std::fs::remove_file(site.join(".venv/bin/python")).unwrap();
        assert!(find_venv(&sub, Some(&site)).is_none());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn report_says_what_was_picked_and_why() {
        let h = scratch("report");
        fake_install(&h, Lang::Go, "1.21.9");
        fake_install(&h, Lang::Go, "1.23.4");
        set_default(h.to_str(), Lang::Go, Some("1.23.4")).unwrap();
        let d = h.join("p");
        std::fs::create_dir_all(&d).unwrap();
        let r = report(h.to_str(), Lang::Go, &d, Some(&d));
        assert_eq!(
            (r.why, r.version.as_deref(), r.detected),
            ("default", Some("1.23.4"), false)
        );
        std::fs::write(d.join("go.mod"), "module x\ngo 1.21\n").unwrap();
        let r = report(h.to_str(), Lang::Go, &d, Some(&d));
        assert_eq!(
            (r.why, r.version.as_deref(), r.file.as_deref(), r.at_least),
            ("pin", Some("1.21.9"), Some("go.mod"), true)
        );
        assert_eq!(r.installed, ["1.23.4", "1.21.9"]);
        assert!(r.detected);
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn a_node_pin_paddock_cannot_satisfy_stays_with_the_users_manager() {
        let h = scratch("nodedefer");
        fake_install(&h, Lang::Node, "22.11.0");
        set_default(h.to_str(), Lang::Node, Some("22")).unwrap();
        let site = h.join("s");
        std::fs::create_dir_all(&site).unwrap();
        std::fs::write(site.join(".nvmrc"), "18\n").unwrap();
        let managed = |l| installed(h.to_str(), l);
        let defaults = |l| default_of(h.to_str(), l);
        let with = |mgr| site_env_with(&site, Some(&site), None, mgr, &managed, &defaults);
        // fnm/nvm present: the daemon leaves Node to it, as the shim does.
        assert!(with(true).chosen.is_empty());
        assert!(!with(true)
            .path
            .as_deref()
            .unwrap_or("")
            .contains("node/22.11.0"));
        // No manager: the managed default is better than nothing.
        assert_eq!(with(false).chosen[0].install.version, "22.11.0");
        // A satisfied pin wins either way.
        std::fs::write(site.join(".nvmrc"), "22\n").unwrap();
        assert_eq!(with(true).chosen[0].install.version, "22.11.0");
        assert!(
            managed_node_wins(&[], true)
                && !managed_node_wins(&["w".into()], true)
                && managed_node_wins(&["w".into()], false)
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    // ---- .NET and Elixir -------------------------------------------------------

    /// Serves text by URL and files by URL (a different archive per URL).
    struct Multi {
        texts: BTreeMap<String, String>,
        archives: BTreeMap<String, PathBuf>,
        files: RefCell<Vec<String>>,
    }
    impl Fetcher for Multi {
        fn text(&self, url: &str) -> Result<String> {
            self.texts
                .get(url)
                .cloned()
                .ok_or_else(|| msg(format!("fake: no text for {url}")))
        }
        fn file(&self, url: &str, dest: &Path) -> Result<()> {
            self.files.borrow_mut().push(url.to_string());
            let src = self
                .archives
                .get(url)
                .ok_or_else(|| msg(format!("fake: no file for {url}")))?;
            std::fs::copy(src, dest).map_err(|e| CoreError::io(dest, e))?;
            Ok(())
        }
    }

    /// A `.tar.gz` whose entries sit at the top (no wrapping directory), as the
    /// .NET SDK and Erlang/OTP archives do.
    #[cfg(unix)]
    fn flat_tarball(work: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = work.join(format!("flat-{name}"));
        let _ = std::fs::remove_dir_all(&root);
        for (rel, body) in files {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, body).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let out = work.join(format!("{name}.tar.gz"));
        let st = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&out)
            .arg("-C")
            .arg(&root)
            .arg(".")
            .status()
            .unwrap();
        assert!(st.success());
        out
    }

    const SHA512_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DOTNET_RELEASES: &str =
        "https://builds.dotnet.microsoft.com/dotnet/release-metadata/9.0/releases.json";

    fn dotnet_index(releases_url: &str) -> String {
        serde_json::json!({"releases-index": [
            {"channel-version": "8.0", "latest-sdk": "8.0.420", "releases.json": "https://builds.dotnet.microsoft.com/dotnet/release-metadata/8.0/releases.json"},
            {"channel-version": "10.0", "latest-sdk": "10.0.100-rc.1.1", "releases.json": "https://builds.dotnet.microsoft.com/dotnet/release-metadata/10.0/releases.json"},
            {"channel-version": "9.0", "latest-sdk": "9.0.321", "releases.json": releases_url},
        ]})
        .to_string()
    }

    fn dotnet_sdk(version: &str, url_host: &str, hash: &str) -> serde_json::Value {
        let files: Vec<_> = ["osx-arm64", "osx-x64", "linux-x64"]
            .iter()
            .map(|rid| {
                serde_json::json!({
                    "name": format!("dotnet-sdk-{rid}.tar.gz"),
                    "rid": rid,
                    "url": format!("https://{url_host}/dotnet/Sdk/{version}/dotnet-sdk-{version}-{rid}.tar.gz"),
                    "hash": hash,
                })
            })
            .collect();
        serde_json::json!({"version": version, "files": files})
    }

    fn dotnet_releases(host: &str) -> String {
        serde_json::json!({"releases": [
            {"sdk": dotnet_sdk("9.0.321", host, SHA512_A), "sdks": [dotnet_sdk("9.0.321", host, SHA512_A), dotnet_sdk("9.0.124", host, SHA512_A)]},
            {"sdk": dotnet_sdk("9.0.300", host, SHA512_A), "sdks": []},
            {"sdk": dotnet_sdk("9.0.400-preview.1.2", host, SHA512_A), "sdks": []},
        ]})
        .to_string()
    }

    fn texts(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn dotnet_plan_uses_the_published_sha512_and_skips_previews() {
        let fake = Multi {
            texts: texts(&[
                (
                    crate::runtimes_plans::DOTNET_INDEX_URL,
                    dotnet_index(DOTNET_RELEASES),
                ),
                (
                    DOTNET_RELEASES,
                    dotnet_releases("builds.dotnet.microsoft.com"),
                ),
            ]),
            archives: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let p = plan_for(Lang::Dotnet, "9.0", DARWIN, &fake).unwrap();
        assert_eq!(p.version, "9.0.321", "newest plain SDK of the channel");
        assert_eq!(p.sha512.as_deref(), Some(SHA512_A));
        assert!(p.sha256.is_empty());
        assert_eq!(p.digest().0, "sha512");
        assert!(p.url.ends_with("dotnet-sdk-9.0.321-osx-arm64.tar.gz"));
        assert_eq!(p.kind, Kind::Dotnet);
        // A feature band, an exact version, and `latest` (the preview channel is skipped).
        assert_eq!(
            plan_for(Lang::Dotnet, "9.0.124", DARWIN, &fake)
                .unwrap()
                .version,
            "9.0.124"
        );
        assert_eq!(
            plan_for(Lang::Dotnet, "9.0.300", DARWIN, &fake)
                .unwrap()
                .version,
            "9.0.300"
        );
        assert_eq!(
            plan_for(Lang::Dotnet, "9", DARWIN, &fake).unwrap().version,
            "9.0.321"
        );
        assert_eq!(
            plan_for(Lang::Dotnet, "latest", DARWIN, &fake)
                .unwrap()
                .version,
            "9.0.321"
        );
        assert!(
            plan_for(Lang::Dotnet, "9.0.400", DARWIN, &fake).is_err(),
            "previews are not offered"
        );
        assert!(plan_for(Lang::Dotnet, "7.0", DARWIN, &fake).is_err());
        let intel = Platform {
            os: "macos",
            arch: "x86_64",
        };
        assert!(plan_for(Lang::Dotnet, "9.0", intel, &fake)
            .unwrap()
            .url
            .contains("osx-x64"));
        assert!(plan_for(
            Lang::Dotnet,
            "9.0",
            Platform {
                os: "windows",
                arch: "x86_64"
            },
            &fake
        )
        .is_err());
        assert_eq!(
            crate::runtimes_plans::dotnet_versions(&dotnet_index(DOTNET_RELEASES)).unwrap(),
            ["9.0.321", "8.0.420"]
        );
        assert_eq!(
            available(Lang::Dotnet, &fake, 5).unwrap(),
            ["9.0.321", "8.0.420"]
        );
    }

    #[test]
    fn dotnet_metadata_cannot_send_us_elsewhere() {
        // The index names a releases.json on another host: never fetched.
        let evil_index =
            dotnet_index("https://evil.example/dotnet/release-metadata/9.0/releases.json");
        let fake = Multi {
            texts: texts(&[(crate::runtimes_plans::DOTNET_INDEX_URL, evil_index)]),
            archives: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let e = plan_for(Lang::Dotnet, "9.0", DARWIN, &fake)
            .unwrap_err()
            .to_string();
        assert!(e.contains("refusing"), "{e}");
        // The metadata names a tarball on another host.
        let fake = Multi {
            texts: texts(&[
                (
                    crate::runtimes_plans::DOTNET_INDEX_URL,
                    dotnet_index(DOTNET_RELEASES),
                ),
                (DOTNET_RELEASES, dotnet_releases("evil.example")),
            ]),
            archives: BTreeMap::new(),
            files: RefCell::new(vec![]),
        };
        let e = plan_for(Lang::Dotnet, "9.0", DARWIN, &fake)
            .unwrap_err()
            .to_string();
        assert!(e.contains("refusing to download"), "{e}");
        assert!(fake.files.borrow().is_empty());
    }

    #[test]
    fn dotnet_and_elixir_downloads_are_pinned_to_their_hosts() {
        let ok = |l, u: &str| allowed_host(l, u);
        let net = "https://builds.dotnet.microsoft.com/dotnet/Sdk/9.0.321/dotnet-sdk-9.0.321-osx-arm64.tar.gz";
        assert!(ok(Lang::Dotnet, net));
        assert!(ok(
            Lang::Dotnet,
            "https://dotnetcli.blob.core.windows.net/dotnet/Sdk/9.0.321/x.tar.gz"
        ));
        for bad in [
            "http://builds.dotnet.microsoft.com/dotnet/Sdk/1/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/%2e%2e/%2e%2e/evil/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/a%2Fb/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/a%5cb/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/../../evil/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/./x.tar.gz",
            "https://builds.dotnet.microsoft.com@evil.example/dotnet/Sdk/1/x.tar.gz",
            "https://user:pw@builds.dotnet.microsoft.com/dotnet/Sdk/1/x.tar.gz",
            "https://builds.dotnet.microsoft.com:8443/dotnet/Sdk/1/x.tar.gz",
            "https://builds.dotnet.microsoft.com.evil.example/dotnet/Sdk/1/x.tar.gz",
            "https://evil.example/dotnet/Sdk/1/x.tar.gz",
            "https://builds.dotnet.microsoft.com/other/Sdk/1/x.tar.gz",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/1/x.tar.gz?x=1",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/1/x.tar.gz#frag",
            "https://builds.dotnet.microsoft.com/dotnet/Sdk/1/x\\y.tar.gz",
            "https://builds.dotnet.microsoft.com",
        ] {
            assert!(!ok(Lang::Dotnet, bad), "{bad}");
        }
        assert!(!ok(Lang::Go, net), "another language's host");

        let ex =
            "https://github.com/elixir-lang/elixir/releases/download/v1.18.4/elixir-otp-27.zip";
        let otp = "https://github.com/erlef/otp_builds/releases/download/OTP-27.3.4.9/OTP-27.3.4.9-macos-arm64.tar.gz";
        assert!(ok(Lang::Elixir, ex) && ok(Lang::Elixir, otp));
        assert!(!ok(Lang::Bun, otp));
        for bad in [
            "https://github.com/elixir-lang/elixir/releases/download/%2e%2E/%2e%2e/evil/x.zip",
            "https://github.com/elixir-lang/elixir/releases/download/v1/a%2Fb.zip",
            "https://github.com/elixir-lang/elixir/releases/download/../../evil/x.zip",
            "https://github.com@evil.example/elixir-lang/elixir/releases/download/v1/x.zip",
            "https://github.com:444/erlef/otp_builds/releases/download/OTP-1/x.tar.gz",
            "https://github.com/elixir-lang/elixir-evil/releases/download/v1/x.zip",
            "https://github.com/evil/otp_builds/releases/download/OTP-1/x.tar.gz",
            "https://github.com/erlef/otp_builds/releases/latest/download/x.tar.gz",
            "https://objects.githubusercontent.com/erlef/otp_builds/releases/download/OTP-1/x.tar.gz",
            "http://github.com/erlef/otp_builds/releases/download/OTP-1/x.tar.gz",
        ] {
            assert!(!ok(Lang::Elixir, bad), "{bad}");
        }
        assert!(redirect_host_ok("builds.dotnet.microsoft.com"));
    }

    #[cfg(unix)]
    #[test]
    fn dotnet_install_checks_sha512_before_unpacking() {
        let w = scratch("dotnet-install");
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let tar = flat_tarball(
            &w,
            "sdk",
            &[
                ("dotnet", "#!/bin/sh\necho 9.0.321\n"),
                ("sdk/9.0.321/x.dll", "x"),
            ],
        );
        let url = "https://builds.dotnet.microsoft.com/dotnet/Sdk/9.0.321/dotnet-sdk-9.0.321-osx-arm64.tar.gz";
        let fake = Multi {
            texts: BTreeMap::new(),
            archives: [(url.to_string(), tar.clone())].into(),
            files: RefCell::new(vec![]),
        };
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let sum = sha512_file(&tar).unwrap();
        assert_eq!(sum.len(), 128);
        let plan = Plan {
            lang: Lang::Dotnet,
            version: "9.0.321".into(),
            url: url.into(),
            sha256: String::new(),
            kind: Kind::Dotnet,
            triple: None,
            sha512: Some(SHA512_A.into()),
            extra: None,
        };
        // A wrong sha512 (and a right sha256 is not accepted in its place).
        let err = install(h(&home), &plan, &opts).unwrap_err().to_string();
        assert!(
            err.contains("checksum mismatch") && err.contains("sha512"),
            "{err}"
        );
        let root = home.join(".paddock/runtimes/dotnet");
        assert!(
            std::fs::read_dir(&root).unwrap().flatten().next().is_none(),
            "nothing unpacked or staged"
        );
        let good = Plan {
            sha512: Some(sum),
            ..plan
        };
        let inst = install(h(&home), &good, &opts).unwrap();
        assert_eq!(inst.version, "9.0.321");
        assert_eq!(
            inst.bin_dir, inst.dir,
            "`dotnet` sits at the top of the install"
        );
        assert!(inst.dir.join("sdk/9.0.321/x.dll").is_file());
        let env = env_for(&inst, None);
        assert!(env.contains(&(
            "DOTNET_ROOT".into(),
            inst.dir.to_string_lossy().into_owned()
        )));
        assert!(
            !env.iter().any(|(k, _)| k.contains("TELEMETRY")),
            "telemetry stays the user's"
        );
        assert!(env_remove_for(&inst).contains(&"DOTNET_ROOT_ARM64".to_string()));
        let _ = std::fs::remove_dir_all(&w);
    }

    fn gh_asset(name: &str, sha: &str) -> serde_json::Value {
        serde_json::json!({"name": name, "digest": format!("sha256:{sha}")})
    }

    const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn elixir_listing(with_sums: bool) -> String {
        let mut assets = vec![
            gh_asset("elixir-otp-26.zip", SHA_A),
            gh_asset("elixir-otp-27.zip", SHA_B),
            gh_asset("elixir-otp-28.zip", SHA_B),
            gh_asset("elixir-otp-27.exe", SHA_A),
        ];
        if with_sums {
            assets.push(gh_asset("elixir-otp-27.zip.sha256sum", SHA_A));
        }
        serde_json::json!([
            {"tag_name": "v1.18.4", "assets": assets},
            {"tag_name": "v1.19.0-rc.0", "prerelease": true, "assets": []},
            {"tag_name": "v1.18-latest", "assets": []},
            {"tag_name": "v1.17.3", "assets": [gh_asset("elixir-otp-26.zip", SHA_A)]},
        ])
        .to_string()
    }

    fn otp_listing() -> String {
        serde_json::json!([
            {"tag_name": "master-latest", "assets": []},
            {"tag_name": "OTP-27.3.4.9", "assets": [
                gh_asset("OTP-27.3.4.9-macos-arm64.tar.gz", SHA_C),
                gh_asset("OTP-27.3.4.9-macos-amd64.tar.gz", SHA_A)]},
            {"tag_name": "OTP-27.3.4.10", "assets": [gh_asset("OTP-27.3.4.10-macos-arm64.tar.gz", SHA_B)]},
            {"tag_name": "OTP-26.2.5", "assets": [gh_asset("OTP-26.2.5-macos-arm64.tar.gz", SHA_A)]},
            {"tag_name": "OTP-29.0", "assets": [gh_asset("OTP-29.0-macos-arm64.tar.gz", SHA_A)]},
        ])
        .to_string()
    }

    fn elixir_fake(with_sums: bool) -> Multi {
        let list = crate::runtimes_plans::ELIXIR_LIST_URL.to_string();
        let mut t = texts(&[(&list, elixir_listing(with_sums))]);
        for page in 1..=4 {
            t.insert(
                format!("https://api.github.com/repos/erlef/otp_builds/releases?per_page=100&page={page}"),
                if page == 1 { otp_listing() } else { "[]".into() },
            );
        }
        t.insert(
            "https://github.com/elixir-lang/elixir/releases/download/v1.18.4/elixir-otp-27.zip.sha256sum".into(),
            format!("{SHA_A}  elixir-otp-27.zip\n"),
        );
        Multi {
            texts: t,
            archives: BTreeMap::new(),
            files: RefCell::new(vec![]),
        }
    }

    #[test]
    fn elixir_plan_pairs_a_zip_with_the_newest_erlang_both_publish() {
        let fake = elixir_fake(true);
        let p = plan_for(Lang::Elixir, "1.18", DARWIN, &fake).unwrap();
        assert_eq!(p.version, "1.18.4");
        // Elixir ships for OTP 26-28, erlef has 26, 27, 29: 27 is the newest of both.
        assert!(p.url.ends_with("/v1.18.4/elixir-otp-27.zip"), "{}", p.url);
        assert_eq!(
            p.sha256, SHA_A,
            "the release's .sha256sum, not the asset digest"
        );
        let x = p.extra.as_ref().unwrap();
        assert_eq!(
            x.version, "27.3.4.10",
            "the newest 27.x, compared numerically"
        );
        assert!(x.url.ends_with("OTP-27.3.4.10-macos-arm64.tar.gz"));
        assert_eq!(x.sha256, SHA_B);
        assert_eq!((x.dir, p.kind), ("otp", Kind::Elixir));
        assert!(allowed_host(Lang::Elixir, &p.url) && allowed_host(Lang::Elixir, &x.url));
        // Intel Macs take the amd64 build.
        let intel = Platform {
            os: "macos",
            arch: "x86_64",
        };
        let q = plan_for(Lang::Elixir, "1.18.4", intel, &fake).unwrap();
        let qx = q.extra.unwrap();
        assert_eq!(
            qx.version, "27.3.4.9",
            "the newest 27.x that has an amd64 build"
        );
        assert!(qx.url.ends_with("macos-amd64.tar.gz"));
        // Without a .sha256sum asset the asset digest is the checksum.
        let p = plan_for(Lang::Elixir, "latest", DARWIN, &elixir_fake(false)).unwrap();
        assert_eq!(p.sha256, SHA_B);
        assert!(plan_for(Lang::Elixir, "1.12", DARWIN, &fake).is_err());
        assert!(
            plan_for(Lang::Elixir, "1.19", DARWIN, &fake).is_err(),
            "release candidates are not offered"
        );
        // erlef's builds are macOS only.
        let e = plan_for(
            Lang::Elixir,
            "1.18",
            Platform {
                os: "linux",
                arch: "x86_64",
            },
            &fake,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("macOS"), "{e}");
        assert_eq!(
            available(Lang::Elixir, &fake, 5).unwrap(),
            ["1.18.4", "1.17.3"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn elixir_install_verifies_both_archives_then_lays_out_otp() {
        let w = scratch("elixir-install");
        let home = w.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let zip_dir = w.join("zipsrc");
        std::fs::create_dir_all(zip_dir.join("bin")).unwrap();
        for t in ["elixir", "mix", "iex"] {
            std::fs::write(zip_dir.join("bin").join(t), "#!/bin/sh\n").unwrap();
        }
        let zip = w.join("elixir-otp-27.zip");
        assert!(
            std::process::Command::new("sh")
                .arg("-c")
                .arg("cd \"$1\" && zip -qr \"$2\" bin")
                .arg("sh")
                .arg(&zip_dir)
                .arg(&zip)
                .status()
                .map(|s| s.success())
                .unwrap_or(false),
            "needs the system zip"
        );
        let otp = flat_tarball(
            &w,
            "otp",
            &[("bin/erl", "#!/bin/sh\n"), ("lib/kernel/x", "x")],
        );
        let ex_url =
            "https://github.com/elixir-lang/elixir/releases/download/v1.18.4/elixir-otp-27.zip";
        let otp_url = "https://github.com/erlef/otp_builds/releases/download/OTP-27.3.4.9/OTP-27.3.4.9-macos-arm64.tar.gz";
        let fake = Multi {
            texts: BTreeMap::new(),
            archives: [
                (ex_url.to_string(), zip.clone()),
                (otp_url.to_string(), otp.clone()),
            ]
            .into(),
            files: RefCell::new(vec![]),
        };
        let opts = InstallOpts {
            fetcher: &fake,
            ruby_build: None,
            progress: &no_progress,
        };
        let plan = Plan {
            lang: Lang::Elixir,
            version: "1.18.4".into(),
            url: ex_url.into(),
            sha256: crate::snapshot::sha256_file(&zip).unwrap(),
            kind: Kind::Elixir,
            triple: None,
            sha512: None,
            extra: Some(Extra {
                url: otp_url.into(),
                sha256: SHA_A.into(),
                dir: "otp",
                version: "27.3.4.9".into(),
            }),
        };
        // A wrong Erlang checksum fails the install and leaves nothing.
        let err = install(h(&home), &plan, &opts).unwrap_err().to_string();
        assert!(err.contains("checksum mismatch"), "{err}");
        assert!(std::fs::read_dir(home.join(".paddock/runtimes/elixir"))
            .unwrap()
            .flatten()
            .next()
            .is_none());
        // A wrong Elixir checksum too.
        let mut bad = plan.clone();
        bad.sha256 = SHA_A.into();
        bad.extra.as_mut().unwrap().sha256 = crate::snapshot::sha256_file(&otp).unwrap();
        assert!(install(h(&home), &bad, &opts).is_err());
        // An Erlang URL off the allow-list never reaches the fetcher.
        let calls = fake.files.borrow().len();
        let mut off = plan.clone();
        off.extra.as_mut().unwrap().url = "https://evil.example/otp.tar.gz".into();
        assert!(install(h(&home), &off, &opts).is_err());
        assert_eq!(fake.files.borrow().len(), calls);

        let mut good = plan;
        good.extra.as_mut().unwrap().sha256 = crate::snapshot::sha256_file(&otp).unwrap();
        let inst = install(h(&home), &good, &opts).unwrap();
        assert_eq!(inst.version, "1.18.4");
        assert!(inst.tool("mix").is_file());
        assert!(inst.dir.join("otp/bin/erl").is_file());
        let d = delta_for(&inst);
        let p = |s: &str| inst.dir.join(s);
        assert_eq!(
            d.prepend,
            [p("mix-home/escripts"), p("otp/bin"), inst.bin_dir.clone()]
        );
        assert!(d.set.contains(&(
            "MIX_HOME".into(),
            p("mix-home").to_string_lossy().into_owned()
        )));
        assert!(d.set.contains(&(
            "HEX_HOME".into(),
            p("hex-home").to_string_lossy().into_owned()
        )));
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn dotnet_and_elixir_pins() {
        let w = scratch("pins-net-ex");
        // global.json, with a comment line, the default roll-forward.
        std::fs::write(
            w.join("global.json"),
            "{\n  // pinned\n  \"sdk\": { \"version\": \"8.0.300\" }\n}\n",
        )
        .unwrap();
        let p = read_pin(Lang::Dotnet, &w).unwrap();
        assert_eq!(
            (p.version.as_str(), p.file.as_str(), p.at_least),
            ("8.0.300", "global.json", false)
        );
        std::fs::write(
            w.join("global.json"),
            r#"{"sdk": {"version": "8.0.300", "rollForward": "latestMajor"}}"#,
        )
        .unwrap();
        assert!(read_pin(Lang::Dotnet, &w).unwrap().at_least);
        std::fs::write(
            w.join("global.json"),
            r#"{"sdk": {"rollForward": "latestMajor"}}"#,
        )
        .unwrap();
        assert!(read_pin(Lang::Dotnet, &w).is_none());
        // paddock.toml beats the language's own file.
        std::fs::write(w.join("global.json"), r#"{"sdk": {"version": "8.0.300"}}"#).unwrap();
        std::fs::write(w.join("paddock.toml"), "dotnet = \"9.0\"\n").unwrap();
        assert_eq!(read_pin(Lang::Dotnet, &w).unwrap().version, "9.0");
        let _ = std::fs::remove_file(w.join("paddock.toml"));

        // The default latestPatch: a later patch in the feature band satisfies it.
        let mk = |v: &str| Installed {
            lang: Lang::Dotnet,
            version: v.into(),
            dir: w.join(v),
            bin_dir: w.join(v),
        };
        let all = vec![mk("9.0.321"), mk("8.0.405"), mk("8.0.308"), mk("8.0.200")];
        let pin = |v: &str, roll: bool| Pin::new(v, "global.json", roll);
        assert_eq!(
            pick_pin(&all, &pin("8.0.300", false)).unwrap().version,
            "8.0.308"
        );
        assert_eq!(
            pick_pin(&all, &pin("8.0.200", false)).unwrap().version,
            "8.0.200"
        );
        assert!(
            pick_pin(&all, &pin("8.0.100", false)).is_none(),
            "another feature band"
        );
        assert!(
            pick_pin(&all, &pin("8.0.500", false)).is_none(),
            "older than the pin"
        );
        assert_eq!(
            pick_pin(&all, &pin("8.0.500", true)).unwrap().version,
            "9.0.321"
        );

        // mix.exs
        let mix = |req: &str| {
            std::fs::write(
                w.join("mix.exs"),
                format!("defmodule X do\n  def project do\n    [app: :x, elixirc_paths: [\"lib\"], elixir: \"{req}\", deps: []]\n  end\nend\n"),
            )
            .unwrap();
            read_pin(Lang::Elixir, &w)
        };
        let p = mix("~> 1.15").unwrap();
        assert_eq!(
            (p.version.as_str(), p.range, p.file.as_str()),
            ("~> 1.15", true, "mix.exs")
        );
        let ex = |v: &str| Installed {
            lang: Lang::Elixir,
            version: v.into(),
            dir: w.join(v),
            bin_dir: w.join(v).join("bin"),
        };
        let all = vec![ex("1.18.4"), ex("1.16.3"), ex("1.14.5")];
        assert_eq!(
            pick_pin(&all, &p).unwrap().version,
            "1.18.4",
            "~> 1.15 allows 1.x"
        );
        let p = mix("~> 1.15.2").unwrap();
        assert!(pick_pin(&all, &p).is_none(), "~> 1.15.2 is 1.15.x");
        let p = mix(">= 1.14.0 and < 1.17.0").unwrap();
        assert_eq!(pick_pin(&all, &p).unwrap().version, "1.16.3");
        let p = mix("~> 1.14 or ~> 1.18").unwrap();
        assert_eq!(pick_pin(&all, &p).unwrap().version, "1.18.4");
        let p = mix("1.16.3").unwrap();
        assert_eq!(
            (p.range, pick_pin(&all, &p).unwrap().version.as_str()),
            (false, "1.16.3")
        );
        // No `elixir:` key, or one that is not a requirement.
        std::fs::write(
            w.join("mix.exs"),
            "defmodule X do\n  def project, do: [elixirc_paths: [\"lib\"]]\nend\n",
        )
        .unwrap();
        assert!(read_pin(Lang::Elixir, &w).is_none());
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn dotnet_and_elixir_pin_files_are_written_without_losing_keys() {
        let w = scratch("write-net-ex");
        std::fs::write(
            w.join("global.json"),
            r#"{"sdk": {"version": "8.0.100", "rollForward": "latestFeature"}, "msbuild-sdks": {"A": "1"}}"#,
        )
        .unwrap();
        let path = write_pin(Lang::Dotnet, &w, "9.0.321").unwrap();
        assert_eq!(path, w.join("global.json"));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["sdk"]["version"], "9.0.321");
        assert_eq!(v["sdk"]["rollForward"], "latestFeature");
        assert_eq!(v["msbuild-sdks"]["A"], "1");
        // A partial version has no business in global.json: paddock.toml.
        assert_eq!(
            write_pin(Lang::Dotnet, &w, "9.0").unwrap(),
            w.join("paddock.toml")
        );
        assert_eq!(
            write_pin(Lang::Elixir, &w, "1.18.4").unwrap(),
            w.join("paddock.toml")
        );
        let t = std::fs::read_to_string(w.join("paddock.toml")).unwrap();
        assert!(
            t.contains("dotnet = \"9.0\"") && t.contains("elixir = \"1.18.4\""),
            "{t}"
        );
        // A global.json with comments is refused rather than rewritten into a loss.
        std::fs::write(
            w.join("global.json"),
            "{\n // hi\n \"sdk\": {\"version\": \"8.0.100\"}}",
        )
        .unwrap();
        assert!(write_pin(Lang::Dotnet, &w, "9.0.321").is_err());
        let _ = std::fs::remove_dir_all(&w);
    }

    #[test]
    fn dotnet_and_elixir_are_detected_and_set_the_site_env() {
        let w = scratch("env-net-ex");
        assert!(!detect_langs(&w).contains(&Lang::Dotnet));
        std::fs::write(w.join("App.csproj"), "<Project/>").unwrap();
        std::fs::write(w.join("mix.lock"), "%{}").unwrap();
        let langs = detect_langs(&w);
        assert!(langs.contains(&Lang::Dotnet) && langs.contains(&Lang::Elixir));
        std::fs::write(w.join("global.json"), r#"{"sdk": {"version": "9.0.321"}}"#).unwrap();
        std::fs::write(w.join("mix.exs"), "[elixir: \"~> 1.17\"]").unwrap();
        let net = Installed {
            lang: Lang::Dotnet,
            version: "9.0.321".into(),
            dir: w.join("rt/dotnet/9.0.321"),
            bin_dir: w.join("rt/dotnet/9.0.321"),
        };
        let ex = Installed {
            lang: Lang::Elixir,
            version: "1.18.4".into(),
            dir: w.join("rt/elixir/1.18.4"),
            bin_dir: w.join("rt/elixir/1.18.4/bin"),
        };
        let managed = |l: Lang| match l {
            Lang::Dotnet => vec![net.clone()],
            Lang::Elixir => vec![ex.clone()],
            _ => vec![],
        };
        let none = |_: Lang| None;
        let e = site_env_with(
            &w,
            Some(&w),
            Some(std::ffi::OsStr::new("/usr/bin")),
            false,
            &managed,
            &none,
        );
        assert_eq!(e.chosen.len(), 2);
        let path = e.path.unwrap();
        let parts: Vec<PathBuf> = std::env::split_paths(&path).collect();
        assert!(parts.contains(&ex.dir.join("otp/bin")) && parts.contains(&net.dir));
        assert_eq!(parts.last().unwrap(), Path::new("/usr/bin"));
        let get = |k: &str| e.set.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("DOTNET_ROOT").unwrap(), net.dir.to_string_lossy());
        assert_eq!(
            get("MIX_HOME").unwrap(),
            ex.dir.join("mix-home").to_string_lossy()
        );
        assert!(get("DOTNET_CLI_TELEMETRY_OPTOUT").is_none());
        assert_eq!(Lang::parse(".NET"), Some(Lang::Dotnet));
        assert_eq!(Lang::parse("erlang"), Some(Lang::Elixir));
        let _ = std::fs::remove_dir_all(&w);
    }
}
