//! Per-site snapshots: a database dump + the site's `.env`, kept under
//! `~/.paddock/snapshots/<site>/<timestamp>[-label]/` with a `manifest.json`.
//!
//! Everything here is daemon-independent. The one step that needs a running
//! database server (dump / restore of Postgres and MySQL) goes through the
//! [`DbOps`] trait: the CLI implements it over the daemon's `Db` IPC verbs and
//! `paddockd`'s scheduled job calls the service layer directly. SQLite needs no
//! server and is handled here with plain file operations.
//!
//! Design notes:
//! * Files are gzip-compressed by shelling out to the system `gzip` (there is no
//!   compression crate in the dependency tree and a snapshot is not worth a new
//!   one). Without `gzip` on PATH files are stored raw and the manifest says so.
//! * SHA-256 is implemented here for the same reason (`ring` is only in the
//!   daemon's tree). Checksums are of the *stored* bytes.
//! * Restore stages decompressed files in a fresh 0700 `.restore-<random>` directory
//!   inside the snapshot store, and refuses to write through symlinks in the project.
//! * Auto-snapshot hook points: implemented in `paddock worktree remove --drop-db`
//!   (data is lost there). `worktree add` and the branch-DB swap only clone/rename
//!   databases (nothing is destroyed), so they are *not* hooked; to add one, call
//!   [`create`] with a `DbOps` before the rename in `paddockd::services::pg_branch_switch`.
//! * The `.env` holds secrets: it is stored mode 0600 in a 0700 directory, and its
//!   contents are never printed, logged, or put in the manifest.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

pub type Res<T> = std::result::Result<T, String>;

fn io_err(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

// ------------------------------------------------------------------ sha256

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming SHA-256.
pub struct Sha256 {
    h: [u32; 8],
    buf: Vec<u8>,
    len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: Vec::with_capacity(64),
            len: 0,
        }
    }

    fn block(h: &mut [u32; 8], chunk: &[u8]) {
        let mut w = [0u32; 64];
        for (i, c) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if !self.buf.is_empty() {
            let need = 64 - self.buf.len();
            let take = need.min(data.len());
            self.buf.extend_from_slice(&data[..take]);
            data = &data[take..];
            if self.buf.len() == 64 {
                let b = std::mem::take(&mut self.buf);
                Self::block(&mut self.h, &b);
                self.buf = b;
                self.buf.clear();
            }
        }
        while data.len() >= 64 {
            Self::block(&mut self.h, &data[..64]);
            data = &data[64..];
        }
        self.buf.extend_from_slice(data);
    }

    pub fn finish_hex(mut self) -> String {
        let bits = self.len * 8;
        let mut pad = vec![0x80u8];
        while (self.buf.len() + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        let len = self.len;
        self.update(&pad);
        self.len = len;
        self.h.iter().map(|x| format!("{x:08x}")).collect()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut s = Sha256::new();
    s.update(bytes);
    s.finish_hex()
}

pub fn sha256_file(path: &Path) -> Res<String> {
    let mut f = std::fs::File::open(path).map_err(|e| io_err(path, e))?;
    let mut s = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        s.update(&buf[..n]);
    }
    Ok(s.finish_hex())
}

// ------------------------------------------------------- hardened file ops

/// 16 hex chars of OS randomness (falls back to time+pid+counter).
fn random_suffix() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut b = [0u8; 8];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_ok();
    if !ok {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        b = (t ^ (u64::from(std::process::id()) << 32) ^ n.rotate_left(17)).to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Create a brand-new file, mode 0600. `create_new` is O_CREAT|O_EXCL, which
/// fails on anything already at the path, including a symlink (dangling or not)
/// — so a planted link is never followed.
fn create_private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// A fresh 0700 staging directory inside `parent` (which must be ours). Fails
/// rather than reusing a directory that already exists; verifies owner/mode.
fn make_staging(parent: &Path) -> Res<PathBuf> {
    for _ in 0..8 {
        let dir = parent.join(format!(".restore-{}", random_suffix()));
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                chmod(&dir, 0o700);
                let md = std::fs::symlink_metadata(&dir).map_err(|e| io_err(&dir, e))?;
                if !md.is_dir() {
                    return Err(format!("{} is not a directory", dir.display()));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    let pmd = std::fs::metadata(parent).map_err(|e| io_err(parent, e))?;
                    if md.uid() != pmd.uid() || md.permissions().mode() & 0o777 != 0o700 {
                        let _ = std::fs::remove_dir(&dir);
                        return Err(format!(
                            "staging dir {} has unexpected owner/mode",
                            dir.display()
                        ));
                    }
                }
                return Ok(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err("could not create a staging directory".into())
}

/// Refuse a destination that isn't lexically inside `project`, contains `..`,
/// or has a symlink at any component below `project` (including the final one).
pub fn check_dest_in_project(project: &Path, dest: &Path) -> Res<()> {
    let rel = dest.strip_prefix(project).map_err(|_| {
        format!(
            "{} is outside the project {}",
            dest.display(),
            project.display()
        )
    })?;
    let mut cur = project.to_path_buf();
    for c in rel.components() {
        match c {
            std::path::Component::Normal(n) => cur.push(n),
            _ => {
                return Err(format!(
                    "{} contains a non-normal path component",
                    dest.display()
                ))
            }
        }
        match std::fs::symlink_metadata(&cur) {
            Ok(md) if md.file_type().is_symlink() => {
                return Err(format!(
                    "{} is a symlink; refusing to write through it",
                    cur.display()
                ))
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&cur, e)),
        }
    }
    Ok(())
}

/// Write `bytes` to `dest` (inside `project`) via a fresh random 0600 sibling
/// and a rename, after [`check_dest_in_project`].
fn write_in_project(project: &Path, dest: &Path, bytes: &[u8]) -> Res<()> {
    use std::io::Write;
    check_dest_in_project(project, dest)?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dest.with_file_name(format!(".{name}.pdk-{}", random_suffix()));
    let mut f = create_private_file(&tmp).map_err(|e| io_err(&tmp, e))?;
    let r = f.write_all(bytes).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(&tmp, e));
    }
    // Re-check right before the swap to narrow the window.
    if let Err(e) = check_dest_in_project(project, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err(dest, e)
    })
}

// -------------------------------------------------------------------- gzip

/// Copy `src` to a *new* 0600 file `dst` (fails if `dst` exists).
fn copy_into_new(src: &Path, dst: &Path) -> Res<()> {
    let mut i = std::fs::File::open(src).map_err(|e| io_err(src, e))?;
    let mut o = create_private_file(dst).map_err(|e| io_err(dst, e))?;
    std::io::copy(&mut i, &mut o).map_err(|e| io_err(dst, e))?;
    Ok(())
}

/// `gzip -c src > dst`. Returns false (and copies raw) when `gzip` isn't runnable.
pub fn gzip_file(src: &Path, dst: &Path) -> Res<bool> {
    let out = create_private_file(dst).map_err(|e| io_err(dst, e))?;
    let status = Command::new("gzip")
        .args(["-c", "-n"])
        .arg(src)
        .stdout(Stdio::from(out))
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(s) if s.success() => Ok(true),
        _ => {
            copy_into_new(src, dst)?;
            Ok(false)
        }
    }
}

