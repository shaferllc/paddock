/* Global (not per-site) screens for the newer CLI features: Backups & setup (snapshots overview,
 * templates, export/import), Updates & what's new, and the daemon's History. */
import { h, btn, pill, select, input, card, empty, dialog, confirmDialog, promptDialog, toast, copy, mono, sectionTitle, heroHead, listRow, listCard, footerCard, advanced, field, type Tone } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, friendly, pickFolder, getHealth, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { section, pre, bytes, ago, pickSite, failureRow } from "../lib/ui";
import { plainText } from "./sitetabs";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";

/* ========================== Backups & setup ========================== */
async function backupsScreen(): Promise<Node> {
  const sites = toArray(await json("sites").catch(() => []));
  return h("div", {},
    heroHead("download", "Backups", "Snapshots of a site's database and .env, starter templates, and a portable copy of your setup for a new Mac.",
      btn("Take a snapshot", async () => {
        const name = await pickSite({ title: "Take a snapshot", sites, confirm: "Snapshot", note: "Saves the database and .env." });
        if (name) act(() => run(["snapshot", "create", name]), `Snapshot of ${name} saved`);
      }, { kind: "primary", icon: "plus", big: true, disabled: !sites.length })),
    sectionTitle("Snapshots"),
    section(null, async () => {
      const all = toArray((await json(["snapshot", "list"])).snapshots);
      if (!all.length) return card(empty("download", "No snapshots yet", "Open a site, go to Backups and take one before a risky migration."));
      const by = new Map<string, Row[]>();
      all.forEach((m) => by.set(m.site, [...(by.get(m.site) ?? []), m]));
      return listCard(...[...by].map(([site, ms]) => {
        const newest = Math.max(...ms.map((m) => Date.parse(m.created)));
        return listRow({ icon: "db", title: site, desc: `${ms.length} snapshot${ms.length > 1 ? "s" : ""}  ·  ${bytes(ms.reduce((a, m) => a + m.size, 0))}  ·  latest ${ago(newest)}`, go: () => app.openSite(site, "backups") });
      }));
    }),
    advanced("Automatic snapshots",
      h("p", { class: "dim", style: "margin:0 0 8px" }, `These take effect right away. ${APP_NAME} can't read the current setting back, so the buttons just apply it.`),
      listCard(
        listRow({ icon: "trash", title: "Before dropping a worktree's database", desc: "Takes a snapshot first, so a dropped branch database can come back.", trailing: [btn("On", () => act(() => run(["snapshot", "auto", "on"]).then((t) => toast(plainText(t.split(".")[0]))), undefined, { reload: false }), { small: true }), btn("Off", () => act(() => run(["snapshot", "auto", "off"]).then((t) => toast(plainText(t.split(".")[0]))), undefined, { reload: false }), { small: true, kind: "ghost" })] }),
        listRow({ icon: "refresh", title: "Every day", desc: "The background service snapshots every site once a day and keeps the newest few.", trailing: [btn("Daily", () => act(() => run(["snapshot", "schedule", "daily"]).then(() => toast("Daily snapshots are on")), undefined, { reload: false }), { small: true }), btn("Off", () => act(() => run(["snapshot", "schedule", "off"]).then(() => toast("Daily snapshots are off")), undefined, { reload: false }), { small: true, kind: "ghost" })] }),
        listRow({ icon: "box", title: "Clean up old snapshots", desc: "Keeps the newest few per site and stays under the size cap.", trailing: [btn("Clean up", async () => { if (await confirmDialog({ title: "Delete old snapshots?", message: "Older snapshots are deleted for good, for every site. The newest few of each are kept.", confirm: "Clean up", danger: true })) act(() => run(["snapshot", "prune"]).then((t) => toast(plainText(t))), undefined, { reload: false }); }, { small: true })] }))),
    sectionTitle("Templates"),
    section(null, async () => {
      const ts = toArray((await json(["template", "list"])).templates);
      const add = btn("Save a site as a template", async () => {
        const site = await pickSite({ title: "Save as a template", sites, confirm: "Next", note: "Copies the files, without vendor, node_modules, .git or the real .env." });
        if (!site) return;
        const name = await promptDialog({ title: `Save ${site} as a template`, label: "Template name", placeholder: "client-starter", confirm: "Save" });
        if (name) act(() => run(["template", "save", site, name]), "Template saved");
      }, { icon: "plus", disabled: !sites.length });
      return h("div", { class: "grid" }, ts.length ? listCard(...ts.map((t) => listRow({ icon: "copy", title: t.name, desc: `${t.framework ?? "Project"}  ·  ${t.files} files  ·  ${bytes(t.bytes)}  ·  from ${t.source_site}`,
        badge: t.env_excluded ? pill(".env left out", "dim") : null,
        trailing: [btn(null, async () => { if (await confirmDialog({ title: `Delete template ${t.name}?`, message: "The saved copy is removed. The site it came from is untouched.", confirm: "Delete", danger: true })) act(() => run(["template", "delete", t.name]), "Template deleted"); }, { icon: "trash", aria: `Delete template ${t.name}`, kind: "ghost" })] })))
        : card(empty("copy", "No templates yet", "Save a site you like as a starting point for the next one.")), h("div", { class: "toolbar", style: "margin:0" }, add));
    }),
    sectionTitle("Move to a new Mac"),
    listCard(
      listRow({ icon: "upload", title: "Export my setup", desc: "Sites, PHP versions, services and tags in one file. No passwords, no .env contents.", trailing: [btn("Export…", exportSetup, { small: true, icon: "upload" })] }),
      listRow({ icon: "download", title: "Import a setup", desc: "Preview what a setup file would change here. Nothing happens until you say so.", trailing: [btn("Import…", importSetup, { small: true, icon: "download" })] })));
}

