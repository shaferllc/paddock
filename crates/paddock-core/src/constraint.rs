//! A small version-constraint evaluator for composer and npm style ranges.
//!
//! Supports `^`, `~`, `>= > <= < = != ==`, wildcards (`8.*`, `8.x`, `*`), hyphen
//! ranges (`1.0 - 2.0`), AND (comma or whitespace) and OR (`||`, or a single `|`).
//!
//! The two dialects differ only where the ecosystems differ: `~1.2` means
//! `>=1.2 <2.0` to composer but `>=1.2.0 <1.3.0` to npm, and a partial upper
//! bound in a comparison (`>8.1`) is literal in composer but a whole-range bump
//! in npm. Pre-release/stability suffixes (`-RC1`, `@dev`) are ignored: a local
//! toolchain check cares about the numeric line, not stability flags.

use std::cmp::Ordering;

/// Which ecosystem's rules to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Composer,
    Npm,
}

/// A numeric `major.minor.patch` version (missing parts are zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u64; 3]);

impl Version {
    /// Parse `8`, `8.3`, `v8.3.1`, `8.3.1-RC1`, `8.3.1+build`. Returns the
    /// version and how many numeric parts were written (1..=3).
    fn parse_partial(raw: &str) -> Option<(Version, usize)> {
        let mut s = raw.trim().trim_start_matches(['v', 'V', '=']);
        if let Some(i) = s.find(['-', '+', '@']) {
            s = &s[..i];
        }
        if s.is_empty() {
            return None;
        }
        let mut parts = [0u64; 3];
        let mut n = 0;
        for piece in s.split('.') {
            if n == 3 {
                // composer allows a 4th segment (8.3.1.0); ignore it.
                if piece.parse::<u64>().is_ok() {
                    continue;
                }
                return None;
            }
            parts[n] = piece.parse().ok()?;
            n += 1;
        }
        Some((Version(parts), n))
    }

    /// Parse a concrete version such as `8.3.12` or `v20.11.0`.
    pub fn parse(raw: &str) -> Option<Version> {
        Self::parse_partial(raw).map(|(v, _)| v)
    }

    /// `major.minor` as written in a pin (`"8.3"`).
    pub fn major_minor(&self) -> String {
        format!("{}.{}", self.0[0], self.0[1])
    }

    fn bumped(&self, pos: usize) -> Version {
        let mut p = self.0;
        p[pos] += 1;
        for x in p.iter_mut().skip(pos + 1) {
            *x = 0;
        }
        Version(p)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0[0], self.0[1], self.0[2])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Ge,
    Gt,
    Le,
    Lt,
    Eq,
    Ne,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Comparator {
    op: Op,
    v: Version,
}

impl Comparator {
    fn matches(&self, v: &Version) -> bool {
        let ord = v.cmp(&self.v);
        match self.op {
            Op::Ge => ord != Ordering::Less,
            Op::Gt => ord == Ordering::Greater,
            Op::Le => ord != Ordering::Greater,
            Op::Lt => ord == Ordering::Less,
            Op::Eq => ord == Ordering::Equal,
            Op::Ne => ord != Ordering::Equal,
        }
    }
}

/// A parsed constraint: an OR of AND-groups. An empty AND-group matches anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Constraint {
    any_of: Vec<Vec<Comparator>>,
}

impl Constraint {
    /// Parse a constraint string. `Err` carries a short reason.
    pub fn parse(raw: &str, dialect: Dialect) -> Result<Constraint, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(Constraint {
                any_of: vec![Vec::new()],
            });
        }
        let normalized = raw.replace("||", "|");
        let mut any_of = Vec::new();
        for alt in normalized.split('|') {
            any_of.push(parse_group(alt.trim(), dialect)?);
        }
        Ok(Constraint { any_of })
    }

    /// Does `v` satisfy the constraint?
    pub fn matches(&self, v: &Version) -> bool {
        self.any_of
            .iter()
            .any(|group| group.iter().all(|c| c.matches(v)))
    }
}

fn cmp(op: Op, v: Version) -> Comparator {
    Comparator { op, v }
}

