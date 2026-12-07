//! Panics and stack traces in plain process output: Go, Rust, Python, Node and
//! Ruby, so a site written in any of them shows up in Exceptions without an SDK.
//!
//! [`parse`] is a pure function over a chunk of log text. A trace cut in half by
//! a poll boundary is reported as two partial entries (ponytail: carry the tail
//! over to the next poll if that ever matters).

use std::path::{Component, Path};

use crate::exceptions::{Entry, Frame};

const MAX_TRACE: usize = 6000;
const MAX_FRAMES: usize = 100;

/// Does `file` belong to a dependency or the language runtime rather than the app?
pub(crate) fn vendor_path(file: &str) -> bool {
    const MARKS: [&str; 17] = [
        "/vendor/",
        "/node_modules/",
        "site-packages",
        "dist-packages",
        "/.cargo/registry",
        "/.cargo/git",
        "/rustc/",
        "/pkg/mod/",
        "/go/src/",
        "/libexec/src/",
        "/src/runtime/",
        "/gems/",
        "/lib/ruby/",
        "/lib/python",
        "node:",
        "<frozen",
        "<internal:",
    ];
    file.is_empty()
        || MARKS.iter().any(|m| file.contains(m))
        || file.starts_with("vendor/")
        || file.starts_with("node_modules/")
}

fn frame(file: &str, line: u32, call: &str, root: &Path) -> Frame {
    let file = file
        .strip_prefix("file://")
        .unwrap_or(file)
        .trim_start_matches("./");
    let abs = Path::new(file).is_absolute();
    let outside = abs && !root.as_os_str().is_empty() && !Path::new(file).starts_with(root);
    let open = abs
        && !root.as_os_str().is_empty()
        && Path::new(file).starts_with(root)
        && !Path::new(file)
            .components()
            .any(|c| matches!(c, Component::ParentDir));
    Frame {
        file: file.to_string(),
        line,
        call: call.trim().to_string(),
        vendor: vendor_path(file) || outside,
        open,
    }
}

/// `path:12` / `path:12:5` → (path, 12).
fn loc(s: &str) -> Option<(&str, u32)> {
    let s = s.trim();
    let (head, last) = s.rsplit_once(':')?;
    let n: u32 = last.parse().ok()?;
    match head.rsplit_once(':') {
        Some((f, l)) if l.parse::<u32>().is_ok() => Some((f, l.parse().ok()?)),
        _ => Some((head, n)),
    }
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").chars().take(300).collect()
}

/// Build the entry: location is the top in-app frame (else the top frame).
fn entry(
    language: &'static str,
    class: &str,
    message: &str,
    lines: &[&str],
    frames: Vec<Frame>,
) -> Entry {
    let top = frames.iter().find(|f| !f.vendor).or(frames.first());
    let location = top
        .map(|f| format!("{}:{}", f.file, f.line))
        .unwrap_or_default();
    let mut trace: String = lines.join("\n").chars().take(MAX_TRACE).collect();
    if lines.join("\n").chars().count() > MAX_TRACE {
        trace.push_str("\n…");
    }
    let mut frames = frames;
    frames.truncate(MAX_FRAMES);
    Entry {
        timestamp: String::new(),
        level: "ERROR".into(),
        class: class.to_string(),
        message: first_line(message),
        location,
        trace,
        language,
        frames,
    }
}

/// Every recognisable panic or traceback in `text`, oldest first.
pub fn parse(text: &str, root: &Path) -> Vec<Entry> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let hit = go(&lines, i, root)
            .or_else(|| rust(&lines, i, root))
            .or_else(|| python(&lines, i, root))
            .or_else(|| node(&lines, i, root))
            .or_else(|| ruby(&lines, i, root));
        match hit {
            Some((e, next)) => {
                out.push(e);
                i = next.max(i + 1);
            }
            None => i += 1,
        }
    }
    out
}

type Hit = Option<(Entry, usize)>;

