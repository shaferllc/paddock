//! HTTP mock definitions: canned third-party APIs served locally.
//!
//! A mock is a TOML file (`~/.paddock/mocks/<name>.toml`) holding an ordered
//! list of routes. The first route whose method, path and `when` matchers fit
//! the request wins; anything else gets a 404 that explains the miss. This
//! module is pure (parse, validate, match, OpenAPI import); the daemon serves
//! it (see `paddockd::mocks`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// A route body may not exceed this many bytes.
pub const MAX_BODY: usize = 1 << 20;
/// The artificial delay is clamped to this.
pub const MAX_DELAY_MS: u64 = 10_000;
/// Routes per mock.
pub const MAX_ROUTES: usize = 500;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mock {
    /// Always the file stem; a `name` in the file must agree with it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Latency added to every reply (clamped to [`MAX_DELAY_MS`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u64>,
    #[serde(rename = "route", skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    /// `GET`, `POST`, … or `*` for any.
    pub method: String,
    /// `/v1/charges/:id`, or a trailing `*` (`/static/*`) for the rest.
    pub path: String,
    pub status: u16,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    #[serde(skip_serializing_if = "When::is_empty")]
    pub when: When,
}

impl Default for Route {
    fn default() -> Self {
        Route {
            method: "GET".into(),
            path: "/".into(),
            status: 200,
            headers: BTreeMap::new(),
            body: None,
            when: When::default(),
        }
    }
}

/// Inline text, or a TOML table / array that is served as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Body {
    Text(String),
    Json(Value),
}

/// Extra matchers: every listed header (name case-insensitive) and query
/// parameter must be present with exactly that value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct When {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub header: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub query: BTreeMap<String, String>,
}

impl When {
    fn is_empty(&self) -> bool {
        self.header.is_empty() && self.query.is_empty()
    }
}

/// What to send back.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub delay: Duration,
    /// Index of the matched route; `None` for the 404 miss.
    pub matched: Option<usize>,
}

/// A mock name doubles as a hostname label (`<name>.mock.test`).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `/v1/charges/:id` against `/v1/charges/ch_1`; a trailing `*` takes the rest.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    let pat: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let got: Vec<&str> = path.trim_matches('/').split('/').collect();
    for (i, p) in pat.iter().enumerate() {
        if *p == "*" && i == pat.len() - 1 {
            return true;
        }
        match got.get(i) {
            Some(g) if p.starts_with(':') && p.len() > 1 => {
                if g.is_empty() {
                    return false;
                }
            }
            Some(g) if g == p => {}
            _ => return false,
        }
    }
    pat.len() == got.len()
}

impl Mock {
    pub fn parse(name: &str, text: &str) -> Result<Mock, String> {
        let mut m: Mock = toml::from_str(text).map_err(|e| e.to_string())?;
        if !m.name.is_empty() && m.name != name {
            return Err(format!("name `{}` does not match the file name `{name}`", m.name));
        }
        m.name = name.to_string();
        m.validate()?;
        Ok(m)
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_name(&self.name) {
            return Err(format!("`{}` is not a valid mock name (a-z, 0-9, `-`)", self.name));
        }
        if self.routes.len() > MAX_ROUTES {
            return Err(format!("too many routes (max {MAX_ROUTES})"));
        }
        for r in &self.routes {
            if !r.path.starts_with('/') {
                return Err(format!("route path `{}` must start with `/`", r.path));
            }
            if !(100..=599).contains(&r.status) {
                return Err(format!("route {} {}: bad status {}", r.method, r.path, r.status));
            }
            if r.body_bytes().len() > MAX_BODY {
                return Err(format!("route {} {}: body over {} bytes", r.method, r.path, MAX_BODY));
            }
        }
        Ok(())
    }

    pub fn delay(&self) -> Duration {
        Duration::from_millis(self.delay_ms.unwrap_or(0).min(MAX_DELAY_MS))
    }

    /// The first route that fits. `query` and `headers` are decoded pairs.
    pub fn find(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
    ) -> Option<usize> {
        self.routes.iter().position(|r| {
            (r.method == "*" || r.method.eq_ignore_ascii_case(method))
                && path_matches(&r.path, path)
                && r.when.header.iter().all(|(k, v)| {
                    headers.iter().any(|(hk, hv)| hk.eq_ignore_ascii_case(k) && hv == v)
                })
                && r.when.query.iter().all(|(k, v)| query.iter().any(|(qk, qv)| qk == k && qv == v))
        })
    }

