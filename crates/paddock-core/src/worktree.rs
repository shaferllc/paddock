//! Git worktree support: the pure helpers.
//!
//! Each worktree of a linked site is served as its own site at
//! `<slug>.<site>.<tld>`, where `<slug>` is the branch name squeezed into a
//! single DNS label. The site's *name* is `<slug>.<site>` (a dotted name; the
//! daemon's host router prefers an exact dotted match, see
//! `Registry::site_for_host`).
//!
//! This module holds the daemon-independent pieces: slug/host naming, rewriting
//! a copied `.env`, parsing `git worktree list --porcelain`, and picking the
//! database name for a worktree that gets its own.

use std::path::{Path, PathBuf};

/// Longest slug we emit. A DNS label is 63 bytes; leave room for the site.
const MAX_SLUG: usize = 40;

/// A git branch name as exactly one DNS label: lowercase ASCII alphanumerics
/// and single hyphens, no leading/trailing hyphen, at most [`MAX_SLUG`] bytes.
///
/// `feat/New_Thing` -> `feat-new-thing`; `release/1.2` -> `release-1-2` (never a
/// two-label host). An all-symbol or non-ASCII name falls back to
/// `branch-<hash>` so it is still non-empty and stable. Distinct branches can
/// still collide (`feat/x` vs `feat-x`); callers must refuse to reuse a site
/// name that already points somewhere else.
pub fn branch_slug(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > MAX_SLUG {
        out.truncate(MAX_SLUG);
        while out.ends_with('-') {
            out.pop();
        }
    }
    if out.is_empty() {
        return format!("branch-{:08x}", fnv1a(branch.as_bytes()));
    }
    out
}

/// The daemon-side site name for a branch's worktree: `<slug>.<site>`.
pub fn site_name(branch: &str, site: &str) -> String {
    format!("{}.{}", branch_slug(branch), site.to_lowercase())
}

/// The hostname that site answers on: `<slug>.<site>.<tld>`.
pub fn host(branch: &str, site: &str, tld: &str) -> String {
    format!("{}.{tld}", site_name(branch, site))
}

/// Where a worktree lives by default: `<paddock dir>/worktrees/<site>/<slug>`.
///
/// Deliberately *not* next to the project: a sibling inside a parked folder
/// would be picked up as a second, unrelated `.test` site.
pub fn default_path(paddock_dir: &Path, site: &str, branch: &str) -> PathBuf {
    paddock_dir
        .join("worktrees")
        .join(site.to_lowercase())
        .join(branch_slug(branch))
}

/// The linked worktrees of the repository whose main checkout is `root`, as
/// `(folder, branch)`, read from `.git/worktrees` without running git (a
/// detached one is named after its folder).
pub fn linked_on_disk(root: &Path) -> Vec<(PathBuf, String)> {
    let Ok(dir) = std::fs::read_dir(root.join(".git").join("worktrees")) else {
        return Vec::new();
    };
    let mut out: Vec<(PathBuf, String)> = dir
        .flatten()
        .filter_map(|e| {
            let gitdir = std::fs::read_to_string(e.path().join("gitdir")).ok()?;
            let dot = PathBuf::from(gitdir.trim_end_matches(['\r', '\n']));
            let dot = if dot.is_absolute() {
                dot
            } else {
                e.path().join(dot)
            };
            let path = dot.parent()?.canonicalize().ok()?;
            let head = std::fs::read_to_string(e.path().join("HEAD")).unwrap_or_default();
            let branch = match head.trim().strip_prefix("ref: refs/heads/") {
                Some(b) => b.to_string(),
                None => path.file_name()?.to_string_lossy().into_owned(),
            };
            path.join(".git").is_file().then_some((path, branch))
        })
        .collect();
    out.sort();
    out
}

/// Pick the site name a host lookup should resolve a prefix to: the whole
/// prefix when it is a known site (a worktree's `slug.site`), else the
/// left-most label (the historical behaviour).
pub fn route_for_prefix(prefix: &str, is_known: impl Fn(&str) -> bool) -> &str {
    if prefix.contains('.') && is_known(prefix) {
        prefix
    } else {
        prefix.split('.').next().unwrap_or(prefix)
    }
}