/// `panic: msg` / `fatal error: msg`, `goroutine N [running]:`, then `pkg.Func(args)` + `\t/file.go:LINE +0x..` pairs.
fn go(l: &[&str], i: usize, root: &Path) -> Hit {
    let (class, msg) = [("panic: ", "panic"), ("fatal error: ", "fatal error")]
        .into_iter()
        .find_map(|(p, c)| l[i].strip_prefix(p).map(|m| (c, m)))?;
    let g = (i + 1..l.len().min(i + 10))
        .find(|&j| l[j].starts_with("goroutine ") && l[j].contains('['))?;
    let mut frames = Vec::new();
    let mut j = g + 1;
    while j + 1 < l.len()
        && !l[j].is_empty()
        && !l[j].starts_with(char::is_whitespace)
        && l[j + 1].starts_with('\t')
    {
        let Some((file, line)) = loc(l[j + 1].trim().split(" +0x").next().unwrap_or("")) else {
            break;
        };
        let call = l[j]
            .strip_suffix(')')
            .and_then(|s| s.rfind('(').map(|k| &s[..k]))
            .unwrap_or(l[j]);
        frames.push(frame(file, line, call, root));
        j += 2;
    }
    Some((entry("go", class, msg, &l[i..j], frames), j))
}

/// `thread 'main' panicked at src/main.rs:10:5:` (or the pre-1.73 `'msg', file:L:C`), then an optional `stack backtrace:`.
fn rust(l: &[&str], i: usize, root: &Path) -> Hit {
    let rest = l[i].split_once(" panicked at ")?.1;
    if !l[i].trim_start().starts_with("thread '") {
        return None;
    }
    let mut j = i + 1;
    let (file, line, msg);
    if let Some(r) = rest.strip_prefix('\'') {
        // old: 'message', file:L:C
        let (m, at) = r.rsplit_once("', ")?;
        let (f, ln) = loc(at)?;
        (file, line, msg) = (f.to_string(), ln, m.to_string());
    } else {
        let (f, ln) = loc(rest.trim_end_matches(':'))?;
        let start = j;
        while j < l.len()
            && !l[j].is_empty()
            && !l[j].starts_with("stack backtrace:")
            && !l[j].starts_with("note:")
        {
            j += 1;
        }
        (file, line, msg) = (f.to_string(), ln, l[start..j].join("\n"));
    }
    let mut frames = vec![frame(&file, line, "panicked here", root)];
    // The backtrace follows, possibly after a `note:` line and a blank.
    let bt = (j..l.len().min(j + 3)).find(|&k| l[k].trim() == "stack backtrace:");
    if let Some(b) = bt {
        j = b + 1;
        while j < l.len() {
            let Some((n, func)) = l[j].trim_start().split_once(": ") else {
                break;
            };
            if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) {
                break;
            }
            // `foo::bar::h0123456789abcdef` carries a hash.
            let func = match func.rsplit_once("::h") {
                Some((f, h)) if h.len() == 16 && h.bytes().all(|c| c.is_ascii_hexdigit()) => f,
                _ => func,
            };
            j += 1;
            let at = l
                .get(j)
                .and_then(|s| s.trim_start().strip_prefix("at "))
                .and_then(loc);
            if at.is_some() {
                j += 1;
            }
            let (f, ln) = at.unwrap_or(("", 0));
            frames.push(frame(f, ln, func, root));
        }
    }
    Some((entry("rust", "panic", &msg, &l[i..j], frames), j))
}

/// `Traceback (most recent call last):`, `  File "x.py", line N, in fn` pairs, then `ExcType: msg`.
fn python(l: &[&str], i: usize, root: &Path) -> Hit {
    if l[i].trim_end() != "Traceback (most recent call last):" {
        return None;
    }
    let mut frames = Vec::new();
    let mut j = i + 1;
    while j < l.len() && l[j].starts_with(' ') {
        if let Some(r) = l[j].trim_start().strip_prefix("File \"") {
            let (file, r) = r.split_once("\", line ")?;
            let (n, func) = r.split_once(", in ").unwrap_or((r, ""));
            frames.push(frame(file, n.trim().parse().unwrap_or(0), func, root));
        }
        j += 1; // source lines and ^^^^ markers are skipped
    }
    let last = l.get(j)?;
    let (class, msg) = last.split_once(": ").unwrap_or((last, ""));
    if class.is_empty()
        || !class
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
        || frames.is_empty()
    {
        return None;
    }
    frames.reverse(); // Python prints oldest first
    Some((entry("python", class, msg, &l[i..=j], frames), j + 1))
}

