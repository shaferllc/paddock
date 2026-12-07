//! Pure helpers behind the Databases screen and `paddock service connection|open|...`.
//!
//! Nothing here touches the network or the daemon, and the filesystem helpers
//! take explicit paths, so all of it is unit-testable without a real HOME.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::catalog::{self, Conn, ServiceDef};

/// Everything a person (or a `.env` file) needs to reach one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Local engines run without a password.
    pub password: String,
    pub database: String,
    /// A connection URL, e.g. `postgresql://postgres@127.0.0.1:5432/postgres`.
    pub url: String,
    /// A command that opens a client shell (empty when the engine has none).
    pub cli: String,
    /// Laravel-style `.env` variables, in file order.
    pub env: BTreeMap<String, String>,
    /// The engine's own web UI (RabbitMQ management, NATS monitoring...), if it has one.
    pub ui: Option<String>,
}

/// The default login for an engine's local instance.
pub fn default_user(def: &ServiceDef) -> &'static str {
    match def.conn {
        Conn::Pgsql => "postgres",
        Conn::Mysql(_) | Conn::Cockroach => "root",
        Conn::ClickHouse => "default",
        Conn::Amqp => "guest",
        Conn::Surreal => "root",
        _ => "",
    }
}

/// Connection details for `def` listening on `port`. `database` overrides the
/// default maintenance database in the URL and `.env`.
pub fn connection(def: &ServiceDef, port: u16, database: Option<&str>) -> Connection {
    let host = "127.0.0.1";
    let user = default_user(def);
    let (url, cli, db) = match def.conn {
        Conn::Pgsql => {
            let db = database.unwrap_or("postgres");
            (
                format!("postgresql://{user}@{host}:{port}/{db}"),
                format!("psql -h {host} -p {port} -U {user}"),
                db,
            )
        }
        Conn::Mysql(_) => {
            let db = database.unwrap_or("");
            (
                format!("mysql://{user}@{host}:{port}/{db}"),
                format!("mysql -h {host} -P {port} -u {user}"),
                db,
            )
        }
        Conn::Redis => (
            format!("redis://{host}:{port}"),
            format!("redis-cli -p {port}"),
            "",
        ),
        Conn::Mongo => (
            format!("mongodb://{host}:{port}"),
            format!("mongosh --port {port}"),
            database.unwrap_or(""),
        ),
        Conn::ClickHouse => (
            format!("http://{host}:{port}"),
            format!("clickhouse client --port {}", def.aux_port(port).unwrap_or(9000)),
            database.unwrap_or("default"),
        ),
        Conn::Cockroach => {
            let db = database.unwrap_or("defaultdb");
            (
                format!("postgresql://{user}@{host}:{port}/{db}?sslmode=disable"),
                format!("cockroach sql --insecure --host {host}:{port}"),
                db,
            )
        }
        Conn::Surreal => (
            format!("http://{host}:{port}"),
            format!("surreal sql --endpoint http://{host}:{port} --username root --password root --ns app --db app"),
            database.unwrap_or("app"),
        ),
        Conn::Elasticsearch | Conn::OpenSearch | Conn::Influx => {
            (format!("http://{host}:{port}"), format!("curl -s http://{host}:{port}"), "")
        }
        Conn::Amqp => (format!("amqp://guest:guest@{host}:{port}"), String::new(), ""),
        Conn::Nats => (format!("nats://{host}:{port}"), format!("nats --server nats://{host}:{port}"), ""),
        Conn::Qdrant | Conn::Ollama | Conn::Centrifugo | Conn::Keycloak => {
            (format!("http://{host}:{port}"), format!("curl -s http://{host}:{port}"), "")
        }
        Conn::Neo4j => {
            let bolt = def.aux_port(port).unwrap_or(7687);
            (
                format!("bolt://{host}:{bolt}"),
                format!("cypher-shell -a bolt://{host}:{bolt} -u neo4j"),
                "neo4j",
            )
        }
        _ => (format!("{host}:{port}"), String::new(), ""),
    };
    let user = match def.conn {
        Conn::Keycloak | Conn::Centrifugo => "admin",
        Conn::Neo4j => "neo4j",
        Conn::Kafka => "paddock",
        _ => user,
    };
    Connection {
        host: host.into(),
        port,
        username: user.into(),
        password: if def.conn == Conn::Amqp {
            "guest".into()
        } else if def.conn == Conn::Surreal {
            "root".into()
        } else {
            match def.conn {
                Conn::Qdrant | Conn::Kafka | Conn::Keycloak | Conn::Neo4j => "{secret}".into(),
                // The admin UI's password (the API key is in `env`).
                Conn::Centrifugo => "{secret3}".into(),
                _ => String::new(),
            }
        },
        database: db.into(),
        url,
        cli,
        env: catalog::env_vars(def, port, database),
        ui: catalog::ui_url(def, port),
    }
}

