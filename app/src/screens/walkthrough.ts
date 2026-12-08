import "./walkthrough.css";
import { h, btn, pill, card, heroHead, dialog, confirmDialog, copy, toast } from "../lib/dom";
import { icon } from "../lib/icons";
import { openTool, friendly } from "../lib/api";
import { app } from "../lib/ctx";
import { registerCommands, type Cmd } from "../lib/palette";
import { startTour } from "./tour";
import { walkAction, walkCheck, type ActionResult, type CheckResult } from "../lib/walkthrough-api";
import type { Screen } from "../lib/types";
import { SECTIONS, STEPS, type Step, type StepAction } from "./walkthrough-steps";
import { blank, buildReport, clearState, loadState, persist, stepState, tally, type Rating, type Verdict, type WalkState } from "./walkthrough-state";

/** Last action message per step. Not saved: it describes this session only. */
const lastAction = new Map<string, ActionResult>();
const RATINGS: { key: Rating; label: string }[] = [{ key: "looks", label: "Looks" }, { key: "works", label: "Works" }, { key: "useful", label: "Useful" }];

/** Run a step's checks together: every one must pass; the observed text names which didn't. */
async function runStepChecks(step: Step): Promise<CheckResult | null> {
  if (!step.checks.length) return null;
  const rs = await Promise.all(step.checks.map((id) => walkCheck(id)));
  return {
    pass: rs.every((r) => r.pass),
    skipped: !rs.every((r) => r.pass) && rs.every((r) => r.pass || r.skipped),
    expected: rs.map((r) => r.expected).join("; "),
    observed: rs.map((r) => r.observed).join("; "),
  };
}

