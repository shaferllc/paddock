//! Moving code into a box and back.
//!
//! The box never sees the original checkout or its `.git`. A private bare clone
//! holds `base` (HEAD plus the working changes); the box gets plain files. On the
//! way back the box's tar is **never extracted**: it is streamed into
//! `git fast-import`, so nothing the box wrote is ever created as a file on the
//! host, no hook or config of the box's is read, and no symlink is followed.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

const MAX_FILE: u64 = 20 << 20;
const MAX_TOTAL: u64 = 500 << 20;
const MAX_ENTRIES: usize = 200_000;

/// A relative path that is safe to put in a git tree.
pub fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && !p.starts_with('"')
        && !p.chars().any(|c| c.is_control() || c == '\\')
        && p.split('/').all(|c| {
            // HFS+ ignores these code points, so `.g\u{200c}it` is `.git` there.
            let plain: String = c
                .chars()
                .filter(|c| !matches!(c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'))
                .collect::<String>()
                .to_ascii_lowercase();
            let plain = plain.trim_end_matches([' ', '.']);
            !c.is_empty() && c != "." && c != ".." && plain != ".git" && plain != "git~1"
        })
}

/// Files that hold credentials: never sent into a box, never read back.
pub fn is_secret_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    if name == ".env" || name.starts_with(".env.") {
        return ![".example", ".sample", ".dist", ".template"]
            .iter()
            .any(|s| name.ends_with(s));
    }
    matches!(
        name.as_str(),
        "auth.json" | ".npmrc" | ".netrc" | ".envrc" | ".git-credentials" | ".pypirc"
    ) || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
}

/// Changes to these can run code on the host once the branch is checked out,
/// opened in an editor or installed. Errs towards flagging; compared without
/// case because macOS file names are.
pub fn runs_on_host(path: &str) -> bool {
    let path = path.to_lowercase();
    // Tool folders, at any depth.
    const DIRS: &[&str] = &[
        ".husky",
        ".claude",
        ".codex",
        ".cursor",
        ".vscode",
        ".idea",
        ".devcontainer",
        ".github",
        ".githooks",
        ".mise",
        ".config",
        ".cargo",
        ".bundle",
        ".yarn",
        ".mvn",
        "bin",
        "scripts",
    ];
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or("");
    if parts.iter().any(|d| DIRS.contains(d)) {
        return true;
    }
    const NAMES: &[&str] = &[
        "paddock.toml",
        "composer.json",
        "composer.lock",
        "package.json",
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "pnpm-workspace.yaml",
        "bun.lockb",
        "bun.lock",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pnpmfile.cjs",
        "makefile",
        "gnumakefile",
        "justfile",
        "taskfile.yml",
        "taskfile.yaml",
        "gemfile",
        "gemfile.lock",
        "rakefile",
        "build.rs",
        "cargo.toml",
        "pyproject.toml",
        "setup.py",
        "setup.cfg",
        "conftest.py",
        "go.mod",
        "dockerfile",
        "procfile",
        "artisan",
        ".envrc",
        ".mcp.json",
        "mcp.json",
        "claude.md",
        "agents.md",
        ".gitattributes",
        ".gitmodules",
        ".tool-versions",
        "mise.toml",
        ".mise.toml",
        "lefthook.yml",
        "lefthook.yaml",
        ".lefthook.yml",
        ".pre-commit-config.yaml",
        ".pre-commit-config.yml",
        ".phpstorm.meta.php",
        ".php-cs-fixer.php",
        ".php-cs-fixer.dist.php",
    ];
    NAMES.contains(&name)
        || name.starts_with("docker-compose")
        || name.starts_with("compose.")
        || name.contains(".config.")
        || name.ends_with(".sh")
        || name.ends_with(".gemspec")
}

/// The paths `base..result` touches, exactly as they are (never git's quoted form).
pub fn changed_files(repo: &Path) -> Result<Vec<String>> {
    let out = run(
        command(
            repo,
            &[
                "diff",
                "--no-ext-diff",
                "--no-renames",
                "--name-only",
                "-z",
                "base",
                "result",
                "--",
            ],
        ),
        None,
    )?;
    Ok(nul_list(&out))
}

/// Dependency folders are copied from the host unfiltered by git, so filter
/// them here: no credentials, no nested repositories, no symlinks.
pub fn copy_dependencies(src: &Path, dest: &Path) -> Result<()> {
    if !src.symlink_metadata().is_ok_and(|m| m.is_dir()) || dest.is_symlink() {
        return Ok(());
    }
    std::fs::create_dir_all(dest)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let name = e.file_name();
        let text = name.to_string_lossy();
        let kind = e.file_type()?;
        if kind.is_symlink() || text.eq_ignore_ascii_case(".git") || is_secret_file(&text) {
            continue;
        }
        let to = dest.join(&name);
        if kind.is_dir() {
            copy_dependencies(&e.path(), &to)?;
        } else if kind.is_file() && !to.is_symlink() {
            std::fs::copy(e.path(), to)?;
        }
    }
    Ok(())
}