impl Connection {
    /// Put the instance's generated credentials in place of the tokens.
    pub fn with_secrets(mut self, secrets: &crate::secrets::Secrets) -> Self {
        let fill = |s: &mut String| *s = crate::secrets::fill(s, secrets);
        fill(&mut self.password);
        self.env.values_mut().for_each(fill);
        self
    }
}

/// `KEY=value` lines for a `.env` file.
pub fn env_snippet(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n")
}

// ------------------------------------------------------------- GUI clients

/// A database GUI we can hand a connection to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    TablePlus,
    SequelAce,
    DBeaver,
    Postico,
}

impl Client {
    pub const ALL: [Client; 4] = [
        Client::TablePlus,
        Client::SequelAce,
        Client::DBeaver,
        Client::Postico,
    ];

    /// The id used on the command line and in JSON.
    pub fn id(self) -> &'static str {
        match self {
            Client::TablePlus => "tableplus",
            Client::SequelAce => "sequel-ace",
            Client::DBeaver => "dbeaver",
            Client::Postico => "postico",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Client::TablePlus => "TablePlus",
            Client::SequelAce => "Sequel Ace",
            Client::DBeaver => "DBeaver",
            Client::Postico => "Postico",
        }
    }

    /// Application names, as `open -a` takes them, newest first.
    pub fn app_names(self) -> &'static [&'static str] {
        match self {
            Client::TablePlus => &["TablePlus"],
            Client::SequelAce => &["Sequel Ace"],
            Client::DBeaver => &["DBeaver"],
            Client::Postico => &["Postico 2", "Postico"],
        }
    }

    pub fn parse(s: &str) -> Option<Client> {
        let n: String = s
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        Client::ALL
            .into_iter()
            .find(|c| c.id().replace('-', "") == n)
    }

    /// Can this client talk to the engine?
    pub fn supports(self, def: &ServiceDef) -> bool {
        match self {
            Client::TablePlus => matches!(
                def.conn,
                Conn::Pgsql | Conn::Mysql(_) | Conn::Redis | Conn::Mongo
            ),
            Client::SequelAce => matches!(def.conn, Conn::Mysql(_)),
            Client::DBeaver => matches!(def.conn, Conn::Pgsql | Conn::Mysql(_)),
            Client::Postico => matches!(def.conn, Conn::Pgsql),
        }
    }

    /// The first of this client's apps found under `roots` (e.g. `/Applications`).
    pub fn installed_app(self, roots: &[PathBuf]) -> Option<&'static str> {
        self.app_names()
            .iter()
            .copied()
            .find(|name| roots.iter().any(|r| r.join(format!("{name}.app")).is_dir()))
    }
}

/// Where macOS keeps apps: the system folder, the user's, and Setapp's.
pub fn app_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Setapp"),
        home.join("Applications"),
    ]
}

/// The argv for `open` that hands `url` to `app`. The URL is one argument, so
/// nothing in it can reach a shell.
pub fn open_argv(app: &str, url: &str) -> Vec<String> {
    vec!["-a".into(), app.into(), url.into()]
}

// ----------------------------------------------------------------- dumps

