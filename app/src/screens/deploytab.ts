/* The Deploy tab on the site drawer: pick a target, read the preflight checklist and the plan, then Deploy
 * through a confirm dialog that says exactly what will happen. Nothing deploys without that dialog.
 * Everything the CLI returns (some of it from remote servers) is shown with textContent, never as HTML. */
import { h, btn, pill, select, card, empty, listRow, listCard, confirmDialog, toast, copy, mono, type Tone } from "../lib/dom";
import { json, run, toArray, friendly, invalidate, type Row } from "../lib/api";
import { section, note, type DAct } from "../lib/ui";

const chosen = new Map<string, string>();
const STATUS: Record<string, { icon: string; tone: "ok" | "warn" | "bad" | undefined }> = {
  ok: { icon: "check", tone: "ok" }, warn: { icon: "alert", tone: "warn" }, fail: { icon: "x", tone: "bad" }, skip: { icon: "info", tone: undefined },
};
const RESULT: Record<string, Tone> = { succeeded: "ok", triggered: "info", failed: "bad", error: "bad", aborted: "warn" };

export async function deployTab(s: Row, dact: DAct): Promise<Node[]> {
  const info = await json(["deploy", "targets", "--site", s.name]);
  const targets = toArray(info.targets);
  if (!targets.length) {
    const cmd = `paddock deploy add production --provider dply-edge --remote <site-id> --site ${s.name}`;
    return [card(empty("bolt", "No deploy target yet", "A target says where this site deploys. It goes in paddock.toml and holds no passwords or tokens.",
      btn("Copy the command", () => copy(cmd, "Command copied"), { icon: "copy" }))), section("History", () => history(s))];
  }
  const current = targets.find((t) => t.name === chosen.get(s.name)) ?? targets[0];
  chosen.set(s.name, current.name);
  const picker = select({ aria: "Deploy target", value: current.name, options: targets.map((t) => ({ value: t.name, label: `${t.name} (${t.provider_label})` })),
    onchange: (v) => { chosen.set(s.name, v); dact(async () => {}); } });
  return [
    listCard(listRow({ icon: "bolt", title: "Deploy to", desc: h("span", {}, "Remote site ", mono(current.remote), current.branch ? ` on branch ${current.branch}` : ""),
      badge: current.signed_in ? pill("signed in", "ok", true) : pill("not signed in", "warn", true), trailing: [picker] })),
    !current.signed_in ? note("Sign in first: run `paddock dply login` in a terminal. Paddock never asks for the token here.") : null,
    section("Before you deploy", () => plan(s, current, dact)),
    section("History", () => history(s)),
  ].filter(Boolean) as Node[];
}

async function plan(s: Row, t: Row, dact: DAct): Promise<Node> {
  const d = await json(["deploy", "run", "--site", s.name, "--to", t.name]);
  const p = d.plan as Row;
  const checks = toArray(p.preflight.checks);
  const list = listCard(...checks.map((c) => {
    const st = STATUS[c.status] ?? STATUS.skip;
    return listRow({ icon: st.icon, tone: st.tone, title: c.label, desc: c.detail, badge: pill(c.status, c.status === "fail" ? "bad" : c.status === "warn" ? "warn" : c.status === "ok" ? "ok" : "dim") });
  }));
  const steps = h("ol", { class: "deploy-steps", "aria-label": "What will happen" }, toArray(p.steps).map((x) => h("li", {}, String(x))));
  const go = btn(p.blocked ? "Fix the failed checks first" : `Deploy to ${t.name}`, () => confirmAndDeploy(s, t, p, dact), { kind: "primary", icon: "bolt", big: true, disabled: p.blocked || !t.signed_in });
  return h("div", { class: "grid" }, list, card(h("div", { style: "padding:12px 16px" }, h("strong", {}, "What will happen"), steps)), h("div", { class: "toolbar", style: "margin:0" }, go));
}

async function confirmAndDeploy(s: Row, t: Row, p: Row, dact: DAct) {
  const warns = toArray(p.preflight.checks).filter((c) => c.status === "warn").length;
  const message = [`Deploy ${s.name} to ${t.name} (${p.provider_label}).`, "", ...toArray(p.steps).map((x) => `- ${x}`), ...(warns ? ["", `${warns} warning${warns > 1 ? "s" : ""} in the checklist.`] : []), "", "This starts a real deployment."].join("\n");
  if (!(await confirmDialog({ title: `Deploy ${s.name}?`, message, confirm: `Deploy to ${t.name}`, danger: true }))) return;
  try {
    const out = await run(["deploy", "run", "--site", s.name, "--to", t.name, "--confirm", "--json"]);
    let r: Row = {};
    try { r = JSON.parse(out); } catch { /* shown as started */ }
    toast(r.result === "failed" ? "The platform reports the deploy failed" : "Deploy started", r.result === "failed" ? "bad" : "ok");
  } catch (e) { toast(friendly(e).message, "bad"); }
  invalidate();
  await dact(async () => {});
}

async function history(s: Row): Promise<Node> {
  const d = await json(["deploy", "history", "--site", s.name, "--limit", "10"]);
  const rows = toArray(d.deploys);
  if (!rows.length) return card(h("div", { class: "pad dim", style: "padding:14px 16px" }, "Nothing deployed from this machine yet."));
  return listCard(...rows.map((r) => listRow({ icon: r.result === "failed" || r.result === "error" ? "alert" : "bolt", tone: r.result === "succeeded" || r.result === "triggered" ? "ok" : r.result === "aborted" ? "warn" : "bad",
    title: `${r.target}  ${r.commit ?? ""}`.trim(), desc: [r.ts, r.message].filter(Boolean).join("  ·  "), badge: pill(r.result, RESULT[r.result] ?? "dim") })));
}
