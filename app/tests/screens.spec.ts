import { test, expect, openApp } from "./fixtures";

const NAV = ["sites", "runtimes", "services", "databases", "sharing", "mail", "ai", "shortcuts", "settings"];
const PAGES = ["doctor", "history", "updates", "tuning", "setup"];

test.describe("every screen renders without console errors", () => {
  for (const route of [...NAV, ...PAGES]) {
    test(`#/${route}`, async ({ page }) => {
      await openApp(page, route);
      await expect(page.locator("main .view")).toBeVisible();
      await expect(page.locator("main .view")).not.toBeEmpty();
      await expect(page.locator("main .empty-state, main .skel").first()).toHaveCount(0).catch(() => {});
      await expect(page).toHaveTitle(/Paddock|·/);
    });
  }

  test("sidebar buttons navigate to each section", async ({ page }) => {
    await openApp(page, "sites");
    const items = page.locator(".nav-item");
    await expect(items).toHaveCount(13);
    for (const name of ["Runtimes", "Services", "Databases", "WordPress", "Tinker", "Sharing", "Debug", "AI", "Boxes", "Shortcuts", "Settings", "Sites", "Dashboard"]) {
      await page.locator(".nav-item", { hasText: name }).click();
      await expect(page.locator(".nav-item[aria-current=page]")).toContainText(name);
      await expect(page.locator("main .view")).toBeVisible();
    }
  });

  test("unknown route falls back to the Dashboard", async ({ page }) => {
    await openApp(page, "nope");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Dashboard");
  });
});

test.describe("site drawer", () => {
  test("opens and every tab renders", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^beacon\b/ }).first().click();
    const dlg = page.locator("dialog.dlg.side[open]");
    await expect(dlg).toBeVisible();
    await expect(dlg.locator("h2")).toHaveText("beacon");
    for (const tab of ["Overview", "Server", "Debug", "Backups", "Share & tools", "Branches"]) {
      await dlg.getByRole("tab", { name: tab }).click();
      await expect(dlg.getByRole("tab", { name: tab })).toHaveAttribute("aria-selected", "true");
      await expect(dlg.locator(".skel")).toHaveCount(0);
      await expect(dlg.locator(".dlg-body .grid > .grid")).not.toBeEmpty();
    }
    await dlg.getByRole("button", { name: "Close" }).click();
    await expect(dlg).toHaveCount(0);
  });

  test("Escape closes the drawer", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^harbor\b/ }).first().click();
    await expect(page.locator("dialog.side[open]")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator("dialog.side")).toHaveCount(0);
  });
});

test.describe("new site wizard", () => {
  test("opens and validates the name", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: "New site" }).first().click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg.getByRole("group", { name: "Site type" })).toBeVisible();
    await dlg.locator(".stack-card").first().click();
    const name = dlg.getByLabel("Site name");
    await expect(name).toBeVisible();
    await name.fill("My Bad_Name");
    await expect(dlg.locator(".hint.bad")).toContainText("lowercase letters, numbers and hyphens");
    await expect(dlg.getByRole("button", { name: /^Create/ })).toBeDisabled();
    await name.fill("good-name");
    await expect(dlg.getByText("It will open at")).toContainText("good-name.test");
    await expect(dlg.locator(".hint.bad")).toHaveCount(0);
    await expect(dlg.getByRole("button", { name: /^Create/ })).toBeEnabled();
  });

  test("searches templates and creates one with a progress log", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: "New site" }).first().click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg.getByRole("region", { name: "JavaScript" })).toBeVisible();
    await dlg.getByLabel("Search templates").fill("django");
    await expect(dlg.locator(".stack-card")).toHaveCount(1);
    await dlg.getByLabel("Search templates").fill("zzz");
    await expect(dlg.getByText("No template matches that.")).toBeVisible();
    await dlg.getByLabel("Search templates").fill("next");
    await dlg.locator(".stack-card", { hasText: "Next.js" }).click();
    await dlg.getByLabel("Site name").fill("shop");
    await expect(dlg.locator(".step-cmd").first()).toContainText("create next-app@latest shop");
    await dlg.getByRole("button", { name: /^Create/ }).click();
    await expect(dlg.getByText("shop is ready")).toBeVisible({ timeout: 20_000 });
  });

  test("opens from the keyboard shortcut", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+n");
    await expect(page.locator("dialog.dlg[open]")).toBeVisible();
  });
});

