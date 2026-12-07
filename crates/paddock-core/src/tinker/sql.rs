//! SQL Tinker: runs the statement with the database's own client against the
//! site's configured database and turns the rows into the usual value nodes.
//!
//! Read-only unless `options.allow_write` (and not `read_only`):
//! * SQLite: `sqlite3 -readonly -safe` (`-safe` also blocks `.shell`);
//! * Postgres / MySQL: one single statement that starts like a read, in a
//!   read-only session. Client meta commands are refused in every mode, since
//!   `\!` and `system` run shell commands.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use super::events::{Event, Node};
use super::lang::{emit, error, finish, start, Ctx};
use super::Outcome;

#[derive(Debug, PartialEq)]
pub(super) enum Db {
    Sqlite(PathBuf),
    Server {
        postgres: bool,
        host: String,
        port: u16,
        user: String,
        password: String,
        database: String,
    },
}

fn dotenv(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim().trim_start_matches("export ");
        if let Some((k, v)) = line.split_once('=').filter(|_| !line.starts_with('#')) {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|x| x.strip_suffix('"'))
                .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
                .unwrap_or(v);
            out.insert(k.trim().to_string(), v.to_string());
        }
    }
    out
}

/// The site's database, from `.env` or the framework's usual SQLite file.
pub(super) fn detect(project: &Path) -> Option<Db> {
    let env = fs::read_to_string(project.join(".env")).unwrap_or_default();
    detect_in(project, &env, &|f| f.is_file())
}

fn detect_in(project: &Path, env: &str, exists: &dyn Fn(&Path) -> bool) -> Option<Db> {
    let env = dotenv(env);
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let abs = |p: &str| {
        let p = Path::new(p);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            project.join(p)
        }
    };
    if let Some(url) = get("DATABASE_URL").or_else(|| get("DB_URL")) {
        if let Some(file) = url
            .strip_prefix("sqlite:///")
            .or_else(|| url.strip_prefix("file:"))
        {
            return Some(Db::Sqlite(abs(file)));
        }
    }
    if let Some((_, u)) = crate::dburl::from_env(get) {
        let postgres = u.engine() == "postgres";
        return Some(Db::Server {
            postgres,
            host: u.host.clone(),
            port: u.port.unwrap_or(if postgres { 5432 } else { 3306 }),
            user: u.user.clone(),
            password: u.password.clone().unwrap_or_default(),
            database: u.database.clone(),
        });
    }
    let kind = get("DB_CONNECTION").unwrap_or_default();
    if matches!(kind.as_str(), "mysql" | "mariadb" | "pgsql" | "postgres") {
        let postgres = kind.starts_with("p");
        return Some(Db::Server {
            postgres,
            host: get("DB_HOST").unwrap_or_else(|| "127.0.0.1".into()),
            port: get("DB_PORT")
                .and_then(|p| p.parse().ok())
                .unwrap_or(if postgres { 5432 } else { 3306 }),
            user: get("DB_USERNAME").unwrap_or_else(|| "root".into()),
            password: get("DB_PASSWORD").unwrap_or_default(),
            database: get("DB_DATABASE").unwrap_or_default(),
        });
    }
    if kind == "sqlite" {
        if let Some(f) = get("DB_DATABASE") {
            return Some(Db::Sqlite(abs(&f)));
        }
    }
    [
        "database/database.sqlite",
        "db.sqlite3",
        "storage/development.sqlite3",
        "db/development.sqlite3",
        "database.sqlite",
    ]
    .iter()
    .map(|f| project.join(f))
    .find(|f| exists(f))
    .map(Db::Sqlite)
}

/// Everything the target says about its database: `.env`, then the real
/// environment (which wins), then the usual SQLite files that exist.
const PROBE: &str = r#"cat .env 2>/dev/null; echo; env | grep -E '^(DATABASE_URL|DB_[A-Z_]+)='; echo '#paddock-files'; for f in database/database.sqlite db.sqlite3 storage/development.sqlite3 db/development.sqlite3 database.sqlite; do [ -f "$f" ] && echo "$f"; done; true"#;

