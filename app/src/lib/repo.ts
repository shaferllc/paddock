/* One-click project commands: everything here is `paddock repo ...` (streamed), so the CLI owns
 * the plan, the safety checks and the trust gate. The app only shows what it says and passes the
 * approval token back after the person has read the commands. */
import { h, btn, toggle, dialog, confirmDialog, field, input, toast, listRow, listCard } from "./dom";
import { icon } from "./icons";
import { json, run, runFix, stream, pickFolder, invalidate, friendly, toArray, type Row } from "./api";
import { app } from "./ctx";
import { note } from "./newsite";
import { APP_NAME } from "./brand";

interface Step { id: string; label: string; state: "todo" | "work" | "ok" | "bad" }

/** Run a `paddock repo` command with live steps, a log, cancel, and the trust prompt. */
export function repoRun(args: string[], title: string) {
  let abort = new AbortController();
  let running = false;
  const body = h("div", { class: "grid" });
  const foot = h("div", { class: "row-actions" });
  const d = dialog({ title, body, actions: [foot], wide: true, onclose: () => { if (running) { abort.abort(); toast(`${title} cancelled`); } invalidate(); app.reload(); } });
  const setFoot = (...kids: Node[]) => foot.replaceChildren(...kids);

  const start = (argv: string[]) => {
    abort = new AbortController();
    running = true;
    let steps: Step[] = [], confirm: Row | null = null, failure: Row | null = null, finished: Row | null = null;
    const log: string[] = [];
    const list = h("ol", { class: "prog", "aria-label": "Progress" });
    const msg = h("div", { class: "grid" });
    const logEl = h("pre", { class: "logbox", tabindex: "0", "aria-label": "Details" });
    const paint = () => list.replaceChildren(...steps.map((s) => h("li", { class: s.state }, h("span", { class: "tick", role: "img", "aria-label": { todo: "Waiting", work: "Working", ok: "Done", bad: "Failed" }[s.state] }, s.state === "ok" ? icon("check", 13) : s.state === "bad" ? icon("x", 13) : null), h("div", {}, h("b", {}, s.label)))));
    const mark = (id: string, state: Step["state"]) => { const s = steps.find((x) => x.id === id); if (s) s.state = state; paint(); };
    const push = (l: string) => { log.push(l); if (log.length > 2000) log.shift(); logEl.textContent = log.join("\n"); logEl.scrollTop = logEl.scrollHeight; };
    body.replaceChildren(list, msg, h("details", { class: "log-det", open: true }, h("summary", {}, "Log"), logEl));
    setFoot(btn("Cancel", () => d.close(), { kind: "ghost" }));
    const onEvent = (e: Row) => {
      switch (e.event) {
        case "plan": steps = (e.steps as Row[]).map((s) => ({ id: s.id, label: s.label, state: "todo" as const })); paint(); break;
        case "start": mark(e.id, "work"); break;
        case "output": case "stderr": case "raw": push(e.line); break;
        case "done": mark(e.id, "ok"); break;
        case "confirm": confirm = e; break;
        case "fail": failure = e; if (e.id) mark(e.id, "bad"); break;
        case "finished": finished = e; break;
      }
    };
    stream([...argv, "--json"], onEvent, { signal: abort.signal }).then((code) => {
      running = false;
      if (confirm) return askTrust(confirm);
      if (code === 0 && !failure) {
        msg.replaceChildren(note("ok", "check", finished?.message ?? "Done."), ...(finished?.notes ?? []).map((n: string) => note("info", "info", n)));
      } else {
        msg.replaceChildren(note("bad", "alert", h("span", { style: "white-space:pre-line" }, failure?.message ?? (log.slice(-3).join("\n") || "It stopped before it could say why."))));
      }
      setFoot(btn("Close", () => d.close(), { kind: "primary" }));
    }).catch((e) => { running = false; msg.replaceChildren(note("bad", "alert", friendly(e).message)); });
  };

  const askTrust = (c: Row) => {
    const pre = (text: string, label: string) => h("pre", { class: "logbox", tabindex: "0", "aria-label": label }, text);
    body.replaceChildren(
      note("warn", "alert", `${c.changed ? "The commands changed since you looked. " : ""}This runs code from the repository on your computer. Only continue if you trust it.`),
      h("b", {}, `What ${APP_NAME} will run`),
      pre((c.steps as Row[]).map((s) => s.command).join("\n"), "Commands that will run"),
      ...(c.repos as Row[]).flatMap((r) => [h("b", {}, `Defined by ${r.dir}`),
        pre((r.commands as Row[]).map((x) => `${x.source}: ${x.command}`).join("\n") || "No scripts listed. Installed packages can still run their own.", `Commands defined by ${r.dir}`)]),
      ...(c.notes ?? []).map((n: string) => note("info", "info", n)),
      h("p", { class: "dim" }, "You'll be asked again after new commits, or if its config, manifests or lockfiles change."));
    setFoot(btn("Don't run", () => d.close(), { kind: "ghost" }), btn("Trust and run", () => start([...c.rerun, "--approve", c.approve]), { kind: "primary" }));
  };

  start(args);
}

