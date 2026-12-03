//! `paddock shell-init`: the snippet that puts the shims directory first on
//! `PATH`, and the marked block `--install` keeps in the user's rc file.
//!
//! Everything here is string generation and pure text edits so it can be
//! tested without touching a real rc file; the CLI does the (explicit,
//! previewed) writing.

use std::path::{Path, PathBuf};

/// First line of the managed block.
pub const BEGIN: &str = "# >>> paddock shell-init >>>";
/// Last line of the managed block.
pub const END: &str = "# <<< paddock shell-init <<<";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

impl Shell {
    pub const ALL: [Shell; 4] = [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::PowerShell];

    pub fn name(self) -> &'static str {
        match self {
            Shell::Bash => "bash",
            Shell::Zsh => "zsh",
            Shell::Fish => "fish",
            Shell::PowerShell => "powershell",
        }
    }

    pub fn parse(s: &str) -> Option<Shell> {
        match s.trim().to_lowercase().as_str() {
            "bash" => Some(Shell::Bash),
            "zsh" => Some(Shell::Zsh),
            "fish" => Some(Shell::Fish),
            "powershell" | "pwsh" | "ps" => Some(Shell::PowerShell),
            _ => None,
        }
    }

    /// Guess the user's shell from `$SHELL` (unix) or fall back to the
    /// platform default (PowerShell on Windows, bash elsewhere).
    pub fn detect(shell_env: Option<&str>) -> Shell {
        shell_env
            .and_then(|s| Path::new(s).file_stem().and_then(|f| f.to_str()))
            .and_then(Shell::parse)
            .unwrap_or(if cfg!(windows) {
                Shell::PowerShell
            } else {
                Shell::Bash
            })
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn fish_quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', r"\\").replace('\'', r"\'"))
}

fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The lines that prepend `dir` to `PATH` for `shell` (no markers). Idempotent:
/// sourcing it twice, or in a nested shell, adds the directory once.
pub fn snippet(shell: Shell, dir: &Path) -> String {
    let d = dir.to_string_lossy();
    match shell {
        Shell::Bash | Shell::Zsh => format!(
            "__paddock_bin={}\ncase \":$PATH:\" in\n  *\":$__paddock_bin:\"*) ;;\n  *) export PATH=\"$__paddock_bin:$PATH\" ;;\nesac\nunset __paddock_bin\n",
            sh_quote(&d)
        ),
        Shell::Fish => {
            let q = fish_quote(&d);
            format!("if not contains -- {q} $PATH\n    set -gx PATH {q} $PATH\nend\n")
        }
        Shell::PowerShell => format!(
            "$paddockBin = {}\n$paddockSep = [IO.Path]::PathSeparator\nif (($env:PATH -split [regex]::Escape($paddockSep)) -notcontains $paddockBin) {{\n    $env:PATH = $paddockBin + $paddockSep + $env:PATH\n}}\nRemove-Variable paddockBin, paddockSep\n",
            ps_quote(&d)
        ),
    }
}

/// [`snippet`] wrapped in the managed-block markers.
pub fn block(shell: Shell, dir: &Path) -> String {
    format!("{BEGIN}\n{}{END}\n", snippet(shell, dir))
}

/// Where the rc file for `shell` lives. `zdotdir` / `xdg_config` are the
/// `$ZDOTDIR` / `$XDG_CONFIG_HOME` values (so tests need no process env).
pub fn rc_file(
    shell: Shell,
    home: &Path,
    zdotdir: Option<&Path>,
    xdg_config: Option<&Path>,
    macos: bool,
) -> PathBuf {
    match shell {
        Shell::Zsh => zdotdir.unwrap_or(home).join(".zshrc"),
        // Terminal.app and iTerm start bash as a login shell, which skips
        // .bashrc; elsewhere interactive shells read it.
        Shell::Bash => home.join(if macos { ".bash_profile" } else { ".bashrc" }),
        Shell::Fish => xdg_config
            .map(Path::to_path_buf)
            .unwrap_or_else(|| home.join(".config"))
            .join("fish/config.fish"),
        Shell::PowerShell => {
            if cfg!(windows) {
                home.join("Documents/PowerShell/Microsoft.PowerShell_profile.ps1")
            } else {
                xdg_config
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| home.join(".config"))
                    .join("powershell/Microsoft.PowerShell_profile.ps1")
            }
        }
    }
}

