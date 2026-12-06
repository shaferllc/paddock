import { h, btn, pill, toggle, select, input, field, card, empty, tabs, dialog, confirmDialog, promptDialog, toast, sectionTitle, mono, heroHead, listRow, listCard, footerCard, advanced, copy, type Kid } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { goSummary, rustSummary, laravelSummary, NAMES, type ToolSummary, type ToolLine } from "../lib/tools";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";
import { managedList, installDialog, LANGS } from "./site-runtimes";

const settled = <T,>(r: PromiseSettledResult<T>) => (r.status === "fulfilled" ? r.value : null);
const toneOf = (l: ToolLine): "ok" | "warn" | "bad" => (l.state === "ok" ? "ok" : l.state === "old" ? "warn" : "bad");

/* ========================== Runtimes hub ========================== */
async function runtimesHub(): Promise<Node> {
  const [phpR, nodeR, goR, rustR, larR, rtR] = await Promise.allSettled([json(["php", "available"]), json("node"), goSummary(), rustSummary(), laravelSummary(), json(["runtime", "list"])]);
  const php = settled(phpR) ? toArray(settled(phpR)) : null, node = settled(nodeR) as Row | null, go = settled(goR), rust = settled(rustR), lar = settled(larR);
  const rt = settled(rtR) ? toArray(settled(rtR)) : null;
  const managedRow = (lang: string) => {
    const m = LANGS[lang], r = rt?.find((x) => x.lang === lang), n = toArray(r?.installed).length;
    return listRow({ icon: m.icon, tone: n ? "on" : undefined, title: m.label, go: () => app.go(`rt-${lang}`),
      desc: rt ? (n ? `${n} installed${r?.default ? ` · default is ${r.default}` : ""}` : "Not installed yet") : "Couldn't check" });
  };
  const inst = php?.filter((p) => p.installed) ?? [];
  const def = inst.find((p) => p.active);
  const broken = inst.filter((p) => p.broken);
  const sites = toArray(node?.sites);
  const pinned = sites.filter((s) => s.version).length;
  const sum = (x: ToolSummary | null) => (x ? x.text : "Couldn't check");
  const rows = [
    listRow({ icon: "php", tone: broken.length ? "warn" : inst.length ? "on" : undefined, title: "PHP", go: () => app.go("rt-php"),
      desc: php ? (inst.length ? `${inst.length} installed${def ? ` · default is ${def.version}` : ""}${broken.length ? ` · ${broken.length} needs repair` : ""}` : "Not installed yet") : "Couldn't check" }),
    listRow({ icon: "node", tone: node ? "on" : undefined, title: "Node.js", go: () => app.go("rt-node"),
      desc: node ? `Managed with ${node.manager ?? "nvm"} · ${pinned} of ${sites.length} projects pinned` : "Couldn't check" }),
    listRow({ icon: "box", tone: rust ? (rust.tone === "ok" ? "on" : rust.tone) : undefined, title: "Rust", go: () => app.go("rt-rust"), desc: sum(rust) }),
    listRow({ icon: "terminal", tone: go ? (go.tone === "ok" ? "on" : go.tone) : undefined, title: "Go", go: () => app.go("rt-go"), desc: sum(go) }),
    ...["python", "ruby", "java", "bun", "deno"].map(managedRow),
  ];
  return h("div", {},
    heroHead("cpu", "Runtimes", "The languages your sites run on. Pick one to install it or choose which version to use. Each site can pin its own."),
    listCard(...rows),
    sectionTitle("Tools"),
    listCard(listRow({ icon: "sparkle", tone: lar ? (lar.installed ? "on" : "bad") : undefined, title: "Laravel Installer", go: () => app.go("rt-laravel"),
      desc: lar ? (lar.installed ? "Ready to create Laravel apps" : "Not installed. One click gets it.") : "Couldn't check" })),
    lar ? footerCard(icon(lar.installed ? "check" : "info", 16), h("span", { class: "grow" }, lar.installed ? `The Laravel Installer is ready. ${lar.text}.` : "The Laravel Installer isn't installed yet."))
      : footerCard(icon("alert", 16), h("span", { class: "grow" }, "Couldn't check the Laravel Installer right now.")));
}

