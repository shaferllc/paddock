import { test, expect, openApp } from "./fixtures";

/* Sharing: provider chooser, every state the daemon can report, and the auth/expiry controls.
 * Runs against the mock fixtures (mock-ops.ts): `?cloudflared=missing` and `?token=missing`
 * simulate an unready machine. Every test also fails on a console error (see fixtures). */

const block = (page: import("@playwright/test").Page, site: string) => page.locator(`.share-block[data-site="${site}"]`);

test.describe("sharing screen", () => {
  test("lists every state with its provider, status and URL", async ({ page }) => {
    await openApp(page, "sharing");
    await expect(page.getByRole("heading", { name: "Sharing", level: 1 })).toBeVisible();

    const beacon = block(page, "beacon");
    await expect(beacon).toHaveAttribute("data-state", "live");
    await expect(beacon).toContainText("Jetty");
    await expect(beacon).toContainText("beacon-tom.tunnels.usejetty.online");
    await expect(beacon).toContainText("Password");

    const stoop = block(page, "stoop");
    await expect(stoop).toContainText("Cloudflare quick");
    await expect(stoop).toContainText("trycloudflare.com");
    await expect(stoop.getByText("This link changes when it restarts")).toBeVisible();

    await expect(block(page, "fathom")).toHaveAttribute("data-state", "connecting");
    await expect(block(page, "fathom")).toContainText("Cloudflare named");
    await expect(block(page, "docs")).toHaveAttribute("data-state", "reconnecting");
    await expect(block(page, "docs")).toContainText("reconnecting");
  });

  test("an unreserved Jetty label becomes an actionable message with the Domains hint", async ({ page }) => {
    await openApp(page, "sharing");
    const harbor = block(page, "harbor");
    await expect(harbor).toHaveAttribute("data-state", "failed");
    const help = harbor.locator(".note.bad");
    await expect(help).toContainText("That name isn't reserved for your crew");
    await expect(help).toContainText("not reserved for your crew");
    await expect(help).toContainText("jetty domains");
    await expect(help.getByRole("button", { name: "Copy command" })).toBeVisible();
    // The way out is one click: back to the Jetty form with the name field focused.
    await help.getByRole("button", { name: "Pick another name" }).click();
    await expect(page.getByLabel("Link name")).toBeFocused();
  });

  test("a named tunnel with no token says how to store one", async ({ page }) => {
    await openApp(page, "sharing");
    const mast = block(page, "mast");
    await expect(mast.locator(".note")).toContainText("No Cloudflare token stored");
    await expect(mast.locator(".note")).toContainText("paddock share token set cloudflare");
  });

  test("the provider chooser switches the form", async ({ page }) => {
    await openApp(page, "sharing");
    const chooser = page.getByTestId("provider-chooser");
    await expect(chooser.getByRole("tab", { name: "Jetty" })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByLabel("Link name")).toBeVisible();
    await expect(page.getByLabel("Public hostname")).toHaveCount(0);

    await chooser.getByRole("tab", { name: "Cloudflare quick" }).click();
    await expect(chooser.getByRole("tab", { name: "Cloudflare quick" })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByLabel("Link name")).toHaveCount(0);
    await expect(page.getByLabel("Public hostname")).toHaveCount(0);
    await expect(page.getByText("The link changes every time it restarts")).toBeVisible();

    await chooser.getByRole("tab", { name: "Cloudflare named" }).click();
    await expect(page.getByLabel("Public hostname")).toBeVisible();
    await expect(page.getByText("Point the hostname at Paddock")).toBeVisible();

    await chooser.getByRole("tab", { name: "Jetty" }).click();
    await expect(page.getByLabel("Link name")).toBeVisible();
  });

  test("cloudflared missing: install help, and no way to start a Cloudflare share", async ({ page }) => {
    await openApp(page, "sharing", "?cloudflared=missing");
    const start = page.getByRole("button", { name: "Start sharing" });
    await expect(start).toBeEnabled(); // Jetty is ready
    await page.getByTestId("provider-chooser").getByRole("tab", { name: "Cloudflare quick" }).click();
    const help = page.locator('.note[data-help="cloudflared isn\'t installed"]');
    await expect(help).toContainText("brew install cloudflared");
    await expect(help).toContainText("never installs it for you");
    await expect(start).toBeDisabled();
    await page.getByTestId("provider-chooser").getByRole("tab", { name: "Jetty" }).click();
    await expect(start).toBeEnabled();
  });

  test("token missing: named needs it, quick doesn't", async ({ page }) => {
    await openApp(page, "sharing", "?token=missing");
    const chooser = page.getByTestId("provider-chooser");
    const start = page.getByRole("button", { name: "Start sharing" });
    await chooser.getByRole("tab", { name: "Cloudflare quick" }).click();
    await expect(start).toBeEnabled();
    await chooser.getByRole("tab", { name: "Cloudflare named" }).click();
    const help = page.locator('.note[data-help="No Cloudflare token stored"]').first();
    await expect(help).toContainText("pbpaste | paddock share token set cloudflare");
    await expect(start).toBeDisabled();
  });

  test("starting a Cloudflare quick tunnel shows its new link", async ({ page }) => {
    await openApp(page, "sharing");
    await page.getByLabel("Site to share").selectOption("foghorn");
    await page.getByTestId("provider-chooser").getByRole("tab", { name: "Cloudflare quick" }).click();
    await page.getByRole("button", { name: "Start sharing" }).click();
    const row = block(page, "foghorn");
    await expect(row).toBeVisible();
    await expect(row).toHaveAttribute("data-provider", "cloudflare");
    await expect(row).toContainText("trycloudflare.com");
    await expect(row.getByText("This link changes when it restarts")).toBeVisible();
  });

  test("starting with a password shows it once, and an expiry shows a countdown", async ({ page }) => {
    await openApp(page, "sharing");
    await page.getByLabel("Site to share").selectOption("brig");
    await page.getByLabel("Link name").fill("brig-demo");
    await page.getByRole("switch", { name: "Ask for a password" }).click();
    await page.getByLabel("Username", { exact: true }).fill("reviewer");
    await page.getByLabel("Stop sharing after").selectOption("2h");
    await page.getByRole("button", { name: "Start sharing" }).click();

    const dlg = page.getByRole("dialog", { name: "Password for brig" });
    await expect(dlg).toBeVisible();
    await expect(dlg.getByTestId("share-password")).toContainText("reviewer");
    await expect(dlg.getByTestId("share-password")).toContainText(/[a-z2-9]{20}/);
    await dlg.getByRole("button", { name: "Done" }).click();

    const row = block(page, "brig");
    await expect(row).toContainText("brig-demo.tunnels.usejetty.online");
    await expect(row).toContainText("Password");
    await expect(row).toContainText(/Stops in 1h/);
  });

  test("password and expiry can be changed on a live share", async ({ page }) => {
    await openApp(page, "sharing");
    const stoop = block(page, "stoop");
    await expect(stoop).not.toContainText("Password");

    await stoop.getByRole("switch", { name: "Password for stoop" }).click();
    const dlg = page.getByRole("dialog", { name: "Password for stoop" });
    await expect(dlg).toBeVisible();
    await dlg.getByRole("button", { name: "Done" }).click();
    await expect(block(page, "stoop")).toContainText("Password");

    await block(page, "stoop").getByLabel("Auto-off for stoop").selectOption("30m");
    await expect(block(page, "stoop")).toContainText(/Stops in (29|30)m/);

    // And off again.
    await block(page, "stoop").getByRole("switch", { name: "Password for stoop" }).click();
    await expect(block(page, "stoop")).not.toContainText("Password");
  });

  test("restart gives a quick tunnel a new link; stop removes the share", async ({ page }) => {
    await openApp(page, "sharing");
    const stoop = block(page, "stoop");
    const before = await stoop.locator(".mono").first().textContent();
    await stoop.getByRole("button", { name: "Restart stoop" }).click();
    await expect(block(page, "stoop").locator(".mono").first()).not.toHaveText(before!);

    await block(page, "stoop").getByRole("button", { name: "Stop sharing stoop" }).click();
    await expect(block(page, "stoop")).toHaveCount(0);
  });

  test("QR code and logs open for a shared site", async ({ page }) => {
    await openApp(page, "sharing");
    const beacon = block(page, "beacon");
    await beacon.getByRole("button", { name: "QR code for beacon" }).click();
    await expect(beacon.locator("pre.qr")).toBeVisible();
    await beacon.getByRole("button", { name: "Logs for beacon" }).click();
    const dlg = page.getByRole("dialog", { name: "beacon tunnel log" });
    await expect(dlg).toContainText("Registered tunnel connection");
    await dlg.getByRole("contentinfo").getByRole("button", { name: "Close" }).click();
  });

  test("the command palette can start each kind of share", async ({ page }) => {
    await openApp(page, "sharing");
    await page.keyboard.press("Control+k");
    await page.getByRole("combobox", { name: "Search commands" }).fill("cloudflare quick");
    await expect(page.getByRole("option", { name: /Share a site with a Cloudflare quick tunnel/ })).toBeVisible();
    await page.keyboard.press("Enter");
    await expect(page.getByTestId("provider-chooser").getByRole("tab", { name: "Cloudflare quick" })).toHaveAttribute("aria-selected", "true");
  });
});
