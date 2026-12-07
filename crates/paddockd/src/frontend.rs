//! Frontend panel (`/frontend`): dev-server status and parsed build errors per
//! site, a token-gated restart, and a read-only production bundle size report
//! with a diff against the last saved scan (`~/.paddock/state/frontend-scans.json`).
//!
//! The dev servers live behind the registry lock, so the supervision loop
//! publishes a snapshot here ([`publish`]) and drains restart requests
//! ([`take_restarts`]); the HTTP handler never touches the registry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use http_body_util::BodyExt;
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{json, Value};

use crate::devserver::DevInfo;

const PAGE: &str = include_str!("frontend.html");
static SNAP: Mutex<Vec<DevInfo>> = Mutex::new(Vec::new());
static RESTARTS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub fn publish(v: Vec<DevInfo>) {
    *SNAP.lock().unwrap() = v;
}
pub fn take_restarts() -> Vec<String> {
    std::mem::take(&mut *RESTARTS.lock().unwrap())
        .into_iter()
        .collect()
}
pub fn handles(path: &str) -> bool {
    matches!(
        path,
        "/frontend"
            | "/frontend.json"
            | "/frontend/bundle.json"
            | "/frontend/restart"
            | "/frontend/baseline"
    )
}

// ---- build output parsing -------------------------------------------------

#[derive(Debug, PartialEq, Clone)]
pub struct Diag {
    pub file: String,
    pub line: u32,
    pub col: u32,
    pub message: String,
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.next_if_eq(&'[').is_some() {
                while it.next_if(|c| !c.is_ascii_alphabetic()).is_some() {}
                it.next();
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

/// `path:12:5`, `path:12` or `path(12,5)`, splitting from the right so colons
/// in paths survive.
fn split_loc(s: &str) -> Option<(String, u32, u32)> {
    let s = s.trim().trim_end_matches(':');
    if let Some((f, rest)) = s.strip_suffix(')').and_then(|x| x.rsplit_once('(')) {
        let (l, c) = rest.split_once(',')?;
        return Some((
            f.to_string(),
            l.trim().parse().ok()?,
            c.trim().parse().ok()?,
        ));
    }
    let (rest, last) = s.rsplit_once(':')?;
    let last: u32 = last.parse().ok()?;
    if let Some((f, l)) = rest.rsplit_once(':') {
        if let Ok(l) = l.parse::<u32>() {
            return Some((f.to_string(), l, last));
        }
    }
    (!rest.is_empty() && !rest.contains(' ')).then(|| (rest.to_string(), last, 0))
}

/// Pull file:line + message pairs out of Vite, esbuild, webpack and tsc output.
pub fn parse_diags(text: &str) -> Vec<Diag> {
    let lines: Vec<String> = text.lines().map(strip_ansi).collect();
    let mut out: Vec<Diag> = Vec::new();
    // A message waiting for its location (esbuild, Vite).
    let mut pending: Option<String> = None;
    let flush = |p: &mut Option<String>, out: &mut Vec<Diag>| {
        if let Some(m) = p.take() {
            out.push(Diag {
                file: String::new(),
                line: 0,
                col: 0,
                message: m,
            });
        }
    };
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i].trim();
        i += 1;
        if let Some(rest) = l
            .split_once("[ERROR]")
            .or_else(|| l.split_once("Internal server error:"))
            .or_else(|| l.split_once("Pre-transform error:"))
            .map(|x| x.1)
        {
            flush(&mut pending, &mut out);
            pending = Some(rest.trim().to_string());
        } else if let Some(rest) = l.strip_prefix("ERROR in ") {
            // webpack: `ERROR in ./src/a.js 12:5-20`, message on the next line.
            flush(&mut pending, &mut out);
            let mut parts = rest.split_whitespace();
            let file = parts.next().unwrap_or("").to_string();
            let (line, col) = parts
                .next()
                .and_then(|p| p.split('-').next())
                .and_then(|p| p.split_once(':'))
                .map(|(a, b)| (a.parse().unwrap_or(0), b.parse().unwrap_or(0)))
                .unwrap_or((0, 0));
            let message = lines[i..]
                .iter()
                .map(|s| s.trim())
                .find(|s| !s.is_empty())
                .unwrap_or("")
                .to_string();
            out.push(Diag {
                file,
                line,
                col,
                message,
            });
        } else if let Some(((file, line, col), msg)) = l
            .split_once(": error ")
            .and_then(|(h, m)| Some((split_loc(h)?, m)))
        {
            // tsc: `src/a.ts(12,5): error TS2322: msg`
            out.push(Diag {
                file,
                line,
                col,
                message: msg.to_string(),
            });
        } else if let Some(((file, line, col), msg)) = l
            .split_once(" - error ")
            .and_then(|(h, m)| Some((split_loc(h)?, m)))
        {
            out.push(Diag {
                file,
                line,
                col,
                message: msg.to_string(),
            });
        } else if pending.is_some() {
            // esbuild: `    src/a.js:3:7:` ; Vite: `File: /abs/a.vue:12:5`
            let cand = l.strip_prefix("File:").unwrap_or(l).trim();
            if !cand.contains(' ') {
                if let Some((file, line, col)) = split_loc(cand) {
                    out.push(Diag {
                        file,
                        line,
                        col,
                        message: pending.take().unwrap(),
                    });
                }
            }
        }
    }
    flush(&mut pending, &mut out);
    out
}

