import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/** The first mock message is hostile: script, onload handler, tracking pixel, remote CSS. */
async function openMail(page: Page, query = "") {
  const trackers: string[] = [];
  // Serve the tracker locally so loading it (after opt-in) is not a console error.
  await page.route("https://tracker.example/**", (route) => {
    trackers.push(route.request().url());
    return route.fulfill({ status: 200, contentType: "image/gif", body: Buffer.from("R0lGODlhAQABAAAAACw=", "base64") });
  });
  await openApp(page, "mail", query);
  await expect(page.locator("iframe.mail-frame")).toBeVisible();
  return trackers;
}

test.describe("mail viewer", () => {
  test("HTML, Text, Source and Headers tabs", async ({ page }) => {
    await openMail(page);
    const tab = (n: string) => page.getByRole("tab", { name: n, exact: true });
    await expect(tab("HTML")).toHaveAttribute("aria-selected", "true");

    await tab("Text").click();
    await expect(page.locator(".mail-pane pre")).toContainText("Someone requested a password reset");
    await expect(page.locator("iframe.mail-frame")).toHaveCount(0);

    await tab("Source").click();
    await expect(page.locator(".mail-pane pre")).toContainText("Subject: Reset your password");

    await tab("Headers").click();
    await expect(page.locator(".mail-pane table")).toContainText("Message-ID");
    await expect(page.locator(".mail-pane table")).toContainText("no-reply@beacon.test");

    await tab("HTML").click();
    await expect(page.locator("iframe.mail-frame")).toBeVisible();
  });

  test("the preview is a locked-down sandboxed iframe with remote content blocked", async ({ page }) => {
    const trackers = await openMail(page);
    const frame = page.locator("iframe.mail-frame");
    // Empty sandbox attribute: every restriction on. No scripts, no same-origin, no navigation.
    expect(await frame.getAttribute("sandbox")).toBe("");
    const sandbox = (await frame.getAttribute("sandbox")) ?? "";
    expect(sandbox).not.toContain("allow-scripts");
    expect(sandbox).not.toContain("allow-same-origin");
    expect(sandbox).not.toContain("allow-top-navigation");

    const srcdoc = (await frame.getAttribute("srcdoc")) ?? "";
    expect(srcdoc).toContain("Content-Security-Policy");
    expect(srcdoc).toContain("default-src 'none'");
    expect(srcdoc).toContain("img-src data:");
    expect(srcdoc).not.toContain("https: http:");
    // Active content and remote references are gone before the browser sees them.
    expect(srcdoc).not.toMatch(/<script/i);
    expect(srcdoc).not.toMatch(/onload=/i);
    expect(srcdoc).not.toContain("tracker.example");
    // Inline (cid-resolved) images and the message itself are kept.
    expect(srcdoc).toContain("data:image/png;base64,");
    expect(srcdoc).toContain("Reset your password");

    // The injected script never ran in the app, and nothing was requested.
    await expect(page).not.toHaveTitle("pwned");
    expect(await page.evaluate(() => document.title)).not.toMatch(/pwned/);
    expect(trackers).toEqual([]);
    await expect(page.getByText("2 remote resources blocked")).toBeVisible();
  });

  test("Load remote images is an explicit per-message opt-in", async ({ page }) => {
    const trackers = await openMail(page);
    expect(trackers).toEqual([]);
    await page.getByRole("button", { name: "Load remote images" }).click();
    await expect(page.getByText("Remote images loaded")).toBeVisible();
    const frame = page.locator("iframe.mail-frame");
    const srcdoc = (await frame.getAttribute("srcdoc")) ?? "";
    expect(srcdoc).toContain("tracker.example/pixel.gif");
    expect(srcdoc).toContain("img-src data: https: http:");
    // Scripts stay dead even with remote content on.
    expect(srcdoc).not.toMatch(/<script/i);
    expect(await frame.getAttribute("sandbox")).toBe("");
    await expect.poll(() => trackers.length).toBeGreaterThan(0);

    await page.getByRole("button", { name: "Block again" }).click();
    expect(((await frame.getAttribute("srcdoc")) ?? "")).not.toContain("tracker.example");
  });

  test("Mobile / Tablet / Desktop width toggle", async ({ page }) => {
    await openMail(page);
    const wrap = page.locator(".mail-frame-wrap");
    const group = page.getByRole("group", { name: "Preview width" });
    await expect(group.getByRole("button", { name: "Desktop" })).toHaveAttribute("aria-pressed", "true");
    await group.getByRole("button", { name: "Mobile" }).click();
    await expect(wrap).toHaveCSS("max-width", "375px");
    await expect(group.getByRole("button", { name: "Mobile" })).toHaveAttribute("aria-pressed", "true");
    await group.getByRole("button", { name: "Tablet" }).click();
    await expect(wrap).toHaveCSS("max-width", "768px");
    await group.getByRole("button", { name: "Desktop" }).click();
    await expect(wrap).toHaveCSS("max-width", "100%");
  });

  test("link checking runs only on request and says it visits the links", async ({ page }) => {
    await openMail(page);
    await expect(page.locator("dialog[open]")).toHaveCount(0);
    await page.getByRole("button", { name: "Check links" }).click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg).toContainText("visits the links");
    await expect(dlg).toContainText("No cookies or logins are sent");
    // Nothing has been checked yet.
    await expect(dlg.locator("table")).toHaveCount(0);
    const allow = dlg.getByLabel(/private network addresses/);
    await expect(allow).not.toBeChecked();
    await dlg.getByRole("button", { name: /^Check \d+ link/ }).click();
    await expect(dlg.locator("table tbody tr")).toHaveCount(1);
    await expect(dlg.locator("table")).toContainText("200");
    await expect(dlg.locator("table")).toContainText("https://beacon.test/reset-password/9f3c1a");
    await dlg.getByRole("button", { name: "Close" }).click();
    await expect(page.locator("dialog[open]")).toHaveCount(0);
  });

  test("spam score badge and panel are labelled as an estimate", async ({ page }) => {
    await openMail(page);
    await page.getByRole("button", { name: "Spam score", exact: true }).click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg).toContainText("built-in checks, not a real spam filter");
    await expect(dlg).toContainText("MISSING_MID");
    await dlg.getByRole("button", { name: "Close" }).click();
    await expect(page.getByRole("button", { name: /Spam score 2\.0 of 5\.0, estimate/ })).toBeVisible();
  });

  test("forwarding needs an explicit confirm that names the destination", async ({ page }) => {
    await openMail(page);
    await page.getByRole("button", { name: "Forward…" }).click();
    const dlg = page.locator("dialog.dlg[open]");
    await dlg.getByLabel("Send to").fill("not-an-address");
    await dlg.getByRole("button", { name: "Review" }).click();
    await expect(dlg).toContainText("Enter one valid email address");

    await dlg.getByLabel("Send to").fill("real@dest.test");
    await dlg.getByRole("button", { name: "Review" }).click();
    await expect(dlg).toContainText("real@dest.test");
    await expect(dlg).toContainText("smtp.example.com:587");
    // Nothing is sent until the explicit button.
    await expect(page.locator(".toast")).toHaveCount(0);
    await dlg.getByRole("button", { name: "Back" }).click();
    await expect(dlg.getByLabel("Send to")).toBeVisible();
    await dlg.getByRole("button", { name: "Review" }).click();
    await dlg.getByRole("button", { name: "Send to real@dest.test" }).click();
    await expect(page.getByText("Forwarded to real@dest.test")).toBeVisible();
    await expect(page.locator("dialog[open]")).toHaveCount(0);
  });

  test("forward explains how to add an SMTP profile when none exists", async ({ page }) => {
    await openMail(page, "?smtp=none");
    await page.getByRole("button", { name: "Forward…" }).click();
    const dlg = page.locator("dialog.dlg[open]");
    await expect(dlg).toContainText("No SMTP server is set up yet");
    await expect(dlg).toContainText("paddock mail smtp add");
    await expect(dlg).toContainText("--password-stdin");
  });
});
