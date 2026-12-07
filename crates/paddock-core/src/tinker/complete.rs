//! Completions for the non-PHP languages (`docs/tinker-protocol.md` §3.2).
//!
//! Each completion runner scans the text before the cursor and introspects
//! objects; none evaluates the user's code. The trust gate is the run's own:
//! untrusted means an empty working directory, a guarded `PATH` and `project`
//! false, so nothing from the project is imported.

use std::path::Path;

use anyhow::Result;

use super::events::Event;
use super::lang::{self, Ctx};
use super::Outcome;

/// The completion script for a language; `None` when it has no completions.
pub(super) fn script(language: &str) -> Option<String> {
    Some(match language {
        // Shares the runner's emit and framework boot.
        "python" => {
            let runner = include_str!("runners/runner.py")
                .trim_end()
                .strip_suffix("main()")?;
            format!("{runner}{}", include_str!("runners/complete.py"))
        }
        "javascript" | "typescript" => include_str!("runners/complete.mjs").into(),
        "ruby" => include_str!("runners/complete.rb").into(),
        _ => return None,
    })
}

/// The text before `cursor`, counted in UTF-16 units (what the editor sends).
pub(super) fn head(code: &str, cursor: usize) -> &str {
    let mut units = 0;
    for (i, c) in code.char_indices() {
        if units >= cursor {
            return &code[..i];
        }
        units += c.len_utf16();
    }
    code
}

pub(super) fn run(
    mut ctx: Ctx,
    tmp: &Path,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    let cursor = ctx.req.cursor.unwrap_or(ctx.req.code.len());
    ctx.req.code = head(&ctx.req.code, cursor).to_string();
    ctx.req.options.read_only = false;
    ctx.req.options.timeout_ms = 12_000;
    if !ctx.trusted {
        if let Ok(p) = std::fs::canonicalize(&ctx.project) {
            ctx.env
                .push(("PADDOCK_TINKER_GUARD".into(), p.to_string_lossy().into()));
        }
    }
    // Only the protocol's reply: an import that prints is not part of it.
    lang::script(&ctx, tmp, &mut |ev, raw| {
        if matches!(
            ev,
            Event::Completions { .. } | Event::Error { .. } | Event::End { .. }
        ) {
            on_event(ev, raw);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_counts_utf16_units() {
        assert_eq!(head("ab", 9), "ab");
        assert_eq!(head("é😀x.y", 4), "é😀x");
        assert_eq!(head("abc", 0), "");
    }

    #[test]
    fn python_script_does_not_run_the_snippet_runner() {
        let s = script("python").unwrap();
        assert!(s.contains("def boot(") && !s.contains("\nmain()"));
    }
}
