//! Update-channel logic: versions, release parsing and channel selection.
//!
//! Pure and offline: the HTTP fetch lives in the `paddock` binary behind the
//! `update-check` feature. Nothing here downloads or runs anything.

use std::cmp::Ordering;

use serde::Deserialize;

/// GitHub `owner/repo` whose Releases the update check reads. Placeholder:
/// change this one constant when the real repository is settled.
pub const RELEASES_REPO: &str = "shaferllc/dply-local";

/// The GitHub API URL listing the repo's releases.
pub fn releases_api_url() -> String {
    format!("https://api.github.com/repos/{RELEASES_REPO}/releases?per_page=30")
}

/// The human-facing releases page.
pub fn releases_page_url() -> String {
    format!("https://github.com/{RELEASES_REPO}/releases")
}

/// True when `PADDOCK_NO_UPDATE_CHECK` is `1`/`true`/`yes`.
pub fn check_disabled() -> bool {
    crate::env::var("PADDOCK_NO_UPDATE_CHECK")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Beta,
}

impl Channel {
    pub fn parse(s: &str) -> Option<Channel> {
        match s.trim().to_lowercase().as_str() {
            "stable" => Some(Channel::Stable),
            "beta" => Some(Channel::Beta),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Beta => "beta",
        }
    }
    /// The configured channel; unknown or missing values mean stable.
    pub fn from_config(raw: Option<&str>) -> Channel {
        raw.and_then(Channel::parse).unwrap_or(Channel::Stable)
    }
}

/// A semantic version, parsed leniently (`v` prefix, missing minor/patch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some((c, _)) => (c, None),
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next().map(|p| p.parse().ok()).unwrap_or(Some(0))?;
        let patch = parts.next().map(|p| p.parse().ok()).unwrap_or(Some(0))?;
        if parts.next().is_some() {
            return None;
        }
        Some(Version {
            major,
            minor,
            patch,
            pre,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(o.major, o.minor, o.patch))
            .then_with(|| match (&self.pre, &o.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_pre(a, b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

fn cmp_pre(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.split('.'), b.split('.'));
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(x), Ok(y)) => x.cmp(&y),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

/// One release from the GitHub Releases API (only the fields we use).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub name: Option<String>,
    pub body: Option<String>,
    pub html_url: String,
    pub prerelease: bool,
    pub draft: bool,
    pub published_at: Option<String>,
}

impl Default for ReleaseInfo {
    fn default() -> Self {
        ReleaseInfo {
            tag_name: String::new(),
            name: None,
            body: None,
            html_url: String::new(),
            prerelease: false,
            draft: false,
            published_at: None,
        }
    }
}

impl ReleaseInfo {
    pub fn version(&self) -> Option<Version> {
        Version::parse(&self.tag_name)
    }
}

/// Parse the body of `GET /repos/{repo}/releases` (an array) or of
/// `.../releases/latest` (one object).
pub fn parse_releases(json: &str) -> Result<Vec<ReleaseInfo>, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("not valid JSON: {e}"))?;
    match v {
        serde_json::Value::Array(_) => serde_json::from_value(v).map_err(|e| e.to_string()),
        serde_json::Value::Object(ref o) if o.contains_key("tag_name") => serde_json::from_value(v)
            .map(|r| vec![r])
            .map_err(|e| e.to_string()),
        serde_json::Value::Object(o) => Err(o
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("unexpected response")
            .to_string()),
        _ => Err("unexpected response".to_string()),
    }
}

/// The newest non-draft release the channel allows (stable skips prereleases).
/// Releases whose tag is not a version are ignored.
pub fn latest(releases: &[ReleaseInfo], channel: Channel) -> Option<&ReleaseInfo> {
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter(|r| match channel {
            Channel::Stable => !r.prerelease && !r.version().is_some_and(|v| v.is_prerelease()),
            Channel::Beta => true,
        })
        .filter_map(|r| r.version().map(|v| (v, r)))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| r)
}

