// Screenshot every debug-tool page (WebKit, dark + light). Usage: cd app && node ../scripts/shots.mjs <outdir> [path ...]
import { createRequire } from "node:module";
import { mkdirSync, readFileSync, existsSync } from "node:fs";
const { webkit } = createRequire(process.cwd() + "/")("playwright");
const out = process.argv[2] || "shots";
const all = ["queries","exceptions","logs","performance","webhooks","mocks","requests","timeline","queues","dumps-view","mail","frontend","loadtest","traces","cron","pulse","lighthouse","api","processes","flags","snapshots","database","storage","outbound","redis","tinker",""];
const pages = process.argv.slice(3).length ? process.argv.slice(3) : all;
mkdirSync(out, { recursive: true });
// DEV=1: serve the pages from crates/paddockd/src (with the design system expanded) instead of the installed daemon's copy; the data still comes live from the daemon.
const SRC = process.cwd() + "/../crates/paddockd/src/";
const local = (p) => { const f = SRC + ({ "dumps-view": "dumpview", "": "hub" }[p] ?? p) + ".html"; if (!existsSync(f)) return null;
  return readFileSync(f, "utf8").replace("<!--paddock-ui-->", `<style>${readFileSync(SRC + "ui.css", "utf8")}</style><script>${readFileSync(SRC + "ui.js", "utf8")}</script>`); };
const b = await webkit.launch();
for (const scheme of ["dark", "light"]) {
  const ctx = await b.newContext({ viewport: { width: 1280, height: 820 }, colorScheme: scheme, extraHTTPHeaders: {} });
  for (const p of pages) {
    const page = await ctx.newPage();
    if (process.env.DEV) { const body = local(p); if (body) await page.route(new RegExp(`127\\.0\\.0\\.1:9912/${p}(\\?.*)?$`), (r) => r.request().isNavigationRequest() ? r.fulfill({ status: 200, contentType: "text/html", body }) : r.continue()); }
    await page.goto(`http://127.0.0.1:9912/${p}`, { waitUntil: "load", timeout: 15000 }).catch(() => {});
    await page.waitForTimeout(700);
    await page.screenshot({ path: `${out}/${p || "hub"}-${scheme}.png` });
    await page.close();
  }
  await ctx.close();
}
await b.close();
