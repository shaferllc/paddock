import { h, btn, pill, toggle, select, input, field, card, empty, tabs, dialog, confirmDialog, promptDialog, toast, copy, sectionTitle, mono, heroHead, slimHead, menu, skeleton, listRow, listCard, advanced, type Kid } from "../lib/dom";
import { sitePages, pluginTab } from "./plugins";
import { icon } from "../lib/icons";
import { json, run, toArray, lines, has, IN_TAURI, type Row, friendly } from "../lib/api";
import { act, app } from "../lib/ctx";
import { setupState, welcome, welcomeState, setWelcome, toolsState, detectImports } from "../lib/onboarding";
import { openNewSite } from "../lib/newsite";
import { openClone, openSailImport, repoRun, repoSection } from "../lib/repo";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";
import { section } from "../lib/ui";
import { deployTab } from "./deploytab";
import { serverTab, debugTab, backupsTab, healthBlock, envBlock } from "./sitetabs";
import { sharingScreen } from "./sharing";
import { isWordPress } from "./wordpress";
import { envBadges, groupedList, projectChips, viewPref, setViewPref, linksSection, type View } from "./organize";
import { openInButton } from "./openin";
import { cachedSites, cachedPhp, loadSites, loadHealth, loadPhp, unhealthy, pins, togglePin, sortPref, setSortPref, sortSites, noteOpened, type Sort } from "../lib/sites-data";

let cache: Row[] = [];
export const sitesCache = () => cache;
export const primeSites = () => loadSites().then((l) => { cache = l; }).catch(() => {});

const PHP_MODES = [{ value: "off", label: "Off" }, { value: "debug", label: "Step debugging" }, { value: "debug,develop", label: "Debugging + develop" }, { value: "profile", label: "Profiling" }, { value: "trace", label: "Tracing" }];
const RUNTIMES = [{ value: "fpm", label: "Standard (PHP-FPM)" }, { value: "octane-swoole", label: "Laravel Octane (Swoole)" }, { value: "octane-roadrunner", label: "Laravel Octane (RoadRunner)" }, { value: "octane-frankenphp", label: "Laravel Octane (FrankenPHP)" }];
const initials = (n: string) => n.replace(/[^a-z0-9]/gi, "").slice(0, 2) || "?";
const isPhp = (s: Row) => !!s.php;
/** Plain-English second line for a site. */
const describe = (s: Row) => {
  const bits = [s.host, s.site_type_label ?? s.framework].filter(Boolean) as string[];
  if (!s.serving) bits.push("paused");
  else if (s.site_type || s.kind === "node") bits.push("starts when you open it");
  return bits.join("  ·  ");
};

/* ---- site health: a badge per site, and a one-click fix for what is safe ---- */
/** `paddock health [site] --fix` runs only the remedies marked safe, then reports what is left. */
async function fixHealth(site?: string): Promise<{ fixed: number; left: number }> {
  const r = await json(["health", ...(site ? [site] : []), "--fix"]);
  const left = toArray(r.sites).flatMap((x) => toArray(x.findings)).filter((f) => f.severity !== "info").length;
  return { fixed: toArray(r.applied).filter((a) => a.ok).length, left };
}
export async function quickFix(name: string) {
  try {
    const { fixed, left } = await fixHealth(name);
    if (!fixed) { toast("Nothing here is safe to fix automatically. Here's what's wrong.", "info"); openSite(name, "overview"); return; }
    toast(left ? `Fixed ${fixed}. ${left} still need you.` : `Fixed ${fixed}. ${name} is all clear.`);
    app.reload();
  } catch (e) { toast(friendly(e).message, "bad"); }
}
/** Confirm, then run every safe fix for every site. Also used by the command palette. */
export async function fixAllSites() {
  if (!(await confirmDialog({ title: "Fix what's safe?", message: "Paddock switches PHP to the version a project asks for, installs missing PHP extensions and starts services a project declares. It never edits your code or .env.", confirm: "Fix them" }))) return;
  try { const { fixed, left } = await fixHealth(); toast(fixed ? `Fixed ${fixed}.${left ? ` ${left} still need you.` : " All clear."}` : "Nothing was safe to fix automatically.", fixed ? "ok" : "info"); app.reload(); }
  catch (e) { toast(friendly(e).message, "bad"); }
}
/* ========================== Sites list ========================== */
const SEARCH = (s: Row) => `${s.name} ${s.host} ${s.framework ?? ""} ${(s.tags ?? []).join(" ")} ${s.project ?? ""} ${s.group ?? ""} ${s.links?.owner ?? ""}`.toLowerCase();

