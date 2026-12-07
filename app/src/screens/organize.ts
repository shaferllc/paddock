import { h, btn, pill, select, input, card, listCard, dialog, promptDialog, toast, sectionTitle } from "../lib/dom";
import { projectButtons } from "../lib/repo";
import { icon } from "../lib/icons";
import { run, type Row } from "../lib/api";
import { act } from "../lib/ctx";

/* Projects, groups and links. The model lives in crates/paddock-core/src/organize.rs:
 * a site has at most one project and one group; links are validated http(s) URLs. */

type DAct = (fn: () => Promise<unknown>, msg?: string) => Promise<void>;

/** Same rule as the daemon: http(s) only, no credentials, no spaces, bounded. */
export function isHttpUrl(u: unknown): u is string {
  if (typeof u !== "string" || u.length > 2048 || /[\s\u0000-\u001f]/.test(u)) return false;
  try { const x = new URL(u); return (x.protocol === "http:" || x.protocol === "https:") && !x.username && !x.password && !!x.hostname; }
  catch { return false; }
}

export const LINK_KEYS: [key: string, label: string, ph: string][] = [
  ["production", "Live (production)", "https://example.com"], ["staging", "Staging", "https://staging.example.com"],
  ["preview", "Dev / preview", "https://dev.example.com"], ["repo", "Repository", "https://github.com/acme/site"],
  ["ci", "CI", "https://github.com/acme/site/actions"], ["monitoring", "Monitoring", "https://status.example.com"],
  ["issues", "Issue tracker", "https://github.com/acme/site/issues"], ["hosting", "Hosting dashboard", "https://dash.host.com"],
  ["health", "Health check", "https://example.com/up"],
];

/** Open through the CLI, which re-validates the URL before handing it to the OS. */
export const openLink = (site: string, key: string) => act(() => run(["links", "open", site, key]), undefined, { reload: false });

/* ---- list view state ---- */
export type View = "flat" | "project" | "group";
const store = (k: string, v?: string): string | null => { try { if (v !== undefined) localStorage.setItem(k, v); return localStorage.getItem(k); } catch { return null; } };
export const viewPref = (): View => { const v = store("paddock.sites.view"); return v === "flat" || v === "group" ? v : "project"; };
export const setViewPref = (v: View) => store("paddock.sites.view", v);
const collapsedSet = (): Set<string> => { try { return new Set(JSON.parse(store("paddock.sites.collapsed") ?? "[]")); } catch { return new Set(); } };
const toggleCollapsed = (id: string) => { const s = collapsedSet(); s.has(id) ? s.delete(id) : s.add(id); store("paddock.sites.collapsed", JSON.stringify([...s])); };

/** Small prod / staging badges that open the live site. Rendered outside the row's main button. */
export function envBadges(s: Row): Node[] {
  const out: Node[] = [];
  for (const [key, text, tone] of [["production", "prod", "ok"], ["staging", "staging", "info"]] as const) {
    const url = s.links?.[key];
    if (!isHttpUrl(url)) continue;
    out.push(h("button", { type: "button", class: "pill-btn env-badge", "data-env": key, title: `Open ${url}`, "aria-label": `Open ${key} for ${s.name}`, onclick: () => openLink(s.name, key) }, pill(text, tone)));
  }
  return out;
}

/** Project / group names in use, with their sites. */
export function buckets(list: Row[], by: "project" | "group"): Map<string, Row[]> {
  const m = new Map<string, Row[]>();
  for (const s of list) { const k = s[by]; if (k) m.set(k, [...(m.get(k) ?? []), s]); }
  return new Map([...m].sort((a, b) => a[0].localeCompare(b[0])));
}