/* ========================== PHP ========================== */
async function phpDetail(): Promise<Node> {
  const avail = toArray(await json(["php", "available"]));
  const inst = avail.filter((p) => p.installed), other = avail.filter((p) => !p.installed);
  const broken = inst.filter((p) => p.broken);
  const def = inst.find((p) => p.active);
  const newest = other[0];
  const row = (p: Row) => listRow({ icon: h("div", { class: `row-ico ${p.active ? "on" : p.broken ? "warn" : ""}` }, p.version),
    title: `PHP ${p.version}`, badge: p.active ? pill("Default", "accent") : p.broken ? pill("Needs repair", "bad", true) : null,
    desc: p.installed ? (p.installed_version ? `Version ${p.installed_version}` : "Installed") : "Not installed",
    trailing: p.installed ? [p.broken ? btn("Repair", () => act(() => run(["php", "repair", p.version]), `PHP ${p.version} repaired`), { small: true, kind: "soft", icon: "wrench" })
      : p.active ? null : btn("Make default", () => act(() => run(["use", p.version, "--default"]), `PHP ${p.version} is now the default`), { small: true })]
      : [btn("Install", () => act(() => run(["php", "install", p.version]), `PHP ${p.version} installed`), { small: true, icon: "download" })] });
  const primary = !inst.length && newest ? btn(`Install PHP ${newest.version}`, () => act(() => run(["php", "install", newest.version]), `PHP ${newest.version} installed`), { kind: "primary", icon: "download", big: true }) : null;
  return h("div", {},
    heroHead("php", "PHP", "Choose the PHP version your sites use by default. Any site can still pick its own.", primary),
    broken.length ? footerCard(icon("alert", 16), h("span", { class: "grow" }, `PHP ${broken.map((b) => b.version).join(", ")} ${broken.length > 1 ? "need" : "needs"} a repair before ${broken.length > 1 ? "they" : "it"} can run sites.`)) : null,
    sectionTitle("Installed"),
    inst.length ? listCard(...inst.map(row)) : card(empty("php", "No PHP yet", `${APP_NAME} installs PHP through Homebrew.`, newest ? btn(`Install PHP ${newest.version}`, () => act(() => run(["php", "install", newest.version]), `PHP ${newest.version} installed`), { kind: "primary", icon: "download" }) : null)),
    other.length ? [sectionTitle("Available"), listCard(...other.map(row))] : null,
    footerCard(icon("check", 16), h("span", { class: "grow" }, def ? `PHP ${def.version} is your default.` : "No default chosen yet.")),
    advanced("Advanced",
      listCard(...inst.map((p) => listRow({ icon: h("div", { class: "row-ico" }, p.version), title: `PHP ${p.version}`, desc: p.formula,
        trailing: [btn("Extensions", () => extensions(p.version), { small: true, icon: "box" }), btn("Upgrade", () => act(() => run(["php", "upgrade", p.version]), `PHP ${p.version} upgraded`), { small: true, icon: "refresh", title: "Get the newest patch release" }),
          btn(null, async () => { if (await confirmDialog({ title: `Uninstall PHP ${p.version}?`, message: "Sites using this version will need another one.", confirm: "Uninstall", danger: true })) act(() => run(["php", "uninstall", p.version]), `PHP ${p.version} removed`); }, { icon: "trash", aria: `Uninstall PHP ${p.version}`, kind: "ghost", small: true })] }))),
      btn("Turn off extensions that fail to load", () => act(() => run(["php", "fix"]), "Broken extensions turned off"), { icon: "wrench" })));
}
async function extensions(version: string) {
  let list: string[] = [];
  const box = h("div", { class: "rows", style: "max-height:46vh;overflow:auto" });
  const q = input({ aria: "Filter extensions", placeholder: "Find an extension", oninput: () => paint() });
  const paint = () => {
    const f = q.value.trim().toLowerCase();
    const rows = list.filter((n) => n.includes(f)).slice(0, 80);
    box.replaceChildren(...(rows.length ? rows.map((n) => h("div", { class: "item", style: "min-height:40px" }, mono(n), h("span", { style: "flex:1" }),
      btn("Install", () => act(() => run(["php", "ext-install", version, n]), `${n} installed for PHP ${version}`, { reload: false }), { small: true, icon: "download" }))) : [empty("box", "Nothing matches")]));
  };
  const un = input({ aria: "Extension to uninstall", placeholder: "extension name", mono: true });
  const d = dialog({ title: `PHP ${version} extensions`, sub: "Add-ons you can install for this version.", wide: true,
    body: h("div", { class: "grid" }, q, card(box), advanced("Remove an extension", h("div", { class: "form-row" }, field("Extension name", un), btn("Uninstall", () => un.value.trim() && act(() => run(["php", "ext-uninstall", version, un.value.trim()]), "Extension removed", { reload: false }), { kind: "danger" })))) });
  try { list = toArray(await json(["php", "ext-available", version])).map((x) => x.name); paint(); } catch (e) { box.replaceChildren(empty("alert", "Couldn't list extensions", friendly(e).message)); }
  void d;
}

