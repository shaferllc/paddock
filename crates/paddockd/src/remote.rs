//! Opt-in remote ingest: lets a staging or production app post events to this machine
//! through a tunnel the user runs (`cloudflared`, `ssh -R`, ...).
//!
//! Safety model:
//! * It is a separate listener on **127.0.0.1** (default :9915, `PADDOCK_INGEST_PORT`), bound
//!   only once `paddock ingest enable` has issued a token. The daemon never opens a public
//!   port itself; the tunnel is what makes it reachable.
//! * It can reach **only** these routes (an optional `/ingest` prefix is stripped):
//!   `POST /dumps`, `POST /logs`, `POST /v1/traces` (OTLP), `POST /api/<n>/envelope/` (Sentry),
//!   `GET /health`.
//!   Viewer, admin, tinker and every other path are a 404, whatever token is presented.
//! * Every request needs a per-environment bearer token (`Authorization: Bearer`,
//!   `X-Paddock-Token`, or the Sentry key of a DSN), compared in constant time. The token,
//!   not the payload, decides the environment the event is filed under.
//! * Bodies are capped, rate limited per environment, browsers (`Origin`) are refused,
//!   breakpoints (`pause`) never hold a remote request open, and nothing about a request's
//!   credentials is ever logged.
//! * The viewer and tinker listeners never look at these tokens, and these routes never look
//!   at the viewer's access token: the two credentials are not interchangeable.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use paddock_core::ingest::{self, Config};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::dumps::{Dumps, DumpsBody};

/// A dump is a small JSON document; the ring keeps 1000 of them.
const MAX_DUMP_BODY: usize = 128 * 1024;
const MAX_CONNS: usize = 32;
const CONN_TIMEOUT: Duration = Duration::from_secs(20);
/// Accepted requests per environment per minute.
pub const RATE_PER_MIN: usize = 600;
/// Rejected (unauthenticated) requests per minute before everything gets a 429.
const FAIL_PER_MIN: usize = 60;

pub use paddock_core::ingest::port;

/// Token file (re-read when it changes, so `paddock ingest rotate|disable` take effect at once)
/// plus the rate limiters.
pub struct Remote {
    path: PathBuf,
    cfg: Mutex<(Option<SystemTime>, Config)>,
    windows: Mutex<HashMap<String, Vec<Instant>>>,
    rate: usize,
    dumps: Arc<Dumps>,
}

impl Remote {
    pub fn new(path: PathBuf, dumps: Arc<Dumps>) -> Remote {
        Remote {
            path,
            cfg: Mutex::new((None, Config::default())),
            windows: Mutex::new(HashMap::new()),
            rate: RATE_PER_MIN,
            dumps,
        }
    }

    fn config(&self) -> Config {
        let mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        let mut c = self.cfg.lock().unwrap_or_else(|e| e.into_inner());
        if c.0 != mtime || mtime.is_none() {
            *c = (mtime, Config::load(&self.path));
        }
        c.1.clone()
    }

    /// Count one hit against `key`; false once it has more than `max` in the last minute.
    fn allow(&self, key: &str, max: usize) -> bool {
        let now = Instant::now();
        let mut w = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() > 64 {
            w.retain(|_, v| {
                v.last()
                    .is_some_and(|t| now.duration_since(*t) < Duration::from_secs(60))
            });
        }
        let v = w.entry(key.to_string()).or_default();
        v.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if v.len() >= max {
            return false;
        }
        v.push(now);
        true
    }
}

fn reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    crate::tinker::reply(status, "application/json", &v.to_string())
}

#[derive(PartialEq, Debug)]
enum Route {
    Dumps,
    Logs,
    Otlp,
    Sentry,
    Health,
}

/// The only paths this listener serves. `/ingest` in front is optional (the tunnel's URL may carry it).
fn route(method: &Method, path: &str) -> Option<Route> {
    let p = path
        .strip_prefix("/ingest")
        .filter(|r| r.is_empty() || r.starts_with('/'))
        .unwrap_or(path);
    match (method, p) {
        (&Method::POST, "/dumps") => Some(Route::Dumps),
        // Exactly this path and verb: `GET /logs` and `/logs/*.json` are the viewer's, and stay a 404 here.
        (&Method::POST, "/logs") => Some(Route::Logs),
        (&Method::POST, "/v1/traces") => Some(Route::Otlp),
        (&Method::GET, "/health") => Some(Route::Health),
        (&Method::POST, p) if crate::traces::is_envelope_path(p) => Some(Route::Sentry),
        _ => None,
    }
}

