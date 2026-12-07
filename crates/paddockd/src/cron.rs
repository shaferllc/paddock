//! Cron monitor: `http://127.0.0.1:9912/cron`. A Healthchecks-style view of every
//! scheduled job Paddock knows about:
//!
//! * **scheduler jobs**: each site's `schedule:run` (see [`crate::schedule`]),
//!   with the site's `schedule:list` tasks and a next run;
//! * **ping jobs**: anything that curls `/cron/ping/<slug>[/start|/fail]`.
//!
//! Every job keeps a ring of its last [`RING`] runs (output tail capped at
//! [`TAIL_MAX`], secret-looking values masked *before* storing), persisted to
//! `~/.paddock/state/cron.json` (0600). A job with an expected cadence (the
//! scheduler's every minute, or a cron expression set on a ping job) is flagged
//! **missed** when an expected run did not happen.
//!
//! Security: the ping endpoint only records, so it needs no token, but it is
//! loopback-only, refuses browsers (the dumps listener guard: no `Origin`, no
//! cross-site `Sec-Fetch-Site`), accepts at most [`MAX_JOBS`] jobs and 8 KB bodies.
//! Anything that executes or deletes (run now, refresh tasks, expected cadence,
//! forget) needs the `x-paddock-tinker` token.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use chrono::{Datelike, Duration as Dur, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::workers::{RunRecord, ScheduleInfo, ScheduleTask};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::dumps::DumpsBody;
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("cron.html");
pub const RING: usize = 50;
pub const MAX_JOBS: usize = 256;
pub const TAIL_MAX: usize = 8 * 1024;
/// Runs older than this many keep only a short tail (bounds the state file).
const FULL_TAIL_RUNS: usize = 10;
const OLD_TAIL: usize = 512;
const MAX_BODY: usize = 8 * 1024;

pub fn handles(path: &str) -> bool {
    path == "/cron" || path == "/cron.json" || path.starts_with("/cron/")
}

/// Viewer (browser) paths; the ping endpoint is for scripts and is not one.
pub fn viewer(path: &str) -> bool {
    handles(path) && !path.starts_with("/cron/ping/")
}

// ---- cron expressions ------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Cron {
    min: u64,
    hour: u32,
    dom: u32,
    month: u16,
    dow: u8,
    dom_star: bool,
    dow_star: bool,
}

fn field(s: &str, lo: u32, hi: u32) -> Option<u64> {
    let mut bits = 0u64;
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => (r, st.parse::<u32>().ok().filter(|n| *n > 0)?),
            None => (part, 1),
        };
        let (a, b) = if range == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            (a.parse().ok()?, b.parse().ok()?)
        } else {
            let a: u32 = range.parse().ok()?;
            (a, if part.contains('/') { hi } else { a })
        };
        if a < lo || b > hi || a > b {
            return None;
        }
        let mut v = a;
        while v <= b {
            bits |= 1 << v;
            v += step;
        }
    }
    (bits != 0).then_some(bits)
}

impl Cron {
    /// Standard 5-field cron (numbers, `*`, lists, ranges, steps) and the `@hourly`
    /// family. Month/weekday names are not supported (Laravel prints numbers).
    pub fn parse(expr: &str) -> Option<Cron> {
        let e = match expr.trim() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            o => o,
        };
        let f: Vec<&str> = e.split_whitespace().collect();
        let [m, h, dom, mon, dow] = f[..] else {
            return None;
        };
        let mut dow_bits = field(dow, 0, 7)?;
        if dow_bits & 0x80 != 0 {
            dow_bits = (dow_bits | 1) & 0x7f; // 7 is Sunday too
        }
        Some(Cron {
            min: field(m, 0, 59)?,
            hour: field(h, 0, 23)? as u32,
            dom: field(dom, 1, 31)? as u32,
            month: field(mon, 1, 12)? as u16,
            dow: dow_bits as u8,
            dom_star: dom.starts_with('*'),
            dow_star: dow.starts_with('*'),
        })
    }

    fn day_ok(&self, t: &NaiveDateTime) -> bool {
        let d = self.dom >> t.day() & 1 == 1;
        let w = self.dow >> t.weekday().num_days_from_sunday() & 1 == 1;
        // Vixie cron: both restricted means either may match.
        if self.dom_star || self.dow_star {
            d && w
        } else {
            d || w
        }
    }

    /// The first matching minute strictly after `t`.
    pub fn next_after(&self, t: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut t = t.with_second(0)?.with_nanosecond(0)? + Dur::minutes(1);
        for _ in 0..50_000 {
            if self.month >> t.month() & 1 == 0 {
                let (y, m) = (t.year() + (t.month() == 12) as i32, t.month() % 12 + 1);
                t = NaiveDate::from_ymd_opt(y, m, 1)?.and_hms_opt(0, 0, 0)?;
            } else if !self.day_ok(&t) {
                t = (t.date() + Dur::days(1)).and_hms_opt(0, 0, 0)?;
            } else if self.hour >> t.hour() & 1 == 0 {
                t = t.date().and_hms_opt(t.hour(), 0, 0)? + Dur::hours(1);
            } else if self.min >> t.minute() & 1 == 0 {
                t += Dur::minutes(1);
            } else {
                return Some(t);
            }
        }
        None
    }
}

