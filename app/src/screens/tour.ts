/** Guided tour: drives the app stop by stop while a docked panel collects feedback. */
import "./tour.css";
import { invoke } from "@tauri-apps/api/core";
import { h, btn, copy, toast } from "../lib/dom";
import { json, toArray, has, friendly, guard, isMock, type Row } from "../lib/api";
import { app } from "../lib/ctx";
import { openPalette, registerCommands, type Cmd } from "../lib/palette";
import { openNewSite } from "../lib/newsite";
import { openClone } from "../lib/repo";
import { adminDialog } from "../lib/onboarding";
import { openInDialog } from "./openin";
import { APP_NAME } from "../lib/brand";
import type { Screen } from "../lib/types";
import { TOUR, type TourStep, type TourStop } from "./tour-stops";

type Mark = "good" | "dislike" | "missing" | "broken";
const MARKS: [Mark, string][] = [["good", "Good"], ["dislike", "Don't like"], ["missing", "Missing"], ["broken", "Broken"]];
interface Entry { title: string; route: string; mark?: Mark; comment: string; version: string; at: number }
interface TourState { v: 1; updated: number; current: string; side: Side; entries: Record<string, Entry> }
type Side = "right" | "left" | "bottom";
const KEY = "paddock.tour.v1";

let screens: Screen[] = [];
let state: TourState = { v: 1, updated: 0, current: TOUR[0].id, side: "right", entries: {} };
let version = "";
let panel: HTMLElement | null = null;
let collapsed = false;
/** The entry the panel is editing: a stop id, or `page:<route>` for a note off the tour. */
let key = "";
let pinned = false;
let note = "";
let seq = 0;
let busy = false;
let observer: MutationObserver | null = null;
const nativeShowModal = HTMLDialogElement.prototype.showModal;

