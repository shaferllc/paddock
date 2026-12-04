//! The local service catalog: one table row per engine.
//!
//! Adding a service is adding a [`ServiceDef`] to [`CATALOG`] — name, known
//! versions, default port, where to get the binary, how to start it, how to
//! tell it is up, and what `.env` variables an app needs to reach it. The
//! daemon (`paddockd::services`) and the CLI both read this table; nothing here
//! touches the filesystem or network, so it is all unit-testable.

use std::collections::BTreeMap;

/// How a fresh data directory is initialised before first start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Init {
    /// The (empty) data dir is enough.
    None,
    /// `initdb`.
    Postgres,
    /// `mariadb-install-db` / `mysql_install_db` / `mysqld --initialize-insecure`.
    MysqlLike,
}

/// SQL dialect for engines that support `create-db` / `db` commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sql {
    Postgres,
    Mysql,
}

/// How to tell an instance is accepting work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// The port accepts a TCP connection.
    Tcp,
    /// `GET <path>` on the port answers 2xx.
    Http(&'static str),
}

/// Archive format of a direct download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Archive {
    /// The URL is the executable itself.
    Raw,
    TarGz,
    Zip,
}

/// Where an engine's binaries come from.
#[derive(Debug, Clone, Copy)]
pub enum Source {
    /// Homebrew. `formula` may contain `{v}` for versioned formulae
    /// (`postgresql@{v}`); without it the formula is a single version.
    Brew {
        formula: &'static str,
        tap: Option<&'static str>,
    },
    /// A direct download. `url` may contain `{v}` (version) and `{arch}`,
    /// replaced by `arm` / `x86` for the host CPU.
    Download {
        url: &'static str,
        archive: Archive,
        arm: &'static str,
        x86: &'static str,
    },
}

/// Which family of `.env` variables an engine produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conn {
    Pgsql,
    /// `DB_CONNECTION` value (`mysql` or `mariadb`).
    Mysql(&'static str),
    Redis,
    Mongo,
    Meilisearch,
    Typesense,
    S3,
    OpenSearch,
    Memcached,
    None,
}

/// One service engine.
#[derive(Debug)]
pub struct ServiceDef {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    /// Known versions, newest first. Informational for Brew sources (what is
    /// installable) and the substitution set for downloads.
    pub versions: &'static [&'static str],
    pub default_port: u16,
    /// A second port the engine needs at `port + offset` (console, transport,
    /// raft peering). Reserved together with the main port.
    pub companion_offset: Option<u16>,
    /// Sources tried in order by `paddock service install`.
    pub sources: &'static [Source],
    /// Server executable names, first one found wins.
    pub server_bins: &'static [&'static str],
    /// Homebrew keg dir prefix to scan for installed versions, and substrings
    /// that disqualify a keg (`mysql-client`).
    pub keg_prefix: &'static str,
    pub keg_exclude: &'static [&'static str],
    /// DBngin bundled-engine subfolders (empty when DBngin doesn't ship it).
    pub dbngin_dirs: &'static [&'static str],
    pub init: Init,
    /// Server arguments. Tokens: `{port}`, `{aux}` (companion port),
    /// `{data}` (data dir).
    pub args: &'static [&'static str],
    /// Environment for the server process (same tokens).
    pub env: &'static [(&'static str, &'static str)],
    pub health: Health,
    pub sql: Option<Sql>,
    pub conn: Conn,
    /// Not part of the core set; shown but flagged optional.
    pub optional: bool,
}

const BREW: fn(&'static str) -> Source = |f| Source::Brew {
    formula: f,
    tap: None,
};

/// MinIO's root credentials: fixed and loopback-only, like the other catalog
/// engines' (`rustfsadmin`, passwordless Postgres).
pub const MINIO_USER: &str = "minioadmin";
pub const MINIO_PASSWORD: &str = "minioadmin";

