//! `paddock db browse <service> <database> …` — a small database browser backend.
//!
//! The daemon owns the engine's client binaries (`psql`/`mysql`) and runs the
//! SQL for us over stdin (`Request::DbQuery`); this module builds the SQL,
//! quotes identifiers/literals, guards read-only use, and turns the client's
//! raw output (CSV for Postgres, tab-separated for MySQL/MariaDB) into a
//! [`Table`]. Everything except [`run_sql`] is a pure function.

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use serde_json::{json, Value};

use crate::daemon;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    Mysql,
}

/// A result set. `None` cells are SQL NULL.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
}

pub const DEFAULT_LIMIT: usize = 50;
pub const MAX_LIMIT: usize = 10_000;

// ------------------------------------------------------------------ quoting

/// Quote one identifier: `"a""b"` (Postgres) / `` `a``b` `` (MySQL).
pub fn quote_ident(d: Dialect, name: &str) -> Result<String> {
    if name.is_empty() || name.contains('\0') {
        bail!("invalid identifier `{name}`");
    }
    Ok(match d {
        Dialect::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
        Dialect::Mysql => format!("`{}`", name.replace('`', "``")),
    })
}

/// Quote a possibly schema-qualified name (`schema.table`, split on the first dot).
pub fn quote_qualified(d: Dialect, name: &str) -> Result<String> {
    match name.split_once('.') {
        Some((a, b)) => Ok(format!("{}.{}", quote_ident(d, a)?, quote_ident(d, b)?)),
        None => quote_ident(d, name),
    }
}

/// Quote a string literal. MySQL also treats backslash as an escape.
pub fn quote_literal(d: Dialect, s: &str) -> Result<String> {
    if s.contains('\0') {
        bail!("NUL byte in literal");
    }
    let body = match d {
        Dialect::Postgres => s.replace('\'', "''"),
        Dialect::Mysql => s.replace('\\', "\\\\").replace('\'', "''"),
    };
    Ok(format!("'{body}'"))
}

// -------------------------------------------------------------- SQL builders

pub fn tables_sql(d: Dialect) -> String {
    match d {
        Dialect::Postgres => {
            "SELECT table_schema AS schema, table_name AS name, table_type AS type \
            FROM information_schema.tables \
            WHERE table_schema NOT IN ('pg_catalog', 'information_schema') ORDER BY 1, 2"
                .into()
        }
        Dialect::Mysql => {
            "SELECT table_name AS name, table_type AS type, table_rows AS approx_rows \
            FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY 1"
                .into()
        }
    }
}

pub fn describe_sql(d: Dialect, table: &str) -> Result<String> {
    let (schema, name) = match table.split_once('.') {
        Some((s, t)) => (Some(s), t),
        None => (None, table),
    };
    if name.is_empty() || schema == Some("") {
        bail!("invalid table name `{table}`");
    }
    let name = quote_literal(d, name)?;
    let schema_expr = match (schema, d) {
        (Some(s), _) => quote_literal(d, s)?,
        (None, Dialect::Postgres) => "current_schema()".into(),
        (None, Dialect::Mysql) => "DATABASE()".into(),
    };
    Ok(match d {
        Dialect::Postgres => format!(
            "SELECT column_name AS name, data_type AS type, is_nullable AS nullable, column_default AS default_value \
             FROM information_schema.columns WHERE table_schema = {schema_expr} AND table_name = {name} \
             ORDER BY ordinal_position"
        ),
        Dialect::Mysql => format!(
            "SELECT column_name AS name, column_type AS type, is_nullable AS nullable, column_default AS default_value, \
             column_key AS col_key, extra FROM information_schema.columns \
             WHERE table_schema = {schema_expr} AND table_name = {name} ORDER BY ordinal_position"
        ),
    })
}

pub fn rows_sql(d: Dialect, table: &str, limit: Option<usize>) -> Result<String> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    Ok(format!(
        "SELECT * FROM {} LIMIT {limit}",
        quote_qualified(d, table)?
    ))
}

