/* Contract tests, mock side: the dev-mode fixtures (src/lib/mock*.ts) must be shaped like what the real
 * CLI emits. The goldens in tests/contracts/*.json are real `paddock <cmd> --json` output, captured by
 * `cargo test -p paddockd --test contract` (see crates/paddockd/tests/contract.rs). For each one, the
 * matching mockJson(...) answer must have at least the same keys, with the same JSON types, so a mock
 * can't quietly drift from reality (and a screen built against the mock keeps working against the CLI).
 *
 * Runs in plain node: no browser, no dev server needed (Playwright starts one anyway; it is unused here).
 * To refresh the goldens after a CLI change: `UPDATE_CONTRACTS=1 cargo test -p paddockd --test contract`. */
import { test, expect } from "@playwright/test";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const DIR = join(dirname(fileURLToPath(import.meta.url)), "contracts");
const golden = (name: string): any => JSON.parse(readFileSync(join(DIR, `${name}.json`), "utf8"));

/* ---- shapes (the same rules as crates/paddockd/tests/contract.rs) ----------------------------- */
const kind = (v: any) => (v === null ? "null" : Array.isArray(v) ? "array" : typeof v);
/** Free-form maps: only "is an object" is part of the contract. */
const OPAQUE = new Set(["env"]);

/** Keep only what both have: keys in both, the non-null side of a null. */
function common(a: any, b: any): any {
  if (a === null) return b;
  if (b === null) return a;
  if (kind(a) === "object" && kind(b) === "object") {
    const o: any = {};
    for (const k of Object.keys(a)) if (k in b) o[k] = common(a[k], b[k]);
    return o;
  }
  if (Array.isArray(a) && Array.isArray(b)) return a.length && b.length ? [common(a[0], b[0])] : a.length ? a : b;
  return a;
}
/** An array becomes one element holding the shape every element shares. */
function collapse(v: any): any {
  if (Array.isArray(v)) return v.length ? [v.map(collapse).reduce(common)] : [];
  if (kind(v) === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, collapse(x)]));
  return v;
}
/** Every key in `exp` must exist in `act` with the same type. Null on either side, and empty arrays, aren't judged. */
function compat(exp: any, act: any, path: string, errs: string[]) {
  if (exp === null || act === null || exp === undefined) return;
  if (kind(exp) !== kind(act)) { errs.push(`${path}: real CLI gives ${kind(exp)}, mock gives ${kind(act)}`); return; }
  if (kind(exp) === "object") {
    if (OPAQUE.has(path.split(".").pop()!)) return;
    for (const [k, v] of Object.entries(exp)) {
      if (!(k in act)) errs.push(`${path}.${k}: real CLI has it, mock doesn't`);
      else compat(v, act[k], `${path}.${k}`, errs);
    }
  } else if (Array.isArray(exp) && exp.length && act.length) compat(exp[0], act[0], `${path}[]`, errs);
}
function mismatches(real: any, mock: any): string[] {
  const errs: string[] = [];
  compat(collapse(real), collapse(mock), "$", errs);
  return errs;
}

/* ---- the mock, loaded as the app loads it ----------------------------------------------------- */
let mock: typeof import("../src/lib/mock");
test.beforeAll(async () => {
  // mock.ts reads the query string at import time; a plain node run has none.
  (globalThis as any).location = { search: "" };
  mock = await import("../src/lib/mock");
});

/** golden file -> how to make the mock answer the same question. `before` sets the mock's state up first. */
type Case = { args: string[]; before?: string[][]; mockOnly?: string[] };
/** Keys the mock may carry that this golden doesn't: ones the real CLI only emits in some states
 * (the golden is one snapshot of one state). Anything else the mock invents is a guess the UI could come to depend on. */
