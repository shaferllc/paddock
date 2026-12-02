import { h, btn, pill, input, field, card, pageHead, empty, toggle, confirmDialog, copy, mono, sectionTitle, toast, type Tone, type Kid } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, runFix, toArray, lines, dpl_path, getHealth, startDaemon, refreshHealth, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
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
    const runnable = fix?.command && !fix.sudo && !fix.placeholder && !String(fix.command).includes("<") && String(fix.command).split(/\s+/)[0] === "dpl";
    return h("div", { class: "item", style: "align-items:flex-start;padding-block:10px" },
      h("span", { style: `color:var(--${TONE[c.status] === "dim" ? "text-3" : TONE[c.status]});margin-top:2px`, role: "img", "aria-label": LABEL[c.status] }, icon(ICON[c.status] ?? "info", 16)),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, c.title)),
        h("div", { class: "d", style: "white-space:normal" }, c.detail), c.hint ? h("div", { class: "d", style: "white-space:normal;margin-top:2px" }, c.hint) : null),
      c.status !== "pass" && c.status !== "info" && fix?.command ? h("div", { class: "acts" }, runnable
        ? btn(fix.label || "Fix", () => act(() => runFix(fix.command, !!fix.sudo, !!fix.placeholder), "Fixed"), { small: true, kind: "primary", icon: "wrench" })
        : btn("Copy command", () => copy(String(fix.command).replace(/^dpl\b/, ""), "Command copied").then(async () => { const p = await dpl_path(); copy(`${fix.sudo ? "sudo " : ""}${String(fix.command).replace(/^dpl\b/, p)}`, "Command copied"); }), { small: true, icon: "copy", title: fix.sudo ? "Needs sudo, so run it in a terminal" : "Run it in a terminal" })) : null);
  };
  paint();
  return h("div", {},
    pageHead("Doctor", "A full check of the daemon, networking, TLS, PHP and your tools. Fixes that are safe run in one click.", btn("Re-run checks", () => app.reload(), { kind: "primary", icon: "refresh" })),
    h("div", { class: "stats" }, ...[["Healthy", sum.pass, "ok"], ["Warnings", sum.warn, "warn"], ["Problems", sum.fail, "bad"], ["Info", sum.info, "dim"]].map(([k, v, t]) =>
      h("div", { class: "stat" }, h("div", { class: "k" }, k), h("div", { class: "v", style: v && t !== "dim" ? `color:var(--${t})` : "" }, String(v ?? 0))))),
    h("div", { class: "toolbar" }, h("span", { class: "dim" }, "Only show warnings and problems"), toggle(false, "Only show issues", (v) => { onlyIssues = v; paint(); })),
    body);
}

/* ========================== Setup & Trust ========================== */
async function setupScreen(): Promise<Node> {
  const rep = await json<Row>("doctor");
  const by = (id: string) => (rep.checks ?? []).find((c: Row) => c.id === id);
  const bin = await dpl_path();
  const q = (s: string) => (/\s/.test(s) ? `"${s}"` : s);
  const steps: { title: string; why: string; checks: (Row | undefined)[]; cmd: string; sudo: boolean; undo?: string; runnable?: string[] }[] = [
    { title: "Trust the local certificate authority", why: "Lets browsers accept https://*.test without warnings. Adds dpl's CA to the system keychain.", checks: [by("tls.ca"), by("tls.trust")], cmd: `${q(bin)} trust`, sudo: true, undo: "untrust" },
    { title: "Route .test to this machine", why: "Writes the resolver config so every *.test name resolves to 127.0.0.1.", checks: [...(rep.checks ?? []).filter((c: Row) => c.id.startsWith("net.resolver.")), by("net.dns")], cmd: `${q(bin)} setup`, sudo: true },
    { title: "Claim ports 80 and 443", why: "Serve sites at plain https://name.test instead of :8443. Needs a one-time privileged helper.", checks: [by("net.privports"), by("net.proxy")], cmd: `${q(bin)} setup`, sudo: true, undo: "unsetup" },
    { title: "Start at login", why: "Installs the daemon as a login service so your sites are always up.", checks: [by("daemon.autostart")], cmd: `${q(bin)} daemon install`, sudo: false, runnable: ["daemon", "install"], undo: "daemon uninstall" },
  ];
  const status = (cs: (Row | undefined)[]): { tone: Tone; text: string } => {
    const real = cs.filter(Boolean) as Row[];
    if (!real.length) return { tone: "dim", text: "Unknown" };
    if (real.some((c) => c.status === "fail")) return { tone: "bad", text: "Needs setup" };
    if (real.some((c) => c.status === "warn")) return { tone: "warn", text: "Not set up" };
    return { tone: "ok", text: "Done" };
  };
  return h("div", {},
    pageHead("Setup & Trust", "One-time steps that need administrator rights. dpl never runs sudo behind your back: copy the command into a terminal."),
    card(...steps.map((s) => {
      const st = status(s.checks);
      return h("div", { class: "step" }, h("div", { class: `badge-ico ${st.tone}` }, icon(st.tone === "ok" ? "check" : st.tone === "bad" ? "shield" : "alert", 18)),
        h("div", { class: "main" }, h("div", { style: "display:flex;align-items:center;gap:8px" }, h("h3", {}, s.title), pill(st.text, st.tone, true)), h("p", {}, s.why),
          st.tone === "ok" ? h("div", { class: "dim", style: "font-size:12px" }, s.checks.filter(Boolean).map((c) => c!.detail).slice(0, 2).join("  ·  "))
            : h("div", { style: "display:grid;gap:8px;margin-top:4px" },
              h("div", { class: "cmd" }, h("code", {}, `${s.sudo ? "sudo " : ""}${s.cmd}`), btn("Copy", () => copy(`${s.sudo ? "sudo " : ""}${s.cmd}`, "Command copied"), { small: true, icon: "copy" }),
                s.runnable ? btn("Run here", () => act(() => run(s.runnable!), "Done"), { small: true, kind: "primary", icon: "play" }) : null),
              s.sudo ? h("div", { class: "dim", style: "font-size:12px" }, "Paste into Terminal and enter your password. Then re-check.") : null)));
    })),
    h("div", { class: "toolbar", style: "margin-top:12px" }, btn("Re-check", () => app.reload(), { icon: "refresh" }),
      btn("Copy full setup", () => copy(`sudo ${q(bin)} setup && sudo ${q(bin)} trust`, "Setup commands copied"), { icon: "copy" })),
    sectionTitle("Undo"),
    card(h("div", { class: "item" }, h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, "Remove dpl's system changes")), h("div", { class: "d" }, "Reverse setup, trust and port takeover. Each is a terminal command because it needs sudo.")),
      h("div", { class: "acts" }, ...["unsetup", "untrust", "untakeover"].map((c) => btn(c, () => copy(`sudo ${q(bin)} ${c}`, "Command copied"), { small: true, icon: "copy" }))))));
}

