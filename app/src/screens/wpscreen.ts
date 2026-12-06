/* The WordPress screen (sidebar): every WordPress site Paddock serves, a way to make or add one, and per-site
 * plugins, themes and users. Reads go through the read-only wp-cli allow-list; the one acting command
 * (update all plugins) is a named Rust action and asks first. Per-site wiring, import and wp-admin reuse the
 * block that also lives in a site's Server tab (wordpress.ts). */
import { h, btn, pill, input, card, dialog, confirmDialog, empty, tabs, toast, mono, heroHead, listRow, listCard, footerCard, type Tone } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, wpRead, wpAct, openTool, openWpAdmin, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { openNewSite } from "../lib/newsite";
import { section } from "../lib/ui";
import { isWordPress, wordpressBlock } from "./wordpress";
import type { Screen } from "../lib/types";

const LAYOUT: Record<string, string> = { classic: "Classic", bedrock: "Bedrock", subfolder: "Core in wordpress/" };
const MULTI: Record<string, string> = { subdomains: "Multisite (subdomains)", subdirectories: "Multisite (subdirectories)" };
/** The last status we saw per site, so a revisit paints at once and then refreshes. */
const seen = new Map<string, Row>();

const wpVersion = (s: Row) => /^WordPress\s+(\S+)/.exec(s.framework ?? "")?.[1];
const openSiteUrl = (name: string) => run(["open", name]).then(() => toast(`Opening ${name}`, "info", 2000)).catch((e) => toast(friendly(e).message, "bad"));
const adminUrl = (s: Row, st?: Row) => st?.admin_url ?? `${s.url.replace(/\/$/, "")}/wp-admin/`;
const openAdmin = (s: Row, st?: Row) => openWpAdmin(adminUrl(s, st)).catch((e) => toast(friendly(e).message, "bad"));

/** What the pills under a site's name say, from `paddock wp status`. */
function metaPills(s: Row, st: Row): Node[] {
  const w = (st.wired ?? {}) as Record<string, boolean>;
  const wired = !!w.config_block && !!w.database && !!w.mu_plugin;
  const out: Node[] = [pill(LAYOUT[st.layout] ?? st.layout, "info")];
  if (MULTI[st.multisite]) out.push(pill(MULTI[st.multisite], "accent"));
  if (wpVersion(s)) out.push(pill(`WP ${wpVersion(s)}`, "dim"));
  if (s.php) out.push(pill(`PHP ${s.php}`, "dim"));
  out.push(pill(wired ? "wired" : "not wired", wired ? "ok" : "warn", true));
  if (w.wp_cron_disabled) out.push(pill("cron on scheduler", "ok", true));
  if (st.debug_log?.exists) out.push(pill("debug.log", "warn", true));
  return out;
}