// ------------------------------------------------------------- read-only guard

/// Words outside quotes/comments, and whether anything follows a `;`.
#[derive(Debug, Default)]
struct SqlScan {
    words: Vec<String>,
    multi: bool,
}

fn scan_sql(sql: &str) -> Result<SqlScan> {
    let c: Vec<char> = sql.chars().collect();
    let mut s = SqlScan::default();
    let (mut i, mut after_semi) = (0, false);
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch == '-' && next == Some('-') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == Some('*') {
            i += 2;
            while i + 1 < c.len() && !(c[i] == '*' && c[i + 1] == '/') {
                i += 1;
            }
            if i + 1 >= c.len() {
                bail!("unterminated comment");
            }
            i += 2;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if after_semi && ch != ';' {
            s.multi = true;
        }
        match ch {
            '\'' | '"' | '`' => {
                i += 1;
                loop {
                    if i >= c.len() {
                        bail!("unterminated quoted string");
                    }
                    // Engines disagree on backslash escapes; don't guess.
                    if c[i] == '\\' {
                        bail!("backslashes in quoted text aren't allowed in read-only mode (use --write)");
                    }
                    if c[i] == ch {
                        if c.get(i + 1) == Some(&ch) {
                            i += 2;
                            continue;
                        }
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            ';' => {
                after_semi = true;
                i += 1;
            }
            '\\' => {
                // psql/mysql treat a backslash as a client meta-command (\! runs a shell).
                bail!("backslashes aren't allowed in read-only mode (use --write)");
            }
            '$' => {
                // Dollar quoting hides arbitrary text from this scanner.
                bail!("`$` quoting isn't allowed in read-only mode (use --write)");
            }
            _ if ch.is_alphanumeric() || ch == '_' => {
                let start = i;
                while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                    i += 1;
                }
                s.words
                    .push(c[start..i].iter().collect::<String>().to_lowercase());
            }
            _ => i += 1,
        }
    }
    Ok(s)
}

/// Best-effort read-only check (the session is *also* opened read-only by the
/// daemon, which is the real guard): one statement, starting with a read verb,
/// with no file-writing clause.
pub fn check_read_only(sql: &str) -> Result<()> {
    let scan = scan_sql(sql)?;
    let Some(first) = scan.words.first() else {
        bail!("empty SQL")
    };
    if scan.multi {
        bail!("only a single statement is allowed in read-only mode (use --write)");
    }
    const OK: [&str; 8] = [
        "select", "show", "explain", "describe", "desc", "with", "table", "values",
    ];
    if !OK.contains(&first.as_str()) {
        bail!(
            "`{}` isn't a read-only statement - pass --write to allow changes",
            first.to_uppercase()
        );
    }
    if scan.words.iter().any(|w| w == "outfile" || w == "dumpfile") {
        bail!("INTO OUTFILE/DUMPFILE isn't allowed in read-only mode");
    }
    Ok(())
}

// ------------------------------------------------------------------ parsers

/// Parse psql `--csv` output. An unquoted empty field is NULL; a quoted empty
/// field is an empty string.
pub fn parse_csv(text: &str) -> Table {
    let mut records: Vec<Vec<Option<String>>> = Vec::new();
    let mut row: Vec<Option<String>> = Vec::new();
    let mut field = String::new();
    let (mut quoted, mut in_q, mut any) = (false, false, false);
    let mut it = text.chars().peekable();
    while let Some(ch) = it.next() {
        any = true;
        if in_q {
            if ch == '"' {
                if it.peek() == Some(&'"') {
                    field.push('"');
                    it.next();
                } else {
                    in_q = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' => {
                in_q = true;
                quoted = true;
            }
            ',' => {
                row.push(finish_field(&mut field, &mut quoted));
            }
            '\r' => {}
            '\n' => {
                row.push(finish_field(&mut field, &mut quoted));
                records.push(std::mem::take(&mut row));
                any = false;
            }
            _ => field.push(ch),
        }
    }
    if any {
        row.push(finish_field(&mut field, &mut quoted));
        records.push(row);
    }
    split_header(records)
}

fn finish_field(field: &mut String, quoted: &mut bool) -> Option<String> {
    let v = std::mem::take(field);
    let was_quoted = std::mem::replace(quoted, false);
    if v.is_empty() && !was_quoted {
        None
    } else {
        Some(v)
    }
}

/// Parse `mysql --batch` output: tab-separated, header first, `\t \n \\ \0`
/// escaped, NULL shown as the bare word `NULL`. No rows means no output.
pub fn parse_tsv(text: &str) -> Table {
    let records = text
        .lines()
        .map(|l| {
            l.split('\t')
                .map(|f| {
                    if f == "NULL" {
                        None
                    } else {
                        Some(unescape_tsv(f))
                    }
                })
                .collect::<Vec<_>>()
        })
        .collect();
    split_header(records)
}

fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some(o) => {
                out.push('\\');
                out.push(o);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn split_header(mut records: Vec<Vec<Option<String>>>) -> Table {
    if records.is_empty() {
        return Table::default();
    }
    let columns = records
        .remove(0)
        .into_iter()
        .map(|c| c.unwrap_or_default())
        .collect();
    Table {
        columns,
        rows: records,
    }
}

pub fn parse_output(d: Dialect, raw: &str) -> Table {
    match d {
        Dialect::Postgres => parse_csv(raw),
        Dialect::Mysql => parse_tsv(raw),
    }
}

// ---------------------------------------------------------------- rendering

pub fn table_to_json(t: &Table) -> Value {
    let rows: Vec<Value> = t
        .rows
        .iter()
        .map(|r| {
            let mut m = serde_json::Map::new();
            for (i, col) in t.columns.iter().enumerate() {
                m.insert(
                    col.clone(),
                    r.get(i)
                        .cloned()
                        .flatten()
                        .map_or(Value::Null, Value::String),
                );
            }
            Value::Object(m)
        })
        .collect();
    json!({ "columns": t.columns, "rows": rows, "row_count": t.rows.len() })
}

pub fn render_table(t: &Table) -> String {
    if t.columns.is_empty() {
        return "OK (no result set)".into();
    }
    let cell = |c: &Option<String>| -> String {
        c.as_deref().map_or("NULL".to_string(), |s| {
            s.replace('\n', "\\n").replace('\t', " ")
        })
    };
    let mut widths: Vec<usize> = t.columns.iter().map(|c| c.chars().count()).collect();
    for r in &t.rows {
        for (i, c) in r.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell(c).chars().count().min(80));
            }
        }
    }
    let line = |cells: Vec<String>| -> String {
        let parts: Vec<String> = cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let c: String = c.chars().take(80).collect();
                format!("{c:<w$}", w = widths.get(i).copied().unwrap_or(0))
            })
            .collect();
        parts.join("  ").trim_end().to_string()
    };
    let mut out = vec![line(t.columns.clone())];
    out.push(
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("  "),
    );
    for r in &t.rows {
        out.push(line(r.iter().map(cell).collect()));
    }
    out.push(format!(
        "({} row{})",
        t.rows.len(),
        if t.rows.len() == 1 { "" } else { "s" }
    ));
    out.join("\n")
}

