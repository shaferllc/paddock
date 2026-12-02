//! The page a browser sees while a site's process is still starting, or when it
//! failed to.
//!
//! A first visit to a Rust app can mean minutes of compiling. A blank spinner —
//! or worse, a bare 502 — leaves you guessing whether anything is happening, so
//! this page says what the build is doing, and when the build fails it shows
//! the compiler's own diagnostics where you are already looking, rather than in
//! a log file you have to know to open.

use paddock_core::adapter::{cargo_progress, go_progress, Progress};

use crate::devserver::Phase;

pub struct Interim {
    pub site: String,
    pub label: String,
    pub progress: Progress,
    pub phase: Phase,
    /// How to install the tooling, shown when the failure looks like it's missing.
    pub hint: Option<String>,
}

/// `(status, html)`. 503 while starting, 502 once it has failed — the status
/// matters to anything scripted against the site (and to browsers, which don't
/// cache either).
pub fn render(i: &Interim) -> (u16, String) {
    let (status, heading, body, refresh) = match &i.phase {
        Phase::Ready => (200, "Ready".to_string(), "Reload this page.".to_string(), 1),
        Phase::Starting { output } => (
            503,
            format!("Starting {}…", esc(&i.label)),
            starting_body(i, output),
            1,
        ),
        Phase::Failed { detail, output } => (
            502,
            format!("{} did not start", esc(&i.label)),
            failed_body(i, detail, output),
            3,
        ),
    };
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>{site} — paddock</title>\
         <meta http-equiv=refresh content=\"{refresh}\">\
         <style>body{{font:15px -apple-system,system-ui,sans-serif;max-width:52rem;margin:3rem auto;padding:0 1rem;color:#222}}\
         h1{{font-size:1.25rem}}pre{{background:#1e1e1e;color:#e6e6e6;padding:.8rem 1rem;border-radius:6px;overflow:auto;font-size:12.5px;line-height:1.45}}\
         pre.err{{border-left:4px solid #e5484d}}.dim{{color:#777}}code{{background:#eee;padding:.1rem .3rem;border-radius:3px}}</style>\
         <h1>{heading}</h1><p class=dim>{site}.test — this page refreshes by itself.</p>{body}",
        site = esc(&i.site),
    );
    (status, html)
}

fn starting_body(i: &Interim, output: &str) -> String {
    match i.progress {
        Progress::Cargo => {
            let p = cargo_progress(output);
            let mut out = String::new();
            if p.compiled > 0 {
                out.push_str(&format!(
                    "<p>Compiling — {} crate(s) so far{}.</p>",
                    p.compiled,
                    p.current
                        .as_deref()
                        .map(|c| format!(", now <code>{}</code>", esc(c)))
                        .unwrap_or_default()
                ));
            } else {
                out.push_str("<p>Waiting for the build to begin…</p>");
            }
            if !p.errors.is_empty() {
                out.push_str(&errors_block(&p.errors));
            }
            out.push_str(&tail_block(output));
            out
        }
        Progress::Go => {
            let p = go_progress(output);
            let mut out = String::new();
            if p.downloading > 0 || p.current.is_some() {
                out.push_str(&format!(
                    "<p>Building — {} module(s) downloaded{}.</p>",
                    p.downloading,
                    p.current
                        .as_deref()
                        .map(|c| format!(", now <code>{}</code>", esc(c)))
                        .unwrap_or_default()
                ));
            } else {
                out.push_str("<p>Waiting for the build to begin…</p>");
            }
            if !p.errors.is_empty() {
                out.push_str(&errors_block(&p.errors));
            }
            out.push_str(&tail_block(output));
            out
        }
        Progress::None => format!(
            "<p>Waiting for the app to listen…</p>{}",
            tail_block(output)
        ),
    }
}

