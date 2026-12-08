//! The CLI↔daemon wire protocol.
//!
//! Framing is length-prefixed JSON: a 4-byte big-endian `u32` byte count
//! followed by that many bytes of a JSON-encoded [`Envelope`]. This keeps
//! the daemon and CLI decoupled — either can be rebuilt independently as
//! long as [`PROTOCOL_VERSION`](crate::PROTOCOL_VERSION) matches.
//!
//! Phase 0 defines only the control verbs (`ping`/`status`/`version`).
//! Site, PHP, and service verbs are added in later phases as new
//! [`Request`]/[`Response`] variants; unknown variants deserialize into
//! the `#[serde(other)]` fallbacks so an older peer degrades gracefully.

use serde::{Deserialize, Serialize};

/// Every message on the wire is wrapped so the peer can check protocol
/// compatibility before acting on the payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub protocol: u32,
    pub payload: T,
}

impl<T> Envelope<T> {
    pub fn new(payload: T) -> Self {
        Envelope {
            protocol: crate::PROTOCOL_VERSION,
            payload,
        }
    }
}

/// A command from the CLI to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Liveness check. Daemon replies [`Response::Pong`].
    Ping,
    /// Human-facing daemon status snapshot.
    Status,
    /// Report the daemon's build version.
    Version,
    /// Ask the daemon to shut down cleanly.
    Shutdown,

    /// List the local `.test` sites the daemon is serving.
    ListSites,
    /// Park a directory: its subdirectories each become a site.
    Park { path: String },
    /// Unpark a previously-parked directory.
    Unpark { path: String },
    /// Link a project directory under an explicit site name.
    Link { name: Option<String>, path: String },
    /// Remove a linked site by name.
    Unlink { name: String },
    /// Point an existing linked site at a different directory, keeping the name
    /// and every setting (PHP, HTTPS, runtime, Xdebug…) it already had.
    Relink { name: String, path: String },
    /// Bulk import parked dirs + named links (one save/reconcile). Links are
    /// `(name, path)` pairs.
    ImportSites {
        parked: Vec<String>,
        links: Vec<(String, String)>,
    },
    /// Bulk remove parked dirs + links (by name), one save/reconcile.
    RemoveSites {
        parked: Vec<String>,
        links: Vec<String>,
    },
    /// Switch `.test` resolution between `"resolver"` and `"hosts"`.
    SetResolution { mode: String },
    /// Set a linked site's runtime: `fpm` | `octane-swoole` |
    /// `octane-roadrunner` | `octane-frankenphp`.
    SetRuntime { site: String, runtime: String },
    /// Every supervised Octane server's current state.
    OctaneStatus,
    /// Gracefully reload one site's Octane workers (`octane:reload`) — new code
    /// in the workers, same listener on the same port.
    ReloadOctane { site: String },
    /// Restart one site's Octane server outright, clearing any give-up state.
    RestartOctane { site: String },
    /// Watch a site's PHP sources and reload its Octane workers on change.
    SetOctaneWatch { site: String, on: bool },
    /// Set the Xdebug mode for one site, or the default when `site` is `None`.
    /// `port`/`ide_key` update the shared IDE settings; any field left `None`
    /// is untouched.
    SetXdebug {
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        site: Option<String>,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        ide_key: Option<String>,
    },
    /// Toggle HTTPS for a site (Phase 4 — accepted now, enforced later).
    Secure { name: String, secure: bool },
    /// Turn the SPX flame-graph profiler on or off for a site. The site gets (or
    /// loses) its own php-fpm master with SPX loaded.
    SetProfile { site: String, on: bool },
    /// Set (or clear, when `script` is None) a site's opcache preload script,
    /// relative to its project root. A preloaded site gets its own php-fpm master
    /// with `opcache.preload` set.
    SetPreload {
        site: String,
        script: Option<String>,
    },
    /// Set (`value`) or clear a php.ini setting, for one site or all of them.
    SetPhpIni {
        site: Option<String>,
        key: String,
        value: Option<String>,
    },
    /// Set one site's override for a PHP extension: `on` loads it for this site
    /// only, `off` masks it for this site only, `inherit` clears the override.
    /// The site gets (or loses) its own php-fpm master.
    SetSitePhpExt {
        site: String,
        name: String,
        state: String,
    },
    /// Record which environment profile a site last applied (`None` clears it).
    /// Only the bookkeeping: the profile's settings go through their own verbs.
    SetEnvProfile {
        site: String,
        profile: Option<String>,
    },
    /// Turn a site's supervised Node dev server on (with a package.json script)
    /// or off (`script` = None). See `paddock dev`.
    SetDev {
        site: String,
        script: Option<String>,
    },
    /// Restart one site's dev server, clearing any give-up state.
    RestartDev { site: String },
    /// Every supervised dev server's current state.
    DevStatus,
    /// Turn Laravel Reverb on or off for a site. Turning it on writes the
    /// `REVERB_*` settings into the site's `.env`.
    SetReverb { site: String, on: bool },
    /// Restart a site's Reverb server, clearing any give-up state.
    RestartReverb { site: String },
    /// Reverb state for every linked site that has it on or could have it.
    ReverbStatus,
    /// Replace a linked site's tags (empty clears them).
    SetTags { site: String, tags: Vec<String> },
    /// Rename a tag across every site carrying it.
    RenameTag { from: String, to: String },
    /// Remove a tag from every site carrying it.
    DeleteTag { tag: String },
    /// Put a site in a project or group (`kind` = `project` | `group`); `name`
    /// `None` takes it out.
    SetOrg {
        kind: String,
        site: String,
        name: Option<String>,
    },
    /// Rename a project/group everywhere it is used.
    RenameOrg {
        kind: String,
        from: String,
        to: String,
    },
    /// Dissolve a project/group: its sites stay, unassigned.
    DeleteOrg { kind: String, name: String },
    /// Replace a site's links (production, staging, repo, notes…). Validated by the daemon.
    SetLinks {
        site: String,
        links: crate::organize::SiteLinks,
    },
    /// Extra host names per site. `action` ∈ list|add|remove|wildcard. `name`
    /// is the extra host (add/remove) or `on`/`off` (wildcard); `list` answers
    /// with [`Response::Lines`], optionally for one `site`.
    Domains {
        action: String,
        site: Option<String>,
        name: Option<String>,
    },
    /// Manage reverse proxies. `action` ∈ set|remove (list is via ListSites).
    Proxy {
        action: String,
        name: String,
        target: Option<String>,
        /// Serve the proxied host over HTTPS.
        #[serde(default)]
        secure: bool,
        /// Command to start on first visit (and stop when idle).
        #[serde(default)]
        command: Option<String>,
        /// Directory `command` runs in.
        #[serde(default)]
        cwd: Option<String>,
    },
    /// Set (or, with `adapter: None`, clear) a linked site's site type.
    SetAdapter {
        site: String,
        adapter: Option<String>,
    },
    /// Pin a PHP version for a site (or set the default when `site` is None).
    UsePhp {
        version: String,
        site: Option<String>,
    },
    /// Every supervised Jetty tunnel and its public URL.
    ShareStatus,
    /// Turn sharing on for a site with a reserved subdomain label, or off when
    /// `label` is None.
    SetShare { site: String, label: Option<String> },
    /// Reconnect one site's tunnel, clearing any give-up state.
    RestartShare { site: String },
    /// Turn sharing on (or reconfigure it) with an explicit provider. Replies
    /// `ShareOn`. Flags left `None` keep what the site already has.
    ShareOn {
        site: String,
        /// `jetty` or `cloudflare`.
        provider: String,
        /// Jetty reserved label.
        #[serde(default)]
        label: Option<String>,
        /// Cloudflare named-tunnel public hostname; absent = a quick tunnel.
        #[serde(default)]
        hostname: Option<String>,
        /// Basic-auth gate. `password: None` generates one (shown once).
        #[serde(default)]
        auth: Option<ShareAuthRequest>,
        /// Seconds until sharing switches itself off.
        #[serde(default)]
        expires_secs: Option<u64>,
    },
    /// Set (`Some`) or clear (`None`) a shared site's basic-auth gate.
    ShareAuth {
        site: String,
        auth: Option<ShareAuthRequest>,
    },
    /// Set (`Some`) or clear (`None`) a shared site's auto-off timer.
    ShareExpiry { site: String, secs: Option<u64> },
    /// Which tunnel providers are installed and configured.
    ShareProviders,
    /// Every php-fpm pool paddock supervises, with php-fpm's own live counters.
    FpmStatus,
    /// Gracefully reload every php-fpm pool (SIGUSR2). Workers are replaced
    /// without the listening socket ever closing, so no request is dropped.
    ReloadFpm,
    /// Stop every php-fpm master and let the next reconcile rebuild them. The
    /// blunt instrument for a pool that is wedged rather than merely stale.
    RestartFpm,
    /// Re-read the config from disk and reconcile backends.
    Reload,
    /// Re-read `~/.paddock/mocks` and (re)start the mock servers.
    ReloadMocks,
    /// Reconcile backends against the current config and Paddock's PHP
    /// extension state, without stopping pools that are still wanted: a pool
    /// whose extension set changed is replaced by a new one, the rest are kept.
    ReconcileBackends,
    /// Hard-reset all backends: stop + reap all php-fpm/Octane servers, rebuild.
    RepairBackends,
    /// Manage database/cache services and instances.
    /// `action` ∈ list|versions|create|start|stop|restart|delete.
    Service {
        action: String,
        /// Instance name (create/start/stop/restart/delete) or engine filter (versions).
        name: Option<String>,
        /// Engine for `create`/`versions` (postgres|mysql|mariadb|redis).
        #[serde(default)]
        engine: Option<String>,
        /// Version label for `create`.
        #[serde(default)]
        version: Option<String>,
        /// Port for `create`.
        #[serde(default)]
        port: Option<u16>,
    },
    /// Instance operations that need more than `Service` carries.
    /// `action` ∈ autostart|port|clone|import|purge|dump|load|backup|restore|upgrade|rollback.
    ServiceOp {
        action: String,
        /// The instance (for `import`, the external service's listed name).
        name: String,
        /// autostart: on|off. port: the new port. clone/import: the new name.
        /// backup: a label. restore: a backup id (default latest).
        #[serde(default)]
        arg: Option<String>,
        /// dump/load: the file (absolute; the CLI resolves it).
        #[serde(default)]
        file: Option<String>,
        /// dump/load: the database.
        #[serde(default)]
        db: Option<String>,
    },
    /// Database operation. `action` ∈ list|create|drop|backup|restore. `port`
    /// targets a specific instance (else the engine's default port); `file` is
    /// the dump path for backup/restore.
    Db {
        action: String,
        engine: String,
        name: Option<String>,
        #[serde(default)]
        port: Option<u16>,
        #[serde(default)]
        file: Option<String>,
    },
    /// Run one SQL script through the engine's own client (`psql`/`mysql`),
    /// SQL on stdin. Replies `Message` with the client's raw machine-readable
    /// stdout (CSV for Postgres, tab-separated for MySQL/MariaDB). Unless
    /// `write`, the session is opened read-only.
    DbQuery {
        engine: String,
        port: u16,
        database: String,
        sql: String,
        #[serde(default)]
        write: bool,
    },
    /// Manage the TLDs sites answer on. `action` ∈ list|add|remove.
    Tld {
        action: String,
        name: Option<String>,
    },
    /// Branch-aware databases for a linked site (Postgres).
    /// `action` ∈ attach|detach|switch|branches|drop-branch.
    /// `branch`: target for switch (defaults to the checked-out branch) or the
    /// branch to drop. `database`: base DB name for attach (defaults to the
    /// project's `.env` `DB_DATABASE`). `port`: instance port (default 5432).
    BranchDb {
        action: String,
        site: String,
        #[serde(default)]
        branch: Option<String>,
        #[serde(default)]
        database: Option<String>,
        #[serde(default)]
        port: Option<u16>,
    },

    /// Apply a project's `paddock.toml` spec: link the site and set every captured
    /// setting in one save + reconcile. `path` is the project root.
    ApplySpec {
        path: String,
        spec: crate::spec::SiteSpec,
    },
    /// Capture the current settings of the site at `path` as a `SiteSpec`
    /// (returned as a TOML `Message`), for `paddock up --save`.
    ExportSpec { path: String },

    /// Phone/device testing helper. `action` ∈ status|on|off|url. `site` opts one
    /// site into a LAN-reachable proxy URL (on/url). Replies `Message` carrying a
    /// JSON document.
    Device {
        action: String,
        #[serde(default)]
        site: Option<String>,
        /// Allow exposing an HTTPS-only / https-APP_URL site over the cleartext LAN leg.
        #[serde(default)]
        allow_insecure: bool,
    },
    /// Request capture and replay. `action` ∈ status|on|off|list|show|replay|clear.
    /// `raw` skips secret redaction in what is returned; `persist` (on) also appends
    /// redacted entries to `~/.paddock/requests/<site>.ndjson`. Replies `Message`
    /// carrying a JSON document.
    Requests {
        action: String,
        #[serde(default)]
        site: Option<String>,
        #[serde(default)]
        id: Option<u64>,
        #[serde(default)]
        limit: Option<usize>,
        #[serde(default)]
        raw: bool,
        #[serde(default)]
        persist: bool,
    },
    /// `paddock loadtest`: `action` is `start` (needs `site`; `path`, `secs`,
    /// `conc` default to `/`, 10, 8 and are capped by the daemon) or `status`.
    /// Replies `Message` carrying a JSON document.
    Loadtest {
        action: String,
        #[serde(default)]
        site: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        secs: Option<u64>,
        #[serde(default)]
        conc: Option<u64>,
        /// A real http(s) URL instead of a site (staging, production). Anything that is not a
        /// local site needs `confirm` and is held to the lower remote caps.
        #[serde(default)]
        url: Option<String>,
        /// `--i-own-this`: the caller states they may load-test a non-local target.
        #[serde(default)]
        confirm: bool,
        /// Requests per second ceiling for a remote target.
        #[serde(default)]
        rps: Option<u64>,
    },
    /// `paddock outbound`: `action` is `status`, `on` or `off` (the latter two need
    /// `site`). Replies `Message` carrying a JSON document.
    Outbound {
        action: String,
        #[serde(default)]
        site: Option<String>,
    },
    /// Queue worker / Horizon state for every site, plus scheduler state.
    WorkersStatus,
    /// `action` ∈ on|off|restart|retry|flush. `args` are job ids for `retry`
    /// (`all` or empty = every failed job), or `--queue=<name>`-style filters.
    QueueCtl {
        site: String,
        action: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// `paddock worktree auto on|off`.
    SetWorktreeAuto { site: String, on: bool },
    /// `paddock pause` / `unpause`.
    SetPaused { site: String, on: bool },
    /// Custom per-site workers. `action`: list, add, stripe, remove, on, off, restart.
    WorkerCtl {
        site: String,
        action: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        source: Option<crate::workers::WorkerSource>,
    },
    /// List a site's failed jobs.
    QueueFailed { site: String },
    /// `action` ∈ on|off|run-now.
    ScheduleCtl { site: String, action: String },
    /// A site's scheduler record plus its `schedule:list`.
    ScheduleDetail { site: String },

    /// Any op this build doesn't understand (peer is newer).
    #[serde(other)]
    Unknown,
}

