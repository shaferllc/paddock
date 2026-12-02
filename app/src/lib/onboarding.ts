import { h, btn, dialog, copy, toast, pill } from "./dom";
import { icon } from "./icons";
import { json, run, dpl_path, startDaemon, friendly, type Row } from "./api";
import { openNewSite } from "./newsite";
import { app } from "./ctx";
import { APP_NAME } from "./brand";

export interface SetupItem { id: "daemon" | "dns" | "https" | "ports"; title: string; desc: string; ok: boolean }
export interface SetupState { items: SetupItem[]; complete: boolean; daemonDown: boolean; needsAdmin: boolean }

const bad = (c?: Row) => !!c && (c.status === "warn" || c.status === "fail");

/** Reads the doctor report and reduces it to the four things a first run needs. Null when doctor itself can't run. */
export async function setupState(): Promise<SetupState | null> {
  let rep: Row;
  try { rep = await json<Row>("doctor"); } catch { return null; }
  const cs: Row[] = rep.checks ?? [];
  const by = (id: string) => cs.find((c) => c.id === id);
  const items: SetupItem[] = [
    { id: "daemon", title: "Background service", desc: "Serves your sites", ok: !bad(by("daemon.running")) },
    { id: "dns", title: "Local addresses", desc: "Names ending in .test", ok: !cs.filter((c) => c.id.startsWith("net.resolver.")).some(bad) && !bad(by("net.dns")) },
    { id: "https", title: "Trusted HTTPS", desc: "No browser warnings", ok: !bad(by("tls.ca")) && !bad(by("tls.trust")) },
    { id: "ports", title: "Ports 80 and 443", desc: "Short, clean URLs", ok: !bad(by("net.privports")) && !bad(by("net.proxy")) },
  ];
  const daemonDown = !items[0].ok;
  return { items, complete: items.every((i) => i.ok), daemonDown, needsAdmin: items.slice(1).some((i) => !i.ok) };
}

const q = (s: string) => (/\s/.test(s) ? `"${s}"` : s);

/** The one step that needs a password. There is no in-app admin prompt, so show the exact command. */
export async function adminDialog(): Promise<void> {
  const cmd = `sudo ${q(await dpl_path())} setup`;
  const d = dialog({ title: "One step needs your Mac password", sub: "It sets up local addresses, trusted HTTPS and the short URLs. You only do this once.",
    body: h("div", { class: "grid" },
      h("div", { class: "cmd-block" }, h("code", {}, cmd), btn("Copy", () => copy(cmd, "Command copied"), { small: true, icon: "copy" })),
      h("ol", { class: "steps" }, h("li", {}, "Open Terminal."), h("li", {}, "Paste the command and press Return."), h("li", {}, "Type your Mac password when asked."), h("li", {}, `Come back here. ${APP_NAME} notices on its own.`))),
    actions: [btn("Close", () => d.close(), { kind: "ghost" }), btn("Copy command", async () => { await copy(cmd, "Command copied"); }, { kind: "primary", icon: "copy" }), btn("I've run it, check again", () => { d.close(); app.reload(); })] });
}

/* ---- remembered progress ---------------------------------------------------- *
 * null = never shown; "active" = the welcome has been showing; "done" = finished or dismissed.
 * People who already have sites when they update never see the celebration: it needs "active". */
const KEY = "paddock.welcome", SKIP = "paddock.welcome.import";
export const welcomeState = (): "active" | "done" | null => { try { return localStorage.getItem(KEY) as any; } catch { return null; } };
export const setWelcome = (v: "active" | "done") => { try { localStorage.setItem(KEY, v); } catch { /* private mode: just show it again */ } };
const importSkipped = () => { try { return localStorage.getItem(SKIP) === "1"; } catch { return false; } };

