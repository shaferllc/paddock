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
    /// With `delay_ms`: a random latency in `delay_ms..=delay_max_ms` per reply.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delay_max_ms: Option<u64>,
    /// Percent (0-100) of replies that fail instead of answering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_pct: Option<u8>,
    /// How a failure looks: `status` (default), `reset` (connection dropped) or
    /// `timeout` (never answers).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_mode: Option<String>,
    /// Status of a `status` failure (default 500).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fail_status: Option<u16>,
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
    /// Expand `{{path.id}}`, `{{query.x}}`, `{{header.x}}`, `{{now}}`, `{{uuid}}`,
    /// `{{method}}` and `{{path}}` in the body and header values.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub template: bool,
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
            template: false,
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
    /// Injected connection-level failure: send nothing at all.
    pub fault: Option<Fault>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Drop the connection without answering.
    Reset,
    /// Hold the connection open and never answer.
    Timeout,
}

/// Per-reply randomness and clock, injected so replies are testable.
#[derive(Debug, Clone)]
pub struct Env {
    /// 0.0..1.0, position inside the latency range.
    pub delay_roll: f64,
    /// 0.0..1.0, compared with `fail_pct`.
    pub fail_roll: f64,
    pub now: String,
    pub uuid: String,
}

impl Env {
    pub fn fresh() -> Env {
        let mut b = [0u8; 32];
        let _ = getrandom::getrandom(&mut b);
        let roll = |x: &[u8]| {
            u64::from_le_bytes(x.try_into().unwrap_or([0; 8])) as f64 / (u64::MAX as f64 + 1.0)
        };
        let mut u: [u8; 16] = b[..16].try_into().unwrap_or([0; 16]);
        u[6] = (u[6] & 0x0f) | 0x40;
        u[8] = (u[8] & 0x3f) | 0x80;
        let h: String = u.iter().map(|x| format!("{x:02x}")).collect();
        Env {
            delay_roll: roll(&b[16..24]),
            fail_roll: roll(&b[24..32]),
            now: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            uuid: format!(
                "{}-{}-{}-{}-{}",
                &h[..8],
                &h[8..12],
                &h[12..16],
                &h[16..20],
                &h[20..]
            ),
        }
    }
}

/// Expanded templates stop growing at this many bytes.
const MAX_RENDERED: usize = 2 << 20;

