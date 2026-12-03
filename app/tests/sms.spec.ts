import { test, expect, openApp } from "./fixtures";

test.describe("SMS screen (mock mode)", () => {
  test("lists messages with to, from, time and body; shows hostile markup as text", async ({ page }) => {
    await openApp(page, "sms");
    const rows = page.getByTestId("sms-row");
    await expect(rows).toHaveCount(4);
    await expect(rows.first()).toContainText("+15551234567");
    await expect(rows.first()).toContainText("from +15005550006");
    await expect(rows.first()).toContainText("Your clinic code is 482913");
    // The body contains an <img onerror> and <b>: it must be literal text, not elements.
    await expect(rows.first().locator(".sms-body")).toContainText("<img src=x onerror=");
    await expect(rows.first().locator(".sms-body img, .sms-body b")).toHaveCount(0);
    expect(await page.title()).not.toBe("pwned");
    await expect(rows.nth(2)).toContainText("Failed:");
  });

  test("copy body, send a test SMS, and clear", async ({ page, context }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]).catch(() => {});
    await openApp(page, "sms");
    await page.getByRole("button", { name: "Copy message body" }).first().click();
    await page.getByRole("button", { name: "Send test SMS" }).click();
    await expect(page.getByTestId("sms-row").first()).toContainText("Test message from paddock");
    await page.getByRole("button", { name: "Delete all" }).click();
    await page.getByRole("button", { name: "Delete all" }).last().click();
    await expect(page.getByTestId("sms-base-url")).toHaveText("http://127.0.0.1:1026");
  });

  test("empty state shows the exact base URL", async ({ page }) => {
    await openApp(page, "sms", "?sms=none");
    await expect(page.getByText("No text messages yet")).toBeVisible();
    await expect(page.getByTestId("sms-base-url")).toHaveText("http://127.0.0.1:1026");
    await expect(page.getByRole("button", { name: "Send test SMS" })).toBeVisible();
  });

  test("the SMS tab sits next to Mail under Debug", async ({ page }) => {
    await openApp(page, "mail");
    await page.getByRole("tab", { name: "SMS" }).click();
    await expect(page.getByRole("heading", { name: "SMS" })).toBeVisible();
  });
});