/* ========================== AI / MCP ========================== */
const CLIENT: Record<string, string> = { "claude-code": "Claude Code", cursor: "Cursor", vscode: "VS Code", windsurf: "Windsurf", codex: "Codex" };
async function mcpScreen(): Promise<Node> {
  const cl = toArray(await json(["mcp", "status"]));
  const on = cl.filter((c) => c.installed).length;
  return h("div", {},
    pageHead("AI assistants", "dpl ships an MCP server so assistants can list sites, switch PHP, read logs and run Doctor. Register it with the tools you use.",
      btn("Install for all", () => act(() => run(["mcp", "install", "--client", "all"]), "Registered with every client"), { icon: "sparkle", kind: "primary" })),
    h("div", { class: "stats", style: "grid-template-columns:repeat(2,1fr)" }, h("div", { class: "stat" }, h("div", { class: "k" }, "Connected"), h("div", { class: "v" }, String(on), h("small", {}, `of ${cl.length}`))),
      h("div", { class: "stat" }, h("div", { class: "k" }, "Server"), h("div", { class: "v", style: "font-size:15px;font-family:var(--font-mono);margin-top:8px" }, "dpl mcp"))),
    card(h("div", { class: "rows" }, cl.map((c) => h("div", { class: "item" }, h("div", { class: `site-ico ${c.installed ? "on" : ""}` }, icon("sparkle", 15)),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, CLIENT[c.client] ?? c.client), c.installed ? pill("connected", "ok", true) : pill("not set up", "dim")), h("div", { class: "d mono" }, c.config)),
      h("div", { class: "acts" }, c.installed ? btn("Remove", () => act(() => run(["mcp", "uninstall", "--client", c.client]), `Removed from ${CLIENT[c.client] ?? c.client}`), { small: true })
        : btn("Connect", () => act(() => run(["mcp", "install", "--client", c.client]), `Connected to ${CLIENT[c.client] ?? c.client}`), { small: true, kind: "primary" })))))),
    h("p", { class: "dim", style: "margin-top:12px;font-size:12px" }, "This edits each tool's own config file. Restart the client afterwards so it picks the server up."));
}