/// Next run after unix time `ts` of `expr`, in the machine's local time (what cron does).
pub fn next_run(expr: &str, ts: i64) -> Option<i64> {
    let local = Local.timestamp_opt(ts, 0).single()?.naive_local();
    let next = Cron::parse(expr)?.next_after(local)?;
    Some(Local.from_local_datetime(&next).earliest()?.timestamp())
}

pub struct Missed {
    pub slot: i64,
    pub count: u32,
}

/// Expected runs after `baseline` (the last run, or when the job was armed) whose
/// grace period is already over at `now`. `next(t)` is the next scheduled time
/// after `t`. Grace is a tenth of the gap between runs, clamped to 90 s - 15 min.
pub fn missed(next: impl Fn(i64) -> Option<i64>, baseline: i64, now: i64) -> Option<Missed> {
    let mut slot = next(baseline)?;
    let gap = next(slot).map_or(60, |n| n - slot);
    let grace = (gap / 10).clamp(90, 900);
    let (mut first, mut count) = (None, 0u32);
    while slot + grace < now && count < 99 {
        first.get_or_insert(slot);
        count += 1;
        match next(slot) {
            Some(n) => slot = n,
            None => break,
        }
    }
    first.map(|slot| Missed { slot, count })
}

/// Runs are timestamped to the second but slots to the minute: round to the nearest
/// minute so a run a hair early still counts for its slot.
fn round_min(ts: i64) -> i64 {
    (ts + 30) / 60 * 60
}

// ---- secrets ----------------------------------------------------------------------------

const SECRET_KEYS: [&str; 12] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "authorization",
    "private_key",
    "access_key",
    "credential",
    "dsn",
];

fn secret_word(w: &str) -> bool {
    let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-');
    [
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xoxa-",
    ]
    .iter()
    .any(|p| w.starts_with(p))
        || (w.len() == 20
            && w.starts_with("AKIA")
            && w.bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()))
        || (w.len() > 30 && w.starts_with("eyJ") && w.matches('.').count() == 2)
}

