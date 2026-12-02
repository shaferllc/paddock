import { h, kbd } from "./dom";
import { icon } from "./icons";

export interface Cmd { id: string; label: string; group: string; icon: string; hint?: string; keywords?: string; run: () => unknown }
type Provider = () => Cmd[];
const providers: Provider[] = [];
export const registerCommands = (p: Provider) => providers.push(p);

const score = (q: string, c: Cmd) => {
  if (!q) return 1;
  const hay = `${c.label} ${c.group} ${c.keywords ?? ""}`.toLowerCase();
  const l = c.label.toLowerCase();
  if (l.startsWith(q)) return 100 - l.length / 100;
  if (l.includes(q)) return 60;
  if (hay.includes(q)) return 30;
  // subsequence match
  let i = 0; for (const ch of hay) if (ch === q[i]) i++;
  return i === q.length ? 10 : 0;
};

let open = false;
export function openPalette(initial = "") {
  if (open) return;
  open = true;
  const d = h("dialog", { class: "palette", "aria-label": "Command palette" }) as HTMLDialogElement;
  const input = h("input", { type: "text", placeholder: "Jump to a screen, open a site, run an action...", "aria-label": "Search commands", role: "combobox", "aria-expanded": "true", "aria-controls": "pal-list", autocomplete: "off", spellcheck: "false" }) as HTMLInputElement;
  const list = h("div", { class: "pal-list", id: "pal-list", role: "listbox" });
  let items: Cmd[] = [], sel = 0;
  const all = () => providers.flatMap((p) => p());
  const paint = () => {
    const q = input.value.trim().toLowerCase();
    items = all().map((c) => [c, score(q, c)] as const).filter(([, s]) => s > 0).sort((a, b) => b[1] - a[1]).map(([c]) => c).slice(0, 40);
    sel = Math.min(sel, Math.max(0, items.length - 1));
    list.replaceChildren();
    if (!items.length) { list.append(h("div", { class: "pal-empty" }, `Nothing matches "${input.value}"`)); return; }
    let last = "";
    items.forEach((c, i) => {
      if (c.group !== last) { list.append(h("div", { class: "pal-group", role: "presentation" }, c.group)); last = c.group; }
      list.append(h("button", { type: "button", class: "pal-item", role: "option", id: `pal-${i}`, "aria-selected": String(i === sel), onclick: () => choose(i), onmousemove: () => { if (sel !== i) { sel = i; mark(); } } },
        icon(c.icon, 16), h("span", {}, c.label), c.hint ? h("small", {}, c.hint) : null));
    });
    input.setAttribute("aria-activedescendant", `pal-${sel}`);
  };
  const mark = () => {
    list.querySelectorAll(".pal-item").forEach((el, i) => el.setAttribute("aria-selected", String(i === sel)));
    list.querySelector(`#pal-${sel}`)?.scrollIntoView({ block: "nearest" });
    input.setAttribute("aria-activedescendant", `pal-${sel}`);
  };
  const choose = (i: number) => { const c = items[i]; if (!c) return; d.close(); setTimeout(() => c.run(), 30); };
  input.addEventListener("input", () => { sel = 0; paint(); });
  input.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") { sel = (sel + 1) % Math.max(1, items.length); mark(); e.preventDefault(); }
    else if (e.key === "ArrowUp") { sel = (sel - 1 + items.length) % Math.max(1, items.length); mark(); e.preventDefault(); }
    else if (e.key === "Enter") { choose(sel); e.preventDefault(); }
  });
  d.append(h("div", { class: "pal-input" }, icon("search", 18), input, kbd("esc")), list,
    h("div", { class: "pal-foot" }, h("span", {}, kbd("↑"), " ", kbd("↓"), " navigate"), h("span", {}, kbd("↵"), " run"), h("span", {}, kbd("esc"), " close")));
  d.addEventListener("click", (e) => { if (e.target === d) d.close(); });
  d.addEventListener("close", () => { open = false; d.remove(); });
  document.body.append(d);
  d.showModal();
  input.value = initial; paint(); input.focus();
}
