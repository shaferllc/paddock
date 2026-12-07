//! OpenAPI for the API client: find a site's spec, turn it into an operations browser model
//! (`$ref`s inlined, bounded), and create a `paddock mock` from it. JSON only; OpenAPI 3.x and
//! Swagger 2.0. Both routes need the access token: they make the daemon send requests.

use serde_json::{json, Value};

use crate::apiclient::{build, exchange, sites, Req, Vars};

/// Where specs usually live, tried in order.
const PATHS: [&str; 10] = [
    "/openapi.json",
    "/swagger.json",
    "/api-docs",
    "/api-docs.json",
    "/api/openapi.json",
    "/api/swagger.json",
    "/v3/api-docs",
    "/api/v1/openapi.json",
    "/docs/openapi.json",
    "/swagger/v1/swagger.json",
];
const MAX_SPEC: usize = 4 << 20;
const MAX_OPS: usize = 400;
/// Nodes of one operation's inlined schemas, and of the whole model.
const OP_BUDGET: usize = 3000;
const TOTAL_BUDGET: usize = 150_000;
const METHODS: [&str; 7] = ["get", "put", "post", "delete", "patch", "head", "options"];

struct Resolver<'a> {
    root: &'a Value,
    budget: usize,
}

impl Resolver<'_> {
    /// Inline local `$ref`s. Cycles, external refs, missing targets and an exhausted budget become
    /// small marker objects instead of failing the whole document.
    fn resolve(&mut self, v: &Value, depth: usize, stack: &mut Vec<String>) -> Value {
        if self.budget == 0 {
            return json!({"truncated": true});
        }
        self.budget -= 1;
        match v {
            Value::Object(o) => {
                if let Some(r) = o.get("$ref").and_then(Value::as_str) {
                    let Some(ptr) = r.strip_prefix('#') else {
                        return json!({"$ref": r, "unresolved": true});
                    };
                    if stack.iter().any(|s| s == r) {
                        return json!({"$ref": r, "circular": true});
                    }
                    let Some(t) = self.root.pointer(ptr).filter(|_| depth < 12) else {
                        return json!({"$ref": r, "unresolved": true});
                    };
                    stack.push(r.to_string());
                    let out = self.resolve(t, depth + 1, stack);
                    stack.pop();
                    return out;
                }
                Value::Object(
                    o.iter()
                        .map(|(k, x)| (k.clone(), self.resolve(x, depth, stack)))
                        .collect(),
                )
            }
            Value::Array(a) => {
                Value::Array(a.iter().map(|x| self.resolve(x, depth, stack)).collect())
            }
            x => x.clone(),
        }
    }
}

/// Follow a top-level `$ref` (parameters and responses are often refs) without inlining its insides.
fn deref<'a>(root: &'a Value, v: &'a Value) -> &'a Value {
    v.get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix('#'))
        .and_then(|p| root.pointer(p))
        .unwrap_or(v)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

/// `servers[0].url` (3.x) or `basePath` (2.0), reduced to a path prefix with no trailing slash.
fn base_path(root: &Value) -> String {
    let url = match root.pointer("/servers/0/url").and_then(Value::as_str) {
        Some(u) => u.to_string(),
        None => str_of(root, "basePath").to_string(),
    };
    let path = match url.split_once("://") {
        Some((_, rest)) => rest.find('/').map(|i| &rest[i..]).unwrap_or(""),
        None => url.as_str(),
    };
    path.trim_end_matches('/').to_string()
}

/// The example for one media object: explicit example, first `examples` value, else from the schema.
fn media_example(root: &Value, media: &Value) -> Value {
    if let Some(e) = media.get("example") {
        return e.clone();
    }
    if let Some(v) = media
        .get("examples")
        .and_then(Value::as_object)
        .and_then(|m| m.values().next())
        .and_then(|e| deref(root, e).get("value"))
    {
        return v.clone();
    }
    media
        .get("schema")
        .map(|s| paddock_core::mock::example_of(s, root, 0))
        .unwrap_or(Value::Null)
}

/// Prefer JSON; otherwise whatever comes first.
fn pick_media<'a>(content: &'a Value) -> Option<(&'a str, &'a Value)> {
    let o = content.as_object()?;
    o.iter()
        .find(|(k, _)| k.contains("json"))
        .or_else(|| o.iter().next())
        .map(|(k, v)| (k.as_str(), v))
}

