//! Processes: a sampler for everything the daemon supervises (php-fpm, dev servers, queue
//! workers, services), a Prometheus `/metrics` scrape view, and profiler discovery plus a
//! bounded capture. Page: `/processes`. Sampling uses `ps` and libproc/`/proc`, no new deps.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::loadtest::{connect, prepare, validate, Target};

const WINDOW_MS: u64 = 15 * 60_000;
const MAX_SAMPLES: usize = 900; // 15 min at the 1 s tick
const MAX_SERIES: usize = 300;
const MAX_RESTART_KEYS: usize = 500;
const OPEN_MS: u64 = 8_000; // the page counts as open this long after its last poll
const IDLE_TICK_MS: u64 = 10_000;
const POINTS_OUT: usize = 90;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---- ps / proc parsing ---------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub pid: u32,
    pub ppid: u32,
    pub pcpu: f64,
    pub rss_kb: u64,
    pub etime: u64,
    pub cpu_secs: f64,
    pub args: String,
}

fn token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

/// `[[dd-]hh:]mm:ss` (ps etime) -> seconds.
pub fn parse_etime(s: &str) -> Option<u64> {
    let (d, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let mut t = 0u64;
    for p in rest.split(':') {
        t = t.checked_mul(60)?.checked_add(p.parse::<u64>().ok()?)?;
    }
    Some(d * 86_400 + t)
}

/// `[dd-][hh:]mm:ss[.cc]` (ps time, macOS has centiseconds) -> seconds.
pub fn parse_cpu_time(s: &str) -> Option<f64> {
    let (d, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, s),
    };
    let mut t = 0.0;
    for p in rest.split(':') {
        t = t * 60.0 + p.parse::<f64>().ok()?;
    }
    Some(d * 86_400.0 + t)
}

/// Output of `ps -Ao pid=,ppid=,pcpu=,rss=,etime=,time=,args=`. Unparsable lines are skipped.
pub fn parse_ps(text: &str) -> Vec<Row> {
    text.lines()
        .filter_map(|l| {
            let (pid, r) = token(l);
            let (ppid, r) = token(r);
            let (pcpu, r) = token(r);
            let (rss, r) = token(r);
            let (et, r) = token(r);
            let (tm, r) = token(r);
            Some(Row {
                pid: pid.parse().ok()?,
                ppid: ppid.parse().ok()?,
                pcpu: pcpu.parse().ok()?,
                rss_kb: rss.parse().ok()?,
                etime: parse_etime(et)?,
                cpu_secs: parse_cpu_time(tm)?,
                args: r.trim().to_string(),
            })
        })
        .collect()
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn parse_threads_linux(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Threads:"))
        .and_then(|v| v.trim().parse().ok())
}

#[cfg(target_os = "macos")]
fn threads(pid: u32) -> Option<u32> {
    // libproc's PROC_PIDTASKINFO; `struct proc_taskinfo` from <sys/proc_info.h>.
    #[repr(C)]
    struct TaskInfo {
        sizes_and_times: [u64; 6],
        counters: [i32; 12], // [9] is pti_threadnum
    }
    unsafe extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut std::ffi::c_void,
            size: i32,
        ) -> i32;
    }
    let mut ti = TaskInfo {
        sizes_and_times: [0; 6],
        counters: [0; 12],
    };
    let size = std::mem::size_of::<TaskInfo>() as i32;
    // SAFETY: `ti` is a live, correctly sized and aligned #[repr(C)] buffer for the call.
    let n = unsafe { proc_pidinfo(pid as i32, 4, 0, (&mut ti as *mut TaskInfo).cast(), size) };
    (n == size).then(|| ti.counters[9].max(0) as u32)
}