/// A site label for events from a remote app: the token's fixed one, else `X-Paddock-Site`,
/// else `remote`. Never the Sentry key (that is the token).
fn site_label(token_site: Option<&str>, header: Option<&str>) -> String {
    token_site
        .map(str::to_string)
        .or_else(|| {
            header
                .map(str::to_lowercase)
                .filter(|h| paddock_core::debugbar::valid_site(h))
        })
        .unwrap_or_else(|| "remote".into())
}

pub async fn handle(
    req: Request<Incoming>,
    remote: Arc<Remote>,
) -> Result<Response<DumpsBody>, std::convert::Infallible> {
    let (parts, body) = req.into_parts();
    let hdr = |n: &str| parts.headers.get(n).and_then(|v| v.to_str().ok());
    let Some(rt) = route(&parts.method, parts.uri.path()) else {
        return Ok(reply(StatusCode::NOT_FOUND, json!({"error": "not found"})));
    };
    if parts.headers.contains_key("origin") {
        return Ok(reply(
            StatusCode::FORBIDDEN,
            json!({"error": "browser requests are not accepted"}),
        ));
    }
    let cfg = remote.config();
    // Headers only: query-string keys end up in tunnel and proxy logs. (Browser clients are refused anyway.)
    let presented = ingest::presented_token(
        hdr("authorization"),
        hdr("x-paddock-token"),
        hdr("x-sentry-auth"),
    );
    let tok = presented.as_deref().and_then(|p| cfg.find(p)).cloned();
    let Some(tok) = tok else {
        if !remote.allow("fail", FAIL_PER_MIN) {
            return Ok(reply(
                StatusCode::TOO_MANY_REQUESTS,
                json!({"error": "slow down"}),
            ));
        }
        return Ok(reply(
            StatusCode::UNAUTHORIZED,
            json!({"error": "unauthorized"}),
        ));
    };
    if !remote.allow(&tok.env, remote.rate) {
        return Ok(reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error": "rate limit exceeded"}),
        ));
    }
    if rt == Route::Health {
        return Ok(reply(
            StatusCode::OK,
            json!({"ok": true, "environment": tok.env}),
        ));
    }
    if hdr("content-encoding").is_some_and(|e| !e.eq_ignore_ascii_case("identity")) {
        return Ok(reply(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            json!({"error": "compressed bodies are not supported; disable compression"}),
        ));
    }
    let cap = if matches!(rt, Route::Dumps | Route::Logs) {
        MAX_DUMP_BODY
    } else {
        crate::traces::MAX_BODY
    };
    let Ok(body) = Limited::new(body, cap)
        .collect()
        .await
        .map(|c| c.to_bytes())
    else {
        return Ok(reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": format!("body over {} KB", cap / 1024)}),
        ));
    };
    let site = site_label(tok.site.as_deref(), hdr("x-paddock-site"));
    let env = tok.env.as_str();
    tracing::debug!(environment = env, route = ?rt, bytes = body.len(), "remote ingest");
    let res = match rt {
        Route::Dumps => ingest_dump(&remote.dumps, &body, env, &site),
        Route::Logs => match ingest_logs(&body, env, &site) {
            Ok((n, 0)) => Ok(json!({"ok": true, "accepted": n})),
            // Everything was over this environment's per-minute line budget.
            Ok((0, d)) => {
                return Ok(reply(
                    StatusCode::TOO_MANY_REQUESTS,
                    json!({"error": "log line rate limit exceeded", "dropped": d}),
                ))
            }
            Ok((n, d)) => Ok(json!({"ok": true, "accepted": n, "dropped": d})),
            Err(e) => Err(e),
        },
        Route::Otlp => {
            let proto = hdr("content-type").is_some_and(|c| c.contains("protobuf"));
            crate::traces::process(
                &body,
                true,
                proto,
                &site,
                crate::traces::Origin {
                    forced: Some(env),
                    fallback: None,
                },
            )
            .map(|_| json!({}))
        }
        _ => crate::traces::process(
            &body,
            false,
            false,
            &site,
            crate::traces::Origin {
                forced: Some(env),
                fallback: None,
            },
        ),
    };
    Ok(match res {
        Ok(v) => reply(StatusCode::OK, v),
        Err(e) => reply(StatusCode::BAD_REQUEST, json!({"error": e})),
    })
}

