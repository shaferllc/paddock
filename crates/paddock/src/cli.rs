//! The `paddock` command tree.
//!
//! Two families live side by side:
//! - **local** control verbs (`ping`/`status`/`version`) that round-trip to
//!   the `paddockd` daemon;
//! - the **`dply`** subtree, a colon-named mirror of the PHP `dply` CLI
//!   (`paddock dply edge:sites`, `paddock dply sites:show`, …) for full API parity.
//!
//! Global flags (`--host`, `--json`, `--config-dir`) apply to every command;
//! dply commands read them, local commands ignore the dply-specific ones.

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "paddock",
    version,
    about = "Local PHP dev environment + dply client",
    long_about = "paddock serves your .test sites locally (via the paddockd daemon) and \
                  talks to your dply deployment platform (paddock dply …)."
)]
pub struct Cli {
    /// Target a specific dply host for this invocation (else the stored default).
    #[arg(long, global = true)]
    pub host: Option<String>,

    /// Emit raw JSON instead of tables (dply commands).
    #[arg(long, global = true)]
    pub json: bool,

    /// Override $HOME for config/socket resolution (testing / sandboxes).
    #[arg(long = "config-dir", global = true)]
    pub config_dir: Option<String>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Plugins: install, approve and run extensions (they run as you; see docs/plugins.md).
    Plugin {
        #[command(subcommand)]
        cmd: PluginCmd,
    },
    /// `paddock <plugin>:<command> [args]`.
    #[command(external_subcommand)]
    External(Vec<String>),
    /// Disposable, isolated copies of a site for a coding agent.
    Box {
        /// Set by the daemon for API and MCP calls.
        #[arg(long, hide = true)]
        restricted: bool,
        /// Set by `paddock mcp --allow-boxes`: the agent session calling.
        #[arg(long, hide = true, conflicts_with = "restricted")]
        as_agent: Option<String>,
        #[command(subcommand)]
        command: BoxCmd,
    },
    /// The Podman machine and its containers, images and volumes.
    Podman {
        #[command(subcommand)]
        command: PodmanCmd,
    },
    /// Check the daemon is alive.
    Ping,
    /// Show daemon status.
    Status,
    /// Print daemon and CLI versions.
    Version,

