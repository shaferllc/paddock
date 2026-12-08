import "./style.css";
import { h, btn, kbd, skeleton, toast, tabs } from "./lib/dom";
import { icon } from "./lib/icons";
import { invalidate, initBackend, isMock, getHealth, onHealth, refreshHealth, startDaemon, friendly, has, run, IN_TAURI } from "./lib/api";
import { app, loadFailed } from "./lib/ctx";
import { openPalette, registerCommands, type Cmd } from "./lib/palette";
import { openNewSite } from "./lib/newsite";
import type { Screen, NavItem } from "./lib/types";
import { APP_NAME } from "./lib/brand";
import { dashboardScreens } from "./screens/dashboard";
import { siteScreens, sitesCache, primeSites, fixAllSites } from "./screens/sites";
import { toolScreens, exportSetup, importSetup } from "./screens/tools";
import { pickSite } from "./lib/ui";
import { runtimeScreens } from "./screens/runtimes";
import { serviceScreens } from "./screens/services";
import { databaseScreens, databasesCache, primeDatabases, addDatabase, copyFor, openWith, backupNow, setRunning } from "./screens/databases";
import { debugScreens } from "./screens/debug";
import { systemScreens, setTheme, cycleTheme, themePref } from "./screens/system";
import { extraScreens } from "./screens/shortcuts";
import { tinkerScreens } from "./screens/tinker";
import { devtoolsScreens } from "./screens/devtools";
import { walkthroughScreens } from "./screens/walkthrough";
import { initTour, commentHere } from "./screens/tour";
import { wordpressScreens } from "./screens/wpscreen";
import { boxScreens } from "./screens/boxes";
import { pluginScreens } from "./screens/plugins";

/** The whole sidebar. Everything else is a tab or a detail page inside one of these. */
const NAV: NavItem[] = [
  { id: "dashboard", title: "Dashboard", icon: "gauge", to: "dashboard" },
  { id: "sites", title: "Sites", icon: "globe", to: "sites" },
  { id: "runtimes", title: "Runtimes", icon: "cpu", to: "runtimes" },
  { id: "services", title: "Services", icon: "layers", to: "services" },
  { id: "databases", title: "Databases", icon: "db", to: "databases" },
  { id: "wordpress", title: "WordPress", icon: "pen", to: "wordpress" },
  { id: "tinker", title: "Tinker", icon: "php", to: "tinker" },
  { id: "sharing", title: "Sharing", icon: "share", to: "sharing" },
  { id: "debug", title: "Debug", icon: "bug", to: "mail" },
  { id: "ai", title: "AI", icon: "sparkle", to: "ai" },
  { id: "boxes", title: "Boxes", icon: "box", to: "boxes" },
  { id: "shortcuts", title: "Shortcuts", icon: "command", to: "shortcuts" },
  { id: "settings", title: "Settings", icon: "sliders", to: "settings" },
];
/** Old ids from earlier versions still resolve. */
const ALIAS: Record<string, string> = { php: "rt-php", node: "rt-node", mcp: "ai", debug: "mail" };
// Settings tabs read General, Backups, Advanced, About; Updates and History are pages under About and Advanced.
const [backupsScreen, ...toolPages] = toolScreens;
const settingsScreens = systemScreens.flatMap((s) => (s.id === "settings" ? [s, backupsScreen] : [s]));
const screens: Screen[] = [...dashboardScreens, ...siteScreens, ...runtimeScreens, ...serviceScreens, ...databaseScreens, ...wordpressScreens, ...boxScreens, ...tinkerScreens, ...debugScreens, ...devtoolsScreens, ...walkthroughScreens, ...extraScreens, ...settingsScreens, ...pluginScreens, ...toolPages];
let current = "";
let leave: (() => void)[] = [];
let token = 0;
const homeOf = (s?: Screen) => NAV.find((n) => n.id === s?.home);

const nav = h("nav", { class: "nav", "aria-label": "Sections" });
const main = h("main", { id: "main", tabindex: "-1" });
const crumbs = h("div", { class: "crumbs" });
const healthBtn = h("button", { type: "button", class: "health", "aria-live": "polite" });
const themeBtn = btn(null, () => cycleTheme(), { aria: "Switch theme", kind: "ghost" });
const isMac = /Mac|iPhone/.test(navigator.platform);