export async function exportSetup() {
  const dir = await pickFolder().catch(() => null);
  if (!dir) return;
  const out = `${dir.replace(/[\\/]$/, "")}/paddock-setup.toml`;
  await act(() => run(["export", "--out", out]), `Saved ${out}`, { reload: false });
}

/** `import-setup --json` lists each planned action as a tagged object (`{ do: "add_tld", name }`); only the
 * `results` of `--apply` carry a text label. Wording mirrors the CLI's own (crates/paddock/src/commands/backup.rs). */
export function setupActionLabel(a: Row | string): string {
  if (typeof a === "string") return a;
  switch (a.do) {
    case "add_tld": return `add TLD .${a.name}`;
    case "set_default_php": return `default PHP ${a.version}`;
    case "park": return `park ${a.path}`;
    case "link": return `link ${a.name} -> ${a.path}`;
    case "apply_settings":
    case "apply_spec": return `apply settings to ${a.name}`;
    case "set_tags": return `tag ${a.site}: ${toArray(a.tags).join(", ")}`;
    case "set_org": return `${a.kind} ${a.site}: ${a.name}`;
    case "set_links": return `links for ${a.site}`;
    case "add_proxy": return `proxy ${a.name} -> ${a.target}`;
    case "create_service": return `service ${a.name} (${a.engine} ${a.version}, :${a.port})`;
    default: return String(a.label ?? a.do ?? "change");
  }
}

