import { test, expect, openApp } from "./fixtures";

test.describe("debug tools", () => {
  test("lists every tool with counts; Open explains itself outside the desktop app", async ({ page }) => {
    await openApp(page, "devtools");
    await expect(page.locator("[data-testid^=tool-]")).toHaveCount(24);
    await expect(page.locator("[data-testid^=tool-]")).toHaveCount(22);
    await expect(page.getByTestId("tool-exceptions")).toContainText("3 groups");
    await page.getByTestId("tool-queries").getByRole("button", { name: "Open" }).click();
    await expect(page.locator(".toast.bad")).toContainText("desktop app");
  });
});
