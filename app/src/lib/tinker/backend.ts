/* Thin wrappers around the `paddock tinker …` CLI. Everything the screen needs from the engine,
 * connections and AI backends goes through here, so a CLI change touches one file. */
import { run, stream, json, type Row } from "../api";
import type { Completion, Conn, Ev, HistoryEntry, Languages, Settings, Snippet } from "./types";

const parse = (s: string): any => { try { return JSON.parse(s); } catch { return null; } };
/** Accepts a JSON array, `{items:[…]}`, or NDJSON lines. */
function rows(out: string, key = "items"): any[] {
  const v = parse(out);
  if (Array.isArray(v)) return v;
  if (v && Array.isArray(v[key])) return v[key];
  return out.split("\n").map(parse).filter(Boolean).flatMap((e) => (Array.isArray(e?.[key]) ? e[key] : e?.t === "completions" ? e.items ?? [] : []));
}

/* ---- sites ------------------------------------------------------------------ */
export interface SiteLite { name: string; path: string; framework?: string | null }
export async function listSites(): Promise<SiteLite[]> {
  try { return ((await json<Row[]>(["sites"])) ?? []).map((s) => ({ name: s.name, path: s.path, framework: s.framework })); } catch { return []; }
}

/* ---- running ------------------------------------------------------------------ */
export interface RunOpts { site: string; conn: string; code: string; settings: Settings; lang?: string; write?: boolean; signal?: AbortSignal; source?: string }

export async function languages(site: string): Promise<Languages | null> {
  const v = await run(site ? ["tinker", "languages", site, "--json"] : ["tinker", "languages", "--json"]).then(parse, () => null);
  return v && Array.isArray(v.languages) ? v : null;
}
export function runArgs(o: Omit<RunOpts, "code" | "signal">): string[] {
  const s = o.settings;
  const a = ["tinker", "run"];
  if (o.site) a.push(o.site);
  if (o.conn) a.push("--conn", o.conn);
  // Absent means the CLI detects it, which is also what an older engine does (PHP).
  if (o.lang) a.push("--lang", o.lang);
  if (o.write) a.push("--write");
  if (s.driver && s.driver !== "auto") a.push("--driver", s.driver);
  if (!s.traceQueries) a.push("--no-queries");
  a.push("--timeout", String(s.timeoutMs));
  // Only sent when changed from the runner defaults, so an older engine never sees an unknown flag by default.
  if (s.maxDepth !== 6) a.push("--max-depth", String(s.maxDepth));
  if (s.maxItems !== 200) a.push("--max-items", String(s.maxItems));
  a.push("--stream");
  return a;
}
/** Streams events; resolves with the process exit code. Code travels on stdin, never argv. */
export async function runCode(o: RunOpts, onEvent: (e: Ev) => void, onFailure: (text: string) => void): Promise<number> {
  const stderr: string[] = [];
  const code = await stream(runArgs(o), (e: Row) => {
    if (typeof e.t === "string") onEvent(e as Ev);
    else if (e.event === "stderr" && typeof e.line === "string") stderr.push(e.line);
    else if (e.event === "fail" && typeof e.message === "string") stderr.push(e.message);
    else if (e.event === "raw" && typeof e.line === "string") stderr.push(e.line);
  }, { stdin: o.code, signal: o.signal });
  if (code !== 0 && stderr.length && !o.signal?.aborted) onFailure(stderr.join("\n").slice(0, 4000));
  return code;
}

export async function complete(site: string, conn: string, code: string, cursor: number, lang = "php"): Promise<Completion[]> {
  // The code goes on stdin, never argv (argv is visible in the process list).
  const a = ["tinker", "complete"];
  if (site) a.push(site);
  if (conn) a.push("--conn", conn);
  a.push("--cursor", String(cursor), "--lang", lang, "--json");
  const out: Row[] = [];
  await stream(a, (e) => out.push(e), { stdin: code });
  return out.flatMap((e) => (Array.isArray((e as any).items) ? (e as any).items : [e])).filter((c: any) => c && typeof c.label === "string");
}

