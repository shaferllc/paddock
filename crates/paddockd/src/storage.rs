//! Storage viewer: a read-only browser for the local S3-compatible services
//! (MinIO, RustFS) on the dumps listener (`http://127.0.0.1:9912/storage`).
//!
//! Same posture as the Redis page: a `Host` check against DNS rebinding, and the
//! request's `port` must be one of the daemon's own running S3 services. Reads go
//! through [`paddock_core::s3`] (SigV4, bounded). Prefixes and keys are validated
//! there before they reach a URL. Downloading an object, and seeing the secret
//! key, need the per-daemon token; nothing here writes.

use std::collections::BTreeMap;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::catalog::{self, Conn};
use paddock_core::s3::{self, Client};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("storage.html");

pub fn handles(path: &str) -> bool {
    path == "/storage" || path.starts_with("/storage/")
}

struct Inst {
    name: String,
    engine: String,
    port: u16,
}

/// The listening S3 services (a fresh `Services` knows no child PIDs, so liveness is the port).
fn known() -> Vec<Inst> {
    crate::services::Services::new()
        .list()
        .into_iter()
        .filter(|s| {
            catalog::find(&s.engine).is_some_and(|d| d.conn == Conn::S3)
                && crate::services::port_open(s.port)
        })
        .map(|s| Inst {
            name: s.name,
            engine: s.engine,
            port: s.port,
        })
        .collect()
}

fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
    })
}

/// `port` validated against the known services; the client for it.
fn client_for(known: &[Inst], port: Option<&str>) -> Option<Client> {
    let p: u16 = port?.parse().ok()?;
    let i = known.iter().find(|i| i.port == p)?;
    Some(Client::for_engine(catalog::find(&i.engine)?, p))
}

/// The `.env` map for an instance, with the secret hidden unless `authed`.
fn env_of(i: &Inst, authed: bool) -> BTreeMap<String, String> {
    let mut env = catalog::find(&i.engine)
        .map(|d| catalog::env_vars(d, i.port, None))
        .unwrap_or_default();
    if !authed {
        if let Some(v) = env.get_mut("AWS_SECRET_ACCESS_KEY") {
            *v = "••••••••".into();
        }
    }
    env
}

fn json_reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}

fn err(status: StatusCode, msg: &str) -> Response<DumpsBody> {
    json_reply(status, json!({"error": msg}))
}

/// A download-safe file name from a key's last segment.
fn safe_filename(key: &str) -> String {
    let base = key.rsplit('/').next().unwrap_or("download");
    let n: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && !"\"\\;%".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    if n.is_empty() {
        "download".into()
    } else {
        n
    }
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<DumpsBody> {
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
    let authed = token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let query = req.uri().query().unwrap_or("").to_string();
    if method == Method::GET && path == "/storage" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    if method != Method::GET {
        return reply(StatusCode::METHOD_NOT_ALLOWED, "text/plain", "read-only");
    }
    if path == "/storage/object" && !authed {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    // Everything below touches sockets or the services config: off the async threads.
    tokio::task::spawn_blocking(move || route(&path, &query, authed))
        .await
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
}

fn route(path: &str, query: &str, authed: bool) -> Response<DumpsBody> {
    let known = known();
    let q = |n: &str| param(query, n);
    let bad_port = || err(StatusCode::BAD_REQUEST, "unknown or stopped S3 service");
    let fail = |e: anyhow::Error| err(StatusCode::BAD_GATEWAY, &format!("{e:#}"));
    if path == "/storage/instances.json" {
        let rows: Vec<Value> = known
            .iter()
            .map(|i| {
                let env = env_of(i, authed);
                let console = catalog::find(&i.engine).and_then(|d| d.aux_port(i.port));
                json!({"name": i.name, "engine": i.engine, "port": i.port, "console_port": console,
                    "env_text": paddock_core::dbtools::env_snippet(&env), "env": env})
            })
            .collect();
        return json_reply(StatusCode::OK, json!({"instances": rows, "authed": authed}));
    }
    let Some(c) = client_for(&known, q("port").as_deref()) else {
        return bad_port();
    };
    let bucket = q("bucket").unwrap_or_default();
    match path {
        "/storage/buckets.json" => match c.list_buckets() {
            Ok(b) => json_reply(StatusCode::OK, json!({"buckets": b})),
            Err(e) => fail(e),
        },
        "/storage/objects.json" => {
            let Some(prefix) = s3::clean_prefix(&q("prefix").unwrap_or_default()) else {
                return err(StatusCode::BAD_REQUEST, "invalid prefix");
            };
            let token = q("token").filter(|t| !t.is_empty());
            if !s3::valid_bucket(&bucket) || token.as_deref().is_some_and(|t| !s3::clean_token(t)) {
                return err(StatusCode::BAD_REQUEST, "invalid bucket or token");
            }
            match c.list_objects(&bucket, &prefix, token.as_deref()) {
                Ok(l) => json_reply(
                    StatusCode::OK,
                    json!({"bucket": bucket, "prefix": prefix, "parent": s3::parent_prefix(&prefix),
                        "crumbs": s3::crumbs(&prefix), "listing": l}),
                ),
                Err(e) => fail(e),
            }
        }
        "/storage/object" => {
            let key = q("key").unwrap_or_default();
            if !s3::valid_bucket(&bucket) || s3::clean_key(&key).is_none() {
                return err(StatusCode::BAD_REQUEST, "invalid bucket or key");
            }
            match c.get_object(&bucket, &key) {
                Ok((bytes, _)) => Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/octet-stream")
                    .header(
                        "content-disposition",
                        format!("attachment; filename=\"{}\"", safe_filename(&key)),
                    )
                    .header("x-content-type-options", "nosniff")
                    .header("content-security-policy", "sandbox")
                    .header("cache-control", "no-store")
                    .body(
                        Full::new(Bytes::from(bytes))
                            .map_err(|e: std::convert::Infallible| match e {})
                            .boxed(),
                    )
                    .unwrap(),
                Err(e) => fail(e),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(port: u16) -> Inst {
        Inst {
            name: "m".into(),
            engine: "minio".into(),
            port,
        }
    }

    #[test]
    fn a_requested_port_must_be_a_known_s3_service() {
        let k = [inst(9100)];
        assert!(client_for(&k, Some("9100")).is_some());
        for bad in [Some("5432"), Some("9100; x"), Some("70000"), None] {
            assert!(client_for(&k, bad).is_none(), "{bad:?}");
        }
        assert!(client_for(&[], Some("9100")).is_none());
    }

    #[test]
    fn the_secret_is_masked_without_the_token() {
        let i = inst(9100);
        assert_eq!(env_of(&i, false)["AWS_SECRET_ACCESS_KEY"], "••••••••");
        assert_eq!(env_of(&i, true)["AWS_SECRET_ACCESS_KEY"], "minioadmin");
        assert_eq!(
            env_of(&i, false)["AWS_ENDPOINT_URL"],
            "http://127.0.0.1:9100"
        );
    }

    #[test]
    fn download_names_are_header_safe() {
        assert_eq!(safe_filename("a/b/report \"q\".pdf"), "report__q_.pdf");
        assert_eq!(safe_filename("a/b/n\r\nx"), "n__x");
        assert_eq!(safe_filename("x%2e"), "x_2e");
    }

    #[test]
    fn query_values_are_decoded() {
        assert_eq!(
            param("port=1&prefix=a%2Fb+c%2F", "prefix").as_deref(),
            Some("a/b c/")
        );
    }
}