#[cfg(target_os = "linux")]
fn threads(pid: u32) -> Option<u32> {
    parse_threads_linux(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn threads(_pid: u32) -> Option<u32> {
    None
}

/// `pid`s of `root` and everything under it, parents first, with their depth (cycle- and depth-safe).
pub fn tree(rows: &[Row], root: u32) -> Vec<(usize, &Row)> {
    let mut kids: HashMap<u32, Vec<&Row>> = HashMap::new();
    for r in rows {
        kids.entry(r.ppid).or_default().push(r);
    }
    for v in kids.values_mut() {
        v.sort_by_key(|r| r.pid);
    }
    let Some(r0) = rows.iter().find(|r| r.pid == root) else {
        return vec![];
    };
    let (mut out, mut seen, mut stack) = (vec![], HashSet::new(), vec![(0usize, r0)]);
    while let Some((d, r)) = stack.pop() {
        if d > 24 || !seen.insert(r.pid) {
            continue;
        }
        out.push((d, r));
        for c in kids.get(&r.pid).into_iter().flatten().rev() {
            stack.push((d + 1, c));
        }
    }
    out
}

fn basename(arg0: &str) -> &str {
    arg0.trim_end_matches(':')
        .rsplit('/')
        .next()
        .unwrap_or(arg0)
}

/// (kind, short display name) from a command line.
pub fn classify(args: &str) -> (&'static str, String) {
    let first = basename(args.split_whitespace().next().unwrap_or(""));
    let lower = args.to_lowercase();
    let word = |w: &str| {
        lower
            .split_whitespace()
            .any(|a| a == w || a.ends_with(&format!("/{w}")))
    };
    let script = || {
        args.split_whitespace()
            .skip(1)
            .find(|a| !a.starts_with('-'))
            .map(|a| basename(a).to_string())
            .unwrap_or_default()
    };
    if lower.contains("php-fpm: pool") {
        ("fpm", "php-fpm worker".into())
    } else if lower.contains("php-fpm") {
        ("fpm", "php-fpm master".into())
    } else if lower.contains("queue:work")
        || lower.contains("queue:listen")
        || lower.contains("horizon")
        || lower.contains("schedule:work")
    {
        ("queue", format!("queue worker ({})", script()))
    } else if lower.contains("octane:")
        || lower.contains("swoole")
        || lower.contains("frankenphp")
        || lower.contains("rr serve")
    {
        ("octane", format!("octane ({first})"))
    } else if matches!(
        first,
        "mysqld"
            | "mariadbd"
            | "mysqld_safe"
            | "postgres"
            | "redis-server"
            | "valkey-server"
            | "memcached"
            | "minio"
            | "meilisearch"
            | "qdrant"
            | "ollama"
            | "centrifugo"
            | "temporal"
            | "mailpit"
            | "typesense-server"
            | "clickhouse"
            | "keydb-server"
            | "nats-server"
            | "cockroach"
            | "surreal"
            | "influxd"
            | "rabbitmq-server"
    ) {
        ("service", first.to_string())
    } else if first.starts_with("python") {
        ("python", format!("python {}", script()).trim().to_string())
    } else if first.starts_with("ruby") || matches!(first, "puma" | "rails" | "sidekiq") {
        ("ruby", format!("{first} {}", script()).trim().to_string())
    } else if matches!(
        first,
        "node"
            | "npm"
            | "npx"
            | "pnpm"
            | "yarn"
            | "bun"
            | "deno"
            | "tsx"
            | "vite"
            | "next"
            | "nuxt"
    ) || word("vite")
    {
        ("node", format!("{first} {}", script()).trim().to_string())
    } else if first == "paddockd" {
        ("daemon", "paddockd".into())
    } else {
        ("other", first.to_string())
    }
}

/// Command lines can carry credentials: mask `key=value` for secret-looking keys, the value after a
/// bare `--password`-style flag, and `user:pass@` in URLs. Truncated to 300 chars.
pub fn mask_args(args: &str) -> String {
    const SECRET: [&str; 7] = [
        "pass",
        "secret",
        "token",
        "key",
        "auth",
        "dsn",
        "credential",
    ];
    let secret = |k: &str| SECRET.iter().any(|s| k.to_lowercase().contains(s));
    let mut out: Vec<String> = vec![];
    let mut mask_next = false;
    for w in args.split(' ') {
        let mut w = w.to_string();
        if mask_next {
            w = "***".into();
            mask_next = false;
        } else if let Some((k, _)) = w.split_once('=') {
            if secret(k) {
                w = format!("{k}=***");
            }
        } else if w.starts_with("--") && secret(&w) {
            mask_next = true;
        }
        if let (Some(s), Some(at)) = (w.find("://"), w.find('@')) {
            if at > s + 3 && w[s + 3..at].contains(':') {
                w = format!("{}***{}", &w[..s + 3], &w[at..]);
            }
        }
        out.push(w);
    }
    let s = out.join(" ");
    if s.chars().count() > 300 {
        s.chars().take(300).collect::<String>() + "..."
    } else {
        s
    }
}

/// Which site a working directory belongs to: the longest site root that contains it.
pub fn site_for(cwd: &Path, sites: &[(String, PathBuf)]) -> Option<String> {
    sites
        .iter()
        .filter(|(_, p)| cwd.starts_with(p))
        .max_by_key(|(_, p)| p.components().count())
        .map(|(n, _)| n.clone())
}

fn site_paths() -> Vec<(String, PathBuf)> {
    let Ok(path) = paddock_core::paths::local_config(None) else {
        return vec![];
    };
    let Ok(cfg) = paddock_core::config::LocalConfig::load(&path) else {
        return vec![];
    };
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .map(|s| (s.name, s.path))
        .collect()
}

/// Working directories of some pids: `/proc/<pid>/cwd` on Linux, one `lsof` elsewhere.
fn cwds(pids: &[u32]) -> HashMap<u32, PathBuf> {
    let mut out = HashMap::new();
    if pids.is_empty() {
        return out;
    }
    if cfg!(target_os = "linux") {
        for p in pids {
            if let Ok(d) = std::fs::read_link(format!("/proc/{p}/cwd")) {
                out.insert(*p, d);
            }
        }
        return out;
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if let Ok(o) = std::process::Command::new("lsof")
        .args(["-a", "-d", "cwd", "-Fpn", "-p", &list])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
    {
        out = parse_lsof_cwd(&String::from_utf8_lossy(&o.stdout));
    }
    out
}

pub fn parse_lsof_cwd(text: &str) -> HashMap<u32, PathBuf> {
    let (mut out, mut cur) = (HashMap::new(), None);
    for l in text.lines() {
        if let Some(p) = l.strip_prefix('p') {
            cur = p.parse::<u32>().ok();
        } else if let (Some(n), Some(p)) = (l.strip_prefix('n'), cur) {
            out.insert(p, PathBuf::from(n));
        }
    }
    out
}

// ---- the ring ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Sample {
    t: u64,
    cpu: f32,
    rss_kb: u64,
    threads: u32,
}

/// One decimal, as f64 so JSON does not carry f32 noise.
fn r1(x: f32) -> f64 {
    (x as f64 * 10.0).round() / 10.0
}

struct Series {
    pid: u32,
    ppid: u32,
    depth: usize,
    kind: &'static str,
    name: String,
    key: String,
    args: String,
    site: Option<String>,
    started_ms: u64,
    last_ms: u64,
    alive: bool,
    cpu_secs: f64,
    samples: VecDeque<Sample>,
}

/// What one tick saw about one process.
pub struct Obs {
    pub row: Row,
    pub depth: usize,
    pub threads: Option<u32>,
    pub site: Option<String>,
}

#[derive(Default)]
pub struct Ring {
    series: BTreeMap<u32, Series>,
    restarts: HashMap<String, u32>,
    last_pid: HashMap<String, u32>,
    site_cache: HashMap<u32, Option<String>>,
}

impl Ring {
    pub fn record(&mut self, now: u64, obs: &[Obs]) {
        let live: HashSet<u32> = obs.iter().map(|o| o.row.pid).collect();
        for o in obs {
            let r = &o.row;
            // CPU% from the CPU-time delta since the last tick (ps's own %cpu is a decaying average).
            let prev = self
                .series
                .get(&r.pid)
                .filter(|s| s.alive)
                .map(|s| (s.cpu_secs, s.last_ms));
            let cpu = match prev {
                Some((c0, t0)) if now > t0 + 500 => {
                    ((r.cpu_secs - c0).max(0.0) / ((now - t0) as f64 / 1000.0) * 100.0)
                        .min(100.0 * 256.0)
                }
                _ => r.pcpu,
            } as f32;
            if !self.series.contains_key(&r.pid) {
                if self.series.len() >= MAX_SERIES && !self.evict_dead() {
                    continue;
                }
                let (kind, name) = classify(&r.args);
                let args = mask_args(&r.args);
                let key = format!(
                    "{kind}|{}|{}",
                    o.site.as_deref().unwrap_or(""),
                    args.chars().take(160).collect::<String>()
                );
                if o.depth == 1 {
                    if let Some(old) = self.last_pid.insert(key.clone(), r.pid) {
                        if old != r.pid
                            && (self.restarts.contains_key(&key)
                                || self.restarts.len() < MAX_RESTART_KEYS)
                        {
                            *self.restarts.entry(key.clone()).or_insert(0) += 1;
                        }
                    }
                }
                self.series.insert(
                    r.pid,
                    Series {
                        pid: r.pid,
                        ppid: r.ppid,
                        depth: o.depth,
                        kind,
                        name,
                        key,
                        args,
                        site: o.site.clone(),
                        started_ms: now.saturating_sub(r.etime * 1000),
                        last_ms: now,
                        alive: true,
                        cpu_secs: r.cpu_secs,
                        samples: VecDeque::new(),
                    },
                );
            }
            let s = self.series.get_mut(&r.pid).unwrap();
            s.alive = true;
            s.depth = o.depth;
            s.ppid = r.ppid;
            if s.site.is_none() {
                s.site = o.site.clone();
            }
            s.last_ms = now;
            s.cpu_secs = r.cpu_secs;
            s.samples.push_back(Sample {
                t: now,
                cpu,
                rss_kb: r.rss_kb,
                threads: o.threads.unwrap_or(0),
            });
            while s.samples.len() > MAX_SAMPLES
                || s.samples.front().is_some_and(|x| x.t + WINDOW_MS < now)
            {
                s.samples.pop_front();
            }
        }
        for s in self.series.values_mut() {
            if !live.contains(&s.pid) {
                s.alive = false;
            }
        }
        self.series
            .retain(|_, s| s.alive || s.last_ms + WINDOW_MS >= now);
        let keep: HashSet<u32> = self.series.keys().copied().chain(live).collect();
        self.site_cache.retain(|p, _| keep.contains(p));
    }

    /// Make room for a new process by dropping the longest-dead series.
    fn evict_dead(&mut self) -> bool {
        match self
            .series
            .values()
            .filter(|s| !s.alive)
            .min_by_key(|s| s.last_ms)
            .map(|s| s.pid)
        {
            Some(p) => self.series.remove(&p).is_some(),
            None => false,
        }
    }

    pub fn is_live(&self, pid: u32) -> Option<&'static str> {
        self.series.get(&pid).filter(|s| s.alive).map(|s| s.kind)
    }

    pub fn view(&self, now: u64) -> Value {
        let cols = |s: &Series| {
            (
                stride(
                    &s.samples.iter().map(|x| r1(x.cpu)).collect::<Vec<_>>(),
                    POINTS_OUT,
                ),
                stride(
                    &s.samples.iter().map(|x| x.rss_kb).collect::<Vec<_>>(),
                    POINTS_OUT,
                ),
            )
        };
        let procs: Vec<Value> = self.series.values().map(|s| {
            let last = s.samples.back();
            let (cpu_s, rss_s) = cols(s);
            json!({"pid": s.pid, "ppid": s.ppid, "depth": s.depth, "kind": s.kind, "name": s.name, "args": s.args, "site": s.site,
                "alive": s.alive, "uptime_s": (if s.alive { now } else { s.last_ms }).saturating_sub(s.started_ms) / 1000,
                "restarts": if s.depth == 1 { self.restarts.get(&s.key).copied() } else { None },
                "cpu": last.map(|x| r1(x.cpu)), "rss_kb": last.map(|x| x.rss_kb), "threads": last.map(|x| x.threads),
                "cpu_s": cpu_s, "rss_s": rss_s, "n": s.samples.len(),
                "thr_s": stride(&s.samples.iter().map(|x| x.threads).collect::<Vec<_>>(), POINTS_OUT)})
        }).collect();
        // Per-site totals: sum the samples that share a tick.
        let mut by_site: BTreeMap<String, BTreeMap<u64, (f32, u64, u32)>> = BTreeMap::new();
        let mut counts: HashMap<String, usize> = HashMap::new();
        for s in self.series.values() {
            let name = s.site.clone().unwrap_or_else(|| "(shared)".into());
            if s.alive {
                *counts.entry(name.clone()).or_default() += 1;
            }
            for x in &s.samples {
                let e = by_site
                    .entry(name.clone())
                    .or_default()
                    .entry(x.t)
                    .or_default();
                e.0 += x.cpu;
                e.1 += x.rss_kb;
                e.2 += x.threads;
            }
        }
        let sites: Vec<Value> = by_site.iter().map(|(name, m)| {
            let last = m.values().next_back().copied().unwrap_or_default();
            json!({"site": name, "procs": counts.get(name).copied().unwrap_or(0), "cpu": r1(last.0), "rss_kb": last.1, "threads": last.2,
                "cpu_s": stride(&m.values().map(|x| r1(x.0)).collect::<Vec<_>>(), POINTS_OUT),
                "rss_s": stride(&m.values().map(|x| x.1).collect::<Vec<_>>(), POINTS_OUT)})
        }).collect();
        json!({"now": now, "window_s": WINDOW_MS / 1000, "procs": procs, "sites": sites})
    }
}

/// At most `max` points, evenly spread, always ending on the newest.
pub fn stride<T: Copy>(v: &[T], max: usize) -> Vec<T> {
    if v.len() <= max || max < 2 {
        return v.to_vec();
    }
    let step = v.len() as f64 / max as f64;
    let mut out: Vec<T> = (0..max - 1)
        .map(|i| v[(i as f64 * step) as usize])
        .collect();
    out.push(v[v.len() - 1]);
    out
}

fn ring() -> &'static Mutex<Ring> {
    static R: OnceLock<Mutex<Ring>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

static LAST_VIEW: AtomicU64 = AtomicU64::new(0);

/// One tick: `ps` -> the daemon's own process tree -> thread counts and sites.
fn collect() -> Option<(Vec<Obs>, HashMap<u32, Option<String>>)> {
    let out = std::process::Command::new("ps")
        .args(["-Ao", "pid=,ppid=,pcpu=,rss=,etime=,time=,args="])
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let rows = parse_ps(&String::from_utf8_lossy(&out.stdout));
    let mut tr = tree(&rows, std::process::id());
    // The sampler's own helpers are children of the daemon too; they are not what it supervises.
    tr.retain(|(_, r)| {
        !(r.args.starts_with("ps -Ao pid=,ppid=") || r.args.starts_with("lsof -a -d cwd"))
    });
    if tr.is_empty() {
        return None;
    }
    let known = ring().lock().unwrap().site_cache.clone();
    let need: Vec<u32> = tr
        .iter()
        .filter(|(_, r)| {
            !known.contains_key(&r.pid)
                && matches!(
                    classify(&r.args).0,
                    "node" | "queue" | "octane" | "python" | "ruby" | "other"
                )
        })
        .map(|(_, r)| r.pid)
        .collect();
    let mut resolved = known;
    if !need.is_empty() {
        let (dirs, sites) = (cwds(&need), site_paths());
        for p in need {
            resolved.insert(p, dirs.get(&p).and_then(|d| site_for(d, &sites)));
        }
    }
    let mut site_of: HashMap<u32, Option<String>> = HashMap::new();
    let obs = tr
        .iter()
        .map(|(d, r)| {
            let site = resolved
                .get(&r.pid)
                .cloned()
                .flatten()
                .or_else(|| site_of.get(&r.ppid).cloned().flatten());
            site_of.insert(r.pid, site.clone());
            Obs {
                row: (*r).clone(),
                depth: *d,
                threads: threads(r.pid),
                site,
            }
        })
        .collect();
    Some((obs, resolved))
}

/// The sampler: 1 s while the page is being polled, every 10 s otherwise.
pub async fn run() {
    let mut last = 0u64;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let now = now_ms();
        if now.saturating_sub(LAST_VIEW.load(Ordering::Relaxed)) > OPEN_MS
            && now.saturating_sub(last) < IDLE_TICK_MS
        {
            continue;
        }
        last = now;
        if let Ok(Some((obs, resolved))) = tokio::task::spawn_blocking(collect).await {
            let mut r = ring().lock().unwrap();
            r.site_cache.extend(resolved);
            r.record(now, &obs);
        }
    }
}

