/* The AI assistant: a right-hand chat panel plus its settings section.
 * API keys never enter this page: they are sent once on stdin to `paddock tinker ai key set` and forgotten.
 * Chat requests go to `paddock tinker ai chat`, which holds the key and streams NDJSON back. */
import { h, btn, select, input, field, toast, dialog, empty } from "../dom";
import type { ChatMsg, Settings, Tab } from "./types";
import * as be from "./backend";

export interface AiHost {
  tab: () => Tab;
  settings: () => Settings;
  code: () => string;
  selection: () => string;
  lastOutput: () => string;
  siteRoot: () => Promise<string | null>;
  insert: (code: string) => void;
  replace: (code: string) => void;
  runCode: (code: string) => void;
  openSettings: () => void;
  persist: () => void;
}

const PLACEHOLDER: Record<Settings["aiProvider"], string> = { anthropic: "e.g. claude-sonnet-4-5", openai: "e.g. gpt-4o", mistral: "e.g. mistral-large-latest", custom: "e.g. llama3.1" };
export const PROVIDERS: [Settings["aiProvider"], string][] = [["anthropic", "Anthropic"], ["openai", "OpenAI"], ["mistral", "Mistral"], ["custom", "Custom (OpenAI-compatible)"]];
const MAX_FILES = 5;

/** Split a model reply into text and fenced code blocks. Pure; exported for tests. */
export function splitBlocks(text: string): ({ type: "text"; text: string } | { type: "code"; lang: string; code: string })[] {
  const out: ({ type: "text"; text: string } | { type: "code"; lang: string; code: string })[] = [];
  const re = /```([\w+-]*)[^\S\n]*\n([\s\S]*?)(?:```|$)/g;
  let last = 0, m: RegExpExecArray | null;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push({ type: "text", text: text.slice(last, m.index) });
    out.push({ type: "code", lang: m[1], code: m[2].replace(/\n$/, "") });
    last = re.lastIndex;
    if (m[0].length === 0) re.lastIndex++;
  }
  if (last < text.length) out.push({ type: "text", text: text.slice(last) });
  return out;
}
const stripOpenTag = (c: string) => c.replace(/^\s*<\?php\s*\n?/, "");

