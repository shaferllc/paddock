// Paddock Tinker runner for JavaScript/TypeScript on node, bun and deno.
// Piped on stdin; request in PADDOCK_TINKER_REQ. Speaks docs/tinker-protocol.md.
import process from "node:process";
import * as nodeModule from "node:module";
import { Buffer } from "node:buffer";
import path from "node:path";
import util from "node:util";

const REQ = JSON.parse(Buffer.from(process.env.PADDOCK_TINKER_REQ, "base64").toString());
delete process.env.PADDOCK_TINKER_REQ;
const OPT = REQ.options ?? {};
const rawWrite = process.stdout.write.bind(process.stdout);
const START = Date.now();
const emit = (t, f) => rawWrite(JSON.stringify(REQ.nonce ? { t, ...f, n: REQ.nonce } : { t, ...f }) + "\n");

const runtime = globalThis.Deno ? `Deno ${Deno.version.deno}` : globalThis.Bun ? `Bun ${Bun.version}` : `Node ${process.versions.node}`;
const TS = REQ.language === "typescript";
// Deno has no strip/transform API: user TypeScript is imported as a data: module instead.
const DENO_TS = !!globalThis.Deno && TS;

let budget = OPT.max_nodes ?? 20000;
function node(v, d = 0, seen = new Set()) {
  budget--;
  const maxStr = OPT.max_string ?? 20000, maxItems = OPT.max_items ?? 200;
  if (v === null || v === undefined) return { k: "null" };
  switch (typeof v) {
    case "boolean": return { k: "bool", v };
    case "number":
      if (!Number.isFinite(v)) return { k: "float", v: null, repr: String(v) };
      return { k: Number.isSafeInteger(v) ? "int" : "float", v };
    case "bigint": return Number.isSafeInteger(Number(v)) ? { k: "int", v: Number(v) } : { k: "int", v: 0, s: String(v) };
    case "string": return { k: "string", v: v.slice(0, maxStr), len: v.length, truncated: v.length > maxStr };
    case "symbol": return { k: "string", v: String(v), len: String(v).length, class: "Symbol" };
    case "function":
      if (!Object.keys(v).length) return { k: "closure", file: v.name || "", line: 0 };
  }
  const cls = v.constructor?.name ?? "Object";
  if (v instanceof Date) return { k: "datetime", class: cls, iso: Number.isNaN(+v) ? "Invalid Date" : v.toISOString(), human: String(v) };
  if (v instanceof RegExp || v instanceof URL) return { k: "string", v: String(v), len: String(v).length, class: cls };
  if (ArrayBuffer.isView(v)) {
    const s = Buffer.from(v.buffer, v.byteOffset, Math.min(v.byteLength, maxStr)).toString("base64");
    return { k: "string", v: s, len: v.byteLength, truncated: v.byteLength > maxStr, binary: true, encoding: "base64", class: cls };
  }
  if (seen.has(v)) return { k: "recursion", ref: "#" + [...seen].indexOf(v) };
  if (d >= (OPT.max_depth ?? 6) || budget <= 0) return { k: "depth", class: cls };
  seen = new Set(seen).add(v);
  const kid = (x) => node(x, d + 1, seen);
  if (Array.isArray(v) || v instanceof Set) {
    const a = Array.from(v);
    return { k: "array", len: a.length, list: true, items: a.slice(0, maxItems).map((x, i) => ({ key: i, value: kid(x) })), truncated: a.length > maxItems };
  }
  const entries = v instanceof Map
    ? [...v].map(([k, x]) => [typeof k === "string" || typeof k === "number" ? k : util.inspect(k), x])
    : Object.keys(v).map((k) => { try { return [k, v[k]]; } catch (e) { return [k, `[getter threw: ${e.message}]`]; } });
  if (v instanceof Map || cls === "Object") {
    return { k: "array", len: entries.length, list: false, items: entries.slice(0, maxItems).map(([key, x]) => ({ key, value: kid(x) })), truncated: entries.length > maxItems };
  }
  if (v instanceof Error) entries.unshift(["name", v.name], ["message", v.message]);
  if (!entries.length) { const s = util.inspect(v, { depth: 1 }); return { k: "string", v: s.slice(0, maxStr), len: s.length, class: cls }; }
  return { k: "object", class: cls, id: "", props: entries.slice(0, maxItems).map(([name, x]) => ({ name: String(name), vis: "public", value: kid(x) })), truncated: entries.length > maxItems };
}

// Line of the first user-code frame in a stack. OFFSET is measured, not assumed.
let OFFSET = 0;
const USER = DENO_TS ? /data:application\/typescript[^\s)]*:(\d+):\d+/ : /\btinker:(\d+):\d+/;
const stackLine = (stack) => {
  const m = USER.exec(stack ?? "");
  return m ? Math.max(1, Number(m[1]) - OFFSET) : 0;
};

