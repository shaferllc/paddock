//! DBGp, the Xdebug wire protocol: framing, a minimal XML reader, command encoding and the
//! validators for everything the browser can name. Pure functions, no IO, so hostile input is
//! unit-testable. `debugger.rs` owns the sockets.
//!
//! Frames from Xdebug are `<decimal length>\0<xml>\0`; commands to it are `name -i N -x v -- b64\0`.
//!
//! Bounds (every one is enforced before memory is committed): a frame is at most [`MAX_PACKET`]
//! bytes; the length prefix at most [`MAX_LEN_DIGITS`] digits; XML nests at most [`MAX_DEPTH`]
//! deep with at most [`MAX_NODES`] elements and [`MAX_ATTRS`] attributes each; a value sent to the
//! browser is cut at [`MAX_STR`] characters, a node's children at [`MAX_CHILDREN`], and one payload
//! at [`MAX_PROPS`] properties in all.
//!
//! The XML reader refuses DOCTYPE, ENTITY and processing instructions (other than the leading
//! `<?xml?>`), and knows only the five predefined entities plus numeric references, so there is
//! nothing to expand and nothing to fetch.
//!
//! Only the commands in [`COMMANDS`] can be encoded. `eval`, `property_set` and `expr` are not
//! among them: this debugger reads values, it never runs code the page typed.

use base64::Engine;
use serde_json::{json, Value};

pub const MAX_PACKET: usize = 256 * 1024;
pub const MAX_LEN_DIGITS: usize = 7;
pub const MAX_DEPTH: usize = 24;
pub const MAX_NODES: usize = 4000;
pub const MAX_ATTRS: usize = 32;
pub const MAX_STR: usize = 2048;
pub const MAX_CHILDREN: usize = 32;
pub const MAX_PROPS: usize = 300;
pub const MAX_NAME: usize = 256;

/// The only commands this client can send.
pub const COMMANDS: &[&str] = &[
    "feature_set",
    "breakpoint_set",
    "breakpoint_remove",
    "run",
    "step_into",
    "step_over",
    "step_out",
    "stack_get",
    "context_get",
    "property_get",
    "status",
    "stop",
    "detach",
];

pub type Result<T> = std::result::Result<T, String>;

// ---------------------------------------------------------------------------- framing

/// Take one complete frame off the front of `buf` (and drop its bytes), or `None` if more bytes
/// are needed. Errors on a malformed or oversized length so the caller can drop the connection;
/// the buffer never needs to grow past `MAX_PACKET + MAX_LEN_DIGITS + 2` bytes.
pub fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Vec<u8>>> {
    let Some(nul) = buf.iter().take(MAX_LEN_DIGITS + 1).position(|&b| b == 0) else {
        return if buf.len() > MAX_LEN_DIGITS {
            Err("length prefix too long".into())
        } else {
            Ok(None)
        };
    };
    let digits = &buf[..nul];
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return Err("malformed length prefix".into());
    }
    let len: usize = std::str::from_utf8(digits)
        .unwrap_or("")
        .parse()
        .map_err(|_| "bad length")?;
    if len > MAX_PACKET {
        return Err(format!(
            "packet of {len} bytes exceeds the {MAX_PACKET} byte limit"
        ));
    }
    let end = nul + 1 + len;
    if buf.len() < end + 1 {
        return Ok(None);
    }
    if buf[end] != 0 {
        return Err("frame not terminated by NUL".into());
    }
    let xml = buf[nul + 1..end].to_vec();
    buf.drain(..=end);
    Ok(Some(xml))
}

// ---------------------------------------------------------------------------- XML

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Node {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
    pub text: String,
}

