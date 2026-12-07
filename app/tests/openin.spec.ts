import { test, expect, openApp } from "./fixtures";

/* "Open in…" against mock-openin.ts: nothing is launched. */
test("lists installed apps, opens one, and remembers a new default", async ({ page }) => {
  await openApp(page, "sites");
  await page.getByRole("button", { name: "Open beacon in another app" }).first().click();
  const dlg = page.getByRole("dialog");
  await expect(dlg.getByText("Cursor")).toBeVisible();
  await expect(dlg.getByText("VS Code")).toHaveCount(0); // not installed in the mock
  await dlg.getByRole("button", { name: "Make Zed the default" }).click();
  await expect(dlg.getByRole("button", { name: "Make Cursor the default" })).toBeVisible();
  await dlg.getByRole("button", { name: "Open in iTerm", exact: true }).click();
  await expect.poll(() => page.evaluate(() => (window as any).__openedIn)).toBe("open beacon --in iterm");
});
