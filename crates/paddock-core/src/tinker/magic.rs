//! Magic comments for Python, Ruby and JavaScript/TypeScript (§6): `?`/`dump`,
//! `time` and `!`, written `# ?` or `//?`.
//!
//! A source rewrite that keeps every line on its own line, so the runners need
//! no support and error line numbers do not move. It only touches a line that is
//! plainly one whole statement; anything else is left exactly as written.

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Python,
    Ruby,
    Js,
}

struct Line<'a> {
    text: &'a str,
    /// The code part with string contents blanked (same byte offsets as `text`).
    masked: String,
    comment: &'a str,
    /// Innermost open bracket where the line starts, and open count before/after.
    inside: Option<char>,
    depth: (usize, usize),
    /// Starts inside a multi-line string or block comment.
    continued: bool,
}

/// Is a `{` after `before` (the same line so far) a block of statements?
fn opens_block(before: &str) -> bool {
    let b = before.trim_end();
    b.is_empty()
        || [")", "=>", "else", "try", "finally", "do"]
            .iter()
            .any(|end| b.ends_with(end))
}

fn scan(code: &str, lang: Lang) -> Vec<Line<'_>> {
    let mut out = Vec::new();
    let mut stack: Vec<char> = Vec::new();
    let mut quote: Option<&str> = None; // `*/` while in a block comment
    for text in code.split('\n') {
        let (inside, before, continued) = (stack.last().copied(), stack.len(), quote.is_some());
        let mut masked = String::new();
        let mut comment = "";
        let mut i = 0;
        while i < text.len() {
            let rest = &text[i..];
            let c = rest.chars().next().unwrap_or(' ');
            let mut n = c.len_utf8();
            if let Some(q) = quote {
                if rest.starts_with(q) {
                    n = q.len();
                    quote = None;
                    masked.push_str(if q == "*/" { "  " } else { q });
                } else {
                    if c == '\\' && q != "*/" {
                        n += rest[n..].chars().next().map_or(0, char::len_utf8);
                    }
                    masked.extend(std::iter::repeat_n('_', n));
                }
            } else if (lang == Lang::Js && rest.starts_with("//")) || (lang != Lang::Js && c == '#')
            {
                comment = &rest[if lang == Lang::Js { 2 } else { 1 }..];
                break;
            } else if lang == Lang::Js && rest.starts_with("/*") {
                n = 2;
                quote = Some("*/");
                masked.push_str("  ");
            } else if matches!(c, '"' | '\'' | '`') {
                let q = ["\"\"\"", "'''", "\"", "'", "`"]
                    .into_iter()
                    .filter(|q| lang == Lang::Python || q.len() == 1)
                    .find(|q| rest.starts_with(q))
                    .unwrap_or("`");
                n = q.len();
                quote = Some(q);
                masked.push_str(q);
            } else {
                match c {
                    '(' | '[' => stack.push(c),
                    // `o` marks a JavaScript class body or object literal, where
                    // no statement can be added.
                    '{' => stack.push(if lang == Lang::Js && !opens_block(&masked) {
                        'o'
                    } else {
                        '{'
                    }),
                    ')' | ']' | '}' => {
                        stack.pop();
                    }
                    _ => {}
                }
                masked.push(c);
            }
            i += n;
        }
        // A plain quote does not outlive its line in Python or JavaScript.
        if matches!(quote, Some("\"" | "'")) && lang != Lang::Ruby && !text.ends_with('\\') {
            quote = None;
        }
        out.push(Line {
            text,
            masked,
            comment,
            inside,
            depth: (before, stack.len()),
            continued,
        });
    }
    out
}

const BLOCK_WORDS: &[&str] = &[
    "assert",
    "async",
    "begin",
    "break",
    "case",
    "catch",
    "class",
    "continue",
    "def",
    "del",
    "do",
    "elif",
    "else",
    "elsif",
    "end",
    "ensure",
    "except",
    "export",
    "finally",
    "for",
    "from",
    "function",
    "global",
    "if",
    "import",
    "interface",
    "module",
    "next",
    "nonlocal",
    "pass",
    "raise",
    "rescue",
    "return",
    "switch",
    "throw",
    "try",
    "type",
    "unless",
    "until",
    "when",
    "while",
    "with",
    "yield",
];

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Does this JavaScript line expect its body on the next one?
fn braceless(line: &str) -> bool {
    let head = line.trim_start_matches('}').trim_start();
    let head = head.strip_prefix("else ").unwrap_or(head);
    let first: String = head.chars().take_while(|c| is_name(*c)).collect();
    line.ends_with("else")
        || line.ends_with(')') && matches!(first.as_str(), "if" | "for" | "while")
}

