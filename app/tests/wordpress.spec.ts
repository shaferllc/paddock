import { readFileSync } from "node:fs";
import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/* WordPress panel on the Server tab (mock fixtures in src/lib/mock-wp.ts):
 *  wpd-site     classic, nothing wired yet
 *  bedrock-net  Bedrock multisite (subdomains), fully wired, scheduler on
 * `?wp=fail` fails every wp-cli read and import, `?pick=cancel` cancels the file picker. */

async function open(page: Page, site: string, query = "") {
  await openApp(page, "sites", query);
  await page.getByRole("button", { name: new RegExp(`^${site}\\b`) }).first().click();
  const dlg = page.locator("dialog.dlg.side[open]");
  await dlg.getByRole("tab", { name: "Server" }).click();
  const panel = dlg.getByTestId("wp-panel");
  return { dlg, panel };
}
const confirm = (page: Page) => page.locator("dialog.dlg[open]").last();
const row = (panel: ReturnType<Page["locator"]>, title: string) => panel.locator(".lrow", { hasText: title });

test.describe("WordPress panel", () => {
  test("is only for WordPress sites", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^beacon\b/ }).first().click();
    const dlg = page.locator("dialog.dlg.side[open]");
    await dlg.getByRole("tab", { name: "Server" }).click();
    await expect(dlg.getByText("Reverb").first()).toBeVisible();
    await expect(dlg.getByTestId("wp-panel")).toHaveCount(0);
    await expect(dlg.getByRole("heading", { name: "WordPress" })).toHaveCount(0);
  });

  test("shows layout, multisite, limits and what is not wired yet", async ({ page }) => {
    const { panel } = await open(page, "wpd-site");
    await expect(panel).toBeVisible();
    const head = row(panel, "WordPress").first();
    await expect(head).toContainText("Classic");
    await expect(head).toContainText("Single site");
    const limits = row(panel, "PHP limits in effect");
    for (const t of ["uploads 256M", "post 256M", "memory 512M", "seconds 120", "input vars 5000"]) await expect(limits).toContainText(t);
    await expect(row(panel, "Settings in wp-config.php")).toContainText("not yet");
    await expect(row(panel, "Database login")).toContainText("not yet");
    await expect(row(panel, "Mail goes to the catcher")).toContainText("not yet");
    await expect(row(panel, "Cron runs on the scheduler")).toContainText("off");
    await expect(row(panel, "debug.log feeds")).toContainText("off");
    await expect(row(panel, "debug.log feeds").getByRole("button", { name: "Live logs" })).toBeDisabled();
  });

  test("shows a wired Bedrock multisite", async ({ page }) => {
    const { panel } = await open(page, "bedrock-net");
    const head = row(panel, "WordPress").first();
    await expect(head).toContainText("Bedrock");
    await expect(head).toContainText("Multisite (subdomains)");
    await expect(row(panel, "Settings in .env")).toContainText("wired");
    await expect(row(panel, "Database login")).toContainText("wired");
    await expect(row(panel, "Mail goes to the catcher")).toContainText("installed");
    await expect(row(panel, "Cron runs on the scheduler")).toContainText("on");
    await expect(row(panel, "Cron runs on the scheduler").getByRole("switch")).toHaveAttribute("aria-checked", "true");
    await expect(row(panel, "debug.log feeds")).toContainText("web/app/debug.log");
  });

  for (const [button, title, after] of [
    ["Wire database", "Write the database settings?", "Database wired"],
    ["Wire mail", "Send this site's mail to the catcher?", "Mail wired"],
    ["Wire everything", "Wire this site to Paddock?", "WordPress wired"],
  ] as const) {
    test(`${button} asks first, then applies`, async ({ page }) => {
      const { panel } = await open(page, "wpd-site");
      await panel.getByRole("button", { name: button }).click();
      let c = confirm(page);
      await expect(c.getByRole("heading", { name: title })).toBeVisible();
      await c.getByRole("button", { name: "Cancel" }).click();
      await expect(page.locator(".toast", { hasText: after })).toHaveCount(0);
      await expect(row(panel, "Database login")).toContainText("not yet");

      await panel.getByRole("button", { name: button }).click();
      c = confirm(page);
      await c.getByRole("button", { name: button }).click();
      await expect(page.locator(".toast", { hasText: after })).toBeVisible();
      const p = page.getByTestId("wp-panel");
      if (button !== "Wire mail") await expect(row(p, "Database login")).toContainText("wired");
      if (button === "Wire mail") await expect(row(p, "Mail goes to the catcher")).toContainText("installed");
      if (button === "Wire everything") {
        await expect(row(p, "Settings in wp-config.php")).toContainText("wired");
        await expect(row(p, "Mail goes to the catcher")).toContainText("installed");
        await expect(row(p, "Cron runs on the scheduler")).toContainText("on");
        await expect(row(p, "debug.log feeds")).toContainText("on");
      }
    });
  }

  test("WP cron toggle confirms both ways", async ({ page }) => {
    const { panel } = await open(page, "wpd-site");
    const sw = () => row(page.getByTestId("wp-panel"), "Cron runs on the scheduler").getByRole("switch");
    await expect(sw()).toHaveAttribute("aria-checked", "false");
    await sw().click();
    await confirm(page).getByRole("button", { name: "Cancel" }).click();
    await expect(sw()).toHaveAttribute("aria-checked", "false");
    await sw().click();
    await expect(confirm(page).getByRole("heading", { name: "Run WordPress cron from the scheduler?" })).toBeVisible();
    await confirm(page).getByRole("button", { name: "Turn on" }).click();
    await expect(page.locator(".toast", { hasText: "WP cron is on" })).toBeVisible();
    await expect(page.locator("dialog.side .skel")).toHaveCount(0); // the drawer repaints after the toast
    await expect(sw()).toHaveAttribute("aria-checked", "true");
    // The drawer can repaint right after the toast; retry the click until the confirm opens.
    await expect(async () => {
      await sw().click();
      await expect(confirm(page).getByRole("heading", { name: "Stop the scheduler for this site?" })).toBeVisible({ timeout: 1500 });
    }).toPass({ timeout: 10000 });
    await confirm(page).getByRole("button", { name: "Turn off" }).click();
    await expect(page.locator(".toast", { hasText: "WP cron is off" })).toBeVisible();
    await expect(sw()).toHaveAttribute("aria-checked", "false");
    void panel;
  });

  test("import: warns first, shows the replacement URL and finishes", async ({ page }) => {
    const { panel } = await open(page, "wpd-site");
    await panel.getByRole("button", { name: "Import a database dump" }).click();
    const d = confirm(page);
    await expect(d.getByRole("heading", { name: "Import into wpd-site" })).toBeVisible();
    await expect(d).toContainText("/Users/tom/Downloads/blog-prod.sql.gz");
    await expect(d).toContainText("This replaces wpd-site's database");
    await d.getByLabel("Old site URL").fill("not a url");
    await d.getByRole("button", { name: "Replace the database" }).click();
    await expect(page.locator(".toast.bad", { hasText: "should look like https://example.com" })).toBeVisible();
    await d.getByLabel("Old site URL").fill("https://blog.example.com");
    await d.getByRole("button", { name: "Replace the database" }).click();
    await expect(d.getByTestId("wp-replacing")).toHaveText("Replacing https://blog.example.com with https://wpd-site.test");
    await expect(page.locator(".toast", { hasText: "Imported into wpd-site" })).toBeVisible();
    await expect(d.getByRole("button", { name: "Close", exact: true }).last()).toBeEnabled();
  });

  test("import: cancelling the picker opens nothing, a failure says so", async ({ page }) => {
    let { panel } = await open(page, "wpd-site", "?pick=cancel");
    await panel.getByRole("button", { name: "Import a database dump" }).click();
    await page.waitForTimeout(500);
    await expect(page.locator("dialog.dlg[open]")).toHaveCount(1); // the drawer only
    await page.goto("/?wp=fail#/sites");
    ({ panel } = await open(page, "wpd-site", "?wp=fail"));
    await panel.getByRole("button", { name: "Import a database dump" }).click();
    const d = confirm(page);
    await d.getByRole("button", { name: "Replace the database" }).click();
    await expect(d.locator("pre")).toContainText("SQL syntax");
    await expect(page.locator(".toast.bad", { hasText: "The import failed" })).toBeVisible();
    await expect(d.getByRole("button", { name: "Replace the database" })).toBeEnabled();
  });

  test("Open wp-admin and the debug.log buttons", async ({ page }) => {
    const { panel } = await open(page, "wpd-site");
    await panel.getByRole("button", { name: "Open wp-admin" }).click();
    await expect.poll(() => page.evaluate(() => (window as any).__wpAdminOpened)).toBe("http://wpd-site.test/wp-admin/");

    await page.keyboard.press("Escape");
    const b = await open(page, "bedrock-net");
    const log = row(b.panel, "debug.log feeds");
    await expect(log.getByRole("button", { name: "Live logs" })).toBeEnabled();
    await log.getByRole("button", { name: "Live logs" }).click();
    // Mock mode can't open a window: the click reaches openTool, which says so.
    await expect(page.locator(".toast.bad", { hasText: "open in the Paddock desktop app" })).toBeVisible();
  });

  test("the wp box runs read-only commands and refuses the rest", async ({ page }) => {
    const { panel } = await open(page, "wpd-site");
    const box = panel.getByTestId("wp-box");
    const cmd = box.getByLabel("wp command");
    await expect(box).toContainText("plugin list, theme list, option get, core version, cron event list, user list");
    for (const [line, out] of [["plugin list", "woocommerce"], ["theme list", "twentytwentyfive"], ["core version", "6.7.1"], ["cron event list", "wp_version_check"], ["user list", "administrator"], ["option get siteurl", "https://wpd-site.test"]]) {
      await cmd.fill(line);
      await box.getByRole("button", { name: "Run" }).click();
      await expect(box.locator("pre")).toContainText(out);
    }
    await expect(box.locator("pre")).toBeVisible();
    for (const bad of ["plugin install akismet", "db query 'drop table x'", "eval 1", "plugin list; id", "option update a b", ""]) {
      await cmd.fill(bad);
      await cmd.press("Enter");
      await expect(page.locator(".toast.bad", { hasText: "Only read-only commands run here" }).last()).toBeVisible();
    }
    // Allowed command, forbidden flag: refused by the mock exactly as Rust does.
    await cmd.fill("plugin list --exec=phpinfo()");
    await box.getByRole("button", { name: "Run" }).click();
    await expect(box.locator("pre")).toContainText("isn't allowed here");
  });

  test("a failing wp-cli shows its message in the output", async ({ page }) => {
    const { panel } = await open(page, "wpd-site", "?wp=fail");
    const box = panel.getByTestId("wp-box");
    await box.getByLabel("wp command").fill("plugin list");
    await box.getByRole("button", { name: "Run" }).click();
    await expect(box.locator("pre")).toContainText("wp-cli not found");
  });

  test("the panel code never builds HTML from strings", () => {
    const src = readFileSync(new URL("../src/screens/wordpress.ts", import.meta.url), "utf8");
    expect(src).not.toMatch(/innerHTML|outerHTML|insertAdjacentHTML|document\.write/);
  });
});