/* ========================== Node ========================== */
async function nodeDetail(): Promise<Node> {
  const r = await json("node");
  const sites = toArray(r.sites);
  const pinned = sites.filter((s) => s.version);
  const ver = select({ aria: "Node version to install", value: "22", options: [{ value: "24", label: "Node 24" }, { value: "22", label: "Node 22 (LTS)" }, { value: "20", label: "Node 20" }, { value: "18", label: "Node 18" }] });
  const script = input({ aria: "Script to run in every project", placeholder: "build", width: "140px", mono: true });
  const pinRow = (s: Row) => listRow({ icon: "node", title: s.name, badge: s.version ? pill(`v${s.version}`, "ok") : pill("not pinned", "dim"), desc: s.path,
    trailing: [btn(s.version ? "Change" : "Pin", async () => { const v = await promptDialog({ title: `Choose Node for ${s.name}`, label: "Node version", placeholder: "22", confirm: "Save", value: s.version ?? "" }); if (v) act(() => run(["node", "use", v, s.name]), "Node version saved"); }, { small: true }),
      btn(null, () => act(() => run(["node", "detect", s.name]), "Read from package.json"), { icon: "sparkle", aria: `Detect version for ${s.name}`, title: "Read it from package.json", kind: "ghost", small: true })] });
  return h("div", {},
    heroHead("node", "Node.js", "Install a Node version, then choose which one each project uses.",
      ver, btn("Install", () => act(() => run(["node", "install", ver.value]), `Node ${ver.value} installed`), { kind: "primary", icon: "download", big: true })),
    listCard(
      listRow({ icon: "check", tone: "ok", title: "Version manager", desc: `${r.manager ?? "nvm"} switches Node for each project automatically.` }),
      listRow({ icon: "folder", title: "Projects", desc: `${pinned.length} of ${sites.length} projects have a pinned Node version.` })),
    footerCard(icon("info", 16), h("span", { class: "grow" }, "Each project can pin its own Node version. Open it under Sites for a quick pin.")),
    sectionTitle("Versions Paddock manages", btn("Install a version", () => installDialog("node", { onDone: () => app.reload() }), { small: true, icon: "download" })),
    await managedList("node"),
    advanced("Advanced",
      h("div", { class: "form-row" }, btn("Install packages in every project", () => act(() => run(["node", "deps"]), "Packages installed", { reload: false }), { icon: "download" }),
        field("Run a script in every project", script), btn("Run", () => script.value.trim() && act(() => run(["node", "run", script.value.trim()]), "Script finished", { reload: false }), { icon: "play" })),
      sites.length ? listCard(...sites.slice(0, 60).map(pinRow)) : card(empty("node", "No Node projects", "Projects with a package.json show up here."))));
}

