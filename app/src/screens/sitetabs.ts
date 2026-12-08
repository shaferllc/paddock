/* Per-site sections: Server (Reverb, Queue, Scheduler, Workflow, Wire), Debug (Requests, Phone),
 * Health + env profile (Overview) and Backups. Every block loads on its own and fails on its own. */
import { h, btn, pill, toggle, select, input, card, empty, dialog, confirmDialog, promptDialog, toast, copy, listRow, listCard, advanced, mono, type Tone } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import { wordpressBlock } from "./wordpress";
import { extensionsPanel, iniPanel } from "./phpext";
import { runtimesBlock } from "./site-runtimes";
import { workersBlock } from "./siteworkers";
import { section, failureRow, pre, bytes, ago, note, type DAct } from "../lib/ui";

const isPhp = (s: Row) => !!s.php;
/** Backticks and markdown from CLI text are shown as plain words. */
const plain = (t: string) => t.replace(/`/g, "");
const first = (t: string) => (t.split("\n").map((l) => l.trim()).find(Boolean) ?? "").replace(/^[✓✔]\s*/, "");

/** A dialog that shows a log and can be refreshed. */
function logDialog(title: string, fetch: () => Promise<string>) {
  const view = pre("Loading…");
  const load = async () => { try { view.textContent = (await fetch()) || "Nothing logged yet."; } catch (e) { view.textContent = friendly(e).message; } view.scrollTop = view.scrollHeight; };
  const d = dialog({ title, wide: true, body: view, actions: [btn("Refresh", load, { icon: "refresh" }), btn("Close", () => d.close(), { kind: "primary" })] });
  load();
}

/* ================================== SERVER ================================== */
export async function serverTab(s: Row, dact: DAct): Promise<Node[]> {
  // Language versions apply to every kind of site; the rest of this tab is for PHP.
  const runtimes = section("Runtimes", () => runtimesBlock(s, dact));
  const workers = section("Workers", () => workersBlock(s, dact));
  if (!isPhp(s)) return [runtimes, workers, h("p", { class: "dim" }, "Reverb, queues and the scheduler are for Laravel and PHP sites.")];
  return [
    runtimes,
    section("WordPress", () => wordpressBlock(s, dact)),
    section("Reverb", () => reverbBlock(s, dact)),
    section("Queue", () => queueBlock(s, dact)),
    section("Scheduler", () => schedulerBlock(s, dact)),
    workers,
    section("Durable Workflow", () => workflowBlock(s, dact)),
    section("PHP extensions", () => extensionsPanel({ version: s.php, site: s })),
    section("PHP settings", () => iniPanel(s.name)),
    section("Connect to services", () => wireBlock(s)),
  ];
}

async function reverbBlock(s: Row, dact: DAct): Promise<Node | null> {
  const info = toArray((await json(["reverb"])).sites).find((x) => x.site === s.name);
  if (!info) return null; // not a Laravel site
  if (!info.supported) {
    return listCard(listRow({ icon: "bolt", title: "Websockets with Reverb", desc: info.detail ?? "Reverb isn't installed in this project.",
      trailing: [btn("Copy install command", () => copy("php artisan install:broadcasting", "Command copied"), { small: true, icon: "copy" })] }));
  }
  const on = info.enabled;
  const rows: Node[] = [listRow({ icon: "bolt", tone: info.running ? "ok" : on ? "on" : undefined, title: "Websockets with Reverb",
    desc: on ? (info.running ? `Running on port ${info.port}.` : "On. It starts the first time something connects.") : "Real-time events for Laravel. Paddock sets up the .env and the routing for you.",
    badge: on ? pill(info.running ? "running" : "waiting", info.running ? "ok" : "dim", true) : null,
    trailing: [toggle(on, `Reverb for ${s.name}`, (v) => dact(() => run(["reverb", v ? "on" : "off", s.name]), v ? "Reverb is on" : "Reverb is off"))] })];
  if (on) {
    if (!info.credentials) rows.push(listRow({ icon: "alert", tone: "warn", title: "Reverb keys are missing from .env", desc: "Turn Reverb off and on again to write REVERB_APP_ID, KEY and SECRET." }));
    rows.push(listRow({ icon: "link", title: "Address", desc: mono(info.url), trailing: [btn(null, () => copy(info.url, "Address copied"), { icon: "copy", aria: "Copy address", kind: "ghost", small: true })] }));
    rows.push(listRow({ icon: "refresh", title: "Restart or read the log", desc: info.detail ?? "Use this if connections hang.",
      trailing: [btn("Restart", () => dact(() => run(["reverb", "restart", s.name]), "Reverb restarted"), { small: true, icon: "refresh" }), btn("Log", () => logDialog(`${s.name} Reverb log`, () => run(["reverb", "logs", s.name, "--lines", "200"])), { small: true, icon: "terminal" })] }));
  }
  return listCard(...rows);
}

const qState = (q: Row): { label: string; tone: Tone } => {
  if (q.kind === "laravel dev") return { label: "managed", tone: "info" };
  if (q.running) return { label: "running", tone: "ok" };
  if (q.gave_up) return { label: "gave up", tone: "bad" };
  if (q.idle) return { label: "idle", tone: "dim" };
  if (q.enabled) return { label: "starting", tone: "warn" };
  return { label: "off", tone: "dim" };
};

async function queueBlock(s: Row, dact: DAct): Promise<Node | null> {
  const q = s.queue as Row | null;
  if (!q) return null;
  const st = qState(q);
  const horizon = q.kind === "horizon";
  const name = horizon ? "Horizon" : "Queue worker";
  const managed = q.kind === "laravel dev" || !!q.managed_by;
  let failedCount: number | null = null;
  if (q.enabled) { try { failedCount = toArray(await json(["queue", "failed", s.name])).length; } catch { /* count is optional */ } }
  const rows: Node[] = [listRow({ icon: "bolt", tone: q.running ? "ok" : undefined, title: name, badge: pill(st.label, st.tone, true),
    desc: managed ? `Run by ${q.managed_by ?? "your dev script"}, so there's nothing to switch on here.`
      : q.gave_up ? (q.detail ?? "It stopped after repeated failures.")
      : q.enabled ? (q.mode === "lazy" ? "Starts when jobs arrive and stops when idle." : q.running ? `Working jobs${q.started ? `, up ${ago(q.started).replace(" ago", "")}` : ""}.` : "Starting…")
      : horizon ? "Runs Laravel Horizon for this site." : "Runs queued jobs in the background while you work.",
    trailing: managed ? [] : [toggle(!!q.enabled, `${name} for ${s.name}`, (v) => dact(() => run(["queue", v ? "on" : "off", s.name]), v ? `${name} started` : `${name} stopped`))] })];
  if (q.enabled && !managed) {
    rows.push(listRow({ icon: "refresh", title: "Restart or read the log", desc: q.restarts ? `Restarted ${q.restarts} time${q.restarts > 1 ? "s" : ""} so far.` : "Use this after changing code the worker has already loaded.",
      trailing: [btn("Restart", () => dact(() => run(["queue", "restart", s.name]), `${name} restarted`), { small: true, icon: "refresh" }), btn("Log", () => logDialog(`${s.name} queue log`, () => run(["queue", "logs", s.name, "--lines", "200"])), { small: true, icon: "terminal" })] }));
  }
  if (q.enabled) {
    rows.push(listRow({ icon: "alert", tone: failedCount ? "warn" : undefined, title: "Failed jobs", desc: failedCount == null ? "Couldn't count them right now." : failedCount ? `${failedCount} waiting for you.` : "None. Nice.",
      go: () => failedDialog(s, dact) }));
  }
  return listCard(...rows);
}

