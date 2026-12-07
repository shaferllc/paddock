import { test, expect, openApp } from "./fixtures";
import type { Page } from "@playwright/test";

/** Tinker in mock mode: `src/lib/mock-tinker.ts` fakes `paddock tinker …`. The scenario is picked by words in the code. */
const open = async (page: Page) => {
  await openApp(page, "tinker");
  await page.locator(".cm-content").waitFor();
};
const setCode = (page: Page, code: string) => page.evaluate((c) => (window as any).__tkEditor.setDoc(c), code);
const getCode = (page: Page) => page.evaluate(() => (window as any).__tkEditor.getDoc() as string);
const runCode = async (page: Page, code: string) => {
  await setCode(page, code);
  await page.getByRole("button", { name: "Run", exact: true }).click();
  await expect(page.locator(".tk-stats .pill").first()).not.toHaveText(/running/);
};
const outTab = (page: Page, name: string) => page.locator(".tk-output").getByRole("tab", { name });
const rec = (page: Page) => page.evaluate(() => JSON.parse(JSON.stringify((window as any).__tinker)));

test.describe("tinker screen", () => {
  test("renders an editor with line numbers, PHP highlighting and an empty output state", async ({ page }) => {
    await open(page);
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Tinker");
    await expect(page.locator(".cm-lineNumbers")).toBeVisible();
    await expect(page.locator(".tk-output")).toContainText("Nothing run yet");
    await expect(page.getByRole("tab", { name: /Scratch 1/ })).toHaveAttribute("aria-selected", "true");
    await setCode(page, "$a = 'x'; // note\nfunction f() { return 1; }");
    expect(await page.locator(".cm-content span[class*='ͼ']").count()).toBeGreaterThan(3); // highlighted tokens
  });

  test("a language can be picked: starter snippet, --lang and its runtime", async ({ page }) => {
    await open(page);
    const lang = page.getByRole("combobox", { name: "Language" });
    await expect(lang).toContainText("Auto (PHP)");
    await lang.selectOption("python");
    await expect.poll(() => getCode(page)).toBe("import sys\nsys.version");
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect(page.locator(".tk-stats")).toContainText("python (mock)");
    const args = (await rec(page)).runs.at(-1).args;
    expect(args[args.indexOf("--lang") + 1]).toBe("python");
    expect(args).not.toContain("--write");
  });

  test("switching language never replaces code the user wrote", async ({ page }) => {
    await open(page);
    await setCode(page, "my own code");
    await page.getByRole("combobox", { name: "Language" }).selectOption("ruby");
    expect(await getCode(page)).toBe("my own code");
  });

  test("SQL is read-only until writes are switched on", async ({ page }) => {
    await open(page);
    await page.getByRole("combobox", { name: "Language" }).selectOption("sql");
    await runCode(page, "select 1");
    await expect(page.locator(".tk-stats")).toContainText("sql (mock)");
    expect((await rec(page)).runs.at(-1).args).not.toContain("--write");
    await page.getByRole("switch", { name: "Allow SQL writes" }).click();
    await runCode(page, "delete from t");
    await expect.poll(async () => (await rec(page)).runs.at(-1).args).toContain("--write");
  });

  test("a run shows every kind of event", async ({ page }) => {
    await open(page);
    await runCode(page, "// everything");
    const out = page.locator(".tk-output");
    await expect(out).toContainText("Hello from Tinker");
    await expect(out.locator(".tk-num", { hasText: "42" })).toBeVisible();
    await expect(out).toContainText("Paddock");
    await expect(out).toContainText("2 hours ago");
    await expect(out).toContainText("Status::Active");
    await expect(out).toContainText("Closure");
    await expect(out).toContainText("line two");
    await expect(out.locator(".tk-item.warning")).toContainText("Undefined variable $foo");
    await expect(out.locator('[data-stat="ms"]')).toHaveText(/321/);
    await expect(out.locator('[data-stat="queries"]')).toHaveText("5 queries");
    await expect(out.locator(".tk-stats")).toContainText("laravel · PHP 8.4.2");
    for (const [tab, text] of [["Queries", "select count"], ["Mail", "Welcome aboard"], ["Logs", "User 1 logged in"], ["Warnings", "Undefined variable"]] as const) {
      await outTab(page, new RegExp(tab)).click();
      await expect(out).toContainText(text);
    }
  });

  test("a collection of records renders as a sortable, searchable table", async ({ page, context }) => {
    await context.grantPermissions(["clipboard-read", "clipboard-write"]);
    await open(page);
    await runCode(page, "User::all() // table");
    const table = page.locator(".tk-table").first();
    await expect(table.locator("thead th")).toHaveText(["id", "name", "email", "is_admin", "created_at"]);
    const names = () => table.locator("tbody tr td:nth-child(2)").allTextContents();
    expect(await names()).toEqual(["Ada", "Cyrus", "Bea", "Dara"]);
    await table.getByRole("button", { name: "name" }).click();
    expect(await names()).toEqual(["Ada", "Bea", "Cyrus", "Dara"]);
    await expect(table.locator("th").nth(1)).toHaveAttribute("aria-sort", "ascending");
    await table.getByRole("button", { name: "name" }).click();
    expect(await names()).toEqual(["Dara", "Cyrus", "Bea", "Ada"]);
    await table.getByRole("button", { name: "id" }).click();
    expect(await table.locator("tbody tr td:nth-child(1)").allTextContents()).toEqual(["1", "2", "3", "4"]); // numeric, not lexical
    await page.getByLabel("Filter rows").first().fill("cyr");
    await expect(table.locator("tbody tr")).toHaveCount(1);
    await expect(page.locator(".tk-tools").first()).toContainText("1 of 4 rows");
    await page.getByRole("button", { name: "Copy JSON" }).first().click();
    expect(JSON.parse(await page.evaluate(() => navigator.clipboard.readText()))).toEqual([expect.objectContaining({ name: "Cyrus", id: 3 })]);
    await page.getByRole("button", { name: "Copy CSV" }).first().click();
    expect(await page.evaluate(() => navigator.clipboard.readText())).toMatch(/^id,name,email,is_admin,created_at\n3,Cyrus,cyrus@example.test,false,/);
    // the plain array of records is a table too
    await expect(page.locator(".tk-table").nth(1).locator("thead th")).toHaveText(["sku", "qty"]);
    await page.getByRole("button", { name: "Tree" }).first().click();
    await expect(page.locator(".tk-table")).toHaveCount(1);
  });

  test("Eloquent models render as cards with dirty badges and relations", async ({ page }) => {
    await open(page);
    await runCode(page, "User::first() // model");
    const cards = page.locator(".tk-model");
    await expect(cards).toHaveCount(2);
    await expect(cards.first()).toContainText("User");
    await expect(cards.first()).toContainText("users");
    await expect(cards.first().locator(".pill", { hasText: "1 dirty" })).toBeVisible();
    await expect(cards.first().locator(".tk-attr.dirty")).toContainText("name");
    await expect(cards.first().getByRole("button", { name: /posts/ })).toBeVisible();
    await cards.first().getByRole("button", { name: /posts/ }).click();
    await expect(cards.first()).toContainText("Hello");
    await expect(cards.nth(1).locator(".pill", { hasText: "new" })).toBeVisible();
  });

  test("query panel shows timings, slow queries, interpolation and N+1 detection", async ({ page }) => {
    await open(page);
    await runCode(page, "// queries");
    await outTab(page, /Queries/).click();
    const qs = page.locator(".tk-q");
    await expect(qs).toHaveCount(5);
    await expect(page.locator(".tk-qbar")).toContainText("5 queries");
    await expect(page.locator(".tk-qbar")).toContainText("duplicate queries");
    await expect(qs.locator(".pill", { hasText: "N+1 ×3" })).toHaveCount(3);
    await expect(page.locator('.tk-q[data-slow="true"]')).toHaveCount(1);
    await expect(page.locator('.tk-q[data-slow="true"]')).toContainText("180.5 ms");
    await expect(qs.first()).toContainText("bindings: [1]");
    await page.getByLabel("Interpolate bindings").check();
    await expect(page.locator(".tk-sql").nth(1)).toHaveText("select * from `posts` where `user_id` = 1");
    await expect(qs.first()).not.toContainText("bindings:");
  });

  test("mail and html previews are sandboxed iframes with no script or same-origin rights", async ({ page }) => {
    await open(page);
    await runCode(page, "// mail");
    await outTab(page, /Mail/).click();
    const frame = page.locator(".tk-mail iframe");
    await expect(frame).toHaveCount(1);
    const sandbox = await frame.getAttribute("sandbox");
    expect(sandbox).not.toBeNull();
    expect(sandbox).not.toContain("allow-scripts");
    expect(sandbox).not.toContain("allow-same-origin");
    expect(await frame.getAttribute("srcdoc")).toContain("default-src 'none'");
    await expect(page.frameLocator(".tk-mail iframe").locator("h1")).toHaveText("Welcome");
    await page.getByRole("button", { name: "Text" }).click();
    await expect(page.locator(".tk-mail iframe")).toHaveCount(0);
    await expect(page.locator(".tk-mailview pre")).toContainText("Welcome. Thanks");
  });

  test("hostile strings render as text and execute nothing", async ({ page }) => {
    await open(page);
    await runCode(page, "// xss");
    const out = page.locator(".tk-output");
    await expect(out).toContainText('<img src=x onerror="window.__xss=1">');
    await expect(out).toContainText("<script>window.__xss=1</script>");
    for (const t of [/Queries/, /Mail/, /Logs/, /Warnings/, /Output/]) {
      await outTab(page, t).click();
      await expect(out.locator(".tk-body")).toContainText("onerror");
    }
    await outTab(page, /Queries/).click();
    await expect(page.locator(".tk-sql")).toContainText("<img src=x");
    await outTab(page, /Output/).click();
    await expect(out.locator(".tk-error")).toContainText("onerror"); // error message and class
    // nothing became an element, and nothing ran
    await expect(page.locator('img[src="x"]')).toHaveCount(0);
    await expect(page.locator(".tk-output script")).toHaveCount(0);
    await page.waitForTimeout(300);
    expect(await page.evaluate(() => (window as any).__xss)).toBeUndefined();
    // the html node is sandboxed too
    const f = page.locator(".tk-html iframe");
    await expect(f).toHaveAttribute("sandbox", "");
  });

  test("errors list a clickable stack that jumps to the line in the editor", async ({ page }) => {
    await open(page);
    await runCode(page, "$a = 1;\n$b = 2;\nthrow new RuntimeException('x'); // error\n$c = 3;");
    const err = page.locator(".tk-error");
    await expect(err).toContainText("RuntimeException");
    await expect(err).toContainText("Something exploded");
    await expect(page.locator(".tk-stats .pill").first()).toHaveText("error");
    await expect(page.locator(".tk-frame-plain")).toHaveCount(1); // vendor frame is not clickable
    await err.locator(".tk-frame-link").click();
    expect(await page.evaluate(() => { const v = (window as any).__tkEditor.view; return v.state.doc.lineAt(v.state.selection.main.head).number; })).toBe(3);
  });

  test("magic comments show their value inline in the editor", async ({ page }) => {
    await open(page);
    await runCode(page, "1 + 1; //? magic\necho 'hi'; // dump\n'three'; //?");
    const inl = page.locator(".cm-tk-inline");
    await expect(inl).toHaveCount(3);
    await expect(inl.first()).toContainText("2");
    await expect(inl.nth(1)).toContainText("hi");
    await expect(inl.nth(2)).toContainText('"three"');
  });
});

