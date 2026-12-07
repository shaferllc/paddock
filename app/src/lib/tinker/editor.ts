/* The CodeMirror 6 editor for Tinker: PHP, themes, completion (static + `paddock tinker complete`), inline results
 * and an optional AI ghost suggestion. Run/cancel/tab shortcuts live in the screen so they also work with focus elsewhere. */
import { EditorState, Compartment, StateEffect, StateField, Prec, type Extension } from "@codemirror/state";
import { EditorView, keymap, lineNumbers, highlightActiveLine, highlightActiveLineGutter, drawSelection, rectangularSelection, crosshairCursor, Decoration, WidgetType, type DecorationSet } from "@codemirror/view";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { bracketMatching, indentOnInput, syntaxHighlighting, HighlightStyle, foldGutter, foldKeymap } from "@codemirror/language";
import { closeBrackets, closeBracketsKeymap, autocompletion, completionKeymap, snippetCompletion, type CompletionContext, type Completion as CMCompletion } from "@codemirror/autocomplete";
import { searchKeymap, highlightSelectionMatches } from "@codemirror/search";
import { php } from "@codemirror/lang-php";
import { javascript } from "@codemirror/lang-javascript";
import { StreamLanguage } from "@codemirror/language";
import { python } from "@codemirror/legacy-modes/mode/python";
import { ruby } from "@codemirror/legacy-modes/mode/ruby";
import { go } from "@codemirror/legacy-modes/mode/go";
import { rust } from "@codemirror/legacy-modes/mode/rust";
import { csharp, java } from "@codemirror/legacy-modes/mode/clike";
import { swift } from "@codemirror/legacy-modes/mode/swift";
import { lua } from "@codemirror/legacy-modes/mode/lua";
import { perl } from "@codemirror/legacy-modes/mode/perl";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { standardSQL } from "@codemirror/legacy-modes/mode/sql";
import { tags as t } from "@lezer/highlight";
import { elixir } from "./elixir";
import type { Completion, Settings } from "./types";

/* ---- themes ------------------------------------------------------------------ */
interface Pal { dark: boolean; bg: string; fg: string; sel: string; gutter: string; line: string; kw: string; str: string; num: string; com: string; fn: string; ty: string; op: string; vr: string; caret: string }
const PALS: Record<Settings["editorTheme"], Pal> = {
  auto: { dark: true, bg: "var(--surface)", fg: "var(--text)", sel: "var(--accent-soft)", gutter: "var(--text-3)", line: "var(--surface-hover)", kw: "var(--info)", str: "var(--ok)", num: "var(--warn)", com: "var(--text-3)", fn: "var(--accent-text)", ty: "var(--warn)", op: "var(--text-2)", vr: "var(--text)", caret: "var(--accent)" },
  midnight: { dark: true, bg: "#0d1117", fg: "#e6edf3", sel: "#264f78", gutter: "#6e7681", line: "#161b22", kw: "#ff7b72", str: "#a5d6ff", num: "#79c0ff", com: "#8b949e", fn: "#d2a8ff", ty: "#ffa657", op: "#ff7b72", vr: "#ffa657", caret: "#58a6ff" },
  paper: { dark: false, bg: "#fffdf7", fg: "#2b2b2b", sel: "#dfe8ff", gutter: "#9a968a", line: "#f4f1e6", kw: "#a626a4", str: "#50a14f", num: "#b76b01", com: "#a0a1a7", fn: "#4078f2", ty: "#c18401", op: "#383a42", vr: "#e45649", caret: "#526fff" },
  solar: { dark: true, bg: "#002b36", fg: "#93a1a1", sel: "#073642", gutter: "#586e75", line: "#073642", kw: "#859900", str: "#2aa198", num: "#d33682", com: "#586e75", fn: "#268bd2", ty: "#b58900", op: "#93a1a1", vr: "#cb4b16", caret: "#839496" },
  mono: { dark: false, bg: "#ffffff", fg: "#111111", sel: "#d8d8d8", gutter: "#999999", line: "#f2f2f2", kw: "#000000", str: "#444444", num: "#222222", com: "#8a8a8a", fn: "#000000", ty: "#222222", op: "#333333", vr: "#111111", caret: "#000000" },
};
export const THEME_NAMES: [Settings["editorTheme"], string][] = [["auto", "Match the app"], ["midnight", "Midnight"], ["paper", "Paper"], ["solar", "Solarized dark"], ["mono", "Monochrome"]];