/// One assignment for [`rewrite_env`].
#[derive(Debug, Clone)]
pub struct EnvEdit {
    pub key: &'static str,
    pub value: String,
    /// Append the line when the file doesn't have the key.
    pub append: bool,
}

/// Rewrite (or append) `KEY=value` assignments in dotenv text.
///
/// Keeps comments, blank lines, line endings, an `export ` prefix, and the
/// original quote style. Only the exact key is touched (`APP_URL_X` and
/// `#APP_URL=` are left alone) and only its first occurrence. A key that is
/// absent is appended, in `edits` order, when its `append` flag is set.
pub fn rewrite_env(text: &str, edits: &[EnvEdit]) -> String {
    let mut done = vec![false; edits.len()];
    let mut out = String::with_capacity(text.len() + 64);

    for raw in text.split_inclusive('\n') {
        let (body, eol) = split_eol(raw);
        let mut replaced = false;
        if let Some((prefix, key, quote)) = parse_assignment(body) {
            if let Some(i) = edits.iter().position(|e| e.key == key) {
                if !done[i] {
                    out.push_str(prefix);
                    out.push_str(key);
                    out.push('=');
                    out.push_str(quote);
                    out.push_str(&edits[i].value);
                    out.push_str(quote);
                    out.push_str(eol);
                    done[i] = true;
                    replaced = true;
                }
            }
        }
        if !replaced {
            out.push_str(raw);
        }
    }

    for (i, e) in edits.iter().enumerate() {
        if !done[i] && e.append {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("{}={}\n", e.key, e.value));
        }
    }
    out
}

fn split_eol(raw: &str) -> (&str, &str) {
    if let Some(b) = raw.strip_suffix("\r\n") {
        (b, "\r\n")
    } else if let Some(b) = raw.strip_suffix('\n') {
        (b, "\n")
    } else {
        (raw, "")
    }
}

/// `[export ]KEY=value` -> (leading text through any `export `, key, quote
/// char the value used or ""). `None` for comments, blanks and non-assignments.
fn parse_assignment(line: &str) -> Option<(&str, &str, &'static str)> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return None;
    }
    let rest = match trimmed.strip_prefix("export ") {
        Some(r) => r.trim_start(),
        None => trimmed,
    };
    let lead_len = line.len() - rest.len();
    let (key, value) = rest.split_once('=')?;
    let key = key.trim_end();
    if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let value = value.trim_start();
    let quote = if value.starts_with('"') {
        "\""
    } else if value.starts_with('\'') {
        "'"
    } else {
        ""
    };
    Some((&line[..lead_len], key, quote))
}

/// The database name a worktree gets under `copy`/`fresh`: `<base>_<slug>`,
/// kept to 63 bytes (Postgres' identifier limit) with the same stable-hash
/// truncation the branch-database names use.
///
/// Underscores rather than the `<base>@<branch>` scheme branch databases park
/// under: the daemon's `Db` verbs (create/backup/restore/drop) only accept
/// alphanumeric-and-underscore names, and a worktree's database is live
/// alongside the main checkout's rather than swapped in for it.
pub fn worktree_db_name(base: &str, branch: &str) -> String {
    const MAX: usize = 63;
    let full = format!("{base}_{}", branch_slug(branch).replace('-', "_"));
    if full.len() <= MAX {
        return full;
    }
    let tag = format!("_{:08x}", fnv1a(full.as_bytes()));
    let mut cut = MAX - tag.len();
    while !full.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{tag}", &full[..cut])
}

/// The `APP_URL` for a worktree host: `https` when the site is secure, and a
/// `:port` suffix when plain HTTP isn't on port 80.
pub fn app_url(host: &str, secure: bool, http_port: u16) -> String {
    if secure {
        format!("https://{host}")
    } else if http_port == 80 {
        format!("http://{host}")
    } else {
        format!("http://{host}:{http_port}")
    }
}

/// One entry of `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub head: Option<String>,
    /// Short branch name; `None` for a detached or bare entry.
    pub branch: Option<String>,
    pub bare: bool,
    pub locked: bool,
}