/// Is `lines[i]` one whole statement that can have another one beside it?
fn whole_statement(lines: &[Line], i: usize, lang: Lang) -> bool {
    let l = &lines[i];
    let code = l.masked.trim().trim_end_matches(';').trim_end();
    let brace_ok = match l.inside {
        None => true,
        Some('{') => lang == Lang::Js,
        _ => false,
    };
    let first: String = code.chars().take_while(|c| is_name(*c)).collect();
    // A leading `[` or `(` continues the previous line only in JavaScript.
    let starts_ok = code.starts_with(|c: char| {
        is_name(c)
            || matches!(c, '"' | '\'' | '`' | '@' | ':')
            || lang != Lang::Js && matches!(c, '[' | '(')
    }) && !(lang == Lang::Python && code.starts_with('@'));
    // `key: value` inside an object literal.
    let property = lang == Lang::Js && code[first.len()..].trim_start().starts_with(':');
    const OPEN: &[char] = &[
        ',', '+', '-', '*', '/', '=', '&', '|', '.', '\\', '?', ':', '(', '[', '{', '<', '>',
    ];
    let dangling = code.ends_with(OPEN) && !code.ends_with("++") && !code.ends_with("--");
    let previous = lines[..i]
        .iter()
        .rev()
        .map(|p| p.masked.trim())
        .find(|p| !p.is_empty())
        .unwrap_or("");
    let previous_open = previous.ends_with([',', '+', '-', '*', '/', '=', '&', '|', '.', '\\', '?'])
        && !previous.ends_with("++")
        && !previous.ends_with("--")
        // A braceless `if (x)` / `else` takes exactly one statement.
        || lang == Lang::Js && braceless(previous);
    let next = lines[i + 1..]
        .iter()
        .map(|n| n.masked.trim())
        .find(|n| !n.is_empty())
        .unwrap_or("");
    let next_continues = next.starts_with(['.', '?', ':', '+', '*', '|', '&']);
    !l.continued
        && l.depth.0 == l.depth.1
        && brace_ok
        && starts_ok
        && !property
        && !BLOCK_WORDS.contains(&first.as_str())
        && !dangling
        && !previous_open
        && !next_continues
        && !code.ends_with(" do")
}

/// `Ok(Some(name))` for an assignment to a plain name, `Ok(None)` for a bare
/// expression, `Err` for an assignment whose target cannot be re-read safely.
fn target(masked: &str) -> Result<Option<String>, ()> {
    let b = masked.as_bytes();
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let prev = i.checked_sub(1).map(|p| b[p]);
                let next = b.get(i + 1).copied();
                if matches!(next, Some(b'=' | b'>' | b'~'))
                    || matches!(prev, Some(b'=' | b'!' | b'<' | b'>'))
                {
                    continue;
                }
                let mut lhs = masked[..i].trim_end_matches(['+', '-', '*', '/', '|', '&', '%']);
                lhs = lhs.trim();
                for word in ["const ", "let ", "var "] {
                    lhs = lhs.strip_prefix(word).unwrap_or(lhs).trim_start();
                }
                let name = lhs.split(':').next().unwrap_or("").trim();
                let plain =
                    !name.is_empty() && name.chars().all(|c| is_name(c) || c == '.' || c == '@');
                return if plain {
                    Ok(Some(name.into()))
                } else {
                    Err(())
                };
            }
            _ => {}
        }
    }
    let declares = ["const ", "let ", "var "]
        .iter()
        .any(|w| masked.trim_start().starts_with(w));
    if declares {
        Err(())
    } else {
        Ok(None)
    }
}

