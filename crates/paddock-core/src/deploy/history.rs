//! The local deploy history: `~/.paddock/deploys.jsonl`, append-only, one JSON
//! object per line, mode 0600. It records what was asked and what came back:
//! never a token, never an env value. When it grows past [`MAX_BYTES`] it is
//! rotated to `deploys.jsonl.1` (one generation is kept), so it can't grow
//! without bound.

use std::io::Write;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::clean_text;
use crate::{CoreError, Result};

pub const MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub ts: String,
    pub site: String,
    pub target: String,
    pub provider: String,
    pub remote: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    /// `triggered`, `succeeded`, `failed`, `aborted` or `error`.
    pub result: String,
    #[serde(default)]
    pub deployment_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// The OS user who confirmed it.
    #[serde(default)]
    pub user: Option<String>,
    /// A short, cleaned note (an error summary). Capped.
    #[serde(default)]
    pub message: Option<String>,
}

impl Record {
    /// Cap and clean every free-text field, whatever the caller passed.
    fn tidy(mut self) -> Record {
        self.message = self.message.map(|m| clean_text(&m, 200));
        self.url = self.url.map(|u| clean_text(&u, 300));
        self.deployment_id = self.deployment_id.map(|u| clean_text(&u, 80));
        self.commit = self.commit.map(|u| clean_text(&u, 64));
        self.branch = self.branch.map(|u| clean_text(&u, 120));
        self
    }

    pub fn now() -> String {
        chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    pub fn current_user() -> Option<String> {
        ["USER", "USERNAME", "LOGNAME"]
            .iter()
            .find_map(|k| std::env::var(k).ok())
            .map(|u| clean_text(&u, 64))
            .filter(|u| !u.is_empty())
    }
}

pub fn path(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("deploys.jsonl"))
}

fn rotated(p: &std::path::Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".1");
    PathBuf::from(s)
}

pub fn append(home: Option<&str>, rec: Record) -> Result<()> {
    let p = path(home)?;
    if let Some(dir) = p.parent() {
        crate::config::create_private_dir(dir)?;
    }
    if std::fs::metadata(&p).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::rename(&p, rotated(&p));
    }
    let mut line = serde_json::to_string(&rec.tidy())?;
    line.push('\n');
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&p).map_err(|e| CoreError::io(&p, e))?;
    f.write_all(line.as_bytes())
        .map_err(|e| CoreError::io(&p, e))
}

/// Newest first. Unreadable lines are skipped; `site` filters.
pub fn read(home: Option<&str>, site: Option<&str>, limit: usize) -> Result<Vec<Record>> {
    let p = path(home)?;
    let mut all = Vec::new();
    for f in [rotated(&p), p] {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        all.extend(
            text.lines()
                .filter(|l| l.len() < 8192)
                .filter_map(|l| serde_json::from_str::<Record>(l).ok())
                .filter(|r| site.is_none_or(|s| r.site == s)),
        );
    }
    all.reverse();
    all.truncate(limit);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(i: usize) -> Record {
        Record {
            ts: Record::now(),
            site: "shop".into(),
            target: "prod".into(),
            provider: "dply".into(),
            remote: "shop".into(),
            result: "triggered".into(),
            message: Some(format!("run {i}\u{7}")),
            ..Default::default()
        }
    }

    #[test]
    fn appends_filters_cleans_and_rotates() {
        let home = std::env::temp_dir().join(format!("paddock-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let h = home.to_str().unwrap();
        for i in 0..3 {
            append(Some(h), rec(i)).unwrap();
        }
        let mut other = rec(9);
        other.site = "blog".into();
        append(Some(h), other).unwrap();
        let shop = read(Some(h), Some("shop"), 10).unwrap();
        assert_eq!(shop.len(), 3);
        assert_eq!(
            shop[0].message.as_deref(),
            Some("run 2"),
            "newest first, control chars gone"
        );
        assert_eq!(read(Some(h), None, 2).unwrap().len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let m = std::fs::metadata(path(Some(h)).unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(m & 0o777, 0o600);
        }
        // Rotation: pad the file past the cap, then append once more.
        let p = path(Some(h)).unwrap();
        let pad = format!("{}\n", "x".repeat(1000));
        let mut big = String::new();
        while (big.len() as u64) < MAX_BYTES + 10 {
            big.push_str(&pad);
        }
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(big.as_bytes()).unwrap();
        append(Some(h), rec(100)).unwrap();
        assert!(rotated(&p).is_file());
        assert!(std::fs::metadata(&p).unwrap().len() < 2048);
        assert_eq!(
            read(Some(h), Some("shop"), 100).unwrap()[0]
                .message
                .as_deref(),
            Some("run 100")
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
