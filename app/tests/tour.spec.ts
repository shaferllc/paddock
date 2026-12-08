import { readFileSync, readdirSync } from "node:fs";
import type { Page } from "@playwright/test";
import { test, expect, openApp } from "./fixtures";

type Stop = { id: string; route: string; tool?: string; needs?: string };
const meta = (page: Page) => page.evaluate(() => (window as any).__paddock as { screens: string[]; stops: Stop[] });
const panel = (page: Page) => page.getByRole("complementary", { name: "Guided tour" });

async function start(page: Page, route = "walkthrough") {
  await openApp(page, route);
  if (route === "walkthrough") await page.getByRole("button", { name: "Guided tour" }).click();
  await settled(page);
}
const settled = (page: Page) => expect(page.getByTestId("tour-note").filter({ hasText: "Opening…" })).toHaveCount(0, { timeout: 15_000 });
async function jump(page: Page, id: string) {
  await panel(page).getByLabel("Jump to stop").selectOption(id);
  await settled(page);
}
const overlaps = (page: Page, sel: string) => page.evaluate((s) => {
  const p = document.querySelector(".tour")!.getBoundingClientRect();
  return [...document.querySelectorAll(s)].filter((el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.left < p.right - 1 && r.right > p.left + 1 && r.top < p.bottom - 1 && r.bottom > p.top + 1;
  }).length;
}, sel);

/** Every file that builds a tab strip. A new one needs a tour stop for each of its tabs, then an entry here. */
const TAB_STRIPS: Record<string, number> = { "main.ts": 1, "lib/newsite.ts": 1, "lib/tinker/panels.ts": 1 /* appear after a run: the tinker-output stop */, "screens/mailview.ts": 1, "screens/runtimes.ts": 1, "screens/sharing.ts": 1, "screens/sites.ts": 1, "screens/wpscreen.ts": 1 };