/// Replace the value of `key=value` / `"key":"value"` / `Authorization: Bearer x`, the
/// password in `scheme://user:pass@host`, and well-known token shapes with `***`.
pub(crate) fn mask_line(line: &str) -> String {
    let lower = line.to_ascii_lowercase(); // same byte length as `line`
    let (b, lb) = (line.as_bytes(), lower.as_bytes());
    let is_stop = |c: u8| c.is_ascii_whitespace() || b"\"',&;}<>".contains(&c);
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    'outer: while i < b.len() {
        for k in SECRET_KEYS {
            if lb[i..].starts_with(k.as_bytes()) && !(i > 0 && lb[i - 1].is_ascii_alphabetic()) {
                let mut j = i + k.len();
                while j < b.len() && (lb[j].is_ascii_alphanumeric() || b"_-".contains(&lb[j])) {
                    j += 1;
                }
                while j < b.len() && (b"\"' ".contains(&b[j])) {
                    j += 1;
                }
                if j < b.len() && (b[j] == b'=' || b[j] == b':') {
                    j += 1;
                    while j < b.len() && (b"\"' ".contains(&b[j])) {
                        j += 1;
                    }
                    let mut e = j;
                    while e < b.len() && !is_stop(b[e]) {
                        e += 1;
                    }
                    // `Bearer <token>`: the scheme word is not the secret.
                    if matches!(&lower[j..e], "bearer" | "basic" | "token")
                        && b.get(e) == Some(&b' ')
                    {
                        j = e + 1;
                        e = j;
                        while e < b.len() && !is_stop(b[e]) {
                            e += 1;
                        }
                    }
                    if e > j {
                        out.push_str(&line[i..j]);
                        out.push_str("***");
                        i = e;
                        continue 'outer;
                    }
                }
            }
        }
        if lb[i..].starts_with(b"://") {
            if let Some(at) = line[i + 3..]
                .find('@')
                .filter(|a| !line[i + 3..i + 3 + a].contains('/'))
            {
                let cred = &line[i + 3..i + 3 + at];
                if let Some(colon) = cred.find(':') {
                    out.push_str(&line[i..i + 3 + colon + 1]);
                    out.push_str("***");
                    i += 3 + at;
                    continue;
                }
            }
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    // Whole-token shapes.
    out.split(' ')
        .map(|w| if secret_word(w) { "***" } else { w })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Mask, then keep the last [`TAIL_MAX`] bytes (on a char boundary).
pub(crate) fn mask_tail(text: &str) -> String {
    let masked = text.lines().map(mask_line).collect::<Vec<_>>().join("\n");
    if masked.len() <= TAIL_MAX {
        return masked;
    }
    let mut from = masked.len() - TAIL_MAX;
    while !masked.is_char_boundary(from) {
        from += 1;
    }
    masked[from..].to_string()
}

// ---- jobs and the run ring --------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Run {
    /// Unix seconds the run started.
    pub at: i64,
    pub duration_ms: Option<u64>,
    /// `ok` | `failed` | `timeout` | `error` | `lost` (a `/start` ping that never finished).
    pub status: String,
    pub exit: Option<i32>,
    pub tail: String,
    /// `scheduler` | `manual` | `ping`.
    pub source: String,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Job {
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub ping: bool,
    /// Expected cadence of a ping job (cron expression); empty means "not watched".
    #[serde(default)]
    pub expr: Option<String>,
    /// When the cadence started being watched (unix s).
    #[serde(default)]
    pub armed: i64,
    /// Ping state machine: set by `/start`, cleared by success or failure.
    #[serde(default)]
    pub started_ms: Option<i64>,
    #[serde(default)]
    pub runs: VecDeque<Run>,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub failed: u64,
}

impl Job {
    pub fn record(&mut self, run: Run) {
        self.total += 1;
        if run.status != "ok" {
            self.failed += 1;
        }
        self.runs.push_back(run);
        while self.runs.len() > RING {
            self.runs.pop_front();
        }
        let n = self.runs.len();
        for r in self.runs.iter_mut().take(n.saturating_sub(FULL_TAIL_RUNS)) {
            if r.tail.len() > OLD_TAIL {
                let mut cut = OLD_TAIL;
                while !r.tail.is_char_boundary(cut) {
                    cut -= 1;
                }
                r.tail.truncate(cut);
            }
        }
    }

    /// Consecutive non-ok runs, newest first.
    pub fn streak(&self) -> usize {
        self.runs
            .iter()
            .rev()
            .take_while(|r| r.status != "ok")
            .count()
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ping {
    Start,
    Ok,
    Fail,
}

pub fn valid_slug(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// `slug`, `slug/start`, `slug/fail` (the part after `/cron/ping/`).
pub fn parse_ping(rest: &str) -> Option<(&str, Ping)> {
    let (slug, kind) = match rest.split_once('/') {
        None => (rest, Ping::Ok),
        Some((s, "start")) => (s, Ping::Start),
        Some((s, "fail")) => (s, Ping::Fail),
        Some(_) => return None,
    };
    valid_slug(slug).then_some((slug, kind))
}

#[derive(Default, Serialize, Deserialize)]
pub struct Store {
    pub jobs: BTreeMap<String, Job>,
}

impl Store {
    /// The ping state machine: `/start` opens a run (an unfinished earlier one is
    /// recorded as `lost`), success/`/fail` closes it with a duration, and a bare
    /// success with no start is an instant run.
    pub fn ping(
        &mut self,
        slug: &str,
        kind: Ping,
        body: &str,
        now_ms: i64,
    ) -> Result<(), &'static str> {
        let id = format!("ping:{slug}");
        if !self.jobs.contains_key(&id) && self.jobs.len() >= MAX_JOBS {
            return Err("too many cron jobs");
        }
        let job = self.jobs.entry(id).or_insert_with(|| Job {
            ping: true,
            armed: now_ms / 1000,
            ..Default::default()
        });
        let tail = mask_tail(body);
        let run = |at: i64, duration_ms: Option<u64>, status: &str, tail: String| Run {
            at,
            duration_ms,
            status: status.into(),
            exit: None,
            tail,
            source: "ping".into(),
        };
        match kind {
            Ping::Start => {
                if let Some(prev) = job.started_ms.replace(now_ms) {
                    let r = run(
                        prev / 1000,
                        None,
                        "lost",
                        "started, but never reported success or failure".into(),
                    );
                    job.record(r);
                }
            }
            Ping::Ok | Ping::Fail => {
                let started = job.started_ms.take();
                let dur = started.map(|s| (now_ms - s).max(0) as u64);
                let r = run(
                    started.unwrap_or(now_ms) / 1000,
                    dur,
                    if kind == Ping::Ok { "ok" } else { "failed" },
                    tail,
                );
                job.record(r);
            }
        }
        Ok(())
    }
}

// ---- shared state -----------------------------------------------------------------------

static STORE: Mutex<Option<Store>> = Mutex::new(None);
static SCHED: Mutex<Vec<ScheduleInfo>> = Mutex::new(Vec::new());
static ARMED: Mutex<BTreeMap<String, i64>> = Mutex::new(BTreeMap::new());
static TASKS: Mutex<BTreeMap<String, (Vec<ScheduleTask>, Option<String>)>> =
    Mutex::new(BTreeMap::new());
static REQS: Mutex<BTreeSet<(String, bool)>> = Mutex::new(BTreeSet::new());
static NOTES: Mutex<BTreeMap<String, (i64, String)>> = Mutex::new(BTreeMap::new());
static BOOT: OnceLock<i64> = OnceLock::new();

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn file() -> Option<std::path::PathBuf> {
    // Unit tests share the process with the real `$HOME`: keep them in memory.
    if cfg!(test) {
        return None;
    }
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("cron.json"))
}

/// Run `f` on the store (loaded from disk on first use); `save` rewrites the file after.
fn locked<T>(save: bool, f: impl FnOnce(&mut Store) -> T) -> T {
    let mut g = STORE.lock().unwrap_or_else(|p| p.into_inner());
    let s = g.get_or_insert_with(|| {
        BOOT.get_or_init(now);
        file()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    });
    let out = f(s);
    if save {
        if let (Some(p), Ok(bytes)) = (file(), serde_json::to_vec(&*s)) {
            let _ = crate::pulse::write_private(&p, &bytes);
        }
    }
    out
}

fn with_store<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    locked(true, f)
}

fn read_store<T>(f: impl FnOnce(&Store) -> T) -> T {
    locked(false, |s| f(s))
}

/// Called by the scheduler when a `schedule:run` finishes.
pub fn record_scheduler(site: &str, rec: &RunRecord, manual: bool) {
    let run = Run {
        at: rec.at,
        duration_ms: Some(rec.duration_ms),
        status: rec.status.clone(),
        exit: rec.exit,
        tail: mask_tail(&rec.tail.join("\n")),
        source: if manual { "manual" } else { "scheduler" }.into(),
    };
    with_store(|s| {
        s.jobs
            .entry(format!("sched:{site}"))
            .or_insert_with(|| Job {
                site: Some(site.to_string()),
                ..Default::default()
            })
            .record(run)
    });
}

/// Called by the daemon feed: the current scheduler state of every site with one.
pub fn publish(infos: Vec<ScheduleInfo>) {
    let mut armed = ARMED.lock().unwrap_or_else(|p| p.into_inner());
    armed.retain(|s, _| infos.iter().any(|i| &i.site == s && i.enabled));
    for i in infos.iter().filter(|i| i.enabled) {
        armed.entry(i.site.clone()).or_insert_with(now);
    }
    *SCHED.lock().unwrap_or_else(|p| p.into_inner()) = infos;
}

pub fn publish_tasks(site: &str, tasks: Vec<ScheduleTask>, err: Option<String>) {
    TASKS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(site.to_string(), (tasks, err));
}

pub fn note(site: &str, msg: String) {
    NOTES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(site.to_string(), (now(), msg));
}

/// Pending token-gated requests from the page: `(site, true)` = run now,
/// `(site, false)` = refresh the task list.
pub fn take_requests() -> Vec<(String, bool)> {
    std::mem::take(&mut *REQS.lock().unwrap_or_else(|p| p.into_inner()))
        .into_iter()
        .collect()
}

// ---- the page's data --------------------------------------------------------------------

fn last_json(r: &Run) -> Value {
    json!({"at": r.at, "duration_ms": r.duration_ms, "status": r.status, "exit": r.exit, "source": r.source})
}

#[derive(Default)]
struct Ctx<'a> {
    sched: &'a [ScheduleInfo],
    tasks: BTreeMap<String, (Vec<ScheduleTask>, Option<String>)>,
    armed: BTreeMap<String, i64>,
    notes: BTreeMap<String, (i64, String)>,
    boot: i64,
    now: i64,
}

fn view(store: &Store, c: &Ctx) -> Value {
    let mut jobs: Vec<Value> = Vec::new();
    let miss = |expr: &str, last: Option<&Run>, armed: i64, busy: bool| {
        if busy || Cron::parse(expr).is_none() {
            return Value::Null;
        }
        let baseline = last.map_or(armed, |r| round_min(r.at).max(armed));
        match missed(|t| next_run(expr, t), baseline, c.now) {
            Some(m) => json!({"slot": m.slot, "count": m.count}),
            None => Value::Null,
        }
    };
    for i in c.sched.iter().filter(|i| i.enabled || i.runs > 0) {
        let id = format!("sched:{}", i.site);
        let job = store.jobs.get(&id);
        let last = job.and_then(|j| j.runs.back());
        let armed = c.armed.get(&i.site).copied().unwrap_or(c.now).max(c.boot);
        let (tasks, terr) = c.tasks.get(&i.site).cloned().unwrap_or_default();
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|t| json!({"expression": t.expression, "command": t.command, "next_due": t.next_due, "next_run": next_run(&t.expression, c.now)}))
            .collect();
        let note = c
            .notes
            .get(&i.site)
            .filter(|(at, _)| c.now - at < 60)
            .map(|(_, m)| m.clone());
        jobs.push(json!({
            "id": id, "kind": "scheduler", "site": i.site, "label": format!("{} · schedule:run", i.site),
            "enabled": i.enabled, "running": i.running, "expr": "* * * * *", "next_run": i.next_run,
            "last": last.map(last_json).or_else(|| i.last.as_ref().map(|l| json!({"at": l.at, "duration_ms": l.duration_ms, "status": l.status, "exit": l.exit, "source": "scheduler"}))),
            "total": job.map_or(i.runs, |j| j.total), "failed": job.map_or(0, |j| j.failed), "streak": job.map_or(0, Job::streak),
            "missed": if i.enabled { miss("* * * * *", last, armed, i.running) } else { Value::Null },
            "skipped": i.skipped, "timeout_secs": i.timeout_secs, "tasks": tasks, "tasks_error": terr, "note": note, "ping_fed": false,
        }));
    }
    for (id, j) in store.jobs.iter().filter(|(_, j)| j.ping) {
        let last = j.runs.back();
        let expr = j.expr.as_deref().filter(|e| !e.is_empty());
        let armed = j.armed.max(c.boot);
        jobs.push(json!({
            "id": id, "kind": "ping", "site": null, "label": id.trim_start_matches("ping:"),
            "enabled": true, "running": j.started_ms.is_some(), "started_ms": j.started_ms,
            "expr": expr, "next_run": expr.and_then(|e| next_run(e, c.now)),
            "last": last.map(last_json), "total": j.total, "failed": j.failed, "streak": j.streak(),
            "missed": expr.map_or(Value::Null, |e| miss(e, last, armed, j.started_ms.is_some())),
            "tasks": [], "ping_fed": true,
        }));
    }
    // Failing and missed first, then by label.
    let rank = |v: &Value| {
        if v["streak"].as_u64().unwrap_or(0) > 0 {
            0
        } else if v["missed"].is_null() {
            2
        } else {
            1
        }
    };
    jobs.sort_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["label"].as_str().cmp(&b["label"].as_str()))
    });
    json!({"jobs": jobs, "now": c.now, "ring": RING, "max_jobs": MAX_JOBS, "sites": c.sched.iter().map(|i| &i.site).collect::<Vec<_>>()})
}

