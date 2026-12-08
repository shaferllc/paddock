/* PHP extensions: the same panel for a PHP version (Runtimes) and for one site (site → Server).
 * Nothing is installed, loaded or unloaded without a confirm; every change is checked by the CLI
 * (php -m, php-fpm -t) before it is kept, and its text comes back as the toast. */
import { h, btn, pill, toggle, select, empty, dialog, confirmDialog, toast, listRow, listCard, advanced, type Kid } from "../lib/dom";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act } from "../lib/ctx";

/** Is this extension loaded for the pool the panel is about? */
const effective = (x: Row) => x.site ? x.site === "on" : x.global ? x.global === "on" : x.status === "loaded";

/** Only add-ons: things Paddock can install, or that the system ini or Paddock already switches. */
const shown = (x: Row) => x.status !== "loaded" || x.system || x.global || x.site;

async function install(name: string, version: string, done: () => void) {
  let plan = "";
  try { plan = await run(["php", "ext", "install", name, "--php", version, "--dry-run"]); } catch (e) { toast(friendly(e).message, "bad"); return; }
  const ok = await confirmDialog({ title: `Install ${name} for PHP ${version}?`, message: `${plan.trim()}\n\nThis changes your Homebrew PHP ${version}; other PHP versions are not touched.`, confirm: "Install", danger: true });
  if (!ok) return;
  toast(`Installing ${name} for PHP ${version}…`);
  if (await act(() => run(["php", "ext", "install", name, "--php", version, "--yes"]), `${name} installed for PHP ${version}`, { reload: false })) done();
}

async function setGlobal(x: Row, version: string, on: boolean) {
  const ok = await confirmDialog({
    title: `${on ? "Turn on" : "Turn off"} ${x.name} for every PHP ${version} site?`,
    message: on ? `${x.name} will load in all pools using PHP ${version}. Paddock checks that PHP still starts before keeping the change.` : `${x.name} will stop loading in all pools using PHP ${version}. Your PHP's own settings files are not edited.`,
    confirm: on ? "Turn on" : "Turn off" });
  if (!ok) throw new Error("declined");
  if (!(await act(() => run(["php", "ext", on ? "enable" : "disable", x.name, "--php", version]), undefined, { reload: false }))) throw new Error("failed");
  toast(`${x.name} is ${on ? "on" : "off"} for PHP ${version}`);
}

async function setSite(x: Row, site: Row, version: string, v: string, done: () => void) {
  const verb = v === "on" ? "enable" : v === "off" ? "disable" : "reset";
  const what = v === "on" ? `Load ${x.name} for ${site.name} only?` : v === "off" ? `Stop loading ${x.name} for ${site.name} only?` : `Make ${site.name} follow the PHP ${version} setting for ${x.name} again?`;
  const ok = await confirmDialog({ title: what, message: `${site.name} gets its own PHP pool, restarted gracefully; other sites are not touched.`, confirm: "Apply" });
  if (!ok) { done(); return; }
  if (await act(() => run(["php", "ext", verb, x.name, "--php", version, "--site", site.name]), `${x.name}: ${v === "inherit" ? "follows PHP " + version : v} for ${site.name}`, { reload: false })) done();
  else done();
}