test("no tab strip appears without being listed for the tour", () => {
  const found: Record<string, number> = {};
  for (const f of readdirSync("src", { recursive: true }) as string[]) {
    if (!f.endsWith(".ts") || f.replace(/\\/g, "/") === "lib/dom.ts") continue;
    const n = readFileSync(`src/${f}`, "utf8").match(/(?<![\w.])tabs\(/g)?.length;
    if (n) found[f.replace(/\\/g, "/")] = n;
  }
  expect(found).toEqual(TAB_STRIPS);
});

test("every route and tab has a stop, every stop opens, and nothing is changed", async ({ page }) => {
  test.setTimeout(240_000);
  await page.addInitScript(() => { (window as any).__calls = []; (window as any).__blocked = []; });
  await start(page);
  const { screens, stops } = await meta(page);
  expect(screens.filter((id) => !stops.some((s) => s.route === id)), "screens without a tour stop").toEqual([]);

  const offered = new Set<string>(), selected = new Set<string>(), missing: string[] = [];
  for (const s of stops) {
    await jump(page, s.id);
    const note = (await page.getByTestId("tour-note").allTextContents()).join("");
    if (note && !s.tool) missing.push(`${s.id}: ${note}`);
    if (s.tool) expect(await page.evaluate(() => (window as any).__tourWindow)).toBe(s.tool);
    const seen = await page.evaluate(() => {
      const scope = [...document.querySelectorAll("dialog[open]")].pop() ?? document.getElementById("main")!;
      const strip = scope.querySelector("dialog[open] .tabs, .tabs:not(.view-tabs)");
      const kind = scope.matches("dialog") ? "dialog" : "main";
      return [...(strip?.querySelectorAll("[role=tab]") ?? [])].map((t) => ({ name: `${kind}:${t.firstChild!.textContent}`, on: t.getAttribute("aria-selected") === "true" }));
    });
    for (const t of seen) { offered.add(`${s.route} ${t.name}`); if (t.on) selected.add(`${s.route} ${t.name}`); }
  }
  // The mock has no newer Postgres to upgrade to, and request capture is off there.
  expect(missing.filter((m) => !/^(db-upgrade|site-request):/.test(m)), "stops that could not open on the mock setup").toEqual([]);
  expect([...offered].filter((t) => !selected.has(t)), "tabs without a tour stop").toEqual([]);

  const calls = await page.evaluate(() => (window as any).__calls as string[][]);
  const changing = calls.filter(([cmd, ...a]) => cmd !== "paddock_json" && cmd !== "dumps_snapshot" && cmd !== "tool_counts" && cmd !== "wp_read" && !/^(status|version|ping|paths|changelog|logs|mail show|db list|fpm slow|daemon status|go status|rust status|laravel status|resolution$|tinker languages|tinker conn list|tinker history|tinker snippet list|tinker ai key status|reverb logs|queue logs|worker logs|box logs|share logs)( |$)/.test(a.join(" ")));
  expect(changing, "commands that are not reads").toEqual([]);
  expect(await page.evaluate(() => (window as any).__blocked)).toEqual([]);
});

test("every daemon page has a stop", () => {
  const rust = readFileSync("src-tauri/src/main.rs", "utf8");
  const ids = [...rust.slice(rust.indexOf("const TOOLS:"), rust.indexOf("fn tool_url")).matchAll(/^\s*\("([a-z-]+)",/gm)].map((m) => m[1]);
  expect(ids.length).toBeGreaterThan(20);
  const stops = readFileSync("src/screens/tour-stops.ts", "utf8");
  expect(ids.filter((id) => !stops.includes(`tool("${id}"`))).toEqual([]);
});

test("comments are saved as typed, resume after a reload and make a report", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await start(page);
  await panel(page).getByRole("button", { name: "Next" }).click();
  await settled(page);
  await expect(page.getByTestId("tour-count")).toContainText("2 of");
  await panel(page).getByRole("button", { name: "Don't like" }).click();
  await panel(page).getByLabel("Comment").fill("the banner shouts\nsecond line");
  await expect.poll(() => page.evaluate(() => (window as any).__tourSaved ?? "")).toContain("> the banner shouts\n> second line");
  const md: string = await page.evaluate(() => (window as any).__tourSaved);
  for (const part of ["## Don't like: Sites: Health banner and Fix", "- Stop: health-banner", "- Route: #/sites", "- Mark: Don't like", "- App version: mock"]) expect(md).toContain(part);

  await page.reload();
  await page.locator("main .view").waitFor();
  await page.keyboard.press("ControlOrMeta+k");
  await page.keyboard.type("Start the guided tour");
  await page.keyboard.press("Enter");
  await settled(page);
  await expect(page.getByTestId("tour-title")).toHaveText("Health banner and Fix");
  await expect(panel(page).getByLabel("Comment")).toHaveValue("the banner shouts\nsecond line");
  await panel(page).getByRole("button", { name: "Copy report" }).click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toContain("the banner shouts");
});

test("keyboard moves and marks, but not while typing", async ({ page }) => {
  await start(page);
  await jump(page, "proxies");
  await panel(page).focus();
  await page.keyboard.press("4");
  await expect(panel(page).getByRole("button", { name: "Broken" })).toHaveAttribute("aria-pressed", "true");
  await page.keyboard.press("ArrowRight");
  await settled(page);
  await expect(page.getByTestId("tour-title")).toHaveText("Import");
  await page.keyboard.press("c");
  await page.keyboard.type("1 2 3");
  await expect(panel(page).getByLabel("Comment")).toHaveValue("1 2 3");
  await page.keyboard.press("Escape");
  await page.keyboard.press("ArrowLeft");
  await settled(page);
  await expect(page.getByTestId("tour-title")).toHaveText("Hostnames");
});

test("works beside a drawer and covers nothing at the smallest window", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 560 });
  await start(page);
  await jump(page, "site-server");
  const text = panel(page).getByLabel("Comment");
  await text.click();
  await text.fill("drawer note");
  await expect(page.locator("dialog.side[open]")).toBeVisible();
  for (const side of ["bottom", "left", "right"]) {
    await panel(page).getByRole("button", { name: `Dock ${side}` }).click();
    await page.waitForTimeout(350); // the drawer's slide-in
    expect(await overlaps(page, "dialog[open], .shell"), side).toBe(0);
    await expect(panel(page).getByRole("button", { name: "Next" })).toBeInViewport();
    await expect(text).toBeInViewport();
  }
  await panel(page).getByRole("button", { name: "Collapse" }).click();
  expect(await overlaps(page, "dialog[open], .shell")).toBe(0);
  await panel(page).getByRole("button", { name: "Expand tour panel" }).click();
  await panel(page).getByRole("button", { name: "Next" }).click();
  await settled(page);
  await expect(page.getByTestId("tour-title")).toHaveText("Server: PHP extensions");
});

test("comments anywhere, also over an open dialog with the tour off", async ({ page }) => {
  await openApp(page, "services");
  await page.getByRole("button", { name: "Add a service" }).first().click();
  await page.keyboard.press("ControlOrMeta+Shift+M");
  await panel(page).getByLabel("Comment").fill("too many engines");
  await expect.poll(() => page.evaluate(() => (window as any).__tourSaved ?? "")).toContain("- Route: #/services > Add a service");
  await expect(page.getByRole("dialog", { name: "Add a service" })).toBeVisible();
  await panel(page).getByRole("button", { name: "End tour" }).click();
  // Dialogs are modal again afterwards.
  await page.getByRole("button", { name: "Add a service" }).first().click();
  expect(await page.evaluate(() => document.querySelector("dialog[open]")!.matches(":modal"))).toBe(true);
});