fn snapshot() -> Value {
    let sched = SCHED.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let c = Ctx {
        sched: &sched,
        tasks: TASKS.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        armed: ARMED.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        notes: NOTES.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        boot: *BOOT.get_or_init(now),
        now: now(),
    };
    read_store(|s| view(s, &c))
}

// ---- HTTP -------------------------------------------------------------------------------

fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| {
            percent_encoding::percent_decode_str(v)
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
    let plain = |s: StatusCode, m: &'static str| reply(s, "text/plain", m);
    let j = |v: Value| reply(StatusCode::OK, "application/json", &v.to_string());
    let (method, path, query) = (
        req.method().clone(),
        req.uri().path().to_string(),
        req.uri().query().unwrap_or("").to_string(),
    );

    // The ping endpoint: scripts, not browsers. The listener already refused foreign
    // Hosts, `Origin` and cross-site fetches; it only records.
    if let Some(rest) = path.strip_prefix("/cron/ping/") {
        if method != Method::GET && method != Method::POST {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "GET or POST");
        }
        let Some((slug, kind)) = parse_ping(rest) else {
            return plain(
                StatusCode::BAD_REQUEST,
                "slug must be 1-64 of a-z 0-9 - _, optionally followed by /start or /fail",
            );
        };
        let slug = slug.to_string();
        let body = match Limited::new(req.into_body(), MAX_BODY).collect().await {
            Ok(b) => String::from_utf8_lossy(&b.to_bytes()).into_owned(),
            Err(_) => return plain(StatusCode::PAYLOAD_TOO_LARGE, "body over 8 KB"),
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        return match with_store(|s| s.ping(&slug, kind, &body, now_ms)) {
            Ok(()) => plain(StatusCode::OK, "OK"),
            Err(e) => plain(StatusCode::TOO_MANY_REQUESTS, e),
        };
    }

    if !same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let token = token_ok(hdr("x-paddock-tinker").as_deref());
    match (&method, path.as_str()) {
        (&Method::GET, "/cron") => reply(StatusCode::OK, "text/html; charset=utf-8", PAGE),
        (&Method::GET, "/cron.json") => j(snapshot()),
        (&Method::GET, "/cron/runs.json") => {
            let id = param(&query, "job").unwrap_or_default();
            match read_store(|s| {
                s.jobs
                    .get(&id)
                    .map(|jb| jb.runs.iter().rev().cloned().collect::<Vec<_>>())
            }) {
                Some(runs) => j(json!({"job": id, "runs": runs})),
                None => reply(
                    StatusCode::OK,
                    "application/json",
                    &json!({"job": id, "runs": []}).to_string(),
                ),
            }
        }
        (&Method::POST, "/cron/run" | "/cron/expect" | "/cron/forget") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = Limited::new(req.into_body(), 2048)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            j(act(&path, &v))
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

fn act(path: &str, v: &Value) -> Value {
    let err = |m: &str| json!({"ok": false, "error": m});
    match path {
        "/cron/run" => {
            let site = v["site"].as_str().unwrap_or("").to_lowercase();
            let known = SCHED
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .any(|i| i.site == site);
            if !known {
                return err("that site has no scheduler");
            }
            let run = v["what"].as_str() != Some("tasks");
            REQS.lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert((site, run));
            json!({"ok": true})
        }
        "/cron/expect" => {
            let id = v["job"].as_str().unwrap_or("");
            let expr = v["expr"].as_str().unwrap_or("").trim().to_string();
            if !expr.is_empty() && Cron::parse(&expr).is_none() {
                return err("not a 5-field cron expression (e.g. */5 * * * *, 0 3 * * *, @daily)");
            }
            with_store(|s| match s.jobs.get_mut(id).filter(|j| j.ping) {
                Some(j) => {
                    j.expr = (!expr.is_empty()).then_some(expr);
                    j.armed = now();
                    json!({"ok": true})
                }
                None => err("unknown ping job"),
            })
        }
        _ => {
            let id = v["job"].as_str().unwrap_or("");
            with_store(|s| {
                match s.jobs.get(id).is_some_and(|j| j.ping) && s.jobs.remove(id).is_some() {
                    true => json!({"ok": true}),
                    false => err("only ping jobs can be forgotten"),
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    fn next(expr: &str, from: &str) -> String {
        Cron::parse(expr)
            .unwrap()
            .next_after(dt(from))
            .unwrap()
            .format("%Y-%m-%d %H:%M")
            .to_string()
    }

    #[test]
    fn next_run_follows_cron_rules() {
        assert_eq!(next("* * * * *", "2026-12-04 08:00"), "2026-12-04 08:01");
        assert_eq!(next("*/15 * * * *", "2026-12-04 08:15"), "2026-12-04 08:30");
        assert_eq!(next("0 3 * * *", "2026-12-04 03:00"), "2026-12-05 03:00");
        assert_eq!(next("30 9 * * 1-5", "2026-12-04 10:00"), "2026-12-07 09:30"); // Friday -> Monday
        assert_eq!(next("0 0 1 * *", "2026-12-04 00:00"), "2027-01-01 00:00");
        assert_eq!(next("0 0 29 2 *", "2026-12-04 00:00"), "2028-02-29 00:00");
        assert_eq!(next("@hourly", "2026-12-04 08:10"), "2026-12-04 09:00");
        // Sunday as 0 and 7; day-of-month OR weekday when both are restricted.
        assert_eq!(next("0 0 * * 7", "2026-12-04 00:00"), "2026-12-06 00:00");
        assert_eq!(next("0 0 13 * 5", "2026-12-04 00:00"), "2026-12-11 00:00");
        assert_eq!(
            next("5,35 8-9 * * *", "2026-12-04 08:35"),
            "2026-12-04 09:05"
        );
        for bad in [
            "",
            "* * * *",
            "61 * * * *",
            "* 24 * * *",
            "*/0 * * * *",
            "a b c d e",
            "5-1 * * * *",
        ] {
            assert!(Cron::parse(bad).is_none(), "{bad}");
        }
        assert!(Cron::parse("0 0 31 2 *")
            .unwrap()
            .next_after(dt("2026-01-01 00:00"))
            .is_none());
    }

    // Every-5-minutes stepper in plain unix time, independent of the machine's time zone.
    fn every5(t: i64) -> Option<i64> {
        Some((t / 300 + 1) * 300)
    }

    #[test]
    fn missed_runs_are_detected_after_the_grace_period() {
        let base = 1_000 * 300; // an aligned slot
                                // Next expected is base+300; grace is 90 s, so at +380 it is not yet missed.
        assert!(missed(every5, base, base + 380).is_none());
        let m = missed(every5, base, base + 400).unwrap();
        assert_eq!((m.slot, m.count), (base + 300, 1));
        // An hour of silence: 12 slots, the first one reported.
        let m = missed(every5, base, base + 3600 + 100).unwrap();
        assert_eq!((m.slot, m.count), (base + 300, 12));
        // Counting is bounded.
        assert_eq!(missed(every5, base, base + 10_000_000).unwrap().count, 99);
        // A run exactly on its slot leaves nothing missed.
        assert!(missed(every5, base + 300, base + 300 + 120).is_none());
        // Rounding: a run a few seconds early still counts for its slot.
        assert_eq!(round_min(59 * 60 + 58), 60 * 60);
        // Real expressions: a dead every-minute scheduler is missed, a fresh one is not.
        let now = now();
        assert!(missed(|t| next_run("* * * * *", t), now - 600, now).is_some());
        assert!(missed(|t| next_run("* * * * *", t), now, now).is_none());
    }

    fn run(at: i64, status: &str, tail: &str) -> Run {
        Run {
            at,
            status: status.into(),
            tail: tail.into(),
            ..Default::default()
        }
    }

    #[test]
    fn run_history_is_a_bounded_ring_with_bounded_tails() {
        let mut j = Job::default();
        for i in 0..(RING as i64 + 20) {
            j.record(run(
                i,
                if i % 10 == 0 { "failed" } else { "ok" },
                &"x".repeat(TAIL_MAX),
            ));
        }
        assert_eq!(j.runs.len(), RING);
        assert_eq!(j.runs.front().unwrap().at, 20, "oldest are dropped first");
        assert_eq!(j.runs.back().unwrap().at, RING as i64 + 19);
        assert_eq!((j.total, j.failed), (RING as u64 + 20, 7));
        // Only the newest few keep a full tail.
        assert_eq!(j.runs.back().unwrap().tail.len(), TAIL_MAX);
        assert_eq!(j.runs.front().unwrap().tail.len(), OLD_TAIL);
        let bytes: usize = j.runs.iter().map(|r| r.tail.len()).sum();
        assert!(bytes <= FULL_TAIL_RUNS * TAIL_MAX + (RING - FULL_TAIL_RUNS) * OLD_TAIL);
        assert_eq!(j.streak(), 0);
        j.record(run(1, "failed", ""));
        j.record(run(2, "timeout", ""));
        assert_eq!(j.streak(), 2);
        // Captured output is capped on the way in, keeping the end.
        let t = mask_tail(&format!("{}\nlast line", "y".repeat(20_000)));
        assert!(t.len() <= TAIL_MAX && t.ends_with("last line"));
    }

    #[test]
    fn ping_state_machine() {
        let mut s = Store::default();
        s.ping("backup", Ping::Start, "", 10_000).unwrap();
        assert_eq!(s.jobs["ping:backup"].started_ms, Some(10_000));
        assert!(s.jobs["ping:backup"].runs.is_empty());
        // Success closes the run with a duration.
        s.ping("backup", Ping::Ok, "done 42 rows", 12_500).unwrap();
        let r = s.jobs["ping:backup"].runs.back().unwrap().clone();
        assert_eq!(
            (r.status.as_str(), r.duration_ms, r.at, r.tail.as_str()),
            ("ok", Some(2500), 10, "done 42 rows")
        );
        assert_eq!(s.jobs["ping:backup"].started_ms, None);
        // Failure with a start.
        s.ping("backup", Ping::Start, "", 20_000).unwrap();
        s.ping("backup", Ping::Fail, "disk full", 21_000).unwrap();
        assert_eq!(s.jobs["ping:backup"].runs.back().unwrap().status, "failed");
        assert_eq!(s.jobs["ping:backup"].streak(), 1);
        // A start that is followed by another start loses the first.
        s.ping("backup", Ping::Start, "", 30_000).unwrap();
        s.ping("backup", Ping::Start, "", 40_000).unwrap();
        let lost = s.jobs["ping:backup"].runs.back().unwrap();
        assert_eq!(
            (lost.status.as_str(), lost.at, lost.duration_ms),
            ("lost", 30, None)
        );
        assert_eq!(s.jobs["ping:backup"].started_ms, Some(40_000));
        // A bare success with no start is an instant run.
        s.ping("hb", Ping::Ok, "", 50_000).unwrap();
        let r = s.jobs["ping:hb"].runs.back().unwrap();
        assert_eq!((r.status.as_str(), r.duration_ms), ("ok", None));
        // Ping bodies are masked.
        s.ping("hb", Ping::Fail, "login failed password=hunter2", 51_000)
            .unwrap();
        assert_eq!(
            s.jobs["ping:hb"].runs.back().unwrap().tail,
            "login failed password=***"
        );
    }

    #[test]
    fn ping_slugs_and_job_count_are_bounded() {
        assert_eq!(parse_ping("nightly"), Some(("nightly", Ping::Ok)));
        assert_eq!(parse_ping("nightly/start"), Some(("nightly", Ping::Start)));
        assert_eq!(parse_ping("a_b-1/fail"), Some(("a_b-1", Ping::Fail)));
        for bad in [
            "",
            "Up",
            "a b",
            "a/b",
            "a/start/x",
            "a/ok",
            "../x",
            &"x".repeat(65),
            "a%2fb",
            "é",
        ] {
            assert!(parse_ping(bad).is_none(), "{bad}");
        }
        let mut s = Store::default();
        for i in 0..MAX_JOBS {
            s.ping(&format!("j{i}"), Ping::Ok, "", 1).unwrap();
        }
        assert!(s.ping("one-too-many", Ping::Ok, "", 1).is_err());
        s.ping("j0", Ping::Ok, "", 2).unwrap(); // existing jobs keep working
        assert_eq!(s.jobs.len(), MAX_JOBS);
    }

    #[test]
    fn secret_looking_values_are_masked() {
        for (i, o) in [
            ("DB_PASSWORD=hunter2 ok", "DB_PASSWORD=*** ok"),
            (
                "{\"api_token\":\"abc123\",\"n\":1}",
                "{\"api_token\":\"***\",\"n\":1}",
            ),
            ("Authorization: Bearer abc.def", "Authorization: Bearer ***"),
            ("curl https://u:s3cret@host/x", "curl https://u:***@host/x"),
            ("key sk_live_abcdef012345 used", "key *** used"),
            ("token: xyz", "token: ***"),
            ("invalid token provided", "invalid token provided"),
            ("nothing here, 100% fine ünï", "nothing here, 100% fine ünï"),
        ] {
            assert_eq!(mask_line(i), o, "{i}");
        }
    }

    #[test]
    fn the_page_data_flags_failures_and_missed_runs() {
        let now = 1_800_000_000;
        let mut store = Store::default();
        store
            .ping("nightly", Ping::Ok, "", (now - 300) * 1000)
            .unwrap();
        store.jobs.get_mut("ping:nightly").unwrap().expr = Some("* * * * *".into());
        store.jobs.get_mut("ping:nightly").unwrap().armed = now - 3600;
        store
            .ping("broken", Ping::Fail, "boom", (now - 50) * 1000)
            .unwrap();
        let sched = [ScheduleInfo {
            site: "blog".into(),
            enabled: true,
            ..Default::default()
        }];
        let c = Ctx {
            sched: &sched,
            boot: now - 3600,
            now,
            armed: [("blog".to_string(), now - 3600)].into(),
            ..Default::default()
        };
        let v = view(&store, &c);
        let by = |id: &str| {
            v["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|j| j["id"] == id)
                .unwrap()
                .clone()
        };
        assert_eq!(by("ping:broken")["streak"], 1);
        assert_eq!(by("ping:broken")["ping_fed"], true);
        assert!(
            !by("ping:nightly")["missed"].is_null(),
            "last ping 5 min ago on an every-minute cadence"
        );
        assert!(
            !by("sched:blog")["missed"].is_null(),
            "enabled scheduler that never ran for an hour"
        );
        assert_eq!(v["jobs"][0]["streak"], 1, "failing jobs sort first");
    }
}
