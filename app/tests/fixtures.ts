import { test as base, expect, type Page } from "@playwright/test";

/** Every test fails on a console.error or an uncaught page error. */
export const test = base.extend<{ errors: string[] }>({
  errors: [async ({ page }, use) => {
    const errors: string[] = [];
    // Playwright injects a helper into every frame; the mail preview's sandboxed iframe (no
    // allow-scripts, by design) refuses it and Chromium logs this. It is the sandbox working.
    const SANDBOX_NOTICE = /^Blocked script execution in 'about:srcdoc' because the document's frame is sandboxed/;
    page.on("console", (m) => { if (m.type() === "error" && !SANDBOX_NOTICE.test(m.text())) errors.push(`console.error: ${m.text()}`); });
    page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
    await use(errors);
    expect(errors, "console errors / page errors").toEqual([]);
  }, { auto: true }],
});
export { expect };

/** Open the app at a hash route and wait until the shell and the screen have painted. */
export async function openApp(page: Page, hash = "sites", query = "") {
  await page.goto(`/${query}#/${hash}`);
  await page.locator(".nav-item").first().waitFor();
  await page.locator("main .view").waitFor();
  await page.locator("main .skel").first().waitFor({ state: "detached" }).catch(() => {});
}