/// What a file given to `service load` looks like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpFormat {
    /// `pg_dump -Fc` custom format (restored with `pg_restore`).
    PgCustom,
    /// gzip-compressed; decompress, then sniff again.
    Gzip,
    /// Plain SQL, piped to `psql` / `mysql`.
    Sql,
}

/// Classify a dump from its first bytes.
pub fn sniff_dump(head: &[u8]) -> DumpFormat {
    if head.starts_with(b"PGDMP") {
        DumpFormat::PgCustom
    } else if head.starts_with(&[0x1f, 0x8b]) {
        DumpFormat::Gzip
    } else {
        DumpFormat::Sql
    }
}

/// Databases that belong to the engine itself, not the user.
pub fn is_system_db(name: &str) -> bool {
    matches!(
        name,
        "postgres"
            | "template0"
            | "template1"
            | "mysql"
            | "information_schema"
            | "performance_schema"
            | "sys"
    )
}

// ------------------------------------------------------- names and sizes

/// A free instance name for a clone of `base`: `base-copy`, `base-copy-2`, ...
pub fn clone_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let first = format!("{base}-copy");
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{first}-{n}"))
        .find(|c| !taken(c))
        .expect("an unbounded range always yields a free name")
}

/// Total bytes of regular files under `path` (symlinks are not followed).
/// Zero for a missing path.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .map(|rd| rd.flatten().map(|e| dir_size(&e.path())).sum())
        .unwrap_or(0)
}

/// Process-id files a copied data directory must not carry: they make the
/// copy look like it is already running.
pub fn is_stale_pid_file(file_name: &str) -> bool {
    file_name == "postmaster.pid"
        || file_name == "postmaster.opts"
        || file_name.ends_with(".pid")
        || file_name.ends_with(".sock")
        || file_name.ends_with(".sock.lock")
}

/// Remove [`is_stale_pid_file`] files from a copied data dir (top level only,
/// which is where every engine we run keeps them).
pub fn strip_pid_files(dir: &Path) -> usize {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if e.path().is_file()
                && is_stale_pid_file(&e.file_name().to_string_lossy())
                && std::fs::remove_file(e.path()).is_ok()
            {
                n += 1;
            }
        }
    }
    n
}

/// Make a relative or `~/` path absolute, so a daemon with another working
/// directory reads the file the user meant.
pub fn absolutize(path: &str, home: &Path, cwd: &Path) -> PathBuf {
    if path == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest);
    }
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