fn classify(l: &str) -> &'static str {
    let low = l.to_ascii_lowercase();
    if low.contains("error")
        || low.contains("failed to")
        || l.contains('✘')
        || low.contains("module not found")
    {
        "err"
    } else if low.contains("hmr") || low.contains("page reload") || low.contains("hot updated") {
        "hmr"
    } else if low.contains("warn") {
        "warn"
    } else {
        ""
    }
}

// ---- gzip size estimate ---------------------------------------------------

/// (symbol, extra bits) for a length/distance, deflate-style: exact below 4,
/// then two symbols per power of two.
fn bucket(v: u32) -> (u32, u32) {
    if v < 4 {
        return (v, 0);
    }
    let nb = 31 - v.leading_zeros();
    (2 * nb + ((v >> (nb - 1)) & 1), nb - 1)
}

fn entropy_bits(h: &BTreeMap<u32, u64>) -> f64 {
    let total: u64 = h.values().sum();
    h.values()
        .map(|&c| -(c as f64) * (c as f64 / total as f64).log2())
        .sum()
}

/// Estimate of `gzip -6` output size: greedy LZ77 (32K window, short hash
/// chains), then the Shannon cost of the literal/length and distance streams
/// plus extra bits. Roughly within 10-15% of real gzip, with no dependency.
// ponytail: an estimate, not real deflate; swap in flate2 if exact sizes matter.
pub fn gzip_estimate(d: &[u8]) -> usize {
    const HB: usize = 1 << 15;
    let mut head = vec![usize::MAX; HB];
    let mut prev = vec![usize::MAX; d.len()];
    let (mut ll, mut dd): (BTreeMap<u32, u64>, BTreeMap<u32, u64>) = Default::default();
    let mut extra = 0u64;
    let hash = |i: usize| {
        (((d[i] as usize) << 10) ^ ((d[i + 1] as usize) << 5) ^ d[i + 2] as usize) & (HB - 1)
    };
    let mut i = 0;
    while i < d.len() {
        let (mut best, mut bd) = (0usize, 0usize);
        if i + 3 <= d.len() {
            let mut p = head[hash(i)];
            for _ in 0..16 {
                if p == usize::MAX || i - p > 32768 {
                    break;
                }
                let n = d[p..]
                    .iter()
                    .zip(&d[i..])
                    .take(258)
                    .take_while(|(a, b)| a == b)
                    .count();
                if n > best {
                    (best, bd) = (n, i - p);
                }
                p = prev[p];
            }
        }
        let step = if best >= 3 {
            let (ls, le) = bucket(best as u32);
            let (ds, de) = bucket(bd as u32);
            *ll.entry(1000 + ls).or_default() += 1;
            *dd.entry(ds).or_default() += 1;
            extra += (le + de) as u64;
            best
        } else {
            *ll.entry(d[i] as u32).or_default() += 1;
            1
        };
        #[allow(clippy::needless_range_loop)] // `j` is also the value stored
        for j in i..i + step {
            if j + 3 <= d.len() {
                let h = hash(j);
                prev[j] = head[h];
                head[h] = j;
            }
        }
        i += step;
    }
    ((entropy_bits(&ll) + entropy_bits(&dd) + extra as f64) / 8.0).ceil() as usize + 18 + 60
}

