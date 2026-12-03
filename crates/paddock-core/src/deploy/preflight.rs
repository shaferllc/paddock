//! Preflight: everything that can be checked before a deploy, mostly locally.
//!
//! A `fail` blocks the deploy (even with `--confirm`); a `warn` is shown but
//! doesn't. Remote checks run only when the caller hands in a provider, and
//! they read names, never values: the env comparison is key names only.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::clean_text;
use super::provider::Provider;
use super::targets::Target;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Warn,
    Fail,
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub label: String,
    pub status: Status,
    pub detail: String,
}

impl Check {
    pub fn new(id: &str, label: &str, status: Status, detail: impl AsRef<str>) -> Check {
        Check {
            id: id.into(),
            label: label.into(),
            status,
            detail: clean_text(detail.as_ref(), 300),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// No check failed.
    pub ok: bool,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn new(checks: Vec<Check>) -> Report {
        Report {
            ok: !checks.iter().any(|c| c.status == Status::Fail),
            checks,
        }
    }
}

/// What git says about the project. Everything is `None`/zero outside a repo.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GitState {
    pub repo: bool,
    pub branch: Option<String>,
    /// Short commit hash of HEAD.
    pub commit: Option<String>,
    /// Full hash of HEAD, for providers that pin a commit.
    pub commit_full: Option<String>,
    /// Tracked files with uncommitted changes.
    pub modified: usize,
    pub untracked: usize,
    pub upstream: Option<String>,
    /// Commits on HEAD that the upstream doesn't have.
    pub unpushed: usize,
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

impl GitState {
    pub fn read(dir: &Path) -> GitState {
        let mut s = GitState::default();
        if git(dir, &["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
            return s;
        }
        s.repo = true;
        s.branch = git(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).filter(|b| !b.is_empty());
        s.commit = git(dir, &["rev-parse", "--short", "HEAD"]).filter(|b| !b.is_empty());
        s.commit_full = git(dir, &["rev-parse", "HEAD"]).filter(|b| !b.is_empty());
        if let Some(status) = git(dir, &["status", "--porcelain"]) {
            for l in status.lines() {
                if l.starts_with("??") {
                    s.untracked += 1;
                } else if !l.trim().is_empty() {
                    s.modified += 1;
                }
            }
        }
        s.upstream =
            git(dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).filter(|u| !u.is_empty());
        if s.upstream.is_some() {
            s.unpushed = git(dir, &["rev-list", "--count", "@{upstream}..HEAD"])
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        }
        s
    }
}

/// Key names from a dotenv file. Values are parsed past, never kept.
pub fn env_keys(text: &str) -> BTreeSet<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, _)| k.trim().trim_start_matches("export ").trim().to_string())
        .filter(|k| !k.is_empty())
        .collect()
}

pub struct Inputs<'a> {
    pub project: &'a Path,
    pub target: &'a Target,
    /// `[deploy] pre` from paddock.toml.
    pub pre: Option<&'a str>,
    /// Actually run `pre`. Off unless the person asked: it is a command from a file.
    pub run_pre: bool,
}