/// A log line (or a batch) from a real app: filed under the token's environment, masked, capped.
fn ingest_logs(body: &[u8], env: &str, site: &str) -> Result<(usize, usize), String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("invalid json: {e}"))?;
    crate::logs::push_remote(env, site, &v)
}

fn ingest_dump(dumps: &Dumps, body: &[u8], env: &str, site: &str) -> Result<Value, String> {
    let mut v: Value = serde_json::from_slice(body).map_err(|e| format!("invalid json: {e}"))?;
    let m = v.as_object_mut().ok_or("expected a JSON object")?;
    if m.get("type").and_then(Value::as_str) == Some("alert") {
        return Err("reserved type".into());
    }
    // A remote request never holds a breakpoint open, and the token decides environment and site.
    m.remove("pause");
    m.remove("breakpoint");
    m.insert("environment".into(), json!(env));
    m.insert("site".into(), json!(site));
    m.insert("remote".into(), json!(true));
    dumps.push_remote(v);
    Ok(json!({"ok": true}))
}

pub async fn serve_on(listener: TcpListener, remote: Arc<Remote>) {
    let slots = Arc::new(Semaphore::new(MAX_CONNS));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let remote = remote.clone();
        tokio::spawn(async move {
            let conn = http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(5))
                .max_buf_size(32 * 1024)
                .keep_alive(false)
                .serve_connection(
                    TokioIo::new(stream),
                    service_fn(move |r| handle(r, remote.clone())),
                );
            let _ = tokio::time::timeout(CONN_TIMEOUT, conn).await;
            drop(permit);
        });
    }
}