async function wordpressScreen(): Promise<Node> {
  const all = toArray(await json("sites")).filter(isWordPress);
  let q = "";
  const listEl = h("div", {});

  const row = (s: Row) => {
    const meta = h("div", { class: "toolbar", style: "margin:4px 0 0;gap:6px" });
    const paintMeta = (st: Row) => meta.replaceChildren(...metaPills(s, st));
    const cached = seen.get(s.name);
    if (cached) paintMeta(cached);
    else meta.replaceChildren(h("span", { class: "skel", "data-testid": "wp-meta-skel", style: "display:inline-block;height:18px;width:220px" }));
    json(["wp", "status", s.name]).then((st) => { seen.set(s.name, st); paintMeta(st); })
      .catch(() => meta.replaceChildren(pill("details unavailable", "dim")));
    const el = listRow({ icon: "pen", title: s.name, go: () => openWpSite(s), label: `Manage ${s.name}`,
      badge: s.serving ? null : pill("paused", "dim"),
      desc: h("div", {}, mono(s.url), meta),
      trailing: [btn("Open site", () => openSiteUrl(s.name), { small: true, icon: "external" }),
        btn("Open wp-admin", () => openAdmin(s, seen.get(s.name)), { small: true, icon: "key" })] });
    el.dataset.testid = `wp-row-${s.name}`;
    return el;
  };
  const paint = () => {
    const rows = all.filter((s) => !q || `${s.name} ${s.host} ${s.php ?? ""} ${seen.get(s.name)?.layout ?? ""} ${s.stack ?? ""}`.toLowerCase().includes(q));
    listEl.replaceChildren(rows.length ? listCard(...rows.map(row)) : card(empty("search", "No WordPress sites match", "Try a different word.", btn("Clear search", () => { q = ""; search.value = ""; paint(); }))));
  };
  const search = input({ aria: "Search WordPress sites", placeholder: "Find a WordPress site", oninput: (v) => { q = v.trim().toLowerCase(); paint(); } });

  const create = () => openNewSite("new", { stack: "wordpress", confirm: true, after: "wordpress" });
  const addExisting = () => openNewSite("existing", { onLinked: offerWire });
  const actions = [btn("Add existing folder", addExisting, { icon: "folder" }), btn("New WordPress site", create, { kind: "primary", icon: "plus", big: true })];

  if (!all.length) {
    return h("div", {}, heroHead("pen", "WordPress", "Create a WordPress site, or point Paddock at one you already have. Plugins, themes, mail and the database are managed from here.", ...actions),
      card(empty("pen", "No WordPress sites yet", "Paddock finds WordPress by its wp-config.php or wp-content folder.", btn("New WordPress site", create, { kind: "primary", icon: "plus" }), btn("Add existing folder", addExisting, { icon: "folder" }))),
      listCard(
        listRow({ icon: "plus", title: "1. Create or add", desc: "A new site downloads WordPress and makes its database. An existing folder is linked as it is." }),
        listRow({ icon: "link", title: "2. Wire it", desc: "Wiring puts the database login, https and a mail catcher in place, with a backup of what it changes." }),
        listRow({ icon: "box", title: "3. Manage it", desc: "See plugins, themes and users, update plugins, import a dump, and read debug.log." })));
  }
  paint();
  return h("div", {},
    heroHead("pen", "WordPress", "Every WordPress site Paddock serves. Open one to manage its plugins, themes, users, database and mail.", ...actions),
    h("div", { class: "toolbar" }, h("div", { class: "search-wrap grow" }, icon("search", 14), search)),
    listEl,
    footerCard(icon("check", 16), h("span", { class: "grow" }, `${all.length} WordPress ${all.length === 1 ? "site" : "sites"}.`), h("span", { class: "dim" }, "Click a site to manage it.")));
}

/** After "Add existing folder": if it is WordPress, offer to wire the database and mail. Nothing is written until the person agrees. */
async function offerWire(name: string) {
  let s: Row | undefined;
  try { s = toArray(await json("sites")).find((x) => x.name === name); } catch { /* the list reloads on its own */ }
  if (!s) { toast("Added. It may take a moment to show up."); return; }
  if (!isWordPress(s)) { toast(`Added ${name}. It doesn't look like WordPress, so it isn't in this list.`, "info", 6000); return; }
  if (!(await confirmDialog({ title: `Wire ${name}'s database and mail?`, confirm: "Wire database and mail",
    message: "Writes DB_HOST, DB_NAME, DB_USER and DB_PASSWORD from your running MySQL or MariaDB into one marked block, and installs the small mail mu-plugin. Files it changes are saved under ~/.paddock/state first." }))) return;
  await act(async () => { await run(["wire", name, "database", "--apply"]); await run(["wire", name, "mail", "--apply"]); }, `${name} is wired`);
}

/* ---------------- one site ---------------- */
const TABS = [{ id: "overview", label: "Overview" }, { id: "plugins", label: "Plugins" }, { id: "themes", label: "Themes" }, { id: "users", label: "Users" }];

function openWpSite(s: Row) {
  const body = h("div", { class: "grid", "data-testid": "wp-site" });
  const panel = h("div", { class: "grid" });
  const dlg = dialog({ title: s.name, sub: s.url, side: true, body });
  const show = (id: string) => {
    body.replaceChildren(tabs(TABS, id, show), panel);
    panel.replaceChildren(id === "overview" ? overview(s, () => show("overview")) : id === "users" ? usersTab(s) : listTab(s, id === "plugins" ? "plugin" : "theme", () => show(id)));
  };
  show("overview");
  return dlg;
}

