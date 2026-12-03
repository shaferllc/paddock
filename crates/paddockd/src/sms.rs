//! A local SMS catcher, the text-message sibling of [`crate::mail`]. Apps point
//! their SMS provider at `http://127.0.0.1:1026` and every message is recorded
//! under `~/.paddock/sms` instead of being sent. `paddock sms` reads them.
//!
//! Accepted shapes (all answered with the provider's own response format, so
//! official SDKs are satisfied):
//!
//! - Twilio REST: `POST /2010-04-01/Accounts/{sid}/Messages.json` (form), plus
//!   `GET` of the same path (list) and `.../Messages/{sid}.json` (fetch)
//! - Vonage SMS: `POST /sms/json` (form or JSON)
//! - Vonage Messages API: `POST /v1/messages` (JSON)
//! - Generic: `POST /sms` (JSON or form: `to`, `from`, `body`) -> `{"id": ...}`
//!
//! ## Safety
//!
//! Credentials are never validated, stored or logged. Only a fixed set of
//! fields is copied out of a request (`to`, `from`, body, media URLs, status
//! callback, messaging service); the `Authorization` header and fields such as
//! `api_secret` / `auth_token` are never read. Listener is loopback-only, bodies
//! are capped at 64 KB, connections and messages are bounded.
//!
//! ## Simulated failures
//!
//! A recipient whose digits end in `0000` always fails with a provider-shaped
//! error, and `paddock sms fail-next` arms the next message(s) to fail too.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use paddock_core::sms::{self, SmsMessage, MAX_BODY_BYTES, MAX_MESSAGES};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

static SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_CONNECTIONS: usize = 64;
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FIELD: usize = 64;
const MAX_URL: usize = 2048;
const MAX_MEDIA: usize = 10;

pub use paddock_core::sms::port;

type Resp = Response<Full<Bytes>>;

pub async fn serve() -> Result<()> {
    let port = port();
    // Loopback only: nothing on the LAN may write into this inbox.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding SMS catcher on {addr}"))?;
    let dir = paddock_core::paths::sms_dir(None)?;
    std::fs::create_dir_all(&dir).ok();
    tracing::info!(port, "sms catcher listening (HTTP -> ~/.paddock/sms)");

    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "sms accept failed");
                continue;
            }
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            drop(stream); // over the cap: refuse rather than queue
            continue;
        };
        let dir = dir.clone();
        tokio::spawn(async move {
            let service = service_fn(move |req| {
                let dir = dir.clone();
                async move { Ok::<_, std::convert::Infallible>(handle(req, dir).await) }
            });
            let conn = http1::Builder::new().serve_connection(TokioIo::new(stream), service);
            let _ = tokio::time::timeout(CONNECTION_TIMEOUT, conn).await;
            drop(permit);
        });
    }
}

// ------------------------------------------------------------------ requests

/// Request fields, lower-cased keys, in arrival order. Form and JSON both land here.
struct Fields(Vec<(String, String)>);

impl Fields {
    fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v.as_str())
    }
    fn all(&self, key: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, v)| k == key && !v.is_empty())
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

fn parse_form(body: &[u8]) -> Fields {
    let dec = |s: &str| {
        let s = s.replace('+', " ");
        percent_encoding::percent_decode_str(&s)
            .decode_utf8_lossy()
            .into_owned()
    };
    Fields(
        String::from_utf8_lossy(body)
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (dec(k).to_lowercase(), dec(v))
            })
            .collect(),
    )
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_json(body: &[u8]) -> Option<Fields> {
    let Value::Object(map) = serde_json::from_slice::<Value>(body).ok()? else {
        return None;
    };
    let mut out = Vec::new();
    for (k, v) in &map {
        let k = k.to_lowercase();
        match v {
            Value::Array(items) => {
                out.extend(items.iter().filter_map(scalar).map(|s| (k.clone(), s)))
            }
            // Vonage Messages: `"to": {"type": "sms", "number": "..."}`
            Value::Object(o) => {
                if let Some(n) = o.get("number").and_then(scalar) {
                    out.push((k, n));
                }
            }
            other => out.extend(scalar(other).map(|s| (k, s))),
        }
    }
    Some(Fields(out))
}

fn parse_body(content_type: &str, body: &[u8]) -> Option<Fields> {
    if content_type.to_lowercase().contains("json") {
        parse_json(body)
    } else {
        let looks_json = body.first().is_some_and(|b| *b == b'{');
        // A JSON body sent without a content type is still accepted.
        if looks_json {
            parse_json(body).or_else(|| Some(parse_form(body)))
        } else {
            Some(parse_form(body))
        }
    }
}

