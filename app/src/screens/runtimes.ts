import { h, btn, pill, toggle, select, input, field, card, pageHead, empty, tabs, dialog, confirmDialog, promptDialog, toast, sectionTitle, mono, type Kid } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import type { Screen } from "../lib/types";

/* ========================== PHP ========================== */
async function phpScreen(): Promise<Node> {
  const avail = toArray(await json(["php", "available"]));
  const inst = avail.filter((p) => p.installed), other = avail.filter((p) => !p.installed);
  const broken = inst.filter((p) => p.broken);
  const row = (p: Row) => h("div", { class: "item" },
    h("div", { class: `site-ico ${p.active ? "on" : ""}`, style: "width:40px" }, p.version),
    h("div", { class: "main" },
      h("div", { class: "t" }, h("span", {}, `PHP ${p.version}`), p.active ? pill("default", "accent") : null, p.broken ? pill("needs repair", "bad", true) : p.installed ? pill("ok", "ok", true) : null),
      h("div", { class: "d mono" }, p.installed ? `${p.installed_version ?? ""}  ·  ${p.formula}` : `${p.formula}  ·  not installed`)),
    h("div", { class: "acts" },
      ...(p.installed ? [
        p.active ? null : btn("Make default", () => act(() => run(["use", p.version, "--default"]), `PHP ${p.version} is now the default`), { small: true }),
        p.broken ? btn("Repair", () => act(() => run(["php", "repair", p.version]), `PHP ${p.version} repaired`), { small: true, kind: "primary", icon: "wrench" }) : null,
        btn("Extensions", () => extensions(p.version), { small: true, icon: "box" }),
        btn(null, () => act(() => run(["php", "upgrade", p.version]), `PHP ${p.version} upgraded`), { icon: "refresh", aria: `Upgrade PHP ${p.version}`, title: "Upgrade to the newest patch", kind: "ghost", small: true }),
        btn(null, async () => { if (await confirmDialog({ title: `Uninstall PHP ${p.version}?`, message: "Sites pinned to this version will need another one.", confirm: "Uninstall", danger: true })) act(() => run(["php", "uninstall", p.version]), `PHP ${p.version} removed`); }, { icon: "trash", aria: `Uninstall PHP ${p.version}`, kind: "ghost", small: true }),
      ] : [btn("Install", () => act(() => run(["php", "install", p.version]), `PHP ${p.version} installed`), { small: true, kind: "primary", icon: "download" })])));
  return h("div", {},
    pageHead("PHP", "Versions managed through Homebrew. Pin per site from the Sites screen, or set the default here.",
      btn("Fix extensions", () => act(() => run(["php", "fix"]), "Broken extensions disabled"), { icon: "wrench", title: "Disable extensions that fail to load" })),
    broken.length ? h("div", { class: "card pad", style: "margin-bottom:12px;border-color:color-mix(in srgb,var(--bad) 40%,transparent)" }, h("div", { style: "display:flex;gap:10px;align-items:center" }, icon("alert", 16), h("span", {}, `PHP ${broken.map((b) => b.version).join(", ")} ${broken.length > 1 ? "have" : "has"} a broken install. Repair reinstalls the keg and disables extensions that can't load.`))) : null,
    sectionTitle("Installed"), card(inst.length ? h("div", { class: "rows" }, inst.map(row)) : empty("php", "No PHP installed", "Install a version below. dpl uses Homebrew.")),
    other.length ? [sectionTitle("Available"), card(h("div", { class: "rows" }, other.map(row)))] : null);
}
async function extensions(version: string) {
  let list: string[] = [];
  const box = h("div", { class: "rows", style: "max-height:46vh;overflow:auto" });
  const q = input({ aria: "Filter extensions", placeholder: "Filter extensions", oninput: () => paint() });
  const paint = () => {
    const f = q.value.trim().toLowerCase();
    const rows = list.filter((n) => n.includes(f)).slice(0, 80);
    box.replaceChildren(...(rows.length ? rows.map((n) => h("div", { class: "item", style: "min-height:38px" }, mono(n), h("span", { style: "flex:1" }),
      btn("Install", () => act(() => run(["php", "ext-install", version, n]), `${n} installed for PHP ${version}`, { reload: false }), { small: true, icon: "download" }))) : [empty("box", "Nothing matches")]));
  };
  const un = input({ aria: "Extension to uninstall", placeholder: "extension name", mono: true });
  const d = dialog({ title: `PHP ${version} extensions`, sub: "Installable from the shivammathur/extensions tap.", wide: true,
    body: h("div", { class: "grid" }, q, card(box), h("div", { class: "form-row" }, field("Uninstall an extension", un), btn("Uninstall", () => un.value.trim() && act(() => run(["php", "ext-uninstall", version, un.value.trim()]), "Extension removed", { reload: false }), { kind: "danger" }))) });
  try { list = toArray(await json(["php", "ext-available", version])).map((x) => x.name); paint(); } catch (e) { box.replaceChildren(empty("alert", "Couldn't list extensions", friendly(e).message)); }
  void d;
}

