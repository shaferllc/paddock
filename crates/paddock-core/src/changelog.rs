//! A small Keep-a-Changelog reader for the embedded `CHANGELOG.md`.

use std::cmp::Ordering;

use serde::Serialize;

use crate::update::Version;

/// One `## [version] - date` block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// `Unreleased` or a version like `0.5.3`.
    pub version: String,
    pub date: Option<String>,
    /// `Added`, `Changed`, `Fixed`, ... in file order.
    pub sections: Vec<Section>,
}

/// One `### Heading` and its bullets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Section {
    pub name: String,
    pub items: Vec<String>,
}

impl Entry {
    pub fn is_unreleased(&self) -> bool {
        self.version.eq_ignore_ascii_case("unreleased")
    }
}

/// Parse a changelog. Anything before the first `## [` heading is ignored;
/// bullet continuation lines (indented) are joined onto their bullet.
pub fn parse(md: &str) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for line in md.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("## ") {
            let rest = rest.trim();
            let (ver, date) = match rest.strip_prefix('[') {
                Some(r) => match r.split_once(']') {
                    Some((v, tail)) => {
                        let d = tail.trim().trim_start_matches('-').trim();
                        (v.to_string(), (!d.is_empty()).then(|| d.to_string()))
                    }
                    None => continue,
                },
                None => continue,
            };
            out.push(Entry {
                version: ver,
                date,
                sections: Vec::new(),
            });
        } else if let Some(name) = line.strip_prefix("### ") {
            if let Some(e) = out.last_mut() {
                e.sections.push(Section {
                    name: name.trim().to_string(),
                    items: Vec::new(),
                });
            }
        } else if let Some(item) = line.strip_prefix("- ") {
            if let Some(sec) = out.last_mut().and_then(|e| e.sections.last_mut()) {
                sec.items.push(item.trim().to_string());
            }
        } else if line.starts_with("  ") && !line.trim().is_empty() {
            if let Some(last) = out
                .last_mut()
                .and_then(|e| e.sections.last_mut())
                .and_then(|sec| sec.items.last_mut())
            {
                last.push(' ');
                last.push_str(line.trim());
            }
        }
    }
    out
}

/// Entries newer than `since` (`Unreleased` is always kept). A `since` that is
/// not a version is an error.
pub fn since(entries: Vec<Entry>, since: &str) -> Result<Vec<Entry>, String> {
    let base = Version::parse(since).ok_or_else(|| format!("`{since}` is not a version"))?;
    Ok(entries
        .into_iter()
        .filter(|e| {
            e.is_unreleased()
                || Version::parse(&e.version).is_some_and(|v| v.cmp(&base) == Ordering::Greater)
        })
        .collect())
}

/// Plain-text rendering.
pub fn render(entries: &[Entry]) -> String {
    let mut s = String::new();
    for e in entries {
        match &e.date {
            Some(d) => s.push_str(&format!("{} ({d})\n", e.version)),
            None => s.push_str(&format!("{}\n", e.version)),
        }
        for sec in &e.sections {
            s.push_str(&format!("  {}\n", sec.name));
            for i in &sec.items {
                s.push_str(&format!("    - {i}\n"));
            }
        }
        s.push('\n');
    }
    s.trim_end().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const MD: &str = "# Changelog\n\nintro\n\n## [Unreleased]\n\n### Added\n\n- new thing\n  continued here\n\n## [0.6.0] - 2026-11-20\n\n### Fixed\n\n- a bug\n\n## [0.5.3] - 2026-08-08\n\n### Added\n\n- old\n";

    #[test]
    fn parses_entries_sections_and_continuations() {
        let e = parse(MD);
        assert_eq!(e.len(), 3);
        assert!(e[0].is_unreleased());
        assert_eq!(e[0].sections[0].items, vec!["new thing continued here"]);
        assert_eq!(e[1].version, "0.6.0");
        assert_eq!(e[1].date.as_deref(), Some("2026-11-20"));
    }

    #[test]
    fn since_filters_older_versions_and_keeps_unreleased() {
        let e = since(parse(MD), "0.5.3").unwrap();
        let v: Vec<_> = e.iter().map(|e| e.version.as_str()).collect();
        assert_eq!(v, vec!["Unreleased", "0.6.0"]);
        assert!(since(parse(MD), "nope").is_err());
    }

    #[test]
    fn embedded_changelog_parses() {
        let md = include_str!("../../../CHANGELOG.md");
        let e = parse(md);
        assert!(e[0].is_unreleased());
        assert!(e.iter().any(|e| e.version == "0.5.3"));
        for entry in &e {
            assert!(
                entry.is_unreleased() || !entry.sections.is_empty(),
                "{} has no sections",
                entry.version
            );
        }
    }

    #[test]
    fn render_is_readable() {
        let r = render(&parse(MD));
        assert!(r.contains("0.6.0 (2026-11-20)\n  Fixed\n    - a bug"));
    }
}