    pub fn respond(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
    ) -> Reply {
        let delay = self.delay();
        match self.find(method, path, query, headers) {
            Some(i) => {
                let r = &self.routes[i];
                let mut h: Vec<(String, String)> =
                    r.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                if !h.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                    let body = r.body_bytes();
                    let json = matches!(r.body, Some(Body::Json(_)))
                        || matches!(body.first(), Some(b'{' | b'['));
                    let ct = if json { "application/json" } else { "text/plain; charset=utf-8" };
                    h.push(("content-type".into(), ct.into()));
                }
                Reply { status: r.status, headers: h, body: r.body_bytes(), delay, matched: Some(i) }
            }
            None => {
                let routes: Vec<String> =
                    self.routes.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
                let body = json!({
                    "error": "no mock route matched",
                    "mock": self.name,
                    "method": method,
                    "path": path,
                    "routes": routes,
                });
                Reply {
                    status: 404,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: serde_json::to_vec_pretty(&body).unwrap_or_default(),
                    delay,
                    matched: None,
                }
            }
        }
    }
}

impl Route {
    pub fn body_bytes(&self) -> Vec<u8> {
        match &self.body {
            None => Vec::new(),
            Some(Body::Text(s)) => s.clone().into_bytes(),
            Some(Body::Json(v)) => v.to_string().into_bytes(),
        }
    }
}

/// `<home>/mocks`
pub fn mocks_dir(home: Option<&str>) -> crate::error::Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("mocks"))
}

/// Every `*.toml` in `dir`. A broken file is reported, not fatal.
pub fn load_dir(dir: &Path) -> Vec<Result<Mock, String>> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            Mock::parse(&stem, &text).map_err(|e| format!("{}: {e}", p.display()))
        })
        .collect()
}

// ---- OpenAPI 3 import (JSON only) ----

const METHODS: [&str; 7] = ["get", "put", "post", "delete", "patch", "head", "options"];

/// Turn an OpenAPI 3 JSON document into a mock: one route per path+method,
/// answering with the first 2xx response's example (or a minimal value built
/// from its schema).
pub fn import_openapi(name: &str, doc: &str) -> Result<Mock, String> {
    let root: Value = serde_json::from_str(doc)
        .map_err(|e| format!("not valid JSON ({e}); only JSON OpenAPI files are supported"))?;
    let paths = root
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("no `paths` object — is this an OpenAPI 3 document?")?;
    let mut routes = Vec::new();
    for (path, item) in paths {
        let mock_path = openapi_path(path);
        for m in METHODS {
            let Some(op) = item.get(m) else { continue };
            let (status, resp) = first_2xx(op).unwrap_or((200, &Value::Null));
            let body = resp
                .pointer("/content/application~1json")
                .and_then(|c| media_example(c, &root));
            let mut headers = BTreeMap::new();
            let body = match body {
                Some(v) if status != 204 => {
                    headers.insert("content-type".to_string(), "application/json".to_string());
                    Some(Body::Text(serde_json::to_string_pretty(&v).unwrap_or_default()))
                }
                _ => None,
            };
            routes.push(Route {
                method: m.to_uppercase(),
                path: mock_path.clone(),
                status,
                headers,
                body,
                when: When::default(),
            });
        }
    }
    let mock = Mock { name: name.to_string(), delay_ms: None, routes };
    mock.validate()?;
    Ok(mock)
}