fn command(repo: &Path, args: &[&str]) -> Command {
    let mut c = Command::new("git");
    c.arg("--git-dir")
        .arg(repo)
        .args(args)
        // Ours alone: no user filters, textconv or external diff drivers.
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1");
    c
}

fn run(c: Command, stdin: Option<&[u8]>) -> Result<Vec<u8>> {
    run_ok(c, stdin, &[0])
}

fn run_ok(mut c: Command, stdin: Option<&[u8]>, ok: &[i32]) -> Result<Vec<u8>> {
    c.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = c.spawn().context("running git")?;
    let writer = stdin.map(|data| {
        let mut pipe = child.stdin.take().expect("piped");
        let data = data.to_vec();
        std::thread::spawn(move || pipe.write_all(&data))
    });
    let out = child.wait_with_output()?;
    if let Some(w) = writer {
        let _ = w.join();
    }
    if !out.status.code().is_some_and(|code| ok.contains(&code)) {
        bail!("git: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// Git in the user's own checkout, with hooks and fsmonitor off.
fn user_git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut c = Command::new("git");
    c.args(crate::repo::git_args(root, args)).current_dir(root);
    run(c, None)
}

fn nul_list(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|b| *b == 0)
        .filter_map(|s| std::str::from_utf8(s).ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// One change for [`commit`]. `None` deletes the path.
type Change = (String, Option<(&'static str, Vec<u8>)>);

fn commit(
    repo: &Path,
    branch: &str,
    parent: Option<&str>,
    msg: &str,
    changes: &[Change],
) -> Result<()> {
    let mut s = Vec::new();
    write!(
        s,
        "commit refs/heads/{branch}\ncommitter Paddock Box <box@paddock.invalid> {} +0000\ndata {}\n{msg}\n",
        crate::snapshot::now_unix(),
        msg.len()
    )?;
    if let Some(parent) = parent {
        writeln!(s, "from {parent}")?;
    }
    for (path, content) in changes {
        match content {
            None => writeln!(s, "D {path}")?,
            Some((mode, data)) => {
                writeln!(s, "M {mode} inline {path}\ndata {}", data.len())?;
                s.extend_from_slice(data);
                s.push(b'\n');
            }
        }
    }
    s.push(b'\n');
    run(
        command(repo, &["fast-import", "--quiet", "--force"]),
        Some(&s),
    )?;
    Ok(())
}

/// Make the box's private repository and a plain-file checkout of it in `stage`.
/// Returns the paths that were withheld because they hold secrets.
pub fn snapshot(root: &Path, repo: &Path, stage: &Path) -> Result<Vec<String>> {
    if !root.join(".git").exists() {
        bail!(
            "{} is not a git checkout; a box needs git to show what changed",
            root.display()
        );
    }
    let head = user_git(root, &["rev-parse", "--verify", "HEAD"])
        .context("the checkout has no commits yet")?;
    let head = String::from_utf8_lossy(&head).trim().to_string();
    let mut c = Command::new("git");
    c.args(["clone", "--quiet", "--bare", "--no-hardlinks"])
        .arg(root)
        .arg(repo);
    run(c, None)?;
    run(command(repo, &["remote", "remove", "origin"]), None)?;

    let list = nul_list(&user_git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?);
    let mut changes = Vec::new();
    let mut withheld = Vec::new();
    std::fs::create_dir_all(stage)?;
    for rel in list {
        if !safe_path(&rel) {
            continue;
        }
        if is_secret_file(&rel) {
            withheld.push(rel);
            continue;
        }
        let src = root.join(&rel);
        // A parent that is a symlink would read outside the checkout.
        if Path::new(&rel)
            .ancestors()
            .skip(1)
            .filter(|a| !a.as_os_str().is_empty())
            .any(|a| root.join(a).is_symlink())
        {
            continue;
        }
        let Ok(meta) = src.symlink_metadata() else {
            changes.push((rel, None));
            continue;
        };
        let dest = stage.join(&rel);
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d)?;
        }
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&src)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &dest)?;
            changes.push((
                rel,
                Some(("120000", target.to_string_lossy().into_owned().into_bytes())),
            ));
        } else if meta.is_file() {
            std::fs::copy(&src, &dest)?;
            changes.push((rel, Some((mode_of(&meta), std::fs::read(&src)?))));
        }
    }
    commit(
        repo,
        "base",
        Some(&head),
        "box baseline (HEAD plus uncommitted changes)",
        &changes,
    )?;
    Ok(withheld)
}

