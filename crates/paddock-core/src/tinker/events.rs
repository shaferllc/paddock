//! Typed view of the runner's NDJSON events and value nodes
//! (`docs/tinker-protocol.md` §3), plus the line parser that keeps user output
//! from ever being mistaken for an event.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One step of an error trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub line: u32,
    #[serde(default)]
    pub call: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionItem {
    pub label: String,
    pub kind: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub insert: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriverInfo {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub detected: bool,
    /// `custom` only: the driver file exists (it is never executed to find out).
    #[serde(default)]
    pub present: bool,
    #[serde(default)]
    pub trusted: bool,
}

/// A runner event. Fields beyond the protocol table that the runner adds
/// (`magic`, `ms` on a magic-comment result, `prefix` on completions) are
/// optional so older/newer peers interoperate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
pub enum Event {
    Start {
        #[serde(default)]
        driver: String,
        /// PHP version; empty for other languages (see `runtime`).
        #[serde(default)]
        php: String,
        #[serde(default)]
        sapi: String,
        #[serde(default)]
        cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        framework_version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// e.g. `Python 3.12.1`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime: Option<String>,
    },
    Stdout {
        #[serde(default)]
        line: Option<u32>,
        text: String,
    },
    Result {
        #[serde(default)]
        line: Option<u32>,
        value: Node,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expr: Option<String>,
        /// `time` | `queries` | `memory` when produced by a magic comment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        magic: Option<String>,
    },
    Dump {
        #[serde(default)]
        line: Option<u32>,
        value: Node,
    },
    Query {
        sql: String,
        #[serde(default)]
        bindings: Vec<Value>,
        #[serde(default)]
        ms: f64,
        #[serde(default)]
        connection: String,
        #[serde(default)]
        line: Option<u32>,
    },
    Mail {
        #[serde(default)]
        subject: String,
        #[serde(default)]
        from: String,
        #[serde(default)]
        to: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        html: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default)]
        line: Option<u32>,
    },
    Log {
        level: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<Value>,
    },
    Warning {
        severity: String,
        message: String,
        #[serde(default)]
        file: String,
        #[serde(default)]
        line: u32,
    },
    Error {
        class: String,
        message: String,
        #[serde(default)]
        file: String,
        #[serde(default)]
        line: u32,
        #[serde(default)]
        trace: Vec<Frame>,
    },
    Completions {
        items: Vec<CompletionItem>,
        /// The partial word the items were filtered by.
        #[serde(default)]
        prefix: String,
    },
    Drivers {
        selected: String,
        drivers: Vec<DriverInfo>,
    },
    End {
        #[serde(default)]
        ms: f64,
        #[serde(default)]
        memory_peak: u64,
        #[serde(default)]
        queries: u64,
        ok: bool,
    },
    /// An event type this build does not know about (newer runner).
    #[serde(other)]
    Unknown,
}

