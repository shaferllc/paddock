//! Queue dashboard (`http://127.0.0.1:9912/queues`): per-site queues with
//! pending / processing / delayed / failed counts, job previews, failed-job
//! detail, and token-gated retry / delete / flush.
//!
//! The backend is detected per site from its files: Laravel (`artisan`, with
//! `QUEUE_CONNECTION` redis or database), Sidekiq (`Gemfile`) or BullMQ
//! (`package.json`). Redis is only ever reached on a port that is one of the
//! daemon's own Redis/Valkey services (picked from the site's `.env`, never from
//! the request), db 0. Anything that has to boot the app (Laravel's database
//! queue and `failed_jobs`) goes through the Web Tinker engine and so needs the
//! token even to read. Celery and RQ are not covered.
//!
//! Payloads are previews only: JSON keys that look secret are masked, so are
//! values of such properties inside PHP-serialized strings, and every preview is
//! truncated.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{anyhow, bail, Result};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::redis::{self, Client, Instance, Value, MAX_ITEMS, MAX_VALUE};
use serde_json::{json, Value as Json};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("queues.html");
const LIST_MAX: usize = 50;
const PREVIEW: usize = 300;
const DETAIL: usize = 8000;
const ALL: &str = "(all queues)";

pub fn handles(path: &str) -> bool {
    path == "/queues" || path.starts_with("/queues/")
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    LaravelRedis,
    LaravelDb,
    Sidekiq,
    Bull,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Backend::LaravelRedis => "laravel-redis",
            Backend::LaravelDb => "laravel-database",
            Backend::Sidekiq => "sidekiq",
            Backend::Bull => "bullmq",
        }
    }
    fn laravel(self) -> bool {
        matches!(self, Backend::LaravelRedis | Backend::LaravelDb)
    }
}

struct Ctx {
    name: String,
    backend: Option<Backend>,
    note: String,
    port: Option<u16>,
    /// Laravel's Redis key prefix.
    prefix: String,
}

// ------------------------------------------------------------- detection

/// Which backend a site uses, from its files. Pure.
fn detect(
    artisan: bool,
    gemfile: &str,
    package: &str,
    env: &BTreeMap<String, String>,
) -> (Option<Backend>, String) {
    if artisan {
        let conn = env
            .get("QUEUE_CONNECTION")
            .map(String::as_str)
            .unwrap_or("sync");
        return match conn {
            "redis" => (Some(Backend::LaravelRedis), String::new()),
            "database" => (Some(Backend::LaravelDb), String::new()),
            c => (
                None,
                format!("QUEUE_CONNECTION={c}: only redis and database queues can be browsed."),
            ),
        };
    }
    if gemfile.contains("sidekiq") {
        return (Some(Backend::Sidekiq), String::new());
    }
    if package.contains("\"bullmq\"") {
        return (Some(Backend::Bull), String::new());
    }
    (
        None,
        "No queue backend detected (looked for Laravel, Sidekiq and BullMQ).".into(),
    )
}

fn url_port(u: &str) -> Option<u16> {
    let rest = u.split_once("://")?.1;
    let rest = rest.rsplit_once('@').map_or(rest, |x| x.1);
    rest.split('/').next()?.rsplit_once(':')?.1.parse().ok()
}

