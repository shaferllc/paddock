//! `paddock studio <site>`: pick the ORM / data tool a project uses from its files and build
//! the exact command + environment that points it at the site's Paddock database.
//!
//! Everything here is pure: [`detect`] reads the project through two closures (so the table
//! tests need no disk), [`plan`] turns a detection and a connection into argv arrays and env
//! pairs. Nothing is ever joined into a shell string for execution; [`shell_line`] only
//! renders a copy-pasteable line for display. Only tools flagged `runnable` may be started by
//! `--run`, and only through [`Plan::run_argv`].

use crate::dburl::DbUrl;

/// The data tools Paddock recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Prisma,
    Drizzle,
    Django,
    Rails,
    Laravel,
    Diesel,
    SeaOrm,
    Sqlx,
    GoMigrate,
    Sqlc,
    Ent,
    Gorm,
    Ecto,
}

impl Tool {
    /// The name `--tool` accepts.
    pub fn id(self) -> &'static str {
        match self {
            Tool::Prisma => "prisma",
            Tool::Drizzle => "drizzle",
            Tool::Django => "django",
            Tool::Rails => "rails",
            Tool::Laravel => "laravel",
            Tool::Diesel => "diesel",
            Tool::SeaOrm => "seaorm",
            Tool::Sqlx => "sqlx",
            Tool::GoMigrate => "migrate",
            Tool::Sqlc => "sqlc",
            Tool::Ent => "ent",
            Tool::Gorm => "gorm",
            Tool::Ecto => "ecto",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tool::Prisma => "Prisma",
            Tool::Drizzle => "Drizzle",
            Tool::Django => "Django",
            Tool::Rails => "Rails",
            Tool::Laravel => "Laravel",
            Tool::Diesel => "Diesel",
            Tool::SeaOrm => "SeaORM",
            Tool::Sqlx => "sqlx",
            Tool::GoMigrate => "golang-migrate",
            Tool::Sqlc => "sqlc",
            Tool::Ent => "ent",
            Tool::Gorm => "GORM",
            Tool::Ecto => "Phoenix / Ecto",
        }
    }
}

/// What a project looks like to [`detect`].
pub struct Files<'a> {
    /// Does this project-relative path exist (file or directory)?
    pub has: &'a dyn Fn(&str) -> bool,
    /// Contents of a project-relative file (callers cap the size).
    pub read: &'a dyn Fn(&str) -> Option<String>,
}

fn mentions(f: &Files, file: &str, needles: &[&str]) -> bool {
    (f.read)(file).is_some_and(|t| needles.iter().any(|n| t.contains(n)))
}

/// Every tool the project uses, most specific first. Empty when none is recognised.
pub fn detect(f: &Files) -> Vec<Tool> {
    let has = |p: &str| (f.has)(p);
    let mut out = Vec::new();
    if has("prisma/schema.prisma") || has("schema.prisma") {
        out.push(Tool::Prisma);
    }
    if ["ts", "js", "mjs", "cjs", "mts", "json"]
        .iter()
        .any(|e| has(&format!("drizzle.config.{e}")))
    {
        out.push(Tool::Drizzle);
    }
    if has("manage.py") {
        out.push(Tool::Django);
    }
    if has("bin/rails") || (has("config/application.rb") && has("Gemfile")) {
        out.push(Tool::Rails);
    }
    if has("artisan") {
        out.push(Tool::Laravel);
    }
    if has("Cargo.toml") {
        let cargo = |n: &[&str]| mentions(f, "Cargo.toml", n);
        if cargo(&["diesel"]) || has("diesel.toml") {
            out.push(Tool::Diesel);
        }
        if cargo(&["sea-orm"]) {
            out.push(Tool::SeaOrm);
        }
        if cargo(&["sqlx"]) {
            out.push(Tool::Sqlx);
        }
    }
    if has("go.mod") {
        let gomod = |n: &[&str]| mentions(f, "go.mod", n);
        if gomod(&["golang-migrate/migrate"]) {
            out.push(Tool::GoMigrate);
        }
        if has("sqlc.yaml") || has("sqlc.yml") || has("sqlc.json") {
            out.push(Tool::Sqlc);
        }
        if gomod(&["entgo.io/ent"]) {
            out.push(Tool::Ent);
        }
        if gomod(&["gorm.io/gorm"]) {
            out.push(Tool::Gorm);
        }
    }
    if has("mix.exs") && mentions(f, "mix.exs", &[":ecto", ":ecto_sql", ":phoenix_ecto"]) {
        out.push(Tool::Ecto);
    }
    out
}