export function createAiPanel(host: AiHost) {
  let useCode = false, useOutput = false;
  let files: { path: string; content: string; truncated?: boolean }[] = [];
  let ctl: AbortController | null = null;
  const log = h("div", { class: "tk-chatlog", role: "log", "aria-live": "polite", "aria-label": "Conversation" });
  const chips = h("div", { class: "tk-chips" });
  const picker = h("div", { class: "tk-filepick", role: "listbox", "aria-label": "Project files", hidden: true });
  const ta = h("textarea", { class: "input tk-compose", rows: "3", placeholder: "Ask about your code. Type @ to attach a project file.", "aria-label": "Message the assistant" }) as HTMLTextAreaElement;
  const sendBtn = btn("Send", () => send(), { kind: "primary", small: true, icon: "sparkle" });
  const stopBtn = btn("Stop", () => ctl?.abort(), { small: true, icon: "stop" });
  stopBtn.hidden = true;
  const summary = h("span", { class: "tk-meta" });

  const codeBlock = (lang: string, code: string) => h("div", { class: "tk-codeblock" },
    h("pre", {}, h("code", {}, code)),
    h("div", { class: "tk-codeacts" },
      btn("Insert into editor", () => host.insert(stripOpenTag(code)), { small: true, kind: "soft" }),
      btn("Replace selection", () => { if (!host.selection()) { toast("Select some code in the editor first.", "info"); return; } host.replace(stripOpenTag(code)); }, { small: true, kind: "ghost" }),
      btn("Run", () => host.runCode(stripOpenTag(code)), { small: true, kind: "ghost", icon: "play" }),
      lang ? h("span", { class: "tk-meta" }, lang) : null));

  const msgEl = (m: ChatMsg) => {
    const el = h("div", { class: `tk-msg ${m.role} ${m.error ? "err" : ""}`, "data-role": m.role });
    if (m.role === "user" || m.error) { el.append(h("div", { class: "tk-msgtext" }, m.content)); return el; }
    for (const b of splitBlocks(m.content)) el.append(b.type === "text" ? h("div", { class: "tk-msgtext" }, b.text.trim()) : codeBlock(b.lang, b.code));
    return el;
  };
  const paintLog = () => {
    const msgs = host.tab().messages;
    log.replaceChildren(...(msgs.length ? msgs.map(msgEl) : [empty("sparkle", "Ask the assistant", "It can explain output, write a query, or fix an error. Nothing is sent until you press Send.")]));
    log.scrollTop = log.scrollHeight;
  };
  const paintSummary = () => {
    const s = host.settings();
    summary.textContent = s.aiModel ? `${s.aiProvider} · ${s.aiModel}` : "No model chosen";
  };
  const paintChips = () => chips.replaceChildren(...files.map((f) => h("span", { class: "tk-chip" }, f.path, f.truncated ? " (truncated)" : "",
    btn(null, () => { files = files.filter((x) => x !== f); paintChips(); }, { icon: "x", aria: `Remove ${f.path}`, small: true, kind: "ghost" }))));

  const request = (text: string): be.ChatReq => {
    const msgs = host.tab().messages.filter((m) => !m.error).map((m) => ({ role: m.role, content: m.content }));
    if (text) msgs.push({ role: "user", content: text });
    const context: be.ChatReq["context"] = { site: host.tab().site || undefined };
    if (useCode) context.code = host.code();
    if (useOutput) context.output = host.lastOutput();
    if (files.length) context.files = files.map((f) => ({ path: f.path, content: f.content }));
    return { messages: msgs, context };
  };

  async function send() {
    const text = ta.value.trim();
    if (!text || ctl) return;
    const s = host.settings();
    if (!s.aiModel.trim()) { toast("Choose a model in the AI settings first.", "info"); host.openSettings(); return; }
    const tab = host.tab();
    const req = request(text);
    tab.messages.push({ role: "user", content: text });
    const reply: ChatMsg = { role: "assistant", content: "" };
    tab.messages.push(reply);
    ta.value = "";
    paintLog();
    ctl = new AbortController();
    sendBtn.hidden = true; stopBtn.hidden = false;
    const live = log.lastElementChild as HTMLElement;
    let raf = 0;
    let cur: HTMLElement = live;
    const redraw = () => { const n = msgEl(reply); cur.replaceWith(n); cur = n; log.scrollTop = log.scrollHeight; };
    try {
      const err = await be.chat(s, req, (d) => { reply.content += d; if (!raf) raf = requestAnimationFrame(() => { raf = 0; redraw(); }); }, ctl.signal);
      if (err) { reply.error = true; reply.content = err; }
      else if (ctl.signal.aborted && !reply.content) reply.content = "(stopped)";
    } catch (e) { reply.error = true; reply.content = (e as Error).message || "The assistant failed."; }
    finally { cancelAnimationFrame(raf); ctl = null; sendBtn.hidden = false; stopBtn.hidden = true; host.persist(); paintLog(); }
  }

  // @file picker
  let pickSeq = 0;
  ta.addEventListener("input", async () => {
    const m = /(?:^|\s)@([\w./-]*)$/.exec(ta.value.slice(0, ta.selectionStart));
    if (!m) { picker.hidden = true; return; }
    const seq = ++pickSeq;
    const root = await host.siteRoot();
    if (!root) { picker.hidden = false; picker.replaceChildren(h("div", { class: "tk-meta tk-pad" }, "Pick a site to attach its files.")); return; }
    const list = (await be.listProjectFiles(root, m[1])).slice(0, 12);
    if (seq !== pickSeq) return;
    picker.hidden = false;
    picker.replaceChildren(...(list.length ? list.map((p) => h("button", { type: "button", role: "option", class: "tk-fileopt", onclick: async () => {
      picker.hidden = true;
      ta.value = ta.value.replace(/(^|\s)@[\w./-]*$/, "$1");
      if (files.length >= MAX_FILES) { toast(`At most ${MAX_FILES} files per message.`, "info"); return; }
      if (files.some((f) => f.path === p)) return;
      const f = await be.readProjectFile(root, p);
      if (!f) { toast("That file can't be shared (secret, binary, or outside the project).", "bad"); return; }
      files.push(f); paintChips(); ta.focus();
    } }, p)) : [h("div", { class: "tk-meta tk-pad" }, "No matching files.")]));
  });
  ta.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); send(); } });

  const preview = btn("What will be sent", async () => {
    const r = await be.previewChat(host.settings(), request(ta.value.trim() || "(your message)"));
    const body = r?.error ? `Couldn't build the request: ${r.error}` : `POST ${r?.url ?? "(unknown)"}\n\n${JSON.stringify(r?.body ?? {}, null, 2)}`;
    dialog({ title: "Exactly what will be sent", sub: "Your API key is added by the paddock CLI and is not shown here.", wide: true, body: h("pre", { class: "tk-preview" }, body) });
  }, { small: true, kind: "ghost", icon: "info" });

  const ctxBar = h("div", { class: "tk-ctx" },
    h("label", { class: "tk-check" }, h("input", { type: "checkbox", "data-ctx": "code", onchange: (e: Event) => { useCode = (e.target as HTMLInputElement).checked; } }), "Current code"),
    h("label", { class: "tk-check" }, h("input", { type: "checkbox", "data-ctx": "output", onchange: (e: Event) => { useOutput = (e.target as HTMLInputElement).checked; } }), "Last output"),
    preview);

  const el = h("aside", { class: "tk-ai", "aria-label": "AI assistant" },
    h("header", { class: "tk-aihead" }, h("b", {}, "Assistant"), summary, h("span", { class: "grow" }),
      btn(null, () => { host.tab().messages = []; host.persist(); paintLog(); }, { icon: "trash", aria: "Clear conversation", kind: "ghost", small: true }),
      btn(null, () => host.openSettings(), { icon: "sliders", aria: "AI settings", kind: "ghost", small: true })),
    log, ctxBar, chips, h("div", { class: "tk-composewrap" }, picker, ta), h("div", { class: "tk-sendrow" }, h("span", { class: "tk-meta" }, "Nothing is sent until you press Send."), sendBtn, stopBtn));
  paintLog(); paintSummary();
  return { el, refresh: () => { files = []; paintChips(); paintLog(); paintSummary(); }, paintSummary, focus: () => ta.focus() };
}