/// What an empty box starts with: one commit, so diff and keep work as usual.
pub fn empty(repo: &Path, stage: &Path) -> Result<()> {
    const IGNORE: &[u8] = b".env\nnode_modules/\nvendor/\ntarget/\n__pycache__/\n.venv/\n";
    run(command(repo, &["init", "--quiet", "--bare"]), None)?;
    std::fs::create_dir_all(stage)?;
    std::fs::write(stage.join(".gitignore"), IGNORE)?;
    commit(
        repo,
        "base",
        None,
        "empty box",
        &[(".gitignore".into(), Some(("100644", IGNORE.to_vec())))],
    )
}

/// Write `result` into a folder that does not exist yet, as its own repository.
/// Only for an empty box: its tree holds plain files that passed [`import`].
/// Git runs with our config alone, so no filter or hook acts on the box's files.
pub fn export(repo: &Path, dest: &Path) -> Result<()> {
    let src = repo.canonicalize()?;
    // `create_dir`, not `_all`: fails if anything is already there.
    std::fs::create_dir(dest).with_context(|| {
        format!(
            "{} must be a new folder in an existing one; nothing is overwritten",
            dest.display()
        )
    })?;
    let git = |args: &[&str]| {
        let mut c = command(&dest.join(".git"), &["-c", "core.hooksPath=/dev/null"]);
        c.arg("--work-tree").arg(dest).args(args).current_dir(dest);
        run(c, None)
    };
    let done = (|| -> Result<()> {
        let mut init = Command::new("git");
        init.args(["init", "--quiet", "--template="])
            .arg(dest)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE");
        run(init, None)?;
        git(&[
            "fetch",
            "--quiet",
            "--no-tags",
            &src.to_string_lossy(),
            "refs/heads/result",
        ])?;
        git(&["reset", "--quiet", "--hard", "FETCH_HEAD"])?;
        Ok(())
    })();
    if done.is_err() {
        // Ours: we made it a moment ago.
        let _ = std::fs::remove_dir_all(dest);
    }
    done
}

fn mode_of(meta: &std::fs::Metadata) -> &'static str {
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0 {
        return "100755";
    }
    let _ = meta;
    "100644"
}

/// `path -> (mode, object id)` of a commit's tree.
fn tree(repo: &Path, rev: &str) -> Result<BTreeMap<String, (String, String)>> {
    let out = run(
        command(repo, &["ls-tree", "-r", "-z", "--full-tree", rev]),
        None,
    )?;
    Ok(nul_list(&out)
        .into_iter()
        .filter_map(|l| {
            let (info, path) = l.split_once('\t')?;
            let mut it = info.split(' ');
            let mode = it.next()?.to_string();
            let oid = it.nth(1)?.to_string();
            Some((path.to_string(), (mode, oid)))
        })
        .collect())
}

fn ignored(repo: &Path, paths: &[String]) -> Result<BTreeSet<String>> {
    // A scratch work tree holding only the baseline's .gitignore files.
    let scratch = repo.with_extension("ignore");
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch)?;
    for (path, (mode, oid)) in tree(repo, "base")? {
        if mode.starts_with("100")
            && (path == ".gitignore" || path.ends_with("/.gitignore"))
            && safe_path(&path)
        {
            let dest = scratch.join(&path);
            std::fs::create_dir_all(dest.parent().context("no parent")?)?;
            std::fs::write(dest, run(command(repo, &["cat-file", "blob", &oid]), None)?)?;
        }
    }
    let mut c = command(repo, &["--work-tree"]);
    c.arg(&scratch)
        .args(["check-ignore", "--no-index", "-z", "--stdin"])
        .current_dir(&scratch);
    let input: Vec<u8> = paths.iter().flat_map(|p| p.bytes().chain([0])).collect();
    // `check-ignore` exits 1 for "nothing is ignored".
    let out = run_ok(c, Some(&input), &[0, 1]);
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(nul_list(&out?).into_iter().collect())
}

