//! Database browser: tables, columns, indexes and rows of the local MySQL/MariaDB/Postgres
//! services, plus a read-only SQL runner, served on the dumps listener
//! (`http://127.0.0.1:9912/database`).
//!
//! Posture is the Redis browser's (Host check, CSP from [`tinker::reply`], `port` must be one of
//! the daemon's own listening SQL services) plus: everything runs through
//! [`Services::db_exec`], i.e. the same `psql`/`mysql` argv the `paddock db` commands use, as the
//! `dpl_ro` role (SELECT-only grants) in a read-only session with a 10 s limit and a byte cap.
//! The runner needs the per-daemon token and additionally passes [`classify`], a tokenizer-level
//! gate. That gate is defence in depth: the role and the read-only session are the fence.
//! Browsing masks cells of secret-looking columns unless the token is given.

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::catalog::{self, Sql};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

use crate::dumps::DumpsBody;
use crate::services::{port_open, Services};
use crate::tinker::{reply, same_origin, token_ok};

const PAGE: &str = include_str!("database.html");
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const RUN_ROWS: usize = 500;
const MAX_PAGE: u64 = 200;
const CELL_MAX: usize = 500;

pub fn handles(path: &str) -> bool {
    path == "/database" || path.starts_with("/database/")
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Pg,
    My,
}

#[derive(Clone)]
struct Inst {
    name: String,
    engine: String,
    port: u16,
    kind: Kind,
}

/// The listening SQL services, from the services config plus detected external engines.
fn known() -> Vec<Inst> {
    Services::new()
        .list()
        .into_iter()
        .filter_map(|s| {
            let kind = match catalog::find(&s.engine)?.sql? {
                Sql::Postgres => Kind::Pg,
                Sql::Mysql => Kind::My,
            };
            port_open(s.port).then(|| Inst { name: s.name, engine: s.engine, port: s.port, kind })
        })
        .collect()
}

pub(crate) fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| percent_encoding::percent_decode_str(&v.replace('+', " ")).decode_utf8_lossy().into_owned())
    })
}

fn json_reply(status: StatusCode, v: Value) -> Response<DumpsBody> {
    reply(status, "application/json", &v.to_string())
}

fn err(status: StatusCode, msg: &str) -> Response<DumpsBody> {
    json_reply(status, json!({"error": msg}))
}

// ---- pure helpers (unit-tested) ----

/// Table/column names we are willing to put in a query at all.
fn valid_ident(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
}

fn quote_ident(kind: Kind, name: &str) -> String {
    match kind {
        Kind::Pg => format!("\"{}\"", name.replace('"', "\"\"")),
        Kind::My => format!("`{}`", name.replace('`', "``")),
    }
}

fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// One page of a table. `sort` is already checked against the real column list by the caller.
fn page_sql(kind: Kind, table: &str, sort: Option<(&str, bool)>, size: u64, page: u64) -> String {
    let size = size.clamp(1, MAX_PAGE);
    let order = sort
        .map(|(c, desc)| format!(" ORDER BY {} {}", quote_ident(kind, c), if desc { "DESC" } else { "ASC" }))
        .unwrap_or_default();
    format!("SELECT * FROM {}{} LIMIT {} OFFSET {}", quote_ident(kind, table), order, size, page.saturating_mul(size).min(1 << 40))
}

fn cut(s: &str) -> String {
    match s.char_indices().nth(CELL_MAX) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn is_secret_col(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["password", "passwd", "secret", "token", "api_key", "apikey", "private_key", "remember"].iter().any(|k| n.contains(k))
}

/// psql `--csv` output: header then records; quotes may hold commas and newlines.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut any) = (false, false);
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        any = true;
        match (quoted, c) {
            (true, '"') if it.peek() == Some(&'"') => {
                it.next();
                cell.push('"');
            }
            (true, '"') => quoted = false,
            (true, c) => cell.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut cell)),
            (false, '\r') => {}
            (false, '\n') => {
                row.push(std::mem::take(&mut cell));
                rows.push(std::mem::take(&mut row));
                any = false;
            }
            (false, c) => cell.push(c),
        }
    }
    if any {
        row.push(cell);
        rows.push(row);
    }
    rows
}

