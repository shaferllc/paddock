import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/* PHP extensions (mock fixtures in src/lib/mock-phpext.ts). beacon runs PHP 8.5.
 * Nothing changes without a confirm; a declined confirm leaves everything as it was. */

async function openServer(page: Page, site = "beacon") {
  await openApp(page, "sites");
  await page.getByRole("button", { name: new RegExp(`^${site}\\b`) }).first().click();
  const dlg = page.locator("dialog.dlg.side[open]");
  await dlg.getByRole("tab", { name: "Server" }).click();
  const panel = dlg.locator(".sec-block").filter({ hasText: "PHP extensions" });
  await expect(panel.locator(".lrow").first()).toBeVisible();
  return { dlg, panel };
}
const confirm = (page: Page) => page.locator("dialog.dlg[open]").last();
const row = (scope: ReturnType<Page["locator"]>, name: string) => scope.locator(".lrow", { hasText: name }).first();

test.describe("PHP extensions on a site", () => {
  test("lists add-ons for the site's PHP version, not every core module", async ({ page }) => {
    const { panel } = await openServer(page);
    await expect(row(panel, "redis")).toContainText("Loaded by your PHP's own settings");
    await expect(row(panel, "imagick")).toContainText("Installed, not loaded");
    await expect(row(panel, "swoole")).toContainText("Not installed for this PHP version");
    await expect(panel.locator(".lrow", { hasText: /^Core/ })).toHaveCount(0);
  });

  test("xdebug is pointed at its own switch, not toggled here", async ({ page }) => {
    const { panel } = await openServer(page);
    await expect(row(panel, "xdebug")).toContainText("switched per site");
    await expect(row(panel, "xdebug").getByRole("combobox")).toHaveCount(0);
  });

  test("turning an extension on for one site asks first, then shows the override", async ({ page }) => {
    const { panel } = await openServer(page);
    const sel = row(panel, "imagick").getByRole("combobox");
    await sel.selectOption("on");
    await expect(confirm(page)).toContainText("Load imagick for beacon only?");
    await expect(confirm(page)).toContainText("its own PHP pool");
    await confirm(page).getByRole("button", { name: "Apply" }).click();
    await expect(page.getByText("imagick: on for beacon")).toBeVisible();
    await expect(row(panel, "imagick")).toContainText("on for this site");
    await expect(row(panel, "imagick").getByRole("combobox")).toHaveValue("on");

    // And back to following the PHP version's setting.
    await row(panel, "imagick").getByRole("combobox").selectOption("inherit");
    await confirm(page).getByRole("button", { name: "Apply" }).click();
    await expect(row(panel, "imagick").getByRole("combobox")).toHaveValue("inherit");
    await expect(row(panel, "imagick")).not.toContainText("on for this site");
  });

  test("masking a system extension for one site can be cancelled", async ({ page }) => {
    const { panel } = await openServer(page);
    await row(panel, "redis").getByRole("combobox").selectOption("off");
    await expect(confirm(page)).toContainText("Stop loading redis for beacon only?");
    await confirm(page).getByRole("button", { name: "Cancel" }).click();
    await expect(row(panel, "redis").getByRole("combobox")).toHaveValue("inherit");
    await expect(row(panel, "redis")).not.toContainText("off for this site");
  });

  test("an install shows what will run and needs a confirm", async ({ page }) => {
    const { panel } = await openServer(page);
    await row(panel, "swoole").getByRole("button", { name: "Install" }).click();
    await expect(confirm(page)).toContainText("Install swoole for PHP 8.5?");
    await expect(confirm(page)).toContainText("brew install shivammathur/extensions/swoole@8.5");
    // Cancel: nothing installed.
    await confirm(page).getByRole("button", { name: "Cancel" }).click();
    await expect(row(panel, "swoole")).toContainText("Not installed for this PHP version");

    const again = row(panel, "swoole").getByRole("button", { name: "Install" });
    await expect(again).not.toHaveAttribute("aria-busy", "true");
    await again.click();
    await expect(confirm(page)).toContainText("Install swoole for PHP 8.5?");
    await confirm(page).getByRole("button", { name: "Install" }).click();
    await expect(page.getByText("swoole installed for PHP 8.5")).toBeVisible();
    await expect(row(panel, "swoole")).toContainText("Installed, not loaded");
  });

  test("the doctor explains a missing system library with the Homebrew command", async ({ page }) => {
    const { panel } = await openServer(page);
    await panel.getByText("Why isn't something working?").click();
    await panel.getByRole("button", { name: "Run the check" }).click();
    const d = confirm(page);
    await expect(d).toContainText("imagick needs `imagemagick`");
    await expect(d).toContainText("brew install imagemagick");
  });
});

test.describe("PHP extensions on the Runtimes screen", () => {
  async function openDialog(page: Page) {
    await openApp(page, "runtimes");
    await page.getByRole("button", { name: /^PHP\b/ }).first().click();
    await page.getByRole("button", { name: "Extensions" }).first().click();
    const d = page.locator("dialog.dlg[open]").last();
    await expect(d.getByRole("heading", { name: /extensions/ })).toBeVisible();
    await expect(row(d, "redis")).toBeVisible();
    return d;
  }

  test("a version-wide toggle asks first and reports the result", async ({ page }) => {
    const d = await openDialog(page);
    const sw = row(d, "redis").getByRole("switch");
    await expect(sw).toHaveAttribute("aria-checked", "true");
    await sw.click();
    const c = confirm(page);
    await expect(c).toContainText("for every PHP");
    await c.getByRole("button", { name: "Turn off" }).click();
    await expect(page.getByText(/redis is off for PHP/)).toBeVisible();
    await expect(row(page.locator("dialog.dlg[open]").last(), "redis").getByRole("switch")).toHaveAttribute("aria-checked", "false");
  });

  test("declining the confirm leaves the switch where it was", async ({ page }) => {
    const d = await openDialog(page);
    const sw = row(d, "redis").getByRole("switch");
    await sw.click();
    await confirm(page).getByRole("button", { name: "Cancel" }).click();
    await expect(sw).toHaveAttribute("aria-checked", "true");
  });
});