/// A header line followed by indented `    at fn (file:line:col)` lines.
fn node(l: &[&str], i: usize, root: &Path) -> Hit {
    let h = l[i];
    if h.is_empty() || h.starts_with(char::is_whitespace) || !l.get(i + 1)?.starts_with("    at ") {
        return None;
    }
    let mut frames = Vec::new();
    let mut j = i + 1;
    while j < l.len() && l[j].starts_with("    at ") {
        let s = l[j]
            .trim_start()
            .strip_prefix("at ")?
            .trim_start_matches("async ");
        let (call, at) = match s
            .strip_suffix(')')
            .and_then(|s| s.rfind(" (").map(|k| (&s[..k], &s[k + 2..])))
        {
            Some(p) => p,
            None => ("", s),
        };
        let (file, line) = loc(at).unwrap_or((at, 0));
        frames.push(frame(file, line, call, root));
        j += 1;
    }
    let h = h.strip_prefix("Uncaught ").unwrap_or(h);
    let ident = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$'))
    };
    let (class, msg) = match h.split_once(": ") {
        Some((t, m)) if ident(t) => (t, m),
        _ if ident(h) => (h, ""),
        _ => ("Error", h),
    };
    Some((entry("node", class, msg, &l[i..j], frames), j))
}

/// `file.rb:12:in 'meth': msg (Class)` then `\tfrom file.rb:3:in 'caller'` lines.
fn ruby(l: &[&str], i: usize, root: &Path) -> Hit {
    // `file:12:in 'meth'` → frame; the quote may be a backtick, and `meth` may hold quotes of its own.
    fn site<'a>(s: &'a str, root: &Path) -> Option<(Frame, &'a str)> {
        let k = s.find(":in ")?;
        let (file, line) = s[..k].rsplit_once(':')?;
        let after = &s[k + 4..];
        let q = after.strip_prefix(['`', '\''])?;
        let end = q.find("'")?;
        let f = frame(file, line.parse().ok()?, &q[..end], root);
        (!file.contains(' ') && file.ends_with(".rb")).then_some((f, &q[end + 1..]))
    }
    let (f0, rest) = site(l[i], root)?;
    let rest = rest.strip_prefix(": ").unwrap_or(rest);
    let (msg, class) = match rest
        .strip_suffix(')')
        .and_then(|r| r.rfind(" (").map(|k| (&r[..k], &r[k + 2..])))
    {
        Some((m, c))
            if c.chars()
                .all(|c| c.is_alphanumeric() || c == ':' || c == '_')
                && !c.is_empty() =>
        {
            (m, Some(c))
        }
        _ => (rest, None),
    };
    let mut frames = vec![f0];
    let mut j = i + 1;
    while j < l.len() {
        let Some(r) = l[j].trim_start().strip_prefix("from ") else {
            break;
        };
        let Some((f, _)) = site(r, root) else { break };
        frames.push(f);
        j += 1;
    }
    if class.is_none() && frames.len() < 2 {
        return None;
    }
    Some((
        entry(
            "ruby",
            class.unwrap_or("RuntimeError"),
            msg,
            &l[i..j],
            frames,
        ),
        j,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GO: &str = "2026/12/05 10:00:00 listening\npanic: runtime error: index out of range [5] with length 3\n\ngoroutine 18 [running]:\nmain.handler(0xc000123456, {0x1, 0x2})\n\t/srv/app/main.go:42 +0x1d\nnet/http.HandlerFunc.ServeHTTP(0x1, {0x2, 0x3})\n\t/usr/local/go/src/net/http/server.go:2136 +0x29\ncreated by net/http.(*Server).Serve in goroutine 1\n\t/usr/local/go/src/net/http/server.go:3086 +0x4c5\nexit status 2\n";

    #[test]
    fn go_panic() {
        let es = parse(GO, Path::new("/srv/app"));
        assert_eq!(es.len(), 1);
        let e = &es[0];
        assert_eq!((e.language, e.class.as_str()), ("go", "panic"));
        assert_eq!(
            e.message,
            "runtime error: index out of range [5] with length 3"
        );
        assert_eq!(e.location, "/srv/app/main.go:42");
        assert_eq!(e.frames.len(), 3);
        assert_eq!(
            e.frames[0],
            Frame {
                file: "/srv/app/main.go".into(),
                line: 42,
                call: "main.handler".into(),
                vendor: false,
                open: true
            }
        );
        assert!(e.frames[1].vendor && e.frames[2].vendor);
    }

    const RUST: &str = "thread 'main' panicked at src/main.rs:10:5:\ncalled `Option::unwrap()` on a `None` value\nstack backtrace:\n   0: rust_begin_unwind\n             at /rustc/abc123/library/std/src/panicking.rs:645:5\n   1: core::panicking::panic\n   2: app::run::h0123456789abcdef\n             at ./src/main.rs:10:5\n   3: app::main\n             at ./src/main.rs:4:5\nnote: Some details are omitted.\n";

    #[test]
    fn rust_panic_with_backtrace_and_old_format() {
        let es = parse(RUST, Path::new("/srv/app"));
        assert_eq!(es.len(), 1);
        let e = &es[0];
        assert_eq!(
            (e.language, e.class.as_str(), e.message.as_str()),
            (
                "rust",
                "panic",
                "called `Option::unwrap()` on a `None` value"
            )
        );
        assert_eq!(e.location, "src/main.rs:10");
        assert_eq!(e.frames.len(), 5);
        assert!(e.frames[1].vendor, "rustc path");
        assert_eq!(
            (
                e.frames[3].call.as_str(),
                e.frames[3].file.as_str(),
                e.frames[3].line,
                e.frames[3].vendor
            ),
            ("app::run", "src/main.rs", 10, false)
        );
        let old = parse("thread 'worker' panicked at 'index out of bounds', src/lib.rs:7:9\nnote: run with `RUST_BACKTRACE=1`\n", Path::new("/p"));
        assert_eq!(
            (old[0].message.as_str(), old[0].location.as_str()),
            ("index out of bounds", "src/lib.rs:7")
        );
    }

    #[test]
    fn python_traceback_is_newest_first() {
        let t = "Traceback (most recent call last):\n  File \"/srv/app/app.py\", line 9, in <module>\n    main()\n  File \"/usr/lib/python3/site-packages/x.py\", line 3, in helper\n    raise ValueError(\"bad\")\nValueError: bad input 7\n";
        let es = parse(t, Path::new("/srv/app"));
        let e = &es[0];
        assert_eq!(
            (e.language, e.class.as_str(), e.message.as_str()),
            ("python", "ValueError", "bad input 7")
        );
        assert_eq!(e.frames[0].call, "helper");
        assert!(e.frames[0].vendor && !e.frames[1].vendor);
        assert_eq!(e.location, "/srv/app/app.py:9");
    }

    #[test]
    fn node_error() {
        let t = "TypeError: Cannot read properties of undefined (reading 'x')\n    at handler (/srv/app/server.js:12:9)\n    at async /srv/app/server.js:30:3\n    at Layer.handle (/srv/app/node_modules/express/lib/router/layer.js:95:5)\n    at node:internal/main:1:1\n";
        let e = &parse(t, Path::new("/srv/app"))[0];
        assert_eq!((e.language, e.class.as_str()), ("node", "TypeError"));
        assert_eq!(e.frames.len(), 4);
        assert_eq!(
            (e.frames[0].call.as_str(), e.frames[0].line),
            ("handler", 12)
        );
        assert_eq!(
            (e.frames[1].call.as_str(), e.frames[1].file.as_str()),
            ("", "/srv/app/server.js")
        );
        assert!(e.frames[2].vendor && e.frames[3].vendor);
        assert_eq!(e.location, "/srv/app/server.js:12");
    }

    #[test]
    fn ruby_error() {
        let t =
            "app.rb:5:in 'divide': divided by 0 (ZeroDivisionError)\n\tfrom app.rb:9:in '<main>'\n";
        let e = &parse(t, Path::new("/srv/app"))[0];
        assert_eq!(
            (e.language, e.class.as_str(), e.message.as_str()),
            ("ruby", "ZeroDivisionError", "divided by 0")
        );
        assert_eq!(
            (e.frames.len(), e.frames[1].line, e.frames[0].call.as_str()),
            (2, 9, "divide")
        );
        assert!(
            parse("see foo.rb:5:in 'x': hello\n", Path::new("/")).is_empty(),
            "needs a class or a from-line"
        );
    }

    #[test]
    fn plain_text_and_truncations_never_panic() {
        assert!(parse(
            "just a log line\nanother: one\n  indented\n",
            Path::new("/")
        )
        .is_empty());
        for src in [GO, RUST] {
            for n in 0..src.len() {
                let _ = parse(&src[..n], Path::new("/srv/app"));
            }
        }
    }
}