/// The daemon's reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Pong,
    Version {
        version: String,
    },
    Status {
        status: DaemonStatus,
    },
    /// The local sites the daemon is serving, plus the ports/TLD in use.
    Sites {
        sites: Vec<SiteInfo>,
        http_port: u16,
        tld: String,
    },
    /// Generic acknowledgement for fire-and-forget ops, with a human message.
    Ok,
    /// Acknowledgement carrying a short status line for the CLI to print.
    Message {
        text: String,
    },
    /// Local database/cache services and their state.
    ServiceList {
        services: Vec<ServiceInfo>,
    },
    /// Available engine versions discovered from DBngin/Homebrew.
    Versions {
        versions: Vec<VersionInfo>,
    },
    /// Supervised Octane application servers and their state.
    AppServers {
        servers: Vec<AppServerInfo>,
    },
    /// The outcome of `ShareOn` / `ShareAuth`.
    ShareResult {
        message: String,
        /// A generated basic-auth password. The only time it is ever shown.
        #[serde(default)]
        password: Option<Secret>,
        #[serde(default)]
        url: Option<String>,
    },
    /// Tunnel providers and whether each is ready.
    ShareProviders {
        providers: Vec<ShareProviderInfo>,
    },
    /// Supervised tunnels (Jetty and Cloudflare).
    Shares {
        shares: Vec<ShareStatusInfo>,
    },
    /// php-fpm pools and their live counters.
    FpmPools {
        pools: Vec<FpmPoolInfo>,
    },
    /// Supervised Node dev servers and their state.
    DevServers {
        servers: Vec<DevServerInfo>,
    },
    /// Reverb state per site.
    Reverb {
        sites: Vec<ReverbInfo>,
    },
    /// A list of lines (e.g. database names) for the CLI to print.
    Lines {
        lines: Vec<String>,
    },
    /// The daemon rejected or failed the request.
    Error {
        message: String,
    },

    SiteWorkers {
        workers: Vec<crate::workers::CustomWorkerInfo>,
    },
    /// Queue workers and schedulers, one entry per site that has either.
    Workers {
        queues: Vec<crate::workers::QueueInfo>,
        schedules: Vec<crate::workers::ScheduleInfo>,
    },
    FailedJobs {
        jobs: Vec<crate::workers::FailedJob>,
    },
    ScheduleDetail {
        info: crate::workers::ScheduleInfo,
        tasks: Vec<crate::workers::ScheduleTask>,
        /// Why `schedule:list` couldn't be read, when it couldn't.
        #[serde(default)]
        list_error: Option<String>,
    },

    #[serde(other)]
    Unknown,
}