/// `mysql --batch` output: tab-separated, with `\t \n \\ \0` escaped.
fn parse_batch(text: &str) -> Vec<Vec<String>> {
    let unesc = |s: &str| {
        let (mut o, mut it) = (String::new(), s.chars());
        while let Some(c) = it.next() {
            if c != '\\' {
                o.push(c);
                continue;
            }
            match it.next() {
                Some('t') => o.push('\t'),
                Some('n') => o.push('\n'),
                Some('0') => o.push('\0'),
                Some('\\') => o.push('\\'),
                Some(x) => {
                    o.push('\\');
                    o.push(x)
                }
                None => o.push('\\'),
            }
        }
        o
    };
    text.lines().map(|l| l.split('\t').map(unesc).collect()).collect()
}

/// Header + at most `max` rows (cells cut), and whether rows were dropped.
fn table_of(kind: Kind, text: &str, max: usize) -> (Vec<String>, Vec<Vec<String>>, bool) {
    let mut all = if kind == Kind::Pg { parse_csv(text) } else { parse_batch(text) };
    if all.is_empty() {
        return (vec![], vec![], false);
    }
    let head = all.remove(0);
    let more = all.len() > max;
    all.truncate(max);
    for r in &mut all {
        for c in r.iter_mut() {
            *c = cut(c);
        }
    }
    (head, all, more)
}

// ---- the read-only classifier ----

#[derive(PartialEq, Debug)]
enum Tok {
    Word(String),
    Quoted,
    Semi,
    Punct(char),
}

const START: [&str; 6] = ["select", "show", "describe", "desc", "explain", "with"];
/// Keywords that never belong in a read-only statement (CTE writes, `SELECT INTO`, `EXPLAIN ANALYZE`...).
const DENY_WORD: [&str; 22] = [
    "insert", "update", "delete", "merge", "replace", "truncate", "into", "analyze", "analyse", "drop", "alter", "create", "grant",
    "revoke", "call", "do", "set", "lock", "load", "handler", "execute", "copy",
];
/// MySQL string functions that share a name with a statement: fine when called.
const CALLABLE: [&str; 3] = ["insert", "replace", "truncate"];
/// Server-side file/process/side-effect functions, by prefix.
const DENY_PREFIX: [&str; 17] = [
    "pg_read_", "pg_ls_", "pg_stat_file", "pg_file", "pg_advisory", "pg_terminate", "pg_cancel", "pg_reload", "set_config", "lo_", "dblink",
    "load_file", "sys_exec", "sys_eval", "nextval", "setval", "get_lock",
];