/** Paints the last known list at once, then refreshes it in place: sites, PHP versions, health, setup. */
async function sitesScreen(): Promise<Node> {
  let list: Row[] | null = cachedSites();
  let versions = cachedPhp();
  let down = false, q = "", proj: string | null = null /* "" = no project */, onlyBad = false;
  let view: View = viewPref();
  let sort: Sort = sortPref();
  let alive = true;
  app.onLeave(() => { alive = false; });
  if (list) cache = list;

  const welcomeEl = h("div", {}), headEl = h("div", {}), chipsEl = h("div", {}), rowsEl = h("div", { class: "site-rows" });

  const row = (s: Row) => {
    const pinned = pins().includes(s.name);
    return listRow({
      icon: h("div", { class: `row-ico ${s.serving ? "on" : ""}` }, initials(s.name)),
      title: s.name, desc: describe(s), label: s.name, go: () => openSite(s.name),
      badge: [s.project && view !== "project" ? pill(s.project, "accent") : null, s.group && view !== "group" ? pill(s.group, "dim") : null, s.dev_running ? pill(s.dev_port ? `running :${s.dev_port}` : "running", "ok", true) : null, unhealthy(s) ? pill(`${s.health.warnings + s.health.errors} to look at`, s.health.errors ? "bad" : "warn", true) : null],
      trailing: [
        btn(null, () => { togglePin(s.name); paintRows(); }, { small: true, kind: "ghost", icon: pinned ? "starred" : "star", aria: `${pinned ? "Unpin" : "Pin"} ${s.name}` }),
        isWordPress(s) ? btn("WordPress", () => app.go("wordpress"), { small: true, kind: "soft", icon: "pen", title: "Manage this site in the WordPress screen" }) : null,
        ...envBadges(s),
        btn(null, () => repoRun(["repo", "start", s.name], `Start ${s.name}`), { small: true, kind: "ghost", icon: "play", aria: `Start ${s.name}'s services and workers` }),
        openInButton(s.name, true),
        unhealthy(s) ? btn("Fix", () => quickFix(s.name), { small: true, kind: "soft", icon: "wrench", title: "Apply the safe fixes. If there are none, opens the details." }) : null,
        isPhp(s) && versions.length ? select({ aria: `PHP version for ${s.name}`, value: s.php, options: versions.map((v) => ({ value: v, label: `PHP ${v}` })), onchange: (v) => act(() => run(["use", v, s.name]), `${s.name} now uses PHP ${v}`, { reload: false }) }) : null,
        h("label", { class: "mini" }, "HTTPS", toggle(!!s.secure, `Secure ${s.name} with HTTPS`, (on) => act(() => run([on ? "secure" : "unsecure", s.name]), on ? "HTTPS is on" : "HTTPS is off", { reload: false }).then((ok) => { if (!ok) throw new Error("x"); }))),
      ],
    });
  };

  const paintRows = () => {
    if (!list) return;
    if (!list.length) {
      rowsEl.replaceChildren(card(empty("globe", down ? "Your sites will show up here" : "No sites yet",
        down ? `Finish the setup above and ${APP_NAME} starts serving your projects.` : "Start a new project in one click, or point Paddock at a folder you already have. Laravel, WordPress, Node and plain HTML all work.",
        down ? null : btn("New site", () => openNewSite(), { kind: "primary", icon: "plus" }), down ? null : btn("Use an existing folder", () => openNewSite("existing"), { icon: "folder" }))));
      return;
    }
    const rows = sortSites(list.filter((s) => (proj === null || (s.project ?? "") === proj) && (!onlyBad || unhealthy(s)) && (!q || SEARCH(s).includes(q))), sort);
    chipsEl.replaceChildren(...[projectChips(list, proj, (p) => { proj = p; paintRows(); })].filter(Boolean) as Node[]);
    const pinned = pins();
    const top = rows.filter((s) => pinned.includes(s.name)), rest = rows.filter((s) => !pinned.includes(s.name));
    rowsEl.replaceChildren(...(rows.length ? [
      ...(top.length ? [h("section", { class: "pinned", "aria-label": "Pinned sites" }, sectionTitle("Pinned"), listCard(...top.map(row)))] : []),
      ...(rest.length ? [groupedList(rest, view, row, paintRows)] : []),
    ] : [card(empty("search", "No sites match", "Try a different word.", btn("Clear search", () => { q = ""; search.value = ""; onlyBad = false; paintHead(); paintRows(); })))]));
  };

  const addMenu = menu("Add", "folder", [
    ["Add existing", "folder", () => openNewSite("existing")],
    ["Clone repo", "download", openClone],
    ["Import from Sail", "download", openSailImport],
  ]);
  const paintHead = () => {
    const n = list?.length ?? 0, up = list?.filter((s) => s.serving).length ?? 0, bad = list?.filter(unhealthy).length ?? 0;
    if (!bad) onlyBad = false;
    headEl.replaceChildren(slimHead("Sites", !n ? "" : down ? `Last known: ${n} ${n === 1 ? "site" : "sites"}` : up === n ? `${n} ${n === 1 ? "site" : "sites"} up` : `${up} of ${n} sites up`,
      bad ? h("button", { type: "button", class: "chip-btn warn", "aria-pressed": String(onlyBad), title: "Show only these", onclick: () => { onlyBad = !onlyBad; paintHead(); paintRows(); } }, icon("alert", 13), `${bad} ${bad === 1 ? "needs" : "need"} a look`) : null,
      bad ? btn("Fix what's safe", fixAllSites, { small: true, kind: "soft", icon: "wrench" }) : null,
      h("span", { class: "grow" }), addMenu, btn("New site", () => openNewSite(), { kind: "primary", icon: "plus" })));
  };

  const search = input({ aria: "Search sites", placeholder: "Find a site", oninput: (v) => { q = v.trim().toLowerCase(); paintRows(); } });
  const viewSeg = h("div", { class: "seg", role: "group", "aria-label": "Group sites by" }, ...([["project", "By project"], ["group", "By group"], ["flat", "All"]] as [View, string][]).map(([v, l]) =>
    h("button", { type: "button", "aria-pressed": String(view === v), onclick: (e: Event) => { view = v; setViewPref(v); viewSeg.querySelectorAll("button").forEach((b) => b.setAttribute("aria-pressed", String(b === e.currentTarget))); paintRows(); } }, l)));
  const sortSel = select({ aria: "Sort sites", value: sort, options: [{ value: "recent", label: "Recently used" }, { value: "name", label: "Name" }], onchange: (v) => { sort = v as Sort; setSortPref(sort); paintRows(); } });
  const toolbar = h("div", { class: "toolbar" }, h("div", { class: "search-wrap grow" }, icon("search", 14), search), sortSel, viewSeg);

  const paint = () => {
    toolbar.hidden = !list?.length;
    viewSeg.hidden = !list?.some((s) => s.project || s.group);
    paintHead();
    if (list) paintRows(); else rowsEl.replaceChildren(skeleton(8));
  };
  paint();

  // Repaint only when something visible changed, so a refresh never yanks the row you're using.
  let seen = JSON.stringify([list, versions]);
  const update = () => {
    if (!alive) return;
    const next = JSON.stringify([list, versions]);
    if (next !== seen) { seen = next; paint(); }
  };
  const fetched = loadSites().then((l) => { list = cache = l; update(); }).catch((e) => {
    down = true;
    list ??= [];
    paint();
    if (list.length && alive) toast(friendly(e).message, "bad");
  });
  loadPhp().then((v) => { versions = v; update(); }).catch(() => {});
  fetched.then(() => (down || !list?.length ? null : loadHealth().then(() => { list = cache = cachedSites() ?? cache; update(); }))).catch(() => {});
  // Welcome: while setup is unfinished or there are no sites yet. `doctor` takes seconds, so it never holds up the list.
  fetched.then(async () => {
    const setup = await setupState();
    const ws = welcomeState();
    const showWelcome = (!!setup && !setup.complete) || (!down && list!.length === 0 && ws !== "done");
    if (!showWelcome) { if (ws === "active" && list!.length) setWelcome("done"); return; }
    if (ws !== "active") setWelcome("active");
    const [tools, imports] = await Promise.all([toolsState(), detectImports()]);
    if (alive) welcomeEl.replaceChildren(welcome({ setup, sites: list!.length, tools, imports }));
  }).catch(() => {});

  return h("div", {}, welcomeEl, headEl, toolbar, chipsEl, rowsEl);
}

