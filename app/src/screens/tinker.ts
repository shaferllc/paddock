import "../lib/tinker/tinker.css";
import { h, btn, select, input, field, toggle, toast, dialog, confirmDialog, promptDialog, empty, pill, copy } from "../lib/dom";
import { app } from "../lib/ctx";
import { registerCommands, type Cmd } from "../lib/palette";
import type { Screen } from "../lib/types";
import { createEditor, THEME_NAMES, type Editor, type Inline } from "../lib/tinker/editor";
import { OutputPane } from "../lib/tinker/panels";
import { summarize, toPlain } from "../lib/tinker/values";
import { aiSettings, createAiPanel } from "../lib/tinker/ai";
import { loadSettings, loadTabs, newTab, saveSettings, saveTabs, STARTER } from "../lib/tinker/store";
import * as be from "../lib/tinker/backend";
import type { Conn, Ev, Languages, Run, Settings, Tab } from "../lib/tinker/types";

const isMac = /Mac|iPhone/.test(navigator.platform);
const MAGIC = /(?:\/\/|#)\s*(?:\?|(?:dump|time|queries|memory)\b)/;

/** The live screen, so palette commands can drive it. Null when another screen is showing. */
interface Ctl { run(sel?: boolean): void; cancel(): void; newTab(): void; closeTab(): void; snippets(): void; saveSnippet(): void; history(): void; settings(): void; ai(): void; setConn(id: string): void; setSite(n: string): void; conns: Conn[]; sites: be.SiteLite[] }
let ctl: Ctl | null = null;

async function tinkerScreen(): Promise<Node> {
  const settings = loadSettings();
  const st = loadTabs();
  let tabs = st.tabs, active = st.active;
  const runs = new Map<string, Run>();
  let sites: be.SiteLite[] = [], conns: Conn[] = [];
  let runCtl: AbortController | null = null, runningTab = "", ghostCtl: AbortController | null = null;
  let switching = false, autoTimer = 0, saveTimer = 0, renderRaf = 0;
  const cur = () => tabs.find((t) => t.id === active)!;
  const persist = () => saveTabs(tabs, active);
  const persistSoon = () => { clearTimeout(saveTimer); saveTimer = window.setTimeout(persist, 250); };
  const remote = (t = cur()) => !!t.conn;
  const siteOf = (t = cur()) => sites.find((s) => s.name === t.site);
  const catalogues = new Map<string, Languages>();
  let allowWrite = false; // never persisted: writes are opted into per visit
  let writeConn = ""; // where "Allow writes" was switched on
  /** What this tab runs: its own choice, else the site's (PHP on a connection). */
  const langOf = (t = cur()) => t.lang || (t.conn ? "php" : catalogues.get(t.site)?.detected || "php");
  /** Which languages a connection can run (docs/tinker-protocol.md §12). */
  const REMOTE_LANGS = ["php", "python", "javascript", "typescript", "ruby", "lua", "perl", "bash", "sql"];
  const runsOn = (conn: string, lang: string) => !conn || lang === "php" || (REMOTE_LANGS.includes(lang) && !["vapor", "cloud"].includes(conns.find((c) => c.id === conn)?.kind ?? ""));

  [sites, conns] = await Promise.all([be.listSites(), be.connections()]);

  /* ---- output + editor ------------------------------------------------------------ */
  const pane = new OutputPane({ goto: (n) => editor.gotoLine(n), isRunning: () => !!runCtl, runNow: () => run() });
  const edHost = h("div", { class: "tk-editor", "data-testid": "tinker-editor" });
  const editor: Editor = createEditor(edHost, cur().code, settings, {
    onChange: (doc) => {
      if (switching) return;
      cur().code = doc; persistSoon();
      clearTimeout(autoTimer);
      if (settings.autoEval && autoAllowed() && doc.trim()) {
        // Pin to this tab and re-check the gate when the timer fires: the tab or its connection may change meanwhile.
        const tabId = active;
        autoTimer = window.setTimeout(() => { if (active === tabId && settings.autoEval && autoAllowed()) run(); }, settings.autoEvalMs);
      }
    },
    complete: async (code, cursor) => (remote() || code.length > 20000 ? [] : be.complete(cur().site, cur().conn, code, cursor, langOf())),
    onIdleForGhost: (doc, pos) => ghost(doc, pos),
  });

  if (import.meta.env.DEV) (window as any).__tkEditor = editor; // handle for the Playwright tests (dev server only)
  function renderRun() {
    cancelAnimationFrame(renderRaf);
    renderRaf = requestAnimationFrame(() => {
      const r = runs.get(active) ?? null;
      pane.update(r);
      refreshBar();
      editor.setInline(r ? inlineFor(r) : []);
    });
  }
  function inlineFor(r: Run): Inline[] {
    const lines = editor.getDoc().split("\n");
    const out: Inline[] = [];
    for (const e of r.events) {
      if ((e.t !== "result" && e.t !== "dump" && e.t !== "stdout") || e.line == null) continue;
      const ln = e.line + r.lineOffset;
      if (!MAGIC.test(lines[ln - 1] ?? "")) continue;
      out.push({ line: ln, text: e.t === "stdout" ? e.text.trim().slice(0, 120) : summarize(e.value, 120) });
    }
    return out;
  }
  const outputText = (): string => {
    const r = runs.get(active);
    if (!r) return "";
    return r.events.map((e) => e.t === "stdout" ? e.text : e.t === "result" || e.t === "dump" ? JSON.stringify(toPlain(e.value)) : e.t === "error" ? `Error: ${e.class ?? ""} ${e.message}` : e.t === "query" ? `SQL: ${e.sql}` : "").filter(Boolean).join("\n");
  };

  /* ---- running --------------------------------------------------------------------------- */
  async function run(selectionOnly = false, override?: string) {
    const tab = cur();
    clearTimeout(autoTimer);
    runCtl?.abort();
    const sel = selectionOnly ? editor.getSelection() : null;
    if (selectionOnly && !sel && override == null) { toast("Select some code to run just that part.", "info"); return; }
    const code = override ?? sel?.text ?? editor.getDoc();
    if (!code.trim()) { toast("Write some code first.", "info"); return; }
    const r: Run = { status: "running", events: [], startedAt: Date.now(), lineOffset: override != null ? 0 : sel ? sel.fromLine - 1 : 0, code };
    runs.set(tab.id, r);
    const my = new AbortController();
    runCtl = my; runningTab = tab.id;
    renderRun();
    let code_ = -1;
    try {
      const lang = tab.lang;
      code_ = await be.runCode({ site: tab.site, conn: tab.conn, code, settings, lang, write: allowWrite && langOf(tab) === "sql", signal: my.signal }, (e: Ev) => {
        r.events.push(e);
        if (e.t === "start" && settings.notifyNoDriver && (e.language ?? "php") === "php" && (e.driver === "plain" || e.driver === "none")) toast("No framework driver was detected for this project, so only plain PHP is available.", "info");
        if (e.t === "error") r.status = "error";
        if (e.t === "end" && r.status === "running") r.status = e.ok === false ? "error" : "ok";
        if (active === tab.id) renderRun();
      }, (text) => { r.failure = text; });
    } catch (e) { r.failure = (e as Error).message; }
    if (my.signal.aborted) r.status = "cancelled";
    else if (r.status === "running") r.status = r.failure || code_ !== 0 ? "error" : "ok";
    if (runCtl === my) { runCtl = null; runningTab = ""; }
    if (active === tab.id) renderRun();
  }
  const cancel = () => { runCtl?.abort(); };

  /* ---- ghost suggestion (opt-in) ----------------------------------------------------------- */
  async function ghost(doc: string, pos: number) {
    if (!settings.inlineAi || !settings.aiModel.trim() || !doc.trim() || runCtl) return;
    ghostCtl?.abort();
    const my = new AbortController(); ghostCtl = my;
    let text = "";
    const before = doc.slice(0, pos).slice(-2000);
    const err = await be.chat(settings, { messages: [{ role: "user", content: `Continue this ${langOf()} scratchpad code. Reply with ONLY the text to insert at the cursor: no fences, no explanation, at most one statement.\n\n${before}` }], context: { site: cur().site || undefined } }, (d) => { text += d; }, my.signal);
    if (!err && !my.signal.aborted && text.trim()) editor.setGhost(text.replace(/^```\w*\n?|```$/g, "").slice(0, 300));
  }

  /* ---- tabs --------------------------------------------------------------------------------- */
  const tabStrip = h("div", { class: "tk-tabs", role: "tablist", "aria-label": "Scratch tabs" });
  function paintTabs() {
    tabStrip.replaceChildren(...tabs.map((t, i) => h("div", { class: "tk-tab", "data-active": String(t.id === active) },
      h("button", { type: "button", role: "tab", class: "tk-tabbtn", id: `tk-tab-${t.id}`, "aria-selected": String(t.id === active), tabindex: t.id === active ? "0" : "-1", title: `${t.title} (${isMac ? "⌘" : "Ctrl+"}${i + 1}). Double-click to rename.`,
        onclick: () => switchTo(t.id), ondblclick: async () => { const n = await promptDialog({ title: "Rename tab", label: "Name", value: t.title, confirm: "Rename" }); if (n) { t.title = n; persist(); paintTabs(); } } },
        runningTab === t.id ? h("i", { class: "tk-run-dot", "aria-label": "running" }) : null, t.title),
      tabs.length > 1 ? btn(null, () => closeTab(t.id), { icon: "x", aria: `Close ${t.title}`, small: true, kind: "ghost" }) : null)),
      btn(null, () => addTab(), { icon: "plus", aria: "New tab", title: `New tab (${isMac ? "⌘" : "Ctrl+"}T)`, small: true, kind: "ghost" }));
    tabStrip.onkeydown = (e) => {
      if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
      const i = tabs.findIndex((t) => t.id === active);
      switchTo(tabs[(i + (e.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length].id);
      (tabStrip.querySelector('[aria-selected="true"]') as HTMLElement)?.focus();
    };
  }
  function switchTo(id: string) {
    if (id === active || !tabs.some((t) => t.id === id)) return;
    clearTimeout(autoTimer);
    cur().code = editor.getDoc();
    active = id; persist();
    switching = true; editor.setDoc(cur().code); switching = false;
    paintTabs(); refreshBar(); renderRun(); ai.refresh(); loadLanguages();
  }
  function addTab() {
    const t = newTab(tabs.length + 1, cur().site, cur().conn);
    t.lang = cur().lang;
    tabs.push(t); switchTo(t.id); editor.focus();
  }
  function closeTab(id = active) {
    if (tabs.length <= 1) return;
    const i = tabs.findIndex((t) => t.id === id);
    const was = id === active;
    clearTimeout(autoTimer);
    if (runningTab === id) cancel();
    tabs.splice(i, 1); runs.delete(id);
    if (was) { active = tabs[Math.min(i, tabs.length - 1)].id; switching = true; editor.setDoc(cur().code); switching = false; ai.refresh(); }
    persist(); paintTabs(); refreshBar(); renderRun();
  }

  /* ---- toolbar ------------------------------------------------------------------------------ */
  const siteSel = h("select", { class: "select sm", "aria-label": "Site" }) as HTMLSelectElement;
  const connSel = h("select", { class: "select sm", "aria-label": "Connection" }) as HTMLSelectElement;
  siteSel.append(h("option", { value: "" }, "No project"), ...sites.map((s) => h("option", { value: s.name }, s.name)));
  connSel.append(h("option", { value: "" }, "This Mac"), ...conns.map((c) => h("option", { value: c.id }, `${c.label ?? c.id} (${c.kind})`)));
  const langSel = h("select", { class: "select sm", "aria-label": "Language" }) as HTMLSelectElement;
  const trustNote = h("span", { class: "tk-meta", "data-testid": "tinker-untrusted" }, "Not trusted: runs outside the project");
  const writeToggle = toggle(false, "Allow SQL writes", (v) => { allowWrite = v; clearTimeout(autoTimer); });
  const writeLabel = h("label", { class: "tk-auto" }, writeToggle, h("span", {}, "Allow writes"));
  const autoAllowed = () => !remote() && langOf() !== "bash" && !(langOf() === "sql" && allowWrite);
  /** Show the starter for the tab's language, but never over code the user wrote. */
  function applyStarter() {
    const c = catalogues.get(cur().site), doc = editor.getDoc();
    const starters = [STARTER, ...(c?.languages.map((l) => l.starter) ?? [])];
    if (!c || (doc.trim() && !starters.includes(doc))) return;
    const id = langOf();
    const next = id === "php" ? STARTER : c.languages.find((l) => l.id === id)?.starter;
    if (next && next !== doc) setCode(next);
  }
  async function loadLanguages() {
    const site = cur().site;
    if (!catalogues.has(site)) {
      const c = await be.languages(site);
      if (c) catalogues.set(site, c);
    }
    if (cur().site === site) refreshBar();
  }
  langSel.onchange = () => { clearTimeout(autoTimer); cur().lang = langSel.value; persist(); refreshBar(); applyStarter(); ai.refresh(); };
  siteSel.onchange = () => { cur().site = siteSel.value; persist(); ai.refresh(); loadLanguages(); };
  connSel.onchange = () => { clearTimeout(autoTimer); cur().conn = connSel.value; persist(); refreshBar(); };
  const runBtn = btn("Run", () => run(), { kind: "primary", icon: "play", small: true, title: `Run (${isMac ? "⌘" : "Ctrl+"}Enter)` });
  const stopBtn = btn("Cancel", () => cancel(), { icon: "stop", small: true, title: "Cancel (Esc)" });
  const auto = toggle(settings.autoEval, "Auto-run as you type", (v) => { settings.autoEval = v; saveSettings(settings); });
  const autoLabel = h("label", { class: "tk-auto" }, auto, h("span", {}, "Auto-run"));
  const aiBtn = btn("Assistant", () => toggleAi(), { icon: "sparkle", small: true, kind: "ghost", title: `AI assistant (${isMac ? "⌘" : "Ctrl+"}Shift+L)` });
  function refreshBar() {
    const t = cur();
    siteSel.value = t.site;
    const c = catalogues.get(t.site);
    langSel.replaceChildren(
      h("option", { value: "" }, `Auto (${(!t.conn && c?.languages.find((l) => l.id === c.detected)?.label) || "PHP"})`),
      // "Installed" describes this machine, so it says nothing about a connection.
      ...(c?.languages ?? []).map((l) => h("option", { value: l.id, disabled: !runsOn(t.conn, l.id) }, l.available || t.conn ? l.label : `${l.label} (not installed)`)));
    langSel.value = t.lang ?? "";
    langSel.title = t.conn ? "The language this tab runs on the connection. Compiled languages run on this machine only." : "The language this tab runs.";
    // Write permission never follows you to another target.
    if (t.conn !== writeConn) { writeConn = t.conn; allowWrite = false; writeToggle.setAttribute("aria-checked", "false"); }
    const lang = langOf(t);
    editor.setLanguage(lang);
    writeLabel.hidden = lang !== "sql";
    trustNote.hidden = !!t.conn || !c || c.trusted || !t.site || lang === "php" || lang === "sql";
    trustNote.title = `Run \`paddock tinker trust ${t.site}\` to boot the app and import its code.`;
    connSel.value = conns.some((c) => c.id === t.conn) ? t.conn : "";
    const r = remote(t);
    auto.disabled = r;
    auto.title = r ? "Auto-run is off for remote connections: every keystroke pause would execute code on a server you didn't ask to change." : "Re-run automatically a moment after you stop typing (local only).";
    autoLabel.title = auto.title;
    if (r) auto.setAttribute("aria-checked", "false"); else auto.setAttribute("aria-checked", String(settings.autoEval));
    const running = !!runCtl;
    runBtn.hidden = running; stopBtn.hidden = !running;
    workspace.dataset.running = String(running);
    paintTabs();
  }

  /* ---- snippets / history / settings dialogs -------------------------------------------------- */
  async function snippetsDialog() {
    const body = h("div", { class: "tk-dlgbody" });
    const dlg = dialog({ title: "Snippets", sub: "Saved scratch code you can reuse.", side: true, body });
    const paint = async () => {
      let list: Awaited<ReturnType<typeof be.snippets>> = [];
      try { list = await be.snippets(); } catch (e) { toast((e as Error).message, "bad"); }
      const file = h("input", { type: "file", accept: "application/json,.json", hidden: true, "aria-label": "Import snippets file", onchange: async (e: Event) => {
        const f = (e.target as HTMLInputElement).files?.[0]; if (!f) return;
        try { await be.importSnippets(await f.text()); toast("Snippets imported"); paint(); } catch (er) { toast((er as Error).message, "bad"); }
      } }) as HTMLInputElement;
      body.replaceChildren(
        h("div", { class: "tk-row-actions" },
          btn("Save current code", async () => { dlg.close(); saveSnippetFlow(); }, { small: true, kind: "primary", icon: "plus" }),
          btn("Import", () => file.click(), { small: true, icon: "download" }), file,
          btn("Export", async () => { try { const text = await be.exportSnippets(); const a = h("a", { href: URL.createObjectURL(new Blob([text], { type: "application/json" })), download: "paddock-snippets.json" }); document.body.append(a); a.click(); a.remove(); copy(text, "Snippets copied"); } catch (e) { toast((e as Error).message, "bad"); } }, { small: true, icon: "upload" })),
        list.length ? h("ul", { class: "tk-list", "aria-label": "Snippets" }, ...list.map((s) => h("li", { class: "tk-listitem", "data-snippet": s.name },
          h("div", { class: "tk-listmain" }, h("b", {}, s.name), h("code", { class: "tk-meta tk-oneline" }, s.code.split("\n")[0])),
          h("div", { class: "tk-row-actions" },
            btn("Load", () => { useHistory(s); dlg.close(); }, { small: true, kind: "soft" }),
            btn("Rename", async () => { const n = await promptDialog({ title: "Rename snippet", label: "Name", value: s.name, confirm: "Rename" }); if (n && n !== s.name) { try { await be.saveSnippet({ ...s, name: n }); await be.deleteSnippet(s.name); } catch (e) { toast((e as Error).message, "bad"); } paint(); } }, { small: true, kind: "ghost" }),
            btn(null, async () => { if (await confirmDialog({ title: "Delete snippet", message: `Delete "${s.name}"?`, confirm: "Delete", danger: true })) { await be.deleteSnippet(s.name); paint(); } }, { icon: "trash", aria: `Delete ${s.name}`, small: true, kind: "ghost" })))))
          : empty("file", "No snippets yet", "Save code you reuse and it will show up here."));
    };
    paint();
  }
  async function saveSnippetFlow() {
    const name = await promptDialog({ title: "Save as snippet", label: "Name", value: cur().title, confirm: "Save" });
    if (!name) return;
    try { await be.saveSnippet({ name, code: editor.getDoc(), language: langOf(), site: cur().site || null }); toast("Snippet saved"); } catch (e) { toast((e as Error).message, "bad"); }
  }
  function setCode(code: string) { cur().code = code; switching = true; editor.setDoc(code); switching = false; persist(); editor.focus(); }

  /** Load saved code (history or snippet) with the language it was written in. */
  function useHistory(e: { code: string; language?: string | null }) { cur().lang = e.language ?? "php"; setCode(e.code); refreshBar(); }
  async function historyDialog() {
    const body = h("div", { class: "tk-dlgbody" });
    dialog({ title: "History", sub: "Recent runs, newest first.", side: true, body });
    const paint = async () => {
      let list: Awaited<ReturnType<typeof be.history>> = [];
      try { list = await be.history("", 50); } catch (e) { toast((e as Error).message, "bad"); }
      body.replaceChildren(
        ...(list.length ? [h("div", { class: "tk-row-actions" }, btn("Clear history", async () => { if (await confirmDialog({ title: "Clear history", message: "Remove every saved run?", confirm: "Clear", danger: true })) { await be.clearHistory(); paint(); } }, { small: true, kind: "ghost", icon: "trash" }))] : []),
        list.length ? h("ul", { class: "tk-list", "aria-label": "History" }, ...list.map((e) => h("li", { class: "tk-listitem", "data-history": "1" },
          h("div", { class: "tk-listmain" }, h("div", { class: "tk-meta" }, [e.site, e.language, e.ts ? new Date(e.ts).toLocaleString() : "", e.ms != null ? `${e.ms} ms` : "", e.source].filter(Boolean).join(" · "), " ", e.ok === false ? pill("failed", "bad") : e.ok ? pill("ok", "ok") : null),
            h("code", { class: "tk-oneline" }, e.code.split("\n").find((l) => l.trim()) ?? "")),
          h("div", { class: "tk-row-actions" },
            btn("Load", () => { useHistory(e); body.closest("dialog")?.close(); }, { small: true, kind: "soft" }),
            btn("New tab", () => { addTab(); useHistory(e); body.closest("dialog")?.close(); }, { small: true, kind: "ghost" })))))
          : empty("pulse", "No runs yet", "Code you run is remembered here."));
    };
    paint();
  }

  function settingsDialog() {
    const apply = () => { saveSettings(settings); editor.applySettings(settings); workspace.dataset.layout = settings.layout; refreshBar(); ai.paintSummary(); };
    const num = (label: string, key: "fontSize" | "autoEvalMs" | "maxDepth" | "maxItems" | "timeoutMs", min: number, max: number, hint?: string) =>
      field(label, input({ aria: label, type: "number", value: String(settings[key]), width: "100%", oninput: (v) => { const n = Number(v); if (Number.isFinite(n) && n >= min && n <= max) { settings[key] = n; apply(); } } }), hint);
    const sw = (label: string, key: "autoEval" | "traceQueries" | "notifyNoDriver", hint?: string) => h("div", { class: "tk-swrow" }, h("div", {}, h("div", {}, label), hint ? h("div", { class: "tk-meta" }, hint) : null), toggle(settings[key], label, (v) => { settings[key] = v; apply(); }));
    const body = h("div", { class: "tk-settings" },
      h("h3", {}, "Editor"),
      field("Theme", select({ aria: "Editor theme", options: THEME_NAMES.map(([value, label]) => ({ value, label })), value: settings.editorTheme, onchange: (v) => { settings.editorTheme = v as Settings["editorTheme"]; apply(); } })),
      field("Font", select({ aria: "Editor font", options: [{ value: "mono", label: "Geist Mono" }, { value: "menlo", label: "Menlo / Consolas" }, { value: "system", label: "System monospace" }], value: settings.fontFamily, onchange: (v) => { settings.fontFamily = v as Settings["fontFamily"]; apply(); } })),
      num("Font size", "fontSize", 9, 28),
      field("Layout", select({ aria: "Layout", options: [{ value: "vertical", label: "Editor above output" }, { value: "horizontal", label: "Editor beside output" }], value: settings.layout, onchange: (v) => { settings.layout = v as Settings["layout"]; apply(); } })),
      h("h3", {}, "Running"),
      sw("Auto-run as you type", "autoEval", "Local runs only; remote connections never auto-run."),
      num("Auto-run delay (ms)", "autoEvalMs", 200, 10000),
      sw("Trace queries", "traceQueries"),
      num("Max depth", "maxDepth", 1, 20, "How deep arrays and objects are expanded."),
      num("Max items", "maxItems", 10, 5000, "Items shown per array or collection."),
      num("Timeout (ms)", "timeoutMs", 1000, 600000),
      field("PHP driver", input({ aria: "PHP driver override", value: settings.driver, placeholder: "auto", width: "100%", mono: true, oninput: (v) => { settings.driver = v.trim() || "auto"; apply(); } }), "auto, or a driver id such as laravel, wordpress, symfony, composer, plain."),
      sw("Tell me when no driver is found", "notifyNoDriver"),
      h("h3", {}, "Assistant"),
      aiSettings(settings, apply));
    dialog({ title: "Tinker settings", side: true, body });
  }

  /* ---- AI panel --------------------------------------------------------------------------------- */
  const ai = createAiPanel({
    tab: cur, settings: () => settings, code: () => editor.getDoc(), selection: () => editor.getSelection()?.text ?? "", lastOutput: outputText,
    siteRoot: async () => siteOf()?.path ?? null, insert: (c) => editor.insertAtCursor(c), replace: (c) => editor.replaceSelection(c), runCode: (c) => run(false, c), openSettings: settingsDialog, persist,
  });
  ai.el.hidden = true;
  function toggleAi() { ai.el.hidden = !ai.el.hidden; aiBtn.setAttribute("aria-pressed", String(!ai.el.hidden)); workspace.dataset.ai = String(!ai.el.hidden); if (!ai.el.hidden) ai.focus(); else editor.focus(); }

  /* ---- assemble --------------------------------------------------------------------------------- */
  const workspace = h("div", { class: "tk-work", "data-layout": settings.layout, "data-ai": "false", "data-running": "false" },
    h("div", { class: "tk-split" }, h("div", { class: "tk-edpane" }, edHost), pane.el), ai.el);
  const root = h("div", { class: "tk", "data-testid": "tinker" },
    tabStrip,
    h("div", { class: "tk-toolbar", role: "toolbar", "aria-label": "Tinker controls" }, siteSel, langSel, connSel, runBtn, stopBtn, autoLabel, writeLabel, trustNote, h("span", { class: "grow" }),
      btn("Snippets", snippetsDialog, { small: true, kind: "ghost", icon: "file" }), btn("History", historyDialog, { small: true, kind: "ghost", icon: "pulse" }), aiBtn,
      btn(null, settingsDialog, { small: true, kind: "ghost", icon: "sliders", aria: "Tinker settings" })),
    workspace);

  /* ---- shortcuts (capture phase, so they win over the sidebar's Cmd+1..9) --------------------------- */
  const onKey = (e: KeyboardEvent) => {
    if (document.querySelector("dialog[open]")) return;
    const mod = e.metaKey || e.ctrlKey;
    const k = e.key.toLowerCase();
    const take = () => { e.preventDefault(); e.stopPropagation(); };
    if (mod && k === "enter") { take(); run(e.shiftKey); }
    else if (mod && k === "r" && !e.shiftKey) { take(); run(); }
    else if ((mod && k === ".") || (k === "escape" && runCtl)) { take(); cancel(); }
    else if (mod && k === "t" && !e.shiftKey) { take(); addTab(); }
    else if (mod && k === "w" && !e.shiftKey) { take(); closeTab(); }
    else if (mod && k === "l" && e.shiftKey) { take(); toggleAi(); }
    else if (mod && /^[1-9]$/.test(k) && !e.shiftKey && !e.altKey) { take(); const t = tabs[Number(k) - 1]; if (t) switchTo(t.id); }
  };
  document.addEventListener("keydown", onKey, true);
  ctl = {
    run: (sel) => run(!!sel), cancel, newTab: addTab, closeTab: () => closeTab(), snippets: snippetsDialog, saveSnippet: saveSnippetFlow, history: historyDialog, settings: settingsDialog, ai: toggleAi,
    setConn: (id) => { clearTimeout(autoTimer); cur().conn = id; persist(); refreshBar(); }, setSite: (n) => { cur().site = n; persist(); refreshBar(); loadLanguages(); }, conns, sites,
  };
  app.onLeave(() => { document.removeEventListener("keydown", onKey, true); runCtl?.abort(); ghostCtl?.abort(); clearTimeout(autoTimer); cur().code = editor.getDoc(); persist(); ctl = null; });
  paintTabs(); refreshBar(); renderRun();
  queueMicrotask(() => editor.focus());
  loadLanguages();
  return root;
}

/* ---- command palette ------------------------------------------------------------------------------ */
/** Run `fn` against the live Tinker screen, opening it first when needed. */
const via = (fn: (c: Ctl) => void) => () => {
  if (ctl) return fn(ctl);
  app.go("tinker");
  let n = 0;
  const t = window.setInterval(() => { if (ctl) { clearInterval(t); fn(ctl); } else if (++n > 40) clearInterval(t); }, 100);
};
registerCommands((): Cmd[] => {
  const mod = isMac ? "⌘" : "Ctrl+";
  const cmds: Cmd[] = [
    { id: "tk-run", label: "Tinker: Run code", group: "Tinker", icon: "play", hint: `${mod}Enter`, keywords: "scratchpad execute php python javascript ruby sql", run: via((c) => c.run()) },
    { id: "tk-run-sel", label: "Tinker: Run selection", group: "Tinker", icon: "play", hint: `${mod}⇧Enter`, run: via((c) => c.run(true)) },
    { id: "tk-cancel", label: "Tinker: Cancel run", group: "Tinker", icon: "stop", hint: "Esc", run: via((c) => c.cancel()) },
    { id: "tk-new", label: "Tinker: New tab", group: "Tinker", icon: "plus", hint: `${mod}T`, run: via((c) => c.newTab()) },
    { id: "tk-close", label: "Tinker: Close tab", group: "Tinker", icon: "x", hint: `${mod}W`, run: via((c) => c.closeTab()) },
    { id: "tk-snip", label: "Tinker: Open snippet", group: "Tinker", icon: "file", keywords: "load saved", run: via((c) => c.snippets()) },
    { id: "tk-snip-save", label: "Tinker: Save as snippet", group: "Tinker", icon: "download", run: via((c) => c.saveSnippet()) },
    { id: "tk-hist", label: "Tinker: History", group: "Tinker", icon: "pulse", run: via((c) => c.history()) },
    { id: "tk-ai", label: "Tinker: Toggle AI assistant", group: "Tinker", icon: "sparkle", hint: `${mod}⇧L`, keywords: "chat claude openai", run: via((c) => c.ai()) },
    { id: "tk-set", label: "Tinker: Settings", group: "Tinker", icon: "sliders", keywords: "theme font editor", run: via((c) => c.settings()) },
    { id: "tk-conn-local", label: "Tinker: Run on this Mac", group: "Tinker", icon: "globe", keywords: "connection switch local", run: via((c) => c.setConn("")) },
  ];
  if (ctl) {
    for (const c of ctl.conns) cmds.push({ id: `tk-conn-${c.id}`, label: `Tinker: Use connection ${c.label ?? c.id}`, group: "Tinker", icon: "link", hint: c.kind, keywords: "switch connection ssh docker sail", run: via((x) => x.setConn(c.id)) });
    for (const s of ctl.sites.slice(0, 30)) cmds.push({ id: `tk-site-${s.name}`, label: `Tinker: Use site ${s.name}`, group: "Tinker", icon: "globe", keywords: "switch site project", run: via((x) => x.setSite(s.name)) });
  }
  return cmds;
});

export const tinkerScreens: Screen[] = [
  { id: "tinker", title: "Tinker", home: "tinker", icon: "php", keywords: "scratchpad repl eval laravel tinkerwell run code php python javascript typescript ruby go rust java swift sql", render: tinkerScreen },
];