/// Is this one plain read-only statement? Tokenizes (strings, quoted identifiers) rather than
/// matching text, and refuses anything ambiguous between MySQL and Postgres: all comments,
/// backslashes, dollar quoting, and non-ASCII outside quotes. `Err` carries a reason for the UI.
fn classify(sql: &str) -> Result<(), String> {
    let c: Vec<char> = sql.chars().collect();
    let (mut i, mut toks) = (0, Vec::new());
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch.is_control() && !ch.is_ascii_whitespace() {
            return Err("control characters aren't allowed".into());
        }
        if ch.is_ascii_whitespace() {
            i += 1;
        } else if !ch.is_ascii() {
            return Err("non-ASCII characters are only allowed inside quotes".into());
        } else if matches!(ch, '\'' | '"' | '`') {
            let mut j = i + 1;
            loop {
                match c.get(j) {
                    None => return Err("unterminated quote".into()),
                    Some(&q) if q == ch && c.get(j + 1) == Some(&ch) => j += 2,
                    Some(&q) if q == ch => break,
                    Some('\\') => return Err("backslashes aren't allowed".into()),
                    Some(&x) if x.is_control() && !x.is_whitespace() => return Err("control characters aren't allowed".into()),
                    Some(_) => j += 1,
                }
            }
            toks.push(Tok::Quoted);
            i = j + 1;
        } else if (ch == '-' && next == Some('-')) || (ch == '/' && next == Some('*')) || ch == '#' {
            return Err("comments aren't allowed".into());
        } else if ch == '\\' {
            return Err("backslashes aren't allowed".into());
        } else if ch == '$' {
            return Err("`$` (dollar quoting) isn't allowed".into());
        } else if ch == ';' {
            toks.push(Tok::Semi);
            i += 1;
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            let j = (i..c.len()).find(|&j| !(c[j].is_ascii_alphanumeric() || c[j] == '_')).unwrap_or(c.len());
            toks.push(Tok::Word(c[i..j].iter().collect::<String>().to_ascii_lowercase()));
            i = j;
        } else {
            toks.push(Tok::Punct(ch));
            i += 1;
        }
    }
    if let Some(p) = toks.iter().position(|t| *t == Tok::Semi) {
        if toks[p..].iter().any(|t| *t != Tok::Semi) {
            return Err("only one statement is allowed".into());
        }
        toks.truncate(p);
    }
    let Some(Tok::Word(first)) = toks.first() else {
        return Err("empty statement".into());
    };
    if !START.contains(&first.as_str()) {
        return Err("only SELECT, SHOW, DESCRIBE, EXPLAIN and WITH statements are allowed".into());
    }
    for (n, t) in toks.iter().enumerate() {
        let Tok::Word(w) = t else { continue };
        let called = toks.get(n + 1) == Some(&Tok::Punct('('));
        let after_show = n > 0 && toks[n - 1] == Tok::Word("show".into());
        if DENY_WORD.contains(&w.as_str()) && !(CALLABLE.contains(&w.as_str()) && called) && !(w == "create" && after_show) {
            return Err(format!("`{w}` isn't allowed in a read-only statement"));
        }
        if DENY_PREFIX.iter().any(|p| w.starts_with(p)) {
            return Err(format!("`{w}` isn't allowed in a read-only statement"));
        }
    }
    Ok(())
}

// ---- HTTP ----