/// What an edit did (or would do) to an rc file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Added,
    Updated,
    Unchanged,
    Removed,
    /// `--uninstall` on a file with no block.
    Absent,
}

/// Byte range `[start, end)` of the managed block, including its trailing
/// newline. `Err` when the markers are damaged (only one of the two, or out
/// of order): refuse to guess what to delete.
fn find_block(text: &str) -> Result<Option<(usize, usize)>, String> {
    let begin = text.find(BEGIN);
    let end = text.find(END);
    match (begin, end) {
        (None, None) => Ok(None),
        (Some(b), Some(e)) if b < e => {
            let mut stop = e + END.len();
            let rest = &text[stop..];
            if rest.starts_with("\r\n") {
                stop += 2;
            } else if rest.starts_with('\n') {
                stop += 1;
            }
            Ok(Some((b, stop)))
        }
        _ => Err(format!(
            "found only part of the Paddock block (`{BEGIN}` / `{END}`); fix or remove it by hand"
        )),
    }
}

/// Insert `block` into `existing`, or replace the block already there.
/// Idempotent: a second application is [`Change::Unchanged`].
pub fn apply(existing: &str, block: &str) -> Result<(String, Change), String> {
    let crlf = existing.contains("\r\n");
    let block = if crlf {
        block.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        block.to_string()
    };
    match find_block(existing)? {
        Some((s, e)) => {
            if existing[s..e] == block {
                Ok((existing.to_string(), Change::Unchanged))
            } else {
                let mut out = String::with_capacity(existing.len());
                out.push_str(&existing[..s]);
                out.push_str(&block);
                out.push_str(&existing[e..]);
                Ok((out, Change::Updated))
            }
        }
        None => {
            let nl = if crlf { "\r\n" } else { "\n" };
            let mut out = existing.to_string();
            if !out.is_empty() {
                if !out.ends_with('\n') {
                    out.push_str(nl);
                }
                out.push_str(nl);
            }
            out.push_str(&block);
            Ok((out, Change::Added))
        }
    }
}