fn detect_remote(ctx: &Ctx) -> Result<Option<Db>> {
    if !ctx.cwd.is_absolute() {
        bail!("set the connection's app directory (`--path`) so SQL can find its database.");
    }
    let spawn = ctx.launch(vec!["sh".into(), "-c".into(), PROBE.into()], &ctx.cwd, &[])?;
    let mut text = String::new();
    let out = ctx.exec(&spawn, None, true, &mut |ev, _| {
        if let Event::Stdout { text: t, .. } = ev {
            text.push_str(&t);
        }
    })?;
    if out.exit_code != Some(0) {
        bail!(
            "could not read the database settings on the target: {}",
            out.stderr.trim()
        );
    }
    let (env, files) = text.rsplit_once("#paddock-files").unwrap_or((&text, ""));
    Ok(detect_in(&ctx.cwd, env, &|f| {
        files.lines().any(|l| ctx.cwd.join(l) == f)
    }))
}

/// Why a statement may not go to a database server.
fn refuse(code: &str, write: bool) -> Option<&'static str> {
    let meta = code.lines().any(|l| {
        let w = l
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        matches!(
            w.as_str(),
            "system" | "source" | "pager" | "tee" | "edit" | "delimiter"
        )
    });
    if code.contains('\\') || meta {
        return Some(
            "Client commands (backslash, system, source, ...) are not allowed in SQL Tinker.",
        );
    }
    // A read-only session does not stop MySQL writing files.
    let lower = code.to_ascii_lowercase();
    if lower.contains("outfile") || lower.contains("dumpfile") {
        return Some("INTO OUTFILE / DUMPFILE is not allowed in SQL Tinker.");
    }
    if write {
        return None;
    }
    // Checked on the raw text: a line that looks like a comment can be the inside
    // of a string, so nothing is removed before looking for a second statement.
    // (A `;` inside a literal is refused too; allow writes for that.)
    let raw = code.trim().trim_end_matches(';');
    // Only leading comment lines are skipped, to find the first keyword.
    let mut body = raw;
    while body.starts_with("--") {
        body = body
            .split_once('\n')
            .map_or("", |(_, rest)| rest)
            .trim_start();
    }
    let first = body
        .trim_start_matches('(')
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if raw.contains(';')
        || !matches!(
            first.as_str(),
            "select" | "with" | "show" | "explain" | "describe" | "desc" | "values" | "table"
        )
    {
        return Some(
            "Read-only mode runs one read statement at a time. Allow writes to run anything else.",
        );
    }
    None
}

/// Split delimited client output. `csv` honours quotes; otherwise tab-separated
/// with MySQL's `\t`/`\n`/`\\` escapes and `NULL`.
fn table(text: &str, csv: bool) -> Vec<Vec<Option<String>>> {
    let mut rows = Vec::new();
    if !csv {
        for line in text.lines() {
            rows.push(
                line.split('\t')
                    .map(|c| {
                        (c != "NULL").then(|| {
                            c.replace("\\t", "\t")
                                .replace("\\n", "\n")
                                .replace("\\\\", "\\")
                        })
                    })
                    .collect(),
            );
        }
        return rows;
    }
    let (mut row, mut cell, mut quoted, mut was_quoted) = (Vec::new(), String::new(), false, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => {
                quoted = !quoted;
                was_quoted = true;
            }
            ',' | '\n' if !quoted => {
                let v = std::mem::take(&mut cell);
                row.push((was_quoted || !v.is_empty()).then_some(v));
                was_quoted = false;
                if c == '\n' {
                    rows.push(std::mem::take(&mut row));
                }
            }
            c => cell.push(c),
        }
    }
    rows
}

fn scalar(v: &Value) -> Value {
    match v {
        Value::Null => json!({"k":"null"}),
        Value::Bool(b) => json!({"k":"bool","v":b}),
        Value::Number(n) if n.is_i64() => json!({"k":"int","v":n}),
        Value::Number(n) => json!({"k":"float","v":n}),
        Value::String(s) => {
            let cut: String = s.chars().take(20_000).collect();
            json!({"k":"string","v":cut,"len":s.chars().count(),"truncated":cut.len() < s.len()})
        }
        other => scalar(&Value::String(other.to_string())),
    }
}