function mark() {
  return h("div", { class: "brand-mark", "aria-hidden": "true" }, icon("globe", 17));
}
function buildShell() {
  const root = document.getElementById("app")!;
  const side = h("aside", { class: "sidebar" },
    h("div", { class: "brand" }, mark(), h("div", { class: "brand-name" }, APP_NAME, h("small", {}, "Local sites, made simple"))),
    h("button", { type: "button", class: "search-trigger", onclick: () => openPalette(), "aria-label": "Search or run a command" },
      icon("search", 15), h("span", { class: "grow" }, "Search"), kbd(isMac ? "⌘" : "Ctrl", "K")),
    nav,
    h("div", { class: "side-foot" }, healthBtn));
  root.append(h("div", { class: "shell" }, side,
    h("div", { class: "main-col" }, h("div", { class: "topbar" }, crumbs, btn(null, () => commentHere(), { aria: "Comment on this page", title: `Comment on this page (${isMac ? "⌘⇧M" : "Ctrl+Shift+M"})`, icon: "pen", kind: "ghost" }), themeBtn), main)));
  healthBtn.addEventListener("click", () => go(getHealth().state === "down" ? "sites" : "doctor"));
}

function buildNav() {
  nav.replaceChildren(...NAV.map((n, i) => h("button", { type: "button", class: "nav-item", "data-id": n.id, "aria-current": n.id === screens.find((s) => s.id === current)?.home ? "page" : null, onclick: () => go(n.to) },
    icon(n.icon, 17), h("span", {}, n.title), i < 10 ? h("span", { class: "nav-key" }, `${isMac ? "⌘" : "Ctrl+"}${i}`) : null)));
}
function paintCrumbs() {
  const s = screens.find((x) => x.id === current);
  const hm = homeOf(s);
  const sub = s && hm && s.title !== hm.title ? s.title : "";
  crumbs.replaceChildren(...(hm ? [sub ? h("button", { type: "button", onclick: () => go(hm.to) }, hm.title) : h("b", {}, hm.title)] : []), ...(sub ? [icon("chevron", 12), h("b", {}, sub)] : []));
  document.title = `${sub || hm?.title || ""} · ${APP_NAME}`;
}
function paintHealth(hh = getHealth()) {
  const label = hh.state === "up" ? "Running" : hh.state === "down" ? "Not running" : "Checking";
  const sub = hh.state === "up" ? [hh.version && `v${hh.version}`, hh.uptime && `up ${hh.uptime}`].filter(Boolean).join(" · ") || "All good" : hh.state === "down" ? "Click to fix" : "...";
  healthBtn.setAttribute("aria-label", `${APP_NAME} is ${label.toLowerCase()}. ${sub}`);
  healthBtn.replaceChildren(h("i", { class: `pulse ${hh.state}` }), h("div", { class: "txt" }, h("b", {}, label), h("small", {}, sub)), icon("chevron", 14));
}

async function go(rawId: string) {
  const id = ALIAS[rawId] ?? rawId;
  const s = screens.find((x) => x.id === id && !x.hidden) ?? screens[0];
  const my = ++token;
  leave.forEach((f) => f()); leave = [];
  const changed = current !== s.id;
  // Navigating closes the site drawer; a plain refresh of the same page (after a switch in the drawer) keeps it open.
  if (changed) document.querySelectorAll<HTMLDialogElement>("dialog.dlg[open]").forEach((d) => d.close());
  current = s.id;
  if (location.hash !== `#/${s.id}`) history.replaceState(null, "", `#/${s.id}`);
  nav.querySelectorAll(".nav-item").forEach((b) => (b.getAttribute("data-id") === s.home ? b.setAttribute("aria-current", "page") : b.removeAttribute("aria-current")));
  paintCrumbs();
  if (changed) { main.replaceChildren(h("div", { class: "view" }, skeleton())); main.scrollTop = 0; }
  const wrap = (view: Node) => {
    const sibs = screens.filter((x) => x.home === s.home && x.tab && !x.hidden);
    const parent = s.parent ? screens.find((x) => x.id === s.parent) : undefined;
    return h("div", { class: "view" },
      parent ? h("div", { class: "view-top" }, btn(`Back to ${parent.tab ?? parent.title}`, () => go(parent.id), { icon: "chevron", kind: "ghost", small: true })) : null,
      sibs.length > 1 && s.tab ? (() => { const t = tabs(sibs.map((x) => ({ id: x.id, label: x.tab! })), s.id, (tid) => go(tid)); t.classList.add("view-tabs"); return t; })() : null,
      view);
  };
  try {
    const view = await s.render();
    if (my !== token) return; // user navigated away mid-load
    main.replaceChildren(wrap(view));
  } catch (e) {
    if (my !== token) return;
    main.replaceChildren(wrap(loadFailed(e, () => go(id))));
  }
}
app.go = (id) => go(id);
app.reload = () => { invalidate(); go(current); };
app.onLeave = (fn) => leave.push(fn);