impl Node {
    pub fn attr(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
    nodes: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.pos..]
    }
    fn eat(&mut self, lit: &str) -> bool {
        if self.rest().starts_with(lit) {
            self.pos += lit.len();
            true
        } else {
            false
        }
    }
    fn ws(&mut self) {
        let t = self.rest().trim_start_matches([' ', '\t', '\r', '\n']);
        self.pos = self.s.len() - t.len();
    }
    fn until(&mut self, end: &str) -> Result<&'a str> {
        let r = self.rest();
        let i = r
            .find(end)
            .ok_or_else(|| format!("unterminated, expected `{end}`"))?;
        self.pos += i + end.len();
        Ok(&r[..i])
    }
    fn name(&mut self) -> Result<String> {
        let r = self.rest();
        let n = r
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-' | '.')))
            .unwrap_or(r.len());
        if n == 0 || n > 64 {
            return Err("bad XML name".into());
        }
        self.pos += n;
        Ok(r[..n].to_string())
    }
    /// Skip comments; refuse any other markup declaration or processing instruction.
    fn skip_misc(&mut self) -> Result<()> {
        loop {
            self.ws();
            if self.eat("<!--") {
                self.until("-->")?;
            } else if self.rest().starts_with("<!") && !self.rest().starts_with("<![CDATA[") {
                return Err("DOCTYPE and entity declarations are refused".into());
            } else if self.rest().starts_with("<?") {
                return Err("processing instructions are refused".into());
            } else {
                return Ok(());
            }
        }
    }
}

fn decode_entities(raw: &str, out: &mut String) -> Result<()> {
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let semi = tail
            .find(';')
            .filter(|&n| n <= 10)
            .ok_or("bad entity reference")?;
        match &tail[..semi] {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            n if n.starts_with('#') => {
                let num = &n[1..];
                let code = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16),
                    None => num.parse(),
                };
                match code.ok().and_then(char::from_u32) {
                    Some(c) if c != '\0' => out.push(c),
                    _ => return Err("bad character reference".into()),
                }
            }
            _ => return Err("unknown entity (only the five predefined ones are known)".into()),
        }
        rest = &tail[semi + 1..];
    }
    out.push_str(rest);
    Ok(())
}

fn element(r: &mut Reader, depth: usize) -> Result<Node> {
    if depth > MAX_DEPTH {
        return Err("XML nested too deep".into());
    }
    r.nodes += 1;
    if r.nodes > MAX_NODES {
        return Err("too many XML elements".into());
    }
    let mut node = Node {
        name: r.name()?,
        ..Node::default()
    };
    loop {
        r.ws();
        if r.eat("/>") {
            return Ok(node);
        }
        if r.eat(">") {
            break;
        }
        if node.attrs.len() >= MAX_ATTRS {
            return Err("too many attributes".into());
        }
        let k = r.name()?;
        r.ws();
        if !r.eat("=") {
            return Err("attribute without a value".into());
        }
        r.ws();
        let q = if r.eat("\"") {
            "\""
        } else if r.eat("'") {
            "'"
        } else {
            return Err("unquoted attribute".into());
        };
        let raw = r.until(q)?;
        if raw.contains('<') {
            return Err("`<` in an attribute value".into());
        }
        if node.attrs.iter().any(|(n, _)| *n == k) {
            return Err("duplicate attribute".into());
        }
        let mut v = String::new();
        decode_entities(raw, &mut v)?;
        node.attrs.push((k, v));
    }
    loop {
        let lt = r.rest().find('<').ok_or("unterminated element")?;
        decode_entities(&r.rest()[..lt], &mut node.text)?;
        r.pos += lt;
        if r.eat("</") {
            let close = r.name()?;
            r.ws();
            if close != node.name || !r.eat(">") {
                return Err("mismatched end tag".into());
            }
            node.text = if node.children.is_empty() {
                node.text
            } else {
                node.text.trim().to_string()
            };
            return Ok(node);
        }
        if r.eat("<![CDATA[") {
            let t = r.until("]]>")?;
            node.text.push_str(t);
        } else if r.eat("<!--") {
            r.until("-->")?;
        } else if r.rest().starts_with("<!") {
            return Err("DOCTYPE and entity declarations are refused".into());
        } else if r.rest().starts_with("<?") {
            return Err("processing instructions are refused".into());
        } else {
            node.children.push(element_after_lt(r, depth + 1)?);
        }
    }
}

fn element_after_lt(r: &mut Reader, depth: usize) -> Result<Node> {
    if !r.eat("<") {
        return Err("expected an element".into());
    }
    element(r, depth)
}

/// Parse one XML document into a tree. See the module docs for what is refused.
pub fn parse_xml(input: &[u8]) -> Result<Node> {
    let s = std::str::from_utf8(input).map_err(|_| "packet is not UTF-8")?;
    let s = s.strip_prefix('\u{feff}').unwrap_or(s);
    let mut r = Reader {
        s,
        pos: 0,
        nodes: 0,
    };
    r.ws();
    if r.rest().starts_with("<?xml") {
        r.until("?>")?;
    }
    r.skip_misc()?;
    let root = element_after_lt(&mut r, 0)?;
    r.skip_misc()?;
    if !r.rest().is_empty() {
        return Err("trailing content after the root element".into());
    }
    Ok(root)
}

