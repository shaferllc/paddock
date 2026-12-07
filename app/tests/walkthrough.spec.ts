import { test, expect, openApp } from "./fixtures";

test.describe("debug walkthrough", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => { try { if (!sessionStorage.getItem("wt-seen")) { localStorage.removeItem("paddock.walkthrough.v1"); sessionStorage.setItem("wt-seen", "1"); } } catch { /* ignore */ } });
  });

  test("is a tab under Debug, next to Tools, and lists every tool by section", async ({ page }) => {
    await openApp(page, "devtools");
    await page.getByRole("tab", { name: "Walkthrough" }).click();
    await expect(page.getByRole("heading", { name: "Walkthrough", level: 1 })).toBeVisible();
    for (const s of ["See what your app is doing", "Fake and inspect the outside world", "Data, workers, files", "Speed and load", "Run code"]) await expect(page.getByText(s, { exact: false }).first()).toBeVisible();
    await expect(page.locator("[data-testid^=wt-step-]")).toHaveCount(46);
    await expect(page.getByTestId("wt-count")).toHaveText("0 of 46 steps");
  });

  test("steps through, marks pass with the keyboard, and notes persist across a reload", async ({ page }) => {
    await openApp(page, "walkthrough");
    await expect(page.getByTestId("wt-card")).toContainText("Query inspector");
    await expect(page.getByTestId("wt-do")).toContainText("Send sample queries");
    await expect(page.getByTestId("wt-expect")).toContainText("N+1");

    await page.getByRole("button", { name: "Send sample queries" }).click();
    await expect(page.getByTestId("wt-action-msg")).toContainText("Sent 13 queries");
    await page.getByRole("button", { name: "Run check" }).click();
    await expect(page.getByTestId("wt-check-msg")).toContainText("Verified");

    await page.getByTestId("wt-notes").fill("N+1 badge was easy to spot");
    await page.getByTestId("wt-looks-4").click();
    await page.getByTestId("wt-works-5").click();
    await page.getByTestId("wt-useful-3").click();
    await page.getByTestId("wt-pass").click();
    await expect(page.getByTestId("wt-count")).toHaveText("1 of 46 steps");

    // Keyboard: j moves on, f marks fail, k goes back.
    await page.locator("main").click({ position: { x: 5, y: 5 } });
    await page.keyboard.press("j");
    await expect(page.getByTestId("wt-card")).toContainText("Dumps");
    await page.keyboard.press("f");
    await expect(page.getByTestId("wt-count")).toHaveText("2 of 46 steps");
    await page.keyboard.press("k");
    await expect(page.getByTestId("wt-card")).toContainText("Query inspector");

    await page.reload();
    await page.locator("main .view").waitFor();
    await expect(page.getByTestId("wt-count")).toHaveText("2 of 46 steps");
    await expect(page.getByTestId("wt-card")).toContainText("Query inspector");
    await expect(page.getByTestId("wt-notes")).toHaveValue("N+1 badge was easy to spot");
    await expect(page.getByTestId("wt-looks-4")).toHaveAttribute("aria-pressed", "true");
    await expect(page.getByTestId("wt-pass")).toHaveAttribute("aria-pressed", "true");
  });

  test("a failing check says what it expected and what it saw", async ({ page }) => {
    await openApp(page, "walkthrough");
    await page.getByTestId("wt-step-requests").click();
    await page.getByRole("button", { name: "Run check" }).click();
    await expect(page.getByTestId("wt-check-msg")).toContainText("Not verified");
    await expect(page.getByTestId("wt-check-msg")).toContainText("saw 0 captured requests");
  });

  test("the report names the tool, the check and the ratings", async ({ page, context }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    await openApp(page, "walkthrough");
    await page.getByTestId("wt-notes").fill("pipe | and\nnewline");
    await page.getByTestId("wt-looks-4").click();
    await page.getByTestId("wt-pass").click();
    await page.getByRole("button", { name: "Copy report" }).click();
    const text = await page.evaluate(() => navigator.clipboard.readText());
    expect(text).toContain("| Tool | Check | Result | Looks | Works | Useful | Notes |");
    expect(text).toMatch(/\| Query inspector \| not run \| pass \| 4 \| - \| - \| pipe \\\| and newline \|/);
    expect(text).toContain("| Web Tinker |");
    expect(text).toContain("1 of 46 steps rated");
  });

  test("Run all checks shows a summary table, and Reset clears everything", async ({ page }) => {
    await openApp(page, "walkthrough");
    await page.getByRole("button", { name: "Run all checks", exact: true }).click();
    await expect(page.getByTestId("wt-summary-line")).toContainText("42 of 44 checks passed  ·  2 skipped");
    await expect(page.getByTestId("wt-sum-queries")).toContainText("verified");
    await expect(page.getByTestId("wt-sum-loadtest")).toContainText("failed");
    await expect(page.getByTestId("wt-sum-storage")).toContainText("skipped");
    await expect(page.getByTestId("wt-sum-remotelogs")).toContainText("docs/manual-tests/environments.md");
    await page.keyboard.press("Escape");
    await expect(page.getByTestId("wt-step-queries").locator(".wt-ver")).toBeVisible();

    await page.getByTestId("wt-pass").click();
    await page.getByRole("button", { name: "Reset" }).click();
    await page.getByRole("button", { name: "Reset", exact: true }).last().click();
    await expect(page.getByTestId("wt-count")).toHaveText("0 of 46 steps");
    await expect(page.locator(".wt-ver")).toHaveCount(0);
  });

  test("Set up + run all links first and leaves manual-only buttons out", async ({ page, context }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    await openApp(page, "walkthrough");
    await page.getByRole("button", { name: "Set up + run all" }).click();
    await page.getByRole("button", { name: "Copy all results" }).click({ timeout: 20_000 });
    const text = await page.evaluate(() => navigator.clipboard.readText());
    expect(text).toContain("42 of 44 checks passed, 2 skipped, 0 manual");
    expect(text.split("Setup:\n")[1].split("\n")[0]).toContain("Link demo sites");
    expect(text).toContain("Probe: one request, then detach");
    expect(text).not.toContain("Turn on step debugging");
    expect(text).not.toContain("Turn NEW_CHECKOUT off");
    expect(text).toContain("SKIP  Storage (MinIO)");
  });

  test("Open tool explains itself outside the desktop app", async ({ page }) => {
    await openApp(page, "walkthrough");
    await page.getByRole("button", { name: "Open tool" }).click();
    await expect(page.locator(".toast.bad")).toContainText("desktop app");
  });
});
