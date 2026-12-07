//! Cache browser: keys, TTLs and hit rate of the local Redis/Valkey instances,
//! served on the dumps listener (`http://127.0.0.1:9912/redis`).
//!
//! Same posture as the exceptions page: a `Host` check against DNS rebinding
//! and the CSP from [`tinker::reply`]. Two extra rules because this reaches a
//! database: the request's `port` must be one of the daemon's own running
//! Redis/Valkey services (never a port the request merely names), and deleting
//! a key needs the per-daemon secret token, like Web Tinker.

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::redis::{self, Client, Instance};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("redis.html");

pub fn handles(path: &str) -> bool {
    path == "/redis" || path.starts_with("/redis/")
}

/// The running Redis/Valkey services, straight from the services config.
fn known() -> Vec<Instance> {
    redis::instances(&crate::services::Services::new().list())
}

/// `key=value` from a query string, percent-decoded (`+` is a space).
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

/// `port` validated against the known instances.
fn validated_port(known: &[Instance], port: Option<&str>) -> Option<u16> {
    port.and_then(|p| p.parse::<u16>().ok())
        .filter(|p| redis::is_known(known, *p))
}

fn json_reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}

fn err(status: StatusCode, msg: &str) -> Response<DumpsBody> {
    json_reply(status, json!({"error": msg}))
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
    let query = req.uri().query().unwrap_or("").to_string();
    if method == Method::GET && path == "/redis" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let del = method == Method::POST && path == "/redis/del";
    if del && !token_ok(token.as_deref()) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let body = if del {
        req.into_body()
            .collect()
            .await
            .map(|c| c.to_bytes())
            .unwrap_or_default()
    } else {
        Bytes::new()
    };

    // Everything below touches the network or the services config: off the async threads.
    tokio::task::spawn_blocking(move || route(&method, &path, &query, &body))
        .await
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
}

fn route(method: &Method, path: &str, query: &str, body: &[u8]) -> Response<DumpsBody> {
    let known = known();
    let bad_port = || err(StatusCode::BAD_REQUEST, "unknown Redis/Valkey instance");
    let fail = |e: anyhow::Error| err(StatusCode::BAD_GATEWAY, &format!("{e:#}"));
    match (method, path) {
        (&Method::GET, "/redis/instances.json") => {
            let rows: Vec<Value> = known
                .iter()
                .map(|i| {
                    let stats = Client::connect(i.port).and_then(|mut c| c.stats()).ok();
                    json!({"name": i.name, "engine": i.engine, "port": i.port, "stats": stats})
                })
                .collect();
            json_reply(StatusCode::OK, json!(rows))
        }
        (&Method::GET, "/redis/keys.json") => {
            let Some(port) = validated_port(&known, param(query, "port").as_deref()) else {
                return bad_port();
            };
            let cursor = param(query, "cursor")
                .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()));
            let found = Client::connect(port).and_then(|mut c| {
                c.scan(
                    cursor.as_deref().unwrap_or("0"),
                    param(query, "match").as_deref(),
                    redis::MAX_ITEMS,
                )
            });
            match found {
                Ok((cursor, keys)) => {
                    json_reply(StatusCode::OK, json!({"cursor": cursor, "keys": keys}))
                }
                Err(e) => fail(e),
            }
        }
        (&Method::GET, "/redis/key.json") => {
            let (Some(port), Some(key)) = (
                validated_port(&known, param(query, "port").as_deref()),
                param(query, "key"),
            ) else {
                return bad_port();
            };
            match Client::connect(port).and_then(|mut c| c.key(&key)) {
                Ok(kv) => json_reply(StatusCode::OK, json!(kv)),
                Err(e) => fail(e),
            }
        }
        (&Method::POST, "/redis/del") => {
            let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
            let port = validated_port(&known, v["port"].as_u64().map(|p| p.to_string()).as_deref());
            let (Some(port), Some(key)) = (port, v["key"].as_str()) else {
                return bad_port();
            };
            match Client::connect(port).and_then(|mut c| c.del(key)) {
                Ok(n) => json_reply(StatusCode::OK, json!({"deleted": n})),
                Err(e) => fail(e),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(port: u16) -> Instance {
        Instance {
            name: "c".into(),
            engine: "redis".into(),
            port,
        }
    }

    #[test]
    fn a_requested_port_must_be_a_known_instance() {
        let k = [inst(6380)];
        assert_eq!(validated_port(&k, Some("6380")), Some(6380));
        assert_eq!(validated_port(&k, Some("5432")), None);
        assert_eq!(validated_port(&k, Some("6380; x")), None);
        assert_eq!(validated_port(&k, Some("70000")), None);
        assert_eq!(validated_port(&k, None), None);
        assert_eq!(validated_port(&[], Some("6380")), None);
    }

    #[test]
    fn query_values_are_decoded() {
        assert_eq!(
            param("port=1&key=a%3Ab+c&match=u*", "key").as_deref(),
            Some("a:b c")
        );
        assert_eq!(param("port=1", "key"), None);
    }
}