pub async fn handle(req: Request<Incoming>) -> Response<DumpsBody> {
    let hdr = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok()).map(str::to_string);
    if !same_origin(hdr("host").as_deref(), hdr("origin").as_deref(), crate::dumps::port()) {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let authed = token_ok(hdr("x-paddock-tinker").as_deref());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let query = req.uri().query().unwrap_or("").to_string();
    if method == Method::GET && path == "/database" {
        return reply(StatusCode::OK, "text/html; charset=utf-8", PAGE);
    }
    let run = method == Method::POST && path == "/database/sql";
    if run && !authed {
        return reply(StatusCode::FORBIDDEN, "text/plain", "forbidden");
    }
    let body = if run {
        match Limited::new(req.into_body(), 64 * 1024).collect().await {
            Ok(c) => c.to_bytes(),
            Err(_) => return err(StatusCode::BAD_REQUEST, "request body too large"),
        }
    } else {
        Bytes::new()
    };
    tokio::task::spawn_blocking(move || route(&method, &path, &query, &body, authed))
        .await
        .unwrap_or_else(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"))
}

/// Run one daemon-built or classified statement and parse it.
fn query(i: &Inst, db: &str, sql: &str, max: usize) -> anyhow::Result<(Vec<String>, Vec<Vec<String>>, bool)> {
    let (text, cut_off) = Services::new().db_exec(&i.engine, i.port, db, sql, false, Some(TIMEOUT), MAX_BYTES)?;
    let (h, r, more) = table_of(i.kind, &text, max);
    Ok((h, r, more || cut_off))
}

fn route(method: &Method, path: &str, q: &str, body: &[u8], authed: bool) -> Response<DumpsBody> {
    let all = known();
    let body_v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let get = |k: &str| if body.is_empty() { param(q, k) } else { body_v[k].as_str().map(str::to_string).or_else(|| body_v[k].as_u64().map(|n| n.to_string())) };
    if (method, path) == (&Method::GET, "/database/instances.json") {
        let rows: Vec<Value> = all.iter().map(|i| json!({"name": i.name, "engine": i.engine, "port": i.port})).collect();
        return json_reply(StatusCode::OK, json!(rows));
    }
    let Some(inst) = get("port").and_then(|p| p.parse::<u16>().ok()).and_then(|p| all.iter().find(|i| i.port == p)) else {
        return err(StatusCode::BAD_REQUEST, "unknown or stopped SQL service");
    };
    let fail = |e: anyhow::Error| err(StatusCode::BAD_GATEWAY, &format!("{e:#}"));
    // The database name reaches `psql --dbname=` / the mysql argv: allow only plain identifiers,
    // never a connection string (`host=...`) or something option-shaped (`-x`).
    let db = get("db");
    if db.as_deref().is_some_and(|d| !valid_ident(d) || d.starts_with('-')) {
        return err(StatusCode::BAD_REQUEST, "invalid database name");
    }
    let sys_db = if inst.kind == Kind::Pg { "postgres" } else { "information_schema" };
    match (method, path) {
        (&Method::GET, "/database/dbs.json") => {
            let sql = if inst.kind == Kind::Pg {
                "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1"
            } else {
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1"
            };
            match query(inst, sys_db, sql, 1000) {
                Ok((_, rows, _)) => {
                    let hidden = ["information_schema", "mysql", "performance_schema", "sys"];
                    let names: Vec<_> = rows.into_iter().filter_map(|r| r.into_iter().next()).filter(|n| !hidden.contains(&n.as_str())).collect();
                    json_reply(StatusCode::OK, json!(names))
                }
                Err(e) => fail(e),
            }
        }
        // Read-only overview for the "Test and shared" panel: the instance's `_test` databases and the
        // site-to-site shares. Acting on them stays in `paddock db test|share`.
        (&Method::GET, "/database/links.json") => {
            let sql = if inst.kind == Kind::Pg {
                "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1"
            } else {
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1"
            };
            match query(inst, sys_db, sql, 1000) {
                Ok((_, rows, _)) => {
                    let names: Vec<String> = rows.into_iter().filter_map(|r| r.into_iter().next()).collect();
                    json_reply(StatusCode::OK, links_json(&names, &paddock_core::dbshare::Shares::load(None)))
                }
                Err(e) => fail(e),
            }
        }
        (&Method::GET, "/database/tables.json") => {
            let Some(db) = db else { return err(StatusCode::BAD_REQUEST, "db required") };
            // Estimates (the catalog's own statistics), so a huge table never stalls the list.
            let sql = if inst.kind == Kind::Pg {
                "SELECT c.relname, c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = 'public' AND c.relkind IN ('r','p') ORDER BY 1"
            } else {
                "SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE' ORDER BY 1"
            };
            match query(inst, &db, sql, 2000) {
                Ok((_, rows, more)) => {
                    let t: Vec<Value> = rows.iter().map(|r| json!({"name": r[0], "rows": r.get(1).and_then(|n| n.parse::<i64>().ok()).filter(|n| *n >= 0)})).collect();
                    json_reply(StatusCode::OK, json!({"tables": t, "truncated": more}))
                }
                Err(e) => fail(e),
            }
        }
        (&Method::GET, "/database/table.json") => {
            let (Some(db), Some(table)) = (db, get("table")) else { return err(StatusCode::BAD_REQUEST, "db and table required") };
            if !valid_ident(&table) {
                return err(StatusCode::BAD_REQUEST, "unsupported table name");
            }
            let (size, page) = (get("size").and_then(|s| s.parse().ok()).unwrap_or(50u64).clamp(1, MAX_PAGE), get("page").and_then(|s| s.parse().ok()).unwrap_or(0u64));
            let k = inst.kind;
            let t = quote_lit(&table);
            let (cols_sql, idx_sql) = if k == Kind::Pg {
                (
                    format!("SELECT column_name, data_type, is_nullable, column_default FROM information_schema.columns WHERE table_schema = 'public' AND table_name = {t} ORDER BY ordinal_position"),
                    format!("SELECT indexname, indexdef FROM pg_indexes WHERE schemaname = 'public' AND tablename = {t} ORDER BY 1"),
                )
            } else {
                (
                    format!("SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = {t} ORDER BY ORDINAL_POSITION"),
                    format!("SELECT INDEX_NAME, CONCAT(IF(MIN(NON_UNIQUE) = 0, 'UNIQUE ', ''), '(', GROUP_CONCAT(COLUMN_NAME ORDER BY SEQ_IN_INDEX), ')') FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = DATABASE() AND TABLE_NAME = {t} GROUP BY INDEX_NAME ORDER BY 1"),
                )
            };
            let work = || -> anyhow::Result<Value> {
                let (_, cols, _) = query(inst, &db, &cols_sql, 1000)?;
                if cols.is_empty() {
                    anyhow::bail!("no such table: {table}");
                }
                let names: Vec<&str> = cols.iter().map(|c| c[0].as_str()).collect();
                let sort = get("sort").filter(|s| names.contains(&s.as_str()));
                let desc = get("dir").as_deref() == Some("desc");
                let (_, idx, _) = query(inst, &db, &idx_sql, 200)?;
                let (_, n, _) = query(inst, &db, &format!("SELECT COUNT(*) FROM {}", quote_ident(k, &table)), 1)?;
                let (head, mut rows, more) = query(inst, &db, &page_sql(k, &table, sort.as_deref().map(|s| (s, desc)), size, page), size as usize)?;
                if !authed {
                    let masked: Vec<usize> = head.iter().enumerate().filter(|(_, h)| is_secret_col(h)).map(|(i, _)| i).collect();
                    for r in &mut rows {
                        for &i in &masked {
                            if r.get(i).is_some_and(|c| !c.is_empty()) {
                                r[i] = "••••••".into();
                            }
                        }
                    }
                }
                let col = |c: &Vec<String>, i| c.get(i).cloned().unwrap_or_default();
                Ok(json!({
                    "columns": cols.iter().map(|c| json!({"name": c[0], "type": col(c, 1), "nullable": col(c, 2) == "YES", "default": c.get(3)})).collect::<Vec<_>>(),
                    "indexes": idx.iter().map(|c| json!({"name": c[0], "def": col(c, 1)})).collect::<Vec<_>>(),
                    "total": n.first().and_then(|r| r[0].parse::<u64>().ok()),
                    "page": page, "size": size, "rows": rows, "more": more, "masked": !authed,
                    "sort": sort, "dir": if desc { "desc" } else { "asc" },
                }))
            };
            match work() {
                Ok(v) => json_reply(StatusCode::OK, v),
                Err(e) => fail(e),
            }
        }
        (&Method::POST, "/database/sql") => {
            let (Some(db), Some(sql)) = (db, get("sql")) else { return err(StatusCode::BAD_REQUEST, "db and sql required") };
            if let Err(why) = classify(&sql) {
                return err(StatusCode::BAD_REQUEST, &why);
            }
            let started = Instant::now();
            match query(inst, &db, &sql, RUN_ROWS) {
                Ok((columns, rows, more)) => json_reply(StatusCode::OK, json!({"columns": columns, "rows": rows, "truncated": more, "limit": RUN_ROWS, "ms": started.elapsed().as_millis() as u64})),
                Err(e) => fail(e),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

/// The `links.json` body: test databases among `names`, and the shares (their saved `.env` values stay out).
fn links_json(names: &[String], shares: &paddock_core::dbshare::Shares) -> Value {
    use paddock_core::dbshare::{is_test_db, test_base};
    let tests: Vec<Value> = names
        .iter()
        .filter(|n| is_test_db(n))
        .map(|n| {
            let base = test_base(n).unwrap_or("");
            json!({"name": n, "base": base, "base_exists": names.iter().any(|x| x == base)})
        })
        .collect();
    let links: Vec<Value> = shares
        .links
        .iter()
        .map(|l| json!({"sharer": l.sharer, "owner": l.owner, "engine": l.engine, "port": l.port, "database": l.database, "since": l.since}))
        .collect();
    json!({"tests": tests, "shares": links})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_json_lists_tests_and_hides_env_values() {
        use paddock_core::dbshare::{ShareLink, Shares};
        let names: Vec<String> = ["shop", "shop_test", "shop_test_2", "orphan_test", "shop@main", "other"].iter().map(|s| s.to_string()).collect();
        let mut shares = Shares::default();
        shares
            .add(ShareLink {
                sharer: "b".into(),
                owner: "a".into(),
                engine: "mysql".into(),
                port: Some(3306),
                database: "shop".into(),
                prev: [("DB_PASSWORD".to_string(), Some("hunter2".to_string()))].into(),
                since: "t".into(),
            })
            .unwrap();
        let v = links_json(&names, &shares);
        let tests = v["tests"].as_array().unwrap();
        assert_eq!(tests.len(), 3);
        assert_eq!(tests[0], json!({"name": "shop_test", "base": "shop", "base_exists": true}));
        assert_eq!(tests[2]["base_exists"], false, "orphan_test has no orphan database");
        assert_eq!(v["shares"][0]["owner"], "a");
        assert!(!v.to_string().contains("hunter2"), "saved secrets never reach the page");
    }

    #[test]
    fn accepts_plain_reads() {
        for s in [
            "select 1",
            "SELECT * FROM t WHERE a = 'x;drop table t'",
            "select 'it''s' , \"a;b\", `c;d` from t;",
            "select * from t;;",
            "show tables",
            "show create table users",
            "describe users",
            "desc users",
            "explain select * from t",
            "with x as (select 1) select * from x",
            "with recursive x(n) as (select 1 union all select n+1 from x where n < 3) select * from x",
            "select replace(a, 'x', 'y'), truncate(1.234, 1), insert('abc', 1, 1, 'x') from t",
            "select * from t order by a desc limit 5",
            "select 'héllo ✓' from t",
            "select a\n\tfrom t\r\nwhere b = 1",
            "select 1 union all select 2",
        ] {
            assert_eq!(classify(s), Ok(()), "{s:?}");
        }
    }

    #[test]
    fn rejects_adversarial_statements() {
        for s in [
            "",
            "   ",
            ";",
            ";drop table t",
            "select 1;drop table t",
            "select 1; drop table t;",
            "select 1\n;\ndrop table t",
            "SeLeCt 1; DrOp table t",
            "drop table t",
            "delete from t",
            "update t set a = 1",
            "insert into t values (1)",
            "call p()",
            "copy t to program 'x'",
            "values (1)",
            "(select 1)",
            "set session transaction read write",
            "begin",
            "with d as (delete from t returning *) select * from d",
            "with d as (insert into t values (1) returning *) select 1",
            "with d as (update t set a = 1 returning *) select * from d",
            "select * into newt from t",
            "select 1 into outfile '/tmp/x'",
            "select 1 into @v",
            "explain analyze delete from t",
            "explain analyze select 1",
            "explain (analyze) select 1",
            "select * from t for update",
            "select 1 -- x",
            "select 1 /* x */",
            "/*! drop table t */ select 1",
            "select /*+ x */ 1",
            "select 1 # x",
            "select '\\' ; drop table t; --'",
            "select '\\'' ; drop table t; --'",
            "select E'\\x41'",
            "select $$x$$",
            "select $a$x$a$",
            "select 1\0",
            "select 'a\0b'",
            "select 'abc; drop table t",
            "select \"abc",
            "select 1\u{ff1b}drop table t",
            "select\u{a0}1",
            "select 1\u{2028}; drop table t",
            "\u{ff53}\u{ff45}\u{ff4c}\u{ff45}\u{ff43}\u{ff54} 1",
            "sel\u{200b}ect 1",
            "select\u{feff}1",
            "select pg_read_file('/etc/passwd')",
            "select pg_catalog.pg_read_binary_file('x')",
            "select set_config('a', 'b', false)",
            "select lo_import('/etc/passwd')",
            "select dblink('x', 'drop table t')",
            "select load_file('/etc/passwd')",
            "select nextval('s')",
            "select get_lock('a', 1)",
            "select pg_advisory_lock(1)",
        ] {
            assert!(classify(s).is_err(), "{s:?} should be refused");
        }
    }

    #[test]
    fn quoting_and_pagination() {
        assert_eq!(quote_ident(Kind::Pg, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(Kind::My, "we`ird"), "`we``ird`");
        assert_eq!(quote_lit("o'brien"), "'o''brien'");
        assert_eq!(page_sql(Kind::Pg, "users", None, 50, 0), "SELECT * FROM \"users\" LIMIT 50 OFFSET 0");
        assert_eq!(page_sql(Kind::My, "users", Some(("created_at", true)), 25, 3), "SELECT * FROM `users` ORDER BY `created_at` DESC LIMIT 25 OFFSET 75");
        assert_eq!(page_sql(Kind::Pg, "t", Some(("a\"b", false)), 10_000, 2), "SELECT * FROM \"t\" ORDER BY \"a\"\"b\" ASC LIMIT 200 OFFSET 400");
        assert_eq!(page_sql(Kind::Pg, "t", None, 0, u64::MAX), format!("SELECT * FROM \"t\" LIMIT 1 OFFSET {}", 1u64 << 40));
        assert!(valid_ident("users") && valid_ident("wp_posts$1") && valid_ident("a-b"));
        for bad in ["host=evil.test", "postgresql://u@h/db", "a b", "x;y"] {
            assert!(!valid_ident(bad), "{bad}");
        }
        for bad in ["", "a b", "a;b", "a'b", "a\"b", "a`b", "a\\b", "é", &"x".repeat(65)] {
            assert!(!valid_ident(bad), "{bad:?}");
        }
    }

    #[test]
    fn parses_client_output() {
        let csv = parse_csv("id,note\n1,\"a,b\"\n2,\"line1\nline2 \"\"q\"\"\"\n3,\n");
        assert_eq!(csv, vec![vec!["id", "note"], vec!["1", "a,b"], vec!["2", "line1\nline2 \"q\""], vec!["3", ""]]);
        let batch = parse_batch("id\tnote\n1\ta\\tb\\nc\\\\d\n2\tNULL\n");
        assert_eq!(batch[1], vec!["1", "a\tb\nc\\d"]);
        assert_eq!(batch[2], vec!["2", "NULL"]);
        let (h, rows, more) = table_of(Kind::Pg, "a\n1\n2\n3\n", 2);
        assert_eq!((h, rows.len(), more), (vec!["a".to_string()], 2, true));
        assert_eq!(table_of(Kind::My, "", 5), (vec![], vec![], false));
        let long = "x".repeat(CELL_MAX + 40);
        assert_eq!(cut(&long).chars().count(), CELL_MAX + 1);
        assert_eq!(cut("short"), "short");
        assert_eq!(cut(&"é".repeat(CELL_MAX + 1)).chars().count(), CELL_MAX + 1);
    }

    #[test]
    fn secret_columns_are_recognised() {
        for c in ["password", "Password_Hash", "api_token", "remember_token", "client_secret"] {
            assert!(is_secret_col(c), "{c}");
        }
        for c in ["id", "email", "name", "created_at"] {
            assert!(!is_secret_col(c), "{c}");
        }
    }
}
