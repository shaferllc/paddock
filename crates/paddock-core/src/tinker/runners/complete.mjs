// Tinker completion for JavaScript/TypeScript. REQ.code is the text before the
// cursor. It is scanned, never evaluated; members are read from property
// descriptors, so no getter of an inspected object runs. Only `node:` builtins
// are imported unless the project is trusted.
import process from "node:process";
import * as nodeModule from "node:module";
import { Buffer } from "node:buffer";
import path from "node:path";
import { pathToFileURL } from "node:url";

const REQ = JSON.parse(Buffer.from(process.env.PADDOCK_TINKER_REQ, "base64").toString());
delete process.env.PADDOCK_TINKER_REQ;
const rawWrite = process.stdout.write.bind(process.stdout);
const emit = (t, f) => rawWrite(JSON.stringify(REQ.nonce ? { t, ...f, n: REQ.nonce } : { t, ...f }) + "\n");
for (const k of ["log", "info", "debug", "warn", "error"]) console[k] = () => {}; // imports may print
process.on("uncaughtException", () => {});
process.on("unhandledRejection", () => {});

const require_ = nodeModule.createRequire(path.join(REQ.cwd, "paddock-tinker.js"));

async function load(spec) {
  try {
    if (nodeModule.builtinModules.includes(spec.replace(/^node:/, "")) || spec.startsWith("node:")) return await import(spec);
    if (!REQ.project) return null;
    const file = spec.startsWith(".") || spec.startsWith("/") ? path.resolve(REQ.cwd, spec) : spec;
    return await import(pathToFileURL(require_.resolve(file)).href);
  } catch {
    return null;
  }
}

const NAME = "[A-Za-z_$][\\w$]*";
const LITERAL = `"(?:\\\\.|[^"\\\\])*"|'(?:\\\\.|[^'\\\\])*'|\`[^\`]*\`|\\[[^\\[\\]]*\\]`;

function find(obj, name) {
  for (let o = obj, i = 0; o != null && i < 20; o = Object.getPrototypeOf(o), i++) {
    const d = Object.getOwnPropertyDescriptor(o, name);
    if (d) return d;
  }
  return null;
}
const has = (env, name) => (env.has(name) ? env.get(name) : name === "globalThis" ? globalThis : find(globalThis, name) ? globalThis[name] : undefined);

