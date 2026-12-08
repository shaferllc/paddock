//! In-app guided walkthrough: allow-listed demo actions, automatic checks against the daemon's
//! JSON feeds, and the saved results file.
//!
//! Nothing here runs a command the UI names. `walkthrough_action` takes an id from the fixed
//! [`Action`] list (plus a site name for `hit_demo_site` that must match `^demo-[a-z]+$` and be a
//! registered site). Everything talks to loopback; the only processes spawned are the `paddock`
//! binary with fixed subcommands, `curl` with a validated demo URL, and the fixed demo programs
//! (`go run`, `cargo run`, `sqlite3`). Setup never installs anything, never turns remote ingest on,
//! never trusts a project and never contacts a real site.
//!
//! A missing optional toolchain or service is not a failure: return `Err(skip(..))` and the UI
//! shows "skipped" with the reason.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use crate::{read_token, run_raw, DUMPS_ADDR};

const WEBHOOKS_ADDR: &str = "127.0.0.1:9913";
const MOCK_ADDR: &str = "127.0.0.1:80";
const DEMO_SITE: &str = "demo-flags";
const FLAG: &str = "NEW_CHECKOUT";
const MAX_RESULTS_BYTES: usize = 256 * 1024;

/* ---- tiny loopback HTTP client ------------------------------------------------------------ */

struct Resp {
    status: u16,
    body: String,
}

/// De-chunk a `Transfer-Encoding: chunked` body; a malformed one is returned as-is.
fn dechunk(body: &str) -> String {
    let (mut out, mut rest) = (String::new(), body);
    loop {
        let Some((size, tail)) = rest.split_once("\r\n") else { return body.to_string() };
        let Ok(n) = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16) else { return body.to_string() };
        if n == 0 {
            return out;
        }
        let (Some(chunk), Some(next)) = (tail.get(..n), tail.get(n..).and_then(|t| t.strip_prefix("\r\n"))) else { return body.to_string() };
        out.push_str(chunk);
        rest = next;
    }
}

fn parse_response(raw: &str) -> Result<Resp, String> {
    let (head, body) = raw.split_once("\r\n\r\n").ok_or("the daemon sent no HTTP response")?;
    let status = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).and_then(|s| s.parse().ok()).ok_or("unreadable HTTP status")?;
    let chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
    Ok(Resp { status, body: if chunked { dechunk(body) } else { body.to_string() } })
}

/// One request, `Connection: close`, answer read to EOF (or `timeout` for streams that never end).
fn http(addr: &str, host: &str, method: &str, path: &str, token: bool, body: Option<&Value>, timeout: Duration) -> Result<Resp, String> {
    let sock = addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(800)).map_err(|_| format!("nothing is listening on {addr}"))?;
    s.set_read_timeout(Some(timeout)).ok();
    s.set_write_timeout(Some(Duration::from_secs(2))).ok();
    let payload = body.map(Value::to_string).unwrap_or_default();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if token {
        if let Some(t) = read_token().map(|t| t.trim().to_string()).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit())) {
            req.push_str(&format!("x-paddock-tinker: {t}\r\n"));
        }
    }
    if body.is_some() {
        req.push_str(&format!("content-type: application/json\r\ncontent-length: {}\r\n", payload.len()));
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).and_then(|_| s.write_all(payload.as_bytes())).map_err(|e| e.to_string())?;
    let (mut buf, mut chunk) = (Vec::new(), [0u8; 16384]);
    while buf.len() < 8 * 1024 * 1024 {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    parse_response(&String::from_utf8_lossy(&buf))
}

fn daemon_get(path: &str) -> Result<Value, String> {
    let r = http(DUMPS_ADDR, DUMPS_ADDR, "GET", path, true, None, Duration::from_secs(20))?;
    if r.status != 200 {
        return Err(format!("{path} answered {}", r.status));
    }
    serde_json::from_str(&r.body).map_err(|_| format!("{path} didn't return JSON"))
}

fn daemon_post(path: &str, body: &Value, secs: u64) -> Result<Value, String> {
    let r = http(DUMPS_ADDR, DUMPS_ADDR, "POST", path, true, Some(body), Duration::from_secs(secs))?;
    serde_json::from_str(&r.body).map_err(|_| format!("{path} answered {}", r.status))
}

/// Raw JSON lines seen on the dump stream for a short window (queries, dumps, measures all ride it).
fn stream_events() -> Result<Vec<Value>, String> {
    let r = http(DUMPS_ADDR, DUMPS_ADDR, "GET", "/dumps/stream", false, None, Duration::from_millis(700));
    // The stream never ends, so the read times out; `http` then returns whatever arrived.
    let body = r?.body;
    Ok(body.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).filter(Value::is_object).collect())
}

/* ---- ids, validation ---------------------------------------------------------------------- */

/// `^demo-[a-z]+$`
pub fn valid_demo_name(n: &str) -> bool {
    n.strip_prefix("demo-").is_some_and(|r| !r.is_empty() && r.len() <= 40 && r.bytes().all(|b| b.is_ascii_lowercase()))
}

/// The only URL a demo hit can request.
pub fn demo_url(name: &str) -> Result<String, String> {
    if valid_demo_name(name) { Ok(format!("https://{name}.test/")) } else { Err(format!("`{name}` isn't a demo site name (demo-<letters>)")) }
}

fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis())
}

fn hex(n: usize, salt: u64) -> String {
    let mut x = (now_ms() as u64) ^ salt.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    let mut out = String::new();
    while out.len() < n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push_str(&format!("{x:016x}"));
    }
    out.truncate(n);
    out
}

/// The fixed list of things the walkthrough may do. Anything else is refused.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    IngestSample,
    SeedTimeline,
    SeedPulse,
    SeedTraces,
    SeedDatabase,
    SeedLighthouse,
    HitDemoSite,
    WebhookSample,
    WebhookTrigger,
    MockSample,
    LinkDemos,
    FlagsOn,
    FlagsOff,
    SnapshotCreate,
    RequestsCapture,
    LoadtestRun,
    SeedGo,
    SeedRust,
    DebuggerOn,
    SeedEnvs,
    DebuggerProbe,
    SeedErrorpage,
    SeedSqlite,
    SeedOrg,
}

pub const ACTIONS: &[(&str, Action)] = &[
    ("ingest_sample", Action::IngestSample),
    ("seed_timeline", Action::SeedTimeline),
    ("seed_pulse", Action::SeedPulse),
    ("seed_traces", Action::SeedTraces),
    ("seed_database", Action::SeedDatabase),
    ("seed_lighthouse", Action::SeedLighthouse),
    ("hit_demo_site", Action::HitDemoSite),
    ("webhook_sample", Action::WebhookSample),
    ("webhook_trigger", Action::WebhookTrigger),
    ("mock_sample", Action::MockSample),
    ("link_demos", Action::LinkDemos),
    ("flags_on", Action::FlagsOn),
    ("flags_off", Action::FlagsOff),
    ("snapshot_create", Action::SnapshotCreate),
    ("requests_capture", Action::RequestsCapture),
    ("loadtest_run", Action::LoadtestRun),
    ("seed_go", Action::SeedGo),
    ("seed_rust", Action::SeedRust),
    ("debugger_on", Action::DebuggerOn),
    ("seed_envs", Action::SeedEnvs),
    ("debugger_probe", Action::DebuggerProbe),
    ("seed_errorpage", Action::SeedErrorpage),
    ("seed_sqlite", Action::SeedSqlite),
    ("seed_org", Action::SeedOrg),
];

impl Action {
    pub fn parse(id: &str) -> Option<Action> {
        ACTIONS.iter().find(|a| a.0 == id).map(|a| a.1)
    }
}

/* ---- actions ------------------------------------------------------------------------------ */

type Out = Result<String, String>;

const SKIP: &str = "SKIP: ";

fn skip(why: impl std::fmt::Display) -> String {
    format!("{SKIP}{why}")
}

/// `paddock <fixed args>`, stdout as text.
fn paddock(args: &[&str]) -> Result<String, String> {
    run_raw(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>()).map(|o| String::from_utf8_lossy(&o).into_owned())
}