/* ========================== Site detail drawer ========================== */
export function openSite(name: string, startTab = "overview") {
  noteOpened(name);
  let tab = startTab;
  const body = h("div", { class: "grid" });
  const dlg = dialog({ title: name, side: true, body });
  const titleEl = dlg.el.querySelector(".dlg-head > div") as HTMLElement;
  const paint = async () => {
    let s: Row | undefined;
    try { s = (await loadSites()).find((x) => x.name === name); }
    catch (e) { const err = friendly(e); body.replaceChildren(empty("alert", "Couldn't load this site", err.down ? `${APP_NAME} isn't running yet. Start it from the Sites page.` : err.message, btn("Try again", paint))); return; }
    if (!s) { body.replaceChildren(empty("globe", "Site not found", "It may have been removed.", btn("Close", () => dlg.close()))); return; }
    titleEl.replaceChildren(h("h2", {}, s.name), h("p", { class: "sub mono" }, s.url));
    const canDeploy = await has("deploy");
    const hasPlugins = (await sitePages()).length > 0;
    const tabEl = tabs([{ id: "overview", label: "Overview" }, { id: "server", label: "Server" }, { id: "debug", label: "Debug" }, { id: "backups", label: "Backups" }, { id: "tools", label: "Share & tools" }, { id: "worktrees", label: "Branches" }, ...(canDeploy ? [{ id: "deploy", label: "Deploy" }] : []), ...(hasPlugins ? [{ id: "plugins", label: "Plugins" }] : [])], tab, (id) => { tab = id; paint(); });
    const panel = h("div", { class: "grid" });
    body.replaceChildren(tabEl, panel);
    const dact = async (fn: () => Promise<unknown>, msg?: string) => { if (await act(fn, msg, { reload: false })) { await paint(); app.reload(); } };
    if (tab === "overview") panel.replaceChildren(...(await overview(s, dact)));
    else if (tab === "tools") panel.replaceChildren(...(await tools(s, dact)));
    else if (tab === "worktrees") panel.replaceChildren(...(await worktrees(s, dact)));
    else if (tab === "server") panel.replaceChildren(...(await serverTab(s, dact)));
    else if (tab === "debug") panel.replaceChildren(...(await debugTab(s, dact)), advanced("Access log", ...logs(s)));
    else if (tab === "backups") panel.replaceChildren(...(await backupsTab(s, dact)));
    else if (tab === "plugins" && hasPlugins) panel.replaceChildren(...(await pluginTab(s.name)));
    else if (tab === "deploy" && canDeploy) panel.replaceChildren(...(await deployTab(s, dact)));
    else panel.replaceChildren(...(await overview(s, dact)));
  };
  body.replaceChildren(h("div", { class: "skel skel-row" }), h("div", { class: "skel skel-row" }));
  paint();
}
app.openSite = (n, tab) => openSite(n, tab);
type DAct = (fn: () => Promise<unknown>, msg?: string) => Promise<void>;
const pathRow = (label: string, v: string) => [h("div", { class: "k" }, label), h("div", { class: "v mono" }, h("span", { style: "flex:1;min-width:0" }, v), btn(null, () => copy(v, "Path copied"), { icon: "copy", aria: `Copy ${label}`, kind: "ghost", small: true }))];