async function walkthroughScreen(): Promise<Node> {
  let state: WalkState = await loadState();
  const root = h("div", {});
  const progressEl = h("section", { class: "card wt-progress", "aria-label": "Overall progress" });
  const railEl = h("nav", { class: "wt-rail", "aria-label": "Walkthrough steps" });
  const mainEl = h("div", { class: "wt-main" });
  const cur = () => STEPS.find((s) => s.id === state.current) ?? STEPS[0];
  const idx = () => STEPS.findIndex((s) => s.id === cur().id);

  const save = () => persist(state);
  const go = (id: string) => { state.current = id; save(); paintRail(); paintCard(); mainEl.scrollIntoView({ block: "nearest" }); };
  const move = (d: number) => go(STEPS[Math.min(STEPS.length - 1, Math.max(0, idx() + d))].id);
  const mark = (v: Verdict) => { const x = stepState(state, cur().id); x.result = x.result === v ? undefined : v; save(); paintRail(); paintCard(); };

  /* ---- progress ---- */
  function paintProgress() {
    const t = tally(state);
    const pct = Math.round((t.done / t.total) * 100);
    progressEl.replaceChildren(
      h("div", { class: "top" }, h("b", { "data-testid": "wt-count" }, `${t.done} of ${t.total} steps`), h("span", { class: "dim" }, `${pct}% done`), h("span", { class: "grow" }),
        pill(`${t.pass} pass`, t.pass ? "ok" : "dim"), pill(`${t.fail} fail`, t.fail ? "bad" : "dim"), pill(`${t.skip} skip`, "dim"),
        pill(`${t.verified}/${t.checked} verified`, t.checked && t.verified === t.checked ? "ok" : t.checked ? "warn" : "dim")),
      h("div", { class: "meter", role: "progressbar", "aria-valuemin": "0", "aria-valuemax": String(t.total), "aria-valuenow": String(t.done), "aria-label": "Walkthrough progress" }, h("i", { style: `width:${pct}%` })));
  }

  /* ---- rail ---- */
  function paintRail() {
    paintProgress();
    railEl.replaceChildren(...SECTIONS.map((sec) => {
      const steps = STEPS.filter((s) => s.section === sec.id);
      const t = tally(state, steps);
      return h("div", {}, h("h3", {}, h("span", {}, `${sec.id}  ${sec.title}`), h("span", {}, `${t.done}/${t.total}`)),
        ...steps.map((s) => {
          const x = state.steps[s.id];
          return h("button", { type: "button", class: "wt-step", "data-testid": `wt-step-${s.id}`, "aria-current": s.id === state.current ? "step" : null, onclick: () => go(s.id) },
            h("span", { class: `wt-mark ${x?.result ?? ""}`, "aria-label": x?.result ?? "not done" }, x?.result === "pass" ? icon("check", 10) : x?.result === "fail" ? icon("x", 10) : x?.result === "skip" ? "–" : null),
            h("span", { class: "nm" }, s.tool),
            x?.check ? h("i", { class: `wt-ver ${x.check.pass ? "" : x.check.skipped ? "skip" : "no"}`, title: x.check.pass ? "Verified automatically" : x.check.skipped ? "Automatic check skipped" : "Automatic check failed", role: "img", "aria-label": x.check.pass ? "verified" : x.check.skipped ? "check skipped" : "check failed" }) : null);
        }));
    }));
  }

  /* ---- step card ---- */
  function paintCard() {
    const step = cur(), x = stepState(state, step.id), sec = SECTIONS.find((s) => s.id === step.section)!;
    const out = h("div", { class: "wt-out", "aria-live": "polite" });
    const paintOut = () => {
      const a = lastAction.get(step.id);
      out.replaceChildren(
        ...(a ? [h("div", { class: `wt-note ${a.ok ? "ok" : a.skipped ? "" : "bad"}`, "data-testid": "wt-action-msg" }, icon(a.ok ? "check" : "alert", 15), h("span", {}, a.message))] : []),
        ...(x.check ? [h("div", { class: `wt-note ${x.check.pass ? "ok" : x.check.skipped ? "" : "bad"}`, "data-testid": "wt-check-msg" }, icon(x.check.pass ? "check" : "alert", 15),
          h("span", {}, h("b", {}, x.check.pass ? "Verified. " : x.check.skipped ? "Skipped. " : "Not verified. "), x.check.pass ? `Saw ${x.check.observed}.` : x.check.skipped ? x.check.observed : `Expected ${x.check.expected}; saw ${x.check.observed}.`))] : []));
    };
    const runAction = async (a: StepAction) => {
      const r = await walkAction(a.id, a.arg);
      lastAction.set(step.id, r); paintOut();
      if (!r.ok) toast(r.message, r.skipped ? "info" : "bad");
    };
    const doOpen = async () => { try { await openTool(step.openTool!); } catch (e) { toast(friendly(e).message, "bad"); } };
    const doCheck = async () => {
      const r = await runStepChecks(step);
      if (r) { x.check = { ...r, at: Date.now() }; save(); paintRail(); paintOut(); }
    };
    const runBtn = btn("Run check", doCheck, { icon: "refresh" });
    runBtn.dataset.testid = "wt-run-check";
    const stars = (key: Rating) => h("div", { class: "wt-stars", role: "group", "aria-label": `${key} rating` },
      [1, 2, 3, 4, 5].map((n) => h("button", { type: "button", "aria-pressed": String(x[key] === n), "aria-label": `${key} ${n} of 5`, "data-testid": `wt-${key}-${n}`,
        onclick: (e: MouseEvent) => { x[key] = x[key] === n ? undefined : n; save(); (e.currentTarget as HTMLElement).parentElement!.querySelectorAll("button").forEach((b, i) => b.setAttribute("aria-pressed", String(x[key] === i + 1))); } }, String(n))));
    const notes = h("textarea", { class: "wt-textarea", "data-testid": "wt-notes", "aria-label": "Notes", placeholder: "What looked wrong, felt slow, or was missing?", maxlength: "2000",
      oninput: () => { x.notes = (notes as HTMLTextAreaElement).value; save(); } }) as HTMLTextAreaElement;
    notes.value = x.notes ?? "";
    const verdict = (v: Verdict, label: string, key: string) => h("button", { type: "button", "aria-pressed": String(x.result === v), "data-testid": `wt-${v}`, onclick: () => mark(v) }, label, h("span", { class: "dimmer", style: "margin-left:4px" }, key));

    paintOut();
    mainEl.replaceChildren(
      card(h("div", { class: "wt-card", "data-testid": "wt-card" },
        h("div", {},
          h("div", { class: "eyebrow" }, `${sec.id} · ${sec.title}`, h("span", { class: "grow" }), h("span", {}, `Step ${idx() + 1} of ${STEPS.length}`)),
          h("h2", { style: "margin-top:6px" }, step.tool, h("span", { class: "dim", style: "font-weight:500" }, `  ${step.title}`)),
          h("p", { class: "dim", style: "margin:6px 0 0;max-width:64ch" }, step.why)),
        h("div", { class: "wt-cols" },
          h("div", { class: "wt-col" }, h("h4", {}, "Do"), h("ol", { "data-testid": "wt-do" }, step.do.map((t) => h("li", {}, t)))),
          h("div", { class: "wt-col" }, h("h4", {}, "Expect"), h("ul", { "data-testid": "wt-expect" }, step.expect.map((t) => h("li", {}, t))))),
        h("div", { class: "wt-btns" },
          ...step.actions.map((a, i) => btn(a.label, () => runAction(a), { icon: "play", kind: i === 0 ? "soft" : "ghost", title: i === 0 ? "Set up demo data" : undefined })),
          step.actions.length ? h("span", { class: "dimmer", style: "padding:0 4px" }, "·") : null,
          step.openTool ? btn("Open tool", doOpen, { icon: "external", kind: "primary" }) : null,
          step.checks.length ? runBtn : h("span", { class: "dimmer" }, "No automatic check for this one; judge it by eye.")),
        out)),
      card(h("div", { class: "wt-card" },
        h("div", { class: "wt-nav" },
          h("div", { class: "seg", role: "group", "aria-label": "Result" }, verdict("pass", "Pass", "p"), verdict("fail", "Fail", "f"), verdict("skip", "Skip", "s")),
          h("div", { class: "wt-rate" }, RATINGS.map((r) => h("div", { class: "grp" }, h("span", { class: "lbl" }, r.label), stars(r.key))))),
        notes,
        h("div", { class: "wt-nav" },
          btn("Previous", () => move(-1), { icon: "chevron", kind: "ghost", disabled: idx() === 0, aria: "Previous step" }),
          h("span", { class: "wt-foot" }, h("span", {}, "j next"), h("span", {}, "k previous"), h("span", {}, "p pass"), h("span", {}, "f fail"), h("span", {}, "s skip")),
          btn("Next", () => move(1), { icon: "arrow", kind: "primary", disabled: idx() === STEPS.length - 1, aria: "Next step" })))));
  }

  /* ---- header actions ---- */
  async function runAll(seed = false) {
    const rows: { step: Step; r: CheckResult | null }[] = [];
    const body = h("div", {}, h("p", { class: "dim" }, "Running checks..."));
    dialog({ title: "Run all checks", sub: "Each check reads the daemon's own feeds. A pass means the data is there; you still judge how it looks and feels.", body, wide: true });
    const setup: string[] = [];
    if (seed) {
      const done = new Set<string>();
      // The load test floods the daemon's bounded event buffers, so it goes first; later seeds then survive to be checked.
      const acts = STEPS.flatMap((st) => st.actions).filter((a) => !a.manual);
      acts.sort((x, y) => Number(y.id === "loadtest_run") - Number(x.id === "loadtest_run"));
      // Linking comes first: the seeds act on linked demo sites. The Rust live test mirrors this order.
      for (const a of [{ id: "link_demos", label: "Link demo sites" } as StepAction, ...acts]) {
        const key = `${a.id}:${a.arg ?? ""}`;
        if (done.has(key)) continue;
        done.add(key);
        body.replaceChildren(h("p", { class: "dim" }, `Setting up: ${a.label}...`));
        const r = await walkAction(a.id, a.arg);
        setup.push(`${r.ok ? "ok" : r.skipped ? "SKIP" : "FAILED"}  ${a.label}: ${r.message}`);
      }
    }
    body.replaceChildren(h("p", { class: "dim" }, "Running checks..."));
    for (const step of STEPS) {
      const r = await runStepChecks(step);
      rows.push({ step, r });
      if (r) stepState(state, step.id).check = { ...r, at: Date.now() };
    }
    save(); paintRail(); paintCard();
    const checked = rows.filter((x) => x.r && !x.r.skipped), good = checked.filter((x) => x.r!.pass).length;
    const skipped = rows.filter((x) => x.r?.skipped).length, manual = rows.filter((x) => !x.r).length;
    const text = [`Paddock walkthrough: ${good} of ${checked.length} checks passed, ${skipped} skipped, ${manual} manual`, "",
      ...(setup.length ? ["Setup:", ...setup, ""] : []), "Checks:",
      ...rows.map(({ step, r }) => !r ? `MANUAL  ${step.tool}` : r.skipped ? `SKIP  ${step.tool}: ${r.observed}` : `${r.pass ? "PASS" : "FAIL"}  ${step.tool}: expected ${r.expected}; saw ${r.observed}`)].join("\n");
    body.replaceChildren(
      btn("Copy all results", () => copy(text, "Results copied"), { icon: "copy", kind: "primary" }),
      h("p", { "data-testid": "wt-summary-line", style: "margin:0 0 12px" }, h("b", {}, `${good} of ${checked.length} checks passed`), `  ·  ${skipped} skipped  ·  ${manual} steps have no automatic check`),
      h("table", { class: "wt-table", "data-testid": "wt-summary" },
        h("thead", {}, h("tr", {}, h("th", {}, "Tool"), h("th", {}, "Check"), h("th", {}, "Saw"))),
        h("tbody", {}, rows.map(({ step, r }) => h("tr", { "data-testid": `wt-sum-${step.id}` },
          h("td", {}, step.tool),
          h("td", {}, !r ? pill("manual", "dim") : r.skipped ? pill("skipped", "warn") : pill(r.pass ? "verified" : "failed", r.pass ? "ok" : "bad")),
          h("td", { class: "obs" }, r ? (r.pass || r.skipped ? r.observed : `Expected ${r.expected}; saw ${r.observed}`) : "Judge by eye"))))));
  }
  async function link() {
    const r = await walkAction("link_demos");
    toast(r.message, r.ok ? "ok" : "bad");
  }
  const reset = async () => {
    if (!(await confirmDialog({ title: "Reset the walkthrough?", message: "This clears every result, rating and note, here and in the saved results file.", confirm: "Reset", danger: true }))) return;
    state = blank(); clearState(); persist(state); lastAction.clear(); paintRail(); paintCard();
    toast("Walkthrough reset", "info");
  };
  const copyReport = () => copy(buildReport(state), "Report copied");

  /* ---- keyboard ---- */
  const onKey = (e: KeyboardEvent) => {
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const t = e.target as HTMLElement | null;
    if (t && (/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName) || t.isContentEditable)) return;
    if (document.querySelector("dialog[open]")) return;
    const k = e.key.toLowerCase();
    if (k === "j") move(1); else if (k === "k") move(-1);
    else if (k === "p") mark("pass"); else if (k === "f") mark("fail"); else if (k === "s") mark("skip");
    else return;
    e.preventDefault();
  };
  document.addEventListener("keydown", onKey);
  app.onLeave(() => document.removeEventListener("keydown", onKey));

  paintRail(); paintCard();
  root.append(
    heroHead("bug", "Walkthrough", "Try every debug tool once, with a check that the data really arrived. Your results are saved as you go.",
      btn("Guided tour", () => startTour(), { icon: "arrow", kind: "primary", title: "Go through every screen and comment on each. Resumes where you left off." }),
      btn("Set up demo data", link, { icon: "play", kind: "soft", title: "Link every demo-* app under ~/Projects/Apps/paddock-demos" }),
      btn("Set up + run all", () => runAll(true), { icon: "play", kind: "primary", title: "Runs every step's setup button, then every check" }),
      btn("Run all checks", () => runAll(false), { icon: "refresh" }),
      btn("Copy report", copyReport, { icon: "copy" }),
      btn("Reset", reset, { kind: "ghost" })),
    progressEl,
    h("div", { class: "wt" }, railEl, mainEl));
  return root;
}

registerCommands((): Cmd[] => [{ id: "go-walkthrough-copy", label: "Copy walkthrough report", group: "Debug tools", icon: "copy", keywords: "feedback results markdown",
  run: async () => { const s = await loadState(); copy(buildReport(s), "Report copied"); } }]);

export const walkthroughScreens: Screen[] = [
  { id: "walkthrough", title: "Debug walkthrough", home: "debug", tab: "Walkthrough", icon: "bug", keywords: "guided test checklist feedback demo data verify smoke tools", render: walkthroughScreen },
];
