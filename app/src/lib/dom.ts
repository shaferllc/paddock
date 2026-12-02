import { icon } from "./icons";

export type Kid = Node | string | number | null | false | undefined | Kid[];
type Props = Record<string, any>;

/** Tiny DOM builder. Text only: never innerHTML (mail bodies and dumps are untrusted). */
export function h(tag: string, props: Props = {}, ...kids: Kid[]): HTMLElement {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (v == null || v === false) continue;
    if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (k === "class") el.className = v;
    else if (k === "value" || k === "checked" || k === "selected" || k === "disabled" || k === "indeterminate") (el as any)[k] = v;
    else if (v === true) el.setAttribute(k, "");
    else el.setAttribute(k, String(v));
  }
  append(el, kids);
  return el;
}
export function append(el: Node, kids: Kid[]) {
  for (const k of (kids as any[]).flat(Infinity) as Kid[]) if (k !== null && k !== false && k !== undefined) (el as Element).append(typeof k === "number" ? String(k) : (k as Node | string));
}

/* ---- buttons -------------------------------------------------------------- */
export interface BtnOpts { kind?: "primary" | "ghost" | "danger" | "soft"; icon?: string; title?: string; aria?: string; disabled?: boolean; small?: boolean; busy?: boolean }
/** Buttons whose handler returns a promise show a spinner and ignore re-clicks while it runs. */
export function btn(label: string | null, onclick: (e: MouseEvent) => unknown, o: BtnOpts = {}): HTMLButtonElement {
  const b = h("button", {
    type: "button",
    class: `btn ${o.kind ?? ""} ${o.small ? "sm" : ""} ${label ? "" : "icon-only"}`.replace(/\s+/g, " ").trim(),
    title: o.title ?? (label ? null : o.aria), "aria-label": o.aria ?? (label ? null : o.title), disabled: o.disabled,
  }, o.icon ? icon(o.icon, o.small ? 14 : 15) : null, label ? h("span", {}, label) : null) as HTMLButtonElement;
  b.addEventListener("click", async (e) => {
    if (b.getAttribute("aria-busy") === "true") return;
    const r = onclick(e);
    if (r && typeof (r as Promise<unknown>).then === "function") {
      b.setAttribute("aria-busy", "true");
      try { await r; } finally { b.removeAttribute("aria-busy"); }
    }
  });
  return b;
}

export type Tone = "ok" | "warn" | "bad" | "info" | "dim" | "accent";
export const pill = (text: string, tone: Tone = "dim", dot = false) =>
  h("span", { class: `pill ${tone}` }, dot ? h("i", { class: "dot", "aria-hidden": "true" }) : null, text);
export const dot = (tone: Tone, label: string) => h("i", { class: `dot ${tone}`, role: "img", "aria-label": label, title: label });
export const kbd = (...keys: string[]) => h("span", { class: "kbds" }, keys.map((k) => h("kbd", {}, k)));
export const mono = (t: string, cls = "") => h("span", { class: `mono ${cls}` }, t);

/* ---- form controls ---------------------------------------------------------- */
export function input(o: { placeholder?: string; value?: string; aria: string; width?: string; mono?: boolean; type?: string; onenter?: () => void; oninput?: (v: string) => void }) {
  const el = h("input", { type: o.type ?? "text", class: `input ${o.mono ? "mono" : ""}`, placeholder: o.placeholder, value: o.value ?? "", "aria-label": o.aria,
    style: o.width ? `width:${o.width}` : null, spellcheck: "false", autocomplete: "off" }) as HTMLInputElement;
  if (o.onenter) el.addEventListener("keydown", (e) => { if (e.key === "Enter") o.onenter!(); });
  if (o.oninput) el.addEventListener("input", () => o.oninput!(el.value));
  return el;
}
export function select(o: { options: (string | { value: string; label: string })[]; value?: string; aria: string; onchange?: (v: string) => unknown; small?: boolean }) {
  const el = h("select", { class: `select ${o.small ? "sm" : ""}`, "aria-label": o.aria }, o.options.map((x) => {
    const v = typeof x === "string" ? { value: x, label: x } : x;
    return h("option", { value: v.value, selected: v.value === o.value }, v.label);
  })) as HTMLSelectElement;
  if (o.onchange) el.addEventListener("change", () => o.onchange!(el.value));
  return el;
}
export function toggle(on: boolean, aria: string, onchange: (v: boolean) => unknown) {
  const b = h("button", { type: "button", class: "switch", role: "switch", "aria-checked": String(on), "aria-label": aria }, h("i", {})) as HTMLButtonElement;
  b.addEventListener("click", async () => {
    if (b.getAttribute("aria-busy") === "true") return;
    const next = b.getAttribute("aria-checked") !== "true";
    b.setAttribute("aria-checked", String(next));
    b.setAttribute("aria-busy", "true");
    try { await onchange(next); } catch { b.setAttribute("aria-checked", String(!next)); } finally { b.removeAttribute("aria-busy"); }
  });
  return b;
}
export const field = (label: string, control: Node, hint?: string) =>
  h("label", { class: "field" }, h("span", { class: "label" }, label), control, hint ? h("span", { class: "hint" }, hint) : null);