async function overview(s: Row, dact: DAct): Promise<Node[]> {
  const [phps, adapters] = await Promise.all([json("php").then(toArray).catch(() => [] as Row[]), json("adapters").then(toArray).catch(() => [] as Row[])]);
  // Detected by the daemon from the project's files. Never enabled for you: a site type runs the repo's own commands.
  const suggested = s.suggested_type ? adapters.find((a) => a.name === s.suggested_type) ?? { name: s.suggested_type, label: s.suggested_label, command: "" } : undefined;
  const enable = async (a: Row) => {
    if (await confirmDialog({ title: `Run ${s.name} as ${a.label}?`, message: `${APP_NAME} will run this project's own start command the first time you open it: ${a.command || a.name}. Only do this for code you trust.`, confirm: "Turn on" })) dact(() => run(["adapter", "set", s.name, a.name]), `${s.name} now runs as ${a.label}`);
  };
  const tagInput = input({ aria: "Add tag", placeholder: "add tag", width: "110px", onenter: () => addTag() });
  const addTag = () => { const t = tagInput.value.trim(); if (t) dact(() => run(["tags", "add", s.name, t]), `Tagged ${t}`); };
  const typeVal = s.site_type ?? "";
  return [
    h("div", { class: "toolbar", style: "margin:0" }, btn("Open in browser", () => act(() => run(["open", s.name]), undefined, { reload: false }), { icon: "external", kind: "primary", big: true }), openInButton(s.name)),
    listCard(
      listRow({ icon: s.serving ? "check" : "stop", tone: s.serving ? "ok" : undefined, title: s.serving ? "Running" : "Paused", desc: s.serving ? "Opens instantly at the address above." : "Turned off right now.", trailing: [s.site_type_label ? pill(s.site_type_label, "accent") : s.framework ? pill(s.framework, "dim") : null] }),
      listRow({ icon: "stop", title: "Paused", desc: s.paused ? "Not served. Workers, dev server and tunnel are stopped." : "Pause to stop serving it and everything it runs, keeping its settings.", trailing: [toggle(!!s.paused, `Pause ${s.name}`, (on) => dact(() => run([on ? "pause" : "unpause", s.name]), on ? `${s.name} paused` : `${s.name} is running`))] }),
      browserLogsRow(s),
      listRow({ icon: "lock", title: "Secure with HTTPS", desc: s.secure ? "Opens with a padlock, no browser warnings." : "Opens over plain http.", trailing: [toggle(!!s.secure, `HTTPS for ${s.name}`, (on) => dact(() => run([on ? "secure" : "unsecure", s.name]), on ? "HTTPS is on" : "HTTPS is off"))] }),
      ...(isPhp(s) ? [listRow({ icon: "php", title: "PHP version", desc: s.requires_php ? `This project asks for ${s.requires_php}.` : "The version this site runs on.",
        trailing: [select({ aria: "PHP version", value: s.php, options: phps.map((p) => ({ value: p.version, label: `PHP ${p.version}` })), onchange: (v) => dact(() => run(["use", v, s.name]), `PHP ${v} selected`) })] })] : []),
      ...(suggested && typeVal !== suggested.name ? [listRow({ icon: "sparkle", title: `Looks like a ${suggested.label} project`, desc: "Turn it on so it starts when you open the site.", trailing: [btn(`Turn on ${suggested.label}`, () => enable(suggested), { kind: "soft", small: true })] })] : [])),
    section("Project", () => repoSection(s)),
    ...linksSection(s, sitesCache(), dact),
    section("Health", () => healthBlock(s, dact)),
    section(null, () => envBlock(s, dact)),
    advanced("Advanced",
      card(h("div", { class: "kv" },
        ...(isPhp(s) ? [h("div", { class: "k" }, "How PHP runs"), h("div", { class: "v" }, select({ aria: "How PHP runs", value: s.runtime ?? "fpm", options: RUNTIMES, onchange: (v) => dact(() => run(["runtime", s.name, v]), "PHP setup changed") }))] : []),
        h("div", { class: "k" }, "Project type"), h("div", { class: "v" },
          select({ aria: "Project type", value: typeVal, options: [{ value: "", label: isPhp(s) ? "PHP or static (default)" : "Choose a type" }, ...adapters.map((a) => ({ value: a.name, label: a.label }))],
            onchange: (v) => dact(() => run(v ? ["adapter", "set", s.name, v] : ["adapter", "clear", s.name]), v ? "Project type saved" : "Project type cleared") })),
        h("div", { class: "k" }, "Tags"), h("div", { class: "v", style: "flex-wrap:wrap" },
          ...(s.tags ?? []).map((t: string) => h("span", { class: "chip" }, t, h("button", { type: "button", "aria-label": `Remove tag ${t}`, onclick: () => dact(() => run(["tags", "rm", s.name, t])) }, icon("x", 11)))), tagInput, btn(null, addTag, { icon: "plus", aria: "Add tag", small: true, kind: "ghost" })),
        ...pathRow("Folder", s.path), ...pathRow("Public folder", s.docroot))),
      ...(s.node_agent || s.node ? [card(h("div", { class: "kv" },
        h("div", { class: "k" }, "Node"), h("div", { class: "v" }, s.node ? mono(s.node) : h("span", { class: "dim" }, "not pinned"), s.node_source ? pill(s.node_source, "dim") : null,
          btn("Pin version", async () => { const v = await promptDialog({ title: `Pin Node for ${s.name}`, label: "Node version", placeholder: "22", confirm: "Pin", hint: "Saved to .nvmrc in the project." }); if (v) dact(() => run(["node", "use", v, s.name]), "Node version saved"); }, { small: true })),
        h("div", { class: "k" }, "Packages"), h("div", { class: "v" }, s.node_agent ? mono(s.node_agent) : "none", s.node_framework ? pill(s.node_framework, "dim") : null)))] : []),
      card(h("div", { class: "kv" },
        h("div", { class: "k" }, "Database per branch"), h("div", { class: "v", style: "flex-wrap:wrap" },
          s.database || s.db_branch ? [mono(s.database ?? "none"), s.db_branch ? pill(`branch ${s.db_branch}`, "accent") : null,
            btn("Use this branch's copy", () => dact(() => run(["db", "switch", s.name]), "Switched to this branch's database"), { small: true, icon: "branch" }), btn("Turn off", () => dact(() => run(["db", "detach", s.name]), "Branch databases turned off"), { small: true, kind: "ghost" })]
            : [h("span", { class: "dim" }, "Give every git branch its own copy of the database."), btn("Turn on", () => dact(() => run(["db", "attach", s.name]), "Branch databases turned on"), { small: true, icon: "branch" })]),
        h("div", { class: "k" }, "Terminal"), h("div", { class: "v" }, h("span", { class: "dim" }, "Tinker needs a terminal."), btn("Copy command", () => copy(`paddock tinker ${s.name}`, "Command copied"), { small: true, icon: "terminal" })))),
      listCard(
        listRow({ icon: "link", title: "Move to another folder", desc: "Point this site at a different project folder.", go: async () => { const p = await promptDialog({ title: "Move site", label: "New project folder", value: s.path, mono: true, confirm: "Move" }); if (p) dact(() => run(["relink", s.name, p]), "Site moved"); } }),
        listRow({ icon: "unlink", title: "Remove site", desc: `${APP_NAME} stops serving it. Your files stay exactly where they are.`, tone: "bad", go: async () => { if (await confirmDialog({ title: `Remove ${s.name}?`, message: `${APP_NAME} stops serving it. Your project files are untouched.`, confirm: "Remove site", danger: true })) { await act(() => run(["unlink", s.name]), "Site removed"); document.querySelector<HTMLDialogElement>("dialog.side")?.close(); } } }))),
  ];
}