function themeExt(name: Settings["editorTheme"]): Extension {
  const p = PALS[name] ?? PALS.auto;
  return [
    EditorView.theme({
      "&": { color: p.fg, backgroundColor: p.bg, height: "100%" },
      ".cm-content": { caretColor: p.caret },
      ".cm-cursor, .cm-dropCursor": { borderLeftColor: p.caret },
      "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": { backgroundColor: p.sel },
      ".cm-gutters": { backgroundColor: p.bg, color: p.gutter, border: "none" },
      ".cm-activeLine": { backgroundColor: p.line },
      ".cm-activeLineGutter": { backgroundColor: p.line, color: p.fg },
      ".cm-tooltip": { backgroundColor: p.bg, color: p.fg, border: "1px solid " + p.gutter },
      ".cm-tooltip-autocomplete ul li[aria-selected]": { backgroundColor: p.sel, color: p.fg },
      ".cm-panels": { backgroundColor: p.line, color: p.fg },
      ".cm-searchMatch": { backgroundColor: "rgba(255, 200, 0, .3)" },
    }, { dark: p.dark }),
    syntaxHighlighting(HighlightStyle.define([
      { tag: [t.keyword, t.controlKeyword, t.definitionKeyword, t.moduleKeyword, t.operatorKeyword, t.modifier], color: p.kw },
      { tag: [t.string, t.special(t.string), t.regexp], color: p.str },
      { tag: [t.number, t.bool, t.null, t.atom], color: p.num },
      { tag: [t.comment, t.lineComment, t.blockComment], color: p.com, fontStyle: "italic" },
      { tag: [t.function(t.variableName), t.function(t.propertyName), t.definition(t.function(t.variableName))], color: p.fn },
      { tag: [t.className, t.typeName, t.namespace], color: p.ty },
      { tag: [t.variableName, t.propertyName], color: p.vr },
      { tag: [t.operator, t.punctuation, t.bracket], color: p.op },
    ])),
  ];
}
const FONTS: Record<Settings["fontFamily"], string> = {
  mono: `"Geist Mono Variable", ui-monospace, "SF Mono", Menlo, monospace`,
  menlo: `Menlo, Monaco, Consolas, "Courier New", monospace`,
  system: `ui-monospace, SFMono-Regular, "Cascadia Mono", monospace`,
};
const fontExt = (s: Pick<Settings, "fontFamily" | "fontSize">) => EditorView.theme({ "&": { fontSize: `${s.fontSize}px` }, ".cm-scroller": { fontFamily: FONTS[s.fontFamily] ?? FONTS.mono, lineHeight: "1.55" } });

/* ---- inline results (magic comments) ------------------------------------------------ */
export interface Inline { line: number; text: string; tone?: "ok" | "bad" | "dim" }
class InlineWidget extends WidgetType {
  constructor(readonly items: Inline[]) { super(); }
  eq(o: InlineWidget) { return o.items.length === this.items.length && o.items.every((x, i) => x.text === this.items[i].text); }
  toDOM() {
    const el = document.createElement("span");
    el.className = "cm-tk-inline";
    el.setAttribute("data-tk-inline", "1");
    el.textContent = "  → " + this.items.map((i) => i.text).join("  ·  ");
    return el;
  }
  ignoreEvent() { return true; }
}
const setInline = StateEffect.define<Inline[]>();
const inlineField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    deco = deco.map(tr.changes);
    for (const e of tr.effects) if (e.is(setInline)) {
      const by = new Map<number, Inline[]>();
      for (const i of e.value) if (i.line >= 1 && i.line <= tr.state.doc.lines) by.set(i.line, [...(by.get(i.line) ?? []), i]);
      deco = Decoration.set([...by.entries()].sort((a, b) => a[0] - b[0]).map(([ln, items]) => Decoration.widget({ widget: new InlineWidget(items), side: 1 }).range(tr.state.doc.line(ln).to)));
    }
    return deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});