/// A connection to one Paddock database server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conn {
    /// `postgres` | `mysql`.
    pub engine: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub database: String,
}

impl Conn {
    pub fn url(&self) -> DbUrl {
        DbUrl {
            scheme: if self.engine == "postgres" {
                "postgresql"
            } else {
                "mysql"
            }
            .into(),
            user: self.user.clone(),
            password: self.password.clone().filter(|p| !p.is_empty()),
            host: self.host.clone(),
            port: Some(self.port),
            database: self.database.clone(),
            query: String::new(),
        }
    }
}

/// The site's connection from its `.env` (via `get`) and the database `detect_db` found:
/// `DB_*` keys first, then a `DATABASE_URL`, then Paddock's local defaults (no password).
pub fn connection(
    engine: &str,
    database: &str,
    port: Option<u16>,
    get: impl Fn(&str) -> Option<String>,
) -> Conn {
    let url = crate::dburl::from_env(&get).map(|(_, u)| u);
    let pick = |k: &str| {
        get(k)
            .filter(|v| !v.is_empty())
            .or_else(|| url.as_ref().and_then(|u| u.share_value(k)))
    };
    let pg = engine == "postgres";
    Conn {
        engine: engine.into(),
        host: pick("DB_HOST").unwrap_or_else(|| "127.0.0.1".into()),
        port: port
            .or_else(|| pick("DB_PORT").and_then(|p| p.parse().ok()))
            .unwrap_or(if pg { 5432 } else { 3306 }),
        user: pick("DB_USERNAME").unwrap_or_else(|| if pg { "postgres" } else { "root" }.into()),
        password: pick("DB_PASSWORD").filter(|p| !p.is_empty()),
        database: database.into(),
    }
}

/// The commands and environment for one tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub tool: Tool,
    /// Environment the commands need, in order.
    pub env: Vec<(String, String)>,
    /// Every command worth showing, as argv arrays; the first is the primary one.
    pub commands: Vec<Vec<String>>,
    /// Whether `--run` may start `commands[0]`. Migrations and generators never run.
    pub runnable: bool,
    pub notes: Vec<String>,
}

impl Plan {
    /// The argv `--run` executes, only for an allow-listed tool and program.
    pub fn run_argv(&self) -> Option<&[String]> {
        let argv = self.commands.first()?;
        let prog = argv.first()?.as_str();
        (self.runnable && RUNNABLE_PROGRAMS.contains(&prog)).then_some(argv.as_slice())
    }
}

/// Programs `--run` will ever start.
pub const RUNNABLE_PROGRAMS: [&str; 4] = ["npx", "python3", "bundle", "php"];