/// One shared site's tunnel, as reported to the CLI/GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareStatusInfo {
    pub site: String,
    /// The reserved subdomain label — what keeps the URL stable.
    pub label: String,
    pub running: bool,
    /// The agent's process group, so a `ps` scan can tell paddock's tunnel from one
    /// started by hand in a terminal.
    #[serde(default)]
    pub pgid: Option<u32>,
    /// The public URL, once the agent has announced one.
    #[serde(default)]
    pub url: Option<String>,
    /// Why it isn't connected, when it isn't.
    #[serde(default)]
    pub detail: Option<String>,
    pub log: String,
    /// `jetty` or `cloudflare`.
    #[serde(default)]
    pub provider: String,
    /// `reserved` (Jetty label), `quick` (URL changes on restart) or `named`.
    #[serde(default)]
    pub mode: String,
    /// `live`, `connecting`, `reconnecting` or `failed` (gave up).
    #[serde(default)]
    pub state: String,
    /// Machine-readable reason for `detail`: `cloudflared_missing`,
    /// `token_missing`, `token_invalid`, `label_not_reserved`, `jetty_missing`.
    #[serde(default)]
    pub problem: Option<String>,
    /// Cloudflare named tunnel's public hostname.
    #[serde(default)]
    pub hostname: Option<String>,
    /// Whether the proxy demands basic auth for this site.
    #[serde(default)]
    pub auth: bool,
    #[serde(default)]
    pub auth_user: Option<String>,
    /// Unix seconds at which sharing turns itself off.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// True when a restart hands out a different URL (quick tunnels).
    #[serde(default)]
    pub url_changes: bool,
}

