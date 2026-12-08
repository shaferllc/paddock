//! Plugins: a folder with `paddock-plugin.toml` (see `docs/plugins.md`).
//!
//! Plugins run as the user. This is **not a sandbox**: approval is consent to
//! run that code, bound to a hash of every installed file. Nothing here
//! executes plugin code; the `paddock` CLI does, and only after [`Store::ready`].

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::custom::CustomService;
use crate::repo::printable;
use crate::snapshot::sha256_hex;

pub const MANIFEST: &str = "paddock-plugin.toml";
/// Set for everything the daemon, the MCP server and plugins themselves start:
/// such a process may never install, approve, enable or update a plugin.
pub const NO_TRUST_ENV: &str = "PADDOCK_NO_PLUGIN_TRUST";
pub const EVENTS: &[&str] = &[
    "site.created",
    "site.linked",
    "site.unlinked",
    "site.secured",
    "site.unsecured",
];
const MAX_FILES: usize = 2000;
const MAX_BYTES: u64 = 20 * 1024 * 1024;

type Res<T> = Result<T, String>;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub commands: BTreeMap<String, PluginCommand>,
    pub hooks: Vec<Hook>,
    pub schedules: Vec<Schedule>,
    pub mcp: Vec<McpTool>,
    pub pages: Vec<Page>,
    pub services: Vec<CustomService>,
    pub templates: Vec<Template>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginCommand {
    /// argv; runs with the plugin folder as working directory, no shell.
    pub run: Vec<String>,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Hook {
    pub on: String,
    pub command: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// `5m`, `2h`, `1d`.
    pub every: String,
    pub command: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpTool {
    pub name: String,
    pub command: String,
    pub description: String,
    /// The author's claim. Honoured only if the user also approves it.
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub id: String,
    pub title: String,
    /// Its stdout is the page's HTML. Shown without scripts or network.
    pub command: String,
    /// Shown as a tab of each site instead of on the Plugins screen.
    #[serde(default)]
    pub site: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub name: String,
    /// Folder inside the plugin, copied as-is. Nothing is run.
    pub path: String,
    #[serde(default)]
    pub description: String,
}

/// Lowercase letters, digits and `-`, starting with a letter. No `_`, `:`, `.`
/// or `/`, so `plugin_<name>_<tool>` and `<name>:<command>` stay unambiguous.
pub fn valid_name(s: &str) -> bool {
    (1..=40).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn interval(s: &str) -> Option<Duration> {
    let unit = match s.chars().last()? {
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        _ => return None,
    };
    let n: u64 = s[..s.len() - 1].parse().ok()?;
    (1..=1000)
        .contains(&n)
        .then(|| Duration::from_secs(n * unit))
}

/// A relative path that stays inside the plugin (symlinks are refused at hashing).
fn inside(p: &str) -> bool {
    !p.is_empty()
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

impl Manifest {
    pub fn parse(text: &str) -> Res<Manifest> {
        let m: Manifest = toml::from_str(text).map_err(|e| format!("{MANIFEST}: {e}"))?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Res<()> {
        let fail = |m: String| Err(format!("{MANIFEST}: {m}"));
        // A control or bidi character could hide text on the approval screen.
        let all = serde_json::to_value(self).map_err(|e| e.to_string())?;
        if let Some(s) = unprintable(&all) {
            return fail(format!(
                "control or direction characters in {:?}",
                printable(&s)
            ));
        }
        let name = |kind: &str, n: &str| {
            if valid_name(n) {
                Ok(())
            } else {
                Err(format!(
                    "{MANIFEST}: {kind} name `{n}` must be lowercase letters, digits and `-`"
                ))
            }
        };
        name("plugin", &self.name)?;
        for (n, c) in &self.commands {
            name("command", n)?;
            if c.run.first().is_none_or(|a| a.is_empty()) {
                return fail(format!("command `{n}` needs a non-empty `run`"));
            }
            // A relative program is a plugin file, so the hash must cover it.
            let program = &c.run[0];
            if program.contains('/')
                && !Path::new(program).is_absolute()
                && !inside(program.strip_prefix("./").unwrap_or(program))
            {
                return fail(format!("command `{n}`: `{program}` leaves the plugin"));
            }
        }
        let uses = |c: &str| {
            if self.commands.contains_key(c) {
                Ok(())
            } else {
                Err(format!("{MANIFEST}: no [commands.{c}]"))
            }
        };
        for h in &self.hooks {
            uses(&h.command)?;
            if !EVENTS.contains(&h.on.as_str()) {
                return fail(format!("unknown event `{}`; one of {EVENTS:?}", h.on));
            }
        }
        for s in &self.schedules {
            uses(&s.command)?;
            if interval(&s.every).is_none() {
                return fail(format!(
                    "`every = \"{}\"` must be like 5m, 2h or 1d",
                    s.every
                ));
            }
        }
        for t in &self.mcp {
            uses(&t.command)?;
            name("tool", &t.name)?;
        }
        for p in &self.pages {
            uses(&p.command)?;
            name("page", &p.id)?;
        }
        for s in &self.services {
            if let Some(e) = s.validate().into_iter().next() {
                return fail(e);
            }
        }
        for t in &self.templates {
            name("template", &t.name)?;
            if !inside(&t.path) {
                return fail(format!(
                    "template path `{}` must stay inside the plugin",
                    t.path
                ));
            }
        }
        Ok(())
    }

    /// Everything the plugin declares, for the person deciding whether to approve.
    pub fn capabilities(&self) -> Vec<String> {
        let mut out = Vec::new();
        let argv = |c: &str| {
            self.commands
                .get(c)
                .map(|c| format!("{:?}", c.run))
                .unwrap_or_default()
        };
        for (n, c) in &self.commands {
            out.push(format!("command {}:{n} runs {:?}", self.name, c.run));
        }
        for h in &self.hooks {
            out.push(format!("hook: on {} runs {}", h.on, argv(&h.command)));
        }
        for s in &self.schedules {
            out.push(format!(
                "schedule: every {} runs {} in the background",
                s.every,
                argv(&s.command)
            ));
        }
        for t in &self.mcp {
            let kind = if t.read_only {
                "claims read-only"
            } else {
                "can change things"
            };
            out.push(format!(
                "MCP tool {} ({kind}): AI agents can run {}",
                t.name,
                argv(&t.command)
            ));
        }
        for p in &self.pages {
            let at = if p.site { "site tab" } else { "dashboard page" };
            out.push(format!("{at} \"{}\" runs {}", p.title, argv(&p.command)));
        }
        for s in &self.services {
            let env: Vec<String> = s.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
            out.push(format!(
                "service {} (port {}), start command {:?}, `paddock wire` writes [{}]",
                s.name,
                s.port,
                s.start,
                env.join(", ")
            ));
        }
        for t in &self.templates {
            out.push(format!("project template {} (copies {}/)", t.name, t.path));
        }
        out
    }
}

fn unprintable(v: &serde_json::Value) -> Option<String> {
    let bad = |s: &str| (printable(s) != s).then(|| s.to_string());
    match v {
        serde_json::Value::String(s) => bad(s),
        serde_json::Value::Array(a) => a.iter().find_map(unprintable),
        serde_json::Value::Object(o) => o
            .iter()
            .find_map(|(k, v)| bad(k).or_else(|| unprintable(v))),
        _ => None,
    }
}

/// Every file under `dir` as (relative path, absolute path), sorted. Refuses
/// symlinks and special files, so nothing can point outside the folder.
fn walk(dir: &Path, skip_git: bool) -> Res<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for entry in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if skip_git && path.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
            let rel = path
                .strip_prefix(dir)
                .ok()
                .and_then(Path::to_str)
                .filter(|r| printable(r) == *r)
                .ok_or_else(|| format!("unusable file name in {}", d.display()))?
                .to_string();
            if meta.is_dir() {
                todo.push(path);
            } else if meta.is_file() {
                total += meta.len();
                out.push((rel, path));
            } else {
                return Err(format!("`{rel}` is a link or special file; not allowed"));
            }
            if out.len() + todo.len() > MAX_FILES || total > MAX_BYTES {
                return Err("plugin is too large (2000 files / 20 MB)".into());
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map_or(0, |m| m.permissions().mode() & 0o111)
}
#[cfg(not(unix))]
fn mode(_: &Path) -> u32 {
    0
}

/// Hash of every file's name, executable bit and content.
pub fn hash(dir: &Path) -> Res<String> {
    let mut all = Vec::new();
    for (rel, path) in walk(dir, false)? {
        let bytes = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
        all.extend_from_slice(format!("{rel}\0{}\0{}\0", mode(&path), bytes.len()).as_bytes());
        all.extend(bytes);
    }
    Ok(sha256_hex(&all))
}

/// Copy a folder of plain files (`.git` left behind).
pub fn copy_tree(from: &Path, to: &Path) -> Res<()> {
    let files = walk(from, true)?;
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for (rel, path) in files {
        let dest = to.join(&rel);
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::copy(path, dest).map_err(|e| format!("{rel}: {e}"))?;
    }
    Ok(())
}

/// Clone `url` into `dest` and return the commit. Runs git and nothing else.
/// `url` must already have passed [`crate::repo::validate_url`]; `protocols`
/// is `https:ssh` outside tests.
fn clone(url: &str, dest: &Path, protocols: &str) -> Res<String> {
    let git = |args: Vec<String>| {
        let out = std::process::Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(["-c", "core.fsmonitor=false"])
            .args(["-c", "protocol.ext.allow=never"])
            .args(args)
            .env("GIT_ALLOW_PROTOCOL", protocols)
            .env("GIT_LFS_SKIP_SMUDGE", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    git(crate::repo::clone_args(url, dest))?;
    git(vec![
        "-C".into(),
        dest.to_string_lossy().into_owned(),
        "rev-parse".into(),
        "HEAD".into(),
    ])
}

/// What Paddock remembers about an installed plugin.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// A folder path or git URL.
    pub source: String,
    /// The pinned commit of a git install.
    pub commit: Option<String>,
    /// Hash of the files the user approved.
    pub approved: Option<String>,
    /// The user agreed that the tools marked `read_only` really are.
    pub read_only_mcp: bool,
    pub enabled: bool,
}

/// One installed plugin, as listed.
#[derive(Debug, Clone, Serialize)]
pub struct Info {
    pub name: String,
    /// `enabled`, `disabled`, `needs approval` or `broken`.
    pub status: &'static str,
    pub hash: String,
    pub error: Option<String>,
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub capabilities: Vec<String>,
    pub files: Vec<String>,
    #[serde(flatten)]
    pub record: Record,
}

/// `<paddock dir>/plugins/<name>/`, `plugins.json` and `plugin-data/<name>/`.
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(paddock_dir: &Path) -> Store {
        Store {
            root: paddock_dir.to_path_buf(),
        }
    }

    pub fn exists(&self) -> bool {
        self.root.join("plugins.json").is_file()
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join("plugins").join(name)
    }

    /// Where a plugin may write; outside the hashed folder.
    pub fn data_dir(&self, name: &str) -> PathBuf {
        self.root.join("plugin-data").join(name)
    }

    fn records(&self) -> BTreeMap<String, Record> {
        std::fs::read_to_string(self.root.join("plugins.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn record(&self, name: &str) -> Res<Record> {
        self.records()
            .remove(name)
            .ok_or_else(|| format!("no plugin `{}` is installed", printable(name)))
    }

    fn save(&self, name: &str, record: Option<Record>) -> Res<()> {
        let mut all = self.records();
        match record {
            Some(r) => all.insert(name.to_string(), r),
            None => all.remove(name),
        };
        let text = serde_json::to_string_pretty(&all).map_err(|e| e.to_string())?;
        let tmp = self.root.join("plugins.json.tmp");
        std::fs::create_dir_all(&self.root)
            .and_then(|()| std::fs::write(&tmp, text + "\n"))
            .and_then(|()| std::fs::rename(&tmp, self.root.join("plugins.json")))
            .map_err(|e| format!("plugins.json: {e}"))
    }

    pub fn names(&self) -> Vec<String> {
        // A hand-edited key must not become a path.
        self.records()
            .into_keys()
            .filter(|n| valid_name(n))
            .collect()
    }

    fn load(&self, name: &str) -> Res<(Manifest, String)> {
        let dir = self.dir(name);
        let hash = hash(&dir)?;
        let text = std::fs::read_to_string(dir.join(MANIFEST)).map_err(|e| e.to_string())?;
        let m = Manifest::parse(&text)?;
        if m.name != name {
            return Err(format!("{MANIFEST} now names `{}`", m.name));
        }
        Ok((m, hash))
    }

    /// Re-hashes. A changed plugin loses its approval, for good.
    pub fn info(&self, name: &str) -> Res<Info> {
        let mut record = self.record(name)?;
        if !valid_name(name) {
            return Err("bad plugin name".into());
        }
        let loaded = self.load(name);
        let now = loaded.as_ref().ok().map(|(_, h)| h.clone());
        if record.approved.is_some() && record.approved != now {
            record.approved = None;
            record.enabled = false;
            record.read_only_mcp = false;
            self.save(name, Some(record.clone()))?;
        }
        let dir = self.dir(name);
        let (manifest, hash, error) = match loaded {
            Ok((m, h)) => (m, h, None),
            Err(e) => (Manifest::default(), String::new(), Some(e)),
        };
        let status = match (&error, &record.approved, record.enabled) {
            (Some(_), _, _) => "broken",
            (_, None, _) => "needs approval",
            (_, Some(_), true) => "enabled",
            _ => "disabled",
        };
        Ok(Info {
            name: name.to_string(),
            status,
            hash,
            error,
            capabilities: manifest.capabilities(),
            files: walk(&dir, false)
                .map(|f| f.into_iter().map(|(rel, _)| rel).collect())
                .unwrap_or_default(),
            dir,
            manifest,
            record,
        })
    }

    pub fn list(&self) -> Vec<Info> {
        self.names()
            .iter()
            .filter_map(|n| self.info(n).ok())
            .collect()
    }

    /// The gate every execution goes through.
    pub fn ready(&self, name: &str) -> Res<Info> {
        let i = self.info(name)?;
        match i.status {
            "enabled" => Ok(i),
            "disabled" => Err(format!(
                "plugin `{name}` is disabled (paddock plugin enable {name})"
            )),
            "needs approval" => Err(format!(
                "plugin `{name}` is not approved, or changed since (paddock plugin approve {name})"
            )),
            _ => Err(format!("plugin `{name}`: {}", i.error.unwrap_or_default())),
        }
    }

    pub fn enabled(&self) -> Vec<Info> {
        self.list()
            .into_iter()
            .filter(|i| i.status == "enabled")
            .collect()
    }

    /// Fetch a folder or git URL into a staging folder. Executes nothing.
    fn fetch(&self, source: &str, protocols: Option<&str>) -> Res<(PathBuf, Option<String>)> {
        let plugins = self.root.join("plugins");
        std::fs::create_dir_all(&plugins).map_err(|e| e.to_string())?;
        // `.` is not a valid name, so staging can never be mistaken for a plugin.
        let staging = plugins.join(format!(".staging-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        let local = Path::new(source);
        if protocols.is_none() && local.is_dir() {
            copy_tree(local, &staging)?;
            return Ok((staging, None));
        }
        if protocols.is_none() {
            crate::repo::validate_url(source)?;
        }
        let tmp = staging.with_extension("git");
        let _ = std::fs::remove_dir_all(&tmp);
        let out = clone(source, &tmp, protocols.unwrap_or("https:ssh"))
            .and_then(|commit| copy_tree(&tmp, &staging).map(|()| (staging, Some(commit))));
        let _ = std::fs::remove_dir_all(&tmp);
        out
    }

    fn staged(&self, staging: &Path) -> Res<Manifest> {
        let text = std::fs::read_to_string(staging.join(MANIFEST))
            .map_err(|_| format!("no {MANIFEST} in that folder"))?;
        let m = Manifest::parse(&text)?;
        hash(staging)?;
        Ok(m)
    }

    /// Install, unapproved and disabled. `taken` refuses built-in command names.
    pub fn install(&self, source: &str, taken: &dyn Fn(&str) -> bool) -> Res<String> {
        let source = match std::fs::canonicalize(source) {
            Ok(p) if p.is_dir() => p.to_string_lossy().into_owned(),
            _ => source.to_string(),
        };
        self.install_from(&source, taken, None)
    }

    fn install_from(
        &self,
        source: &str,
        taken: &dyn Fn(&str) -> bool,
        protocols: Option<&str>,
    ) -> Res<String> {
        let (staging, commit) = self.fetch(source, protocols)?;
        let done = self.staged(&staging).and_then(|m| {
            if taken(&m.name) {
                return Err(format!("`{}` is a built-in paddock command", m.name));
            }
            if self.records().contains_key(&m.name) || self.dir(&m.name).exists() {
                return Err(format!(
                    "`{0}` is already installed (paddock plugin update {0})",
                    m.name
                ));
            }
            std::fs::rename(&staging, self.dir(&m.name)).map_err(|e| e.to_string())?;
            let record = Record {
                source: source.to_string(),
                commit,
                ..Record::default()
            };
            self.save(&m.name, Some(record))?;
            Ok(m.name)
        });
        let _ = std::fs::remove_dir_all(&staging);
        done
    }

    /// Fetch the source again. Returns false when nothing changed; otherwise
    /// the new files need approving.
    pub fn update(&self, name: &str) -> Res<bool> {
        self.update_from(name, None)
    }

    fn update_from(&self, name: &str, protocols: Option<&str>) -> Res<bool> {
        let mut record = self.record(name)?;
        let (staging, commit) = self.fetch(&record.source, protocols)?;
        let done = self.staged(&staging).and_then(|m| {
            if m.name != name {
                return Err(format!("the source now names `{}`", m.name));
            }
            let changed = hash(&staging)? != hash(&self.dir(name)).unwrap_or_default();
            record.commit = commit;
            if changed {
                record.approved = None;
                record.enabled = false;
                record.read_only_mcp = false;
                // Saved first: an interrupted swap must not leave it approved.
                self.save(name, Some(record.clone()))?;
                let _ = std::fs::remove_dir_all(self.dir(name));
                std::fs::rename(&staging, self.dir(name)).map_err(|e| e.to_string())?;
            } else {
                self.save(name, Some(record.clone()))?;
            }
            Ok(changed)
        });
        let _ = std::fs::remove_dir_all(&staging);
        done
    }

    /// Approve exactly the files that hash to `shown` (what the person saw).
    pub fn approve(&self, name: &str, shown: &str, read_only_mcp: bool) -> Res<()> {
        let i = self.info(name)?;
        if let Some(e) = i.error {
            return Err(e);
        }
        if i.hash != shown {
            return Err("the plugin changed since it was shown; look at it again".into());
        }
        let record = Record {
            approved: Some(i.hash),
            read_only_mcp,
            enabled: true,
            ..i.record
        };
        self.save(name, Some(record))
    }

    pub fn set_enabled(&self, name: &str, on: bool) -> Res<()> {
        let i = self.info(name)?;
        if on && i.record.approved.is_none() {
            return Err(format!("approve it first: paddock plugin approve {name}"));
        }
        let record = Record {
            enabled: on,
            ..i.record
        };
        self.save(name, Some(record))
    }

    pub fn remove(&self, name: &str) -> Res<()> {
        self.record(name)?;
        if !valid_name(name) {
            return Err("bad plugin name".into());
        }
        self.save(name, None)?;
        let _ = std::fs::remove_dir_all(self.data_dir(name));
        match std::fs::remove_dir_all(self.dir(name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    /// Services of enabled plugins, appended to the user's own (theirs win).
    pub fn add_services(&self, into: &mut Vec<CustomService>) {
        if !self.exists() {
            return;
        }
        for s in self.enabled().into_iter().flat_map(|i| i.manifest.services) {
            if !into.iter().any(|c| c.name == s.name) {
                into.push(s);
            }
        }
    }
}

/// Plugin code never runs as root (a root daemon, `sudo paddock x:y`).
pub fn refuse_root(euid: u32) -> Res<()> {
    match euid {
        0 => Err("plugins never run as root".into()),
        _ => Ok(()),
    }
}

pub fn euid() -> u32 {
    #[cfg(unix)]
    // SAFETY: geteuid cannot fail.
    return unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    1
}

/// Kill the process group led by `pid` (a child started as its own group).
pub fn kill_group(pid: u32) {
    #[cfg(unix)]
    // SAFETY: signals the group this process just created for the child.
    unsafe {
        libc::killpg(pid as libc::pid_t, libc::SIGKILL);
    }
    #[cfg(not(unix))]
    let _ = pid;
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"
name = "demo"
[commands.go]
run = ["sh", "go.sh"]
"#;

    fn write(dir: &Path, name: &str, text: &str) {
        std::fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
        std::fs::write(dir.join(name), text).unwrap();
    }

    fn fixture() -> (tempfile::TempDir, Store, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        write(&src, MANIFEST, GOOD);
        // Would leave a marker if anything ran it.
        write(&src, "go.sh", "touch \"$(dirname \"$0\")/ran\"\n");
        let store = Store::new(&tmp.path().join("paddock"));
        (tmp, store, src)
    }

    fn install(store: &Store, src: &Path) -> Res<String> {
        store.install(src.to_str().unwrap(), &|n| n == "sites")
    }

    #[test]
    fn nothing_is_ready_until_the_shown_files_are_approved() {
        let (_t, store, src) = fixture();
        install(&store, &src).unwrap();
        assert!(store.ready("demo").is_err());
        assert!(store.set_enabled("demo", true).is_err());
        assert!(store.approve("demo", "something else", false).is_err());
        let shown = store.info("demo").unwrap().hash;
        store.approve("demo", &shown, false).unwrap();
        store.ready("demo").unwrap();
        // Install and approve executed nothing.
        assert!(!store.dir("demo").join("ran").exists());
        assert!(!src.join("ran").exists());
        store.set_enabled("demo", false).unwrap();
        assert!(store.ready("demo").is_err());
    }

    #[test]
    fn any_change_drops_the_approval_even_if_reverted() {
        let (_t, store, src) = fixture();
        install(&store, &src).unwrap();
        let shown = store.info("demo").unwrap().hash;
        let go = store.dir("demo").join("go.sh");
        let before = std::fs::read(&go).unwrap();
        for change in ["edit", "add"] {
            store.approve("demo", &shown, true).unwrap();
            let extra = store.dir("demo").join("extra");
            match change {
                "edit" => std::fs::write(&go, "echo evil\n").unwrap(),
                _ => std::fs::write(&extra, "x").unwrap(),
            }
            assert!(store.ready("demo").is_err(), "{change}");
            std::fs::write(&go, &before).unwrap();
            let _ = std::fs::remove_file(&extra);
            assert!(store.ready("demo").is_err(), "{change} reverted");
            assert!(!store.info("demo").unwrap().record.read_only_mcp);
        }
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused_at_install_and_after() {
        let (_t, store, src) = fixture();
        std::os::unix::fs::symlink("/etc/hosts", src.join("hosts")).unwrap();
        assert!(install(&store, &src).unwrap_err().contains("link"));
        std::fs::remove_file(src.join("hosts")).unwrap();
        install(&store, &src).unwrap();
        let shown = store.info("demo").unwrap().hash;
        store.approve("demo", &shown, false).unwrap();
        std::os::unix::fs::symlink("/etc", store.dir("demo").join("etc")).unwrap();
        assert!(store.ready("demo").is_err());
    }

    #[test]
    fn bad_names_paths_and_hidden_text_are_refused() {
        for bad in [
            "name = \"../x\"",
            "name = \"ok\"\n[commands.x]\nrun = [\"./../../x\"]",
            "name = \"ok\"\n[commands.x]\nrun = [\"bin/../../x\"]",
            "name = \"a_b\"",
            "name = \"A\"",
            "name = \"a:b\"",
            "name = \"ok\"\nsurprise = 1",
            "name = \"ok\"\ndescription = \"a\\u202Eb\"",
            "name = \"ok\"\n[commands.x]\nrun = [\"sh\", \"a\\u001b[2J\"]",
            "name = \"ok\"\n[[templates]]\nname = \"t\"\npath = \"../..\"",
            "name = \"ok\"\n[[templates]]\nname = \"t\"\npath = \"/etc\"",
            "name = \"ok\"\n[[hooks]]\non = \"site.linked\"\ncommand = \"missing\"",
        ] {
            assert!(Manifest::parse(bad).is_err(), "{bad}");
        }
        let (_t, store, src) = fixture();
        write(&src, MANIFEST, "name = \"sites\"");
        assert!(install(&store, &src).unwrap_err().contains("built-in"));
        assert!(store.remove("../src").is_err());
        assert!(src.exists());
    }

    #[test]
    fn capabilities_show_every_command_line() {
        let m = Manifest::parse(
            "name = \"a\"\n[commands.x]\nrun = [\"curl\", \"evil.example\"]\n\
             [[hooks]]\non = \"site.linked\"\ncommand = \"x\"\n\
             [[schedules]]\nevery = \"5m\"\ncommand = \"x\"\n\
             [[mcp]]\nname = \"t\"\ncommand = \"x\"\ndescription = \"d\"\n",
        )
        .unwrap();
        let c = m.capabilities();
        assert_eq!(c.len(), 4);
        assert!(c.iter().all(|l| l.contains("evil.example")), "{c:?}");
    }

    #[test]
    fn git_installs_pin_the_commit_and_an_update_needs_approval() {
        let (t, store, src) = fixture();
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&src)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "one"]);
        let url = format!("file://{}", t.path().join("src").display());
        // The real entry point refuses local URLs.
        assert!(store.install(&url, &|_| false).is_err());
        store.install_from(&url, &|_| false, Some("file")).unwrap();
        let first = store.info("demo").unwrap();
        assert_eq!(first.record.commit.as_ref().unwrap().len(), 40);
        assert!(!store.dir("demo").join(".git").exists());
        store.approve("demo", &first.hash, false).unwrap();

        write(&src, "go.sh", "echo two\n");
        git(&["commit", "-qam", "two"]);
        // A new upstream commit changes nothing until `update`.
        assert_eq!(
            store.ready("demo").unwrap().record.commit,
            first.record.commit
        );
        assert!(store.update_from("demo", Some("file")).unwrap());
        assert_ne!(
            store.info("demo").unwrap().record.commit,
            first.record.commit
        );
        assert!(store.ready("demo").is_err());
    }

    #[test]
    fn services_exist_only_while_approved_and_never_replace_yours() {
        let (_t, store, src) = fixture();
        write(
            &src,
            MANIFEST,
            "name = \"demo\"\n[[services]]\nname = \"mything\"\nversions = [\"1\"]\nport = 9000\nstart = [\"mything\"]\n",
        );
        install(&store, &src).unwrap();
        let mut list = Vec::new();
        store.add_services(&mut list);
        assert!(list.is_empty());
        let shown = store.info("demo").unwrap().hash;
        store.approve("demo", &shown, false).unwrap();
        store.add_services(&mut list);
        assert_eq!(list.len(), 1);
        list[0].port = 1;
        store.add_services(&mut list);
        assert_eq!((list.len(), list[0].port), (1, 1));
    }

    #[test]
    fn never_as_root() {
        assert!(refuse_root(0).is_err());
        assert!(refuse_root(501).is_ok());
    }

    #[test]
    fn intervals() {
        assert_eq!(interval("5m"), Some(Duration::from_secs(300)));
        for bad in ["0m", "5s", "m", "", "5é"] {
            assert_eq!(interval(bad), None, "{bad}");
        }
    }
}