// ------------------------------------------------------------------- routing

/// Reject anything a web page could send. SDKs and curl send no `Origin`, a
/// loopback `Host`, and a form or JSON content type; a browser (cross-origin
/// fetch, form post, DNS rebinding) fails at least one of those.
fn browser_guard(req: &Request<Incoming>) -> Option<Resp> {
    let deny = |why: &str| {
        Some(json_resp(
            StatusCode::FORBIDDEN,
            &json!({"error": format!("forbidden: {why}")}),
        ))
    };
    let host = req
        .headers()
        .get(hyper::header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !p.contains(']') => (n.to_string(), p.parse::<u16>().ok()),
        _ => (host.clone(), None),
    };
    let ok = match name.as_str() {
        "127.0.0.1" | "localhost" | "[::1]" => port.is_none_or(|p| p == self::port()),
        // Reached through the proxy: the port there is the proxy's, not ours.
        "sms.test" => true,
        _ => false,
    };
    if !ok {
        return deny("unexpected Host");
    }
    let h = req.headers();
    if h.contains_key(hyper::header::ORIGIN) {
        return deny("browser requests are not accepted");
    }
    if h.get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v != "none")
    {
        return deny("cross-site request");
    }
    if req.method() == Method::OPTIONS {
        return Some(json_resp(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({"error": "CORS is not supported"}),
        ));
    }
    if req.method() == Method::POST {
        let ct = h
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_lowercase();
        if !(ct.contains("application/x-www-form-urlencoded") || ct.contains("json")) {
            return Some(json_resp(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                &json!({"error": "Content-Type must be form-urlencoded or JSON"}),
            ));
        }
    }
    None
}

async fn handle(req: Request<Incoming>, dir: PathBuf) -> Resp {
    if let Some(denied) = browser_guard(&req) {
        return denied;
    }
    let method = req.method().clone();
    let path = req.uri().path().trim_end_matches('/').to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let content_type = req
        .headers()
        .get(hyper::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    // Deliberately never reads Authorization.

    let twilio_prefix = "/2010-04-01/Accounts/";
    let twilio = path.strip_prefix(twilio_prefix).map(|rest| {
        let mut it = rest.splitn(2, '/');
        (
            it.next().unwrap_or("").to_string(),
            it.next().unwrap_or("").to_string(),
        )
    });

    let route = match (&method, path.as_str(), &twilio) {
        (&Method::GET, "" | "/health", _) => {
            return json_resp(
                StatusCode::OK,
                &json!({"service": "paddock sms", "ok": true}),
            )
        }
        (&Method::POST, "/sms/json", _) => Route::Vonage,
        (&Method::POST, "/v1/messages", _) => Route::VonageMessages,
        (&Method::POST, "/sms", _) => Route::Generic,
        (&Method::POST, _, Some((sid, rest)))
            if matches!(rest.as_str(), "Messages.json" | "Messages") =>
        {
            Route::Twilio(clean_sid(sid))
        }
        (&Method::GET, _, Some((sid, rest)))
            if matches!(rest.as_str(), "Messages.json" | "Messages") =>
        {
            return twilio_list(&clean_sid(sid), &query, &dir);
        }
        (&Method::GET, _, Some((sid, rest))) if rest.starts_with("Messages/") => {
            let want = rest["Messages/".len()..].trim_end_matches(".json");
            let sid = clean_sid(sid);
            return match sms::load_all(&dir)
                .into_iter()
                .find(|m| m.provider_id.as_deref() == Some(want))
            {
                Some(m) => json_resp(StatusCode::OK, &twilio_resource(&m, &sid)),
                None => twilio_error(404, 20404, "The requested resource was not found"),
            };
        }
        _ => return json_resp(StatusCode::NOT_FOUND, &json!({"error": "not found"})),
    };

    if req
        .headers()
        .get(hyper::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_BODY_BYTES)
    {
        return too_large();
    }
    let bytes = match Limited::new(req.into_body(), MAX_BODY_BYTES)
        .collect()
        .await
    {
        Ok(c) => c.to_bytes(),
        Err(_) => return too_large(),
    };
    let Some(fields) = parse_body(&content_type, &bytes) else {
        return bad_request(&route, "request body is not valid JSON");
    };
    ingest(route, fields, &dir)
}

enum Route {
    Twilio(String),
    Vonage,
    VonageMessages,
    Generic,
}

impl Route {
    fn provider(&self) -> &'static str {
        match self {
            Route::Twilio(_) => "twilio",
            Route::Vonage => "vonage",
            Route::VonageMessages => "vonage-messages",
            Route::Generic => "generic",
        }
    }
}

