import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/* The WordPress screen (sidebar). Mock sites: wpd-site (classic, nothing wired) and bedrock-net (Bedrock multisite,
 * wired). `?nowp=1` hides both for the empty state; `?wp=fail` fails wp-cli. */

const top = (page: Page) => page.locator("dialog.dlg[open]").last();
const rowOf = (page: Page, site: string) => page.getByTestId(`wp-row-${site}`);
async function manage(page: Page, site: string) {
  await rowOf(page, site).getByRole("button", { name: `Manage ${site}`, exact: true }).click();
  return page.getByTestId("wp-site");
}

test.describe("WordPress screen", () => {
  test("is in the sidebar and the command palette", async ({ page }) => {
    await openApp(page, "sites");
    await page.locator(".nav-item", { hasText: "WordPress" }).click();
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("WordPress");
    await expect(page.getByRole("heading", { name: "WordPress", level: 1 })).toBeVisible();
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByRole("combobox").or(page.locator("input").first()).first().fill("Go to WordPress");
    await page.getByText("Go to WordPress").first().click();
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("WordPress");
  });

  test("lists only WordPress sites, with details filled in lazily", async ({ page }) => {
    await openApp(page, "wordpress");
    await expect(rowOf(page, "wpd-site")).toBeVisible();
    await expect(rowOf(page, "bedrock-net")).toBeVisible();
    await expect(page.getByTestId("wp-row-beacon")).toHaveCount(0);
    const wpd = rowOf(page, "wpd-site"), bed = rowOf(page, "bedrock-net");
    await expect(wpd).toContainText("Classic");
    await expect(wpd).toContainText("WP 6.7");
    await expect(wpd).toContainText("PHP 8.2");
    await expect(wpd).toContainText("not wired");
    await expect(bed).toContainText("Bedrock");
    await expect(bed).toContainText("Multisite (subdomains)");
    await expect(bed).toContainText("cron on scheduler");
    await expect(bed).toContainText("debug.log");
    await expect(bed).toContainText("bedrock-net.test");
  });

  test("filters by name and says when nothing matches", async ({ page }) => {
    await openApp(page, "wordpress");
    const q = page.getByLabel("Search WordPress sites");
    await q.fill("bedrock");
    await expect(rowOf(page, "bedrock-net")).toBeVisible();
    await expect(rowOf(page, "wpd-site")).toHaveCount(0);
    await q.fill("zzz");
    await expect(page.getByText("No WordPress sites match")).toBeVisible();
    await page.getByRole("button", { name: "Clear search" }).click();
    await expect(rowOf(page, "wpd-site")).toBeVisible();
  });

  test("empty state teaches and offers both ways in", async ({ page }) => {
    await openApp(page, "wordpress", "?nowp=1");
    await expect(page.getByText("No WordPress sites yet")).toBeVisible();
    for (const t of ["1. Create or add", "2. Wire it", "3. Manage it"]) await expect(page.getByText(t)).toBeVisible();
    await expect(page.getByRole("button", { name: "New WordPress site" }).first()).toBeVisible();
    await expect(page.getByRole("button", { name: "Add existing folder" }).first()).toBeVisible();
  });

  test("New WordPress site asks first, then builds and lists the site", async ({ page }) => {
    await openApp(page, "wordpress");
    await page.getByRole("button", { name: "New WordPress site" }).first().click();
    const d = top(page);
    await expect(d.getByRole("heading", { name: "New WordPress site" })).toBeVisible();
    await expect(d.getByText("Use an existing folder")).toHaveCount(0); // no stack picker, no mode tabs
    await d.getByLabel("Site name").fill("fresh-wp");
    const create = d.getByRole("button", { name: "Create site" });
    await expect(create).toBeEnabled();
    await create.click();
    const ask = top(page);
    await expect(ask.getByRole("heading", { name: "Create fresh-wp?" })).toBeVisible();
    await expect(ask).toContainText("downloads WordPress");
    await ask.getByRole("button", { name: "Cancel" }).click();
    await expect(d.getByRole("button", { name: "Create site" })).toBeVisible(); // nothing started
    await create.click();
    await top(page).getByRole("button", { name: "Create fresh-wp" }).click();
    await expect(d.getByText("fresh-wp is ready")).toBeVisible({ timeout: 20_000 });
    await expect(d).toContainText("https://fresh-wp.test");
    await d.getByRole("button", { name: "Manage it here" }).click();
    await expect(rowOf(page, "fresh-wp")).toBeVisible();
    await expect(rowOf(page, "fresh-wp")).toContainText("Classic");
  });

  test("Add existing folder links it, then offers to wire database and mail", async ({ page }) => {
    await openApp(page, "wordpress");
    await page.getByRole("button", { name: "Add existing folder" }).first().click();
    const d = top(page);
    await d.getByLabel("Project folder").fill("/Users/tom/Projects/wp-legacy");
    await d.getByRole("button", { name: "Add site" }).click();
    const ask = top(page);
    await expect(ask.getByRole("heading", { name: "Wire wp-legacy's database and mail?" })).toBeVisible();
    await ask.getByRole("button", { name: "Wire database and mail" }).click();
    await expect(page.getByText("wp-legacy is wired")).toBeVisible();
    await expect(rowOf(page, "wp-legacy")).toBeVisible();
  });

  test("a non-WordPress folder is added but not offered wiring", async ({ page }) => {
    await openApp(page, "wordpress");
    await page.getByRole("button", { name: "Add existing folder" }).first().click();
    await top(page).getByLabel("Project folder").fill("/Users/tom/Projects/plain-app");
    await top(page).getByRole("button", { name: "Add site" }).click();
    await expect(page.getByText(/doesn't look like WordPress/)).toBeVisible();
    await expect(page.getByTestId("wp-row-plain-app")).toHaveCount(0);
  });

  test("a site lists plugins and themes with update badges", async ({ page }) => {
    await openApp(page, "wordpress");
    const dlg = await manage(page, "wpd-site");
    await dlg.getByRole("tab", { name: "Plugins" }).click();
    const woo = dlg.locator(".lrow", { hasText: "woocommerce" });
    await expect(woo).toContainText("active");
    await expect(woo).toContainText("update to 9.5.0");
    await expect(woo).toContainText("Version 9.4.1");
    await expect(dlg.locator(".lrow", { hasText: "akismet" })).not.toContainText("update");
    await dlg.getByRole("tab", { name: "Themes" }).click();
    await expect(dlg.locator(".lrow", { hasText: "twentytwentyfour" })).toContainText("update to 1.4");
    await expect(dlg.getByRole("button", { name: "Update all plugins" })).toHaveCount(0);
  });

  test("Update all plugins asks first and only then runs", async ({ page }) => {
    await openApp(page, "wordpress");
    const dlg = await manage(page, "wpd-site");
    await dlg.getByRole("tab", { name: "Plugins" }).click();
    await dlg.getByRole("button", { name: "Update all plugins" }).click();
    const ask = top(page);
    await expect(ask).toContainText("wp plugin update --all");
    await expect(ask).toContainText("woocommerce, hello");
    await ask.getByRole("button", { name: "Cancel" }).click();
    expect(await page.evaluate(() => (window as any).__wpActed)).toBeUndefined();
    await dlg.getByRole("button", { name: "Update all plugins" }).click();
    await top(page).getByRole("button", { name: "Update 2" }).click();
    await expect(page.getByText("Plugins updated")).toBeVisible();
    await expect.poll(() => page.evaluate(() => (window as any).__wpActed)).toBe("wpd-site:plugin-update-all");
    await expect(dlg.locator(".lrow", { hasText: "woocommerce" })).toContainText("Version 9.5.0");
    await expect(dlg.getByRole("button", { name: "Update all plugins" })).toBeDisabled();
  });

  test("a failing wp-cli is explained in the tab", async ({ page }) => {
    await openApp(page, "wordpress", "?wp=fail");
    const dlg = await manage(page, "wpd-site");
    await dlg.getByRole("tab", { name: "Plugins" }).click();
    await expect(dlg.getByText(/wp-cli not found/)).toBeVisible(); // read-only list fails the same way
  });

  test("Users are listed read-only", async ({ page }) => {
    await openApp(page, "wordpress");
    const dlg = await manage(page, "bedrock-net");
    await dlg.getByRole("tab", { name: "Users" }).click();
    await expect(dlg.locator(".lrow", { hasText: "admin" })).toContainText("administrator");
    await expect(dlg.locator(".lrow", { hasText: "editor@example.test" })).toContainText("editor");
    await expect(dlg.getByText("Read-only")).toBeVisible();
  });

  test("open links: site, wp-admin, Live logs and Exceptions", async ({ page }) => {
    await openApp(page, "wordpress");
    await rowOf(page, "wpd-site").getByRole("button", { name: "Open wp-admin" }).click();
    await expect.poll(() => page.evaluate(() => (window as any).__wpAdminOpened)).toBe("http://wpd-site.test/wp-admin/");
    await rowOf(page, "bedrock-net").getByRole("button", { name: "Open site" }).click();
    await expect(page.getByText("Opening bedrock-net")).toBeVisible();
    const dlg = await manage(page, "bedrock-net");
    await dlg.getByRole("button", { name: "Open in Exceptions" }).click();
    expect(await page.evaluate(() => (window as any).__toolOpened)).toBe("exceptions");
    await dlg.getByRole("button", { name: "debug.log in Live logs" }).click();
    expect(await page.evaluate(() => (window as any).__toolOpened)).toBe("logs");
  });

  test("overview wires, imports and snapshots through the existing flows", async ({ page }) => {
    await openApp(page, "wordpress");
    const dlg = await manage(page, "wpd-site");
    await expect(dlg.getByTestId("wp-panel")).toBeVisible();
    await expect(dlg.getByRole("button", { name: "Open in WordPress screen" })).toHaveCount(0);
    await dlg.getByRole("button", { name: "Wire everything" }).click();
    await top(page).getByRole("button", { name: "Wire everything" }).click();
    await expect(page.getByText("WordPress wired")).toBeVisible();
    await dlg.getByRole("button", { name: "Import a database dump" }).click();
    await expect(top(page).getByRole("heading", { name: "Import into wpd-site" })).toBeVisible();
    await top(page).getByRole("button", { name: "Cancel" }).click();
    await dlg.getByRole("button", { name: "Snapshot", exact: true }).click();
    await expect(top(page)).toContainText("Saves the database");
    await top(page).getByRole("button", { name: "Take snapshot" }).click();
    await expect(page.getByText("Snapshot of wpd-site saved")).toBeVisible();
  });

  test("Sites rows and the Server tab link to this screen", async ({ page }) => {
    await openApp(page, "sites");
    await expect(page.getByRole("button", { name: "WordPress", exact: true })).toHaveCount(2);
    await page.getByRole("button", { name: "WordPress", exact: true }).first().click();
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("WordPress");
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^wpd-site\b/ }).first().click();
    const dlg = page.locator("dialog.dlg.side[open]");
    await dlg.getByRole("tab", { name: "Server" }).click();
    await dlg.getByRole("button", { name: "Open in WordPress screen" }).click();
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("WordPress");
  });
});