async function tools(s: Row, dact: DAct): Promise<Node[]> {
  const sections: Node[] = [];
  const label = input({ aria: "Public link name", placeholder: `${s.name}-you`, value: "", width: "170px" });
  let share: Row | undefined;
  try { share = toArray((await json(["share"])).shares).find((x) => x.site === s.name); } catch { /* optional */ }
  sections.push(listCard(listRow({ icon: "share", tone: share?.running ? "ok" : undefined, title: "Share a public link", desc: share?.running ? share.url : (share?.detail ?? "Let someone outside your Mac open this site."),
    trailing: share?.running ? [btn("Stop sharing", () => dact(() => run(["share", "off", s.name]), "Sharing stopped"), { small: true })]
      : [label, btn("Share", () => label.value.trim() ? dact(() => run(["share", "on", s.name, label.value.trim()]), "Sharing started") : toast("Pick a name for the link first.", "bad"), { small: true, kind: "soft" })] })));
  if (s.node_agent) {
    sections.push(listCard(listRow({ icon: "terminal", tone: s.dev_running ? "ok" : undefined, title: "Run the dev server", desc: s.dev_running ? (s.dev_port ? `Running on port ${s.dev_port}.` : "Running.") : s.dev ? `Starts npm run ${s.dev}.` : "This project has no dev script.",
      trailing: [s.dev_running ? btn("Restart", () => dact(() => run(["dev", "restart", s.name]), "Dev server restarted"), { small: true, icon: "refresh" }) : null, toggle(!!s.dev_running, "Run dev server", (on) => dact(() => run(["dev", on ? "on" : "off", s.name]), on ? "Dev server started" : "Dev server stopped"))] })));
  }
  const adv: Node[] = [];
  if (isPhp(s)) {
    adv.push(card(h("div", { class: "kv" },
      h("div", { class: "k" }, "Xdebug"), h("div", { class: "v" }, select({ aria: "Xdebug mode", value: s.xdebug, options: PHP_MODES, onchange: (v) => dact(() => run(["xdebug", "mode", v, s.name]), "Debugging updated") }), !s.xdebug_installed ? h("span", { class: "dim" }, "installs the first time you turn it on") : null),
      h("div", { class: "k" }, "Profiler"), h("div", { class: "v" }, toggle(!!s.profile, "SPX profiler", (on) => dact(() => run(["profile", on ? "on" : "off", s.name]), on ? "Profiler on" : "Profiler off")),
        s.profile ? btn("Open flame graphs", () => act(() => run(["profile", "open", s.name]), undefined, { reload: false }), { small: true, icon: "external" }) : null),
      h("div", { class: "k" }, "Preload"), h("div", { class: "v" }, toggle(!!s.preload, "Opcache preload", (on) => dact(() => run(["preload", on ? "on" : "off", s.name]), on ? "Preload on" : "Preload off")), s.preload ? mono(s.preload) : h("span", { class: "dim" }, "off")),
      h("div", { class: "k" }, "Reload on save"), h("div", { class: "v" }, s.runtime?.startsWith("octane") ? toggle(!!s.watch, "Reload on save", (on) => dact(() => run(["octane", "watch", s.name, on ? "on" : "off"]), "Updated")) : h("span", { class: "dim" }, "Only with Octane")))));
  }
  if (s.site_type && FRAMEWORKS[s.site_type]) adv.push(...(await frameworkTools(s, dact)));
  if (adv.length) sections.push(advanced("Advanced", ...adv));
  return sections;
}