test.describe("tinker tabs, snippets, history, settings", () => {
  test("tabs keep their code and survive a reload", async ({ page }) => {
    await open(page);
    await setCode(page, "echo 'first';");
    await page.getByRole("button", { name: "New tab" }).click();
    await expect(page.getByRole("tab")).toHaveCount(2);
    await setCode(page, "echo 'second';");
    await page.getByRole("tab", { name: /Scratch 1/ }).click();
    expect(await getCode(page)).toBe("echo 'first';");
    await page.getByRole("tab", { name: /Scratch 2/ }).click();
    await page.waitForTimeout(400);
    await page.reload();
    await page.locator(".cm-content").waitFor();
    await expect(page.getByRole("tab")).toHaveCount(2);
    await expect(page.getByRole("tab", { name: /Scratch 2/ })).toHaveAttribute("aria-selected", "true");
    expect(await getCode(page)).toBe("echo 'second';");
    await page.getByRole("button", { name: "Close Scratch 2" }).click();
    await expect(page.getByRole("tab")).toHaveCount(1);
    expect(await getCode(page)).toBe("echo 'first';");
  });

  test("snippets: save, load, rename, delete, import", async ({ page }) => {
    await open(page);
    await page.getByRole("button", { name: "Snippets" }).click();
    const list = page.locator("dialog [data-snippet]");
    await expect(list).toHaveCount(1);
    await expect(list.first()).toContainText("Count users");
    await page.getByRole("button", { name: "Load" }).click();
    expect(await getCode(page)).toBe("User::count()");
    await setCode(page, "echo 'mine';");
    await page.getByRole("button", { name: "Snippets" }).click();
    await page.getByRole("button", { name: "Save current code" }).click();
    await page.getByRole("textbox", { name: "Name" }).fill("Mine");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.locator(".toast")).toContainText("Snippet saved");
    await setCode(page, "other");
    await page.getByRole("button", { name: "Snippets" }).click();
    await expect(page.locator("dialog [data-snippet]")).toHaveCount(2);
    await page.locator('dialog [data-snippet="Mine"]').getByRole("button", { name: "Rename" }).click();
    await page.getByRole("textbox", { name: "Name" }).fill("Renamed");
    await page.getByRole("button", { name: "Rename", exact: true }).last().click();
    await expect(page.locator('dialog [data-snippet="Renamed"]')).toBeVisible();
    await page.locator('dialog [data-snippet="Renamed"]').getByRole("button", { name: "Load" }).click();
    expect(await getCode(page)).toBe("echo 'mine';");
    await page.getByRole("button", { name: "Snippets" }).click();
    await page.getByLabel("Import snippets file").setInputFiles({ name: "s.json", mimeType: "application/json", buffer: Buffer.from(JSON.stringify([{ name: "Imported", code: "phpinfo();" }])) });
    await expect(page.locator('dialog [data-snippet="Imported"]')).toBeVisible();
    await page.locator('dialog [data-snippet="Imported"]').getByRole("button", { name: "Delete Imported" }).click();
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    await expect(page.locator('dialog [data-snippet="Imported"]')).toHaveCount(0);
  });

  test("history lists runs and loads one back", async ({ page }) => {
    await open(page);
    await runCode(page, "echo 'from history';");
    await page.getByRole("button", { name: "History" }).click();
    const first = page.locator("dialog [data-history]").first();
    await expect(first).toContainText("echo 'from history';");
    await setCode(page, "x");
    await first.getByRole("button", { name: "Load", exact: true }).click();
    expect(await getCode(page)).toBe("echo 'from history';");
    await page.getByRole("button", { name: "History" }).click();
    await page.getByRole("button", { name: "Clear history" }).click();
    await page.getByRole("button", { name: "Clear", exact: true }).click();
    await expect(page.locator("dialog[open]")).toContainText("No runs yet");
  });

  test("settings change the editor theme, font and layout, and persist", async ({ page }) => {
    await open(page);
    await page.getByRole("button", { name: "Tinker settings" }).click();
    await page.getByLabel("Editor theme").selectOption("paper");
    await page.getByLabel("Font size").fill("19");
    await page.getByLabel("Layout").selectOption("horizontal");
    await page.getByLabel("Max depth").fill("3");
    await page.getByLabel("PHP driver override").fill("wordpress");
    await expect(page.locator(".tk-work")).toHaveAttribute("data-layout", "horizontal");
    await expect(page.locator(".cm-editor")).toHaveCSS("background-color", "rgb(255, 253, 247)");
    await expect(page.locator(".cm-editor")).toHaveCSS("font-size", "19px");
    // the choices reach the CLI
    await page.keyboard.press("Escape");
    await runCode(page, "echo 1;");
    // The pill can read "not running" before the run is issued; wait until the CLI call was recorded.
    await expect.poll(async () => (await rec(page)).runs.length).toBeGreaterThan(0);
    const r = await rec(page);
    const args: string[] = r.runs.at(-1).args;
    expect(args).toEqual(expect.arrayContaining(["--driver", "wordpress", "--max-depth", "3", "--stream"]));
    expect(r.runs.at(-1).stdin).toBe("echo 1;"); // code on stdin, never argv
    expect(args.join(" ")).not.toContain("echo 1");
    await page.reload();
    await page.locator(".cm-content").waitFor();
    await expect(page.locator(".tk-work")).toHaveAttribute("data-layout", "horizontal");
  });

  test("the editor follows the app theme in 'match the app' mode", async ({ page }) => {
    await open(page);
    const bg = () => page.locator(".cm-editor").evaluate((e) => getComputedStyle(e).backgroundColor);
    const dark = await bg();
    await page.evaluate(() => document.documentElement.setAttribute("data-theme", "light"));
    expect(await bg()).not.toBe(dark);
  });

  test("auto-run is available locally and disabled, with a reason, for remote connections", async ({ page }) => {
    await open(page);
    const auto = page.getByRole("switch", { name: "Auto-run as you type" });
    await expect(auto).toBeEnabled();
    await auto.click();
    await expect(auto).toHaveAttribute("aria-checked", "true");
    await setCode(page, "echo 'auto';");
    await expect(page.locator(".tk-output")).toContainText("Hello from Tinker"); // ran by itself after the debounce
    await page.getByLabel("Connection").selectOption("prod-ssh");
    await expect(auto).toBeDisabled();
    await expect(auto).toHaveAttribute("title", /remote/i);
    const before = (await rec(page)).runs.length;
    await setCode(page, "echo 'again';");
    await page.waitForTimeout(1500);
    expect((await rec(page)).runs.length).toBe(before); // a remote connection never auto-runs
    await page.getByRole("button", { name: "Run", exact: true }).click();
    await expect.poll(async () => (await rec(page)).runs.length).toBe(before + 1);
    expect((await rec(page)).runs.at(-1).args).toEqual(expect.arrayContaining(["--conn", "prod-ssh"]));
    const lang = page.getByLabel("Language");
    await expect(lang.locator("option[value=python]")).toBeEnabled();
    await expect(lang.locator("option[value=elixir]")).toBeDisabled();
    await lang.selectOption("sql");
    const writes = page.getByRole("switch", { name: "Allow SQL writes" });
    await writes.click();
    await page.getByLabel("Connection").selectOption("");
    await expect(writes).toHaveAttribute("aria-checked", "false"); // never carried to another target
  });
});

