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
//!
//! Two more browsable kinds share the routes: ClickHouse (`clickhouse client` on the native port
//! with `readonly=1`, which refuses writes, setting changes and table functions server-side) and
//! SQLite files inside linked sites (the `sqlite3` shell with `-safe -readonly`; a request names a
//! file only by an id that [`paddock_core::sqlitefiles::resolve`] confines to a site root).
//! Every other running engine is listed too, as `browse: "none"`, so the Connect tab can show its
//! URL, `.env` keys and per-language snippets; no data route will touch it.

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Method, Request, Response, StatusCode};
use paddock_core::catalog::{self, Browse, Sql};
use serde_json::{json, Value};
use std::path::PathBuf;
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
    Ch,
    Lite,
    /// Listed for its connection details only.
    Other,
}

#[derive(Clone)]
struct Inst {
    name: String,
    engine: String,
    /// 0 for a SQLite file.
    port: u16,
    kind: Kind,
    /// What requests call it: the port, or a SQLite file id.
    key: String,
    file: Option<PathBuf>,
}

/// The browsable kinds read data; everything else only shows how to connect.
fn browsable(k: Kind) -> bool {
    k != Kind::Other
}

/// The `(site, root)` pairs SQLite files may live in: the linked and parked sites.
fn site_roots() -> Vec<(String, PathBuf)> {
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

/// Every running service (SQL, ClickHouse, the rest as connect-only), then the SQLite files of the sites.
fn known() -> Vec<Inst> {
    let mut v: Vec<Inst> = Services::new()
        .list()
        .into_iter()
        .filter_map(|s| {
            let def = catalog::find(&s.engine)?;
            let kind = match (def.sql, catalog::browse_level(def)) {
                (Some(Sql::Postgres), _) => Kind::Pg,
                (Some(Sql::Mysql), _) => Kind::My,
                (None, Browse::ClickHouse) => Kind::Ch,
                _ => Kind::Other,
            };
            port_open(s.port).then(|| Inst {
                key: s.port.to_string(),
                name: s.name,
                engine: s.engine,
                port: s.port,
                kind,
                file: None,
            })
        })
        .collect();
    let roots = site_roots();
    v.extend(
        paddock_core::sqlitefiles::find(&roots)
            .into_iter()
            .map(|f| Inst {
                name: format!("{}: {}", f.site, f.rel),
                engine: "sqlite".into(),
                port: 0,
                kind: Kind::Lite,
                file: paddock_core::sqlitefiles::resolve(&f.id, &roots).ok(),
                key: f.id,
            }),
    );
    v
}

/// A language-snippet family for the Connect tab.
fn family(i: &Inst) -> &'static str {
    match (i.kind, catalog::find(&i.engine).map(|d| d.conn)) {
        (Kind::Pg, _) => "pg",
        (Kind::My, _) => "my",
        (Kind::Ch, _) => "clickhouse",
        (Kind::Lite, _) => "sqlite",
        (_, Some(catalog::Conn::Cockroach)) => "cockroach",
        (_, Some(catalog::Conn::Redis)) => "redis",
        (_, Some(catalog::Conn::Mongo)) => "mongo",
        (_, Some(catalog::Conn::Amqp)) => "amqp",
        (_, Some(catalog::Conn::Nats)) => "nats",
        (_, Some(catalog::Conn::Elasticsearch | catalog::Conn::OpenSearch)) => "elasticsearch",
        (_, Some(catalog::Conn::Surreal)) => "surreal",
        (_, Some(catalog::Conn::Influx)) => "influx",
        _ => "other",
    }
}

pub(crate) fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == name).then(|| {
            percent_encoding::percent_decode_str(&v.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned()
        })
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
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
}