/// A secret that never prints: `Debug` is redacted, so it is safe in any
/// `{:?}` of a request or response; it still (de)serializes as a plain string.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Basic-auth credentials for a shared site.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareAuthRequest {
    pub user: String,
    /// `None` = generate a random password and return it once.
    #[serde(default)]
    pub password: Option<Secret>,
}

/// One tunnel provider's readiness.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareProviderInfo {
    pub id: String,
    pub name: String,
    pub installed: bool,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    /// Ready to share: installed, plus a token where the mode needs one.
    pub configured: bool,
    /// Cloudflare only: a connector token is stored.
    #[serde(default)]
    pub token: bool,
    /// What to do next when it isn't ready.
    #[serde(default)]
    pub hint: Option<String>,
}

/// One php-fpm pool — the master paddock supervises, plus whatever php-fpm's own
/// status page last reported about it.
///
/// A pool is keyed by (PHP version, Xdebug mode, profiler, preload) rather than
/// by site, because that is what forces a separate master: `xdebug.mode` is read
/// once at process start and cannot be set per request. Many sites therefore
/// share one pool, and `sites` is how many are pointed at this one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FpmPoolInfo {
    /// PHP version label, e.g. `8.4`.
    pub php: String,
    /// Xdebug mode this master started with (`off`, `debug`, `profile`, …).
    pub mode: String,
    /// Whether the SPX profiler is loaded into this pool.
    #[serde(default)]
    pub profile: bool,
    /// The `opcache.preload` script this pool boots with, if any.
    #[serde(default)]
    pub preload: Option<String>,
    /// Extension overrides this pool boots with (`+name` / `-name`).
    #[serde(default)]
    pub exts: Vec<String>,
    /// Loopback port the pool listens on for FastCGI.
    pub port: u16,
    /// Master pid, when it is running.
    #[serde(default)]
    pub pid: Option<u32>,
    pub running: bool,
    /// How many sites currently route to this pool.
    #[serde(default)]
    pub sites: u32,
    /// Live counters from php-fpm's status page. `None` when the pool has not
    /// answered a scrape yet — a pool saturated to `max_children` cannot serve
    /// its own status page either, since that is handled by a worker.
    #[serde(default)]
    pub stats: Option<FpmPoolStats>,
    /// Why it isn't running, when it isn't.
    #[serde(default)]
    pub detail: Option<String>,
    /// Absolute path to the pool's error log.
    pub log: String,
    /// Absolute path to the slow-request log, where php-fpm writes a PHP
    /// backtrace for any request over the slowlog threshold.
    #[serde(default)]
    pub slowlog: Option<String>,
}

