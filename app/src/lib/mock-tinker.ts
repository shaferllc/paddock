/* Dev/test-only fake of the `paddock tinker …` CLI (see docs/tinker-protocol.md).
 * Loaded lazily from mock.ts, so it is tree-shaken from release builds.
 * The scenario is chosen by words in the code, so tests can ask for exactly the stream they need. */
import type { Row } from "./api";

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const rec: { runs: { args: string[]; stdin?: string }[]; chats: any[]; keys: Record<string, boolean> } = { runs: [], chats: [], keys: { anthropic: false, openai: false, mistral: false, custom: false } };
(window as any).__tinker = rec;

type Opts = { stdin?: string; signal?: AbortSignal };
const s = (v: string, x: Row = {}) => ({ k: "string", v, len: v.length, truncated: false, binary: false, ...x });
const i = (v: number) => ({ k: "int", v });
const user = (id: number, name: string, extra: Row = {}) => ({
  k: "model", class: "App\\Models\\User", table: "users", exists: true, dirty: [],
  attributes: { id: i(id), name: s(name), email: s(`${name.toLowerCase()}@example.test`), is_admin: { k: "bool", v: id === 1 }, created_at: { k: "datetime", class: "Carbon\\Carbon", iso: "2026-11-30T09:00:00+00:00", human: "3 days ago" } }, ...extra,
});
const arr = (obj: Row) => ({ k: "array", list: false, len: Object.keys(obj).length, truncated: false, items: Object.entries(obj).map(([key, value]) => ({ key, value })) });

const EVIL = `<img src=x onerror="window.__xss=1"><script>window.__xss=1</script>`;

function scenario(code: string): Row[] {
  const c = code.toLowerCase();
  const start: Row = { t: "start", driver: c.includes("plain") ? "plain" : "laravel", php: "8.4.2", sapi: "cli", cwd: "/Users/tom/Projects/beacon", framework_version: "12.4.0" };
  const end = (o: Row = {}): Row => ({ t: "end", ms: 128, memory_peak: 24 * 1024 * 1024, queries: 0, ok: true, ...o });
  if (c.includes("xss")) {
    return [start,
      { t: "stdout", line: 1, text: EVIL },
      { t: "result", line: 2, expr: EVIL, value: s(EVIL) },
      { t: "result", line: 3, value: arr({ [EVIL]: s(EVIL) }) },
      { t: "dump", line: 4, value: { k: "object", class: EVIL, props: [{ name: EVIL, vis: "public", value: s(EVIL) }] } },
      { t: "query", sql: `select '${EVIL}' from users where x = ?`, bindings: [EVIL], ms: 1.2, connection: "mysql", line: 2 },
      { t: "mail", subject: EVIL, from: EVIL, to: [EVIL], html: `<p>hello</p>${EVIL}`, text: EVIL },
      { t: "log", level: "info", message: EVIL },
      { t: "warning", severity: "Warning", message: EVIL, file: EVIL, line: 3 },
      { t: "result", line: 5, value: { k: "html", v: `<p>ok</p>${EVIL}` } },
      { t: "error", class: EVIL, message: EVIL, file: "scratch.php", line: 4, trace: [{ file: "scratch.php", line: 4, call: EVIL }] },
      end({ ok: false, queries: 1 })];
  }
  if (c.includes("error")) {
    return [start, { t: "stdout", line: 1, text: "about to fail\n" },
      { t: "error", class: "RuntimeException", message: "Something exploded", file: "scratch.php", line: 3, trace: [{ file: "scratch.php", line: 3, call: "explode()" }, { file: "/app/vendor/laravel/framework/src/Foo.php", line: 88, call: "Illuminate\\Foo->run()" }] },
      end({ ok: false })];
  }
  if (c.includes("table")) {
    return [start,
      { t: "result", line: 1, expr: "User::all()", value: { k: "collection", class: "Illuminate\\Database\\Eloquent\\Collection", len: 4, items: [user(1, "Ada"), user(3, "Cyrus"), user(2, "Bea"), user(4, "Dara")], truncated: false } },
      { t: "result", line: 2, expr: "records", value: { k: "array", list: true, len: 3, truncated: false, items: [{ key: 0, value: arr({ sku: s("A-1"), qty: i(5) }) }, { key: 1, value: arr({ sku: s("B-2"), qty: i(12) }) }, { key: 2, value: arr({ sku: s("C-3"), qty: i(1) }) }] } },
      end({ queries: 1 })];
  }
  if (c.includes("model")) {
    return [start, { t: "result", line: 1, expr: "User::first()", value: user(1, "Ada", { dirty: ["name"], relations: { posts: { k: "collection", len: 2, items: [{ k: "model", class: "App\\Models\\Post", table: "posts", exists: true, dirty: [], attributes: { id: i(10), title: s("Hello") } }, { k: "model", class: "App\\Models\\Post", table: "posts", exists: true, dirty: [], attributes: { id: i(11), title: s("World") } }] } } }) },
      { t: "result", line: 2, expr: "new User", value: { ...user(0, "New"), exists: false } },
      end()];
  }
  if (c.includes("magic")) {
    return [start, { t: "result", line: 1, expr: "1 + 1", value: i(2) }, { t: "stdout", line: 2, text: "hi" }, { t: "result", line: 3, value: s("three") }, end()];
  }
  // Default: every event type once.
  const q = (sql: string, b: unknown[], ms: number, line: number): Row => ({ t: "query", sql, bindings: b, ms, connection: "mysql", line });
  return [start,
    { t: "stdout", line: 1, text: "Hello from Tinker\n" },
    { t: "result", line: 2, expr: "6 * 7", value: i(42) },
    { t: "dump", line: 3, value: arr({ name: s("Paddock"), tags: { k: "array", list: true, len: 2, truncated: false, items: [{ key: 0, value: s("php") }, { key: 1, value: s("tinker") }] }, active: { k: "bool", v: true }, ratio: { k: "float", v: 0.75 }, nothing: { k: "null" } }) },
    q("select * from `users` where `id` = ?", [1], 0.8, 4),
    q("select * from `posts` where `user_id` = ?", [1], 1.1, 5), q("select * from `posts` where `user_id` = ?", [2], 1.3, 5), q("select * from `posts` where `user_id` = ?", [3], 1.2, 5),
    q("select count(*) from `orders` where `total` > ?", [100], 180.5, 6),
    { t: "mail", subject: "Welcome aboard", from: "hello@app.test", to: ["ada@example.test"], html: "<h1 style=\"color:#06c\">Welcome</h1><p>Thanks for signing up.</p>", text: "Welcome. Thanks for signing up.", line: 7 },
    { t: "log", level: "info", message: "User 1 logged in", context: { ip: "127.0.0.1" } },
    { t: "warning", severity: "Warning", message: "Undefined variable $foo", file: "scratch.php", line: 8 },
    { t: "result", line: 9, expr: "now()", value: { k: "datetime", class: "Carbon\\Carbon", iso: "2026-12-03T10:00:00+00:00", human: "2 hours ago" } },
    { t: "result", line: 10, value: { k: "enum", class: "App\\Enums\\Status", case: "Active", value: "active" } },
    { t: "result", line: 11, value: { k: "closure", file: "scratch.php", line: 11 } },
    { t: "result", line: 12, value: { k: "string", v: "line one\nline two", len: 17, truncated: false, binary: false } },
    end({ queries: 5, ms: 321 })];
}