/** The AI block of the settings drawer. */
export function aiSettings(s: Settings, change: () => void): HTMLElement {
  const status = h("span", { class: "tk-meta", role: "status" });
  const keyIn = input({ aria: "API key", type: "password", placeholder: "Paste a key to store it in your keychain", mono: true, width: "100%" });
  keyIn.autocomplete = "off";
  const base = field("Base URL", input({ aria: "Base URL", value: s.aiBaseUrl, placeholder: "http://localhost:11434/v1", mono: true, width: "100%", oninput: (v) => { s.aiBaseUrl = v.trim(); change(); } }), "Any OpenAI-compatible Chat Completions endpoint, such as Ollama.");
  const model = input({ aria: "Model", value: s.aiModel, placeholder: PLACEHOLDER[s.aiProvider], mono: true, width: "100%", oninput: (v) => { s.aiModel = v.trim(); change(); } });
  const refresh = async () => { const st = await be.keyStatus(); status.textContent = st[s.aiProvider] ? "A key is stored for this provider." : s.aiProvider === "custom" ? "No key stored (not needed for local servers)." : "No key stored yet."; };
  const sync = () => { base.hidden = s.aiProvider !== "custom"; model.placeholder = PLACEHOLDER[s.aiProvider]; refresh(); };
  const prov = select({ aria: "Provider", options: PROVIDERS.map(([value, label]) => ({ value, label })), value: s.aiProvider, onchange: (v) => { s.aiProvider = v as Settings["aiProvider"]; change(); sync(); } });
  const el = h("div", { class: "tk-aiset" },
    field("Provider", prov), field("Model", model), base,
    field("API key", keyIn, "Stored in the macOS Keychain (or a private file on other systems). It is never kept in this window."),
    h("div", { class: "tk-row-actions" },
      btn("Save key", async () => {
        const k = keyIn.value.trim();
        if (!k) { toast("Paste a key first.", "info"); return; }
        try { await be.setKey(s.aiProvider, k); toast("Key stored"); } catch (e) { toast((e as Error).message, "bad"); }
        keyIn.value = ""; refresh();
      }, { small: true, kind: "primary" }),
      btn("Remove key", async () => { await be.clearKey(s.aiProvider); toast("Key removed"); refresh(); }, { small: true, kind: "ghost" }), status),
    h("label", { class: "tk-check" }, h("input", { type: "checkbox", "data-set": "inlineAi", checked: s.inlineAi, onchange: (e: Event) => { s.inlineAi = (e.target as HTMLInputElement).checked; change(); } }), "Inline suggestions while typing (off by default; sends your current code to the provider)"),
    h("p", { class: "tk-privacy" }, "Privacy: nothing leaves your machine unless you press Send in the assistant or turn on inline suggestions. A message sends the conversation, plus only the context you tick (current code, last output, attached project files). Secret files such as .env are never attached. Requests go from the paddock command-line tool straight to your chosen provider."));
  sync();
  return el;
}