// ---------------------------------------------------------------- execution

/// Resolve `service` to (engine, port, dialect) via the daemon and run `sql`.
pub fn run_sql(
    home: Option<&str>,
    service: &str,
    database: &str,
    sql: &str,
    write: bool,
) -> Result<Table> {
    if !write {
        check_read_only(sql)?;
    }
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Response::ServiceList { services } = daemon::call(req, home)? else {
        bail!("unexpected daemon response");
    };
    let s = services
        .iter()
        .find(|s| s.name == service)
        .with_context(|| format!("no service named `{service}` (see `paddock services`)"))?;
    let dialect = match paddock_core::catalog::find(&s.engine).and_then(|d| d.sql) {
        Some(paddock_core::catalog::Sql::Postgres) => Dialect::Postgres,
        Some(paddock_core::catalog::Sql::Mysql) => Dialect::Mysql,
        None => bail!(
            "`{}` is a {} service; the browser supports postgres, mysql and mariadb",
            s.name,
            s.engine
        ),
    };
    if !s.running {
        bail!("`{service}` is not running - start it with `paddock service start {service}`");
    }
    let req = Request::DbQuery {
        engine: s.engine.clone(),
        port: s.port,
        database: database.to_string(),
        sql: sql.to_string(),
        write,
    };
    match daemon::call(req, home)? {
        Response::Message { text } => Ok(parse_output(dialect, &text)),
        Response::Error { message } => bail!("{message}"),
        other => bail!("unexpected daemon response: {other:?}"),
    }
}

