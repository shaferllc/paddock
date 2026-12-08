import { test, expect, openApp } from "./fixtures";

test("PHP settings can be added and removed for every site", async ({ page }) => {
  await openApp(page, "rt-php");
  await page.getByLabel("Setting name").fill("memory_limit");
  await page.getByLabel("Setting value").fill("1G");
  await page.getByRole("button", { name: "Set", exact: true }).click();
  await expect(page.getByRole("button", { name: "Remove memory_limit" })).toBeVisible();
  await page.getByRole("button", { name: "Remove memory_limit" }).click();
  await expect(page.getByText("No settings of your own yet.")).toBeVisible();
});

test("cleanup shows the dry run and asks before removing", async ({ page }) => {
  await openApp(page, "doctor");
  await page.getByRole("button", { name: "Free up space" }).click();
  const dlg = page.locator("dialog.dlg[open]");
  await expect(dlg).toContainText("Dry run");
  await dlg.getByRole("button", { name: "Clean up" }).click();
  await expect(page.locator(".toast")).toContainText("Cleaned up");
});

test("safe fixes and the bug report show what happened", async ({ page }) => {
  await openApp(page, "doctor");
  await page.getByRole("button", { name: "Fix safe problems" }).click();
  await expect(page.locator("dialog.dlg[open]")).toContainText("Left for you to run");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Save bug report" }).click();
  await expect(page.locator("dialog.dlg[open]")).toContainText("Read it before you share it");
});

test("an instance offers upgrade and rollback", async ({ page }) => {
  await openApp(page, "databases");
  await page.locator(".row-main").filter({ hasText: "postgres-17" }).first().click();
  const dlg = page.locator("dialog.dlg[open]");
  await expect(dlg.getByText("Upgrade version")).toBeVisible();
  await dlg.getByText("Roll back an upgrade").click();
  await expect(page.locator("dialog.dlg[open]").last().locator(".dlg-head h2")).toHaveText("Roll back postgres-17?");
});