fn paddock_value(args: &[&str]) -> Result<Value, String> {
    serde_json::from_str(&paddock(args)?).map_err(|_| format!("`paddock {}` didn't return JSON", args.join(" ")))
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

fn post_ingest(v: Value) -> Result<(), String> {
    let r = http(DUMPS_ADDR, DUMPS_ADDR, "POST", "/", false, Some(&v), Duration::from_secs(10))?;
    if r.status >= 300 { Err(format!("the daemon refused an event ({})", r.status)) } else { Ok(()) }
}

fn ingest_sample() -> Out {
    let r = format!("demo-{}", now_ms() / 1000);
    for i in 1..=12 {
        post_ingest(json!({"type":"query","site":"demo-queries","request":r,"sql":"select * from users where id = ?","bindings":[i],"time_ms":2.0 + i as f64 / 10.0}))?;
    }
    post_ingest(json!({"type":"query","site":"demo-queries","request":r,"sql":"select * from orders where note like ?","bindings":["it's 50% off\\"],"time_ms":740}))?;
    post_ingest(json!({"type":"request","site":"demo-queries","request":r,"method":"GET","url":"/orders","status":200,"time_ms":812}))?;
    post_ingest(json!({"type":"dump","site":"demo-tinker","label":"order","color":"green","value":{"id":42,"items":[{"sku":"a1","qty":2}],"paid":true}}))?;
    post_ingest(json!({"type":"dump","site":"demo-tinker","label":"before save","color":"red","value":["x","y"]}))?;
    post_ingest(json!({"type":"dump","site":"demo-tinker","screen":"checkout","label":"cart","color":"blue","value":{"total":19.5}}))?;
    post_ingest(json!({"type":"measure","site":"demo-tinker","request":"r1","name":"import","action":"start","time_ms":1000,"memory":1000000}))?;
    post_ingest(json!({"type":"measure","site":"demo-tinker","request":"r1","name":"import","action":"stop","time_ms":1250,"memory":3000000}))?;
    Ok("Sent 13 queries (12 duplicates and 1 slow), 3 dumps, 1 timer and 1 request.".into())
}

fn seed_timeline() -> Out {
    let (r, s) = (format!("tl-{}", now_ms() / 1000), "timeline-demo");
    let t0 = now_ms();
    post_ingest(json!({"type":"measure","site":s,"request":r,"name":"load orders","action":"start"}))?;
    for i in 1..=12 {
        post_ingest(json!({"type":"query","site":s,"request":r,"sql":"select * from users where id = ?","bindings":[i],"time_ms":4}))?;
        std::thread::sleep(Duration::from_millis(30));
    }
    post_ingest(json!({"type":"dump","site":s,"request":r,"label":"order","color":"green","value":{"id":42,"api_key":"sk_live_should_be_masked"}}))?;
    post_ingest(json!({"type":"query","site":s,"request":r,"sql":"select * from orders where note like ?","bindings":["%rush%"],"time_ms":180}))?;
    std::thread::sleep(Duration::from_millis(200));
    post_ingest(json!({"type":"job","site":s,"request":r,"name":"App\\Jobs\\SendReceipt","status":"queued"}))?;
    post_ingest(json!({"type":"measure","site":s,"request":r,"name":"load orders","action":"stop"}))?;
    let took = now_ms() - t0 + 20;
    post_ingest(json!({"type":"request","site":s,"request":r,"method":"GET","url":format!("https://{s}.test/orders?page=2&token=hunter2"),"status":200,"time_ms":took as u64}))?;
    post_ingest(json!({"type":"request","site":s,"request":format!("{r}-b"),"method":"GET","url":"/health","status":204,"time_ms":6}))?;
    Ok(format!("Seeded one request on {s}: 13 queries (11 duplicates), a dump, a job and a timer ({took} ms)."))
}

fn seed_pulse() -> Out {
    let req = |site: &str, url: String, status: u16, ms: f64| post_ingest(json!({"type":"request","site":site,"method":"GET","url":url,"status":status,"time_ms":ms}));
    for i in 1..=40 { req("demo-pulse", "/".into(), 200, (8 + i % 7) as f64 + 0.5)?; }
    for i in 1..=12 { req("demo-pulse", format!("/reports?page={i}"), 200, (600 + i * 40) as f64)?; }
    for i in 1..=6 { req("demo-pulse", format!("/missing/{i}"), 404, 3.2)?; }
    for i in 1..=3 { req("demo-pulse", "/checkout".into(), 500, (900 + i * 100) as f64)?; }
    for i in 1..=15 { req("demo-blog", format!("/posts/{i}"), 200, (20 + i) as f64)?; }
    for i in 1..=10 { post_ingest(json!({"type":"query","site":"demo-pulse","sql":format!("select * from reports where owner_id = {i}"),"time_ms":90 + i}))?; }
    Ok("Sent 76 requests (one slow report route, some 404s and 500s) and 10 slow queries for demo-pulse.".into())
}

/// One dump per environment, written the way a real app might (`Staging`, `prod`, nothing at all):
/// the daemon normalises them, and the viewers filter on the result.
fn seed_envs() -> Out {
    for (env, color) in [(None, "blue"), (Some("Staging"), "orange"), (Some("prod"), "red")] {
        let mut v = json!({"type":"dump","site":"demo-envs","label":"env demo","color":color,"value":{"from":env.unwrap_or("(no environment)")}});
        if let Some(e) = env {
            v["environment"] = json!(e);
        }
        post_ingest(v)?;
    }
    Ok("Sent three \"env demo\" dumps: one untagged (local), one Staging, one prod.".into())
}

fn seed_traces() -> Out {
    let addr = format!("127.0.0.1:{}", std::env::var("PADDOCK_TRACES_PORT").ok().and_then(|p| p.parse::<u16>().ok()).unwrap_or(4318));
    let post = |path: &str, body: String, ct: &str| -> Result<(), String> {
        let sock = addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
        let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(800)).map_err(|_| format!("the traces receiver isn't listening on {addr}"))?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok();
        s.write_all(format!("POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\ncontent-type: {ct}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).map_err(|e| e.to_string())?;
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        if out.starts_with("HTTP/1.1 2") { Ok(()) } else { Err(format!("the traces receiver answered `{}`", out.lines().next().unwrap_or("nothing"))) }
    };
    let now_ns = now_ms() * 1_000_000;
    let (tr, a, b, c, d) = (hex(32, 1), hex(16, 2), hex(16, 3), hex(16, 4), hex(16, 5));
    let span = |svc: &str, id: &str, parent: &str, name: &str, off: u128, dur: u128, code: u8| json!({
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":svc}}]},
        "scopeSpans":[{"spans":[{"traceId":tr,"spanId":id,"parentSpanId":parent,"name":name,"kind":2,
            "startTimeUnixNano":(now_ns + off * 1_000_000).to_string(),"endTimeUnixNano":(now_ns + (off + dur) * 1_000_000).to_string(),
            "attributes":[{"key":"http.method","value":{"stringValue":"POST"}}],
            "status":{"code":code,"message":if code == 2 { "card declined" } else { "" }}}]}]});
    let body = json!({"resourceSpans":[span("web",&a,"","POST /checkout",0,320,1),span("api",&b,&a,"orders.create",20,270,1),span("payments",&c,&b,"stripe.charge",90,150,2),span("api",&d,&b,"db insert order",250,30,1)]});
    post("/v1/traces", body.to_string(), "application/json")?;
    let (ev, tx, tt, ts) = (hex(32, 6), hex(32, 7), hex(32, 8), now_ms() / 1000);
    let err = json!({"event_id":ev,"level":"error","platform":"php","environment":"local","release":"shop@1.4.0","server_name":"demo","transaction":"POST /checkout","timestamp":ts as f64 + 0.5,
        "tags":{"user_plan":"pro","php":"8.3"},
        "exception":{"values":[{"type":"Stripe\\Exception\\CardException","value":"Your card was declined.","stacktrace":{"frames":[
            {"filename":"vendor/stripe/stripe-php/lib/ApiRequestor.php","lineno":202,"function":"_interpretResponse","in_app":false},
            {"filename":"app/Services/Billing.php","lineno":58,"function":"App\\Services\\Billing::charge","in_app":true},
            {"filename":"app/Http/Controllers/CheckoutController.php","lineno":31,"function":"store","in_app":true}]}}]},
        "breadcrumbs":{"values":[{"timestamp":ts as f64 + 0.1,"category":"http","message":"GET /cart","level":"info"}]}}).to_string();
    let txn = json!({"type":"transaction","event_id":tx,"transaction":"POST /checkout","server_name":"demo","start_timestamp":ts as f64,"timestamp":ts as f64 + 0.32,
        "contexts":{"trace":{"trace_id":tt,"span_id":hex(16, 9),"op":"http.server","status":"internal_error"}},
        "spans":[{"span_id":hex(16, 10),"op":"db.query","description":"select * from carts","start_timestamp":ts as f64 + 0.01,"timestamp":ts as f64 + 0.05,"status":"ok"}]}).to_string();
    let env = format!("{{\"event_id\":\"{ev}\",\"sent_at\":\"2026-01-01T00:00:00Z\"}}\n{{\"type\":\"event\",\"length\":{}}}\n{err}\n{{\"type\":\"transaction\",\"length\":{}}}\n{txn}\n", err.len(), txn.len());
    post("/api/1/envelope/", env, "application/x-sentry-envelope")?;
    Ok("Sent a three-service trace (payments fails), a Sentry error with a stack, and a transaction.".into())
}

fn seed_database() -> Out {
    let svcs: Value = serde_json::from_slice(&run_raw(&["service".into(), "list".into(), "--json".into()])?).map_err(|e| e.to_string())?;
    let svc = svcs.as_array().into_iter().flatten().find(|s| s["running"] == true && matches!(s["engine"].as_str(), Some("postgres" | "mysql" | "mariadb")))
        .ok_or_else(|| skip("no running Postgres, MySQL or MariaDB service. Start one under Services first."))?;
    let (name, engine, port) = (svc["name"].as_str().unwrap_or(""), svc["engine"].as_str().unwrap_or(""), svc["port"].to_string());
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.') {
        return Err("The database service has an unexpected name.".into());
    }
    let s = |a: &[&str]| run_raw(&a.iter().map(|x| x.to_string()).collect::<Vec<_>>());
    let _ = s(&["db", "drop", "paddock_demo", "--engine", engine, "--port", &port]);
    s(&["db", "create", "paddock_demo", "--engine", engine, "--port", &port])?;
    let w = |sql: &str| s(&["db", "--write", "browse", name, "paddock_demo", "query", sql]).map(|_| ());
    let id = if engine == "postgres" { "SERIAL PRIMARY KEY" } else { "INT AUTO_INCREMENT PRIMARY KEY" };
    w(&format!("CREATE TABLE users(id {id}, name VARCHAR(60), email VARCHAR(80), password VARCHAR(80), bio TEXT)"))?;
    w(&format!("INSERT INTO users(name,email,password,bio) VALUES ('Ada','ada@example.test','hunter2-not-real','{}'),('Grace','grace@example.test','s3cret-not-real','hi'),('Linus','linus@example.test','pw-not-real',NULL)", "long bio ".repeat(120)))?;
    w("CREATE TABLE orders(id INT PRIMARY KEY, user_id INT, total INT, note VARCHAR(40))")?;
    w("CREATE INDEX orders_user ON orders(user_id)")?;
    let vals: Vec<String> = (1..=120).map(|i| format!("({i},{},{},'order {i}')", i % 3 + 1, i * 7 % 500)).collect();
    w(&format!("INSERT INTO orders VALUES {}", vals.join(",")))?;
    if engine == "postgres" { w("ANALYZE")?; }
    Ok(format!("Created database paddock_demo on {name} ({engine} :{port}) with users (3 rows) and orders (120 rows)."))
}

fn seed_lighthouse() -> Out {
    let v = daemon_post("/lighthouse/run", &json!({"site":"demo-static","path":"/"}), 70)?;
    if v["ok"] != true {
        return Err(format!("The audit failed: {}", v["error"].as_str().unwrap_or("unknown error")));
    }
    Ok(format!("Audited demo-static: score {}, {} findings. Run it again for a diff.", v["run"]["score"], v["run"]["findings"].as_array().map_or(0, Vec::len)))
}

/// Names of the sites the daemon is serving.
fn registry_sites() -> Result<Vec<String>, String> {
    let v: Value = serde_json::from_slice(&run_raw(&["sites".into(), "--json".into()])?).map_err(|e| e.to_string())?;
    Ok(v.as_array().into_iter().flatten().filter_map(|s| s["name"].as_str().map(String::from)).collect())
}

/// GET a demo site through the local proxy. `curl` because TLS isn't in this binary; the URL is
/// rebuilt from a validated name, and `--resolve` pins it to loopback.
fn fetch_site(name: &str) -> Result<(u16, String), String> {
    fetch_with(name, &[])
}

fn fetch_with(name: &str, extra: &[&str]) -> Result<(u16, String), String> {
    let url = demo_url(name)?;
    let out = Command::new("curl")
        .args(["-sk", "-m", "10", "--resolve", &format!("{name}.test:443:127.0.0.1"), "-w", "\n%{http_code}"])
        .args(extra)
        .arg(&url)
        .output()
        .map_err(|e| format!("curl isn't available: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", "0"));
    let code: u16 = code.trim().parse().unwrap_or(0);
    if code == 0 {
        return Err(format!("{name}.test didn't answer. Is Paddock's proxy running and the site linked? (Run \"Link demo sites\" first.)"));
    }
    Ok((code, body.to_string()))
}

fn hit_demo_site(arg: Option<&str>) -> Out {
    let name = arg.ok_or("hit_demo_site needs a site name")?;
    demo_url(name)?;
    if !registry_sites()?.iter().any(|s| s == name) {
        return Err(format!("{name} isn't a linked site. Run \"Link demo sites\" first."));
    }
    let (code, _) = fetch_site(name)?;
    Ok(format!("GET https://{name}.test/ answered {code}."))
}

fn webhook_sample() -> Out {
    let send = |path: &str, extra: &str, body: &str| -> Result<(), String> {
        let sock = WEBHOOKS_ADDR.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
        let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(800)).map_err(|_| format!("the webhook receiver isn't listening on {WEBHOOKS_ADDR}"))?;
        s.set_read_timeout(Some(Duration::from_secs(5))).ok();
        s.write_all(format!("POST {path} HTTP/1.1\r\nHost: {WEBHOOKS_ADDR}\r\nConnection: close\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\n\r\n{body}", body.len()).as_bytes()).map_err(|e| e.to_string())?;
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        if out.starts_with("HTTP/1.1 2") { Ok(()) } else { Err(format!("the webhook receiver answered `{}`", out.lines().next().unwrap_or("nothing"))) }
    };
    send("/h/github", "X-GitHub-Event: push\r\n", r#"{"ref":"refs/heads/main","repository":{"name":"demo"}}"#)?;
    send("/h/stripe", "", r#"{"type":"payment_intent.succeeded","data":{"object":{"amount":4200}}}"#)?;
    Ok("Captured one GitHub push and one Stripe payment_intent.succeeded.".into())
}

fn webhook_trigger() -> Out {
    let v = daemon_post("/webhooks/trigger", &json!({"provider":"stripe","event":"payment_intent.succeeded","site":"demo-webhooks","path":"/webhook"}), 15)?;
    if v["ok"] == false {
        return Err(v["error"].as_str().unwrap_or("the trigger failed").to_string());
    }
    Ok(format!("Sent a Stripe test event to demo-webhooks ({}).", v["status"].as_u64().map_or("no status".into(), |s| format!("it answered {s}"))))
}

fn mock_sample() -> Out {
    let sock = MOCK_ADDR.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("bad address")?;
    let mut s = TcpStream::connect_timeout(&sock, Duration::from_millis(800)).map_err(|_| "Paddock's proxy isn't listening on port 80.".to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    s.write_all(b"GET /v1/charges/ch_1 HTTP/1.1\r\nHost: stripe.mock.test\r\nConnection: close\r\n\r\n").map_err(|e| e.to_string())?;
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let code = out.lines().next().unwrap_or("nothing");
    if !daemon_get("/mocks.json").is_ok_and(|m| arr(&m).iter().any(|m| m["name"] == "stripe")) {
        return Err(skip("no stripe mock is added (`paddock mock add stripe`)."));
    }
    if out.starts_with("HTTP/1.1 2") { Ok("Called stripe.mock.test/v1/charges/ch_1; the mock answered.".into()) } else { Err(format!("stripe.mock.test answered `{code}`. Is the stripe mock added?")) }
}

fn demos_dir() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or("HOME isn't set")?;
    Ok(home.join("Projects/Apps/paddock-demos"))
}

/// Directories to link: direct, non-symlink children named `demo-*` of the demos folder.
pub fn demo_dirs(root: &std::path::Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root).into_iter().flatten().flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name().to_str().is_some_and(|n| n.starts_with("demo-") && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')))
        .map(|e| e.path()).collect();
    v.sort();
    v
}

fn link_demos() -> Out {
    let root = demos_dir()?;
    let dirs = demo_dirs(&root);
    if dirs.is_empty() {
        return Err(format!("No demo-* folders under {}.", root.display()));
    }
    let (mut ok, mut failed) = (0, vec![]);
    for d in &dirs {
        match run_raw(&["link".into(), d.display().to_string()]) {
            Ok(_) => ok += 1,
            Err(e) => failed.push(format!("{}: {}", d.file_name().and_then(|n| n.to_str()).unwrap_or("?"), e.lines().next().unwrap_or(""))),
        }
    }
    if failed.is_empty() { Ok(format!("Linked {ok} demo sites.")) } else { Err(format!("Linked {ok} of {}. Failed: {}", dirs.len(), failed.join("; "))) }
}

/// Step debugging on for the demo site, and the daemon's Xdebug listener started (loopback only).
fn debugger_on() -> Out {
    run_raw(&["xdebug", "on", "demo-xdebug"].map(String::from))?;
    run_raw(&["debug", "on"].map(String::from))?;
    Ok("Listening for Xdebug. Now load https://demo-xdebug.test/ in a browser; the request pauses until you step. Turn the listener off with `paddock debug off`.".into())
}

/// The automatic half of the debugger step: listen, make one request to demo-xdebug, wait for Xdebug
/// to connect, detach (so nothing stays paused), and give the port back.
fn debugger_probe() -> Out {
    if daemon_get("/debugger.json")?["listening"] == true {
        return Err(skip("the debugger is already listening, so nothing was touched. Load https://demo-xdebug.test/ yourself."));
    }
    if !registry_sites()?.iter().any(|s| s == "demo-xdebug") {
        return Err(skip("demo-xdebug isn't linked."));
    }
    paddock(&["xdebug", "on", "demo-xdebug"]).map_err(|e| skip(format!("Xdebug couldn't be turned on: {}", first_line(&e))))?;
    paddock(&["debug", "on"]).map_err(|e| skip(format!("the debugger couldn't listen: {}", first_line(&e))))?;
    let sessions = |v: &Value| arr(&v["events"]).iter().filter(|e| e["m"].as_str().is_some_and(|m| m.starts_with("session from"))).count();
    let before = daemon_get("/debugger.json").map_or(0, |v| sessions(&v));
    let mut seen = false;
    // php-fpm restarts after `xdebug on`, so the first request may beat it.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(1500));
        let req = std::thread::spawn(|| fetch_site("demo-xdebug"));
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(200));
            seen = daemon_get("/debugger.json").is_ok_and(|v| sessions(&v) > before);
            if seen || req.is_finished() {
                break;
            }
        }
        if seen {
            // Detach, not stop: whatever request connected runs to its end.
            let _ = daemon_post("/debugger/action", &json!({"cmd":"detach"}), 15);
        }
        let _ = req.join();
        if seen {
            break;
        }
    }
    let _ = paddock(&["debug", "off"]);
    if seen {
        Ok("Xdebug connected from demo-xdebug; detached and turned the listener off again.".into())
    } else {
        Err(skip("no Xdebug connection from demo-xdebug (is Xdebug installed for its PHP? see `paddock xdebug`)."))
    }
}