/// The dialect a service speaks (for building SQL before running it).
pub fn dialect_of(home: Option<&str>, service: &str) -> Result<Dialect> {
    let req = Request::Service {
        action: "list".into(),
        name: None,
        engine: None,
        version: None,
        port: None,
    };
    let Response::ServiceList { services } = daemon::call(req, home)? else {
        bail!("unexpected daemon response");
    };
    let s = services
        .iter()
        .find(|s| s.name == service)
        .with_context(|| format!("no service named `{service}` (see `paddock services`)"))?;
    match paddock_core::catalog::find(&s.engine).and_then(|d| d.sql) {
        Some(paddock_core::catalog::Sql::Postgres) => Ok(Dialect::Postgres),
        Some(paddock_core::catalog::Sql::Mysql) => Ok(Dialect::Mysql),
        None => bail!(
            "`{}` is a {} service; the browser supports postgres, mysql and mariadb",
            s.name,
            s.engine
        ),
    }
}

/// `paddock db browse` verbs.
pub enum Verb {
    Tables,
    Describe(String),
    Rows(String, Option<usize>),
    Query(String, bool),
}

pub fn browse(
    home: Option<&str>,
    service: &str,
    database: &str,
    verb: Verb,
    json: bool,
) -> Result<()> {
    let d = dialect_of(home, service)?;
    let (sql, write) = match &verb {
        Verb::Tables => (tables_sql(d), false),
        Verb::Describe(t) => (describe_sql(d, t)?, false),
        Verb::Rows(t, n) => (rows_sql(d, t, *n)?, false),
        Verb::Query(q, w) => (q.clone(), *w),
    };
    let table = run_sql(home, service, database, &sql, write)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&table_to_json(&table))?);
    } else {
        println!("{}", render_table(&table));
    }
    Ok(())
}

/// MCP entry points: always read-only, JSON text out.
pub fn mcp_tables(home: Option<&str>, service: &str, database: &str) -> Result<String> {
    let d = dialect_of(home, service)?;
    let t = run_sql(home, service, database, &tables_sql(d), false)?;
    Ok(serde_json::to_string_pretty(&table_to_json(&t))?)
}