fn quote_ident(kind: Kind, name: &str) -> String {
    match kind {
        Kind::My | Kind::Ch => format!("`{}`", name.replace('`', "``")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

fn quote_lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// One page of a table. `sort` is already checked against the real column list by the caller.
fn page_sql(kind: Kind, table: &str, sort: Option<(&str, bool)>, size: u64, page: u64) -> String {
    let size = size.clamp(1, MAX_PAGE);
    let order = sort
        .map(|(c, desc)| {
            format!(
                " ORDER BY {} {}",
                quote_ident(kind, c),
                if desc { "DESC" } else { "ASC" }
            )
        })
        .unwrap_or_default();
    format!(
        "SELECT * FROM {}{} LIMIT {} OFFSET {}",
        quote_ident(kind, table),
        order,
        size,
        page.saturating_mul(size).min(1 << 40)
    )
}

fn cut(s: &str) -> String {
    match s.char_indices().nth(CELL_MAX) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn is_secret_col(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "private_key",
        "remember",
    ]
    .iter()
    .any(|k| n.contains(k))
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
    text.lines()
        .map(|l| l.split('\t').map(unesc).collect())
        .collect()
}

/// Header + at most `max` rows (cells cut), and whether rows were dropped.
fn table_of(kind: Kind, text: &str, max: usize) -> (Vec<String>, Vec<Vec<String>>, bool) {
    let mut all = if kind == Kind::My {
        parse_batch(text)
    } else {
        parse_csv(text)
    };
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
    "insert", "update", "delete", "merge", "replace", "truncate", "into", "analyze", "analyse",
    "drop", "alter", "create", "grant", "revoke", "call", "do", "set", "lock", "load", "handler",
    "execute", "copy",
];
/// MySQL string functions that share a name with a statement: fine when called.
const CALLABLE: [&str; 3] = ["insert", "replace", "truncate"];
/// Server-side file/process/side-effect functions, by prefix.
const DENY_PREFIX: [&str; 17] = [
    "pg_read_",
    "pg_ls_",
    "pg_stat_file",
    "pg_file",
    "pg_advisory",
    "pg_terminate",
    "pg_cancel",
    "pg_reload",
    "set_config",
    "lo_",
    "dblink",
    "load_file",
    "sys_exec",
    "sys_eval",
    "nextval",
    "setval",
    "get_lock",
];

/// Is this one plain read-only statement? Tokenizes (strings, quoted identifiers) rather than
/// matching text, and refuses anything ambiguous between MySQL and Postgres: all comments,
/// backslashes, dollar quoting, and non-ASCII outside quotes. `Err` carries a reason for the UI.
fn classify(sql: &str) -> Result<(), String> {
    classify_with(sql, &[])
}

/// Table functions and clauses that reach files, the network or other servers (ClickHouse). The
/// server's `readonly=1` already refuses them; this is the second lock.
const CH_DENY: &[&str] = &[
    "settings",
    "url",
    "urlcluster",
    "file",
    "filecluster",
    "remote",
    "remotesecure",
    "s3",
    "s3cluster",
    "hdfs",
    "hdfscluster",
    "mysql",
    "postgresql",
    "mongodb",
    "redis",
    "sqlite",
    "jdbc",
    "odbc",
    "executable",
    "input",
    "cluster",
    "clusterallreplicas",
    "azureblobstorage",
    "gcs",
    "deltalake",
    "iceberg",
    "hudi",
    "format",
    "outfile",
    "infile",
];
/// SQLite shell functions that touch the filesystem (the shell's `-safe` removes them too).
const LITE_DENY: &[&str] = &[
    "attach",
    "detach",
    "pragma",
    "vacuum",
    "readfile",
    "writefile",
    "edit",
    "fsdir",
    "load_extension",
];

/// [`classify`] plus engine-specific words that may not appear (outside quotes).
fn classify_with(sql: &str, extra_deny: &[&str]) -> Result<(), String> {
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
                    Some(&x) if x.is_control() && !x.is_whitespace() => {
                        return Err("control characters aren't allowed".into())
                    }
                    Some(_) => j += 1,
                }
            }
            toks.push(Tok::Quoted);
            i = j + 1;
        } else if (ch == '-' && next == Some('-')) || (ch == '/' && next == Some('*')) || ch == '#'
        {
            return Err("comments aren't allowed".into());
        } else if ch == '\\' {
            return Err("backslashes aren't allowed".into());
        } else if ch == '$' {
            return Err("`$` (dollar quoting) isn't allowed".into());
        } else if ch == ';' {
            toks.push(Tok::Semi);
            i += 1;
        } else if ch.is_ascii_alphanumeric() || ch == '_' {
            let j = (i..c.len())
                .find(|&j| !(c[j].is_ascii_alphanumeric() || c[j] == '_'))
                .unwrap_or(c.len());
            toks.push(Tok::Word(
                c[i..j].iter().collect::<String>().to_ascii_lowercase(),
            ));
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
        if DENY_WORD.contains(&w.as_str())
            && !(CALLABLE.contains(&w.as_str()) && called)
            && !(w == "create" && after_show)
        {
            return Err(format!("`{w}` isn't allowed in a read-only statement"));
        }
        if extra_deny.contains(&w.as_str()) {
            return Err(format!("`{w}` isn't allowed here"));
        }
        if DENY_PREFIX.iter().any(|p| w.starts_with(p)) {
            return Err(format!("`{w}` isn't allowed in a read-only statement"));
        }
    }
    Ok(())
}