export function importSetup() {
  const path = input({ aria: "Setup file", placeholder: "/Users/you/paddock-setup.toml", mono: true, onenter: () => preview() });
  const preview = async () => {
    const f = path.value.trim();
    if (!f) { toast("Choose a setup file first.", "bad"); return; }
    let plan: Row;
    try { plan = await json(["import-setup", f]); } catch (e) { toast(friendly(e).message, "bad"); return; }
    const actions = toArray(plan.actions);
    const apply = async () => {
      if (!(await confirmDialog({ title: `Apply ${actions.length} change${actions.length === 1 ? "" : "s"}?`, message: "Sites get linked, services created and settings applied on this Mac. You can undo each one by hand, but nothing here is undone for you.", confirm: "Apply", danger: true }))) return;
      try {
        const r = await json(["import-setup", f, "--apply"]);
        const rs = toArray(r.results), bad = rs.filter((x) => !x.ok);
        dlg2.close();
        const d3 = dialog({ title: bad.length ? `Done, with ${bad.length} problem${bad.length > 1 ? "s" : ""}` : "Setup applied", wide: true, actions: [btn("Close", () => d3.close(), { kind: "primary" })],
          body: card(h("div", { class: "rows" }, rs.map((x) => h("div", { class: "item" }, h("span", { style: `color:var(--${x.ok ? "ok" : "bad"})` }, icon(x.ok ? "check" : "x", 16)), h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, x.action)), x.ok ? null : h("div", { class: "d", style: "white-space:normal" }, x.detail)))))) });
        app.reload();
      } catch (e) { toast(friendly(e).message, "bad"); }
    };
    const dlg2 = dialog({ title: "What this would do", sub: f, wide: true,
      body: h("div", { class: "grid" },
        actions.length ? card(h("div", { class: "rows" }, actions.map((a) => h("div", { class: "item" }, icon("arrow", 15), h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, setupActionLabel(a))))))))
          : card(empty("check", "Already set up", "This Mac already matches the file.")),
        ...(toArray(plan.missing).length ? [h("div", {}, h("p", { class: "dim", style: "margin:0 0 6px" }, "Still needed on this Mac"), pre(toArray(plan.missing).map((m) => `• ${m}`).join("\n")))] : []),
        ...toArray(plan.notes).map((n) => h("p", { class: "dim", style: "margin:0" }, plainText(String(n))))),
      actions: [btn("Cancel", () => dlg2.close(), { kind: "ghost" }), ...(actions.length ? [btn(`Apply ${actions.length}`, apply, { kind: "primary", icon: "check" })] : [])] });
  };
  const dlg = dialog({ title: "Import a setup", sub: "Pick a paddock-setup.toml (or .json) made with Export.",
    body: h("div", { class: "grid" }, field("Setup file", path, "Paste the path, or choose the folder it's in."), btn("Choose folder…", async () => { const d = await pickFolder().catch(() => null); if (d) path.value = `${d.replace(/[\\/]$/, "")}/paddock-setup.toml`; }, { icon: "folder", small: true })),
    actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn("Preview", async () => { await preview(); }, { kind: "primary", icon: "search" })] });
  path.focus();
}

