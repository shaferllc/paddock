import { test, expect, openApp } from "./fixtures";

/* Mock mode: the Boxes screen. The data is src/lib/mock-boxes.ts, not a real engine. */
test.describe("boxes", () => {
  test("lists boxes with their network mode and agents", async ({ page }) => {
    await openApp(page, "boxes");
    const view = page.locator("main .view");
    await expect(view).toContainText("acme-shop--checkout");
    await expect(view).toContainText("Allow-list");
    await expect(view).toContainText("agents: claude");
    await expect(view).toContainText("No network");
  });

  test("creating a box defaults to the allow-list and a redacted copy", async ({ page }) => {
    await openApp(page, "boxes");
    await page.getByRole("button", { name: "New box" }).first().click();
    const dlg = page.locator("dialog[aria-label='New box']");
    await expect(dlg.getByLabel("Network")).toHaveValue("allow");
    await expect(dlg.getByLabel("Database")).toHaveValue("copy");
    await dlg.getByLabel("Task").fill("try-it");
    await dlg.getByRole("button", { name: "Create" }).click();
    await expect(page.locator("main .view")).toContainText("--try-it");
  });

  test("the diff is shown as text, with the files to read first", async ({ page }) => {
    await openApp(page, "boxes");
    await page.getByText("acme-shop--checkout").first().click();
    await page.getByText("Show changes").click();
    const dlg = page.locator("dialog[aria-label='Changes in acme-shop--checkout']");
    await expect(dlg).toContainText("Read before running anything from the branch: composer.json");
    await expect(dlg).toContainText("<img src=x onerror=alert(1)>");
    await expect(dlg.locator("img")).toHaveCount(0);
  });

  test("discarding asks first", async ({ page }) => {
    await openApp(page, "boxes");
    await page.getByText("blog--upgrade").first().click();
    await page.getByText("Discard", { exact: true }).click();
    const confirm = page.locator("dialog[aria-label='Discard blog--upgrade?']");
    await expect(confirm).toBeVisible();
    await confirm.getByRole("button", { name: "Discard" }).click();
    await expect(page.locator("main .view")).not.toContainText("blog--upgrade");
  });
});
