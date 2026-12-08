import { test, expect, openApp } from "./fixtures";

const runs = (page: import("@playwright/test").Page) => page.evaluate(() => (window as any).__pluginRuns ?? []);

test("approval shows every capability and sends the hash that was shown", async ({ page }) => {
  await openApp(page, "plugins");
  await page.getByRole("button", { name: "Review" }).click();
  const dlg = page.locator("dialog[open]");
  await expect(dlg).toContainText("not a sandbox");
  await expect(dlg).toContainText("on site.linked runs");
  expect(await runs(page)).toEqual([]);
  await dlg.getByRole("button", { name: "Approve and turn on" }).click();
  await expect.poll(() => runs(page)).toEqual(["plugin approve env-check --hash hash-of-env-check"]);
});

test("installing opens the review and approves nothing by itself", async ({ page }) => {
  await openApp(page, "plugins");
  await page.getByRole("button", { name: "Install plugin" }).click();
  await page.getByRole("textbox", { name: "Folder or git URL" }).fill("/tmp/hello");
  await page.getByRole("button", { name: "Install", exact: true }).click();
  await expect(page.locator("dialog[open]")).toContainText("Approve hello?");
  expect(await runs(page)).toEqual(["plugin install /tmp/hello"]);
});

test("a plugin page is framed with an empty sandbox and cannot run script", async ({ page }) => {
  await openApp(page, "plugins");
  await page.getByRole("button", { name: "Disk history" }).click();
  const frame = page.locator("dialog[open] iframe");
  await expect(frame).toHaveAttribute("sandbox", "");
  await expect(page.frameLocator("dialog[open] iframe").getByText("Report for disk-report")).toBeVisible();
  expect(await page.evaluate(() => (window as any).__escaped)).toBeUndefined();
});

test("site panel gets a tab for site pages", async ({ page }) => {
  await openApp(page, "sites");
  await page.locator("main .view").getByRole("button", { name: /details|settings/i }).first().click().catch(async () => {
    await page.locator("main .view .list > *").first().click();
  });
  await page.locator("dialog[open]").getByRole("tab", { name: "Plugins" }).click();
  await expect(page.locator("dialog[open] iframe")).toHaveAttribute("sandbox", "");
});