fn parse_group(group: &str, dialect: Dialect) -> Result<Vec<Comparator>, String> {
    if group.is_empty() {
        return Ok(Vec::new());
    }
    // Hyphen range: `A - B` (spaces required, so `8.3.0-RC1` is not one).
    if let Some((a, b)) = group.split_once(" - ") {
        let (lo, _) = Version::parse_partial(a).ok_or_else(|| format!("bad version `{a}`"))?;
        let (hi, n) = Version::parse_partial(b).ok_or_else(|| format!("bad version `{b}`"))?;
        let upper = if n == 3 {
            cmp(Op::Le, hi)
        } else {
            cmp(Op::Lt, hi.bumped(n - 1))
        };
        return Ok(vec![cmp(Op::Ge, lo), upper]);
    }

    // Tokenise on commas/whitespace, gluing a bare operator to its operand.
    let mut tokens: Vec<String> = Vec::new();
    let mut pending_op: Option<String> = None;
    for t in group
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
    {
        if t.chars().all(|c| "^~<>=!".contains(c)) {
            pending_op = Some(t.to_string());
            continue;
        }
        match pending_op.take() {
            Some(op) => tokens.push(format!("{op}{t}")),
            None => tokens.push(t.to_string()),
        }
    }
    if pending_op.is_some() {
        return Err("operator without a version".into());
    }

    let mut out = Vec::new();
    for t in tokens {
        out.extend(parse_token(&t, dialect)?);
    }
    Ok(out)
}

fn parse_token(token: &str, dialect: Dialect) -> Result<Vec<Comparator>, String> {
    // Stability flags: `@dev`, `@stable`.
    let token = token.split('@').next().unwrap_or(token);
    if token == "*" || token.is_empty() {
        return Ok(Vec::new());
    }
    let (op, rest) = split_op(token);
    let wildcard = rest.contains(['*', 'x', 'X'])
        && rest
            .chars()
            .any(|c| c.is_ascii_digit() || c == '*' || c == 'x' || c == 'X');
    if wildcard && rest.split('.').any(|p| matches!(p, "*" | "x" | "X")) {
        // `8.*` -> the prefix before the wildcard.
        let prefix: Vec<&str> = rest
            .split('.')
            .take_while(|p| !matches!(*p, "*" | "x" | "X"))
            .collect();
        if prefix.is_empty() {
            return Ok(Vec::new());
        }
        let (lo, n) = Version::parse_partial(&prefix.join("."))
            .ok_or_else(|| format!("bad version `{rest}`"))?;
        return Ok(match op {
            "" | "=" | "==" | "~" | "^" => vec![cmp(Op::Ge, lo), cmp(Op::Lt, lo.bumped(n - 1))],
            ">=" => vec![cmp(Op::Ge, lo)],
            ">" => vec![cmp(Op::Ge, lo.bumped(n - 1))],
            "<" => vec![cmp(Op::Lt, lo)],
            "<=" => vec![cmp(Op::Lt, lo.bumped(n - 1))],
            "!=" => vec![cmp(Op::Lt, lo), cmp(Op::Ge, lo.bumped(n - 1))],
            _ => return Err(format!("unsupported operator `{op}`")),
        });
    }

    let (v, n) = Version::parse_partial(rest).ok_or_else(|| format!("bad version `{rest}`"))?;
    Ok(match op {
        "^" => {
            let pos = (0..n).find(|&i| v.0[i] != 0).unwrap_or(n - 1);
            vec![cmp(Op::Ge, v), cmp(Op::Lt, v.bumped(pos))]
        }
        "~" => {
            let pos = match dialect {
                Dialect::Composer => {
                    if n >= 2 {
                        n - 2
                    } else {
                        0
                    }
                }
                Dialect::Npm => {
                    if n >= 2 {
                        1
                    } else {
                        0
                    }
                }
            };
            vec![cmp(Op::Ge, v), cmp(Op::Lt, v.bumped(pos))]
        }
        // A bare partial version is a range in practice (`20` == `20.x`).
        "" | "=" | "==" => {
            if n == 3 {
                vec![cmp(Op::Eq, v)]
            } else {
                vec![cmp(Op::Ge, v), cmp(Op::Lt, v.bumped(n - 1))]
            }
        }
        ">=" => vec![cmp(Op::Ge, v)],
        "<" => vec![cmp(Op::Lt, v)],
        ">" if dialect == Dialect::Npm && n < 3 => vec![cmp(Op::Ge, v.bumped(n - 1))],
        ">" => vec![cmp(Op::Gt, v)],
        "<=" if dialect == Dialect::Npm && n < 3 => vec![cmp(Op::Lt, v.bumped(n - 1))],
        "<=" => vec![cmp(Op::Le, v)],
        "!=" | "<>" => vec![cmp(Op::Ne, v)],
        _ => return Err(format!("unsupported operator `{op}`")),
    })
}

fn split_op(token: &str) -> (&str, &str) {
    let end = token
        .find(|c: char| !"^~<>=!".contains(c))
        .unwrap_or(token.len());
    (&token[..end], &token[end..])
}