/* Framework-specific actions for Go and Rust site types. */
interface Framework { label: string; console?: (site: string, args: string[]) => string[]; quick: string[]; install: { label: string; args: string[]; note: string }[]; db?: boolean }
const FRAMEWORKS: Record<string, Framework> = {
  "laravel-go": { label: "Laravel Go", console: (n, a) => ["laravel", "console", "--site", n, ...a], quick: ["list", "route:list", "migrate"], db: true,
    install: [{ label: "Install Laravel CLI", args: ["laravel", "install", "--yes"], note: "Runs the official installer: curl -fsSL https://laravel.com/install.sh | sh" }, { label: "Check Go toolchain", args: ["go", "install", "--no-air"], note: "Laravel Go needs Go 1.27+." }] },
  "laravel-rust": { label: "Laravel Rust", console: (n, a) => ["laravel", "console", "--site", n, ...a], quick: ["list", "route:list", "migrate"], db: true,
    install: [{ label: "Install Laravel CLI", args: ["laravel", "install", "--yes"], note: "Runs the official installer: curl -fsSL https://laravel.com/install.sh | sh" }, { label: "Install Rust toolchain", args: ["rust", "install"], note: "rustup + a stable toolchain. Laravel Rust needs Rust 1.99+." }] },
  goravel: { label: "Goravel", console: (n, a) => ["goravel", "artisan", "--site", n, ...a], quick: ["list", "migrate", "key:generate"], db: true,
    install: [{ label: "Install air + check Go", args: ["go", "install"], note: "go install github.com/air-verse/air@latest for hot reload." }] },
  ruskit: { label: "Ruskit", console: (n, a) => ["rust", "kit", "--site", n, ...a], quick: ["migrate", "db:seed"], db: true,
    install: [{ label: "Install Rust + cargo-kit", args: ["rust", "install", "--with", "ruskit"], note: "cargo install --locked ruskit" }] },
  renox: { label: "Renox", console: (n, a) => ["rust", "rnx", "--site", n, ...a], quick: ["route:list", "migrate", "doctor"],
    install: [{ label: "Install Rust + rnx", args: ["rust", "install", "--with", "renox"], note: "cargo install --locked renox-cli" }] },
  go: { label: "Go", quick: [], install: [{ label: "Install air + check Go", args: ["go", "install"], note: "go install github.com/air-verse/air@latest" }] },
  rust: { label: "Rust", quick: [], install: [{ label: "Install Rust toolchain", args: ["rust", "install"], note: "rustup + a stable toolchain." }] },
};

async function frameworkTools(s: Row, dact: DAct): Promise<Node[]> {
  const f = FRAMEWORKS[s.site_type];
  const out: Node[] = [sectionTitle(`${f.label} tools`)];
  const rows: Node[] = [];
  if (f.console) {
    const cmd = input({ aria: "Console command", placeholder: f.quick[0] ? `e.g. ${f.quick[1] ?? f.quick[0]}` : "command", mono: true, width: "240px" });
    const outEl = h("pre", { class: "code log-view", "aria-live": "polite", style: "display:none;margin-top:8px" });
    const exec = async (text: string) => {
      const args = text.trim().split(/\s+/).filter(Boolean);
      if (!args.length) return;
      outEl.style.display = ""; outEl.textContent = `$ ${s.site_type === "goravel" ? "artisan" : "console"} ${text.trim()}\n…`;
      try { outEl.textContent = `$ ${text.trim()}\n${await run(f.console!(s.name, args))}`; }
      catch (e) { outEl.textContent = `$ ${text.trim()}\n${friendly(e).message}`; }
    };
    cmd.addEventListener?.("keydown", (e: Event) => { if ((e as KeyboardEvent).key === "Enter") exec(cmd.value); });
    rows.push(h("div", { class: "k" }, s.site_type === "goravel" ? "Artisan" : "Console"),
      h("div", { class: "v", style: "flex-wrap:wrap" }, cmd, btn("Run", () => exec(cmd.value), { small: true, icon: "terminal" }), ...f.quick.map((q) => btn(q, () => { cmd.value = q; exec(q); }, { small: true, kind: "ghost" })), outEl));
  }
  if (f.db) {
    rows.push(h("div", { class: "k" }, "Database"), h("div", { class: "v" },
      h("span", { class: "dim" }, "Paddock points DATABASE_URL / DB_* at a running local service unless your .env already chose one."),
      btn("Create database", async () => {
        const svcs = (await json("services").then(toArray).catch(() => [] as Row[])).filter((x) => x.running && /postgres|mysql|mariadb/.test(String(x.engine)));
        if (!svcs.length) { toast("Start a Postgres or MySQL service first (Services).", "bad"); return; }
        const db = s.name.replace(/-/g, "_");
        dact(() => run(["services", "create-db", svcs[0].name, db]), `Database ${db} created on ${svcs[0].name}`);
      }, { small: true, icon: "plus" })));
  }
  rows.push(h("div", { class: "k" }, "Toolchain"), h("div", { class: "v", style: "flex-wrap:wrap" },
    ...f.install.map((i) => btn(i.label, async () => {
      if (await confirmDialog({ title: i.label, message: i.note, confirm: "Run" })) dact(() => run(i.args), `${i.label}: done`);
    }, { small: true, icon: "download", title: i.note })),
    ...(f.console && s.site_type.startsWith("laravel") ? [btn("Check CLI", async () => { try { toast((await run(["laravel", "status"])).split("\n")[0], "ok"); } catch (e) { toast(friendly(e).message, "bad"); } }, { small: true, kind: "ghost" })] : [])));
  out.push(card(h("div", { class: "kv" }, ...rows)));
  return out;
}