// ---- Prometheus text format ----------------------------------------------------------------

const MAX_PROM_LINES: usize = 20_000;
const MAX_PROM_SAMPLES: usize = 5_000;

#[derive(Clone, Debug, PartialEq)]
pub struct Metric {
    pub name: String,
    pub kind: String,
    pub help: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Metric {
    pub fn key(&self) -> String {
        let l: Vec<String> = self
            .labels
            .iter()
            .map(|(k, v)| format!("{k}={v:?}"))
            .collect();
        format!("{}{{{}}}", self.name, l.join(","))
    }
}

fn parse_labels(s: &str) -> Option<(Vec<(String, String)>, &str)> {
    // `s` starts after '{'. Returns the labels and the text after '}'.
    let mut out = vec![];
    let mut it = s.char_indices().peekable();
    loop {
        while matches!(it.peek(), Some((_, c)) if c.is_whitespace() || *c == ',') {
            it.next();
        }
        match it.peek() {
            Some((i, '}')) => return Some((out, &s[i + 1..])),
            None => return None,
            _ => {}
        }
        let mut key = String::new();
        loop {
            match it.next()? {
                (_, '=') => break,
                (_, c) if key.len() < 120 => key.push(c),
                _ => {}
            }
        }
        if it.next()?.1 != '"' {
            return None;
        }
        let mut val = String::new();
        loop {
            match it.next()?.1 {
                '"' => break,
                '\\' => match it.next()?.1 {
                    'n' => val.push('\n'),
                    c => val.push(c),
                },
                c if val.len() < 200 => val.push(c),
                _ => {}
            }
        }
        if out.len() < 16 {
            out.push((key.trim().to_string(), val));
        }
    }
}

/// Parse the text exposition format. Lenient (bad lines are skipped), bounded in lines and samples.
/// Returns the samples and whether a bound cut the input short.
pub fn parse_prom(text: &str) -> (Vec<Metric>, bool) {
    let (mut types, mut helps): (HashMap<String, String>, HashMap<String, String>) =
        Default::default();
    let mut raw: Vec<(String, Vec<(String, String)>, f64)> = vec![];
    let mut truncated = false;
    for (n, line) in text.lines().enumerate() {
        if n >= MAX_PROM_LINES || raw.len() >= MAX_PROM_SAMPLES {
            truncated = true;
            break;
        }
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if let Some(c) = l.strip_prefix('#') {
            let c = c.trim_start();
            if let Some(r) = c.strip_prefix("TYPE ") {
                if let Some((name, t)) = r.trim().split_once(char::is_whitespace) {
                    types.insert(name.into(), t.trim().into());
                }
            } else if let Some(r) = c.strip_prefix("HELP ") {
                if let Some((name, h)) = r.trim().split_once(char::is_whitespace) {
                    helps.insert(name.into(), h.trim().chars().take(200).collect());
                }
            }
            continue;
        }
        let end = l
            .find(|c: char| c == '{' || c.is_whitespace())
            .unwrap_or(l.len());
        let name = &l[..end];
        if name.is_empty() || name.len() > 200 {
            continue;
        }
        let (labels, rest) = if l[end..].starts_with('{') {
            match parse_labels(&l[end + 1..]) {
                Some(x) => x,
                None => continue,
            }
        } else {
            (vec![], &l[end..])
        };
        let Some(v) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<f64>().ok())
        else {
            continue;
        };
        raw.push((name.to_string(), labels, v));
    }
    let lookup = |m: &HashMap<String, String>, name: &str| {
        let base = ["_bucket", "_sum", "_count", "_total", "_created"]
            .iter()
            .find_map(|s| name.strip_suffix(s));
        m.get(name).or_else(|| base.and_then(|b| m.get(b))).cloned()
    };
    let metrics = raw
        .into_iter()
        .map(|(name, labels, value)| Metric {
            kind: lookup(&types, &name).unwrap_or_else(|| "untyped".into()),
            help: lookup(&helps, &name).unwrap_or_default(),
            name,
            labels,
            value,
        })
        .collect();
    (metrics, truncated)
}

// ---- scrape store ----------------------------------------------------------------------------

const MAX_POINTS: usize = 120;
const MAX_SCRAPE_TARGETS: usize = 8;
const MAX_SERIES_PER_TARGET: usize = 500;

#[derive(Default)]
struct Scrape {
    at_ms: u64,
    took_ms: u64,
    path: String,
    truncated: bool,
    metrics: Vec<Metric>,
    series: HashMap<String, VecDeque<(u64, f64)>>,
}

impl Scrape {
    fn push(&mut self, now: u64, took: u64, path: &str, metrics: Vec<Metric>, truncated: bool) {
        let mut next: HashMap<String, VecDeque<(u64, f64)>> = HashMap::new();
        for m in metrics.iter().take(MAX_SERIES_PER_TARGET) {
            let k = m.key();
            let mut q = self.series.remove(&k).unwrap_or_default();
            if m.value.is_finite() {
                q.push_back((now, m.value));
            }
            while q.len() > MAX_POINTS {
                q.pop_front();
            }
            next.insert(k, q);
        }
        (
            self.at_ms,
            self.took_ms,
            self.path,
            self.truncated,
            self.metrics,
            self.series,
        ) = (now, took, path.to_string(), truncated, metrics, next);
    }