/// Expand `{{key}}` in `tpl` with `lookup` (unknown keys become empty). One
/// pass, no logic and no re-expansion of substituted text, so a template can
/// only ever read the request it answers. `json` escapes each value for use
/// inside a JSON string. An unclosed `{{` is kept literally.
pub fn render(tpl: &str, lookup: &dyn Fn(&str) -> Option<String>, json: bool) -> String {
    let mut out = String::new();
    let mut rest = tpl;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find("}}") else {
            rest = &rest[i..]; // unclosed: keep the tail verbatim
            break;
        };
        let v = lookup(after[..j].trim()).unwrap_or_default();
        if json {
            let q = serde_json::to_string(&v).unwrap_or_default();
            out.push_str(q.get(1..q.len().saturating_sub(1)).unwrap_or(""));
        } else {
            out.push_str(&v);
        }
        rest = &after[j + 2..];
        if out.len() > MAX_RENDERED {
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.truncate(crate::floor_char_boundary(&out, MAX_RENDERED));
    out
}

/// `(name, value)` for each `:name` segment of `pattern` as it matched `path`.
pub fn path_params(pattern: &str, path: &str) -> Vec<(String, String)> {
    pattern
        .trim_matches('/')
        .split('/')
        .zip(path.trim_matches('/').split('/'))
        .filter_map(|(p, g)| {
            p.strip_prefix(':')
                .filter(|n| !n.is_empty())
                .map(|n| (n.to_string(), g.to_string()))
        })
        .collect()
}

/// A mock name doubles as a hostname label (`<name>.mock.test`).
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
            return Err(format!(
                "name `{}` does not match the file name `{name}`",
                m.name
            ));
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
            return Err(format!(
                "`{}` is not a valid mock name (a-z, 0-9, `-`)",
                self.name
            ));
        }
        if self.routes.len() > MAX_ROUTES {
            return Err(format!("too many routes (max {MAX_ROUTES})"));
        }
        if self.fail_pct.is_some_and(|p| p > 100) {
            return Err("fail_pct must be 0-100".into());
        }
        if self
            .fail_mode
            .as_deref()
            .is_some_and(|m| !matches!(m, "status" | "reset" | "timeout"))
        {
            return Err("fail_mode must be `status`, `reset` or `timeout`".into());
        }
        if self.fail_status.is_some_and(|s| !(100..=599).contains(&s)) {
            return Err("fail_status must be 100-599".into());
        }
        for r in &self.routes {
            if !r.path.starts_with('/') {
                return Err(format!("route path `{}` must start with `/`", r.path));
            }
            if !(100..=599).contains(&r.status) {
                return Err(format!(
                    "route {} {}: bad status {}",
                    r.method, r.path, r.status
                ));
            }
            if r.body_bytes().len() > MAX_BODY {
                return Err(format!(
                    "route {} {}: body over {} bytes",
                    r.method, r.path, MAX_BODY
                ));
            }
        }
        Ok(())
    }

    /// The fixed latency, or the low end of the range.
    pub fn delay(&self) -> Duration {
        Duration::from_millis(self.delay_ms.unwrap_or(0).min(MAX_DELAY_MS))
    }

    /// Latency for one reply: `delay_ms`, or a point in `delay_ms..=delay_max_ms`.
    pub fn delay_for(&self, roll: f64) -> Duration {
        let lo = self.delay_ms.unwrap_or(0).min(MAX_DELAY_MS);
        let hi = self.delay_max_ms.unwrap_or(lo).min(MAX_DELAY_MS).max(lo);
        Duration::from_millis(lo + ((hi - lo) as f64 * roll.clamp(0.0, 1.0)) as u64)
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
                    headers
                        .iter()
                        .any(|(hk, hv)| hk.eq_ignore_ascii_case(k) && hv == v)
                })
                && r.when
                    .query
                    .iter()
                    .all(|(k, v)| query.iter().any(|(qk, qv)| qk == k && qv == v))
        })
    }

    pub fn respond(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
    ) -> Reply {
        self.respond_with(method, path, query, headers, &Env::fresh())
    }

    pub fn respond_with(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        env: &Env,
    ) -> Reply {
        let delay = self.delay_for(env.delay_roll);
        let matched = self.find(method, path, query, headers);
        if self
            .fail_pct
            .is_some_and(|p| env.fail_roll * 100.0 < f64::from(p))
        {
            let fault = match self.fail_mode.as_deref() {
                Some("reset") => Some(Fault::Reset),
                Some("timeout") => Some(Fault::Timeout),
                _ => None,
            };
            return Reply {
                status: self.fail_status.unwrap_or(500),
                headers: vec![("content-type".into(), "application/json".into())],
                body: br#"{"error":"injected failure"}"#.to_vec(),
                delay,
                matched,
                fault,
            };
        }
        match matched {
            Some(i) => {
                let r = &self.routes[i];
                let mut h: Vec<(String, String)> = r
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let mut body = r.body_bytes();
                if r.template {
                    let params = path_params(&r.path, path);
                    let find = |l: &[(String, String)], n: &str, ci: bool| {
                        l.iter()
                            .find(|(k, _)| {
                                if ci {
                                    k.eq_ignore_ascii_case(n)
                                } else {
                                    k == n
                                }
                            })
                            .map(|x| x.1.clone())
                    };
                    let lookup = |k: &str| -> Option<String> {
                        if let Some(n) = k.strip_prefix("path.") {
                            return find(&params, n, false);
                        }
                        if let Some(n) = k.strip_prefix("query.") {
                            return find(query, n, false);
                        }
                        if let Some(n) = k.strip_prefix("header.") {
                            return find(headers, n, true);
                        }
                        match k {
                            "now" => Some(env.now.clone()),
                            "uuid" => Some(env.uuid.clone()),
                            "method" => Some(method.to_string()),
                            "path" => Some(path.to_string()),
                            _ => None,
                        }
                    };
                    let text = String::from_utf8_lossy(&body).into_owned();
                    let json = matches!(r.body, Some(Body::Json(_)))
                        || matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'['));
                    body = render(&text, &lookup, json).into_bytes();
                    for (_, v) in h.iter_mut() {
                        *v = render(v, &lookup, false).replace(['\r', '\n'], "");
                    }
                }
                if !h
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                {
                    let json = matches!(r.body, Some(Body::Json(_)))
                        || matches!(body.first(), Some(b'{' | b'['));
                    let ct = if json {
                        "application/json"
                    } else {
                        "text/plain; charset=utf-8"
                    };
                    h.push(("content-type".into(), ct.into()));
                }
                Reply {
                    status: r.status,
                    headers: h,
                    body,
                    delay,
                    matched,
                    fault: None,
                }
            }
            None => {
                let routes: Vec<String> = self
                    .routes
                    .iter()
                    .map(|r| format!("{} {}", r.method, r.path))
                    .collect();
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
                    fault: None,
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
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|p| {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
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
            // A response may be a `$ref` into components/responses (or Swagger 2 `responses`).
            let resp = resp
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(|r| r.strip_prefix('#').and_then(|p| root.pointer(p)))
                .unwrap_or(resp);
            let body = resp
                .pointer("/content/application~1json")
                .and_then(|c| media_example(c, &root))
                .or_else(|| resp.get("schema").map(|s| example_of(s, &root, 0)));
            let mut headers = BTreeMap::new();
            let body = match body {
                Some(v) if status != 204 => {
                    headers.insert("content-type".to_string(), "application/json".to_string());
                    Some(Body::Text(
                        serde_json::to_string_pretty(&v).unwrap_or_default(),
                    ))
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
                template: false,
            });
        }
    }
    let mock = Mock {
        name: name.to_string(),
        routes,
        ..Default::default()
    };
    mock.validate()?;
    Ok(mock)
}