for (const [name, level] of [["log", null], ["info", null], ["debug", null], ["table", null], ["warn", "warning"], ["error", "error"]]) {
  console[name] = (...a) => {
    const text = util.format(...a);
    if (level) emit("log", { level, message: text });
    else emit("stdout", { line: stackLine(new Error().stack) || null, text: text + "\n" });
  };
}
globalThis.dump = (...a) => { for (const x of a) emit("dump", { line: stackLine(new Error().stack) || null, value: node(x) }); return a[0]; };

const require_ = nodeModule.createRequire(path.join(REQ.cwd, "paddock-tinker.js"));
const AsyncFunction = (async () => {}).constructor;

/** Compile `body` as an async function; throws SyntaxError. */
async function compile(body) {
  if (DENO_TS) {
    const src = `export default async function (require: any) {\n${body}\n}`;
    return (await import("data:application/typescript;base64," + Buffer.from(src).toString("base64"))).default;
  }
  return new AsyncFunction("require", body + "\n//# sourceURL=tinker");
}

// `import x from "y"` is not legal inside a function: turn it into a dynamic import.
function rewriteImports(code) {
  return code.replace(/^[ \t]*import\s+(?:([\w$*{}\s,]+?)\s+from\s+)?(["'])([^"'\n]+)\2[ \t]*;?/gm, (all, what, _q, from) => {
    const spec = JSON.stringify(from.startsWith(".") ? path.resolve(REQ.cwd, from) : from);
    const pad = "\n".repeat((all.match(/\n/g) ?? []).length);
    if (!what) return `await import(${spec});${pad}`;
    const rest = what.trim();
    if (/^type\s/.test(rest)) return pad;
    const out = [];
    const ns = /\*\s*as\s+([\w$]+)/.exec(rest);
    if (ns) out.push(`const ${ns[1]} = await import(${spec});`);
    const named = /\{([^}]*)\}/.exec(rest);
    if (named) out.push(`const {${named[1].replace(/\s+as\s+/g, ": ")}} = await import(${spec});`);
    const def = /^([\w$]+)/.exec(rest);
    if (def) out.push(`const ${def[1]} = (await import(${spec})).default;`);
    return out.join(" ") + pad;
  });
}