/** The panel. `site` makes it per-site; `version` defaults to the site's pin. */
export async function extensionsPanel(opts: { version: string; site?: Row }): Promise<Node> {
  const { site } = opts;
  const version = opts.version;
  const box = h("div", {});
  const load = async () => {
    let rows: Row[];
    try {
      const args = ["php", "ext", "list", "--php", version, ...(site ? ["--site", site.name] : [])];
      rows = toArray((await json(args)).extensions);
    } catch (e) { box.replaceChildren(empty("alert", "Couldn't list extensions", friendly(e).message)); return; }
    const refresh = () => { void load(); };
    const items = rows.filter(shown).map((x) => {
      const trailing: Node[] = [];
      let desc = x.note || (x.status === "installable" ? "Not installed for this PHP version." : x.status === "available" ? "Installed, not loaded." : x.system ? "Loaded by your PHP's own settings." : "");
      if (x.status === "installable") {
        trailing.push(btn("Install", () => install(x.name, version, refresh), { small: true, icon: "download" }));
      } else if (x.name === "xdebug" || x.name === "spx") {
        trailing.push(pill("switched per site", "dim"));
      } else if (site) {
        trailing.push(select({ aria: `${x.name} for ${site.name}`, small: true, value: x.site || "inherit",
          options: [{ value: "inherit", label: `Same as PHP ${version}` }, { value: "on", label: "On for this site" }, { value: "off", label: "Off for this site" }],
          onchange: (v) => setSite(x, site, version, v, refresh) }));
      } else {
        trailing.push(toggle(effective(x), `${x.name} for PHP ${version}`, (on) => setGlobal(x, version, on).then(refresh, (e) => { refresh(); throw e; })));
      }
      const badge = site && x.site ? pill(x.site === "on" ? "on for this site" : "off for this site", "accent") : x.global ? pill(x.global === "on" ? "on by Paddock" : "off by Paddock", "accent") : null;
      return listRow({ icon: "box", tone: effective(x) ? "on" : undefined, title: x.name, desc, badge, trailing });
    });
    const doctor = advanced("Why isn't something working?", h("div", {}, h("p", { class: "dim" }, "Checks for missing system libraries and extensions that fail to load."),
      btn("Run the check", async () => {
        try {
          const found = toArray((await json(["php", "ext", "doctor", "--php", version])).findings);
          dialog({ title: `PHP ${version} extension check`, body: found.length
            ? h("div", { class: "grid" }, ...found.map((f) => listRow({ icon: "alert", tone: "warn", title: f.ext || "PHP", desc: `${f.problem}. ${f.fix}` })))
            : h("p", {}, "No problems found.") });
        } catch (e) { toast(friendly(e).message, "bad"); }
      }, { small: true, icon: "wrench" })));
    box.replaceChildren(items.length ? listCard(...items) : empty("box", "No add-ons yet", `Nothing extra is installed for PHP ${version}.`), doctor);
  };
  await load();
  return box;
}

/** The Runtimes screen's "Extensions" dialog for one PHP version. */
export async function extensionsDialog(version: string, extra?: Kid) {
  const body = h("div", { class: "grid" }, await extensionsPanel({ version }), extra ?? null);
  const d = dialog({ title: `PHP ${version} extensions`, sub: "Add-ons for this PHP version, for every site that uses it.", wide: true, body,
    actions: [btn("Close", () => d.close(), { kind: "primary" })] });
}

/** Your own php.ini settings: for one site, or (no `site`) for all of them. */
export async function iniPanel(site?: string): Promise<Node> {
  const box = h("div", {});
  const where = site ? ["--site", site] : [];
  const load = async () => {
    let rows: Row[];
    try { rows = toArray((await json(["php", "ini", "list", ...where])).settings); } catch (e) { box.replaceChildren(empty("alert", "Couldn't read PHP settings", friendly(e).message)); return; }
    const key = h("input", { class: "input", placeholder: "memory_limit", "aria-label": "Setting name" }) as HTMLInputElement;
    const value = h("input", { class: "input", placeholder: "512M", "aria-label": "Setting value" }) as HTMLInputElement;
    const add = btn("Set", async () => {
      if (!key.value.trim()) return;
      if (await act(() => run(["php", "ini", "set", key.value.trim(), value.value, ...where]), `${key.value.trim()} set`, { reload: false })) await load();
    }, { small: true, icon: "check" });
    const items = rows.map((x) => listRow({ icon: "wrench", title: x.key, desc: x.value, badge: site ? pill(x.scope === "site" ? "this site" : "all sites", "dim") : null,
      trailing: !site || x.scope === "site" ? [btn(null, async () => { if (await act(() => run(["php", "ini", "unset", x.key, ...where]), `${x.key} removed`, { reload: false })) await load(); }, { icon: "trash", aria: `Remove ${x.key}`, kind: "ghost", small: true })] : [] }));
    box.replaceChildren(
      items.length ? listCard(...items) : h("p", { class: "dim" }, site ? "This site uses PHP's own settings." : "No settings of your own yet."),
      h("div", { class: "row" }, key, value, add));
  };
  await load();
  return box;
}