/// `/pets/{id}` -> `/pets/:id`
fn openapi_path(p: &str) -> String {
    p.split('/')
        .map(
            |s| match s.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                Some(n) => format!(":{n}"),
                None => s.to_string(),
            },
        )
        .collect::<Vec<_>>()
        .join("/")
}

fn first_2xx(op: &Value) -> Option<(u16, &Value)> {
    let mut found: Vec<(u16, &Value)> = op
        .get("responses")?
        .as_object()?
        .iter()
        .filter_map(|(k, v)| {
            k.parse::<u16>()
                .ok()
                .filter(|c| (200..300).contains(c))
                .map(|c| (c, v))
        })
        .collect();
    found.sort_by_key(|(c, _)| *c);
    found.into_iter().next()
}

fn media_example(media: &Value, root: &Value) -> Option<Value> {
    if let Some(e) = media.get("example") {
        return Some(e.clone());
    }
    if let Some(e) = media
        .get("examples")
        .and_then(Value::as_object)
        .and_then(|m| m.values().next())
    {
        if let Some(v) = e.get("value") {
            return Some(v.clone());
        }
    }
    media.get("schema").map(|s| example_of(s, root, 0))
}

/// A minimal value for a schema. Depth-limited so a recursive `$ref` ends.
pub fn example_of(schema: &Value, root: &Value, depth: u8) -> Value {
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
        if schema.get("properties").is_some() {
            "object"
        } else {
            ""
        },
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
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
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
        assert_eq!(
            m.find("GET", "/v1/customers", &q(&[("limit", "1")]), &[]),
            Some(2)
        );
        assert_eq!(
            m.find("GET", "/v1/customers", &q(&[("limit", "2")]), &[]),
            None
        );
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
        assert!(r
            .headers
            .iter()
            .any(|(k, v)| k == "content-type" && v == "application/json"));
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
        let ok = format!(
            "[[route]]\npath = \"/\"\nbody = \"{}\"\n",
            "x".repeat(MAX_BODY)
        );
        assert!(Mock::parse("a", &ok).is_ok());
        assert!(Mock::parse("a", "[[route]]\npath = \"nope\"\n").is_err());
        assert!(Mock::parse("a", "[[route]]\npath = \"/\"\nstatus = 99\n").is_err());
        assert!(Mock::parse("Bad Name", "").is_err());
        assert!(Mock::parse("a", "name = \"b\"\n").is_err());
        let many = "[[route]]\npath = \"/\"\n".repeat(MAX_ROUTES + 1);
        assert!(Mock::parse("a", &many).unwrap_err().contains("too many"));
    }

    fn env(delay_roll: f64, fail_roll: f64) -> Env {
        Env {
            delay_roll,
            fail_roll,
            now: "2026-01-02T03:04:05Z".into(),
            uuid: "u-u-i-d".into(),
        }
    }

    #[test]
    fn latency_range_and_failure_injection() {
        let mut m = Mock::parse("a", SAMPLE).unwrap();
        m.delay_ms = Some(100);
        m.delay_max_ms = Some(300);
        assert_eq!(m.delay_for(0.0), Duration::from_millis(100));
        assert_eq!(m.delay_for(0.5), Duration::from_millis(200));
        assert_eq!(m.delay_for(1.0), Duration::from_millis(300));
        m.delay_max_ms = Some(50); // below the floor: fixed
        assert_eq!(m.delay_for(0.9), Duration::from_millis(100));
        m.delay_max_ms = Some(999_999);
        assert_eq!(m.delay_for(1.0), Duration::from_secs(10));

        m.fail_pct = Some(30);
        let r = m.respond_with("GET", "/v1/charges/1", &[], &[], &env(0.0, 0.29));
        assert_eq!((r.status, r.fault, r.matched), (500, None, Some(1)));
        assert_eq!(
            m.respond_with("GET", "/v1/charges/1", &[], &[], &env(0.0, 0.30))
                .status,
            200
        );
        m.fail_status = Some(503);
        assert_eq!(
            m.respond_with("GET", "/x", &[], &[], &env(0.0, 0.0)).status,
            503
        );
        m.fail_mode = Some("reset".into());
        assert_eq!(
            m.respond_with("GET", "/x", &[], &[], &env(0.0, 0.0)).fault,
            Some(Fault::Reset)
        );
        m.fail_mode = Some("timeout".into());
        assert_eq!(
            m.respond_with("GET", "/x", &[], &[], &env(0.0, 0.0)).fault,
            Some(Fault::Timeout)
        );
        m.fail_pct = Some(0);
        assert_eq!(
            m.respond_with("GET", "/v1/charges/1", &[], &[], &env(0.0, 0.0))
                .status,
            200
        );
        m.fail_pct = Some(101);
        assert!(m.validate().is_err());
        m.fail_pct = Some(5);
        m.fail_mode = Some("boom".into());
        assert!(m.validate().is_err());
    }

    #[test]
    fn templates_expand_request_data_only() {
        let lookup = |k: &str| match k {
            "path.id" => Some("ch_9".to_string()),
            "q" => Some("a\"b".to_string()),
            "evil" => Some("{{path.id}}".to_string()),
            _ => None,
        };
        assert_eq!(render("id={{path.id}}!", &lookup, false), "id=ch_9!");
        assert_eq!(render("{{ path.id }}", &lookup, false), "ch_9");
        assert_eq!(render("[{{nope}}]", &lookup, false), "[]");
        assert_eq!(render("{{q}}", &lookup, true), "a\\\"b");
        assert_eq!(render("{{q}}", &lookup, false), "a\"b");
        assert_eq!(render("a {{ open", &lookup, false), "a {{ open");
        assert_eq!(render("x{{q}} {{ open", &lookup, false), "xa\"b {{ open");
        assert_eq!(render("{{evil}}", &lookup, false), "{{path.id}}"); // no re-expansion
        assert_eq!(render("{ {x} } {", &lookup, false), "{ {x} } {");
        assert!(render(&"{{evil}}".repeat(1 << 20), &lookup, false).len() <= MAX_RENDERED);
        assert_eq!(
            path_params("/v1/:kind/:id", "/v1/charges/ch_1"),
            [
                ("kind".to_string(), "charges".to_string()),
                ("id".to_string(), "ch_1".to_string())
            ]
        );
    }

    #[test]
    fn template_routes_in_a_reply() {
        let t = r#"
[[route]]
method = "GET"
path = "/users/:id"
template = true
body = '{"id":"{{path.id}}","q":"{{query.x}}","ua":"{{header.User-Agent}}","at":"{{now}}","rid":"{{uuid}}"}'
[route.headers]
x-echo = "{{path.id}}"

[[route]]
method = "GET"
path = "/raw"
body = "{{path.id}}"
"#;
        let m = Mock::parse("a", t).unwrap();
        let r = m.respond_with(
            "GET",
            "/users/42",
            &q(&[("x", "he\"y")]),
            &q(&[("user-agent", "curl")]),
            &env(0.0, 0.99),
        );
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(
            v,
            json!({"id":"42","q":"he\"y","ua":"curl","at":"2026-01-02T03:04:05Z","rid":"u-u-i-d"})
        );
        assert!(r.headers.contains(&("x-echo".into(), "42".into())));
        // Not opted in: served verbatim.
        assert_eq!(
            m.respond_with("GET", "/raw", &[], &[], &env(0.0, 0.99))
                .body,
            b"{{path.id}}"
        );
        // The real environment produces a v4 uuid.
        let e = Env::fresh();
        assert_eq!((e.uuid.len(), &e.uuid[14..15]), (36, "4"));
        assert_eq!(Mock::parse("a", &m.to_toml().unwrap()).unwrap(), m);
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
        let Some(Body::Text(t)) = &get.body else {
            panic!()
        };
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