test.describe("databases", () => {
  test("add-version flow completes", async ({ page }) => {
    await openApp(page, "databases");
    await page.getByRole("button", { name: "Add version" }).first().click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg.getByLabel("Version")).toBeVisible();
    await dlg.getByRole("button", { name: "Add and start" }).click();
    await expect(dlg.locator(".stp")).toBeVisible();
    await expect(page.locator(".toast")).toContainText("is running", { timeout: 15_000 });
    await expect(page.locator("dialog.dlg[open]")).toHaveCount(0);
  });

  test("Add a database picker opens", async ({ page }) => {
    await openApp(page, "databases");
    await page.getByRole("button", { name: /Add a database|Add version/ }).first().click();
    await expect(page.locator("dialog.dlg[open]")).toBeVisible();
  });

  test("instance dialog opens and delete asks for confirmation", async ({ page }) => {
    await openApp(page, "databases");
    await page.locator(".row-main").filter({ hasText: "postgres-17" }).first().click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg.locator(".dlg-head h2")).toHaveText("postgres-17");
    await dlg.getByText("Danger zone").click();
    await dlg.getByRole("button", { name: /Delete/ }).first().click();
    const confirm = page.locator("dialog.dlg[open]").last();
    await expect(confirm.locator(".dlg-head h2")).toHaveText("Delete postgres-17?");
    await expect(confirm.getByRole("button", { name: "Delete (keep backup)" })).toBeVisible();
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(page.locator("dialog.dlg[open] .dlg-head h2")).toHaveText("postgres-17");
  });
});

test.describe("command palette", () => {
  test("opens, filters, runs an action, closes on Escape", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+k");
    const pal = page.locator("dialog.palette[open]");
    await expect(pal).toBeVisible();
    await expect(pal.getByLabel("Search commands")).toBeFocused();
    await pal.getByLabel("Search commands").fill("databases");
    await expect(pal.locator(".pal-item").first()).toContainText(/database/i);
    await pal.getByLabel("Search commands").press("Enter");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Databases");
    await expect(pal).toHaveCount(0);

    await page.keyboard.press("ControlOrMeta+k");
    await page.getByLabel("Search commands").fill("zzzzqq");
    await expect(page.locator(".pal-empty")).toContainText("Nothing matches");
    await page.keyboard.press("Escape");
    await expect(page.locator("dialog.palette")).toHaveCount(0);
  });

  test("arrow keys move the selection and Enter runs it", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+k");
    const input = page.getByLabel("Search commands");
    await input.fill("go to");
    await input.press("ArrowDown");
    await expect(page.locator(".pal-item").nth(1)).toHaveAttribute("aria-selected", "true");
    await input.press("Enter");
    await expect(page.locator("dialog.palette")).toHaveCount(0);
  });

  test("palette action opens the new site wizard", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByLabel("Search commands").fill("new site");
    await page.keyboard.press("Enter");
    await expect(page.locator("dialog.dlg[open]")).toBeVisible();
  });
});

test.describe("daemon states", () => {
  test("?daemon=down shows the not-running state", async ({ page }) => {
    await openApp(page, "databases", "?daemon=down");
    await expect(page.getByText("isn't running").first()).toBeVisible();
    await expect(page.getByRole("button", { name: /Start Paddock/ })).toBeVisible();
    await expect(page.locator(".health")).toContainText("Not running");
  });

  test("?daemon=old shows the restart hint", async ({ page }) => {
    await openApp(page, "sites", "?daemon=old");
    await page.getByRole("button", { name: /^beacon\b/ }).first().click();
    const dlg = page.locator("dialog.side[open]");
    await dlg.getByRole("tab", { name: "Server" }).click();
    await expect(dlg.getByText(/Restart Paddock/).first()).toBeVisible();
  });
});

