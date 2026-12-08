/* The first screen: what's running, what needs you, where you were. Every card loads and fails on
 * its own, so one slow or broken command never blanks the page. Reads only, until you press something. */
import { h, btn, pill, toggle, listRow, listCard, card, empty, skeleton, slimHead, sectionTitle, type Kid } from "../lib/dom";
import { json, run, toArray, lines, has, toolCounts, openTool, getHealth, refreshHealth, startDaemon, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { failureRow } from "../lib/ui";
import { setupState } from "../lib/onboarding";
import { openNewSite } from "../lib/newsite";
import { openClone } from "../lib/repo";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";
import { cachedSites, loadSites, loadHealth, sortSites, pins } from "../lib/sites-data";
import { fixAllSites, quickFix } from "./sites";
import { openInButton } from "./openin";
import { lastUpdate, checkUpdate } from "./tools";

const open = (name: string) => act(() => run(["open", name]), undefined, { reload: false });
const plural = (n: number, w: string) => `${n} ${w}${n === 1 ? "" : "s"}`;

/** A titled card that fills itself in. `load` may call `paint` early with a cached answer. */
function tile(title: string, load: (paint: (...k: Kid[]) => void) => Promise<Kid[]>, o: { link?: [string, () => unknown] } = {}) {
  const body = h("div", { class: "grid" }, skeleton(2));
  const paint = (...k: Kid[]) => body.replaceChildren(...(k.flat().filter(Boolean) as Node[]));
  const go = () => load(paint).then((k) => paint(...k)).catch((e) => paint(failureRow(e, go)));
  go();
  return h("section", { "aria-label": title },
    sectionTitle(title, o.link ? btn(o.link[0], o.link[1], { small: true, kind: "ghost" }) : null), body);
}

/** Setup that is unfinished, then sites whose projects ask for something that isn't there. */
const attention = () => tile("Needs attention", async (paint) => {
  const start = () => btn(`Start ${APP_NAME}`, () => act(async () => { await startDaemon(); }, `${APP_NAME} started`), { small: true, kind: "primary", icon: "play" });
  if ((await refreshHealth()).state === "down") return [listCard(listRow({ icon: "power", tone: "bad", title: `${APP_NAME} isn't running`, desc: "No site opens until it does.", trailing: [start()] }))];
  const rows: Kid[] = [];
  const draw = () => rows.length ? listCard(...rows) : listCard(listRow({ icon: "check", tone: "ok", title: "Nothing needs you", desc: "Setup is complete and every project has what it asks for." }));
  const health = loadHealth().then((all) => {
    const bad = all.filter((s) => s.summary && !s.summary.ok).sort((a, b) => b.summary.errors - a.summary.errors);
    rows.push(...bad.slice(0, 4).map((s) => listRow({ icon: "alert", tone: s.summary.errors ? "bad" : "warn", title: s.name, label: s.name, go: () => app.openSite(s.name),
      desc: toArray(s.findings).find((f) => f.severity !== "info")?.message,
      trailing: [btn("Fix", () => quickFix(s.name), { small: true, kind: "soft", aria: `Fix ${s.name}` })] })));
    if (bad.length) rows.push(listRow({ icon: "wrench", title: `${plural(bad.length, "site")} ${bad.length === 1 ? "needs" : "need"} a look`, desc: "Only safe fixes; your code and .env are never edited.", trailing: [btn("Fix what's safe", fixAllSites, { small: true, kind: "soft" })] }));
  });
  await health;
  paint(draw());
  // `doctor` takes seconds: add its verdict when it arrives.
  const setup = await setupState();
  if (setup && !setup.complete) rows.unshift(listRow({ icon: "shield", tone: "warn", title: "Setup isn't finished", desc: setup.items.filter((i) => !i.ok).map((i) => i.title).join(", "), trailing: [btn("Finish setup", () => app.go("setup"), { small: true, kind: "soft" })] }));
  return [draw()];
});

const sites = (onList: (l: Row[]) => void) => tile("Your sites", async (paint) => {
  const draw = (list: Row[]) => {
    onList(list);
    const pinned = pins();
    const recent = sortSites(list, "recent");
    const shown = [...recent.filter((s) => pinned.includes(s.name)), ...recent.filter((s) => !pinned.includes(s.name))].slice(0, Math.max(6, pinned.length));
    return listCard(...shown.map((s) => listRow({ icon: pinned.includes(s.name) ? "starred" : "globe", tone: s.serving ? "ok" : undefined, title: s.name, label: s.name, go: () => app.openSite(s.name),
      desc: s.serving ? s.host : `${s.host}  ·  paused`,
      trailing: [openInButton(s.name, true), btn("Open", () => open(s.name), { small: true, icon: "external", aria: `Open ${s.name}` })] })));
  };
  const known = cachedSites();
  if (known?.length) paint(draw(known));
  const list = await loadSites();
  // A first run has nothing to show here: the Sites page walks through setup.
  if (!list.length) { onList(list); return [card(empty("globe", "No sites yet", "Add your first project and it shows up here.", btn("Get started", () => app.go("sites"), { kind: "primary", icon: "play" })))]; }
  return [draw(list)];
}, { link: ["All sites", () => app.go("sites")] });

const services = () => tile("Services", async () => {
  const all = toArray(await json("services"));
  if (!all.length) return [card(empty("db", "No services yet", undefined, btn("Add a service", () => app.go("services"), { icon: "plus" })))];
  const mine = [...all].sort((a, b) => Number(!!a.external) - Number(!!b.external) || Number(!!b.running) - Number(!!a.running)).slice(0, 5);
  return [listCard(...mine.map((s) => listRow({ icon: "layers", tone: s.running ? "ok" : undefined, title: s.name, desc: `port ${s.port}  ·  ${s.running ? "running" : "stopped"}`,
    trailing: [s.external ? pill("started elsewhere", "info") : toggle(!!s.running, `${s.name} on or off`, (on) => act(() => run(["service", on ? "start" : "stop", s.name]), on ? `${s.name} started` : `${s.name} stopped`, { reload: false }).then((ok) => { if (!ok) throw new Error("x"); }))] })))];
}, { link: ["All services", () => app.go("services")] });

/** One number that fills in by itself and shows a dash when its source can't answer. */
function stat(label: string, load: () => Promise<[value: string, note: string]>, go: () => unknown) {
  const v = h("div", { class: "v" }, "…"), note = h("div", { class: "dim" }, " ");
  load().then(([a, b]) => { v.textContent = a; note.textContent = b; }).catch((e) => { v.textContent = "–"; note.textContent = "unavailable"; note.title = friendly(e).message; });
  return h("button", { type: "button", class: "stat", "data-stat": label, onclick: go }, h("div", { class: "k" }, label), v, note);
}
const pad = (n: number) => String(n).padStart(2, "0");
/** Access-log stamps are local `[YYYY-MM-DD HH:MM:SS]`, so they compare as text. */
const stamp = (d: Date) => `[${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}]`;
const LOG_LINES = 2000;

const activity = () => tile("Activity", async () => [h("div", { class: "stats" },
  stat("Errors", async () => { const n = (await toolCounts()).exceptions; if (n == null) throw new Error("The exceptions tool isn't answering."); return [String(n), "exceptions caught"]; },
    () => openTool("exceptions").catch((e) => act(() => Promise.reject(e), undefined, { reload: false }))),
  stat("Mail", async () => [String(toArray(await json(["mail", "list"])).length), "captured"], () => app.go("mail")),
  stat("Requests", async () => {
    const since = stamp(new Date(Date.now() - 3600_000));
    const hour = lines(await run(["logs", "access", "-n", String(LOG_LINES)])).filter((l) => l.slice(0, since.length) >= since);
    const failed = hour.filter((l) => /" 5\d\d \d+ms/.test(l)).length;
    return [`${hour.length}${hour.length === LOG_LINES ? "+" : ""}`, failed ? `last hour, ${failed} failed` : "in the last hour"];
  }, () => app.go("logs")))]);

const boxes = () => tile("Boxes", async () => {
  const on = toArray((await json<Row>(["box", "list"])).boxes).filter((b) => b.running);
  return [on.length ? listCard(...on.slice(0, 4).map((b) => listRow({ icon: "box", tone: "ok", title: b.name, label: b.name, go: () => app.go("boxes"), desc: toArray(b.sessions).length ? `${b.sessions.join(", ")} is working` : "running" })))
    : listCard(listRow({ icon: "box", title: "No box is running", desc: "A throwaway copy of a site for a coding agent.", trailing: [btn("Boxes", () => app.go("boxes"), { small: true })] }))];
});

/** Shows what the last check found. Asking GitHub stays something you press. */
const update = () => tile("Updates", async (paint) => {
  const draw = (r: Row | null): Kid => {
    const check = () => btn("Check now", async () => { try { paint(draw(await checkUpdate())); } catch (e) { paint(failureRow(e, () => paint(draw(r)))); } }, { small: true, icon: "refresh" });
    // A saved "available" is stale once that version is the one running.
    return r?.status === "update_available" && r.latest !== getHealth().version
      ? listCard(listRow({ icon: "download", tone: "warn", title: `${r.latest} is available`, desc: `You have ${r.current}.`, trailing: [btn("What's new", () => app.go("updates"), { small: true, kind: "soft" })] }))
      : listCard(listRow({ icon: "check", title: r?.status === "up_to_date" ? "Up to date at the last check" : "Updates", desc: getHealth().version ? `You're on ${getHealth().version}.` : undefined, trailing: [check()] }));
  };
  return [draw(lastUpdate())];
});

async function dashboardScreen(): Promise<Node> {
  const meta = h("span", { class: "slim-meta", "aria-live": "polite" });
  const count = (l: Row[]) => {
    const up = l.filter((s) => s.serving).length, paused = l.filter((s) => s.paused).length, off = l.length - up - paused;
    meta.textContent = [`${plural(up, "site")} up`, paused ? `${paused} paused` : "", off > 0 ? `${off} not serving` : ""].filter(Boolean).join("  ·  ");
  };
  const state = h("span", {});
  const paintState = () => { const s = getHealth().state; state.replaceChildren(pill(s === "up" ? "Running" : s === "down" ? "Not running" : "Checking", s === "up" ? "ok" : s === "down" ? "bad" : "dim", true)); };
  paintState();
  refreshHealth().then(paintState);
  // Two fixed columns, so a card that grows never pushes another to the other side.
  const boxSlot = h("div", {});
  has("box").then((ok) => { if (ok) boxSlot.append(boxes()); });
  const cards = h("div", { class: "dash" }, h("div", {}, attention(), activity(), boxSlot), h("div", {}, sites(count), services(), update()));
  return h("div", {},
    slimHead("Dashboard", "", state, meta, h("span", { class: "grow" }),
      btn("Add existing", () => openNewSite("existing"), { icon: "folder" }), btn("Clone repo", openClone, { icon: "download" }), btn("Check setup", () => app.go("doctor"), { icon: "pulse" }), btn("New site", () => openNewSite(), { kind: "primary", icon: "plus" })),
    cards);
}

export const dashboardScreens: Screen[] = [
  { id: "dashboard", title: "Dashboard", home: "dashboard", icon: "gauge", keywords: "home overview status start running problems recent", render: dashboardScreen },
];