/// True when `latest` is a newer version than `current`.
pub fn is_newer(current: &str, latest_tag: &str) -> bool {
    match (Version::parse(current), Version::parse(latest_tag)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

/// How to install a release on a platform. Nothing here is executed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallHint {
    pub platform: &'static str,
    pub command: String,
    /// The package channel does not exist yet; the command is aspirational.
    pub planned: bool,
}

/// Install hints for `os` (`std::env::consts::OS` values), plus the one that
/// works today: download the release from GitHub.
pub fn install_hints(os: &str, tag: &str) -> Vec<InstallHint> {
    let mut v = Vec::new();
    match os {
        "macos" => v.push(InstallHint {
            platform: "macOS (Homebrew)",
            command: "brew upgrade paddock".into(),
            planned: true,
        }),
        "linux" => v.push(InstallHint {
            platform: "Debian/Ubuntu (apt)",
            command: "sudo apt install --only-upgrade paddock".into(),
            planned: true,
        }),
        "windows" => v.push(InstallHint {
            platform: "Windows (winget)",
            command: "winget upgrade Paddock.Paddock".into(),
            planned: true,
        }),
        _ => {}
    }
    v.push(InstallHint {
        platform: "Any (download manually)",
        command: format!("https://github.com/{RELEASES_REPO}/releases/tag/{tag}"),
        planned: false,
    });
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A canned GitHub Releases payload (trimmed to the fields we read).
    const FIXTURE: &str = r####"[
      {"tag_name":"v0.7.0-beta.2","name":"0.7.0 beta 2","body":"- try the thing","html_url":"https://github.com/x/y/releases/tag/v0.7.0-beta.2","prerelease":true,"draft":false,"published_at":"2026-12-01T10:00:00Z"},
      {"tag_name":"v0.6.0","name":"0.6.0","body":"### Added\n- wire","html_url":"https://github.com/x/y/releases/tag/v0.6.0","prerelease":false,"draft":false,"published_at":"2026-11-20T10:00:00Z"},
      {"tag_name":"v0.9.0","name":"draft","body":"","html_url":"u","prerelease":false,"draft":true},
      {"tag_name":"nightly","html_url":"u","prerelease":false,"draft":false},
      {"tag_name":"v0.5.3","name":"0.5.3","body":null,"html_url":"https://github.com/x/y/releases/tag/v0.5.3","prerelease":false,"draft":false}
    ]"####;

    #[test]
    fn stable_skips_prereleases_drafts_and_non_versions() {
        let r = parse_releases(FIXTURE).unwrap();
        assert_eq!(latest(&r, Channel::Stable).unwrap().tag_name, "v0.6.0");
    }

    #[test]
    fn beta_includes_prereleases() {
        let r = parse_releases(FIXTURE).unwrap();
        assert_eq!(latest(&r, Channel::Beta).unwrap().tag_name, "v0.7.0-beta.2");
    }

    #[test]
    fn newer_comparison() {
        assert!(is_newer("0.5.3", "v0.6.0"));
        assert!(!is_newer("0.6.0", "v0.6.0"));
        assert!(!is_newer("0.7.0", "v0.6.0"));
        assert!(is_newer("0.6.0-beta.1", "0.6.0"));
        assert!(is_newer("0.6.0-beta.1", "0.6.0-beta.2"));
        assert!(is_newer("0.6.0-beta.2", "0.6.0-beta.10"));
        assert!(!is_newer("0.6.0", "0.6.0-rc.1"));
        assert!(!is_newer("garbage", "0.6.0"));
    }

    #[test]
    fn version_parsing_is_lenient() {
        assert_eq!(
            Version::parse("v1").unwrap(),
            Version::parse("1.0.0").unwrap()
        );
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("abc").is_none());
    }

    #[test]
    fn api_error_object_becomes_message() {
        let e = parse_releases(r#"{"message":"Not Found","documentation_url":"x"}"#).unwrap_err();
        assert_eq!(e, "Not Found");
        assert!(parse_releases("<html>").is_err());
        assert!(parse_releases("[]").unwrap().is_empty());
    }

    #[test]
    fn channel_config_defaults_to_stable() {
        assert_eq!(Channel::from_config(None), Channel::Stable);
        assert_eq!(Channel::from_config(Some("BETA")), Channel::Beta);
        assert_eq!(Channel::from_config(Some("nightly")), Channel::Stable);
    }

    #[test]
    fn hints_label_planned_channels() {
        let h = install_hints("macos", "v0.6.0");
        assert!(h[0].planned && h[0].command.contains("brew"));
        assert!(!h.last().unwrap().planned);
        assert!(h.last().unwrap().command.contains("/releases/tag/v0.6.0"));
        assert_eq!(install_hints("freebsd", "v1").len(), 1);
    }
}