/// `gzip -dc src > dst`, or a plain copy for an uncompressed entry.
pub fn gunzip_file(src: &Path, dst: &Path, compressed: bool) -> Res<()> {
    if !compressed {
        // `dst` must not exist (fresh staging file).
        return copy_into_new(src, dst);
    }
    let out = create_private_file(dst).map_err(|e| io_err(dst, e))?;
    let st = Command::new("gzip")
        .args(["-d", "-c"])
        .arg(src)
        .stdout(Stdio::from(out))
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("running gzip: {e}"))?;
    if st.success() {
        Ok(())
    } else {
        Err(format!("gzip could not decompress {}", src.display()))
    }
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
fn chmod(_path: &Path, _mode: u32) {}

fn private_dir(path: &Path) -> Res<()> {
    std::fs::create_dir_all(path).map_err(|e| io_err(path, e))?;
    chmod(path, 0o700);
    Ok(())
}

// ---------------------------------------------------------------- manifest

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Database,
    Env,
    StorageListing,
    /// Uncommitted files (modified + untracked, `.gitignore` honored) as a tar.
    Files,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub kind: EntryKind,
    /// File name inside the snapshot directory.
    pub file: String,
    /// Bytes on disk (after compression).
    pub size: u64,
    /// Bytes before compression.
    pub raw_size: u64,
    /// SHA-256 of the stored file.
    pub sha256: String,
    /// `postgres` | `mysql` | `sqlite` (databases only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// Database name; for SQLite the path (relative to the project when inside it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub id: String,
    pub site: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created: String,
    pub created_unix: i64,
    /// Tool versions that produced it (`paddock`, `compression`).
    pub versions: BTreeMap<String, String>,
    /// `gzip` or `none`.
    pub compression: String,
    pub entries: Vec<Entry>,
    /// Git branch and HEAD commit of the project when taken, if it is a repo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Manifest {
    pub fn total_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }
    fn compressed(&self) -> bool {
        self.compression == "gzip"
    }
}

/// Lowercase, `[a-z0-9._-]`, at most 40 chars. `None` if nothing is left.
pub fn sanitize_label(label: &str) -> Option<String> {
    let s: String = label
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches(|c| c == '-' || c == '.').to_string();
    let s: String = s.chars().take(40).collect();
    (!s.is_empty()).then_some(s)
}

