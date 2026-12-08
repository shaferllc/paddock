import { h, kbd, heroHead, listRow, listCard, footerCard, sectionTitle } from "../lib/dom";
import { icon } from "../lib/icons";
import { openPalette } from "../lib/palette";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";

const isMac = /Mac|iPhone/.test(navigator.platform);
const MOD = isMac ? "⌘" : "Ctrl";

const IN_APP: [string[], string][] = [
  [[MOD, "K"], "Search anything, or run an action"],
  [[MOD, "N"], "Add a site"],
  [[MOD, "0"], "Open the Dashboard"],
  [[MOD, "1-9"], "Jump to a section in the sidebar"],
  [[MOD, ","], "Open Settings"],
  [["←", "→"], "Switch tabs on a page"],
  [["Tab"], "Move between buttons and switches"],
  [["Enter"], "Open the focused row, or press the focused button"],
  [["Space"], "Flip the focused switch"],
  [["Esc"], "Close a window or the search"],
];
/** Things you can type into the search box. Each one is an action in the command palette. */
const ACTIONS: [string, string, string][] = [
  ["plus", "Add a site", "add site"], ["play", "Start " + APP_NAME, "start"], ["refresh", "Restart " + APP_NAME, "restart"],
  ["pulse", "Check my setup", "check"], ["moon", "Switch light or dark", "light"], ["globe", "Open any site in your browser", "open"], ["refresh", "Refresh this page", "refresh"],
];

async function shortcutsScreen(): Promise<Node> {
  return h("div", {},
    heroHead("command", "Shortcuts", `Keys that work inside ${APP_NAME}, and the actions you can run from search.`),
    sectionTitle("In the app"),
    h("section", { class: "card" }, ...IN_APP.map(([keys, d]) => h("div", { class: "kbd-row" }, h("span", {}, d), kbd(...keys)))),
    sectionTitle("Search actions"),
    h("p", { class: "sec-note" }, `Press ${MOD} K and type a few letters. Click one to try it.`),
    listCard(...ACTIONS.map(([ico, label, q]) => listRow({ icon: ico, title: label, desc: `Search for "${q}"`, go: () => openPalette(q) }))),
    footerCard(icon("info", 16), h("span", { class: "grow" }, `${APP_NAME} doesn't register shortcuts that work in other apps, so it never gets in your way.`)));
}
export const extraScreens: Screen[] = [
  { id: "shortcuts", title: "Shortcuts", home: "shortcuts", icon: "command", keywords: "keys keyboard hotkeys commands palette", render: shortcutsScreen },
];