/* ========================== Rust / Go / Laravel ========================== */
const confirmRun = async (title: string, message: string, confirm: string, args: string[], ok: string) => { if (await confirmDialog({ title, message, confirm })) await act(() => run(args), ok); };
function toolRows(lines: ToolLine[], extra: (l: ToolLine) => Node | null = () => null) {
  return listCard(...lines.map((l) => listRow({ icon: l.state === "ok" ? "check" : l.state === "old" ? "alert" : "x", tone: toneOf(l), title: NAMES[l.key] ?? l.key,
    desc: l.state === "missing" ? "Not installed" : l.note ? `${l.value.replace(/^go version /, "")}  ·  ${l.note.replace(/^too old: /, "needs a newer version: ")}` : l.value.replace(/^go version /, ""), trailing: [extra(l)] })));
}
async function rustDetail(): Promise<Node> {
  const s = await rustSummary();
  const ok = s.installed && s.tone === "ok";
  const install = () => confirmRun("Install Rust?", "This downloads and runs the official rustup installer, then installs the stable toolchain. It can take a few minutes.", "Install", ["rust", "install"], "Rust is ready");
  return h("div", {},
    heroHead("box", "Rust", "Build and serve Rust sites like Laravel Rust, Ruskit and Renox.", btn(ok ? "Update Rust" : "Install Rust", install, { kind: ok ? undefined : "primary", icon: "download", big: true })),
    toolRows(s.lines, (l) => l.key === "cargo-kit" && l.state === "missing" ? btn("Install", () => confirmRun("Install Ruskit?", "Installs the Ruskit command-line tool with cargo.", "Install", ["rust", "install", "--with", "ruskit"], "Ruskit installed"), { small: true })
      : l.key === "rnx" && l.state === "missing" ? btn("Install", () => confirmRun("Install Renox?", "Installs the Renox command-line tool with cargo.", "Install", ["rust", "install", "--with", "renox"], "Renox installed"), { small: true })
      : l.key === "laravel" && l.state === "missing" ? btn("Install", () => app.go("rt-laravel"), { small: true }) : null),
    footerCard(icon(ok ? "check" : "info", 16), h("span", { class: "grow" }, s.text + ".")),
    sectionTitle("Versions Paddock manages", btn("Install a version", () => installDialog("rust", { onDone: () => app.reload() }), { small: true, icon: "download" })),
    await managedList("rust"));
}
async function goDetail(): Promise<Node> {
  const s = await goSummary();
  const ok = s.installed && s.tone === "ok";
  const setup = () => confirmRun("Set up the Go tools?", "Checks your Go install and adds air, the tool that reloads your app when you save.", "Set up", ["go", "install"], "Go tools are ready");
  return h("div", {},
    heroHead("terminal", "Go", "Build and serve Go sites like Laravel Go and Goravel.", btn(ok ? "Check Go tools" : "Set up Go tools", setup, { kind: ok ? undefined : "primary", icon: "download", big: true })),
    toolRows(s.lines, (l) => l.key === "laravel" && l.state === "missing" ? btn("Install", () => app.go("rt-laravel"), { small: true }) : null),
    footerCard(icon(ok ? "check" : "info", 16), h("span", { class: "grow" }, s.text + ".")),
    sectionTitle("Versions Paddock manages", btn("Install a version", () => installDialog("go", { onDone: () => app.reload() }), { small: true, icon: "download" })),
    await managedList("go"),
    !ok ? advanced("Advanced", h("p", { class: "dim" }, "The Go compiler itself comes from go.dev or Homebrew. Install or update it, then run Set up again."), h("div", { class: "cmd-block" }, h("code", {}, "brew install go"), btn("Copy", () => copy("brew install go", "Command copied"), { small: true, icon: "copy" }))) : null);
}
async function laravelDetail(): Promise<Node> {
  const s = await laravelSummary();
  const install = () => confirmRun(s.installed ? "Reinstall the Laravel Installer?" : "Install the Laravel Installer?", "This runs Laravel's official installer from laravel.com. It adds the laravel command to your Mac.", s.installed ? "Reinstall" : "Install", ["laravel", "install", "--yes"], "Laravel Installer is ready");
  return h("div", {},
    heroHead("sparkle", "Laravel Installer", "Create new Laravel apps, including Laravel Go and Laravel Rust, in one step.", btn(s.installed ? "Reinstall" : "Install", install, { kind: s.installed ? undefined : "primary", icon: "download", big: true })),
    listCard(...s.lines.map((l) => listRow({ icon: l.state === "ok" ? "check" : "x", tone: toneOf(l), title: "Laravel Installer", desc: l.state === "missing" ? "Not installed" : l.value }))),
    footerCard(icon(s.installed ? "check" : "info", 16), h("span", { class: "grow" }, s.installed ? `The Laravel Installer is installed. ${s.text}.` : "Not installed yet. One click sets it up.")));
}