/// `/pets/{id}` -> `/pets/:id`
fn openapi_path(p: &str) -> String {
    p.split('/')
        .map(|s| match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            Some(n) => format!(":{n}"),
            None => s.to_string(),
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn first_2xx(op: &Value) -> Option<(u16, &Value)> {
    let mut found: Vec<(u16, &Value)> = op
        .get("responses")?
        .as_object()?
        .iter()
        .filter_map(|(k, v)| k.parse::<u16>().ok().filter(|c| (200..300).contains(c)).map(|c| (c, v)))
        .collect();
    found.sort_by_key(|(c, _)| *c);
    found.into_iter().next()
}

fn media_example(media: &Value, root: &Value) -> Option<Value> {
    if let Some(e) = media.get("example") {
        return Some(e.clone());
    }
    if let Some(e) = media.get("examples").and_then(Value::as_object).and_then(|m| m.values().next()) {
        if let Some(v) = e.get("value") {
            return Some(v.clone());
        }
    }
    media.get("schema").map(|s| example_of(s, root, 0))
}

/// A minimal value for a schema. Depth-limited so a recursive `$ref` ends.
fn example_of(schema: &Value, root: &Value, depth: u8) -> Value {
    if depth > 6 {
        return Value::Null;
    }
    if let Some(r) = schema.get("$ref").and_then(Value::as_str) {
        return match r.strip_prefix('#').and_then(|p| root.pointer(p)) {
            Some(t) => example_of(t, root, depth + 1),
            None => Value::Null,
        };
    }
    for k in ["example", "default"] {
        if let Some(v) = schema.get(k) {
            return v.clone();
        }
    }
    if let Some(v) = schema.get("enum").and_then(|e| e.get(0)) {
        return v.clone();
    }
    for k in ["oneOf", "anyOf"] {
        if let Some(s) = schema.get(k).and_then(|a| a.get(0)) {
            return example_of(s, root, depth + 1);
        }
    }
    if let Some(parts) = schema.get("allOf").and_then(Value::as_array) {
        let mut out = serde_json::Map::new();
        for p in parts {
            if let Value::Object(o) = example_of(p, root, depth + 1) {
                out.extend(o);
            }
        }
        return Value::Object(out);
    }
    let ty = schema.get("type").and_then(Value::as_str).unwrap_or(
        if schema.get("properties").is_some() { "object" } else { "" },
    );
    match ty {
        "string" => json!(match schema.get("format").and_then(Value::as_str) {
            Some("date-time") => "2024-01-01T00:00:00Z",
            Some("date") => "2024-01-01",
            Some("uuid") => "00000000-0000-0000-0000-000000000000",
            Some("email") => "user@example.com",
            Some("uri") | Some("url") => "https://example.com",
            _ => "string",
        }),
        "integer" | "number" => json!(0),
        "boolean" => json!(false),
        "array" => match schema.get("items") {
            Some(i) => json!([example_of(i, root, depth + 1)]),
            None => json!([]),
        },
        "object" => {
            let mut out = serde_json::Map::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (k, v) in props {
                    out.insert(k.clone(), example_of(v, root, depth + 1));
                }
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    const SAMPLE: &str = r#"
delay_ms = 20

[[route]]
method = "POST"
path = "/v1/charges"
status = 201
body = '{"id":"ch_1"}'

[[route]]
method = "GET"
path = "/v1/charges/:id"
body = { id = "ch_1", paid = true }

[[route]]
method = "GET"
path = "/v1/customers"
[route.when.query]
limit = "1"

[[route]]
method = "*"
path = "/files/*"
status = 202
[route.when.header]
Authorization = "Bearer sk_test"
"#;

    #[test]
    fn matching_params_wildcards_and_first_match() {
        assert!(path_matches("/v1/charges/:id", "/v1/charges/ch_9"));
        assert!(!path_matches("/v1/charges/:id", "/v1/charges"));
        assert!(!path_matches("/v1/charges/:id", "/v1/charges/a/b"));
        assert!(path_matches("/files/*", "/files/a/b/c"));
        assert!(path_matches("/files/*", "/files"));
        assert!(!path_matches("/files/*", "/other/a"));
        assert!(path_matches("/", "/"));
        assert!(path_matches("/a/", "/a"));
        let m = Mock::parse("stripe", SAMPLE).unwrap();
        assert_eq!(m.find("POST", "/v1/charges", &[], &[]), Some(0));
        assert_eq!(m.find("get", "/v1/charges/x", &[], &[]), Some(1));
        assert_eq!(m.find("GET", "/v1/charges", &[], &[]), None);
    }

    #[test]
    fn when_matchers() {
        let m = Mock::parse("stripe", SAMPLE).unwrap();
        assert_eq!(m.find("GET", "/v1/customers", &[], &[]), None);
        assert_eq!(m.find("GET", "/v1/customers", &q(&[("limit", "1")]), &[]), Some(2));
        assert_eq!(m.find("GET", "/v1/customers", &q(&[("limit", "2")]), &[]), None);
        let h = q(&[("authorization", "Bearer sk_test")]);
        assert_eq!(m.find("DELETE", "/files/a", &[], &h), Some(3));
        assert_eq!(m.find("DELETE", "/files/a", &[], &[]), None);
    }

    #[test]
    fn replies_and_miss() {
        let m = Mock::parse("stripe", SAMPLE).unwrap();
        let r = m.respond("GET", "/v1/charges/1", &[], &[]);
        assert_eq!(r.status, 200);
        assert_eq!(r.matched, Some(1));
        assert!(r.headers.iter().any(|(k, v)| k == "content-type" && v == "application/json"));
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["paid"], true);
        let miss = m.respond("GET", "/nope", &[], &[]);
        assert_eq!(miss.status, 404);
        assert_eq!(miss.matched, None);
        let v: Value = serde_json::from_slice(&miss.body).unwrap();
        assert_eq!(v["path"], "/nope");
        assert_eq!(v["routes"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn delay_is_capped() {
        let mut m = Mock::parse("a", SAMPLE).unwrap();
        assert_eq!(m.delay(), Duration::from_millis(20));
        m.delay_ms = Some(999_999);
        assert_eq!(m.delay(), Duration::from_secs(10));
        m.delay_ms = None;
        assert_eq!(m.delay(), Duration::ZERO);
    }

    #[test]
    fn size_and_shape_limits() {
        let big = "x".repeat(MAX_BODY + 1);
        let t = format!("[[route]]\npath = \"/\"\nbody = \"{big}\"\n");
        assert!(Mock::parse("a", &t).unwrap_err().contains("body over"));
        let ok = format!("[[route]]\npath = \"/\"\nbody = \"{}\"\n", "x".repeat(MAX_BODY));
        assert!(Mock::parse("a", &ok).is_ok());
        assert!(Mock::parse("a", "[[route]]\npath = \"nope\"\n").is_err());
        assert!(Mock::parse("a", "[[route]]\npath = \"/\"\nstatus = 99\n").is_err());
        assert!(Mock::parse("Bad Name", "").is_err());
        assert!(Mock::parse("a", "name = \"b\"\n").is_err());
        let many = "[[route]]\npath = \"/\"\n".repeat(MAX_ROUTES + 1);
        assert!(Mock::parse("a", &many).unwrap_err().contains("too many"));
    }

    #[test]
    fn toml_round_trip() {
        let m = Mock::parse("stripe", SAMPLE).unwrap();
        let back = Mock::parse("stripe", &m.to_toml().unwrap()).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn openapi_import() {
        let doc = r##"{
          "openapi": "3.0.0",
          "paths": {
            "/pets/{id}": {
              "get": { "responses": {
                "404": {"description": "x"},
                "200": { "content": { "application/json": { "schema": {"$ref": "#/components/schemas/Pet"} } } }
              } },
              "delete": { "responses": { "204": {"description": "gone"} } }
            },
            "/pets": {
              "post": { "responses": { "201": { "content": { "application/json": {
                  "example": {"id": 7} } } } } }
            }
          },
          "components": { "schemas": { "Pet": { "type": "object", "properties": {
            "id": {"type": "integer"}, "name": {"type": "string"},
            "born": {"type": "string", "format": "date"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "parent": {"$ref": "#/components/schemas/Pet"} } } } }
        }"##;
        let m = import_openapi("pets", doc).unwrap();
        assert_eq!(m.routes.len(), 3);
        let get = m.routes.iter().find(|r| r.method == "GET").unwrap();
        assert_eq!(get.path, "/pets/:id");
        assert_eq!(get.status, 200);
        let Some(Body::Text(t)) = &get.body else { panic!() };
        let v: Value = serde_json::from_str(t).unwrap();
        assert_eq!(v["name"], "string");
        assert_eq!(v["born"], "2024-01-01");
        assert_eq!(v["tags"], json!(["string"]));
        assert_eq!(v["id"], 0);
        let del = m.routes.iter().find(|r| r.method == "DELETE").unwrap();
        assert_eq!((del.status, del.body.is_none()), (204, true));
        let post = m.routes.iter().find(|r| r.method == "POST").unwrap();
        assert_eq!(post.status, 201);
        assert!(matches!(&post.body, Some(Body::Text(t)) if t.contains("\"id\": 7")));
        // The imported mock survives the TOML round trip it will be stored through.
        assert_eq!(Mock::parse("pets", &m.to_toml().unwrap()).unwrap(), m);
        assert!(import_openapi("x", "openapi: 3").is_err());
        assert!(import_openapi("x", "{}").is_err());
    }
}
