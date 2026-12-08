import { h, btn, pill, input, field, card, empty, toggle, confirmDialog, copy, mono, sectionTitle, toast, dialog, heroHead, listRow, listCard, footerCard, advanced, type Tone, type Kid } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, runFix, toArray, lines, dpl_path, getHealth, startDaemon, refreshHealth, friendly, has, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { setupState, adminDialog } from "../lib/onboarding";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";

/* ---- theme -------------------------------------------------------------------- */
type Pref = "system" | "dark" | "light";
export const themePref = (): Pref => {
  const q = new URLSearchParams(location.search).get("theme");
  if (q === "dark" || q === "light") return q;
  return (localStorage.getItem("theme") as Pref) || "dark";
};
export function setTheme(p: Pref, persist = true) {
  if (persist) localStorage.setItem("theme", p);
  const eff = p === "system" ? (matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark") : p;
  document.documentElement.dataset.theme = eff;
  document.querySelectorAll('[aria-label="Switch theme"]').forEach((b) => b.replaceChildren(icon(eff === "dark" ? "sun" : "moon", 16)));
}
export const cycleTheme = () => setTheme(document.documentElement.dataset.theme === "dark" ? "light" : "dark");

/* ========================== Doctor ========================== */
const TONE: Record<string, Tone> = { pass: "ok", warn: "warn", fail: "bad", info: "dim" };
const LABEL: Record<string, string> = { pass: "Healthy", warn: "Warning", fail: "Problem", info: "Info" };
const ICON: Record<string, string> = { pass: "check", warn: "alert", fail: "x", info: "info" };

async function doctorScreen(): Promise<Node> {
  const rep = await json<Row>("doctor");
  const checks: Row[] = rep.checks ?? [], sum = rep.summary ?? {};
  let onlyIssues = false;
  const body = h("div", {});
  const paint = () => {
    body.replaceChildren(...(rep.categories ?? [...new Set(checks.map((c) => c.category))]).flatMap((cat: string) => {
      const rows = checks.filter((c) => c.category === cat && (!onlyIssues || c.status === "warn" || c.status === "fail"));
      if (!rows.length) return [];
      const worst = rows.some((r) => r.status === "fail") ? "bad" : rows.some((r) => r.status === "warn") ? "warn" : "ok";
      return [sectionTitle(cat, h("i", { class: `dot ${worst}`, "aria-hidden": "true" })), card(h("div", { class: "rows" }, rows.map(checkRow)))];
    }));
    if (!body.childNodes.length) body.append(card(empty("check", "All clear", "Every check passes.")));
  };
  const checkRow = (c: Row) => {
    const fix = c.fix;
    const runnable = fix?.command && !fix.sudo && !fix.placeholder && !String(fix.command).includes("<") && ["paddock", "dpl"].includes(String(fix.command).split(/\s+/)[0]);
    return h("div", { class: "item", style: "align-items:flex-start;padding-block:10px" },
      h("span", { style: `color:var(--${TONE[c.status] === "dim" ? "text-3" : TONE[c.status]});margin-top:2px`, role: "img", "aria-label": LABEL[c.status] }, icon(ICON[c.status] ?? "info", 16)),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, c.title)),
        h("div", { class: "d", style: "white-space:normal" }, c.detail), c.hint ? h("div", { class: "d", style: "white-space:normal;margin-top:2px" }, c.hint) : null),
      c.status !== "pass" && c.status !== "info" && fix?.command ? h("div", { class: "acts" }, runnable
        ? btn(fix.label || "Fix", () => act(() => runFix(fix.command, !!fix.sudo, !!fix.placeholder), "Fixed"), { small: true, kind: "soft", icon: "wrench" })
        : btn("Copy command", () => copy(String(fix.command).replace(/^(?:paddock|pdk|dpl)\b/, ""), "Command copied").then(async () => { const p = await dpl_path(); copy(`${fix.sudo ? "sudo " : ""}${String(fix.command).replace(/^(?:paddock|pdk|dpl)\b/, p)}`, "Command copied"); }), { small: true, icon: "copy", title: fix.sudo ? "Needs sudo, so run it in a terminal" : "Run it in a terminal" })) : null);
  };
  paint();
  return h("div", {},
    heroHead("pulse", "Health check", "A full look at the background service, addresses, HTTPS, PHP and your tools. Safe fixes run in one click.", btn("Check again", () => app.reload(), { kind: "primary", icon: "refresh", big: true })),
    h("div", { class: "stats" }, ...[["Healthy", sum.pass, "ok"], ["Warnings", sum.warn, "warn"], ["Problems", sum.fail, "bad"], ["Info", sum.info, "dim"]].map(([k, v, t]) =>
      h("div", { class: "stat" }, h("div", { class: "k" }, k), h("div", { class: "v", style: v && t !== "dim" ? `color:var(--${t})` : "" }, String(v ?? 0))))),
    h("div", { class: "toolbar" },
      btn("Fix safe problems", async () => { try { const out = await run(["doctor", "--fix"]); dialog({ title: "Safe fixes", body: h("pre", {}, out.trim()) }); } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "wrench", title: "Reloads Paddock and starts stopped services. Installs and removes nothing." }),
      btn("Save bug report", async () => { try { const out = await run(["bug-report"]); dialog({ title: "Bug report saved", body: h("pre", {}, out.trim()) }); } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "file" }),
      btn("Free up space", cleanupDialog, { icon: "trash" })),
    h("div", { class: "toolbar" }, h("span", { class: "dim" }, "Only show warnings and problems"), toggle(false, "Only show issues", (v) => { onlyIssues = v; paint(); })),
    body);
}