/// Every service `paddock` can install and supervise.
pub static CATALOG: &[ServiceDef] = &[
    ServiceDef {
        name: "postgres",
        aliases: &["postgresql", "pg"],
        versions: &["18", "17", "16", "15", "14"],
        default_port: 5432,
        companion_offset: None,
        sources: &[Source::Brew { formula: "postgresql@{v}", tap: None }],
        server_bins: &["postgres"],
        keg_prefix: "postgresql",
        keg_exclude: &[],
        dbngin_dirs: &["postgresql"],
        init: Init::Postgres,
        args: &["-D", "{data}", "-p", "{port}"],
        env: &[],
        health: Health::Tcp,
        sql: Some(Sql::Postgres),
        conn: Conn::Pgsql,
        optional: false,
    },
    ServiceDef {
        name: "mysql",
        aliases: &[],
        versions: &["9.4", "8.4", "8.0"],
        default_port: 3306,
        companion_offset: None,
        sources: &[Source::Brew { formula: "mysql@{v}", tap: None }],
        server_bins: &["mysqld"],
        keg_prefix: "mysql",
        keg_exclude: &["client"],
        dbngin_dirs: &["mysql"],
        init: Init::MysqlLike,
        args: &["--datadir={data}", "--port={port}", "--socket={data}/mysql.sock", "--pid-file={data}/mysqld.pid"],
        env: &[],
        health: Health::Tcp,
        sql: Some(Sql::Mysql),
        conn: Conn::Mysql("mysql"),
        optional: false,
    },
    ServiceDef {
        name: "mariadb",
        aliases: &[],
        versions: &["11.8", "11.4", "10.11", "10.6"],
        default_port: 3306,
        companion_offset: None,
        sources: &[Source::Brew { formula: "mariadb@{v}", tap: None }],
        server_bins: &["mariadbd", "mysqld"],
        keg_prefix: "mariadb",
        keg_exclude: &[],
        dbngin_dirs: &["mariadb"],
        init: Init::MysqlLike,
        args: &["--datadir={data}", "--port={port}", "--socket={data}/mysql.sock", "--pid-file={data}/mysqld.pid"],
        env: &[],
        health: Health::Tcp,
        sql: Some(Sql::Mysql),
        conn: Conn::Mysql("mariadb"),
        optional: false,
    },
    ServiceDef {
        name: "mongodb",
        aliases: &["mongo"],
        versions: &["8.0", "7.0", "6.0"],
        default_port: 27017,
        companion_offset: None,
        sources: &[Source::Brew { formula: "mongodb-community@{v}", tap: Some("mongodb/brew") }],
        server_bins: &["mongod"],
        keg_prefix: "mongodb",
        keg_exclude: &["database-tools"],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["--dbpath", "{data}", "--port", "{port}", "--bind_ip", "127.0.0.1"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Mongo,
        optional: false,
    },
    ServiceDef {
        name: "valkey",
        aliases: &[],
        versions: &["9", "8", "7"],
        default_port: 6379,
        companion_offset: None,
        sources: &[Source::Brew { formula: "valkey", tap: None }],
        server_bins: &["valkey-server"],
        keg_prefix: "valkey",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["--port", "{port}", "--bind", "127.0.0.1", "--daemonize", "no", "--save", "", "--dir", "{data}"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Redis,
        optional: false,
    },
    ServiceDef {
        name: "redis",
        aliases: &[],
        versions: &["8", "7"],
        default_port: 6379,
        companion_offset: None,
        sources: &[Source::Brew { formula: "redis", tap: None }],
        server_bins: &["redis-server"],
        keg_prefix: "redis",
        keg_exclude: &["-cli"],
        dbngin_dirs: &["redis"],
        init: Init::None,
        args: &["--port", "{port}", "--daemonize", "no", "--save", "", "--dir", "{data}"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Redis,
        optional: false,
    },
    ServiceDef {
        name: "meilisearch",
        aliases: &["meili"],
        versions: &["1.15.0", "1.12.0"],
        default_port: 7700,
        companion_offset: None,
        sources: &[
            Source::Download {
                url: "https://github.com/meilisearch/meilisearch/releases/download/v{v}/meilisearch-macos-{arch}",
                archive: Archive::Raw,
                arm: "apple-silicon",
                x86: "amd64",
            },
            Source::Brew { formula: "meilisearch", tap: None },
        ],
        server_bins: &["meilisearch"],
        keg_prefix: "meilisearch",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["--http-addr", "127.0.0.1:{port}", "--no-analytics", "--env", "development", "--db-path", "{data}"],
        env: &[],
        health: Health::Http("/health"),
        sql: None,
        conn: Conn::Meilisearch,
        optional: false,
    },
    ServiceDef {
        name: "typesense",
        aliases: &[],
        versions: &["29.0", "28.0", "27.1"],
        default_port: 8108,
        // Raft peering port.
        companion_offset: Some(1),
        sources: &[Source::Download {
            url: "https://dl.typesense.org/releases/{v}/typesense-server-{v}-darwin-{arch}.tar.gz",
            archive: Archive::TarGz,
            arm: "arm64",
            x86: "amd64",
        }],
        server_bins: &["typesense-server"],
        keg_prefix: "typesense",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "--data-dir", "{data}", "--api-key", "xyz", "--api-address", "127.0.0.1",
            "--api-port", "{port}", "--peering-address", "127.0.0.1", "--peering-port", "{aux}",
        ],
        env: &[],
        health: Health::Http("/health"),
        sql: None,
        conn: Conn::Typesense,
        optional: false,
    },
    ServiceDef {
        name: "rustfs",
        aliases: &["s3"],
        versions: &["latest"],
        default_port: 9000,
        // Web console.
        companion_offset: Some(1),
        sources: &[Source::Download {
            url: "https://dl.rustfs.com/artifacts/rustfs/release/rustfs-macos-{arch}-{v}.zip",
            archive: Archive::Zip,
            arm: "aarch64",
            x86: "x86_64",
        }],
        server_bins: &["rustfs"],
        keg_prefix: "rustfs",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["{data}"],
        env: &[
            ("RUSTFS_ADDRESS", "127.0.0.1:{port}"),
            ("RUSTFS_CONSOLE_ENABLE", "true"),
            ("RUSTFS_CONSOLE_ADDRESS", "127.0.0.1:{aux}"),
            ("RUSTFS_ACCESS_KEY", "rustfsadmin"),
            ("RUSTFS_SECRET_KEY", "rustfsadmin"),
        ],
        health: Health::Tcp,
        sql: None,
        conn: Conn::S3,
        optional: false,
    },
    // S3-compatible store with a web console (API port, console at port + 1).
    // MinIO ships a plain macOS binary; Homebrew's formula is the fallback.
    ServiceDef {
        name: "minio",
        aliases: &[],
        versions: &["latest"],
        default_port: 9000,
        companion_offset: Some(1),
        sources: &[
            Source::Download {
                url: "https://dl.min.io/server/minio/release/darwin-{arch}/minio",
                archive: Archive::Raw,
                arm: "arm64",
                x86: "amd64",
            },
            Source::Brew { formula: "minio", tap: None },
        ],
        server_bins: &["minio"],
        keg_prefix: "minio",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["server", "{data}", "--address", "127.0.0.1:{port}", "--console-address", "127.0.0.1:{aux}"],
        env: &[("MINIO_ROOT_USER", MINIO_USER), ("MINIO_ROOT_PASSWORD", MINIO_PASSWORD)],
        health: Health::Tcp,
        sql: None,
        conn: Conn::S3,
        optional: true,
    },
    ServiceDef {
        name: "opensearch",
        aliases: &[],
        versions: &["3", "2"],
        default_port: 9200,
        // Transport port (9300 by default).
        companion_offset: Some(100),
        sources: &[Source::Brew { formula: "opensearch", tap: None }],
        server_bins: &["opensearch"],
        keg_prefix: "opensearch",
        keg_exclude: &["dashboards"],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "-Ehttp.port={port}", "-Etransport.port={aux}", "-Epath.data={data}",
            "-Ediscovery.type=single-node", "-Eplugins.security.disabled=true",
        ],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::OpenSearch,
        optional: true,
    },
    ServiceDef {
        name: "memcached",
        aliases: &[],
        versions: &["1"],
        default_port: 11211,
        companion_offset: None,
        sources: &[Source::Brew { formula: "memcached", tap: None }],
        server_bins: &["memcached"],
        keg_prefix: "memcached",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["-p", "{port}", "-l", "127.0.0.1"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Memcached,
        optional: true,
    },
    ServiceDef {
        name: "stripe-mock",
        aliases: &["stripemock", "stripe"],
        versions: &[],
        default_port: 12111,
        companion_offset: None,
        sources: &[Source::Brew { formula: "stripe-mock", tap: Some("stripe/stripe-mock") }],
        server_bins: &["stripe-mock"],
        keg_prefix: "stripe-mock",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["-http-port", "{port}"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::None,
        optional: true,
    },
];

// `BREW` is a convenience for readers extending the table by hand.
#[allow(dead_code)]
const _: fn(&'static str) -> Source = BREW;

/// Look an engine up by name or alias (case-insensitive).
pub fn find(name: &str) -> Option<&'static ServiceDef> {
    let n = name.to_lowercase();
    CATALOG
        .iter()
        .find(|d| d.name == n || d.aliases.contains(&n.as_str()))
}

impl ServiceDef {
    /// The port a companion listener uses for an instance on `port`.
    pub fn aux_port(&self, port: u16) -> Option<u16> {
        self.companion_offset.and_then(|o| port.checked_add(o))
    }

    /// Every port an instance on `port` binds.
    pub fn ports(&self, port: u16) -> Vec<u16> {
        let mut v = vec![port];
        v.extend(self.aux_port(port));
        v
    }

    fn fill(&self, s: &str, data: &str, port: u16) -> String {
        s.replace("{port}", &port.to_string())
            .replace("{aux}", &self.aux_port(port).unwrap_or(0).to_string())
            .replace("{data}", data)
    }

    /// Start arguments with tokens substituted.
    pub fn start_args(&self, data: &str, port: u16) -> Vec<String> {
        self.args.iter().map(|a| self.fill(a, data, port)).collect()
    }

    /// Process environment with tokens substituted.
    pub fn start_env(&self, data: &str, port: u16) -> Vec<(String, String)> {
        self.env
            .iter()
            .map(|(k, v)| (k.to_string(), self.fill(v, data, port)))
            .collect()
    }

    /// Homebrew formula for a version (`postgresql@{v}` -> `postgresql@17`).
    pub fn brew_formula(formula: &str, version: Option<&str>) -> String {
        match version {
            Some(v) if formula.contains("{v}") => formula.replace("{v}", v),
            _ => formula.replace("@{v}", "").replace("{v}", ""),
        }
    }

    /// Download URL for a version on the given CPU.
    pub fn download_url(url: &str, version: &str, arm: &str, x86: &str, is_arm: bool) -> String {
        url.replace("{v}", version)
            .replace("{arch}", if is_arm { arm } else { x86 })
    }
}

/// First free port at or above `start`, skipping any port for which `taken`
/// answers true. An instance reserves its companion port too, so both must be
/// free. Returns `None` if the port range is exhausted.
pub fn next_free_port(def: &ServiceDef, start: u16, taken: impl Fn(u16) -> bool) -> Option<u16> {
    (start..=u16::MAX).find(|&p| {
        let all = def.ports(p);
        // `ports` drops an overflowing companion; treat that as unusable.
        (def.companion_offset.is_none() || all.len() == 2) && !all.iter().any(|&x| taken(x))
    })
}

/// A port-conflict message that names the next free port.
pub fn conflict_message(
    def: &ServiceDef,
    port: u16,
    taken: impl Fn(u16) -> bool,
) -> Option<String> {
    let busy = def.ports(port).into_iter().find(|&p| taken(p))?;
    let which = if busy == port {
        format!("port {port}")
    } else {
        format!("port {busy} (needed alongside {port})")
    };
    Some(match next_free_port(def, port, &taken) {
        Some(next) => {
            format!("{which} is already in use; the next free port is {next} (try --port {next})")
        }
        None => format!("{which} is already in use and no free port was found above it"),
    })
}

/// Access key and secret of an S3-compatible engine.
pub fn s3_credentials(def: &ServiceDef) -> (&'static str, &'static str) {
    if def.name == "minio" {
        (MINIO_USER, MINIO_PASSWORD)
    } else {
        ("rustfsadmin", "rustfsadmin")
    }
}

/// Laravel-style `.env` variables for an instance, in file order.
/// `database` fills `DB_DATABASE`/`MONGODB_DATABASE` (default `laravel`).
pub fn env_vars(def: &ServiceDef, port: u16, database: Option<&str>) -> BTreeMap<String, String> {
    let db = database.unwrap_or("laravel");
    let host = "127.0.0.1";
    let mut m: Vec<(&str, String)> = Vec::new();
    match def.conn {
        Conn::Pgsql => m.extend([
            ("DB_CONNECTION", "pgsql".into()),
            ("DB_HOST", host.into()),
            ("DB_PORT", port.to_string()),
            ("DB_DATABASE", db.into()),
            ("DB_USERNAME", "postgres".into()),
            ("DB_PASSWORD", String::new()),
        ]),
        Conn::Mysql(kind) => m.extend([
            ("DB_CONNECTION", kind.into()),
            ("DB_HOST", host.into()),
            ("DB_PORT", port.to_string()),
            ("DB_DATABASE", db.into()),
            ("DB_USERNAME", "root".into()),
            ("DB_PASSWORD", String::new()),
        ]),
        Conn::Redis => m.extend([
            ("REDIS_HOST", host.into()),
            ("REDIS_PORT", port.to_string()),
            ("REDIS_PASSWORD", "null".into()),
        ]),
        Conn::Mongo => m.extend([
            ("MONGODB_URI", format!("mongodb://{host}:{port}")),
            ("MONGODB_DATABASE", db.into()),
        ]),
        Conn::Meilisearch => m.extend([
            ("SCOUT_DRIVER", "meilisearch".into()),
            ("MEILISEARCH_HOST", format!("http://{host}:{port}")),
            ("MEILISEARCH_KEY", String::new()),
        ]),
        Conn::Typesense => m.extend([
            ("SCOUT_DRIVER", "typesense".into()),
            ("TYPESENSE_HOST", host.into()),
            ("TYPESENSE_PORT", port.to_string()),
            ("TYPESENSE_PROTOCOL", "http".into()),
            ("TYPESENSE_API_KEY", "xyz".into()),
        ]),
        Conn::S3 => {
            let (key, secret) = s3_credentials(def);
            m.extend([
                ("FILESYSTEM_DISK", "s3".into()),
                ("AWS_ACCESS_KEY_ID", key.into()),
                ("AWS_SECRET_ACCESS_KEY", secret.into()),
                ("AWS_DEFAULT_REGION", "us-east-1".into()),
                ("AWS_BUCKET", "local".into()),
                ("AWS_ENDPOINT", format!("http://{host}:{port}")),
                ("AWS_ENDPOINT_URL", format!("http://{host}:{port}")),
                ("AWS_URL", format!("http://{host}:{port}/local")),
                ("AWS_USE_PATH_STYLE_ENDPOINT", "true".into()),
            ])
        }
        Conn::OpenSearch => m.extend([("OPENSEARCH_HOST", format!("http://{host}:{port}"))]),
        Conn::Memcached => m.extend([
            ("MEMCACHED_HOST", host.into()),
            ("MEMCACHED_PORT", port.to_string()),
        ]),
        Conn::None => m.extend([("STRIPE_MOCK_URL", format!("http://{host}:{port}"))]),
    }
    m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_aliases_resolve() {
        for (alias, canon) in [
            ("PG", "postgres"),
            ("postgresql", "postgres"),
            ("mongo", "mongodb"),
            ("meili", "meilisearch"),
            ("s3", "rustfs"),
            ("mariadb", "mariadb"),
        ] {
            assert_eq!(find(alias).unwrap().name, canon, "{alias}");
        }
        assert!(find("nope").is_none());
    }

    #[test]
    fn catalog_is_well_formed() {
        let mut names = std::collections::BTreeSet::new();
        for d in CATALOG {
            assert!(names.insert(d.name), "duplicate {}", d.name);
            assert!(
                !d.server_bins.is_empty() && !d.sources.is_empty(),
                "{}",
                d.name
            );
            // Every token an arg uses must be one fill() understands, and
            // {aux} needs a companion port.
            let all: Vec<&str> = d
                .args
                .iter()
                .copied()
                .chain(d.env.iter().map(|e| e.1))
                .collect();
            if all.iter().any(|a| a.contains("{aux}")) {
                assert!(
                    d.companion_offset.is_some(),
                    "{} uses {{aux}} without a companion",
                    d.name
                );
            }
            for a in d.start_args("/d", 1234) {
                assert!(!a.contains('{'), "{}: unfilled token in {a}", d.name);
            }
        }
    }

    #[test]
    fn required_services_present_with_expected_defaults() {
        for (n, port) in [
            ("postgres", 5432),
            ("mysql", 3306),
            ("mariadb", 3306),
            ("mongodb", 27017),
            ("valkey", 6379),
            ("redis", 6379),
            ("meilisearch", 7700),
            ("typesense", 8108),
            ("rustfs", 9000),
            ("opensearch", 9200),
            ("memcached", 11211),
        ] {
            assert_eq!(find(n).unwrap().default_port, port, "{n}");
        }
        assert_eq!(find("rustfs").unwrap().aux_port(9000), Some(9001));
        assert!(find("opensearch").unwrap().optional && find("memcached").unwrap().optional);
        assert!(!find("rustfs").unwrap().optional);
    }

    #[test]
    fn minio_entry_has_api_and_console_ports_and_a_download() {
        let m = find("minio").unwrap();
        assert_eq!((m.default_port, m.aux_port(9000)), (9000, Some(9001)));
        assert!(matches!(m.sources[0], Source::Download { archive: Archive::Raw, .. }));
        assert!(m.conn == Conn::S3 && m.optional);
        let a = m.start_args("/d", 9100);
        assert_eq!(a[..2], ["server", "/d"]);
        assert!(a.ends_with(&["--console-address".into(), "127.0.0.1:9101".into()]));
        let env = m.start_env("/d", 9100);
        assert!(env.contains(&("MINIO_ROOT_USER".into(), "minioadmin".into())));
        let Source::Download { url, arm, x86, .. } = m.sources[0] else { panic!() };
        assert!(ServiceDef::download_url(url, "latest", arm, x86, false).ends_with("darwin-amd64/minio"));
    }

    #[test]
    fn minio_env_is_laravel_flysystem_shaped() {
        let e = env_vars(find("minio").unwrap(), 9100, None);
        for (k, v) in [
            ("AWS_ENDPOINT_URL", "http://127.0.0.1:9100"),
            ("AWS_ACCESS_KEY_ID", "minioadmin"),
            ("AWS_SECRET_ACCESS_KEY", "minioadmin"),
            ("AWS_DEFAULT_REGION", "us-east-1"),
            ("AWS_BUCKET", "local"),
            ("AWS_USE_PATH_STYLE_ENDPOINT", "true"),
            ("FILESYSTEM_DISK", "s3"),
        ] {
            assert_eq!(e[k], v, "{k}");
        }
        assert_eq!(env_vars(find("rustfs").unwrap(), 9000, None)["AWS_ACCESS_KEY_ID"], "rustfsadmin");
    }

    #[test]
    fn args_substitute_tokens() {
        let a = find("postgres").unwrap().start_args("/data/pg", 5433);
        assert_eq!(a, ["-D", "/data/pg", "-p", "5433"]);
        let env = find("rustfs").unwrap().start_env("/d", 9000);
        assert!(env.contains(&("RUSTFS_ADDRESS".into(), "127.0.0.1:9000".into())));
        assert!(env.contains(&("RUSTFS_CONSOLE_ADDRESS".into(), "127.0.0.1:9001".into())));
    }

    #[test]
    fn brew_formula_versions() {
        assert_eq!(
            ServiceDef::brew_formula("postgresql@{v}", Some("17")),
            "postgresql@17"
        );
        assert_eq!(
            ServiceDef::brew_formula("postgresql@{v}", None),
            "postgresql"
        );
        assert_eq!(ServiceDef::brew_formula("valkey", Some("8")), "valkey");
    }

    #[test]
    fn download_url_fills_version_and_arch() {
        let u =
            ServiceDef::download_url("https://x/{v}/t-{arch}.zip", "1.2", "arm64", "amd64", true);
        assert_eq!(u, "https://x/1.2/t-arm64.zip");
    }

    #[test]
    fn next_free_port_skips_taken_ports() {
        let pg = find("postgres").unwrap();
        assert_eq!(next_free_port(pg, 5432, |_| false), Some(5432));
        assert_eq!(
            next_free_port(pg, 5432, |p| p == 5432 || p == 5433),
            Some(5434)
        );
    }

    #[test]
    fn next_free_port_reserves_companion_port() {
        let rf = find("rustfs").unwrap();
        // 9001 busy (the console) rules out 9000 as well as 9001.
        assert_eq!(next_free_port(rf, 9000, |p| p == 9001), Some(9002));
        // Top of the range: no room for a companion.
        assert_eq!(next_free_port(rf, u16::MAX, |_| false), None);
    }

    #[test]
    fn conflict_message_suggests_next_port() {
        let pg = find("postgres").unwrap();
        let msg = conflict_message(pg, 5432, |p| p == 5432).unwrap();
        assert!(msg.contains("5433") && msg.contains("--port 5433"), "{msg}");
        assert!(conflict_message(pg, 5432, |_| false).is_none());
        let rf = find("rustfs").unwrap();
        let msg = conflict_message(rf, 9000, |p| p == 9001).unwrap();
        assert!(msg.contains("9001") && msg.contains("9002"), "{msg}");
    }

    #[test]
    fn env_vars_are_laravel_shaped() {
        let pg = env_vars(find("postgres").unwrap(), 5433, Some("shop"));
        assert_eq!(pg["DB_CONNECTION"], "pgsql");
        assert_eq!(pg["DB_PORT"], "5433");
        assert_eq!(pg["DB_DATABASE"], "shop");
        assert_eq!(
            env_vars(find("mariadb").unwrap(), 3307, None)["DB_CONNECTION"],
            "mariadb"
        );
        assert_eq!(
            env_vars(find("valkey").unwrap(), 6380, None)["REDIS_PORT"],
            "6380"
        );
        let s3 = env_vars(find("rustfs").unwrap(), 9000, None);
        assert_eq!(s3["AWS_ENDPOINT"], "http://127.0.0.1:9000");
        assert_eq!(s3["AWS_USE_PATH_STYLE_ENDPOINT"], "true");
        assert_eq!(
            env_vars(find("meilisearch").unwrap(), 7700, None)["MEILISEARCH_HOST"],
            "http://127.0.0.1:7700"
        );
    }
}