/* ========================== Node ========================== */
async function nodeScreen(): Promise<Node> {
  const r = await json("node");
  const sites = toArray(r.sites);
  const ver = input({ aria: "Node version to install", placeholder: "22", width: "100px" });
  const script = input({ aria: "Script to run in every site", placeholder: "build", width: "140px", mono: true });
  return h("div", {},
    pageHead("Node", `Per-project Node versions through ${r.manager ?? "fnm / nvm"}. Pin a site, or fan a command out across your whole fleet.`),
    h("div", { class: "grid cols-2" },
      card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "sec-title", style: "margin-top:0" }, h("h2", {}, "Install a version")), h("div", { class: "form-row" }, field("Version", ver), btn("Install", () => ver.value.trim() && act(() => run(["node", "install", ver.value.trim()]), `Node ${ver.value} installed`), { kind: "primary", icon: "download" })))),
      card(h("div", { class: "card pad", style: "border:0;box-shadow:none" }, h("div", { class: "sec-title", style: "margin-top:0" }, h("h2", {}, "Across every site")),
        h("div", { class: "form-row" }, btn("npm install everywhere", () => act(() => run(["node", "deps"]), "Dependencies installed", { reload: false }), { icon: "download" }),
          field("Run script", script), btn("Run", () => script.value.trim() && act(() => run(["node", "run", script.value.trim()]), "Script finished", { reload: false }), { icon: "play" }))))),
    sectionTitle("Sites", h("span", { class: "dim" }, `${sites.length} with a package.json`)),
    card(sites.length ? h("div", { class: "rows" }, sites.map((s) => h("div", { class: "item" }, icon("node", 16),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, s.name), s.version ? pill(`v${s.version}`, "ok") : pill("unpinned", "dim")), h("div", { class: "d mono" }, s.path)),
      h("div", { class: "acts" }, s.source ? pill(s.source, "dim") : null,
        btn(s.version ? "Change" : "Pin", async () => { const v = await promptDialog({ title: `Pin Node for ${s.name}`, label: "Node version", placeholder: "22", confirm: "Pin", value: s.version ?? "" }); if (v) act(() => run(["node", "use", v, s.name]), "Node pinned"); }, { small: true }),
        btn(null, () => act(() => run(["node", "detect", s.name]), "Read from package.json"), { icon: "sparkle", aria: `Detect version for ${s.name}`, title: "Detect from package.json", kind: "ghost", small: true }))))) : empty("node", "No Node projects", "Sites with a package.json show up here.")));
}