/** "Clone repo": a URL and the folder to put it in. */
export function openClone() {
  const url = input({ aria: "Repository URL", placeholder: "git@github.com:you/app.git", mono: true, onenter: () => go() });
  const dir = input({ aria: "Clone into folder", placeholder: "/Users/you/Sites", mono: true, onenter: () => go() });
  const go = () => {
    const u = url.value.trim(), into = dir.value.trim();
    if (!u || !into) { toast("Enter a repository URL and a folder.", "bad"); return; }
    if (u.startsWith("-")) { toast("That isn't a repository URL.", "bad"); return; }
    dlg.close();
    repoRun(["repo", "clone", "--dir", into, "--no-open", "--", u], "Clone and run");
  };
  const dlg = dialog({ title: "Clone repo", sub: "Clone, set up and serve a project. You see every command before it runs.",
    body: h("div", { class: "grid" }, field("Repository URL", url, "https or ssh."),
      field("Clone into", h("div", { class: "input-row" }, dir, btn("Choose...", async () => { try { const p = await pickFolder(); if (p) dir.value = p; } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "folder" })), "The project gets its own folder inside this one.")),
    actions: [btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn("Clone and run", go, { kind: "primary" })] });
  json("new --dry-run clone-probe").then((p) => { if (!dir.value && p?.defaults?.dir) dir.value = p.defaults.dir; }).catch(() => {});
  url.focus();
}

/** `paddock import sail`: the plan first, then apply. */
export function openSailImport() {
  const dir = input({ aria: "Project folder", placeholder: "/Users/you/Projects/shop", mono: true });
  const out = h("pre", { class: "logbox", tabindex: "0", "aria-label": "Import plan" }, "Choose a folder, then Preview.");
  let writeEnv = false;
  const go = async (apply: boolean) => {
    const path = dir.value.trim();
    if (!path) { toast("Enter the project folder.", "bad"); return; }
    try {
      let approve = "";
      if (apply) {
        const plan = await json<Row>(["import", "sail", "--path", path]);
        const dbs = (plan.databases as Row[]).map((db) => `${db.database}: ${db.engine} data from ${db.source}, opened with the official ${db.image} image`);
        const ok = await confirmDialog({ title: `Import ${plan.site}?`, message: `${dbs.join(". ") || "No database data."} Only continue if you trust this project.`, confirm: "Trust and import" });
        if (!ok) return;
        approve = plan.approve;
      }
      out.textContent = apply ? "Importing…" : "Reading…";
      out.textContent = await run(["import", "sail", "--path", path, ...(apply ? ["--apply", "--approve", approve, ...(writeEnv ? ["--write-env"] : [])] : [])]);
      if (apply) { invalidate(); app.reload(); }
    } catch (e) { out.textContent = friendly(e).message; }
  };
  const d = dialog({ title: "Import from Sail", wide: true, sub: "Links the project and copies its database. The containers and their data are only read; stop them first.",
    body: h("div", { class: "grid" },
      field("Project folder", h("div", { class: "input-row" }, dir, btn("Choose...", async () => { try { const p = await pickFolder(); if (p) dir.value = p; } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "folder" }))),
      h("label", { class: "mini" }, "Update the project's .env (a backup is kept)", toggle(false, "Update .env", (v) => { writeEnv = v; })),
      out),
    actions: [btn("Close", () => d.close(), { kind: "ghost" }), btn("Preview", () => go(false)), btn("Import", () => go(true), { kind: "primary" })] });
  dir.focus();
}