/* ========================== Settings ========================== */
async function settingsScreen(): Promise<Node> {
  const [resText, tlds, ver, paths, auto] = await Promise.all([
    run(["resolution"]).catch(() => ""), json("tld").then(toArray).catch(() => null), run(["version"]).catch(() => ""), run(["paths"]).catch(() => ""), run(["daemon", "status"]).catch(() => "")]);
  const mode = /mode:\s*(\w+)/i.exec(resText)?.[1] ?? "resolver";
  const hh = getHealth();
  const pref = themePref();
  const seg = (items: [string, string][], cur: string, on: (v: string) => void) => {
    const el = h("div", { class: "seg", role: "group" });
    const p = (c: string) => el.replaceChildren(...items.map(([v, l]) => h("button", { type: "button", "aria-pressed": String(c === v), onclick: () => { on(v); p(v); } }, l)));
    p(cur); return el;
  };
  const tld = input({ aria: "New TLD", placeholder: "localhost", width: "140px", mono: true, onenter: () => addT() });
  const addT = () => tld.value.trim() && act(() => run(["tld", "add", tld.value.trim().replace(/^\./, "")]), "TLD added");
  const row = (title: string, desc: string, ...ctl: Kid[]) => h("div", { class: "item", style: "padding-block:12px" }, h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, title)), h("div", { class: "d", style: "white-space:normal" }, desc)), h("div", { class: "meta" }, ...ctl));
  return h("div", {},
    pageHead("Settings", "How dply local looks and how .test names resolve."),
    sectionTitle("Appearance"),
    card(row("Theme", "Dark is the default. System follows your OS.", seg([["dark", "Dark"], ["light", "Light"], ["system", "System"]], pref, (v) => setTheme(v as Pref)))),
    sectionTitle("Name resolution"),
    card(
      row("Resolution mode", "Resolver uses wildcard DNS (default). Hosts writes each site to /etc/hosts, which keeps iCloud Private Relay on. Changing it may ask for administrator rights in a terminal.",
        seg([["resolver", "Wildcard DNS"], ["hosts", "Hosts file"]], mode, (v) => { act(() => run(["resolution", v]), `Resolution: ${v}`); })),
      tlds ? h("div", { class: "item", style: "align-items:flex-start;padding-block:12px" }, h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, "Domains")), h("div", { class: "d", style: "white-space:normal" }, "Every TLD your sites answer on. The first is primary."),
        h("div", { style: "display:flex;gap:6px;flex-wrap:wrap;margin-top:8px;align-items:center" },
          ...tlds.map((t: any, i) => h("span", { class: "chip", style: "height:24px" }, `.${t}`, i === 0 ? pill("primary", "accent") : btn(null, () => act(() => run(["tld", "primary", String(t)]), `.${t} is now primary`), { icon: "check", aria: `Make .${t} primary`, small: true, kind: "ghost", title: "Make primary" }),
            tlds.length > 1 ? h("button", { type: "button", "aria-label": `Remove .${t}`, onclick: () => act(() => run(["tld", "remove", String(t)]), `Removed .${t}`) }, icon("x", 11)) : null)),
          tld, btn("Add", addT, { small: true, icon: "plus" })))) : null),
    sectionTitle("Daemon"),
    card(
      row("Status", hh.state === "up" ? `Running${hh.version ? ` · v${hh.version}` : ""}${hh.uptime ? ` · up ${hh.uptime}` : ""}` : "Not running", hh.state === "up" ? pill("running", "ok", true) : pill("stopped", "bad", true)),
      row("Controls", "Reload re-reads config. Restart rebuilds backends. Repair hard-resets php-fpm and Octane when things wedge.",
        hh.state === "up" ? [btn("Reload", () => act(() => run(["reload"]), "Config reloaded", { reload: false }), { small: true, icon: "refresh" }), btn("Restart", () => act(() => run(["restart"]).then(refreshHealth), "Daemon restarted", { reload: false }), { small: true }),
          btn("Repair", async () => { if (await confirmDialog({ title: "Hard-reset all backends?", message: "Stops and rebuilds php-fpm and Octane. Sites reconnect on the next request.", confirm: "Repair" })) act(() => run(["repair"]), "Backends rebuilt", { reload: false }); }, { small: true, icon: "wrench" }),
          btn("Stop", () => act(() => run(["stop"]).then(refreshHealth), "Daemon stopped"), { small: true, kind: "danger", icon: "stop" })]
          : btn("Start daemon", async () => { try { await startDaemon(); toast("Daemon started"); app.reload(); } catch (e) { toast(friendly(e).message, "bad"); } }, { small: true, kind: "primary", icon: "play" })),
      row("Start at login", lines(auto)[0] ?? "Autostart status unavailable.", btn("Install", () => act(() => run(["daemon", "install"]), "Autostart installed"), { small: true }), btn("Remove", () => act(() => run(["daemon", "uninstall"]), "Autostart removed"), { small: true, kind: "ghost" }))),
    sectionTitle("About"),
    card(h("div", { class: "kv" }, h("div", { class: "k" }, "Versions"), h("div", { class: "v mono", style: "white-space:pre-line" }, ver || "dpl unavailable"),
      h("div", { class: "k" }, "Paths"), h("div", { class: "v mono", style: "white-space:pre-line;font-size:12px" }, paths || "unavailable"))),
    h("div", { class: "kbd-help" }, h("span", {}, h("kbd", {}, "⌘"), " ", h("kbd", {}, "K"), "  command palette"), h("span", {}, h("kbd", {}, "⌘"), " ", h("kbd", {}, "1-9"), "  jump to a screen")));
}
void mono; void refreshHealth;
export const systemScreens: Screen[] = [
  { id: "doctor", title: "Doctor", group: "System", icon: "pulse", keywords: "health check fix diagnose", render: doctorScreen },
  { id: "setup", title: "Setup & Trust", group: "System", icon: "shield", keywords: "sudo ca certificate trust ports resolver", render: setupScreen },
  { id: "mcp", title: "AI assistants", group: "System", icon: "sparkle", keywords: "mcp claude cursor codex", render: mcpScreen },
  { id: "settings", title: "Settings", group: "System", icon: "sliders", keywords: "theme tld resolution hosts daemon", render: settingsScreen },
];