function overview(s: Row, again: () => void): Node {
  const snapshot = async () => {
    if (!(await confirmDialog({ title: `Snapshot ${s.name}?`, confirm: "Take snapshot", message: "Saves the database and the uncommitted files so you can roll back. Restore it from the site's Backups tab." }))) return;
    await act(() => run(["snapshot", "create", s.name]), `Snapshot of ${s.name} saved`, { reload: false });
  };
  const tool = (t: string, what: string) => async () => { try { await openTool(t); toast(`Pick "${s.name}" in ${what}`, "info", 5000); } catch (e) { toast(friendly(e).message, "bad"); } };
  const dact = async (fn: () => Promise<unknown>, msg?: string) => { if (await act(fn, msg, { reload: false })) again(); };
  return h("div", { class: "grid" },
    h("div", { class: "toolbar", style: "margin:0" },
      btn("Open site", () => openSiteUrl(s.name), { icon: "external", kind: "primary" }),
      btn("Snapshot", snapshot, { icon: "download", title: "Back up the database and files" }),
      btn("debug.log in Live logs", tool("logs", "the Live logs source list"), { icon: "terminal" }),
      btn("Open in Exceptions", tool("exceptions", "Exceptions"), { icon: "alert" }),
      btn("Site drawer", () => app.openSite(s.name, "overview"), { icon: "globe", kind: "ghost" })),
    section(null, async () => (await wordpressBlock(s, dact, false)) ?? empty("pen", "Not a WordPress site", "Paddock couldn't find wp-config.php or wp-content here.")));
}

interface Item { name: string; status?: string; update?: string; version?: string; update_version?: string }
const STATUS_TONE: Record<string, Tone> = { active: "ok", "active-network": "ok", inactive: "dim", "must-use": "info", dropin: "info", parent: "info" };

/** wp-cli prints PHP notices before the JSON now and then; take from the first `[`. */
async function readList<T>(site: string, line: string): Promise<T[]> {
  const out = await wpRead(site, `${line} --format=json`);
  const at = out.indexOf("[");
  if (at < 0) throw new Error(out.trim().split("\n")[0] || "wp-cli returned nothing");
  try { return JSON.parse(out.slice(at)) as T[]; } catch { throw new Error("wp-cli's answer wasn't a list Paddock could read"); }
}

function listTab(s: Row, kind: "plugin" | "theme", reload: () => void): Node {
  const label = kind === "plugin" ? "Plugins" : "Themes";
  return section(null, async () => {
    const items = await readList<Item>(s.name, `${kind} list`);
    const due = items.filter((i) => i.update === "available");
    const updateAll = async () => {
      if (!(await confirmDialog({ title: `Update ${due.length} ${due.length === 1 ? "plugin" : "plugins"} on ${s.name}?`, confirm: `Update ${due.length}`,
        message: `Runs "wp plugin update --all": ${due.map((d) => d.name).join(", ")}. Plugin files change on disk and an update can break a site. Take a snapshot first if you may want to go back.` }))) return;
      await act(async () => { await wpAct(s.name, "plugin-update-all"); }, "Plugins updated", { reload: false });
      reload();
    };
    const rows = items.map((i) => listRow({ icon: kind === "plugin" ? "box" : "layers", title: i.name,
      badge: [pill(i.status ?? "unknown", STATUS_TONE[i.status ?? ""] ?? "dim"), i.update === "available" ? pill(i.update_version ? `update to ${i.update_version}` : "update available", "warn", true) : null],
      desc: i.version ? `Version ${i.version}` : undefined }));
    return [
      h("div", { class: "toolbar", style: "margin:0" }, h("span", { class: "grow dim" }, `${items.length} ${label.toLowerCase()}, ${due.length} with an update.`),
        kind === "plugin" ? btn("Update all plugins", updateAll, { icon: "refresh", kind: "primary", disabled: !due.length, title: due.length ? undefined : "Everything is up to date" }) : null),
      items.length ? listCard(...rows) : card(empty("box", `No ${label.toLowerCase()}`, "wp-cli found none.")),
      kind === "theme" ? h("p", { class: "dim", style: "font-size:12.5px" }, "Themes are listed only. Update them from wp-admin.") : null,
    ];
  });
}

function usersTab(s: Row): Node {
  return section(null, async () => {
    const users = await readList<Row>(s.name, "user list");
    return [users.length ? listCard(...users.map((u) => listRow({ icon: "key", title: u.user_login, badge: pill(String(u.roles ?? "no role"), "info"),
      desc: [u.display_name && u.display_name !== u.user_login ? u.display_name : null, u.user_email].filter(Boolean).join("  ·  ") }))) : card(empty("key", "No users", "wp-cli found none.")),
    h("p", { class: "dim", style: "font-size:12.5px" }, "Read-only. Add or edit users in wp-admin.")];
  });
}

export const wordpressScreens: Screen[] = [
  { id: "wordpress", title: "WordPress", home: "wordpress", icon: "pen", keywords: "wp plugins themes bedrock multisite wp-admin wp-cli blog cms users", render: wordpressScreen },
];