/// `code` with its magic comments applied. Other languages come back unchanged.
pub(super) fn rewrite(language: &str, code: &str) -> String {
    let lang = match language {
        "python" => Lang::Python,
        "ruby" => Lang::Ruby,
        "javascript" | "typescript" => Lang::Js,
        _ => return code.into(),
    };
    // Heredocs and =begin blocks are beyond the scanner.
    let opaque = |l: &str| l.starts_with("=begin") || l.contains("<<~") || l.contains("<<-");
    if lang == Lang::Ruby && code.lines().any(opaque) {
        return code.into();
    }
    let lines = scan(code, lang);
    let last = lines.iter().rposition(|l| !l.masked.trim().is_empty());
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, l) in lines.iter().enumerate() {
        let word = l.comment.trim();
        let (show, time, skip) = (word == "?" || word == "dump", word == "time", word == "!");
        if !(show || time || skip) || !whole_statement(&lines, i, lang) {
            out.push(l.text.into());
            continue;
        }
        let end = l.masked.trim_end().trim_end_matches(';').trim_end().len();
        let indent = &l.text[..l.text.len() - l.text.trim_start().len()];
        let stmt = l.text[indent.len()..end].to_string();
        let tail = &l.text[l.text.len() - l.comment.len() - if lang == Lang::Js { 2 } else { 1 }..];
        let assigned = target(&l.masked[..end]);
        let is_last = Some(i) == last;
        let body = if skip {
            Some(if lang == Lang::Python { "pass" } else { "" }.to_string())
        } else if show {
            match &assigned {
                // As the last line, the value becomes the result.
                Ok(Some(name)) if is_last => Some(format!("{stmt}; {name}")),
                Ok(Some(name)) => Some(format!("{stmt}; dump({name})")),
                // The last expression is the result already.
                Ok(None) if !is_last => Some(format!("dump({stmt})")),
                _ => None,
            }
        } else {
            let (open, close) = match lang {
                Lang::Python => (
                    "_pd_t = __import__('time').perf_counter()".to_string(),
                    "dump('%.2f ms' % ((__import__('time').perf_counter() - _pd_t) * 1000))"
                        .to_string(),
                ),
                Lang::Ruby => (
                    "_pd_t = Process.clock_gettime(Process::CLOCK_MONOTONIC)".to_string(),
                    "dump(format('%.2f ms', (Process.clock_gettime(Process::CLOCK_MONOTONIC) - _pd_t) * 1000))"
                        .to_string(),
                ),
                Lang::Js => (
                    format!("const _pdt{i} = performance.now()"),
                    format!("dump((performance.now() - _pdt{i}).toFixed(2) + \" ms\")"),
                ),
            };
            match &assigned {
                Ok(None) if is_last => {
                    let keep = if lang == Lang::Js { "const " } else { "" };
                    Some(format!(
                        "{open}; {keep}_pdr{i} = ({stmt}); {close}; _pdr{i}"
                    ))
                }
                _ => Some(format!("{open}; {stmt}; {close}")),
            }
        };
        out.push(match body {
            Some(b) => format!("{indent}{b} {tail}"),
            None => l.text.into(),
        });
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_expressions_and_assignments() {
        assert_eq!(
            rewrite("python", "x = 1  #?\nlen('#?') # dump\nx"),
            "x = 1; dump(x) #?\ndump(len('#?')) # dump\nx"
        );
        assert_eq!(
            rewrite("javascript", "const a: number = 2; //?\nfoo(a) //?\na"),
            "const a: number = 2; dump(a) //?\ndump(foo(a)) //?\na"
        );
        assert_eq!(
            rewrite("ruby", "@n += 1 #?\n[1].sum #?\n2"),
            "@n += 1; dump(@n) #?\ndump([1].sum) #?\n2"
        );
    }

    #[test]
    fn keeps_blocks_and_skips() {
        assert_eq!(
            rewrite("python", "if x:\n    y = 2  # ?\n    boom()  # !"),
            "if x:\n    y = 2; dump(y) # ?\n    pass # !"
        );
        assert!(rewrite("python", "work()  # time\n1").starts_with("_pd_t = "));
    }

    #[test]
    fn rewrites_inside_function_bodies() {
        assert_eq!(
            rewrite(
                "javascript",
                "function f() {\n  const y = 1 //?\n  return y\n}\nf()"
            ),
            "function f() {\n  const y = 1; dump(y) //?\n  return y\n}\nf()"
        );
        assert_eq!(rewrite("python", "x = 1 #?"), "x = 1; x #?");
    }

    #[test]
    fn leaves_anything_unsure_alone() {
        for (lang, code) in [
            ("python", "s = \"\"\"\nfoo()  #?\n\"\"\"\ns"),
            ("python", "f(a,\n  b)  #?\n1"),
            ("python", "d = {\n  'a': 1  #?\n}\nd"),
            ("python", "for x in y:  #?\n    pass"),
            ("javascript", "if (x)\n  go() //?\n1"),
            ("javascript", "const o = {\n  a: 1 //?\n}\no"),
            ("javascript", "const o = {\n  a //?\n}\no"),
            ("javascript", "class A {\n  x = 1 //?\n}\nnew A()"),
            ("javascript", "foo() //?\n  .then(x)"),
            ("javascript", "const { a } = o //?\na"),
            ("javascript", "'http://?'\n`\n//?\n`"),
            ("ruby", "x = <<~T\n  a #?\nT\nx"),
            ("ruby", "puts \"#{a}\"\n1"),
            ("go", "x := 1 //?"),
        ] {
            assert_eq!(rewrite(lang, code), code, "{lang}: {code}");
        }
    }
}
