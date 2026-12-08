import { invoke } from "@tauri-apps/api/core";

export type Row = Record<string, any>;
export const IN_TAURI = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** A failure already translated into something a person can read. */
export class DplError extends Error {
  /** `stale`: the running daemon is older than this app and doesn't know the operation. */
  constructor(message: string, public down = false, public raw = "", public stale = false) { super(message); }
}

const DOWN = /could not reach (dpld|paddockd)|isn't serving|is the daemon running|connection refused|no such file or directory.*(dpld|paddockd)\.sock/i;
const STALE = /unknown operation|client is newer than daemon|unknown (?:device|requests|db|queue|schedule|reverb|service|workers?) action|unrecognized subcommand/i;
export function friendly(e: unknown): DplError {
  if (e instanceof DplError) return e;
  const raw = typeof e === "string" ? e : (e as Error)?.message ?? String(e);
  if (DOWN.test(raw)) return new DplError("The background service isn't running.", true, raw);
  if (STALE.test(raw)) return new DplError("Restart Paddock to enable this. The background service is older than the app.", false, raw, true);
  if (/Couldn't find the `(dpl|paddock)` binary/i.test(raw)) return new DplError("The Paddock command-line tool wasn't found. Reinstall the app, or set PADDOCK_BIN.", false, raw);
  let msg = raw.trim().replace(/^error:\s*/i, "").replace(/^daemon error:\s*/i, "");
  // Never surface raw JSON / stack noise.
  if (/^[\[{]/.test(msg)) {
    try { const j = JSON.parse(msg); msg = j.error ?? j.message ?? "Something went wrong."; } catch { msg = "Something went wrong."; }
  }
  msg = msg.split("\n").map((l) => l.trim()).filter(Boolean)[0] ?? "Something went wrong.";
  if (msg.length > 240) msg = msg.slice(0, 237) + "...";
  return new DplError(msg, false, raw);
}

type MockMod = typeof import("./mock");
let mock: MockMod | null = null;
export const isMock = () => mock !== null;

/** Dev only: serve fixtures in plain `vite dev` (no Tauri, no daemon). Tree-shaken from release builds. */
export async function initBackend() {
  if (!IN_TAURI && import.meta.env.DEV) mock = await import("./mock");
}

/** On while the guided tour drives the app: only reads get through, whatever a screen or dialog tries. */
export const guard = { on: false };
const READ_CMDS = new Set(["paddock_json", "dumps_snapshot", "tool_counts", "wp_read"]);
const READ_RUNS = /^(status|version|ping|paths|changelog|logs|mail show|db list|fpm slow|daemon status|go status|rust status|laravel status|resolution$|tinker languages|tinker conn list|tinker history|tinker snippet list|tinker ai key status|reverb logs|queue logs|worker logs|box logs|share logs)( |$)/;
function refuse(cmd: string, args: string[] = []) {
  if (isMock()) (window as any).__calls?.push([cmd, ...args]);
  // A few `--json` calls act (replay, link checks, imports), so reads by name are not enough there.
  const acts = cmd === "paddock_json" && /\b(replay|check-links)\b|--apply|--yes/.test(args.join(" "));
  if (!guard.on || (READ_CMDS.has(cmd) && !acts) || (cmd === "paddock_run" && READ_RUNS.test(args.join(" ")))) return;
  if (isMock()) (window as any).__blocked?.push([cmd, ...args]);
  throw new DplError("The tour only looks. Try that again once the stop has opened.");
}

async function call<T>(cmd: string, payload: Row, mockFn: (m: MockMod) => Promise<T> | T): Promise<T> {
  refuse(cmd, payload.args);
  try {
    if (mock) return await mockFn(mock);
    return await invoke<T>(cmd, payload);
  } catch (e) { throw friendly(e); }
}

/** `dpl <args> --json`, decoded. */
const A = (a: string | string[]) => (typeof a === "string" ? [a] : a);
// Reads are cheap to repeat but not free (each one is a process spawn plus a
// daemon round trip), and screens often ask for the same thing twice in a row:
// the sidebar badge and the page, a drawer and the list behind it. Share one
// in-flight request, and reuse a result for a few seconds. Anything that runs
// a command may have changed state, so it clears the cache.
const JSON_TTL_MS = 4000;
const jsonCache = new Map<string, { at: number; p: Promise<any> }>();
export const invalidate = () => jsonCache.clear();
export const json = <T = any>(args: string | string[]) => {
  const key = A(args).join("\u0000");
  const hit = jsonCache.get(key);
  if (hit && Date.now() - hit.at < JSON_TTL_MS) return hit.p as Promise<T>;
  const p = call<T>("paddock_json", { args: A(args) }, (m) => m.mockJson(A(args)));
  jsonCache.set(key, { at: Date.now(), p });
  // A failure must not be served again; drop it so the next caller retries.
  p.catch(() => { if (jsonCache.get(key)?.p === p) jsonCache.delete(key); });
  return p;
};
/** `dpl <args>`, trimmed stdout. */
const READ_ONLY = new Set(["status", "ping", "version", "logs", "paths", "changelog"]);
export const run = (args: string | string[]) => {
  const reads = READ_ONLY.has(A(args)[0]);
  if (!reads) invalidate();
  const p = call<string>("paddock_run", { args: A(args) }, (m) => m.mockRun(A(args)));
  return reads ? p : p.finally(invalidate);
};
export const toArray = (v: any): Row[] => (Array.isArray(v) ? v : v ? [v] : []);
export const lines = (s: string) => s.split("\n").map((l) => l.trimEnd()).filter((l) => l.trim());

const hasCache = new Map<string, boolean>();
/** Does this dpl build have the subcommand? Hides features the CLI lacks. */
export async function has(name: string): Promise<boolean> {
  if (hasCache.has(name)) return hasCache.get(name)!;
  let ok = false;
  try { ok = mock ? mock.mockHas(name) : await invoke<boolean>("paddock_has", { name }); } catch { ok = false; }
  hasCache.set(name, ok);
  return ok;
}
export async function dpl_path(): Promise<string> {
  try { return mock ? "/usr/local/bin/dpl" : await invoke<string>("paddock_path"); } catch { return "paddock"; }
}
export async function dumpsSnapshot(): Promise<Row[]> {
  return call("dumps_snapshot", {}, (m) => m.mockDumps());
}
/** Open one of the daemon's browser tools (queries, exceptions, ...) in its own window. */
export async function openTool(tool: string): Promise<void> {
  return call("open_tool", { tool }, (m) => m.mockOpenTool(tool));
}
export type ToolCounts = Record<"exceptions" | "webhooks" | "mocks" | "redis", number | null>;
export async function toolCounts(): Promise<ToolCounts> {
  return call("tool_counts", {}, (m) => m.mockToolCounts());
}
export async function runFix(command: string, sudo: boolean, placeholder: boolean) {
  return call<string>("run_fix", { command, sudo, placeholder }, (m) => m.mockRun(command.split(/\s+/).slice(1)));
}

/* ---- daemon health (polled; drives the top-level indicator) ---------------- */
export interface Health { state: "checking" | "up" | "down"; version?: string; uptime?: string; sites?: number; proxy?: string }
let health: Health = { state: "checking" };
const listeners = new Set<(h: Health) => void>();
export const getHealth = () => health;
export function onHealth(fn: (h: Health) => void) { listeners.add(fn); return () => listeners.delete(fn); }
const dur = (s: number) => { const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60); return d ? `${d}d ${h}h` : h ? `${h}h ${m}m` : `${m}m`; };
export async function refreshHealth(): Promise<Health> {
  let next: Health;
  try {
    const t = await run(["status"]);
    const g = (k: string) => new RegExp(`^${k}\\s+(.+)$`, "m").exec(t)?.[1]?.trim();
    const up = Number(/(\d+)s/.exec(g("uptime") ?? "")?.[1]);
    next = { state: "up", version: /(?:paddockd|dpld)\s+(\S+)/.exec(t)?.[1], uptime: Number.isFinite(up) ? dur(up) : undefined, sites: Number(g("sites")) || 0, proxy: g("proxy") };
  } catch (e) {
    next = { state: "down" };
  }
  health = next;
  listeners.forEach((f) => f(next));
  return next;
}
export async function startDaemon() {
  // `dpl start` spawns dpld; the socket takes a few seconds to appear.
  await run(["start"]);
  for (let i = 0; i < 20; i++) {
    if ((await refreshHealth()).state === "up") return;
    await new Promise((r) => setTimeout(r, 1000));
  }
  throw new DplError("It didn't start. Open Settings > Advanced > Health check for details.");
}

/* ---- streaming + native helpers (New site wizard) --------------------------- */
/**
 * Run `paddock <args>` and hand every JSON line it prints to `onEvent`, as it happens.
 * Lines that aren't JSON arrive as `{event:"raw", line}`; stderr as `{event:"stderr", line}`.
 * Resolves with the exit code once the process is gone and every line has been delivered.
 */
export interface StreamOpts { stdin?: string; signal?: AbortSignal; /** Run a validating Tauri command instead of the generic `paddock_stream`. */ native?: { cmd: string; payload: Row } }
export async function stream(args: string[], onEvent: (e: Row) => void, opts: StreamOpts = {}): Promise<number> {
  refuse("paddock_stream", args);
  if (mock) return mock.mockStream(args, onEvent, opts);
  const { listen } = await import("@tauri-apps/api/event");
  const id = `s${Date.now()}${Math.floor(Math.random() * 1e6)}`;
  let finish: (code: number) => void = () => {};
  const done = new Promise<number>((r) => (finish = r));
  const un = await listen<Row>("paddock-stream", (ev) => {
    const p = ev.payload;
    if (p.id !== id) return;
    if (p.done) { finish(p.code ?? -1); return; }
    if (p.stderr) { onEvent({ event: "stderr", line: p.line }); return; }
    try { onEvent(JSON.parse(p.line)); } catch { onEvent({ event: "raw", line: p.line }); }
  });
  try {
    opts.signal?.addEventListener("abort", () => { invoke("paddock_cancel", { id }).catch(() => {}); }, { once: true });
    invoke<number>(opts.native?.cmd ?? "paddock_stream", opts.native ? { id, ...opts.native.payload } : { id, args, stdin: opts.stdin ?? null }).catch((e) => { onEvent({ event: "fail", message: friendly(e).message, completed: [], remaining: [] }); finish(-1); });
    return await done;
  } finally { un(); }
}
/* ---- WordPress panel: every one of these is validated again in Rust (app/src-tauri) ----------- */
/** `paddock wp import <site> <file> [--from URL]`, progress line by line. */
export const wpImport = (site: string, file: string, from: string | undefined, onEvent: (e: Row) => void) =>
  stream(["wp", "import", site, file, ...(from ? ["--from", from] : [])], onEvent, { native: { cmd: "wp_import", payload: { site, file, from: from || null } } }).finally(invalidate);
/** One read-only wp-cli command (allow-listed in Rust). */
export const wpRead = (site: string, line: string) => call<string>("wp_read", { site, line }, (m) => m.mockWpRead(site, line));
/** A named, acting wp-cli command (allow-listed in Rust, and the caller has already asked the person). */
export const wpAct = (site: string, action: "plugin-update-all") => call<string>("wp_act", { site, action }, (m) => m.mockWpAct(site, action)).finally(invalidate);
export const openWpAdmin = (url: string) => call<void>("open_wp_admin", { url }, (m) => m.mockWpAdmin(url));
/** Native picker for a .sql / .sql.gz dump. `null` when cancelled. */
export const pickDump = () => call<string | null>("pick_dump", {}, (m) => m.mockPickDump());
/** Native folder picker. `null` when cancelled. */
export async function pickFolder(start?: string): Promise<string | null> {
  try { return mock ? await mock.mockPick() : await invoke<string | null>("pick_folder", { start: start ?? null }); } catch (e) { throw friendly(e); }
}
/** Open a project folder in the file manager, or in the first editor found. */
export async function openPath(kind: "folder" | "editor", path: string): Promise<void> {
  await call<void>("open_path", { kind, path }, () => undefined);
}