fn too_large() -> Resp {
    json_resp(
        StatusCode::PAYLOAD_TOO_LARGE,
        &json!({"error": format!("request body over {MAX_BODY_BYTES} bytes")}),
    )
}

fn bad_request(route: &Route, msg: &str) -> Resp {
    match route {
        Route::Twilio(_) => twilio_error(400, 21602, msg),
        Route::Vonage => vonage_error("2", msg),
        Route::VonageMessages => json_resp(
            StatusCode::BAD_REQUEST,
            &json!({"type": "https://developer.vonage.com/api-errors#invalid-params", "title": "Invalid params", "detail": msg}),
        ),
        Route::Generic => json_resp(StatusCode::BAD_REQUEST, &json!({"error": msg})),
    }
}

/// Record a message (or a simulated failure) and answer in the provider's shape.
fn ingest(route: Route, f: Fields, dir: &PathBuf) -> Resp {
    // Pull out only the fields we keep. Credentials are not among them.
    let (to, from, body) = match &route {
        Route::Twilio(_) => (f.get("to"), f.get("from"), f.get("body")),
        Route::Vonage => (f.get("to"), f.get("from"), f.get("text")),
        Route::VonageMessages => (f.get("to"), f.get("from"), f.get("text")),
        Route::Generic => (
            f.get("to"),
            f.get("from"),
            f.get("body").or_else(|| f.get("text")),
        ),
    };
    let media: Vec<String> = f
        .all("mediaurl")
        .into_iter()
        .chain(f.all("media_url"))
        .take(MAX_MEDIA)
        .map(|u| clip(u, MAX_URL))
        .collect();

    // Provider-shaped complaints for what the real API would also reject.
    let Some(to) = to else {
        return match &route {
            Route::Twilio(_) => twilio_error(400, 21201, "No 'To' number is specified"),
            other => bad_request(other, "missing `to`"),
        };
    };
    if body.is_none() && media.is_empty() {
        return match &route {
            Route::Twilio(_) => twilio_error(400, 21602, "Message body is required."),
            other => bad_request(other, "missing message text"),
        };
    }
    let to = clip(to, MAX_FIELD);
    let from_s = clip(from.unwrap_or(""), MAX_FIELD);
    let body_s = body.unwrap_or("").to_string();

    // Magic recipient wins; otherwise consume an armed `fail-next`.
    let (failing, armed_code, armed) = if sms::is_fail_number(&to) {
        (true, None, false)
    } else {
        match sms::take_fail_next(dir) {
            Some(code) => (true, code, true),
            None => (false, None, false),
        }
    };

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let id = format!("{now:013}-{seq}");
    let provider_id = match &route {
        Route::Twilio(_) => format!("SM{}", rand_hex(16)),
        Route::Vonage => rand_hex(8).to_uppercase(),
        Route::VonageMessages => uuid_like(),
        Route::Generic => id.clone(),
    };
    let default_code: i64 = match (&route, armed) {
        (Route::Twilio(_), false) => 21211,
        (Route::Twilio(_), true) => 20500,
        (Route::Vonage, false) => 29,
        (Route::Vonage, true) => 5,
        (_, false) => 422,
        (_, true) => 500,
    };
    let code = armed_code.unwrap_or(default_code);

    let mut msg = SmsMessage {
        id: id.clone(),
        provider: route.provider().into(),
        provider_id: Some(provider_id.clone()),
        to: to.clone(),
        from: from_s,
        body: body_s,
        media_urls: media,
        status: if failing { "failed" } else { "queued" }.into(),
        error_code: failing.then_some(code),
        error_message: failing.then(|| error_text(&route, code)),
        messaging_service_sid: f.get("messagingservicesid").map(|s| clip(s, MAX_FIELD)),
        status_callback: f.get("statuscallback").map(|s| clip(s, MAX_URL)),
        account: match &route {
            Route::Twilio(sid) => Some(sid.clone()),
            _ => None,
        },
        received_at: now,
        date: chrono::DateTime::from_timestamp_millis(now as i64)
            .map(|d| d.to_rfc3339())
            .unwrap_or_default(),
    };
    if let Route::Vonage | Route::VonageMessages = route {
        msg.messaging_service_sid = None;
    }

    if let Err(e) = store(dir, &msg) {
        tracing::warn!(error = %e, "could not record sms");
        return json_resp(
            StatusCode::INTERNAL_SERVER_ERROR,
            &json!({"error": "could not record message"}),
        );
    }
    // Never the body or recipient: those can be sensitive even locally.
    tracing::info!(id = %id, provider = route.provider(), failed = failing, "captured sms");

    match (&route, failing) {
        (Route::Twilio(sid), false) => json_resp(StatusCode::CREATED, &twilio_resource(&msg, sid)),
        (Route::Twilio(_), true) => {
            twilio_error(twilio_status(code), code, &error_text(&route, code))
        }
        (Route::Vonage, false) => json_resp(
            StatusCode::OK,
            &json!({
                "message-count": "1",
                "messages": [{
                    "to": to.trim_start_matches('+'),
                    "message-id": provider_id,
                    "status": "0",
                    "remaining-balance": "3.14159265",
                    "message-price": "0.03330000",
                    "network": "23410",
                }]
            }),
        ),
        (Route::Vonage, true) => vonage_error(&code.to_string(), &error_text(&route, code)),
        (Route::VonageMessages, false) => {
            json_resp(StatusCode::ACCEPTED, &json!({"message_uuid": provider_id}))
        }
        (Route::VonageMessages, true) => {
            let status = if (400..600).contains(&code) {
                code as u16
            } else {
                422
            };
            json_resp(
                StatusCode::from_u16(status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY),
                &json!({
                    "type": "https://developer.vonage.com/api-errors#invalid-params",
                    "title": "Invalid params",
                    "detail": error_text(&route, code),
                    "instance": uuid_like(),
                }),
            )
        }
        (Route::Generic, false) => json_resp(StatusCode::CREATED, &json!({"id": id})),
        (Route::Generic, true) => {
            let status = if (400..600).contains(&code) {
                code as u16
            } else {
                422
            };
            json_resp(
                StatusCode::from_u16(status).unwrap_or(StatusCode::UNPROCESSABLE_ENTITY),
                &json!({"error": error_text(&route, code), "code": code, "id": id}),
            )
        }
    }
}