/** `paddock browser-logs`: filled in once the current state is known. */
function browserLogsRow(s: Row): Node {
  const slot = h("div", {});
  json(["browser-logs", "status"]).then((on) => slot.replaceChildren(listRow({ icon: "terminal", title: "Browser console in Dumps", desc: "Console messages and JavaScript errors from your own browser. Never for shared or tunnelled visits.", trailing: [toggle(toArray(on).includes(s.name as never), `Browser logs for ${s.name}`, (v) => act(() => run(["browser-logs", v ? "on" : "off", s.name]), v ? "Browser logs on" : "Browser logs off", { reload: false }))] }))).catch(() => {});
  return slot;
}

async function worktrees(s: Row, dact: DAct): Promise<Node[]> {
  let list: Row[] = [];
  try { list = toArray(await json(["worktree", "list", "--site", s.name])); } catch (e) { return [empty("branch", "No git worktrees", friendly(e).message)]; }
  const branch = input({ aria: "Branch name", placeholder: "feature/my-branch", mono: true, onenter: () => add() });
  const auto = listRow({ icon: "branch", title: "Start new worktrees automatically", desc: "A git worktree add gets its own address and this site's workers.", trailing: [toggle(!!s.worktree_auto, "Start new worktrees automatically", (on) => dact(() => run(["worktree", "auto", on ? "on" : "off", s.name]), on ? "New worktrees will be served" : "Turned off"))] });
  const add = () => branch.value.trim() && dact(() => run(["worktree", "add", "--site", s.name, branch.value.trim()]), "Worktree created and served");
  return [
    listCard(auto),
    h("div", { class: "form-row" }, field("New worktree", branch, "Creates the branch if needed and serves it at <branch>.<site>.test"), btn("Add worktree", add, { kind: "primary", icon: "plus" })),
    card(list.length ? h("div", { class: "rows" }, list.map((w) => h("div", { class: "item" },
      icon("branch", 16),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, w.branch), w.main ? pill("main", "accent") : null, w.locked ? pill("locked", "warn") : null), h("div", { class: "d mono" }, w.url ?? w.path)),
      h("div", { class: "acts" },
        w.url ? btn(null, () => act(() => run(["worktree", "open", "--site", s.name, w.branch]), undefined, { reload: false }), { icon: "external", aria: `Open ${w.branch}`, kind: "ghost", small: true }) : null,
        w.main ? null : btn(null, async () => { if (await confirmDialog({ title: `Remove worktree ${w.branch}?`, message: "Removes the checkout and unlinks its site.", confirm: "Remove", danger: true })) dact(() => run(["worktree", "remove", "--site", s.name, w.branch]), "Worktree removed"); }, { icon: "trash", aria: `Remove ${w.branch}`, kind: "ghost", small: true }))))) : empty("branch", "No worktrees", "This repo has only its main checkout.")),
  ];
}

function logs(s: Row): Node[] {
  const view = h("pre", { class: "code log-view", tabindex: "0", "aria-label": `${s.name} request log` });
  let n = 100, timer = 0, follow = false;
  const load = async () => {
    try {
      const t = await run(["logs", s.name, "-n", String(n)]);
      const ls = lines(t);
      view.replaceChildren(...(ls.length ? ls.map((l) => h("span", { class: `log-line ${/ 5\d\d \d+ms/.test(l) ? "err" : / 4\d\d \d+ms/.test(l) ? "warn" : ""}` }, l)) : [h("span", { class: "dim" }, "No requests logged yet.")]));
      view.scrollTop = view.scrollHeight;
    } catch (e) { view.textContent = friendly(e).message; }
  };
  const dlg = document.querySelector("dialog.side");
  dlg?.addEventListener("close", () => clearInterval(timer), { once: true });
  load();
  return [h("div", { class: "toolbar", style: "margin:0" },
    select({ aria: "Lines", value: "100", options: ["50", "100", "300", "1000"].map((v) => ({ value: v, label: `Last ${v}` })), onchange: (v) => { n = Number(v); load(); } }),
    btn("Refresh", load, { icon: "refresh" }),
    h("span", { class: "grow" }), h("span", { class: "dim" }, "Live"), toggle(false, "Follow log", (on) => { follow = on; clearInterval(timer); if (follow) timer = window.setInterval(load, 2500); })), view];
}