const OPTIONAL_FIX = "$.sites[].findings[].fix";
const UPDATE_STATES = ["$.latest", "$.url", "$.published_at", "$.notes", "$.install", "$.error"];
const CASES: Record<string, Case> = {
  sites: { args: ["sites"] },
  health: { args: ["health"], mockOnly: [OPTIONAL_FIX] },
  "health-site": { args: ["health", "harbor"], mockOnly: [OPTIONAL_FIX] },
  "health-fix": { args: ["health", "harbor", "--fix"], mockOnly: [OPTIONAL_FIX, "$.applied[]"] },
  "queue-status": { args: ["queue", "status"] },
  "queue-failed": { args: ["queue", "failed", "beacon"] },
  "schedule-status": { args: ["schedule", "status", "beacon"] },
  reverb: { args: ["reverb"] },
  "reverb-on": { args: ["reverb"] },
  "env-list": { args: ["env", "list"] },
  "env-use-dry-run": { args: ["env", "use", "ci-parity", "beacon", "--dry-run"] },
  wire: { args: ["wire", "beacon"] },
  "requests-status": { args: ["requests", "status"] },
  "requests-list": { args: ["requests", "list", "beacon", "-n", "50"], before: [["requests", "on", "beacon"]] },
  "requests-show": { args: ["requests", "show", "beacon", "5"], before: [["requests", "on", "beacon"]] },
  "requests-replay": { args: ["requests", "replay", "beacon", "3"], before: [["requests", "on", "beacon"]] },
  device: { args: ["device"], before: [["device", "on"]] },
  "device-off": { args: ["device"], before: [["device", "off"]] },
  "snapshot-list": { args: ["snapshot", "list"] },
  "template-list": { args: ["template", "list"] },
  "import-setup": { args: ["import-setup", "setup.toml"] },
  "import-setup-apply": { args: ["import-setup", "setup.toml", "--apply"] },
  history: { args: ["history", "--since", "24h"] },
  "update-check": { args: ["update", "check"], mockOnly: UPDATE_STATES },
  "update-channel": { args: ["update", "channel"] },
  changelog: { args: ["changelog"] },
  proxies: { args: ["proxies"] },
  tld: { args: ["tld"] },
  share: { args: ["share"] },
  "mcp-status": { args: ["mcp", "status"] },
  "deploy-targets": { args: ["deploy", "targets", "--site", "beacon"] },
  "deploy-run-plan": { args: ["deploy", "run", "--site", "beacon", "--to", "production"] },
  "deploy-history": { args: ["deploy", "history", "--site", "beacon"] },
  "worktree-list": { args: ["worktree", "list", "--site", "beacon"] },
  "valet-list": { args: ["valet", "list"] },
  "import-herd": { args: ["import", "herd"] },
  "import-valet": { args: ["import", "valet"] },
  php: { args: ["php"] },
  "php-available": { args: ["php", "available"] },
  "php-ext-available": { args: ["php", "ext-available", "8.4"] },
  node: { args: ["node"] },
  adapters: { args: ["adapters"] },
  "runtime-list": { args: ["runtime", "list"] },
  "runtime-which": { args: ["runtime", "which", "--site", "fathom"] },
  fpm: { args: ["fpm"] },
  octane: { args: ["octane"] },
  dev: { args: ["dev"] },
  xdebug: { args: ["xdebug"] },
  profile: { args: ["profile"] },
  preload: { args: ["preload"] },
  "mail-list": { args: ["mail", "list"] },
  "mail-mailboxes": { args: ["mail", "mailboxes"] },
  "mail-show": { args: ["mail", "show", "17945968" + "11-11"] },
  "sms-list": { args: ["sms", "list"] },
  "sms-show": { args: ["sms", "show", "179459684000-4"] },
  "sms-config": { args: ["sms", "config"] },
  doctor: { args: ["doctor"] },
  services: { args: ["services"] },
  "service-versions": { args: ["service", "versions"] },
  "service-catalog": { args: ["service", "catalog", "postgres"] },
  "service-connection": { args: ["service", "connection", "postgres-17"] },
  "service-backups": { args: ["service", "backups", "postgres-17"] },
  "new-dry-run": { args: ["new", "contract-probe", "--dry-run"] },
  "workflow-status": { args: ["workflow", "status", "beacon", "--no-probe"] },
};

test("every golden fixture is covered by a case here", () => {
  const files = readdirSync(DIR).filter((f) => f.endsWith(".json")).map((f) => f.replace(/\.json$/, "")).sort();
  expect(files.filter((f) => !(f in CASES)), "golden files with no mock case (add one to CASES)").toEqual([]);
});

for (const [name, c] of Object.entries(CASES)) {
  test(`mock matches the real CLI: ${name}`, async () => {
    let real: any;
    try { real = golden(name); } catch { test.skip(true, `no golden for ${name} (the contract run skipped it on this machine)`); return; }
    for (const b of c.before ?? []) await mock.mockRun(b);
    const got = await mock.mockJson(c.args);
    const errs = mismatches(real, got);
    // And the other direction: keys the mock invents that the real CLI never sent.
    const extra: string[] = [];
    compat(collapse(got), collapse(real), "$", extra);
    const invented = extra.filter((e) => !(c.mockOnly ?? []).some((p) => e.startsWith(`${p}:`))).map((e) => e.replace("real CLI has it, mock doesn't", "only the mock has it"));
    expect(errs, `mock \`paddock ${c.args.join(" ")} --json\` drifted from the real output (tests/contracts/${name}.json)`).toEqual([]);
    expect(invented, `mock \`paddock ${c.args.join(" ")} --json\` has keys the real CLI doesn't emit (tests/contracts/${name}.json). Remove them, or list them in mockOnly if the CLI emits them only in some states`).toEqual([]);
  });
}