/** The object whose members `expr` would have, or undefined. Runs nothing of the user's. */
function infer(expr, env) {
  let m;
  expr = expr.trim().replace(/;$/, "").replace(/^await\s+/, "");
  if (/^["'`]/.test(expr)) return String.prototype;
  if (expr.startsWith("[")) return Array.prototype;
  if (/^-?\d/.test(expr)) return Number.prototype;
  if (expr.startsWith("{")) return Object.fromEntries([...expr.matchAll(/[{,]\s*([A-Za-z_$][\w$]*)\s*(?=[:,}(])/g)].map((x) => [x[1], null]));
  if ((m = new RegExp(`^new\\s+(${NAME}(?:\\.${NAME})*)\\s*(?:\\([^()]*\\))?((?:\\??\\.${NAME})*)$`).exec(expr))) {
    const cls = infer(m[1], env);
    return walk(typeof cls === "function" ? cls.prototype : undefined, m[2]);
  }
  if (!(m = new RegExp(`^(${NAME}|${LITERAL})((?:\\??\\.${NAME})*)$`).exec(expr))) return undefined;
  const root = new RegExp(`^${NAME}$`).test(m[1]) ? has(env, m[1]) : infer(m[1], env);
  return walk(root, m[2]);
}
function walk(obj, rest) {
  for (const name of rest.split(/\??\./).filter(Boolean)) {
    if (obj == null) return undefined;
    const d = find(Object(obj), name);
    obj = d && "value" in d ? d.value : undefined;
  }
  return obj ?? undefined;
}

async function bindings(code) {
  const env = new Map();
  const take = (what, mod) => {
    if (!mod) return;
    const dflt = find(mod, "default")?.value ?? mod;
    let m;
    if ((m = /\*\s*as\s+([\w$]+)/.exec(what))) env.set(m[1], mod);
    if ((m = /\{([^}]*)\}/.exec(what)))
      for (const part of m[1].split(",")) {
        const [from, as] = part.trim().split(/\s+as\s+|\s*:\s*/);
        if (from) env.set(as || from, find(mod, from)?.value ?? find(Object(dflt), from)?.value);
      }
    if ((m = /^([\w$]+)/.exec(what.trim()))) env.set(m[1], dflt);
  };
  const statement = new RegExp(
    `^[ \\t]*(?:import\\s+([\\w$*{}\\s,]+?)\\s+from\\s+["']([^"'\\n]+)["']` +
      `|(?:export\\s+)?(?:const|let|var)\\s+(\\{[^}]*\\}|${NAME})\\s*(?::[^=\\n]+)?=\\s*(?:(?:await\\s+)?(?:require|import)\\s*\\(\\s*["']([^"'\\n]+)["']\\s*\\)\\s*;?[ \\t]*$|([^\\n]+))` +
      `|(?:async\\s+)?(?:function\\*?|class)\\s+(${NAME}))`,
    "gm",
  );
  for (const m of code.matchAll(statement)) {
    if (m[1]) { if (!/^type\s/.test(m[1])) take(m[1], await load(m[2])); }
    else if (m[4]) {
      const mod = await load(m[4]);
      if (mod) take(m[3].startsWith("{") ? m[3] : `* as ${m[3]}`, find(mod, "default")?.value && !m[3].startsWith("{") ? { ...mod, ...Object(mod.default) } : mod);
    } else if (m[3] && !m[3].startsWith("{")) env.set(m[3], infer(m[5] ?? "", env));
    else if (m[6]) env.set(m[6], undefined);
  }
  return env;
}

function members(obj) {
  const out = new Map();
  for (let o = Object(obj), i = 0; o != null && i < 20; o = Object.getPrototypeOf(o), i++) {
    for (const name of Object.getOwnPropertyNames(o)) {
      if (out.has(name) || !new RegExp(`^${NAME}$`).test(name)) continue;
      const d = Object.getOwnPropertyDescriptor(o, name);
      const v = d && "value" in d ? d.value : undefined;
      const fn = typeof v === "function";
      out.set(name, { label: name, kind: fn ? (/^class\b|^[A-Z]/.test(name) ? "class" : "method") : "property", detail: fn ? `(${v.length} args)` : v === undefined ? "" : typeof v });
    }
  }
  return out;
}

const KEYWORDS = "async await break case catch class const continue default delete else export extends false finally for function if import in instanceof let new null of return static super switch this throw true try typeof undefined var void while yield".split(" ");

try {
  process.chdir(REQ.cwd);
  const code = REQ.code;
  const at = code.lastIndexOf("\n") + 1;
  const head = code.slice(0, at), last = code.slice(at);
  const env = await bindings(head);
  const recv = new RegExp(`((?:new\\s+)?(?:${LITERAL}|${NAME})(?:\\([^()]*\\))?(?:\\??\\.${NAME})*)\\??\\.([\\w$]*)$`).exec(last);
  let found, prefix;
  if (recv) {
    prefix = recv[2];
    const obj = infer(recv[1], env);
    found = obj === undefined ? new Map() : members(obj);
  } else {
    prefix = /[\w$]*$/.exec(last)[0];
    found = members(globalThis);
    for (const k of KEYWORDS) found.set(k, { label: k, kind: "keyword" });
    for (const k of env.keys()) found.set(k, { label: k, kind: "property", detail: "local" });
  }
  const low = prefix.toLowerCase();
  const items = [...found.values()]
    .filter((c) => c.label.toLowerCase().startsWith(low) && (prefix.startsWith("_") || !c.label.startsWith("_")))
    .sort((a, b) => Number(b.label.startsWith(prefix)) - Number(a.label.startsWith(prefix)) || a.label.localeCompare(b.label))
    .slice(0, 200);
  emit("completions", { items, prefix });
} catch {
  emit("completions", { items: [], prefix: "" });
}
emit("end", { ms: 0, memory_peak: 0, queries: 0, ok: true });
setTimeout(() => process.exit(0), 10);