/// php-fpm's own view of a pool, as reported by `pm.status_path`.
///
/// Field names mirror php-fpm's JSON keys rather than being renamed, so what
/// paddock prints can be matched against php-fpm's documentation directly.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FpmPoolStats {
    /// Workers currently handling a request.
    #[serde(default)]
    pub active: u32,
    /// Workers forked and waiting.
    #[serde(default)]
    pub idle: u32,
    #[serde(default)]
    pub total: u32,
    /// Connections waiting for a free worker *right now*. Sustained non-zero is
    /// the signature of a saturated pool.
    #[serde(default)]
    pub listen_queue: u32,
    /// High-water mark of the above since the master started.
    #[serde(default)]
    pub max_listen_queue: u32,
    /// How many times the pool has hit `pm.max_children`. Any non-zero value
    /// means requests have queued for want of a worker.
    #[serde(default)]
    pub max_children_reached: u32,
    /// Requests that exceeded `request_slowlog_timeout` and were backtraced.
    #[serde(default)]
    pub slow_requests: u32,
    /// Requests the pool has accepted since it started.
    #[serde(default)]
    pub accepted_conn: u64,
    /// Seconds since the master started.
    #[serde(default)]
    pub uptime: u64,
}

impl FpmPoolStats {
    /// Whether the pool is out of workers: every one busy and callers queuing.
    /// This is the state that turns into a connect timeout and then a 502.
    pub fn saturated(&self, max_children: u32) -> bool {
        self.listen_queue > 0 && (self.total >= max_children || self.idle == 0)
    }
}