async function cleanupDialog() {
  let plan = "";
  try { plan = (await run(["cleanup"])).trim(); } catch (e) { toast(friendly(e).message, "bad"); return; }
  const ok = await confirmDialog({ title: "Free up space?", message: plan, confirm: "Clean up", danger: true });
  if (ok) await act(() => run(["cleanup", "--apply"]), "Cleaned up", { reload: false });
}

/* ========================== Set up (trust, addresses, ports) ========================== */
async function setupScreen(): Promise<Node> {
  const st = await setupState();
  const bin = await dpl_path();
  const q = (s: string) => (/\s/.test(s) ? `"${s}"` : s);
  const items = st?.items ?? [];
  return h("div", {},
    heroHead("shield", "Set up", `One-time steps so your sites open at friendly https addresses. ${APP_NAME} never asks for your password in the background.`,
      st && !st.complete ? btn(st.needsAdmin ? "Finish setup" : `Start ${APP_NAME}`, () => (st.needsAdmin ? adminDialog() : startDaemon().then(() => app.reload())), { kind: "primary", icon: "play", big: true }) : null),
    items.length ? listCard(...items.map((i) => listRow({ icon: i.ok ? "check" : "alert", tone: i.ok ? "ok" : "warn", title: i.title, desc: i.ok ? `${i.desc}. All set.` : `${i.desc}. Not set up yet.` }))) : card(empty("alert", "Couldn't read your setup", "The health check didn't run.", btn("Try again", () => app.reload(), { icon: "refresh" }))),
    st?.complete ? footerCard(icon("check", 16), h("span", { class: "grow" }, "Everything is set up.")) : null,
    advanced("Undo these changes", h("p", { class: "dim" }, "These need your Mac password, so run them in Terminal."),
      listCard(...[["unsetup", "Stop routing .test and release ports 80 and 443"], ["untrust", "Stop trusting the local HTTPS certificate"], ["untakeover", "Give ports 80 and 443 back"]].map(([c, d]) => listRow({ icon: "copy", title: d, desc: `sudo ${q(bin)} ${c}`, go: () => copy(`sudo ${q(bin)} ${c}`, "Command copied"), label: `Copy command to ${d}` })))));
}

/* ========================== AI / MCP ========================== */
const CLIENT: Record<string, string> = { "claude-code": "Claude Code", cursor: "Cursor", vscode: "VS Code", windsurf: "Windsurf", codex: "Codex" };
async function mcpScreen(): Promise<Node> {
  const cl = toArray(await json(["mcp", "status"]));
  const on = cl.filter((c) => c.installed).length;
  const name = (c: Row) => CLIENT[c.client] ?? c.client;
  return h("div", {},
    heroHead("sparkle", "AI", `Let your coding assistant see your sites, switch PHP versions, read logs and run health checks through ${APP_NAME}.`,
      on < cl.length ? btn("Connect all", () => act(() => run(["mcp", "install", "--client", "all"]), "Connected to every assistant"), { icon: "sparkle", kind: "primary", big: true }) : null),
    cl.length ? listCard(...cl.map((c) => listRow({ icon: "sparkle", tone: c.installed ? "on" : undefined, title: name(c), desc: c.installed ? "Connected" : "Not connected",
      trailing: [toggle(!!c.installed, `Connect ${name(c)}`, (v) => act(() => run(["mcp", v ? "install" : "uninstall", "--client", c.client]), v ? `Connected to ${name(c)}` : `Removed from ${name(c)}`, { reload: false }).then((ok) => { if (!ok) throw new Error("x"); }))] })))
      : card(empty("sparkle", "No assistants found", "Install Claude Code, Cursor, VS Code or Codex and they show up here.")),
    footerCard(icon("info", 16), h("span", { class: "grow" }, `${on} of ${cl.length} connected. Restart an assistant after connecting it so it picks ${APP_NAME} up.`)),
    advanced("Advanced", h("p", { class: "dim" }, "Each switch edits that tool's own config file."), listCard(...cl.map((c) => listRow({ icon: "folder", title: name(c), desc: c.config })))));
}