fn format_ts(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .unwrap_or_default()
        .format("%Y%m%dT%H%M%SZ")
        .to_string()
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn rfc3339(unix: i64) -> String {
    chrono::DateTime::from_timestamp(unix, 0)
        .unwrap_or_default()
        .to_rfc3339()
}

pub fn site_dir(root: &Path, site: &str) -> PathBuf {
    root.join(site)
}

// ----------------------------------------------------------------- builder

/// A snapshot being written. Dropped without [`finish`](Self::finish) it removes
/// its half-written directory.
pub struct Builder {
    dir: PathBuf,
    manifest: Manifest,
    done: bool,
}

impl Builder {
    pub fn begin(root: &Path, site: &str, label: Option<&str>, now_unix: i64) -> Res<Builder> {
        if !crate::paths::safe_component(site) {
            return Err(format!("unusable site name `{site}`"));
        }
        let label = label.and_then(sanitize_label);
        let base = match &label {
            Some(l) => format!("{}-{l}", format_ts(now_unix)),
            None => format_ts(now_unix),
        };
        private_dir(root)?;
        let sdir = site_dir(root, site);
        private_dir(&sdir)?;
        let mut id = base.clone();
        let mut n = 2;
        while sdir.join(&id).exists() {
            id = format!("{base}-{n}");
            n += 1;
        }
        let dir = sdir.join(&id);
        private_dir(&dir)?;
        let compression = if Command::new("gzip")
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            "gzip"
        } else {
            "none"
        };
        let mut versions = BTreeMap::new();
        versions.insert("paddock".into(), env!("CARGO_PKG_VERSION").to_string());
        Ok(Builder {
            dir,
            manifest: Manifest {
                format: 1,
                id,
                site: site.to_string(),
                label,
                created: chrono::DateTime::from_timestamp(now_unix, 0)
                    .unwrap_or_default()
                    .to_rfc3339(),
                created_unix: now_unix,
                versions,
                compression: compression.into(),
                entries: Vec::new(),
                branch: None,
                head: None,
                notes: Vec::new(),
            },
            done: false,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn note(&mut self, n: impl Into<String>) {
        self.manifest.notes.push(n.into());
    }

    /// Compress `src` into the snapshot as `<name>[.gz]` and record it.
    pub fn add_file(&mut self, kind: EntryKind, name: &str, src: &Path) -> Res<&mut Entry> {
        let raw_size = std::fs::metadata(src).map_err(|e| io_err(src, e))?.len();
        let gz = self.manifest.compressed();
        let file = if gz {
            format!("{name}.gz")
        } else {
            name.to_string()
        };
        let dst = self.dir.join(&file);
        if gz {
            gzip_file(src, &dst)?;
        } else {
            std::fs::copy(src, &dst).map_err(|e| io_err(&dst, e))?;
        }
        chmod(&dst, 0o600);
        let size = std::fs::metadata(&dst).map_err(|e| io_err(&dst, e))?.len();
        let sha256 = sha256_file(&dst)?;
        self.manifest.entries.push(Entry {
            kind,
            file,
            size,
            raw_size,
            sha256,
            engine: None,
            db: None,
            port: None,
        });
        Ok(self.manifest.entries.last_mut().unwrap())
    }

    pub fn finish(mut self) -> Res<Manifest> {
        let path = self.dir.join("manifest.json");
        let body = serde_json::to_vec_pretty(&self.manifest).map_err(|e| e.to_string())?;
        std::fs::write(&path, body).map_err(|e| io_err(&path, e))?;
        chmod(&path, 0o600);
        self.done = true;
        Ok(self.manifest.clone())
    }
}

impl Drop for Builder {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

// ------------------------------------------------------- store: read side

pub fn load(root: &Path, site: &str, id: &str) -> Res<Manifest> {
    let path = site_dir(root, site).join(id).join("manifest.json");
    let raw = std::fs::read(&path).map_err(|e| io_err(&path, e))?;
    serde_json::from_slice(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Snapshots of one site, oldest first. Unreadable directories are skipped.
pub fn list_site(root: &Path, site: &str) -> Vec<Manifest> {
    let mut out: Vec<Manifest> = std::fs::read_dir(site_dir(root, site))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|id| load(root, site, &id).ok())
        .collect();
    out.sort_by(|a, b| (a.created_unix, &a.id).cmp(&(b.created_unix, &b.id)));
    out
}

/// Sites that have at least one snapshot directory.
pub fn sites_with_snapshots(root: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    v.sort();
    v
}

/// `latest`, an exact id, or an unambiguous id prefix.
pub fn resolve_id(root: &Path, site: &str, want: &str) -> Res<String> {
    let all = list_site(root, site);
    if want == "latest" {
        return all
            .last()
            .map(|m| m.id.clone())
            .ok_or_else(|| format!("`{site}` has no snapshots"));
    }
    if let Some(m) = all.iter().find(|m| m.id == want) {
        return Ok(m.id.clone());
    }
    let hits: Vec<_> = all.iter().filter(|m| m.id.starts_with(want)).collect();
    match hits.as_slice() {
        [one] => Ok(one.id.clone()),
        [] => Err(format!("no snapshot `{want}` for `{site}`")),
        _ => Err(format!(
            "`{want}` matches several snapshots; be more specific"
        )),
    }
}

/// Check every stored file against the manifest. Returns the problems found.
pub fn verify(root: &Path, m: &Manifest) -> Vec<String> {
    let dir = site_dir(root, &m.site).join(&m.id);
    let mut problems = Vec::new();
    for e in &m.entries {
        let p = dir.join(&e.file);
        match sha256_file(&p) {
            Ok(h) if h == e.sha256 => {}
            Ok(_) => problems.push(format!("{}: checksum mismatch", e.file)),
            Err(err) => problems.push(format!("{}: {err}", e.file)),
        }
    }
    problems
}

pub fn delete(root: &Path, site: &str, id: &str) -> Res<()> {
    if !crate::paths::safe_component(site) || !crate::paths::safe_component(id) {
        return Err("unusable snapshot name".into());
    }
    let dir = site_dir(root, site).join(id);
    std::fs::remove_dir_all(&dir).map_err(|e| io_err(&dir, e))
}

// ------------------------------------------------------------------- prune

#[derive(Debug, Clone)]
pub struct PruneItem {
    pub id: String,
    pub size: u64,
    pub created_unix: i64,
}

/// Which snapshots to delete: keep at most `keep` (min 1) newest, then, if the
/// survivors exceed `max_bytes`, drop the oldest until under the cap. The newest
/// snapshot and anything in `protect` are never chosen.
pub fn prune_plan(
    items: &[PruneItem],
    keep: usize,
    max_bytes: Option<u64>,
    protect: &[&str],
) -> Vec<String> {
    let keep = keep.max(1);
    let mut sorted: Vec<&PruneItem> = items.iter().collect();
    sorted.sort_by(|a, b| (b.created_unix, &b.id).cmp(&(a.created_unix, &a.id)));
    let mut doomed = Vec::new();
    let mut kept: Vec<&PruneItem> = Vec::new();
    for (i, it) in sorted.iter().enumerate() {
        if i < keep || protect.contains(&it.id.as_str()) {
            kept.push(it);
        } else {
            doomed.push(it.id.clone());
        }
    }
    if let Some(cap) = max_bytes {
        let mut total: u64 = kept.iter().map(|i| i.size).sum();
        // kept is newest-first; walk from the oldest end.
        for it in kept.iter().skip(1).rev() {
            if total <= cap {
                break;
            }
            if protect.contains(&it.id.as_str()) {
                continue;
            }
            total -= it.size;
            doomed.push(it.id.clone());
        }
    }
    doomed
}

/// Apply [`prune_plan`] to a site on disk; returns the deleted ids.
pub fn prune_site(
    root: &Path,
    site: &str,
    keep: usize,
    max_bytes: Option<u64>,
    protect: &[&str],
) -> Res<Vec<String>> {
    let items: Vec<PruneItem> = list_site(root, site)
        .iter()
        .map(|m| PruneItem {
            id: m.id.clone(),
            size: m.total_size(),
            created_unix: m.created_unix,
        })
        .collect();
    let doomed = prune_plan(&items, keep, max_bytes, protect);
    for id in &doomed {
        delete(root, site, id)?;
    }
    Ok(doomed)
}

// ---------------------------------------------------------------- settings

/// `~/.paddock/snapshots/settings.toml`. Kept out of `config.toml` on purpose:
/// an older daemon rewriting that file would drop keys it doesn't know.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Snapshot before destructive worktree operations, for every site.
    pub auto: bool,
    /// Per-site override of `auto`.
    pub auto_sites: BTreeMap<String, bool>,
    /// `"daily"` or absent (off).
    pub schedule: Option<String>,
    /// Snapshots kept per site by `prune` and the scheduled job.
    pub keep: usize,
    /// Total size cap per site, MB.
    pub max_total_mb: u64,
    /// The scheduled job skips a database whose dump exceeds this, MB.
    pub max_dump_mb: u64,
    pub last_run_unix: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            auto: false,
            auto_sites: BTreeMap::new(),
            schedule: None,
            keep: 7,
            max_total_mb: 2048,
            max_dump_mb: 1024,
            last_run_unix: 0,
        }
    }
}

impl Settings {
    pub fn path(root: &Path) -> PathBuf {
        root.join("settings.toml")
    }

    pub fn load(root: &Path) -> Settings {
        std::fs::read_to_string(Self::path(root))
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> Res<()> {
        private_dir(root)?;
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::config::atomic_write(&Self::path(root), body.as_bytes()).map_err(|e| e.to_string())
    }

    pub fn auto_for(&self, site: &str) -> bool {
        self.auto_sites.get(site).copied().unwrap_or(self.auto)
    }

    pub fn scheduled(&self) -> bool {
        self.schedule.as_deref() == Some("daily")
    }

    pub fn max_total_bytes(&self) -> Option<u64> {
        (self.max_total_mb > 0).then(|| self.max_total_mb * 1024 * 1024)
    }
}

/// True when a daily job last run at `last` is due at `now`.
pub fn schedule_due(last: i64, now: i64) -> bool {
    now - last >= 23 * 3600
}

// ------------------------------------------------------------ db detection

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbTarget {
    /// `postgres` | `mysql` | `sqlite`.
    pub engine: String,
    /// Database name, or (sqlite) the absolute file path.
    pub name: String,
    pub port: Option<u16>,
}

/// One key's value from dotenv text: first non-comment match wins; quotes and
/// (for unquoted values) trailing ` # comment` are stripped.
pub fn parse_env_key(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        if line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix(key) else {
            continue;
        };
        let Some(value) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = value.trim();
        let value = if let Some(v) = value.strip_prefix('"') {
            v.split('"').next().unwrap_or("").to_string()
        } else if let Some(v) = value.strip_prefix('\'') {
            v.split('\'').next().unwrap_or("").to_string()
        } else {
            value.split(" #").next().unwrap_or("").trim().to_string()
        };
        return Some(value);
    }
    None
}

/// The database a project uses, from its `.env` (and, for a branch-aware site,
/// the link's base database/port). `None` when it has none we can snapshot.
pub fn detect_db(
    project: &Path,
    link_database: Option<&str>,
    link_port: Option<u16>,
) -> Option<DbTarget> {
    let env = std::fs::read_to_string(project.join(".env")).unwrap_or_default();
    let get = |k: &str| parse_env_key(&env, k).filter(|v| !v.is_empty());
    let url = crate::dburl::from_env(get).map(|(_, u)| u);
    let conn = get("DB_CONNECTION").map(|c| c.to_lowercase());
    let engine = match conn.as_deref() {
        Some("pgsql" | "postgres" | "postgresql") => "postgres",
        Some("mysql" | "mariadb") => "mysql",
        Some("sqlite") => "sqlite",
        Some(_) => return None,
        // A site configured only through DATABASE_URL.
        None if url.is_some() => url.as_ref().map_or("postgres", |u| u.engine()),
        None if link_database.is_some() => "postgres",
        // Laravel 11+ defaults to sqlite when nothing is configured.
        None if project.join("database/database.sqlite").is_file() => "sqlite",
        None => return None,
    };
    if engine == "sqlite" {
        let raw = get("DB_DATABASE").unwrap_or_else(|| "database/database.sqlite".into());
        if raw == ":memory:" {
            return None;
        }
        let p = PathBuf::from(&raw);
        let abs = if p.is_absolute() { p } else { project.join(p) };
        return Some(DbTarget {
            engine: "sqlite".into(),
            name: abs.to_string_lossy().into_owned(),
            port: None,
        });
    }
    let name = link_database
        .map(str::to_string)
        .or_else(|| get("DB_DATABASE"))
        .or_else(|| {
            url.as_ref()
                .map(|u| u.database.clone())
                .filter(|d| !d.is_empty())
        })?;
    let port = link_port
        .or_else(|| get("DB_PORT").and_then(|p| p.parse().ok()))
        .or_else(|| url.as_ref().and_then(|u| u.port));
    Some(DbTarget {
        engine: engine.into(),
        name,
        port,
    })
}

/// Opt-in listing of `storage/app` (relative path, size) — names only, capped.
pub fn storage_listing(project: &Path) -> String {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if out.len() >= 20_000 {
                return;
            }
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap_or(&p).display().to_string();
            if ft.is_dir() {
                walk(base, &p, out);
            } else if ft.is_file() {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(format!("{rel}\t{size}"));
            }
        }
    }
    let base = project.join("storage/app");
    let mut lines = Vec::new();
    walk(&base, &base, &mut lines);
    lines.join("\n")
}

