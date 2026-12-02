import { run } from "./api";

/** One line of `dpl go|rust|laravel status`. Those commands print plain text, not JSON. */
export interface ToolLine { key: string; value: string; note?: string; state: "ok" | "missing" | "old" }

export function parseStatus(text: string): ToolLine[] {
  return text.split("\n").map((l) => l.trimEnd()).filter((l) => l.trim()).map((l) => {
    const m = /^(\S+)\s+(.*)$/.exec(l.trim());
    const key = m?.[1] ?? l.trim(); let value = m?.[2] ?? "";
    const old = /\((too old[^)]*)\)\s*$/.exec(value);
    if (old) value = value.replace(old[0], "").trim();
    const state: ToolLine["state"] = /^missing/i.test(value) ? "missing" : old ? "old" : "ok";
    return { key, value, note: old?.[1], state };
  });
}

export const NAMES: Record<string, string> = { go: "Go", air: "air (auto-reload)", laravel: "Laravel installer", rustup: "rustup", rustc: "Rust compiler", cargo: "cargo", "cargo-kit": "Ruskit CLI", rnx: "Renox CLI" };
export const find = (ls: ToolLine[], k: string) => ls.find((l) => l.key === k);
export const verOf = (v?: string) => /(\d+\.\d+(?:\.\d+)?)/.exec(v ?? "")?.[1];

export interface ToolSummary { installed: boolean; text: string; tone: "ok" | "warn" | "bad"; lines: ToolLine[]; failed?: boolean }
async function status(args: string[]): Promise<ToolLine[]> { return parseStatus(await run(args)); }

export async function goSummary(): Promise<ToolSummary> {
  const lines = await status(["go", "status"]);
  const go = find(lines, "go"), air = find(lines, "air");
  if (!go || go.state === "missing") return { installed: false, text: "Not installed", tone: "bad", lines };
  const v = verOf(go.value);
  return { installed: true, lines, tone: go.state === "old" ? "warn" : "ok", text: `Go ${v ?? ""}${go.state === "old" ? " · Laravel Go needs a newer one" : air?.state === "ok" ? " · auto-reload ready" : " · auto-reload missing"}`.trim() };
}
export async function rustSummary(): Promise<ToolSummary> {
  const lines = await status(["rust", "status"]);
  const rc = find(lines, "rustc");
  if (!rc || rc.state === "missing") return { installed: false, text: "Not installed", tone: "bad", lines };
  const v = verOf(rc.value);
  return { installed: true, lines, tone: rc.state === "old" ? "warn" : "ok", text: `Rust ${v ?? ""}${rc.state === "old" ? " · Laravel Rust needs a newer one" : ""}`.trim() };
}
export async function laravelSummary(): Promise<ToolSummary> {
  const lines = await status(["laravel", "status"]);
  const l = find(lines, "laravel") ?? lines[0];
  if (!l || l.state === "missing") return { installed: false, text: "Not installed", tone: "bad", lines };
  return { installed: true, tone: "ok", lines, text: `Installed at ${l.value.replace(/\s*\(.*\)\s*$/, "")}` };
}
