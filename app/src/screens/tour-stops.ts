/**
 * The guided tour, as data: every screen, tab, drawer, important dialog and daemon web page.
 * Adding a route, tab or daemon page without a stop here fails tests (tests/tour.spec.ts, walkthrough.rs).
 *
 * Rule: a step only navigates or opens. Never press anything that creates, changes, deletes, shares
 * or installs, and never open a confirm dialog (it focuses the confirm button, so Enter would act).
 */
export type TourStep =
  | { site: string }          // open the sample site's drawer on this tab id
  | { button: RegExp }        // press an opener, matched against its aria-label or text
  | { press: string }         // press the first element matching this selector
  | { tab: string }           // select a tab by label
  | { see: string }           // scroll a heading or row into view
  | { call: "newsite" | "existing" | "clone" | "palette" | "openin" | "admin" };

export interface TourStop {
  id: string; group: string; title: string; look: string;
  /** Screen id from the app's router. */
  route: string;
  open?: TourStep[];
  /** A daemon web page, opened in its own window beside the panel. */
  tool?: string;
  /** What has to exist for the steps to work; shown when they can't. */
  needs?: string;
}

type Extra = Pick<TourStop, "open" | "tool" | "needs">;
const s = (group: string, id: string, route: string, title: string, look: string, extra: Extra = {}): TourStop => ({ id, group, route, title, look, ...extra });

const row = ".lrow button.row-main";
const drawer = (tab: string, id: string, title: string, look: string, then: TourStep[] = [], needs = "a site"): TourStop =>
  s("Site panel", id, "sites", title, look, { open: [{ site: tab }, ...then], needs });
const wp = (tab: string, look: string) => s("WordPress", `wp-${tab.toLowerCase()}`, "wordpress", `WordPress panel: ${tab}`, look, { open: [{ button: /^Manage / }, { tab }], needs: "a WordPress site" });
const tool = (id: string, title: string, look = "Layout, wording, empty state. Is it obvious what to do first?") => s("Debug tool windows", `tool-${id}`, "devtools", title, look, { tool: id, needs: "the daemon running, in the desktop app" });
const tune = (tab: string, look: string) => s("Settings", `tuning-${tab.split(" ")[0].toLowerCase()}`, "tuning", `Performance: ${tab}`, look, { open: [{ tab }] });
const mail = (tab: string, look: string) => s("Debug", `mail-${tab.toLowerCase()}`, "mail", `Mail message: ${tab}`, look, { open: [{ tab }], needs: "a captured email" });