const hist = [{ id: 1, ts: "2026-12-02T09:00:00Z", site: "beacon", code: "User::count()", ok: true, ms: 12 }, { id: 2, ts: "2026-12-02T09:05:00Z", site: "beacon", code: "throw new Exception('x');", ok: false, ms: 3 }];
let snips: { name: string; code: string; tags: string[]; site: string | null; language?: string }[] = [{ name: "Count users", code: "User::count()", tags: ["users"], site: null }];

export async function tinkerStream(args: string[], on: (e: Row) => void, opts: Opts): Promise<number> {
  const [, sub, a3, a4] = args;
  const aborted = () => !!opts.signal?.aborted;
  if (sub === "run") {
    rec.runs.push({ args, stdin: opts.stdin });
    const code = opts.stdin ?? "";
    hist.push({ id: hist.length + 1, ts: new Date().toISOString(), site: args[2]?.startsWith("--") ? null : (args[2] as any), code, ok: !/error|xss/i.test(code), ms: 5 });
    if (/slow/i.test(code)) {
      on({ t: "start", driver: "laravel", php: "8.4.2" });
      for (let n = 0; n < 100 && !aborted(); n++) await sleep(100);
      return aborted() ? 143 : 0;
    }
    const lang = args.includes("--lang") ? args[args.indexOf("--lang") + 1] : "php";
    const events = lang === "php" ? scenario(code) : scenario(code).map((e) => (e.t === "start" ? { t: "start", driver: "plain", language: lang, runtime: `${lang} (mock)` } : e));
    for (const e of events) {
      if (aborted()) return 143;
      await sleep(8);
      on(e);
    }
    return 0;
  }
  if (sub === "complete") {
    // The real CLI reads the code from stdin (never argv).
    const code = opts.stdin ?? "";
    const cur = Number(args[args.indexOf("--cursor") + 1] ?? code.length);
    const before = code.slice(0, cur);
    const lang = args.includes("--lang") ? args[args.indexOf("--lang") + 1] : "php";
    const items = lang === "python" ? [{ label: "getcwd", kind: "method", detail: "()" }]
      : /User::\w*$/.test(before)
      ? [{ label: "where", kind: "method", detail: "Builder::where", insert: "where(" }, { label: "find", kind: "method", detail: "Model::find" }, { label: "count", kind: "method" }]
      : [{ label: "UserFactory", kind: "class", detail: "Database\\Factories" }];
    on({ items });
    return 0;
  }
  if (sub === "snippet") {
    if (a3 === "save") { const name = args[3]; snips = [...snips.filter((x) => x.name !== name), { name, code: opts.stdin ?? "", language: args.includes("--lang") ? args[args.indexOf("--lang") + 1] : undefined, tags: [], site: null }]; return 0; }
    if (a3 === "import") {
      try { for (const x of JSON.parse(opts.stdin ?? "[]")) snips = [...snips.filter((y) => y.name !== x.name), { name: x.name, code: x.code, language: x.language, tags: x.tags ?? [], site: x.site ?? null }]; return 0; } catch { return 1; }
    }
    return 0;
  }
  if (sub === "ai") {
    if (a3 === "key") {
      const p = args[4];
      if (a4 === "set") { rec.keys[p] = (opts.stdin ?? "").trim().length > 0; rec.chats.push({ keyLen: (opts.stdin ?? "").trim().length, provider: p }); }
      return 0;
    }
    if (a3 === "chat") {
      const req = JSON.parse(opts.stdin ?? "{}");
      const dry = args.includes("--dry-run");
      if (dry) { on({ t: "request", provider: args[args.indexOf("--provider") + 1], url: "https://example.invalid/v1/messages", body: { system: `You are the assistant…${req.context?.code ? "\n<current_code>\n" + req.context.code + "\n</current_code>" : ""}${req.context?.output ? "\n<last_output>\n" + req.context.output + "\n</last_output>" : ""}${(req.context?.files ?? []).map((f: Row) => `\n<file path="${f.path}">`).join("")}`, messages: req.messages } }); return 0; }
      rec.chats.push({ args, req });
      const last = String(req.messages?.at(-1)?.content ?? "");
      if (/fail/i.test(last)) { on({ t: "error", message: "no API key is set for anthropic. Add one in the AI settings." }); return 0; }
      const text = `Sure. Try this:\n\n\`\`\`php\nUser::where('active', true)->count()\n\`\`\`\n\nIt counts active users.${req.context?.code ? " (I can see your code.)" : ""}`;
      for (const ch of text.match(/[\s\S]{1,14}/g)!) { if (aborted()) return 143; await sleep(12); on({ t: "delta", text: ch }); }
      on({ t: "done" });
      return 0;
    }
  }
  return 0;
}