/** "Why won't it start?": `paddock doctor <site>` with the offered fixes. */
export async function whyDialog(site: string) {
  const list = h("div", {});
  dialog({ title: `Why won't ${site} start?`, body: list, wide: true });
  const paint = async () => {
    try {
      invalidate();
      const report = await json(["doctor", site]);
      list.replaceChildren(listCard(...toArray(report.checks).map((c) => listRow({
        icon: c.status === "pass" ? "check" : "alert", tone: c.status === "pass" ? "ok" : c.status === "fail" ? "bad" : "warn",
        title: c.title, desc: c.detail,
        trailing: c.fix?.command ? [btn(c.fix.label || "Fix", async () => { try { await runFix(c.fix.command, !!c.fix.sudo, !!c.fix.placeholder); toast("Done"); await paint(); } catch (e) { toast(friendly(e).message, "bad"); } }, { small: true, kind: "soft", icon: "wrench", title: c.fix.command })] : [],
      }))));
    } catch (e) { list.replaceChildren(note("bad", "alert", friendly(e).message)); }
  };
  await paint();
}

const resetAsk = (site: string) => confirmDialog({ title: `Reset ${site}'s database?`, message: "A snapshot is saved first, then every table is dropped and reseeded. Only local databases can be reset.", confirm: "Snapshot and reset", danger: true });

/** The buttons in a site's drawer, plus its `[actions]` from paddock.toml. */
export async function repoSection(s: Row): Promise<Node> {
  const go = (verb: string, title: string, ...extra: string[]) => () => repoRun(["repo", verb, s.name, ...extra], `${title} ${s.name}`);
  let actions: Row[] = [];
  try { actions = toArray((await json(["repo", "actions", s.name])).actions); } catch { /* no paddock.toml, or a broken one: Doctor says */ }
  return h("div", { class: "grid", "data-repo": s.name },
    h("div", { class: "toolbar", style: "margin:0;flex-wrap:wrap", role: "group", "aria-label": "Project commands" },
      btn("Start", go("start", "Start"), { icon: "play", small: true }),
      btn("Stop", go("stop", "Stop"), { icon: "stop", small: true }),
      btn("Update", go("update", "Update"), { icon: "refresh", small: true, title: "git pull, install, migrate, restart" }),
      btn("Set up", go("setup", "Set up", "--no-open"), { icon: "wrench", small: true, title: "Runtimes, services, .env, dependencies, database, HTTPS" }),
      btn("Reset database", async () => { if (await resetAsk(s.name)) repoRun(["repo", "reset", s.name, "--yes"], `Reset ${s.name}`); }, { small: true, kind: "ghost" }),
      btn("Why won't it start?", () => whyDialog(s.name), { small: true, kind: "ghost" })),
    actions.length ? h("div", { class: "toolbar", style: "margin:0;flex-wrap:wrap", role: "group", "aria-label": "Custom actions" },
      ...actions.map((a) => btn(a.name, () => repoRun(["repo", "action", a.name, s.name], `${a.name} on ${s.name}`), { small: true, kind: "soft", icon: "bolt", title: a.command }))) : null);
}

/** Start/stop every site in a project. */
export const projectButtons = (name: string) => h("div", { class: "toolbar", style: "margin:0" },
  btn("Start all", () => repoRun(["repo", "start", "--project", name], `Start ${name}`), { icon: "play", kind: "primary", small: true }),
  btn("Stop all", () => repoRun(["repo", "stop", "--project", name], `Stop ${name}`), { icon: "stop", small: true }));
