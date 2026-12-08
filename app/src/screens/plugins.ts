/** Plugins (Settings tab) and plugin site tabs. All of it is `paddock plugin …`. */
import { h, btn, pill, card, pageHead, empty, dialog, confirmDialog, input, listCard, listRow, toast } from "../lib/dom";
import { json, run, toArray, pickFolder, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import { section, pre, note } from "../lib/ui";
import type { Screen } from "../lib/types";

const list = () => json(["plugin", "list"]).then(toArray);

/** A plugin's HTML is untrusted: an empty `sandbox` means no script, no forms, no origin. */
async function pageFrame(plugin: string, id: string, site?: string): Promise<Node> {
  const p = await json<Row>(["plugin", "page", plugin, id, ...(site ? ["--site", site] : [])]);
  return h("iframe", { sandbox: "", srcdoc: p.html, title: p.title, style: "width:100%;height:340px;border:1px solid var(--line);border-radius:10px" });
}

/** Everything the plugin declares, then approval bound to the hash that was shown. */
async function review(name: string) {
  const i = await json<Row>(["plugin", "info", name]);
  const claims = (i.manifest?.mcp ?? []).some((t: Row) => t.read_only);
  const ro = h("input", { type: "checkbox" }) as HTMLInputElement;
  const body = h("div", { class: "grid" },
    h("p", {}, "Plugins run as you, with your files and network. This is not a sandbox: read the code before you approve it."),
    i.error ? note(i.error) : null,
    h("h3", {}, "What it can do"),
    pre((i.capabilities ?? []).join("\n") || "Nothing declared."),
    h("h3", {}, "Files"),
    pre([i.dir, ...(i.files ?? []).map((f: string) => `  ${f}`)].join("\n")),
    h("p", { class: "dim mono" }, [i.source, i.commit && `commit ${i.commit}`].filter(Boolean).join(" · ")),
    claims ? h("label", {}, ro, " Let any MCP client call the tools it says are read-only") : null);
  const dlg = dialog({ title: `Approve ${name}?`, wide: true, body, actions: [
    btn("Cancel", () => dlg.close(), { kind: "ghost" }),
    btn("Approve and turn on", async () => {
      if (await act(() => run(["plugin", "approve", name, "--hash", i.hash, ...(ro.checked ? ["--read-only-mcp"] : [])]), `${name} is on`)) dlg.close();
    }, { kind: "primary", disabled: !!i.error }),
  ] });
}

function install() {
  const src = input({ aria: "Folder or git URL", placeholder: "/path/to/plugin or https://…/plugin.git", mono: true });
  const dlg = dialog({ title: "Install a plugin", sub: "Installing runs nothing. You review it next.",
    body: h("div", { class: "grid" }, src, btn("Choose folder", async () => { const p = await pickFolder(); if (p) src.value = p; }, { small: true })),
    actions: [btn("Install", async () => {
      const v = src.value.trim();
      if (!v) return;
      const before = new Set((await list()).map((p) => p.name));
      if (!(await act(() => run(["plugin", "install", v])))) return;
      dlg.close();
      const added = (await list()).find((p) => !before.has(p.name));
      if (added) await review(added.name); else toast("Installed");
    }, { kind: "primary" })] });
}

function row(p: Row): Node {
  const on = p.status === "enabled";
  const verb = (v: string, msg: string) => act(() => run(["plugin", v, p.name]), msg);
  const pages = on ? (p.manifest?.pages ?? []).filter((x: Row) => !x.site) : [];
  return listRow({ icon: "layers", title: p.name, desc: p.error || p.manifest?.description || p.source,
    trailing: [
      pill(p.status, on ? "ok" : p.status === "disabled" ? "dim" : "warn"),
      ...pages.map((x: Row) => btn(x.title, async () => { await act(async () => { dialog({ title: x.title, wide: true, body: await pageFrame(p.name, x.id) }); }, undefined, { reload: false }); }, { small: true })),
      p.status === "needs approval" ? btn("Review", () => review(p.name), { small: true, kind: "primary" })
        : p.status === "enabled" ? btn("Turn off", () => verb("disable", `${p.name} is off`), { small: true })
        : p.status === "disabled" ? btn("Turn on", () => verb("enable", `${p.name} is on`), { small: true }) : null,
      btn(null, () => verb("update", `${p.name} checked`), { icon: "refresh", aria: `Update ${p.name}`, small: true, kind: "ghost" }),
      btn(null, async () => { if (await confirmDialog({ title: `Remove ${p.name}?`, message: "Deletes the plugin and its data.", confirm: "Remove", danger: true })) await verb("remove", `${p.name} removed`); }, { icon: "trash", aria: `Remove ${p.name}`, small: true, kind: "ghost" }),
    ] });
}

async function pluginsScreen() {
  const all = await list();
  return h("div", { class: "grid" },
    pageHead("Plugins", "Add commands, hooks, schedules, AI tools and pages. Plugins run as you.", btn("Install plugin", install, { icon: "plus", kind: "primary" })),
    all.length ? listCard(...all.map(row)) : card(empty("layers", "No plugins yet", "Install one from a folder or a git URL. Nothing runs until you approve it.")));
}

/** Site pages of enabled plugins, for the site panel. Empty when there are none. */
export async function sitePages(): Promise<{ plugin: string; id: string; title: string }[]> {
  const all = await list().catch(() => [] as Row[]);
  return all.filter((p) => p.status === "enabled").flatMap((p) => (p.manifest?.pages ?? []).filter((x: Row) => x.site).map((x: Row) => ({ plugin: p.name, id: x.id, title: x.title })));
}
export async function pluginTab(site: string): Promise<Node[]> {
  return (await sitePages()).map((p) => section(p.title, () => pageFrame(p.plugin, p.id, site)));
}

export const pluginScreens: Screen[] = [
  { id: "plugins", title: "Plugins", home: "settings", tab: "Plugins", icon: "layers", keywords: "extension addon install approve hooks mcp", render: pluginsScreen },
];