// ------------------------------------------------------------ orchestration

/// The server-backed half of a snapshot. `target.engine` is `postgres`/`mysql`.
pub trait DbOps {
    /// Write a plain-SQL dump of the database to `out`.
    fn dump(&self, target: &DbTarget, out: &Path) -> Res<()>;
    /// Load a plain-SQL dump into the database — atomically where the engine
    /// allows (Postgres: load into a temp database, then swap by rename; MySQL
    /// has no database rename, so it reloads in place).
    fn restore(&self, target: &DbTarget, dump: &Path) -> Res<String>;
}

pub struct Site<'a> {
    pub name: &'a str,
    pub project: &'a Path,
    pub db: Option<DbTarget>,
}

pub struct CreateOpts<'a> {
    pub label: Option<&'a str>,
    pub include_storage: bool,
    /// Read the project's `.env` into the snapshot. Off for hooks that have no
    /// real project directory (never point `project` at a guessable path).
    pub include_env: bool,
    /// Also tar the project's uncommitted files (never `.env`: that has its own entry).
    pub include_files: bool,
    /// Disk cap in bytes for the raw dump and for the files tar (0 = none).
    pub max_bytes: u64,
    pub now_unix: i64,
}

/// Take a snapshot. A database dump failing fails the whole snapshot (a
/// snapshot that silently lacks the data is worse than none).
pub fn create(root: &Path, site: &Site, opts: &CreateOpts, ops: &dyn DbOps) -> Res<Manifest> {
    let mut b = Builder::begin(root, site.name, opts.label, opts.now_unix)?;
    let tmp = b.dir().join(".tmp");
    private_dir(&tmp)?;

    if let Some(t) = &site.db {
        let raw = tmp.join("db.sql");
        let mut stored_db = t.name.clone();
        if t.engine == "sqlite" {
            sqlite_copy(Path::new(&t.name), &raw, &mut b)?;
            if let Ok(rel) = Path::new(&t.name).strip_prefix(site.project) {
                stored_db = rel.to_string_lossy().into_owned();
            }
        } else {
            ops.dump(t, &raw)
                .map_err(|e| format!("dumping `{}`: {e}", t.name))?;
            let size = std::fs::metadata(&raw).map(|m| m.len()).unwrap_or(0);
            if opts.max_bytes > 0 && size > opts.max_bytes {
                return Err(format!(
                    "dump of `{}` is {} MB, over the {} MB cap; nothing was stored",
                    t.name,
                    size >> 20,
                    opts.max_bytes >> 20
                ));
            }
        }
        let name = if t.engine == "sqlite" {
            "database.sqlite"
        } else {
            "database.sql"
        };
        let e = b.add_file(EntryKind::Database, name, &raw)?;
        e.engine = Some(t.engine.clone());
        e.db = Some(stored_db);
        e.port = t.port;
        let _ = std::fs::remove_file(&raw);
    }

    if opts.include_env {
        let env = site.project.join(".env");
        if env.is_file() {
            b.add_file(EntryKind::Env, "dotenv", &env)?;
        }
    }

    (b.manifest.branch, b.manifest.head) = git_state(site.project);
    if opts.include_files {
        match files_tar(site.project, &tmp.join("files.tar"), opts.max_bytes)? {
            Some(n) => {
                b.add_file(EntryKind::Files, "files.tar", &tmp.join("files.tar"))?;
                b.note(format!("{n} uncommitted file(s)"));
            }
            None => b.note("no uncommitted files to save"),
        }
    }

    if opts.include_storage {
        let listing = tmp.join("storage.txt");
        std::fs::write(&listing, storage_listing(site.project)).map_err(|e| io_err(&listing, e))?;
        b.add_file(EntryKind::StorageListing, "storage-listing.txt", &listing)?;
    }

    let _ = std::fs::remove_dir_all(&tmp);
    if b.manifest.entries.is_empty() {
        return Err(format!(
            "nothing to snapshot for `{}` (no database detected and no .env)",
            site.name
        ));
    }
    b.finish()
}