/// Create a demo folder's file only when it's missing, then link the folder.
fn demo_fixture(site: &str, file: &str, content: &[u8]) -> Result<PathBuf, String> {
    let dir = demos_dir()?.join(site);
    let path = dir.join(file);
    if !path.exists() {
        std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, content)).map_err(|e| e.to_string())?;
    }
    paddock(&["link", &dir.display().to_string()])?;
    Ok(dir)
}

fn seed_errorpage() -> Out {
    demo_fixture("demo-errorpage", "index.php", b"<?php\n// A failure with nothing to show: Paddock's error page takes over.\nhttp_response_code(500);\n")?;
    Ok("demo-errorpage answers 500 with an empty body. Open http://demo-errorpage.test/ in a browser.".into())
}

fn seed_sqlite() -> Out {
    let bin = find_program("sqlite3").ok_or_else(|| skip("sqlite3 isn't installed."))?;
    let dir = demo_fixture("demo-sqlite", "index.php", b"<?php echo 'demo-sqlite';\n")?;
    let db = dir.join("database");
    std::fs::create_dir_all(&db).map_err(|e| e.to_string())?;
    let out = Command::new(bin)
        .arg(db.join("database.sqlite"))
        .arg("CREATE TABLE IF NOT EXISTS users(id INTEGER PRIMARY KEY, name TEXT); INSERT OR REPLACE INTO users VALUES (1,'Ada'),(2,'Grace');")
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok("Made demo-sqlite with database/database.sqlite (users, 2 rows).".into())
}

