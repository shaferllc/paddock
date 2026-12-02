import { btn, empty, toast, h } from "./dom";
import { DplError, friendly, refreshHealth, startDaemon } from "./api";

/** Hooks the shell fills in so screens can navigate / refresh without importing it. */
export const app = {
  reload: () => {}, go: (_id: string, _arg?: string) => {}, openSite: (_name: string) => {},
  onLeave: (_fn: () => void) => {},
};

/** Run a mutation: toast the outcome, refresh the screen. Failures are always human text. */
export async function act(fn: () => Promise<unknown>, okMsg?: string, opts: { reload?: boolean } = {}): Promise<boolean> {
  try {
    await fn();
    if (okMsg) toast(okMsg);
    if (opts.reload !== false) app.reload();
    return true;
  } catch (e) {
    const err = friendly(e);
    toast(err.down ? "The daemon isn't running. Start it from the top bar." : err.message, "bad");
    if (err.down) refreshHealth();
    return false;
  }
}

/** Shown in place of any screen whose data needs a daemon that isn't there. */
export function daemonDown(what = "This section") {
  const start = btn("Start daemon", async () => {
    try { await startDaemon(); toast("Daemon started"); app.reload(); }
    catch (e) { toast(friendly(e).message, "bad"); }
  }, { kind: "primary", icon: "play" });
  return empty("power", "The daemon is off", `${what} reads live data from dpld, the background daemon that serves your sites. Start it and everything comes back.`,
    start, btn("Open Doctor", () => app.go("doctor"), { icon: "pulse" }));
}

/** Friendly in-place error for a screen that failed to load. */
export function loadFailed(e: unknown, retry: () => void) {
  const err = friendly(e);
  if (err.down) return daemonDown();
  const x = empty("alert", "Couldn't load this section", err.message, btn("Try again", retry, { icon: "refresh" }));
  return x;
}
export { DplError, h };
