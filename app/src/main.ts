import "./style.css";
import { h, btn, kbd, skeleton, toast } from "./lib/dom";
import { icon } from "./lib/icons";
import { initBackend, isMock, getHealth, onHealth, refreshHealth, startDaemon, friendly, has, IN_TAURI } from "./lib/api";
import { app, loadFailed } from "./lib/ctx";
import { openPalette, registerCommands, type Cmd } from "./lib/palette";
import type { Screen } from "./lib/types";
import { siteScreens, sitesCache, primeSites } from "./screens/sites";
import { runtimeScreens } from "./screens/runtimes";
import { serviceScreens } from "./screens/services";
import { debugScreens } from "./screens/debug";
import { systemScreens, setTheme, cycleTheme, themePref } from "./screens/system";

const GROUPS = ["Sites", "Runtimes", "Services", "Debug", "System"] as const;
const screens: Screen[] = [...siteScreens, ...runtimeScreens, ...serviceScreens, ...debugScreens, ...systemScreens];
let current = "";
let leave: (() => void)[] = [];
let token = 0;

const nav = h("nav", { class: "nav", "aria-label": "Sections" });
const main = h("main", { id: "main", tabindex: "-1" });
const crumbs = h("div", { class: "crumbs" });
const healthBtn = h("button", { type: "button", class: "health", "aria-live": "polite" });
const downBanner = h("div", { class: "banner-down", role: "alert", hidden: true });
const themeBtn = btn(null, () => cycleTheme(), { aria: "Switch theme", kind: "ghost" });

function mark() {
  return h("div", { class: "brand-mark", "aria-hidden": "true" }, icon("globe", 17));
}
function buildShell() {
  const root = document.getElementById("app")!;
  const side = h("aside", { class: "sidebar" },
    h("div", { class: "brand" }, mark(), h("div", { class: "brand-name" }, "dply local", h("small", {}, "*.test, served"))),
    h("button", { type: "button", class: "search-trigger", onclick: () => openPalette(), "aria-label": "Open command palette" },
      icon("search", 15), h("span", { class: "grow" }, "Search or run..."), kbd(isMac ? "⌘" : "Ctrl", "K")),
    nav,
    h("div", { class: "side-foot" }, healthBtn));
  root.append(h("div", { class: "shell" }, side,
    h("div", { class: "main-col" },
      h("div", { class: "topbar" }, crumbs, themeBtn, btn("Command", () => openPalette(), { icon: "command", small: false })),
      downBanner, main)));
  healthBtn.addEventListener("click", () => (getHealth().state === "down" ? go("settings") : go("doctor")));
}
const isMac = /Mac|iPhone/.test(navigator.platform);

function buildNav() {
  nav.replaceChildren();
  for (const g of GROUPS) {
    const items = screens.filter((s) => s.group === g && !s.hidden);
    if (!items.length) continue;
    nav.append(h("div", { class: "nav-group" }, h("h2", {}, g),
      items.map((s) => h("button", { type: "button", class: "nav-item", "data-id": s.id, "aria-current": s.id === current ? "page" : null, onclick: () => go(s.id) },
        icon(s.icon, 16), h("span", {}, s.title)))));
  }
}
function paintCrumbs() {
  const s = screens.find((x) => x.id === current);
  crumbs.replaceChildren(s ? h("span", {}, s.group) : "", icon("chevron", 12), h("b", {}, s?.title ?? ""));
  document.title = `${s?.title ?? "dply local"} · dply local`;
}
function paintHealth(hh = getHealth()) {
  const label = hh.state === "up" ? "Daemon running" : hh.state === "down" ? "Daemon stopped" : "Checking daemon";
  const sub = hh.state === "up" ? [hh.version && `v${hh.version}`, hh.uptime && `up ${hh.uptime}`].filter(Boolean).join(" · ") : hh.state === "down" ? "Click to fix" : "...";
  healthBtn.setAttribute("aria-label", `${label}. ${sub}`);
  healthBtn.replaceChildren(h("i", { class: `pulse ${hh.state}` }), h("div", { class: "txt" }, h("b", {}, label), h("small", {}, sub)), icon("chevron", 14));
  const down = hh.state === "down";
  downBanner.hidden = !down;
  if (down) {
    downBanner.replaceChildren(icon("power", 16), h("span", {}, "dpld isn't running, so live data is unavailable. Doctor and PHP still work."),
      h("span", { style: "flex:1" }), btn("Start daemon", async () => {
        try { await startDaemon(); toast("Daemon started"); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); }
      }, { kind: "primary", small: true, icon: "play" }));
  }
}