/* ========================== Tuning ========================== */
async function tuningScreen(): Promise<Node> {
  let tab = (sessionStorage.getItem("tuning-tab") ?? "fpm");
  const wrap = h("div");
  const [fpm, octane, dev, xdebug, profile, preload] = await Promise.all([
    json("fpm").catch(() => ({ pools: [] })), json("octane").catch(() => ({ servers: [] })), json("dev").catch(() => ({ servers: [] })),
    json("xdebug"), json("profile").catch(() => ({ sites: [] })), json("preload").catch(() => ({ sites: [] }))]);
  const pools = toArray(fpm.pools), servers = toArray(octane.servers), devs = toArray(dev.servers), xs = toArray(xdebug.sites), ps = toArray(profile.sites), pl = toArray(preload.sites);
  const paint = () => {
    const el = tabs([{ id: "fpm", label: "FPM pools", count: pools.length }, { id: "octane", label: "Octane", count: servers.length }, { id: "dev", label: "Dev servers", count: devs.length },
      { id: "xdebug", label: "Xdebug" }, { id: "profile", label: "Profiler" }, { id: "preload", label: "Preload" }], tab, (id) => { tab = id; sessionStorage.setItem("tuning-tab", id); paint(); });
    wrap.replaceChildren(el, panels[tab]());
    (wrap.querySelector('[aria-selected="true"]') as HTMLElement | null)?.focus?.();
  };
  const siteRows = (items: Row[], right: (r: Row) => Kid) => card(items.length ? h("div", { class: "rows" }, items.map((r) => h("div", { class: "item", style: "min-height:40px" }, h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, r.name), r.php ? pill(`PHP ${r.php}`, "dim") : null)), h("div", { class: "meta" }, right(r))))) : empty("sliders", "No sites", "Link a PHP site first."));
  const panels: Record<string, () => Node> = {
    fpm: () => h("div", {},
      h("div", { class: "toolbar" }, btn("Reload all (graceful)", () => act(() => run(["fpm", "reload"]), "Pools reloaded", { reload: false }), { icon: "refresh" }), btn("Restart all", () => act(() => run(["fpm", "restart"]), "Pools restarted"), { icon: "power" })),
      pools.length ? h("div", { class: "grid cols-2" }, pools.map((p) => {
        const st = p.stats ?? {}, pct = st.total ? Math.round((st.active / st.total) * 100) : 0;
        return card(h("div", { class: "card pad", style: "border:0;box-shadow:none;display:grid;gap:10px" },
          h("div", { style: "display:flex;align-items:center;gap:8px" }, h("b", {}, `PHP ${p.php}`), p.running ? pill("running", "ok", true) : pill("stopped", "bad", true), p.mode && p.mode !== "off" ? pill(`xdebug ${p.mode}`, "accent") : null, h("span", { style: "flex:1" }), h("span", { class: "dim" }, `${p.sites} sites`)),
          h("div", {}, h("div", { class: "meter", role: "meter", "aria-label": "Worker saturation", "aria-valuenow": String(pct), "aria-valuemin": "0", "aria-valuemax": "100" }, h("i", { style: `width:${pct}%` })),
            h("div", { class: "dim", style: "margin-top:6px;display:flex;justify-content:space-between;font-size:12px" }, h("span", {}, `${st.active ?? 0} active · ${st.idle ?? 0} idle of ${st.total ?? 0}`), h("span", {}, `queue ${st.listen_queue ?? 0}`))),
          h("div", { class: "dim", style: "font-size:12px" }, `${Number(st.slow_requests ?? 0)} slow requests · ${Number(st.accepted_conn ?? 0).toLocaleString()} connections${st.max_children_reached ? ` · worker ceiling hit ${st.max_children_reached}x` : ""}`)));
      })) : card(empty("cpu", "No pools running", "php-fpm pools start when a PHP site gets its first request.")),
      h("div", { class: "toolbar", style: "margin-top:12px" }, btn("Show slow-request log", async () => { try { const t = await run(["fpm", "slow"]); dialog({ title: "Slow requests", wide: true, body: h("pre", { class: "code log-view" }, t || "Nothing slow. Nice.") }); } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "list" }))),
    octane: () => card(servers.length ? h("div", { class: "rows" }, servers.map((s) => h("div", { class: "item" }, icon("cpu", 16),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, s.site), pill(s.server, "accent"), s.running ? pill(`:${s.port}`, "ok", true) : pill("stopped", "bad", true)), h("div", { class: "d" }, `${s.reloads ?? 0} reloads${s.detail ? ` · ${s.detail}` : ""}`)),
      h("div", { class: "acts" }, h("span", { class: "dim" }, "watch"), toggle(!!s.watching, `Reload on save for ${s.site}`, (on) => act(() => run(["octane", "watch", s.site, on ? "on" : "off"]), undefined, { reload: false })),
        btn("Reload", () => act(() => run(["octane", "reload", s.site]), "Workers reloaded", { reload: false }), { small: true, icon: "refresh" }), btn("Restart", () => act(() => run(["octane", "restart", s.site]), "Server restarted"), { small: true }))))) :
      empty("cpu", "No Octane sites", "Pick an Octane runtime on a site (Sites > site > Overview > Runtime) to keep the app in memory.")),
    dev: () => card(devs.length ? h("div", { class: "rows" }, devs.map((s) => h("div", { class: "item" }, icon("terminal", 16),
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, s.site), s.running ? pill(s.port ? `:${s.port}` : "running", "ok", true) : pill("stopped", "dim", true)), h("div", { class: "d mono" }, `${s.agent ?? "npm"} run ${s.script}${s.detail ? `  ·  ${s.detail}` : ""}`)),
      h("div", { class: "acts" }, s.running ? btn("Stop", () => act(() => run(["dev", "off", s.site]), "Stopped"), { small: true }) : btn("Start", () => act(() => run(["dev", "on", s.site]), "Started"), { small: true, kind: "primary", icon: "play" }),
        btn(null, () => act(() => run(["dev", "restart", s.site]), "Restarted"), { icon: "refresh", aria: `Restart ${s.site}`, kind: "ghost", small: true }))))) :
      empty("terminal", "No supervised dev servers", "Turn one on from a Node site's Tools tab. The daemon keeps it alive after you close the terminal.")),
    xdebug: () => h("div", {},
      h("div", { class: "card pad", style: "margin-bottom:12px" }, h("div", { class: "form-row" },
        field("IDE port", input({ aria: "Xdebug client port", value: String(xdebug.client_port ?? 9003), width: "100px", mono: true, onenter: () => {} }), "Applies to all sites"),
        field("IDE key", input({ aria: "Xdebug IDE key", value: xdebug.ide_key ?? "PHPSTORM", mono: true, width: "160px" })),
        btn("Save", (e) => { const root = (e.target as HTMLElement).closest(".card")!; const ins = root.querySelectorAll("input"); return act(async () => { await run(["xdebug", "port", ins[0].value]); await run(["xdebug", "ide", ins[1].value]); }, "Xdebug settings saved"); }, { kind: "primary" }))),
      siteRows(xs.filter((s) => s.php), (s) => [select({ aria: `Xdebug for ${s.name}`, value: s.mode, small: true, options: ["off", "debug", "debug,develop", "profile", "trace"], onchange: (v) => act(() => run(["xdebug", "mode", v, s.name]), `Xdebug ${v} for ${s.name}`, { reload: false }) })])),
    profile: () => siteRows(ps, (s) => [s.profiling ? btn("Flame graphs", () => act(() => run(["profile", "open", s.name]), undefined, { reload: false }), { small: true, icon: "external" }) : null,
      toggle(!!s.profiling, `Profiler for ${s.name}`, (on) => act(() => run(["profile", on ? "on" : "off", s.name]), on ? "Profiler on" : "Profiler off", { reload: false }))]),
    preload: () => siteRows(pl, (s) => [s.preload ? mono(String(s.preload)) : h("span", { class: "dim" }, "off"),
      toggle(!!s.preload, `Preload for ${s.name}`, (on) => act(() => run(["preload", on ? "on" : "off", s.name]), on ? "Preload on" : "Preload off", { reload: false }))]),
  };
  paint();
  return h("div", {}, pageHead("Performance", "php-fpm pools, Octane servers, supervised dev servers and the debuggers, in one place."), wrap);
}
void app;
export const runtimeScreens: Screen[] = [
  { id: "php", title: "PHP", group: "Runtimes", icon: "php", keywords: "versions install extensions homebrew", render: phpScreen },
  { id: "node", title: "Node", group: "Runtimes", icon: "node", keywords: "fnm nvm npm pnpm", render: nodeScreen },
  { id: "tuning", title: "Performance", group: "Runtimes", icon: "gauge", keywords: "fpm octane xdebug profiler preload dev servers", render: tuningScreen },
];
