/* "Open in…": editors, terminals, database and git apps, browsers and Finder.
 * The CLI owns the allow-list, detection and launching (`paddock open`); this only lists and asks. */
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { h, btn, pill, dialog, listCard, listRow, empty, toast, sectionTitle } from "../lib/dom";
import { registerCommands, type Cmd } from "../lib/palette";
import { sitesCache } from "./sites";

const CATEGORIES: [id: string, title: string, icon: string][] = [
  ["editor", "Editors", "pen"], ["terminal", "Terminals", "terminal"], ["db", "Database apps", "db"],
  ["git", "Git apps", "branch"], ["browser", "Browsers", "globe"], ["files", "Files", "folder"],
];

export const openIn = (site: string, app: string) =>
  run(["open", site, "--in", app]).then((out) => toast(out.split("\n")[0] || "Opened", "info")).catch((e) => toast(friendly(e).message, "bad"));

export const setDefaultApp = (id: string, label: string) =>
  run(["open", "--set-default", id]).then(() => { toast(`${label} is now the default`); return true; }).catch((e) => { toast(friendly(e).message, "bad"); return false; });

export function openInDialog(site: string) {
  const body = h("div", { class: "grid" }, h("div", { class: "skel skel-row" }));
  dialog({ title: `Open ${site} in…`, sub: "Only apps installed on this Mac are listed.", body });
  const paint = async () => {
    try {
      const r: Row = await json(["open", site, "--list"]);
      const apps = toArray(r.apps);
      if (!apps.length) return void body.replaceChildren(empty("external", "Nothing to open it in", "No supported app was found. This needs macOS."));
      body.replaceChildren(...CATEGORIES.flatMap(([cat, title, ico]) => {
        const mine = apps.filter((a) => a.category === cat);
        if (!mine.length) return [];
        return [sectionTitle(title), listCard(mine.map((a) => listRow({
          icon: ico, title: a.label, label: `Open in ${a.label}`,
          desc: a.connects ? undefined : "Opens the app only; it can't be handed a connection.",
          go: () => openIn(site, a.id),
          trailing: [r.defaults?.[cat] === a.id ? pill("Default", "accent")
            : mine.length > 1 ? btn("Make default", async () => { if (await setDefaultApp(a.id, a.label)) paint(); }, { small: true, kind: "ghost", aria: `Make ${a.label} the default` }) : null],
        })))];
      }));
    } catch (e) { body.replaceChildren(empty("alert", "Couldn't look for apps", friendly(e).message)); }
  };
  paint();
}

export const openInButton = (site: string, compact = false) =>
  btn(compact ? null : "Open in…", () => openInDialog(site), { icon: "folder", aria: `Open ${site} in another app`, title: "Open in an editor, terminal or other app", ...(compact ? { small: true, kind: "ghost" as const } : { big: true }) });

registerCommands((): Cmd[] => sitesCache().flatMap((s) => [
  { id: `openin-${s.name}`, label: `Open ${s.name} in…`, group: "Open in", icon: "external", keywords: "app finder browser", run: () => openInDialog(s.name) },
  ...([["editor", "editor", "pen", "code vscode cursor zed phpstorm"], ["terminal", "terminal", "terminal", "shell iterm ghostty warp"], ["db", "database app", "db", "tableplus sql"], ["git", "git app", "branch", "tower fork"]] as const)
    .map(([cat, what, ico, kw]) => ({ id: `openin-${cat}-${s.name}`, label: `Open ${s.name} in ${what}`, group: "Open in", icon: ico, keywords: kw, run: () => openIn(s.name, cat) })),
]));