// ---------------------------------------------------------------------------- commands

/// Quote an argument value when it has whitespace or quotes (DBGp: double quotes, backslash escapes).
fn arg_value(v: &str) -> Result<String> {
    if v.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err("control character in a command argument".into());
    }
    if v.is_empty()
        || v.bytes()
            .any(|b| b == b' ' || b == b'\t' || b == b'"' || b == b'\\')
    {
        Ok(format!(
            "\"{}\"",
            v.replace('\\', "\\\\").replace('"', "\\\"")
        ))
    } else {
        Ok(v.to_string())
    }
}

/// Encode `name -i txid -f value ... [-- base64(data)]\0`. Only [`COMMANDS`] are allowed, flags
/// are single lowercase letters, and values cannot carry NUL or line breaks.
pub fn encode(name: &str, txid: u32, args: &[(char, &str)], data: Option<&str>) -> Result<Vec<u8>> {
    if !COMMANDS.contains(&name) {
        return Err(format!("command `{name}` is not allowed"));
    }
    let mut out = format!("{name} -i {txid}");
    for (flag, v) in args {
        if !flag.is_ascii_lowercase() || *flag == 'i' {
            return Err("bad argument flag".into());
        }
        out.push_str(&format!(" -{flag} {}", arg_value(v)?));
    }
    if let Some(d) = data {
        out.push_str(" -- ");
        out.push_str(&base64::engine::general_purpose::STANDARD.encode(d));
    }
    let mut bytes = out.into_bytes();
    bytes.push(0);
    Ok(bytes)
}

// ---------------------------------------------------------------------------- validators

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_' || !f.is_ascii())
        && c.all(|f| f.is_ascii_alphanumeric() || f == '_' || !f.is_ascii())
}

/// A read-only variable path: `$a`, `$a->b`, `$a['k']`, `$a[3]`, `$a::$b`, chained. No calls,
/// operators, whitespace or anything else a PHP evaluator could act on. Keys are quoted strings
/// without `$ { ( ) \ ' "` (so no interpolation) or digits.
pub fn valid_var_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_NAME || name.chars().any(char::is_control) {
        return false;
    }
    let b = name.as_bytes();
    let mut i = 0;
    let ident_end = |from: usize| {
        let rest = &name[from..];
        from + rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii()))
            .unwrap_or(rest.len())
    };
    if b[0] == b'$' {
        i = 1;
    }
    let e = ident_end(i);
    if !is_ident(&name[i..e]) {
        return false;
    }
    i = e;
    while i < b.len() {
        if name[i..].starts_with("->") {
            let e = ident_end(i + 2);
            if !is_ident(&name[i + 2..e]) {
                return false;
            }
            i = e;
        } else if name[i..].starts_with("::") {
            let s = if name[i + 2..].starts_with('$') {
                i + 3
            } else {
                i + 2
            };
            let e = ident_end(s);
            if !is_ident(&name[s..e]) {
                return false;
            }
            i = e;
        } else if b[i] == b'[' {
            let Some(close) = name[i..].find(']').map(|n| n + i) else {
                return false;
            };
            let key = &name[i + 1..close];
            let ok = if key.is_empty() {
                false
            } else if key.bytes().all(|c| c.is_ascii_digit()) {
                key.len() <= 12
            } else {
                let q = key.as_bytes()[0];
                key.len() >= 2
                    && (q == b'\'' || q == b'"')
                    && key.as_bytes()[key.len() - 1] == q
                    && !key[1..key.len() - 1]
                        .chars()
                        .any(|c| c.is_control() || "$(){}\\'\"[]".contains(c))
            };
            if !ok {
                return false;
            }
            i = close + 1;
        } else {
            return false;
        }
    }
    true
}