/* ========================== Updates & what's new ========================== */
const LAST_CHECK = "paddock.update.last";
/** The last answer, so the Dashboard can mention an update without contacting anyone itself. */
export const lastUpdate = (): Row | null => { try { return JSON.parse(localStorage.getItem(LAST_CHECK) ?? "null"); } catch { return null; } };
export async function checkUpdate(): Promise<Row> {
  const r = await json<Row>(["update", "check"]);
  try { localStorage.setItem(LAST_CHECK, JSON.stringify(r)); } catch { /* private mode */ }
  return r;
}
const CHANNELS: [string, string][] = [["stable", "Stable"], ["beta", "Beta"]];
async function updatesScreen(): Promise<Node> {
  const [ch, log] = await Promise.all([json(["update", "channel"]).catch(() => ({ channel: "stable" })), json("changelog").then(toArray).catch(() => [] as Row[])]);
  const hh = getHealth();
  const result = h("div", { class: "grid" });
  const check = async () => {
    result.replaceChildren(h("div", { class: "skel skel-row" }));
    let r: Row;
    try { r = await checkUpdate(); } catch (e) { result.replaceChildren(failureRow(e, check)); return; }
    if (r.status === "up_to_date") result.replaceChildren(listCard(listRow({ icon: "check", tone: "ok", title: "You're up to date", desc: `Paddock ${r.current} is the latest on the ${r.channel} channel.` })));
    else if (r.status === "update_available") {
      result.replaceChildren(listCard(listRow({ icon: "download", tone: "warn", title: `${r.latest} is available`, badge: pill(`you have ${r.current}`, "dim"), desc: r.published_at ? `Published ${ago(r.published_at)}. Paddock never downloads or installs anything by itself.` : "Paddock never downloads or installs anything by itself." }),
        ...toArray(r.install).slice(0, 3).map((i) => listRow({ icon: "terminal", title: i.platform, desc: mono(i.command), trailing: [btn(null, () => copy(i.command, "Command copied"), { icon: "copy", aria: `Copy ${i.platform} install command`, kind: "ghost", small: true })] })),
        ...(r.url ? [listRow({ icon: "external", title: "Release page", desc: mono(r.url), trailing: [btn(null, () => copy(r.url, "Link copied"), { icon: "copy", aria: "Copy link", kind: "ghost", small: true })] })] : [])),
        ...(r.notes ? [advanced("Release notes", h("pre", { class: "code relnotes" }, String(r.notes)))] : []));
    } else if (r.status === "disabled") result.replaceChildren(listCard(listRow({ icon: "info", title: "Update checks are turned off", desc: "PADDOCK_NO_UPDATE_CHECK is set, so nothing was contacted." })));
    else if (r.status === "no_releases") result.replaceChildren(listCard(listRow({ icon: "info", title: "No releases yet", desc: `Nothing is published on the ${r.channel} channel.` })));
    else result.replaceChildren(listCard(listRow({ icon: "alert", tone: "warn", title: "Couldn't check right now", desc: String(r.error ?? "Try again in a moment."), trailing: [btn("Try again", check, { small: true, icon: "refresh" })] })));
  };
  const seg = h("div", { class: "seg", role: "group" });
  const paintSeg = (cur: string) => seg.replaceChildren(...CHANNELS.map(([v, l]) => h("button", { type: "button", "aria-pressed": String(cur === v), onclick: async () => { try { await run(["update", "channel", v]); paintSeg(v); toast(`Using the ${l} channel`); } catch (e) { toast(friendly(e).message, "bad"); } } }, l)));
  paintSeg(ch.channel);
  const shown = log.slice(0, 4);
  return h("div", {},
    heroHead("download", "Updates", `You're on ${APP_NAME}${hh.version ? ` ${hh.version}` : ""}. Checking only asks GitHub for the latest release. Nothing is downloaded or installed.`,
      btn("Check for updates", check, { kind: "primary", icon: "refresh", big: true })),
    listCard(listRow({ icon: "sliders", title: "Release channel", desc: "Stable is the default. Beta gets new things sooner.", trailing: [seg] })),
    result,
    sectionTitle("What's new"),
    log.length ? h("div", { class: "grid" }, ...shown.map((v) => release(v)), log.length > shown.length ? advanced(`Older versions (${log.length - shown.length})`, ...log.slice(shown.length).map((v) => release(v))) : null)
      : card(empty("file", "No changelog available", "It's built into Paddock, so this usually means an older version.")));
}
function release(v: Row) {
  return h("div", { class: "grid" }, sectionTitle(v.version === "Unreleased" ? "Coming next" : `Version ${v.version}`, v.date ? h("span", { class: "dim" }, v.date) : null),
    ...toArray(v.sections).map((s) => card(h("div", { class: "pad", style: "padding:12px 16px" }, h("div", { class: "row-title", style: "margin-bottom:6px" }, pill(s.name, s.name === "Fixed" ? "ok" : s.name === "Security" ? "bad" : "accent")),
      h("ul", { style: "margin:0;padding-left:18px;display:grid;gap:4px;color:var(--text-2)" }, ...toArray(s.items).map((i) => h("li", {}, plainText(String(i)))))))));
}