/// Rows as a `collection` of assoc `array`s: every UI shows that as a table.
fn collection(columns: &[String], rows: &[Vec<Value>], max: usize) -> Result<Node> {
    let items: Vec<Value> = rows
        .iter()
        .take(max)
        .map(|r| {
            let cells: Vec<Value> = columns
                .iter()
                .zip(r)
                .map(|(c, v)| json!({"key":c,"value":scalar(v)}))
                .collect();
            json!({"k":"array","len":cells.len(),"list":false,"items":cells,"truncated":false})
        })
        .collect();
    Ok(serde_json::from_value(json!({
        "k":"collection","class":"Rows","len":rows.len(),"items":items,"truncated":rows.len() > max
    }))?)
}

type Set = (Vec<String>, Vec<Vec<Value>>);

fn parse_output(db: &Db, text: &str) -> Vec<Set> {
    match db {
        // One JSON array per statement that returned rows.
        Db::Sqlite(_) => serde_json::Deserializer::from_str(text)
            .into_iter::<Vec<serde_json::Map<String, Value>>>()
            .map_while(Result::ok)
            .filter(|rows| !rows.is_empty())
            .map(|rows| {
                let cols: Vec<String> = rows[0].keys().cloned().collect();
                let data = rows
                    .iter()
                    .map(|r| {
                        cols.iter()
                            .map(|c| r.get(c).cloned().unwrap_or(Value::Null))
                            .collect()
                    })
                    .collect();
                (cols, data)
            })
            .collect(),
        Db::Server { postgres, .. } => {
            let mut rows = table(text, *postgres).into_iter();
            let Some(head) = rows.next() else {
                return vec![];
            };
            let cols: Vec<String> = head.into_iter().map(Option::unwrap_or_default).collect();
            let data = rows
                .map(|r| {
                    r.into_iter()
                        .map(|c| c.map_or(Value::Null, Value::String))
                        .collect()
                })
                .collect();
            vec![(cols, data)]
        }
    }
}

type Env<'a> = Vec<(&'a str, String)>;

/// Adapt a client command for a target. A password must not appear on a command
/// line there, so it is the first line of stdin, read by a fixed shell script.
fn over_connection<'a>(
    db: &Db,
    argv: Vec<String>,
    mut env: Env<'a>,
    stdin: &mut String,
) -> Result<(Vec<String>, Env<'a>)> {
    let (script, zero) = match db {
        Db::Sqlite(file) => (
            // `-readonly` or not, never create a database by naming it.
            r#"[ -f "$0" ] || { echo "$0 does not exist" >&2; exit 1; }; exec "$@""#,
            file.to_string_lossy().into_owned(),
        ),
        Db::Server {
            postgres, password, ..
        } => {
            if password.contains(['\n', '\r']) {
                bail!("the database password contains a line break.");
            }
            env.retain(|(k, _)| !matches!(*k, "PGPASSWORD" | "MYSQL_PWD"));
            *stdin = format!("{password}\n{stdin}");
            let script = if *postgres {
                r#"IFS= read -r PGPASSWORD; export PGPASSWORD; exec "$@""#
            } else {
                r#"IFS= read -r MYSQL_PWD; export MYSQL_PWD; command -v "$1" >/dev/null 2>&1 || { shift; set -- mariadb "$@"; }; exec "$@""#
            };
            (script, "sh".to_string())
        }
    };
    let mut wrapped = vec!["sh".into(), "-c".into(), script.into(), zero];
    wrapped.extend(argv);
    Ok((wrapped, env))
}