// ---- bundle scan ----------------------------------------------------------

const OUT_DIRS: &[&str] = &[
    "public/build",
    "public/dist",
    "public/assets",
    "dist",
    "build",
    ".next/static",
    ".output/public",
    "out",
];
const MAX_FILES: usize = 5000;
const MAX_DEPTH: usize = 8;
const MAX_READ: u64 = 4 << 20;
const MAX_TOTAL_READ: u64 = 128 << 20;
const TEXT_EXT: &[&str] = &[
    "js",
    "mjs",
    "cjs",
    "css",
    "html",
    "json",
    "svg",
    "txt",
    "xml",
    "webmanifest",
];

#[derive(Debug, Default, Clone)]
pub struct Scan {
    pub dirs: Vec<String>,
    /// path (relative to the project) -> (raw bytes, estimated gzip bytes)
    pub files: BTreeMap<String, (u64, u64)>,
    pub truncated: bool,
}

pub fn scan_project(project: &Path) -> Scan {
    let mut s = Scan::default();
    let mut read_budget = MAX_TOTAL_READ;
    for d in OUT_DIRS {
        let root = project.join(d);
        // Never follow a symlinked build dir out of the project.
        if root.symlink_metadata().map(|m| m.is_dir()).unwrap_or(false) {
            s.dirs.push((*d).to_string());
            walk(project, &root, 0, &mut s, &mut read_budget);
        }
    }
    s
}

fn walk(project: &Path, dir: &Path, depth: usize, s: &mut Scan, budget: &mut u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let Ok(m) = p.symlink_metadata() else {
            continue;
        };
        if m.is_dir() {
            if depth < MAX_DEPTH {
                walk(project, &p, depth + 1, s, budget);
            }
        } else if m.is_file() && p.extension().is_none_or(|x| x != "map") {
            if s.files.len() >= MAX_FILES {
                s.truncated = true;
                return;
            }
            let rel = p
                .strip_prefix(project)
                .unwrap_or(&p)
                .to_string_lossy()
                .into_owned();
            let ext = p
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let raw = m.len();
            let gz = if TEXT_EXT.contains(&ext.as_str()) && *budget > 0 {
                read_capped(&p, MAX_READ.min(*budget)).map_or(raw, |buf| {
                    *budget = budget.saturating_sub(buf.len() as u64);
                    let est = gzip_estimate(&buf) as u64;
                    // Scale a truncated read up to the whole file.
                    if (buf.len() as u64) < raw {
                        est * raw / buf.len().max(1) as u64
                    } else {
                        est
                    }
                })
            } else {
                raw
            };
            s.files.insert(rel, (raw, gz.min(raw + 78)));
        }
    }
}

fn read_capped(p: &Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(p)
        .ok()?
        .take(cap)
        .read_to_end(&mut buf)
        .ok()?;
    Some(buf)
}

/// Report: files largest-gzip first, totals, and the delta against `prev`
/// (path -> gzip bytes) when there is one.
pub fn report(s: &Scan, prev: Option<&BTreeMap<String, u64>>) -> Value {
    let mut rows: Vec<_> = s.files.iter().collect();
    rows.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then(a.0.cmp(b.0)));
    let (raw, gz): (u64, u64) = s.files.values().fold((0, 0), |a, v| (a.0 + v.0, a.1 + v.1));
    let list: Vec<Value> = rows
        .iter()
        .take(200)
        .map(|(p, (r, g))| {
            let delta = prev.map(|pv| *g as i64 - pv.get(*p).copied().unwrap_or(0) as i64);
            json!({"path": p, "raw": r, "gzip": g, "delta": delta, "new": prev.is_some_and(|pv| !pv.contains_key(*p))})
        })
        .collect();
    let removed: Vec<Value> = prev
        .map(|pv| {
            pv.iter()
                .filter(|(p, _)| !s.files.contains_key(*p))
                .map(|(p, g)| json!({"path": p, "gzip": g}))
                .take(50)
                .collect()
        })
        .unwrap_or_default();
    json!({
        "dirs": s.dirs, "files": list, "removed": removed, "count": s.files.len(), "truncated": s.truncated,
        "total_raw": raw, "total_gzip": gz,
        "total_delta": prev.map(|pv| gz as i64 - pv.values().sum::<u64>() as i64),
        "has_baseline": prev.is_some(),
    })
}

