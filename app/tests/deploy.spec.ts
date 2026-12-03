import { test, expect, openApp } from "./fixtures";

/* The Deploy tab on the site drawer, against the mock fixtures (mock-deploy.ts).
 * beacon: production (ready, one warning) and staging (a dirty tree blocks it).
 * Every test also fails on a console error (see fixtures). */

async function openDeploy(page: import("@playwright/test").Page, site = "beacon") {
  await openApp(page, "sites");
  await page.getByRole("button", { name: new RegExp(`^${site}\\b`) }).first().click();
  const dlg = page.locator("dialog.dlg.side[open]");
  await dlg.getByRole("tab", { name: "Deploy" }).click();
  await dlg.locator(".skel").first().waitFor({ state: "detached" }).catch(() => {});
  return dlg;
}

test.describe("deploy tab", () => {
  test("shows the checklist, the plan and the history for the first target", async ({ page }) => {
    const dlg = await openDeploy(page);
    await expect(dlg.getByLabel("Deploy target")).toHaveValue("production");
    await expect(dlg.getByText("Clean working tree")).toBeVisible();
    await expect(dlg.getByText("MAIL_FROM_ADDRESS")).toBeVisible();
    await expect(dlg.getByRole("list", { name: "What will happen" })).toContainText("beacon-prod");
    await expect(dlg.getByRole("button", { name: "Deploy to production" })).toBeEnabled();
    await expect(dlg.getByText("dep_41").or(dlg.getByText("succeeded"))).toBeVisible();
  });

  test("a failed check blocks the button", async ({ page }) => {
    const dlg = await openDeploy(page);
    await dlg.getByLabel("Deploy target").selectOption("staging");
    await expect(dlg.getByText("3 files with uncommitted changes")).toBeVisible();
    await expect(dlg.getByRole("button", { name: "Fix the failed checks first" })).toBeDisabled();
  });

  test("Deploy opens a confirm dialog that spells out what happens, and cancelling deploys nothing", async ({ page }) => {
    const dlg = await openDeploy(page);
    await dlg.getByRole("button", { name: "Deploy to production" }).click();
    const confirm = page.locator("dialog[open]").last();
    await expect(confirm).toContainText("Deploy beacon to production");
    await expect(confirm).toContainText("no .env values are sent");
    await expect(confirm).toContainText("This starts a real deployment.");
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(dlg.getByText("triggered")).toHaveCount(0);
  });

  test("confirming starts the deploy and it shows up in the history", async ({ page }) => {
    const dlg = await openDeploy(page);
    await dlg.getByRole("button", { name: "Deploy to production" }).click();
    await page.locator("dialog[open]").last().getByRole("button", { name: "Deploy to production" }).click();
    await expect(page.getByText("Deploy started")).toBeVisible();
    await expect(dlg.getByText("triggered")).toBeVisible();
  });

  test("a site with no target explains how to add one", async ({ page }) => {
    const dlg = await openDeploy(page, "lookout");
    await expect(dlg.getByText("No deploy target yet")).toBeVisible();
    await expect(dlg.getByRole("button", { name: "Copy the command" })).toBeVisible();
  });

  test("not signed in: the button is off and the note says where to sign in", async ({ page }) => {
    const dlg = await openDeploy(page, "harbor");
    await expect(dlg.getByText("not signed in").first()).toBeVisible();
    await expect(dlg.getByText("paddock dply login")).toBeVisible();
    await expect(dlg.getByRole("button", { name: /^Deploy to production$/ })).toBeDisabled();
  });

  test("controls are named", async ({ page }) => {
    const dlg = await openDeploy(page);
    const unnamed = await page.evaluate(() => [...document.querySelectorAll("dialog.side button, dialog.side select, dialog.side input")]
      .filter((el) => !((el.getAttribute("aria-label") || el.getAttribute("title") || el.textContent || "").trim()) && !(el as HTMLInputElement).labels?.length)
      .map((el) => el.outerHTML.slice(0, 120)));
    expect(unnamed).toEqual([]);
    await expect(dlg).toBeVisible();
  });
});