/** Sites grouped into collapsible sections. `row` draws one site. */
export function groupedList(list: Row[], view: View, row: (s: Row) => Node, rerender: () => void): Node {
  if (view === "flat") return listCard(...list.map(row));
  const other = view === "project" ? "group" : "project";
  const named = buckets(list, view);
  const none = list.filter((s) => !s[view]);
  const collapsed = collapsedSet();
  const section = (name: string, sites: Row[], real: boolean) => {
    const id = `${view}:${name}`;
    const open = !collapsed.has(id);
    const sub = new Map<string, Row[]>(); // second level: the other axis
    for (const s of sites) { const k = s[other] ?? ""; sub.set(k, [...(sub.get(k) ?? []), s]); }
    const parts = [...sub].sort((a, b) => (a[0] === "" ? -1 : b[0] === "" ? 1 : a[0].localeCompare(b[0])));
    const body = h("div", { class: "org-body", hidden: !open, id: `org-${id.replace(/\W/g, "-")}` },
      ...parts.flatMap(([k, ss]) => [k && real ? h("div", { class: "org-sub" }, icon("folder", 12), k) : null, listCard(...ss.map(row))]));
    return h("section", { class: "org", "data-org": name },
      h("div", { class: "org-head" },
        h("button", { type: "button", class: "org-toggle", "aria-expanded": String(open), "aria-controls": body.id, onclick: () => { toggleCollapsed(id); rerender(); } },
          icon("chevron", 14), h("span", { class: "org-name" }, name), pill(String(sites.length), "dim")),
        real && view === "project" ? btn("Overview", () => projectOverview(name, list), { small: true, kind: "ghost", aria: `Overview of ${name}` }) : null),
      body);
  };
  return h("div", { class: "org-list" },
    ...[...named].map(([n, ss]) => section(n, ss, true)),
    none.length ? section(named.size ? `No ${view}` : "All sites", none, false) : null);
}

/** Filter chips: All, each project, Unassigned. */
export function projectChips(list: Row[], current: string | null, set: (p: string | null) => void): Node | null {
  const names = [...buckets(list, "project").keys()];
  if (!names.length) return null;
  const chip = (label: string, val: string | null, n: number) =>
    h("button", { type: "button", class: "org-chip", "aria-pressed": String(current === val), "data-project": val ?? "*", onclick: () => set(val) }, label, h("span", { class: "n" }, String(n)));
  const unassigned = list.filter((s) => !s.project).length;
  return h("div", { class: "org-chips", role: "group", "aria-label": "Filter by project" },
    chip("All", null, list.length), ...names.map((n) => chip(n, n, list.filter((s) => s.project === n).length)), unassigned ? chip("No project", "", unassigned) : null);
}