/// One supervised Octane application server, as reported to the CLI/GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppServerInfo {
    pub site: String,
    /// The runtime it was started for, e.g. `octane-frankenphp`.
    pub runtime: String,
    /// The loopback port the proxy forwards this site to.
    pub port: u16,
    pub running: bool,
    /// Whether saving a source file reloads its workers.
    #[serde(default)]
    pub watch: bool,
    /// How many times the daemon has reloaded it this session.
    #[serde(default)]
    pub reloads: u32,
    /// Why it isn't running, when it isn't.
    #[serde(default)]
    pub detail: Option<String>,
    /// Absolute path to its log file.
    pub log: String,
}

/// One supervised Node dev server, as reported to the CLI/GUI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevServerInfo {
    pub site: String,
    /// The package.json script being run.
    pub script: String,
    /// The package manager running it.
    pub agent: String,
    pub running: bool,
    /// The supervised process group — every process the dev server spawned
    /// shares it.
    #[serde(default)]
    pub pgid: Option<u32>,
    /// The port it announced in its own output, once it has.
    #[serde(default)]
    pub port: Option<u16>,
    /// Why it isn't running, when it isn't.
    #[serde(default)]
    pub detail: Option<String>,
    /// Absolute path to its log file.
    pub log: String,
}

/// One local site, as reported to the CLI/GUI over IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteInfo {
    pub name: String,
    pub host: String,
    pub url: String,
    pub path: String,
    pub docroot: String,
    pub source: String,
    #[serde(default)]
    pub php: Option<String>,
    #[serde(default)]
    pub secure: bool,
    /// `paddock pause`: answers 503 and runs nothing.
    #[serde(default)]
    pub paused: bool,
    /// New git worktrees of this site are linked and started automatically.
    #[serde(default)]
    pub worktree_auto: bool,
    /// True when a PHP backend is currently running for this site.
    #[serde(default)]
    pub serving: bool,
    /// For a proxy that starts a process on first visit, the command it runs.
    #[serde(default)]
    pub command: Option<String>,
    /// Runtime: `None`/`"fpm"` = php-fpm, else an Octane server.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Whether saving a source file reloads this site's Octane workers. Only
    /// meaningful when `runtime` is an Octane server.
    #[serde(default)]
    pub watch: bool,
    /// Detected project type, e.g. `"Laravel (^12)"`, `"Symfony"`, `"WordPress"`.
    #[serde(default)]
    pub framework: Option<String>,
    /// PHP version the project requires (composer.json `require.php`, e.g. `"^8.3"`).
    #[serde(default)]
    pub requires_php: Option<String>,
    /// Effective Xdebug mode, e.g. `"off"`, `"debug"`, `"debug,develop"`.
    #[serde(default)]
    pub xdebug: Option<String>,
    /// Whether Xdebug is installed for this site's PHP version at all.
    #[serde(default)]
    pub xdebug_installed: bool,
    /// Whether the SPX profiler is on for this site.
    #[serde(default)]
    pub profile: bool,
    /// Whether SPX is installed for this site's PHP version at all.
    #[serde(default)]
    pub profile_installed: bool,
    /// This site's opcache preload script (relative to the project root), if set.
    #[serde(default)]
    pub preload: Option<String>,
    /// PHP extensions switched on / off for this site alone.
    #[serde(default)]
    pub php_ext_on: Vec<String>,
    #[serde(default)]
    pub php_ext_off: Vec<String>,
    /// Pinned Node version for this site (from `.nvmrc`/`.node-version`/
    /// `package.json`), if any.
    #[serde(default)]
    pub node: Option<String>,
    /// Which file the Node pin came from (`.nvmrc`, `.node-version`, `package.json`).
    #[serde(default)]
    pub node_source: Option<String>,
    /// The package manager this site's repo calls for (`npm`/`pnpm`/`yarn`/`bun`),
    /// or `None` when it has no `package.json` at all — which is also how the GUI
    /// knows whether to offer the Node actions.
    #[serde(default)]
    pub node_agent: Option<String>,
    /// What identified the agent: a lockfile name, `packageManager`, or `assumed`.
    #[serde(default)]
    pub node_agent_source: Option<String>,
    /// The package.json script supervised as this site's dev server, if any.
    #[serde(default)]
    pub dev: Option<String>,
    /// Whether that dev server is up right now.
    #[serde(default)]
    pub dev_running: bool,
    /// The port it announced in its own output, once it has.
    #[serde(default)]
    pub dev_port: Option<u16>,
    /// Coarse project type: `php` | `node` | `static` | `unknown`.
    #[serde(default)]
    pub kind: Option<String>,
    /// The JavaScript framework, when `framework` is a PHP one.
    #[serde(default)]
    pub node_framework: Option<String>,
    /// The PHP stack on top of the framework: Filament, Inertia, Livewire, Nova.
    #[serde(default)]
    pub stack: Option<String>,
    /// User-assigned tags for grouping and filtering.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The project this site belongs to, if any.
    #[serde(default)]
    pub project: Option<String>,
    /// The group (folder) this site is filed under, if any.
    #[serde(default)]
    pub group: Option<String>,
    /// Production, staging, repo… links and notes. Empty when none are set.
    #[serde(default)]
    pub links: crate::organize::SiteLinks,
    /// Branch-aware base database, when attached (see `paddock db attach`).
    #[serde(default)]
    pub database: Option<String>,
    /// Which git branch's data is live in `database`.
    #[serde(default)]
    pub db_branch: Option<String>,
    /// The site type in use (an adapter name such as `laravel-go`), when the
    /// site runs a process of its own.
    #[serde(default)]
    pub site_type: Option<String>,
    #[serde(default)]
    pub site_type_label: Option<String>,
    /// A site type detected in the project but not enabled. Enabling is a
    /// deliberate act (`paddock adapter set <site> <type>`): adapters run the
    /// repo's own commands.
    #[serde(default)]
    pub suggested_type: Option<String>,
    #[serde(default)]
    pub suggested_label: Option<String>,
    /// Queue worker / Horizon state; `None` when the site has no artisan.
    #[serde(default)]
    pub queue: Option<crate::workers::QueueInfo>,
    /// Scheduler state; `None` when the site has no artisan.
    #[serde(default)]
    pub schedule: Option<crate::workers::ScheduleInfo>,
    /// Laravel Reverb for this site.
    #[serde(default)]
    pub reverb: ReverbState,
}