fn failed_body(i: &Interim, detail: &str, output: &str) -> String {
    let mut out = format!("<p>{}</p>", esc(detail));
    let errors = match i.progress {
        Progress::Cargo => cargo_progress(output).errors,
        Progress::Go => go_progress(output).errors,
        Progress::None => Vec::new(),
    };
    if !errors.is_empty() {
        out.push_str(&errors_block(&errors));
    }
    // Goravel (and Laravel Go) refuse to boot without an application key and
    // say so in plain text; point at the fix instead of leaving it in the tail.
    if output.contains("APP_KEY") {
        out.push_str("<p>The app has no valid <code>APP_KEY</code>. Generate one with <code>paddock goravel artisan key:generate</code> (Goravel) or <code>laravel key:generate</code>.</p>");
    }
    if let Some(hint) = &i.hint {
        let missing = output.contains("not found") || detail.contains("could not start");
        if missing {
            out.push_str(&format!(
                "<p>If the tool is missing, try <code>{}</code>.</p>",
                esc(hint)
            ));
        }
    }
    out.push_str(&tail_block(output));
    out.push_str(&format!("<p class=dim>Full output: <code>paddock logs {}</code> · <code>~/.paddock/logs/{}-dev.log</code></p>", esc(&i.site), esc(&i.site)));
    out
}

fn errors_block(errors: &[String]) -> String {
    let joined = errors
        .iter()
        .map(|e| esc(e))
        .collect::<Vec<_>>()
        .join("\n\n");
    format!("<h2 style=\"font-size:1rem\">Compiler errors</h2><pre class=err>{joined}</pre>")
}

/// The last lines of output, so progress is visible even for builds we can't parse.
fn tail_block(output: &str) -> String {
    let lines: Vec<&str> = output.lines().collect();
    let from = lines.len().saturating_sub(15);
    let tail = lines[from..].join("\n");
    if tail.trim().is_empty() {
        return String::new();
    }
    format!("<pre>{}</pre>", esc(&tail))
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(phase: Phase, progress: Progress) -> (u16, String) {
        render(&Interim {
            site: "blog".into(),
            label: "Laravel for Rust".into(),
            progress,
            phase,
            hint: Some("paddock rust install".into()),
        })
    }

    #[test]
    fn starting_shows_compile_progress_and_refreshes() {
        let (status, html) = page(
            Phase::Starting {
                output: "   Compiling serde v1\n   Compiling app v0.1.0\n".into(),
            },
            Progress::Cargo,
        );
        assert_eq!(status, 503);
        assert!(html.contains("http-equiv=refresh"));
        assert!(html.contains("2 crate(s) so far"));
        assert!(html.contains("app v0.1.0"));
    }

    #[test]
    fn compiler_errors_surface_escaped() {
        let output = "   Compiling app v0.1.0\nerror[E0308]: mismatched <types>\n --> src/main.rs:3:5\n\nerror: could not compile `app`\n";
        let (status, html) = page(
            Phase::Failed {
                detail: "exited (exit status: 101) — restarting".into(),
                output: output.into(),
            },
            Progress::Cargo,
        );
        assert_eq!(status, 502);
        assert!(html.contains("Compiler errors"));
        assert!(html.contains("mismatched &lt;types&gt;"));
        assert!(html.contains("src/main.rs:3:5"));
        assert!(!html.contains("<types>"));
    }

    #[test]
    fn go_build_errors_surface() {
        let output = "go: downloading github.com/x/y v1.0.0\n# app/h\nh/a.go:3:1: undefined: foo\n";
        let (status, html) = page(
            Phase::Failed {
                detail: "exited".into(),
                output: output.into(),
            },
            Progress::Go,
        );
        assert_eq!(status, 502);
        assert!(html.contains("Compiler errors"));
        assert!(html.contains("h/a.go:3:1: undefined: foo"));
        let (_, starting) = page(
            Phase::Starting {
                output: output.into(),
            },
            Progress::Go,
        );
        assert!(starting.contains("1 module(s) downloaded"));
        let (_, key) = page(
            Phase::Failed {
                detail: "exited".into(),
                output: "Please initialize APP_KEY first.\n".into(),
            },
            Progress::Go,
        );
        assert!(key.contains("key:generate"));
    }

    #[test]
    fn install_hint_only_when_the_tool_looks_missing() {
        let (_, missing) = page(
            Phase::Failed {
                detail: "exited".into(),
                output: "sh: laravel: command not found\n".into(),
            },
            Progress::Cargo,
        );
        assert!(missing.contains("paddock rust install"));
        let (_, other) = page(
            Phase::Failed {
                detail: "exited".into(),
                output: "panic\n".into(),
            },
            Progress::Cargo,
        );
        assert!(!other.contains("paddock rust install"));
    }
}