/** Read-only overview of one project: every site with its environments. */
export function projectOverview(name: string, list: Row[]) {
  const sites = list.filter((s) => s.project === name);
  const groups = [...new Set(sites.map((s) => s.group).filter(Boolean))];
  const body = h("div", { class: "grid" },
    projectButtons(name),
    h("p", { class: "dim" }, `${sites.length} ${sites.length === 1 ? "site" : "sites"}${groups.length ? ` in ${groups.length} ${groups.length === 1 ? "group" : "groups"}: ${groups.join(", ")}` : ""}.`),
    card(h("table", { class: "mail-table org-table" },
      h("thead", {}, h("tr", {}, ...["Site", "Group", "Live", "Staging", "Owner"].map((c) => h("th", { scope: "col" }, c)))),
      h("tbody", {}, ...sites.map((s) => h("tr", { "data-site": s.name },
        h("td", {}, h("strong", {}, s.name), s.serving ? null : h("span", { class: "dim" }, " paused")),
        h("td", {}, s.group ?? ""),
        ...(["production", "staging"] as const).map((k) => h("td", {}, isHttpUrl(s.links?.[k]) ? btn(String(s.links[k]).replace(/^https?:\/\//, ""), () => openLink(s.name, k), { small: true, kind: "ghost", icon: "external", aria: `Open ${k} for ${s.name}` }) : h("span", { class: "dim" }, "not set"))),
        h("td", {}, s.links?.owner ?? "")))))));
  dialog({ title: name, sub: "Project overview", body, wide: true });
}

/** Project and group pickers for the drawer: pick an existing one or make a new one. */
export function organizeRows(s: Row, all: Row[], dact: DAct): Node[] {
  const picker = (kind: "project" | "group") => {
    const names = [...buckets(all, kind).keys()];
    if (s[kind] && !names.includes(s[kind])) names.push(s[kind]);
    return select({ aria: `${kind === "project" ? "Project" : "Group"} for ${s.name}`, value: s[kind] ?? "",
      options: [{ value: "", label: `No ${kind}` }, ...names.map((n) => ({ value: n, label: n })), { value: "\u0000new", label: `New ${kind}…` }],
      onchange: async (v) => {
        if (v === "\u0000new") {
          const n = await promptDialog({ title: `New ${kind}`, label: `${kind === "project" ? "Project" : "Group"} name`, placeholder: kind === "project" ? "Acme" : "Internal tools", confirm: "Create", hint: kind === "project" ? "A client or product. A site is in one project." : "A folder, inside a project or on its own." });
          if (n) dact(() => run([kind, "add", n, s.name]), `${s.name} is in ${kind} ${n}`); else dact(async () => {});
          return;
        }
        dact(() => run(v ? [kind, "add", v, s.name] : [kind, "remove", s.name]), v ? `${s.name} is in ${kind} ${v}` : `${s.name} is in no ${kind}`);
      } });
  };
  return [h("div", { class: "k" }, "Project"), h("div", { class: "v" }, picker("project")), h("div", { class: "k" }, "Group"), h("div", { class: "v" }, picker("group"))];
}

/** The "Links and environments" card: inline edit for every link, Open where it is a safe URL. */
export function linksBlock(s: Row, all: Row[], dact: DAct): Node {
  const links: Row = s.links ?? {};
  const save = (key: string, value: string) => {
    const v = value.trim();
    if ((links[key] ?? "") === v) return;
    if (v && key !== "owner" && key !== "notes" && !isHttpUrl(v)) { toast("Use a full address that starts with http:// or https://", "bad"); dact(async () => {}); return; }
    dact(() => run(v ? ["links", "set", s.name, key, v] : ["links", "unset", s.name, key]), v ? "Saved" : "Cleared");
  };
  const urlRow = (key: string, label: string, ph: string) => {
    const el = input({ aria: label, placeholder: ph, value: links[key] ?? "", mono: true, width: "100%" });
    el.setAttribute("data-link", key);
    el.addEventListener("change", () => save(key, el.value));
    return [h("div", { class: "k" }, label), h("div", { class: "v link-v" }, el,
      isHttpUrl(links[key]) ? btn(null, () => openLink(s.name, key), { icon: "external", aria: `Open ${label}`, kind: "ghost", small: true }) : null)];
  };
  const owner = input({ aria: "Owner or client", placeholder: "Acme Ltd, jo@acme.com", value: links.owner ?? "", width: "100%" });
  owner.addEventListener("change", () => save("owner", owner.value));
  const notes = h("textarea", { class: "input notes", "aria-label": "Notes", placeholder: "Anything worth remembering: logins live in the password manager, deploys on Fridays…", rows: "3", maxlength: "2000" }) as HTMLTextAreaElement;
  notes.value = links.notes ?? "";
  notes.addEventListener("change", () => save("notes", notes.value));
  const cLabel = input({ aria: "Link label", placeholder: "Figma", width: "130px" }), cUrl = input({ aria: "Link address", placeholder: "https://…", mono: true, width: "100%" });
  const addCustom = () => {
    if (!cLabel.value.trim() || !isHttpUrl(cUrl.value.trim())) { toast("Give the link a name and a full http:// or https:// address.", "bad"); return; }
    dact(() => run(["links", "add", s.name, cLabel.value.trim(), cUrl.value.trim()]), "Link added");
  };
  cUrl.addEventListener("keydown", (e) => { if (e.key === "Enter") addCustom(); });
  const custom: Row[] = links.custom ?? [];
  return card(h("div", { class: "kv links-kv", "data-links": s.name },
    ...organizeRows(s, all, dact),
    ...LINK_KEYS.flatMap(([k, l, p]) => urlRow(k, l, p)),
    h("div", { class: "k" }, "Owner / client"), h("div", { class: "v" }, owner),
    h("div", { class: "k" }, "Notes"), h("div", { class: "v" }, notes),
    ...custom.flatMap((c) => [h("div", { class: "k" }, c.label), h("div", { class: "v link-v" }, h("span", { class: "mono grow trunc" }, c.url),
      isHttpUrl(c.url) ? btn(null, () => openLink(s.name, c.label), { icon: "external", aria: `Open ${c.label}`, kind: "ghost", small: true }) : null,
      btn(null, () => dact(() => run(["links", "unset", s.name, c.label]), "Link removed"), { icon: "trash", aria: `Remove ${c.label}`, kind: "ghost", small: true }))]),
    h("div", { class: "k" }, "Add a link"), h("div", { class: "v link-v" }, cLabel, cUrl, btn(null, addCustom, { icon: "plus", aria: "Add link", small: true, kind: "ghost" }))));
}

export const linksSection = (s: Row, all: Row[], dact: DAct): Node[] => [sectionTitle("Links and environments"), linksBlock(s, all, dact)];