/// Name an adopted external instance: the engine name on its default port,
/// otherwise `engine-port`.
pub fn external_name(def: &ServiceDef, port: u16) -> String {
    if port == def.default_port {
        def.name.to_string()
    } else {
        format!("{}-{port}", def.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(n: &str) -> &'static ServiceDef {
        catalog::find(n).unwrap()
    }

    #[test]
    fn postgres_connection() {
        let c = connection(def("postgres"), 5433, None);
        assert_eq!(c.url, "postgresql://postgres@127.0.0.1:5433/postgres");
        assert_eq!(c.cli, "psql -h 127.0.0.1 -p 5433 -U postgres");
        assert_eq!(c.username, "postgres");
        assert_eq!(c.env["DB_PORT"], "5433");
        assert_eq!(c.env["DB_USERNAME"], "postgres");
        let c = connection(def("postgres"), 5432, Some("shop"));
        assert!(c.url.ends_with("/shop"));
        assert_eq!(c.env["DB_DATABASE"], "shop");
    }

    #[test]
    fn mysql_and_mariadb_connection() {
        for e in ["mysql", "mariadb"] {
            let c = connection(def(e), 3307, None);
            assert_eq!(c.url, "mysql://root@127.0.0.1:3307/");
            assert_eq!(c.cli, "mysql -h 127.0.0.1 -P 3307 -u root");
            assert_eq!(c.env["DB_HOST"], "127.0.0.1");
            assert_eq!(c.env["DB_CONNECTION"], e);
        }
    }

    #[test]
    fn new_engine_connections() {
        let c = connection(def("clickhouse"), 8124, Some("logs"));
        assert_eq!(
            (c.url.as_str(), c.database.as_str(), c.username.as_str()),
            ("http://127.0.0.1:8124", "logs", "default")
        );
        assert_eq!(c.cli, "clickhouse client --port 9001");
        assert_eq!(c.ui.as_deref(), Some("http://127.0.0.1:8124/play"));
        let c = connection(def("cockroachdb"), 26257, None);
        assert_eq!(
            c.url,
            "postgresql://root@127.0.0.1:26257/defaultdb?sslmode=disable"
        );
        assert_eq!(c.cli, "cockroach sql --insecure --host 127.0.0.1:26257");
        assert_eq!(c.ui.as_deref(), Some("http://127.0.0.1:26258"));
        let c = connection(def("rabbitmq"), 5672, None);
        assert_eq!(
            (c.url.as_str(), c.username.as_str(), c.password.as_str()),
            ("amqp://guest:guest@127.0.0.1:5672", "guest", "guest")
        );
        assert_eq!(c.ui.as_deref(), Some("http://127.0.0.1:15672"));
        assert_eq!(
            connection(def("nats"), 4222, None).url,
            "nats://127.0.0.1:4222"
        );
        assert_eq!(
            connection(def("surrealdb"), 8000, None).env["SURREALDB_USER"],
            "root"
        );
        assert_eq!(
            connection(def("elasticsearch"), 9201, None).url,
            "http://127.0.0.1:9201"
        );
        assert_eq!(
            connection(def("keydb"), 6380, None).url,
            "redis://127.0.0.1:6380"
        );
        assert_eq!(
            connection(def("influxdb"), 8086, None).ui.as_deref(),
            Some("http://127.0.0.1:8086")
        );
        assert!(connection(def("postgres"), 5432, None).ui.is_none());
        // No new engine is a GUI-client target except through the Postgres/Redis wire.
        assert!(!Client::DBeaver.supports(def("clickhouse")));
    }

    #[test]
    fn cache_and_document_connections() {
        let r = connection(def("valkey"), 6380, None);
        assert_eq!(r.url, "redis://127.0.0.1:6380");
        assert_eq!(r.username, "");
        assert_eq!(r.env["REDIS_PORT"], "6380");
        let m = connection(def("mongodb"), 27018, None);
        assert_eq!(m.url, "mongodb://127.0.0.1:27018");
    }

    #[test]
    fn env_snippet_is_key_value_lines() {
        let c = connection(def("mysql"), 3306, Some("app"));
        let s = env_snippet(&c.env);
        assert!(s.contains("DB_HOST=127.0.0.1"));
        assert!(s.contains("DB_PORT=3306"));
        assert!(s.contains("DB_USERNAME=root"));
        assert!(s.contains("DB_PASSWORD="));
        assert!(!s.ends_with('\n'));
    }

    #[test]
    fn client_matrix() {
        let supports = |c: Client, e: &str| c.supports(def(e));
        assert!(supports(Client::SequelAce, "mysql"));
        assert!(supports(Client::SequelAce, "mariadb"));
        assert!(!supports(Client::SequelAce, "postgres"));
        assert!(supports(Client::Postico, "postgres"));
        assert!(!supports(Client::Postico, "mysql"));
        assert!(supports(Client::DBeaver, "postgres"));
        assert!(supports(Client::DBeaver, "mariadb"));
        assert!(!supports(Client::DBeaver, "valkey"));
        assert!(supports(Client::TablePlus, "valkey"));
        assert!(supports(Client::TablePlus, "mongodb"));
        assert!(!supports(Client::TablePlus, "meilisearch"));
    }

    #[test]
    fn client_parse_is_forgiving() {
        assert_eq!(Client::parse("TablePlus"), Some(Client::TablePlus));
        assert_eq!(Client::parse("sequel-ace"), Some(Client::SequelAce));
        assert_eq!(Client::parse("Sequel Ace"), Some(Client::SequelAce));
        assert_eq!(Client::parse("dbeaver"), Some(Client::DBeaver));
        assert_eq!(Client::parse("nope"), None);
    }

    #[test]
    fn installed_detection_reads_the_given_roots_only() {
        let t = tempdir();
        std::fs::create_dir_all(t.join("Postico 2.app")).unwrap();
        std::fs::create_dir_all(t.join("DBeaver.app")).unwrap();
        let roots = vec![t.clone()];
        assert_eq!(Client::Postico.installed_app(&roots), Some("Postico 2"));
        assert_eq!(Client::DBeaver.installed_app(&roots), Some("DBeaver"));
        assert_eq!(Client::TablePlus.installed_app(&roots), None);
        assert_eq!(Client::SequelAce.installed_app(&roots), None);
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn open_argv_keeps_the_url_as_one_argument() {
        let a = open_argv("Sequel Ace", "mysql://root@127.0.0.1:3306/a b; rm -rf ~");
        assert_eq!(a.len(), 3);
        assert_eq!(a[1], "Sequel Ace");
    }

    #[test]
    fn dump_sniffing() {
        assert_eq!(sniff_dump(b"PGDMP\x01\x0e"), DumpFormat::PgCustom);
        assert_eq!(sniff_dump(&[0x1f, 0x8b, 8, 0]), DumpFormat::Gzip);
        assert_eq!(sniff_dump(b"-- MySQL dump"), DumpFormat::Sql);
        assert_eq!(sniff_dump(b""), DumpFormat::Sql);
    }

    #[test]
    fn system_databases() {
        for d in ["postgres", "template1", "information_schema", "sys"] {
            assert!(is_system_db(d));
        }
        assert!(!is_system_db("shop"));
    }

    #[test]
    fn clone_names_skip_taken_ones() {
        let taken = ["pg", "pg-copy", "pg-copy-2"];
        assert_eq!(clone_name("pg", |n| n == "x"), "pg-copy");
        assert_eq!(clone_name("pg", |n| taken.contains(&n)), "pg-copy-3");
    }

    #[test]
    fn dir_size_counts_nested_files() {
        let t = tempdir();
        std::fs::create_dir_all(t.join("a/b")).unwrap();
        std::fs::write(t.join("x"), [0u8; 10]).unwrap();
        std::fs::write(t.join("a/y"), [0u8; 5]).unwrap();
        std::fs::write(t.join("a/b/z"), [0u8; 7]).unwrap();
        assert_eq!(dir_size(&t), 22);
        assert_eq!(dir_size(&t.join("missing")), 0);
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn pid_files_are_recognised_and_stripped() {
        assert!(is_stale_pid_file("postmaster.pid"));
        assert!(is_stale_pid_file("mysqld.pid"));
        assert!(is_stale_pid_file("mysql.sock"));
        assert!(!is_stale_pid_file("PG_VERSION"));
        let t = tempdir();
        for f in ["postmaster.pid", "mysqld.pid", "PG_VERSION"] {
            std::fs::write(t.join(f), "1").unwrap();
        }
        assert_eq!(strip_pid_files(&t), 2);
        assert!(t.join("PG_VERSION").exists());
        assert!(!t.join("postmaster.pid").exists());
        std::fs::remove_dir_all(&t).ok();
    }

    #[test]
    fn paths_are_made_absolute() {
        let home = Path::new("/h");
        let cwd = Path::new("/w");
        assert_eq!(absolutize("~/d.sql", home, cwd), PathBuf::from("/h/d.sql"));
        assert_eq!(absolutize("d.sql", home, cwd), PathBuf::from("/w/d.sql"));
        assert_eq!(absolutize("/t/d.sql", home, cwd), PathBuf::from("/t/d.sql"));
    }

    #[test]
    fn external_names() {
        assert_eq!(external_name(def("postgres"), 5432), "postgres");
        assert_eq!(external_name(def("mysql"), 3309), "mysql-3309");
    }

    fn tempdir() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "paddock-dbtools-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