function failedDialog(s: Row, dact: DAct) {
  const body = h("div", { class: "grid" });
  const d = dialog({ title: `Failed jobs for ${s.name}`, wide: true, body, actions: [btn("Close", () => d.close(), { kind: "primary" })] });
  const paint = async () => {
    let jobs: Row[];
    try { jobs = toArray(await json(["queue", "failed", s.name])); } catch (e) { body.replaceChildren(failureRow(e, paint)); return; }
    const after = async (fn: () => Promise<unknown>, msg: string) => { if (await act(fn, msg, { reload: false })) { await paint(); dact(async () => {}); } };
    body.replaceChildren(
      h("div", { class: "toolbar", style: "margin:0" },
        btn("Retry all", () => after(() => run(["queue", "retry", s.name]), "Jobs sent back to the queue"), { icon: "refresh", disabled: !jobs.length }),
        btn("Delete all", async () => { if (await confirmDialog({ title: "Delete every failed job?", message: `${jobs.length} failed job${jobs.length === 1 ? "" : "s"} for ${s.name} will be removed for good. You won't be able to retry them afterwards.`, confirm: "Delete them", danger: true })) after(() => run(["queue", "flush", s.name]), "Failed jobs deleted"); }, { icon: "trash", kind: "danger", disabled: !jobs.length })),
      jobs.length ? card(h("div", { class: "rows" }, jobs.map((j) => h("div", { class: "item" },
        h("div", { class: "main" }, h("div", { class: "t" }, h("span", { class: "mono" }, String(j.class).split("\\").pop() ?? ""), pill(j.queue, "dim")), h("div", { class: "d", title: j.class }, `${j.class}  ·  failed ${j.failed_at}`)),
        h("div", { class: "acts" }, btn("Retry", () => after(() => run(["queue", "retry", s.name, "--id", j.id]), "Job sent back to the queue"), { small: true, icon: "refresh" })))))) : card(empty("check", "No failed jobs", "Anything that fails will show up here.")));
  };
  paint();
}