/// A project, a group and a link, on demo sites only. No production, staging or health link: those get contacted.
fn seed_org() -> Out {
    paddock(&["project", "add", "paddock-demos", "demo-static", "demo-flags"])?;
    paddock(&["group", "add", "walkthrough", "demo-static"])?;
    paddock(&["links", "set", "demo-static", "repo", "https://demo-static.test/repo"])?;
    Ok("Put demo-static and demo-flags in project paddock-demos; demo-static is in group walkthrough with a repo link.".into())
}

fn flags(on: bool) -> Out {
    run_raw(&["flags".into(), if on { "on" } else { "off" }.into(), FLAG.into(), DEMO_SITE.into()])?;
    Ok(format!("{FLAG} is now {} for {DEMO_SITE}. Reload https://{DEMO_SITE}.test/.", if on { "on" } else { "off" }))
}

fn has_mysql() -> bool {
    paddock_value(&["service", "list", "--json"]).is_ok_and(|v| arr(&v).iter().any(|s| s["running"] == true && matches!(s["engine"].as_str(), Some("mysql" | "mariadb"))))
}

fn snapshot_create() -> Out {
    let args: Vec<String> = ["snapshot", "create", "demo-branchdb"].map(String::from).to_vec();
    if let Err(e) = run_raw(&args) {
        // demo-branchdb points at MySQL database paddock_demo; make it if it's missing, then retry once.
        if !e.contains("Unknown database") { return Err(if has_mysql() { e } else { skip(format!("no running MySQL service ({})", first_line(&e))) }); }
        run_raw(&["db", "create", "paddock_demo", "--engine", "mysql", "--port", "3306"].map(String::from))
            .map_err(|e| skip(format!("demo-branchdb needs a MySQL database named paddock_demo and creating it failed: {}", first_line(&e))))?;
        run_raw(&args)?;
    }
    Ok("Created a snapshot of demo-branchdb.".into())
}

fn requests_capture() -> Out {
    run_raw(&["requests", "on", "demo-queries"].map(String::from))?;
    for _ in 0..3 { fetch_site("demo-queries")?; }
    Ok("Capture is on for demo-queries and 3 requests were sent. Open Requests.".into())
}

fn loadtest_run() -> Out {
    let out = run_raw(&["loadtest", "demo-performance", "/", "--duration", "5", "--concurrency", "4"].map(String::from))?;
    let t = String::from_utf8_lossy(&out);
    Ok(format!("Load test finished. {}", t.lines().find(|l| l.contains("rps") || l.contains("requests")).unwrap_or("").trim()))
}

/// A GUI app doesn't inherit the shell PATH: look where toolchains usually live too.
fn tool_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()) {
        v.push(home.join(".cargo/bin"));
    }
    v.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/go/bin", "/usr/bin"].map(PathBuf::from));
    v.retain(|p| p.is_absolute());
    v
}

fn find_program(name: &str) -> Option<PathBuf> {
    tool_dirs().into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// Run a demo program in its fixed folder under the demos directory with a fixed command (no user input reaches argv).
fn run_demo(dir: &str, prog: &str, args: &[&str], what: &str) -> Out {
    let cwd = demos_dir()?.join(dir);
    if !cwd.is_dir() {
        return Err(format!("{} isn't there. Run \"Link demo sites\" / see docs/clients.md.", cwd.display()));
    }
    let bin = find_program(prog).ok_or_else(|| skip(format!("`{prog}` isn't installed.")))?;
    let mut child = std::process::Command::new(bin).args(args).current_dir(&cwd)
        .env("PATH", std::env::join_paths(tool_dirs()).map_err(|e| e.to_string())?)
        // Building a demo must never fetch a whole toolchain.
        .env("GOTOOLCHAIN", "local").env("RUSTUP_AUTO_INSTALL", "0")
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().map_err(|e| format!("couldn't start `{prog}` ({e}). Is it installed?"))?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(st) => {
                let out = child.wait_with_output().map_err(|e| e.to_string())?;
                if st.success() {
                    return Ok(format!("{what} {}", String::from_utf8_lossy(&out.stdout).trim()));
                }
                let err = String::from_utf8_lossy(&out.stderr);
                let last = err.lines().last().unwrap_or("failed").to_string();
                let too_old = ["requires go >=", "toolchain not available", "is not installed", "requires rustc"].iter().any(|m| err.contains(m));
                return Err(if too_old { skip(format!("the installed toolchain can't build this demo: {last}")) } else { last });
            }
            None if start.elapsed() > Duration::from_secs(420) => { let _ = child.kill(); return Err(format!("`{prog}` took over 7 minutes (the first build downloads crates); try again.")); }
            None => std::thread::sleep(Duration::from_millis(300)),
        }
    }
}

pub fn run_action(a: Action, arg: Option<&str>) -> Value {
    let r = match a {
        Action::IngestSample => ingest_sample(),
        Action::SeedTimeline => seed_timeline(),
        Action::SeedPulse => seed_pulse(),
        Action::SeedTraces => seed_traces(),
        Action::SeedDatabase => seed_database(),
        Action::SeedLighthouse => seed_lighthouse(),
        Action::HitDemoSite => hit_demo_site(arg),
        Action::WebhookSample => webhook_sample(),
        Action::WebhookTrigger => webhook_trigger(),
        Action::MockSample => mock_sample(),
        Action::LinkDemos => link_demos(),
        Action::DebuggerOn => debugger_on(),
        Action::FlagsOn => flags(true),
        Action::FlagsOff => flags(false),
        Action::SnapshotCreate => snapshot_create(),
        Action::RequestsCapture => requests_capture(),
        Action::LoadtestRun => loadtest_run(),
        Action::SeedGo => run_demo("demo-go", "go", &["run", "."], "Go demo:"),
        Action::SeedEnvs => seed_envs(),
        Action::SeedRust => run_demo("demo-rust", "cargo", &["run", "-q"], "Rust demo:"),
        Action::DebuggerProbe => debugger_probe(),
        Action::SeedErrorpage => seed_errorpage(),
        Action::SeedSqlite => seed_sqlite(),
        Action::SeedOrg => seed_org(),
    };
    match r {
        Ok(message) => json!({"ok": true, "message": message}),
        Err(e) => match e.strip_prefix(SKIP) {
            Some(why) => json!({"ok": false, "skipped": true, "message": why}),
            None => json!({"ok": false, "message": e}),
        },
    }
}

#[tauri::command]
pub async fn walkthrough_action(id: String, arg: Option<String>) -> Value {
    let Some(a) = Action::parse(&id) else { return json!({"ok": false, "message": format!("Unknown walkthrough action `{id}`.")}) };
    tauri::async_runtime::spawn_blocking(move || run_action(a, arg.as_deref()))
        .await
        .unwrap_or_else(|e| json!({"ok": false, "message": e.to_string()}))
}

/* ---- checks ------------------------------------------------------------------------------- */

/// `pass` plus a sentence a person can use: what was expected, what was seen.
#[derive(Debug, PartialEq)]
pub struct Chk {
    pub pass: bool,
    pub expected: &'static str,
    pub observed: String,
}