fn argv(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn kv(k: &str, v: String) -> (String, String) {
    (k.to_string(), v)
}

/// golang-migrate wants the MySQL driver's `user:pass@tcp(host:port)/db` form.
fn migrate_url(c: &Conn) -> String {
    if c.engine == "postgres" {
        return c.url().with_scheme("postgres").render();
    }
    let pw = c
        .password
        .as_deref()
        .map(|p| format!(":{p}"))
        .unwrap_or_default();
    format!(
        "mysql://{}{pw}@tcp({}:{})/{}",
        c.user, c.host, c.port, c.database
    )
}

pub fn plan(tool: Tool, c: &Conn) -> Plan {
    let url = c.url().render();
    let database_url = || vec![kv("DATABASE_URL", url.clone())];
    let (env, commands, runnable, notes): (Vec<_>, Vec<Vec<String>>, bool, Vec<String>) = match tool {
        Tool::Prisma => (
            database_url(),
            vec![argv(&["npx", "prisma", "studio"]), argv(&["npx", "prisma", "migrate", "dev"])],
            true,
            vec!["Prisma reads DATABASE_URL from the environment before .env.".into()],
        ),
        Tool::Drizzle => (
            database_url(),
            vec![argv(&["npx", "drizzle-kit", "studio"]), argv(&["npx", "drizzle-kit", "push"])],
            true,
            vec!["drizzle.config reads the URL from process.env.DATABASE_URL by convention; check yours does.".into()],
        ),
        Tool::Django => (
            database_url(),
            vec![argv(&["python3", "manage.py", "dbshell"]), argv(&["python3", "manage.py", "runserver"])],
            true,
            vec![
                "Admin: run `runserver`, then open http://127.0.0.1:8000/admin/.".into(),
                "Django reads DATABASES from settings; this needs dj-database-url (or a settings that reads DATABASE_URL). Otherwise set HOST/PORT/NAME there.".into(),
            ],
        ),
        Tool::Rails => (
            database_url(),
            vec![argv(&["bundle", "exec", "rails", "dbconsole"]), argv(&["bundle", "exec", "rails", "console"])],
            true,
            vec!["DATABASE_URL overrides config/database.yml.".into()],
        ),
        Tool::Laravel => {
            let mut env = vec![
                kv("DB_CONNECTION", if c.engine == "postgres" { "pgsql" } else { "mysql" }.into()),
                kv("DB_HOST", c.host.clone()),
                kv("DB_PORT", c.port.to_string()),
                kv("DB_DATABASE", c.database.clone()),
                kv("DB_USERNAME", c.user.clone()),
            ];
            if let Some(p) = c.password.as_deref().filter(|p| !p.is_empty()) {
                env.push(kv("DB_PASSWORD", p.to_string()));
            }
            (env, vec![argv(&["php", "artisan", "db"]), argv(&["php", "artisan", "tinker"])], true, vec![])
        }
        Tool::Diesel => (
            database_url(),
            vec![argv(&["diesel", "migration", "run"])],
            false,
            vec!["Diesel reads DATABASE_URL (also from .env).".into()],
        ),
        Tool::SeaOrm => (
            database_url(),
            vec![argv(&["sea-orm-cli", "migrate", "up"])],
            false,
            vec!["sea-orm-cli reads DATABASE_URL (also from .env).".into()],
        ),
        Tool::Sqlx => (
            database_url(),
            vec![argv(&["sqlx", "migrate", "run"])],
            false,
            vec!["`sqlx database create` first if the database is new; `cargo sqlx prepare` for offline mode.".into()],
        ),
        Tool::GoMigrate => (
            vec![kv("DATABASE_URL", migrate_url(c))],
            vec![argv(&["migrate", "-path", "migrations", "-database", &migrate_url(c), "up"])],
            false,
            vec!["Adjust -path to wherever your migrations live.".into()],
        ),
        Tool::Sqlc => (
            database_url(),
            vec![argv(&["sqlc", "generate"])],
            false,
            vec!["sqlc generate reads sqlc.yaml; point its `database.uri` at DATABASE_URL (`${DATABASE_URL}`) to let it check queries against this database.".into()],
        ),
        Tool::Ent => (
            database_url(),
            vec![argv(&["go", "generate", "./ent"])],
            false,
            vec!["ent opens its own client in your code: read DATABASE_URL there. Versioned migrations go through Atlas: `atlas migrate apply --dir file://ent/migrate/migrations --url \"$DATABASE_URL\"`.".into()],
        ),
        Tool::Gorm => (
            database_url(),
            vec![],
            false,
            vec![format!(
                "GORM has no CLI; open it with the DSN from DATABASE_URL in your code ({}).",
                if c.engine == "postgres" { "gorm.io/driver/postgres" } else { "gorm.io/driver/mysql" }
            )],
        ),
        Tool::Ecto => (
            database_url(),
            vec![argv(&["mix", "ecto.migrate"])],
            false,
            vec!["Point config/runtime.exs at DATABASE_URL (the Phoenix default).".into()],
        ),
    };
    Plan {
        tool,
        env,
        commands,
        runnable,
        notes,
    }
}

/// Quote one argument for a POSIX shell, only when it needs it. Display only.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// `K=v K2=v2 prog arg ...`, copy-pasteable into a shell.
pub fn shell_line(env: &[(String, String)], argv: &[String]) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={}", shell_quote(v)))
        .chain(argv.iter().map(|a| shell_quote(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn detect_in(files: &[(&str, &str)]) -> Vec<Tool> {
        let m: HashMap<String, String> = files
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        let has = |p: &str| m.contains_key(p);
        let read = |p: &str| m.get(p).cloned();
        detect(&Files {
            has: &has,
            read: &read,
        })
    }

    #[test]
    fn detection_table() {
        let cases: &[(&[(&str, &str)], &[Tool])] = &[
            (&[("prisma/schema.prisma", "")], &[Tool::Prisma]),
            (&[("schema.prisma", "")], &[Tool::Prisma]),
            (&[("drizzle.config.ts", "")], &[Tool::Drizzle]),
            (&[("drizzle.config.mjs", "")], &[Tool::Drizzle]),
            (&[("manage.py", "")], &[Tool::Django]),
            (&[("bin/rails", "")], &[Tool::Rails]),
            (
                &[("config/application.rb", ""), ("Gemfile", "")],
                &[Tool::Rails],
            ),
            (&[("config/application.rb", "")], &[]),
            (&[("artisan", "")], &[Tool::Laravel]),
            (
                &[("Cargo.toml", "[dependencies]\nsqlx = \"0.8\"")],
                &[Tool::Sqlx],
            ),
            (&[("Cargo.toml", "diesel = \"2\"")], &[Tool::Diesel]),
            (
                &[("Cargo.toml", "sea-orm = \"1\"\nsqlx = \"0.8\"")],
                &[Tool::SeaOrm, Tool::Sqlx],
            ),
            (&[("Cargo.toml", "serde = \"1\"")], &[]),
            (
                &[(
                    "go.mod",
                    "require github.com/golang-migrate/migrate/v4 v4.17",
                )],
                &[Tool::GoMigrate],
            ),
            (&[("go.mod", "module x"), ("sqlc.yaml", "")], &[Tool::Sqlc]),
            (&[("go.mod", "require entgo.io/ent v0.13")], &[Tool::Ent]),
            (&[("go.mod", "require gorm.io/gorm v1")], &[Tool::Gorm]),
            (&[("go.mod", "module plain")], &[]),
            (&[("mix.exs", "{:phoenix_ecto, \"~> 4\"}")], &[Tool::Ecto]),
            (&[("mix.exs", "{:plug, \"~> 1\"}")], &[]),
            (
                &[("prisma/schema.prisma", ""), ("artisan", "")],
                &[Tool::Prisma, Tool::Laravel],
            ),
            (&[], &[]),
        ];
        for (files, want) in cases {
            assert_eq!(detect_in(files), *want, "{files:?}");
        }
    }

    fn pg() -> Conn {
        Conn {
            engine: "postgres".into(),
            host: "127.0.0.1".into(),
            port: 5433,
            user: "postgres".into(),
            password: None,
            database: "demo".into(),
        }
    }

    #[test]
    fn primary_commands_per_tool() {
        let first = |t: Tool| {
            plan(t, &pg())
                .commands
                .first()
                .cloned()
                .unwrap_or_default()
                .join(" ")
        };
        assert_eq!(first(Tool::Prisma), "npx prisma studio");
        assert_eq!(first(Tool::Drizzle), "npx drizzle-kit studio");
        assert_eq!(first(Tool::Django), "python3 manage.py dbshell");
        assert_eq!(first(Tool::Rails), "bundle exec rails dbconsole");
        assert_eq!(first(Tool::Laravel), "php artisan db");
        assert_eq!(first(Tool::Sqlx), "sqlx migrate run");
        assert_eq!(first(Tool::Diesel), "diesel migration run");
        assert_eq!(first(Tool::Gorm), "");
        let p = plan(Tool::Prisma, &pg());
        assert_eq!(
            p.env,
            [(
                "DATABASE_URL".to_string(),
                "postgresql://postgres@127.0.0.1:5433/demo".to_string()
            )]
        );
    }

    #[test]
    fn only_the_allow_listed_tools_run() {
        for t in [
            Tool::Prisma,
            Tool::Drizzle,
            Tool::Django,
            Tool::Rails,
            Tool::Laravel,
        ] {
            assert!(plan(t, &pg()).run_argv().is_some(), "{t:?}");
        }
        for t in [
            Tool::Diesel,
            Tool::SeaOrm,
            Tool::Sqlx,
            Tool::GoMigrate,
            Tool::Sqlc,
            Tool::Ent,
            Tool::Gorm,
            Tool::Ecto,
        ] {
            assert!(plan(t, &pg()).run_argv().is_none(), "{t:?} must print only");
        }
        // Even a runnable plan refuses a program outside the allow-list.
        let mut p = plan(Tool::Prisma, &pg());
        p.commands[0][0] = "sh".into();
        assert!(p.run_argv().is_none());
    }

    #[test]
    fn mysql_and_passwords_are_encoded_in_the_url() {
        let c = Conn {
            engine: "mysql".into(),
            host: "127.0.0.1".into(),
            port: 3307,
            user: "root".into(),
            password: Some("p@ss w/rd".into()),
            database: "blog".into(),
        };
        assert_eq!(
            plan(Tool::Prisma, &c).env[0].1,
            "mysql://root:p%40ss%20w%2Frd@127.0.0.1:3307/blog"
        );
        let l = plan(Tool::Laravel, &c);
        let get = |k: &str| l.env.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(
            (get("DB_CONNECTION"), get("DB_PASSWORD"), get("DB_PORT")),
            (Some("mysql"), Some("p@ss w/rd"), Some("3307"))
        );
        // golang-migrate's mysql driver wants the tcp() form.
        let m = plan(Tool::GoMigrate, &c);
        assert!(m.commands[0].last().is_some_and(|a| a == "up"));
        assert!(
            m.commands[0].contains(&"mysql://root:p@ss w/rd@tcp(127.0.0.1:3307)/blog".to_string())
        );
        let m = plan(Tool::GoMigrate, &pg());
        assert!(m.commands[0].contains(&"postgres://postgres@127.0.0.1:5433/demo".to_string()));
    }

    #[test]
    fn connection_prefers_db_keys_then_url_then_defaults() {
        let env = |pairs: &[(&str, &str)]| {
            let m: HashMap<String, String> = pairs
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect();
            move |k: &str| m.get(k).cloned()
        };
        let c = connection(
            "postgres",
            "shop",
            Some(5433),
            env(&[
                ("DB_HOST", "db.local"),
                ("DB_USERNAME", "app"),
                ("DB_PASSWORD", "x"),
            ]),
        );
        assert_eq!(
            (
                c.host.as_str(),
                c.port,
                c.user.as_str(),
                c.password.as_deref()
            ),
            ("db.local", 5433, "app", Some("x"))
        );
        let c = connection(
            "mysql",
            "blog",
            None,
            env(&[("DATABASE_URL", "mysql://me:p%40@h:3310/blog")]),
        );
        assert_eq!(
            (
                c.host.as_str(),
                c.port,
                c.user.as_str(),
                c.password.as_deref()
            ),
            ("h", 3310, "me", Some("p@"))
        );
        let c = connection("postgres", "shop", None, env(&[]));
        assert_eq!(
            (c.host.as_str(), c.port, c.user.as_str(), c.password),
            ("127.0.0.1", 5432, "postgres", None)
        );
        let c = connection("mysql", "blog", None, env(&[]));
        assert_eq!((c.port, c.user.as_str()), (3306, "root"));
    }

    #[test]
    fn shell_lines_quote_hostile_values() {
        assert_eq!(shell_quote("plain-1.2/x"), "plain-1.2/x");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote("$(rm -rf ~)"), "'$(rm -rf ~)'");
        assert_eq!(shell_quote(""), "''");
        let line = shell_line(
            &[("DATABASE_URL".into(), "postgresql://u:a%3Bb@h/d".into())],
            &argv(&["npx", "prisma", "studio"]),
        );
        assert_eq!(
            line,
            "DATABASE_URL=postgresql://u:a%3Bb@h/d npx prisma studio"
        );
        let line = shell_line(&[("X".into(), "a;b".into())], &argv(&["echo"]));
        assert_eq!(line, "X='a;b' echo");
    }
}