    fn view(&self, target: &str) -> Value {
        let ms: Vec<Value> = self.metrics.iter().map(|m| {
            let k = m.key();
            json!({"name": m.name, "kind": m.kind, "help": m.help, "labels": m.labels.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
                "value": if m.value.is_finite() { json!(m.value) } else { json!(m.value.to_string()) },
                "series": self.series.get(&k).map(|q| q.iter().map(|(t, v)| json!([t, v])).collect::<Vec<_>>())})
        }).collect();
        json!({"target": target, "at_ms": self.at_ms, "took_ms": self.took_ms, "path": self.path, "truncated": self.truncated, "metrics": ms})
    }
}

fn scrapes() -> &'static Mutex<BTreeMap<String, Scrape>> {
    static S: OnceLock<Mutex<BTreeMap<String, Scrape>>> = OnceLock::new();
    S.get_or_init(Mutex::default)
}

fn site_host(site: &str) -> Result<String, String> {
    let p = paddock_core::paths::local_config(None).map_err(|e| e.to_string())?;
    let cfg = paddock_core::config::LocalConfig::load(&p).map_err(|e| e.to_string())?;
    paddock_core::sites::resolve(&cfg)
        .into_iter()
        .find(|s| s.name == site)
        .map(|s| s.host())
        .ok_or_else(|| format!("no site named `{site}` (see `paddock sites`)"))
}

/// GET `path` from `t`, keeping at most `cap` body bytes. Returns (status, body, ms).
async fn get(t: &Target, cap: usize, limit: Duration) -> Result<(u16, Vec<u8>, u64), String> {
    let go = async {
        let mut tx = connect(t).await.map_err(|e| e.to_string())?;
        let req = Request::builder()
            .uri(&t.path)
            .header("host", &t.host)
            .header("user-agent", "paddock-processes")
            .body(Empty::<Bytes>::new())
            .map_err(|e| e.to_string())?;
        tx.ready().await.map_err(|e| e.to_string())?;
        let t0 = std::time::Instant::now();
        let resp = tx.send_request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let (mut body, mut b) = (vec![], resp.into_body());
        while let Some(fr) = b.frame().await {
            if let Some(d) = fr.map_err(|e| e.to_string())?.data_ref() {
                if body.len() + d.len() > cap {
                    return Err(format!("response is larger than {} KB", cap / 1024));
                }
                body.extend_from_slice(d);
            }
        }
        Ok((status, body, t0.elapsed().as_millis() as u64))
    };
    timeout(limit, go)
        .await
        .map_err(|_| "timed out".to_string())?
}

/// Where to point a request: a registry site through the proxy, or a loopback port directly.
async fn target(site: &str, port: u64, path: &str) -> Result<(String, Target), String> {
    let path = validate(path, 1, 1)?;
    if port != 0 {
        if !(1..=65535).contains(&port) {
            return Err("port must be 1-65535".into());
        }
        let t = Target {
            addr: std::net::SocketAddr::from(([127, 0, 0, 1], port as u16)),
            host: format!("127.0.0.1:{port}"),
            path,
            tls: None,
            gap: None,
        };
        return Ok((format!("port {port}"), t));
    }
    let host = site_host(site)?;
    Ok((site.to_string(), prepare(&host, &path).await?.0))
}

async fn do_scrape(site: &str, port: u64, path: &str) -> Result<Value, String> {
    let (name, t) = target(site, port, if path.is_empty() { "/metrics" } else { path }).await?;
    let (status, body, ms) = get(&t, 2 << 20, Duration::from_secs(10)).await?;
    if status != 200 {
        return Err(format!("{} answered HTTP {status}", t.path));
    }
    let (metrics, truncated) = parse_prom(&String::from_utf8_lossy(&body));
    if metrics.is_empty() {
        return Err("no Prometheus samples in the response (is this the text format?)".into());
    }
    let mut s = scrapes().lock().unwrap();
    if !s.contains_key(&name) && s.len() >= MAX_SCRAPE_TARGETS {
        return Err(format!(
            "at most {MAX_SCRAPE_TARGETS} scrape targets are kept"
        ));
    }
    let e = s.entry(name.clone()).or_default();
    e.push(now_ms(), ms, &t.path, metrics, truncated);
    Ok(e.view(&name))
}

// ---- profilers -------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tools {
    pub py_spy: Option<PathBuf>,
    pub rbspy: Option<PathBuf>,
    pub node: Option<PathBuf>,
    pub go: Option<PathBuf>,
    pub sample: Option<PathBuf>,
    pub perf: Option<PathBuf>,
    pub php: Option<PathBuf>,
    pub xdebug: bool,
    pub spx: bool,
    pub xhprof: bool,
    pub xdebug_mode: String,
    /// Attaching to another process needs root here (macOS always; Linux with ptrace_scope >= 2).
    pub root_needed: bool,
}

pub fn find_on_path(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path).map(|d| d.join(name)).find(|p| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })
}

fn root_needed() -> bool {
    if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
            .ok()
            .and_then(|s| s.trim().parse::<u8>().ok())
            .is_some_and(|n| n >= 2)
    } else {
        true
    }
}

/// `php -r` probe output (`ext,ext|xdebug.mode`) -> (xdebug, spx, xhprof, mode).
pub fn parse_php_probe(out: &str) -> (bool, bool, bool, String) {
    let (exts, mode) = out.trim().split_once('|').unwrap_or((out.trim(), ""));
    let has = |n: &str| exts.split(',').any(|e| e.trim().eq_ignore_ascii_case(n));
    (
        has("xdebug"),
        has("spx"),
        has("xhprof") || has("tideways_xhprof"),
        mode.trim().to_string(),
    )
}

/// Find the profilers on `path`. `probe_php` runs the found `php` once to read its extensions.
pub fn discover(path: &std::ffi::OsStr, probe_php: bool) -> Tools {
    let f = |n: &str| find_on_path(n, path);
    let mut t = Tools {
        py_spy: f("py-spy"),
        rbspy: f("rbspy"),
        node: f("node"),
        go: f("go"),
        sample: f("sample"),
        perf: f("perf"),
        php: f("php"),
        root_needed: root_needed(),
        ..Default::default()
    };
    if let (true, Some(php)) = (probe_php, &t.php) {
        let probe =
            r#"echo implode(",",get_loaded_extensions()),"|",(string)ini_get("xdebug.mode");"#;
        if let Ok(o) = std::process::Command::new(php)
            .args(["-r", probe])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            (t.xdebug, t.spx, t.xhprof, t.xdebug_mode) =
                parse_php_probe(&String::from_utf8_lossy(&o.stdout));
        }
    }
    t
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub tool: &'static str,
    pub installed: bool,
    pub runnable: bool,
    pub cmd: String,
    pub note: String,
}

fn hint(
    tool: &'static str,
    installed: bool,
    runnable: bool,
    cmd: impl Into<String>,
    note: impl Into<String>,
) -> Hint {
    Hint {
        tool,
        installed,
        runnable,
        cmd: cmd.into(),
        note: note.into(),
    }
}