/* ---- AI ghost suggestion --------------------------------------------------------------- */
const setGhost = StateEffect.define<string | null>();
class GhostWidget extends WidgetType {
  constructor(readonly text: string) { super(); }
  eq(o: GhostWidget) { return o.text === this.text; }
  toDOM() { const el = document.createElement("span"); el.className = "cm-tk-ghost"; el.textContent = this.text; return el; }
}
const ghostField = StateField.define<{ pos: number; text: string } | null>({
  create: () => null,
  update(v, tr) {
    for (const e of tr.effects) if (e.is(setGhost)) return e.value ? { pos: tr.state.selection.main.head, text: e.value } : null;
    return tr.docChanged || tr.selection ? null : v;
  },
  provide: (f) => EditorView.decorations.from(f, (v) => (v ? Decoration.set([Decoration.widget({ widget: new GhostWidget(v.text), side: 1 }).range(v.pos)]) : Decoration.none)),
});

/* ---- completion ---------------------------------------------------------------------------- */
const KEYWORDS = "abstract and array as break callable case catch class clone const continue declare default do echo else elseif empty enum extends final finally fn for foreach function global if implements include instanceof interface isset list match namespace new null or print private protected public readonly require return static switch throw trait true false try unset use var while yield".split(" ");
const FUNCS = "array_map array_filter array_reduce array_merge array_keys array_values array_key_exists array_slice array_sum in_array count implode explode json_encode json_decode sprintf str_contains str_starts_with str_replace strlen strtolower strtoupper substr trim ucfirst date strtotime time microtime memory_get_usage var_dump print_r file_get_contents file_put_contents is_array is_string is_null intval floatval usleep sleep random_int uniqid password_hash hash md5 sha1 base64_encode".split(" ");
const LARAVEL = "app auth abort base_path cache collect config cookie dd dispatch dump env event info logger now old optional redirect request resolve response retry route session str tap today url validator value view rescue report back bcrypt storage_path public_path config_path database_path".split(" ");
const STATIC: CMCompletion[] = [
  ...KEYWORDS.map((label) => ({ label, type: "keyword", boost: -1 })),
  ...FUNCS.map((label) => ({ label, type: "function" })),
  ...LARAVEL.map((label) => ({ label, type: "function", detail: "helper" })),
];
const KIND: Record<string, string> = { method: "method", property: "property", class: "class", function: "function", const: "constant" };

const MODES = { python, ruby, go, rust, java, csharp, swift, lua, perl, elixir, bash: shell, sql: standardSQL };
/** Languages whose runtime can complete, and what opens a member list. */
const MEMBER_OP: Record<string, RegExp> = { php: /(?:->|\?->|::)\w*/, python: /\.\w*/, javascript: /\.[\w$]*/, typescript: /\.[\w$]*/, ruby: /(?:\.|::)\w*[?!]?/ };
/** Highlighting for a Tinker language id; unknown ones stay plain. */
function langExt(id: string): Extension {
  if (id === "php") return php({ plain: true });
  if (id === "javascript" || id === "typescript") return javascript({ typescript: id === "typescript" });
  const mode = MODES[id as keyof typeof MODES];
  return mode ? StreamLanguage.define<any>(mode) : [];
}

export interface EditorHooks {
  onChange: (doc: string) => void;
  complete: (code: string, cursor: number) => Promise<Completion[]>;
  onIdleForGhost: (doc: string, pos: number) => void;
}

export interface Editor {
  view: EditorView;
  setDoc(text: string): void;
  getDoc(): string;
  getSelection(): { text: string; fromLine: number } | null;
  insertAtCursor(text: string): void;
  replaceSelection(text: string): void;
  gotoLine(n: number): void;
  setInline(items: Inline[]): void;
  setGhost(text: string | null): void;
  applySettings(s: Settings): void;
  setLanguage(id: string): void;
  focus(): void;
}

