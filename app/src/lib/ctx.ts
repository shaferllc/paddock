import { btn, empty, toast, h } from "./dom";
import { DplError, friendly, refreshHealth, startDaemon } from "./api";
import { APP_NAME } from "./brand";

/** Hooks the shell fills in so screens can navigate / refresh without importing it. */
export const app = {
  reload: () => {}, go: (_id: string, _arg?: string) => {}, openSite: (_name: string, _tab?: string) => {},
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
    toast(err.down ? `${APP_NAME} isn't running. Start it from the Sites page.` : err.message, "bad");
    if (err.down) refreshHealth();
    return false;
  }
}

/** Shown in place of any screen whose data needs a daemon that isn't there. */
export function daemonDown(what = "This section") {
  const start = btn(`Start ${APP_NAME}`, async () => {
    try { await startDaemon(); toast(`${APP_NAME} started`); app.reload(); }
    catch (e) { toast(friendly(e).message, "bad"); }
  }, { kind: "primary", icon: "play" });
  return empty("power", `${APP_NAME} isn't running`, `${what} needs the ${APP_NAME} background service, which serves your sites. Start it and everything comes back.`,
    start, btn("Check my setup", () => app.go("sites"), { icon: "pulse" }));
}

/** Friendly in-place error for a screen that failed to load. */
export function loadFailed(e: unknown, retry: () => void) {
  const err = friendly(e);
  if (err.down) return daemonDown();
  const x = empty("alert", "That didn't load", err.message, btn("Try again", retry, { icon: "refresh" }));
  return x;
}
export { DplError, h };