fn error_text(route: &Route, code: i64) -> String {
    let known = match (route, code) {
        (Route::Twilio(_), 21211) => "The 'To' number is not a valid phone number.",
        (Route::Twilio(_), 21610) => "Attempt to send to unsubscribed recipient",
        (Route::Twilio(_), 21608) => {
            "The number is unverified. Trial accounts cannot send messages to unverified numbers."
        }
        (Route::Twilio(_), 21614) => "'To' number is not a valid mobile number",
        (Route::Twilio(_), 20003) => "Authenticate",
        (Route::Twilio(_), 20429) => "Too Many Requests",
        (Route::Twilio(_), 20500) => "Internal Server Error",
        (Route::Vonage, 1) => "Throttled",
        (Route::Vonage, 2) => "Missing params",
        (Route::Vonage, 4) => "Invalid credentials",
        (Route::Vonage, 5) => "Internal error",
        (Route::Vonage, 6) => "Unroutable message - rejected",
        (Route::Vonage, 9) => "Partner quota exceeded",
        (Route::Vonage, 29) => "Non White-listed Destination - rejected",
        _ => "",
    };
    if known.is_empty() {
        format!("Simulated failure from paddock (code {code})")
    } else {
        known.to_string()
    }
}

fn twilio_status(code: i64) -> u16 {
    match code {
        20003 => 401,
        20404 => 404,
        20429 => 429,
        20500 => 500,
        c if (400..600).contains(&c) => c as u16,
        _ => 400,
    }
}

fn twilio_error(status: u16, code: i64, message: &str) -> Resp {
    json_resp(
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
        &json!({
            "code": code,
            "message": message,
            "more_info": format!("https://www.twilio.com/docs/errors/{code}"),
            "status": status,
        }),
    )
}

fn vonage_error(status: &str, text: &str) -> Resp {
    json_resp(
        StatusCode::OK,
        &json!({"message-count": "1", "messages": [{"status": status, "error-text": text}]}),
    )
}

// -------------------------------------------------------------------- Twilio