/// Turn the page's simple condition (`<variable path> <op> <literal>`) into the PHP expression
/// Xdebug evaluates. Not an expression language: one comparison, a validated path on the left, an
/// int, float, `true`/`false`/`null` or a plain quoted string on the right.
pub fn condition_expr(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let bad = || {
        "a condition is `$variable <op> value` with ==, !=, ===, !==, <, <=, > or >=".to_string()
    };
    let (lhs, rest) = raw.split_once(char::is_whitespace).ok_or_else(bad)?;
    let rest = rest.trim_start();
    let (op, rhs) = rest.split_once(char::is_whitespace).ok_or_else(bad)?;
    let rhs = rhs.trim();
    if !valid_var_name(lhs) || !["==", "!=", "===", "!==", "<", "<=", ">", ">="].contains(&op) {
        return Err(bad());
    }
    let lit_ok = matches!(rhs, "true" | "false" | "null")
        || rhs.parse::<i64>().is_ok()
        || (rhs.parse::<f64>().is_ok_and(f64::is_finite)
            && !rhs.contains(['e', 'E', 'n', 'i', 'N', 'I']))
        || (rhs.len() >= 2
            && matches!(rhs.as_bytes()[0], b'\'' | b'"')
            && rhs.as_bytes()[rhs.len() - 1] == rhs.as_bytes()[0]
            && rhs.len() <= 130
            && !rhs[1..rhs.len() - 1]
                .chars()
                .any(|c| c.is_control() || "$(){}\\'\"`".contains(c)));
    if !lit_ok {
        return Err(bad());
    }
    Ok(format!("{lhs} {op} {rhs}"))
}

// ---------------------------------------------------------------------------- responses

/// `Some(message)` when a response is a DBGp error.
pub fn response_error(resp: &Node) -> Option<String> {
    let e = resp.child("error")?;
    let msg = e
        .child("message")
        .map(|m| m.text.trim())
        .filter(|m| !m.is_empty())
        .unwrap_or("error");
    Some(format!(
        "{} (code {})",
        cut(msg, 200),
        e.attr("code").unwrap_or("?")
    ))
}

pub fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn decode_text(n: &Node) -> String {
    let raw = if n.attr("encoding") == Some("base64") {
        let clean: String = n
            .text
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "+/=".contains(*c))
            .collect();
        // Never decode more than the cap needs (4 base64 chars per 3 bytes, whole groups only).
        let take = clean.len().min(MAX_STR * 2) / 4 * 4;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&clean[..take])
            .unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        n.text.clone()
    };
    cut(&raw, MAX_STR)
}

/// Convert `<property>` elements to JSON for the page, within the payload budget.
pub fn props_json(nodes: &[Node]) -> Vec<Value> {
    let mut budget = MAX_PROPS;
    walk(nodes, &mut budget, 0)
}