/* ========================== Settings ========================== */
const seg = (items: [string, string][], cur: string, on: (v: string) => void) => {
  const el = h("div", { class: "seg", role: "group" });
  const p = (c: string) => el.replaceChildren(...items.map(([v, l]) => h("button", { type: "button", "aria-pressed": String(c === v), onclick: () => { on(v); p(v); } }, l)));
  p(cur); return el;
};
async function generalScreen(): Promise<Node> {
  const [auto, tlds] = await Promise.all([run(["daemon", "status"]).catch(() => ""), json("tld").then(toArray).catch(() => [] as any[])]);
  const hh = getHealth();
  const autoOn = /installed/i.test(auto) && !/not installed/i.test(auto);
  return h("div", {},
    heroHead("sliders", "Settings", `How ${APP_NAME} looks and behaves. The defaults are fine for most people.`),
    listCard(
      listRow({ icon: "moon", title: "Appearance", desc: "Dark, light, or follow your Mac.", trailing: [seg([["dark", "Dark"], ["light", "Light"], ["system", "Auto"]], themePref(), (v) => setTheme(v as Pref))] }),
      listRow({ icon: "power", tone: autoOn ? "on" : undefined, title: "Start when I log in", desc: autoOn ? `${APP_NAME} is always ready after a restart.` : `Turn on so your sites are up as soon as you log in.`,
        trailing: [toggle(autoOn, "Start when I log in", (on) => act(() => run(["daemon", on ? "install" : "uninstall"]), on ? "Will start at login" : "Won't start at login", { reload: false }).then((ok) => { if (!ok) throw new Error("x"); }))] }),
      listRow({ icon: "pulse", tone: hh.state === "up" ? "ok" : "bad", title: hh.state === "up" ? `${APP_NAME} is running` : `${APP_NAME} isn't running`, desc: hh.state === "up" ? [hh.version && `Version ${hh.version}`, hh.uptime && `up ${hh.uptime}`].filter(Boolean).join("  ·  ") || "Everything looks good." : "Your sites are offline until it starts.",
        trailing: hh.state === "up" ? [] : [btn("Start", async () => { try { await startDaemon(); toast(`${APP_NAME} started`); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } }, { kind: "primary", small: true, icon: "play" })] }),
      listRow({ icon: "globe", title: "Address ending", desc: tlds.length ? `Sites open at name.${tlds[0]}${tlds.length > 1 ? `  ·  also ${tlds.slice(1).map((t: string) => "." + t).join(", ")}` : ""}` : "Sites open at name.test" })),
    footerCard(icon("info", 16), h("span", { class: "grow" }, "Looking for more? Advanced has the health check, restart tools and domain options.")));
}
async function advancedScreen(): Promise<Node> {
  const [resText, tlds] = await Promise.all([run(["resolution"]).catch(() => ""), json("tld").then(toArray).catch(() => null)]);
  const mode = /mode:\s*(\w+)/i.exec(resText)?.[1] ?? "resolver";
  const hh = getHealth();
  const tld = input({ aria: "New address ending", placeholder: "localhost", width: "140px", mono: true, onenter: () => addT() });
  const addT = () => tld.value.trim() && act(() => run(["tld", "add", tld.value.trim().replace(/^\./, "")]), "Ending added");
  return h("div", {},
    heroHead("wrench", "Advanced", "Checks, repair tools and name settings. You rarely need these."),
    listCard(
      listRow({ icon: "pulse", title: "Health check", desc: "Look for problems and fix them.", go: () => app.go("doctor") }),
      listRow({ icon: "shield", title: "Set up", desc: "Addresses, trusted HTTPS and ports 80/443.", go: () => app.go("setup") }),
      listRow({ icon: "gauge", title: "Performance", desc: "Worker pools, Octane and dev servers.", go: () => app.go("tuning") }),
      ...(await has("history") ? [listRow({ icon: "list", title: "History", desc: "Restarts, crashes and slow moments of the background service.", go: () => app.go("history") })] : [])),
    sectionTitle("If something feels stuck"),
    listCard(
      listRow({ icon: "refresh", title: "Reload settings", desc: "Re-read your configuration without stopping anything.", trailing: [btn("Reload", () => act(() => run(["reload"]), "Reloaded", { reload: false }), { small: true })] }),
      listRow({ icon: "refresh", title: `Restart ${APP_NAME}`, desc: "Rebuilds the background service.", trailing: [btn("Restart", () => act(() => run(["restart"]).then(refreshHealth), "Restarted", { reload: false }), { small: true })] }),
      listRow({ icon: "wrench", title: "Fix stuck PHP", desc: "Resets PHP and Octane. Sites reconnect on the next visit.", trailing: [btn("Fix", async () => { if (await confirmDialog({ title: "Reset PHP for every site?", message: "This stops and rebuilds PHP and Octane. Sites reconnect on the next request.", confirm: "Reset" })) act(() => run(["repair"]), "PHP reset", { reload: false }); }, { small: true })] }),
      listRow({ icon: "stop", tone: "bad", title: `Stop ${APP_NAME}`, desc: hh.state === "up" ? "Takes every site offline until you start it again." : "Already stopped.", trailing: [btn("Stop", () => act(() => run(["stop"]).then(refreshHealth), "Stopped"), { small: true, kind: "danger", disabled: hh.state !== "up" })] })),
    advanced("Domain names",
      listCard(listRow({ icon: "globe", title: "How names are found", desc: "Wildcard DNS is automatic. The hosts file keeps iCloud Private Relay on but may ask for your password.", trailing: [seg([["resolver", "Automatic"], ["hosts", "Hosts file"]], mode, (v) => { act(() => run(["resolution", v]), "Updated", { reload: false }); })] })),
      tlds ? card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "row-title" }, "Address endings"), h("div", { class: "dim", style: "font-size:12.5px;margin:2px 0 8px" }, "Your sites answer on all of these. The first is the main one."),
        h("div", { style: "display:flex;gap:6px;flex-wrap:wrap;align-items:center" },
          ...tlds.map((t: any, i: number) => h("span", { class: "chip", style: "height:26px" }, `.${t}`, i === 0 ? pill("main", "accent") : btn(null, () => act(() => run(["tld", "primary", String(t)]), `.${t} is now the main ending`), { icon: "check", aria: `Make .${t} the main ending`, small: true, kind: "ghost", title: "Make main" }),
            tlds.length > 1 ? h("button", { type: "button", "aria-label": `Remove .${t}`, onclick: () => act(() => run(["tld", "remove", String(t)]), `Removed .${t}`) }, icon("x", 11)) : null)),
          tld, btn("Add", addT, { small: true, icon: "plus" })))) : null));
}
async function aboutScreen(): Promise<Node> {
  const [ver, paths] = await Promise.all([run(["version"]).catch(() => ""), run(["paths"]).catch(() => "")]);
  return h("div", {},
    heroHead("info", `About ${APP_NAME}`, "Local sites on your Mac, with HTTPS, PHP, databases and more, without the setup."),
    card(h("div", { class: "kv" }, h("div", { class: "k" }, "Versions"), h("div", { class: "v mono", style: "white-space:pre-line" }, ver || "Not available"),
      h("div", { class: "k" }, "Files"), h("div", { class: "v mono", style: "white-space:pre-line;font-size:12px" }, paths || "Not available"))),
    listCard(
      ...(await has("update") ? [listRow({ icon: "download", title: "Updates and what's new", desc: "Check for a newer version and read the changelog.", go: () => app.go("updates") })] : []),
      listRow({ icon: "command", title: "Keyboard shortcuts", desc: "Every key and command, in one list.", go: () => app.go("shortcuts") })));
}
void mono; void field; void lines;
export const systemScreens: Screen[] = [
  { id: "ai", title: "AI", home: "ai", icon: "sparkle", keywords: "mcp claude cursor codex assistant", render: mcpScreen },
  { id: "settings", title: "General", home: "settings", tab: "General", icon: "sliders", keywords: "theme appearance login start", render: generalScreen },
  { id: "advanced", title: "Advanced", home: "settings", tab: "Advanced", icon: "wrench", keywords: "restart repair reload stop tld resolution hosts domains", render: advancedScreen },
  { id: "about", title: "About", home: "settings", tab: "About", icon: "info", keywords: "version paths", render: aboutScreen },
  { id: "doctor", title: "Health check", home: "settings", parent: "advanced", icon: "pulse", keywords: "doctor health diagnose problems fix", render: doctorScreen },
  { id: "setup", title: "Set up", home: "settings", parent: "advanced", icon: "shield", keywords: "sudo ca certificate trust ports resolver https", render: setupScreen },
];
