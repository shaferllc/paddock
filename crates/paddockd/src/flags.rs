//! Local feature flags: the proxy hook and the `/flags` page.
//!
//! The store and rules live in `paddock_core::flags`. The proxy asks [`params`]
//! for a site's `PADDOCK_FLAG_*` FastCGI params on every PHP request (the file is
//! re-read only when its mtime changes), so a toggle is live on the next request
//! with no restart. Writes from the page need the per-daemon token.

use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::flags::{self, Flags};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("flags.html");
const MAX_BODY: usize = 8 * 1024;

static CACHE: Mutex<Option<(SystemTime, Flags)>> = Mutex::new(None);
/// Serialises the page's read-modify-write.
static WRITE: Mutex<()> = Mutex::new(());

fn file() -> Option<std::path::PathBuf> {
    flags::path(None).ok()
}

fn current() -> Flags {
    let Some(p) = file() else {
        return Flags::default();
    };
    let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    match (mtime, c.as_ref()) {
        (None, _) => {
            *c = None;
            Flags::default()
        }
        (Some(t), Some((ct, f))) if *ct == t => f.clone(),
        (Some(t), _) => {
            let f = Flags::load(&p);
            *c = Some((t, f.clone()));
            f
        }
    }
}

/// `PADDOCK_FLAG_*` params for a site, with the project's checked-out branch.
pub fn params(site: &str, project: &Path) -> Vec<(String, String)> {
    let all = current();
    if !all.0.contains_key(&site.to_lowercase()) {
        return Vec::new();
    }
    all.env(site, paddock_core::branchdb::git_branch(project).as_deref())
}

pub fn handles(path: &str) -> bool {
    path == "/flags" || path == "/flags.json" || path.starts_with("/flags/")
}

fn json_reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    if !same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let token = hdr("x-paddock-tinker");
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/flags") => reply(StatusCode::OK, "text/html; charset=utf-8", PAGE),
        (&Method::GET, "/flags.json") => json_reply(StatusCode::OK, json!({ "flags": current() })),
        (&Method::POST, "/flags/set" | "/flags/unset") => {
            if !token_ok(token.as_deref()) {
                return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
            }
            let set = path == "/flags/set";
            let body = match http_body_util::Limited::new(req.into_body(), MAX_BODY)
                .collect()
                .await
            {
                Ok(c) => c.to_bytes(),
                Err(_) => Bytes::new(),
            };
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            match tokio::task::spawn_blocking(move || write(&v, set)).await {
                Ok(Ok(())) => json_reply(StatusCode::OK, json!({ "flags": current() })),
                Ok(Err(e)) => json_reply(StatusCode::BAD_REQUEST, json!({ "error": e })),
                Err(_) => json_reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({ "error": "internal error" }),
                ),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

fn write(v: &Value, set: bool) -> Result<(), String> {
    let site = v["site"].as_str().ok_or("site required")?;
    let branch = v["branch"].as_str().filter(|b| !b.is_empty());
    let name = flags::normalize_name(v["name"].as_str().ok_or("name required")?)?;
    let value = if set {
        Some(match &v["value"] {
            Value::Bool(b) => Value::Bool(*b),
            Value::String(s) => flags::parse_value(s)?,
            _ => return Err("value must be a boolean or a string".into()),
        })
    } else {
        None
    };
    let p = file().ok_or("no home directory")?;
    let _g = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = Flags::load(&p);
    if all.apply(site, branch, &name, value)? {
        all.save(&p).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_routes_are_scoped() {
        assert!(handles("/flags") && handles("/flags.json") && handles("/flags/set"));
        assert!(!handles("/flagship"));
    }

    #[test]
    fn write_validates_before_touching_anything() {
        assert!(write(&json!({"name": "A", "value": true}), true).is_err());
        assert!(write(&json!({"site": "s", "name": "1bad", "value": true}), true).is_err());
        assert!(write(&json!({"site": "s", "name": "A", "value": 5}), true).is_err());
    }
}