fn operation(
    root: &Value,
    res: &mut Resolver,
    path: &str,
    method: &str,
    item: &Value,
    op: &Value,
) -> Value {
    res.budget = OP_BUDGET;
    let mut st = Vec::new();
    let v2 = root.get("swagger").is_some();
    // Path-level parameters first; an operation's own (same name + location) replace them.
    let mut params: Vec<Value> = Vec::new();
    let mut body = Value::Null;
    for p in item["parameters"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(op["parameters"].as_array().into_iter().flatten())
    {
        let p = deref(root, p);
        let (name, loc) = (str_of(p, "name"), str_of(p, "in"));
        if v2 && loc == "body" {
            let ct = op["consumes"]
                .get(0)
                .or(root["consumes"].get(0))
                .and_then(Value::as_str)
                .unwrap_or("application/json");
            let schema = p.get("schema").cloned().unwrap_or(Value::Null);
            body = json!({"content_type": ct, "required": p["required"].as_bool().unwrap_or(false),
                "schema": res.resolve(&schema, 0, &mut st), "example": paddock_core::mock::example_of(&schema, root, 0)});
            continue;
        }
        params.retain(|q| !(str_of(q, "name") == name && str_of(q, "in") == loc));
        let schema = p.get("schema").cloned().unwrap_or_else(|| json!({"type": p.get("type").cloned().unwrap_or(Value::Null), "format": p.get("format").cloned().unwrap_or(Value::Null)}));
        let example = p
            .get("example")
            .cloned()
            .unwrap_or_else(|| paddock_core::mock::example_of(&schema, root, 0));
        params.push(json!({"name": name, "in": loc, "required": p["required"].as_bool().unwrap_or(loc == "path"),
            "description": str_of(p, "description"), "schema": res.resolve(&schema, 0, &mut st), "example": example}));
    }
    if let Some(rb) = op.get("requestBody").map(|b| deref(root, b)) {
        if let Some((ct, media)) = rb.get("content").and_then(pick_media) {
            body = json!({"content_type": ct, "required": rb["required"].as_bool().unwrap_or(false),
                "schema": res.resolve(media.get("schema").unwrap_or(&Value::Null), 0, &mut st), "example": media_example(root, media)});
        }
    }
    let mut responses = Vec::new();
    for (status, r) in op["responses"].as_object().into_iter().flatten() {
        let r = deref(root, r);
        let (schema, example) = match r.get("content").and_then(pick_media) {
            Some((_, m)) => (
                m.get("schema").cloned().unwrap_or(Value::Null),
                media_example(root, m),
            ),
            None => {
                let s = r.get("schema").cloned().unwrap_or(Value::Null);
                let ex = r
                    .pointer("/examples/application~1json")
                    .cloned()
                    .unwrap_or_else(|| {
                        if s.is_null() {
                            Value::Null
                        } else {
                            paddock_core::mock::example_of(&s, root, 0)
                        }
                    });
                (s, ex)
            }
        };
        responses.push(
            json!({"status": status, "description": str_of(r, "description"),
            "schema": res.resolve(&schema, 0, &mut st), "example": example}),
        );
    }
    json!({
        "method": method.to_uppercase(), "path": path, "summary": str_of(op, "summary"),
        "description": str_of(op, "description"), "operation_id": str_of(op, "operationId"),
        "deprecated": op["deprecated"].as_bool().unwrap_or(false),
        "tags": op["tags"].clone(), "params": params, "body": body, "responses": responses,
    })
}

/// The operations browser model. Errors are user-facing text.
pub fn parse(doc: &Value) -> Result<Value, String> {
    let version = doc
        .get("openapi")
        .or(doc.get("swagger"))
        .and_then(Value::as_str)
        .ok_or("not an OpenAPI document (no `openapi` or `swagger` version)")?;
    let paths = doc
        .get("paths")
        .and_then(Value::as_object)
        .ok_or("the document has no `paths`")?;
    let mut res = Resolver {
        root: doc,
        budget: OP_BUDGET,
    };
    let mut total = TOTAL_BUDGET;
    let mut ops: Vec<Value> = Vec::new();
    let mut truncated = false;
    'outer: for (path, item) in paths {
        for m in METHODS {
            let Some(op) = item.get(m).filter(|o| o.is_object()) else {
                continue;
            };
            if ops.len() >= MAX_OPS || total == 0 {
                truncated = true;
                break 'outer;
            }
            let o = operation(doc, &mut res, path, m, item, op);
            total = total.saturating_sub(OP_BUDGET - res.budget);
            ops.push(o);
        }
    }
    // Group by first tag; the document's tag order first, then the rest alphabetically.
    let mut groups: Vec<(String, String, Vec<Value>)> = doc["tags"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            (
                str_of(t, "name").to_string(),
                str_of(t, "description").to_string(),
                vec![],
            )
        })
        .collect();
    let mut rest: std::collections::BTreeMap<String, Vec<Value>> = Default::default();
    for o in ops.iter().cloned() {
        let tag = o["tags"]
            .get(0)
            .and_then(Value::as_str)
            .unwrap_or("default")
            .to_string();
        match groups.iter_mut().find(|g| g.0 == tag) {
            Some(g) => g.2.push(o),
            None => rest.entry(tag).or_default().push(o),
        }
    }
    groups.extend(rest.into_iter().map(|(n, o)| (n, String::new(), o)));
    let tags: Vec<Value> = groups.into_iter().filter(|g| !g.2.is_empty()).map(|(name, description, ops)| json!({"name": name, "description": description, "ops": ops})).collect();
    Ok(json!({
        "version": version, "title": str_of(&doc["info"], "title"), "api_version": str_of(&doc["info"], "version"),
        "description": str_of(&doc["info"], "description").chars().take(600).collect::<String>(),
        "base_path": base_path(doc), "tags": tags, "op_count": ops.len(), "truncated": truncated,
    }))
}