/* ---- command palette sources ---------------------------------------------- */
const startIt = async () => { try { await startDaemon(); toast(`${APP_NAME} started`); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } };
registerCommands((): Cmd[] => screens.filter((s) => !s.hidden).map((s) => ({ id: `go-${s.id}`, label: `Go to ${s.title}`, group: "Go to", icon: s.icon, hint: homeOf(s)?.title, keywords: `${s.title} ${s.tab ?? ""} ${s.keywords ?? ""}`, run: () => go(s.id) })));
registerCommands((): Cmd[] => [
  { id: "new-site", label: "New site", group: "Actions", icon: "plus", hint: `${isMac ? "⌘" : "Ctrl+"}N`, keywords: "create project laravel wordpress php static node vite start", run: () => openNewSite() },
  { id: "link", label: "Add an existing folder", group: "Actions", icon: "folder", keywords: "link project folder park site existing", run: () => openNewSite("existing") },
  { id: "daemon-start", label: `Start ${APP_NAME}`, group: "Actions", icon: "play", keywords: "daemon dpld launch service", run: startIt },
  { id: "daemon-restart", label: `Restart ${APP_NAME}`, group: "Actions", icon: "refresh", keywords: "daemon dpld service", run: async () => { try { await run(["restart"]); toast(`${APP_NAME} restarted`); refreshHealth(); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } } },
  { id: "refresh", label: "Refresh this page", group: "Actions", icon: "refresh", run: () => app.reload() },
  { id: "doctor-run", label: "Check my setup", group: "Actions", icon: "pulse", keywords: "doctor health diagnose problems", run: () => go("doctor") },
  { id: "health-fix", label: "Fix site problems", group: "Actions", icon: "wrench", keywords: "health php extension service fix safe sites", run: () => fixAllSites() },
  { id: "snapshot-now", label: "Take a snapshot of a site", group: "Actions", icon: "download", keywords: "backup database env snapshot", run: () => withSite("Take a snapshot", "Snapshot", (n) => run(["snapshot", "create", n]).then(() => toast(`Snapshot of ${n} saved`))) },
  { id: "site-server", label: "Reverb, queue and scheduler for a site", group: "Actions", icon: "bolt", keywords: "websockets horizon workers cron schedule jobs failed", run: () => withSite("Server tools", "Open", (n) => app.openSite(n, "server")) },
  { id: "site-debug", label: "Capture requests or test on a phone", group: "Actions", icon: "bug", keywords: "requests replay device phone qr lan", run: () => withSite("Debug a site", "Open", (n) => app.openSite(n, "debug")) },
  { id: "site-restore", label: "Restore a snapshot", group: "Actions", icon: "refresh", keywords: "backup rollback database", run: () => withSite("Restore a snapshot", "Open", (n) => app.openSite(n, "backups")) },
  { id: "device-off", label: "Turn off phone testing", group: "Actions", icon: "stop", keywords: "device lan helper", run: () => run(["device", "off"]).then(() => toast("Phone testing is off")).catch((e) => toast(friendly(e).message, "bad")) },
  { id: "setup-export", label: "Export my setup", group: "Actions", icon: "upload", keywords: "backup move mac machine config", run: () => exportSetup() },
  { id: "setup-import", label: "Import a setup", group: "Actions", icon: "download", keywords: "restore move mac machine config", run: () => importSetup() },
  { id: "update-check", label: "Check for updates", group: "Actions", icon: "download", keywords: "upgrade version release whats new changelog", run: () => go("updates") },
  { id: "theme", label: "Switch light or dark", group: "Actions", icon: "moon", hint: themePref(), keywords: "theme dark light appearance", run: () => cycleTheme() },
  { id: "theme-dark", label: "Use dark theme", group: "Actions", icon: "moon", run: () => setTheme("dark") },
  { id: "theme-light", label: "Use light theme", group: "Actions", icon: "sun", run: () => setTheme("light") },
]);
// Databases: start, stop, copy, open and back up any instance from the palette.
registerCommands((): Cmd[] => [
  { id: "db-add", label: "Add a database version", group: "Databases", icon: "plus", keywords: "postgres mysql mariadb redis valkey mongodb install new instance dbngin", run: () => addDatabase() },
  { id: "db-open", label: "Show databases", group: "Databases", icon: "db", keywords: "postgres mysql instances import external dbngin", run: () => go("databases") },
]);
registerCommands((): Cmd[] => databasesCache().flatMap((s) => {
  const sql = ["postgres", "mysql", "mariadb"].includes(s.engine);
  const hint = `${s.engine} :${s.port}`;
  const kw = `${s.engine} ${s.version ?? ""} database ${s.port}`;
  return [
    ...(s.external ? [] : [s.running
      ? { id: `db-stop-${s.name}`, label: `Stop ${s.name}`, group: "Databases", icon: "stop", hint, keywords: kw, run: () => setRunning(s.name, false) }
      : { id: `db-start-${s.name}`, label: `Start ${s.name}`, group: "Databases", icon: "play", hint, keywords: kw, run: () => setRunning(s.name, true) }]),
    { id: `db-env-${s.name}`, label: `Copy .env settings for ${s.name}`, group: "Databases", icon: "copy", hint, keywords: `${kw} DB_HOST DB_PORT DB_USERNAME`, run: () => copyFor(s.name, "env") },
    { id: `db-url-${s.name}`, label: `Copy connection string for ${s.name}`, group: "Databases", icon: "link", hint, keywords: `${kw} url dsn`, run: () => copyFor(s.name, "url") },
    ...(s.running ? [{ id: `db-gui-${s.name}`, label: `Open ${s.name} in a database app`, group: "Databases", icon: "external", hint, keywords: `${kw} tableplus sequel ace dbeaver postico compass redis insight gui`, run: () => openWith(s.name) }] : []),
    ...(sql && s.running ? [{ id: `db-backup-${s.name}`, label: `Back up ${s.name} now`, group: "Databases", icon: "download", hint, keywords: `${kw} snapshot dump`, run: () => backupNow(s.name) }] : []),
  ];
}));
registerCommands((): Cmd[] => sitesCache().flatMap((s) => [
  { id: `site-${s.name}`, label: `Site: ${s.name}`, group: "Sites", icon: "globe", hint: s.host, keywords: `${s.framework ?? ""} ${(s.tags ?? []).join(" ")}`, run: () => app.openSite(s.name) },
  { id: `open-${s.name}`, label: `Open ${s.host} in browser`, group: "Sites", icon: "external", keywords: "browser visit", run: () => run(["open", s.name]).catch((e) => toast(friendly(e).message, "bad")) },
]));
// Deep links into a site's tabs. Only sites that can run workers get them, so the list stays short.
registerCommands((): Cmd[] => sitesCache().filter((s) => s.queue).flatMap((s) => [
  { id: `server-${s.name}`, label: `${s.name}: Reverb, queue, scheduler`, group: "Sites", icon: "bolt", keywords: "server websockets horizon workers cron jobs", run: () => app.openSite(s.name, "server") },
  { id: `backups-${s.name}`, label: `${s.name}: Backups`, group: "Sites", icon: "download", keywords: "snapshot restore template", run: () => app.openSite(s.name, "backups") },
]));
/** Palette actions that need a site: ask which one, then do the thing. */
async function withSite(title: string, confirm: string, fn: (name: string) => unknown) {
  const sites = sitesCache();
  if (!sites.length) { toast("Add a site first.", "bad"); return; }
  const name = await pickSite({ title, sites, confirm });
  if (name) try { await fn(name); } catch (e) { toast(friendly(e).message, "bad"); }
}

