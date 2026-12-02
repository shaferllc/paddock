import { h, btn, dialog, copy, toast } from "./dom";
import { icon } from "./icons";
import { json, dpl_path, startDaemon, friendly, type Row } from "./api";
import { app } from "./ctx";
import { APP_NAME } from "./brand";

export interface SetupItem { id: "daemon" | "dns" | "https" | "ports"; title: string; desc: string; ok: boolean }
export interface SetupState { items: SetupItem[]; complete: boolean; daemonDown: boolean; needsAdmin: boolean }

const bad = (c?: Row) => !!c && (c.status === "warn" || c.status === "fail");

/** Reads the doctor report and reduces it to the four things a first run needs. Null when doctor itself can't run. */
export async function setupState(): Promise<SetupState | null> {
  let rep: Row;
  try { rep = await json<Row>("doctor"); } catch { return null; }
  const cs: Row[] = rep.checks ?? [];
  const by = (id: string) => cs.find((c) => c.id === id);
  const items: SetupItem[] = [
    { id: "daemon", title: "Background service", desc: "Serves your sites", ok: !bad(by("daemon.running")) },
    { id: "dns", title: "Local addresses", desc: "Names ending in .test", ok: !cs.filter((c) => c.id.startsWith("net.resolver.")).some(bad) && !bad(by("net.dns")) },
    { id: "https", title: "Trusted HTTPS", desc: "No browser warnings", ok: !bad(by("tls.ca")) && !bad(by("tls.trust")) },
    { id: "ports", title: "Ports 80 and 443", desc: "Short, clean URLs", ok: !bad(by("net.privports")) && !bad(by("net.proxy")) },
  ];
  const daemonDown = !items[0].ok;
  return { items, complete: items.every((i) => i.ok), daemonDown, needsAdmin: items.slice(1).some((i) => !i.ok) };
}

const q = (s: string) => (/\s/.test(s) ? `"${s}"` : s);

/** The one step that needs a password. There is no in-app admin prompt, so show the exact command. */
export async function adminDialog(): Promise<void> {
  const cmd = `sudo ${q(await dpl_path())} setup`;
  const d = dialog({ title: "One step needs your Mac password", sub: "It sets up local addresses, trusted HTTPS and the short URLs. You only do this once.",
    body: h("div", { class: "grid" },
      h("div", { class: "cmd-block" }, h("code", {}, cmd), btn("Copy", () => copy(cmd, "Command copied"), { small: true, icon: "copy" })),
      h("ol", { class: "steps" }, h("li", {}, "Open Terminal."), h("li", {}, "Paste the command and press Return."), h("li", {}, "Type your Mac password when asked."), h("li", {}, `Come back here. ${APP_NAME} notices on its own.`))),
    actions: [btn("Close", () => d.close(), { kind: "ghost" }), btn("Copy command", async () => { await copy(cmd, "Command copied"); }, { kind: "primary", icon: "copy" }), btn("I've run it, check again", () => { d.close(); app.reload(); })] });
}

/** Full-width "Get started" card with a single primary button and a progress checklist. */
export function getStarted(st: SetupState): HTMLElement {
  let busy: SetupItem["id"] | null = null;
  const list = h("ul", { class: "check", "aria-label": "Setup progress" });
  const paint = () => list.replaceChildren(...st.items.map((i) => h("li", { class: i.ok ? "ok" : busy === i.id ? "working" : "" },
    h("span", { class: "tick", role: "img", "aria-label": i.ok ? "Done" : "Not yet" }, i.ok ? icon("check", 13) : null), h("div", {}, h("b", {}, i.title), h("small", {}, i.desc)))));
  paint();
  const go = async () => {
    if (st.daemonDown) {
      busy = "daemon"; paint();
      try { await startDaemon(); toast("Background service started"); } catch (e) { busy = null; paint(); toast(friendly(e).message, "bad"); }
      busy = null;
      const next = await setupState();
      if (next) { st = next; paint(); }
    }
    if (st.needsAdmin) { await adminDialog(); return; }
    app.reload();
  };
  const onFocus = () => { setupState().then((n) => { if (n && n.complete) app.reload(); else if (n) { st = n; paint(); } }); };
  window.addEventListener("focus", onFocus);
  app.onLeave(() => window.removeEventListener("focus", onFocus));
  return h("section", { class: "start", "aria-label": "Get started" },
    h("div", { class: "start-top" }, h("div", { class: "hero-ico" }, icon("sparkle", 28)),
      h("div", { style: "flex:1" }, h("h2", {}, `Get started with ${APP_NAME}`), h("p", {}, "A short one-time setup so your sites open at friendly addresses over HTTPS.")),
      btn(st.daemonDown ? `Set up ${APP_NAME}` : "Finish setup", go, { kind: "primary", big: true, icon: "play" })),
    list);
}