/// Parse `git worktree list --porcelain` (blank-line separated records).
pub fn parse_porcelain(text: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    for line in text.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            cur = Some(Worktree {
                path: PathBuf::from(p),
                head: None,
                branch: None,
                bare: false,
                locked: false,
            });
        } else if let Some(w) = cur.as_mut() {
            if let Some(h) = line.strip_prefix("HEAD ") {
                w.head = Some(h.to_string());
            } else if let Some(b) = line.strip_prefix("branch ") {
                w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            } else if line == "bare" {
                w.bare = true;
            } else if line == "locked" || line.starts_with("locked ") {
                w.locked = true;
            }
        }
    }
    if let Some(w) = cur {
        list.push(w);
    }
    list
}

fn fnv1a(bytes: &[u8]) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &b in bytes {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_are_read_from_the_git_folder() {
        let d = std::env::temp_dir().join(format!("paddock-wt-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (meta, wt) = (d.join("main/.git/worktrees/x"), d.join("x"));
        std::fs::create_dir_all(&meta).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), "gitdir: elsewhere\n").unwrap();
        std::fs::write(
            meta.join("gitdir"),
            format!("{}\n", wt.join(".git").display()),
        )
        .unwrap();
        std::fs::write(meta.join("HEAD"), "ref: refs/heads/feat/Login\n").unwrap();
        let got = linked_on_disk(&d.join("main"));
        assert_eq!(
            got,
            [(wt.canonicalize().unwrap(), "feat/Login".to_string())]
        );
        std::fs::remove_dir_all(&wt).unwrap();
        assert!(linked_on_disk(&d.join("main")).is_empty());
    }

    #[test]
    fn slug_is_one_dns_label() {
        assert_eq!(branch_slug("main"), "main");
        assert_eq!(branch_slug("feat/New_Thing"), "feat-new-thing");
        assert_eq!(branch_slug("release/1.2"), "release-1-2");
        assert_eq!(branch_slug("--weird//name--"), "weird-name");
        for b in ["a.b.c", "x/y/z", "A_B", "fix #12"] {
            let s = branch_slug(b);
            assert!(
                !s.contains('.') && !s.contains('/') && !s.contains('_'),
                "{s}"
            );
            assert!(
                !s.starts_with('-') && !s.ends_with('-') && !s.contains("--"),
                "{s}"
            );
        }
    }

    #[test]
    fn slug_never_empty_and_is_capped() {
        let s = branch_slug("///");
        assert!(s.starts_with("branch-") && s.len() == "branch-".len() + 8);
        assert_eq!(s, branch_slug("///"), "fallback must be stable");
        assert_ne!(branch_slug("///"), branch_slug("..."));
        let long = branch_slug(&format!("{}/tail", "a".repeat(100)));
        assert!(long.len() <= 40 && !long.ends_with('-'));
        let cut = branch_slug(&format!("{}-b", "a".repeat(39)));
        assert!(!cut.ends_with('-'));
    }

    #[test]
    fn host_and_site_name() {
        assert_eq!(site_name("feat/login", "MyApp"), "feat-login.myapp");
        assert_eq!(host("feat/login", "myapp", "test"), "feat-login.myapp.test");
    }

    #[test]
    fn default_path_is_outside_the_project() {
        let p = default_path(Path::new("/h/.paddock"), "MyApp", "feat/x");
        assert_eq!(p, PathBuf::from("/h/.paddock/worktrees/myapp/feat-x"));
    }

    #[test]
    fn host_prefix_prefers_exact_dotted_site() {
        let known = |n: &str| n == "feat.myapp";
        assert_eq!(route_for_prefix("feat.myapp", known), "feat.myapp");
        assert_eq!(route_for_prefix("other.myapp", known), "other");
        assert_eq!(route_for_prefix("myapp", known), "myapp");
    }

    fn url(v: &str) -> Vec<EnvEdit> {
        vec![EnvEdit {
            key: "APP_URL",
            value: v.into(),
            append: true,
        }]
    }

    #[test]
    fn env_rewrites_exact_key_only() {
        let src = "APP_NAME=x\n# APP_URL=http://old\n#APP_URL=http://old\nAPP_URL_X=keep\nAPP_URL=http://myapp.test\nDB=1\n";
        let out = rewrite_env(src, &url("http://a.myapp.test"));
        assert_eq!(
            out,
            "APP_NAME=x\n# APP_URL=http://old\n#APP_URL=http://old\nAPP_URL_X=keep\nAPP_URL=http://a.myapp.test\nDB=1\n"
        );
    }

    #[test]
    fn env_keeps_quotes_export_and_crlf() {
        let out = rewrite_env(
            "export APP_URL=\"http://x.test\"\r\nA=1\r\n",
            &url("https://y.test"),
        );
        assert_eq!(out, "export APP_URL=\"https://y.test\"\r\nA=1\r\n");
        let out = rewrite_env("APP_URL='http://x.test'\n", &url("https://y.test"));
        assert_eq!(out, "APP_URL='https://y.test'\n");
        let out = rewrite_env("  APP_URL = http://x.test", &url("http://z.test"));
        assert_eq!(out, "  APP_URL=http://z.test");
    }

    #[test]
    fn env_appends_when_missing_and_handles_no_trailing_newline() {
        assert_eq!(
            rewrite_env("A=1", &url("http://z.test")),
            "A=1\nAPP_URL=http://z.test\n"
        );
        assert_eq!(
            rewrite_env("", &url("http://z.test")),
            "APP_URL=http://z.test\n"
        );
        let edits = vec![EnvEdit {
            key: "DB_DATABASE",
            value: "d".into(),
            append: false,
        }];
        assert_eq!(
            rewrite_env("A=1\n", &edits),
            "A=1\n",
            "append=false leaves a missing key missing"
        );
        assert_eq!(rewrite_env("DB_DATABASE=old\n", &edits), "DB_DATABASE=d\n");
    }

    #[test]
    fn env_rewrites_multiple_keys_and_first_occurrence_only() {
        let edits = vec![
            EnvEdit {
                key: "APP_URL",
                value: "u".into(),
                append: true,
            },
            EnvEdit {
                key: "DB_DATABASE",
                value: "d@b".into(),
                append: false,
            },
        ];
        let out = rewrite_env("APP_URL=1\nDB_DATABASE=app\nAPP_URL=2\n", &edits);
        assert_eq!(out, "APP_URL=u\nDB_DATABASE=d@b\nAPP_URL=2\n");
    }

    #[test]
    fn db_name_is_safe_and_bounded() {
        assert_eq!(worktree_db_name("app", "feat/x-y"), "app_feat_x_y");
        let long_a = worktree_db_name("app", &"z".repeat(90));
        let long_b = worktree_db_name("app", &format!("{}y", "z".repeat(60)));
        assert!(long_a.len() <= 63 && long_b.len() <= 63);
        assert!(long_a
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert_eq!(long_a, worktree_db_name("app", &"z".repeat(90)));
    }

    #[test]
    fn app_url_scheme_and_port() {
        assert_eq!(app_url("a.b.test", false, 80), "http://a.b.test");
        assert_eq!(app_url("a.b.test", false, 8080), "http://a.b.test:8080");
        assert_eq!(app_url("a.b.test", true, 8080), "https://a.b.test");
    }

    #[test]
    fn dotted_site_name_round_trips_through_config() {
        let mut cfg = crate::config::LocalConfig::default();
        cfg.links.insert(
            "feat-x.myapp".into(),
            crate::config::Link {
                path: PathBuf::from("/w/feat-x"),
                php: None,
                secure: false,
                runtime: None,
                watch: None,
                xdebug: None,
                profile: false,
                preload: None,
                php_ext_on: Vec::new(),
                php_ext_off: Vec::new(),
                dev: None,
                share: None,
                share_opts: Default::default(),
                database: None,
                db_branch: None,
                db_port: None,
            },
        );
        let dir = std::env::temp_dir().join(format!("paddock-wt-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        cfg.save(&file).unwrap();
        let back = crate::config::LocalConfig::load(&file).unwrap();
        assert!(back.links.contains_key("feat-x.myapp"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_porcelain() {
        let text = "worktree /p/app\nHEAD abc\nbranch refs/heads/main\n\nworktree /w/feat-x\nHEAD def\nbranch refs/heads/feat/x\nlocked reason\n\nworktree /w/det\nHEAD 123\ndetached\n";
        let w = parse_porcelain(text);
        assert_eq!(w.len(), 3);
        assert_eq!(w[0].branch.as_deref(), Some("main"));
        assert_eq!(w[1].branch.as_deref(), Some("feat/x"));
        assert!(w[1].locked);
        assert_eq!(w[2].branch, None);
        assert_eq!(w[2].path, PathBuf::from("/w/det"));
    }
}