/// Remove the managed block (and the blank line [`apply`] put before it).
pub fn remove(existing: &str) -> Result<(String, Change), String> {
    match find_block(existing)? {
        None => Ok((existing.to_string(), Change::Absent)),
        Some((s, e)) => {
            let mut head = &existing[..s];
            // Drop the single separator blank line we added.
            for sep in ["\r\n\r\n", "\n\n"] {
                if head.ends_with(sep) {
                    head = &head[..head.len() - sep.len() / 2];
                    break;
                }
            }
            Ok((format!("{head}{}", &existing[e..]), Change::Removed))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_per_shell() {
        let d = Path::new("/home/me/.paddock/bin");
        let sh = snippet(Shell::Bash, d);
        assert_eq!(sh, snippet(Shell::Zsh, d));
        assert!(sh.contains("__paddock_bin='/home/me/.paddock/bin'"));
        assert!(sh.contains("export PATH=\"$__paddock_bin:$PATH\""));
        let fish = snippet(Shell::Fish, d);
        assert!(fish.contains("if not contains -- '/home/me/.paddock/bin' $PATH"));
        assert!(fish.contains("set -gx PATH '/home/me/.paddock/bin' $PATH"));
        let ps = snippet(
            Shell::PowerShell,
            Path::new(r"C:\Users\me\AppData\Local\paddock\bin"),
        );
        assert!(ps.contains(r"$paddockBin = 'C:\Users\me\AppData\Local\paddock\bin'"));
        assert!(ps.contains("[IO.Path]::PathSeparator"));
    }

    #[test]
    fn hostile_directories_are_quoted() {
        let d = Path::new("/Users/o'neil/My $HOME \"dir\"/bin");
        assert!(snippet(Shell::Zsh, d).contains(r#"='/Users/o'\''neil/My $HOME "dir"/bin'"#));
        assert!(snippet(Shell::Fish, d).contains(r#"'/Users/o\'neil/My $HOME "dir"/bin'"#));
        let ps = snippet(Shell::PowerShell, Path::new("C:\\it's\\bin"));
        assert!(ps.contains("'C:\\it''s\\bin'"));
        assert!(snippet(Shell::Fish, Path::new(r"/a\b")).contains(r"'/a\\b'"));
    }

    #[test]
    fn detect_and_parse() {
        assert_eq!(Shell::detect(Some("/bin/zsh")), Shell::Zsh);
        assert_eq!(Shell::detect(Some("/usr/local/bin/fish")), Shell::Fish);
        assert_eq!(Shell::parse("pwsh"), Some(Shell::PowerShell));
        assert_eq!(Shell::parse("tcsh"), None);
        assert_eq!(
            Shell::detect(Some("/bin/weird")),
            if cfg!(windows) {
                Shell::PowerShell
            } else {
                Shell::Bash
            }
        );
    }

    #[test]
    fn rc_file_locations() {
        let h = Path::new("/h");
        assert_eq!(
            rc_file(Shell::Zsh, h, None, None, true),
            Path::new("/h/.zshrc")
        );
        assert_eq!(
            rc_file(Shell::Zsh, h, Some(Path::new("/z")), None, false),
            Path::new("/z/.zshrc")
        );
        assert_eq!(
            rc_file(Shell::Bash, h, None, None, true),
            Path::new("/h/.bash_profile")
        );
        assert_eq!(
            rc_file(Shell::Bash, h, None, None, false),
            Path::new("/h/.bashrc")
        );
        assert_eq!(
            rc_file(Shell::Fish, h, None, Some(Path::new("/x")), false),
            Path::new("/x/fish/config.fish")
        );
    }

    #[test]
    fn install_appends_then_is_idempotent() {
        let b = block(Shell::Zsh, Path::new("/p/bin"));
        let (once, c) = apply("export A=1\n", &b).unwrap();
        assert_eq!(c, Change::Added);
        assert!(once.starts_with("export A=1\n\n# >>> paddock shell-init >>>\n"));
        assert!(once.ends_with("# <<< paddock shell-init <<<\n"));
        let (twice, c) = apply(&once, &b).unwrap();
        assert_eq!(c, Change::Unchanged);
        assert_eq!(once, twice);
        assert_eq!(once.matches(BEGIN).count(), 1);
    }

    #[test]
    fn install_into_empty_and_unterminated_files() {
        let b = block(Shell::Bash, Path::new("/p/bin"));
        assert_eq!(apply("", &b).unwrap().0, b);
        let (out, _) = apply("export A=1", &b).unwrap();
        assert!(out.starts_with("export A=1\n\n# >>>"));
    }

    #[test]
    fn install_updates_a_stale_block_in_place() {
        let old = block(Shell::Zsh, Path::new("/old/bin"));
        let new = block(Shell::Zsh, Path::new("/new/bin"));
        let file = format!("before\n\n{old}after\n");
        let (out, c) = apply(&file, &new).unwrap();
        assert_eq!(c, Change::Updated);
        assert_eq!(out, format!("before\n\n{new}after\n"));
        assert!(!out.contains("/old/bin"));
    }

    #[test]
    fn crlf_files_stay_crlf() {
        let b = block(Shell::PowerShell, Path::new("C:\\p\\bin"));
        let (out, _) = apply("Set-Alias a b\r\n", &b).unwrap();
        assert!(!out.replace("\r\n", "").contains('\n'));
        assert_eq!(apply(&out, &b).unwrap().1, Change::Unchanged);
    }

    #[test]
    fn damaged_markers_are_refused_not_guessed() {
        let b = block(Shell::Zsh, Path::new("/p"));
        assert!(apply(&format!("x\n{BEGIN}\nstuff\n"), &b).is_err());
        assert!(remove(&format!("{END}\n{BEGIN}\n")).is_err());
    }

    #[test]
    fn uninstall_restores_the_original_bytes() {
        let b = block(Shell::Zsh, Path::new("/p/bin"));
        for original in ["export A=1\n", ""] {
            let (installed, _) = apply(original, &b).unwrap();
            let (back, c) = remove(&installed).unwrap();
            assert_eq!(c, Change::Removed);
            assert_eq!(back, original);
        }
        assert_eq!(remove("export A=1\n").unwrap().1, Change::Absent);
    }
}