pub fn mcp_query(home: Option<&str>, service: &str, database: &str, sql: &str) -> Result<String> {
    let t = run_sql(home, service, database, sql, false)?;
    Ok(serde_json::to_string_pretty(&table_to_json(&t))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_identifiers() {
        assert_eq!(
            quote_ident(Dialect::Postgres, "us\"er").unwrap(),
            "\"us\"\"er\""
        );
        assert_eq!(quote_ident(Dialect::Mysql, "a`b").unwrap(), "`a``b`");
        assert_eq!(
            quote_qualified(Dialect::Postgres, "public.users").unwrap(),
            "\"public\".\"users\""
        );
        assert_eq!(quote_qualified(Dialect::Mysql, "users").unwrap(), "`users`");
        assert!(quote_ident(Dialect::Postgres, "").is_err());
        assert!(quote_ident(Dialect::Mysql, "a\0b").is_err());
        // An injection attempt stays inside one identifier.
        assert_eq!(
            rows_sql(Dialect::Postgres, "t\"; DROP TABLE x; --", Some(5)).unwrap(),
            "SELECT * FROM \"t\"\"; DROP TABLE x; --\" LIMIT 5"
        );
    }

    #[test]
    fn quoting_literals() {
        assert_eq!(
            quote_literal(Dialect::Postgres, "o'k\\").unwrap(),
            "'o''k\\'"
        );
        assert_eq!(
            quote_literal(Dialect::Mysql, "o'k\\").unwrap(),
            "'o''k\\\\'"
        );
    }

    #[test]
    fn builders() {
        assert!(rows_sql(Dialect::Mysql, "u", Some(0))
            .unwrap()
            .ends_with("LIMIT 1"));
        assert!(rows_sql(Dialect::Mysql, "u", Some(10_000_000))
            .unwrap()
            .ends_with("LIMIT 10000"));
        assert!(rows_sql(Dialect::Mysql, "u", None)
            .unwrap()
            .ends_with("LIMIT 50"));
        let d = describe_sql(Dialect::Postgres, "app.users").unwrap();
        assert!(d.contains("table_schema = 'app' AND table_name = 'users'"));
        let d = describe_sql(Dialect::Mysql, "users").unwrap();
        assert!(d.contains("table_schema = DATABASE()"));
        assert!(describe_sql(Dialect::Mysql, "").is_err());
        let d = describe_sql(Dialect::Postgres, "u' OR '1'='1").unwrap();
        assert!(d.contains("'u'' OR ''1''=''1'"));
    }

    #[test]
    fn read_only_guard() {
        for ok in [
            "SELECT 1",
            "  select * from t; ",
            "-- hi\nSHOW TABLES",
            "/* c */ WITH x AS (SELECT 1) SELECT * FROM x",
            "SELECT 'a;b' AS c",
            "EXPLAIN SELECT 1",
        ] {
            assert!(check_read_only(ok).is_ok(), "{ok}");
        }
        for bad in [
            "DELETE FROM t",
            "SELECT 1; DROP TABLE t",
            "select 1 into outfile '/tmp/x'",
            "UPDATE t SET a=1",
            "",
            "SELECT $$x$$",
            "SELECT 'a\\'; DROP TABLE t; --'",
            "SELECT 'unterminated",
            "/* x */",
        ] {
            assert!(check_read_only(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn csv_parsing() {
        let t = parse_csv("id,name,note\n1,\"Smith, J\",\"say \"\"hi\"\"\nthere\"\n2,,\"\"\n");
        assert_eq!(t.columns, vec!["id", "name", "note"]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!(t.rows[0][1].as_deref(), Some("Smith, J"));
        assert_eq!(t.rows[0][2].as_deref(), Some("say \"hi\"\nthere"));
        assert_eq!(t.rows[1][1], None);
        assert_eq!(t.rows[1][2].as_deref(), Some(""));
        // Header only (zero rows) and empty output.
        assert_eq!(parse_csv("a,b\n").rows.len(), 0);
        assert_eq!(parse_csv(""), Table::default());
    }

    #[test]
    fn tsv_parsing() {
        let t = parse_tsv("id\tname\n1\tNULL\n2\ta\\tb\\nc\\\\d\n");
        assert_eq!(t.columns, vec!["id", "name"]);
        assert_eq!(t.rows[0][1], None);
        assert_eq!(t.rows[1][1].as_deref(), Some("a\tb\nc\\d"));
        assert_eq!(parse_tsv(""), Table::default());
    }

    #[test]
    fn json_and_render() {
        let t = parse_csv("a,b\n1,\n");
        let j = table_to_json(&t);
        assert_eq!(j["rows"][0]["a"], "1");
        assert!(j["rows"][0]["b"].is_null());
        assert_eq!(j["row_count"], 1);
        let r = render_table(&t);
        assert!(r.contains("NULL") && r.contains("(1 row)"));
        assert_eq!(render_table(&Table::default()), "OK (no result set)");
    }
}