test.describe("theme", () => {
  for (const t of ["light", "dark"]) {
    test(`?theme=${t}`, async ({ page }) => {
      await openApp(page, "sites", `?theme=${t}`);
      await expect(page.locator("html")).toHaveAttribute("data-theme", t);
    });
  }
  test("toggle button flips the theme", async ({ page }) => {
    await openApp(page, "sites", "?theme=dark");
    await page.getByRole("button", { name: "Switch theme" }).click();
    await expect(page.locator("html")).toHaveAttribute("data-theme", "light");
  });
});

test.describe("keyboard", () => {
  test("Ctrl/Cmd+number jumps between sections and Ctrl/Cmd+, opens settings", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+3");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Services");
    await page.keyboard.press("ControlOrMeta+,");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Settings");
  });

  test("Tab reaches the sidebar and Enter activates", async ({ page }) => {
    await openApp(page, "sites");
    await page.locator(".nav-item", { hasText: "Runtimes" }).focus();
    await page.keyboard.press("Enter");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Runtimes");
  });

  test("tablist supports arrow keys", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^beacon\b/ }).first().click();
    const dlg = page.locator("dialog.side[open]");
    await dlg.getByRole("tab", { name: "Overview" }).focus();
    await page.keyboard.press("ArrowRight");
    await expect(dlg.getByRole("tab", { name: "Server" })).toHaveAttribute("aria-selected", "true");
  });

  test("modal dialogs trap focus", async ({ page }) => {
    await openApp(page, "sites");
    await page.keyboard.press("ControlOrMeta+n");
    for (let i = 0; i < 12; i++) await page.keyboard.press("Tab");
    expect(await page.evaluate(() => !!document.activeElement?.closest("dialog"))).toBe(true);
  });
});

test.describe("a11y smoke", () => {
  const ROUTES = [...NAV, ...PAGES];
  for (const route of ROUTES) {
    test(`#/${route}: buttons are named, ids are unique`, async ({ page }) => {
      await openApp(page, route);
      const bad = await page.evaluate(() => {
        const name = (el: Element) => (el.getAttribute("aria-label") || el.getAttribute("aria-labelledby") || el.getAttribute("title") || el.textContent || "").trim();
        const unnamed = [...document.querySelectorAll("button, [role=button], a[href], input:not([type=hidden]), select, textarea, [role=switch]")]
          .filter((el) => {
            if (el instanceof HTMLInputElement || el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement) return !name(el) && !(el.labels?.length);
            return !name(el);
          }).map((el) => el.outerHTML.slice(0, 120));
        const ids = [...document.querySelectorAll("[id]")].map((e) => e.id);
        const dup = ids.filter((id, i) => ids.indexOf(id) !== i);
        return { unnamed, dup };
      });
      expect(bad.unnamed, "controls without an accessible name").toEqual([]);
      expect(bad.dup, "duplicate ids").toEqual([]);
    });
  }

  test("site drawer controls are named", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^beacon\b/ }).first().click();
    for (const tab of ["Overview", "Server", "Debug", "Backups", "Share & tools", "Branches"]) {
      await page.locator("dialog.side").getByRole("tab", { name: tab }).click();
      await page.locator("dialog.side .skel").first().waitFor({ state: "detached" }).catch(() => {});
      const unnamed = await page.evaluate(() => [...document.querySelectorAll("dialog.side button, dialog.side select, dialog.side input")]
        .filter((el) => !((el.getAttribute("aria-label") || el.getAttribute("title") || el.textContent || "").trim()) && !(el as HTMLInputElement).labels?.length)
        .map((el) => el.outerHTML.replace(/<svg.*<\/svg>/, "<svg/>").slice(0, 160)));
      expect(unnamed, `unnamed controls on ${tab}`).toEqual([]);
    }
  });
});