pub(super) fn run(
    ctx: &Ctx,
    scratch: &Path,
    on_event: &mut dyn FnMut(Event, String),
) -> Result<Outcome> {
    let remote = ctx.remote.is_some();
    let found = if remote {
        detect_remote(ctx)?
    } else {
        detect(&ctx.project)
    };
    let db = found.context(
        "no database found for this site (looked for DATABASE_URL, DB_* in .env and the usual SQLite files).",
    )?;
    let write = ctx.req.options.allow_write && !ctx.req.options.read_only;
    let code = ctx.req.code.clone();
    let tool = |n: &str| {
        ctx.tool(n)
            .with_context(|| format!("`{n}` is not installed."))
    };
    let (argv, env, label): (Vec<String>, Vec<(&str, String)>, String) = match &db {
        Db::Sqlite(file) => {
            if !remote && !file.is_file() {
                bail!("{} does not exist.", file.display());
            }
            // SQL needs no trust, so a repository's .env must not be able to
            // point it at some other database on this machine.
            // On a target only the spelling can be checked.
            let (real, root) = if remote {
                (file.clone(), ctx.cwd.clone())
            } else {
                (fs::canonicalize(file)?, fs::canonicalize(&ctx.project)?)
            };
            let climbs = real
                .components()
                .any(|c| c == std::path::Component::ParentDir);
            if climbs || !real.starts_with(root) {
                bail!(
                    "{} is outside the site; SQL Tinker only opens SQLite files inside it.",
                    real.display()
                );
            }
            let mut a = vec![tool("sqlite3")?.to_string_lossy().into_owned()];
            a.extend(["-batch", "-init", "/dev/null", "-bail", "-safe", "-json"].map(String::from));
            if !write {
                a.push("-readonly".into());
            }
            a.push(file.to_string_lossy().into_owned());
            (
                a,
                vec![],
                format!(
                    "SQLite {}",
                    file.file_name().unwrap_or_default().to_string_lossy()
                ),
            )
        }
        Db::Server {
            postgres: true,
            host,
            port,
            user,
            password,
            database,
        } => {
            let mut a = vec![tool("psql")?.to_string_lossy().into_owned()];
            a.extend(["-X", "-q", "--csv", "-v", "ON_ERROR_STOP=1", "-f", "-"].map(String::from));
            let mut env = vec![
                ("PGHOST", host.clone()),
                ("PGPORT", port.to_string()),
                ("PGDATABASE", database.clone()),
                ("PGPASSWORD", password.clone()),
            ];
            if !user.is_empty() {
                env.push(("PGUSER", user.clone()));
            }
            if !write {
                env.push(("PGOPTIONS", "-c default_transaction_read_only=on".into()));
            }
            (a, env, format!("Postgres {database}"))
        }
        Db::Server {
            host,
            port,
            user,
            password,
            database,
            ..
        } => {
            let bin = ctx
                .tool("mysql")
                .or_else(|| ctx.tool("mariadb"))
                .context("`mysql` is not installed.")?;
            let mut a = vec![bin.to_string_lossy().into_owned()];
            a.extend(
                [
                    "--batch",
                    "--local-infile=0",
                    "--default-character-set=utf8mb4",
                ]
                .map(String::from),
            );
            a.push(format!("--host={host}"));
            a.push(format!("--port={port}"));
            a.push(format!("--user={user}"));
            if !write {
                a.push("--init-command=SET SESSION TRANSACTION READ ONLY".into());
            }
            // `--database=`: a name from .env must never be read as an option.
            a.push(format!("--database={database}"));
            (
                a,
                vec![("MYSQL_PWD", password.clone())],
                format!("MySQL {database}"),
            )
        }
    };
    let refused = match &db {
        Db::Sqlite(_) => None,
        Db::Server { .. } => refuse(&code, write),
    };

    start(
        on_event,
        "sql",
        if write { "read-write" } else { "read-only" },
        &label,
        if remote { &ctx.cwd } else { &ctx.project },
    );
    if let Some(why) = refused {
        error(on_event, "Refused", why, 0);
        finish(on_event, ctx.started, 0, false);
        return Ok(Outcome {
            exit_code: Some(0),
            ..Default::default()
        });
    }
    let mut stdin = format!("{code}\n;\n");
    let spawn = if remote {
        let (argv, env) = over_connection(&db, argv, env, &mut stdin)?;
        ctx.launch(argv, scratch, &env)?
    } else {
        // Not in the project: version-manager shims and clients read files from cwd.
        ctx.spawn(argv, scratch, &env)
    };
    let mut text = String::new();
    // No nonce: database content must never be read as an event.
    let t0 = std::time::Instant::now();
    let out = ctx.exec(&spawn, Some(stdin), true, &mut |ev, _| {
        if let Event::Stdout { text: t, .. } = ev {
            text.push_str(&t);
        }
    })?;
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let ok = out.exit_code == Some(0) && !out.timed_out && !out.cancelled;
    if ok {
        emit(
            on_event,
            Event::Query {
                sql: code.trim().to_string(),
                bindings: vec![],
                ms: (ms * 100.0).round() / 100.0,
                connection: label,
                line: Some(1),
            },
        );
        let sets = parse_output(&db, &text);
        if sets.is_empty() {
            let note = if write { "OK" } else { "OK (no rows)" };
            emit(
                on_event,
                Event::Stdout {
                    line: None,
                    text: format!("{note}\n"),
                },
            );
        }
        for (cols, rows) in sets {
            emit(
                on_event,
                Event::Result {
                    line: None,
                    value: collection(&cols, &rows, ctx.req.options.max_items as usize)?,
                    expr: None,
                    magic: None,
                },
            );
        }
    } else if out.timed_out {
        error(
            on_event,
            "Timeout",
            "The query exceeded the time limit and was killed.",
            0,
        );
    } else if out.cancelled {
        error(on_event, "Cancelled", "The run was cancelled.", 0);
    } else {
        error(on_event, "SqlError", &out.stderr, 0);
    }
    finish(on_event, ctx.started, u64::from(ok), ok);
    Ok(Outcome { ok, ..out })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_statements_are_guarded() {
        assert!(refuse("select 1;", false).is_none());
        assert!(refuse("-- c\nWITH a AS (select 1) select * from a", false).is_none());
        for bad in [
            "delete from t",
            "select 1; delete from t",
            "commit; drop table t",
            "set x = 1",
            "select '\n--'; drop table t",
            "select 1 /*\n--*/; set session transaction read write; delete from t",
            "delimiter $$\nselect 1",
        ] {
            assert!(refuse(bad, false).is_some(), "{bad}");
        }
        assert!(refuse("delete from t", true).is_none());
        for file in [
            "select 1 into outfile '/tmp/x'",
            "SELECT 1 /*! INTO DUMPFILE '/tmp/x' */",
        ] {
            assert!(
                refuse(file, false).is_some() && refuse(file, true).is_some(),
                "{file}"
            );
        }
        for shell in ["select 1 \\! id", "system id", "  source x.sql"] {
            assert!(refuse(shell, true).is_some(), "{shell}");
        }
    }

    #[test]
    fn csv_and_tsv_rows() {
        let rows = table("a,b\n1,\"x\"\"y\nz\"\n,\"\"\n", true);
        assert_eq!(rows[1], vec![Some("1".into()), Some("x\"y\nz".into())]);
        assert_eq!(rows[2], vec![None, Some(String::new())]);
        assert_eq!(
            table("a\tb\nNULL\tx\\ty\n", false)[1],
            vec![None, Some("x\ty".into())]
        );
    }

    #[test]
    fn database_comes_from_the_env_file() {
        let d = std::env::temp_dir().join(format!("paddock-sqlenv-{}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join(".env"),
            "DB_CONNECTION=pgsql\nDB_DATABASE=app\nDB_PASSWORD=\"s3\"\n",
        )
        .unwrap();
        match detect(&d) {
            Some(Db::Server {
                postgres: true,
                database,
                password,
                ..
            }) => assert_eq!((database.as_str(), password.as_str()), ("app", "s3")),
            other => panic!("{other:?}"),
        }
        let _ = fs::remove_dir_all(&d);
    }
}
