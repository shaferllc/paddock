import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/* Language runtimes in mock mode (fixtures in src/lib/mock-runtimes.ts):
 *  Runtimes hub          Python, Ruby, Java, Bun, Deno, .NET and Elixir next to PHP, Node, Rust and Go
 *  a language screen     installed versions, make default, remove, install from the picker
 *  a site's Server tab   the Runtimes section: each language the project uses, the version, why, a picker
 * `?runtime=fail` fails every install. */

async function openSite(page: Page, name: string, query = "") {
  await openApp(page, "sites", query);
  await page.getByRole("button", { name: new RegExp(`^${name}\\b`) }).first().click();
  const dlg = page.locator("dialog.dlg.side[open]");
  await dlg.getByRole("tab", { name: "Server" }).click();
  const panel = dlg.getByTestId("site-runtimes");
  await panel.waitFor();
  return { dlg, panel };
}
const row = (panel: ReturnType<Page["locator"]>, title: string) => panel.locator(".lrow", { hasText: title });
const topDialog = (page: Page) => page.locator("dialog.dlg[open]").last();

test.describe("Runtimes hub and language screens", () => {
  test("lists every language Paddock manages", async ({ page }) => {
    await openApp(page, "runtimes");
    for (const name of ["PHP", "Node.js", "Rust", "Go", "Python", "Ruby", "Java", "Bun", "Deno", ".NET SDK", "Elixir"]) {
      await expect(page.getByRole("button", { name: new RegExp(`^${name}`) }).first()).toBeVisible();
    }
    await expect(page.locator(".lrow", { hasText: "Python" })).toContainText("2 installed");
    await expect(page.locator(".lrow", { hasText: "Bun" })).toContainText("Not installed yet");
    await expect(page.locator(".lrow", { hasText: ".NET SDK" })).toContainText("Not installed yet");
    await expect(page.locator(".lrow", { hasText: "Elixir" })).toContainText("1 installed");
  });

  test(".NET installs from Microsoft's metadata and says so before it does", async ({ page }) => {
    await openApp(page, "rt-dotnet");
    await expect(page.getByTestId("managed-dotnet")).toContainText("No .NET SDK installed");
    await page.getByRole("button", { name: "Install a version" }).first().click();
    await topDialog(page).getByRole("button", { name: "Install", exact: true }).click();
    const confirm = topDialog(page);
    await expect(confirm).toContainText("builds.dotnet.microsoft.com");
    await confirm.getByRole("button", { name: "Download and install" }).click();
    await expect(page.getByTestId("managed-dotnet").locator(".lrow", { hasText: ".NET SDK 9.0.321" })).toContainText("Default");
  });

  test("Elixir names the Erlang/OTP source it brings along", async ({ page }) => {
    await openApp(page, "rt-elixir");
    await expect(page.getByTestId("managed-elixir").locator(".lrow", { hasText: "Elixir 1.17.3" })).toContainText("Default");
    await page.getByRole("button", { name: "Install a version" }).first().click();
    await topDialog(page).getByRole("button", { name: "Install", exact: true }).click();
    await expect(topDialog(page)).toContainText("github.com/erlef/otp_builds");
  });

  test("a language screen makes a default and removes a version", async ({ page }) => {
    await openApp(page, "rt-python");
    const list = page.getByTestId("managed-python");
    await expect(list.locator(".lrow", { hasText: "Python 3.12.7" })).toContainText("Default");
    await list.locator(".lrow", { hasText: "Python 3.11.9" }).getByRole("button", { name: "Make default" }).click();
    await expect(list.locator(".lrow", { hasText: "Python 3.11.9" })).toContainText("Default");
    await expect(list.locator(".lrow", { hasText: "Python 3.12.7" })).not.toContainText("Default");
    // Removing asks first; cancelling keeps it.
    await list.getByRole("button", { name: "Remove Python 3.12.7" }).click();
    await topDialog(page).getByRole("button", { name: "Cancel" }).click();
    await expect(list.locator(".lrow", { hasText: "Python 3.12.7" })).toBeVisible();
    await list.getByRole("button", { name: "Remove Python 3.12.7" }).click();
    await topDialog(page).getByRole("button", { name: "Remove" }).click();
    await expect(list.locator(".lrow", { hasText: "Python 3.12.7" })).toHaveCount(0);
  });

  test("installing asks first, says where it comes from, and the first install becomes the default", async ({ page }) => {
    await openApp(page, "rt-deno");
    await expect(page.getByTestId("managed-deno")).toContainText("No Deno installed");
    await page.getByRole("button", { name: "Install a version" }).first().click();
    const dlg = topDialog(page);
    await expect(dlg).toContainText("checked against the vendor's published checksum");
    await dlg.getByRole("button", { name: "Install", exact: true }).click();
    const confirm = topDialog(page);
    await expect(confirm).toContainText("github.com/denoland/deno");
    await expect(confirm).toContainText("Nothing outside ~/.paddock is changed");
    await confirm.getByRole("button", { name: "Download and install" }).click();
    const list = page.getByTestId("managed-deno");
    await expect(list.locator(".lrow", { hasText: "Deno 2.9.8" })).toContainText("Default");
  });

  test("a failed install says so and installs nothing", async ({ page }) => {
    await openApp(page, "rt-bun", "?runtime=fail");
    await page.getByRole("button", { name: "Install a version" }).first().click();
    await topDialog(page).getByRole("button", { name: "Install", exact: true }).click();
    await topDialog(page).getByRole("button", { name: "Download and install" }).click();
    await expect(page.locator(".toast", { hasText: "connection refused" })).toBeVisible();
    await expect(page.getByTestId("managed-bun")).toContainText("No Bun installed");
  });
});