export function createEditor(parent: HTMLElement, doc: string, s: Settings, hooks: EditorHooks): Editor {
  const themeC = new Compartment(), fontC = new Compartment(), langC = new Compartment();
  let language = "php";
  const source = async (ctx: CompletionContext) => {
    const member = MEMBER_OP[language];
    if (!member) return null;
    const op = ctx.matchBefore(member);
    const word = ctx.matchBefore(/[$\w\\]+/);
    if (!op && !word && !ctx.explicit) return null;
    const from = op ? op.from + op.text.search(/\w*$/) : word ? word.from : ctx.pos;
    const prefix = ctx.state.sliceDoc(from, ctx.pos);
    let remote: CMCompletion[] = [];
    if (op || prefix.length >= 2 || ctx.explicit) {
      await new Promise((r) => setTimeout(r, 180)); // debounce: a keystroke aborts the context before we ask the CLI
      if (ctx.aborted) return null;
      try {
        remote = (await hooks.complete(ctx.state.doc.toString(), ctx.pos)).slice(0, 80).map((c): CMCompletion => {
          const base = { label: c.label, type: KIND[c.kind ?? ""] ?? "text", detail: c.detail, boost: 5 };
          return c.insert && /\$\d/.test(c.insert) ? snippetCompletion(c.insert.replace(/\$(\d+)/g, "${$1}"), base) : c.insert ? { ...base, apply: c.insert } : base;
        });
      } catch { /* the CLI may be absent or the app failed to boot: static completions still work */ }
      if (ctx.aborted) return null;
    }
    const seen = new Set(remote.map((r) => r.label));
    const extra = op || language !== "php" ? [] : STATIC.filter((x) => !seen.has(x.label));
    return { from, options: [...remote, ...extra], validFor: /^[$\w\\]*$/ };
  };
  let idle = 0;
  const state = EditorState.create({
    doc,
    extensions: [
      lineNumbers(), foldGutter(), highlightActiveLine(), highlightActiveLineGutter(), history(), drawSelection(), indentOnInput(), bracketMatching(), closeBrackets(),
      rectangularSelection(), crosshairCursor(), highlightSelectionMatches(), EditorState.allowMultipleSelections.of(true),
      autocompletion({ override: [source], activateOnTyping: true }),
      langC.of(langExt(language)),
      Prec.high(keymap.of([
        { key: "Tab", run: (v) => { const g = v.state.field(ghostField); if (!g) return false; v.dispatch({ changes: { from: g.pos, insert: g.text }, selection: { anchor: g.pos + g.text.length }, effects: setGhost.of(null) }); return true; } },
        { key: "Escape", run: (v) => { if (!v.state.field(ghostField)) return false; v.dispatch({ effects: setGhost.of(null) }); return true; } },
      ])),
      keymap.of([...closeBracketsKeymap, ...completionKeymap, ...searchKeymap, ...historyKeymap, ...foldKeymap, indentWithTab, ...defaultKeymap]),
      inlineField, ghostField,
      themeC.of(themeExt(s.editorTheme)), fontC.of(fontExt(s)),
      EditorView.contentAttributes.of({ "aria-label": "Code editor", spellcheck: "false" }),
      EditorView.updateListener.of((u) => {
        if (!u.docChanged) return;
        hooks.onChange(u.state.doc.toString());
        clearTimeout(idle);
        idle = window.setTimeout(() => hooks.onIdleForGhost(u.state.doc.toString(), u.state.selection.main.head), 1400);
      }),
    ],
  });
  const view = new EditorView({ state, parent });
  return {
    view,
    setDoc: (text) => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text }, effects: setInline.of([]) }),
    getDoc: () => view.state.doc.toString(),
    getSelection: () => {
      const r = view.state.selection.main;
      return r.empty ? null : { text: view.state.sliceDoc(r.from, r.to), fromLine: view.state.doc.lineAt(r.from).number };
    },
    insertAtCursor: (text) => { const p = view.state.selection.main.head; view.dispatch({ changes: { from: p, insert: text }, selection: { anchor: p + text.length }, scrollIntoView: true }); view.focus(); },
    replaceSelection: (text) => { const r = view.state.selection.main; view.dispatch({ changes: { from: r.from, to: r.to, insert: text }, selection: { anchor: r.from + text.length }, scrollIntoView: true }); view.focus(); },
    gotoLine: (n) => { const ln = view.state.doc.line(Math.min(Math.max(1, n), view.state.doc.lines)); view.dispatch({ selection: { anchor: ln.from, head: ln.to }, scrollIntoView: true }); view.focus(); },
    setInline: (items) => view.dispatch({ effects: setInline.of(items) }),
    setGhost: (text) => view.dispatch({ effects: setGhost.of(text) }),
    setLanguage: (id) => { if (id !== language) { language = id; view.dispatch({ effects: langC.reconfigure(langExt(id)) }); } },
    applySettings: (n) => view.dispatch({ effects: [themeC.reconfigure(themeExt(n.editorTheme)), fontC.reconfigure(fontExt(n))] }),
    focus: () => view.focus(),
  };
}