const stopAt = (id = state.current) => TOUR.find((x) => x.id === id) ?? TOUR[0];
const topDialog = () => [...document.querySelectorAll<HTMLDialogElement>("dialog[open]")].pop() ?? null;
const screenId = () => location.hash.replace(/^#\//, "") || "sites";

/** Where the person is: route, open dialog and selected tab. */
export function whereAmI(): string {
  const d = topDialog();
  const scope: ParentNode = d ?? document.getElementById("main")!;
  const tab = scope.querySelector('.tabs:not(.view-tabs) [role=tab][aria-selected="true"]');
  return [`#/${screenId()}`, d?.getAttribute("aria-label"), tab?.firstChild?.textContent].filter(Boolean).join(" > ");
}

/* ---- saving ------------------------------------------------------------------------------- */
const quote = (t: string) => t.split("\n").map((l) => `> ${l}`.trimEnd()).join("\n");
const ORDER: (Mark | undefined)[] = ["broken", "missing", "dislike", undefined, "good"];
const label = (m?: Mark) => MARKS.find((x) => x[0] === m)?.[1] ?? "Comment";

export function tourReport(s: TourState = state): string {
  const rows = Object.entries(s.entries).sort((a, b) => ORDER.indexOf(a[1].mark) - ORDER.indexOf(b[1].mark) || a[1].at - b[1].at);
  const count = (m: Mark) => rows.filter(([, e]) => e.mark === m).length;
  return [
    `# ${APP_NAME} walkthrough feedback`, "",
    `App ${version || "unknown"} · ${rows.length} of ${TOUR.length} stops and pages noted · ${MARKS.map(([m, l]) => `${count(m)} ${l}`).join(", ")}`, "",
    ...rows.flatMap(([id, e]) => [
      `## ${label(e.mark)}: ${e.title}`, "",
      `- Stop: ${id.startsWith("page:") ? "(not a tour stop)" : id}`,
      `- Route: ${e.route}`,
      `- Mark: ${e.mark ? label(e.mark) : "none"}`,
      `- App version: ${e.version || "unknown"}`, "",
      ...(e.comment ? [quote(e.comment), ""] : []),
    ]),
  ].join("\n");
}

let timer: number | undefined;
function flush() {
  if (timer === undefined) return;
  clearTimeout(timer); timer = undefined;
  const markdown = tourReport();
  if (isMock()) (window as any).__tourSaved = markdown;
  else invoke("tour_save", { json: JSON.stringify(state), markdown }).catch((e) => toast(`Couldn't write the feedback file: ${friendly(e).message}`, "bad"));
}
function save() {
  state.updated = Date.now();
  try { localStorage.setItem(KEY, JSON.stringify(state)); } catch { /* the file below still gets it */ }
  clearTimeout(timer);
  timer = window.setTimeout(flush, 300);
}

function parse(text: string | null): TourState | null {
  try {
    const r = JSON.parse(text ?? "null");
    if (!r || typeof r.entries !== "object") return null;
    const entries: Record<string, Entry> = {};
    for (const [id, e] of Object.entries<any>(r.entries)) {
      entries[id] = { title: String(e?.title ?? id), route: String(e?.route ?? ""), comment: String(e?.comment ?? ""), version: String(e?.version ?? ""), at: Number(e?.at) || 0, mark: MARKS.some((m) => m[0] === e?.mark) ? e.mark : undefined };
    }
    return { v: 1, updated: Number(r.updated) || 0, current: TOUR.some((x) => x.id === r.current) ? r.current : TOUR[0].id, side: ["left", "bottom"].includes(r.side) ? r.side : "right", entries };
  } catch { return null; }
}
let loaded: Promise<void> | null = null;
function load(): Promise<void> {
  return (loaded ??= (async () => {
    let local: string | null = null, disk: string | null = null;
    try { local = localStorage.getItem(KEY); } catch { /* ignore */ }
    if (!isMock()) {
      try { disk = await invoke<string | null>("tour_load"); } catch { /* first run */ }
      try { version = await (await import("@tauri-apps/api/app")).getVersion(); } catch { /* shown as unknown */ }
    } else version = "mock";
    state = [parse(local), parse(disk)].filter((x): x is TourState => !!x).sort((a, b) => b.updated - a.updated)[0] ?? state;
  })());
}

/* ---- driving ------------------------------------------------------------------------------ */
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
async function waitFor<T>(find: () => T | null | undefined): Promise<T | null> {
  // Gives up as soon as the person moves on, so a slow stop never presses anything on the next one.
  const my = seq;
  for (let i = 0; i < 50 && my === seq; i++) { const x = find(); if (x) return x; await sleep(80); }
  return null;
}
const scope = (): HTMLElement => topDialog() ?? document.getElementById("main")!;
const named = (el: Element) => (el.getAttribute("aria-label") || el.textContent || "").trim();

async function sample(): Promise<Row | undefined> {
  const sites = await json("sites").then(toArray).catch(() => [] as Row[]);
  return sites.find((x) => x.queue && x.php) ?? sites.find((x) => x.php) ?? sites[0];
}

/** Do one step. False when what it needs isn't there. */
async function perform(step: TourStep): Promise<boolean> {
  if ("site" in step) {
    const site = await sample();
    if (!site) return false;
    app.openSite(site.name, step.site);
    const tabs = await waitFor(() => topDialog()?.querySelector(".tabs"));
    // A tab this site or build doesn't have falls back to Overview.
    if (step.site === "deploy" && !(await has("deploy"))) return false;
    return !!tabs && (step.site !== "plugins" || [...tabs.querySelectorAll("[role=tab]")].some((t) => named(t) === "Plugins"));
  }
  if ("call" in step) {
    if (step.call === "openin") { const site = await sample(); if (!site) return false; openInDialog(site.name); }
    else if (step.call === "newsite") openNewSite();
    else if (step.call === "existing") openNewSite("existing");
    else if (step.call === "clone") openClone();
    else if (step.call === "palette") openPalette();
    else void adminDialog();
    return !!(await waitFor(topDialog));
  }
  const had = new Set(document.querySelectorAll("dialog[open]"));
  const el = await waitFor<Element>(() => {
    if ("press" in step) return step.press.startsWith("dialog ") ? topDialog()?.querySelector(step.press.slice(7)) : scope().querySelector(step.press);
    if ("button" in step) return [...scope().querySelectorAll("button:not([disabled])")].find((b) => step.button.test(named(b)));
    if ("tab" in step) return [...scope().querySelectorAll("[role=tab]")].find((b) => b.firstChild?.textContent === step.tab);
    return [...scope().querySelectorAll("h1,h2,h3,summary,.row-title,.foot-card,.card,.pill")].find((x) => x.textContent?.includes(step.see));
  });
  if (!el) return false;
  if ("see" in step) el.scrollIntoView({ block: "start" });
  else (el as HTMLElement).click();
  if ("see" in step || "tab" in step || el.matches(".stack-card")) return true;
  // Openers load their data first. A button that opens nothing (it only toasted, say) has failed.
  const opened = await waitFor(() => [...document.querySelectorAll("dialog[open]")].some((d) => !had.has(d)));
  // A press may instead change the dialog in place (picking a template).
  return !!opened || "press" in step;
}

function closeDialogs() { document.querySelectorAll<HTMLDialogElement>("dialog[open]").forEach((d) => d.close()); }

async function toolWindow(stop: TourStop | null): Promise<string> {
  const tool = stop?.tool && !collapsed ? stop.tool : null;
  if (isMock()) { (window as any).__tourWindow = tool; return tool ? "This page opens in its own window in the desktop app." : ""; }
  try { await invoke("tour_window", { tool, side: state.side, panel: tool ? (state.side === "bottom" ? panel!.offsetHeight : panel!.offsetWidth) : 0 }); return tool ? "Opened in its own window, beside this panel." : ""; }
  catch (e) { return friendly(e).message; }
}

async function go(id: string) {
  const stop = stopAt(id), my = ++seq;
  state.current = stop.id; key = stop.id; pinned = false; note = "Opening…"; busy = true;
  save(); paint();
  guard.on = true;
  try {
    closeDialogs();
    await toolWindow(null);
    const screen = screens.find((x) => x.id === stop.route);
    if (!screen || screen.hidden) { note = "Not in this build."; return; }
    await app.go(stop.route);
    if (my !== seq) return;
    note = "";
    // Re-rendering the same screen starts fresh, so scroll back to the top.
    document.getElementById("main")!.scrollTop = 0;
    for (const step of stop.open ?? []) {
      const ok = await perform(step);
      if (my !== seq) return;
      if (!ok) { note = `Not shown here${stop.needs ? `: needs ${stop.needs}` : ""}. Comment anyway, or press Next.`; break; }
    }
    if (stop.tool) note = await toolWindow(stop);
  } catch (e) {
    if (my === seq) note = friendly(e).message;
  } finally {
    if (my === seq) {
      guard.on = false; busy = false; paint();
      // Never leave focus on a button inside what was opened: Enter would press it.
      panel?.focus({ preventScroll: true });
    }
  }
}

const move = (d: number) => go(TOUR[Math.min(TOUR.length - 1, Math.max(0, TOUR.indexOf(stopAt()) + d))].id);

/* ---- panel -------------------------------------------------------------------------------- */
const pageKey = () => `page:${whereAmI()}`;
/** Follow the person: off the stop's screen, comments belong to the page they are on. */
function retarget() {
  if (busy || !panel) return;
  const next = pinned ? key : screenId() === stopAt().route ? stopAt().id : pageKey();
  if (next !== key) { key = next; paint(); return; }
  const where = panel.querySelector(".tour-where");
  const text = `Saved with: ${whereAmI()}`;
  if (where && where.textContent !== text) where.textContent = text;
}

function edit(change: (e: Entry) => void) {
  const stop = stopAt();
  const e = (state.entries[key] ??= { title: key.startsWith("page:") ? key.slice(5) : `${stop.group}: ${stop.title}`, route: "", comment: "", version, at: Date.now() });
  change(e);
  e.route = whereAmI(); e.version = version;
  if (!e.mark && !e.comment.trim()) delete state.entries[key];
  save();
}

function mark(m: Mark) {
  edit((e) => { e.mark = e.mark === m ? undefined : m; });
  panel?.querySelectorAll<HTMLButtonElement>("[data-mark]").forEach((b) => b.setAttribute("aria-pressed", String(state.entries[key]?.mark === b.dataset.mark)));
  paintJump();
}

const glyph: Record<Mark, string> = { good: "+", dislike: "-", missing: "?", broken: "!" };
function paintJump() {
  const sel = panel?.querySelector<HTMLSelectElement>("select");
  if (!sel) return;
  const groups = [...new Set(TOUR.map((x) => x.group))];
  sel.replaceChildren(...groups.map((g) => h("optgroup", { label: g }, TOUR.filter((x) => x.group === g).map((x) => {
    const e = state.entries[x.id];
    return h("option", { value: x.id, selected: x.id === state.current }, `${e ? (e.mark ? glyph[e.mark] : "*") : " "} ${TOUR.indexOf(x) + 1}. ${x.title}`);
  }))));
}

function dock() {
  const c = document.body.classList;
  c.remove("tour-right", "tour-left", "tour-bottom", "tour-collapsed", "tour-on");
  if (!panel) return;
  c.add("tour-on", `tour-${state.side}`);
  if (collapsed) c.add("tour-collapsed");
}

async function relayout() { dock(); paint(); const stop = stopAt(); if (stop.tool && key === stop.id) { await sleep(30); await toolWindow(stop); } }

function paint() {
  if (!panel) return;
  dock();
  if (collapsed) {
    panel.replaceChildren(btn(null, () => { collapsed = false; relayout(); }, { icon: "chevron", aria: "Expand tour panel", kind: "ghost" }));
    return;
  }
  const stop = stopAt(), i = TOUR.indexOf(stop), onPage = key.startsWith("page:"), entry = state.entries[key];
  const text = h("textarea", { class: "tour-text", "aria-label": "Comment", placeholder: "What don't you like? What's missing?", maxlength: "4000",
    oninput: () => { edit((e) => { e.comment = (text as HTMLTextAreaElement).value; }); paintJump(); }, onblur: flush }) as HTMLTextAreaElement;
  text.value = entry?.comment ?? "";
  const side = ({ right: "bottom", bottom: "left", left: "right" } as const)[state.side];
  const had = document.activeElement === panel.querySelector(".tour-text");
  panel.replaceChildren(
    h("div", { class: "tour-head" },
      h("b", { class: "grow", "data-testid": "tour-count" }, onPage ? "Note on this page" : `${i + 1} of ${TOUR.length}`),
      btn(`Dock ${side}`, () => { state.side = side; save(); relayout(); }, { small: true, kind: "ghost" }),
      btn("Collapse", () => { collapsed = true; relayout(); }, { small: true, kind: "ghost" }),
      btn(null, closeTour, { icon: "x", aria: "End tour", small: true, kind: "ghost" })),
    h("select", { class: "select sm tour-jump", "aria-label": "Jump to stop", onchange: (e: Event) => go((e.target as HTMLSelectElement).value) }),
    h("div", { class: "tour-about" },
      h("h2", { "data-testid": "tour-title" }, onPage ? key.slice(5) : stop.title),
      onPage ? h("p", { class: "dim" }, "Not the current stop. This comment is saved for the page you are on.") : h("p", {}, stop.look),
      !onPage && note ? h("p", { class: "tour-note", "data-testid": "tour-note", role: "status" }, note) : null),
    h("div", { class: "tour-marks", role: "group", "aria-label": "Mark" }, MARKS.map(([m, l], n) =>
      h("button", { type: "button", class: `btn sm mark-${m}`, "data-mark": m, title: `Key ${n + 1}`, "aria-pressed": String(entry?.mark === m), onclick: () => mark(m) }, l))),
    text,
    h("div", { class: "tour-where dim" }, `Saved with: ${whereAmI()}`),
    h("div", { class: "tour-nav" },
      onPage || pinned ? btn("Back to the tour", () => go(state.current), { small: true }) : [btn("Back", () => move(-1), { small: true, disabled: i === 0 }), btn("Next", () => move(1), { small: true, kind: "primary", disabled: i === TOUR.length - 1 })],
      h("span", { class: "grow" }),
      onPage ? null : btn("Note this view", () => { pinned = true; key = pageKey(); paint(); panel?.querySelector<HTMLTextAreaElement>(".tour-text")?.focus(); }, { small: true, kind: "ghost", title: "A separate note for exactly what is on screen now" }),
      btn("Copy report", () => copy(tourReport(), "Report copied"), { small: true, icon: "copy" })),
    h("p", { class: "tour-keys dim" }, "← → move · 1-4 mark · c comment · Esc leaves the box or closes a dialog · ⌘/Ctrl+Enter next"));
  paintJump();
  if (had) panel.querySelector<HTMLTextAreaElement>(".tour-text")!.focus();
}

function onKey(e: KeyboardEvent) {
  const t = e.target as HTMLElement;
  const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable;
  if (e.key === "Escape") {
    if (typing && panel?.contains(t)) { e.preventDefault(); panel.focus(); return; }
    // Dialogs are non-modal during the tour, so Escape has to be done here.
    const d = topDialog();
    if (d) { e.preventDefault(); d.close(); }
    return;
  }
  if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && panel?.contains(t)) { e.preventDefault(); move(1); return; }
  if (typing || e.metaKey || e.ctrlKey || e.altKey || t.getAttribute("role") === "tab" || collapsed) return;
  if (e.key === "ArrowRight") move(1);
  else if (e.key === "ArrowLeft") move(-1);
  else if (/^[1-4]$/.test(e.key)) mark(MARKS[Number(e.key) - 1][0]);
  else if (e.key === "c") panel?.querySelector<HTMLTextAreaElement>(".tour-text")?.focus();
  else return;
  e.preventDefault();
}

