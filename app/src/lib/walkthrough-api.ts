import { invoke } from "@tauri-apps/api/core";
import { friendly, isMock } from "./api";

/** `skipped`: an optional toolchain or service is missing, so this is neither a pass nor a failure. */
export interface ActionResult { ok: boolean; message: string; skipped?: boolean }
export interface CheckResult { pass: boolean; expected: string; observed: string; skipped?: boolean }

/** Run one allow-listed demo action (the id list lives in app/src-tauri/src/walkthrough.rs). */
export async function walkAction(id: string, arg?: string): Promise<ActionResult> {
  try {
    if (isMock()) return (await import("./mock-walkthrough")).mockAction(id, arg);
    return await invoke<ActionResult>("walkthrough_action", { id, arg: arg ?? null });
  } catch (e) { return { ok: false, message: friendly(e).message }; }
}

/** Verify a feature's expected state from the daemon's own feeds. Never throws. */
export async function walkCheck(id: string): Promise<CheckResult> {
  try {
    if (isMock()) return (await import("./mock-walkthrough")).mockCheck(id);
    return await invoke<CheckResult>("walkthrough_check", { id });
  } catch (e) { return { pass: false, expected: "the check runs", observed: friendly(e).message }; }
}

/** Results file at ~/.paddock/state/walkthrough.json (the desktop app only). */
export async function loadSaved(): Promise<string | null> {
  if (isMock()) return null;
  try { return await invoke<string | null>("walkthrough_load"); } catch { return null; }
}
export async function saveToDisk(json: string): Promise<void> {
  if (isMock()) return;
  try { await invoke("walkthrough_save", { json }); } catch { /* localStorage still has it */ }
}