/* ========================== Daemon history ========================== */
const KIND: Record<string, { tone: Tone; word: string }> = {
  // The daemon's real event kinds (crates/paddock-core/src/events.rs): dotted, not snake_case.
  "daemon.start": { tone: "ok", word: "started" }, "daemon.stop": { tone: "dim", word: "stopped" }, "daemon.crash_restart": { tone: "bad", word: "crashed" },
  "service.up": { tone: "ok", word: "service up" }, "service.down": { tone: "bad", word: "service down" }, "service.fail": { tone: "bad", word: "service failed" },
  "fpm.died": { tone: "bad", word: "PHP died" }, "fpm.respawned": { tone: "warn", word: "PHP restarted" }, "fpm.respawn_failed": { tone: "bad", word: "PHP won't restart" },
  "backend.start": { tone: "ok", word: "app started" }, "backend.restart": { tone: "warn", word: "app restarted" }, "backend.fail": { tone: "bad", word: "app failed" },
  reconcile: { tone: "dim", word: "refreshed" }, "reconcile.slow": { tone: "warn", word: "slow" },
};
async function historyScreen(): Promise<Node> {
  let since = "24h", site = "";
  const body = h("div", { class: "grid" });
  const sites = toArray(await json("sites").catch(() => [])).map((s) => s.name);
  const paint = async () => {
    let d: Row;
    try { d = await json(["history", "--since", since, ...(site ? ["--site", site] : [])]); } catch (e) { body.replaceChildren(failureRow(e, paint)); return; }
    const up = d.uptime ?? {};
    const evs = toArray(d.events).slice().sort((a, b) => b.ts - a.ts);
    body.replaceChildren(
      h("div", { class: "stats", style: "grid-template-columns:repeat(3,1fr)" },
        h("div", { class: "stat" }, h("div", { class: "k" }, "Uptime, 7 days"), h("div", { class: "v" }, up.percent == null ? "n/a" : `${up.percent.toFixed(1)}`, up.percent == null ? null : h("small", {}, "%"))),
        h("div", { class: "stat" }, h("div", { class: "k" }, "Restarts"), h("div", { class: "v" }, String(up.restarts ?? 0))),
        h("div", { class: "stat" }, h("div", { class: "k" }, "Crashes"), h("div", { class: "v", style: up.crashes ? "color:var(--bad)" : "" }, String(up.crashes ?? 0)))),
      h("p", { class: "sec-note", style: "margin:0" }, up.summary ?? ""),
      evs.length ? card(h("div", { class: "rows" }, evs.map((e) => {
        const k = KIND[e.kind] ?? { tone: "dim" as Tone, word: String(e.kind).replace(/[._]/g, " ") };
        return h("div", { class: "item", style: "align-items:flex-start;padding-block:9px" }, h("span", { class: "hist-time", title: new Date(e.ts * 1000).toLocaleString() }, ago(e.ts)),
          h("div", { class: "main" }, h("div", { class: "t" }, pill(k.word, k.tone, true), e.site ? pill(e.site, "dim") : null), h("div", { class: "d", style: "white-space:normal" }, e.msg + (e.ms ? ` (${e.ms} ms)` : ""))));
      }))) : card(empty("pulse", "Nothing happened", since === "24h" ? "No restarts, crashes or service changes in the last day." : "No events in that time.")));
  };
  paint();
  return h("div", {},
    heroHead("pulse", "History", `What ${APP_NAME}'s background service has been doing: starts, crashes, restarts and slow moments.`),
    h("div", { class: "toolbar" },
      select({ aria: "How far back", value: since, options: [{ value: "1h", label: "Last hour" }, { value: "24h", label: "Last 24 hours" }, { value: "7d", label: "Last 7 days" }], onchange: (v) => { since = v; paint(); } }),
      select({ aria: "Site", value: "", options: [{ value: "", label: "All sites" }, ...sites], onchange: (v) => { site = v; paint(); } }),
      h("span", { class: "grow" }), btn("Refresh", paint, { icon: "refresh" })),
    body, footerCard(icon("info", 16), h("span", { class: "grow" }, "History is kept on this Mac only.")));
}

export const toolScreens: Screen[] = [
  { id: "backups", title: "Backups", home: "settings", tab: "Backups", icon: "download", needs: "snapshot", keywords: "snapshot restore template export import setup move mac backup database", render: backupsScreen },
  { id: "updates", title: "Updates", home: "settings", parent: "about", icon: "download", needs: "update", keywords: "update upgrade version release changelog whats new channel beta stable", render: updatesScreen },
  { id: "history", title: "History", home: "settings", parent: "advanced", icon: "pulse", needs: "history", keywords: "daemon uptime crash restart events log", render: historyScreen },
];
