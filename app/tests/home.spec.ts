/* The Dashboard (the app's first screen) and how the Sites list loads, sorts and pins. */
import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

const names = (page: Page) => page.locator(".site-rows .lrow .row-title > span:first-child").allTextContents();

test.describe("dashboard", () => {
  test("is the default route and every card fills in", async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("heading", { name: "Dashboard", level: 1 })).toBeVisible();
    for (const card of ["Needs attention", "Your sites", "Activity", "Services", "Boxes", "Updates"]) await expect(page.getByRole("region", { name: card })).toBeVisible();
    await expect(page.locator("main .skel")).toHaveCount(0);
    await expect(page.getByRole("region", { name: "Needs attention" })).toContainText("harbor");
    await expect(page.getByRole("region", { name: "Your sites" }).locator(".row-title").first()).toHaveText("harbor");
    await expect(page.locator('[data-stat="Mail"] .v')).toHaveText("6");
    // Looking changes nothing and contacts nobody.
    const calls: string[][] = await page.evaluate(() => (window as any).__calls ?? []);
    expect(calls.map((c) => c.join(" ")).filter((c) => /--fix|update check|service (start|stop)/.test(c))).toEqual([]);
  });

  test("with the daemon down, cards fail on their own and offer to start it", async ({ page }) => {
    await openApp(page, "dashboard", "?daemon=down");
    await expect(page.getByRole("region", { name: "Needs attention" }).getByRole("button", { name: /^Start / })).toBeVisible();
    await expect(page.getByRole("region", { name: "Updates" })).toBeVisible();
  });

  for (const theme of ["light", "dark"]) {
    test(`fits a small window (${theme})`, async ({ page }, info) => {
      await page.setViewportSize({ width: 640, height: 700 });
      await openApp(page, "dashboard", `?theme=${theme}`);
      await expect(page.locator("main .skel")).toHaveCount(0);
      expect(await page.evaluate(() => { const m = document.getElementById("main")!; return m.scrollWidth - m.clientWidth; })).toBeLessThanOrEqual(0);
      await page.screenshot({ path: info.outputPath(`dashboard-${theme}-small.png`), fullPage: true });
      await page.setViewportSize({ width: 1280, height: 900 });
      await page.screenshot({ path: info.outputPath(`dashboard-${theme}.png`), fullPage: true });
      await page.goto(`/?theme=${theme}#/sites`);
      await expect(page.locator(".site-rows .lrow").first()).toBeVisible();
      await page.screenshot({ path: info.outputPath(`sites-${theme}.png`) });
    });
  }
});

test.describe("sites list", () => {
  test("sorts by recent use, then name; pins go first; both are remembered", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: "All", exact: true }).click();
    expect((await names(page)).slice(0, 4)).toEqual(["harbor", "beacon", "fathom", "ballast"]);
    await page.getByLabel("Sort sites").selectOption("name");
    expect((await names(page))[0]).toBe("ballast");
    await page.getByRole("button", { name: "Pin sextant" }).click();
    expect((await names(page))[0]).toBe("sextant");
    await page.reload();
    await expect(page.getByLabel("Sort sites")).toHaveValue("name");
    await expect(page.getByRole("button", { name: "Unpin sextant" })).toBeVisible();
  });

  test("paints the last known list at once, before the daemon answers", async ({ page }) => {
    await openApp(page, "sites");
    await expect(page.locator(".site-rows .lrow").first()).toBeVisible();
    await page.goto("/?daemon=down#/sites");
    await expect(page.getByRole("button", { name: "harbor", exact: true })).toBeVisible();
    await expect(page.locator("header.slim")).toContainText("Last known");
  });

  test("the Add menu closes on a click elsewhere", async ({ page }) => {
    await openApp(page, "sites");
    await page.locator("header.slim summary").click();
    await expect(page.getByRole("button", { name: "Clone repo" })).toBeVisible();
    await page.getByRole("heading", { name: "Sites", level: 1 }).click();
    await expect(page.getByRole("button", { name: "Clone repo" })).toBeHidden();
  });

  test("one header: count, a chip that filters to problems, and no celebration", async ({ page }) => {
    await openApp(page, "sites");
    await expect(page.locator("header.slim")).toContainText("sites up");
    await expect(page.locator(".hero, .celebrate")).toHaveCount(0);
    await expect(page.getByLabel("Search sites")).toBeInViewport();
    await page.getByRole("button", { name: /need a look/ }).click();
    expect((await names(page)).sort()).toEqual(["bilge", "brig", "harbor", "lookout"]);
  });

  test("126 sites: search covers them all and a keystroke stays quick", async ({ page }) => {
    await openApp(page, "sites", "?sites=126");
    await expect(page.locator(".site-rows .lrow")).toHaveCount(126);
    const ms = await page.evaluate(async () => {
      const box = document.querySelector<HTMLInputElement>('[aria-label="Search sites"]')!;
      const t = performance.now();
      box.value = "project-1"; box.dispatchEvent(new Event("input"));
      box.value = ""; box.dispatchEvent(new Event("input"));
      await new Promise((r) => requestAnimationFrame(() => setTimeout(r)));
      return performance.now() - t;
    });
    console.log(`126 rows, two repaints: ${Math.round(ms)} ms`);
    expect(ms).toBeLessThan(1000);
    await page.getByLabel("Search sites").fill("project-125");
    await expect(page.locator(".site-rows .lrow")).toHaveCount(1);
  });
});