function mount() {
  if (panel) return;
  // A modal dialog makes everything outside it inert, the panel included; open them non-modal meanwhile.
  HTMLDialogElement.prototype.showModal = function () { this.show(); };
  // Ones already open are re-opened that way. Re-inserting leaves the top layer without a `close` event.
  for (const d of document.querySelectorAll<HTMLDialogElement>("dialog[open]")) { d.remove(); d.removeAttribute("open"); document.body.append(d); d.show(); }
  panel = h("aside", { class: "tour", "aria-label": "Guided tour", tabindex: "-1" });
  document.body.append(panel);
  document.addEventListener("keydown", onKey);
  observer = new MutationObserver((list) => { if (list.some((m) => !panel?.contains(m.target))) retarget(); });
  observer.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ["open", "aria-selected"] });
  dock();
}

function closeTour() {
  flush(); seq++; busy = false; guard.on = false;
  closeDialogs();
  void toolWindow(null);
  observer?.disconnect();
  document.removeEventListener("keydown", onKey);
  panel?.remove(); panel = null; collapsed = false;
  HTMLDialogElement.prototype.showModal = nativeShowModal;
  dock();
}

export async function startTour() { await load(); mount(); await go(state.current); }

/** Comment on whatever is on screen, without being driven anywhere. */
export async function commentHere() {
  await load();
  const where = pageKey();
  mount();
  pinned = true; key = where; collapsed = false; paint();
  panel!.querySelector<HTMLTextAreaElement>(".tour-text")?.focus();
}

export function initTour(all: Screen[]) {
  screens = all;
  document.addEventListener("keydown", (e) => { if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "m") { e.preventDefault(); void commentHere(); } });
  window.addEventListener("pagehide", flush);
  if (!isMock()) return;
  (window as any).__paddock = { screens: all.map((x) => x.id), stops: TOUR.map((x) => ({ id: x.id, route: x.route, needs: x.needs, tool: x.tool })) };
}

registerCommands((): Cmd[] => [
  { id: "tour-start", label: "Start the guided tour", group: "Feedback", icon: "play", keywords: "walkthrough review test every screen resume", run: startTour },
  { id: "tour-comment", label: "Comment on this page", group: "Feedback", icon: "pen", keywords: "feedback note bug missing", run: commentHere },
  { id: "tour-copy", label: "Copy feedback report", group: "Feedback", icon: "copy", keywords: "tour markdown walkthrough", run: async () => { await load(); await copy(tourReport(), "Report copied"); } },
]);