export const TOUR: TourStop[] = [
  s("Sites", "sites", "sites", "Sites list", "One header, search, sort (Recently used or Name), pin stars, grouping, per-row controls. Could you find a site fast?"),
  s("Sites", "health-banner", "sites", "Health banner and Fix", "The header chip (it filters) and row 'Fix' buttons. Is it clear what a fix will change before you press it?", { open: [{ see: "to look at" }], needs: "a site with a health warning" }),
  s("Sites", "project-overview", "sites", "Project overview", "Every site in one project with its environments.", { open: [{ button: /^Overview of / }], needs: "a site in a project" }),
  s("Sites", "new-site", "sites", "New site: templates", "The template gallery: grouping, search, names.", { open: [{ call: "newsite" }] }),
  s("Sites", "new-site-form", "sites", "New site: details", "The form after picking a template. Do not press Create.", { open: [{ call: "newsite" }, { press: ".stack-card" }] }),
  s("Sites", "add-existing", "sites", "Add an existing folder", "Linking a folder you already have.", { open: [{ call: "existing" }, { tab: "Use an existing folder" }] }),
  s("Sites", "new-tab", "sites", "New site: Create new tab", "Switching between the two ways of adding a site.", { open: [{ call: "existing" }, { tab: "Create new" }] }),
  s("Sites", "clone", "sites", "Clone repo", "URL, folder and what it promises to show you.", { open: [{ call: "clone" }] }),
  s("Sites", "sail", "sites", "Import from Sail", "Folder, preview and what it promises. Do not press Import.", { open: [{ button: /^Import from Sail$/ }] }),
  s("Sites", "open-in", "sites", "Open in…", "Editors, terminals and database apps listed for a site.", { open: [{ call: "openin" }], needs: "a site" }),
  s("Sites", "proxies", "proxies", "Hostnames", "Adding a name for an app on a port."),
  s("Sites", "import", "import", "Import", "What it offers from Valet and others."),
  s("Dashboard", "dashboard", "dashboard", "Dashboard", "Can you tell at a glance what is running, what is wrong and where to click next? Try it narrow too."),

  drawer("overview", "site-overview", "Overview", "Status, HTTPS, PHP, project commands, links."),
  drawer("overview", "site-health", "Overview: Health and fixes", "Findings and their Fix / Copy command buttons.", [{ see: "Health" }]),
  drawer("overview", "site-why", "Why won't it start?", "The diagnosis and the fixes it offers.", [{ button: /^Why won't it start\?$/ }]),
  drawer("server", "site-server", "Server", "Runtimes, Reverb, queue, scheduler, workflows."),
  drawer("server", "site-extensions", "Server: PHP extensions", "Per-site extension switches.", [{ see: "PHP extensions" }], "a PHP site"),
  drawer("server", "site-ini", "Server: PHP settings", "Per-site php.ini values.", [{ see: "PHP settings" }], "a PHP site"),
  drawer("server", "site-wire", "Connect to services (preview)", "The planned .env changes. Nothing is written unless you press Write.", [{ button: /^Preview$/ }], "a PHP site and a running service"),
  drawer("server", "site-failed", "Failed jobs", "Failed job list and its Retry / Delete buttons.", [{ button: /^Failed jobs/ }], "a site with a queue"),
  drawer("server", "site-reverb-log", "Reverb and queue logs", "The log window (Reverb's; the queue log looks the same).", [{ button: /^Log$/ }], "a site running Reverb or a queue"),
  drawer("server", "site-workers", "Server: Workers", "Custom workers and the Stripe listener.", [{ see: "Workers" }]),
  drawer("server", "site-worker-add", "Add a worker", "Name and command. Do not press Add.", [{ button: /^Add worker$/ }]),
  drawer("server", "site-worker-log", "Worker log", "One worker's output.", [{ button: /\S log$/ }], "a custom worker"),
  drawer("debug", "site-debug", "Debug", "Request capture, phone testing, access log."),
  drawer("debug", "site-request", "Captured request", "Headers, body and Replay. Do not replay.", [{ press: '[role=button][aria-label^="GET "], [role=button][aria-label^="POST "]' }], "request capture turned on and one captured request"),
  drawer("backups", "site-backups", "Backups", "Snapshots, schedule, templates."),
  drawer("backups", "site-restore", "Restore a snapshot", "The choices before restoring. Do not press Restore.", [{ button: /^Restore$/ }], "a snapshot"),
  drawer("tools", "site-tools", "Share & tools", "Public link, dev server, Xdebug, framework tools."),
  drawer("worktrees", "site-branches", "Branches", "Git worktrees served per branch."),
  drawer("deploy", "site-deploy", "Deploy", "Targets and history.", [], "a Paddock build with deploy"),
  drawer("plugins", "site-plugins", "Plugins", "Pages that plugins add to a site.", [], "an enabled plugin with a site page"),

  s("Runtimes", "runtimes", "runtimes", "Runtimes", "The list of languages and what each row says."),
  s("Runtimes", "rt-install", "rt-python", "Install a version", "The version picker for a managed runtime. Do not press Install.", { open: [{ button: /^Install a version$/ }] }),
  s("Runtimes", "rt-php", "rt-php", "PHP versions", "Default, install, upgrade, repair."),
  s("Runtimes", "php-extensions", "rt-php", "PHP extensions dialog", "Extension list and switches.", { open: [{ button: /^Extensions for PHP / }], needs: "an installed PHP" }),
  s("Runtimes", "php-ext-check", "rt-php", "PHP extension check", "What the check reports.", { open: [{ button: /^Extensions for PHP / }, { button: /^Run the check$/ }], needs: "an installed PHP" }),
  s("Runtimes", "php-ini", "rt-php", "PHP settings for every site", "The php.ini editor. Are the common values easy?", { open: [{ see: "PHP settings for every site" }] }),
  ...(["node:Node.js", "rust:Rust", "go:Go", "python:Python", "ruby:Ruby", "java:Java", "bun:Bun", "deno:Deno", "dotnet:.NET", "elixir:Elixir", "laravel:Laravel Installer"].map((x) => {
    const [id, name] = x.split(":");
    return s("Runtimes", `rt-${id}`, `rt-${id}`, name, "Installed versions, install and pin. Anything confusing or missing?");
  })),

  s("Services", "services", "services", "Services", "Grouping, status, switches."),
  s("Services", "service-add", "services", "Add a service", "The engine list.", { open: [{ button: /^Add a service$/ }] }),
  s("Services", "service-version", "services", "Add a service: version", "Name, version, port. Do not press Add.", { open: [{ button: /^Add a service$/ }, { press: `dialog ${row}` }] }),
  s("Services", "service-detail", "services", "Service detail", "Connection settings and actions.", { open: [{ press: row }], needs: "a service" }),
  s("Services", "ollama-models", "services", "Ollama models", "Downloaded models and pulling another. Do not pull.", { open: [{ button: /^ollama$/ }, { button: /^Models/ }], needs: "a running Ollama service" }),
  s("Services", "podman", "podman", "Podman", "Machine, containers, images, volumes."),

  s("Databases", "databases", "databases", "Database instances", "Every database, its switch and port."),
  s("Databases", "db-add", "databases", "Add a database", "The engine picker.", { open: [{ button: /^Add a database$/ }] }),
  s("Databases", "db-add-version", "databases", "Add a database: version", "Version and name. Do not press Add and start.", { open: [{ button: /^Add a database$/ }, { press: `dialog ${row}` }] }),
  s("Databases", "db-detail", "databases", "Database detail", "Connection string, apps, backups, upgrade.", { open: [{ press: row }], needs: "a database" }),
  ...(["Restore a backup", "Import a .sql or .dump file", "Export a dump", "Upgrade version"].map((name) =>
    s("Databases", `db-${name.split(" ")[0].toLowerCase()}`, "databases", name, name === "Upgrade version" ? "The choices and warnings. With no newer version installed you only get a message. Do not run it." : "The dialog's choices and warnings. Do not run it.", { open: [{ press: row }, { button: new RegExp(`^${name.replace(/\./g, "\\.")}`) }], needs: "a running SQL database" }))),
  s("Databases", "db-schemas", "db-schemas", "Schemas", "Databases inside a server."),

  s("WordPress", "wordpress", "wordpress", "WordPress", "Site list and what each one reports."),
  wp("Overview", "Versions, health, wp-admin, cron."),
  wp("Plugins", "Plugin list and update notices."),
  wp("Themes", "Theme list."),
  wp("Users", "User list."),

  s("Tinker", "tinker", "tinker", "Tinker", "Editor, language and site pickers, output."),
  s("Tinker", "tinker-output", "tinker", "Output and its tabs", "Run something harmless yourself, then judge the output panel and its tabs. The tour never runs code."),
  s("Tinker", "tinker-snippets", "tinker", "Snippets", "Saved code.", { open: [{ button: /^Snippets$/ }] }),
  s("Tinker", "tinker-history", "tinker", "History", "Recent runs.", { open: [{ button: /^History$/ }] }),
  s("Tinker", "tinker-settings", "tinker", "Tinker settings", "What you can change.", { open: [{ button: /^Tinker settings$/ }] }),

  s("Sharing", "sharing", "sharing", "Sharing: Jetty", "Starting a public link. Do not press Start sharing.", { open: [{ tab: "Jetty" }], needs: "a linked site" }),
  s("Sharing", "sharing-quick", "sharing", "Sharing: Cloudflare quick", "The quick tunnel form and help.", { open: [{ tab: "Cloudflare quick" }], needs: "a linked site" }),
  ...["ngrok", "Expose", "Pinggy"].map((name) => s("Sharing", `sharing-${name.toLowerCase()}`, "sharing", `Sharing: ${name}`, "The form and help for this provider. Do not press Start sharing.", { open: [{ tab: name }], needs: "a linked site" })),
  s("Sharing", "sharing-log", "sharing", "Tunnel log", "A shared site's tunnel output.", { open: [{ button: /^Logs for / }], needs: "a shared site" }),
  s("Sharing", "sharing-named", "sharing", "Sharing: Cloudflare named", "The named tunnel form and help.", { open: [{ tab: "Cloudflare named" }], needs: "a linked site" }),

  s("Debug", "mail", "mail", "Mail", "Inbox, message view, toolbar."),
  mail("HTML", "The rendered message and blocked images."),
  mail("Text", "The plain-text part."),
  mail("Source", "Raw source."),
  mail("Headers", "Header table."),
  s("Debug", "mail-spam", "mail", "Spam score", "The score and rules.", { open: [{ button: /^Spam score$/ }], needs: "a captured email" }),
  s("Debug", "mail-links", "mail", "Check links", "The warning before links are visited. Do not press Check.", { open: [{ button: /^Check links$/ }], needs: "a captured email" }),
  s("Debug", "mail-forward", "mail", "Forward email", "Forwarding form. Do not send.", { open: [{ button: /^Forward…$/ }], needs: "a captured email" }),
  s("Debug", "sms", "sms", "SMS", "Captured text messages."),
  s("Debug", "dumps", "dumps", "Dumps", "Live dumps, filters, pause."),
  s("Debug", "logs", "logs", "Logs", "Request log and filter."),
  s("Debug", "devtools", "devtools", "Debug tools", "The cards. Do the descriptions tell the tools apart?"),
  s("Debug", "walkthrough", "walkthrough", "Debug walkthrough", "The step-by-step checklist."),

  s("AI", "ai", "ai", "AI", "Connecting assistants over MCP."),
  s("Boxes", "boxes", "boxes", "Boxes", "The list and the empty state."),
  s("Boxes", "box-new", "boxes", "New box", "Site, network, database choices. Do not press Create.", { open: [{ button: /^New box$/ }] }),
  s("Boxes", "box-detail", "boxes", "Box detail", "Agent command, changes, stop, discard.", { open: [{ press: row }], needs: "a box" }),
  s("Boxes", "box-diff", "boxes", "Box changes", "The diff view.", { open: [{ press: row }, { button: /^Show changes$/ }], needs: "a box" }),

  s("Boxes", "box-output", "boxes", "Box app output", "The box's app log.", { open: [{ press: row }, { button: /^App output$/ }], needs: "a box" }),
  s("Boxes", "box-network", "boxes", "Box network activity", "What the box tried to reach.", { open: [{ press: row }, { button: /^Network activity$/ }], needs: "a box" }),
  s("Shortcuts", "shortcuts", "shortcuts", "Shortcuts", "Is every shortcut you want listed?"),
  s("Shortcuts", "palette", "shortcuts", "Command palette", "Search for what you do most. Does it come up?", { open: [{ call: "palette" }] }),

  s("Settings", "settings", "settings", "General", "Theme and startup."),
  s("Settings", "plugins", "plugins", "Plugins", "Installed plugins and their state."),
  s("Settings", "plugin-install", "plugins", "Install a plugin", "Source field and warning. Do not press Install.", { open: [{ button: /^Install plugin$/ }] }),
  s("Settings", "plugin-review", "plugins", "Review a plugin", "What it declares. Do not approve.", { open: [{ button: /^Review$/ }], needs: "a plugin waiting for approval" }),
  s("Settings", "plugin-page", "plugins", "Plugin page", "A page a plugin adds.", { open: [{ button: /^Disk history$/ }], needs: "an enabled plugin with a page (the example disk-report)" }),
  s("Settings", "backups", "backups", "Backups", "Snapshots, templates, export and import."),
  s("Settings", "import-setup", "backups", "Import a setup", "The preview-first import.", { open: [{ button: /^Import…$/ }] }),
  s("Settings", "advanced", "advanced", "Advanced", "Restart, repair, domains. Do not press them."),
  s("Settings", "tuning", "tuning", "Performance: FPM pools", "Pool stats.", { open: [{ tab: "FPM pools" }] }),
  s("Settings", "fpm-slow", "tuning", "Slow-request log", "The slow requests window.", { open: [{ tab: "FPM pools" }, { button: /^Show slow-request log$/ }] }),
  tune("Octane", "Octane servers."),
  tune("Dev servers", "Running dev servers."),
  tune("Xdebug", "Per-site step debugging."),
  tune("Profiler", "SPX profiler switches."),
  tune("Preload", "Opcache preload."),
  s("Settings", "doctor", "doctor", "Health check and fixes", "Every check, and what 'Fix safe problems' would do. Do not press it unless you mean to."),
  s("Settings", "setup", "setup", "Set up", "The one-time system setup."),
  s("Settings", "admin", "setup", "Mac password step", "The explanation before the password. Close it; do not continue.", { open: [{ call: "admin" }] }),
  s("Settings", "history", "history", "History", "Daemon starts and crashes."),
  s("Settings", "about", "about", "About", "Version and paths."),
  s("Settings", "updates", "updates", "Updates", "Channel, check, what's new."),

  tool("hub", "Tool hub", "The daemon's front page (/)."),
  tool("dashboard", "Web dashboard", "The browser dashboard. It asks for the API token."),
  tool("queries", "Query inspector"), tool("exceptions", "Exceptions"), tool("logs", "Live logs"), tool("performance", "Performance"),
  tool("webhooks", "Webhooks"), tool("mocks", "API mocks"), tool("requests", "Requests"), tool("timeline", "Request timeline"),
  tool("debugger", "Debugger"), tool("queues", "Queues"), tool("dumps-view", "Dumps"), tool("mail", "Mail"), tool("frontend", "Frontend"),
  tool("loadtest", "Load test"), tool("traces", "Traces"), tool("cron", "Cron monitor"), tool("pulse", "Pulse"), tool("lighthouse", "Page speed"),
  tool("api", "API client"), tool("processes", "Processes"), tool("flags", "Feature flags"), tool("snapshots", "Snapshots"),
  tool("database", "Database"), tool("storage", "Storage"), tool("outbound", "Outbound"), tool("redis", "Redis"), tool("tinker", "Web Tinker"),
];