/** Split off the last expression so its value can be returned. */
async function plan(code) {
  const whole = await compile(code); // surfaces real syntax errors first
  const cuts = [0];
  for (let i = 0; i < code.length; i++) if (code[i] === "\n" || code[i] === ";") cuts.push(i + 1);
  for (let i = cuts.length - 1, tries = 0; i >= 0 && tries < 200; i--, tries++) {
    const head = code.slice(0, cuts[i]);
    const tail = code.slice(cuts[i]).replace(/(?:\s|;|\/\/[^\n"'`]*)+$/, "");
    if (!tail.trim() || /^\s*(?:\/\/|function\b|class\b|async\s+function\b)/.test(tail)) continue;
    try {
      await compile(head); // `if (x)\n y` must not become `if (x); return y`
      const pad = tail.match(/^\s*/)[0];
      const fn = await compile(`${head}${pad};return { __paddock: (${tail.slice(pad.length)}\n) }`);
      return { fn, line: (head + pad).split("\n").length, expr: tail.trim() };
    } catch {}
  }
  return { fn: whole, line: 0, expr: "" };
}

// Query events come from the database *drivers* (pg, mysql2, better-sqlite3), so
// Knex, Sequelize, Drizzle and TypeORM are covered without a hook each. Prisma
// (own engine) and postgres.js (constructor option only) cannot be hooked here.
// Only a trusted project is ever required.
let queries = 0;
const plainBind = (b) => b === null || b === undefined ? null : ["string", "number", "boolean"].includes(typeof b) ? b
  : ArrayBuffer.isView(b) ? `<${b.byteLength} bytes>` : b instanceof Date ? b.toISOString() : util.inspect(b);
function tracer(sql, binds, connection) {
  const line = stackLine(new Error().stack) || null, t0 = performance.now();
  let done = false;
  return () => {
    if (done) return;
    done = true;
    queries++;
    const list = Array.isArray(binds) ? binds : binds === undefined ? [] : [binds];
    emit("query", { sql: String(sql), bindings: list.map(plainBind), ms: Math.round((performance.now() - t0) * 100) / 100, connection, line });
  };
}
function wrapQuery(proto, method, connection) {
  const real = proto?.[method];
  if (typeof real !== "function") return;
  proto[method] = function (...args) {
    const [q, values] = args;
    const sql = typeof q === "string" ? q : q?.text ?? q?.sql;
    if (typeof sql !== "string") return real.apply(this, args);
    while (args.length && args[args.length - 1] === undefined) args.pop();
    const done = tracer(sql, typeof values === "function" ? q?.values : values ?? q?.values, connection);
    const cb = args.findLastIndex((a) => typeof a === "function");
    if (cb > 0) {
      const f = args[cb];
      args[cb] = function (...a) { done(); return f.apply(this, a); };
    }
    const out = real.apply(this, args);
    if (cb > 0) return out;
    // mysql2's Query is an emitter whose `then` throws, so look for `once` first.
    if (typeof out?.once === "function") { out.once("end", done); out.once("error", done); return out; }
    if (typeof out?.then === "function") return out.then((v) => { done(); return v; }, (e) => { done(); throw e; });
    done();
    return out;
  };
}
function projectModule(name) {
  try { return require_(name); } catch { return null; }
}
function watchProject() {
  Error.stackTraceLimit = 40;
  const winston = projectModule("winston");
  if (winston) {
    const proto = Object.getPrototypeOf(winston.createLogger({ silent: true }).constructor.prototype);
    const real = proto.write;
    if (typeof real === "function") proto.write = function (info, ...rest) {
      if (info?.level && !this.silent && this.isLevelEnabled?.(info.level)) emit("log", { level: String(info.level), message: String(info.message) });
      return real.call(this, info, ...rest);
    };
  }
  if (OPT.trace_queries === false) return;
  wrapQuery(projectModule("pg")?.Client?.prototype, "query", "pg");
  const mysql = projectModule("mysql2")?.Connection?.prototype;
  wrapQuery(mysql, "query", "mysql2");
  wrapQuery(mysql, "execute", "mysql2");
  const Sqlite = projectModule("better-sqlite3");
  if (Sqlite?.prototype?.prepare) {
    const prepare = Sqlite.prototype.prepare;
    Sqlite.prototype.prepare = function (sql) {
      const st = prepare.call(this, sql);
      for (const m of ["run", "get", "all", "iterate"]) {
        const real = st[m];
        st[m] = function (...a) {
          const done = tracer(sql, a.length === 1 && Array.isArray(a[0]) ? a[0] : a, "sqlite");
          try { return real.apply(this, a); } finally { done(); }
        };
      }
      return st;
    };
  }
}

let ok = true, ended = false, syntaxLine = 0;
function fail(e) {
  ok = false;
  const frames = String(e?.stack ?? "").split("\n").map((l) => /^\s*at (?:(.*?) \()?(.*?):(\d+):\d+\)?$/.exec(l)).filter(Boolean)
    .map((m) => ({ file: m[2] === "tinker" || m[2].startsWith("data:") ? "tinker" : m[2], line: Number(m[3]), call: m[1] ?? "" }))
    .map((f) => (f.file === "tinker" ? { ...f, line: f.line - OFFSET } : f)).slice(0, 30);
  const line = stackLine(e?.stack) || (e?.name === "SyntaxError" ? syntaxLine : 0);
  emit("error", { class: e?.name ?? typeof e, message: String(e?.message ?? e), file: line ? "tinker" : "", line, trace: frames });
}
function end() {
  if (ended) return;
  ended = true;
  emit("end", { ms: Date.now() - START, memory_peak: process.memoryUsage?.().rss ?? 0, queries, ok });
}
process.on("uncaughtException", (e) => { fail(e); end(); process.exit(0); });
process.on("unhandledRejection", (e) => { fail(e); end(); process.exit(0); });
process.on("exit", end);

process.chdir(REQ.cwd);
emit("start", { driver: "plain", language: REQ.language, runtime, cwd: REQ.cwd });
try {
  if (OPT.read_only) throw Object.assign(new Error("Read-only runs are not supported for JavaScript/TypeScript."), { name: "ReadOnly", stack: "" });
  if (DENO_TS) OFFSET = 1;
  else {
    try { await (await compile("throw new Error()"))(); } catch (e) { const m = /tinker:(\d+)/.exec(e.stack); OFFSET = m ? Number(m[1]) - 1 : 0; }
  }
  let code = REQ.code;
  if (TS && !DENO_TS) {
    if (globalThis.Bun) code = new Bun.Transpiler({ loader: "ts", trimUnusedImports: false, deadCodeElimination: false }).transformSync(code);
    else if (nodeModule.stripTypeScriptTypes) code = nodeModule.stripTypeScriptTypes(code);
    else throw new Error("This Node cannot run TypeScript (needs 22.13 or newer). Pin a newer Node, or use bun or deno.");
  }
  code = rewriteImports(code);
  if (REQ.project) { try { watchProject(); } catch (e) { emit("warning", { severity: "Paddock", message: `query and log capture unavailable: ${e.message}`, file: "", line: 0 }); } }
  let p;
  try { p = await plan(code); } catch (e) {
    try { const vm = await import("node:vm"); new vm.Script(`(async()=>{${code}\n})`, { filename: "tinker" }); } catch (se) { syntaxLine = Number(/tinker:(\d+)/.exec(se.stack)?.[1] ?? 0); }
    throw e;
  }
  const out = await p.fn(require_);
  // A trailing call that returned nothing (console.log(...)) is not worth a result.
  if (p.line && !(out?.__paddock === undefined && /\)$/.test(p.expr))) emit("result", { line: p.line, value: node(out?.__paddock), expr: p.expr.slice(0, 200) });
} catch (e) {
  fail(e);
}
// Give pending output a turn, then leave even if the app holds sockets open.
setTimeout(() => { end(); process.exit(0); }, 10);