/// A mock name from a site name: `demo-api` -> `demo-api`, anything odd squashed.
fn default_mock_name(site: &str) -> String {
    let n: String = site
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    n.trim_matches('-').chars().take(40).collect()
}

/// GET `path` on `site` through the proxy (http first; follows one hop to https).
async fn fetch(site: &str, path: &str) -> Result<Vec<u8>, String> {
    let host = sites()
        .into_iter()
        .find(|(_, n)| n == site)
        .map(|(h, _)| h)
        .ok_or_else(|| format!("no site named `{site}`"))?;
    for scheme in ["http", "https"] {
        let req = Req {
            method: "GET".into(),
            url: format!("{scheme}://{host}{path}"),
            headers: vec![("Accept".into(), "application/json".into())],
            ..Default::default()
        };
        let built = build(&req, &Vars::new(), &sites())?;
        let r = exchange(&built).await?;
        if matches!(r.status, 301 | 302 | 307 | 308) && scheme == "http" {
            continue;
        }
        if r.status != 200 {
            return Err(format!("HTTP {}", r.status));
        }
        if r.truncated || r.body.len() > MAX_SPEC {
            return Err("the spec is over 1 MB".into());
        }
        return Ok(r.body);
    }
    Err("the site only answers with redirects".into())
}

fn parse_spec(bytes: &[u8]) -> Result<Value, String> {
    let doc: Value = serde_json::from_slice(bytes)
        .map_err(|_| "not JSON (only JSON specs are supported)".to_string())?;
    if doc.get("openapi").or(doc.get("swagger")).is_none() {
        return Err("JSON, but not an OpenAPI document".into());
    }
    Ok(doc)
}

/// `POST /api/discover {site, path?}`: find and parse the site's spec.
pub async fn discover(v: &Value) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let site = v["site"].as_str().unwrap_or("").to_lowercase();
    let wanted: Vec<String> = match v["path"].as_str().filter(|p| !p.is_empty()) {
        Some(p) if crate::webhooks::valid_replay_path(p) => vec![p.to_string()],
        Some(_) => return fail("invalid path".into()),
        None => PATHS.iter().map(|p| p.to_string()).collect(),
    };
    let mut tried = Vec::new();
    for p in &wanted {
        match fetch(&site, p).await {
            Ok(bytes) => match parse_spec(&bytes).and_then(|d| parse(&d)) {
                Ok(model) => return json!({"ok": true, "site": site, "source": p, "spec": model}),
                Err(e) => tried.push(format!("{p}: {e}")),
            },
            Err(e) if e.starts_with("no site") => return fail(e),
            Err(e) => tried.push(format!("{p}: {e}")),
        }
    }
    json!({"ok": false, "error": format!("no OpenAPI spec found on {site}"), "tried": tried})
}