/// A site's Reverb status as `paddock sites --json` reports it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReverbState {
    pub enabled: bool,
    pub running: bool,
    /// The loopback port the server listens on, once one is allocated.
    #[serde(default)]
    pub port: Option<u16>,
}

/// One site's Reverb detail for `paddock reverb`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReverbInfo {
    pub site: String,
    pub enabled: bool,
    pub running: bool,
    #[serde(default)]
    pub port: Option<u16>,
    /// Whether the project can run Reverb at all (package installed, etc.).
    pub supported: bool,
    /// Why not, or why it isn't running.
    #[serde(default)]
    pub detail: Option<String>,
    /// `config/reverb.php` is published.
    #[serde(default)]
    pub config_published: bool,
    /// `REVERB_APP_ID/KEY/SECRET` are all set in `.env`.
    #[serde(default)]
    pub credentials: bool,
    /// The public websocket URL browsers connect to.
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub log: String,
}

/// One local database/cache service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceInfo {
    /// Instance name, or the engine name for an external default-port service.
    pub name: String,
    pub engine: String,
    pub port: u16,
    pub installed: bool,
    pub running: bool,
    /// Running, but managed by something else (DBngin, Postgres.app, brew
    /// services) rather than by our daemon — we can use it but not stop it.
    #[serde(default)]
    pub external: bool,
    /// Version label for a managed instance (empty for external services).
    #[serde(default)]
    pub version: String,
    /// Starts with the daemon. Absent from an older daemon: assume yes.
    #[serde(default = "default_true")]
    pub autostart: bool,
    /// A running service we were told to point at (`service import`), not one
    /// we supervise.
    #[serde(default)]
    pub adopted: bool,
}