/* ---- layout bits ---------------------------------------------------------------- */
export const card = (...kids: Kid[]) => h("section", { class: "card" }, ...kids);
export function pageHead(title: string, sub: string | null, ...actions: Kid[]) {
  return h("header", { class: "page-head" }, h("div", {}, h("h1", {}, title), sub ? h("p", { class: "sub" }, sub) : null), h("div", { class: "actions" }, ...actions));
}
export const sectionTitle = (t: string, ...right: Kid[]) => h("div", { class: "sec-title" }, h("h2", {}, t), ...right);
export function empty(ico: string, title: string, desc?: string, ...actions: Kid[]) {
  return h("div", { class: "empty" }, h("div", { class: "empty-ico" }, icon(ico, 22)), h("h3", {}, title), desc ? h("p", {}, desc) : null,
    actions.length ? h("div", { class: "row-actions" }, ...actions) : null);
}
export function skeleton(rows = 6) {
  return h("div", { class: "skel-wrap", role: "status", "aria-label": "Loading" },
    h("div", { class: "skel skel-title" }),
    ...Array.from({ length: rows }, (_, i) => h("div", { class: "skel skel-row", style: `animation-delay:${i * 60}ms` })));
}
export function tabs(items: { id: string; label: string; count?: number }[], current: string, onpick: (id: string) => void) {
  const el = h("div", { class: "tabs", role: "tablist" }, items.map((t) =>
    h("button", { type: "button", role: "tab", class: "tab", "aria-selected": String(t.id === current), tabindex: t.id === current ? "0" : "-1", onclick: () => onpick(t.id) },
      t.label, t.count != null ? h("span", { class: "count" }, t.count) : null)));
  el.addEventListener("keydown", (e) => {
    if (e.key !== "ArrowRight" && e.key !== "ArrowLeft") return;
    const all = [...el.querySelectorAll<HTMLButtonElement>("button")];
    const i = all.indexOf(document.activeElement as HTMLButtonElement);
    if (i < 0) return;
    const n = all[(i + (e.key === "ArrowRight" ? 1 : -1) + all.length) % all.length];
    n.click(); n.focus();
  });
  return el;
}

/* ---- toasts ----------------------------------------------------------------------- */
let toastHost: HTMLElement | null = null;
export function toast(message: string, kind: "ok" | "bad" | "info" = "ok", ms = 3600) {
  toastHost ??= document.body.appendChild(h("div", { class: "toasts", role: "region", "aria-label": "Notifications", "aria-live": "polite" }));
  const t = h("div", { class: `toast ${kind}`, role: kind === "bad" ? "alert" : "status" },
    icon(kind === "ok" ? "check" : kind === "bad" ? "alert" : "info", 16), h("span", {}, message),
    btn(null, () => close(), { aria: "Dismiss", icon: "x", small: true, kind: "ghost" }));
  const close = () => { t.classList.add("out"); setTimeout(() => t.remove(), 180); };
  toastHost.append(t);
  if (ms) setTimeout(close, kind === "bad" ? ms * 2 : ms);
}
export async function copy(text: string, what = "Copied") {
  try { await navigator.clipboard.writeText(text); toast(`${what} to clipboard`); }
  catch { toast("Couldn't reach the clipboard. Select and copy manually.", "bad"); }
}

/* ---- dialogs (native <dialog>: focus trap, Esc, inert background for free) ------- */
export function dialog(opts: { title: string; sub?: string; body: Node; actions?: Node[]; side?: boolean; wide?: boolean; onclose?: () => void }) {
  const d = h("dialog", { class: `dlg ${opts.side ? "side" : ""} ${opts.wide ? "wide" : ""}`, "aria-label": opts.title }) as HTMLDialogElement;
  const close = () => d.close();
  d.append(...[
    h("header", { class: "dlg-head" }, h("div", {}, h("h2", {}, opts.title), opts.sub ? h("p", { class: "sub" }, opts.sub) : null), btn(null, close, { icon: "x", aria: "Close", kind: "ghost" })),
    h("div", { class: "dlg-body" }, opts.body),
    opts.actions?.length ? h("footer", { class: "dlg-foot" }, ...opts.actions) : null].filter(Boolean) as Node[]);
  d.addEventListener("click", (e) => { if (e.target === d) close(); });
  d.addEventListener("close", () => { opts.onclose?.(); d.remove(); });
  document.body.append(d);
  d.showModal();
  return { el: d, close };
}
export function confirmDialog(o: { title: string; message: string; confirm: string; danger?: boolean }): Promise<boolean> {
  return new Promise((res) => {
    let ok = false;
    const dlg = dialog({ title: o.title, body: h("p", { class: "confirm-msg" }, o.message), onclose: () => res(ok),
      actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn(o.confirm, () => { ok = true; dlg.close(); }, { kind: o.danger ? "danger" : "primary" })] });
    (dlg.el.querySelector(".dlg-foot .btn:last-child") as HTMLElement)?.focus();
  });
}
export function promptDialog(o: { title: string; label: string; placeholder?: string; value?: string; confirm: string; mono?: boolean; hint?: string }): Promise<string | null> {
  return new Promise((res) => {
    let val: string | null = null;
    const i = input({ aria: o.label, placeholder: o.placeholder, value: o.value, mono: o.mono, onenter: () => go() });
    const go = () => { if (i.value.trim()) { val = i.value.trim(); dlg.close(); } };
    const dlg = dialog({ title: o.title, body: field(o.label, i, o.hint), onclose: () => res(val),
      actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn(o.confirm, go, { kind: "primary" })] });
    i.focus();
  });
}