/// A tagged value (`docs/tinker-protocol.md` §3.1). Map-shaped fields keep the
/// raw JSON so key order survives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Node {
    Null,
    Bool {
        v: bool,
    },
    Int {
        v: i64,
    },
    Float {
        v: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repr: Option<String>,
    },
    String {
        v: String,
        #[serde(default)]
        len: u64,
        #[serde(default)]
        truncated: bool,
        #[serde(default)]
        binary: bool,
    },
    Array {
        #[serde(default)]
        len: u64,
        #[serde(default)]
        list: bool,
        items: Vec<ArrayItem>,
        #[serde(default)]
        truncated: bool,
    },
    Object {
        class: String,
        #[serde(default)]
        id: String,
        props: Vec<Prop>,
        #[serde(default)]
        truncated: bool,
    },
    Model {
        class: String,
        #[serde(default)]
        table: String,
        attributes: Value,
        #[serde(default)]
        relations: Value,
        #[serde(default)]
        dirty: Vec<String>,
        #[serde(default)]
        exists: bool,
    },
    Collection {
        class: String,
        #[serde(default)]
        len: u64,
        items: Vec<Node>,
        #[serde(default)]
        truncated: bool,
    },
    Closure {
        #[serde(default)]
        file: String,
        #[serde(default)]
        line: u32,
    },
    Resource {
        #[serde(rename = "type")]
        kind: String,
    },
    Enum {
        class: String,
        case: String,
        #[serde(default)]
        value: Option<Value>,
    },
    Datetime {
        class: String,
        iso: String,
        #[serde(default)]
        human: String,
    },
    Html {
        v: String,
    },
    Recursion {
        #[serde(rename = "ref")]
        reference: String,
    },
    Depth {
        #[serde(default)]
        class: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArrayItem {
    pub key: Value,
    pub value: Node,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prop {
    pub name: String,
    #[serde(default)]
    pub vis: String,
    pub value: Node,
}

/// What one line of runner stdout turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// A genuine event, with its raw JSON line (the `n` stamp removed, key order
    /// preserved) for forwarding.
    Event(Event, String),
    /// Anything else: output that did not come through the runner's own channel.
    Output(String),
}

/// Classify one stdout line. With a `nonce`, only objects stamped `"n": nonce`
/// count as events, so user code that prints JSON lookalikes (or writes to
/// STDOUT directly) can never forge or corrupt an event.
pub fn parse_line(line: &str, nonce: Option<&str>) -> Line {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if !trimmed.starts_with('{') {
        return Line::Output(trimmed.to_string());
    }
    let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(trimmed) else {
        return Line::Output(trimmed.to_string());
    };
    if !obj.get("t").is_some_and(Value::is_string) {
        return Line::Output(trimmed.to_string());
    }
    if let Some(want) = nonce {
        if obj.get("n").and_then(Value::as_str) != Some(want) {
            return Line::Output(trimmed.to_string());
        }
    }
    let stamped = obj.remove("n");
    // The runner appends `"n"` last, so cutting it textually keeps key order
    // (model column order matters to the UI); re-serialise only as a fallback.
    let raw = match stamped.as_ref().and_then(Value::as_str) {
        Some(n) => {
            let suffix = format!(",\"n\":{}}}", serde_json::to_string(n).unwrap_or_default());
            match trimmed.strip_suffix(&suffix) {
                Some(head) => format!("{head}}}"),
                None => Value::Object(obj.clone()).to_string(),
            }
        }
        None => trimmed.to_string(),
    };
    match serde_json::from_value::<Event>(Value::Object(obj)) {
        Ok(ev) => Line::Event(ev, raw),
        Err(_) => Line::Event(Event::Unknown, raw),
    }
}

/// Short single-line-ish rendering of a raw value node for terminals.
pub fn render_value(node: &Value, depth: usize) -> String {
    let k = node.get("k").and_then(Value::as_str).unwrap_or("");
    let s = |key: &str| {
        node.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match k {
        "null" => "null".into(),
        "bool" => node["v"].as_bool().unwrap_or(false).to_string(),
        "int" => node["v"].to_string(),
        "float" => match node["v"].as_f64() {
            Some(f) => format!("{f:?}"),
            None => s("repr"),
        },
        "string" => {
            if node["binary"].as_bool().unwrap_or(false) {
                format!("<binary {} bytes>", node["len"].as_u64().unwrap_or(0))
            } else {
                let more = if node["truncated"].as_bool().unwrap_or(false) {
                    "…"
                } else {
                    ""
                };
                format!("{:?}{more}", s("v"))
            }
        }
        "array" | "collection" => {
            let pad = "  ".repeat(depth + 1);
            let items = node["items"].as_array().cloned().unwrap_or_default();
            if items.is_empty() {
                return "[]".into();
            }
            let mut out = String::from("[\n");
            for (i, it) in items.iter().enumerate() {
                if k == "array" {
                    let key = match &it["key"] {
                        Value::String(x) => format!("{x:?}"),
                        other => other.to_string(),
                    };
                    out += &format!("{pad}{key} => {},\n", render_value(&it["value"], depth + 1));
                } else {
                    out += &format!("{pad}{i} => {},\n", render_value(it, depth + 1));
                }
            }
            let total = node["len"].as_u64().unwrap_or(items.len() as u64);
            if node["truncated"].as_bool().unwrap_or(false) {
                out += &format!("{pad}… {} more\n", total.saturating_sub(items.len() as u64));
            }
            out += &format!("{}]", "  ".repeat(depth));
            if k == "collection" {
                format!("{} {out}", s("class"))
            } else {
                out
            }
        }
        "object" => {
            let pad = "  ".repeat(depth + 1);
            let mut out = format!("{} {{\n", s("class"));
            for p in node["props"].as_array().cloned().unwrap_or_default() {
                let vis = match p["vis"].as_str() {
                    Some("protected") => "#",
                    Some("private") => "-",
                    _ => "+",
                };
                out += &format!(
                    "{pad}{vis}{}: {},\n",
                    p["name"].as_str().unwrap_or(""),
                    render_value(&p["value"], depth + 1)
                );
            }
            out += &format!("{}}}", "  ".repeat(depth));
            out
        }
        "model" => {
            let pad = "  ".repeat(depth + 1);
            let mut out = format!("{} {{\n", s("class"));
            if let Some(attrs) = node["attributes"].as_object() {
                for (name, v) in attrs {
                    out += &format!("{pad}{name}: {},\n", render_value(v, depth + 1));
                }
            }
            if let Some(rels) = node["relations"].as_object() {
                for (name, v) in rels {
                    out += &format!("{pad}{name}(): {},\n", render_value(v, depth + 1));
                }
            }
            out += &format!("{}}}", "  ".repeat(depth));
            out
        }
        "closure" => format!("Closure ({}:{})", s("file"), node["line"]),
        "resource" => format!("resource({})", s("type")),
        "enum" => format!("{}::{}", s("class"), s("case")),
        "datetime" => format!("{} {} ({})", s("class"), s("iso"), s("human")),
        "html" => s("v"),
        "recursion" => format!("*RECURSION* {}", s("ref")),
        "depth" => format!("{} {{…}}", s("class")),
        _ => node.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(line: &str, nonce: Option<&str>) -> Event {
        match parse_line(line, nonce) {
            Line::Event(e, _) => e,
            Line::Output(o) => panic!("not an event: {o}"),
        }
    }

    #[test]
    fn parses_every_documented_event() {
        assert!(matches!(
            ev(
                r#"{"t":"start","driver":"laravel","php":"8.4.1","sapi":"cli","cwd":"/a","framework_version":"11.0"}"#,
                None
            ),
            Event::Start {
                framework_version: Some(_),
                ..
            }
        ));
        assert!(matches!(
            ev(r#"{"t":"stdout","line":null,"text":"hi"}"#, None),
            Event::Stdout { line: None, .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"result","line":3,"value":{"k":"int","v":2},"expr":"1+1"}"#,
                None
            ),
            Event::Result {
                line: Some(3),
                value: Node::Int { v: 2 },
                ..
            }
        ));
        assert!(matches!(
            ev(r#"{"t":"dump","line":1,"value":{"k":"null"}}"#, None),
            Event::Dump { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"query","sql":"select 1","bindings":[1,"a"],"ms":0.5,"connection":"sqlite"}"#,
                None
            ),
            Event::Query { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"mail","subject":"s","from":"a@b","to":["c@d"]}"#,
                None
            ),
            Event::Mail { .. }
        ));
        assert!(matches!(
            ev(r#"{"t":"log","level":"info","message":"m"}"#, None),
            Event::Log { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"warning","severity":"notice","message":"m","file":"f","line":2}"#,
                None
            ),
            Event::Warning { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"error","class":"E","message":"m","file":"f","line":2,"trace":[{"file":"a","line":1,"call":"f()"}]}"#,
                None
            ),
            Event::Error { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"completions","items":[{"label":"where","kind":"method","detail":"","insert":"where($1)"}]}"#,
                None
            ),
            Event::Completions { .. }
        ));
        assert!(matches!(
            ev(
                r#"{"t":"end","ms":1.5,"memory_peak":2097152,"queries":0,"ok":true}"#,
                None
            ),
            Event::End { ok: true, .. }
        ));
    }

    #[test]
    fn unknown_event_types_do_not_break_the_stream() {
        assert_eq!(ev(r#"{"t":"from_the_future","x":1}"#, None), Event::Unknown);
    }

    #[test]
    fn nonce_is_required_and_stripped() {
        let good = r#"{"t":"end","ok":true,"n":"abc"}"#;
        match parse_line(good, Some("abc")) {
            Line::Event(Event::End { ok: true, .. }, raw) => {
                assert_eq!(raw, r#"{"t":"end","ok":true}"#)
            }
            other => panic!("{other:?}"),
        }
        // A forged event without (or with the wrong) nonce is just output.
        assert!(matches!(
            parse_line(r#"{"t":"end","ok":true}"#, Some("abc")),
            Line::Output(_)
        ));
        assert!(matches!(
            parse_line(r#"{"t":"end","ok":true,"n":"zzz"}"#, Some("abc")),
            Line::Output(_)
        ));
    }

    #[test]
    fn non_events_are_output() {
        for l in [
            "hello",
            "",
            "{not json",
            "[1,2]",
            r#"{"no_t":1}"#,
            r#"{"t":5}"#,
        ] {
            assert!(matches!(parse_line(l, None), Line::Output(_)), "{l}");
        }
    }

    #[test]
    fn value_nodes_roundtrip() {
        let nodes = vec![
            json!({"k":"null"}),
            json!({"k":"bool","v":true}),
            json!({"k":"int","v":1}),
            json!({"k":"float","v":1.5}),
            json!({"k":"float","v":null,"repr":"NAN"}),
            json!({"k":"string","v":"x","len":1,"truncated":false,"binary":false}),
            json!({"k":"array","len":1,"list":true,"items":[{"key":0,"value":{"k":"int","v":1}}],"truncated":false}),
            json!({"k":"object","class":"A\\B","id":"#1","props":[{"name":"x","vis":"public","value":{"k":"null"}}],"truncated":false}),
            json!({"k":"model","class":"M","table":"t","attributes":{"id":{"k":"int","v":1}},"relations":{},"dirty":["id"],"exists":true}),
            json!({"k":"collection","class":"C","len":1,"items":[{"k":"int","v":1}],"truncated":false}),
            json!({"k":"closure","file":"f","line":3}),
            json!({"k":"resource","type":"stream"}),
            json!({"k":"enum","class":"S","case":"On","value":"on"}),
            json!({"k":"datetime","class":"Carbon\\Carbon","iso":"2026-12-03T10:00:00+00:00","human":"2 hours ago"}),
            json!({"k":"html","v":"<p>"}),
            json!({"k":"recursion","ref":"#1"}),
            json!({"k":"depth","class":"X"}),
        ];
        for n in nodes {
            let typed: Node =
                serde_json::from_value(n.clone()).unwrap_or_else(|e| panic!("{n}: {e}"));
            assert_ne!(typed, Node::Unknown, "{n}");
            let back = serde_json::to_value(&typed).unwrap();
            assert_eq!(back["k"], n["k"]);
        }
        let unknown: Node = serde_json::from_value(json!({"k":"hologram"})).unwrap();
        assert_eq!(unknown, Node::Unknown);
    }

    #[test]
    fn renders_nested_values() {
        let v = json!({"k":"array","len":2,"list":false,"truncated":true,"items":[
            {"key":"a","value":{"k":"int","v":1}},
            {"key":"b","value":{"k":"string","v":"x","len":1,"truncated":false,"binary":false}}]});
        let out = render_value(&v, 0);
        assert!(
            out.contains(r#""a" => 1,"#) && out.contains(r#""b" => "x","#),
            "{out}"
        );
        assert!(
            render_value(&json!({"k":"string","v":"","len":4,"binary":true}), 0)
                .contains("binary 4")
        );
    }
}