fn is_local(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// The running Redis the site's `.env` points at (or the first one); `None` for a remote host.
fn pick_port(known: &[Instance], env: &BTreeMap<String, String>) -> Option<u16> {
    if env.get("REDIS_HOST").map_or(false, |h| !is_local(h)) {
        return None;
    }
    let want = env
        .get("REDIS_PORT")
        .and_then(|p| p.parse().ok())
        .or_else(|| env.get("REDIS_URL").and_then(|u| url_port(u)));
    want.filter(|p| redis::is_known(known, *p))
        .or_else(|| known.first().map(|i| i.port))
}

/// Laravel's default Redis prefix: `Str::slug(APP_NAME, '_') . '_database_'`.
fn laravel_prefix(env: &BTreeMap<String, String>) -> String {
    if let Some(p) = env.get("REDIS_PREFIX") {
        return p.clone();
    }
    let mut slug = String::new();
    for c in env
        .get("APP_NAME")
        .map_or("laravel", String::as_str)
        .chars()
    {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    format!("{}_database_", slug.trim_matches('_'))
}

fn ctx_for(name: &str, path: &Path, known: &[Instance]) -> Ctx {
    let read = |f: &str| std::fs::read_to_string(path.join(f)).unwrap_or_default();
    let env = paddock_core::health::parse_env(&read(".env"));
    let (backend, mut note) = detect(
        path.join("artisan").exists(),
        &read("Gemfile"),
        &read("package.json"),
        &env,
    );
    let port = pick_port(known, &env);
    if backend.map_or(false, |b| b != Backend::LaravelDb) && port.is_none() {
        note = "No running local Redis/Valkey for this site (start one with `paddock services`)."
            .into();
    }
    Ctx {
        name: name.into(),
        backend,
        note,
        port,
        prefix: laravel_prefix(&env),
    }
}

fn all_ctx() -> Vec<Ctx> {
    let known = redis::instances(&crate::services::Services::new().list());
    let Ok(p) = paddock_core::paths::local_config(None) else {
        return vec![];
    };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&p) else {
        return vec![];
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .map(|s| ctx_for(&s.name, &s.path, &known))
        .collect()
}

// ------------------------------------------------------------- redaction

fn sensitive(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        "pass",
        "secret",
        "token",
        "key",
        "auth",
        "cookie",
        "card",
        "ssn",
        "credential",
        "bearer",
    ]
    .iter()
    .any(|w| k.contains(w))
}

/// Mask values of sensitive properties in PHP-serialized text (`s:8:"password";s:6:"hunter";`).
fn mask_serialized(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while let Some(off) = s[i..].find("\";s:") {
        let idx = i + off;
        let digits = &s[idx + 4..];
        let n_len = digits.bytes().take_while(u8::is_ascii_digit).count();
        let mut copied = idx + 4 + n_len;
        if n_len > 0 && digits[n_len..].starts_with(":\"") {
            let start = idx + 4 + n_len + 2;
            let len: usize = digits[..n_len].parse().unwrap_or(usize::MAX);
            let key = s[..idx].rfind(":\"").map_or("", |k| &s[k + 2..idx]);
            if sensitive(key)
                && start
                    .checked_add(len)
                    .map_or(false, |e| e <= s.len() && s.is_char_boundary(e))
            {
                out.push_str(&s[i..start]);
                out.push_str("***");
                i = start + len;
                continue;
            }
            copied = start;
        }
        out.push_str(&s[i..copied]);
        i = copied;
    }
    out.push_str(&s[i..]);
    out
}

fn redact(v: &mut Json) {
    match v {
        Json::Object(m) => {
            for (k, x) in m.iter_mut() {
                if sensitive(k) {
                    *x = json!("***");
                } else {
                    redact(x);
                }
            }
        }
        Json::Array(a) => a.iter_mut().for_each(redact),
        Json::String(s) => *s = mask_serialized(s),
        _ => {}
    }
}

/// Redacted, truncated text of a payload (JSON or plain).
fn preview(text: &str, max: usize) -> String {
    let mut s = match serde_json::from_str::<Json>(text) {
        Ok(mut v) => {
            redact(&mut v);
            match v {
                Json::String(s) => s,
                v => v.to_string(),
            }
        }
        Err(_) => mask_serialized(text),
    };
    if s.chars().count() > max {
        s = s.chars().take(max).collect::<String>() + "…";
    }
    s
}

// ------------------------------------------------------------ redis utils

fn s(v: &Value) -> String {
    match v {
        Value::Simple(x) => x.clone(),
        Value::Bulk(Some(b)) => String::from_utf8_lossy(b).into_owned(),
        Value::Int(i) => i.to_string(),
        _ => String::new(),
    }
}
fn arr(v: &Value) -> Vec<String> {
    match v {
        Value::Array(Some(a)) => a.iter().map(s).collect(),
        _ => vec![],
    }
}
fn int(v: &Value) -> i64 {
    if let Value::Int(i) = v {
        *i
    } else {
        0
    }
}
fn len(c: &mut Client, cmd: &str, key: &str) -> Result<i64> {
    Ok(int(&c.cmd(&[cmd, key])?))
}
fn scan_all(c: &mut Client, pat: &str) -> Result<Vec<String>> {
    let (mut cur, mut out) = ("0".to_string(), vec![]);
    for _ in 0..50 {
        let (next, keys) = c.scan(&cur, Some(pat), MAX_ITEMS)?;
        out.extend(keys);
        cur = next;
        if cur == "0" {
            break;
        }
    }
    Ok(out)
}
fn glob_escape(p: &str) -> String {
    p.chars()
        .flat_map(|c| {
            if "*?[]\\".contains(c) {
                vec!['\\', c]
            } else {
                vec![c]
            }
        })
        .collect()
}
/// `(member, score)` pairs of a sorted set, or `(item, "")` of a list.
fn range(c: &mut Client, key: &str, zset: bool) -> Result<Vec<(String, String)>> {
    let last = (MAX_ITEMS - 1).to_string();
    if zset {
        let flat = arr(&c.cmd(&["ZRANGE", key, "0", &last, "WITHSCORES"])?);
        Ok(flat
            .chunks(2)
            .filter(|p| p.len() == 2)
            .map(|p| (p[0].clone(), p[1].clone()))
            .collect())
    } else {
        Ok(arr(&c.cmd(&["LRANGE", key, "0", &last])?)
            .into_iter()
            .map(|x| (x, String::new()))
            .collect())
    }
}

struct Job {
    id: String,
    label: String,
    body: String,
    exception: Option<String>,
    at: Option<String>,
    /// Redis key it lives in, whether that is a sorted set, and the exact member.
    key: String,
    zset: bool,
    raw: String,
    /// Sidekiq: queue a retried job goes back to.
    retry_to: Option<String>,
}

fn clip(x: &str) -> String {
    x.chars().take(DETAIL).collect()
}

fn laravel_job(raw: &str, key: &str, zset: bool, score: &str) -> Job {
    let j: Json = serde_json::from_str(raw).unwrap_or(Json::Null);
    let body = match &j["data"]["command"] {
        Json::String(c) => c.clone(),
        _ => j["data"].to_string(),
    };
    Job {
        id: j["uuid"]
            .as_str()
            .map(str::to_string)
            .or_else(|| j["id"].as_str().map(str::to_string))
            .unwrap_or_else(|| raw.chars().take(40).collect()),
        label: j["displayName"]
            .as_str()
            .or(j["job"].as_str())
            .unwrap_or("job")
            .into(),
        body,
        exception: None,
        at: (!score.is_empty()).then(|| score.into()),
        key: key.into(),
        zset,
        raw: raw.into(),
        retry_to: None,
    }
}

fn sidekiq_job(raw: &str, key: &str, zset: bool, score: &str, tag: &str) -> Job {
    let j: Json = serde_json::from_str(raw).unwrap_or(Json::Null);
    let exception = j["error_class"]
        .as_str()
        .map(|c| format!("{c}: {}", j["error_message"].as_str().unwrap_or("")));
    Job {
        id: format!("{tag}{}", j["jid"].as_str().unwrap_or("?")),
        label: j["wrapped"]
            .as_str()
            .or(j["class"].as_str())
            .unwrap_or("job")
            .into(),
        body: j["args"].to_string(),
        exception,
        at: (!score.is_empty()).then(|| score.into()),
        key: key.into(),
        zset,
        raw: raw.into(),
        retry_to: j["queue"].as_str().map(|q| format!("queue:{q}")),
    }
}

fn bull_jobs(c: &mut Client, queue: &str, key: &str, zset: bool) -> Result<Vec<Job>> {
    let mut out = vec![];
    for (id, score) in range(c, key, zset)?.into_iter().take(LIST_MAX) {
        let h = arr(&c.cmd(&[
            "HMGET",
            &format!("bull:{queue}:{id}"),
            "name",
            "data",
            "failedReason",
            "timestamp",
        ])?);
        let [name, data, failed, ts] = h.as_slice() else {
            continue;
        };
        out.push(Job {
            id: id.clone(),
            label: name.clone(),
            body: data.clone(),
            exception: (!failed.is_empty()).then(|| failed.clone()),
            at: (!score.is_empty())
                .then_some(score)
                .or_else(|| (!ts.is_empty()).then(|| ts.clone())),
            key: key.into(),
            zset,
            raw: id,
            retry_to: None,
        });
    }
    Ok(out)
}

fn valid(x: &str) -> bool {
    !x.is_empty()
        && x.len() <= 120
        && x.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-() ".contains(&b))
}

/// Jobs in `state` of `queue` for the Redis backends (Laravel failed is PHP).
fn jobs(c: &mut Client, ctx: &Ctx, queue: &str, state: &str) -> Result<Vec<Job>> {
    let mut out = vec![];
    match ctx.backend {
        Some(Backend::LaravelRedis) => {
            let base = format!("{}queues:{queue}", ctx.prefix);
            let (key, zset) = match state {
                "pending" => (base, false),
                "delayed" => (format!("{base}:delayed"), true),
                "processing" => (format!("{base}:reserved"), true),
                _ => bail!("unknown state"),
            };
            for (raw, score) in range(c, &key, zset)? {
                out.push(laravel_job(&raw, &key, zset, &score));
            }
        }
        Some(Backend::Sidekiq) => match state {
            "pending" => {
                let key = format!("queue:{queue}");
                for (raw, _) in range(c, &key, false)? {
                    out.push(sidekiq_job(&raw, &key, false, "", ""));
                }
            }
            "delayed" => {
                for (raw, sc) in range(c, "schedule", true)? {
                    out.push(sidekiq_job(&raw, "schedule", true, &sc, ""));
                }
            }
            "failed" => {
                for set in ["retry", "dead"] {
                    for (raw, sc) in range(c, set, true)? {
                        out.push(sidekiq_job(&raw, set, true, &sc, &format!("{set}/")));
                    }
                }
            }
            _ => {} // Sidekiq keeps running jobs per process, not per queue
        },
        Some(Backend::Bull) => {
            let b = |k: &str| format!("bull:{queue}:{k}");
            out = match state {
                "pending" => bull_jobs(c, queue, &b("wait"), false)?,
                "processing" => bull_jobs(c, queue, &b("active"), false)?,
                "delayed" => bull_jobs(c, queue, &b("delayed"), true)?,
                "failed" => bull_jobs(c, queue, &b("failed"), true)?,
                _ => bail!("unknown state"),
            };
        }
        _ => {}
    }
    out.truncate(LIST_MAX.max(MAX_ITEMS));
    Ok(out)
}

fn job_json(j: &Job, max: usize) -> Json {
    json!({"id": j.id, "label": j.label, "preview": preview(&j.body, max),
           "exception": j.exception.as_deref().map(|e| if max > PREVIEW { clip(e) } else { e.lines().next().unwrap_or("").chars().take(PREVIEW).collect() }),
           "at": j.at})
}

// -------------------------------------------------------------- overview

fn row(
    name: &str,
    pending: Option<i64>,
    processing: Option<i64>,
    delayed: Option<i64>,
    failed: Option<i64>,
) -> Json {
    json!({"name": name, "pending": pending, "processing": processing, "delayed": delayed, "failed": failed})
}

fn overview_redis(c: &mut Client, ctx: &Ctx) -> Result<Vec<Json>> {
    let mut rows = vec![];
    match ctx.backend {
        Some(Backend::LaravelRedis) => {
            let pre = format!("{}queues:", ctx.prefix);
            let mut names = BTreeSet::new();
            for k in scan_all(c, &format!("{}*", glob_escape(&pre)))? {
                if let Some(n) = k.strip_prefix(&pre) {
                    let n = [":delayed", ":reserved", ":notify"]
                        .iter()
                        .find_map(|s| n.strip_suffix(s))
                        .unwrap_or(n);
                    names.insert(n.to_string());
                }
            }
            for n in names {
                let k = format!("{pre}{n}");
                rows.push(row(
                    &n,
                    Some(len(c, "LLEN", &k)?),
                    Some(len(c, "ZCARD", &format!("{k}:reserved"))?),
                    Some(len(c, "ZCARD", &format!("{k}:delayed"))?),
                    None,
                ));
            }
        }
        Some(Backend::Sidekiq) => {
            let mut names = arr(&c.cmd(&["SMEMBERS", "queues"])?);
            names.sort();
            for n in names.iter().filter(|n| valid(n)) {
                rows.push(row(
                    n,
                    Some(len(c, "LLEN", &format!("queue:{n}"))?),
                    None,
                    None,
                    None,
                ));
            }
            let mut busy = 0;
            for p in arr(&c.cmd(&["SMEMBERS", "processes"])?).iter().take(50) {
                busy += len(c, "HLEN", &format!("{p}:work"))?;
            }
            let failed = len(c, "ZCARD", "retry")? + len(c, "ZCARD", "dead")?;
            rows.push(row(
                ALL,
                None,
                Some(busy),
                Some(len(c, "ZCARD", "schedule")?),
                Some(failed),
            ));
        }
        Some(Backend::Bull) => {
            let mut names: Vec<String> = scan_all(c, "bull:*:id")?
                .iter()
                .filter_map(|k| {
                    k.strip_prefix("bull:")?
                        .strip_suffix(":id")
                        .map(str::to_string)
                })
                .filter(|n| valid(n))
                .collect();
            names.sort();
            for n in names {
                let k = |x: &str| format!("bull:{n}:{x}");
                rows.push(row(
                    &n,
                    Some(len(c, "LLEN", &k("wait"))? + len(c, "LLEN", &k("paused"))?),
                    Some(len(c, "LLEN", &k("active"))?),
                    Some(len(c, "ZCARD", &k("delayed"))?),
                    Some(len(c, "ZCARD", &k("failed"))?),
                ));
            }
        }
        _ => {}
    }
    Ok(rows)
}

// ------------------------------------------------------------------- php

const PHP_FAILED_LIST: &str = r#"$a=app('queue.failer')->all(); $o=[]; foreach($a as $j){ if('@Q'!=='' && $j->queue!=='@Q') continue; $p=json_decode($j->payload,true)?:[]; $o[]=['id'=>(string)$j->id,'label'=>$p['displayName']??($p['job']??'job'),'body'=>(string)($p['data']['command']??json_encode($p['data']??null)),'exception'=>(string)$j->exception,'at'=>(string)$j->failed_at]; if(count($o)>=50)break;} return ['jobs'=>$o];"#;
const PHP_FAILED_ONE: &str = r#"$j=app('queue.failer')->find('@ID'); if(!$j) return ['jobs'=>[]]; $p=json_decode($j->payload,true)?:[]; return ['jobs'=>[['id'=>(string)$j->id,'label'=>$p['displayName']??($p['job']??'job'),'body'=>mb_substr((string)($p['data']['command']??json_encode($p['data']??null)),0,60000),'exception'=>mb_substr((string)$j->exception,0,60000),'at'=>(string)$j->failed_at]]];"#;
const PHP_FAILED_COUNTS: &str = r#"$c=[]; foreach(app('queue.failer')->all() as $j){ $c[$j->queue]=($c[$j->queue]??0)+1; } return $c;"#;
const PHP_DB_OVERVIEW: &str = r#"$t=config('queue.connections.database.table','jobs'); $r=[]; foreach(\Illuminate\Support\Facades\DB::table($t)->selectRaw('queue, count(*) as total, sum(case when reserved_at is not null then 1 else 0 end) as reserved, sum(case when reserved_at is null and available_at > ? then 1 else 0 end) as delayed',[time()])->groupBy('queue')->get() as $x){ $r[$x->queue]=['pending'=>(int)$x->total-(int)$x->reserved-(int)$x->delayed,'processing'=>(int)$x->reserved,'delayed'=>(int)$x->delayed]; } return $r;"#;
const PHP_DB_LIST: &str = r#"$t=config('queue.connections.database.table','jobs'); $q=\Illuminate\Support\Facades\DB::table($t)->where('queue','@Q'); '@S'==='processing' ? $q->whereNotNull('reserved_at') : ('@S'==='delayed' ? $q->whereNull('reserved_at')->where('available_at','>',time()) : $q->whereNull('reserved_at')->where('available_at','<=',time())); '@ID'!=='' && $q->where('id','@ID'); $o=[]; foreach($q->orderBy('id')->limit(50)->get() as $j){ $p=json_decode($j->payload,true)?:[]; $o[]=['id'=>(string)$j->id,'label'=>$p['displayName']??($p['job']??'job'),'body'=>(string)($p['data']['command']??json_encode($p['data']??null)),'at'=>(string)$j->available_at]; } return ['jobs'=>$o];"#;

/// Run PHP in the site through the Tinker engine; the result is the JSON between markers.
async fn php(site: &str, body: &str) -> Result<Json> {
    let code = format!("echo '@@Q'.json_encode((function(){{ {body} }})()).'@@Q';");
    let r = crate::tinker::run(site, &code).await;
    if r["ok"] != json!(true) {
        bail!(
            "{}",
            r["error"]
                .as_str()
                .or(r["output"].as_str())
                .unwrap_or("PHP failed")
        );
    }
    let out = r["output"].as_str().unwrap_or("");
    let j = out.split("@@Q").nth(1).ok_or_else(|| {
        anyhow!(
            "unexpected PHP output: {}",
            out.chars().take(200).collect::<String>()
        )
    })?;
    Ok(serde_json::from_str(j)?)
}

fn sub(code: &str, q: &str, state: &str, id: &str) -> String {
    code.replace("@Q", q)
        .replace("@S", state)
        .replace("@ID", id)
}

fn php_jobs(v: &Json, max: usize) -> Json {
    let rows: Vec<Json> = v["jobs"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|j| {
                    let ex = j["exception"].as_str().filter(|e| !e.is_empty());
                    json!({"id": j["id"], "label": j["label"], "at": j["at"],
                           "preview": preview(j["body"].as_str().unwrap_or(""), max),
                           "exception": ex.map(|e| if max > PREVIEW { clip(e) } else { e.lines().next().unwrap_or("").chars().take(PREVIEW).collect() })})
                })
                .collect()
        })
        .unwrap_or_default();
    json!(rows)
}

