// Copyright (c) 2026 Shafer LLC. MIT License (see LICENSE-MIT in the repo root).
//
// Paddock client for Node 18+ (ESM, no dependencies). Never throws, never
// waits more than 1s (except `pause: true`, which waits for Continue).
//
//   import { dump, measure, query, expressMiddleware, installExceptionHook } from "./paddock.mjs";
//   dump({ a: 1 }, { label: "state", color: "blue" });
//   const stop = measure("checkout"); /* work */ stop();
//   app.use(expressMiddleware());
//
// Env: DUMPS_HOST / DUMPS_PORT (default 127.0.0.1:9912), PADDOCK_TRACES_PORT
// (4318, errors), PADDOCK_SITE (default: script name), PADDOCK_ENV / APP_ENV / NODE_ENV
// (environment tag), PADDOCK_RELEASE, PADDOCK_INGEST_URL + PADDOCK_INGEST_TOKEN (remote).
import { basename } from "node:path";
import { randomBytes } from "node:crypto";

const env = (k, d) => process.env[k] || d;
const host = () => env("DUMPS_HOST", "127.0.0.1");
const site = () => env("PADDOCK_SITE", basename(process.argv[1] || "node"));
const env_ = () => {
  const e = (process.env.PADDOCK_ENV || process.env.APP_ENV || process.env.NODE_ENV || "").trim().toLowerCase();
  const n = { prod: "production", stage: "staging", dev: "local", development: "local", testing: "local" }[e] ?? e;
  return /^[a-z0-9._-]{1,32}$/.test(n) ? n : "local";
};
const remote = () => (process.env.PADDOCK_INGEST_URL && process.env.PADDOCK_INGEST_TOKEN ? process.env.PADDOCK_INGEST_URL.replace(/\/+$/, "") : null);
let chain = Promise.resolve(); // posts go out one at a time, in order

async function post(url, body, type, ms) {
  try {
    const r = await fetch(url, { method: "POST", headers: { "content-type": type, "x-paddock-env": env_(), ...(remote() ? { authorization: `Bearer ${process.env.PADDOCK_INGEST_TOKEN}` } : {}) }, body, signal: AbortSignal.timeout(ms) });
    await r.arrayBuffer();
  } catch {}
}

function safeJson(o) {
  try {
    return JSON.stringify(o);
  } catch {
    return JSON.stringify({ ...o, value: String(o.value) }); // cycles, BigInt
  }
}

function send(payload) {
  const body = safeJson({ site: site(), environment: env_(), ...(process.env.PADDOCK_RELEASE ? { release: process.env.PADDOCK_RELEASE } : {}), ...payload });
  const url = remote() ? `${remote()}/dumps` : `http://${host()}:${env("DUMPS_PORT", "9912")}/`;
  if (payload.pause) return post(url, body, "application/json", 65000);
  return (chain = chain.then(() => post(url, body, "application/json", 1000)));
}

/** Remote: POST one line to <ingest>/logs (the daemon redacts secrets). Local: a dump labelled `log:LEVEL`. */
export function log(level, message, logger = null) {
  try {
    level = String(level).toLowerCase();
    message = String(message);
    if (!remote()) return dump({ message, logger }, { label: `log:${level.toUpperCase()}`, color: /^(error|critical|fatal)$/.test(level) ? "red" : /^warn/.test(level) ? "orange" : "gray" });
    const body = safeJson({ level, message: message.slice(0, 4000), logger, site: site(), environment: env_(), ...(process.env.PADDOCK_RELEASE ? { release: process.env.PADDOCK_RELEASE } : {}), time: Date.now() });
    return (chain = chain.then(() => post(`${remote()}/logs`, body, "application/json", 1000)));
  } catch {}
}

/** Resolves once everything queued has been posted. Await it before exiting. */
export const flush = () => chain;

export function dump(value, opts = {}) {
  return send({ type: "dump", value, ...opts });
}

/** Starts a timer; call the returned function to stop it. */
export function measure(name) {
  const t = (action) => send({ type: "measure", name, action, time_ms: Date.now(), memory: process.memoryUsage().heapUsed });
  t("start");
  return () => t("stop");
}

export function query(sql, bindings = [], time_ms = 0, opts = {}) {
  return send({ type: "query", sql, bindings, time_ms, ...opts });
}

export function request(method, url, status, time_ms) {
  return send({ type: "request", method, url, status, time_ms, request: url });
}

/** Express/Connect middleware: posts a `request` event per response. */
export function expressMiddleware() {
  return (req, res, next) => {
    const t = performance.now();
    res.on("finish", () => request(req.method, req.originalUrl || req.url, res.statusCode, performance.now() - t));
    next();
  };
}

/** Wraps a fetch-style handler `(Request) => Response` (Bun, Deno, Workers, Hono...). */
export const fetchMiddleware = (handler) => async (req, ...rest) => {
  const t = performance.now();
  let status = 500;
  try {
    const res = await handler(req, ...rest);
    status = res?.status ?? 200;
    return res;
  } finally {
    const u = new URL(req.url);
    request(req.method, u.pathname + u.search, status, performance.now() - t);
  }
};

const frames = (e) =>
  String(e?.stack || "")
    .split("\n")
    .slice(1)
    .map((l) => /^\s*at (?:(.*?) \()?(.*?):(\d+):\d+\)?$/.exec(l))
    .filter(Boolean)
    .map((m) => ({ function: m[1] || "<anonymous>", filename: m[2], lineno: +m[3], in_app: !m[2].startsWith("node:") && !m[2].includes("node_modules") }))
    .reverse(); // oldest first

/** Posts an error to the Errors page (Sentry envelope on the traces port). */
export function captureException(err, level = "error") {
  const e = err instanceof Error ? err : new Error(String(err));
  const id = randomBytes(16).toString("hex");
  const event = { event_id: id, timestamp: new Date().toISOString(), platform: "node", level, environment: env_(), release: process.env.PADDOCK_RELEASE, server_name: site(),
    exception: { values: [{ type: e.name, value: e.message, stacktrace: { frames: frames(e) } }] } };
  const body = `${JSON.stringify({ event_id: id, sent_at: new Date().toISOString() })}\n{"type":"event"}\n${JSON.stringify(event)}\n`;
  const url = remote() ? `${remote()}/api/1/envelope/` : `http://${host()}:${env("PADDOCK_TRACES_PORT", "4318")}/api/1/envelope/`;
  return (chain = chain.then(() => post(url, body, "application/x-sentry-envelope", 1000)));
}

/** Reports uncaught exceptions and unhandled rejections, then lets Node crash as usual. */
export function installExceptionHook() {
  process.on("uncaughtExceptionMonitor", (e) => void captureException(e, "fatal"));
  process.on("unhandledRejection", (e) => void captureException(e));
}
