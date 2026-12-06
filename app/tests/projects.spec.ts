import { test, expect, openApp } from "./fixtures";

/* Projects, groups and per-site links against the mock fixtures (mock.ts `orgSeed`).
 * acme = beacon, harbor, foghorn; northwind = fathom, mast; group internal = mast, stoop, docs. */

const section = (page: import("@playwright/test").Page, name: string) => page.locator(`section.org[data-org="${name}"]`);

test.describe("sites grouped by project and group", () => {
  test("sections by project with counts, and a No project bucket", async ({ page }) => {
    await openApp(page, "sites");
    await expect(section(page, "acme")).toContainText("3");
    await expect(section(page, "acme").getByText("beacon", { exact: true })).toBeVisible();
    await expect(section(page, "northwind")).toBeVisible();
    await expect(section(page, "No project")).toBeVisible();
    // The group shows as a second-level heading inside the project.
    await expect(section(page, "acme").locator(".org-sub")).toContainText("client-sites");
  });

  test("project chips filter the list", async ({ page }) => {
    await openApp(page, "sites");
    await page.locator('.org-chip[data-project="northwind"]').click();
    await expect(section(page, "northwind")).toBeVisible();
    await expect(page.locator("section.org")).toHaveCount(1);
    await page.locator('.org-chip[data-project=""]').first().click(); // "No project"
    await expect(section(page, "acme")).toHaveCount(0);
    await page.locator('.org-chip[data-project="*"]').click();
    await expect(section(page, "acme")).toBeVisible();
  });

  test("sections collapse and stay collapsed after a reload", async ({ page }) => {
    await openApp(page, "sites");
    const head = section(page, "acme").getByRole("button", { name: /acme/ }).first();
    await expect(head).toHaveAttribute("aria-expanded", "true");
    await head.click();
    await expect(section(page, "acme").getByRole("button", { name: /acme/ }).first()).toHaveAttribute("aria-expanded", "false");
    await expect(section(page, "acme").locator(".org-body")).toBeHidden();
    await openApp(page, "sites");
    await expect(section(page, "acme").locator(".org-body")).toBeHidden();
  });

  test("By group view lists groups, All view is flat", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: "By group" }).click();
    await expect(section(page, "internal")).toContainText("3");
    await expect(section(page, "client-sites")).toBeVisible();
    await page.getByRole("button", { name: "All", exact: true }).click();
    await expect(page.locator("section.org")).toHaveCount(0);
    await expect(page.getByRole("button", { name: "beacon", exact: true }).first()).toBeVisible();
  });

  test("prod and staging badges show in the list", async ({ page }) => {
    await openApp(page, "sites");
    const row = page.locator(".lrow", { hasText: "beacon" }).first();
    await expect(row.locator('[data-env="production"]')).toContainText("prod");
    await expect(row.locator('[data-env="staging"]')).toContainText("staging");
    // harbor has production only; lookout has nothing.
    await expect(page.locator(".lrow", { hasText: "harbor" }).first().locator('[data-env="staging"]')).toHaveCount(0);
    await expect(page.locator(".lrow", { hasText: "lookout" }).first().locator(".env-badge")).toHaveCount(0);
  });

  test("project overview lists every site with live and staging links", async ({ page }) => {
    await openApp(page, "sites");
    await section(page, "acme").getByRole("button", { name: "Overview of acme" }).click();
    const dlg = page.locator("dialog[open]");
    await expect(dlg).toContainText("Project overview");
    await expect(dlg.locator('tr[data-site="beacon"]')).toContainText("beacon.acme.example");
    await expect(dlg.locator('tr[data-site="foghorn"]')).toContainText("staging.foghorn.acme.example");
    await expect(dlg.locator('tr[data-site="beacon"]')).toContainText("Acme Ltd");
  });

  test("searching matches project and owner", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByLabel("Search sites").fill("northwind");
    await expect(page.locator(".lrow", { hasText: "fathom" }).first()).toBeVisible();
    await expect(page.locator(".lrow", { hasText: "beacon" })).toHaveCount(0);
  });

  test("dark and light themes render the grouped list", async ({ page }) => {
    for (const t of ["dark", "light"]) {
      await openApp(page, "sites", `?theme=${t}`);
      await expect(section(page, "acme")).toBeVisible();
      await expect(page.locator(".org-chip").first()).toBeVisible();
    }
  });
});

test.describe("site drawer: links and environments", () => {
  const drawer = async (page: import("@playwright/test").Page, site: string) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: site, exact: true }).first().click();
    const d = page.locator("dialog.side[open]");
    await expect(d.locator(".links-kv")).toBeVisible();
    return d;
  };

  test("shows saved links with Open buttons only for safe URLs", async ({ page }) => {
    const d = await drawer(page, "beacon");
    await expect(d.locator('[data-link="production"]')).toHaveValue("https://beacon.acme.example");
    await expect(d.locator('[data-link="staging"]')).toHaveValue("https://staging.beacon.acme.example");
    await expect(d.getByRole("button", { name: "Open Live (production)" })).toBeVisible();
    await expect(d.getByRole("button", { name: "Open Dev / preview" })).toHaveCount(0); // not set
    await expect(d.getByText("Figma", { exact: true })).toBeVisible();
    await expect(d.getByLabel("Owner or client")).toHaveValue("Acme Ltd");
  });

  test("inline edit saves a link and an unsafe one is refused", async ({ page }) => {
    const d = await drawer(page, "lookout");
    const prod = d.locator('[data-link="production"]');
    await prod.fill("javascript:alert(1)");
    await prod.blur();
    await expect(page.getByText("Use a full address that starts with http")).toBeVisible();
    await expect(d.getByRole("button", { name: "Open Live (production)" })).toHaveCount(0);

    await d.locator('[data-link="production"]').fill("https://lookout.example.com");
    await d.locator('[data-link="production"]').blur();
    await expect(d.locator('[data-link="production"]')).toHaveValue("https://lookout.example.com");
    await expect(d.getByRole("button", { name: "Open Live (production)" })).toBeVisible();

    // Clearing removes it again.
    await d.locator('[data-link="production"]').fill("");
    await d.locator('[data-link="production"]').blur();
    await expect(d.getByRole("button", { name: "Open Live (production)" })).toHaveCount(0);
  });

  test("custom links can be added and removed", async ({ page }) => {
    const d = await drawer(page, "lookout");
    await d.getByLabel("Link label").fill("Runbook");
    await d.getByLabel("Link address").fill("https://wiki.example.com/runbook");
    await d.getByRole("button", { name: "Add link" }).click();
    await expect(d.getByRole("button", { name: "Open Runbook" })).toBeVisible();
    await d.getByRole("button", { name: "Remove Runbook" }).click();
    await expect(d.getByRole("button", { name: "Open Runbook" })).toHaveCount(0);
  });

  test("assign a site to an existing project from the drawer", async ({ page }) => {
    const d = await drawer(page, "lookout");
    await d.getByLabel("Project for lookout").selectOption("northwind");
    await expect(d.getByLabel("Project for lookout")).toHaveValue("northwind");
    await page.keyboard.press("Escape");
    await expect(section(page, "northwind")).toContainText("3");
  });
});