/// Bind the loopback listener once a token exists; until then nothing listens.
pub async fn watch(dumps: Arc<Dumps>) -> Result<()> {
    let path = ingest::path(None)?;
    let remote = Arc::new(Remote::new(path, dumps));
    let taken = [
        crate::dumps::port(),
        crate::webhooks::port(),
        crate::traces::port(),
        crate::outbound::DEFAULT_PORT,
    ];
    anyhow::ensure!(
        !taken.contains(&port()),
        "PADDOCK_INGEST_PORT must differ from the dumps, webhook, trace and outbound ports"
    );
    loop {
        if remote.config().enabled() {
            let addr = SocketAddr::from(([127, 0, 0, 1], port()));
            match TcpListener::bind(addr)
                .await
                .with_context(|| format!("binding remote ingest on {addr}"))
            {
                Ok(listener) => {
                    tracing::info!(
                        port = port(),
                        "remote ingest listening (loopback; reach it through your own tunnel)"
                    );
                    serve_on(listener, remote).await;
                    return Ok(());
                }
                // Retry: a port that is busy now may be free in a minute, and tokens are already issued.
                Err(e) => {
                    tracing::warn!(error = %e, "remote ingest could not bind; retrying in 30 s");
                    tokio::time::sleep(Duration::from_secs(28)).await;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str) -> (Arc<Remote>, Config, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pdk-remote-{name}-{}", std::process::id()));
        let path = dir.join("ingest.json");
        let mut c = Config::default();
        c.enable("production", Some("shop".into())).unwrap();
        c.enable("staging", None).unwrap();
        c.save(&path).unwrap();
        (Arc::new(Remote::new(path.clone(), Dumps::new())), c, path)
    }

    async fn call(
        addr: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let hs: String = headers
            .iter()
            .map(|(k, v)| format!("{k}: {v}\r\n"))
            .collect();
        let req = format!("{method} {path} HTTP/1.1\r\nHost: tunnel.example.com\r\nContent-Length: {}\r\nConnection: close\r\n{hs}\r\n{body}", body.len());
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out).await;
        out.split(' ')
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0)
    }

    async fn serve(r: Arc<Remote>) -> SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(serve_on(l, r));
        addr
    }

    #[test]
    fn only_ingest_routes_exist() {
        let (g, p) = (Method::GET, Method::POST);
        assert_eq!(route(&p, "/dumps"), Some(Route::Dumps));
        assert_eq!(route(&p, "/ingest/dumps"), Some(Route::Dumps));
        assert_eq!(route(&p, "/ingest/api/1/envelope/"), Some(Route::Sentry));
        assert_eq!(route(&p, "/v1/traces"), Some(Route::Otlp));
        assert_eq!(route(&p, "/logs"), Some(Route::Logs));
        assert_eq!(route(&p, "/ingest/logs"), Some(Route::Logs));
        for (m, path) in [
            (&g, "/"),
            (&g, "/dumps"),
            (&g, "/traces.json"),
            (&g, "/tinker"),
            (&p, "/tinker/run"),
            (&p, "/loadtest/start"),
            (&g, "/exceptions.json"),
            (&g, "/mail.json"),
            (&p, "/webhooks/replay"),
            (&p, "/dumps/clear"),
            (&p, "/traces/clear"),
            (&g, "/dumps/stream"),
            (&p, "/ingest"),
            (&p, "/ingestx/dumps"),
            (&p, "/ingest/../tinker"),
            (&g, "/api/1/envelope/"),
            (&p, "/api/x/envelope/"),
            // The viewer's log routes are not the ingest route: only `POST /logs` is.
            (&g, "/logs"),
            (&g, "/ingest/logs"),
            (&g, "/logs/sources.json"),
            (&g, "/logs/tail.json"),
            (&p, "/logs/tail.json"),
            (&p, "/logs/sources.json"),
            (&p, "/logs/"),
            (&p, "/logsx"),
            (&Method::PUT, "/logs"),
            (&Method::DELETE, "/logs"),
        ] {
            assert_eq!(route(m, path), None, "{m} {path}");
        }
    }

    #[tokio::test]
    async fn tokens_gate_ingest_and_force_the_environment() {
        let (r, cfg, _) = setup("gate");
        let addr = serve(r.clone()).await;
        let prod = cfg
            .tokens
            .iter()
            .find(|t| t.env == "production")
            .unwrap()
            .token
            .clone();
        let bearer = format!("Bearer {prod}");
        let dump = r#"{"type":"dump","environment":"local","site":"evil","pause":true,"label":"remote-marker"}"#;

        assert_eq!(
            call(addr, "POST", "/dumps", &[], dump).await,
            401,
            "no token"
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/dumps",
                &[("Authorization", "Bearer pdk_wrong")],
                dump
            )
            .await,
            401
        );
        assert_eq!(
            call(addr, "POST", "/dumps", &[("X-Paddock-Token", "")], dump).await,
            401
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/dumps",
                &[("Authorization", &bearer), ("Origin", "https://evil.test")],
                dump
            )
            .await,
            403
        );
        assert_eq!(
            call(addr, "POST", "/dumps", &[("Authorization", &bearer)], dump).await,
            200
        );
        let row = r
            .dumps
            .snapshot()
            .into_iter()
            .find(|v| v["label"] == "remote-marker")
            .expect("stored");
        assert_eq!(
            (
                row["environment"].as_str(),
                row["site"].as_str(),
                row["remote"].as_bool()
            ),
            (Some("production"), Some("shop"), Some(true))
        );
        assert!(
            row.get("pause").is_none(),
            "a remote client cannot hold a breakpoint"
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/dumps",
                &[("Authorization", &bearer)],
                r#"{"type":"alert"}"#
            )
            .await,
            400
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/dumps",
                &[("Authorization", &bearer)],
                &format!("{{\"x\":\"{}\"}}", "a".repeat(MAX_DUMP_BODY))
            )
            .await,
            413
        );
        assert_eq!(
            call(addr, "GET", "/health", &[("Authorization", &bearer)], "").await,
            200
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/ingest/v1/traces",
                &[("Authorization", &bearer)],
                "{}"
            )
            .await,
            400
        );
    }

    #[tokio::test]
    async fn a_valid_token_opens_no_viewer_route_and_the_viewer_token_opens_no_ingest_route() {
        let (r, cfg, _) = setup("cross");
        let addr = serve(r).await;
        let bearer = format!("Bearer {}", cfg.tokens[0].token);
        for (m, p) in [
            ("GET", "/"),
            ("GET", "/tinker"),
            ("POST", "/tinker/run"),
            ("GET", "/exceptions.json"),
            ("GET", "/traces.json"),
            ("POST", "/traces/clear"),
            ("GET", "/mail.json"),
            ("POST", "/loadtest/start"),
            ("GET", "/dumps/stream"),
            ("POST", "/webhooks/replay"),
            ("GET", "/requests.json"),
            ("GET", "/logs"),
            ("GET", "/logs/sources.json"),
            ("GET", "/logs/tail.json?source=daemon:paddockd"),
            ("POST", "/lighthouse/run"),
            ("POST", "/lighthouse/full"),
            ("GET", "/lighthouse.json"),
            ("POST", "/webhooks/trigger"),
        ] {
            assert_eq!(
                call(
                    addr,
                    m,
                    p,
                    &[
                        ("Authorization", &bearer),
                        ("X-Paddock-Token", &cfg.tokens[0].token)
                    ],
                    "{}"
                )
                .await,
                404,
                "{m} {p}"
            );
        }
        // The viewer's own credential (the tinker/access token) is not an ingest token.
        let viewer = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
        for h in [
            ("Authorization", format!("Bearer {viewer}")),
            ("X-Paddock-Token", viewer.clone()),
            ("x-paddock-tinker", viewer.clone()),
        ] {
            assert_eq!(
                call(addr, "POST", "/dumps", &[(h.0, &h.1)], r#"{"type":"dump"}"#).await,
                401,
                "{}",
                h.0
            );
        }
        // And the other way round: the viewer listener refuses a tunnelled Host outright, token or not.
        assert!(
            crate::dumps::guard_for_tests(Some("tunnel.example.com"), false, None, true).is_some()
        );
    }

    #[tokio::test]
    async fn remote_log_lines_land_in_the_live_logs_under_the_token_environment() {
        let (r, cfg, _) = setup("logs");
        let addr = serve(r.clone()).await;
        let stg = format!(
            "Bearer {}",
            cfg.tokens
                .iter()
                .find(|t| t.env == "staging")
                .unwrap()
                .token
        );
        let site = [
            ("Authorization", stg.as_str()),
            ("X-Paddock-Site", "logtest"),
        ];
        let line = r#"{"level":"error","message":"charge failed password=hunter2 Authorization: Bearer abc.def.ghi","logger":"billing","environment":"production","site":"evil"}"#;
        assert_eq!(
            call(addr, "POST", "/ingest/logs", &[], line).await,
            401,
            "no token"
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/logs",
                &[("Authorization", "Bearer pdk_wrong")],
                line
            )
            .await,
            401
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/logs",
                &[("Authorization", &stg), ("Origin", "https://evil.test")],
                line
            )
            .await,
            403
        );
        assert_eq!(call(addr, "POST", "/ingest/logs", &site, line).await, 200);
        assert_eq!(call(addr, "POST", "/logs", &site, "not json").await, 400);
        assert_eq!(
            call(
                addr,
                "POST",
                "/logs",
                &site,
                &format!(
                    "{{\"lines\":[{}]}}",
                    vec!["{\"message\":\"x\"}"; 101].join(",")
                )
            )
            .await,
            400
        );
        assert_eq!(
            call(
                addr,
                "POST",
                "/logs",
                &site,
                &format!("{{\"message\":\"{}\"}}", "a".repeat(MAX_DUMP_BODY))
            )
            .await,
            413
        );
        // What the viewer's Live logs page sees: the source, tagged with the token's environment (not the payload's), secrets gone.
        let srcs = crate::logs::route_for_tests("/logs/sources.json", "").unwrap();
        let s = srcs["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == "remote:staging/logtest")
            .expect("source listed");
        assert_eq!(s["environment"], "staging");
        assert!(
            !srcs.to_string().contains("evil"),
            "the payload's site is ignored"
        );
        let tail =
            crate::logs::route_for_tests("/logs/tail.json", "source=remote%3Astaging%2Flogtest")
                .unwrap();
        let l = &tail["lines"][0];
        assert_eq!(
            (l["environment"].as_str(), l["level"].as_str()),
            (Some("staging"), Some("ERROR"))
        );
        let text = tail.to_string();
        assert!(
            text.contains("charge failed")
                && !text.contains("hunter2")
                && !text.contains("abc.def"),
            "{text}"
        );
        // The daemon's dumps ring is not where logs go.
        assert!(
            r.dumps.snapshot().is_empty(),
            "logs have their own ring; they never crowd out dumps"
        );
    }

    #[tokio::test]
    async fn sentry_envelopes_use_the_dsn_key_as_the_token_not_as_the_site() {
        let (r, cfg, _) = setup("sentry");
        let addr = serve(r).await;
        let stg = cfg
            .tokens
            .iter()
            .find(|t| t.env == "staging")
            .unwrap()
            .token
            .clone();
        let env = "{\"event_id\":\"e1\"}\n{\"type\":\"event\"}\n{\"event_id\":\"e1\",\"environment\":\"production\",\"level\":\"error\",\"exception\":{\"values\":[{\"type\":\"RemoteBoom\",\"value\":\"x\"}]}}\n";
        let auth = format!("Sentry sentry_version=7, sentry_key={stg}");
        assert_eq!(call(addr, "POST", "/api/1/envelope/", &[], env).await, 401);
        assert_eq!(
            call(
                addr,
                "POST",
                "/api/1/envelope/",
                &[("X-Sentry-Auth", &auth)],
                env
            )
            .await,
            200
        );
        let groups: Value = serde_json::from_str(&crate::exceptions::json()).unwrap();
        let g = groups
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["class"] == "RemoteBoom")
            .expect("stored");
        assert_eq!(
            (g["environment"].as_str(), g["site"].as_str()),
            (Some("staging"), Some("remote")),
            "token decides the environment, key never becomes the site"
        );
        assert!(!groups.to_string().contains(&stg));
    }

    #[tokio::test]
    async fn rotate_and_disable_take_effect_at_once_and_rates_are_capped() {
        let (r, cfg, path) = setup("rotate");
        let addr = serve(r.clone()).await;
        let old = cfg.tokens[0].token.clone();
        let bearer = |t: &str| format!("Bearer {t}");
        assert_eq!(
            call(
                addr,
                "GET",
                "/health",
                &[("Authorization", &bearer(&old))],
                ""
            )
            .await,
            200
        );
        let mut c = Config::load(&path);
        let new = c.rotate(&cfg.tokens[0].env).unwrap().token.clone();
        std::thread::sleep(Duration::from_millis(20));
        c.save(&path).unwrap();
        assert_eq!(
            call(
                addr,
                "GET",
                "/health",
                &[("Authorization", &bearer(&old))],
                ""
            )
            .await,
            401
        );
        assert_eq!(
            call(
                addr,
                "GET",
                "/health",
                &[("Authorization", &bearer(&new))],
                ""
            )
            .await,
            200
        );
        // The cap is per environment.
        let small = Arc::new(Remote {
            rate: 3,
            ..Remote::new(path.clone(), Dumps::new())
        });
        let addr2 = serve(small).await;
        let codes = futures_codes(addr2, &bearer(&new)).await;
        assert_eq!(codes, [200, 200, 200, 429]);
        let mut c = Config::load(&path);
        c.disable(None);
        std::thread::sleep(Duration::from_millis(20));
        c.save(&path).unwrap();
        assert_eq!(
            call(
                addr,
                "GET",
                "/health",
                &[("Authorization", &bearer(&new))],
                ""
            )
            .await,
            401
        );
    }

    async fn futures_codes(addr: SocketAddr, bearer: &str) -> Vec<u16> {
        let mut v = vec![];
        for _ in 0..4 {
            v.push(call(addr, "GET", "/health", &[("Authorization", bearer)], "").await);
        }
        v
    }
}
