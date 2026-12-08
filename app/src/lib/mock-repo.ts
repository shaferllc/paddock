/** Canned `paddock repo` for the browser preview and Playwright. Nothing runs. */
import type { Row } from "./api";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const trusted = new Set<string>();

export const repoActions = (_site: string) => [{ name: "test", command: "php artisan test" }, { name: "sync-staging", command: "./scripts/sync-staging.sh" }];

export const siteDoctor = (site: string) => ({ title: `paddock doctor ${site}`, checks: [
  { id: "site.service.redis", category: "Sites", title: "redis", status: "fail", detail: "needed and not running", fix: { label: "Start", command: "paddock service start redis" } },
  { id: "vendor.missing", category: "Sites", title: site, status: "warn", detail: "Composer dependencies are not installed", fix: { label: "Fix", command: `paddock health ${site} --fix` } },
] });

const workers: Record<string, Row[]> = {};
const workersOf = (site: string) => (workers[site] ??= [{ name: "ssr", source: "paddock.toml", command: "php artisan inertia:start-ssr", on: false, running: false }]);
export const workerJson = (site: string) => ({ workers: workersOf(site) });
export function workerRun(args: string[]) {
  const [, verb, site, name] = args;
  if (verb === "logs") return "Ready.";
  const list = workersOf(site);
  if (verb === "add") list.push({ name, source: "you", command: args[args.length - 1], on: false, running: false });
  else if (verb === "stripe") list.push({ name: "stripe", source: "stripe", command: `stripe listen --forward-to https://${site}.test/stripe/webhook`, on: true, running: true });
  else if (verb === "remove") workers[site] = list.filter((w) => w.name !== name);
  else { const w = list.find((x) => x.name === name); if (w) w.on = w.running = verb !== "off"; }
  return "ok";
}

const STEPS: Record<string, string[]> = {
  clone: ["git clone", "composer install --no-interaction", "php artisan migrate --seed --force", "paddock secure"],
  setup: ["composer install --no-interaction", "npm install", "php artisan migrate --force", "paddock secure"],
  start: ["paddock service start postgres", "paddock dev on", "paddock queue on"],
  stop: ["paddock dev off", "paddock queue off"],
  update: ["git pull --ff-only", "composer install --no-interaction", "php artisan migrate --force"],
  reset: ["paddock snapshot create", "php artisan migrate:fresh --seed --force"],
  action: ["php artisan test"],
};

export async function repoStream(args: string[], on: (e: Row) => void, opts: { signal?: AbortSignal } = {}): Promise<number> {
  const verb = args[1];
  const dashes = args.indexOf("--");
  const url = dashes > 0 ? args[dashes + 1] : "";
  if (verb === "clone" && !/^(https:\/\/|ssh:\/\/|[\w.-]+@[\w.-]+:)/.test(url)) {
    on({ event: "fail", stage: "preflight", message: `not a usable git URL: "${url}"`, completed: [] });
    return 1;
  }
  const key = args.filter((a, i) => a !== "--approve" && args[i - 1] !== "--approve" && a !== "--json" && a !== "--yes")[2] ?? verb;
  const steps = (STEPS[verb] ?? []).map((command, i) => ({ id: `s${i}`, label: command, command }));
  if (verb !== "stop" && !args.includes("--approve") && !trusted.has(key)) {
    await sleep(200);
    on({ event: "confirm", approve: "mock-token", steps, notes: [], rerun: args.filter((a) => a !== "--json"),
      repos: [{ dir: `/Users/tom/Projects/${verb === "clone" ? "app" : key}`, commands: [{ source: "composer.json scripts.post-install-cmd", command: "@php artisan package:discover" }, { source: "paddock.toml [actions] test", command: "php artisan test" }] }] });
    return 1;
  }
  trusted.add(key);
  on({ event: "plan", name: key, steps });
  for (const [i, s] of steps.entries()) {
    if (opts.signal?.aborted) return -1;
    on({ event: "start", id: s.id, label: s.label, index: i + 1, total: steps.length });
    await sleep(250);
    on({ event: "output", id: s.id, line: `$ ${s.command}` });
    on({ event: "done", id: s.id });
  }
  on({ event: "finished", name: key, message: `${verb} finished.` });
  return 0;
}