/* ========================== Ruby / Python / Java / Bun / Deno ========================== */
const BLURB: Record<string, string> = {
  python: "Install Python versions and pin one per project with .python-version. A project's own .venv always wins when it has one.",
  ruby: "Ruby is built from source (or with ruby-build when you have it), so the first install takes a few minutes. Each version gets its own gems.",
  java: "Temurin JDKs from Adoptium. Pin one per project with .java-version, .sdkmanrc or a Gradle toolchain; JAVA_HOME follows it.",
  bun: "Bun from its official releases. Pin one per project with .bun-version or packageManager in package.json.",
  deno: "Deno from its official releases. Pin one per project with .dvmrc.",
};
const managedDetail = (lang: string) => async (): Promise<Node> => {
  const m = LANGS[lang];
  return h("div", {},
    heroHead(m.icon, m.label, BLURB[lang] ?? "", btn("Install a version", () => installDialog(lang, { onDone: () => app.reload() }), { kind: "primary", icon: "download", big: true })),
    sectionTitle("Installed"),
    await managedList(lang),
    footerCard(icon("info", 16), h("span", { class: "grow" }, `Downloads come from ${m.from} over HTTPS and are checked against the vendor's published checksum. Pins live in ${m.pins}.`)));
};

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
  return h("div", {}, heroHead("gauge", "Performance", "Worker pools, Octane servers, dev servers and debuggers for the nerds. Nothing here is needed day to day."), wrap);
}
void app;
void toggle; void toast; void tabs; void promptDialog;
export const runtimeScreens: Screen[] = [
  { id: "runtimes", title: "Runtimes", home: "runtimes", icon: "cpu", keywords: "php node rust go laravel installer versions install", render: runtimesHub },
  { id: "rt-php", title: "PHP", home: "runtimes", parent: "runtimes", icon: "php", keywords: "versions install extensions homebrew default", render: phpDetail },
  { id: "rt-node", title: "Node.js", home: "runtimes", parent: "runtimes", icon: "node", keywords: "fnm nvm npm pnpm versions", render: nodeDetail },
  { id: "rt-rust", title: "Rust", home: "runtimes", parent: "runtimes", icon: "box", keywords: "cargo rustup ruskit renox", render: rustDetail },
  { id: "rt-go", title: "Go", home: "runtimes", parent: "runtimes", icon: "terminal", keywords: "golang air goravel", render: goDetail },
  ...(["python", "ruby", "java", "bun", "deno"] as const).map((lang): Screen => ({ id: `rt-${lang}`, title: LANGS[lang].label, home: "runtimes", parent: "runtimes", icon: LANGS[lang].icon, keywords: `${lang} versions install pin`, render: managedDetail(lang) })),
  { id: "rt-laravel", title: "Laravel Installer", home: "runtimes", parent: "runtimes", icon: "sparkle", keywords: "laravel new installer cli update", render: laravelDetail },
  { id: "tuning", title: "Performance", home: "settings", parent: "advanced", icon: "gauge", keywords: "fpm octane xdebug profiler preload dev servers workers", render: tuningScreen },
];