document.addEventListener("keydown", (e) => {
  const mod = e.metaKey || e.ctrlKey;
  if (!mod) return;
  if (e.key.toLowerCase() === "k") { e.preventDefault(); openPalette(); }
  else if (e.key === ",") { e.preventDefault(); go("settings"); }
  else if (e.key.toLowerCase() === "n" && !e.shiftKey && !e.altKey) { e.preventDefault(); openNewSite(); }
  else if (/^[0-9]$/.test(e.key)) { const n = NAV[Number(e.key)]; if (n) { e.preventDefault(); go(n.to); } }
});

/* ---- boot ------------------------------------------------------------------ */
(async () => {
  await initBackend();
  if (!IN_TAURI && !isMock()) {
    document.getElementById("app")!.append(h("p", { style: "padding:24px" }, `Open this in the ${APP_NAME} desktop app.`));
    return;
  }
  buildShell();
  initTour(screens);
  await Promise.all(screens.filter((s) => s.needs).map(async (s) => { if (!(await has(s.needs!))) s.hidden = true; }));
  const want = ALIAS[location.hash.replace(/^#\//, "")] ?? location.hash.replace(/^#\//, "");
  current = screens.some((s) => s.id === want && !s.hidden) ? want : "dashboard";
  buildNav();
  onHealth((x) => paintHealth(x));
  paintHealth();
  refreshHealth().then(() => { go(current); primeSites(); primeDatabases(); });
  // Poll fast while visible, slowly while hidden, and re-check the instant the window
  // comes back: a restart while the window was in the background used to leave a stale "stopped".
  window.setInterval(() => refreshHealth(), 6000);
  window.addEventListener("focus", () => refreshHealth());
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refreshHealth(); });
  window.addEventListener("hashchange", () => { const id = location.hash.replace(/^#\//, ""); if (id && id !== current) go(id); });
  setTheme(themePref(), false);
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => themePref() === "system" && setTheme("system", false));
})();