/// The exact commands to profile process `pid` of `kind`. `runnable` marks the ones the page can
/// run for you (bounded, unprivileged); everything else is instructions only.
pub fn hints(kind: &str, pid: u32, t: &Tools) -> Vec<Hint> {
    let sudo = if t.root_needed { "sudo " } else { "" };
    let root_note = |s: &str| {
        if t.root_needed {
            format!("{s} needs root on this machine, so run it in a terminal.")
        } else {
            s.to_string()
        }
    };
    let mut v = vec![];
    match kind {
        "python" => {
            v.push(hint(
                "py-spy",
                t.py_spy.is_some(),
                t.py_spy.is_some() && !t.root_needed,
                format!("{sudo}py-spy record -d 30 -f raw -o py-{pid}.folded -p {pid}"),
                if t.py_spy.is_none() {
                    "Not installed: pipx install py-spy".to_string()
                } else {
                    root_note("Collapsed stacks; import the file here for a flame graph. Attaching")
                },
            ));
            v.push(hint(
                "py-spy dump",
                t.py_spy.is_some(),
                false,
                format!("{sudo}py-spy dump -p {pid}"),
                "One-off stack of every thread, to see what it is stuck on.",
            ));
        }
        "ruby" => v.push(hint(
            "rbspy",
            t.rbspy.is_some(),
            false,
            format!("{sudo}rbspy record --pid {pid} --duration 30"),
            if t.rbspy.is_none() {
                "Not installed: brew install rbspy".to_string()
            } else {
                root_note("Writes a flamegraph SVG. Attaching")
            },
        )),
        "node" => {
            v.push(hint("node inspector", t.node.is_some(), false, format!("kill -USR1 {pid}   # then open chrome://inspect and press inspect"), "Turns the V8 inspector on in the running process (port 9229); record a CPU profile in DevTools."));
            v.push(hint(
                "node --cpu-prof",
                t.node.is_some(),
                false,
                "node --cpu-prof --cpu-prof-dir=./prof server.js",
                "Restart the app this way; load the .cpuprofile in DevTools.",
            ));
        }
        "fpm" | "octane" | "queue" => {
            let ph = |s: &str| {
                if t.php.is_none() {
                    "php is not on PATH".to_string()
                } else {
                    s.to_string()
                }
            };
            v.push(hint("xdebug profiler", t.xdebug, false, "XDEBUG_MODE=profile XDEBUG_TRIGGER=1 php artisan queue:work --once   # web: Cookie: XDEBUG_TRIGGER=1 with xdebug.mode=profile",
                if t.xdebug { format!("Loaded (mode: {}). Writes cachegrind.out.* for QCacheGrind/PhpStorm.", if t.xdebug_mode.is_empty() { "unset" } else { &t.xdebug_mode }) } else { ph("Extension xdebug is not loaded.") }));
            v.push(hint("SPX", t.spx, false, "SPX_ENABLED=1 SPX_REPORT=full php artisan ...   # web: open /?SPX_KEY=dev&SPX_UI_URI=/",
                if t.spx { "Loaded. A site can turn it on with `profile = true` in paddock.toml.".to_string() } else { ph("Extension SPX is not loaded.") }));
            v.push(hint("XHProf", t.xhprof, false, "xhprof_enable(XHPROF_FLAGS_CPU | XHPROF_FLAGS_MEMORY); ...; $data = xhprof_disable();",
                if t.xhprof { "Loaded.".to_string() } else { ph("Extension xhprof (or tideways_xhprof) is not loaded.") }));
        }
        _ => {}
    }
    if kind != "daemon" {
        if cfg!(target_os = "macos") || t.sample.is_some() {
            v.push(hint(
                "sample",
                t.sample.is_some(),
                t.sample.is_some(),
                format!("sample {pid} 10 -file sample-{pid}.txt"),
                "macOS call-tree sampling of your own processes; no sudo. Text, not a flame graph.",
            ));
        }
        if cfg!(target_os = "linux") || t.perf.is_some() {
            v.push(hint(
                "perf",
                t.perf.is_some(),
                false,
                format!("{sudo}perf record -F 99 -g -p {pid} -- sleep 30"),
                "Linux sampling profiler; needs root unless perf_event_paranoid allows it.",
            ));
        }
    }
    v
}

fn profiler_report(t: &Tools) -> Value {
    let row = |name: &str, p: &Option<PathBuf>, how: &str| json!({"name": name, "installed": p.is_some(), "path": p.as_ref().map(|p| p.display().to_string()), "how": how});
    json!({"tools": [
        row("py-spy", &t.py_spy, "pipx install py-spy"),
        row("rbspy", &t.rbspy, "brew install rbspy"),
        row("node", &t.node, "paddock runtime install node lts"),
        row("go (pprof)", &t.go, "paddock runtime install go"),
        row("sample (macOS)", &t.sample, "ships with macOS"),
        row("perf (Linux)", &t.perf, "apt install linux-tools-generic"),
        row("php", &t.php, "paddock php install"),
    ], "php": {"xdebug": t.xdebug, "spx": t.spx, "xhprof": t.xhprof, "xdebug_mode": t.xdebug_mode}, "root_needed": t.root_needed})
}