/* ---- history + snippets ------------------------------------------------------------ */
export async function history(site: string, limit = 50): Promise<HistoryEntry[]> {
  const a = ["tinker", "history"];
  if (site) a.push(site);
  a.push("--limit", String(limit), "--json");
  return rows(await run(a), "entries").filter((e) => e && typeof e.code === "string");
}
export const clearHistory = () => run(["tinker", "history", "clear"]);

export async function snippets(): Promise<Snippet[]> {
  return rows(await run(["tinker", "snippet", "list", "--json"]), "snippets").filter((s) => s && typeof s.name === "string");
}
export async function saveSnippet(s: Snippet): Promise<void> {
  const a = ["tinker", "snippet", "save", s.name];
  if (s.site) a.push("--site", s.site);
  if (s.language) a.push("--lang", s.language);
  for (const t of s.tags ?? []) a.push("--tag", t);
  await stream(a, () => {}, { stdin: s.code }).then((c) => { if (c !== 0) throw new Error("Couldn't save the snippet."); });
}
export const deleteSnippet = (name: string) => run(["tinker", "snippet", "delete", name]);
export const exportSnippets = () => run(["tinker", "snippet", "export"]);
export async function importSnippets(text: string): Promise<void> {
  const c = await stream(["tinker", "snippet", "import", "-"], () => {}, { stdin: text });
  if (c !== 0) throw new Error("Couldn't import that file.");
}

export async function connections(): Promise<Conn[]> {
  try { return rows(await run(["tinker", "conn", "list", "--json"]), "connections").filter((c) => c && typeof c.id === "string").map((c) => ({ id: c.id, label: c.label, kind: String(c.kind ?? "ssh") })); } catch { return []; }
}

/* ---- AI (keys never enter the page: the key is sent on stdin once and forgotten) ---------- */
export type Provider = Settings["aiProvider"];
export async function keyStatus(): Promise<Record<string, boolean>> {
  try { return parse(await run(["tinker", "ai", "key", "status"])) ?? {}; } catch { return {}; }
}
export async function setKey(p: Provider, key: string): Promise<void> {
  const c = await stream(["tinker", "ai", "key", "set", p], () => {}, { stdin: key });
  if (c !== 0) throw new Error("Couldn't store the key.");
}
export const clearKey = (p: Provider) => run(["tinker", "ai", "key", "clear", p]);

export interface ChatReq { messages: { role: string; content: string }[]; context: { code?: string; output?: string; files?: { path: string; content: string }[]; site?: string } }
function chatArgs(s: Settings, extra: string[] = []) {
  const a = ["tinker", "ai", "chat", "--provider", s.aiProvider, "--model", s.aiModel];
  if (s.aiProvider === "custom" && s.aiBaseUrl) a.push("--base-url", s.aiBaseUrl);
  return [...a, ...extra];
}
export async function chat(s: Settings, req: ChatReq, onDelta: (t: string) => void, signal?: AbortSignal): Promise<string | null> {
  let err: string | null = null;
  await stream(chatArgs(s, ["--stream"]), (e: Row) => {
    if (e.t === "delta" && typeof e.text === "string") onDelta(e.text);
    else if (e.t === "error") err = String(e.message ?? "The assistant failed.");
  }, { stdin: JSON.stringify(req), signal });
  return err;
}
/** The exact request body that would be sent (never contains a key). */
export async function previewChat(s: Settings, req: ChatReq): Promise<any> {
  let out: any = null;
  await stream(chatArgs(s, ["--dry-run"]), (e: Row) => { if (e.t === "request") out = e; else if (e.t === "error") out = { error: e.message }; }, { stdin: JSON.stringify(req) });
  return out;
}
export async function listProjectFiles(root: string, query: string): Promise<string[]> {
  try { const v = parse(await run(["tinker", "ai", "files", "--root", root, "--query", query])); return Array.isArray(v) ? v.map(String) : []; } catch { return []; }
}
export async function readProjectFile(root: string, path: string): Promise<{ path: string; content: string; truncated?: boolean } | null> {
  try { return parse(await run(["tinker", "ai", "file", "--root", root, "--path", path])); } catch { return null; }
}
