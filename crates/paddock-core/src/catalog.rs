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
    /// A `.tar.gz` whole distribution (top folder stripped), not one binary.
    Tree,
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
    /// A Homebrew cask that ships the server as one linked binary
    /// (`/opt/homebrew/bin/<bin>`), as ClickHouse does. Only the catalog's own
    /// cask names are ever installed.
    BrewCask { cask: &'static str },
    /// A direct download. `url` may contain `{v}` (version) and `{arch}`,
    /// replaced by `arm` / `x86` for the host CPU.
    Download {
        url: &'static str,
        archive: Archive,
        arm: &'static str,
        x86: &'static str,
    },
    /// A direct download of exactly one version, with the vendor-published
    /// sha256 for each CPU. Anything that does not hash to it is not installed.
    /// `url` takes `{arch}` only.
    Pinned {
        url: &'static str,
        archive: Archive,
        arm: (&'static str, &'static str),
        x86: (&'static str, &'static str),
    },
}

/// Where a [`Source::Pinned`] download may come from: the vendor's own GitHub
/// releases, over https. Redirect hops are checked by the fetcher.
pub fn pinned_url_ok(url: &str) -> bool {
    [
        "https://github.com/qdrant/qdrant/releases/download/",
        "https://github.com/centrifugal/centrifugo/releases/download/",
        "https://github.com/keycloak/keycloak/releases/download/",
    ]
    .iter()
    .any(|p| url.starts_with(p))
        && !url.contains("..")
        && !url.contains(['@', '?', '#', '%', ' ', '\\'])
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
    ClickHouse,
    /// Postgres wire protocol, but not Postgres: user `root`, no TLS, own SQL dialect.
    Cockroach,
    Surreal,
    Elasticsearch,
    /// AMQP 0-9-1 broker (RabbitMQ).
    Amqp,
    Nats,
    Influx,
    Qdrant,
    Ollama,
    Kafka,
    Temporal,
    Centrifugo,
    Keycloak,
    Neo4j,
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
    // ---- Added by the "more engines" pass. All install through Homebrew (a
    // formula, an official tap or a cask); none is a direct download, because
    // `download_engine` has no published checksum to verify.
    //
    // ClickHouse: HTTP on `port`, native protocol on `port + 877` (9000 for the
    // default), which `clickhouse client` uses for the read-only browser.
    ServiceDef {
        name: "clickhouse",
        aliases: &["ch"],
        versions: &["latest"],
        default_port: 8123,
        companion_offset: Some(877),
        sources: &[Source::BrewCask { cask: "clickhouse" }],
        server_bins: &["clickhouse"],
        keg_prefix: "clickhouse",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "server", "--", "--listen_host=127.0.0.1", "--http_port={port}", "--tcp_port={aux}",
            "--path={data}/", "--tmp_path={data}/tmp/", "--user_files_path={data}/user_files/",
            "--format_schema_path={data}/format_schemas/", "--logger.console=true",
            "--logger.level=warning",
            // An empty port turns the listener off (9004 MySQL and 9005 Postgres compatibility
            // ports are on by default; `0` would pick a random port instead).
            "--mysql_port=", "--postgresql_port=",
        ],
        env: &[],
        health: Health::Http("/ping"),
        sql: None,
        conn: Conn::ClickHouse,
        optional: true,
    },
    // CockroachDB: SQL (Postgres wire) on `port`, admin UI on `port + 1`.
    ServiceDef {
        name: "cockroachdb",
        aliases: &["cockroach", "crdb"],
        versions: &["latest"],
        default_port: 26257,
        companion_offset: Some(1),
        sources: &[Source::Brew { formula: "cockroach", tap: Some("cockroachdb/tap") }],
        server_bins: &["cockroach"],
        keg_prefix: "cockroach",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "start-single-node", "--insecure", "--listen-addr=127.0.0.1:{port}",
            "--http-addr=127.0.0.1:{aux}", "--store={data}", "--logtostderr=WARNING",
        ],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Cockroach,
        optional: true,
    },
    ServiceDef {
        name: "surrealdb",
        aliases: &["surreal"],
        versions: &["latest"],
        default_port: 8000,
        companion_offset: None,
        sources: &[Source::Brew { formula: "surreal", tap: Some("surrealdb/tap") }],
        server_bins: &["surreal"],
        keg_prefix: "surreal",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "start", "--bind", "127.0.0.1:{port}", "--user", "root", "--pass", "root",
            "--log", "warn", "rocksdb:{data}/db",
        ],
        env: &[],
        health: Health::Http("/health"),
        sql: None,
        conn: Conn::Surreal,
        optional: true,
    },
    // Elastic's own tap; OpenSearch (above) is the Apache-licensed fork.
    ServiceDef {
        name: "elasticsearch",
        aliases: &["elastic", "es"],
        versions: &["latest"],
        default_port: 9200,
        // Transport port.
        companion_offset: Some(100),
        sources: &[Source::Brew { formula: "elasticsearch-full", tap: Some("elastic/tap") }],
        server_bins: &["elasticsearch"],
        keg_prefix: "elasticsearch",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "-Ehttp.port={port}", "-Etransport.port={aux}", "-Enetwork.host=127.0.0.1",
            "-Epath.data={data}/data", "-Epath.logs={data}/logs", "-Ediscovery.type=single-node",
            "-Expack.security.enabled=false", "-Ecluster.name=paddock",
        ],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Elasticsearch,
        optional: true,
    },
    // RabbitMQ: AMQP on `port`, management UI on `port + 10000`. Erlang
    // distribution uses `port + 20000`, so each instance needs its own node name.
    ServiceDef {
        name: "rabbitmq",
        aliases: &["amqp"],
        versions: &["latest"],
        default_port: 5672,
        companion_offset: Some(10000),
        sources: &[Source::Brew { formula: "rabbitmq", tap: None }],
        server_bins: &["rabbitmq-server"],
        keg_prefix: "rabbitmq",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[],
        env: &[
            ("RABBITMQ_NODE_IP_ADDRESS", "127.0.0.1"),
            ("ERL_EPMD_ADDRESS", "127.0.0.1"),
            ("RABBITMQ_NODE_PORT", "{port}"),
            ("RABBITMQ_NODENAME", "paddock_{port}@localhost"),
            ("RABBITMQ_MNESIA_BASE", "{data}/mnesia"),
            ("RABBITMQ_LOG_BASE", "{data}/log"),
            ("RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS", "-rabbitmq_management listener [{ip,\"127.0.0.1\"},{port,{aux}}] -kernel inet_dist_use_interface {127,0,0,1}"),
        ],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Amqp,
        optional: true,
    },
    // NATS with JetStream; the monitoring endpoint is on `port + 4000`.
    ServiceDef {
        name: "nats",
        aliases: &["nats-server"],
        versions: &["latest"],
        default_port: 4222,
        companion_offset: Some(4000),
        sources: &[Source::Brew { formula: "nats-server", tap: None }],
        server_bins: &["nats-server"],
        keg_prefix: "nats-server",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["-a", "127.0.0.1", "-p", "{port}", "-m", "{aux}", "-js", "-sd", "{data}"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Nats,
        optional: true,
    },
    // KeyDB speaks the Redis protocol, so the Redis viewer and `.env` keys apply.
    // Homebrew has deprecated the formula, but it still installs.
    ServiceDef {
        name: "keydb",
        aliases: &[],
        versions: &["6"],
        default_port: 6379,
        companion_offset: None,
        sources: &[Source::Brew { formula: "keydb", tap: None }],
        server_bins: &["keydb-server"],
        keg_prefix: "keydb",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["--port", "{port}", "--bind", "127.0.0.1", "--daemonize", "no", "--save", "", "--dir", "{data}"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Redis,
        optional: true,
    },
    // InfluxDB 2.x (`influxd`). 3.x is a different binary with different flags.
    ServiceDef {
        name: "influxdb",
        aliases: &["influx"],
        versions: &["2"],
        default_port: 8086,
        companion_offset: None,
        sources: &[Source::Brew { formula: "influxdb@{v}", tap: None }],
        server_bins: &["influxd"],
        keg_prefix: "influxdb",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[
            "--http-bind-address=127.0.0.1:{port}", "--bolt-path={data}/influxd.bolt",
            "--engine-path={data}/engine", "--sqlite-path={data}/influxd.sqlite", "--reporting-disabled",
        ],
        env: &[],
        health: Health::Http("/health"),
        sql: None,
        conn: Conn::Influx,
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
    // Qdrant: REST on `port`, gRPC on `port + 1`. Its default host is 0.0.0.0.
    ServiceDef {
        name: "qdrant",
        aliases: &[],
        versions: &["1.20.3"],
        default_port: 6333,
        companion_offset: Some(1),
        sources: &[Source::Pinned {
            url: "https://github.com/qdrant/qdrant/releases/download/v1.20.3/qdrant-{arch}-apple-darwin.tar.gz",
            archive: Archive::TarGz,
            arm: ("aarch64", "aa68b0cfeb32a042b12af06de72f30c550e3407c851156693b0edd64b9db9729"),
            x86: ("x86_64", "e8d1f84d8791e5e08b5920a1a968924dda3add6d3391ed84b22e905197faad73"),
        }],
        server_bins: &["qdrant"],
        keg_prefix: "qdrant",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[],
        env: &[("QDRANT__SERVICE__HOST", "127.0.0.1"), ("QDRANT__SERVICE__HTTP_PORT", "{port}"), ("QDRANT__SERVICE__GRPC_PORT", "{aux}"), ("QDRANT__SERVICE__API_KEY", "{secret}"), ("QDRANT__SERVICE__ENABLE_CORS", "false"), ("QDRANT__STORAGE__STORAGE_PATH", "{data}/storage"), ("QDRANT__STORAGE__SNAPSHOTS_PATH", "{data}/snapshots"), ("QDRANT__TELEMETRY_DISABLED", "true")],
        health: Health::Http("/healthz"),
        sql: None,
        conn: Conn::Qdrant,
        optional: true,
    },
    // Ollama has no authentication. Models stay in the shared `~/.ollama/models`.
    ServiceDef {
        name: "ollama",
        aliases: &[],
        versions: &["latest"],
        default_port: 11434,
        companion_offset: None,
        sources: &[Source::Brew { formula: "ollama", tap: None }],
        server_bins: &["ollama"],
        keg_prefix: "ollama",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["serve"],
        env: &[("OLLAMA_HOST", "127.0.0.1:{port}"), ("OLLAMA_NO_CLOUD", "1")],
        health: Health::Http("/api/version"),
        sql: None,
        conn: Conn::Ollama,
        optional: true,
    },
    // Kafka (KRaft, one node): broker on `port`, controller on `port + 1`; see [`config_file`].
    ServiceDef {
        name: "kafka",
        aliases: &[],
        versions: &["latest"],
        default_port: 9092,
        companion_offset: Some(1),
        sources: &[Source::Brew { formula: "kafka", tap: None }],
        server_bins: &["kafka-server-start", "kafka-server-start.sh"],
        keg_prefix: "kafka",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["{data}/server.properties"],
        env: &[("LOG_DIR", "{data}/logs"), ("KAFKA_JMX_OPTS", "-Dpaddock.jmx=off")],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Kafka,
        optional: true,
    },
    // Temporal's dev server: gRPC on `port`, web UI on `port + 1000`. No authentication.
    ServiceDef {
        name: "temporal",
        aliases: &[],
        versions: &["latest"],
        default_port: 7233,
        companion_offset: Some(1000),
        sources: &[Source::Brew { formula: "temporal", tap: None }],
        server_bins: &["temporal"],
        keg_prefix: "temporal",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["server", "start-dev", "--ip", "127.0.0.1", "--ui-ip", "127.0.0.1", "--port", "{port}", "--ui-port", "{aux}", "--db-filename", "{data}/temporal.db", "--ui-disable-news-fetch"],
        env: &[],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Temporal,
        optional: true,
    },
    // Centrifugo (default 8800: its own 8000 is SurrealDB here). Browser origins: `*.test` sites only.
    ServiceDef {
        name: "centrifugo",
        aliases: &[],
        versions: &["6.10.5"],
        default_port: 8800,
        companion_offset: None,
        sources: &[Source::Pinned {
            url: "https://github.com/centrifugal/centrifugo/releases/download/v6.10.5/centrifugo_6.10.5_darwin_{arch}.tar.gz",
            archive: Archive::TarGz,
            arm: ("arm64", "93882ae6b3c98cd87a5bb487948f8e638e01463514146e0076375cee8fe472ea"),
            x86: ("amd64", "630c0107b2cd80c9d4abb36f2d28a3b232d918b1bb6d524f566dffad18d9ab54"),
        }],
        server_bins: &["centrifugo"],
        keg_prefix: "centrifugo",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &[],
        env: &[("CENTRIFUGO_HTTP_SERVER_ADDRESS", "127.0.0.1"), ("CENTRIFUGO_HTTP_SERVER_PORT", "{port}"), ("CENTRIFUGO_HEALTH_ENABLED", "true"), ("CENTRIFUGO_HTTP_API_KEY", "{secret}"), ("CENTRIFUGO_CLIENT_TOKEN_HMAC_SECRET_KEY", "{secret2}"), ("CENTRIFUGO_ADMIN_ENABLED", "true"), ("CENTRIFUGO_ADMIN_PASSWORD", "{secret3}"), ("CENTRIFUGO_ADMIN_SECRET", "{secret4}"), ("CENTRIFUGO_CLIENT_ALLOWED_ORIGINS", "http://*.test https://*.test http://127.0.0.1:{port}"), ("CENTRIFUGO_USAGE_STATS_DISABLED", "true")],
        health: Health::Http("/health"),
        sql: None,
        conn: Conn::Centrifugo,
        optional: true,
    },
    // Keycloak in development mode (needs Java 21). Management port `port + 1000`, not 9000 (RustFS).
    ServiceDef {
        name: "keycloak",
        aliases: &[],
        versions: &["26.8.2"],
        default_port: 8180,
        companion_offset: Some(1000),
        sources: &[Source::Pinned {
            url: "https://github.com/keycloak/keycloak/releases/download/26.8.2/keycloak-26.8.2.tar.gz",
            archive: Archive::Tree,
            arm: ("any", "dd124787283918bc597628887168333465ee2a811a389e0003569e52be7e487f"),
            x86: ("any", "dd124787283918bc597628887168333465ee2a811a389e0003569e52be7e487f"),
        }],
        server_bins: &["kc.sh"],
        keg_prefix: "keycloak",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["start-dev", "--http-host=127.0.0.1", "--http-port={port}", "--http-management-port={aux}"],
        env: &[("KC_CACHE", "local"), ("KC_DB_URL", "jdbc:h2:file:{data}/h2/keycloakdb;NON_KEYWORDS=VALUE"), ("KC_BOOTSTRAP_ADMIN_USERNAME", "admin"), ("KC_BOOTSTRAP_ADMIN_PASSWORD", "{secret}")],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Keycloak,
        optional: true,
    },
    // Neo4j Community (GPL-3.0): browser on `port`, Bolt on `port + 213` (7687); see [`config_file`].
    ServiceDef {
        name: "neo4j",
        aliases: &[],
        versions: &["latest"],
        default_port: 7474,
        companion_offset: Some(213),
        sources: &[Source::Brew { formula: "neo4j", tap: None }],
        server_bins: &["neo4j"],
        keg_prefix: "neo4j",
        keg_exclude: &[],
        dbngin_dirs: &[],
        init: Init::None,
        args: &["console"],
        env: &[("NEO4J_CONF", "{data}/conf")],
        health: Health::Tcp,
        sql: None,
        conn: Conn::Neo4j,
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

/// A config file the engine reads from its data dir, rewritten on every start
/// (so a port change takes effect): `(relative path, contents)`. Contents may
/// hold the `{secret}` token.
pub fn config_file(def: &ServiceDef, data: &str, port: u16) -> Option<(&'static str, String)> {
    let aux = def.aux_port(port)?;
    match def.conn {
        // A static voter list, read on every start, so the instance can change port.
        Conn::Kafka => {
            let jaas = "org.apache.kafka.common.security.plain.PlainLoginModule required \
                        username=\"paddock\" password=\"{secret}\" user_paddock=\"{secret}\";";
            let listeners =
                format!("SASL_PLAINTEXT://127.0.0.1:{port},CONTROLLER://127.0.0.1:{aux}");
            Some((
                "server.properties",
                format!(
                    "process.roles=broker,controller\n\
                     node.id=1\n\
                     controller.quorum.voters=1@127.0.0.1:{aux}\n\
                     listeners={listeners}\n\
                     advertised.listeners={listeners}\n\
                     controller.listener.names=CONTROLLER\n\
                     inter.broker.listener.name=SASL_PLAINTEXT\n\
                     listener.security.protocol.map=CONTROLLER:SASL_PLAINTEXT,SASL_PLAINTEXT:SASL_PLAINTEXT\n\
                     sasl.enabled.mechanisms=PLAIN\n\
                     sasl.mechanism.inter.broker.protocol=PLAIN\n\
                     sasl.mechanism.controller.protocol=PLAIN\n\
                     listener.name.sasl_plaintext.plain.sasl.jaas.config={jaas}\n\
                     listener.name.controller.plain.sasl.jaas.config={jaas}\n\
                     log.dirs={data}/kraft\n\
                     offsets.topic.replication.factor=1\n\
                     transaction.state.log.replication.factor=1\n\
                     transaction.state.log.min.isr=1\n\
                     share.coordinator.state.topic.replication.factor=1\n\
                     share.coordinator.state.topic.min.isr=1\n"
                ),
            ))
        }
        Conn::Neo4j => Some((
            "conf/neo4j.conf",
            format!(
                "server.default_listen_address=127.0.0.1\n\
                 server.http.listen_address=127.0.0.1:{port}\n\
                 server.bolt.listen_address=127.0.0.1:{aux}\n\
                 server.https.enabled=false\n\
                 server.directories.data={data}/data\n\
                 server.directories.logs={data}/logs\n\
                 server.directories.run={data}/run\n\
                 server.directories.transaction.logs.root={data}/data/transactions\n\
                 dbms.usage_report.enabled=false\n"
            ),
        )),
        _ => None,
    }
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
        Conn::ClickHouse => m.extend([
            ("CLICKHOUSE_URL", format!("http://{host}:{port}")),
            ("CLICKHOUSE_HOST", host.into()),
            ("CLICKHOUSE_PORT", port.to_string()),
            ("CLICKHOUSE_USER", "default".into()),
            ("CLICKHOUSE_PASSWORD", String::new()),
            ("CLICKHOUSE_DATABASE", database.unwrap_or("default").into()),
        ]),
        Conn::Cockroach => {
            let db = database.unwrap_or("defaultdb");
            m.extend([
                ("DB_CONNECTION", "pgsql".into()),
                ("DB_HOST", host.into()),
                ("DB_PORT", port.to_string()),
                ("DB_DATABASE", db.into()),
                ("DB_USERNAME", "root".into()),
                ("DB_PASSWORD", String::new()),
                ("DB_SSLMODE", "disable".into()),
                (
                    "DATABASE_URL",
                    format!("postgresql://root@{host}:{port}/{db}?sslmode=disable"),
                ),
            ])
        }
        Conn::Surreal => m.extend([
            ("SURREALDB_URL", format!("http://{host}:{port}")),
            ("SURREALDB_RPC", format!("ws://{host}:{port}/rpc")),
            ("SURREALDB_USER", "root".into()),
            ("SURREALDB_PASS", "root".into()),
            ("SURREALDB_NAMESPACE", "app".into()),
            ("SURREALDB_DATABASE", database.unwrap_or("app").into()),
        ]),
        Conn::Elasticsearch => m.extend([
            ("ELASTICSEARCH_URL", format!("http://{host}:{port}")),
            ("ELASTICSEARCH_HOST", format!("http://{host}:{port}")),
        ]),
        Conn::Amqp => m.extend([
            ("AMQP_URL", format!("amqp://guest:guest@{host}:{port}")),
            ("RABBITMQ_HOST", host.into()),
            ("RABBITMQ_PORT", port.to_string()),
            ("RABBITMQ_USER", "guest".into()),
            ("RABBITMQ_PASSWORD", "guest".into()),
            ("RABBITMQ_VHOST", "/".into()),
        ]),
        Conn::Nats => m.extend([("NATS_URL", format!("nats://{host}:{port}"))]),
        // InfluxDB 2 needs a one-time `influx setup`, which is where the token comes from.
        Conn::Influx => m.extend([
            ("INFLUXDB_URL", format!("http://{host}:{port}")),
            ("INFLUXDB_TOKEN", String::new()),
            ("INFLUXDB_ORG", "paddock".into()),
            ("INFLUXDB_BUCKET", database.unwrap_or("local").into()),
        ]),
        Conn::Qdrant => m.extend([
            ("QDRANT_URL", format!("http://{host}:{port}")),
            ("QDRANT_API_KEY", "{secret}".into()),
        ]),
        Conn::Ollama => m.extend([
            ("OLLAMA_URL", format!("http://{host}:{port}")),
            ("OLLAMA_HOST", format!("http://{host}:{port}")),
        ]),
        Conn::Kafka => m.extend([
            ("KAFKA_BROKERS", format!("{host}:{port}")),
            ("KAFKA_SECURITY_PROTOCOL", "SASL_PLAINTEXT".into()),
            ("KAFKA_SASL_MECHANISM", "PLAIN".into()),
            ("KAFKA_SASL_USERNAME", "paddock".into()),
            ("KAFKA_SASL_PASSWORD", "{secret}".into()),
        ]),
        Conn::Temporal => m.extend([
            ("TEMPORAL_ADDRESS", format!("{host}:{port}")),
            ("TEMPORAL_NAMESPACE", "default".into()),
        ]),
        Conn::Centrifugo => m.extend([
            ("CENTRIFUGO_URL", format!("http://{host}:{port}")),
            ("CENTRIFUGO_API_URL", format!("http://{host}:{port}/api")),
            ("CENTRIFUGO_API_KEY", "{secret}".into()),
            ("CENTRIFUGO_TOKEN_HMAC_SECRET_KEY", "{secret2}".into()),
        ]),
        // The admin password is for the console, not for an app's .env.
        Conn::Keycloak => m.extend([
            ("KEYCLOAK_BASE_URL", format!("http://{host}:{port}")),
            ("KEYCLOAK_REALM", "master".into()),
        ]),
        Conn::Neo4j => m.extend([
            (
                "NEO4J_URI",
                format!("bolt://{host}:{}", def.aux_port(port).unwrap_or(7687)),
            ),
            ("NEO4J_USERNAME", "neo4j".into()),
            ("NEO4J_PASSWORD", "{secret}".into()),
        ]),
        Conn::None => m.extend([("STRIPE_MOCK_URL", format!("http://{host}:{port}"))]),
    }
    m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

/// What the Database viewer can do with an engine. Read-only by construction:
/// every level runs a read-only session or role, never the engine's admin login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browse {
    /// Tables, rows and a SELECT runner (`dpl_ro` role + read-only session).
    Sql,
    /// ClickHouse: `readonly=1` session, no table functions.
    ClickHouse,
    /// The Redis viewer at `/redis`.
    Keys,
    /// Connect snippets and `.env` keys only.
    None,
}

impl Browse {
    pub fn id(self) -> &'static str {
        match self {
            Browse::Sql => "sql",
            Browse::ClickHouse => "clickhouse",
            Browse::Keys => "redis",
            Browse::None => "none",
        }
    }
}

pub fn browse_level(def: &ServiceDef) -> Browse {
    match def.conn {
        Conn::Pgsql | Conn::Mysql(_) => Browse::Sql,
        Conn::ClickHouse => Browse::ClickHouse,
        Conn::Redis => Browse::Keys,
        _ => Browse::None,
    }
}

/// The engine's own web UI, when it has one, for an instance on `port`.
pub fn ui_url(def: &ServiceDef, port: u16) -> Option<String> {
    let at = |p: u16, path: &str| Some(format!("http://127.0.0.1:{p}{path}"));
    match def.conn {
        Conn::ClickHouse => at(port, "/play"),
        Conn::Cockroach | Conn::Amqp | Conn::Nats | Conn::S3 => at(def.aux_port(port)?, ""),
        Conn::Influx | Conn::Neo4j | Conn::Keycloak | Conn::Centrifugo => at(port, ""),
        Conn::Temporal => at(def.aux_port(port)?, ""),
        _ => None,
    }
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
                assert!(
                    !crate::secrets::fill(&a, &Default::default()).contains('{'),
                    "{}: unfilled token in {a}",
                    d.name
                );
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
        assert!(matches!(
            m.sources[0],
            Source::Download {
                archive: Archive::Raw,
                ..
            }
        ));
        assert!(m.conn == Conn::S3 && m.optional);
        let a = m.start_args("/d", 9100);
        assert_eq!(a[..2], ["server", "/d"]);
        assert!(a.ends_with(&["--console-address".into(), "127.0.0.1:9101".into()]));
        let env = m.start_env("/d", 9100);
        assert!(env.contains(&("MINIO_ROOT_USER".into(), "minioadmin".into())));
        let Source::Download { url, arm, x86, .. } = m.sources[0] else {
            panic!()
        };
        assert!(ServiceDef::download_url(url, "latest", arm, x86, false)
            .ends_with("darwin-amd64/minio"));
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
        assert_eq!(
            env_vars(find("rustfs").unwrap(), 9000, None)["AWS_ACCESS_KEY_ID"],
            "rustfsadmin"
        );
    }

    const NEW_ENGINES: [&str; 8] = [
        "clickhouse",
        "cockroachdb",
        "surrealdb",
        "elasticsearch",
        "rabbitmq",
        "nats",
        "keydb",
        "influxdb",
    ];

    #[test]
    fn new_engines_resolve_and_install_only_through_homebrew() {
        for (alias, canon) in [
            ("CH", "clickhouse"),
            ("cockroach", "cockroachdb"),
            ("crdb", "cockroachdb"),
            ("surreal", "surrealdb"),
            ("es", "elasticsearch"),
            ("elastic", "elasticsearch"),
            ("amqp", "rabbitmq"),
            ("nats-server", "nats"),
            ("influx", "influxdb"),
        ] {
            assert_eq!(find(alias).unwrap().name, canon, "{alias}");
        }
        let word = |s: &str| {
            !s.is_empty()
                && s.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'_' | b'.' | b'@' | b'{' | b'}' | b'/')
                })
        };
        for n in NEW_ENGINES {
            let d = find(n).unwrap();
            assert!(d.optional, "{n}");
            for s in d.sources {
                match *s {
                    // No unverifiable direct download for a new engine.
                    Source::Download { .. } | Source::Pinned { .. } => {
                        panic!("{n}: new engines install through Homebrew only")
                    }
                    Source::Brew { formula, tap } => {
                        assert!(word(formula) && !formula.starts_with('-'), "{n}: {formula}");
                        if let Some(t) = tap {
                            assert!(
                                word(t) && t.matches('/').count() == 1 && t.ends_with("/tap"),
                                "{n}: tap {t}"
                            );
                        }
                    }
                    Source::BrewCask { cask } => assert!(
                        word(cask) && !cask.starts_with('-') && !cask.contains('/'),
                        "{n}"
                    ),
                }
            }
        }
    }

    #[test]
    fn new_engine_ports_do_not_collide_except_drop_in_alternatives() {
        // Engines that speak the same protocol on the same default port and are
        // not meant to run together (next_free_port moves the second one).
        let alternatives = [
            ("keydb", "redis"),
            ("keydb", "valkey"),
            ("elasticsearch", "opensearch"),
            ("clickhouse", "rustfs"),
            ("clickhouse", "minio"),
        ];
        for n in NEW_ENGINES {
            let a = find(n).unwrap();
            for b in CATALOG.iter().filter(|b| b.name != a.name) {
                let shared = a
                    .ports(a.default_port)
                    .into_iter()
                    .any(|p| b.ports(b.default_port).contains(&p));
                if shared {
                    assert!(
                        alternatives.contains(&(a.name, b.name))
                            || alternatives.contains(&(b.name, a.name)),
                        "{} and {} share a port",
                        a.name,
                        b.name
                    );
                }
            }
        }
        for (n, main, aux) in [
            ("clickhouse", 8123, Some(9000)),
            ("cockroachdb", 26257, Some(26258)),
            ("surrealdb", 8000, None),
            ("elasticsearch", 9200, Some(9300)),
            ("rabbitmq", 5672, Some(15672)),
            ("nats", 4222, Some(8222)),
            ("keydb", 6379, None),
            ("influxdb", 8086, None),
        ] {
            let d = find(n).unwrap();
            assert_eq!((d.default_port, d.aux_port(main)), (main, aux), "{n}");
        }
        // ClickHouse's native port is taken by RustFS: the pair moves up together.
        let ch = find("clickhouse").unwrap();
        assert_eq!(next_free_port(ch, 8123, |p| p == 9000), Some(8124));
    }

    #[test]
    fn new_engine_start_args_and_env_are_filled_and_loopback_only() {
        for n in NEW_ENGINES {
            let d = find(n).unwrap();
            let args = d.start_args("/d", 18123);
            let env = d.start_env("/d", 18123);
            for t in args.iter().chain(env.iter().map(|e| &e.1)) {
                assert!(
                    !t.contains("{port}") && !t.contains("{data}") && !t.contains("{aux}"),
                    "{n}: {t}"
                );
            }
        }
        let ch = find("clickhouse").unwrap().start_args("/d", 18123);
        assert_eq!(ch[..2], ["server", "--"]);
        for want in [
            "--listen_host=127.0.0.1",
            "--http_port=18123",
            "--tcp_port=19000",
            "--path=/d/",
            "--mysql_port=",
            "--postgresql_port=",
        ] {
            assert!(ch.iter().any(|a| a == want), "{want}");
        }
        let rmq = find("rabbitmq").unwrap().start_env("/d", 5673);
        assert!(rmq.contains(&("RABBITMQ_NODENAME".into(), "paddock_5673@localhost".into())));
        assert!(rmq.contains(&("RABBITMQ_NODE_PORT".into(), "5673".into())));
        assert!(rmq.iter().any(|(k, v)| k == "RABBITMQ_SERVER_ADDITIONAL_ERL_ARGS" && v == "-rabbitmq_management listener [{ip,\"127.0.0.1\"},{port,15673}] -kernel inet_dist_use_interface {127,0,0,1}"));
        assert_eq!(
            find("nats").unwrap().start_args("/d", 4223)[..4],
            ["-a", "127.0.0.1", "-p", "4223"]
        );
        assert!(find("cockroachdb")
            .unwrap()
            .start_args("/d", 26260)
            .contains(&"--http-addr=127.0.0.1:26261".to_string()));
        assert!(find("surrealdb")
            .unwrap()
            .start_args("/d", 8001)
            .contains(&"127.0.0.1:8001".to_string()));
        // Every server argument that names an address binds loopback.
        for n in NEW_ENGINES {
            let d = find(n).unwrap();
            assert!(
                !d.start_args("/d", 9999)
                    .iter()
                    .any(|a| a.contains("0.0.0.0")),
                "{n} must not bind every interface"
            );
        }
    }

    #[test]
    fn new_engine_env_keys() {
        let e = |n: &str, port: u16, db: Option<&str>| env_vars(find(n).unwrap(), port, db);
        let ch = e("clickhouse", 8124, Some("logs"));
        assert_eq!(ch["CLICKHOUSE_URL"], "http://127.0.0.1:8124");
        assert_eq!(
            (
                ch["CLICKHOUSE_USER"].as_str(),
                ch["CLICKHOUSE_DATABASE"].as_str()
            ),
            ("default", "logs")
        );
        assert_eq!(
            e("clickhouse", 8123, None)["CLICKHOUSE_DATABASE"],
            "default"
        );
        let crdb = e("cockroachdb", 26258, None);
        assert_eq!(crdb["DB_CONNECTION"], "pgsql");
        assert_eq!(
            (crdb["DB_USERNAME"].as_str(), crdb["DB_DATABASE"].as_str()),
            ("root", "defaultdb")
        );
        assert_eq!(
            crdb["DATABASE_URL"],
            "postgresql://root@127.0.0.1:26258/defaultdb?sslmode=disable"
        );
        let s = e("surrealdb", 8000, Some("shop"));
        assert_eq!(
            (s["SURREALDB_URL"].as_str(), s["SURREALDB_RPC"].as_str()),
            ("http://127.0.0.1:8000", "ws://127.0.0.1:8000/rpc")
        );
        assert_eq!(s["SURREALDB_DATABASE"], "shop");
        assert_eq!(
            e("elasticsearch", 9201, None)["ELASTICSEARCH_URL"],
            "http://127.0.0.1:9201"
        );
        let a = e("rabbitmq", 5673, None);
        assert_eq!(a["AMQP_URL"], "amqp://guest:guest@127.0.0.1:5673");
        assert_eq!(
            (a["RABBITMQ_PORT"].as_str(), a["RABBITMQ_VHOST"].as_str()),
            ("5673", "/")
        );
        assert_eq!(e("nats", 4223, None)["NATS_URL"], "nats://127.0.0.1:4223");
        let i = e("influxdb", 8087, None);
        assert_eq!(
            (i["INFLUXDB_URL"].as_str(), i["INFLUXDB_TOKEN"].as_str()),
            ("http://127.0.0.1:8087", "")
        );
        // KeyDB is Redis to an app.
        assert_eq!(e("keydb", 6380, None)["REDIS_PORT"], "6380");
        assert_eq!(find("keydb").unwrap().conn, Conn::Redis);
    }

    #[test]
    fn browse_levels_and_ui_links_are_honest() {
        let lvl = |n: &str| browse_level(find(n).unwrap());
        assert_eq!(lvl("postgres"), Browse::Sql);
        assert_eq!(lvl("mariadb"), Browse::Sql);
        assert_eq!(lvl("clickhouse"), Browse::ClickHouse);
        assert_eq!(lvl("keydb"), Browse::Keys);
        // Not browsable: documented, not pretended.
        for n in [
            "mongodb",
            "cockroachdb",
            "surrealdb",
            "elasticsearch",
            "rabbitmq",
            "nats",
            "influxdb",
            "opensearch",
        ] {
            assert_eq!(lvl(n), Browse::None, "{n}");
        }
        let ui = |n: &str, p: u16| ui_url(find(n).unwrap(), p);
        assert_eq!(
            ui("rabbitmq", 5672).as_deref(),
            Some("http://127.0.0.1:15672")
        );
        assert_eq!(ui("nats", 4222).as_deref(), Some("http://127.0.0.1:8222"));
        assert_eq!(
            ui("cockroachdb", 26257).as_deref(),
            Some("http://127.0.0.1:26258")
        );
        assert_eq!(
            ui("clickhouse", 8123).as_deref(),
            Some("http://127.0.0.1:8123/play")
        );
        assert_eq!(ui("minio", 9000).as_deref(), Some("http://127.0.0.1:9001"));
        assert_eq!(ui("postgres", 5432), None);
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

    const STACK: [&str; 7] = [
        "qdrant",
        "ollama",
        "kafka",
        "temporal",
        "centrifugo",
        "keycloak",
        "neo4j",
    ];

    #[test]
    fn stack_engines_bind_loopback_explicitly() {
        // Positive assertions: several of these default to every interface, so
        // "no 0.0.0.0 in the arguments" would pass with the setting missing.
        let want: [(&str, &[&str]); 7] = [
            ("qdrant", &["QDRANT__SERVICE__HOST=127.0.0.1"]),
            ("ollama", &["OLLAMA_HOST=127.0.0.1:19000"]),
            (
                "kafka",
                &[
                    "\nlisteners=SASL_PLAINTEXT://127.0.0.1:19000,CONTROLLER://127.0.0.1:19001",
                    "advertised.listeners=SASL_PLAINTEXT://127.0.0.1:19000,CONTROLLER://127.0.0.1:19001",
                    "controller.quorum.voters=1@127.0.0.1:19001",
                    "KAFKA_JMX_OPTS=-Dpaddock.jmx=off",
                ],
            ),
            ("temporal", &["--ip 127.0.0.1", "--ui-ip 127.0.0.1"]),
            ("centrifugo", &["CENTRIFUGO_HTTP_SERVER_ADDRESS=127.0.0.1"]),
            ("keycloak", &["--http-host=127.0.0.1"]),
            (
                "neo4j",
                &[
                    "server.default_listen_address=127.0.0.1",
                    "server.http.listen_address=127.0.0.1:19000",
                    "server.bolt.listen_address=127.0.0.1:19213",
                ],
            ),
        ];
        for (n, needles) in want {
            let d = find(n).unwrap();
            let mut all = d.start_args("/d", 19000).join(" ");
            for (k, v) in d.start_env("/d", 19000) {
                all.push_str(&format!("\n{k}={v}"));
            }
            if let Some((_, c)) = config_file(d, "/d", 19000) {
                all.push_str(&format!("\n{c}"));
            }
            for w in needles {
                assert!(all.contains(w), "{n}: {w} missing from {all}");
            }
            assert!(!all.contains("0.0.0.0"), "{n}");
            assert!(!all.contains("ORIGINS=*"), "{n}");
        }
    }

    #[test]
    fn stack_engine_credentials_are_generated_never_fixed() {
        for (n, key) in [
            ("qdrant", "QDRANT_API_KEY"),
            ("kafka", "KAFKA_SASL_PASSWORD"),
            ("centrifugo", "CENTRIFUGO_API_KEY"),
            ("neo4j", "NEO4J_PASSWORD"),
        ] {
            assert_eq!(env_vars(find(n).unwrap(), 1, None)[key], "{secret}", "{n}");
        }
        for d in STACK.iter().map(|n| find(n).unwrap()) {
            for (k, v) in d.env {
                if k.contains("PASSWORD") || k.contains("SECRET") || k.contains("API_KEY") {
                    assert!(v.starts_with("{secret"), "{k}={v}");
                }
            }
        }
        assert!(!env_vars(find("keycloak").unwrap(), 1, None)
            .values()
            .any(|v| v.contains("{secret")));
    }

    #[test]
    fn stack_downloads_are_pinned_and_host_allow_listed() {
        for n in STACK {
            let d = find(n).unwrap();
            assert!(d.optional, "{n}");
            for s in d.sources {
                match *s {
                    Source::Download { .. } => panic!("{n}: unverified download"),
                    Source::Pinned { url, arm, x86, .. } => {
                        assert!(url.contains(d.versions[0]), "{n}");
                        for (a, sha) in [arm, x86] {
                            assert_eq!(sha.len(), 64, "{n}");
                            assert!(sha.bytes().all(|b| b.is_ascii_hexdigit()), "{n}");
                            assert!(pinned_url_ok(&url.replace("{arch}", a)), "{n}");
                        }
                    }
                    Source::Brew { .. } | Source::BrewCask { .. } => {}
                }
            }
        }
        for bad in [
            "http://github.com/qdrant/qdrant/releases/download/v1/x",
            "https://github.com/evil/qdrant/releases/download/v1/x",
            "https://github.com/qdrant/qdrant/releases/download/../../../evil/x",
        ] {
            assert!(!pinned_url_ok(bad), "{bad}");
        }
    }

    #[test]
    fn stack_ports_ui_links_and_env() {
        for (n, port, aux, ui) in [
            ("qdrant", 6333, Some(6334), None),
            ("ollama", 11434, None, None),
            ("kafka", 9092, Some(9093), None),
            ("temporal", 7233, Some(8233), Some("http://127.0.0.1:8233")),
            ("centrifugo", 8800, None, Some("http://127.0.0.1:8800")),
            ("keycloak", 8180, Some(9180), Some("http://127.0.0.1:8180")),
            ("neo4j", 7474, Some(7687), Some("http://127.0.0.1:7474")),
        ] {
            let d = find(n).unwrap();
            assert_eq!((d.default_port, d.aux_port(port)), (port, aux), "{n}");
            assert_eq!(ui_url(d, port).as_deref(), ui, "{n}");
            for other in CATALOG.iter().filter(|o| o.name != n) {
                assert!(
                    !d.ports(port)
                        .iter()
                        .any(|p| other.ports(other.default_port).contains(p)),
                    "{n} and {} share a port",
                    other.name
                );
            }
        }
        assert_eq!(
            env_vars(find("neo4j").unwrap(), 7474, None)["NEO4J_URI"],
            "bolt://127.0.0.1:7687"
        );
    }
}