async fn tools() -> Tools {
    static CACHE: Mutex<Option<(u64, Tools)>> = Mutex::new(None);
    if let Some((t, v)) = CACHE.lock().unwrap().as_ref() {
        if now_ms().saturating_sub(*t) < 60_000 {
            return v.clone();
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = timeout(
        Duration::from_secs(8),
        tokio::task::spawn_blocking(move || discover(&path, true)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    *CACHE.lock().unwrap() = Some((now_ms(), found.clone()));
    found
}

// ---- stored profiles -------------------------------------------------------------------------

const MAX_FILES: usize = 30;
const MAX_DIR_BYTES: u64 = 64 << 20;
const MAX_FILE_BYTES: usize = 8 << 20;

fn profiles_dir() -> Option<PathBuf> {
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("profiles"))
}

/// Safe single path component: letters, digits, `.`, `_`, `-`; no leading dot.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 100
        && !n.starts_with('.')
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect()
}

fn store(name: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if !valid_name(name) || bytes.len() > MAX_FILE_BYTES {
        return Err("bad profile name or too large (8 MB max)".into());
    }
    let dir = profiles_dir().ok_or("no state directory")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(dir.join(name))
        .map_err(|e| e.to_string())?;
    f.write_all(bytes).map_err(|e| e.to_string())?;
    prune(&dir, MAX_FILES, MAX_DIR_BYTES);
    Ok(())
}

/// Keep the newest `max_files` files and at most `max_bytes` in total.
pub fn prune(dir: &Path, max_files: usize, max_bytes: u64) {
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            e.metadata().ok().filter(|m| m.is_file()).map(|m| {
                (
                    m.modified().unwrap_or(std::time::UNIX_EPOCH),
                    m.len(),
                    e.path(),
                )
            })
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    let mut total = 0u64;
    for (i, (_, len, p)) in files.iter().enumerate() {
        total += len;
        if i >= max_files || total > max_bytes {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn list_profiles() -> Vec<Value> {
    let Some(dir) = profiles_dir() else {
        return vec![];
    };
    let mut v: Vec<(u64, Value)> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| {
        let (m, name) = (e.metadata().ok()?, e.file_name().to_string_lossy().into_owned());
        if !m.is_file() || !valid_name(&name) {
            return None;
        }
        let at = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as u64;
        Some((at, json!({"name": name, "size": m.len(), "at_ms": at, "flame": name.ends_with(".folded")})))
    }).collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

static CAPTURING: AtomicBool = AtomicBool::new(false);

struct Busy;
impl Busy {
    fn take() -> Option<Busy> {
        CAPTURING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Busy)
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        CAPTURING.store(false, Ordering::SeqCst);
    }
}

/// Run an installed profiler on one of the daemon's own live processes, 1-30 s, and store the output.
async fn capture(pid: u32, tool: &str, secs: u64) -> Result<String, String> {
    if !(1..=30).contains(&secs) {
        return Err("duration must be 1-30 seconds".into());
    }
    let kind = ring()
        .lock()
        .unwrap()
        .is_live(pid)
        .ok_or("that process is not one Paddock supervises (any more)")?;
    let t = tools().await;
    let (name, bin, args): (String, PathBuf, Vec<String>) = match tool {
        "py-spy" if kind == "python" => {
            hints(kind, pid, &t)
                .iter()
                .find(|h| h.tool == "py-spy" && h.runnable)
                .ok_or("py-spy is missing, or needs root here: run the command in a terminal")?;
            let name = format!("py-spy-{pid}-{}.folded", now_ms() / 1000);
            let out = profiles_dir().ok_or("no state directory")?.join(&name);
            let a = [
                "record",
                "-d",
                &secs.to_string(),
                "-f",
                "raw",
                "-o",
                &out.display().to_string(),
                "-p",
                &pid.to_string(),
            ]
            .map(String::from)
            .to_vec();
            (name, t.py_spy.clone().unwrap(), a)
        }
        "sample" => {
            let bin = t
                .sample
                .clone()
                .ok_or("`sample` is not available (macOS only)")?;
            let name = format!("sample-{pid}-{}.txt", now_ms() / 1000);
            let out = profiles_dir().ok_or("no state directory")?.join(&name);
            (
                name,
                bin,
                [
                    &pid.to_string(),
                    &secs.to_string(),
                    "-file",
                    &out.display().to_string(),
                ]
                .map(String::from)
                .to_vec(),
            )
        }
        _ => {
            return Err(
                "nothing runnable for that tool and process; copy the command instead".into(),
            )
        }
    };
    let _busy = Busy::take().ok_or("a capture is already running")?;
    let dir = profiles_dir().ok_or("no state directory")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let out = timeout(Duration::from_secs(secs + 15), cmd.output())
        .await
        .map_err(|_| "the profiler did not finish in time".to_string())?
        .map_err(|e| e.to_string())?;
    let file = dir.join(&name);
    let len = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    if !out.status.success() || len == 0 {
        let _ = std::fs::remove_file(&file);
        return Err(format!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&out.stderr)
                .trim()
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    prune(&dir, MAX_FILES, MAX_DIR_BYTES);
    Ok(name)
}

/// Fetch a Go `net/http/pprof` profile from a site (or loopback port) and store it.
async fn pprof(site: &str, port: u64, kind: &str, secs: u64) -> Result<String, String> {
    if !(1..=30).contains(&secs) {
        return Err("duration must be 1-30 seconds".into());
    }
    let path = match kind {
        "profile" => format!("/debug/pprof/profile?seconds={secs}"),
        "heap" | "goroutine" | "allocs" | "block" | "mutex" => format!("/debug/pprof/{kind}"),
        _ => return Err("kind must be profile, heap, goroutine, allocs, block or mutex".into()),
    };
    let (label, t) = target(site, port, &path).await?;
    let _busy = Busy::take().ok_or("a capture is already running")?;
    let (status, body, _) = get(&t, MAX_FILE_BYTES, Duration::from_secs(secs + 15)).await?;
    if status != 200 || body.is_empty() {
        return Err(format!(
            "{} answered HTTP {status}; is net/http/pprof mounted?",
            t.path
        ));
    }
    let name = format!("pprof-{}-{kind}-{}.pb.gz", clean(&label), now_ms() / 1000);
    store(&name, &body)?;
    Ok(name)
}

// ---- flame graph layout ----------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub struct Rect {
    pub depth: u32,
    pub x: u64,
    pub w: u64,
    pub name: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Flame {
    pub total: u64,
    pub rects: Vec<Rect>,
}

const MAX_RECTS: usize = 4000;
const MAX_NODES: usize = 200_000;
const MAX_DEPTH: usize = 128;

/// Collapsed stacks (`a;b;c 12`, root first: py-spy `--format raw`, flamegraph.pl input) -> an icicle layout.
/// Children sort by name; rects narrower than 1/4000 of the total are dropped.
pub fn flame(text: &str) -> Flame {
    struct Node {
        name: String,
        w: u64,
        kids: BTreeMap<String, usize>,
    }
    let mut nodes = vec![Node {
        name: "all".into(),
        w: 0,
        kids: BTreeMap::new(),
    }];
    for line in text.lines() {
        let Some((stack, n)) = line.trim_end().rsplit_once(' ') else {
            continue;
        };
        let Ok(n) = n.parse::<u64>() else { continue };
        if n == 0 {
            continue;
        }
        nodes[0].w += n;
        let mut cur = 0;
        for f in stack
            .split(';')
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .take(MAX_DEPTH)
        {
            cur = match nodes[cur].kids.get(f) {
                Some(&i) => i,
                None if nodes.len() < MAX_NODES => {
                    nodes.push(Node {
                        name: f.chars().take(200).collect(),
                        w: 0,
                        kids: BTreeMap::new(),
                    });
                    let i = nodes.len() - 1;
                    nodes[cur].kids.insert(f.to_string(), i);
                    i
                }
                None => break,
            };
            nodes[cur].w += n;
        }
    }
    let total = nodes[0].w;
    let mut out = Flame {
        total,
        rects: vec![],
    };
    if total == 0 {
        return out;
    }
    let min = (total / 4000).max(1);
    let mut stack = vec![(0usize, 0u32, 0u64)];
    while let Some((i, depth, x)) = stack.pop() {
        if out.rects.len() >= MAX_RECTS {
            break;
        }
        out.rects.push(Rect {
            depth,
            x,
            w: nodes[i].w,
            name: nodes[i].name.clone(),
        });
        let mut kids: Vec<(u64, usize)> = vec![];
        let mut cx = x;
        for &k in nodes[i].kids.values() {
            if nodes[k].w >= min {
                kids.push((cx, k));
            }
            cx += nodes[k].w;
        }
        for (cx, k) in kids.into_iter().rev() {
            stack.push((k, depth + 1, cx));
        }
    }
    out
}

// ---- HTTP --------------------------------------------------------------------------------------

pub const PAGE: &str = include_str!("processes.html");

pub fn handles(path: &str) -> bool {
    path == "/processes" || path == "/processes.json" || path.starts_with("/processes/")
}

fn query(req: &Request<hyper::body::Incoming>, key: &str) -> Option<String> {
    req.uri()
        .query()?
        .split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
        .map(|v| {
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
}

fn raw(
    status: StatusCode,
    ctype: &str,
    name: &str,
    body: Vec<u8>,
) -> Response<crate::dumps::DumpsBody> {
    Response::builder()
        .status(status)
        .header("content-type", ctype)
        .header(
            "content-disposition",
            format!("attachment; filename=\"{name}\""),
        )
        .header("cache-control", "no-store")
        .header("x-content-type-options", "nosniff")
        .header(
            "content-security-policy",
            "default-src 'none'; frame-ancestors 'none'; sandbox",
        )
        .body(
            Full::new(Bytes::from(body))
                .map_err(|e: std::convert::Infallible| match e {})
                .boxed(),
        )
        .unwrap()
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<crate::dumps::DumpsBody> {
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let plain = |s: StatusCode, m: &'static str| crate::tinker::reply(s, "text/plain", m);
    if !crate::tinker::same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let token = crate::tinker::token_ok(hdr("x-paddock-tinker").as_deref());
    let json_reply =
        |v: Value| crate::tinker::reply(StatusCode::OK, "application/json", &v.to_string());
    let path = req.uri().path().to_string();
    match (req.method().clone(), path.as_str()) {
        (Method::GET, "/processes") => {
            crate::tinker::reply(StatusCode::OK, "text/html; charset=utf-8", PAGE)
        }
        (Method::GET, "/processes.json") => {
            LAST_VIEW.store(now_ms(), Ordering::Relaxed);
            json_reply(ring().lock().unwrap().view(now_ms()))
        }
        (Method::GET, "/processes/profile.json") => {
            let t = tools().await;
            let mut v = profiler_report(&t);
            v["profiles"] = json!(list_profiles());
            v["busy"] = json!(CAPTURING.load(Ordering::SeqCst));
            v["sites"] = json!(crate::tinker::site_names());
            if let Some(pid) = query(&req, "pid").and_then(|p| p.parse::<u32>().ok()) {
                let kind = ring().lock().unwrap().is_live(pid);
                v["hints"] = json!(kind.map(|k| hints(k, pid, &t)).unwrap_or_default().into_iter()
                    .map(|h| json!({"tool": h.tool, "installed": h.installed, "runnable": h.runnable, "cmd": h.cmd, "note": h.note})).collect::<Vec<_>>());
            }
            json_reply(v)
        }
        (Method::GET, "/processes/scrape.json") => {
            let key = match query(&req, "port").and_then(|p| p.parse::<u64>().ok()) {
                Some(p) => format!("port {p}"),
                None => query(&req, "site").unwrap_or_default(),
            };
            json_reply(
                scrapes()
                    .lock()
                    .unwrap()
                    .get(&key)
                    .map(|s| s.view(&key))
                    .unwrap_or(json!({"target": key, "metrics": []})),
            )
        }
        (Method::GET, p @ ("/processes/profile/dl" | "/processes/profile/flame")) => {
            let name = query(&req, "name").unwrap_or_default();
            let file = profiles_dir()
                .filter(|_| valid_name(&name))
                .map(|d| d.join(&name));
            let Some(bytes) = file.and_then(|f| std::fs::read(f).ok()) else {
                return plain(StatusCode::NOT_FOUND, "not found");
            };
            if p.ends_with("dl") {
                let ct = if name.ends_with(".gz") {
                    "application/gzip"
                } else {
                    "text/plain; charset=utf-8"
                };
                return raw(StatusCode::OK, ct, &name, bytes);
            }
            let f = flame(&String::from_utf8_lossy(&bytes));
            json_reply(
                json!({"name": name, "total": f.total, "rects": f.rects.iter().map(|r| json!([r.depth, r.x, r.w, r.name])).collect::<Vec<_>>()}),
            )
        }
        (Method::POST, "/processes/profile/import") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let base = clean(&query(&req, "name").unwrap_or_default());
            let base = base.trim_matches('-').trim_end_matches("-folded");
            let name = format!(
                "{}-{}.folded",
                if base.is_empty() { "import" } else { base },
                now_ms() / 1000
            );
            let Ok(body) = http_body_util::Limited::new(req.into_body(), MAX_FILE_BYTES)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::PAYLOAD_TOO_LARGE, "too large (8 MB max)");
            };
            json_reply(match store(&name, &body) {
                Ok(()) => json!({"ok": true, "name": name}),
                Err(e) => json!({"ok": false, "error": e}),
            })
        }
        (
            Method::POST,
            p @ ("/processes/scrape" | "/processes/profile/run" | "/processes/profile/pprof"),
        ) => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(body) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&body).unwrap_or_default();
            let (s, port, secs) = (
                v["site"].as_str().unwrap_or("").to_lowercase(),
                v["port"].as_u64().unwrap_or(0),
                v["secs"].as_u64().unwrap_or(10),
            );
            json_reply(match p {
                "/processes/scrape" => {
                    match do_scrape(&s, port, v["path"].as_str().unwrap_or("")).await {
                        Ok(view) => json!({"ok": true, "scrape": view}),
                        Err(e) => json!({"ok": false, "error": e}),
                    }
                }
                "/processes/profile/run" => match capture(
                    v["pid"].as_u64().unwrap_or(0) as u32,
                    v["tool"].as_str().unwrap_or(""),
                    secs,
                )
                .await
                {
                    Ok(name) => json!({"ok": true, "name": name}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
                _ => match pprof(&s, port, v["kind"].as_str().unwrap_or("profile"), secs).await {
                    Ok(name) => json!({"ok": true, "name": name}),
                    Err(e) => json!({"ok": false, "error": e}),
                },
            })
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // macOS `ps -Ao pid=,ppid=,pcpu=,rss=,etime=,time=,args=`
    const MAC: &str = "\
    1     0   0.0  12000 12-03:04:05   0:12.34 /sbin/launchd
98001     1   1.5  54256    03:54   0:01.50 /Applications/Paddock.app/Contents/MacOS/paddockd
98078 98001   0.0  33360    03:53   0:00.10 php-fpm: master process (/Users/me/.paddock/php/_opt_homebrew_opt_php_8_5_bin_php/fpm-off/php-fpm.conf)
98079 98078  12.5   9000    03:50   0:00.50 php-fpm: pool www
98100 98001  99.9 120000 01:02:03  1:02:03.00 node /Users/me/app/node_modules/.bin/vite --port 5173
98200 98001   0.0   8000       59   0:00.01 mysqld --password=hunter2 --port 3306
garbage line
";

    #[test]
    fn parses_ps_output_and_skips_junk() {
        let rows = parse_ps(MAC);
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[0].etime, 12 * 86400 + 3 * 3600 + 4 * 60 + 5);
        assert_eq!(rows[1].pid, 98001);
        assert!((rows[1].cpu_secs - 1.5).abs() < 1e-9);
        assert_eq!(rows[2].args, "php-fpm: master process (/Users/me/.paddock/php/_opt_homebrew_opt_php_8_5_bin_php/fpm-off/php-fpm.conf)");
        assert_eq!(rows[4].etime, 3723);
        assert!((rows[4].cpu_secs - 3723.0).abs() < 1e-9);
        assert_eq!(rows[5].etime, 59);
        // Linux style: integer CPU time, days in etime.
        let l = parse_ps("42 1 0.5 1024 2-00:00:01 00:00:07 /usr/bin/redis-server *:6379\n");
        assert_eq!((l[0].etime, l[0].cpu_secs), (172_801, 7.0));
        assert!(parse_etime("1:xx").is_none() && parse_cpu_time("").is_none());
    }

    #[test]
    fn walks_the_daemon_subtree_only() {
        let rows = parse_ps(MAC);
        let t: Vec<(usize, u32)> = tree(&rows, 98001)
            .iter()
            .map(|(d, r)| (*d, r.pid))
            .collect();
        assert_eq!(
            t,
            vec![(0, 98001), (1, 98078), (2, 98079), (1, 98100), (1, 98200)]
        );
        assert!(tree(&rows, 424242).is_empty());
        // A pid that is its own parent cannot loop forever.
        let cyc = vec![Row {
            pid: 5,
            ppid: 5,
            pcpu: 0.0,
            rss_kb: 0,
            etime: 0,
            cpu_secs: 0.0,
            args: "x".into(),
        }];
        assert_eq!(tree(&cyc, 5).len(), 1);
    }

    #[test]
    fn classifies_and_masks() {
        let k = |a: &str| classify(a).0;
        assert_eq!(k("php-fpm: master process (/x/php-fpm.conf)"), "fpm");
        assert_eq!(classify("php-fpm: pool www").1, "php-fpm worker");
        assert_eq!(k("php artisan queue:work --tries=3"), "queue");
        assert_eq!(k("/opt/homebrew/bin/mysqld --port 1"), "service");
        assert_eq!(k("node /a/node_modules/.bin/vite"), "node");
        assert_eq!(k("/usr/bin/python3 app.py"), "python");
        assert_eq!(
            k("/Applications/Paddock.app/Contents/MacOS/paddockd"),
            "daemon"
        );
        assert_eq!(k("sleep 5"), "other");
        assert_eq!(
            mask_args("mysqld --password=hunter2 --port 3306"),
            "mysqld --password=*** --port 3306"
        );
        assert_eq!(
            mask_args("tool --api-key abc123 --x 1"),
            "tool --api-key *** --x 1"
        );
        assert_eq!(
            mask_args("app postgres://bob:pw@localhost/db"),
            "app postgres://***@localhost/db"
        );
        assert!(mask_args(&"a ".repeat(400)).ends_with("..."));
    }

    #[test]
    fn maps_working_directories_to_sites() {
        let sites = vec![
            ("blog".to_string(), PathBuf::from("/w/blog")),
            ("api".to_string(), PathBuf::from("/w/blog/api")),
        ];
        assert_eq!(
            site_for(Path::new("/w/blog/api/src"), &sites).as_deref(),
            Some("api")
        );
        assert_eq!(
            site_for(Path::new("/w/blog/resources"), &sites).as_deref(),
            Some("blog")
        );
        assert_eq!(site_for(Path::new("/w/blogger"), &sites), None);
        let m = parse_lsof_cwd("p100\nfcwd\nn/w/blog\np101\nfcwd\nn/w/other dir\n");
        assert_eq!(m[&100], PathBuf::from("/w/blog"));
        assert_eq!(m[&101], PathBuf::from("/w/other dir"));
    }

    #[test]
    fn reads_linux_thread_counts() {
        assert_eq!(
            parse_threads_linux("Name:\tphp\nThreads:\t7\nVmRSS: 1 kB\n"),
            Some(7)
        );
        assert_eq!(parse_threads_linux("Name:\tphp\n"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn libproc_counts_our_own_threads() {
        assert!(threads(std::process::id()).unwrap() >= 1);
    }

    fn obs(pid: u32, ppid: u32, depth: usize, cpu_secs: f64, args: &str) -> Obs {
        Obs {
            row: Row {
                pid,
                ppid,
                pcpu: 7.0,
                rss_kb: 1000 + pid as u64,
                etime: 10,
                cpu_secs,
                args: args.into(),
            },
            depth,
            threads: Some(3),
            site: None,
        }
    }

    #[test]
    fn the_ring_is_bounded_in_samples_and_series() {
        let mut r = Ring::default();
        for i in 0..(MAX_SAMPLES as u64 + 50) {
            r.record(1_000 + i * 1000, &[obs(1, 0, 0, i as f64, "paddockd")]);
        }
        assert_eq!(r.series[&1].samples.len(), MAX_SAMPLES);
        // CPU is the delta: one CPU-second per second is 100%.
        assert!((r.series[&1].samples.back().unwrap().cpu - 100.0).abs() < 0.01);
        // Old samples fall out of the 15 minute window even under the count cap.
        let now = 1_000 + 2_000_000;
        r.record(now, &[obs(1, 0, 0, 5000.0, "paddockd")]);
        assert_eq!(r.series[&1].samples.len(), 1);
        // Many processes: never more than MAX_SERIES while they live.
        let many: Vec<Obs> = (100..100 + MAX_SERIES as u32 + 40)
            .map(|p| obs(p, 1, 1, 0.0, &format!("sleep {p}")))
            .collect();
        r.record(now + 1000, &many);
        assert!(r.series.len() <= MAX_SERIES);
    }

    #[test]
    fn dead_processes_age_out_and_restarts_are_counted() {
        let mut r = Ring::default();
        r.record(
            1000,
            &[
                obs(1, 0, 0, 0.0, "paddockd"),
                obs(10, 1, 1, 0.0, "node vite"),
            ],
        );
        r.record(2000, &[obs(1, 0, 0, 0.0, "paddockd")]);
        assert_eq!(r.is_live(10), None);
        // Same command, new pid under the daemon: one restart.
        r.record(
            3000,
            &[
                obs(1, 0, 0, 0.0, "paddockd"),
                obs(11, 1, 1, 0.0, "node vite"),
            ],
        );
        let v = r.view(3000);
        let p11 = v["procs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["pid"] == 11)
            .unwrap();
        assert_eq!(p11["restarts"], 1);
        assert_eq!(p11["kind"], "node");
        // The dead one is still listed (alive: false) until the window passes, then gone.
        assert_eq!(v["procs"].as_array().unwrap().len(), 3);
        r.record(3000 + WINDOW_MS + 1, &[obs(1, 0, 0, 0.0, "paddockd")]);
        assert_eq!(r.series.len(), 1);
    }

    #[test]
    fn sites_sum_their_processes() {
        let mut r = Ring::default();
        let mut a = obs(10, 1, 1, 0.0, "node a");
        a.site = Some("blog".into());
        let mut b = obs(11, 1, 1, 0.0, "node b");
        b.site = Some("blog".into());
        r.record(1000, &[a, b]);
        let v = r.view(1000);
        let blog = v["sites"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["site"] == "blog")
            .unwrap();
        assert_eq!(blog["rss_kb"], 1010 + 1011);
        assert_eq!(blog["procs"], 2);
    }

    #[test]
    fn stride_keeps_the_newest_point() {
        let v: Vec<u32> = (0..1000).collect();
        let s = stride(&v, 90);
        assert_eq!(s.len(), 90);
        assert_eq!((s[0], *s.last().unwrap()), (0, 999));
        assert_eq!(stride(&v[..5], 90), vec![0, 1, 2, 3, 4]);
    }

    const PROM: &str = r#"# HELP demo_requests_total Requests served.
# TYPE demo_requests_total counter
demo_requests_total{path="/",code="200"} 12
demo_requests_total{path="/a \"b\"\\x",code="500"} 3 1700000000
# TYPE demo_latency_seconds histogram
demo_latency_seconds_bucket{le="0.5"} 4
demo_latency_seconds_bucket{le="+Inf"} 5
demo_latency_seconds_sum 1.5
demo_latency_seconds_count 5
process_resident_memory_bytes 1.5e+07
broken{path="x 1
demo_nan NaN
demo_inf +Inf
"#;

    #[test]
    fn parses_the_prometheus_text_format() {
        let (m, cut) = parse_prom(PROM);
        assert!(!cut);
        assert_eq!(m.len(), 9, "{m:?}");
        assert_eq!(m[0].kind, "counter");
        assert_eq!(m[0].help, "Requests served.");
        assert_eq!(
            m[0].labels,
            vec![("path".into(), "/".into()), ("code".into(), "200".into())]
        );
        assert_eq!(m[1].labels[0].1, "/a \"b\"\\x");
        assert_eq!(m[1].value, 3.0);
        assert_eq!(m[2].kind, "histogram");
        assert_eq!(m[5].kind, "histogram");
        assert_eq!(m[6].value, 1.5e7);
        assert_eq!(m[6].kind, "untyped");
        assert!(m[7].value.is_nan() && m[8].value.is_infinite());
    }

    #[test]
    fn the_prometheus_parser_is_bounded() {
        let big: String = (0..MAX_PROM_SAMPLES + 10)
            .map(|i| format!("m_{i} {i}\n"))
            .collect();
        let (m, cut) = parse_prom(&big);
        assert_eq!(m.len(), MAX_PROM_SAMPLES);
        assert!(cut);
        let (m, _) = parse_prom(&format!("x{{{}}} 1\n", "a=\"1\",".repeat(40)));
        assert_eq!(m[0].labels.len(), 16);
        let (m, _) = parse_prom("a{b=\"\\");
        assert!(m.is_empty());
    }

    #[test]
    fn scrape_history_is_bounded_and_drops_vanished_series() {
        let mut s = Scrape::default();
        let m = |n: &str, v: f64| Metric {
            name: n.into(),
            kind: "gauge".into(),
            help: String::new(),
            labels: vec![],
            value: v,
        };
        for i in 0..(MAX_POINTS as u64 + 20) {
            s.push(
                i,
                1,
                "/metrics",
                vec![m("a", i as f64), m("b", f64::NAN)],
                false,
            );
        }
        assert_eq!(s.series["a{}"].len(), MAX_POINTS);
        assert!(
            s.series["b{}"].is_empty(),
            "non-finite values are not graphed"
        );
        s.push(999, 1, "/metrics", vec![m("a", 1.0)], false);
        assert!(!s.series.contains_key("b{}"));
        let many: Vec<Metric> = (0..MAX_SERIES_PER_TARGET + 50)
            .map(|i| m(&format!("m{i}"), 1.0))
            .collect();
        s.push(1000, 1, "/metrics", many, false);
        assert_eq!(s.series.len(), MAX_SERIES_PER_TARGET);
        assert_eq!(
            s.view("x")["metrics"].as_array().unwrap().len(),
            MAX_SERIES_PER_TARGET + 50
        );
    }

    #[test]
    fn flame_layout_nests_children_inside_parents() {
        let f = flame("main;a;x 3\nmain;a;y 2\nmain;b 5\nbad line\nmain;c nope\n");
        assert_eq!(f.total, 10);
        let r: Vec<(u32, u64, u64, &str)> = f
            .rects
            .iter()
            .map(|r| (r.depth, r.x, r.w, r.name.as_str()))
            .collect();
        assert_eq!(
            r,
            vec![
                (0, 0, 10, "all"),
                (1, 0, 10, "main"),
                (2, 0, 5, "a"),
                (3, 0, 3, "x"),
                (3, 3, 2, "y"),
                (2, 5, 5, "b")
            ]
        );
        assert_eq!(flame("").total, 0);
        // A tiny frame is dropped from the layout but still counts toward its parent.
        let big = "m;hot 100000\nm;cold 1\n".to_string();
        let f = flame(&big);
        assert_eq!(f.total, 100_001);
        assert!(f.rects.iter().all(|r| r.name != "cold"));
        // Depth is capped.
        let deep = format!(
            "{} 1\n",
            (0..500)
                .map(|i| format!("f{i}"))
                .collect::<Vec<_>>()
                .join(";")
        );
        assert!(flame(&deep).rects.len() <= MAX_DEPTH + 1);
    }

    #[test]
    fn profiler_discovery_uses_the_path_it_is_given() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("paddock-procs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |n: &str, body: &str| {
            let p = dir.join(n);
            std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script("py-spy", "exit 0");
        script("php", "echo 'Core,date,Xdebug,SPX|debug,profile'");
        std::fs::write(dir.join("rbspy"), "not executable").unwrap();
        let t = discover(dir.as_os_str(), true);
        assert_eq!(t.py_spy, Some(dir.join("py-spy")));
        assert_eq!(t.rbspy, None, "a non-executable file is not a tool");
        assert_eq!(t.node, None);
        assert!(t.xdebug && t.spx && !t.xhprof);
        assert_eq!(t.xdebug_mode, "debug,profile");
        let empty = discover(std::ffi::OsStr::new("/nonexistent-paddock-dir"), true);
        assert_eq!(empty.py_spy, None);
        assert!(!empty.xdebug);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hints_say_what_is_runnable() {
        let installed = Tools {
            py_spy: Some("/x/py-spy".into()),
            node: Some("/x/node".into()),
            xdebug: true,
            php: Some("/x/php".into()),
            ..Default::default()
        };
        let py = hints("python", 42, &installed);
        assert_eq!(
            py[0].cmd,
            "py-spy record -d 30 -f raw -o py-42.folded -p 42"
        );
        assert!(py[0].runnable);
        // With root required, the command carries sudo and the page will not run it.
        let rooted = Tools {
            root_needed: true,
            ..installed.clone()
        };
        let py = hints("python", 42, &rooted);
        assert!(
            py[0].cmd.starts_with("sudo py-spy")
                && !py[0].runnable
                && py[0].note.contains("needs root")
        );
        // Missing tool: the note says how to get it.
        let none = hints("python", 42, &Tools::default());
        assert!(!none[0].installed && none[0].note.contains("pipx install py-spy"));
        let node = hints("node", 7, &installed);
        assert!(node[0].cmd.contains("kill -USR1 7") && !node[0].runnable);
        let php = hints("fpm", 7, &installed);
        assert!(
            php.iter()
                .find(|h| h.tool == "xdebug profiler")
                .unwrap()
                .installed
        );
        assert!(!php.iter().find(|h| h.tool == "SPX").unwrap().installed);
        assert!(hints("daemon", 1, &installed).is_empty());
    }

    #[test]
    fn profile_names_and_pruning() {
        assert!(
            valid_name("py-spy-1-2.folded")
                && !valid_name("../x")
                && !valid_name(".hidden")
                && !valid_name("a/b")
                && !valid_name("")
        );
        let dir = std::env::temp_dir().join(format!("paddock-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..6 {
            std::fs::write(dir.join(format!("f{i}")), vec![0u8; 10]).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        prune(&dir, 4, 1000);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 4);
        assert!(!dir.join("f0").exists() && dir.join("f5").exists());
        prune(&dir, 10, 25);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