async function schedulerBlock(s: Row, dact: DAct): Promise<Node | null> {
  const sc = s.schedule as Row | null;
  if (!sc) return null;
  const last = sc.last as Row | null;
  const rows: Node[] = [listRow({ icon: "refresh", tone: sc.running ? "ok" : undefined, title: "Run Laravel's scheduler", badge: sc.running ? pill("running now", "ok", true) : null,
    desc: !sc.enabled ? "Runs your scheduled tasks every minute, like cron would." : last ? `Last run ${ago(last.at)}: ${last.status === "ok" ? "ok" : last.status} in ${last.duration_ms} ms.` : "On. It hasn't run yet.",
    trailing: [toggle(!!sc.enabled, `Scheduler for ${s.name}`, (v) => dact(() => run(["schedule", v ? "on" : "off", s.name]), v ? "Scheduler is on" : "Scheduler is off"))] })];
  if (sc.enabled) {
    rows.push(listRow({ icon: "play", title: "Run it now", desc: "Runs every due task once and waits for it to finish. Long tasks take a while.",
      trailing: [btn("Run now", () => dact(() => run(["schedule", "run-now", s.name]), "Scheduler run finished"), { small: true, icon: "play" })] }));
  }
  const out: Node[] = [listCard(...rows)];
  if (sc.enabled) {
    let tasks: Row[] = [], listError: string | null = null;
    try { const d = await json(["schedule", "status", s.name]); tasks = toArray(d.tasks); listError = d.list_error; } catch { /* optional */ }
    if (tasks.length) out.push(advanced("Scheduled tasks", card(h("div", { class: "rows" }, tasks.map((t) => h("div", { class: "item" },
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", { class: "mono" }, t.command)), h("div", { class: "d mono" }, t.expression)), h("div", { class: "meta dim" }, t.next_due ?? "")))))));
    else if (listError) out.push(note(`Couldn't read the task list: ${first(listError)}`));
    if (last?.tail?.length) out.push(advanced(`Last run output (${last.status})`, pre(last.tail.join("\n"))));
  }
  return h("div", { class: "grid" }, ...out);
}

async function workflowBlock(s: Row, dact: DAct): Promise<Node | null> {
  let d: Row;
  try { d = await json(["workflow", "status", s.name, "--no-probe"]); } catch (e) { if (friendly(e).stale) throw e; return null; }
  const w = d.workflow as Row | undefined;
  if (!w?.installed) return null; // only for projects that use it
  const plan = d.worker?.plan as Row | undefined;
  const cmd = plan?.argv ? (plan.argv as string[]).join(" ") : "";
  const rows: Node[] = [listRow({ icon: "layers", tone: "ok", title: "Durable Workflow", desc: [w.package, w.version].filter(Boolean).join(" "), badge: d.worker?.running ? pill("worker running", "ok", true) : pill("worker off", "dim", true) })];
  if (cmd) rows.push(listRow({ icon: "terminal", title: "Worker command", desc: mono(cmd), trailing: [btn(null, () => copy(cmd, "Command copied"), { icon: "copy", aria: "Copy worker command", kind: "ghost", small: true })] }));
  rows.push(w.waterline_installed
    ? listRow({ icon: "pulse", title: "Waterline dashboard", desc: "See workflows as they run.", trailing: [btn("Open", () => act(() => run(["workflow", "open", s.name]), undefined, { reload: false }), { small: true, icon: "external" })] })
    : listRow({ icon: "pulse", title: "Waterline dashboard isn't installed", desc: (d.waterline_install_steps as string[] | undefined)?.join("  then  ") ?? "", trailing: [btn("Copy steps", () => copy((d.waterline_install_steps as string[]).join("\n"), "Steps copied"), { small: true, icon: "copy" })] }));
  const ch = toArray(d.env_plan?.changes);
  if (ch.length) {
    rows.push(listRow({ icon: "pen", tone: "warn", title: "Queue settings in .env", desc: `${ch.length} change${ch.length > 1 ? "s" : ""} suggested for durable queues.`,
      trailing: [btn("Review", async () => {
        const ok = await confirmDialog({ title: "Update .env for durable queues?", message: `${d.env_plan.diff}\n\nThis edits ${s.name}'s .env.`, confirm: "Write changes" });
        if (ok) dact(() => run(["workflow", "env", s.name, "--write"]), ".env updated");
      }, { small: true })] }));
  }
  return listCard(...rows);
}

/* ---- wire: preview first, always ------------------------------------------------- */
const WIRE_TARGETS = [{ value: "all", label: "Everything" }, { value: "database", label: "Database" }, { value: "redis", label: "Redis" }, { value: "mail", label: "Mail catcher" }, { value: "s3", label: "S3 storage" }, { value: "search", label: "Search" }, { value: "cache", label: "Cache" }];
async function wireBlock(s: Row): Promise<Node> {
  const sel = select({ aria: "What to connect", value: "all", options: WIRE_TARGETS });
  return listCard(listRow({ icon: "link", title: "Connect to local services", desc: "Point .env at your running Postgres, Redis and the mail catcher. You see every change before anything is written.",
    trailing: [sel, btn("Preview", () => openWire(s, sel.value), { small: true, icon: "search" })] }));
}
async function openWire(s: Row, target: string) {
  let plan: Row;
  try { plan = await json(["wire", s.name, target]); } catch (e) { toast(friendly(e).message, "bad"); return; }
  const changes = toArray(plan.changes);
  const pending = changes.filter((c) => c.status !== "unchanged").length;
  const wp = plan.framework === "wordpress";
  const hide = (c: Row, v: string | null) => (v == null ? "" : c.secret ? "••••" : v);
  const TONE: Record<string, Tone> = { add: "ok", update: "warn", unchanged: "dim" };
  const WORD: Record<string, string> = { add: "new", update: "changes", unchanged: "same" };
  const body = h("div", { class: "grid" },
    h("p", { class: "dim", style: "margin:0" }, plan.env_exists ? "This is what would change in .env. Secret values are never shown." : "There's no .env yet. Applying creates it."),
    changes.length ? card(h("div", { class: "rows" }, changes.map((c) => h("div", { class: "item" },
      h("div", { class: "main" }, h("div", { class: "t" }, h("span", { class: "mono" }, c.key), pill(WORD[c.status] ?? c.status, TONE[c.status] ?? "dim")),
        h("div", { class: "d mono" }, c.status === "update" ? `${hide(c, c.old)}  →  ${hide(c, c.new)}` : hide(c, c.new))))))) : card(empty("check", "Nothing to connect", "No running services matched.")),
    ...(toArray(plan.wp_constants).length ? [h("div", {}, h("p", { class: "dim", style: "margin:0 0 6px" }, "WordPress keeps these in wp-config.php. Writing them adds one marked block there (your original is saved outside the site, and `paddock wire <site> wordpress --remove` takes the block out):"), pre(toArray(plan.wp_constants).map((c) => `define( '${c.name}', '${/pass|secret|key|token/i.test(c.name) ? "••••" : c.value}' );`).join("\n")))] : []),
    ...toArray(plan.notes).map((n) => h("p", { class: "dim", style: "margin:0" }, plain(String(n)))));
  const wpPending = wp && toArray(plan.wp_constants).length > 0;
  const applyWp = async () => {
    if (!(await confirmDialog({ title: `Write ${toArray(plan.wp_constants).length} settings to ${s.name}'s wp-config.php?`, message: "They go in one block marked BEGIN Paddock. The file as it is now is saved under ~/.paddock/state first.", confirm: "Write to wp-config.php", danger: true }))) return;
    try { await json(["wire", s.name, target, "--apply"]); toast("Updated wp-config.php"); dlg.close(); }
    catch (e) { toast(friendly(e).message, "bad"); }
  };
  const apply = async () => {
    if (!(await confirmDialog({ title: `Write ${pending} change${pending > 1 ? "s" : ""} to ${s.name}'s .env?`, message: "Your current .env is saved as .env.paddock.bak first, so you can put it back.", confirm: "Write changes", danger: true }))) return;
    try { const r = await json(["wire", s.name, target, "--apply"]); toast(r.applied ? `Updated .env. Backup: .env.paddock.bak` : "Nothing needed changing"); dlg.close(); }
    catch (e) { toast(friendly(e).message, "bad"); }
  };
  const dlg = dialog({ title: `Connect ${s.name}`, sub: plan.env_file, wide: true, body,
    actions: [btn("Close", () => dlg.close(), { kind: "ghost" }), ...(pending && !wp ? [btn(`Write ${pending} change${pending > 1 ? "s" : ""}`, apply, { kind: "primary", icon: "check" })] : []), ...(wpPending ? [btn("Write to wp-config.php", applyWp, { kind: "primary", icon: "check" })] : [])] });
}

/* ================================== DEBUG ================================== */
export async function debugTab(s: Row, dact: DAct): Promise<Node[]> {
  return [section("Captured requests", () => requestsBlock(s)), section("Test on a phone", () => deviceBlock(s, dact))];
}

const statusTone = (n: number): Tone => (n >= 500 ? "bad" : n >= 400 ? "warn" : n >= 300 ? "info" : "ok");

async function requestsBlock(s: Row): Promise<Node> {
  const st = await json(["requests", "status"]);
  let on = toArray(st.sites).some((x) => x.site === s.name);
  const wrap = h("div", { class: "grid" });
  const paint = async () => {
    const head = listCard(listRow({ icon: "list", tone: on ? "ok" : undefined, title: "Capture this site's requests", desc: on ? "Keeping the last 100 in memory. Passwords, cookies and tokens are hidden." : "See each request and replay it. Nothing is saved to disk, and a restart turns it off.",
      trailing: [toggle(on, `Capture requests for ${s.name}`, async (v) => {
        try { await run(["requests", v ? "on" : "off", s.name]); } catch (e) { toast(friendly(e).message, "bad"); throw e; }
        on = v; toast(v ? "Capturing requests" : "Capture off"); paint();
      })] }));
    if (!on) { wrap.replaceChildren(head); return; }
    let rows: Row[] = [];
    try { rows = toArray((await json(["requests", "list", s.name, "-n", "50"])).requests); } catch (e) { wrap.replaceChildren(head, failureRow(e, paint)); return; }
    wrap.replaceChildren(head,
      h("div", { class: "toolbar", style: "margin:0" }, btn("Refresh", paint, { icon: "refresh" }), btn("Clear", async () => { await run(["requests", "clear", s.name]); paint(); }, { kind: "ghost", icon: "trash", disabled: !rows.length }), h("span", { class: "grow" }), h("span", { class: "dim" }, `${rows.length} captured`)),
      rows.length ? card(h("div", { class: "rows" }, rows.map((r) => h("div", { class: "item click", tabindex: "0", role: "button", "aria-label": `${r.method} ${r.target}`, onclick: () => openRequest(s, r.id, paint), onkeydown: (e: KeyboardEvent) => { if (e.key === "Enter") openRequest(s, r.id, paint); } },
        h("span", { class: "mono", style: "width:52px;flex:none;font-weight:600" }, r.method),
        h("div", { class: "main" }, h("div", { class: "t" }, h("span", { class: "mono" }, r.target), r.replay ? pill("replay", "accent") : null)),
        h("div", { class: "meta" }, pill(String(r.status), statusTone(r.status)), h("span", { class: "dim mono", style: "width:56px;text-align:right" }, `${r.duration_ms} ms`)))))) : card(empty("list", "Nothing captured yet", "Open the site in your browser and requests appear here.")));
  };
  await paint();
  return wrap;
}

const hdrs = (hs: any) => toArray(hs).map((p: any) => (Array.isArray(p) ? `${p[0]}: ${p[1]}` : String(p))).join("\n");

async function openRequest(s: Row, id: number, refresh: () => void) {
  let r: Row;
  try { r = (await json(["requests", "show", s.name, String(id)])).request; } catch (e) { toast(friendly(e).message, "bad"); return; }
  const replay = async () => {
    if (!(await confirmDialog({ title: "Send this request again?", message: `It goes through ${s.name} for real. A POST or DELETE can create or remove data a second time.`, confirm: "Replay", danger: r.method !== "GET" && r.method !== "HEAD" }))) return;
    try {
      const out = await json(["requests", "replay", s.name, String(id)]);
      const df = out.diff;
      const dlg2 = dialog({ title: `Replayed #${out.original.id}`, wide: true, actions: [btn("Close", () => dlg2.close(), { kind: "primary" })],
        body: h("div", { class: "grid" },
          h("div", { class: "stats", style: "grid-template-columns:repeat(3,1fr);margin:0" },
            h("div", { class: "stat" }, h("div", { class: "k" }, "Status"), h("div", { class: "v" }, `${df.original_status} → ${df.replay_status}`, df.status_changed ? h("small", { style: "color:var(--warn)" }, "changed") : null)),
            h("div", { class: "stat" }, h("div", { class: "k" }, "Time"), h("div", { class: "v" }, `${df.original_ms} → ${df.replay_ms}`, h("small", {}, "ms"))),
            h("div", { class: "stat" }, h("div", { class: "k" }, "Difference"), h("div", { class: "v" }, `${df.delta_ms > 0 ? "+" : ""}${df.delta_ms}`, h("small", {}, "ms")))),
          h("div", {}, h("p", { class: "dim", style: "margin:0 0 6px" }, `Response (${out.replay.body_bytes} bytes${out.replay.body_truncated ? ", preview cut short" : ""})`), pre(out.replay.body_preview || "(empty)")),
          advanced("Response headers", pre(hdrs(out.replay.headers)))) });
      refresh();
    } catch (e) { toast(friendly(e).message, "bad"); }
  };
  const dlg = dialog({ title: `${r.method} ${r.target}`, sub: `${r.https ? "https" : "http"}://${r.host}  ·  ${r.status} in ${r.duration_ms} ms`, wide: true,
    actions: [btn("Close", () => dlg.close(), { kind: "ghost" }), btn("Replay", replay, { icon: "refresh", kind: "primary" })],
    body: h("div", { class: "grid" },
      r.redacted ? h("p", { class: "dim", style: "margin:0" }, "Passwords, cookies and tokens are hidden.") : null,
      h("div", {}, h("p", { class: "dim", style: "margin:0 0 6px" }, "Request headers"), pre(hdrs(r.request_headers))),
      r.body_bytes > 0 ? h("div", {}, h("p", { class: "dim", style: "margin:0 0 6px" }, `Body (${r.body_bytes} bytes)`), pre(r.request_body || "")) : r.body_complete === false ? h("p", { class: "dim", style: "margin:0" }, "The body wasn't captured: too large or streamed.") : null,
      advanced("Response headers", pre(hdrs(r.response_headers)))) });
}

/* ---- device ---------------------------------------------------------------------- */
const maskUrl = (u: string) => u.replace(/(\/__paddock\/).+$/, "$1••••••");
const qrLines = (t: string) => t.split("\n").filter((l) => /^[\s▀-▟]+$/.test(l) && /[▀-▟]/.test(l));

async function deviceBlock(s: Row, dact: DAct): Promise<Node> {
  const doc = await json(["device"]);
  const wrap = h("div", { class: "grid" });
  const turnOn = async () => {
    if (!(await confirmDialog({ title: `Open ${s.name} to your Wi-Fi?`, message: `${doc.warning}\n\nOnly this site is shared, over plain http, with a secret link.`, confirm: "Turn on" }))) return;
    let insecure = false;
    for (;;) {
      try { await run(["device", "on", s.name, ...(insecure ? ["--allow-insecure"] : [])]); toast("Phone testing is on for 15 minutes"); dact(async () => {}); return; }
      catch (e) {
        const msg = friendly(e).message;
        if (!insecure && /allow-insecure/.test(String(friendly(e).raw || msg))) {
          if (await confirmDialog({ title: "This site uses https", message: `${msg}\n\nPhones will reach it over plain http, which anyone on the network could read.`, confirm: "Share anyway", danger: true })) { insecure = true; continue; }
          return;
        }
        toast(msg, "bad"); return;
      }
    }
  };
  if (!doc.enabled) {
    wrap.append(listCard(listRow({ icon: "share", title: "Open this site on your phone", desc: doc.lan_ip ? `Shares ${s.name} on your Wi-Fi (${doc.lan_ip}) for 15 minutes. Off by default.` : (doc.hint ?? "No Wi-Fi address found."),
      trailing: [btn("Turn on", turnOn, { small: true, kind: "soft", disabled: !doc.lan_ip })] })));
    return wrap;
  }
  const mine = toArray(doc.sites).find((x) => x.site === s.name);
  let qr: string[] = [];
  try { qr = qrLines(await run(["device", s.name])); } catch { /* the link below still works */ }
  const mins = Math.max(0, Math.floor((doc.expires_in_secs ?? 0) / 60));
  wrap.append(
    listCard(
      listRow({ icon: "share", tone: "ok", title: "Phone testing is on", badge: pill(`${mins} min left`, "warn", true), desc: "Anyone on this Wi-Fi can reach what's shared below. It turns itself off.",
        trailing: [btn("Turn off", () => dact(() => run(["device", "off"]), "Phone testing is off"), { small: true })] }),
      mine ? listRow({ icon: "link", title: `${s.name} on your phone`, desc: mono(maskUrl(mine.url)), trailing: [btn("Copy link", () => copy(mine.url, "Link copied"), { small: true, icon: "copy" })] })
        : listRow({ icon: "info", title: `${s.name} isn't shared yet`, desc: doc.sites?.length ? `Currently sharing ${toArray(doc.sites).map((x) => x.site).join(", ")}.` : "Only the certificate page is open.", trailing: [btn(`Share ${s.name}`, turnOn, { small: true, kind: "soft" })] })),
    ...(qr.length ? [h("div", { class: "qr-wrap" }, h("pre", { class: "qr", "aria-label": "QR code for the phone link" }, qr.join("\n")), h("p", { class: "dim", style: "margin:0" }, "Scan with your phone's camera. Install the certificate from the page it opens so https sites work."))] : []),
    ...(toArray(doc.recent_access).length ? [advanced("Recent access", pre(toArray(doc.recent_access).slice(-5).join("\n")))] : []));
  return wrap;
}

/* ================================== HEALTH (Overview) ================================== */
const SEV: Record<string, { tone: Tone; ico: string; word: string }> = { error: { tone: "bad", ico: "x", word: "Problem" }, warning: { tone: "warn", ico: "alert", word: "Warning" }, info: { tone: "dim", ico: "info", word: "Note" } };
const isPaddock = (argv: string[]) => ["paddock", "pdk", "dpl"].includes(argv[0]);

export async function healthBlock(s: Row, dact: DAct): Promise<Node> {
  const site = toArray((await json(["health", s.name])).sites)[0];
  const fs = toArray(site?.findings);
  if (!fs.length) return listCard(listRow({ icon: "check", tone: "ok", title: "Matches what the project asks for", desc: "PHP, extensions, services and .env all look right." }));
  const auto = fs.filter((f) => f.fix?.auto && isPaddock(f.fix.argv));
  const rows = fs.map((f) => {
    const sev = SEV[f.severity] ?? SEV.info;
    const fx = f.fix as Row | undefined;
    const act1 = !fx ? null : fx.auto && isPaddock(fx.argv) ? btn("Fix", () => dact(() => run(fx.argv.slice(1)), "Fixed"), { small: true, kind: "soft", icon: "wrench" })
      : btn("Copy command", () => copy(fx.argv.join(" "), "Command copied"), { small: true, icon: "copy" });
    return h("div", { class: "item", style: "align-items:flex-start;padding-block:10px" },
      h("span", { style: `color:var(--${sev.tone === "dim" ? "text-3" : sev.tone});margin-top:2px`, role: "img", "aria-label": sev.word }, icon(sev.ico, 16)),
      h("div", { class: "main" }, h("div", { class: "d", style: "white-space:normal;color:var(--text)" }, f.message), fx && !fx.auto ? h("div", { class: "d mono", style: "margin-top:2px" }, fx.argv.join(" ")) : null),
      act1 ? h("div", { class: "acts" }, act1) : null);
  });
  return h("div", { class: "grid" }, card(h("div", { class: "rows" }, rows)),
    auto.length > 1 ? h("div", { class: "toolbar", style: "margin:0" }, btn(`Fix ${auto.length} things Paddock can do safely`, () => dact(() => run(["health", s.name, "--fix"]), "Fixed what's safe"), { icon: "wrench", kind: "primary" })) : null);
}

export async function envBlock(s: Row, dact: DAct): Promise<Node | null> {
  if (!isPhp(s)) return null;
  if (s.source !== "linked") return listCard(listRow({ icon: "sliders", title: "Environment profile", desc: "Profiles apply to linked sites. Link this folder first." }));
  const d = await json(["env", "list"]);
  const profiles = toArray(d.profiles);
  const cur = toArray(d.sites).find((x) => x.site === s.name);
  const desc = (p: Row) => [p.php && `PHP ${p.php}`, p.xdebug && p.xdebug !== "off" ? `Xdebug ${p.xdebug}` : p.xdebug === "off" ? "Xdebug off" : null, p.profile != null ? `profiler ${p.profile ? "on" : "off"}` : null, p.preload != null ? `preload ${p.preload ? "on" : "off"}` : null].filter(Boolean).join(", ");
  const sel = select({ aria: "Environment profile", value: cur?.profile ?? "", options: [{ value: "", label: cur ? "Switch to…" : "Choose…" }, ...profiles.map((p) => ({ value: p.name, label: `${p.name}${p.builtin ? "" : " (yours)"}` }))],
    onchange: async (v) => {
      if (!v) return;
      try {
        const plan = await json(["env", "use", v, s.name, "--dry-run"]);
        const steps = toArray(plan.steps);
        if (!steps.length) { toast(`${s.name} already matches ${v}`, "info"); sel.value = cur?.profile ?? ""; return; }
        const ok = await confirmDialog({ title: `Switch ${s.name} to ${v}?`, message: `${steps.map((x) => `• ${(x.argv as string[]).slice(1).join(" ")}`).join("\n")}${toArray(plan.warnings).length ? `\n\n${toArray(plan.warnings).join("\n")}` : ""}`, confirm: "Switch" });
        if (ok) dact(() => run(["env", "use", v, s.name]), `${s.name} is on ${v}`); else sel.value = cur?.profile ?? "";
      } catch (e) { toast(friendly(e).message, "bad"); sel.value = cur?.profile ?? ""; }
    } });
  const now = profiles.find((p) => p.name === cur?.profile);
  return listCard(listRow({ icon: "sliders", title: "Environment profile", badge: cur ? pill(cur.profile, cur.matches ? "accent" : "warn") : null,
    desc: cur ? (cur.matches ? desc(now ?? {}) : "Changed since you applied it. Pick it again to reset.") : "Xdebug, the profiler, preload and the PHP version in one switch.", trailing: [sel] }));
}

/* ================================== BACKUPS ================================== */
export async function backupsTab(s: Row, dact: DAct): Promise<Node[]> {
  const label = input({ aria: "Snapshot label", placeholder: "label (optional)", width: "150px", onenter: () => take() });
  const take = () => dact(() => run(["snapshot", "create", s.name, ...(label.value.trim() ? ["--label", label.value.trim()] : [])]), "Snapshot saved");
  return [
    listCard(
      listRow({ icon: "download", title: "Take a snapshot", desc: "Saves this site's database and .env so you can come back to this moment.", trailing: [label, btn("Snapshot", take, { small: true, kind: "soft", icon: "plus" })] }),
      listRow({ icon: "copy", title: "Save as a template", desc: "Keeps the files, without vendor, node_modules or your real .env.", trailing: [btn("Save…", async () => {
        const name = await promptDialog({ title: `Save ${s.name} as a template`, label: "Template name", placeholder: "client-starter", confirm: "Save", hint: "The real .env is never saved. Keep a .env.example in the project." });
        if (name) dact(() => run(["template", "save", s.name, name]), "Template saved");
      }, { small: true })] })),
    section("Snapshots", async () => {
      const snaps = toArray((await json(["snapshot", "list", s.name])).snapshots);
      if (!snaps.length) return card(empty("download", "No snapshots yet", "Take one before a risky migration. Restoring is one click."));
      return card(h("div", { class: "rows" }, snaps.map((m) => h("div", { class: "item" },
        icon("db", 16),
        h("div", { class: "main" }, h("div", { class: "t" }, h("span", {}, m.label ?? "Snapshot"), ...(toArray(m.entries).map((e) => pill(e.kind === "database" ? (e.engine ?? "database") : e.kind === "env" ? ".env" : "files", "dim")))),
          h("div", { class: "d" }, `${ago(m.created)}  ·  ${bytes(m.size)}`)),
        h("div", { class: "acts" }, btn("Restore", () => restoreDialog(s, m, dact), { small: true, icon: "refresh" }),
          btn(null, async () => { if (await confirmDialog({ title: "Delete this snapshot?", message: `${m.label ?? m.id} (${bytes(m.size)}) is removed for good.`, confirm: "Delete", danger: true })) dact(() => run(["snapshot", "delete", s.name, m.id]), "Snapshot deleted"); }, { icon: "trash", aria: `Delete snapshot ${m.id}`, kind: "ghost", small: true }))))));
    }),
  ];
}

function restoreDialog(s: Row, m: Row, dact: DAct) {
  const entries = toArray(m.entries);
  const db = entries.find((e) => e.kind === "database"), env = entries.find((e) => e.kind === "env");
  const scope = select({ aria: "What to restore", value: "all", options: [{ value: "all", label: "Database and .env" }, ...(db ? [{ value: "db", label: "Database only" }] : []), ...(env ? [{ value: "env", label: ".env only" }] : [])] });
  const go = async () => {
    const flags = scope.value === "db" ? ["--db-only"] : scope.value === "env" ? ["--env-only"] : [];
    if (!(await confirmDialog({ title: `Restore ${s.name}?`, message: `${scope.options[scope.selectedIndex].text} go back to ${new Date(m.created).toLocaleString()}. Anything newer is replaced. Paddock saves the current state first, so you can undo this.`, confirm: "Restore", danger: true }))) return;
    dlg.close();
    dact(() => run(["snapshot", "restore", s.name, m.id, ...flags]), "Snapshot restored");
  };
  const row = (k: string, v: Node | string) => [h("div", { class: "k" }, k), h("div", { class: "v" }, v)];
  const dlg = dialog({ title: `Restore ${s.name}`, sub: m.label ?? m.id,
    body: h("div", { class: "grid" },
      card(h("div", { class: "kv" }, ...row("Taken", `${new Date(m.created).toLocaleString()} (${ago(m.created)})`),
        ...row("Database", db ? `${db.engine ?? ""} ${db.db ?? ""}  ·  ${bytes(db.size)}` : "not included"), ...row(".env", env ? "included" : "not included"),
        ...row("Restore", scope))),
      ...toArray(m.notes).map((n) => h("p", { class: "dim", style: "margin:0" }, plain(String(n)))),
      h("p", { class: "dim", style: "margin:0" }, "Before anything changes, Paddock takes a pre-restore snapshot of what's there now.")),
    actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn("Restore…", go, { kind: "danger", icon: "refresh" })] });
}

export { first as firstLine, plain as plainText };