/// `POST /api/mock {site, path, name?, overwrite?}`: write a mock from the site's spec.
pub async fn create_mock(v: &Value) -> Value {
    let fail = |m: String| json!({"ok": false, "error": m});
    let site = v["site"].as_str().unwrap_or("").to_lowercase();
    let path = v["path"].as_str().unwrap_or("");
    if !crate::webhooks::valid_replay_path(path) {
        return fail("invalid spec path".into());
    }
    let name = v["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| default_mock_name(&site));
    if !paddock_core::mock::valid_name(&name) {
        return fail("a mock name is a-z, 0-9 and `-`".into());
    }
    let doc = match fetch(&site, path).await.and_then(|b| parse_spec(&b)) {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    let mock = match paddock_core::mock::import_openapi(&name, &doc.to_string()) {
        Ok(m) => m,
        Err(e) => return fail(e),
    };
    let dir = match paddock_core::mock::mocks_dir(None) {
        Ok(d) => d,
        Err(e) => return fail(e.to_string()),
    };
    match crate::mocks::create(&dir, &mock, v["overwrite"].as_bool().unwrap_or(false)) {
        Ok(()) => {
            json!({"ok": true, "name": name, "routes": mock.routes.len(), "host": format!("{name}.mock"),
            "routes_list": mock.routes.iter().map(|r| format!("{} {}", r.method, r.path)).collect::<Vec<_>>()})
        }
        Err(e) => fail(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    const V3: &str = r##"{
      "openapi": "3.0.3", "info": {"title": "Demo", "version": "1.2", "description": "d"},
      "servers": [{"url": "https://api.test/v1/"}],
      "tags": [{"name": "users", "description": "People"}],
      "paths": {
        "/users": {
          "parameters": [{"$ref": "#/components/parameters/Limit"}],
          "get": {"tags": ["users"], "summary": "List", "operationId": "listUsers",
            "parameters": [{"name": "limit", "in": "query", "schema": {"type": "string"}}],
            "responses": {"200": {"description": "ok", "content": {"application/json": {"schema": {"type": "array", "items": {"$ref": "#/components/schemas/User"}}}}}}},
          "post": {"tags": ["users"], "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}, "example": {"name": "Ada"}}}},
            "responses": {"201": {"$ref": "#/components/responses/Created"}}}
        },
        "/users/{id}": {"get": {"parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}}],
            "responses": {"200": {"description": "one", "content": {"application/json": {"examples": {"a": {"value": {"id": 7}}}}}}, "404": {"description": "nope"}}}}
      },
      "components": {
        "parameters": {"Limit": {"name": "limit", "in": "query", "schema": {"type": "integer", "default": 10}}},
        "responses": {"Created": {"description": "made", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}}}},
        "schemas": {
          "User": {"type": "object", "required": ["id"], "properties": {"id": {"type": "integer"}, "name": {"type": "string", "example": "Grace"}, "boss": {"$ref": "#/components/schemas/User"}}}
        }
      }
    }"##;

    fn model(src: &str) -> Value {
        parse(&serde_json::from_str(src).unwrap()).unwrap()
    }
    fn op<'a>(m: &'a Value, method: &str, path: &str) -> &'a Value {
        m["tags"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|t| t["ops"].as_array().unwrap())
            .find(|o| o["method"] == method && o["path"] == path)
            .unwrap()
    }

    #[test]
    fn groups_by_tag_and_resolves_refs() {
        let m = model(V3);
        assert_eq!(
            (
                m["title"].as_str(),
                m["api_version"].as_str(),
                m["base_path"].as_str(),
                m["op_count"].as_u64()
            ),
            (Some("Demo"), Some("1.2"), Some("/v1"), Some(3))
        );
        let tags: Vec<&str> = m["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(tags, ["users", "default"]);
        assert_eq!(m["tags"][0]["description"], "People");
        let list = op(&m, "GET", "/users");
        // The operation's `limit` replaces the path-level $ref'd one.
        let p = list["params"].as_array().unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0]["schema"]["type"], "string");
        assert_eq!(
            list["responses"][0]["schema"]["items"]["properties"]["name"]["example"],
            "Grace"
        );
        assert_eq!(list["responses"][0]["example"][0]["name"], "Grace");
        // Recursion stops with a marker instead of looping.
        assert_eq!(
            list["responses"][0]["schema"]["items"]["properties"]["boss"]["circular"],
            true
        );
        let post = op(&m, "POST", "/users");
        assert_eq!(
            (
                post["body"]["content_type"].as_str(),
                post["body"]["required"].as_bool()
            ),
            (Some("application/json"), Some(true))
        );
        assert_eq!(post["body"]["example"], json!({"name": "Ada"}));
        // A response that is itself a $ref resolves, and its example comes from the schema.
        assert_eq!(post["responses"][0]["description"], "made");
        assert_eq!(post["responses"][0]["example"]["id"], 0);
        let one = op(&m, "GET", "/users/{id}");
        assert_eq!(one["params"][0]["in"], "path");
        assert_eq!(one["params"][0]["required"], true);
        assert_eq!(one["responses"][0]["example"], json!({"id": 7}));
        assert!(one["responses"][1]["example"].is_null());
    }

    #[test]
    fn swagger2_body_params_and_definitions() {
        let m = model(
            r##"{"swagger":"2.0","info":{"title":"Old","version":"1"},"basePath":"/api","consumes":["application/json"],
          "paths":{"/pets":{"post":{"parameters":[{"in":"body","name":"b","required":true,"schema":{"$ref":"#/definitions/Pet"}},{"name":"x","in":"header","type":"string"}],
            "responses":{"200":{"description":"ok","schema":{"$ref":"#/definitions/Pet"}}}}}},
          "definitions":{"Pet":{"type":"object","properties":{"name":{"type":"string"},"age":{"type":"integer"}}}}}"##,
        );
        assert_eq!(m["base_path"], "/api");
        let o = op(&m, "POST", "/pets");
        assert_eq!(o["body"]["example"], json!({"name": "string", "age": 0}));
        assert_eq!(o["body"]["content_type"], "application/json");
        assert_eq!(o["params"].as_array().unwrap().len(), 1);
        assert_eq!(o["params"][0]["schema"]["type"], "string");
        assert_eq!(o["responses"][0]["example"]["age"], 0);
    }

    #[test]
    fn bad_and_hostile_documents_fail_politely() {
        assert!(parse(&json!({"paths": {}})).is_err());
        assert!(parse(&json!({"openapi": "3.0.0"})).is_err());
        assert!(parse_spec(b"openapi: 3.0.0").unwrap_err().contains("JSON"));
        assert!(parse_spec(b"{\"a\":1}").is_err());
        // Unresolvable and external refs are marked, not fatal.
        let m = model(
            r##"{"openapi":"3.0.0","paths":{"/a":{"get":{"responses":{"200":{"description":"d","content":{"application/json":{"schema":{"properties":{"x":{"$ref":"#/nope"},"y":{"$ref":"http://evil/x.json"}}}}}}}}}}}"##,
        );
        let s = &op(&m, "GET", "/a")["responses"][0]["schema"]["properties"];
        assert_eq!(
            (
                s["x"]["unresolved"].as_bool(),
                s["y"]["unresolved"].as_bool()
            ),
            (Some(true), Some(true))
        );
    }

    #[test]
    fn a_ref_bomb_is_cut_off_by_the_budget() {
        // Each level references the previous one twice: 2^30 nodes if inlined naively.
        let mut schemas = Map::new();
        schemas.insert("S0".into(), json!({"type": "string"}));
        for i in 1..30 {
            schemas.insert(format!("S{i}"), json!({"type": "object", "properties": {"a": {"$ref": format!("#/components/schemas/S{}", i - 1)}, "b": {"$ref": format!("#/components/schemas/S{}", i - 1)}}}));
        }
        let doc = json!({"openapi": "3.0.0", "paths": {"/a": {"get": {"responses": {"200": {"description": "d", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/S29"}}}}}}}}, "components": {"schemas": schemas}});
        let t = std::time::Instant::now();
        let m = parse(&doc).unwrap();
        assert!(t.elapsed().as_secs() < 5);
        assert!(m.to_string().len() < 400_000, "{}", m.to_string().len());
        assert!(m.to_string().contains("truncated"));
    }

    #[test]
    fn the_mock_from_a_spec_uses_examples_then_schema_defaults() {
        let mock = paddock_core::mock::import_openapi("demo", V3).unwrap();
        let get = mock
            .routes
            .iter()
            .find(|r| r.method == "GET" && r.path == "/users/:id")
            .unwrap();
        assert_eq!(get.status, 200);
        assert!(format!("{:?}", get.body).contains("\\\"id\\\": 7"));
        let post = mock.routes.iter().find(|r| r.method == "POST").unwrap();
        // 201 comes from a `$ref`'d response; its body is built from the User schema.
        assert_eq!(post.status, 201);
        assert!(format!("{:?}", post.body).contains("Grace"));
        assert_eq!(mock.routes.len(), 3);
    }

    #[test]
    fn mock_names_come_from_sites() {
        assert_eq!(default_mock_name("Demo_API"), "demo-api");
        assert_eq!(default_mock_name("--x--"), "x");
    }
}