// ---- HTTP ----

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
fn query(
    i: &Inst,
    db: &str,
    sql: &str,
    max: usize,
) -> anyhow::Result<(Vec<String>, Vec<Vec<String>>, bool)> {
    let (text, cut_off) = match i.kind {
        Kind::Ch => Services::new().ch_exec(i.port, db, sql, TIMEOUT, MAX_BYTES)?,
        Kind::Lite => {
            let file = i
                .file
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("that SQLite file is no longer available"))?;
            crate::services::sqlite_exec(file, sql, TIMEOUT, MAX_BYTES)?
        }
        Kind::Other => anyhow::bail!("this engine has no data browser"),
        _ => {
            Services::new().db_exec(&i.engine, i.port, db, sql, false, Some(TIMEOUT), MAX_BYTES)?
        }
    };
    let (h, r, more) = table_of(i.kind, &text, max);
    Ok((h, r, more || cut_off))
}

fn route(method: &Method, path: &str, q: &str, body: &[u8], authed: bool) -> Response<DumpsBody> {
    let all = known();
    let body_v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let get = |k: &str| {
        if body.is_empty() {
            param(q, k)
        } else {
            body_v[k]
                .as_str()
                .map(str::to_string)
                .or_else(|| body_v[k].as_u64().map(|n| n.to_string()))
        }
    };
    if (method, path) == (&Method::GET, "/database/instances.json") {
        let rows: Vec<Value> = all
            .iter()
            .map(|i| {
                let secrets = paddock_core::secrets::of(None, &i.name);
                instance_json(i, authed.then_some(&secrets))
            })
            .collect();
        return json_reply(StatusCode::OK, json!(rows));
    }
    // `port` is the instance key: a port the daemon runs, or a SQLite file id it listed itself.
    let Some(inst) = get("port").and_then(|k| all.iter().find(|i| i.key == k)) else {
        return err(StatusCode::BAD_REQUEST, "unknown or stopped SQL service");
    };
    if !browsable(inst.kind) {
        return err(
            StatusCode::BAD_REQUEST,
            "this engine has no data browser; see Connect from code",
        );
    }
    let fail = |e: anyhow::Error| err(StatusCode::BAD_GATEWAY, &format!("{e:#}"));
    // The database name reaches `psql --dbname=` / the mysql argv: allow only plain identifiers,
    // never a connection string (`host=...`) or something option-shaped (`-x`).
    let db = get("db");
    if db
        .as_deref()
        .is_some_and(|d| !valid_ident(d) || d.starts_with('-'))
    {
        return err(StatusCode::BAD_REQUEST, "invalid database name");
    }
    let sys_db = match inst.kind {
        Kind::Pg => "postgres",
        Kind::Ch => "default",
        Kind::Lite => "main",
        _ => "information_schema",
    };
    match (method, path) {
        (&Method::GET, "/database/dbs.json") => {
            if inst.kind == Kind::Lite {
                return json_reply(StatusCode::OK, json!(["main"]));
            }
            let sql = match inst.kind {
                Kind::Pg => "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1",
                Kind::Ch => "SELECT name FROM system.databases ORDER BY 1",
                _ => "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1",
            };
            match query(inst, sys_db, sql, 1000) {
                Ok((_, rows, _)) => {
                    let hidden = [
                        "information_schema",
                        "mysql",
                        "performance_schema",
                        "sys",
                        "system",
                        "INFORMATION_SCHEMA",
                    ];
                    let names: Vec<_> = rows
                        .into_iter()
                        .filter_map(|r| r.into_iter().next())
                        .filter(|n| !hidden.contains(&n.as_str()))
                        .collect();
                    json_reply(StatusCode::OK, json!(names))
                }
                Err(e) => fail(e),
            }
        }
        // Read-only overview for the "Test and shared" panel: the instance's `_test` databases and the
        // site-to-site shares. Acting on them stays in `paddock db test|share`.
        (&Method::GET, "/database/links.json") => {
            if !matches!(inst.kind, Kind::Pg | Kind::My) {
                return json_reply(StatusCode::OK, json!({"tests": [], "shares": []}));
            }
            let sql = if inst.kind == Kind::Pg {
                "SELECT datname FROM pg_database WHERE NOT datistemplate ORDER BY 1"
            } else {
                "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY 1"
            };
            match query(inst, sys_db, sql, 1000) {
                Ok((_, rows, _)) => {
                    let names: Vec<String> = rows
                        .into_iter()
                        .filter_map(|r| r.into_iter().next())
                        .collect();
                    json_reply(
                        StatusCode::OK,
                        links_json(&names, &paddock_core::dbshare::Shares::load(None)),
                    )
                }
                Err(e) => fail(e),
            }
        }
        (&Method::GET, "/database/tables.json") => {
            let Some(db) = db else {
                return err(StatusCode::BAD_REQUEST, "db required");
            };
            // Estimates (the catalog's own statistics), so a huge table never stalls the list.
            let sql = match inst.kind {
                Kind::Pg => {
                    "SELECT c.relname, c.reltuples::bigint FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                     WHERE n.nspname = 'public' AND c.relkind IN ('r','p') ORDER BY 1"
                }
                Kind::Ch => "SELECT name, total_rows FROM system.tables WHERE database = currentDatabase() ORDER BY 1",
                Kind::Lite => "SELECT name, NULL FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY 1",
                _ => "SELECT TABLE_NAME, TABLE_ROWS FROM information_schema.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE' ORDER BY 1",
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
            let (Some(db), Some(table)) = (db, get("table")) else {
                return err(StatusCode::BAD_REQUEST, "db and table required");
            };
            if !valid_ident(&table) {
                return err(StatusCode::BAD_REQUEST, "unsupported table name");
            }
            let (size, page) = (
                get("size")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(50u64)
                    .clamp(1, MAX_PAGE),
                get("page").and_then(|s| s.parse().ok()).unwrap_or(0u64),
            );
            let k = inst.kind;
            let t = quote_lit(&table);
            let (cols_sql, idx_sql) = if k == Kind::Ch {
                (
                    format!("SELECT name, type, if(startsWith(type, 'Nullable'), 'YES', 'NO'), default_expression FROM system.columns WHERE database = currentDatabase() AND table = {t} ORDER BY position"),
                    format!("SELECT name, concat(type, ' (', expr, ')') FROM system.data_skipping_indices WHERE database = currentDatabase() AND table = {t} ORDER BY 1"),
                )
            } else if k == Kind::Lite {
                (
                    format!("SELECT name, type, CASE WHEN \"notnull\" = 1 THEN 'NO' ELSE 'YES' END, dflt_value FROM pragma_table_info({t}) ORDER BY cid"),
                    format!("SELECT name, COALESCE(sql, '(automatic)') FROM sqlite_master WHERE type = 'index' AND tbl_name = {t} ORDER BY 1"),
                )
            } else if k == Kind::Pg {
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
                // ClickHouse escapes a backtick with a backslash, not by doubling it: keep to plain names.
                let sort = get("sort")
                    .filter(|s| names.contains(&s.as_str()) && (k != Kind::Ch || valid_ident(s)));
                let desc = get("dir").as_deref() == Some("desc");
                let (_, idx, _) = query(inst, &db, &idx_sql, 200)?;
                let (_, n, _) = query(
                    inst,
                    &db,
                    &format!("SELECT COUNT(*) FROM {}", quote_ident(k, &table)),
                    1,
                )?;
                let (head, mut rows, more) = query(
                    inst,
                    &db,
                    &page_sql(k, &table, sort.as_deref().map(|s| (s, desc)), size, page),
                    size as usize,
                )?;
                if !authed {
                    let masked: Vec<usize> = head
                        .iter()
                        .enumerate()
                        .filter(|(_, h)| is_secret_col(h))
                        .map(|(i, _)| i)
                        .collect();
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
            let (Some(db), Some(sql)) = (db, get("sql")) else {
                return err(StatusCode::BAD_REQUEST, "db and sql required");
            };
            let checked = match inst.kind {
                Kind::Ch => classify_with(&sql, CH_DENY),
                Kind::Lite => classify_with(&sql, LITE_DENY),
                _ => classify(&sql),
            };
            if let Err(why) = checked {
                return err(StatusCode::BAD_REQUEST, &why);
            }
            let started = Instant::now();
            match query(inst, &db, &sql, RUN_ROWS) {
                Ok((columns, rows, more)) => json_reply(
                    StatusCode::OK,
                    json!({"columns": columns, "rows": rows, "truncated": more, "limit": RUN_ROWS, "ms": started.elapsed().as_millis() as u64}),
                ),
                Err(e) => fail(e),
            }
        }
        _ => reply(StatusCode::NOT_FOUND, "text/plain", "not found"),
    }
}

/// Drop generated secrets (empty fill), fixed passwords and `user:password@` from URLs.
fn redacted(c: paddock_core::dbtools::Connection) -> paddock_core::dbtools::Connection {
    let mut c = c.with_secrets(&Default::default());
    let strip = |v: &mut String| {
        if let Some((scheme, rest)) = v.split_once("://") {
            if let Some((user, host)) = rest.split_once('@') {
                if user.contains(':') {
                    *v = format!("{scheme}://{host}");
                }
            }
        }
    };
    c.password.clear();
    strip(&mut c.url);
    for (k, v) in c.env.iter_mut() {
        if ["PASSWORD", "PASS", "SECRET", "TOKEN", "API_KEY"]
            .iter()
            .any(|w| k.contains(w))
        {
            v.clear();
        }
        strip(v);
    }
    c
}

/// One row of `instances.json`: enough for the page to pick it, label it and show how to connect.
/// `secrets` is `Some` only for a request carrying the access token; without it every password,
/// key and URL credential is blank.
fn instance_json(i: &Inst, secrets: Option<&paddock_core::secrets::Secrets>) -> Value {
    let def = catalog::find(&i.engine);
    let conn = def.map(|d| {
        let c = paddock_core::dbtools::connection(d, i.port, None);
        match secrets {
            Some(s) => c.with_secrets(s),
            None => redacted(c),
        }
    });
    json!({
        "name": i.name, "engine": i.engine, "port": i.port, "id": i.key, "family": family(i),
        "browse": match i.kind {
            Kind::Pg | Kind::My => "sql",
            Kind::Ch => "clickhouse",
            Kind::Lite => "sqlite",
            Kind::Other => "none",
        },
        "url": conn.as_ref().map(|c| c.url.clone()),
        "ui": conn.as_ref().and_then(|c| c.ui.clone()),
        "env": conn.map(|c| c.env),
    })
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
        let names: Vec<String> = [
            "shop",
            "shop_test",
            "shop_test_2",
            "orphan_test",
            "shop@main",
            "other",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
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
        assert_eq!(
            tests[0],
            json!({"name": "shop_test", "base": "shop", "base_exists": true})
        );
        assert_eq!(
            tests[2]["base_exists"], false,
            "orphan_test has no orphan database"
        );
        assert_eq!(v["shares"][0]["owner"], "a");
        assert!(
            !v.to_string().contains("hunter2"),
            "saved secrets never reach the page"
        );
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
    fn clickhouse_denies_table_functions_and_settings() {
        for ok in [
            "select * from events limit 5",
            "select count() from system.tables",
            "show tables",
            "describe events",
            "select toDate(ts), count() from events group by 1 order by 1",
            "select 'url' as note, 'settings' from t",
        ] {
            assert_eq!(classify_with(ok, CH_DENY), Ok(()), "{ok:?}");
        }
        for bad in [
            "select * from url('http://evil.test/x', CSV)",
            "select * from file('/etc/passwd', CSV)",
            "select * from remote('10.0.0.1', db.t)",
            "select * from remoteSecure('h', d.t)",
            "select * from s3('https://b/x.csv')",
            "select * from mysql('h:3306', 'd', 't', 'u', 'p')",
            "select * from postgresql('h:5432', 'd', 't', 'u', 'p')",
            "select * from executable('x', TSV, 'a String')",
            "select * from input('a Int')",
            "select * from cluster('c', d.t)",
            "select * from t settings readonly = 0",
            "select * from t settings max_threads = 1",
            "select * from t format JSON",
            "select 1 into outfile '/tmp/x'",
            "insert into t values (1)",
            "create table x (a Int) engine = Memory",
            "drop table t",
            "alter table t delete where 1",
            "set readonly = 0",
            "optimize table t",
            "select * from t; drop table t",
            "select 1 -- x",
            "select '\\'' from t",
            "select * from URL('http://x', CSV)",
        ] {
            assert!(
                classify_with(bad, CH_DENY).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn sqlite_denies_file_functions_and_attach() {
        for ok in [
            "select * from users limit 5",
            "select name from sqlite_master where type = 'table'",
            "select * from pragma_table_info('users')",
        ] {
            assert_eq!(classify_with(ok, LITE_DENY), Ok(()), "{ok:?}");
        }
        for bad in [
            "select writefile('/tmp/x', 'y')",
            "select readfile('/etc/passwd')",
            "select edit('x')",
            "select load_extension('x')",
            "select * from fsdir('/')",
            "attach database '/tmp/x.db' as x",
            "pragma writable_schema = 1",
            "vacuum into '/tmp/x.db'",
            "select 1; attach database 'x' as y",
            ".shell id",
            ".open /tmp/x",
            "insert into t values (1)",
            "delete from t",
            "with x as (select 1) insert into t select * from x",
        ] {
            assert!(
                classify_with(bad, LITE_DENY).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn clickhouse_and_sqlite_pages_quote_like_their_dialect() {
        assert_eq!(
            page_sql(Kind::Ch, "events", Some(("ts", true)), 25, 2),
            "SELECT * FROM `events` ORDER BY `ts` DESC LIMIT 25 OFFSET 50"
        );
        assert_eq!(
            page_sql(Kind::Lite, "users", None, 50, 0),
            "SELECT * FROM \"users\" LIMIT 50 OFFSET 0"
        );
        // SQLite and ClickHouse print CSV, MySQL prints tab-separated text.
        assert_eq!(
            table_of(Kind::Lite, "a,b\n1,x\n", 5),
            (
                vec!["a".into(), "b".into()],
                vec![vec!["1".into(), "x".into()]],
                false
            )
        );
        assert_eq!(
            table_of(Kind::Ch, "\"a\"\n1\n", 5).1,
            vec![vec!["1".to_string()]]
        );
    }

    #[test]
    fn every_family_has_snippets_in_all_six_languages() {
        // The families `family()` can return, bar `pg`/`my` (their own builder) and `other`.
        for fam in [
            "clickhouse",
            "sqlite",
            "cockroach",
            "redis",
            "mongo",
            "amqp",
            "nats",
            "elasticsearch",
            "surreal",
            "influx",
        ] {
            let block = PAGE
                .split(&format!("\n  {fam}: {{"))
                .nth(1)
                .unwrap_or_else(|| panic!("no snippets for {fam}"))
                .split("\n  },")
                .next()
                .unwrap();
            for lang in ["go", "rust", "php", "node", "python", "ruby"] {
                assert!(
                    block.contains(&format!("\n    {lang}: ")),
                    "{fam} lacks {lang}"
                );
            }
        }
        // What the daemon calls a family is what the page keys its snippets by.
        let mk = |e: &str| Inst {
            name: e.into(),
            engine: e.into(),
            port: 1,
            kind: Kind::Other,
            key: "1".into(),
            file: None,
        };
        for (engine, fam) in [
            ("cockroachdb", "cockroach"),
            ("keydb", "redis"),
            ("mongodb", "mongo"),
            ("rabbitmq", "amqp"),
            ("nats", "nats"),
            ("elasticsearch", "elasticsearch"),
            ("opensearch", "elasticsearch"),
            ("surrealdb", "surreal"),
            ("influxdb", "influx"),
        ] {
            assert_eq!(family(&mk(engine)), fam, "{engine}");
            assert!(PAGE.contains(&format!("\n  {fam}: {{")), "{fam}");
        }
    }

    #[test]
    fn instances_say_what_they_can_browse() {
        let mk = |engine: &str, kind: Kind, port: u16| Inst {
            name: engine.into(),
            engine: engine.into(),
            port,
            kind,
            key: port.to_string(),
            file: None,
        };
        let v = instance_json(
            &mk("rabbitmq", Kind::Other, 5672),
            Some(&Default::default()),
        );
        assert_eq!(
            (v["browse"].as_str(), v["family"].as_str()),
            (Some("none"), Some("amqp"))
        );
        assert_eq!(v["ui"], "http://127.0.0.1:15672");
        assert_eq!(v["env"]["AMQP_URL"], "amqp://guest:guest@127.0.0.1:5672");
        let v = instance_json(&mk("clickhouse", Kind::Ch, 8123), Some(&Default::default()));
        assert_eq!(
            (v["browse"].as_str(), v["family"].as_str(), v["id"].as_str()),
            (Some("clickhouse"), Some("clickhouse"), Some("8123"))
        );
        assert_eq!(
            instance_json(&mk("postgres", Kind::Pg, 5432), Some(&Default::default()))["browse"],
            "sql"
        );
        assert_eq!(
            instance_json(
                &mk("mongodb", Kind::Other, 27017),
                Some(&Default::default())
            )["family"],
            "mongo"
        );
        assert_eq!(
            instance_json(&mk("keydb", Kind::Other, 6379), Some(&Default::default()))["family"],
            "redis"
        );
        assert_eq!(
            instance_json(
                &mk("cockroachdb", Kind::Other, 26257),
                Some(&Default::default())
            )["family"],
            "cockroach"
        );
        let lite = Inst {
            name: "shop: db.sqlite".into(),
            engine: "sqlite".into(),
            port: 0,
            kind: Kind::Lite,
            key: "sqlite:shop:db.sqlite".into(),
            file: None,
        };
        let v = instance_json(&lite, None);
        assert_eq!(
            (v["browse"].as_str(), v["family"].as_str(), v["id"].as_str()),
            (
                Some("sqlite"),
                Some("sqlite"),
                Some("sqlite:shop:db.sqlite")
            )
        );
        assert!(browsable(Kind::Ch) && browsable(Kind::Lite) && !browsable(Kind::Other));
    }

    #[test]
    fn quoting_and_pagination() {
        assert_eq!(quote_ident(Kind::Pg, "we\"ird"), "\"we\"\"ird\"");
        assert_eq!(quote_ident(Kind::My, "we`ird"), "`we``ird`");
        assert_eq!(quote_lit("o'brien"), "'o''brien'");
        assert_eq!(
            page_sql(Kind::Pg, "users", None, 50, 0),
            "SELECT * FROM \"users\" LIMIT 50 OFFSET 0"
        );
        assert_eq!(
            page_sql(Kind::My, "users", Some(("created_at", true)), 25, 3),
            "SELECT * FROM `users` ORDER BY `created_at` DESC LIMIT 25 OFFSET 75"
        );
        assert_eq!(
            page_sql(Kind::Pg, "t", Some(("a\"b", false)), 10_000, 2),
            "SELECT * FROM \"t\" ORDER BY \"a\"\"b\" ASC LIMIT 200 OFFSET 400"
        );
        assert_eq!(
            page_sql(Kind::Pg, "t", None, 0, u64::MAX),
            format!("SELECT * FROM \"t\" LIMIT 1 OFFSET {}", 1u64 << 40)
        );
        assert!(valid_ident("users") && valid_ident("wp_posts$1") && valid_ident("a-b"));
        for bad in ["host=evil.test", "postgresql://u@h/db", "a b", "x;y"] {
            assert!(!valid_ident(bad), "{bad}");
        }
        for bad in [
            "",
            "a b",
            "a;b",
            "a'b",
            "a\"b",
            "a`b",
            "a\\b",
            "é",
            &"x".repeat(65),
        ] {
            assert!(!valid_ident(bad), "{bad:?}");
        }
    }

    #[test]
    fn parses_client_output() {
        let csv = parse_csv("id,note\n1,\"a,b\"\n2,\"line1\nline2 \"\"q\"\"\"\n3,\n");
        assert_eq!(
            csv,
            vec![
                vec!["id", "note"],
                vec!["1", "a,b"],
                vec!["2", "line1\nline2 \"q\""],
                vec!["3", ""]
            ]
        );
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
        for c in [
            "password",
            "Password_Hash",
            "api_token",
            "remember_token",
            "client_secret",
        ] {
            assert!(is_secret_col(c), "{c}");
        }
        for c in ["id", "email", "name", "created_at"] {
            assert!(!is_secret_col(c), "{c}");
        }
    }

    #[test]
    fn instances_without_the_token_carry_no_secret() {
        let secrets: paddock_core::secrets::Secrets =
            ["s3cr3t-a", "s3cr3t-b", "s3cr3t-c", "s3cr3t-d"].map(String::from);
        for d in catalog::CATALOG {
            let i = Inst {
                name: d.name.into(),
                engine: d.name.into(),
                port: d.default_port,
                kind: Kind::Other,
                key: d.default_port.to_string(),
                file: None,
            };
            let open = instance_json(&i, None).to_string();
            for bad in ["s3cr3t", "{secret", "guest:guest"] {
                assert!(!open.contains(bad), "{}: {open}", d.name);
            }
        }
        let q = Inst {
            name: "q".into(),
            engine: "qdrant".into(),
            port: 6333,
            kind: Kind::Other,
            key: "6333".into(),
            file: None,
        };
        assert!(instance_json(&q, Some(&secrets))
            .to_string()
            .contains("s3cr3t-a"));
    }
}
