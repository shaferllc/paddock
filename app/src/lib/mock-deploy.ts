/* Dev-only fixtures for `paddock deploy`. Shapes mirror the real `--json` output (see the
 * deploy-* goldens in tests/contracts). `beacon` has two targets: production (ready) and
 * staging (a dirty working tree blocks it). Every other site has none.
 * A confirmed run appends to history; a dry run never does. */
import { DplError, type Row } from "./api";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const fail = (m: string) => new DplError(m);

const PROVIDERS = [{ id: "dply", label: "dply" }, { id: "dply-edge", label: "dply Edge" }];
const TARGETS: Record<string, Row[]> = {
  beacon: [
    { name: "production", provider: "dply-edge", provider_label: "dply Edge", remote: "beacon-prod", branch: "main", signed_in: true },
    { name: "staging", provider: "dply", provider_label: "dply", remote: "beacon-staging", branch: "develop", signed_in: true },
  ],
  harbor: [{ name: "production", provider: "dply", provider_label: "dply", remote: "harbor", signed_in: false }],
};
export const deployRecords: Row[] = [
  { ts: "2026-12-02T18:20:11Z", site: "beacon", target: "production", provider: "dply-edge", remote: "beacon-prod", branch: "main", commit: "9f3c2ab", result: "succeeded", deployment_id: "dep_41", duration_ms: 41200, user: "tom", message: "status: live" },
  { ts: "2026-12-01T09:02:44Z", site: "beacon", target: "staging", provider: "dply", remote: "beacon-staging", branch: "develop", commit: "c01d9e4", result: "failed", deployment_id: "dep_17", duration_ms: 9000, user: "tom", message: "status: failed" },
];

const check = (id: string, label: string, status: string, detail: string) => ({ id, label, status, detail });
function plan(site: string, t: Row): Row {
  const dirty = t.name === "staging";
  const checks = [
    check("git.repo", "Git repository", "ok", `on \`${t.branch ?? "main"}\` at 9f3c2ab`),
    dirty ? check("git.clean", "Clean working tree", "fail", "3 files with uncommitted changes. Commit them: the platform deploys what is pushed, not your working tree.") : check("git.clean", "Clean working tree", "ok", "working tree is clean"),
    check("git.pushed", "Pushed", "ok", "up to date with origin/main"),
    check("build", "Build", "ok", "package.json `build` (the platform runs its own build; Paddock doesn't)"),
    check("env", "Environment keys", "warn", "1 key(s) set locally but not on the remote: MAIL_FROM_ADDRESS. Names only; no values were read or sent."),
  ];
  const pins = t.provider === "dply-edge";
  return {
    site, provider_label: t.provider_label, branch: t.branch ?? null, commit: pins ? "9f3c2ab" : null,
    steps: [`Ask ${t.provider_label} (its default host) to deploy \`${t.remote}\`${pins ? ` from branch \`${t.branch}\` at commit 9f3c2ab` : " from the branch configured on the platform"}.`,
      "The platform builds what is pushed to git, not your working tree.", "Nothing else runs on this machine, and no .env values are sent."],
    blocked: dirty, preflight: { ok: !dirty, checks }, target: { name: t.name, provider: t.provider, remote: t.remote, branch: t.branch },
  };
}

const flag = (args: string[], f: string) => (args.includes(f) ? args[args.indexOf(f) + 1] : undefined);
function target(args: string[]): { site: string; t: Row } {
  const site = flag(args, "--site") ?? "";
  const ts = TARGETS[site] ?? [];
  const t = flag(args, "--to") ? ts.find((x) => x.name === flag(args, "--to")) : ts[0];
  if (!t) throw fail(`no target named \`${flag(args, "--to")}\` on ${site}`);
  return { site, t };
}

export async function deployJson(args: string[]): Promise<any> {
  await sleep(120);
  const [, b] = args;
  const site = flag(args, "--site") ?? "";
  switch (b) {
    case "targets": return { site, path: `/Users/tom/Projects/${site}`, pre: null, providers: PROVIDERS, targets: TARGETS[site] ?? [] };
    case "history": return { deploys: deployRecords.filter((r) => r.site === site).slice(0, Number(flag(args, "--limit")) || 20) };
    case "run": { const { site, t } = target(args); return { dry_run: true, confirm_required: true, plan: plan(site, t) }; }
    default: throw fail(`Not available in preview: paddock ${args.join(" ")}`);
  }
}

export async function deployRun(args: string[]): Promise<string> {
  const [, b] = args;
  if (b === "run" && args.includes("--confirm")) {
    const { site, t } = target(args);
    const p = plan(site, t);
    if (p.blocked) throw fail("blocked by preflight (git.clean). Run `paddock deploy preflight` for details.");
    await sleep(500);
    deployRecords.unshift({ ts: new Date().toISOString().replace(/\.\d+Z$/, "Z"), site, target: t.name, provider: t.provider, remote: t.remote, branch: t.branch ?? null, commit: "9f3c2ab", result: "triggered", deployment_id: "dep_42", duration_ms: 420, user: "tom", message: "status: queued" });
    return JSON.stringify({ dry_run: false, deployed: true, result: "triggered", deployment_id: "dep_42", status: "queued", url: null, duration_ms: 420, log_tail: null, plan: p });
  }
  throw fail(`Not available in preview: paddock ${args.join(" ")}`);
}