test.describe("tinker run control and keyboard", () => {
  test("cancel stops a long run", async ({ page }) => {
    await open(page);
    await setCode(page, "sleep(100); // slow");
    await page.getByRole("button", { name: "Run", exact: true }).click();
    const cancel = page.getByRole("button", { name: "Cancel" });
    await expect(cancel).toBeVisible();
    await cancel.click();
    await expect(page.locator(".tk-stats .pill").first()).toHaveText("cancelled");
    await expect(page.getByRole("button", { name: "Run", exact: true })).toBeVisible();
  });

  test("shortcuts: run, run selection, cancel, new/close/switch tab", async ({ page }) => {
    await open(page);
    await page.locator(".cm-content").click();
    await setCode(page, "echo 'one';\necho 'two';");
    await page.keyboard.press("ControlOrMeta+Enter");
    await expect(page.locator(".tk-output")).toContainText("Hello from Tinker");
    // run selection
    await page.evaluate(() => (window as any).__tkEditor.view.dispatch({ selection: { anchor: 12, head: 23 } }));
    await page.keyboard.press("ControlOrMeta+Shift+Enter");
    await expect.poll(async () => (await rec(page)).runs.at(-1).stdin).toBe("echo 'two';");
    // cancel with Escape
    await setCode(page, "// slow");
    await page.keyboard.press("ControlOrMeta+r");
    await expect(page.getByRole("button", { name: "Cancel" })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(page.locator(".tk-stats .pill").first()).toHaveText("cancelled");
    // tabs
    await page.keyboard.press("ControlOrMeta+t");
    await expect(page.getByRole("tab")).toHaveCount(2);
    await expect(page.getByRole("tab", { name: /Scratch 2/ })).toHaveAttribute("aria-selected", "true");
    await page.keyboard.press("ControlOrMeta+1");
    await expect(page.getByRole("tab", { name: /Scratch 1/ })).toHaveAttribute("aria-selected", "true");
    await expect(page.locator(".nav-item[aria-current=page]")).toContainText("Tinker"); // not hijacked by the sidebar's Cmd+1
    await page.keyboard.press("ControlOrMeta+2");
    await expect(page.getByRole("tab", { name: /Scratch 2/ })).toHaveAttribute("aria-selected", "true");
    await page.keyboard.press("ControlOrMeta+w");
    await expect(page.getByRole("tab")).toHaveCount(1);
  });

  test("the command palette drives Tinker", async ({ page }) => {
    await open(page);
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByLabel("Search commands").fill("Tinker: New tab");
    await page.locator(".pal-item", { hasText: "Tinker: New tab" }).click();
    await expect(page.getByRole("tab")).toHaveCount(2);
    await page.keyboard.press("ControlOrMeta+k");
    await page.getByLabel("Search commands").fill("Tinker: Run code");
    await expect(page.locator(".pal-item", { hasText: "Tinker: Run code" })).toBeVisible();
    await page.keyboard.press("Enter");
    await expect(page.locator(".tk-output")).toContainText("Hello from Tinker");
  });

  test("autocomplete offers keywords and CLI completions", async ({ page }) => {
    await open(page);
    await page.locator(".cm-content").click();
    await setCode(page, "");
    await page.keyboard.type("forea");
    await expect(page.locator(".cm-tooltip-autocomplete")).toContainText("foreach");
    await setCode(page, "");
    await page.keyboard.type("User::wh");
    await expect(page.locator(".cm-tooltip-autocomplete")).toContainText("where");
  });
});

test.describe("tinker AI assistant", () => {
  test.beforeEach(async ({ page }) => {
    await page.addInitScript(() => localStorage.setItem("paddock.tinker.settings", JSON.stringify({ aiProvider: "anthropic", aiModel: "test-model" })));
  });

  test("streams a reply with insert, replace and run actions", async ({ page }) => {
    await open(page);
    await expect(page.locator(".tk-ai")).toBeHidden();
    await setCode(page, "$x = 1;");
    await page.keyboard.press("ControlOrMeta+Shift+L");
    await expect(page.locator(".tk-ai")).toBeVisible();
    await page.getByLabel("Message the assistant").fill("count active users");
    await page.keyboard.press("Enter");
    const block = page.locator(".tk-codeblock");
    await expect(block).toContainText("User::where('active', true)->count()");
    await expect(page.locator(".tk-msg.user")).toContainText("count active users");
    await block.getByRole("button", { name: "Insert into editor" }).click();
    expect(await getCode(page)).toContain("User::where('active', true)->count()");
    await page.evaluate(() => (window as any).__tkEditor.view.dispatch({ selection: { anchor: 0, head: 7 } }));
    await page.getByRole("button", { name: "Replace selection" }).click();
    expect((await getCode(page)).startsWith("User::where('active', true)->count()")).toBe(true);
    await expect(page.getByRole("button", { name: "Replace selection" })).toBeVisible();
    await block.getByRole("button", { name: "Run", exact: true }).click();
    await expect.poll(async () => (await rec(page)).runs.at(-1)?.stdin).toBe("User::where('active', true)->count()");
    // the conversation belongs to the tab
    await page.keyboard.press("ControlOrMeta+t");
    await expect(page.locator(".tk-msg")).toHaveCount(0);
    await page.keyboard.press("ControlOrMeta+1");
    await expect(page.locator(".tk-msg.user")).toHaveCount(1);
  });

  test("context is opt-in and the exact request can be inspected", async ({ page }) => {
    await open(page);
    await setCode(page, "$secretVariable = 42;");
    await page.keyboard.press("ControlOrMeta+Shift+L");
    const ask = async (text: string) => {
      const n = await page.locator(".tk-msg.assistant").count();
      await page.getByLabel("Message the assistant").fill(text);
      await page.keyboard.press("Enter");
      await expect(page.locator(".tk-msg.assistant")).toHaveCount(n + 1);
      await expect(page.locator(".tk-sendrow").getByRole("button", { name: "Send" })).toBeVisible();
      await expect(page.locator(".tk-msg.assistant").last()).toContainText("counts active users");
    };
    await ask("hello");
    let r = await rec(page);
    expect(r.chats.at(-1).req.context.code).toBeUndefined();
    expect(r.chats.at(-1).req.context.output).toBeUndefined();
    await page.locator('input[data-ctx="code"]').check();
    await page.getByRole("button", { name: "What will be sent" }).click();
    await expect(page.locator("dialog .tk-preview")).toContainText("$secretVariable = 42;");
    await page.keyboard.press("Escape");
    await ask("again");
    r = await rec(page);
    expect(r.chats.at(-1).req.context.code).toBe("$secretVariable = 42;");
    // @file attach shows up in what is sent
    await page.getByLabel("Site").selectOption("beacon");
    await page.getByLabel("Message the assistant").fill("explain @app/Mod");
    await page.getByRole("option", { name: "app/Models/User.php" }).click();
    await expect(page.locator(".tk-chip")).toContainText("app/Models/User.php");
    await page.getByRole("button", { name: "What will be sent" }).click();
    await expect(page.locator("dialog .tk-preview")).toContainText('<file path=\\"app/Models/User.php\\">');
  });

  test("errors surface in the chat, and the key never lands in the page", async ({ page }) => {
    await open(page);
    await page.keyboard.press("ControlOrMeta+Shift+L");
    await page.getByLabel("Message the assistant").fill("please fail");
    await page.keyboard.press("Enter");
    await expect(page.locator(".tk-msg.err")).toContainText("no API key is set");
    await page.getByRole("button", { name: "AI settings" }).click();
    const KEY = "sk-ant-TOPSECRET-123456";
    await page.getByLabel("API key").fill(KEY);
    await page.getByRole("button", { name: "Save key" }).click();
    await expect(page.locator("dialog")).toContainText("A key is stored for this provider");
    await expect(page.getByLabel("API key")).toHaveValue("");
    expect(await page.evaluate(() => JSON.stringify(localStorage))).not.toContain("TOPSECRET");
    expect(await page.evaluate(() => document.documentElement.outerHTML)).not.toContain("TOPSECRET");
    expect(JSON.stringify(await rec(page)).includes("TOPSECRET")).toBe(false); // the mock only records the key's length
    await expect(page.locator("dialog")).toContainText("Privacy");
    await expect(page.locator('dialog input[data-set="inlineAi"]')).not.toBeChecked(); // off by default
    await page.getByRole("button", { name: "Remove key" }).click();
    await expect(page.locator("dialog")).toContainText("No key stored yet");
  });
});

test.describe("tinker in other languages", () => {
  const pick = async (page: import("@playwright/test").Page, lang: string) => {
    await page.goto("/#/tinker");
    await page.getByLabel("Language").selectOption(lang);
  };

  test("python completes through the CLI", async ({ page }) => {
    await pick(page, "python");
    await page.locator(".cm-content").click();
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.type("os.get");
    await expect(page.locator(".cm-tooltip-autocomplete")).toContainText("getcwd");
  });

  test("elixir is highlighted", async ({ page }) => {
    await pick(page, "elixir");
    await page.locator(".cm-content").click();
    await page.keyboard.press("ControlOrMeta+a");
    await page.keyboard.type("defmodule A do # c");
    await expect(page.locator(".cm-line span").filter({ hasText: /^defmodule$/ })).toBeVisible();
    await expect(page.locator(".cm-line span").filter({ hasText: "# c" })).toHaveCSS("font-style", "italic");
  });

  test("a snippet brings its language back", async ({ page }) => {
    await pick(page, "python");
    await page.getByRole("button", { name: "Snippets" }).click();
    await page.getByRole("button", { name: "Save current code" }).click();
    await page.getByLabel("Name").fill("Py");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect(page.getByText("Snippet saved")).toBeVisible();
    await page.getByLabel("Language").selectOption("ruby");
    await page.getByRole("button", { name: "Snippets" }).click();
    await page.locator('dialog [data-snippet="Py"]').getByRole("button", { name: "Load" }).click();
    await expect(page.getByLabel("Language")).toHaveValue("python");
  });
});
