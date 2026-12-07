import { STEPS, type Step } from "./walkthrough-steps";
import { loadSaved, saveToDisk, type CheckResult } from "../lib/walkthrough-api";

export type Verdict = "pass" | "fail" | "skip";
export type Rating = "looks" | "works" | "useful";
export interface StepState {
  result?: Verdict; notes?: string; looks?: number; works?: number; useful?: number;
  /** Last automatic check (all of the step's checks combined). */
  check?: CheckResult & { at: number };
}
export interface WalkState { v: 1; updated: number; current: string; steps: Record<string, StepState> }

const KEY = "paddock.walkthrough.v1";
const MAX_NOTES = 2000;

export const blank = (): WalkState => ({ v: 1, updated: 0, current: STEPS[0].id, steps: {} });

/** Tolerant: a hand-edited or older file never breaks the screen. */
export function sanitize(raw: unknown): WalkState | null {
  if (!raw || typeof raw !== "object") return null;
  const r = raw as any;
  const out = blank();
  out.updated = Number(r.updated) || 0;
  if (typeof r.current === "string" && STEPS.some((s) => s.id === r.current)) out.current = r.current;
  for (const s of STEPS) {
    const x = r.steps?.[s.id];
    if (!x || typeof x !== "object") continue;
    const rate = (n: unknown) => (Number.isInteger(n) && (n as number) >= 1 && (n as number) <= 5 ? (n as number) : undefined);
    const c = x.check;
    out.steps[s.id] = {
      result: x.result === "pass" || x.result === "fail" || x.result === "skip" ? x.result : undefined,
      notes: typeof x.notes === "string" ? x.notes.slice(0, MAX_NOTES) : undefined,
      looks: rate(x.looks), works: rate(x.works), useful: rate(x.useful),
      check: c && typeof c.pass === "boolean" ? { pass: c.pass, skipped: c.skipped === true, expected: String(c.expected ?? "").slice(0, 400), observed: String(c.observed ?? "").slice(0, 400), at: Number(c.at) || 0 } : undefined,
    };
  }
  return out;
}

function fromLocal(): WalkState | null {
  try { return sanitize(JSON.parse(localStorage.getItem(KEY) ?? "null")); } catch { return null; }
}

/** The newer of what the browser and the results file remember. */
export async function loadState(): Promise<WalkState> {
  const local = fromLocal();
  let disk: WalkState | null = null;
  try { const t = await loadSaved(); disk = t ? sanitize(JSON.parse(t)) : null; } catch { /* unreadable file: ignore */ }
  return [local, disk].filter(Boolean).sort((a, b) => b!.updated - a!.updated)[0] ?? blank();
}

let timer: number | undefined;
export function persist(s: WalkState) {
  s.updated = Date.now();
  const text = JSON.stringify(s);
  try { localStorage.setItem(KEY, text); } catch { /* private window: still saved to disk below */ }
  clearTimeout(timer);
  timer = window.setTimeout(() => { saveToDisk(text); }, 400);
}

export function clearState() {
  try { localStorage.removeItem(KEY); } catch { /* ignore */ }
  clearTimeout(timer);
}

export const stepState = (s: WalkState, id: string): StepState => (s.steps[id] ??= {});

export interface Tally { total: number; done: number; pass: number; fail: number; skip: number; verified: number; checked: number }
export function tally(s: WalkState, steps: Step[] = STEPS): Tally {
  const t: Tally = { total: steps.length, done: 0, pass: 0, fail: 0, skip: 0, verified: 0, checked: 0 };
  for (const st of steps) {
    const x = s.steps[st.id];
    if (x?.result) { t.done++; t[x.result]++; }
    if (x?.check && !x.check.skipped) { t.checked++; if (x.check.pass) t.verified++; }
  }
  return t;
}

const cell = (t: string) => t.replace(/\|/g, "\\|").replace(/\s*\n\s*/g, " ").trim();

export function checkLabel(step: Step, x?: StepState): string {
  if (!step.checks.length) return "no automatic check";
  if (!x?.check) return "not run";
  return x.check.pass ? "verified" : x.check.skipped ? `skipped: ${x.check.observed}` : `failed: ${x.check.observed}`;
}

/** Markdown ready to paste into feedback. */
export function buildReport(s: WalkState, now = new Date()): string {
  const t = tally(s);
  const rows = STEPS.map((st) => {
    const x = s.steps[st.id] ?? {};
    const n = (v?: number) => (v ? String(v) : "-");
    return `| ${cell(st.tool)} | ${cell(checkLabel(st, x))} | ${x.result ?? "-"} | ${n(x.looks)} | ${n(x.works)} | ${n(x.useful)} | ${cell(x.notes ?? "")} |`;
  });
  return [
    "# Paddock debug tools walkthrough",
    "",
    `${now.toISOString().slice(0, 16).replace("T", " ")} UTC · ${t.done} of ${t.total} steps rated (${t.pass} pass, ${t.fail} fail, ${t.skip} skip) · ${t.verified} of ${t.checked} automatic checks verified`,
    "",
    "| Tool | Check | Result | Looks | Works | Useful | Notes |",
    "|---|---|---|---|---|---|---|",
    ...rows,
    "",
  ].join("\n");
}
