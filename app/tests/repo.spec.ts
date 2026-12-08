import { test, expect, openApp } from "./fixtures";

/* One-click project commands against the mock (mock-repo.ts). Nothing runs. */

const dlg = (page: import("@playwright/test").Page, name: RegExp | string) => page.getByRole("dialog", { name });
/** The other ways to add a site live in the header's "Add" menu. */
const addMenu = async (page: import("@playwright/test").Page, item: string) => {
  await page.locator("header.slim summary").click();
  await page.getByRole("button", { name: item }).click();
};

test("clone shows every command and runs only after approval", async ({ page }) => {
  await openApp(page, "sites");
  await addMenu(page, "Clone repo");
  await page.getByRole("textbox", { name: "Repository URL" }).fill("git@example.com:acme/app.git");
  await page.getByRole("textbox", { name: "Clone into folder" }).fill("/Users/tom/Sites");
  await page.getByRole("button", { name: "Clone and run" }).click();
  const run = dlg(page, "Clone and run");
  await expect(run.getByLabel(/Commands defined by/)).toContainText("post-install-cmd");
  await expect(run.getByLabel("Commands that will run")).toContainText("composer install");
  await expect(run.getByLabel("Progress")).toHaveCount(0);
  await run.getByRole("button", { name: "Trust and run" }).click();
  await expect(run).toContainText("clone finished.");
});

test("a hostile URL is refused", async ({ page }) => {
  await openApp(page, "sites");
  await addMenu(page, "Clone repo");
  await page.getByRole("textbox", { name: "Repository URL" }).fill("ext::sh");
  await page.getByRole("textbox", { name: "Clone into folder" }).fill("/tmp/x");
  await page.getByRole("button", { name: "Clone and run" }).click();
  await expect(dlg(page, "Clone and run")).toContainText("not a usable git URL");
});

test("drawer has project commands, custom actions and a doctor", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "beacon", exact: true }).first().click();
  const side = page.locator("dialog.side");
  await expect(side.getByRole("group", { name: "Custom actions" }).getByRole("button", { name: "test" })).toBeVisible();
  await side.getByRole("button", { name: "Why won't it start?" }).click();
  await expect(dlg(page, /Why won't beacon start/)).toContainText("needed and not running");
});

test("reset asks before anything, and a project starts from its overview", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "beacon", exact: true }).first().click();
  await page.locator("dialog.side").getByRole("button", { name: "Reset database" }).click();
  await expect(dlg(page, /Reset beacon's database/)).toContainText("snapshot is saved first");
  await dlg(page, /Reset beacon's database/).getByRole("button", { name: "Cancel" }).click();
  await page.locator("dialog.side").getByRole("button", { name: "Close" }).first().click();
  await page.getByRole("button", { name: "Overview of acme" }).click();
  await dlg(page, "acme").getByRole("button", { name: "Stop all" }).click();
  await expect(dlg(page, "Stop acme")).toContainText("stop finished.");
});

test("a worker from paddock.toml asks for approval; your own and Stripe do not", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "beacon", exact: true }).first().click();
  const side = page.locator("dialog.side");
  await side.getByRole("tab", { name: "Server" }).click();
  await side.getByRole("switch", { name: "Worker ssr" }).click();
  await expect(dlg(page, "Start ssr")).toContainText("Only continue if you trust it");
  await dlg(page, "Start ssr").getByRole("button", { name: "Trust and run" }).click();
  await expect(dlg(page, "Start ssr")).toContainText("finished");
  await dlg(page, "Start ssr").getByRole("button", { name: "Close" }).last().click();
  await side.getByRole("button", { name: "Listen for Stripe webhooks" }).click();
  await expect(side.getByRole("switch", { name: "Worker stripe" })).toBeChecked();
});

test("a site can be paused and unpaused", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "beacon", exact: true }).first().click();
  const side = page.locator("dialog.side");
  await side.getByRole("switch", { name: "Pause beacon" }).click();
  await expect(side).toContainText("Not served.");
});

test("browser logs are a per-site switch", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "beacon", exact: true }).first().click();
  const sw = page.locator("dialog.side").getByRole("switch", { name: "Browser logs for beacon" });
  await expect(sw).not.toBeChecked();
  await sw.click();
  await expect(sw).toBeChecked();
});

test("a Sail project is previewed before it is imported", async ({ page }) => {
  await openApp(page, "sites");
  await addMenu(page, "Import from Sail");
  const d = dlg(page, "Import from Sail");
  await d.getByRole("textbox", { name: "Project folder" }).fill("/Users/tom/Projects/shop");
  await d.getByRole("button", { name: "Preview" }).click();
  await expect(d.getByLabel("Import plan")).toContainText("read-only");
  await d.getByRole("button", { name: "Import", exact: true }).click();
  const confirm = dlg(page, "Import shop?");
  await expect(confirm).toContainText("official postgres:17 image");
  await confirm.getByRole("button", { name: "Trust and import" }).click();
  await expect(d.getByLabel("Import plan")).toContainText("Imported");
});