/// Read the box's files (a tar of `/work`, entries under `prefix/`) into the
/// `result` branch. Returns warnings about everything that was left out.
pub fn import(repo: &Path, tar: impl Read, prefix: &str) -> Result<Vec<String>> {
    let base = tree(repo, "base")?;
    let mut files: BTreeMap<String, (&'static str, Vec<u8>)> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut warnings = Vec::new();
    let mut total = 0u64;
    let mut archive = tar::Archive::new(tar);
    for (n, entry) in archive.entries()?.enumerate() {
        if n >= MAX_ENTRIES {
            bail!("the box has more than {MAX_ENTRIES} files; remove build output and try again");
        }
        let mut entry = entry?;
        let raw = entry.path_bytes().into_owned();
        let Ok(raw) = String::from_utf8(raw) else {
            warnings.push("skipped a file whose name is not UTF-8".into());
            continue;
        };
        let raw = raw.trim_start_matches("./");
        let rel = match raw.strip_prefix(prefix) {
            Some(r) => r.trim_start_matches('/').trim_end_matches('/').to_string(),
            None => continue,
        };
        let kind = entry.header().entry_type();
        if rel.is_empty() || kind.is_dir() {
            continue;
        }
        // The box's own repository is expected; nothing in it is ever read.
        if rel == ".git" || rel.starts_with(".git/") {
            continue;
        }
        // Installed dependencies are not the work; skip them before they count against the caps.
        if !base.contains_key(&rel) && rel.split('/').any(|c| c == "node_modules" || c == "vendor")
        {
            continue;
        }
        if !safe_path(&rel) {
            warnings.push(format!(
                "skipped unsafe path {}",
                crate::repo::printable(&rel)
            ));
            continue;
        }
        if is_secret_file(&rel) {
            continue;
        }
        seen.insert(rel.clone());
        if kind.is_symlink() {
            // Only symlinks the project already had: a new one could point anywhere.
            let target = entry
                .link_name_bytes()
                .map(|b| b.into_owned())
                .unwrap_or_default();
            let same = match base.get(&rel) {
                Some((mode, oid)) if mode == "120000" => {
                    run(command(repo, &["cat-file", "blob", oid]), None)? == target
                }
                _ => false,
            };
            if !same {
                warnings.push(format!("skipped new or changed symlink {rel}"));
            }
            continue;
        }
        // Sparse entries land here too: their real size is not the stored one.
        if !kind.is_file() {
            warnings.push(format!("skipped special file {rel}"));
            continue;
        }
        let mode = if entry.header().mode()? & 0o111 != 0 {
            "100755"
        } else {
            "100644"
        };
        // `size()` honours PAX overrides; the header field alone does not. The
        // read is capped as well, so neither can be used to get past the limit.
        let mut data = Vec::new();
        if entry.size() <= MAX_FILE {
            (&mut entry).take(MAX_FILE + 1).read_to_end(&mut data)?;
        }
        if entry.size() > MAX_FILE || data.len() as u64 > MAX_FILE {
            warnings.push(format!("skipped {rel}: larger than {} MB", MAX_FILE >> 20));
            continue;
        }
        total += data.len() as u64;
        if total > MAX_TOTAL {
            // ponytail: files are held in memory; stream into fast-import if boxes get this big.
            bail!("the box holds more than {} MB of files", MAX_TOTAL >> 20);
        }
        files.insert(rel, (mode, data));
    }
    if seen.is_empty() {
        bail!("the box returned no files; refusing to record that as deleting everything");
    }
    let new: Vec<String> = files
        .keys()
        .filter(|p| !base.contains_key(*p))
        .cloned()
        .collect();
    let skip = ignored(repo, &new)?;
    let mut changes: Vec<Change> = files
        .into_iter()
        .filter(|(p, _)| !skip.contains(p))
        .map(|(p, c)| (p, Some(c)))
        .collect();
    for path in base.keys() {
        if !seen.contains(path) && !is_secret_file(path) && safe_path(path) {
            changes.push((path.clone(), None));
        }
    }
    let parent = String::from_utf8_lossy(&run(command(repo, &["rev-parse", "base"]), None)?)
        .trim()
        .to_string();
    commit(repo, "result", Some(&parent), "box changes", &changes)?;
    Ok(warnings)
}

/// `base..result` as a patch (or `--stat` / `--name-only`).
pub fn diff(repo: &Path, extra: &[&str]) -> Result<String> {
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color"];
    args.extend_from_slice(extra);
    args.extend(["base", "result", "--"]);
    Ok(String::from_utf8_lossy(&run(command(repo, &args), None)?).into_owned())
}

/// Fetch `result` into the user's repository as a new branch. Never touches the
/// work tree, never merges, never pushes, never overwrites a branch.
pub fn keep(repo: &Path, root: &Path, branch: &str) -> Result<()> {
    let full = format!("refs/heads/{branch}");
    if user_git(root, &["check-ref-format", &full]).is_err() {
        bail!("`{branch}` is not a valid branch name");
    }
    if user_git(root, &["rev-parse", "--verify", "--quiet", &full]).is_ok_and(|o| !o.is_empty()) {
        bail!("branch `{branch}` already exists; pass another --branch");
    }
    let src: PathBuf = repo.to_path_buf();
    let spec = format!("refs/heads/result:{full}");
    user_git(
        root,
        &[
            "-c",
            "transfer.fsckObjects=true",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-recurse-submodules",
            &src.to_string_lossy(),
            &spec,
        ],
    )?;
    Ok(())
}