async function go(id: string) {
  const s = screens.find((x) => x.id === id) ?? screens[0];
  const my = ++token;
  leave.forEach((f) => f()); leave = [];
  document.querySelectorAll<HTMLDialogElement>("dialog.side[open]").forEach((d) => d.close());
  const changed = current !== s.id;
  current = s.id;
  if (location.hash !== `#/${s.id}`) history.replaceState(null, "", `#/${s.id}`);
  nav.querySelectorAll(".nav-item").forEach((b) => (b.getAttribute("data-id") === s.id ? b.setAttribute("aria-current", "page") : b.removeAttribute("aria-current")));
  paintCrumbs();
  if (changed) { main.replaceChildren(h("div", { class: "view" }, skeleton())); main.scrollTop = 0; }
  try {
    const view = await s.render();
    if (my !== token) return; // user navigated away mid-load
    main.replaceChildren(h("div", { class: "view" }, view));
  } catch (e) {
    if (my !== token) return;
    main.replaceChildren(h("div", { class: "view" }, loadFailed(e, () => go(id))));
  }
}
app.go = (id) => go(id);
app.reload = () => go(current);
app.onLeave = (fn) => leave.push(fn);

/* ---- command palette sources ---------------------------------------------- */
registerCommands((): Cmd[] => screens.filter((s) => !s.hidden).map((s) => ({ id: `go-${s.id}`, label: `Go to ${s.title}`, group: "Navigate", icon: s.icon, hint: s.group, keywords: `${s.title} ${s.keywords ?? ""}`, run: () => go(s.id) })));
registerCommands((): Cmd[] => [
  { id: "daemon-start", label: "Start daemon", group: "Actions", icon: "play", keywords: "dpld launch", run: async () => { try { await startDaemon(); toast("Daemon started"); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } } },
  { id: "daemon-restart", label: "Restart daemon", group: "Actions", icon: "refresh", run: async () => { try { await import("./lib/api").then((m) => m.run(["restart"])); toast("Daemon restarted"); refreshHealth(); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } } },
  { id: "refresh", label: "Refresh this screen", group: "Actions", icon: "refresh", run: () => app.reload() },
  { id: "doctor-run", label: "Run Doctor checks", group: "Actions", icon: "pulse", run: () => go("doctor") },
  { id: "link", label: "Link a project...", group: "Actions", icon: "link", keywords: "add site park", run: () => { go("sites"); setTimeout(() => document.dispatchEvent(new CustomEvent("dpl:link")), 250); } },
  { id: "theme", label: "Toggle theme", group: "Actions", icon: "moon", hint: themePref(), keywords: "dark light appearance", run: () => cycleTheme() },
  { id: "theme-dark", label: "Theme: dark", group: "Actions", icon: "moon", run: () => setTheme("dark") },
  { id: "theme-light", label: "Theme: light", group: "Actions", icon: "sun", run: () => setTheme("light") },
]);
registerCommands((): Cmd[] => sitesCache().flatMap((s) => [
  { id: `site-${s.name}`, label: `Site: ${s.name}`, group: "Sites", icon: "globe", hint: s.host, keywords: `${s.framework ?? ""} ${(s.tags ?? []).join(" ")}`, run: () => app.openSite(s.name) },
  { id: `open-${s.name}`, label: `Open ${s.host} in browser`, group: "Sites", icon: "external", keywords: "browser visit", run: () => import("./lib/api").then((m) => m.run(["open", s.name])).catch((e) => toast(friendly(e).message, "bad")) },
]));

document.addEventListener("keydown", (e) => {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") { e.preventDefault(); openPalette(); }
  else if ((e.metaKey || e.ctrlKey) && /^[1-9]$/.test(e.key)) {
    const vis = screens.filter((s) => !s.hidden); const s = vis[Number(e.key) - 1]; if (s) { e.preventDefault(); go(s.id); }
  }
});

/* ---- boot ------------------------------------------------------------------ */
(async () => {
  await initBackend();
  if (!IN_TAURI && !isMock()) {
    document.getElementById("app")!.append(h("p", { style: "padding:24px" }, "Open this in the dply local desktop app."));
    return;
  }
  buildShell();
  await Promise.all(screens.filter((s) => s.needs).map(async (s) => { if (!(await has(s.needs!))) s.hidden = true; }));
  const want = location.hash.replace(/^#\//, "");
  current = screens.some((s) => s.id === want && !s.hidden) ? want : "sites";
  buildNav();
  onHealth((x) => paintHealth(x));
  paintHealth();
  refreshHealth().then(() => { go(current); primeSites(); });
  // Poll fast while visible, slowly while hidden, and re-check the instant the window
  // comes back: a restart while the window was in the background used to leave a stale "stopped".
  window.setInterval(() => refreshHealth(), 6000);
  window.addEventListener("focus", () => refreshHealth());
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refreshHealth(); });
  window.addEventListener("hashchange", () => { const id = location.hash.replace(/^#\//, ""); if (id && id !== current) go(id); });
  setTheme(themePref(), false);
  matchMedia("(prefers-color-scheme: light)").addEventListener("change", () => themePref() === "system" && setTheme("system", false));
})();