/* ---- tools ------------------------------------------------------------------- */
export interface Tool { id: string; name: string; why: string; ok: boolean; install: string }
/** Composer, Git and Node, from the same machine scan `paddock new` uses. Null when it can't be read. */
export async function toolsState(): Promise<Tool[] | null> {
  try {
    const m = (await json<Row>(["new", "paddock-probe", "--dry-run"])).machine as Row;
    return [
      { id: "composer", name: "Composer", why: "creates Laravel and WordPress projects", ok: !!m.composer, install: "brew install composer" },
      { id: "git", name: "Git", why: "keeps track of your code", ok: !!m.git, install: "xcode-select --install" },
      { id: "node", name: "Node", why: "builds front-end assets and runs Vite", ok: !!m.node, install: "brew install node" },
    ];
  } catch { return null; }
}

/* ---- import from Herd / Valet ------------------------------------------------- */
export interface Importable { tool: string; label: string; sites: number; folders: number; broken: number }
const IMPORTERS: [string, string][] = [["herd", "Laravel Herd"], ["valet", "Laravel Valet"]];
/** Dry run only: nothing is changed until the person presses Import. */
export async function detectImports(): Promise<Importable[]> {
  const out: Importable[] = [];
  await Promise.all(IMPORTERS.map(async ([tool, label], i) => {
    try {
      const p = await json<Row>(["import", tool]);
      if (p.installed && ((p.links?.length ?? 0) + (p.parked?.length ?? 0) > 0)) out[i] = { tool, label, sites: (p.links ?? []).filter((l: Row) => l.exists).length, folders: (p.parked ?? []).length, broken: (p.links ?? []).filter((l: Row) => !l.exists).length };
    } catch { /* the importer isn't available: treat as not found */ }
  }));
  return out.filter(Boolean);
}
const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? "" : "s"}`;

/* ---- the welcome card ------------------------------------------------------------ */
export interface WelcomeData { setup: SetupState | null; sites: number; tools: Tool[] | null; imports: Importable[]; firstSite?: string }

/** 3 steps: set up, bring your sites over, make your first one. Shown until all three are done. */
export function welcome(d: WelcomeData): HTMLElement {
  let st = d.setup;
  let busy = false;
  const setupDone = !!st?.complete;
  const importDone = d.imports.length === 0 || importSkipped() || d.sites > 0;
  const siteDone = d.sites > 0;
  const current = !setupDone ? 1 : !importDone ? 2 : !siteDone ? 3 : 0;

  /* step 1: the four setup checks */
  const list = h("ul", { class: "check", "aria-label": "Setup progress" });
  let working: SetupItem["id"] | null = null;
  const paint = () => list.replaceChildren(...(st?.items ?? []).map((i) => h("li", { class: i.ok ? "ok" : working === i.id ? "working" : "" },
    h("span", { class: "tick", role: "img", "aria-label": i.ok ? "Done" : "Not yet" }, i.ok ? icon("check", 13) : null), h("div", {}, h("b", {}, i.title), h("small", {}, i.desc)))));
  paint();
  const go = async () => {
    if (!st || busy) return;
    busy = true;
    if (st.daemonDown) {
      working = "daemon"; paint();
      try { await startDaemon(); toast(`${APP_NAME} started`); } catch (e) { working = null; paint(); busy = false; toast(friendly(e).message, "bad"); return; }
      working = null;
      const next = await setupState();
      if (next) { st = next; paint(); }
    }
    busy = false;
    if (st.needsAdmin) { await adminDialog(); return; }
    app.reload();
  };
  const onFocus = () => { setupState().then((n) => { if (n && n.complete) app.reload(); else if (n) { st = n; paint(); } }); };
  if (!setupDone) { window.addEventListener("focus", onFocus); app.onLeave(() => window.removeEventListener("focus", onFocus)); }

  /* step 2: import */
  const importBox = d.imports.map((im) => {
    const bits = [im.sites ? plural(im.sites, "site") : "", im.folders ? plural(im.folders, "parked folder") : ""].filter(Boolean).join(" and ");
    return h("div", { class: "imp" }, h("div", { class: "imp-txt" }, h("b", {}, `Found ${im.label}`), h("small", {}, `${bits} can come over.${im.broken ? ` ${plural(im.broken, "site")} whose folder is gone will be skipped.` : ""} ${im.label} keeps working as before.`)),
      btn(`Bring them over`, async () => { try { await run(["import", im.tool, "--apply"]); toast(`Imported from ${im.label}`); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } }, { kind: "soft", icon: "download" }));
  });
  const skip = () => { try { localStorage.setItem(SKIP, "1"); } catch { /* ignore */ } app.reload(); };

  const row = (n: number, title: string, desc: string, done: boolean, extra?: Node | null, action?: Node | null) => h("li", { class: `wstep ${done ? "done" : current === n ? "now" : "later"}`, "aria-current": current === n ? "step" : null },
    h("span", { class: "wnum", "aria-hidden": "true" }, done ? icon("check", 14) : String(n)),
    h("div", { class: "wbody" }, h("div", { class: "whead" }, h("div", {}, h("b", {}, title), h("small", {}, desc)), action ?? null), extra ?? null));

  const toolsRow = d.tools ? h("div", { class: "tools", "aria-label": "Handy tools" },
    h("div", { class: "tools-title" }, "Handy tools", h("small", {}, "Nothing here blocks you. Install them when you need them.")),
    ...d.tools.map((t) => h("div", { class: `tool ${t.ok ? "ok" : ""}` }, h("span", { class: "tick", role: "img", "aria-label": t.ok ? "Installed" : "Not installed" }, t.ok ? icon("check", 12) : null),
      h("div", { class: "tool-txt" }, h("b", {}, t.name), h("small", {}, t.ok ? "Installed" : t.why)),
      t.ok ? null : h("div", { class: "tool-cmd" }, h("code", {}, t.install), btn(null, () => copy(t.install, "Command copied"), { small: true, kind: "ghost", icon: "copy", aria: `Copy install command for ${t.name}` }))))) : null;

  return h("section", { class: "start welcome", "aria-label": "Welcome" },
    h("div", { class: "start-top" }, h("div", { class: "hero-ico" }, icon("sparkle", 28)),
      h("div", { style: "flex:1" }, h("h2", {}, `Welcome to ${APP_NAME}`), h("p", {}, "Three quick steps and your first site is live at a friendly .test address, with HTTPS."))),
    h("ol", { class: "wsteps" },
      row(1, `Set up ${APP_NAME}`, "A one-time setup so sites open at friendly addresses over HTTPS.", setupDone,
        setupDone ? null : list, setupDone ? null : btn(st?.daemonDown ? `Set up ${APP_NAME}` : "Finish setup", go, { kind: "primary", icon: "play", big: current === 1 })),
      row(2, "Bring your sites over", d.imports.length ? "Pull in what you already have. Your old tool is never changed." : "Nothing to import: no Herd or Valet found.",
        importDone, current === 2 ? h("div", { class: "grid" }, ...importBox) : null, current === 2 ? btn("Skip for now", skip, { kind: "ghost", small: true }) : null),
      row(3, "Create your first site", "Start from scratch in one click, or add a folder you already have.", siteDone, null,
        h("div", { class: "row-trail" }, btn("Add a folder", () => openNewSite("existing"), { kind: "ghost" }), btn("New site", () => openNewSite(), { kind: current === 3 ? "primary" : "soft", icon: "plus", big: current === 3 })))),
    toolsRow);
}

/** Shown once, right after the last step. Dismissing remembers it. */
export function allSet(sites: number, first?: string): HTMLElement {
  const dismiss = () => { setWelcome("done"); app.reload(); };
  return h("section", { class: "start celebrate", "aria-label": "You're all set" },
    h("div", { class: "celebrate-ico" }, icon("check", 30)),
    h("h2", {}, "You're all set"),
    h("p", {}, `${plural(sites, "site")} ${sites === 1 ? "is" : "are"} up and running. Every project you add gets its own .test address, HTTPS and the PHP version you pick.`),
    h("div", { class: "row-actions" },
      first ? btn(`Open ${first}`, () => run(["open", first]).catch((e) => toast(friendly(e).message, "bad")), { kind: "primary", big: true, icon: "external" }) : null,
      btn("New site", () => openNewSite(), { icon: "plus" }),
      btn("Done", dismiss, { kind: "ghost" })));
}