/// Convenience: does the version string satisfy the constraint string? `None`
/// when either side can't be parsed (callers treat that as "can't tell").
pub fn satisfies(version: &str, constraint: &str, dialect: Dialect) -> Option<bool> {
    let v = Version::parse(version)?;
    let c = Constraint::parse(constraint, dialect).ok()?;
    Some(c.matches(&v))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(c: &str, v: &str, d: Dialect) -> bool {
        satisfies(v, c, d).unwrap_or_else(|| panic!("unparseable {c} / {v}"))
    }
    fn comp(c: &str, v: &str) -> bool {
        ok(c, v, Dialect::Composer)
    }
    fn npm(c: &str, v: &str) -> bool {
        ok(c, v, Dialect::Npm)
    }

    #[test]
    fn caret() {
        assert!(comp("^8.1", "8.1.0"));
        assert!(comp("^8.1", "8.4.2"));
        assert!(!comp("^8.1", "9.0.0"));
        assert!(!comp("^8.1", "8.0.9"));
        // 0.x carets pin the minor, 0.0.x pin the patch.
        assert!(comp("^0.3", "0.3.9"));
        assert!(!comp("^0.3", "0.4.0"));
        assert!(comp("^0.0.3", "0.0.3"));
        assert!(!comp("^0.0.3", "0.0.4"));
        assert!(comp("^0", "0.9.9"));
        assert!(!comp("^0", "1.0.0"));
    }

    #[test]
    fn tilde_differs_by_dialect() {
        assert!(comp("~1.2", "1.9.0"));
        assert!(!comp("~1.2", "2.0.0"));
        assert!(!npm("~1.2", "1.3.0"));
        assert!(npm("~1.2", "1.2.9"));
        assert!(comp("~8.1.0", "8.1.9"));
        assert!(!comp("~8.1.0", "8.2.0"));
        assert!(comp("~1", "1.9.9"));
        assert!(!comp("~1", "2.0.0"));
    }

    #[test]
    fn comparison_and_and() {
        assert!(comp(">=7.4", "8.3.0"));
        assert!(comp(">=7.4,<8.3", "8.2.9"));
        assert!(!comp(">=7.4,<8.3", "8.3.0"));
        assert!(comp(">=7.4 <8.3", "7.4.0"));
        assert!(comp(">= 7.4, < 8.3", "8.0.0"));
        assert!(comp("!=8.1.2", "8.1.3"));
        assert!(!comp("!=8.1.2", "8.1.2"));
        assert!(comp("<8.4", "8.3.99"));
        assert!(comp("<=8.3.1", "8.3.1"));
        assert!(!comp(">8.1", "8.1.0"));
        assert!(comp(">8.1", "8.1.1"));
        // npm: a partial `>8.1` means "past the whole 8.1 line".
        assert!(!npm(">8.1", "8.1.5"));
        assert!(npm(">8.1", "8.2.0"));
    }

    #[test]
    fn or_groups() {
        assert!(comp("^7.4 || ^8.0", "8.2.0"));
        assert!(comp("^7.4 || ^8.0", "7.4.33"));
        assert!(!comp("^7.4 || ^8.0", "7.3.0"));
        assert!(comp("^7.4 | ^8.0", "8.0.0"));
        assert!(npm("^18 || ^20", "20.11.0"));
        assert!(!npm("^18 || ^20", "19.0.0"));
    }

    #[test]
    fn wildcards() {
        assert!(comp("8.*", "8.4.1"));
        assert!(!comp("8.*", "9.0.0"));
        assert!(comp("8.3.*", "8.3.7"));
        assert!(!comp("8.3.*", "8.4.0"));
        assert!(comp("*", "1.2.3"));
        assert!(npm("20.x", "20.1.0"));
        assert!(comp(">=8.*", "8.0.0"));
    }

    #[test]
    fn hyphen_ranges() {
        assert!(comp("7.4 - 8.1", "8.1.9"));
        assert!(!comp("7.4 - 8.1", "8.2.0"));
        assert!(comp("7.4.0 - 8.1.0", "8.1.0"));
        assert!(!comp("7.4.0 - 8.1.0", "8.1.1"));
    }

    #[test]
    fn partial_and_decorated_versions() {
        assert!(npm("20", "20.11.1"));
        assert!(!npm("20", "21.0.0"));
        assert!(npm("v20.11.0", "20.11.0"));
        assert!(!npm("20.11.0", "20.11.1"));
        assert!(comp("^8.1@dev", "8.2.0"));
        assert!(comp(">=8.1.0-RC1", "8.1.0"));
        assert_eq!(Version::parse("v8.3.12-3+x").unwrap(), Version([8, 3, 12]));
        assert_eq!(Version::parse("8.3").unwrap().major_minor(), "8.3");
    }

    #[test]
    fn empty_and_invalid() {
        assert!(comp("", "1.0.0"));
        assert!(Constraint::parse("^", Dialect::Composer).is_err());
        assert!(Constraint::parse("dev-master", Dialect::Composer).is_err());
        assert!(satisfies("nope", "^1", Dialect::Composer).is_none());
        assert!(comp("^7.4 || ", "7.5.0"));
    }
}