fn chk(pass: bool, expected: &'static str, observed: impl Into<String>) -> Chk {
    Chk { pass, expected, observed: observed.into() }
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub fn eval_queries(events: &[Value]) -> Chk {
    let mut by: std::collections::HashMap<(String, String), usize> = Default::default();
    for e in events.iter().filter(|e| e["type"] == "query") {
        *by.entry((e["request"].as_str().unwrap_or("").into(), e["shape"].as_str().or(e["sql"].as_str()).unwrap_or("").into())).or_default() += 1;
    }
    let max = by.values().max().copied().unwrap_or(0);
    chk(max >= 10, "a request that ran the same query 10 or more times", format!("the most repeats in one request: {max} (from {} query events)", events.iter().filter(|e| e["type"] == "query").count()))
}

pub fn eval_dumps(events: &[Value]) -> Chk {
    let dumps: Vec<&Value> = events.iter().filter(|e| e["type"] == "dump").collect();
    let pass = dumps.iter().any(|d| d["label"] == "order" && d["color"] == "green");
    chk(pass, "a green dump labelled \"order\"", format!("{} dumps, labels: {}", dumps.len(), dumps.iter().filter_map(|d| d["label"].as_str()).take(5).collect::<Vec<_>>().join(", ")))
}

/// The three "env demo" dumps landed under local, staging and production (names normalised).
pub fn eval_envs(events: &[Value]) -> Chk {
    let envs: Vec<&str> = events.iter().filter(|e| e["label"] == "env demo").filter_map(|e| e["environment"].as_str()).collect();
    let has = |n: &str| envs.contains(&n);
    chk(has("local") && has("staging") && has("production"), "\"env demo\" dumps filed under local, staging and production", format!("environments seen: {}", if envs.is_empty() { "none".to_string() } else { envs.join(", ") }))
}

pub fn eval_exceptions(v: &Value) -> Chk {
    let sites: Vec<&str> = arr(v).iter().filter_map(|g| g["site"].as_str()).collect();
    chk(sites.contains(&"demo-exceptions"), "an exception group for demo-exceptions", format!("{} groups, sites: {}", sites.len(), sites.iter().take(4).copied().collect::<Vec<_>>().join(", ")))
}

pub fn eval_nonempty(v: &Value, key: Option<&str>, expected: &'static str, what: &str) -> Chk {
    let n = arr(key.map_or(v, |k| &v[k])).len();
    chk(n >= 1, expected, format!("{n} {what}"))
}

pub fn eval_timeline(v: &Value) -> Chk {
    let best = arr(&v["requests"]).iter().map(|r| r["counts"]["dup"].as_u64().unwrap_or(0)).max().unwrap_or(0);
    chk(best >= 10, "a request with 10 or more duplicate queries", format!("{} requests; the most duplicates in one: {best}", arr(&v["requests"]).len()))
}

pub fn eval_traces(v: &Value) -> Chk {
    let (t, e) = (arr(&v["traces"]).len(), arr(&v["events"]).iter().filter(|x| x["kind"] == "error").count());
    chk(t >= 1 && e >= 1, "at least one trace and one Sentry error", format!("{t} traces, {e} errors"))
}

/// A language's demo shows up: an error event on `platform`, and a trace from its service.
pub fn eval_lang(v: &Value, platform: &str, service: &str) -> Chk {
    let errs = arr(&v["events"]).iter().filter(|x| x["platform"] == platform).count();
    let traces = arr(&v["traces"]).iter().filter(|t| t.to_string().contains(service)).count();
    chk(errs >= 1 && traces >= 1, "a panic event and a protobuf trace from the demo", format!("{errs} {platform} errors, {traces} traces from {service}"))
}

/// demo-wordpress is detected as WordPress and its WP cron job is on the scheduler.
pub fn eval_wordpress(status: &Value, cron: &Value) -> Chk {
    let layout = status["layout"].as_str().unwrap_or("none");
    let job = arr(&cron["jobs"]).iter().any(|j| j["id"] == "sched:demo-wordpress");
    chk(layout != "none" && job, "demo-wordpress detected as WordPress, with its cron job in the Cron monitor", format!("layout {layout}; cron job {}", if job { "present" } else { "missing" }))
}

pub fn eval_mocks(v: &Value) -> Chk {
    let n = arr(v).iter().find(|m| m["name"] == "stripe").map(|m| m["count"].as_u64().unwrap_or(0));
    chk(n.is_some_and(|n| n >= 1), "the stripe mock has served 1 or more requests", match n { Some(n) => format!("stripe served {n}"), None => format!("no mock named stripe ({} mocks)", arr(v).len()) })
}

pub fn eval_mail(v: &Value) -> Chk {
    let subjects: Vec<&str> = arr(&v["rows"]).iter().filter_map(|m| m["subject"].as_str()).collect();
    chk(subjects.iter().any(|s| s.starts_with("Demo welcome")), "a message whose subject starts \"Demo welcome\"", format!("{} messages, newest: {}", subjects.len(), subjects.first().copied().unwrap_or("none")))
}

pub fn eval_snapshots(v: &Value) -> Chk {
    let rows = arr(&v["rows"]);
    chk(rows.iter().any(|r| r["site"] == "demo-branchdb"), "a snapshot of demo-branchdb", format!("{} snapshots", rows.len()))
}

pub fn eval_lighthouse(v: &Value) -> Chk {
    let n = arr(&v["runs"]["demo-static"]).len();
    chk(n >= 1, "an audit run for demo-static", format!("{n} runs for demo-static"))
}

pub fn eval_debugger(v: &Value) -> Chk {
    let listening = v["listening"] == true;
    let sessions = arr(&v["events"]).iter().filter(|e| e["m"].as_str().is_some_and(|m| m.starts_with("session from"))).count();
    chk(sessions >= 1, "an Xdebug session has connected to the debugger", format!("listening: {listening}, sessions seen: {sessions}"))
}

pub fn eval_errorpage(code: u16, body: &str, json_body: &str) -> Chk {
    let page = body.contains("Copy for AI");
    let untouched = !json_body.contains("Copy for AI");
    chk(code == 500 && page && untouched, "a browser gets Paddock's error page, a JSON client the plain 500", format!("HTTP {code}; error page for a browser: {page}; JSON client left alone: {untouched}"))
}

pub fn eval_replay(v: &Value) -> Chk {
    let n = arr(v).iter().filter(|g| g["snippet"].as_str().is_some_and(|s| s.starts_with("// Paddock: replay"))).count();
    chk(n >= 1, "a replay snippet for a demo-exceptions error", format!("{n} snippets"))
}

pub fn eval_sqlite(v: &Value) -> Chk {
    let found = arr(v).iter().any(|i| i["engine"] == "sqlite" && i["name"].as_str().is_some_and(|n| n.starts_with("demo-sqlite:")));
    chk(found, "the Database viewer lists demo-sqlite's SQLite file", format!("{} databases; demo-sqlite listed: {found}", arr(v).len()))
}

pub fn eval_projects(sites: &Value) -> Chk {
    let s = arr(sites).iter().find(|s| s["name"] == "demo-static");
    let (p, g, repo) = s.map_or((None, None, None), |s| (s["project"].as_str(), s["group"].as_str(), s["links"]["repo"].as_str()));
    chk(p == Some("paddock-demos") && g == Some("walkthrough") && repo.is_some(), "demo-static in project paddock-demos and group walkthrough, with a repo link", format!("project {}, group {}, repo link {}", p.unwrap_or("none"), g.unwrap_or("none"), if repo.is_some() { "set" } else { "missing" }))
}

/// Counts only: the export describes the whole machine, and none of it belongs in a pasted report.
pub fn eval_export(doc: &Value, plan: &Value) -> Chk {
    let in_doc = doc["projects"]["demo-static"] == "paddock-demos";
    let dry = plan["applied"] == false;
    let n = arr(&plan["actions"]).len();
    chk(in_doc && dry, "an export naming demo-static's project, and an import dry run that applies nothing", format!("project in export: {in_doc}; dry run: {dry}, {n} actions it would take"))
}

pub fn eval_names(v: &Value, key: &str, want: &[&str], expected: &'static str) -> Chk {
    let have: Vec<&str> = arr(v).iter().filter_map(|x| x[key].as_str()).collect();
    let missing: Vec<&str> = want.iter().filter(|w| !have.contains(w)).copied().collect();
    chk(missing.is_empty(), expected, if missing.is_empty() { format!("{} listed", have.len()) } else { format!("missing: {}", missing.join(", ")) })
}

pub fn eval_repo(plan: &Value, hostile_refused: bool) -> Chk {
    let dry = plan["dry_run"] == true;
    let steps = plan["steps"].as_array().map_or(0, Vec::len);
    chk(dry && steps > 0 && hostile_refused, "a dry-run plan for demo-flags, and a hostile URL refused", format!("dry run: {dry}, {steps} steps, hostile URL refused: {hostile_refused}"))
}

pub fn eval_flags_page(code: u16, body: &str) -> Chk {
    let line = body.lines().find(|l| l.contains(FLAG)).unwrap_or("(no NEW_CHECKOUT line)");
    chk(code == 200 && line.contains("NEW_CHECKOUT = 'true'"), "the demo-flags page shows NEW_CHECKOUT = 'true'", format!("HTTP {code}: {}", line.trim()))
}

/// Every check id; the tests hold the step list to it.
#[cfg(test)]
pub const CHECKS: &[&str] = &[
    "queries", "dumps", "exceptions", "requests", "timeline", "performance", "pulse", "traces", "webhooks", "mocks", "mail",
    "database", "redis", "snapshots", "flags", "lighthouse", "loadtest", "frontend", "tinker", "audit",
    "logs", "cron", "processes", "outbound", "api", "golang", "rustlang", "wordpress", "debugger", "environments",
    "errorpage", "replay", "ingest_off", "remote_logs", "queues", "storage", "projects", "export", "sqlite",
    "wpscreen", "lighthouse_remote", "tinker_languages", "runtimes", "phpext", "frameworks", "repo",
];

fn run_check(id: &str) -> Result<Chk, String> {
    Ok(match id {
        "queries" => eval_queries(&stream_events()?),
        "dumps" => eval_dumps(&stream_events()?),
        "environments" => eval_envs(&stream_events()?),
        "exceptions" => eval_exceptions(&daemon_get("/exceptions.json")?),
        "requests" => eval_nonempty(&daemon_get("/requests.json")?, Some("rows"), "at least one captured request (turn capture on for a site first)", "captured requests"),
        "timeline" => eval_timeline(&daemon_get("/timeline.json")?),
        "performance" => eval_nonempty(&daemon_get("/performance.json")?, Some("queries"), "ranked queries", "ranked queries"),
        "pulse" => eval_nonempty(&daemon_get("/pulse.json")?, Some("heaviest"), "ranked routes", "ranked routes"),
        "traces" => eval_traces(&daemon_get("/traces.json")?),
        "webhooks" => eval_nonempty(&daemon_get("/webhooks.json")?, None, "at least one captured webhook", "captures"),
        "mocks" => {
            let v = daemon_get("/mocks.json")?;
            if !arr(&v).iter().any(|m| m["name"] == "stripe") {
                return Err(skip("no stripe mock is added (`paddock mock add stripe`)."));
            }
            eval_mocks(&v)
        }
        "mail" => eval_mail(&daemon_get("/mail.json")?),
        "database" => {
            // SQLite files are listed beside services and have their own step.
            let all = daemon_get("/database/instances.json")?;
            let services = Value::Array(arr(&all).iter().filter(|i| i["engine"] != "sqlite").cloned().collect());
            eval_nonempty(&running(services, "no SQL service is running.")?, None, "a running SQL service", "SQL services")
        }
        "redis" => eval_nonempty(&running(daemon_get("/redis/instances.json")?, "no Redis or Valkey is running.")?, None, "a running Redis or Valkey", "instances"),
        "snapshots" => {
            let c = eval_snapshots(&daemon_get("/snapshots.json")?);
            if !c.pass && !has_mysql() {
                return Err(skip("no running MySQL service for demo-branchdb."));
            }
            c
        }
        "flags" => { let (c, b) = fetch_site(DEMO_SITE)?; eval_flags_page(c, &b) }
        "lighthouse" => eval_lighthouse(&daemon_get("/lighthouse.json")?),
        "loadtest" => eval_nonempty(&daemon_get("/loadtest.json")?, Some("runs"), "at least one finished run", "runs"),
        "frontend" => eval_nonempty(&daemon_get("/frontend.json")?, Some("sites"), "the feed lists your sites", "sites"),
        "tinker" => eval_nonempty(&daemon_get("/tinker/sites")?, None, "Web Tinker lists your sites", "sites"),
        "logs" => eval_nonempty(&daemon_get("/logs/sources.json")?, Some("sources"), "log sources for your sites", "sources"),
        "cron" => {
            let v = daemon_get("/cron.json")?;
            running(v["jobs"].clone(), "nothing is scheduled (link demo-cron and turn its scheduler on).")?;
            eval_nonempty(&v, Some("jobs"), "at least one scheduled job", "jobs")
        }
        "processes" => eval_nonempty(&daemon_get("/processes.json")?, Some("procs"), "a process list", "processes"),
        "outbound" => eval_nonempty(&daemon_get("/outbound.json")?, Some("known"), "the outbound feed lists your sites", "sites"),
        "api" => eval_nonempty(&daemon_get("/api.json")?, Some("sites"), "the API client lists your sites", "sites"),
        "debugger" => {
            let c = eval_debugger(&daemon_get("/debugger.json")?);
            if !c.pass {
                return Err(skip("manual: no Xdebug session yet. Turn on step debugging, then load https://demo-xdebug.test/ in a browser."));
            }
            c
        }
        "golang" => toolchain_check(eval_lang(&daemon_get("/traces.json")?, "go", "demo-go"), "go")?,
        "rustlang" => toolchain_check(eval_lang(&daemon_get("/traces.json")?, "rust", "rust-demo"), "cargo")?,
        "wordpress" => {
            let st = wp_status()?;
            eval_wordpress(&st, &daemon_get("/cron.json")?)
        }
        "wpscreen" => {
            wp_status()?;
            let v = paddock_value(&["wp", "demo-wordpress", "--", "plugin", "list", "--format=json"]).map_err(|e| skip(format!("wp-cli couldn't list plugins ({})", first_line(&e))))?;
            chk(v.is_array(), "the plugin list the WordPress screen reads", format!("{} plugins", arr(&v).len()))
        }
        "errorpage" => {
            if !registry_sites()?.iter().any(|s| s == "demo-errorpage") {
                return Err(skip("demo-errorpage isn't set up yet (press \"Set up demo-errorpage\")."));
            }
            let (code, page) = fetch_with("demo-errorpage", &["-H", "Accept: text/html"])?;
            let (_, plain) = fetch_with("demo-errorpage", &["-H", "Accept: application/json"])?;
            eval_errorpage(code, &page, &plain)
        }
        "replay" => eval_replay(&daemon_get("/exceptions/tinker.json?site=demo-exceptions")?),
        "ingest_off" => {
            let v = paddock_value(&["ingest", "status", "--json"])?;
            if v["enabled"] == true {
                return Err(skip("you have remote ingest turned on; the walkthrough leaves it alone."));
            }
            chk(v["enabled"] == false, "remote ingest is off until you enable it", format!("enabled: {}", v["enabled"]))
        }
        "remote_logs" => {
            let v = daemon_get("/logs/sources.json")?;
            let n = arr(&v["sources"]).iter().filter(|s| s["id"].as_str().is_some_and(|i| i.starts_with("remote:"))).count();
            if n == 0 {
                return Err(skip("manual: needs remote ingest and an app posting logs (docs/manual-tests/environments.md)."));
            }
            chk(true, "a remote log source", format!("{n} remote sources"))
        }
        "queues" => eval_nonempty(&daemon_get("/queues/sites.json")?, None, "Queues lists your sites", "sites"),
        "storage" => {
            let v = daemon_get("/storage/instances.json")?;
            running(v["instances"].clone(), "no MinIO or other S3 service is running.")?;
            eval_nonempty(&v, Some("instances"), "a running S3 service", "services")
        }
        "projects" => eval_projects(&paddock_value(&["sites", "--json"])?),
        "export" => export_check()?,
        "sqlite" => {
            if find_program("sqlite3").is_none() {
                return Err(skip("sqlite3 isn't installed."));
            }
            eval_sqlite(&daemon_get("/database/instances.json")?)
        }
        "repo" => {
            // Dry runs only: nothing is cloned, installed, started or trusted.
            if !registry_sites()?.iter().any(|s| s == "demo-flags") {
                return Err(skip("demo-flags isn't linked. Run \"Link demo sites\" first."));
            }
            let plan = paddock_value(&["repo", "setup", "demo-flags", "--dry-run", "--json"])?;
            let hostile = paddock(&["repo", "clone", "--dry-run", "--", "ext::sh"]);
            eval_repo(&plan, hostile.is_err())
        }
        "lighthouse_remote" => {
            // A loopback address passed off as staging: refused before any request is made.
            const WANT: &str = "a local address is refused as a real site";
            match paddock(&["lighthouse", "demo-static", "--url", "http://127.0.0.1:1/", "--env", "staging", "--i-own-this", "--json"]) {
                Ok(_) => chk(false, WANT, "the audit ran"),
                Err(e) => chk(e.contains("local address"), WANT, first_line(&e)),
            }
        }
        "tinker_languages" => {
            // Plain PHP and Bash need no project trust (only a project's own driver file does).
            let run = |lang: &str, code: &str| -> Result<String, String> {
                let out = paddock(&["tinker", "run", "demo-tinker", "--lang", lang, "--code", code, "--no-history", "--timeout", "20000", "--json"]);
                match out {
                    Ok(o) if o.contains("paddock-42") => Ok("ran".into()),
                    Ok(o) => Ok(format!("no result: {}", o.chars().take(160).collect::<String>().replace('\n', " "))),
                    Err(e) if e.contains("not installed") => Err(skip(format!("{lang}: {}", first_line(&e)))),
                    Err(e) => Ok(first_line(&e).to_string()),
                }
            };
            let (php, bash) = (run("php", "echo 'paddock-'.(6*7);")?, run("bash", "echo paddock-$((6*7))")?);
            chk(php == "ran" && bash == "ran", "PHP and Bash both run in demo-tinker", format!("php {php}; bash {bash}"))
        }
        "runtimes" => eval_names(&paddock_value(&["runtime", "list", "--json"])?, "lang", &["go", "rust", "ruby", "node", "python", "bun", "deno", "java", "dotnet", "elixir"], "all ten managed runtimes are listed"),
        "frameworks" => eval_names(&paddock_value(&["adapters", "--json"])?, "name", &["rails", "nextjs", "django", "phoenix", "aspnet", "spring-boot"], "the built-in framework site types are listed"),
        "phpext" => {
            let v = paddock_value(&["php", "ext", "list", "--json"]).map_err(|e| skip(format!("no PHP to inspect ({})", first_line(&e))))?;
            let n = arr(&v["extensions"]).len();
            chk(n >= 1, "PHP extensions listed", format!("{n} extensions for PHP {}", v["php"].as_str().unwrap_or("?")))
        }
        "audit" => {
            let out = String::from_utf8_lossy(&run_audit()?).trim().to_string();
            chk(!out.is_empty(), "`paddock audit demo-audit` prints findings", format!("{} lines of output; first: {}", out.lines().count(), out.lines().next().unwrap_or("(none)")))
        }
        _ => return Err(format!("Unknown walkthrough check `{id}`.")),
    })
}

/// An optional service with nothing running is a skip, not a failure.
fn running(v: Value, why: &str) -> Result<Value, String> {
    if arr(&v).is_empty() { Err(skip(why)) } else { Ok(v) }
}

fn toolchain_check(c: Chk, prog: &str) -> Result<Chk, String> {
    if !c.pass && find_program(prog).is_none() { Err(skip(format!("`{prog}` isn't installed."))) } else { Ok(c) }
}

fn wp_status() -> Result<Value, String> {
    paddock_value(&["wp", "status", "demo-wordpress", "--json"]).map_err(|e| skip(format!("demo-wordpress isn't set up ({}). Run scripts/seed-wordpress.sh", first_line(&e))))
}

fn export_check() -> Result<Chk, String> {
    let text = paddock(&["export", "--json"])?;
    let doc: Value = serde_json::from_str(&text).map_err(|_| "the export isn't JSON".to_string())?;
    let file = results_path()?.with_file_name("walkthrough-export.json");
    save_private(&file, &text)?;
    // No --apply, ever.
    let plan = paddock_value(&["import-setup", &file.display().to_string(), "--json"]);
    let _ = std::fs::remove_file(&file);
    Ok(eval_export(&doc, &plan?))
}

fn check_value(id: &str) -> Value {
    match run_check(id) {
        Ok(c) => json!({"pass": c.pass, "expected": c.expected, "observed": c.observed}),
        Err(e) => match e.strip_prefix(SKIP) {
            Some(why) => json!({"pass": false, "skipped": true, "expected": "an optional dependency", "observed": why}),
            // Couldn't even ask: reported as a failure with the reason, never a thrown error.
            None => json!({"pass": false, "expected": "the daemon answers", "observed": e}),
        },
    }
}

#[tauri::command]
pub async fn walkthrough_check(id: String) -> Value {
    tauri::async_runtime::spawn_blocking(move || check_value(&id))
    .await
    .unwrap_or_else(|e| json!({"pass": false, "expected": "the check runs", "observed": e.to_string()}))
}

/* ---- saved results ------------------------------------------------------------------------ */

fn results_path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or("HOME isn't set")?;
    Ok(home.join(".paddock/state/walkthrough.json"))
}

