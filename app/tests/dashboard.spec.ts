/**
 * The daemon's /dashboard page, with its shared design system inlined as the daemon does it and
 * `/api/v1` mocked. (The real API is covered by crates/paddockd/tests/e2e_manage.rs.)
 */
import { readFileSync } from "node:fs";
import { test, expect, type Page } from "@playwright/test";

const src = (f: string) => readFileSync(new URL(`../../crates/paddockd/src/${f}`, import.meta.url), "utf8");
const html = src("dashboard.html").replace("<!--paddock-ui-->", () => `<style>${src("ui.css")}</style><script>${src("ui.js")}</script>`);
const ORIGIN = "http://dashboard.invalid";
const TOKEN = "a".repeat(64);
const APPROVE = "b".repeat(64);

async function open(page: Page) {
  const calls: { method: string; path: string; body: unknown }[] = [];
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route(`${ORIGIN}/**`, async (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    if (path === "/dashboard") return route.fulfill({ contentType: "text/html", body: html });
    if (req.headers().authorization !== `Bearer ${TOKEN}`) return route.fulfill({ status: 401, json: { error: "missing or wrong token" } });
    calls.push({ method: req.method(), path, body: req.postDataJSON() });
    const plan = { needs_approval: true, approve: APPROVE, steps: [{ command: "php artisan migrate:fresh" }], repos: [{ dir: "/s/shop", commands: [{ source: "paddock.toml", command: "<img src=x onerror=alert(1)>" }] }] };
    if (path.endsWith("/repo/plan")) return route.fulfill({ json: plan });
    if (path.endsWith("/repo/actions")) return route.fulfill({ json: { actions: [] } });
    if (path.endsWith("/repo/reset")) return route.fulfill({ status: 202, json: { job: "j1" } });
    // The first run comes back asking again, as when the code changed in between.
    if (path === "/api/v1/jobs/j1") {
      const first = calls.filter((c) => c.method === "POST").length === 1;
      return route.fulfill({ json: { state: "succeeded", result: first ? { ...plan, changed: true } : { message: "shop was reset" } } });
    }
    if (path === "/api/v1/sites") return route.fulfill({ json: { sites: [{ name: "shop", url: "http://shop.test", php: "8.4", secure: false }] } });
    if (path === "/api/v1/php") return route.fulfill({ json: [{ version: "8.4", default: true }] });
    return route.fulfill({ json: { text: "Done" } });
  });
  await page.goto(`${ORIGIN}/dashboard`);
  return { calls, errors };
}

const unlock = async (page: Page, token = TOKEN) => {
  await page.getByLabel("API token").fill(token);
  await page.getByRole("button", { name: "Unlock" }).click();
};

test.describe("daemon dashboard", () => {
  test("asks for the token and rejects a wrong one", async ({ page }) => {
    const { errors } = await open(page);
    await expect(page.getByText("paddock api token")).toBeVisible();
    await unlock(page, "wrong");
    await expect(page.getByRole("alert")).toContainText("not accepted");
    await unlock(page);
    await expect(page.getByRole("link", { name: "shop" })).toBeVisible();
    expect(errors).toEqual([]);
  });

  test("repo code runs only after the plan is shown and trusted; reset needs the name", async ({ page }) => {
    const { calls, errors } = await open(page);
    await unlock(page);
    await page.getByRole("button", { name: "Details" }).click();
    await page.getByRole("button", { name: "Reset database" }).click();
    const dialog = page.getByRole("dialog");
    await expect(dialog).toContainText("php artisan migrate:fresh");
    await expect(dialog).toContainText("<img src=x onerror=alert(1)>");
    const ok = dialog.getByRole("button", { name: "Trust and run" });
    await expect(ok).toBeDisabled();
    expect(calls.every((c) => c.method === "GET")).toBe(true);

    const posts = () => calls.filter((c) => c.method === "POST");
    const sent = { method: "POST", path: "/api/v1/sites/shop/repo/reset", body: { approve: APPROVE, confirm: "shop" } };
    await dialog.getByLabel("Type shop to confirm").fill("shop");
    await ok.click();
    await expect(dialog).toContainText("code changed");
    expect(posts()).toEqual([sent]);
    await dialog.getByLabel("Type shop to confirm").fill("shop");
    await ok.click();
    await expect.poll(posts).toEqual([sent, sent]);
    expect(errors).toEqual([]);
  });

  test("loading only reads; unlinking needs the site's name typed", async ({ page }) => {
    const { calls, errors } = await open(page);
    await unlock(page);
    await expect(page.getByRole("link", { name: "shop" })).toBeVisible();
    expect(calls.every((c) => c.method === "GET")).toBe(true);

    await page.getByRole("button", { name: "Unlink" }).click();
    const ok = page.getByRole("button", { name: "Confirm" });
    await page.getByLabel("Type the name to confirm").fill("sho");
    await expect(ok).toBeDisabled();
    await page.getByLabel("Type the name to confirm").fill("shop");
    await ok.click();
    await expect.poll(() => calls.find((c) => c.method === "DELETE")).toEqual({ method: "DELETE", path: "/api/v1/sites/shop", body: { confirm: "shop" } });
    expect(errors).toEqual([]);
  });
});