fn walk(nodes: &[Node], budget: &mut usize, depth: usize) -> Vec<Value> {
    let mut out = Vec::new();
    for n in nodes
        .iter()
        .filter(|n| n.name == "property")
        .take(MAX_CHILDREN)
    {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let kids: Vec<Node> = n
            .children
            .iter()
            .filter(|c| c.name == "property")
            .cloned()
            .collect();
        let num: usize = n
            .attr("numchildren")
            .and_then(|v| v.parse().ok())
            .unwrap_or(kids.len());
        let children = if depth < 4 {
            walk(&kids, budget, depth + 1)
        } else {
            vec![]
        };
        out.push(json!({
            "name": cut(n.attr("name").unwrap_or("?"), 120),
            "full": n.attr("fullname").filter(|f| valid_var_name(f)).unwrap_or(""),
            "type": cut(n.attr("type").unwrap_or(""), 40),
            "class": n.attr("classname").map(|c| cut(c, 120)),
            "value": decode_text(n),
            "num": num,
            "children": children,
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(xml: &str) -> Vec<u8> {
        let mut v = format!("{}\0{xml}\0", xml.len()).into_bytes();
        v.shrink_to_fit();
        v
    }

    #[test]
    fn frames_split_across_reads_and_back_to_back() {
        let f = frame("<a/>");
        let mut buf = f[..3].to_vec();
        assert_eq!(take_frame(&mut buf).unwrap(), None);
        buf.extend_from_slice(&f[3..]);
        buf.extend_from_slice(&frame("<b/>"));
        assert_eq!(take_frame(&mut buf).unwrap().unwrap(), b"<a/>");
        assert_eq!(take_frame(&mut buf).unwrap().unwrap(), b"<b/>");
        assert!(buf.is_empty());
    }

    #[test]
    fn hostile_frames_are_refused_without_buffering() {
        for bad in [
            &b"abc\0<x/>\0"[..],
            b"\0<x/>\0",
            b"99999999\0",
            b"12345678901234567890",
            b"-5\0<x/>\0",
            b"4\0<a/>X",
        ] {
            assert!(
                take_frame(&mut bad.to_vec()).is_err(),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // Declared over the cap: refused from the prefix alone, before any payload arrives.
        assert!(take_frame(&mut format!("{}\0", MAX_PACKET + 1).into_bytes()).is_err());
        // A prefix with no NUL yet is fine while short, an error once it can't be a length.
        assert_eq!(take_frame(&mut b"12".to_vec()).unwrap(), None);
        assert!(take_frame(&mut vec![b'1'; MAX_LEN_DIGITS + 1]).is_err());
    }

    #[test]
    fn parses_an_init_packet() {
        let n = parse_xml(
            br#"<?xml version="1.0" encoding="iso-8859-1"?>
<init xmlns="urn:debugger_protocol_v1" fileuri="file:///srv/a b.php" language="PHP" idekey="X"><engine version="3.3"><![CDATA[Xdebug]]></engine></init>"#,
        )
        .unwrap();
        assert_eq!(n.name, "init");
        assert_eq!(n.attr("fileuri"), Some("file:///srv/a b.php"));
        assert_eq!(n.child("engine").unwrap().text, "Xdebug");
    }

    #[test]
    fn xml_refuses_doctype_entities_pis_and_malformed_input() {
        let bad: &[&str] = &[
            "<!DOCTYPE a [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><a>&x;</a>",
            "<a>&xxe;</a>",
            "<?xml version=\"1.0\"?><!DOCTYPE a><a/>",
            "<a><?php evil ?></a>",
            "<a><!ENTITY x \"y\"></a>",
            "<a b=1/>",
            "<a b=\"1\" b=\"2\"/>",
            "<a b=\"<\"/>",
            "<a></b>",
            "<a>",
            "<a/><b/>",
            "<a>&#0;</a>",
            "<a>&#x110000;</a>",
            "",
            "plain text",
        ];
        for x in bad {
            assert!(parse_xml(x.as_bytes()).is_err(), "{x}");
        }
        assert!(parse_xml(&[0xff, 0xfe, b'<', b'a', b'/', b'>']).is_err());
    }

    #[test]
    fn xml_limits_depth_nodes_and_attributes() {
        let deep = format!(
            "{}{}",
            "<a>".repeat(MAX_DEPTH + 2),
            "</a>".repeat(MAX_DEPTH + 2)
        );
        assert!(parse_xml(deep.as_bytes()).is_err());
        let ok = format!("{}{}", "<a>".repeat(MAX_DEPTH), "</a>".repeat(MAX_DEPTH));
        assert!(parse_xml(ok.as_bytes()).is_ok());
        let wide = format!("<r>{}</r>", "<p/>".repeat(MAX_NODES));
        assert!(parse_xml(wide.as_bytes()).is_err());
        let attrs: String = (0..=MAX_ATTRS).map(|i| format!(" a{i}=\"1\"")).collect();
        assert!(parse_xml(format!("<r{attrs}/>").as_bytes()).is_err());
        // Billion-laughs shape: nothing to expand, so it is just an unknown entity.
        assert!(parse_xml(b"<a>&lol9;</a>").is_err());
    }

    #[test]
    fn entities_cdata_and_comments() {
        let n =
            parse_xml(b"<a x=\"&lt;&amp;&#65;&#x42;\"><!-- hi -->t&gt;<![CDATA[<raw>&amp;]]></a>")
                .unwrap();
        assert_eq!(n.attr("x"), Some("<&AB"));
        assert_eq!(n.text, "t><raw>&amp;");
    }

    #[test]
    fn commands_are_allow_listed_and_quoted() {
        assert_eq!(encode("run", 3, &[], None).unwrap(), b"run -i 3\0");
        assert_eq!(
            encode("property_get", 4, &[('n', "$a['x']"), ('c', "0")], None).unwrap(),
            b"property_get -i 4 -n $a['x'] -c 0\0"
        );
        let e = String::from_utf8(
            encode(
                "breakpoint_set",
                5,
                &[('f', "file:///a b/\"c\".php")],
                Some("$x == 1"),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(e.contains("-f \"file:///a b/\\\"c\\\".php\""), "{e}");
        assert!(e.ends_with("-- JHggPT0gMQ==\0"), "{e}");
        for name in ["eval", "property_set", "expr", "source", "run; eval", ""] {
            assert!(encode(name, 1, &[], None).is_err(), "{name}");
        }
        assert!(encode("run", 1, &[('n', "a\0b")], None).is_err());
        assert!(encode("run", 1, &[('n', "a\r\nrun -i 9")], None).is_err());
        assert!(encode("run", 1, &[('I', "x")], None).is_err());
        assert!(encode("run", 1, &[('i', "x")], None).is_err());
    }

    #[test]
    fn variable_names_are_read_only_paths() {
        for ok in [
            "$a",
            "$this->items",
            "$a['k']",
            "$a[3]",
            "$a->b[0]['x y']",
            "$_GET",
            "$a::$b",
            "Foo::BAR",
            "$a[\"k\"]->c",
        ] {
            assert!(valid_var_name(ok), "{ok}");
        }
        for bad in [
            "",
            "$",
            "$a b",
            "$a()",
            "system('id')",
            "$a;phpinfo()",
            "$a->b()",
            "`ls`",
            "$a['x'.phpinfo()]",
            "$a[$b]",
            "$a['$b']",
            "$a['{$b}']",
            "$a\n",
            "$a['\\']",
            "$a[]",
            "$a->",
            "$a[1",
            "$a + 1",
            "${a}",
            "$a['x']['y",
        ] {
            assert!(!valid_var_name(bad), "{bad}");
        }
        assert!(!valid_var_name(&format!("${}", "a".repeat(MAX_NAME))));
    }

    #[test]
    fn conditions_are_one_safe_comparison() {
        assert_eq!(condition_expr("$i == 3").unwrap(), "$i == 3");
        assert_eq!(
            condition_expr("$user->name !== 'bob'").unwrap(),
            "$user->name !== 'bob'"
        );
        assert_eq!(condition_expr("$a['k'] >= 1.5").unwrap(), "$a['k'] >= 1.5");
        for bad in [
            "system('id') == 1",
            "$i == phpinfo()",
            "$i == 3 && exit()",
            "$i = 3",
            "$i == $j",
            "$i == 'a'.'b'",
            "$i == 'a$b'",
            "$i",
            "",
            "$i == 1e999",
            "$i == NAN",
            "$i == 'x\\'",
            "$i == `ls`",
        ] {
            assert!(condition_expr(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn properties_are_decoded_and_bounded() {
        let big = base64::engine::general_purpose::STANDARD.encode("x".repeat(MAX_STR * 3));
        let kids: String = (0..100).map(|i| format!("<property name=\"{i}\" fullname=\"$a[{i}]\" type=\"int\"><![CDATA[{i}]]></property>")).collect();
        let xml = format!(
            "<response><property name=\"$s\" fullname=\"$s\" type=\"string\" encoding=\"base64\"><![CDATA[{big}]]></property>\
             <property name=\"$a\" fullname=\"$a\" type=\"array\" numchildren=\"100\" children=\"1\">{kids}</property>\
             <property name=\"$o\" fullname=\"system('x')\" type=\"object\" classname=\"Foo\"/></response>"
        );
        let n = parse_xml(xml.as_bytes()).unwrap();
        let props = props_json(&n.children);
        assert_eq!(props.len(), 3);
        assert!(props[0]["value"].as_str().unwrap().chars().count() <= MAX_STR + 1);
        assert_eq!(props[1]["children"].as_array().unwrap().len(), MAX_CHILDREN);
        assert_eq!(props[1]["num"], 100);
        assert_eq!(
            props[2]["full"], "",
            "an unsafe fullname is never handed back for expansion"
        );
        // Garbage base64 decodes to nothing, never panics.
        let n =
            parse_xml(b"<r><property name=\"a\" encoding=\"base64\">!!!</property></r>").unwrap();
        assert_eq!(props_json(&n.children)[0]["value"], "");
    }

    #[test]
    fn dbgp_errors_surface() {
        let n = parse_xml(
            b"<response><error code=\"5\"><message><![CDATA[bad]]></message></error></response>",
        )
        .unwrap();
        assert_eq!(response_error(&n).unwrap(), "bad (code 5)");
        assert!(response_error(&parse_xml(b"<response/>").unwrap()).is_none());
    }
}