fn save_to(path: &std::path::Path, text: &str) -> Result<(), String> {
    if text.len() > MAX_RESULTS_BYTES {
        return Err("Results are too large to save.".into());
    }
    serde_json::from_str::<Value>(text).map_err(|_| "Results aren't valid JSON.".to_string())?;
    save_private(path, text)
}

fn save_private(path: &std::path::Path, text: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("bad path")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(&tmp).and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn load_from(path: &std::path::Path) -> Option<String> {
    let t = std::fs::read_to_string(path).ok()?;
    (t.len() <= MAX_RESULTS_BYTES && serde_json::from_str::<Value>(&t).is_ok()).then_some(t)
}

#[tauri::command]
pub fn walkthrough_save(json: String) -> Result<(), String> {
    save_to(&results_path()?, &json)
}

#[tauri::command]
pub fn walkthrough_load() -> Option<String> {
    load_from(&results_path().ok()?)
}

/* ---- guided tour: state and the readable feedback file ------------------------------------ */

const MAX_TOUR_BYTES: usize = 1024 * 1024;

/// (`~/.paddock/state/walkthrough-tour.json`, `~/.paddock/walkthrough-feedback.md`). Fixed paths only.
fn tour_paths(home: &std::path::Path) -> (PathBuf, PathBuf) {
    let d = home.join(".paddock");
    (d.join("state/walkthrough-tour.json"), d.join("walkthrough-feedback.md"))
}

fn home_dir() -> Result<PathBuf, String> {
    std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or_else(|| "HOME isn't set".to_string())
}

fn tour_save_in(home: &std::path::Path, json: &str, markdown: &str) -> Result<(), String> {
    if json.len() > MAX_TOUR_BYTES || markdown.len() > MAX_TOUR_BYTES {
        return Err("The feedback is too large to save.".into());
    }
    serde_json::from_str::<Value>(json).map_err(|_| "The feedback isn't valid JSON.".to_string())?;
    let (state, md) = tour_paths(home);
    save_private(&state, json)?;
    save_private(&md, markdown)
}

#[tauri::command]
pub fn tour_save(json: String, markdown: String) -> Result<(), String> {
    tour_save_in(&home_dir()?, &json, &markdown)
}

#[tauri::command]
pub fn tour_load() -> Option<String> {
    std::fs::read_to_string(tour_paths(&home_dir().ok()?).0).ok().filter(|t| t.len() <= MAX_TOUR_BYTES)
}

/// `paddock audit` exits 1 when it FINDS problems (that is its job on the deliberately bad demo),
/// so unlike `run_raw` only a status above 1 or a missing binary is an error.
fn run_audit() -> Result<Vec<u8>, String> {
    let bin = crate::resolve_binary()?;
    let out = std::process::Command::new(bin).args(["audit", "demo-audit"]).output().map_err(|e| e.to_string())?;
    match out.status.code() {
        Some(0) | Some(1) => Ok(out.stdout),
        _ => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_feedback_is_written_to_both_files() {
        let home = std::env::temp_dir().join(format!("paddock-tour-{}", std::process::id()));
        tour_save_in(&home, "{\"v\":1}", "# feedback\n").unwrap();
        assert_eq!(std::fs::read_to_string(home.join(".paddock/walkthrough-feedback.md")).unwrap(), "# feedback\n");
        assert_eq!(std::fs::read_to_string(home.join(".paddock/state/walkthrough-tour.json")).unwrap(), "{\"v\":1}");
        assert!(tour_save_in(&home, "not json", "x").is_err());
        assert!(tour_save_in(&home, "{}", &"a".repeat(MAX_TOUR_BYTES + 1)).is_err());
        assert_eq!(std::fs::read_to_string(home.join(".paddock/walkthrough-feedback.md")).unwrap(), "# feedback\n");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn action_allow_list() {
        for (id, a) in ACTIONS {
            assert_eq!(Action::parse(id), Some(*a));
        }
        for bad in ["", "rm", "ingest_sample ", "INGEST_SAMPLE", "link_demos;ls", "../seed_pulse", "flags_on demo-flags", "run"] {
            assert_eq!(Action::parse(bad), None, "{bad}");
        }
        // ids are unique
        let mut ids: Vec<_> = ACTIONS.iter().map(|a| a.0).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ACTIONS.len());
    }

    #[test]
    fn demo_names() {
        for ok in ["demo-queries", "demo-a", "demo-flags"] {
            assert_eq!(demo_url(ok).unwrap(), format!("https://{ok}.test/"));
        }
        for bad in ["", "demo-", "demo", "Demo-queries", "demo-Queries", "demo-q1", "demo-a.b", "demo-a/b", "demo-a b", "demo-a\n", "x-demo-a", "demo-a@evil.com", "demo-a:80", "demo--a", &format!("demo-{}", "a".repeat(41))] {
            assert!(demo_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hit_needs_name_and_refuses_bad_one() {
        assert!(hit_demo_site(None).is_err());
        assert!(hit_demo_site(Some("evil.com")).unwrap_err().contains("isn't a demo site"));
        let r = run_action(Action::HitDemoSite, Some("../x"));
        assert_eq!(r["ok"], false);
    }

    #[test]
    fn ids_are_hex_of_requested_length() {
        for n in [16, 32] {
            let h = hex(n, 3);
            assert_eq!(h.len(), n);
            assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn demo_dirs_only_demo_children() {
        let root = std::env::temp_dir().join(format!("pk-wt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["demo-a", "demo-b", "other", "not-demo-c", "demo-bad name"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("demo-file"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/tmp", root.join("demo-link")).unwrap();
        let names: Vec<String> = demo_dirs(&root).iter().map(|p| p.file_name().unwrap().to_string_lossy().into()).collect();
        assert_eq!(names, ["demo-a", "demo-b"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn responses() {
        let r = parse_response("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2\r\n2]\r\n0\r\n\r\n").unwrap();
        assert_eq!((r.status, r.body.as_str()), (200, "[1,2]"));
        assert_eq!(parse_response("HTTP/1.1 403 Forbidden\r\n\r\nforbidden").unwrap().status, 403);
        assert!(parse_response("garbage").is_err());
    }

    #[test]
    fn query_check_explains_itself() {
        let q = |r: &str| json!({"type":"query","request":r,"shape":"select 1"});
        let few: Vec<Value> = (0..9).map(|_| q("a")).collect();
        let c = eval_queries(&few);
        assert!(!c.pass && c.observed.contains("9"), "{c:?}");
        // Ten repeats split across two requests is not an N+1.
        let split: Vec<Value> = (0..5).map(|_| q("a")).chain((0..5).map(|_| q("b"))).collect();
        assert!(!eval_queries(&split).pass);
        let many: Vec<Value> = (0..12).map(|_| q("a")).collect();
        assert!(eval_queries(&many).pass);
    }

    #[test]
    fn feed_checks() {
        assert!(eval_dumps(&[json!({"type":"dump","label":"order","color":"green"})]).pass);
        assert!(!eval_dumps(&[json!({"type":"dump","label":"order","color":"red"})]).pass);
        let tagged = |e: &str| json!({"label":"env demo","environment":e});
        assert!(eval_envs(&[tagged("local"), tagged("staging"), tagged("production")]).pass);
        assert!(!eval_envs(&[tagged("local"), tagged("Staging")]).pass, "an un-normalised name must not pass");
        assert!(eval_mocks(&json!([{"name":"stripe","count":2}])).pass);
        assert!(!eval_mocks(&json!([{"name":"stripe","count":0}])).pass);
        assert!(!eval_mocks(&json!([])).pass);
        assert!(eval_mail(&json!({"rows":[{"subject":"Demo welcome 18:46"}]})).pass);
        assert!(!eval_mail(&json!({"rows":[{"subject":"Hello"}]})).pass);
        assert!(eval_lighthouse(&json!({"runs":{"demo-static":[{}]}})).pass);
        assert!(!eval_lighthouse(&json!({"runs":{}})).pass);
        assert!(eval_timeline(&json!({"requests":[{"counts":{"dup":11}}]})).pass);
        assert!(eval_debugger(&json!({"listening":true,"events":[{"m":"session from /a.php"}]})).pass);
        assert!(!eval_debugger(&json!({"listening":true,"events":[{"m":"listening on 127.0.0.1:9003"}]})).pass);
        assert!(eval_debugger(&json!({"listening":false,"events":[{"m":"session from /a.php"}]})).pass, "the probe turns the listener off again");
        assert!(eval_traces(&json!({"traces":[{}],"events":[{"kind":"error"}]})).pass);
        assert!(!eval_traces(&json!({"traces":[],"events":[]})).pass);
        assert!(eval_snapshots(&json!({"rows":[{"site":"demo-branchdb"}]})).pass);
        assert!(eval_exceptions(&json!([{"site":"demo-exceptions"}])).pass);
        assert!(!eval_nonempty(&json!([]), None, "x", "things").pass);
        let f = eval_flags_page(200, "NEW_CHECKOUT = 'true'\nBANNER_TEXT  = false");
        assert!(f.pass, "{f:?}");
        let off = eval_flags_page(200, "NEW_CHECKOUT = false");
        assert!(!off.pass && off.observed.contains("NEW_CHECKOUT = false"));
        assert!(!eval_flags_page(502, "").pass);
    }

    #[test]
    fn newer_checks() {
        assert!(eval_errorpage(500, "<button>Copy for AI</button>", "").pass);
        assert!(!eval_errorpage(500, "", "").pass);
        assert!(!eval_errorpage(500, "Copy for AI", "Copy for AI").pass);
        assert!(eval_replay(&json!([{"snippet":"// Paddock: replay of an exception."}])).pass);
        assert!(!eval_replay(&json!([])).pass);
        assert!(eval_sqlite(&json!([{"engine":"sqlite","name":"demo-sqlite: database/database.sqlite"}])).pass);
        assert!(!eval_sqlite(&json!([{"engine":"sqlite","name":"shop: db.sqlite"}])).pass);
        assert!(eval_projects(&json!([{"name":"demo-static","project":"paddock-demos","group":"walkthrough","links":{"repo":"https://x.test"}}])).pass);
        assert!(!eval_projects(&json!([{"name":"demo-static"}])).pass);
        let doc = json!({"projects":{"demo-static":"paddock-demos"}});
        assert!(eval_export(&doc, &json!({"applied":false,"actions":[]})).pass);
        assert!(!eval_export(&doc, &json!({"applied":true})).pass);
        assert!(!eval_names(&json!([{"lang":"go"}]), "lang", &["go", "elixir"], "x").pass);
    }

    #[test]
    fn skips_are_not_failures() {
        assert_eq!(running(json!([]), "none").unwrap_err(), "SKIP: none");
        assert!(toolchain_check(chk(false, "x", "y"), "no-such-program-xyz").unwrap_err().starts_with(SKIP));
        assert!(toolchain_check(chk(true, "x", "y"), "no-such-program-xyz").is_ok());
    }

    const STEPS_TS: &str = include_str!("../../src/screens/walkthrough-steps.ts");

    type Plan = (Vec<(String, Option<String>)>, Vec<(String, Vec<String>)>);

    /// What the UI's "Set up + run all" does, read from the step list itself: (setup actions, checks per step).
    fn ui_plan() -> Plan {
        let quoted = |s: &str| s.split('"').nth(1).unwrap_or("").to_string();
        let (mut rest, mut checks, mut tool) = (vec![], vec![], String::new());
        for line in STEPS_TS.split("export const STEPS").nth(1).unwrap_or("").lines() {
            if let Some((_, t)) = line.split_once("tool: ") {
                tool = quoted(t);
            }
            if let Some((_, a)) = line.split_once("actions: [") {
                let a = a.split("checks:").next().unwrap_or("");
                // One chunk per action: `{ id: "x", ... }` or `hit("demo-x")`.
                let mut at: Vec<usize> = a.match_indices("{ id: ").chain(a.match_indices("hit(")).map(|m| m.0).collect();
                at.sort();
                for (i, &start) in at.iter().enumerate() {
                    let chunk = &a[start..at.get(i + 1).copied().unwrap_or(a.len())];
                    if chunk.contains("manual: true") {
                        continue;
                    }
                    let act = if chunk.starts_with("hit(") { ("hit_demo_site".to_string(), Some(quoted(chunk))) } else { (quoted(chunk), None) };
                    if !rest.contains(&act) {
                        rest.push(act);
                    }
                }
            }
            if let Some((_, c)) = line.split_once("checks: [") {
                let ids = c.split(']').next().unwrap_or("").split('"').skip(1).step_by(2).map(String::from).collect();
                checks.push((tool.clone(), ids));
            }
        }
        // Linking first, then the load test (it floods the event buffers), then step order.
        rest.sort_by_key(|a| a.0 != "loadtest_run");
        rest.insert(0, ("link_demos".to_string(), None));
        (rest, checks)
    }

    #[test]
    fn ui_plan_uses_only_known_ids_and_covers_every_check() {
        let (actions, checks) = ui_plan();
        for (id, arg) in &actions {
            assert!(Action::parse(id).is_some(), "{id}");
            assert_eq!(arg.is_some(), id == "hit_demo_site", "{id}");
            if let Some(a) = arg {
                assert!(valid_demo_name(a), "{a}");
            }
        }
        assert_eq!(actions[1].0, "loadtest_run");
        assert!(actions.iter().any(|a| a.0 == "debugger_probe") && !actions.iter().any(|a| a.0 == "debugger_on" || a.0 == "flags_off"));
        let mut used: Vec<&str> = checks.iter().flat_map(|c| c.1.iter().map(String::as_str)).collect();
        used.sort();
        let mut all = CHECKS.to_vec();
        all.sort();
        assert_eq!(used, all);
    }

    /// `cargo test -- --ignored --nocapture live_setup_and_checks`: the UI's "Set up + run all" against the
    /// installed daemon. It links and changes demo-* sites.
    #[test]
    #[ignore]
    fn live_setup_and_checks() {
        let (actions, checks) = ui_plan();
        println!("Setup:");
        for (id, arg) in &actions {
            let r = run_action(Action::parse(id).unwrap(), arg.as_deref());
            let state = if r["ok"] == true { "ok" } else if r["skipped"] == true { "SKIP" } else { "FAILED" };
            println!("{state:<7} {id} {}: {}", arg.as_deref().unwrap_or(""), r["message"].as_str().unwrap_or(""));
        }
        println!("\nChecks:");
        for (tool, ids) in &checks {
            for id in ids {
                let r = check_value(id);
                let state = if r["pass"] == true { "PASS" } else if r["skipped"] == true { "SKIP" } else { "FAIL" };
                println!("{state:<5} {tool:<22} {id:<18} {}", r["observed"].as_str().unwrap_or(""));
            }
        }
    }

    #[test]
    fn unknown_check_is_refused() {
        assert!(run_check("nope").unwrap_err().starts_with("Unknown"));
        assert!(CHECKS.iter().all(|c| !c.is_empty()));
    }

    /// `cargo test -- --ignored --nocapture live_checks`: every check against the running daemon.
    #[test]
    #[ignore]
    fn live_checks() {
        for id in CHECKS {
            match run_check(id) {
                Ok(c) => println!("{:<12} {:<5} expected {} | saw {}", id, if c.pass { "PASS" } else { "FAIL" }, c.expected, c.observed),
                Err(e) => println!("{id:<12} ERR   {e}"),
            }
        }
    }

    #[test]
    fn results_file_is_private_and_bounded() {
        let dir = std::env::temp_dir().join(format!("pk-wt-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("state/walkthrough.json");
        save_to(&p, r#"{"v":1}"#).unwrap();
        assert_eq!(load_from(&p).as_deref(), Some(r#"{"v":1}"#));
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&p).unwrap().permissions()) & 0o777, 0o600);
        assert!(save_to(&p, "not json").is_err());
        assert!(save_to(&p, &format!("\"{}\"", "a".repeat(MAX_RESULTS_BYTES))).is_err());
        assert_eq!(load_from(&p).as_deref(), Some(r#"{"v":1}"#));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
