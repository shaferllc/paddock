/* Small helpers shared by the per-site tabs and the global Tools screens. */
import { h, btn, card, listCard, listRow, sectionTitle, select, dialog, field, toast, type Kid } from "./dom";
import { friendly, run, refreshHealth, type Row } from "./api";
import { app } from "./ctx";
import { APP_NAME } from "./brand";

/** Runs a site mutation, toasts, then repaints the drawer (and the list behind it). */
export type DAct = (fn: () => Promise<unknown>, msg?: string) => Promise<void>;

/** Restart the background service. The new one takes a few seconds to come up. */
export async function restartService() {
  try { await run(["restart"]); toast(`${APP_NAME} is restarting. Give it a few seconds.`, "info"); refreshHealth(); app.reload(); }
  catch (e) { toast(friendly(e).message, "bad"); }
}

/** Inline failure row. A daemon that predates the feature gets a Restart button instead of a raw error. */
export function failureRow(e: unknown, retry?: () => void): Node {
  const err = friendly(e);
  if (err.stale) {
    return listCard(listRow({ icon: "refresh", tone: "warn", title: `Restart ${APP_NAME} to enable this`, desc: "The background service is older than this app. Restarting picks up the new features.",
      trailing: [btn("Restart", restartService, { small: true, kind: "soft", icon: "refresh" })] }));
  }
  return listCard(listRow({ icon: "alert", tone: "warn", title: err.down ? `${APP_NAME} isn't running` : "That didn't load", desc: err.down ? "Start it from the Sites page." : err.message,
    trailing: retry ? [btn("Try again", retry, { small: true, icon: "refresh" })] : [] }));
}

/**
 * A titled block that loads on its own. If it throws, only this block shows the problem;
 * the rest of the tab still renders. A builder that returns null leaves the block out entirely.
 */
export function section(title: string | null, build: () => Promise<Kid>, right?: Kid[]): Node {
  const box = h("div", { class: "sec-block" });
  const load = async () => {
    box.replaceChildren(h("div", { class: "skel skel-row" }));
    try {
      const body = await build();
      if (body === null || body === false || body === undefined) { box.replaceChildren(); box.hidden = true; return; }
      box.hidden = false;
      box.replaceChildren(...(title ? [sectionTitle(title, ...(right ?? []))] : []), ...(Array.isArray(body) ? body : [body]).filter(Boolean) as Node[]);
    } catch (e) {
      box.hidden = false;
      box.replaceChildren(...(title ? [sectionTitle(title)] : []), failureRow(e, load));
    }
  };
  load();
  return box;
}

/** Plain-text output. Always textContent: CLI output is never trusted as HTML. */
export function pre(text: string, cls = "") {
  const el = h("pre", { class: `code log-view ${cls}`, tabindex: "0" });
  el.textContent = text;
  return el;
}

export function bytes(n: number | undefined | null): string {
  if (n == null) return "";
  if (n >= 1 << 20) return `${(n / (1 << 20)).toFixed(1)} MB`;
  return `${Math.max(1, Math.ceil(n / 1024))} KB`;
}

/** "3m ago" from unix seconds, unix ms or an ISO string. */
export function ago(t: number | string | null | undefined): string {
  if (t == null || t === "") return "never";
  const ms = typeof t === "number" ? (t > 1e12 ? t : t * 1000) : Date.parse(t);
  const s = (Date.now() - ms) / 1000;
  if (!Number.isFinite(s)) return String(t);
  if (s < 5) return "just now";
  if (s < 60) return `${Math.floor(s)}s ago`;
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

/** Ask which site an action is for. Resolves with the site name, or null if cancelled. */
export function pickSite(o: { title: string; sites: Row[]; confirm: string; note?: string }): Promise<string | null> {
  return new Promise((res) => {
    let val: string | null = null;
    const sel = select({ aria: "Site", options: o.sites.map((s) => s.name) });
    const go = () => { val = sel.value; dlg.close(); };
    const dlg = dialog({ title: o.title, body: h("div", { class: "grid" }, field("Which site", sel, o.note)), onclose: () => res(val),
      actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn(o.confirm, go, { kind: "primary" })] });
    sel.focus();
  });
}

/** A card of rows with an inline note when there is nothing to show. */
export const note = (text: string) => card(h("div", { class: "pad dim", style: "padding:14px 16px" }, text));