fn default_true() -> bool {
    true
}

/// An installed engine version we can spin an instance from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub engine: String,
    pub version: String,
    /// Where it came from (`dbngin`, `homebrew`).
    pub source: String,
}

/// Snapshot of what the daemon is currently doing. Grows as later phases
/// add sites, PHP pools, and services; every field is defaulted so an
/// older CLI can still decode a newer daemon's status.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub version: String,
    /// Seconds since the daemon started.
    pub uptime_secs: u64,
    /// Whether the HTTP/HTTPS proxy is listening (Phase 2+).
    #[serde(default)]
    pub proxy_running: bool,
    /// Number of registered local sites (Phase 2+).
    #[serde(default)]
    pub site_count: usize,
}

/// Errors specific to speaking the protocol (framing/handshake), distinct
/// from the daemon returning a [`Response::Error`] payload.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("daemon speaks protocol v{daemon}, this client speaks v{client}; upgrade the mismatched binary")]
    VersionMismatch { client: u32, daemon: u32 },

    #[error("frame too large: {0} bytes")]
    FrameTooLarge(u32),

    #[error("connection closed mid-frame")]
    Truncated,
}

/// Hard cap on a single frame (4 MiB) so a corrupt length prefix can't make
/// us try to allocate gigabytes.
pub const MAX_FRAME: u32 = 4 * 1024 * 1024;

#[cfg(test)]
mod worker_ipc_tests {
    use super::*;
    use crate::workers::*;

    #[test]
    fn worker_requests_and_responses_round_trip() {
        let r = Request::QueueCtl {
            site: "app".into(),
            action: "retry".into(),
            args: vec!["abc".into()],
        };
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.contains("\"op\":\"queue_ctl\""), "{j}");
        assert!(matches!(
            serde_json::from_str::<Request>(&j).unwrap(),
            Request::QueueCtl { args, .. } if args == ["abc"]
        ));
        // `args` is optional on the wire.
        let r: Request =
            serde_json::from_str(r#"{"op":"queue_ctl","site":"a","action":"on"}"#).unwrap();
        assert!(matches!(r, Request::QueueCtl { args, .. } if args.is_empty()));
        for op in [
            "workers_status",
            "queue_failed",
            "schedule_ctl",
            "schedule_detail",
        ] {
            let body = match op {
                "workers_status" => format!(r#"{{"op":"{op}"}}"#),
                "schedule_ctl" => format!(r#"{{"op":"{op}","site":"a","action":"on"}}"#),
                _ => format!(r#"{{"op":"{op}","site":"a"}}"#),
            };
            assert!(!matches!(
                serde_json::from_str::<Request>(&body).unwrap(),
                Request::Unknown
            ));
        }

        let resp = Response::Workers {
            queues: vec![QueueInfo {
                site: "app".into(),
                enabled: true,
                ..Default::default()
            }],
            schedules: vec![ScheduleInfo {
                site: "app".into(),
                last: Some(RunRecord::default()),
                ..Default::default()
            }],
        };
        let back: Response = serde_json::from_str(&serde_json::to_string(&resp).unwrap()).unwrap();
        assert!(matches!(back, Response::Workers { queues, .. } if queues[0].enabled));
        let d = Response::ScheduleDetail {
            info: ScheduleInfo::default(),
            tasks: vec![],
            list_error: None,
        };
        assert!(matches!(
            serde_json::from_str::<Response>(&serde_json::to_string(&d).unwrap()).unwrap(),
            Response::ScheduleDetail { .. }
        ));
        let f = Response::FailedJobs { jobs: vec![] };
        assert!(matches!(
            serde_json::from_str::<Response>(&serde_json::to_string(&f).unwrap()).unwrap(),
            Response::FailedJobs { .. }
        ));
    }

    #[test]
    fn older_clients_ignore_the_new_site_fields() {
        // A SiteInfo without queue/schedule (an older daemon) still parses.
        let s: SiteInfo = serde_json::from_str(
            r#"{"name":"a","host":"a.test","url":"u","path":"/p","docroot":"/p","source":"link"}"#,
        )
        .unwrap();
        assert!(s.queue.is_none() && s.schedule.is_none());
    }
}