/* ========================== Hostnames (proxies) ========================== */
async function proxiesScreen(): Promise<Node> {
  const list = toArray(await json("proxies"));
  const name = input({ aria: "Name", placeholder: "api", onenter: () => add() }), target = input({ aria: "Where it runs", placeholder: "3000  or  http://localhost:3000", mono: true, onenter: () => add() });
  const cmd = input({ aria: "Start command", placeholder: "npm run dev -- --port {port}", mono: true });
  let secure = false;
  const add = () => { if (!name.value.trim() || !target.value.trim()) { toast("Fill in a name and where the app runs.", "bad"); return; } return act(() => run(["proxy", name.value.trim(), target.value.trim(), ...(secure ? ["--secure"] : []), ...(cmd.value.trim() ? ["--command", cmd.value.trim()] : [])]), "Hostname added"); };
  return h("div", {},
    heroHead("route", "Hostnames", "Give an app that's already running on your Mac a friendly address, like api.test, instead of a port number.", btn("Add hostname", add, { kind: "primary", icon: "plus", big: true })),
    card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "form-row" }, field("Name", name, "Becomes name.test"), field("Where it runs", target, "A port or a full address")),
      advanced("Advanced", h("div", { class: "form-row" }, field("Start it automatically with", cmd, "Optional. Runs the first time someone visits."),
        h("label", { class: "field" }, h("span", { class: "label" }, "Use HTTPS"), toggle(false, "Serve over HTTPS", (v) => { secure = v; })))))),
    list.length ? [sectionTitle("Your hostnames"), listCard(...list.map((p) => listRow({ icon: "route", tone: "ok", title: p.host ?? `${p.name}.test`, badge: p.secure ? pill("HTTPS", "ok") : null, desc: `Goes to ${p.target ?? p.url ?? ""}${p.command ? `  ·  starts with ${p.command}` : ""}`,
      trailing: [btn(null, () => act(() => run(["unproxy", p.name ?? String(p.host).replace(/\.\w+$/, "")]), "Hostname removed"), { icon: "trash", aria: `Remove ${p.host ?? p.name}`, kind: "ghost" })] })))]
      : card(empty("route", "No hostnames yet", "Add one above, for example send storybook.test to port 6006.")));
}

/* ========================== Import ========================== */
async function importScreen(): Promise<Node> {
  const valet = await json(["valet", "list"]).catch(() => null);
  const body: Kid[] = [];
  const found = valet?.installed;
  const parked: string[] = valet?.parked ?? [], linked: Row[] = valet?.linked ?? [];
  body.push(heroHead("download", "Import", found ? `Laravel Valet found: ${parked.length} parked ${parked.length === 1 ? "folder" : "folders"} and ${linked.length} linked ${linked.length === 1 ? "site" : "sites"}. Importing doesn't change Valet.` : "Moving from another tool? Existing sites can come along.",
    found ? btn("Import everything", async () => { if (await confirmDialog({ title: "Import from Valet?", message: `Parked folders and linked sites are added to ${APP_NAME}. Valet itself isn't changed.`, confirm: "Import" })) act(() => run(["valet", "import"]), "Imported from Valet"); }, { kind: "primary", icon: "download", big: true }) : null));
  if (found) {
    body.push(
      linked.length ? [sectionTitle("Linked sites"), listCard(...linked.slice(0, 40).map((l) => listRow({ icon: "link", title: l.name, badge: l.exists ? null : pill("folder missing", "warn"), desc: l.path })))] : null,
      advanced("Advanced", h("div", { class: "toolbar", style: "margin:0" }, btn("Import links only", () => act(() => run(["valet", "import", "--links-only"]), "Linked sites imported")), btn("Import parked folders only", () => act(() => run(["valet", "import", "--parks-only"]), "Parked folders imported")))));
  } else body.push(card(empty("download", "Nothing to import", "If you used Laravel Valet before, its sites show up here automatically.", btn("Add a site instead", () => app.go("sites"), { icon: "plus" }))));
  if (await has("import")) body.push(advanced("More sources", btn("Look for other tools", () => act(() => run(["import"]), "Import finished"), { icon: "search" })));
  return h("div", {}, ...body);
}

export const siteScreens: Screen[] = [
  { id: "sites", title: "Sites", home: "sites", tab: "Sites", icon: "globe", keywords: "projects link park add folder", render: sitesScreen },
  { id: "proxies", title: "Hostnames", home: "sites", tab: "Hostnames", icon: "route", keywords: "proxy reverse port docker vite", render: proxiesScreen },
  { id: "import", title: "Import", home: "sites", tab: "Import", icon: "download", keywords: "valet migrate", render: importScreen },
  { id: "sharing", title: "Sharing", home: "sharing", icon: "share", keywords: "jetty cloudflare cloudflared tunnel public url expose", render: sharingScreen },
];