    /// List the local `.test` sites the daemon is serving.
    Sites {
        /// With --json, leave out the per-site health check (much quicker).
        #[arg(long)]
        no_health: bool,
    },
    /// Park a directory: each subdirectory becomes a `<name>.test` site.
    Park {
        /// Directory to park (default: current directory).
        path: Option<String>,
    },
    /// Stop parking a directory.
    Unpark {
        /// Directory to unpark (default: current directory).
        path: Option<String>,
    },
    /// Apply this project's committed `paddock.toml` (or write one with --save).
    Up {
        /// Project directory (default: current directory).
        path: Option<String>,
        /// Capture the site's current settings into paddock.toml instead of applying.
        #[arg(long)]
        save: bool,
    },
    /// Link a single project as a `.test` site.
    Link {
        /// Project directory (default: current directory).
        path: Option<String>,
        /// Site name (default: the directory's name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a linked site.
    Unlink {
        /// Site name (default: current directory's name).
        name: Option<String>,
        /// Unlink every site whose project folder no longer exists. These serve
        /// a 404 with no explanation, so they are worth clearing in one go
        /// rather than one `paddock unlink` at a time.
        #[arg(long, conflicts_with = "name")]
        missing: bool,
    },
    /// Point a linked site at a different directory, keeping its settings.
    Relink {
        /// Site name.
        name: String,
        /// The project's new directory (default: current directory).
        path: Option<String>,
    },
    /// Serve a linked site over HTTPS (trust lands in Phase 4).
    Secure {
        /// Site name (default: current directory's name).
        name: Option<String>,
    },
    /// Stop serving a linked site over HTTPS.
    Unsecure {
        /// Site name (default: current directory's name).
        name: Option<String>,
    },
    /// Create a new project and serve it: one command from nothing to a working https://name.test.
    #[command(
        long_about = "Creates a project from a template (PHP, JavaScript, Python, Ruby, Elixir, Go, Rust, .NET \
        or static) with the official scaffolder where there is one, using Paddock's managed runtimes; makes the \
        database where the template wants one, links the site, starts it, turns on HTTPS and opens it. --dry-run \
        shows every command first. Missing tools are reported with their install command; nothing is installed \
        globally for you. Stops at the first step that fails: a folder Paddock created is removed if creating the \
        project failed, otherwise your files stay and --from resumes. Never overwrites a folder that has files in it."
    )]
    New {
        /// Project name: lowercase letters, numbers and hyphens (it becomes <name>.test).
        name: String,
        /// laravel | laravel-go | laravel-rust | symfony | wordpress | bedrock | php | static |
        /// node | nextjs | nuxt | sveltekit | astro | vite-react | nestjs | django | fastapi |
        /// flask | rails | phoenix | go | axum | dotnet.
        #[arg(long, default_value = "laravel")]
        stack: String,
        /// Starter kit: react | vue | livewire | none (Laravel; react and vue also for node).
        #[arg(long, default_value = "none")]
        starter: String,
        /// PHP version to pin for the site, e.g. 8.4.
        #[arg(long)]
        php: Option<String>,
        /// postgres | mysql | mariadb | sqlite | none. Default: the one running database service, else sqlite.
        #[arg(long)]
        db: Option<String>,
        /// Folder to create the project in (default: the first parked folder, else ~/Sites).
        #[arg(long)]
        dir: Option<String>,
        /// Don't turn on HTTPS.
        #[arg(long = "no-secure")]
        no_secure: bool,
        /// Don't open the browser at the end.
        #[arg(long = "no-open")]
        no_open: bool,
        /// Show the plan, defaults and missing tools without creating anything.
        #[arg(long = "dry-run")]
        dry_run: bool,
        /// Resume after a failure at this step id (see the plan), skipping what already ran.
        #[arg(long)]
        from: Option<String>,
    },
    /// Open a local site in the browser, or with `--in` in an editor, terminal,
    /// database app, git client, browser or Finder.
    Open {
        /// Site name (default: current directory's name).
        name: Option<String>,
        /// An app id (`vscode`, `iterm`, `tableplus`...) or a category
        /// (`editor`, `terminal`, `db`, `git`, `browser`, `files`).
        #[arg(long = "in", value_name = "APP")]
        in_app: Option<String>,
        /// Open this folder instead of a site's.
        #[arg(long, conflicts_with = "name")]
        dir: Option<std::path::PathBuf>,
        /// List the installed apps (for the site, if one is named) and the defaults.
        #[arg(long, conflicts_with = "in_app")]
        list: bool,
        /// Make an app the default for its category.
        #[arg(long, value_name = "APP", conflicts_with_all = ["in_app", "list"])]
        set_default: Option<String>,
    },
    /// Proxy a `.test` host to another local service (Docker, Vite, a port…).
    Proxy {
        /// Host name, e.g. `blog` or `blog.test`.
        name: String,
        /// A port (`3000`) or URL (`http://localhost:3000`, scheme optional).
        target: String,
        /// Serve the host over HTTPS.
        #[arg(long)]
        secure: bool,
        /// Start this command on the first visit (run from the current
        /// directory) and stop it after it has been idle for a while. `{port}`
        /// is replaced by the target's port; `PORT` is exported too.
        #[arg(long)]
        command: Option<String>,
    },
    /// Remove a reverse proxy.
    Unproxy {
        /// Host name.
        name: String,
    },
    /// List reverse proxies.
    Proxies,
    /// List site types (Rust, Go, Python, Ruby, Bun, and your own).
    Adapters,
    /// Choose a linked site's site type, or clear it.
    Adapter {
        #[command(subcommand)]
        cmd: AdapterCmd,
    },
    /// The Rust toolchain and Rust framework helpers (Laravel Rust, Ruskit, Renox).
    Rust {
        #[command(subcommand)]
        cmd: RustCmd,
    },
    /// The Go toolchain helpers (Laravel Go, Goravel).
    Go {
        #[command(subcommand)]
        cmd: GoCmd,
    },
    /// Goravel helpers.
    Goravel {
        #[command(subcommand)]
        cmd: GoravelCmd,
    },
    /// The official Laravel Go/Rust CLI: install it, create apps, run their console.
    Laravel {
        #[command(subcommand)]
        cmd: LaravelCmd,
    },
    /// List installed PHP versions, or manage them (install/uninstall/repair).
    Php {
        #[command(subcommand)]
        cmd: Option<PhpCmd>,
    },
    /// Pin a PHP version for a site (or set the default with no site).
    Use {
        /// PHP version, e.g. 8.3.
        version: String,
        /// Site name (default: current directory's name; omit entirely for the global default).
        name: Option<String>,
        /// Set the global default instead of a specific site.
        #[arg(long)]
        default: bool,
    },
    /// Show a local site's request log.
    Logs {
        /// Site name (default: current directory's name).
        name: Option<String>,
        /// Number of trailing lines to show.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
        /// Follow the log (like `tail -f`).
        #[arg(short, long)]
        follow: bool,
    },
    /// Tinker: with no subcommand, a Laravel Tinker REPL for a site on its pinned
    /// PHP; `run`, `complete`, `drivers`, `history`, `snippet`, `trust` drive the
    /// Paddock Tinker engine (docs/tinker-protocol.md).
    #[command(args_conflicts_with_subcommands = true)]
    Tinker {
        /// Site name (default: the current directory).
        site: Option<String>,
        /// Open Web Tinker in the browser instead (needs the daemon running).
        #[arg(long)]
        web: bool,
        #[command(subcommand)]
        cmd: Option<TinkerCmd>,
    },
    /// Start the paddockd daemon.
    Start,
    /// Stop the paddockd daemon.
    Stop,
    /// Reload config + reconcile backends without restarting the daemon.
    Reload,
    /// Reload the config from disk and restart backends.
    Restart,
    /// Hard-reset all backends (stop + reap php-fpm/Octane, rebuild) — the fix
    /// when the machine gets into a churned/wedged state.
    Repair,
    /// Show config, socket, and data paths.
    Paths,
    /// Check the local environment and report problems (`--json` for a report).
    /// With a site: why that site won't start, with fixes.
    Doctor {
        site: Option<String>,
        /// Apply the safe fixes (reload the daemon, start stopped services); nothing is installed or removed.
        #[arg(long)]
        fix: bool,
    },
    /// Write a redacted text report to attach to a bug: no .env values, tokens or site names.
    BugReport {
        /// Where to write it (default: ~/.paddock/reports/).
        #[arg(long)]
        file: Option<std::path::PathBuf>,
    },
    /// Free disk space: old automatic backups and oversized logs. Only lists them unless --apply.
    Cleanup {
        #[arg(long)]
        apply: bool,
        /// Keep backups newer than this many days.
        #[arg(long, default_value_t = 30)]
        older_than: u32,
    },
    /// One-click project commands: clone, set up, start, stop, update, reset.
    Repo {
        #[command(subcommand)]
        cmd: RepoCmd,
    },
    /// Serve canned third-party APIs locally at `<name>.mock.test` (Stripe, etc.).
    Mock {
        #[command(subcommand)]
        cmd: MockCmd,
    },
    /// Security check of one project: committed .env, debug mode in production,
    /// blank APP_KEY, secrets in the web root (`--json` for a report).
    Audit {
        /// Site name or project directory (default: the current directory).
        site: Option<String>,
    },
    /// Cache browser for the local Redis/Valkey instances: keys, TTLs, hit rate.
    Redis {
        #[command(subcommand)]
        cmd: RedisCmd,
    },
    /// Local MinIO (S3): create and list buckets. Browse them at /storage.
    Minio {
        #[command(subcommand)]
        cmd: MinioCmd,
    },
    /// Named per-site environment profiles (fast, debug, profile, or your own):
    /// one command sets Xdebug, the profiler, preload and PHP together.
    Env {
        #[command(subcommand)]
        cmd: Option<EnvCmd>,
    },
    /// What the daemon has been doing: starts, crashes, backend and php-fpm
    /// restarts, service up/down, slow reconciles — plus an uptime summary.
    History {
        /// How far back to list, e.g. 90m, 24h, 7d (default 24h).
        #[arg(long)]
        since: Option<String>,
        /// Only events for this site.
        #[arg(long)]
        site: Option<String>,
    },
    /// Compare each site's environment with what its project declares: PHP and
    /// extensions, Node, Go, Rust, database service, .env, vendor.
    Health {
        /// Only this site (default: every site).
        site: Option<String>,
        /// Run the safe auto-fixable remedies (switch PHP, install an extension,
        /// start a declared service); print the rest.
        #[arg(long)]
        fix: bool,
    },
    /// Diff a local site against the dply site it deploys to: PHP, extensions,
    /// env key names, branch, and document root. Never reads env values.
    #[cfg(feature = "dply")]
    Parity {
        /// Linked site name (default: the site linked to the current directory).
        site: Option<String>,
        /// dply site to compare against, when it's named differently.
        #[arg(long)]
        remote: Option<String>,
    },
    /// One-time privileged setup: trust the CA, route .test, claim :80/:443.
    Setup {
        /// Don't claim :80/:443 (sites stay on :8080/:8443).
        #[arg(long)]
        no_ports: bool,
        /// Install for this user. Needed when setup itself runs as root (the GUI's
        /// authorization prompt), where neither USER nor SUDO_USER names a human.
        #[arg(long, value_name = "NAME")]
        as_user: Option<String>,
    },
    /// Set a linked site's PHP runtime (fpm or an already-installed Octane
    /// server): `paddock runtime <site> <runtime>`. Or manage the language
    /// runtimes Paddock installs itself (Go, Rust, Ruby, Node, Python, Bun, Deno,
    /// Java, .NET, Elixir): `paddock runtime list|install|use|default|remove|which`.
    #[command(args_conflicts_with_subcommands = true)]
    Runtime {
        #[command(subcommand)]
        cmd: Option<RuntimeCmd>,
        /// Linked site name.
        #[arg(requires = "runtime")]
        site: Option<String>,
        /// fpm | octane-swoole | octane-roadrunner | octane-frankenphp.
        runtime: Option<String>,
    },
    /// Webhook inbox: capture Stripe/GitHub/... webhooks locally, inspect and
    /// replay them (viewer at http://127.0.0.1:9912/webhooks).
    Webhooks {
        #[command(subcommand)]
        cmd: Option<WebhooksCmd>,
    },
    /// Receive OpenTelemetry traces and Sentry SDK events locally (viewer at
    /// http://127.0.0.1:9912/traces).
    Traces {
        #[command(subcommand)]
        cmd: TracesCmd,
    },
    /// Give a site a permanent public URL through a Jetty tunnel.
    Share {
        #[command(subcommand)]
        command: Option<ShareCmd>,
    },
    /// Run an MCP server for AI assistants, or wire it into their configs.
    Mcp {
        #[command(subcommand)]
        command: Option<McpCmd>,
        /// Also expose the Tinker tools (they execute PHP in your sites; off unless you ask).
        #[arg(long)]
        allow_tinker: bool,
        /// Also expose the tools that change local state (send test webhooks, add mocks, set flags, run load tests/audits, create snapshots, triage exceptions). Off unless you ask.
        #[arg(long)]
        allow_actions: bool,
        /// Also expose the management tools that change this machine (link/unlink sites, PHP and runtimes, services and databases). Off unless you ask.
        #[arg(long)]
        allow_manage: bool,
        /// Serve ONLY the box tools: the assistant makes and uses its own isolated boxes.
        #[arg(long, conflicts_with_all = ["allow_tinker", "allow_actions", "allow_manage"])]
        allow_boxes: bool,
        /// A saved Tinker connection id the assistant may name (repeatable; needs --allow-tinker).
        #[arg(long = "tinker-conn")]
        tinker_conn: Vec<String>,
    },
    /// The management API (`/api/v1`) and its dashboard: print or rotate the token.
    Api {
        #[command(subcommand)]
        command: ApiCmd,
    },
    /// Per-site backups: database + .env snapshots you can list, restore and prune.
    Snapshot {
        #[command(subcommand)]
        command: SnapshotCmd,
    },
    /// Starter templates saved from a site (for `paddock new --template`).
    Template {
        #[command(subcommand)]
        command: TemplateCmd,
    },
    /// Write a portable, secret-free `paddock-setup.toml` of this machine's setup.
    Export {
        /// Write to this file (default: stdout). A `.json` name writes JSON.
        #[arg(long)]
        out: Option<String>,
        /// Include proxy/adapter start commands (best-effort secret redaction).
        /// Default: commands are omitted.
        #[arg(long)]
        include_commands: bool,
    },
    /// Recreate a setup from `paddock export` (dry run unless --apply).
    #[command(name = "import-setup")]
    ImportSetup {
        file: String,
        /// Actually apply the plan (default: only print it).
        #[arg(long)]
        apply: bool,
        /// Print the plan and change nothing (the default; accepted for clarity).
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
    },
    /// Serve each git worktree of a site on its own `<branch>.<site>.test`.
    Worktree {
        #[command(subcommand)]
        command: WorktreeCmd,
    },
    /// php-fpm pools: how loaded they are, and reloading or restarting them.
    Fpm {
        #[command(subcommand)]
        command: Option<FpmCmd>,
    },
    /// Laravel Octane sites: install one, see what's running, reload the workers
    /// holding your application in memory, and control the file watching that
    /// reloads them for you. `paddock octane` with no subcommand lists them.
    Octane {
        #[command(subcommand)]
        command: Option<OctaneCmd>,
    },
    /// Laravel queue workers and Horizon, supervised per site with the site's own
    /// PHP: `on`/`off`, `restart`, `status`, and the failed-jobs table
    /// (`failed`/`retry`/`flush`). `paddock queue` alone shows every site.
    Queue {
        #[command(subcommand)]
        command: Option<QueueCmd>,
    },
    /// Pause a site: it answers "paused" and its workers, dev server and tunnel
    /// stop. Settings are kept.
    Pause {
        /// Site name (default: current directory's name).
        name: Option<String>,
    },
    /// Undo `paddock pause`.
    Unpause {
        /// Site name (default: current directory's name).
        name: Option<String>,
    },
    /// Send a site's browser console and JavaScript errors to the debug stream
    /// (local requests only). Off by default, per site.
    #[command(name = "browser-logs")]
    BrowserLogs {
        #[command(subcommand)]
        command: DebugbarCmd,
    },
    /// Custom supervised workers per site (any long-running command), from
    /// `[workers]` in `paddock.toml` or added here, plus a Stripe webhook listener.
    Worker {
        #[command(subcommand)]
        command: WorkerCmd,
    },
    /// The Laravel scheduler per site: the daemon runs `schedule:run` every
    /// minute, on the minute. `on`/`off`/`status`/`run-now`.
    Schedule {
        #[command(subcommand)]
        command: Option<ScheduleCmd>,
    },
    /// SPX flame-graph profiler per site. `paddock profile` with no subcommand shows
    /// each site's status; `on`/`off` toggle it; `open` launches the flame graphs.
    Profile {
        #[command(subcommand)]
        command: Option<ProfileCmd>,
    },
    /// Opcache preload per site — compile a site's (typically vendor) code into
    /// shared memory once at php-fpm start, so the first request is warm. `paddock
    /// preload` shows status; `generate` scaffolds a script; `on`/`off` toggle it.
    Preload {
        #[command(subcommand)]
        command: Option<PreloadCmd>,
    },
    /// Print the snippet that puts Paddock's terminal shims (`php`, `composer`,
    /// `node`, `npm`...) first on PATH, so each site's own PHP and Node versions
    /// apply in your shell. Prints only, unless you pass `--install`.
    #[command(name = "shell-init")]
    ShellInit {
        /// bash, zsh, fish or powershell (default: detected from $SHELL).
        shell: Option<String>,
        /// Append an idempotent, marked block to your shell's rc file and
        /// create the shims. Prints exactly what it will change first.
        #[arg(long, conflicts_with = "uninstall")]
        install: bool,
        /// Remove that block again.
        #[arg(long)]
        uninstall: bool,
        /// With --install/--uninstall: show the change, write nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show which binary and version a terminal shim would run in this
    /// directory, and why: `paddock which php`, `paddock which node --json`.
    Which {
        /// php, php-config, phpize, composer, laravel, node, npm, npx, pnpm or yarn.
        tool: String,
    },
    /// Manage the terminal shims in `~/.paddock/bin` (`paddock shims` lists them).
    Shims {
        #[command(subcommand)]
        command: Option<ShimsCmd>,
    },
    /// Per-project Node version, via fnm/nvm. `paddock node` shows each site's pinned
    /// version; `use` writes its `.nvmrc`; `install` installs a version; `deps`
    /// and `run` fan a package-manager command out across every site.
    Node {
        #[command(subcommand)]
        command: Option<NodeCmd>,
    },
    /// Free-form tags on linked sites, for grouping a large fleet by whatever
    /// detection can't see — client, status, ownership. `paddock tags` lists them.
    Tags {
        #[command(subcommand)]
        command: Option<TagsCmd>,
    },
    /// Projects: one per site (a client or product) that contains sites.
    /// `paddock project` lists them. A project exists while a site is in it.
    Project {
        #[command(subcommand)]
        command: Option<OrgCmd>,
    },
    /// Groups: a folder a site can be filed under, inside a project or on its
    /// own. `paddock group` lists them. Independent of projects.
    Group {
        #[command(subcommand)]
        command: Option<OrgCmd>,
    },
    /// Where a site lives beyond this Mac: production, staging, repo, CI,
    /// monitoring, hosting, a health URL, owner and notes. `paddock links` lists them.
    Links {
        #[command(subcommand)]
        command: Option<LinksCmd>,
    },
    /// Extra domains for a site: aliases (`shop`, `shop.test`, `*.shop`) and
    /// wildcard subdomains. `paddock domains` lists them.
    Domains {
        #[command(subcommand)]
        command: Option<DomainsCmd>,
    },
    /// Supervised Node dev servers per site (`npm run dev` and friends). The
    /// daemon runs the script, restarts it if it dies, and reports where it's
    /// listening — so it outlives the terminal you started it from. `paddock dev`
    /// with no subcommand lists them.
    Dev {
        #[command(subcommand)]
        command: Option<DevCmd>,
    },
    /// Laravel Reverb (websockets) per site. The daemon supervises
    /// `reverb:start` on the site's PHP, routes `/app` and `/apps` to it, and
    /// writes the REVERB_* settings to `.env`. With no subcommand: status.
    Reverb {
        #[command(subcommand)]
        command: Option<ReverbCmd>,
    },
    /// Test on a phone: LAN URL, QR code, and the CA certificate. Off by default.
    /// `paddock device [site]` shows status; `on [site]` starts the LAN helper (auto-off
    /// after 15 minutes); `off` stops it; `url <site>` prints a site's LAN URL.
    #[command(args_conflicts_with_subcommands = true)]
    Device {
        #[command(subcommand)]
        command: Option<DeviceCmd>,
        /// Site to show (default: the current directory's).
        site: Option<String>,
    },
    /// Local feature flags per site and git branch, injected into the site's PHP
    /// requests as `PADDOCK_FLAG_<NAME>` (stored in ~/.paddock, never in the project's .env).
    Flags {
        #[command(subcommand)]
        command: FlagsCmd,
    },
    /// A small opt-in toolbar the proxy adds to a site's HTML pages: request time,
    /// status, queries (N+1, DB time) and exceptions, with links into the viewers.
    Debugbar {
        #[command(subcommand)]
        command: DebugbarCmd,
    },
    /// The Paddock error page the proxy shows for a failed page load with no body of its own
    /// (on by default; opt a site out here, or everything with PADDOCK_ERRORPAGE=0).
    Errorpage {
        #[command(subcommand)]
        command: ErrorpageCmd,
    },
    /// Capture, inspect and replay a site's proxied requests (off until enabled
    /// per site; secrets redacted unless `--raw`).
    Requests {
        #[command(subcommand)]
        command: RequestsCmd,
    },
    /// Load-test a local site through the proxy (capped at 60 s and 64 connections), or a real
    /// staging/production site with `--url` and `--i-own-this` (capped at 30 s, 16 connections, 100 req/s).
    Loadtest {
        /// A site from `paddock sites` (omit when using --url).
        site: Option<String>,
        /// Path (and query) to request.
        #[arg(default_value = "/")]
        path: String,
        /// Test a real http(s) site instead, e.g. https://staging.example.com/health. No credentials in the URL.
        #[arg(long)]
        url: Option<String>,
        /// Required for a non-local --url: you own this site or have permission to load-test it.
        #[arg(long)]
        i_own_this: bool,
        /// Requests per second ceiling for a --url run (default 20, max 100).
        #[arg(long)]
        rps: Option<u64>,
        /// Seconds to run, 1-60.
        #[arg(long, default_value_t = 10)]
        duration: u64,
        /// Parallel connections, 1-64.
        #[arg(long, default_value_t = 8)]
        concurrency: u64,
    },
    /// Page-speed audit of a local site, or of a real staging/production site: `--env staging|production`
    /// audits the site's link from `paddock links`, `--url` a typed one. Real sites need `--i-own-this`;
    /// they get at most 4 runs a minute, about 40 requests each, public addresses only.
    Lighthouse {
        /// A site from `paddock sites`.
        site: Option<String>,
        /// Path (and query) to audit; a real site's query string is never stored.
        #[arg(default_value = "/")]
        path: String,
        /// staging | production (the site's link), or the environment name to label a --url run with.
        #[arg(long)]
        env: Option<String>,
        /// Audit this http(s) URL instead of the site's link. No credentials in the URL; needs --env.
        #[arg(long)]
        url: Option<String>,
        /// Required for a real site: you own it or have permission to test it.
        #[arg(long)]
        i_own_this: bool,
        /// Run the real Lighthouse (headless Chrome, up to 90 s) instead of the light audit.
        #[arg(long)]
        full: bool,
    },
    /// Let a staging or production app send events here, through a tunnel you run yourself.
    Ingest {
        #[command(subcommand)]
        command: IngestCmd,
    },
    /// See what your local apps send to third parties (Stripe, Mailgun, ...).
    Outbound {
        #[command(subcommand)]
        cmd: OutboundCmd,
    },
    /// Query diagnostics from the daemon's recent query events.
    Queries {
        #[command(subcommand)]
        command: QueriesCmd,
    },
    /// Step-debug PHP in the browser (http://127.0.0.1:9912/debugger): the daemon
    /// listens for Xdebug on loopback while `on`. PHP only.
    Debug {
        #[command(subcommand)]
        cmd: DebugCmd,
    },
    /// Control Xdebug per site: step debugging, profiling, tracing.
    Xdebug {
        #[command(subcommand)]
        command: Option<XdebugCmd>,
    },
    /// Choose how .test resolves: `hosts` (Private-Relay-safe) or `resolver`.
    Resolution {
        /// `hosts`, `resolver`, or omit to show the current mode.
        mode: Option<String>,
    },
    /// Take over ports 80/443 from Valet/Apache so paddock serves .test (sudo).
    Takeover,
    /// Reverse `takeover`: restore Valet and give back ports 80/443 (sudo).
    Untakeover,
    /// Undo `paddock setup`.
    Unsetup,
    /// Move a pre-rename (`dpl`) install onto Paddock: ~/.dpl -> ~/.paddock.
    /// Reports old services; `paddock setup` replaces them.
    Migrate,
    /// Trust the local HTTPS CA in the system keychain (needs sudo).
    Trust,
    /// Remove the local CA from the system keychain (needs sudo).
    Untrust,

    /// List database/cache services and instances (`--json` adds the
    /// Laravel `.env` variables for each), or `create-db <service> <name>`.
    Services {
        #[command(subcommand)]
        cmd: Option<ServicesCmd>,
    },
    /// Run wp-cli for a WordPress site with the site's own PHP, in the right
    /// directory: `paddock wp blog -- plugin list`. `paddock wp import <site>
    /// <dump.sql|.sql.gz|url> [--from <old URL>]` loads a dump and rewrites its
    /// URLs (serialized data included) to this site's.
    Wp {
        /// `<site> [--] <wp-cli args...>` or `import <site> <dump> [--from URL]`.
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<String>,
    },
    /// Detect a site's ORM / data tool and print the command (and env) that opens it on the
    /// site's Paddock database: Prisma, Drizzle, Django, Rails, Laravel, Diesel/SeaORM/sqlx,
    /// Go (migrate/sqlc/ent/gorm), Phoenix/Ecto.
    ///
    /// Prints by default. --run starts the tool in the site directory (only Prisma, Drizzle,
    /// Django dbshell, Rails dbconsole and Laravel `artisan db`; migrations only ever print).
    Studio {
        /// Site name (default: the current directory).
        site: Option<String>,
        /// Which detected tool, when the project has several (e.g. prisma, rails, sqlx).
        #[arg(long)]
        tool: Option<String>,
        /// Run the command instead of printing it.
        #[arg(long)]
        run: bool,
    },
    /// Point a site's .env at the running services and the mail catcher.
    ///
    /// Shows a diff (secrets masked) and changes nothing unless you pass
    /// --apply, which backs .env up to .env.paddock.bak first.
    Wire {
        /// Site name.
        site: String,
        /// mail | s3 | redis | cache | search | database | wordpress | all (default), or the
        /// name of a `[[services.custom]]` service. `all` leaves out `cache`.
        #[arg(default_value = "all")]
        target: String,
        /// Show what would change and write nothing (the default).
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        /// Write the changes (after backing up .env).
        #[arg(long)]
        apply: bool,
        /// WordPress: take Paddock's block out of wp-config.php and delete its
        /// mu-plugin (the original lines come back).
        #[arg(long, conflicts_with = "apply")]
        remove: bool,
    },
    /// Print shell completions, e.g. `paddock completions zsh > ~/.zfunc/_paddock`.
    Completions { shell: clap_complete::Shell },
    /// Print the changelog (embedded, works offline).
    Changelog {
        /// Only versions newer than this one (Unreleased is always shown).
        #[arg(long)]
        since: Option<String>,
    },
    /// Check for a newer release, or choose the update channel. Never downloads
    /// or installs anything.
    Update {
        #[command(subcommand)]
        cmd: Option<UpdateCmd>,
    },
    /// Manage services and multi-version instances.
    Service {
        /// list | versions | install | create | start | stop | restart | delete | info, or the
        /// per-instance tools: connection | open | autostart | port | clone | import | purge |
        /// dump | load | backup | backups | restore | upgrade <name> <version> | rollback; for Ollama: models | pull <name> <model>.
        action: String,
        /// Instance name; engine (versions); or engine[@version] (install).
        name: Option<String>,
        /// Second argument: on|off (autostart), a port, a new name (clone/import),
        /// a label (backup) or a backup id (restore).
        arg: Option<String>,
        /// Engine for create/versions (see `paddock service versions`): postgres, mysql, mariadb, mongodb, valkey, redis, meilisearch, typesense, rustfs, opensearch, memcached, clickhouse, cockroachdb, surrealdb, elasticsearch, rabbitmq, nats, keydb, influxdb, qdrant, ollama, kafka, temporal, centrifugo, keycloak, neo4j.
        #[arg(long)]
        engine: Option<String>,
        /// Version for create (default: newest installed). See `service versions`.
        #[arg(long)]
        version: Option<String>,
        /// Port for create (default: first free above the engine default).
        #[arg(long)]
        port: Option<u16>,
        /// Database for dump/load, or the one `open`/`connection` should point at.
        #[arg(long)]
        db: Option<String>,
        /// Dump file for dump (out) / load (in: .sql, .sql.gz or a Postgres custom-format .dump).
        #[arg(long)]
        file: Option<String>,
        /// App for `open` (`paddock open --list`; default: your default, else the first installed that fits).
        #[arg(long = "with")]
        with_app: Option<String>,
        /// Skip the confirmation before `pull` downloads a model.
        #[arg(long)]
        yes: bool,
    },
    /// Manage databases on a running service/instance.
    Db {
        /// list|create|drop|backup|restore <db>, `shell [db]` (psql or mysql on it), pgvector `vector|vector-status <db>`, or the branch-aware family:
        /// attach|detach|switch|branches|drop-branch|prune <site> [branch], or the
        /// testing/sharing family: `test <site> [create|refresh|drop|list|env]`,
        /// `share <owner> --with <site>`, `unshare <site>`, `shares`,
        /// `export <site> [--no-data] [--redact]`, `import <bundle> --site <site>`, or the
        /// read-only browser: `browse <service> <database> tables | describe
        /// <table> | rows <table> [--limit N] | query "<sql>" [--write] [--json]`.
        action: String,
        /// Database name (create/drop/backup/restore) or site name (branch family).
        name: Option<String>,
        /// Branch for `switch` (default: the checked-out branch) / `drop-branch`.
        branch: Option<String>,
        /// Engine: mysql or postgres.
        #[arg(long, default_value = "postgres")]
        engine: String,
        /// Target a specific instance port (default: the engine's default port).
        #[arg(long)]
        port: Option<u16>,
        /// Dump file for backup (out, default ~/.paddock/backups) / restore (in).
        #[arg(long)]
        file: Option<String>,
        /// Base database for `attach` (default: the project's .env DB_DATABASE).
        #[arg(long)]
        database: Option<String>,
        /// `browse` only: the verb and its argument (tables | describe T | rows T | query SQL).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
        /// `browse rows`: max rows (default 50, max 10000).
        #[arg(long)]
        limit: Option<usize>,
        /// `browse query`: allow statements that change data or schema.
        #[arg(long)]
        write: bool,
        /// `test`: parallel worker number (digits); defaults to $TEST_TOKEN, else the plain `_test` database.
        #[arg(long)]
        token: Option<String>,
        /// `test`: create/refresh/drop `_test_1` .. `_test_N` at once.
        #[arg(long)]
        workers: Option<u32>,
        /// `test`: copy the data too (default: schema only).
        #[arg(long)]
        data: bool,
        /// `share`: the site that should use the owner's database.
        #[arg(long = "with")]
        with_site: Option<String>,
        /// `import`: the site whose database is replaced.
        #[arg(long)]
        site: Option<String>,
        /// `export`: schema only.
        #[arg(long = "no-data")]
        no_data: bool,
        /// `export`: scrub password/token/secret/api_key columns and fake emails.
        #[arg(long)]
        redact: bool,
        /// `import`: skip the typed confirmation.
        #[arg(long)]
        yes: bool,
        /// `import`: skip the dump scanner (only for bundles from someone you trust).
        #[arg(long)]
        trust: bool,
    },
    /// Inspect captured local mail.
    Mail {
        #[command(subcommand)]
        command: Option<MailCmd>,
    },
    /// Inspect and test the local SMS catcher.
    Sms {
        #[command(subcommand)]
        command: Option<SmsCmd>,
    },
    /// Manage the background daemon service (autostart on login).
    Daemon {
        /// One of: install, uninstall, start, stop, restart, status.
        action: String,
    },
    /// Durable Workflow sites: status, queue worker plan, .env plan, Waterline,
    /// and the standalone server. `paddock workflow` alone shows status.
    Workflow {
        #[command(subcommand)]
        cmd: Option<WorkflowCmd>,
    },
    /// Import sites from an existing Laravel Valet install.
    Valet {
        #[command(subcommand)]
        cmd: ValetCmd,
    },
    /// Import sites from another local dev tool (dry run unless --apply).
    Import {
        /// herd | valet | laragon | xampp | lerd | flock | sail (a docker
        /// compose project; --path is the project folder)
        tool: String,
        /// Actually link the sites (default: only print what would happen).
        #[arg(long)]
        apply: bool,
        /// Install/config directory of the other tool, if not in the usual place.
        #[arg(long)]
        path: Option<String>,
        /// sail: the Paddock database service to load the data into.
        #[arg(long)]
        into: Option<String>,
        /// sail: the token printed by a refused or --json run.
        #[arg(long)]
        approve: Option<String>,
        /// sail: point the project's .env at Paddock (a backup is kept).
        #[arg(long)]
        write_env: bool,
        /// Also adopt the other tool's TLD as paddock's primary domain (with --apply).
        #[arg(long)]
        match_tld: bool,
    },
    /// Manage the TLDs your sites answer on (default: test).
    Tld {
        /// One of: list, add, remove, primary.
        #[arg(default_value = "list")]
        action: String,
        /// TLD name, e.g. `localhost` (for add/remove/primary).
        name: Option<String>,
    },

    /// Log in to dply via the device-authorization flow.
    #[cfg(feature = "dply")]
    Login(LoginArgs),
    /// Forget the stored token for the active host.
    #[cfg(feature = "dply")]
    Logout,
    /// Show the active host and cached profile.
    #[cfg(feature = "dply")]
    Whoami,

    /// dply platform commands (full parity with the dply CLI).
    #[cfg(feature = "dply")]
    #[command(subcommand)]
    Dply(DplyCommand),

    /// Keel Cloud commands (sites, deploys, secrets, domains).
    #[command(subcommand)]
    Keel(KeelCommand),

    /// Deploy a site to dply or dply Edge. `run` is a dry run until you pass --confirm.
    #[cfg(feature = "dply")]
    #[command(subcommand)]
    Deploy(DeployCmd),
}