fn twilio_resource(m: &SmsMessage, account: &str) -> Value {
    let when = chrono::DateTime::from_timestamp_millis(m.received_at as i64)
        .map(|d| d.to_rfc2822())
        .unwrap_or_default();
    let sid = m.provider_id.clone().unwrap_or_default();
    let segments = m.body.chars().count().div_ceil(160).max(1);
    json!({
        "account_sid": account,
        "api_version": "2010-04-01",
        "body": m.body,
        "date_created": when,
        "date_sent": null,
        "date_updated": when,
        "direction": "outbound-api",
        "error_code": m.error_code,
        "error_message": m.error_message,
        "from": if m.from.is_empty() { Value::Null } else { json!(m.from) },
        "messaging_service_sid": m.messaging_service_sid,
        "num_media": m.media_urls.len().to_string(),
        "num_segments": segments.to_string(),
        "price": null,
        "price_unit": "USD",
        "sid": sid,
        "status": m.status,
        "subresource_uris": {"media": format!("/2010-04-01/Accounts/{account}/Messages/{sid}/Media.json")},
        "to": m.to,
        "uri": format!("/2010-04-01/Accounts/{account}/Messages/{sid}.json"),
    })
}

fn twilio_list(account: &str, query: &str, dir: &PathBuf) -> Resp {
    let q = parse_form(query.as_bytes());
    let size: usize = q
        .get("pagesize")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50)
        .clamp(1, 1000);
    let to = q.get("to");
    let from = q.get("from");
    let msgs: Vec<Value> = sms::load_all(dir)
        .iter()
        .filter(|m| m.provider == "twilio")
        .filter(|m| to.is_none_or(|t| m.to == t))
        .filter(|m| from.is_none_or(|f| m.from == f))
        .take(size)
        .map(|m| twilio_resource(m, account))
        .collect();
    json_resp(
        StatusCode::OK,
        &json!({
            "end": msgs.len().saturating_sub(1),
            "first_page_uri": format!("/2010-04-01/Accounts/{account}/Messages.json?PageSize={size}&Page=0"),
            "next_page_uri": null,
            "page": 0,
            "page_size": size,
            "previous_page_uri": null,
            "start": 0,
            "uri": format!("/2010-04-01/Accounts/{account}/Messages.json?PageSize={size}&Page=0"),
            "messages": msgs,
        }),
    )
}

// ------------------------------------------------------------------- helpers

fn store(dir: &PathBuf, m: &SmsMessage) -> Result<()> {
    std::fs::create_dir_all(dir).ok();
    let path = dir.join(format!("{}.json", m.id));
    let tmp = dir.join(format!(".{}.tmp", m.id));
    std::fs::write(&tmp, serde_json::to_vec_pretty(m)?)?;
    std::fs::rename(&tmp, &path)?;
    sms::rotate(dir, MAX_MESSAGES);
    Ok(())
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// An account sid from the URL path, reduced to something safe to echo.
fn clean_sid(s: &str) -> String {
    let c: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(40)
        .collect();
    if c.is_empty() {
        "AC00000000000000000000000000000000".into()
    } else {
        c
    }
}

fn rand_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    let _ = getrandom::getrandom(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn uuid_like() -> String {
    let h = rand_hex(16);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

fn json_resp(status: StatusCode, v: &Value) -> Resp {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(v).unwrap_or_default(),
        )))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_decoding_handles_plus_percent_and_repeats() {
        let f = parse_form(b"To=%2B15551234&Body=hi+there%21&MediaUrl=a&MediaUrl=b");
        assert_eq!(f.get("to"), Some("+15551234"));
        assert_eq!(f.get("body"), Some("hi there!"));
        assert_eq!(f.all("mediaurl"), vec!["a", "b"]);
    }

    #[test]
    fn json_numbers_and_nested_numbers_are_read() {
        let f = parse_json(br#"{"to":15551234,"text":"x","from":{"type":"sms","number":"AB"}}"#)
            .unwrap();
        assert_eq!(f.get("to"), Some("15551234"));
        assert_eq!(f.get("from"), Some("AB"));
    }

    #[test]
    fn account_sid_is_sanitised() {
        assert_eq!(clean_sid("AC1<script>"), "AC1script");
        assert!(clean_sid("///").starts_with("AC"));
    }

    #[test]
    fn twilio_statuses() {
        assert_eq!(twilio_status(21211), 400);
        assert_eq!(twilio_status(20429), 429);
        assert_eq!(twilio_status(503), 503);
    }
}