// ---- stored baselines -----------------------------------------------------

fn store_path() -> Option<PathBuf> {
    paddock_core::paths::state_dir(None)
        .ok()
        .map(|d| d.join("frontend-scans.json"))
}
fn load_store() -> BTreeMap<String, BTreeMap<String, u64>> {
    store_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
fn save_baseline(site: &str, s: &Scan) -> std::io::Result<()> {
    let p = store_path().ok_or_else(|| std::io::Error::other("no state dir"))?;
    let mut all = load_store();
    all.insert(
        site.to_string(),
        s.files.iter().map(|(k, v)| (k.clone(), v.1)).collect(),
    );
    std::fs::create_dir_all(p.parent().unwrap())?;
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&all)?)?;
    std::fs::rename(tmp, p)
}

// ---- HTTP -----------------------------------------------------------------

fn sites() -> Vec<(String, PathBuf)> {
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

fn list_json() -> Value {
    let snap = SNAP.lock().unwrap().clone();
    let rows: Vec<Value> = sites()
        .into_iter()
        .map(|(name, _)| {
            let dev = snap.iter().find(|d| d.site == name).map(|d| {
                let text = crate::devserver::tail(Path::new(&d.log), 64 * 1024).unwrap_or_default();
                let errors: Vec<Value> = parse_diags(&text)
                    .into_iter()
                    .rev()
                    .take(20)
                    .map(|g| json!({"file": g.file, "line": g.line, "col": g.col, "message": g.message}))
                    .collect();
                let all: Vec<String> = text.lines().map(strip_ansi).collect();
                let output: Vec<Value> = all[all.len().saturating_sub(150)..].iter().map(|l| json!({"t": l, "k": classify(l)})).collect();
                json!({"running": d.running, "port": d.port, "uptime_secs": d.uptime_secs, "restarts": d.restarts,
                       "detail": d.detail, "script": d.script, "output": output, "errors": errors})
            });
            json!({"name": name, "dev": dev})
        })
        .collect();
    json!({"sites": rows})
}

async fn bundle(site: &str, save: bool) -> Value {
    let Some((name, path)) = sites().into_iter().find(|(n, _)| n == site) else {
        return json!({"error": "no such site"});
    };
    let r = tokio::task::spawn_blocking(move || {
        let s = scan_project(&path);
        let prev = load_store().remove(&name);
        let rep = report(&s, prev.as_ref());
        let saved = save.then(|| save_baseline(&name, &s).is_ok());
        (rep, saved)
    })
    .await;
    match r {
        Ok((mut rep, saved)) => {
            rep["saved"] = json!(saved);
            rep
        }
        Err(_) => json!({"error": "scan failed"}),
    }
}

pub async fn handle(req: Request<hyper::body::Incoming>) -> Response<crate::dumps::DumpsBody> {
    use crate::tinker::{reply, same_origin, token_ok};
    let hdr = |n: &str| {
        req.headers()
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let plain = |s: StatusCode, m: &str| reply(s, "text/plain", m);
    if !same_origin(
        hdr("host").as_deref(),
        hdr("origin").as_deref(),
        crate::dumps::port(),
    ) {
        return plain(StatusCode::FORBIDDEN, "forbidden");
    }
    let token = token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let site = req
        .uri()
        .query()
        .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("site=")))
        .map(|s| s.to_lowercase())
        .unwrap_or_default();
    let j = |v: Value| reply(StatusCode::OK, "application/json", &v.to_string());
    match (&method, path.as_str()) {
        (&Method::GET, "/frontend") => reply(StatusCode::OK, "text/html; charset=utf-8", PAGE),
        (&Method::GET, "/frontend.json") => j(list_json()),
        (&Method::GET, "/frontend/bundle.json") => j(bundle(&site, false).await),
        (&Method::POST, "/frontend/restart" | "/frontend/baseline") => {
            if !token {
                return plain(StatusCode::FORBIDDEN, "forbidden");
            }
            let Ok(raw) = http_body_util::Limited::new(req.into_body(), 1024)
                .collect()
                .await
                .map(|c| c.to_bytes())
            else {
                return plain(StatusCode::BAD_REQUEST, "bad body");
            };
            let v: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let site = v["site"].as_str().unwrap_or("").to_lowercase();
            if path == "/frontend/baseline" {
                return j(bundle(&site, true).await);
            }
            let known = SNAP.lock().unwrap().iter().any(|d| d.site == site);
            if known {
                RESTARTS.lock().unwrap().insert(site);
            }
            j(
                json!({"ok": known, "error": if known { Value::Null } else { json!("that site has no dev server") }}),
            )
        }
        _ => plain(StatusCode::NOT_FOUND, "not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_esbuild_vite_webpack_tsc() {
        let t = "\x1b[31m✘ [ERROR]\x1b[0m Could not resolve \"lodash\"\n\n    resources/js/app.js:3:7:\n      3 │ import\n\
                 12:00:01 [vite] Internal server error: Unexpected token\n  Plugin: vite:vue\n  File: /p/src/A.vue:12:5\n\
                 ERROR in ./src/index.js 12:5-20\nModule not found: Error: Can't resolve './x'\n\
                 src/a.ts(7,3): error TS2322: Type 'x' is not assignable\n\
                 src/b.ts:9:1 - error TS1005: ';' expected.\n[ERROR] orphan";
        let d = parse_diags(t);
        assert_eq!(
            d[0],
            Diag {
                file: "resources/js/app.js".into(),
                line: 3,
                col: 7,
                message: "Could not resolve \"lodash\"".into()
            }
        );
        assert_eq!(
            d[1],
            Diag {
                file: "/p/src/A.vue".into(),
                line: 12,
                col: 5,
                message: "Unexpected token".into()
            }
        );
        assert_eq!(
            (d[2].file.as_str(), d[2].line, d[2].col),
            ("./src/index.js", 12, 5)
        );
        assert!(d[2].message.starts_with("Module not found"));
        assert_eq!(
            (d[3].file.as_str(), d[3].line, d[3].col),
            ("src/a.ts", 7, 3)
        );
        assert_eq!((d[4].file.as_str(), d[4].line), ("src/b.ts", 9));
        assert_eq!((d[5].file.as_str(), d[5].message.as_str()), ("", "orphan"));
        assert!(parse_diags("[vite] hmr update /src/a.js").is_empty());
        assert_eq!(classify("12:00 [vite] hmr update /a.js"), "hmr");
    }

    #[test]
    fn gzip_estimate_tracks_compressibility() {
        let text = "function render(props) { return props.items.map(i => i.name); }\n".repeat(200);
        let e = gzip_estimate(text.as_bytes());
        assert!(e < text.len() / 10, "{e}");
        let mut x = 12345u32;
        let noise: Vec<u8> = (0..20000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        let n = gzip_estimate(&noise);
        assert!(n > 18000 && n < 21500, "{n}");
        assert!(gzip_estimate(b"") < 200);
    }

    #[test]
    fn scan_orders_and_diffs() {
        let d = std::env::temp_dir().join(format!("pdk-fe-{}", std::process::id()));
        let b = d.join("public/build/assets");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(b.join("big.js"), "var a = 1;\n".repeat(5000)).unwrap();
        std::fs::write(b.join("small.css"), "a{}").unwrap();
        std::fs::write(b.join("big.js.map"), "{}").unwrap();
        let s = scan_project(&d);
        assert_eq!(s.dirs, ["public/build"]);
        assert_eq!(s.files.len(), 2);
        let prev: BTreeMap<String, u64> = [
            ("public/build/assets/small.css".to_string(), 1),
            ("public/build/gone.js".to_string(), 9),
        ]
        .into();
        let r = report(&s, Some(&prev));
        assert_eq!(r["files"][0]["path"], "public/build/assets/big.js");
        assert_eq!(r["files"][0]["new"], true);
        assert_eq!(r["removed"][0]["path"], "public/build/gone.js");
        let _ = std::fs::remove_dir_all(&d);
    }
}