/// `paddock deploy <cmd>`: where a site deploys, whether it is ready, and the deploy itself.
///
/// Targets live in the project's `paddock.toml` under `[[deploy.targets]]` and hold no
/// credentials. Sign in with `paddock dply login`; the token stays in dply's own 0600 store.
#[cfg(feature = "dply")]
#[derive(Subcommand, Debug)]
pub enum DeployCmd {
    /// List a site's deploy targets and whether you're signed in to each.
    Targets {
        /// Linked site (default: the site linked to the current directory).
        #[arg(long)]
        site: Option<String>,
    },
    /// Add a deploy target to the site's paddock.toml.
    Add {
        /// A short name for the target, e.g. `production`.
        name: String,
        #[arg(long)]
        site: Option<String>,
        /// `dply` (servers/sites) or `dply-edge`.
        #[arg(long)]
        provider: String,
        /// The platform's id or slug for the remote site.
        #[arg(long)]
        remote: String,
        /// Branch this target deploys (checked against your checkout).
        #[arg(long)]
        branch: Option<String>,
        /// Platform origin for self-hosted dply (https only).
        #[arg(long = "target-host", value_name = "URL")]
        target_host: Option<String>,
    },
    /// Remove a deploy target.
    Remove {
        name: String,
        #[arg(long)]
        site: Option<String>,
    },
    /// Show one target (offline): its settings, what the provider can do, and git state.
    Show {
        /// Target name (optional when the site has one).
        name: Option<String>,
        #[arg(long)]
        site: Option<String>,
    },
    /// Check that a deploy would go through: git, branch, PHP, env key names, platform lint.
    Preflight {
        #[arg(long)]
        site: Option<String>,
        /// Target name (optional when the site has one).
        #[arg(long)]
        to: Option<String>,
        /// Also run the project's `[deploy] pre` command. It is a command from a file, so it only runs when asked.
        #[arg(long)]
        run_pre: bool,
    },
    /// Show what a deploy would do (a dry run). Add --confirm to deploy.
    Run {
        #[arg(long)]
        site: Option<String>,
        #[arg(long)]
        to: Option<String>,
        /// Actually deploy. At a terminal you are also asked to type the target's name.
        #[arg(long)]
        confirm: bool,
        /// After starting, poll the platform up to SECONDS (default 300) for the result.
        #[arg(long, value_name = "SECONDS", num_args = 0..=1, default_missing_value = "300")]
        wait: Option<u64>,
        /// Also run the project's `[deploy] pre` command as part of preflight.
        #[arg(long)]
        run_pre: bool,
    },
    /// Past deploys made from this machine (never contains secrets).
    History {
        #[arg(long)]
        site: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Ask the platform for a deployment's state (the latest, or --id).
    Status {
        #[arg(long)]
        site: Option<String>,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        id: Option<String>,
    },
}

/// `paddock keel <cmd>` — Keel Cloud, the hosted platform for Keel apps.
#[derive(clap::Subcommand)]
pub enum KeelCommand {
    /// Store a Keel Cloud token (minted in the web UI at /tokens).
    Login {
        /// The token (keel_…). Prompted for when omitted.
        #[arg(long)]
        token: Option<String>,
        /// Cloud URL when not app.keeljs.cloud (e.g. a local instance).
        #[arg(long)]
        url: Option<String>,
    },
    /// Forget the stored token.
    Logout,
    /// Show the signed-in account and plan.
    Whoami,
    /// List the team's sites.
    #[command(name = "sites:list")]
    SitesList,
    /// Show one site.
    #[command(name = "sites:show")]
    SitesShow { id: String },
    /// Recent deploys for a site.
    Deploys { id: String },
    /// Deploy a site to production.
    Publish { id: String },
    /// Deploy a site to its preview hostname.
    Preview { id: String },
    /// List a site's secret keys.
    #[command(name = "secrets:list")]
    SecretsList { id: String },
    /// Set a secret on a site.
    #[command(name = "secrets:set")]
    SecretsSet {
        id: String,
        key: String,
        value: String,
    },
    /// Remove a secret from a site.
    #[command(name = "secrets:unset")]
    SecretsUnset { id: String, key: String },
    /// Point a custom domain at a site.
    #[command(name = "domain:set")]
    DomainSet { id: String, hostname: String },
    /// Remove a site's custom domain.
    #[command(name = "domain:clear")]
    DomainClear { id: String },
}

#[cfg(feature = "dply")]
#[derive(Args)]
pub struct LoginArgs {
    /// Don't try to open the verification URL in a browser.
    #[arg(long = "no-browser")]
    pub no_browser: bool,
}

/// Laravel Valet import operations.
#[derive(Subcommand)]
pub enum IngestCmd {
    /// Issue (or show) the token for an environment and print how to point an app at it.
    Enable {
        /// production, staging, or a name of your own (not local).
        #[arg(long, default_value = "production")]
        env: String,
        /// Label events from this environment with a fixed site name.
        #[arg(long)]
        site: Option<String>,
        /// Public base URL of your tunnel, used only to print the DSN (e.g. https://paddock.example.com).
        #[arg(long)]
        tunnel: Option<String>,
    },
    /// Show enabled environments; add --show-tokens to print the secrets.
    Status {
        #[arg(long)]
        show_tokens: bool,
        #[arg(long)]
        tunnel: Option<String>,
    },
    /// Replace an environment's token; the old one stops working immediately.
    Rotate {
        #[arg(long, default_value = "production")]
        env: String,
        #[arg(long)]
        tunnel: Option<String>,
    },
    /// Remove one environment's token (or every token with --all); remote ingest then refuses it.
    Disable {
        #[arg(long)]
        env: Option<String>,
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
pub enum ServicesCmd {
    /// Create a database on a PostgreSQL, MySQL or MariaDB instance.
    CreateDb {
        /// Instance name (see `paddock services`).
        service: String,
        /// Database name.
        name: String,
    },
    /// List the `[[services.custom]]` services from config.toml, validated.
    Custom,
}

#[derive(Subcommand)]
pub enum UpdateCmd {
    /// Ask GitHub Releases whether a newer version exists (the default).
    Check,
    /// Show or set the update channel: `stable` (default) or `beta`.
    Channel {
        /// `stable` or `beta`; omit to show the current channel.
        channel: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ValetCmd {
    /// List the parked directories and linked sites Valet has configured.
    List,
    /// Import Valet's parked dirs and linked sites into paddock.
    Import {
        /// Only import linked sites (skip parked directories).
        #[arg(long)]
        links_only: bool,
        /// Only import parked directories (skip linked sites).
        #[arg(long)]
        parks_only: bool,
        /// Also adopt Valet's TLD as paddock's primary domain.
        #[arg(long)]
        match_tld: bool,
        /// Import an explicit selection from a JSON manifest instead of all.
        #[arg(long)]
        manifest: Option<String>,
    },
    /// Remove imported sites (reverse of import). Without --manifest, removes
    /// everything Valet has.
    Remove {
        /// Remove an explicit selection from a JSON manifest.
        #[arg(long)]
        manifest: Option<String>,
    },
}

/// Captured-mail operations. `paddock mail` with no subcommand lists the inbox.
///
/// A message's mailbox is the SMTP username its sender authenticated with — set
/// `MAIL_USERNAME=<site>` in a project's `.env`. Use `-` to select mail that
/// arrived without one.
#[derive(Subcommand)]
pub enum MailCmd {
    /// List captured messages (the default with no subcommand).
    List {
        /// Only this mailbox (`-` for mail with no username).
        #[arg(long)]
        mailbox: Option<String>,
        /// Match against subject, sender, recipient and body text.
        #[arg(long)]
        search: Option<String>,
    },
    /// List mailboxes and how many messages each holds.
    Mailboxes,
    /// Print a message. Defaults to the raw source.
    Show {
        id: String,
        /// Which representation: raw | html | text | headers.
        #[arg(long, default_value = "raw")]
        part: String,
    },
    /// List a message's attachments.
    Attachments { id: String },
    /// Save one attachment to disk (index from `paddock mail attachments`).
    Save {
        id: String,
        index: usize,
        /// Destination file, or a directory to save into. Defaults to `.`.
        #[arg(long)]
        out: Option<String>,
    },
    /// Print every link in a message — password resets, verification URLs.
    Links { id: String },
    /// Visit a message's links and report status, final URL and time. Makes
    /// real HTTP requests (http/https only, no cookies), and only when you run it.
    CheckLinks {
        id: String,
        /// Also visit loopback and private-network addresses (other than your own
        /// .test sites, which are always allowed). Link-local and metadata
        /// addresses are refused regardless.
        #[arg(long)]
        allow_private: bool,
    },
    /// Score a message for spam: SpamAssassin if installed, else a built-in estimate.
    Spam { id: String },
    /// Re-send a captured message to a real address through an SMTP profile.
    /// Never automatic; the UI asks for confirmation first.
    Forward {
        id: String,
        /// Recipient (repeatable, or comma-separated).
        #[arg(long, required = true)]
        to: Vec<String>,
        /// Profile from `paddock mail smtp list` (optional when only one exists).
        #[arg(long)]
        smtp_profile: Option<String>,
    },
    /// Manage the SMTP profiles `forward` sends through.
    #[command(subcommand)]
    Smtp(SmtpCmd),
    /// Send a test message into the sink, to check wiring or exercise the viewer.
    Send {
        #[arg(long, default_value = "dev@local.test")]
        to: String,
        #[arg(long, default_value = "paddock@local.test")]
        from: String,
        #[arg(long, default_value = "Test message from paddock")]
        subject: String,
        /// Authenticate as this mailbox (i.e. pretend to be that site).
        #[arg(long)]
        mailbox: Option<String>,
        /// Send a multipart HTML message rather than plain text.
        #[arg(long)]
        html: bool,
        /// Body text (a sample with a reset link is used when omitted).
        #[arg(long)]
        body: Option<String>,
    },
    /// Delete captured messages.
    Clear {
        /// Only this mailbox (`-` for mail with no username).
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Print the newest message (exit 1 when none match).
    Latest {
        /// Only this mailbox (`-` for mail with no username).
        #[arg(long)]
        mailbox: Option<String>,
        /// Match against subject, sender, recipient and body text.
        #[arg(long, alias = "contains")]
        search: Option<String>,
    },
    /// Wait for a matching message, print it, and exit 0; exit 1 on timeout.
    /// For scripted tests: trigger the mail, then `paddock mail wait`.
    Wait {
        /// Only this mailbox (`-` for mail with no username).
        #[arg(long)]
        mailbox: Option<String>,
        /// Match against subject, sender, recipient and body text.
        #[arg(long, alias = "contains")]
        search: Option<String>,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Ignore messages already captured when the command starts.
        #[arg(long)]
        new: bool,
    },
    /// Delete one message.
    Delete { id: String },
    /// Print the SMTP settings an app should use (and the matching .env keys).
    Config {
        /// Fill in this site's mailbox as the username.
        #[arg(long)]
        site: Option<String>,
    },
}

/// Captured text messages. `paddock sms` with no subcommand lists them.
///
/// Point an app's SMS provider at the catcher (`paddock sms config` prints the
/// URL). A recipient whose digits end in `0000` always fails with a
/// provider-shaped error, and `fail-next` makes the next message fail.
#[derive(Subcommand)]
pub enum SmsCmd {
    /// List captured messages, newest first (the default).
    List {
        /// Only messages to this number (digits compared; `+` and spaces ignored).
        #[arg(long)]
        to: Option<String>,
        /// Show at most this many.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Print one message.
    Show { id: String },
    /// Print the newest message (exit 1 when none match).
    Latest {
        #[arg(long)]
        to: Option<String>,
    },
    /// Wait for a matching message, print it, and exit 0; exit 1 on timeout.
    Wait {
        #[arg(long)]
        to: Option<String>,
        /// Only a message whose body contains this text.
        #[arg(long)]
        contains: Option<String>,
        /// Give up after this many seconds.
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Ignore messages already captured when the command starts.
        #[arg(long)]
        new: bool,
    },
    /// Delete every captured message.
    Clear,
    /// Print the catcher's port and how to point a client at it.
    Config,
    /// Make the next message(s) fail with a provider-shaped error.
    FailNext {
        /// Provider error code (Twilio code, Vonage status, or HTTP status).
        /// Default: Twilio 20500, Vonage 5, others HTTP 500.
        #[arg(long)]
        code: Option<i64>,
        /// How many messages should fail.
        #[arg(long, default_value_t = 1)]
        count: u32,
    },
    /// Send a test message into the catcher (generic endpoint).
    Send {
        #[arg(long, default_value = "+15551234567")]
        to: String,
        #[arg(long, default_value = "+15557654321")]
        from: String,
        #[arg(long, default_value = "Test message from paddock")]
        body: String,
    },
}

/// SMTP profiles for `paddock mail forward`. Passwords go to the Keychain
/// (macOS) or a 0600 file, never to config, and are only read from stdin.
#[derive(Subcommand)]
pub enum SmtpCmd {
    /// Add or replace a profile. Pipe the password in with --password-stdin.
    Add {
        name: String,
        #[arg(long)]
        host: String,
        /// Defaults by --tls: 587 starttls, 465 tls, 25 none.
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        username: Option<String>,
        /// starttls | tls | none
        #[arg(long, default_value = "starttls")]
        tls: String,
        /// Envelope sender (defaults to the message's own From).
        #[arg(long)]
        from: Option<String>,
        /// Read the password from the first line of stdin.
        #[arg(long)]
        password_stdin: bool,
    },
    /// List profiles (never shows passwords).
    List,
    /// Delete a profile and its stored password.
    Remove { name: String },
    /// Connect and sign in, without sending anything.
    Test { name: String },
}

/// Terminal shim housekeeping.
#[derive(Subcommand)]
pub enum ShimsCmd {
    /// Show the shims directory and each shim's state (default).
    List,
    /// Create or refresh the shims so they point at this `paddock` binary.
    Sync,
}

/// Per-project Node operations. paddock doesn't run Node — it manages each repo's
/// `.nvmrc` pin (which fnm/nvm auto-switch on) and installs versions through the
/// manager. `paddock node` with no subcommand lists each site's pinned version.
///
/// `deps`/`run`/`exec` are the exception to "paddock doesn't run Node": they fan a
/// command out across your sites, applying each site's pin per invocation (there
/// is no `cd` to trigger the switch) and using whichever package manager that
/// site's lockfile or `packageManager` field calls for.
#[derive(Subcommand)]
pub enum NodeCmd {
    /// Show each site's pinned Node version and the detected manager (default).
    Status,
    /// Pin a Node version for a site by writing its `.nvmrc`.
    Use {
        /// Node version, e.g. `20` or `18.19.0`.
        version: String,
        /// Linked site name; omit to pin the current directory.
        site: Option<String>,
    },
    /// Install a Node version through the detected manager (fnm/nvm).
    Install {
        /// Node version, e.g. `20`.
        version: String,
    },
    /// Read a site's desired version from package.json and write its `.nvmrc`.
    Detect {
        /// Linked site name; omit for the current directory.
        site: Option<String>,
    },
    /// Install dependencies in every linked site that has a package.json, each
    /// through its own package manager (npm/pnpm/yarn/bun) and Node pin.
    Deps {
        #[command(flatten)]
        fan: FanArgs,
        /// Install strictly from the lockfile, refusing to update it — `npm ci`,
        /// `pnpm install --frozen-lockfile`, `yarn install --immutable`.
        #[arg(long)]
        frozen: bool,
    },
    /// Run a package.json script in every linked site that has one, through each
    /// site's own package manager. E.g. `paddock node run build`.
    Run {
        #[command(flatten)]
        fan: FanArgs,
        /// The script name, as it appears in package.json `scripts`.
        script: String,
        /// Extra arguments for the script itself.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Hand a command to each site's own package manager verbatim. E.g.
    /// `paddock node exec outdated`, `paddock node exec add --save-dev vite`.
    Exec {
        #[command(flatten)]
        fan: FanArgs,
        /// Everything after this goes to the package manager unchanged.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// Like `exec`, but always npm — for the sites where you want npm
    /// specifically, whatever their lockfile says.
    Npm {
        #[command(flatten)]
        fan: FanArgs,
        /// Everything after this is passed to npm verbatim.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// List the package.json scripts each site can run, and the package manager
    /// detected for it.
    Scripts {
        /// Only this linked site (default: every site with a package.json).
        site: Option<String>,
    },
}

/// The options every fan-out command shares: which sites, which agent, and what
/// to do when one of them fails.
#[derive(Args)]
pub struct FanArgs {
    /// Only this linked site (default: every site with a package.json).
    #[arg(long)]
    pub site: Option<String>,
    /// Force a package manager instead of detecting one per site: npm, pnpm,
    /// yarn, or bun.
    #[arg(long)]
    pub agent: Option<String>,
    /// Only sites carrying this tag. Repeat for any-of (`--tag a --tag b`).
    #[arg(long = "tag")]
    pub tags: Vec<String>,
    /// Only sites of this type: php, node, static, other, unknown.
    #[arg(long)]
    pub kind: Option<String>,
    /// Stop at the first site that fails (default: run them all, then report).
    #[arg(long)]
    pub fail_fast: bool,
}

/// Extra-domain operations. A name without a suffix (`shop`) answers on every
/// configured suffix; one with a suffix (`shop.myapp.test`) answers on just that.
#[derive(Subcommand)]
pub enum DomainsCmd {
    /// List sites with extra domains (the default); pass a site to narrow.
    List { site: Option<String> },
    /// Make a site also answer on another name. `*.name` covers its subdomains.
    Add { site: String, name: String },
    /// Stop a site answering on an extra name.
    Rm { site: String, name: String },
    /// Turn `*.<site>.<suffix>` on or off for a site.
    Wildcard {
        site: String,
        #[arg(value_enum)]
        state: OnOff,
    },
}

/// `on` / `off`.
#[derive(Clone, Copy, clap::ValueEnum, Debug, PartialEq, Eq)]
pub enum OnOff {
    On,
    Off,
}

/// Mock servers: `~/.paddock/mocks/<name>.toml`, served at `<name>.mock.test`.
#[derive(Subcommand)]
pub enum MockCmd {
    /// List mocks and their routes.
    List,
    /// Add a route to a mock (creating the mock if needed).
    Add {
        name: String,
        /// GET, POST, … or `*` for any.
        method: String,
        /// `/v1/charges/:id`, or a trailing `*` for the rest.
        path: String,
        #[arg(long, default_value_t = 200)]
        status: u16,
        /// Response body (inline text or JSON, 1 MB max).
        #[arg(long)]
        body: Option<String>,
        /// Response header `Name: value` (repeatable).
        #[arg(long = "header")]
        headers: Vec<String>,
        /// Latency for the whole mock, in ms (capped at 10000).
        #[arg(long)]
        delay_ms: Option<u64>,
        /// With --delay-ms: a random latency between the two, per reply.
        #[arg(long)]
        delay_max_ms: Option<u64>,
        /// Fail this percentage (0-100) of replies, for the whole mock.
        #[arg(long)]
        fail_pct: Option<u8>,
        /// How a failure looks: status (default), reset or timeout.
        #[arg(long, value_parser = ["status", "reset", "timeout"])]
        fail_mode: Option<String>,
        /// Status code of a `status` failure (default 500).
        #[arg(long)]
        fail_status: Option<u16>,
        /// Expand {{path.id}} {{query.x}} {{header.x}} {{now}} {{uuid}} {{method}}
        /// {{path}} in this route's body and header values.
        #[arg(long)]
        template: bool,
    },
    /// Create a mock from an OpenAPI 3 JSON file: one route per path and method.
    Import {
        file: std::path::PathBuf,
        /// Mock name (default: the file name).
        #[arg(long)]
        name: Option<String>,
    },
    /// Delete a mock.
    Rm { name: String },
    /// Show the recent requests a mock served (needs the daemon).
    Log { name: String },
    /// Open the mocks page in the browser, with recording enabled.
    Open,
}

/// Tag operations. Tags complement the detected framework/kind: those say what
/// a project *is*, tags say what it's *for*.
#[derive(Subcommand)]
pub enum TagsCmd {
    /// List every tag in use and the sites carrying it (the default).
    List,
    /// Show one site's tags.
    Show { site: String },
    /// Add tags to a site, keeping the ones already there.
    Add {
        site: String,
        /// One or more tags.
        #[arg(required = true)]
        tags: Vec<String>,
    },
    /// Remove tags from a site.
    Rm {
        site: String,
        /// One or more tags.
        #[arg(required = true)]
        tags: Vec<String>,
    },
    /// Replace a site's tags outright; pass none to clear them.
    Set { site: String, tags: Vec<String> },
    /// Rename a tag on every site that carries it.
    Rename {
        /// Existing tag.
        from: String,
        /// What it becomes. Sites already carrying it keep it once.
        to: String,
    },
    /// Remove a tag from every site that carries it.
    Delete { tag: String },
}

/// Project / group operations (same verbs for both).
#[derive(Subcommand)]
pub enum OrgCmd {
    /// List them with their sites, plus what is unassigned (the default).
    List,
    /// Show the sites in one.
    Show { name: String },
    /// Put sites in it (creating it if new). Moves them if already elsewhere.
    #[command(alias = "assign")]
    Add {
        name: String,
        #[arg(required = true)]
        sites: Vec<String>,
    },
    /// Take sites out of it (whatever it is called).
    #[command(alias = "unassign")]
    Remove {
        #[arg(required = true)]
        sites: Vec<String>,
    },
    /// Rename it on every site in it.
    Rename { from: String, to: String },
    /// Dissolve it: its sites stay, unassigned.
    Delete { name: String },
}

/// Per-site links.
#[derive(Subcommand)]
pub enum LinksCmd {
    /// Show every site's links, or one site's in full (the default).
    List { site: Option<String> },
    /// Set one: production, staging, preview, repo, ci, monitoring, issues,
    /// hosting, health (http/https URLs), or owner / notes (text). Empty clears.
    Set {
        site: String,
        key: String,
        value: String,
    },
    /// Add a custom labelled link.
    Add {
        site: String,
        label: String,
        url: String,
    },
    /// Clear a link by key, or a custom one by label.
    Unset { site: String, key: String },
    /// Open a link in the browser (default: production).
    Open { site: String, key: Option<String> },
    /// Ping health URLs (or production) with a short timeout. Redirects aren't followed.
    Check { site: Option<String> },
}

/// Public tunnels: Jetty (a permanent URL on a reserved label) or Cloudflare
/// (a throwaway quick tunnel, or your own named tunnel).
///
/// Sharing is opt-in per site. Every provider has the same verbs: `on`, `off`,
/// `restart`, `status`, `logs`. Add `--auth` to put a password in front of the
/// site, and `--expires 2h` to have it switch itself off.
/// Managed language runtimes under `~/.paddock/runtimes`. A project picks its
/// version with its own pin file (`.python-version`, `go.mod`, `.nvmrc`,
/// `rust-toolchain.toml`, `.ruby-version`, `.java-version`, `.bun-version`,
/// `.dvmrc`, or `paddock.toml`); the terminal shims and the site's supervised
/// processes follow it. Downloads are HTTPS from the vendor with a published
/// sha256, checked before anything is unpacked.
#[derive(Subcommand)]
pub enum RuntimeCmd {
    /// Installed versions of every language (or one), and with --available what
    /// the vendor offers.
    List {
        /// go | rust | ruby | node | python | bun | deno | java | dotnet | elixir
        lang: Option<String>,
        /// Also ask the vendor which versions can be installed (needs network).
        #[arg(long)]
        available: bool,
    },
    /// Download, verify and install a version (`3.12` picks the newest 3.12.x;
    /// default: the latest). The first install of a language becomes its default.
    Install {
        lang: String,
        version: Option<String>,
    },
    /// Pin an installed version for a project: writes its pin file (for example
    /// `.python-version`) in the site's folder, a path, or here.
    Use {
        lang: String,
        version: String,
        /// Linked site name.
        #[arg(long, conflicts_with = "path")]
        site: Option<String>,
        /// Project folder (default: the current directory).
        #[arg(long)]
        path: Option<std::path::PathBuf>,
    },
    /// Show or set the version used outside any pinned project.
    Default {
        lang: String,
        version: Option<String>,
        /// Remove the default.
        #[arg(long)]
        clear: bool,
    },
    /// Delete an installed version.
    Remove { lang: String, version: String },
    /// What a folder resolves to, and why: for every language it uses, or one.
    Which {
        lang: Option<String>,
        /// Linked site name.
        #[arg(long, conflicts_with = "path")]
        site: Option<String>,
        /// Project folder (default: the current directory).
        #[arg(long)]
        path: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum DebugCmd {
    /// Start listening for Xdebug (127.0.0.1 only). Takes the IDE port, so quit the
    /// IDE's listener first, or choose another port.
    On {
        /// Port to listen on; default is `paddock xdebug port` (9003).
        #[arg(long)]
        port: Option<u16>,
    },
    /// Stop listening and give the port back to the IDE.
    Off,
    /// Show whether the debugger listens and what is paused.
    Status,
    /// Open the debugger page in the browser (carries the access token).
    Open,
}

#[derive(Subcommand)]
pub enum TracesCmd {
    /// Print the OTLP/HTTP (JSON) endpoint and the Sentry DSN to point an app at.
    Url,
    /// Open the traces page in the browser (carries the access token for Clear).
    Open,
}

#[derive(Subcommand)]
pub enum WebhooksCmd {
    /// List captured webhooks, newest first (the default).
    List,
    /// Print the local capture URL to give a webhook sender.
    Url {
        /// Hook name: letters, digits, `_`, `-` (default: inbox).
        name: Option<String>,
    },
    /// Open the inbox in the browser (carries the access token needed to replay).
    Open,
    /// Send a realistic, signed sample event (Stripe, GitHub, Shopify) to a local
    /// site, like `stripe trigger`. Events: stripe payment_intent.succeeded,
    /// charge.refunded, checkout.session.completed, invoice.paid,
    /// customer.subscription.updated; github push, pull_request, issues;
    /// shopify orders/create, products/update.
    Trigger {
        /// Linked site name (the request goes to it through the local proxy).
        site: String,
        /// stripe | github | shopify.
        provider: String,
        /// Event name, e.g. payment_intent.succeeded.
        event: String,
        /// Signing secret (whsec_..., the GitHub secret, the Shopify secret). Used
        /// for this request only and never stored. Omit to send unsigned.
        #[arg(long)]
        secret: Option<String>,
        /// Path on the site to POST to.
        #[arg(long, default_value = "/webhook")]
        path: String,
    },
    /// Replay a captured webhook to a local site (the default) or, with --env/--url, to a real
    /// staging or production URL. A real target needs `--confirm-host <its host>`; cookies,
    /// authorization and forwarding headers are dropped, and signatures only kept with
    /// `--keep-signatures`. `--preview` prints the exact request and sends nothing.
    Replay {
        /// Capture id (see `paddock webhooks`).
        id: u64,
        /// Linked site name (local replay), or the site whose staging/production link to use.
        #[arg(long)]
        site: Option<String>,
        /// staging | production: send to the site's link of that name.
        #[arg(long)]
        env: Option<String>,
        /// Send to this http(s) URL (needs --env to name the environment).
        #[arg(long)]
        url: Option<String>,
        /// Path (and query) on the target; a real target never defaults to the capture's own `/h/..` path.
        #[arg(long)]
        path: Option<String>,
        /// Type the target's host to confirm a real send (e.g. shop.example.com).
        #[arg(long)]
        confirm_host: Option<String>,
        /// Keep the captured signature headers (Stripe-Signature, X-Hub-Signature-256, ...) on a real send.
        #[arg(long)]
        keep_signatures: bool,
        /// Show the exact request that would be sent, then stop.
        #[arg(long)]
        preview: bool,
    },
    /// Expose ONLY the webhook capture port through a public tunnel, in the
    /// foreground. Cloudflare quick tunnel by default (random URL); `--label`
    /// uses a Jetty subdomain you have reserved. Append `/h/<name>` to the URL.
    Share {
        /// Hook name to show in the instructions (default: inbox).
        name: Option<String>,
        /// Jetty label to publish at (default: a Cloudflare quick tunnel).
        #[arg(long)]
        label: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ShareCmd {
    /// Show every shared site: provider, state, public URL (the default).
    Status,
    /// Share a site.
    ///
    /// Jetty (default): `paddock share on <site> <label>` publishes at
    /// `<label>.tunnels.usejetty.online`; the label is a subdomain your crew has
    /// reserved (`jetty domains`), which is what keeps the URL permanent.
    ///
    /// Cloudflare quick tunnel: `paddock share on <site> --provider cloudflare`.
    /// No account; the URL is random and CHANGES whenever the tunnel restarts.
    ///
    /// Cloudflare named tunnel: `paddock share on <site> --provider cloudflare
    /// --hostname demo.example.com --token-stdin < token`. The hostname is the
    /// one you mapped to the tunnel in Cloudflare; the token is stored in the
    /// OS keychain, never in config or logs.
    On {
        /// Linked site name.
        site: String,
        /// Jetty reserved label (same as `--label`).
        #[arg(value_name = "LABEL")]
        label_pos: Option<String>,
        /// Tunnel provider (default: jetty).
        #[arg(long, value_parser = ["jetty", "cloudflare", "ngrok", "expose", "pinggy"])]
        provider: Option<String>,
        /// Jetty reserved subdomain label. See `jetty domains`.
        #[arg(long)]
        label: Option<String>,
        /// Cloudflare named tunnel: the public hostname you mapped in Cloudflare.
        #[arg(long)]
        hostname: Option<String>,
        /// Read the Cloudflare connector token from stdin and store it.
        #[arg(long)]
        token_stdin: bool,
        /// Require HTTP basic auth, with this username.
        #[arg(long, value_name = "USER")]
        auth: Option<String>,
        /// Read the basic-auth password from stdin (default: generate one and
        /// show it once).
        #[arg(long)]
        password_stdin: bool,
        /// Stop sharing automatically after this long: 30m, 2h, 1d.
        #[arg(long, value_name = "DURATION")]
        expires: Option<String>,
    },
    /// Stop sharing a site. A Jetty label stays reserved, so turning it back on
    /// later gets the same URL. Basic auth and expiry are cleared.
    Off { site: String },
    /// Reconnect a site's tunnel, clearing any give-up state. A Cloudflare
    /// quick tunnel gets a NEW URL.
    Restart { site: String },
    /// Which providers are installed and ready.
    Providers,
    /// Store or forget a provider's credential. The token is read from stdin
    /// only, never from an argument.
    Token {
        #[command(subcommand)]
        command: ShareTokenCmd,
    },
    /// Change a shared site's basic-auth gate without restarting it.
    Auth {
        site: String,
        /// Username (default: paddock).
        #[arg(long)]
        user: Option<String>,
        /// Read the password from stdin (default: generate one).
        #[arg(long)]
        password_stdin: bool,
        /// Remove the gate.
        #[arg(long, conflicts_with_all = ["user", "password_stdin"])]
        off: bool,
    },
    /// Set (`2h`) or clear (`off`) a shared site's auto-off timer.
    Expires { site: String, duration: String },
    /// Print a QR code for a shared site's public URL.
    Qr { site: String },
    /// One-off public URL via a Cloudflare quick tunnel run in the foreground
    /// until Ctrl-C (not supervised). `share on --provider cloudflare` is the
    /// supervised version.
    Quick {
        /// Site name (default: current directory's name).
        site: Option<String>,
    },
    /// Show the tunnel agent's log for a site.
    Logs {
        site: String,
        #[arg(long, default_value_t = 100)]
        lines: usize,
        #[arg(short, long)]
        follow: bool,
    },
}

#[derive(Subcommand)]
pub enum ShareTokenCmd {
    /// Store the token (reads stdin).
    Set {
        #[arg(value_parser = ["cloudflare"])]
        provider: String,
    },
    /// Forget the stored token.
    Clear {
        #[arg(value_parser = ["cloudflare"])]
        provider: String,
    },
}

/// php-fpm pool operations.
///
/// A pool is shared by every site on the same PHP version and Xdebug mode — one
/// master serves many document roots — so these act on pools, not on sites.
#[derive(Subcommand)]
pub enum FpmCmd {
    /// Show every pool: workers, queue depth, and saturation (the default).
    Status,
    /// Replace each pool's workers without closing its listening socket, so no
    /// request is dropped. Picks up changed PHP ini; will *not* change settings
    /// read once at startup, such as the worker ceiling or the Xdebug mode.
    Reload,
    /// Stop every pool and rebuild it from config. The blunt instrument, for a
    /// wedged pool or a changed worker ceiling.
    Restart,
    /// Show the slow-request log: a PHP backtrace for every request that ran
    /// longer than the slowlog threshold. The fastest way to find what is
    /// actually holding workers.
    Slow {
        /// How many lines to show.
        #[arg(long, default_value_t = 100)]
        lines: usize,
        /// Follow the log as it grows.
        #[arg(short, long)]
        follow: bool,
    },
}

#[derive(Subcommand)]
pub enum WorkerCmd {
    /// A site's workers and their state.
    List {
        site: Option<String>,
    },
    /// Define a worker of your own: `paddock worker add shop ssr -- node ssr.js`.
    Add {
        site: String,
        name: String,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Forward Stripe test webhooks to the site (`stripe listen`).
    Stripe {
        site: String,
        /// Webhook route (default /stripe/webhook, Laravel Cashier's).
        #[arg(long)]
        path: Option<String>,
        /// Comma-separated events (default: the ones Cashier uses).
        #[arg(long)]
        events: Option<String>,
    },
    /// Start a worker and keep it running. A `paddock.toml` command is shown
    /// for approval first.
    On {
        site: String,
        name: String,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Restart it, asking for approval again if the repository changed.
    Restart {
        site: String,
        name: String,
        #[arg(long)]
        approve: Option<String>,
    },
    Off {
        site: String,
        name: String,
    },
    /// Forget a worker you added (or the Stripe listener).
    Remove {
        site: String,
        name: String,
    },
    /// The worker's output.
    Logs {
        site: String,
        name: String,
        #[arg(long, default_value_t = 100)]
        lines: usize,
    },
}

/// Queue worker operations. `[site]` defaults to the current directory's name.
#[derive(Subcommand)]
pub enum QueueCmd {
    /// Run a supervised worker for a site (Horizon when laravel/horizon is
    /// installed). Tune it in `paddock.toml` under `[queue]`.
    On { site: Option<String> },
    /// Stop the worker (it finishes its current job first).
    Off { site: Option<String> },
    /// Restart after the current job; clears a "gave up" state.
    Restart { site: Option<String> },
    /// Worker state for one site, or every site (the default).
    Status { site: Option<String> },
    /// List failed jobs.
    Failed { site: Option<String> },
    /// Retry failed jobs: every one, or specific `--id`s / a `--queue`.
    Retry {
        site: Option<String>,
        /// A failed job id (repeatable).
        #[arg(long = "id")]
        ids: Vec<String>,
        /// Only this queue.
        #[arg(long)]
        queue: Option<String>,
    },
    /// Delete failed jobs (all, or `--queue`, or older than `--hours`).
    Flush {
        site: Option<String>,
        #[arg(long)]
        queue: Option<String>,
        #[arg(long)]
        hours: Option<u32>,
    },
    /// Print the worker's log.
    Logs {
        site: Option<String>,
        #[arg(long, default_value_t = 50)]
        lines: usize,
        #[arg(long)]
        follow: bool,
    },
}

/// Scheduler operations. `[site]` defaults to the current directory's name.
#[derive(Subcommand)]
pub enum ScheduleCmd {
    /// Run `schedule:run` every minute for a site.
    On { site: Option<String> },
    /// Stop running it.
    Off { site: Option<String> },
    /// Last run (time, exit code, duration, output) plus `schedule:list`; or
    /// every site when none is named.
    Status { site: Option<String> },
    /// Run `schedule:run` now and show what it printed.
    RunNow { site: Option<String> },
}

/// Laravel Octane operations. An Octane server boots your application once and
/// keeps it in memory across requests — which is the speed, and also the catch:
/// the code it's holding is the code as it was when the worker started. Watching
/// (on by default) reloads the workers when you save; `reload` does it by hand.
#[derive(Subcommand)]
pub enum OctaneCmd {
    /// Show every Octane site: server, port, watching, reloads (the default).
    Status,
    /// Install Laravel Octane into a site and switch it to that server.
    Install {
        /// Linked site name (a Laravel app).
        site: String,
        /// Server: swoole | roadrunner | frankenphp.
        #[arg(long, default_value = "frankenphp")]
        server: String,
    },
    /// Reload a site's workers so they pick up your latest code — graceful, and
    /// the site keeps answering on the same port throughout.
    Reload {
        /// Linked site name.
        site: String,
    },
    /// Restart a site's Octane server outright, clearing any give-up state. The
    /// bigger hammer for when a reload isn't enough (a changed extension, a
    /// wedged worker pool).
    Restart {
        /// Linked site name.
        site: String,
    },
    /// Turn reload-on-save on or off for a site, or show it with neither.
    Watch {
        /// Linked site name.
        site: String,
        /// `on` or `off`. Omit to show the current setting.
        state: Option<String>,
    },
    /// Print what a site's Octane server has logged.
    Logs {
        /// Linked site name.
        site: String,
        /// How many trailing lines to show.
        #[arg(long, default_value_t = 200)]
        lines: usize,
        /// Keep printing as the server writes (Ctrl-C to stop).
        #[arg(long, short)]
        follow: bool,
    },
}

/// Dev-server operations. A dev server is a side-car, not a runtime: PHP still
/// serves the site, and the page it renders loads assets from the dev server's
/// own port. To point a `.test` host *at* a port instead, use `paddock proxy`.
#[derive(Subcommand)]
pub enum DevCmd {
    /// Show every supervised dev server and where it's listening (the default).
    Status,
    /// Turn a site's dev server on and start it.
    On {
        /// Linked site name.
        site: String,
        /// package.json script to run (default: `dev`).
        #[arg(long)]
        script: Option<String>,
    },
    /// Stop a site's dev server and turn it off.
    Off {
        /// Linked site name.
        site: String,
    },
    /// Restart a site's dev server, clearing any give-up state.
    Restart {
        /// Linked site name.
        site: String,
    },
    /// Print what a site's dev server has logged.
    Logs {
        /// Linked site name.
        site: String,
        /// How many trailing lines to show.
        #[arg(long, default_value_t = 200)]
        lines: usize,
        /// Keep printing as the dev server writes (Ctrl-C to stop).
        #[arg(long, short)]
        follow: bool,
    },
}

/// Reverb operations. `site` defaults to the linked site containing the
/// current directory.
#[derive(Subcommand)]
pub enum ReverbCmd {
    /// Show Reverb state per site (the default).
    Status {
        /// Linked site name.
        site: Option<String>,
    },
    /// Turn Reverb on: write `.env` settings, route /app and /apps, supervise it.
    On {
        /// Linked site name.
        site: Option<String>,
    },
    /// Turn Reverb off and stop it (`.env` is left alone).
    Off {
        /// Linked site name.
        site: Option<String>,
    },
    /// Restart the Reverb server, clearing any give-up state.
    Restart {
        /// Linked site name.
        site: Option<String>,
    },
    /// Print the Reverb server's log.
    Logs {
        /// Linked site name.
        site: Option<String>,
        /// How many trailing lines to show.
        #[arg(long, default_value_t = 200)]
        lines: usize,
        /// Keep printing as it is written (Ctrl-C to stop).
        #[arg(long, short)]
        follow: bool,
    },
}

/// Environment profile operations. `paddock env` with no subcommand lists them.
#[derive(Subcommand)]
pub enum EnvCmd {
    /// List profiles and which one each site is on (the default).
    List,
    /// Apply a profile to a linked site.
    Use {
        /// Profile name (see `paddock env list`).
        profile: String,
        /// Linked site name (default: the current directory's name).
        site: Option<String>,
        /// Show the verbs that would run, without running them.
        #[arg(long)]
        dry_run: bool,
    },
}

/// SPX profiler operations. `paddock profile` with no subcommand lists each site's
/// status. Turning it on gives that site its own php-fpm master with SPX loaded,
/// auto-profiling every request into a same-origin flame-graph UI.
#[derive(Subcommand)]
pub enum ProfileCmd {
    /// Show each site's profiler status (the default with no subcommand).
    Status,
    /// Turn the profiler on for a site (installs SPX for its PHP if needed).
    On {
        /// Linked site name.
        site: String,
    },
    /// Turn the profiler off for a site.
    Off {
        /// Linked site name.
        site: String,
    },
    /// Open the flame-graph UI for a site in your browser.
    Open {
        /// Linked site name.
        site: String,
    },
}

/// Opcache preload operations. `paddock preload` with no subcommand shows each site's
/// status. A preloaded site runs on its own php-fpm master with `opcache.preload`
/// set, so its script's code is compiled into shared memory once at startup.
///
/// Preloaded entries are frozen for the master's life — edits don't take effect
/// until it restarts — so preload vendor/framework code, not the app code you're
/// actively editing. `generate` scaffolds a script with those defaults.
#[derive(Subcommand)]
pub enum PreloadCmd {
    /// Show each site's preload status (the default with no subcommand).
    Status,
    /// Scaffold a starter `paddock-preload.php` in the project (vendor-first).
    Generate {
        /// Linked site name; omit to use the current directory.
        site: Option<String>,
    },
    /// Turn preload on for a site (defaults to `paddock-preload.php`).
    On {
        /// Linked site name.
        site: String,
        /// Preload script path, relative to the project root.
        #[arg(long, default_value = "paddock-preload.php")]
        script: String,
    },
    /// Turn preload off for a site; it folds back into the shared master.
    Off {
        /// Linked site name.
        site: String,
    },
}

/// Xdebug operations. `paddock xdebug` with no subcommand shows the current mode
/// for every site.
///
/// A mode is a comma-separated list: `develop`, `coverage`, `debug`, `gcstats`,
/// `profile`, `trace` — or `off`. Sites with a mode of their own run on their
/// own php-fpm pool, so turning on step debugging for one site leaves the rest
/// untouched.
#[derive(Subcommand)]
pub enum XdebugCmd {
    /// Show each site's Xdebug mode (the default with no subcommand).
    Status,
    /// Turn on step debugging (mode `debug`).
    On {
        /// Linked site name; omit to set the default for all sites.
        site: Option<String>,
    },
    /// Turn Xdebug off.
    Off {
        /// Linked site name; omit to set the default for all sites.
        site: Option<String>,
    },
    /// Set an explicit mode, e.g. `debug,develop` or `profile`.
    Mode {
        /// Comma-separated modes, or `off`.
        mode: String,
        /// Linked site name; omit to set the default for all sites.
        site: Option<String>,
    },
    /// Set the port your IDE listens on (default 9003). Applies to all sites.
    Port { port: u16 },
    /// Set `xdebug.idekey` (e.g. PHPSTORM, VSCODE). Applies to all sites.
    Ide { key: String },
}

#[derive(Subcommand)]
pub enum AdapterCmd {
    /// Make a site this type, e.g. `paddock adapter set blog rust`.
    Set {
        /// Site name.
        site: String,
        /// Site type (see `paddock adapters`).
        adapter: String,
    },
    /// Return a site to plain PHP/static serving.
    Clear {
        /// Site name.
        site: String,
    },
}

#[derive(Subcommand)]
pub enum RustCmd {
    /// Install rustup and a toolchain (and a community framework's CLI).
    Install {
        /// Toolchain channel.
        #[arg(long, default_value = "stable")]
        toolchain: String,
        /// Also install a community framework CLI: ruskit or renox. (The
        /// official `laravel` CLI has its own installer: `paddock laravel install`.)
        #[arg(long)]
        with: Option<String>,
    },
    /// Show which Rust tools are installed.
    Status,
    /// Run `cargo kit <args>` (Ruskit) in a site's directory.
    Kit {
        /// Linked site name (default: the current directory).
        #[arg(long)]
        site: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run `rnx <args>` (Renox) in a site's directory.
    Rnx {
        /// Linked site name (default: the current directory).
        #[arg(long)]
        site: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum GoCmd {
    /// Check the Go toolchain and install `air` (hot reload) with `go install`.
    Install {
        /// Skip installing air.
        #[arg(long)]
        no_air: bool,
    },
    /// Show which Go tools are installed.
    Status,
}

#[derive(Subcommand)]
pub enum GoravelCmd {
    /// Run Goravel's artisan (`go run . artisan <args>`) in a site's directory.
    Artisan {
        /// Linked site name (default: the current directory).
        #[arg(long)]
        site: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum LaravelCmd {
    /// Install the official Laravel CLI (shows the installer command first).
    Install {
        /// Run the installer without asking.
        #[arg(long, short)]
        yes: bool,
    },
    /// Create an app with `laravel new <name> --go|--rust`.
    New {
        name: String,
        #[arg(long)]
        go: bool,
        #[arg(long)]
        rust: bool,
        /// Extra arguments passed to `laravel new`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        extra: Vec<String>,
    },
    /// Where `laravel` resolves, and whether Herd/Composer shadows it.
    Status,
    /// Run the app's console (`route:list`, `migrate`, ...) in a site's directory.
    #[command(alias = "artisan")]
    Console {
        /// Linked site name (default: the current directory).
        #[arg(long)]
        site: Option<String>,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// PHP version-manager operations (Homebrew-backed). `paddock php` with no
/// subcommand still lists installed versions.
#[derive(Subcommand)]
pub enum PhpCmd {
    /// List all installable PHP versions with their status.
    Available,
    /// Install a PHP version via Homebrew, e.g. `paddock php install 8.3`.
    Install {
        /// PHP version, e.g. 8.3.
        version: String,
    },
    /// Upgrade a PHP version to the newest patch via Homebrew.
    Upgrade {
        /// PHP version, e.g. 8.3.
        version: String,
    },
    /// Uninstall a PHP version via Homebrew.
    Uninstall {
        /// PHP version, e.g. 8.0.
        version: String,
    },
    /// Repair a broken PHP install (reinstall keg and/or disable broken
    /// extensions), e.g. `paddock php repair 7.4`.
    Repair {
        /// PHP version, e.g. 7.4.
        version: String,
    },
    /// Disable extensions that fail to load (missing `.so`) without a reinstall.
    Fix {
        /// PHP version, e.g. 8.1.
        version: String,
    },
    /// Your own php.ini settings for web requests, for every site or one.
    Ini {
        #[command(subcommand)]
        cmd: PhpIniCmd,
    },
    /// PHP extensions: list, install, enable/disable (globally or per site), doctor.
    Ext {
        #[command(subcommand)]
        cmd: PhpExtCmd,
    },
    /// List extensions installable for a version (shivammathur/extensions tap).
    #[command(hide = true)]
    ExtAvailable {
        /// PHP version, e.g. 8.3.
        version: String,
    },
    /// Install an extension for a version, e.g. `paddock php ext-install 8.3 swoole`.
    #[command(hide = true)]
    ExtInstall {
        /// PHP version, e.g. 8.3.
        version: String,
        /// Extension name, e.g. redis, swoole, mongodb.
        name: String,
    },
    /// Uninstall an extension for a version.
    #[command(hide = true)]
    ExtUninstall {
        /// PHP version, e.g. 8.3.
        version: String,
        /// Extension name.
        name: String,
    },
}

/// `paddock php ini ...`.
#[derive(Subcommand)]
pub enum PhpIniCmd {
    /// Show the settings Paddock adds (with --site: what that site gets).
    List {
        #[arg(long)]
        site: Option<String>,
    },
    /// Set a value, e.g. `paddock php ini set memory_limit 1G --site shop`.
    Set {
        key: String,
        value: String,
        /// Only this site (it gets its own php-fpm pool).
        #[arg(long)]
        site: Option<String>,
    },
    /// Remove a value you set, back to the global one or PHP's own.
    Unset {
        key: String,
        #[arg(long)]
        site: Option<String>,
    },
}

/// `paddock php ext ...`. Extensions are per PHP version; `--php` defaults to
/// the site's pin (with `--site`) or the default version.
#[derive(Subcommand)]
pub enum PhpExtCmd {
    /// What is loaded, what is installed but off, and what can be installed.
    List {
        /// PHP version, e.g. 8.3.
        #[arg(long)]
        php: Option<String>,
        /// Show this site's overrides (and use its PHP pin).
        #[arg(long)]
        site: Option<String>,
    },
    /// Install an extension through Homebrew's shivammathur/extensions tap
    /// (allow-listed names only). Prints the commands first and asks.
    Install {
        /// redis, imagick, swoole, mongodb, apcu, memcached, igbinary, msgpack, pcov, grpc, protobuf, yaml, ssh2, sqlsrv, pdo_sqlsrv, xdebug.
        name: String,
        #[arg(long)]
        php: Option<String>,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
        /// Print what would run and stop.
        #[arg(long)]
        dry_run: bool,
    },
    /// Load an extension: in every pool of that PHP, or only for one site.
    Enable {
        name: String,
        #[arg(long)]
        php: Option<String>,
        /// Only this site (it gets its own php-fpm pool).
        #[arg(long)]
        site: Option<String>,
    },
    /// Stop loading an extension: in every pool of that PHP, or only for one site.
    Disable {
        name: String,
        #[arg(long)]
        php: Option<String>,
        /// Only this site (it gets its own php-fpm pool).
        #[arg(long)]
        site: Option<String>,
    },
    /// Clear a site's override so it follows the global setting again.
    Reset {
        name: String,
        #[arg(long)]
        php: Option<String>,
        #[arg(long)]
        site: String,
    },
    /// Explain missing system libraries and broken extensions, with Homebrew hints.
    Doctor {
        #[arg(long)]
        php: Option<String>,
    },
}

/// The dply subtree. Variant names use `group:command` to match the dply CLI.
#[cfg(feature = "dply")]
#[derive(Subcommand)]
pub enum DplyCommand {
    // ---- auth (also available as top-level aliases) ----
    #[command(name = "login")]
    Login(LoginArgs),
    #[command(name = "logout")]
    Logout,
    #[command(name = "whoami")]
    Whoami,

    // ---- edge ----
    #[command(name = "edge:sites")]
    EdgeSites {
        #[arg(long)]
        status: Option<String>,
    },
    #[command(name = "edge:show")]
    EdgeShow { site: String },
    #[command(name = "edge:deploy")]
    EdgeDeploy {
        site: String,
        #[arg(long)]
        commit: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
    #[command(name = "edge:deployments")]
    EdgeDeployments {
        site: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    #[command(name = "edge:deployment")]
    EdgeDeployment { site: String, deployment: String },
    #[command(name = "edge:rollback")]
    EdgeRollback {
        site: String,
        deployment: String,
        #[arg(long)]
        yes: bool,
    },
    #[command(name = "edge:access")]
    EdgeAccess {
        site: String,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        password: Option<String>,
        #[arg(long = "allowed-email")]
        allowed_email: Vec<String>,
    },
    #[command(name = "edge:env")]
    EdgeEnv {
        site: String,
        #[arg(long = "set")]
        set: Vec<String>,
        #[arg(long = "unset")]
        unset: Vec<String>,
        #[arg(long = "from-file")]
        from_file: Option<String>,
        #[arg(long, default_value = "production")]
        scope: String,
    },
    #[command(name = "edge:domains")]
    EdgeDomains {
        site: String,
        #[arg(long)]
        add: Option<String>,
        #[arg(long)]
        verify: Option<String>,
        #[arg(long)]
        remove: Option<String>,
    },
    #[command(name = "edge:aliases")]
    EdgeAliases { site: String },
    #[command(name = "edge:previews")]
    EdgePreviews {
        site: String,
        #[arg(long)]
        create: Option<String>,
        #[arg(long)]
        delete: Option<String>,
        #[arg(long)]
        promote: Option<String>,
    },
    #[command(name = "edge:usage")]
    EdgeUsage {
        site: String,
        #[arg(long)]
        period: Option<String>,
    },
    #[command(name = "edge:purge")]
    EdgePurge { site: String, paths: Vec<String> },
    #[command(name = "edge:logs")]
    EdgeLogs {
        site: String,
        #[arg(long, default_value_t = 100)]
        limit: u32,
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        tail: bool,
        #[arg(long, default_value_t = 3)]
        interval: u64,
    },
    #[command(name = "edge:lint")]
    EdgeLint { path: Option<String> },

    // ---- servers ----
    #[command(name = "servers:list")]
    ServersList,
    #[command(name = "servers:run")]
    ServersRun {
        server: String,
        #[arg(long, default_value = "root")]
        user: String,
        #[arg(trailing_var_arg = true)]
        cmd: Vec<String>,
    },
    #[command(name = "servers:firewall")]
    ServersFirewall {
        server: String,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        template: Option<String>,
        #[arg(long)]
        bundled: Option<String>,
    },
    #[command(name = "servers:log-shipping")]
    ServersLogShipping {
        server: String,
        #[arg(long)]
        enable: bool,
        #[arg(long)]
        resync: bool,
        #[arg(long)]
        disable: bool,
        #[arg(long = "source")]
        source: Vec<String>,
    },

    // ---- sites (server-hosted) ----
    #[command(name = "sites:list")]
    SitesList,
    #[command(name = "sites:show")]
    SitesShow { site: String },
    #[command(name = "sites:rename")]
    SitesRename {
        site: String,
        #[arg(long)]
        name: String,
    },
    #[command(name = "sites:deploy")]
    SitesDeploy { site: String },
    #[command(name = "sites:deployments")]
    SitesDeployments { site: String },
    #[command(name = "sites:deployment")]
    SitesDeployment { site: String, deployment: String },
    #[command(name = "sites:commits")]
    SitesCommits { site: String },
    #[command(name = "sites:domains:add")]
    SitesDomainsAdd {
        site: String,
        hostname: String,
        #[arg(long)]
        primary: bool,
        #[arg(long = "www-redirect")]
        www_redirect: bool,
    },
    #[command(name = "sites:domains:list")]
    SitesDomainsList { site: String },
    #[command(name = "sites:domains:remove")]
    SitesDomainsRemove { site: String, hostname: String },
    #[command(name = "sites:basic-auth:add")]
    SitesBasicAuthAdd {
        site: String,
        username: String,
        password: String,
        #[arg(long, default_value = "/")]
        path: String,
    },
    #[command(name = "sites:basic-auth:list")]
    SitesBasicAuthList { site: String },
    #[command(name = "sites:basic-auth:remove")]
    SitesBasicAuthRemove { site: String, username: String },
    #[command(name = "sites:db:list")]
    SitesDbList { site: String },
    #[command(name = "sites:schedules")]
    SitesSchedules { site: String },
    #[command(name = "sites:ssl:status")]
    SitesSslStatus { site: String },
    #[command(name = "sites:system-user")]
    SitesSystemUser { site: String },
    #[command(name = "sites:uptime")]
    SitesUptime { site: String },
    #[command(name = "sites:workers")]
    SitesWorkers { site: String },
    #[command(name = "sites:errors")]
    SitesErrors {
        site: String,
        #[arg(long, default_value = "20")]
        limit: String,
    },

    // ---- site (singular VM env) ----
    #[command(name = "site:env")]
    SiteEnv {
        site: String,
        #[arg(long = "set")]
        set: Vec<String>,
        #[arg(long = "unset")]
        unset: Vec<String>,
        #[arg(long = "from-file")]
        from_file: Option<String>,
    },

    // ---- insights / imports / operator ----
    #[command(name = "insights:summary")]
    InsightsSummary,
    #[command(name = "insights:server")]
    InsightsServer { server: String },
    #[command(name = "imports:migrations")]
    ImportsMigrations,
    #[command(name = "imports:migration")]
    ImportsMigration { migration: String },
    #[command(name = "operator:summary")]
    OperatorSummary,
    #[command(name = "operator:readme")]
    OperatorReadme {
        #[arg(long)]
        raw: bool,
    },
}

/// `paddock mcp` with no subcommand runs the server on stdio (what a client
/// launches); the subcommands manage the clients' config files.
#[derive(Subcommand)]
pub enum McpCmd {
    /// Register `paddock mcp` with an AI client.
    Install {
        /// claude-code | cursor | vscode | windsurf | codex | all
        #[arg(long, value_enum, default_value = "all")]
        client: crate::commands::mcp::ClientArg,
        /// Command the client should run (default: this `paddock` binary's full path).
        #[arg(long)]
        command: Option<String>,
        /// Also register the Tinker tools (asks for confirmation; they execute PHP in your sites).
        #[arg(long)]
        with_tinker: bool,
        /// Also register the acting tools (asks for confirmation; they change local state).
        #[arg(long)]
        with_actions: bool,
        /// Also register the management tools (asks for confirmation; they change and delete things).
        #[arg(long)]
        with_manage: bool,
        /// Register a boxes-only server: the assistant can make isolated boxes, nothing else.
        #[arg(long, conflicts_with_all = ["with_tinker", "with_actions", "with_manage"])]
        with_boxes: bool,
    },
    /// Remove the `paddock` entry from an AI client's config.
    Uninstall {
        #[arg(long, value_enum, default_value = "all")]
        client: crate::commands::mcp::ClientArg,
    },
    /// Show which clients have `paddock` registered.
    Status {
        #[arg(long, value_enum, default_value = "all")]
        client: crate::commands::mcp::ClientArg,
    },
}

#[derive(Subcommand)]
pub enum ApiCmd {
    /// Print the API token (creating it first). Treat it like a password.
    Token,
    /// Replace the token; the old one stops working immediately.
    Rotate,
}

/// Git worktrees of a linked site, each served as `<branch>.<site>.test`.
#[derive(Subcommand)]
pub enum WorktreeCmd {
    /// Notice `git worktree add` for a site: serve each new worktree and start
    /// the workers the site has on. Off by default.
    Auto {
        #[arg(value_parser = ["on", "off"])]
        state: String,
        /// Site name (default: current directory's name).
        site: Option<String>,
    },
    /// Create a worktree for a branch and serve it.
    Add {
        /// Branch to check out (created from --base if it doesn't exist).
        branch: String,
        /// Site to attach to (default: the site for the current repo).
        #[arg(long)]
        site: Option<String>,
        /// Start point for a new branch (default: HEAD).
        #[arg(long)]
        base: Option<String>,
        /// Where to put the worktree (default: ~/.paddock/worktrees/<site>/<branch>).
        #[arg(long)]
        path: Option<String>,
        /// Database: shared (parent's), copy (clone it), or fresh (empty).
        #[arg(long, value_enum, default_value = "shared")]
        db: crate::commands::worktree::DbMode,
        /// Open the new site in the browser.
        #[arg(long)]
        open: bool,
    },
    /// List a site's worktrees and the URL each is served on.
    List {
        #[arg(long)]
        site: Option<String>,
    },
    /// Open a worktree's site in the browser.
    Open {
        branch: String,
        #[arg(long)]
        site: Option<String>,
    },
    /// Remove a worktree and unlink its site.
    Remove {
        branch: String,
        #[arg(long)]
        site: Option<String>,
        /// Remove even with uncommitted changes.
        #[arg(long)]
        force: bool,
        /// Also drop the database `--db copy|fresh` created.
        #[arg(long)]
        drop_db: bool,
    },
}

/// `paddock device` subcommands.
#[derive(Subcommand)]
pub enum DeviceCmd {
    /// Show helper status and instructions (the default).
    Status {
        /// Site (default: current directory).
        site: Option<String>,
    },
    /// Start the LAN helper on the Mac's LAN address (serves the public CA cert
    /// only). With a site, also opens a LAN proxy URL for that whole site.
    On {
        /// Site to expose through its own LAN port (opt-in, whole site).
        site: Option<String>,
        /// Expose a site even though it is HTTPS-only / has an https APP_URL
        /// (the LAN leg is cleartext http).
        #[arg(long)]
        allow_insecure: bool,
    },
    /// Stop the helper and every LAN listener now.
    Off,
    /// Print the phone-reachable URL of a site (needs `device on <site>`).
    Url {
        /// Site (default: current directory).
        site: Option<String>,
    },
}

/// `paddock queries` subcommands.
#[derive(Subcommand)]
pub enum QueriesCmd {
    /// N+1 runs (one query shape repeated within a request) and slow queries
    /// among the daemon's recent query events. Thresholds: `[detector]` in
    /// ~/.paddock/config.toml.
    Findings {
        /// Only this site.
        #[arg(long)]
        site: Option<String>,
    },
}

/// `paddock errorpage` subcommands.
#[derive(Subcommand)]
pub enum ErrorpageCmd {
    /// Show which sites opted out.
    Status,
    /// Stop showing the error page for this site.
    Off { site: Option<String> },
    /// Show it again.
    On { site: Option<String> },
}

/// `paddock debugbar` subcommands.
#[derive(Subcommand)]
pub enum DebugbarCmd {
    /// Show which sites have the bar on.
    Status,
    /// Inject the bar into the site's HTML pages (live on the next page load).
    On { site: Option<String> },
    /// Stop injecting it. `--all` is the kill-switch: every site, at once.
    Off {
        site: Option<String>,
        #[arg(long, conflicts_with = "site")]
        all: bool,
    },
}

/// `paddock flags` subcommands. The site defaults to the current directory's;
/// without `--branch` a flag applies on every branch.
#[derive(Subcommand)]
pub enum FlagsCmd {
    /// List flags (all sites unless a site is given or you are inside one).
    List {
        site: Option<String>,
        /// Only flags scoped to this branch.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Set a flag: `on`/`off`/`true`/`false` make it a boolean, anything else a string.
    Set {
        name: String,
        value: String,
        site: Option<String>,
        /// Only while this git branch is checked out.
        #[arg(long)]
        branch: Option<String>,
    },
    /// Remove a flag.
    Unset {
        name: String,
        site: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
    /// Shorthand for `set NAME on`.
    On {
        name: String,
        site: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
    /// Shorthand for `set NAME off`.
    Off {
        name: String,
        site: Option<String>,
        #[arg(long)]
        branch: Option<String>,
    },
}

/// `paddock outbound` subcommands.
#[derive(Subcommand)]
pub enum OutboundCmd {
    /// Print the proxy URL (HTTP_PROXY / HTTPS_PROXY for anything you run yourself).
    Url,
    /// Route a site's outbound calls through the proxy (in memory; a daemon restart turns it off).
    On { site: String },
    /// Stop routing a site through the proxy.
    Off { site: String },
    /// Which sites are on and which hosts are inspected.
    Status,
    /// Open the Outbound page (needs the access token to change anything).
    Open,
}

/// `paddock requests` subcommands.
#[derive(Subcommand)]
pub enum RequestsCmd {
    /// Start capturing a site's requests (in memory; a daemon restart turns it off).
    On {
        site: Option<String>,
        /// Also append redacted entries to ~/.paddock/requests/<site>.ndjson.
        #[arg(long)]
        persist: bool,
    },
    /// Stop capturing and discard the buffer.
    Off { site: Option<String> },
    /// Which sites are capturing.
    Status,
    /// List captured requests, newest first.
    List {
        site: Option<String>,
        #[arg(short = 'n', long, default_value_t = 20)]
        limit: usize,
        /// Show secrets unredacted.
        #[arg(long)]
        raw: bool,
    },
    /// Show one captured request (default: the newest).
    Show {
        site: Option<String>,
        id: Option<u64>,
        /// Show secrets unredacted.
        #[arg(long)]
        raw: bool,
    },
    /// Send a captured request through the daemon again (adds `X-Paddock-Replay: 1`)
    /// and compare status and timing with the original.
    Replay {
        site: Option<String>,
        /// Request id (default: the newest non-replay request).
        id: Option<u64>,
        /// Show secrets unredacted.
        #[arg(long)]
        raw: bool,
    },
    /// Discard a site's captured requests, keeping capture on.
    Clear { site: Option<String> },
}

#[derive(Subcommand)]
pub enum SnapshotCmd {
    /// Snapshot a site's database and .env (site defaults to the current directory's).
    Create {
        site: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Also record a listing (names and sizes only) of storage/app.
        #[arg(long)]
        storage: bool,
        /// Also save uncommitted files (modified + untracked, .gitignore honored; never .env).
        #[arg(long)]
        files: bool,
        /// Refuse a dump or files archive over this many MB (default: the snapshot settings' cap).
        #[arg(long)]
        max_mb: Option<u64>,
    },
    /// List snapshots (all sites, or one).
    List { site: Option<String> },
    /// Restore a snapshot (default: the latest). Takes a `pre-restore` snapshot first.
    Restore {
        site: String,
        /// Snapshot id, an unambiguous prefix, or `latest`.
        id: Option<String>,
        /// Restore only the database.
        #[arg(long, conflicts_with = "env_only")]
        db_only: bool,
        /// Restore only the .env.
        #[arg(long)]
        env_only: bool,
        /// Go ahead even if the pre-restore snapshot can't be taken.
        #[arg(long)]
        force: bool,
        /// Also restore the saved uncommitted files (overwrites files with the same path).
        #[arg(long)]
        files: bool,
        /// Skip the confirmation prompt.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Clone a snapshot into a NEW linked site: a git worktree at the snapshot's commit,
    /// its uncommitted files, a copy of the database, and a rewritten .env.
    Clone {
        site: String,
        /// Snapshot id, an unambiguous prefix, or `latest`.
        id: Option<String>,
        /// Name of the new site (becomes <name>.<tld>).
        #[arg(long = "as")]
        name: String,
    },
    /// Delete one snapshot.
    Delete { site: String, id: String },
    /// Keep the newest N snapshots and stay under a total size cap.
    Prune {
        site: Option<String>,
        #[arg(long)]
        keep: Option<usize>,
        /// Total size cap per site, MB (0 = no cap).
        #[arg(long)]
        max_mb: Option<u64>,
    },
    /// Snapshot automatically before destructive worktree operations.
    Auto {
        /// on | off
        mode: String,
        site: Option<String>,
    },
    /// Daily scheduled snapshots by the daemon (off by default). daily | off
    Schedule { mode: String },
}

#[derive(Subcommand)]
pub enum TemplateCmd {
    /// Save a site as a template (no vendor, node_modules, .git, logs, real .env).
    Save {
        site: String,
        name: String,
        /// Replace an existing template of that name.
        #[arg(long)]
        force: bool,
    },
    List,
    Delete {
        name: String,
    },
}

/// Durable Workflow (`durable-workflow/workflow`) operations.
#[derive(Subcommand)]
pub enum WorkflowCmd {
    /// Detection and health: package, queue, worker, tables, Waterline.
    Status {
        /// Site name (default: current directory's site).
        site: Option<String>,
        /// Skip `php artisan migrate:status` (it boots the app).
        #[arg(long)]
        no_probe: bool,
    },
    /// Show (or run) the queue worker command the docs call for.
    Up {
        site: Option<String>,
        /// Run the worker in the foreground.
        #[arg(long)]
        run: bool,
        /// Also write the suggested QUEUE_CONNECTION change to .env.
        #[arg(long)]
        apply_env: bool,
    },
    /// Plan .env changes for durable queues (diff only unless --write).
    Env {
        site: Option<String>,
        #[arg(long)]
        write: bool,
    },
    /// Open Waterline (/waterline), or print how to install it.
    Open { site: Option<String> },
    /// The standalone server (Docker-only): start steps and a `.test` proxy.
    ServerUrl {
        /// `.test` host to proxy to the server.
        #[arg(long, default_value = "workflow-server")]
        name: String,
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
}

/// `paddock minio <subcommand>`.
#[derive(Subcommand)]
pub enum MinioCmd {
    /// Bucket helpers.
    Bucket {
        #[command(subcommand)]
        cmd: BucketCmd,
    },
}

#[derive(Subcommand)]
pub enum BucketCmd {
    /// Create a bucket (3-63 of a-z, 0-9, `.`, `-`). Nothing happens if it already exists.
    Create {
        name: String,
        /// Service name (default: the only running MinIO).
        #[arg(long)]
        service: Option<String>,
    },
    /// List the buckets.
    List {
        #[arg(long)]
        service: Option<String>,
    },
}

/// `paddock redis <subcommand>`. Without `--port`, the instance a project's
/// `.env` (REDIS_HOST/REDIS_PORT) points at, else the first running one.
#[derive(Subcommand)]
pub enum RedisCmd {
    /// List the running Redis/Valkey instances.
    Instances,
    /// List keys (SCAN, never KEYS).
    Keys {
        /// Instance port (must be a running Paddock instance).
        #[arg(long)]
        port: Option<u16>,
        /// Site whose .env picks the instance (default: the current directory).
        #[arg(long)]
        site: Option<String>,
        /// Glob pattern, e.g. `user:*`.
        #[arg(long = "match")]
        r#match: Option<String>,
        /// Stop after this many keys.
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Show a key: type, TTL, size and the value (cut at 64 KB / 200 elements).
    Get {
        key: String,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        site: Option<String>,
    },
    /// Hit rate, memory, clients and key counts.
    Stats {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        site: Option<String>,
    },
    /// Delete a key.
    Del {
        key: String,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        site: Option<String>,
        /// Confirm the deletion.
        #[arg(long)]
        yes: bool,
    },
    /// Open the cache browser in your web browser (needs the daemon running).
    Open,
}

/// `paddock tinker <subcommand>`.
#[derive(Subcommand)]
pub enum TinkerCmd {
    /// The AI assistant backend (keys, streaming chat, project files).
    Ai {
        #[command(subcommand)]
        cmd: crate::commands::tinker_ai::AiCmd,
    },
    /// Manage the places Tinker can run code (ssh, docker, sail, kubectl, ...).
    Conn {
        #[command(subcommand)]
        command: crate::commands::tinker_conn::ConnCmd,
    },
    /// Run code in a site's application context and print structured results.
    Run(TinkerRunArgs),
    /// Print completions for the code before `--cursor`.
    Complete {
        site: Option<String>,
        #[arg(long)]
        conn: Option<String>,
        /// The code (default: stdin, so it never shows up in the process list).
        #[arg(long)]
        code: Option<String>,
        /// Cursor offset (default: end of code). Bytes for PHP, UTF-16 units otherwise.
        #[arg(long)]
        cursor: Option<usize>,
        /// A language id, or `auto` to detect it from the project.
        #[arg(long, default_value = "auto")]
        lang: String,
    },
    /// List the languages, which one a site would use, and what is installed.
    Languages { site: Option<String> },
    /// List drivers and which one each site selects (nothing is booted).
    Drivers { site: Option<String> },
    /// Show run history (`history clear` empties it).
    History {
        /// A site name, or `clear`.
        site: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Saved snippets.
    Snippet {
        #[command(subcommand)]
        cmd: TinkerSnippetCmd,
    },
    /// Trust a project: lets non-PHP runs boot and build it, and approves its
    /// paddock-tinker-driver.php for `--driver custom`.
    Trust {
        site: Option<String>,
        /// Accepted for compatibility.
        #[arg(long)]
        driver_file: bool,
        /// Skip the interactive confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Withdraw approval of a project's driver file.
    Untrust { site: Option<String> },
}

#[derive(Args)]
pub struct TinkerRunArgs {
    /// Site name or directory (default: the current directory).
    pub site: Option<String>,
    /// Run through a saved connection instead of locally.
    #[arg(long)]
    pub conn: Option<String>,
    /// Read the code from a file.
    #[arg(long, conflicts_with = "code")]
    pub file: Option<String>,
    /// The code to run (default: stdin).
    #[arg(long)]
    pub code: Option<String>,
    /// Driver id, or `auto` (PHP only).
    #[arg(long, default_value = "auto")]
    pub driver: String,
    /// Language: `auto` (from the project's files), php, python, javascript,
    /// typescript, ruby, go, rust, java, csharp, elixir, swift, lua, perl, bash, sql.
    #[arg(long, default_value = "auto")]
    pub lang: String,
    /// SQL only: allow statements that change data (default: read-only).
    #[arg(long, conflicts_with = "read_only")]
    pub write: bool,
    /// Print each event as one JSON line as it happens.
    #[arg(long)]
    pub stream: bool,
    /// Do not trace SQL queries.
    #[arg(long)]
    pub no_queries: bool,
    /// Per-run timeout in milliseconds.
    #[arg(long)]
    pub timeout: Option<u64>,
    /// Roll the default DB connection back and refuse write statements (Laravel).
    #[arg(long)]
    pub read_only: bool,
    /// Do not record this run in history.
    #[arg(long)]
    pub no_history: bool,
    /// Who is running this, recorded in history.
    #[arg(long, value_parser = ["cli", "ui", "mcp"])]
    pub source: Option<String>,
}

#[derive(Subcommand)]
pub enum TinkerSnippetCmd {
    /// List snippets.
    List {
        #[arg(long)]
        site: Option<String>,
    },
    /// Save (or overwrite) a snippet from --code, --file or stdin.
    Save {
        name: String,
        #[arg(long)]
        code: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        site: Option<String>,
        /// The snippet's language id (default: PHP).
        #[arg(long)]
        lang: Option<String>,
    },
    /// Print a snippet's code.
    Show { name: String },
    /// Delete a snippet.
    Delete { name: String },
    /// Import snippets from a JSON file.
    Import { file: String },
    /// Export all snippets as JSON (to FILE, else stdout).
    Export { file: Option<String> },
}

/// `paddock repo`. TARGET is a site name or a folder (default: the current one).
/// Anything that runs repository code asks first; `--approve` takes the token a
/// `--json` run printed.
#[derive(Subcommand)]
pub enum RepoCmd {
    /// Clone a git URL (https or ssh) and set it up as NAME.test.
    Clone {
        url: String,
        /// Folder to clone into (default: the current one).
        #[arg(long)]
        dir: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long = "no-secure")]
        no_secure: bool,
        #[arg(long = "no-open")]
        no_open: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Set up an existing checkout: runtimes, services, .env, dependencies, migrations, HTTPS.
    Setup {
        target: Option<String>,
        #[arg(long = "no-secure")]
        no_secure: bool,
        #[arg(long = "no-open")]
        no_open: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Start the site's services, dev server and queue worker.
    Start {
        target: Option<String>,
        /// Every site in this project.
        #[arg(long, conflicts_with = "target")]
        project: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Stop the site's dev server and queue worker.
    Stop {
        target: Option<String>,
        #[arg(long, conflicts_with = "target")]
        project: Option<String>,
        /// Also stop the database and Redis (other sites may use them).
        #[arg(long)]
        services: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// git pull (fast-forward only, clean tree), install, migrate, restart.
    Update {
        target: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Snapshot the local database, then wipe and reseed it.
    Reset {
        target: Option<String>,
        /// Don't ask before wiping.
        #[arg(long)]
        yes: bool,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// Run a command from `[actions]` in paddock.toml.
    Action {
        name: String,
        target: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long)]
        approve: Option<String>,
    },
    /// List a project's `[actions]`.
    Actions { target: Option<String> },
    /// Create a database on a service unless it exists (used by setup).
    #[command(hide = true)]
    EnsureDb { service: String, database: String },
}

#[derive(Debug, clap::Args)]
pub struct BoxCreate {
    /// Site name or project folder to copy. With --empty, the box's name.
    pub site: String,
    /// What the box is for; it answers on `<site>--<task>.test`.
    #[arg(required_unless_present = "empty", conflicts_with = "empty")]
    pub task: Option<String>,
    /// No site: a new, empty git workspace, named `empty--<name>`.
    #[arg(long)]
    pub empty: bool,
    /// Minutes until an agent's box is stopped.
    #[arg(long, hide = true)]
    pub minutes: Option<u64>,
    /// Only accept a site name, never a folder (what the API passes).
    #[arg(long, hide = true)]
    pub site_only: bool,
    /// off, allow (registries and model APIs) or open (any public host).
    #[arg(long, default_value = "allow")]
    pub net: String,
    /// Another host the allow-list lets through (`.example.com` for subdomains).
    #[arg(long = "allow-host")]
    pub allow_host: Vec<String>,
    /// Let the box reach a local model on this machine's port (e.g. 11434).
    #[arg(long)]
    pub model_port: Option<u16>,
    /// Install an agent in the image: claude, codex.
    #[arg(long)]
    pub agent: Vec<String>,
    /// copy (secret columns redacted), raw, or none.
    #[arg(long, default_value = "copy", value_parser = ["copy", "raw", "none"])]
    pub db: String,
    /// Keep this `.env` value in the box (repeatable).
    #[arg(long = "pass-env-key")]
    pub pass_env_key: Vec<String>,
    /// Command that serves the app on port 8000.
    #[arg(long)]
    pub serve: Option<String>,
    /// What the image has (default: detected; base with --empty).
    #[arg(long, value_parser = ["php", "node", "python", "ruby", "go", "rust", "base"])]
    pub runtime: Option<String>,
    #[arg(long)]
    pub runtime_version: Option<String>,
    /// Don't send the box's dumps, errors and mail to Paddock.
    #[arg(long)]
    pub no_capture: bool,
    #[arg(long, default_value = "2")]
    pub cpus: String,
    #[arg(long, default_value = "4g")]
    pub memory: String,
    /// Engine (default: `[boxes] backend` in config.toml, else Docker, else Podman).
    #[arg(long, value_parser = ["docker", "podman", "apple"])]
    pub backend: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum BoxCmd {
    /// Copy a site into a new box and start it.
    Create(BoxCreate),
    /// The boxes, and the agents running in them.
    #[command(alias = "ls")]
    List,
    /// Run a command in a box.
    Exec {
        name: String,
        /// Hand this variable of your shell to the command (e.g. ANTHROPIC_API_KEY).
        #[arg(long)]
        pass: Vec<String>,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Start an agent (or any command) in its own terminal inside the box.
    Agent {
        name: String,
        #[arg(long)]
        session: Option<String>,
        /// Hand this variable of your shell to the agent. Everything in the box can read it.
        #[arg(long)]
        pass: Vec<String>,
        #[arg(last = true, required = true)]
        cmd: Vec<String>,
    },
    /// Attach to an agent's terminal (a shell when none is running).
    Attach {
        name: String,
        session: Option<String>,
    },
    /// The app's output, or with --gateway what the box tried to reach.
    Logs {
        name: String,
        #[arg(long)]
        gateway: bool,
        #[arg(long, default_value_t = 200)]
        lines: usize,
    },
    /// What changed in the box.
    Diff {
        name: String,
        #[arg(long)]
        stat: bool,
    },
    /// Save the box's work as a branch in your repository. Never merges or pushes.
    Keep {
        name: String,
        #[arg(long)]
        branch: Option<String>,
        /// Empty boxes only: save to this folder, which must not exist yet.
        #[arg(long)]
        to: Option<std::path::PathBuf>,
    },
    /// Let agents (`paddock mcp --allow-boxes`) make boxes of a site. No site: list them.
    Allow {
        site: Option<String>,
        /// Also let an agent save its own box's work as a branch there.
        #[arg(long, requires = "site")]
        keep: bool,
    },
    /// Withdraw a site from agents.
    Deny { site: String },
    /// What agents did with boxes.
    Audit {
        #[arg(long, default_value_t = 100)]
        lines: usize,
    },
    /// Delete the box, its database and everything not kept.
    Discard {
        name: String,
        #[arg(long)]
        yes: bool,
    },
    /// Start a stopped box.
    Start { name: String },
    /// Kill switch: stop a box (or every box) now.
    #[command(alias = "kill")]
    Stop {
        name: Option<String>,
        #[arg(long)]
        all: bool,
    },
    /// Put the box's database back to how it started.
    DbReset { name: String },
}

#[derive(Subcommand)]
pub enum PodmanCmd {
    /// Is Podman installed, and is its machine running?
    Status,
    /// Start the Podman machine.
    Start {
        /// Machine name (default: Podman's default machine).
        machine: Option<String>,
    },
    /// List containers, running or not.
    Ps,
    /// List images.
    Images,
    /// List volumes.
    Volumes,
}

#[derive(Subcommand)]
pub enum PluginCmd {
    /// Start a new plugin folder to edit.
    New {
        /// Lowercase letters, digits and `-`.
        name: String,
        /// Where to create the folder (default: here).
        #[arg(long)]
        dir: Option<String>,
    },
    /// Copy a folder or clone a git URL. Runs nothing; the plugin stays off until approved.
    Install { source: String },
    /// Installed plugins and their state.
    List,
    /// Everything a plugin declares, its files and the hash you would approve.
    Info { name: String },
    /// Review and approve a plugin's current files, and turn it on.
    Approve {
        name: String,
        /// The hash `info` showed, for scripts and the app (otherwise you are asked).
        #[arg(long)]
        hash: Option<String>,
        /// Also accept its "read-only" MCP tools, so any MCP client may call them.
        #[arg(long)]
        read_only_mcp: bool,
    },
    /// Turn an approved plugin on.
    Enable { name: String },
    /// Turn a plugin off.
    Disable { name: String },
    /// Fetch the source again. Changed files need approving again.
    Update { name: String },
    /// Delete a plugin and its data.
    Remove { name: String },
    /// Run a plugin command (same as `paddock <plugin>:<command>`).
    Run {
        name: String,
        command: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print a plugin page's HTML.
    Page {
        name: String,
        id: String,
        #[arg(long)]
        site: Option<String>,
    },
    /// Create a project from a plugin template: `<plugin>:<template> <folder>`.
    Template { template: String, dest: String },
    /// Run scheduled jobs that are due (the daemon calls this every minute).
    #[command(hide = true)]
    Tick,
    /// Run an MCP tool; arguments as JSON on stdin.
    #[command(hide = true)]
    McpCall { name: String, tool: String },
}
