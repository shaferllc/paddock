import { test, expect, openApp } from "./fixtures";

test.describe("debug tools", () => {
  test("lists every tool with counts; Open explains itself outside the desktop app", async ({ page }) => {
    await openApp(page, "devtools");
    await expect(page.locator("[data-testid^=tool-]")).toHaveCount(27);
    await expect(page.getByTestId("tool-exceptions")).toContainText("3 groups");
    // The tools that can reach a real staging or production site say so (and that it is confirmed first).
    await expect(page.getByTestId("tool-lighthouse")).toContainText("staging or production URL you confirm you own");
    await expect(page.getByTestId("tool-webhooks")).toContainText("after a preview and typing its host");
    await expect(page.getByTestId("tool-logs")).toContainText("remote ingest");
    await page.getByTestId("tool-queries").getByRole("button", { name: "Open" }).click();
    await expect(page.locator(".toast.bad")).toContainText("desktop app");
  });
});