export async function tinkerRun(args: string[]): Promise<string> {
  await sleep(10);
  const [, sub, a3, a4] = args;
  if (sub === "history") { if (a3 === "clear") { hist.length = 0; return ""; } return JSON.stringify([...hist].reverse()); }
  if (sub === "snippet") {
    if (a3 === "list") return JSON.stringify(snips);
    if (a3 === "delete") { snips = snips.filter((x) => x.name !== a4); return ""; }
    if (a3 === "export") return JSON.stringify(snips, null, 2);
    return "";
  }
  if (sub === "languages") {
    const all: [string, string, string][] = [["php", "PHP", "PHP_VERSION"], ["python", "Python", "import sys\nsys.version"], ["javascript", "JavaScript", "process.version"], ["ruby", "Ruby", "RUBY_VERSION"], ["sql", "SQL", "select 1 as one;"], ["csharp", "C#", "1 + 1"], ["elixir", "Elixir", "1 + 1"]];
    const site = a3?.startsWith("--") ? "" : a3;
    return JSON.stringify({ detected: "php", trusted: site === "beacon", languages: all.map(([id, label, starter]) => ({ id, label, starter, available: id !== "elixir" })) });
  }
  if (sub === "conn") return JSON.stringify([{ id: "prod-ssh", label: "Production (SSH)", kind: "ssh" }, { id: "sail", label: "Sail", kind: "sail" }]);
  if (sub === "complete") {
    const code = args[args.indexOf("--code") + 1] ?? "";
    const cur = Number(args[args.indexOf("--cursor") + 1] ?? code.length);
    const before = code.slice(0, cur);
    const items = /User::\w*$/.test(before)
      ? [{ label: "where", kind: "method", detail: "Builder::where", insert: "where(" }, { label: "find", kind: "method", detail: "Model::find" }, { label: "count", kind: "method" }]
      : [{ label: "UserFactory", kind: "class", detail: "Database\\Factories" }];
    return JSON.stringify({ items });
  }
  if (sub === "ai") {
    if (a3 === "key" && a4 === "status") return JSON.stringify(rec.keys);
    if (a3 === "key" && a4 === "clear") { rec.keys[args[4]] = false; return JSON.stringify({ ok: true }); }
    if (a3 === "files") { const q = (args[args.indexOf("--query") + 1] ?? "").toLowerCase(); return JSON.stringify(["app/Models/User.php", "routes/web.php", "config/app.php"].filter((f) => f.toLowerCase().includes(q))); }
    if (a3 === "file") { const p = args[args.indexOf("--path") + 1]; return JSON.stringify({ path: p, size: 20, truncated: false, content: `<?php // ${p}\nclass Example {}\n` }); }
  }
  return "";
}