fn list(keys: &[&String], max: usize) -> String {
    let shown: Vec<&str> = keys.iter().take(max).map(|k| k.as_str()).collect();
    let more = keys.len().saturating_sub(max);
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// Run every check. `provider` is `None` when the person isn't signed in (or
/// offline mode is wanted): the remote checks are then skipped, not failed.
pub fn run(inp: &Inputs, git: &GitState, provider: Option<&dyn Provider>) -> Report {
    let mut c = Vec::new();
    let t = inp.target;

    // ---- git
    if !git.repo {
        c.push(Check::new(
            "git.repo",
            "Git repository",
            Status::Fail,
            "This project isn't a git repository, and the platform deploys from git.",
        ));
    } else {
        c.push(Check::new(
            "git.repo",
            "Git repository",
            Status::Ok,
            match (&git.branch, &git.commit) {
                (Some(b), Some(h)) => format!("on `{b}` at {h}"),
                (None, Some(h)) => format!("detached at {h}"),
                _ => "no commits yet".into(),
            },
        ));
        let (st, d) = if git.modified > 0 {
            (
                Status::Fail,
                format!(
                    "{} file{} with uncommitted changes. Commit them: the platform deploys what is pushed, not your working tree.",
                    git.modified,
                    if git.modified == 1 { "" } else { "s" }
                ),
            )
        } else if git.untracked > 0 {
            (
                Status::Warn,
                format!("{} untracked file(s) won't be deployed.", git.untracked),
            )
        } else {
            (Status::Ok, "working tree is clean".into())
        };
        c.push(Check::new("git.clean", "Clean working tree", st, d));
        let (st, d) = match (&git.upstream, git.unpushed) {
            (None, _) => (
                Status::Warn,
                "this branch has no upstream, so there's nothing to compare with the remote".to_string(),
            ),
            (Some(u), 0) => (Status::Ok, format!("up to date with {u}")),
            (Some(u), n) => (
                Status::Fail,
                format!("{n} commit(s) not pushed to {u}. The platform can't deploy what it can't fetch: push first."),
            ),
        };
        c.push(Check::new("git.pushed", "Pushed", st, d));
        match (&t.branch, &git.branch) {
            (Some(want), Some(have)) if want == have => c.push(Check::new(
                "git.branch",
                "Branch matches the target",
                Status::Ok,
                format!("`{have}`"),
            )),
            (Some(want), have) => c.push(Check::new(
                "git.branch",
                "Branch matches the target",
                Status::Fail,
                format!(
                    "target `{}` deploys `{want}` but this checkout is on {}",
                    t.name,
                    have.as_deref()
                        .map_or("a detached HEAD".into(), |b| format!("`{b}`"))
                ),
            )),
            (None, _) => c.push(Check::new(
                "git.branch",
                "Branch matches the target",
                Status::Skip,
                "the target doesn't pin a branch; the platform uses its configured one",
            )),
        }
    }

    // ---- build scripts (informational: the platform runs its own build)
    let package = load(inp.project, "package.json", &mut c);
    let composer = load(inp.project, "composer.json", &mut c);
    let composer_json = parse_json(&composer);
    let mut builds = Vec::new();
    if let Some(v) = parse_json(&package) {
        if v.pointer("/scripts/build").is_some() {
            builds.push("package.json `build`");
        }
    }
    if let Some(v) = &composer_json {
        if v.pointer("/scripts/post-install-cmd").is_some() {
            builds.push("composer `post-install-cmd`");
        }
    }
    c.push(if builds.is_empty() {
        Check::new("build", "Build", Status::Skip, "no build script found")
    } else {
        Check::new(
            "build",
            "Build",
            Status::Ok,
            format!(
                "{} (the platform runs its own build; Paddock doesn't)",
                builds.join(", ")
            ),
        )
    });

    // ---- remote
    let mut remote = None;
    let mut remote_keys: Option<BTreeSet<String>> = None;
    match provider {
        None => c.push(Check::new(
            "remote.auth",
            "Signed in",
            Status::Skip,
            "not signed in to the platform, so remote checks were skipped (`paddock dply login`)",
        )),
        Some(p) => match p.whoami() {
            Err(e) => c.push(Check::new(
                "remote.auth",
                "Signed in",
                Status::Fail,
                e.to_string(),
            )),
            Ok(who) => {
                c.push(Check::new(
                    "remote.auth",
                    "Signed in",
                    Status::Ok,
                    format!("as {who}"),
                ));
                match p.remote_info(t) {
                    Err(e) => c.push(Check::new(
                        "remote.site",
                        "Remote site exists",
                        Status::Fail,
                        e.to_string(),
                    )),
                    Ok(info) => {
                        c.push(Check::new(
                            "remote.site",
                            "Remote site exists",
                            Status::Ok,
                            info.name.clone().unwrap_or_else(|| t.remote.clone()),
                        ));
                        if let (Some(want), Some(have)) = (&t.branch, &info.branch) {
                            if want != have {
                                c.push(Check::new(
                                    "remote.branch",
                                    "Remote branch",
                                    Status::Warn,
                                    format!("the platform deploys `{have}` for this site, but the target says `{want}`"),
                                ));
                            }
                        }
                        remote = Some(info);
                    }
                }
                if p.capabilities().env_keys && remote.is_some() {
                    remote_keys = p.env_keys(t).ok().map(|k| k.into_iter().collect());
                }
                if remote.is_some() {
                    c.extend(p.lint(t, inp.project));
                }
            }
        },
    }

    // ---- PHP
    let required = composer_json.as_ref().and_then(|v| {
        v.pointer("/require/php")
            .and_then(|p| p.as_str().map(String::from))
    });
    c.push(
        match (
            &required,
            remote.as_ref().and_then(|r| r.php_version.clone()),
        ) {
            (None, _) => Check::new(
                "php",
                "PHP version",
                Status::Skip,
                "composer.json doesn't require a PHP version",
            ),
            (Some(req), None) => Check::new(
                "php",
                "PHP version",
                Status::Skip,
                format!("requires `{req}`; the remote's version isn't known"),
            ),
            (Some(req), Some(have)) => {
                match crate::constraint::satisfies(&have, req, crate::constraint::Dialect::Composer)
                {
                    Some(true) => Check::new(
                        "php",
                        "PHP version",
                        Status::Ok,
                        format!("remote runs {have}, which satisfies `{req}`"),
                    ),
                    Some(false) => Check::new(
                        "php",
                        "PHP version",
                        Status::Fail,
                        format!("remote runs {have}, but composer.json requires `{req}`"),
                    ),
                    None => Check::new(
                        "php",
                        "PHP version",
                        Status::Warn,
                        format!("couldn't compare remote {have} with `{req}`"),
                    ),
                }
            }
        },
    );

    // ---- env (key names only)
    let mut env_file = None;
    for name in [".env", ".env.example"] {
        if let Some(t) = load(inp.project, name, &mut c) {
            env_file = Some((name, t));
            break;
        }
    }
    c.push(match (&env_file, &remote_keys) {
        (None, _) => Check::new("env", "Environment keys", Status::Skip, "no .env or .env.example to compare"),
        (Some(_), None) => Check::new(
            "env",
            "Environment keys",
            Status::Skip,
            "the remote's env keys weren't available",
        ),
        (Some((fname, text)), Some(remote)) => {
            let local = env_keys(text);
            let missing: Vec<&String> = local.difference(remote).collect();
            let extra: Vec<&String> = remote.difference(&local).collect();
            if missing.is_empty() {
                Check::new(
                    "env",
                    "Environment keys",
                    Status::Ok,
                    format!("every key in {} is set remotely ({} remote-only)", fname, extra.len()),
                )
            } else {
                Check::new(
                    "env",
                    "Environment keys",
                    Status::Warn,
                    format!("{} key(s) set locally but not on the remote: {}. Names only; no values were read or sent.", missing.len(), list(&missing, 8)),
                )
            }
        }
    });

    // ---- the project's own pre command
    if let Some(cmd) = inp.pre {
        if !inp.run_pre {
            c.push(Check::new(
                "pre",
                "Pre-deploy command",
                Status::Skip,
                format!(
                    "`{}` is set but wasn't run. Run it with `paddock deploy preflight --run-pre`.",
                    clean_text(cmd, 120)
                ),
            ));
        } else {
            c.push(run_pre(inp.project, cmd));
        }
    }

    Report::new(c)
}

/// A project file through the one safe reader. A refusal becomes a failed check.
fn load(project: &Path, name: &str, c: &mut Vec<Check>) -> Option<String> {
    match super::fsafe::read_project_file(project, name) {
        Ok(t) => t,
        Err(e) => {
            c.push(Check::new(
                &format!("files.{name}"),
                "Project files",
                Status::Fail,
                e,
            ));
            None
        }
    }
}

fn parse_json(t: &Option<String>) -> Option<serde_json::Value> {
    serde_json::from_str(t.as_deref()?).ok()
}

/// Run the project's `[deploy] pre` command through the shell, in the project
/// directory, with no stdin. Output is discarded (it may hold secrets); only the
/// exit status is reported.
fn run_pre(dir: &Path, cmd: &str) -> Check {
    let label = "Pre-deploy command";
    #[cfg(unix)]
    let child = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(not(unix))]
    let child = Command::new("cmd")
        .arg("/C")
        .arg(cmd)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(_) => return Check::new("pre", label, Status::Fail, "couldn't start the command"),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => {
                return Check::new(
                    "pre",
                    label,
                    Status::Ok,
                    format!("`{}` passed", clean_text(cmd, 120)),
                )
            }
            Ok(Some(st)) => {
                return Check::new(
                    "pre",
                    label,
                    Status::Fail,
                    format!(
                        "`{}` exited with {}",
                        clean_text(cmd, 120),
                        st.code().map_or("a signal".into(), |c| c.to_string())
                    ),
                )
            }
            Ok(None) if start.elapsed() > Duration::from_secs(600) => {
                let _ = child.kill();
                let _ = child.wait();
                return Check::new("pre", label, Status::Fail, "timed out after 10 minutes");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => {
                return Check::new("pre", label, Status::Fail, "couldn't wait for the command")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            name: "prod".into(),
            provider: "dply".into(),
            remote: "app".into(),
            branch: Some("main".into()),
            host: None,
        }
    }

    fn status(r: &Report, id: &str) -> Status {
        r.checks.iter().find(|c| c.id == id).unwrap().status
    }

    #[test]
    fn reads_env_key_names_only() {
        let d = std::env::temp_dir().join(format!("paddock-pf-env-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join(".env"),
            "# c\nAPP_KEY=base64:secret\nexport DB_PASSWORD = hunter2\n\nEMPTY=\n",
        )
        .unwrap();
        let keys = env_keys(&std::fs::read_to_string(d.join(".env")).unwrap());
        assert_eq!(
            keys.into_iter().collect::<Vec<_>>(),
            vec!["APP_KEY", "DB_PASSWORD", "EMPTY"]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn git_checks_block_a_dirty_unpushed_wrong_branch() {
        let d = std::env::temp_dir().join(format!("paddock-pf-git-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = target();
        let inp = Inputs {
            project: &d,
            target: &t,
            pre: None,
            run_pre: false,
        };
        let g = GitState {
            repo: true,
            branch: Some("dev".into()),
            commit: Some("abc1234".into()),
            commit_full: None,
            modified: 2,
            untracked: 0,
            upstream: Some("origin/dev".into()),
            unpushed: 1,
        };
        let r = run(&inp, &g, None);
        assert!(!r.ok);
        assert_eq!(status(&r, "git.clean"), Status::Fail);
        assert_eq!(status(&r, "git.pushed"), Status::Fail);
        assert_eq!(status(&r, "git.branch"), Status::Fail);
        assert_eq!(status(&r, "remote.auth"), Status::Skip);

        let g = GitState {
            repo: true,
            branch: Some("main".into()),
            commit: Some("abc1234".into()),
            commit_full: None,
            modified: 0,
            untracked: 3,
            upstream: Some("origin/main".into()),
            unpushed: 0,
        };
        let r = run(&inp, &g, None);
        assert!(r.ok);
        assert_eq!(status(&r, "git.clean"), Status::Warn);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_pre_command_only_runs_when_asked() {
        let d = std::env::temp_dir().join(format!("paddock-pf-pre-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let t = target();
        let g = GitState::default();
        let marker = d.join("ran");
        let cmd = format!("touch {}", marker.display());
        let inp = Inputs {
            project: &d,
            target: &t,
            pre: Some(&cmd),
            run_pre: false,
        };
        let r = run(&inp, &g, None);
        assert_eq!(status(&r, "pre"), Status::Skip);
        assert!(
            !marker.exists(),
            "a plan must not execute the project's command"
        );
        #[cfg(unix)]
        {
            let inp = Inputs {
                project: &d,
                target: &t,
                pre: Some(&cmd),
                run_pre: true,
            };
            assert_eq!(status(&run(&inp, &g, None), "pre"), Status::Ok);
            assert!(marker.exists());
            let inp = Inputs {
                project: &d,
                target: &t,
                pre: Some("exit 3"),
                run_pre: true,
            };
            assert_eq!(status(&run(&inp, &g, None), "pre"), Status::Fail);
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