fn sqlite_copy(src: &Path, dst: &Path, b: &mut Builder) -> Res<()> {
    if !src.is_file() {
        return Err(format!("sqlite database {} not found", src.display()));
    }
    // Prefer SQLite's own online backup (consistent under WAL); else a file copy.
    let ok = Command::new("sqlite3")
        .arg(src)
        .arg(format!(".backup '{}'", dst.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && dst.is_file() {
        return Ok(());
    }
    let wal = PathBuf::from(format!("{}-wal", src.display()));
    if wal.is_file() {
        b.note("sqlite3 not available and a -wal file exists: the copy may miss recent writes");
    }
    std::fs::copy(src, dst).map_err(|e| io_err(src, e))?;
    Ok(())
}

pub struct RestoreOpts {
    pub restore_db: bool,
    pub restore_env: bool,
    pub restore_files: bool,
    /// Continue even if the pre-restore snapshot can't be taken.
    pub force: bool,
    pub now_unix: i64,
}

#[derive(Debug)]
pub struct Restored {
    pub pre_restore: Option<String>,
    pub messages: Vec<String>,
}

/// Restore snapshot `id`. Order: verify checksums, auto-snapshot the current
/// state as `pre-restore` (abort if that fails unless `force`), then restore.
pub fn restore(
    root: &Path,
    site: &Site,
    id: &str,
    opts: &RestoreOpts,
    ops: &dyn DbOps,
) -> Res<Restored> {
    let m = load(root, site.name, id)?;
    let problems = verify(root, &m);
    if !problems.is_empty() {
        return Err(format!(
            "snapshot {id} failed verification, nothing was changed: {}",
            problems.join("; ")
        ));
    }
    let dir = site_dir(root, site.name).join(&m.id);

    // The target of each database entry is what the snapshot recorded.
    let db_entries: Vec<&Entry> = m
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::Database && opts.restore_db)
        .collect();
    let env_entry = m
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::Env && opts.restore_env);
    let files_entry = m
        .entries
        .iter()
        .find(|e| e.kind == EntryKind::Files && opts.restore_files);
    if db_entries.is_empty() && env_entry.is_none() && files_entry.is_none() {
        return Err("snapshot has nothing matching what was asked to restore".into());
    }

    // Safety net first.
    let pre_site = Site {
        name: site.name,
        project: site.project,
        db: site.db.clone().or_else(|| {
            db_entries.first().and_then(|e| {
                Some(DbTarget {
                    engine: e.engine.clone()?,
                    name: resolve_db(site.project, e),
                    port: e.port,
                })
            })
        }),
    };
    let mut out = Restored {
        pre_restore: None,
        messages: Vec::new(),
    };
    let co = CreateOpts {
        label: Some("pre-restore"),
        include_storage: false,
        include_env: true,
        include_files: opts.restore_files,
        max_bytes: 0,
        now_unix: opts.now_unix,
    };
    match create(root, &pre_site, &co, ops) {
        Ok(pre) => out.pre_restore = Some(pre.id),
        Err(e) if opts.force => out
            .messages
            .push(format!("warning: no pre-restore snapshot ({e}); continuing (--force)")),
        Err(e) => {
            return Err(format!(
                "could not take the pre-restore snapshot, nothing was changed: {e} (pass --force to restore anyway)"
            ))
        }
    }

    // Stage inside the (0700, user-owned) snapshot store, never the shared temp dir.
    let tmp = make_staging(&site_dir(root, site.name))?;
    let result = (|| -> Res<()> {
        for e in &db_entries {
            let raw = tmp.join("db.restore");
            gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
            let engine = e.engine.clone().unwrap_or_default();
            if engine == "sqlite" {
                let target = PathBuf::from(resolve_db(site.project, e));
                // The target must stay inside the project with no symlinked parts.
                check_dest_in_project(site.project, &target)?;
                let staged = PathBuf::from(format!("{}.pdk-{}", target.display(), random_suffix()));
                copy_into_new(&raw, &staged)?;
                if let Err(er) = check_dest_in_project(site.project, &target) {
                    let _ = std::fs::remove_file(&staged);
                    return Err(er);
                }
                // A stale WAL would be replayed over the restored file.
                for ext in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(format!("{}{ext}", target.display()));
                }
                if let Err(er) = std::fs::rename(&staged, &target) {
                    let _ = std::fs::remove_file(&staged);
                    return Err(io_err(&target, er));
                }
                out.messages
                    .push(format!("restored sqlite database {}", target.display()));
            } else {
                let t = DbTarget {
                    engine,
                    name: e.db.clone().unwrap_or_default(),
                    port: e.port,
                };
                out.messages.push(ops.restore(&t, &raw)?);
            }
            let _ = std::fs::remove_file(&raw);
        }
        if let Some(e) = files_entry {
            let raw = tmp.join("files.restore.tar");
            gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
            let n = untar_into(&raw, site.project)?;
            out.messages
                .push(format!("restored {n} uncommitted file(s)"));
        }
        if let Some(e) = env_entry {
            let raw = tmp.join("dotenv.restore");
            gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
            let bytes = std::fs::read(&raw).map_err(|er| io_err(&raw, er))?;
            write_in_project(site.project, &site.project.join(".env"), &bytes)?;
            out.messages.push("restored .env (mode 0600)".into());
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result.map_err(|e| {
        format!(
            "{e} — the state before the restore is in snapshot {}",
            out.pre_restore.as_deref().unwrap_or("(none)")
        )
    })?;
    Ok(out)
}

fn resolve_db(project: &Path, e: &Entry) -> String {
    let db = e.db.clone().unwrap_or_default();
    if e.engine.as_deref() == Some("sqlite") && Path::new(&db).is_relative() {
        project.join(db).to_string_lossy().into_owned()
    } else {
        db
    }
}

// ------------------------------------------------- uncommitted files + clone

fn git_out(project: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(args)
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !t.is_empty()).then_some(t)
}

/// (branch, HEAD commit) of the project's repo; `None`s outside git (branch also when detached).
pub fn git_state(project: &Path) -> (Option<String>, Option<String>) {
    (
        git_out(project, &["symbolic-ref", "--short", "-q", "HEAD"]),
        git_out(project, &["rev-parse", "HEAD"]),
    )
}

/// Tar the project's modified and untracked files (git's own ignore rules, so
/// `.env`, `vendor/` and friends stay out) into `out`. `Ok(None)` when there are
/// none. Fails before writing when their total size is over `max_bytes` (0 = no cap).
pub fn files_tar(project: &Path, out: &Path, max_bytes: u64) -> Res<Option<usize>> {
    let o = Command::new("git")
        .arg("-C")
        .arg(project)
        .args(["ls-files", "-z", "-m", "-o", "--exclude-standard"])
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    if !o.status.success() {
        return Err("not a git repository, so uncommitted files can't be listed".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let (mut list, mut total) = (Vec::new(), 0u64);
    for name in o.stdout.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let rel = String::from_utf8_lossy(name).into_owned();
        // `-m` also lists deleted files; keep only what exists (files and symlinks).
        let Ok(md) = std::fs::symlink_metadata(project.join(&rel)) else {
            continue;
        };
        if md.is_dir() || rel == ".env" || !seen.insert(rel) {
            continue;
        }
        total += md.len();
        list.extend_from_slice(name);
        list.push(0);
    }
    if seen.is_empty() {
        return Ok(None);
    }
    if max_bytes > 0 && total > max_bytes {
        return Err(format!(
            "uncommitted files are {} MB, over the {} MB cap (commit or ignore some, or raise the cap)",
            total >> 20,
            max_bytes >> 20
        ));
    }
    let listf = out.with_extension("list");
    std::fs::write(&listf, &list).map_err(|e| io_err(&listf, e))?;
    let st = Command::new("tar")
        .arg("-cf")
        .arg(out)
        .arg("-C")
        .arg(project)
        .args(["--null", "-T"])
        .arg(&listf)
        .stderr(Stdio::null())
        .status();
    let _ = std::fs::remove_file(&listf);
    match st {
        Ok(s) if s.success() => Ok(Some(seen.len())),
        _ => Err("tar failed while saving uncommitted files".into()),
    }
}

/// Reject archive entry names that could land outside the project.
fn tar_name_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.chars().any(|c| c.is_control())
        && !name.split('/').any(|c| c == "..")
}

/// Extract a [`files_tar`] archive into `project`; every entry is checked first
/// (relative, no `..`, no symlinked parent directory). Returns the entry count.
pub fn untar_into(tar: &Path, project: &Path) -> Res<usize> {
    let l = Command::new("tar")
        .arg("-tf")
        .arg(tar)
        .output()
        .map_err(|e| format!("running tar: {e}"))?;
    if !l.status.success() {
        return Err("tar could not read the files archive".into());
    }
    let text = String::from_utf8_lossy(&l.stdout);
    let names: Vec<&str> = text.lines().filter(|n| !n.ends_with('/')).collect();
    for n in &names {
        if !tar_name_ok(n) {
            return Err(format!(
                "files archive has an unsafe path `{n}`; nothing restored"
            ));
        }
        check_dest_in_project(project, &project.join(n))?;
    }
    let st = Command::new("tar")
        .arg("-xf")
        .arg(tar)
        .arg("-C")
        .arg(project)
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("running tar: {e}"))?;
    if st.success() {
        Ok(names.len())
    } else {
        Err("tar failed while restoring uncommitted files".into())
    }
}

pub struct CloneOpts<'a> {
    /// The new site's project directory (already checked out).
    pub dest_project: &'a Path,
    /// Database name for the copy (Postgres/MySQL snapshots); must not exist yet.
    pub new_db: Option<&'a str>,
    /// Applied to the snapshot's `.env` (APP_URL, DB_DATABASE ...).
    pub env_edits: &'a [crate::worktree::EnvEdit],
}