// ------------------------------------------------------------------ http

fn json_reply(status: StatusCode, v: Json) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}
fn err(status: StatusCode, msg: &str) -> Response<DumpsBody> {
    json_reply(status, json!({"error": msg}))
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
    let token = token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let query = req.uri().query().unwrap_or("").to_string();
    if method == Method::GET && path == "/queues" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let post = method == Method::POST;
    if post && !token {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let args: Json = if post {
        let b = req
            .into_body()
            .collect()
            .await
            .map(|c| c.to_bytes())
            .unwrap_or_else(|_| Bytes::new());
        serde_json::from_slice(&b).unwrap_or(Json::Null)
    } else {
        let g = |n: &str| param(&query, n).map_or(Json::Null, Json::String);
        json!({"site": g("site"), "queue": g("queue"), "state": g("state"), "id": g("id")})
    };
    route(&method, &path, &args, token).await
}

async fn route(method: &Method, path: &str, a: &Json, token: bool) -> Response<DumpsBody> {
    if (method, path) == (&Method::GET, "/queues/sites.json") {
        let rows = tokio::task::spawn_blocking(|| {
            all_ctx().into_iter().map(|c| json!({"site": c.name, "backend": c.backend.map(Backend::name), "note": c.note, "port": c.port})).collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        return json_reply(StatusCode::OK, json!(rows));
    }
    let g = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let (site, queue, state, id) = (g("site"), g("queue"), g("state"), g("id"));
    if !["", "pending", "processing", "delayed", "failed"].contains(&state.as_str())
        || ![&queue, &id].iter().all(|x| x.is_empty() || valid(x))
    {
        return err(StatusCode::BAD_REQUEST, "bad queue, state or id");
    }
    let name = site.clone();
    let Some(ctx) =
        tokio::task::spawn_blocking(move || all_ctx().into_iter().find(|c| c.name == name))
            .await
            .ok()
            .flatten()
    else {
        return err(StatusCode::BAD_REQUEST, "unknown site");
    };
    let Some(backend) = ctx.backend else {
        return err(StatusCode::BAD_REQUEST, &ctx.note);
    };
    let needs_php = backend == Backend::LaravelDb || (backend.laravel() && state == "failed");
    if needs_php && !token && !matches!(path, "/queues/overview.json") {
        return err(
            StatusCode::FORBIDDEN,
            "this reads through the app (needs the access token)",
        );
    }
    let fail = |e: anyhow::Error| err(StatusCode::BAD_GATEWAY, &format!("{e:#}"));
    let ok = |m: String| json_reply(StatusCode::OK, json!({"ok": true, "message": m}));

    let res: Result<Response<DumpsBody>> = async {
        Ok(match (method.as_str(), path) {
            ("GET", "/queues/overview.json") => {
                let mut rows = if backend == Backend::LaravelDb {
                    if !token {
                        return Ok(json_reply(StatusCode::OK, json!({"rows": [], "needs_token": true})));
                    }
                    let v = php(&site, PHP_DB_OVERVIEW).await?;
                    v.as_object().map(|m| m.iter().map(|(k, x)| row(k, x["pending"].as_i64(), x["processing"].as_i64(), x["delayed"].as_i64(), Some(0))).collect()).unwrap_or_default()
                } else {
                    with_redis(&ctx, |c, ctx| overview_redis(c, ctx)).await?
                };
                if backend.laravel() && token {
                    let counts = php(&site, PHP_FAILED_COUNTS).await?;
                    for (q, n) in counts.as_object().into_iter().flatten() {
                        match rows.iter_mut().find(|r: &&mut Json| r["name"] == json!(q)) {
                            Some(r) => r["failed"] = n.clone(),
                            None => rows.push(row(q, Some(0), Some(0), Some(0), n.as_i64())),
                        }
                    }
                }
                json_reply(StatusCode::OK, json!({"rows": rows, "backend": backend.name(), "needs_token": backend.laravel() && !token}))
            }
            ("GET", "/queues/jobs.json") | ("GET", "/queues/job.json") => {
                let one = path.ends_with("/job.json");
                let max = if one { DETAIL } else { PREVIEW };
                if needs_php {
                    let v = if state == "failed" {
                        php(&site, &if one { sub(PHP_FAILED_ONE, "", "", &id) } else { sub(PHP_FAILED_LIST, &queue, "", "") }).await?
                    } else {
                        php(&site, &sub(PHP_DB_LIST, &queue, &state, if one { &id } else { "" })).await?
                    };
                    let l = php_jobs(&v, max);
                    return Ok(if one { json_reply(StatusCode::OK, l[0].clone()) } else { json_reply(StatusCode::OK, l) });
                }
                let (q, st) = (queue.clone(), state.clone());
                let list = with_redis(&ctx, move |c, ctx| jobs(c, ctx, &q, &st)).await?;
                if one {
                    match list.iter().find(|j| j.id == id) {
                        Some(j) => json_reply(StatusCode::OK, job_json(j, max)),
                        None => err(StatusCode::NOT_FOUND, "that job is gone"),
                    }
                } else {
                    json_reply(StatusCode::OK, json!(list.iter().take(LIST_MAX).map(|j| job_json(j, max)).collect::<Vec<_>>()))
                }
            }
            ("POST", "/queues/retry") | ("POST", "/queues/delete") => {
                let retry = path.ends_with("/retry");
                if id.is_empty() {
                    bail!("missing job id");
                }
                if backend == Backend::LaravelDb && state != "failed" && retry {
                    bail!("only failed jobs can be retried");
                }
                if backend.laravel() && state == "failed" || backend == Backend::LaravelDb && !retry {
                    let code = if state != "failed" {
                        sub(r#"\Illuminate\Support\Facades\DB::table(config('queue.connections.database.table','jobs'))->where('id','@ID')->delete(); return 'deleted';"#, "", "", &id)
                    } else if retry {
                        sub("\\Illuminate\\Support\\Facades\\Artisan::call('queue:retry',['id'=>['@ID']]); return trim(\\Illuminate\\Support\\Facades\\Artisan::output());", "", "", &id)
                    } else {
                        sub("\\Illuminate\\Support\\Facades\\Artisan::call('queue:forget',['id'=>'@ID']); return trim(\\Illuminate\\Support\\Facades\\Artisan::output());", "", "", &id)
                    };
                    ok(php(&site, &code).await?.as_str().unwrap_or("done").to_string())
                } else {
                    let (q, st) = (queue.clone(), state.clone());
                    let msg = with_redis(&ctx, move |c, ctx| {
                        let j = jobs(c, ctx, &q, &st)?.into_iter().find(|j| j.id == id).ok_or_else(|| anyhow!("that job is gone"))?;
                        act_redis(c, ctx, &q, &j, retry)
                    })
                    .await?;
                    ok(msg)
                }
            }
            ("POST", "/queues/flush") => {
                if a["confirm"] != json!(true) {
                    bail!("flush needs confirmation");
                }
                if backend.laravel() {
                    ok(php(&site, "\\Illuminate\\Support\\Facades\\Artisan::call('queue:flush'); return trim(\\Illuminate\\Support\\Facades\\Artisan::output());").await?.as_str().unwrap_or("flushed").to_string())
                } else {
                    let q = queue.clone();
                    ok(with_redis(&ctx, move |c, ctx| flush_redis(c, ctx, &q)).await?)
                }
            }
            _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
        })
    }
    .await;
    res.unwrap_or_else(fail)
}

/// Connect to the site's Redis and run `f` off the async threads.
async fn with_redis<T: Send + 'static>(
    ctx: &Ctx,
    f: impl FnOnce(&mut Client, &Ctx) -> Result<T> + Send + 'static,
) -> Result<T> {
    let c = Ctx {
        name: ctx.name.clone(),
        backend: ctx.backend,
        note: ctx.note.clone(),
        port: ctx.port,
        prefix: ctx.prefix.clone(),
    };
    tokio::task::spawn_blocking(move || {
        let port = c.port.ok_or_else(|| anyhow!("{}", c.note))?;
        f(&mut Client::connect(port)?, &c)
    })
    .await?
}

// ------------------------------------------------------------------ acts

fn act_redis(c: &mut Client, ctx: &Ctx, queue: &str, j: &Job, retry: bool) -> Result<String> {
    if j.raw.len() >= MAX_VALUE {
        bail!("that payload is too large to act on safely");
    }
    let remove = |c: &mut Client| -> Result<i64> {
        let args: Vec<&str> = if j.zset {
            vec!["ZREM", &j.key, &j.raw]
        } else {
            vec!["LREM", &j.key, "1", &j.raw]
        };
        Ok(int(&c.cmd(&args)?))
    };
    let state_failed = j.key.ends_with(":failed") || j.key == "retry" || j.key == "dead";
    if retry {
        if !state_failed {
            bail!("only failed jobs can be retried");
        }
        match ctx.backend {
            Some(Backend::Sidekiq) => {
                let to = j.retry_to.clone().unwrap_or_else(|| "queue:default".into());
                if remove(c)? == 0 {
                    bail!("that job is gone");
                }
                c.cmd(&["LPUSH", &to, &j.raw])?;
            }
            _ => {
                let jk = format!("bull:{queue}:{}", j.raw);
                if remove(c)? == 0 {
                    bail!("that job is gone");
                }
                c.cmd(&[
                    "HDEL",
                    &jk,
                    "failedReason",
                    "finishedOn",
                    "processedOn",
                    "returnvalue",
                ])?;
                c.cmd(&["RPUSH", &format!("bull:{queue}:wait"), &j.raw])?;
            }
        }
        return Ok("Queued for retry.".into());
    }
    if remove(c)? == 0 {
        bail!("that job is gone");
    }
    if ctx.backend == Some(Backend::Bull) {
        c.cmd(&[
            "DEL",
            &format!("bull:{queue}:{}", j.raw),
            &format!("bull:{queue}:{}:logs", j.raw),
        ])?;
    }
    Ok("Deleted.".into())
}

fn flush_redis(c: &mut Client, ctx: &Ctx, queue: &str) -> Result<String> {
    match ctx.backend {
        Some(Backend::Sidekiq) => {
            c.cmd(&["DEL", "retry", "dead"])?;
        }
        Some(Backend::Bull) => {
            if queue.is_empty() {
                bail!("pick a queue");
            }
            let fk = format!("bull:{queue}:failed");
            for id in arr(&c.cmd(&["ZRANGE", &fk, "0", "999"])?) {
                c.cmd(&[
                    "DEL",
                    &format!("bull:{queue}:{id}"),
                    &format!("bull:{queue}:{id}:logs"),
                ])?;
            }
            c.cmd(&["DEL", &fk])?;
        }
        _ => bail!("nothing to flush"),
    }
    Ok("Failed jobs flushed.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(kv: &[(&str, &str)]) -> BTreeMap<String, String> {
        kv.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn backend_is_detected_from_the_site_files() {
        assert_eq!(
            detect(true, "", "", &env(&[("QUEUE_CONNECTION", "redis")])).0,
            Some(Backend::LaravelRedis)
        );
        assert_eq!(
            detect(true, "", "", &env(&[("QUEUE_CONNECTION", "database")])).0,
            Some(Backend::LaravelDb)
        );
        let (b, note) = detect(true, "", "", &env(&[]));
        assert!(b.is_none() && note.contains("sync"));
        assert_eq!(
            detect(false, "gem 'sidekiq'", "", &env(&[])).0,
            Some(Backend::Sidekiq)
        );
        assert_eq!(
            detect(false, "", r#"{"dependencies":{"bullmq":"^5"}}"#, &env(&[])).0,
            Some(Backend::Bull)
        );
        assert!(detect(false, "", "{}", &env(&[])).0.is_none());
    }

    #[test]
    fn redis_port_comes_from_env_and_must_be_a_known_instance() {
        let k = [
            Instance {
                name: "a".into(),
                engine: "redis".into(),
                port: 6380,
            },
            Instance {
                name: "b".into(),
                engine: "redis".into(),
                port: 6381,
            },
        ];
        assert_eq!(pick_port(&k, &env(&[("REDIS_PORT", "6381")])), Some(6381));
        assert_eq!(
            pick_port(&k, &env(&[("REDIS_URL", "redis://:pw@localhost:6381/0")])),
            Some(6381)
        );
        assert_eq!(pick_port(&k, &env(&[("REDIS_PORT", "1")])), Some(6380));
        assert_eq!(
            pick_port(&k, &env(&[("REDIS_HOST", "cache.prod.example")])),
            None
        );
    }

    #[test]
    fn laravel_prefix_follows_app_name() {
        assert_eq!(
            laravel_prefix(&env(&[("APP_NAME", "My App!")])),
            "my_app_database_"
        );
        assert_eq!(laravel_prefix(&env(&[])), "laravel_database_");
        assert_eq!(laravel_prefix(&env(&[("REDIS_PREFIX", "x:")])), "x:");
    }

    #[test]
    fn secrets_are_masked_in_json_and_in_serialized_php() {
        let p = preview(
            r#"{"password":"hunter2","user":{"api_token":"abc","name":"Ann"}}"#,
            500,
        );
        assert!(
            !p.contains("hunter2") && !p.contains("abc") && p.contains("Ann"),
            "{p}"
        );
        let php = r#"O:8:"SendMail":2:{s:5:"email";s:7:"a@b.com";s:8:"password";s:7:"hunter2";}"#;
        let m = mask_serialized(php);
        assert_eq!(
            m,
            r#"O:8:"SendMail":2:{s:5:"email";s:7:"a@b.com";s:8:"password";s:7:"***";}"#
        );
        // a lying length must not panic or eat the rest
        assert_eq!(
            mask_serialized(r#"s:8:"password";s:999:"x";"#),
            r#"s:8:"password";s:999:"x";"#
        );
    }

    #[test]
    fn previews_are_truncated() {
        let p = preview(&"é".repeat(1000), 10);
        assert_eq!(p.chars().count(), 11);
    }

    #[test]
    fn laravel_and_sidekiq_payloads_become_jobs() {
        let j = laravel_job(
            r#"{"uuid":"u1","displayName":"App\\Jobs\\Ship","data":{"command":"O:1:\"X\":0:{}"}}"#,
            "q",
            false,
            "",
        );
        assert_eq!((j.id.as_str(), j.label.as_str()), ("u1", "App\\Jobs\\Ship"));
        let s = sidekiq_job(
            r#"{"jid":"abc","class":"Hard","queue":"mail","args":[1],"error_class":"Boom","error_message":"x"}"#,
            "retry",
            true,
            "1",
            "retry/",
        );
        assert_eq!(
            (s.id.as_str(), s.retry_to.as_deref()),
            ("retry/abc", Some("queue:mail"))
        );
        assert_eq!(s.exception.as_deref(), Some("Boom: x"));
    }

    #[test]
    fn ids_and_queue_names_are_restricted() {
        assert!(valid("retry/abc-123") && valid("emails") && valid("a:b"));
        assert!(!valid("a'b") && !valid("") && !valid("x\n") && !valid("$(x)"));
    }
}