test.describe("A site's Runtimes section", () => {
  test("shows each language the project uses, the version and why", async ({ page }) => {
    const { panel } = await openSite(page, "fathom");
    const node = row(panel, "Node.js");
    await expect(node).toContainText("20.18.1");
    await expect(node).toContainText(".nvmrc says 20");
    const py = row(panel, "Python");
    await expect(py).toContainText("3.11.9");
    await expect(py).toContainText("pyproject.toml says >=3.10,<3.12");
    await expect(py).toContainText(".venv");
    // A language the project does not use is not listed.
    await expect(row(panel, "Go")).toHaveCount(0);
  });

  test("an uninstalled pin warns and falls back to the default", async ({ page }) => {
    const { panel } = await openSite(page, "ballast");
    const rust = row(panel, "Rust");
    await expect(rust).toContainText("1.82.0");
    await expect(rust).toContainText("rust-toolchain.toml says 1.80.0, which isn't installed");
  });

  test("shows a mix.exs requirement", async ({ page }) => {
    const { panel } = await openSite(page, "mast");
    await expect(row(panel, "Elixir")).toContainText("1.17.3");
    await expect(row(panel, "Elixir")).toContainText("mix.exs says ~> 1.17");
  });

  test("a .NET pin that is not installed says so", async ({ page }) => {
    const { panel } = await openSite(page, "ballast");
    await expect(row(panel, ".NET SDK")).toContainText("global.json says 9.0.300, which isn't installed");
    await expect(row(panel, ".NET SDK")).toContainText("none");
  });

  test("a language with nothing installed says so, and the picker offers to install it", async ({ page }) => {
    const { panel } = await openSite(page, "mast");
    const bun = row(panel, "Bun");
    await expect(bun).toContainText("none");
    await expect(bun).toContainText("No version is installed");
    await expect(row(panel, "Node.js")).toContainText("Paddock's default");
  });

  test("pinning another installed version writes the pin and updates the row", async ({ page }) => {
    const { panel } = await openSite(page, "fathom");
    const node = row(panel, "Node.js");
    await node.getByLabel("Node.js version for fathom").selectOption("22.11.0");
    await expect(page.locator(".toast", { hasText: "Node.js 22.11.0 pinned for fathom" })).toBeVisible();
    await expect(row(panel, "Node.js")).toContainText(".nvmrc says 22.11.0");
    await expect(row(panel, "Node.js")).toContainText("22.11.0");
  });

  test("installing from the picker asks first, then pins the site to it", async ({ page }) => {
    const { panel } = await openSite(page, "mast");
    await row(panel, "Bun").getByLabel("Bun version for mast").selectOption({ label: "Install another version…" });
    const dlg = topDialog(page);
    await expect(dlg).toContainText("Install Bun");
    await dlg.getByRole("button", { name: "Install", exact: true }).click();
    const confirm = topDialog(page);
    await expect(confirm).toContainText("Then it pins mast to it (.bun-version)");
    // Declining installs nothing.
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(row(panel, "Bun")).toContainText("none");
    await dlg.getByRole("button", { name: "Install", exact: true }).click();
    await topDialog(page).getByRole("button", { name: "Download and install" }).click();
    await expect(row(panel, "Bun")).toContainText(".bun-version says 1.4.5");
  });

  test("a site that uses none of them gets a plain empty state", async ({ page }) => {
    await openApp(page, "sites");
    await page.getByRole("button", { name: /^docs\b/ }).first().click();
    const dlg = page.locator("dialog.dlg.side[open]");
    await dlg.getByRole("tab", { name: "Server" }).click();
    await expect(dlg.getByTestId("site-runtimes")).toContainText("No languages found");
  });
});