/// Materialise snapshot `id` of `site` into a *different* project and database:
/// files, database, `.env`. The source site and its database are never touched.
pub fn clone_into(
    root: &Path,
    site: &str,
    id: &str,
    o: &CloneOpts,
    ops: &dyn DbOps,
) -> Res<Vec<String>> {
    let m = load(root, site, id)?;
    let problems = verify(root, &m);
    if !problems.is_empty() {
        return Err(format!(
            "snapshot {id} failed verification: {}",
            problems.join("; ")
        ));
    }
    let dir = site_dir(root, site).join(&m.id);
    let tmp = make_staging(&site_dir(root, site))?;
    let mut msgs = Vec::new();
    let r = (|| -> Res<()> {
        for e in &m.entries {
            let raw = tmp.join(format!("{:?}.clone", e.kind));
            match e.kind {
                EntryKind::Files => {
                    gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
                    let n = untar_into(&raw, o.dest_project)?;
                    msgs.push(format!("restored {n} uncommitted file(s)"));
                }
                EntryKind::Database if e.engine.as_deref() == Some("sqlite") => {
                    gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
                    let target = PathBuf::from(resolve_db(o.dest_project, e));
                    check_dest_in_project(o.dest_project, &target)?;
                    if let Some(p) = target.parent() {
                        std::fs::create_dir_all(p).map_err(|er| io_err(p, er))?;
                    }
                    copy_into_new(&raw, &target)?;
                    msgs.push(format!("restored sqlite database {}", target.display()));
                }
                EntryKind::Database => {
                    let name = o.new_db.ok_or("a new database name is required")?;
                    gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
                    let t = DbTarget {
                        engine: e.engine.clone().unwrap_or_default(),
                        name: name.to_string(),
                        port: e.port,
                    };
                    msgs.push(ops.restore(&t, &raw)?);
                }
                EntryKind::Env => {
                    gunzip_file(&dir.join(&e.file), &raw, m.compressed())?;
                    let text = std::fs::read_to_string(&raw).map_err(|er| io_err(&raw, er))?;
                    let new = crate::worktree::rewrite_env(&text, o.env_edits);
                    write_in_project(o.dest_project, &o.dest_project.join(".env"), new.as_bytes())?;
                    msgs.push("wrote .env (mode 0600)".into());
                }
                EntryKind::StorageListing => {}
            }
            let _ = std::fs::remove_file(&raw);
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    r.map(|_| msgs)
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn tmp() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let d = std::env::temp_dir().join(format!(
            "paddock-snap-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[derive(Default)]
    struct Fake {
        restored: RefCell<Vec<String>>,
        fail_dump: bool,
    }
    impl DbOps for Fake {
        fn dump(&self, t: &DbTarget, out: &Path) -> Res<()> {
            if self.fail_dump {
                return Err("server down".into());
            }
            std::fs::write(out, format!("-- dump of {}\n", t.name)).unwrap();
            Ok(())
        }
        fn restore(&self, t: &DbTarget, dump: &Path) -> Res<String> {
            let body = std::fs::read_to_string(dump).unwrap();
            self.restored.borrow_mut().push(body);
            Ok(format!("restored {}", t.name))
        }
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // Crosses the 55/56/64-byte padding boundaries and streams in pieces.
        let long = vec![b'a'; 1000];
        let mut s = Sha256::new();
        for c in long.chunks(7) {
            s.update(c);
        }
        assert_eq!(s.finish_hex(), sha256_hex(&long));
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn labels_are_sanitised() {
        assert_eq!(
            sanitize_label("Before Upgrade!"),
            Some("before-upgrade".into())
        );
        assert_eq!(sanitize_label("../../x"), Some("x".into()));
        assert_eq!(sanitize_label("  "), None);
    }

    #[test]
    fn env_keys_parse() {
        let t = "# DB_DATABASE=no\nexport DB_CONNECTION=\"pgsql\"\nDB_PORT=5433 # alt\nDB_DATABASE='app'\n";
        assert_eq!(parse_env_key(t, "DB_CONNECTION"), Some("pgsql".into()));
        assert_eq!(parse_env_key(t, "DB_PORT"), Some("5433".into()));
        assert_eq!(parse_env_key(t, "DB_DATABASE"), Some("app".into()));
        assert_eq!(parse_env_key(t, "DB_HOST"), None);
    }

    #[test]
    fn detects_engines() {
        let d = tmp();
        std::fs::write(
            d.join(".env"),
            "DB_CONNECTION=pgsql\nDB_DATABASE=app\nDB_PORT=5433\n",
        )
        .unwrap();
        let t = detect_db(&d, None, None).unwrap();
        assert_eq!(
            (t.engine.as_str(), t.name.as_str(), t.port),
            ("postgres", "app", Some(5433))
        );
        // A branch-aware link wins over .env for name and port.
        let t = detect_db(&d, Some("base"), Some(5500)).unwrap();
        assert_eq!((t.name.as_str(), t.port), ("base", Some(5500)));

        std::fs::write(d.join(".env"), "DB_CONNECTION=sqlite\n").unwrap();
        let t = detect_db(&d, None, None).unwrap();
        assert_eq!(t.engine, "sqlite");
        assert!(t.name.ends_with("database/database.sqlite"));

        std::fs::write(
            d.join(".env"),
            "DB_CONNECTION=sqlite\nDB_DATABASE=:memory:\n",
        )
        .unwrap();
        assert!(detect_db(&d, None, None).is_none());
        std::fs::write(d.join(".env"), "DB_CONNECTION=sqlsrv\n").unwrap();
        assert!(detect_db(&d, None, None).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_database_url_only_sites() {
        let d = tmp();
        std::fs::write(
            d.join(".env"),
            "DATABASE_URL=postgresql://u:p%23w@127.0.0.1:5433/shop?sslmode=disable\n",
        )
        .unwrap();
        let t = detect_db(&d, None, None).unwrap();
        assert_eq!(
            (t.engine.as_str(), t.name.as_str(), t.port),
            ("postgres", "shop", Some(5433))
        );
        std::fs::write(d.join(".env"), "DATABASE_URL=mysql://root@127.0.0.1/blog\n").unwrap();
        let t = detect_db(&d, None, None).unwrap();
        assert_eq!(
            (t.engine.as_str(), t.name.as_str(), t.port),
            ("mysql", "blog", None)
        );
        // DB_* keys still win over a stray URL.
        std::fs::write(
            d.join(".env"),
            "DB_CONNECTION=mysql\nDB_DATABASE=laravel\nDATABASE_URL=postgres://u@h/other\n",
        )
        .unwrap();
        assert_eq!(detect_db(&d, None, None).unwrap().name, "laravel");
        std::fs::write(d.join(".env"), "DATABASE_URL=redis://h/0\n").unwrap();
        assert!(detect_db(&d, None, None).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prune_keeps_newest_n_then_enforces_cap() {
        let it = |id: &str, size, t| PruneItem {
            id: id.into(),
            size,
            created_unix: t,
        };
        let items = vec![
            it("a", 10, 1),
            it("b", 10, 2),
            it("c", 10, 3),
            it("d", 10, 4),
        ];
        assert_eq!(prune_plan(&items, 2, None, &[]), vec!["b", "a"]);
        // Cap of 25 with keep=4: drop oldest until <= 25 -> removes a, then b.
        let mut gone = prune_plan(&items, 4, Some(25), &[]);
        gone.sort();
        assert_eq!(gone, vec!["a", "b"]);
        // The newest is never pruned even if it alone exceeds the cap.
        assert_eq!(prune_plan(&items, 4, Some(1), &[]).len(), 3);
        // Protected snapshots survive both rules.
        let gone = prune_plan(&items, 1, Some(15), &["a"]);
        assert!(!gone.contains(&"a".to_string()) && !gone.contains(&"d".to_string()));
        // keep = 0 behaves as 1.
        assert_eq!(prune_plan(&items, 0, None, &[]).len(), 3);
    }

    #[test]
    fn create_without_include_env_never_reads_the_project_env() {
        let home = tmp();
        let root = home.join("snapshots");
        // A dir that happens to hold a .env (e.g. planted at a guessable path).
        let planted = home.join("planted");
        std::fs::create_dir_all(&planted).unwrap();
        std::fs::write(planted.join(".env"), "APP_KEY=base64:planted-secret\n").unwrap();
        let site = Site {
            name: "app",
            project: &planted,
            db: Some(DbTarget {
                engine: "postgres".into(),
                name: "app".into(),
                port: None,
            }),
        };
        let m = create(
            &root,
            &site,
            &CreateOpts {
                label: None,
                include_storage: false,
                include_env: false,
                include_files: false,
                max_bytes: 0,
                now_unix: 1_700_000_000,
            },
            &Fake::default(),
        )
        .unwrap();
        assert!(m.entries.iter().all(|e| e.kind != EntryKind::Env));
    }

    #[test]
    fn create_verify_corrupt_restore_roundtrip() {
        let home = tmp();
        let root = home.join("snapshots");
        let project = home.join("app");
        std::fs::create_dir_all(project.join("database")).unwrap();
        std::fs::write(
            project.join(".env"),
            "APP_KEY=base64:secret\nDB_CONNECTION=pgsql\nDB_DATABASE=app\n",
        )
        .unwrap();
        let site = Site {
            name: "app",
            project: &project,
            db: detect_db(&project, None, None),
        };
        let ops = Fake::default();
        let m = create(
            &root,
            &site,
            &CreateOpts {
                label: Some("First One"),
                include_storage: false,
                include_env: true,
                include_files: false,
                max_bytes: 0,
                now_unix: 1_700_000_000,
            },
            &ops,
        )
        .unwrap();
        assert!(m.id.ends_with("-first-one"), "{}", m.id);
        assert_eq!(m.entries.len(), 2);
        assert!(verify(&root, &m).is_empty());
        // Secrets never reach the manifest.
        let manifest_text =
            std::fs::read_to_string(root.join("app").join(&m.id).join("manifest.json")).unwrap();
        assert!(!manifest_text.contains("secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let env_file = root.join("app").join(&m.id).join(&m.entries[1].file);
            assert_eq!(
                std::fs::metadata(env_file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // Change the project, restore, and the old .env comes back after a pre-restore snapshot.
        std::fs::write(
            project.join(".env"),
            "CHANGED=1\nDB_CONNECTION=pgsql\nDB_DATABASE=app\n",
        )
        .unwrap();
        let r = restore(
            &root,
            &site,
            &m.id,
            &RestoreOpts {
                restore_db: true,
                restore_env: true,
                restore_files: false,
                force: false,
                now_unix: 1_700_000_100,
            },
            &ops,
        )
        .unwrap();
        assert!(std::fs::read_to_string(project.join(".env"))
            .unwrap()
            .contains("APP_KEY"));
        let pre = r.pre_restore.unwrap();
        assert!(pre.ends_with("-pre-restore"));
        assert!(list_site(&root, "app").len() == 2);
        assert_eq!(ops.restored.borrow().len(), 1);

        // Corrupt a stored file: restore refuses and changes nothing.
        let victim = root.join("app").join(&m.id).join(&m.entries[0].file);
        std::fs::write(&victim, b"garbage").unwrap();
        let before = std::fs::read(project.join(".env")).unwrap();
        let err = restore(
            &root,
            &site,
            &m.id,
            &RestoreOpts {
                restore_db: true,
                restore_env: true,
                restore_files: false,
                force: false,
                now_unix: 1_700_000_200,
            },
            &ops,
        )
        .unwrap_err();
        assert!(err.contains("verification"), "{err}");
        assert_eq!(std::fs::read(project.join(".env")).unwrap(), before);
        assert_eq!(
            list_site(&root, "app").len(),
            2,
            "no pre-restore on a failed verify"
        );

        // Id resolution.
        assert_eq!(resolve_id(&root, "app", "latest").unwrap(), pre);
        assert!(
            resolve_id(&root, "app", &m.id[..12]).is_err(),
            "ambiguous prefix"
        );
        assert_eq!(resolve_id(&root, "app", &m.id).unwrap(), m.id);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn failed_dump_leaves_no_half_snapshot_and_blocks_restore() {
        let home = tmp();
        let root = home.join("snapshots");
        let project = home.join("app");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join(".env"),
            "DB_CONNECTION=mysql\nDB_DATABASE=app\n",
        )
        .unwrap();
        let site = Site {
            name: "app",
            project: &project,
            db: detect_db(&project, None, None),
        };
        let bad = Fake {
            fail_dump: true,
            ..Default::default()
        };
        let err = create(
            &root,
            &site,
            &CreateOpts {
                label: None,
                include_storage: false,
                include_env: true,
                include_files: false,
                max_bytes: 0,
                now_unix: 5,
            },
            &bad,
        )
        .unwrap_err();
        assert!(err.contains("server down"));
        assert!(list_site(&root, "app").is_empty());
        assert_eq!(std::fs::read_dir(root.join("app")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn sqlite_restore_swaps_file_and_clears_wal() {
        let home = tmp();
        let root = home.join("snapshots");
        let project = home.join("lite");
        std::fs::create_dir_all(project.join("database")).unwrap();
        let db = project.join("database/database.sqlite");
        std::fs::write(&db, b"v1").unwrap();
        std::fs::write(project.join(".env"), "DB_CONNECTION=sqlite\n").unwrap();
        let site = Site {
            name: "lite",
            project: &project,
            db: detect_db(&project, None, None),
        };
        let ops = Fake::default();
        // `sqlite3 .backup` refuses a non-database file, exercising the copy fallback.
        let m = create(
            &root,
            &site,
            &CreateOpts {
                label: None,
                include_storage: true,
                include_env: true,
                include_files: false,
                max_bytes: 0,
                now_unix: 10,
            },
            &ops,
        )
        .unwrap();
        assert!(m
            .entries
            .iter()
            .any(|e| e.kind == EntryKind::StorageListing));
        assert_eq!(m.entries[0].db.as_deref(), Some("database/database.sqlite"));
        std::fs::write(&db, b"v2").unwrap();
        std::fs::write(format!("{}-wal", db.display()), b"x").unwrap();
        restore(
            &root,
            &site,
            &m.id,
            &RestoreOpts {
                restore_db: true,
                restore_env: false,
                restore_files: false,
                force: false,
                now_unix: 20,
            },
            &ops,
        )
        .unwrap();
        assert_eq!(std::fs::read(&db).unwrap(), b"v1");
        assert!(!PathBuf::from(format!("{}-wal", db.display())).exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn restore_never_writes_through_symlinks_and_cleans_staging() {
        use std::os::unix::fs::symlink;
        let home = tmp();
        let root = home.join("snapshots");
        let project = home.join("app");
        let outside = home.join("outside");
        std::fs::create_dir_all(project.join("database")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let db = project.join("database/database.sqlite");
        std::fs::write(&db, b"v1").unwrap();
        std::fs::write(project.join(".env"), "DB_CONNECTION=sqlite\nK=1\n").unwrap();
        let site = Site {
            name: "app",
            project: &project,
            db: detect_db(&project, None, None),
        };
        let ops = Fake::default();
        let m = create(
            &root,
            &site,
            &CreateOpts {
                label: None,
                include_storage: false,
                include_env: true,
                include_files: false,
                max_bytes: 0,
                now_unix: 10,
            },
            &ops,
        )
        .unwrap();
        let ro = RestoreOpts {
            restore_db: true,
            restore_env: true,
            restore_files: false,
            force: false,
            now_unix: 20,
        };
        let staging_left = || {
            std::fs::read_dir(root.join("app"))
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".restore-"))
        };

        // .env is a symlink to a file outside the project.
        let victim = outside.join("victim");
        std::fs::write(&victim, "ORIGINAL").unwrap();
        std::fs::remove_file(project.join(".env")).unwrap();
        symlink(&victim, project.join(".env")).unwrap();
        let err = restore(&root, &site, &m.id, &ro, &ops).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ORIGINAL");
        assert!(!staging_left(), "staging dir must be cleaned on failure");
        std::fs::remove_file(project.join(".env")).unwrap();
        std::fs::write(project.join(".env"), "DB_CONNECTION=sqlite\n").unwrap();

        // The sqlite file itself is a symlink out of the project.
        std::fs::remove_file(&db).unwrap();
        symlink(outside.join("target.sqlite"), &db).unwrap();
        let ro = RestoreOpts { force: true, ..ro };
        let err = restore(&root, &site, &m.id, &ro, &ops).unwrap_err();
        assert!(err.contains("symlink"), "{err}");
        assert!(!outside.join("target.sqlite").exists());
        assert_eq!(
            std::fs::read_dir(&outside).unwrap().count(),
            1,
            "nothing new outside"
        );
        std::fs::remove_file(&db).unwrap();

        // A parent directory of the sqlite file is a symlink.
        std::fs::remove_dir_all(project.join("database")).unwrap();
        symlink(&outside, project.join("database")).unwrap();
        std::fs::write(project.join(".env"), "DB_CONNECTION=sqlite\n").unwrap();
        assert!(restore(&root, &site, &m.id, &ro, &ops).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        assert!(!staging_left());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[cfg(unix)]
    #[test]
    fn hardened_primitives() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = tmp();
        // create_private_file refuses an existing symlink, even a dangling one.
        let victim = d.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        symlink(&victim, d.join("link")).unwrap();
        assert!(create_private_file(&d.join("link")).is_err());
        symlink(d.join("nowhere"), d.join("dangling")).unwrap();
        assert!(create_private_file(&d.join("dangling")).is_err());
        assert!(!d.join("nowhere").exists());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        let f = d.join("new");
        drop(create_private_file(&f).unwrap());
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Staging dirs are fresh, 0700, distinct, and live in the given parent.
        let a = make_staging(&d).unwrap();
        let b = make_staging(&d).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with(&d));
        assert_eq!(
            std::fs::metadata(&a).unwrap().permissions().mode() & 0o777,
            0o700
        );

        // Destination checks.
        let proj = d.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        assert!(check_dest_in_project(&proj, &proj.join(".env")).is_ok());
        assert!(check_dest_in_project(&proj, &d.join("elsewhere")).is_err());
        assert!(check_dest_in_project(&proj, &proj.join("../x")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn settings_round_trip_and_auto_override() {
        let root = tmp();
        let mut s = Settings::load(&root);
        assert!(!s.auto_for("x") && !s.scheduled());
        s.auto = true;
        s.auto_sites.insert("y".into(), false);
        s.schedule = Some("daily".into());
        s.save(&root).unwrap();
        let s = Settings::load(&root);
        assert!(s.auto_for("x") && !s.auto_for("y") && s.scheduled());
        assert!(schedule_due(0, 100_000) && !schedule_due(100_000, 100_100));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn files_and_clone_round_trip() {
        let root = tmp();
        let proj = tmp();
        let sh = |a: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&proj)
                .args(a)
                .output()
                .unwrap()
                .status
                .success())
        };
        sh(&["init", "-q"]);
        sh(&["config", "user.email", "t@t"]);
        sh(&["config", "user.name", "t"]);
        std::fs::write(proj.join(".gitignore"), "vendor/\n.env\n").unwrap();
        std::fs::write(proj.join("a.php"), "one").unwrap();
        sh(&["add", "."]);
        sh(&["commit", "-qm", "init"]);
        std::fs::write(proj.join("a.php"), "two").unwrap(); // modified
        std::fs::write(proj.join("new.txt"), "n").unwrap(); // untracked
        std::fs::create_dir_all(proj.join("vendor")).unwrap();
        std::fs::write(proj.join("vendor/x"), "ignored").unwrap();
        std::fs::write(proj.join(".env"), "APP_URL=http://old\nSECRET=s3\n").unwrap();

        let fake = Fake::default();
        let site = Site {
            name: "s",
            project: &proj,
            db: None,
        };
        let mut co = CreateOpts {
            label: None,
            include_storage: false,
            include_env: true,
            include_files: true,
            max_bytes: 0,
            now_unix: 1_700_000_000,
        };
        let m = create(&root, &site, &co, &fake).unwrap();
        assert!(m.head.is_some() && m.branch.is_some());
        assert!(m.entries.iter().any(|e| e.kind == EntryKind::Files));
        assert!(m.notes.iter().any(|n| n.contains("2 uncommitted")));

        // The cap is enforced before anything is stored.
        co.now_unix += 1;
        co.max_bytes = 1;
        assert!(create(&root, &site, &co, &fake)
            .unwrap_err()
            .contains("over the"));

        // Clone into a fresh directory: files + rewritten .env, source untouched.
        let dest = tmp();
        let edits = [crate::worktree::EnvEdit {
            key: "APP_URL",
            value: "http://new".into(),
            append: true,
        }];
        let o = CloneOpts {
            dest_project: &dest,
            new_db: None,
            env_edits: &edits,
        };
        let msgs = clone_into(&root, "s", &m.id, &o, &fake).unwrap();
        assert!(msgs.iter().any(|x| x.contains("2 uncommitted")));
        assert_eq!(std::fs::read_to_string(dest.join("a.php")).unwrap(), "two");
        assert!(!dest.join("vendor").exists());
        let env = std::fs::read_to_string(dest.join(".env")).unwrap();
        assert!(env.contains("APP_URL=http://new") && env.contains("SECRET=s3"));
        assert!(std::fs::read_to_string(proj.join(".env"))
            .unwrap()
            .contains("http://old"));

        // Restoring files puts the modified file back.
        std::fs::write(proj.join("a.php"), "three").unwrap();
        let ro = RestoreOpts {
            restore_db: false,
            restore_env: false,
            restore_files: true,
            force: false,
            now_unix: 1_700_000_100,
        };
        restore(&root, &site, &m.id, &ro, &fake).unwrap();
        assert_eq!(std::fs::read_to_string(proj.join("a.php")).unwrap(), "two");

        assert!(tar_name_ok("a/b.txt"));
        assert!(!tar_name_ok("../x") && !tar_name_ok("/etc/x") && !tar_name_ok("a/../b"));
        for d in [root, proj, dest] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}
