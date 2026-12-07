import { h, btn, dialog, confirmDialog, field, input, select, toggle, advanced, copy, toast, tabs, type Kid } from "./dom";
import { icon } from "./icons";
import { json, run, stream, pickFolder, openPath, toArray, friendly, IN_TAURI, type Row } from "./api";
import { act, app } from "./ctx";
import { APP_NAME } from "./brand";

/* The "New site" wizard: pick a stack, name it, watch it get built. Everything it does is
 * `paddock new` (streamed), so the CLI and the app can never disagree about the recipe. */

interface StackDef { id: string; title: string; group: string; ico: string; desc: string; php?: boolean; db?: "any" | "mysql" | "server"; kit?: boolean }
const t = (group: string, id: string, title: string, ico: string, desc: string, more: Partial<StackDef> = {}): StackDef => ({ id, title, group, ico, desc, ...more });
export const STACKS: StackDef[] = [
  t("PHP", "laravel", "Laravel", "layers", "The full-featured PHP framework.", { php: true, db: "any" }),
  t("PHP", "laravel", "Laravel with starter kit", "sparkle", "Sign-in and a dashboard in React, Vue or Livewire.", { php: true, db: "any", kit: true }),
  t("PHP", "symfony", "Symfony", "php", "The official Symfony skeleton.", { php: true }),
  t("PHP", "wordpress", "WordPress", "pen", "A fresh WordPress with its own database, ready for the setup screen.", { php: true, db: "mysql" }),
  t("PHP", "bedrock", "Bedrock", "box", "WordPress managed with Composer, by Roots.", { php: true, db: "mysql" }),
  t("PHP", "php", "PHP", "php", "A plain PHP site. One index.php and you are running.", { php: true, db: "any" }),
  t("JavaScript", "nextjs", "Next.js", "node", "React with server rendering, via create-next-app."),
  t("JavaScript", "nuxt", "Nuxt", "node", "The Vue framework, via create-nuxt."),
  t("JavaScript", "sveltekit", "SvelteKit", "node", "Svelte's app framework, via sv create."),
  t("JavaScript", "astro", "Astro", "rocket", "Content-first sites, via create-astro."),
  t("JavaScript", "vite-react", "Vite + React", "bolt", "A React app with TypeScript, via create-vite."),
  t("JavaScript", "nestjs", "NestJS", "cpu", "Structured Node APIs, via the Nest CLI."),
  t("JavaScript", "node", "Node / Vite", "node", "A small Node project, or a Vite app with React or Vue."),
  t("Python, Ruby and Elixir", "django", "Django", "layers", "Django in its own virtualenv."),
  t("Python, Ruby and Elixir", "fastapi", "FastAPI", "bolt", "A typed Python API, via fastapi-new."),
  t("Python, Ruby and Elixir", "flask", "Flask", "file", "A minimal Python web app in its own virtualenv."),
  t("Python, Ruby and Elixir", "rails", "Ruby on Rails", "route", "The official rails new.", { db: "any" }),
  t("Python, Ruby and Elixir", "phoenix", "Phoenix", "sparkle", "The Elixir framework, via mix phx.new."),
  t("Go, Rust and .NET", "go", "Go API", "cpu", "A tiny JSON API with the standard library."),
  t("Go, Rust and .NET", "axum", "Rust (Axum)", "cog", "A small Axum web server."),
  t("Go, Rust and .NET", "dotnet", ".NET", "box", "ASP.NET Core, via dotnet new web."),
  t("Go, Rust and .NET", "laravel-go", "Laravel Go", "bolt", "Laravel's patterns, written in Go. Builds to one fast program.", { db: "server" }),
  t("Go, Rust and .NET", "laravel-rust", "Laravel Rust", "cog", "Laravel's patterns, written in Rust. Built for speed and safety.", { db: "server" }),
  t("Static", "static", "Static site", "file", "Plain HTML, CSS and JavaScript. Nothing to build."),
];
const ENGINE: Record<string, string> = { postgres: "PostgreSQL", mysql: "MySQL", mariadb: "MariaDB" };
const NAME_RE = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?$/;
/** `My Cool App!` -> `my-cool-app` */
export const suggestName = (s: string) => s.toLowerCase().trim().replace(/[\s_.]+/g, "-").replace(/[^a-z0-9-]/g, "").replace(/-+/g, "-").replace(/^-|-$/g, "").slice(0, 63);

interface State { kit: boolean; stack: string; name: string; dir: string; php: string; db: string; starter: string; secure: boolean }
type Step = { id: string; label: string; state: "todo" | "work" | "ok" | "bad"; note?: string };

/** `stack`: skip the picker and start on that stack (Back becomes Cancel). `confirm`: ask before creating.
 *  `after`: the screen to land on once a created site's dialog closes. `onLinked`: called with the site name after "Use an existing folder". */
export interface NewSiteOpts { stack?: string; confirm?: boolean; after?: string; onLinked?: (name: string) => void }
export function openNewSite(mode: "new" | "existing" = "new", opts: NewSiteOpts = {}) {
  const S: State = { kit: false, stack: opts.stack ?? "laravel", name: "", dir: "", php: "", db: "", starter: "none", secure: true };
  const body = h("div", { class: "grid" });
  const foot = h("footer", { class: "dlg-foot" });
  let cleanup: (() => void)[] = [];
  let created = false;
  const d = dialog({ title: "New site", sub: "", body, wide: true, onclose: () => { cleanup.forEach((f) => f()); if (created) app.go(opts.after ?? "sites"); } });
  d.el.append(foot);
  const head = d.el.querySelector(".dlg-head > div") as HTMLElement;
  const setHead = (title: string, sub: string) => head.replaceChildren(h("h2", {}, title), h("p", { class: "sub" }, sub));
  const setFoot = (...k: Kid[]) => foot.replaceChildren(...(k.flat() as Node[]).filter(Boolean));
  const modeTabs = (cur: "new" | "existing") => tabs([{ id: "new", label: "Create new" }, { id: "existing", label: "Use an existing folder" }], cur, (id) => (id === "new" ? showPick() : showExisting()));

  // Loaded once: what the machine has, so choices are in plain words with sensible defaults.
  let svcs: Row[] = [], phps: Row[] = [];
  const ready = Promise.all([
    json("services").then(toArray).then((l) => { svcs = l.filter((s) => (s.running || s.external) && ["postgres", "mysql", "mariadb"].includes(s.engine)); }).catch(() => {}),
    json("php").then(toArray).then((l) => { phps = l; }).catch(() => {}),
  ]);
  const def = () => STACKS.find((s) => s.id === S.stack && !!s.kit === S.kit)!;
  const flags = () => ["--stack", S.stack, ...(S.starter !== "none" ? ["--starter", S.starter] : []), ...(S.php && def().php ? ["--php", S.php] : []), ...(S.db && def().db ? ["--db", S.db] : []), ...(S.dir ? ["--dir", S.dir] : []), ...(S.secure ? [] : ["--no-secure"])];

  /* ---------------- step 1: choose ---------------- */
  function showPick() {
    setHead("New site", "What are you building? You can change your mind later.");
    const gallery = h("div", { class: "grid", role: "group", "aria-label": "Site type" });
    const card = (s: StackDef) => h("button", { type: "button", class: "stack-card", "aria-pressed": String(def() === s), onclick: () => { S.stack = s.id; S.kit = !!s.kit; S.starter = s.kit ? "react" : "none"; S.db = ""; S.php = ""; showForm(); } },
      h("span", { class: "stack-ico" }, icon(s.ico, 22)), h("span", { class: "stack-txt" }, h("b", {}, s.title), h("small", {}, s.desc)), h("span", { class: "stack-go" }, icon("chevron", 15)));
    const paint = (q: string) => {
      const found = STACKS.filter((s) => `${s.title} ${s.group} ${s.id} ${s.desc}`.toLowerCase().includes(q.trim().toLowerCase()));
      const groups = [...new Set(found.map((s) => s.group))].map((g) => h("section", { class: "grid", style: "gap:8px", "aria-label": g }, h("h3", { class: "stack-group" }, g), h("div", { class: "stack-grid" }, found.filter((s) => s.group === g).map(card))));
      gallery.replaceChildren(...(groups.length ? groups : [h("p", { class: "dim", role: "status" }, "No template matches that.")]));
    };
    paint("");
    body.replaceChildren(modeTabs("new"), input({ aria: "Search templates", placeholder: "Search templates", oninput: paint }), gallery);
    setFoot(btn("Cancel", () => d.close(), { kind: "ghost" }));
  }

  /* ---------------- step 2: details ---------------- */
  function showForm() {
    const st = def();
    setHead(`New ${st.title} site`, "Just a name. Everything else is already filled in.");
    const status = h("div", { class: "grid", "aria-live": "polite" });
    const nameIn = input({ aria: "Site name", placeholder: "my-new-site", value: S.name, oninput: (v) => { S.name = v.trim(); hint(); schedule(); } });
    const nameHint = h("span", { class: "hint" });
    const nameField = h("label", { class: "field" }, h("span", { class: "label" }, "Name"), nameIn, nameHint);
    const hint = () => {
      const n = S.name || "my-new-site";
      if (S.name && !NAME_RE.test(S.name)) {
        const fix = suggestName(S.name);
        nameHint.replaceChildren("Use lowercase letters, numbers and hyphens. ", fix ? h("button", { type: "button", class: "link", onclick: (e: Event) => { e.preventDefault(); nameIn.value = fix; S.name = fix; hint(); schedule(); } }, `Use "${fix}"`) : "");
        nameHint.classList.add("bad");
      } else { nameHint.classList.remove("bad"); nameHint.textContent = `It will open at ${S.secure ? "https" : "http"}://${n}.test`; }
    };
    const dirIn = input({ aria: "Folder", mono: true, value: S.dir, placeholder: "Loading...", oninput: (v) => { S.dir = v.trim(); schedule(); } });
    const dirHint = h("span", { class: "hint" }, "A new folder with the site's name is made inside this one.");
    const dirField = h("label", { class: "field" }, h("span", { class: "label" }, "Where to put it"),
      h("div", { class: "input-row" }, dirIn, btn("Choose...", async () => { try { const p = await pickFolder(S.dir); if (p) { dirIn.value = p; S.dir = p; schedule(); } } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "folder", title: IN_TAURI ? "Pick a folder" : "Pick a folder (preview)" })), dirHint);

    const fields: Node[] = [nameField, dirField];
    if (S.stack === "laravel" || S.stack === "node") {
      const opts = S.stack === "laravel"
        ? [...(S.kit ? [] : [{ value: "none", label: "Plain Laravel (no starter kit)" }]), { value: "react", label: "React starter kit" }, { value: "vue", label: "Vue starter kit" }, { value: "livewire", label: "Livewire starter kit" }]
        : [{ value: "none", label: "A small Node server" }, { value: "react", label: "React app (Vite)" }, { value: "vue", label: "Vue app (Vite)" }];
      fields.push(field("Starting point", select({ aria: "Starting point", options: opts, value: S.starter, onchange: (v) => { S.starter = v; schedule(); } })));
    }
    const row: Node[] = [];
    if (st.php) {
      const def8 = phps.find((p) => p.default)?.version ?? phps[0]?.version;
      row.push(field("PHP version", select({ aria: "PHP version", value: S.php, options: [{ value: "", label: def8 ? `Your default (PHP ${def8})` : "Your default" }, ...phps.map((p) => ({ value: p.version, label: `PHP ${p.version}` }))], onchange: (v) => { S.php = v; schedule(); } })));
    }
    if (st.db) {
      const engines = [...new Map(svcs.filter((s) => st.db !== "mysql" || s.engine !== "postgres").map((s) => [s.engine, s])).values()];
      const opts = [...engines.map((s) => ({ value: s.engine, label: `${ENGINE[s.engine] ?? s.engine} (${s.name})` })),
        ...(st.db === "any" ? [{ value: "sqlite", label: "A simple file (SQLite)" }] : []), ...(st.db !== "mysql" ? [{ value: "none", label: "No database" }] : [])];
      if (!S.db) S.db = engines.length === 1 ? engines[0].engine : st.db === "mysql" ? (engines[0]?.engine ?? "") : st.db === "server" ? "none" : "sqlite";
      row.push(field("Database", opts.length ? select({ aria: "Database", value: S.db, options: opts, onchange: (v) => { S.db = v; schedule(); } }) : h("div", { class: "hint" }, "None running yet."),
        engines.length ? "Made for you and wired into the site's settings." : st.db === "mysql" ? "WordPress needs MySQL or MariaDB. Start one in Services first." : "No database service is running. Start one in Services to use it here."));
    }
    if (row.length) fields.push(h("div", { class: "form-row" }, ...row));
    fields.push(advanced("More options", h("div", { class: "row-trail", style: "justify-content:space-between" }, h("span", {}, "Use HTTPS (recommended)"), toggle(S.secure, "Use HTTPS", (v) => { S.secure = v; hint(); schedule(); }))));

    body.replaceChildren(...fields, status);
    hint();

    const create = btn("Create site", async () => {
      if (opts.confirm && !(await confirmDialog({ title: `Create ${S.name}?`, confirm: `Create ${S.name}`,
        message: `This downloads WordPress into ${S.dir}/${S.name}, creates a database${ENGINE[S.db] ? ` on ${ENGINE[S.db]}` : ""}, and serves it at ${S.secure ? "https" : "http"}://${S.name}.test. Nothing outside that folder changes. WordPress's own setup screen asks for the admin user and password the first time you open the site.` }))) return;
      start();
    }, { kind: "primary", icon: "plus", disabled: true });
    setFoot(opts.stack ? btn("Cancel", () => d.close(), { kind: "ghost" }) : btn("Back", () => showPick(), { kind: "ghost", icon: "arrow" }), create);
    if (!opts.stack) foot.querySelector(".btn:first-child .ico")?.setAttribute("style", "transform:scaleX(-1)");

    let tok = 0, timer = 0;
    const schedule = () => { create.disabled = true; clearTimeout(timer); timer = window.setTimeout(probe, 220); };
    const probe = async () => {
      const my = ++tok;
      if (S.name && !NAME_RE.test(S.name)) { status.replaceChildren(); create.disabled = true; return; }
      let plan: Row;
      try { plan = await json(["new", S.name || "my-new-site", ...flags(), "--dry-run"]); }
      catch (e) { if (my !== tok) return; status.replaceChildren(note("bad", "alert", friendly(e).message)); create.disabled = true; return; }
      if (my !== tok) return;
      if (!S.dir) { S.dir = plan.defaults?.dir ?? ""; dirIn.value = S.dir; dirIn.placeholder = ""; }
      const kids: Kid[] = [];
      if (plan.missing?.length) kids.push(missingNote(plan.missing, probe));
      for (const n of plan.notes ?? []) kids.push(note("info", "info", n));
      if (!plan.missing?.length) kids.push(h("div", { class: "preview" }, h("b", {}, "What happens"), h("ol", {}, (plan.steps as Row[]).map((s) => h("li", {}, s.label, s.cmd ? h("code", { class: "step-cmd" }, s.cmd) : null)))));
      status.replaceChildren(...(kids.flat() as Node[]));
      create.disabled = !S.name || !!plan.missing?.length;
    };
    ready.then(() => { if (!S.db && st.db) { /* defaults were set while building the form */ } probe(); });
    nameIn.focus();
  }

  /* ---------------- step 3: progress ---------------- */
  let steps: Step[] = [], log: string[] = [], failure: Row | null = null, finalPlan: Row | null = null;
  function start(from?: string) {
    steps = []; log = []; failure = null;
    setHead(`Creating ${S.name}`, "This can take a minute. You can keep using other apps.");
    const list = h("ol", { class: "prog", "aria-label": "Progress" });
    const logEl = h("pre", { class: "logbox", tabindex: "0", "aria-label": "Details" });
    const paint = () => list.replaceChildren(...steps.map((s) => h("li", { class: s.state }, h("span", { class: "tick", role: "img", "aria-label": { todo: "Waiting", work: "Working", ok: "Done", bad: "Failed" }[s.state] }, s.state === "ok" ? icon("check", 13) : s.state === "bad" ? icon("x", 13) : null),
      h("div", {}, h("b", {}, s.label), s.note ? h("small", {}, s.note) : null))));
    const errBox = h("div", { class: "grid" });
    body.replaceChildren(list, errBox, h("details", { class: "log-det" }, h("summary", {}, "Show details"), logEl));
    setFoot(btn("Hide", () => d.close(), { kind: "ghost" }), btn("Working...", () => {}, { kind: "primary", disabled: true, busy: true }));
    const mark = (id: string, state: Step["state"], note?: string) => { const s = steps.find((x) => x.id === id); if (s) { s.state = state; if (note !== undefined) s.note = note; } paint(); };
    const push = (l: string) => { log.push(l); logEl.textContent = log.join("\n"); logEl.scrollTop = logEl.scrollHeight; };
    const onEvent = (e: Row) => {
      switch (e.event) {
        case "plan": finalPlan = e; steps = (e.steps as Row[]).map((s) => ({ id: s.id, label: s.label, state: "todo" as const })); paint(); break;
        case "start": { const cmd = (finalPlan?.steps as Row[] | undefined)?.find((s) => s.id === e.id)?.cmd; if (cmd) push(`$ ${cmd}`); mark(e.id, "work"); } break;
        case "output": push(e.line); { const s = steps.find((x) => x.id === e.id); if (s && s.state === "work") { s.note = String(e.line).slice(0, 90); paint(); } } break;
        case "done": mark(e.id, "ok", ""); break;
        case "fail": failure = e; if (e.id) mark(e.id, "bad", ""); break;
        case "finished": finalPlan = { ...finalPlan, ...e }; break;
        case "stderr": case "raw": push(e.line); break;
      }
    };
    const args = ["new", S.name, ...flags(), "--no-open", "--json", ...(from && from !== "create" ? ["--from", from] : [])];
    stream(args, onEvent).then((code) => {
      if (code === 0 && !failure) { created = true; showDone(); return; }
      failure ??= { event: "fail", message: log.slice(-3).join("\n") || "It stopped before it could say why.", completed: steps.filter((s) => s.state === "ok").map((s) => s.id), remaining: [] };
      showFail(errBox);
    }).catch((e) => { failure = { message: friendly(e).message }; showFail(errBox); });
  }

  function showFail(errBox: HTMLElement) {
    const f = failure!;
    const first = String(f.message ?? "").split("\n")[0];
    const done = (f.completed as string[] | undefined)?.map((id) => steps.find((s) => s.id === id)?.label).filter(Boolean) ?? [];
    const preflight = f.stage === "preflight";
    setHead(preflight ? "One thing first" : "That didn't finish", preflight ? "A tool is missing. Once it's installed, try again." : f.label ? `It stopped at: ${f.label}` : "Nothing was lost. You can try again.");
    errBox.replaceChildren(...[
      f.missing?.length ? missingNote(f.missing, () => start()) : note("bad", "alert", h("span", { style: "white-space:pre-line" }, String(f.message ?? first).trim() || "Something went wrong.")),
      f.hint ? note("info", "info", f.hint) : null,
      done.length ? h("p", { class: "dim", style: "font-size:12.5px" }, `Already done: ${done.join(", ")}.`) : null,
      f.dir && !preflight ? h("p", { class: "dim", style: "font-size:12.5px" }, f.removed_empty_dir ? "The unfinished folder it created was removed." : `Your files are still in ${f.dir}. Nothing was deleted.`) : null].filter(Boolean) as Node[]);
    errBox.closest("dialog")?.querySelector<HTMLDetailsElement>(".log-det")?.setAttribute("open", "");
    const detail = () => [`${APP_NAME}: new site failed`, `site: ${S.name} (${S.stack})`, `step: ${f.id ?? "-"} ${f.label ?? ""}`, `message: ${f.message}`, f.hint ? `hint: ${f.hint}` : "", `completed: ${(f.completed ?? []).join(", ") || "-"}`, `not run: ${(f.remaining ?? []).join(", ") || "-"}`, "", "Output:", ...log].filter((l) => l !== "").join("\n");
    setFoot(btn("Back to details", () => showForm(), { kind: "ghost" }), btn("Copy details", () => copy(detail(), "Details copied"), { icon: "copy" }),
      btn("Try again", () => start(preflight || f.removed_empty_dir ? undefined : f.id), { kind: "primary", icon: "refresh" }));
  }

  /* ---------------- success ---------------- */
  function showDone() {
    const p = finalPlan ?? {};
    const url = p.url ?? `${S.secure ? "https" : "http"}://${S.name}.test`;
    setHead("You're live", "");
    body.replaceChildren(h("div", { class: "success" },
      h("div", { class: "success-ico" }, icon("rocket", 34)),
      h("h3", {}, `${S.name} is ready`),
      h("p", {}, "Your new site is running, has its own address, and is already set up."),
      h("div", { class: "cmd-block" }, h("code", {}, url), btn("Copy", () => copy(url, "Address copied"), { small: true, icon: "copy" })),
      h("div", { class: "row-actions" },
        btn("Open site", () => act(() => run(["open", S.name]), undefined, { reload: false }), { kind: "primary", big: true, icon: "external" }),
        btn("Open in editor", () => openPath("editor", p.dir).catch((e) => toast(friendly(e).message, "bad")), { icon: "terminal" }),
        btn("Open folder", () => openPath("folder", p.dir).catch((e) => toast(friendly(e).message, "bad")), { icon: "folder" }),
        opts.after ? btn("Manage it here", () => d.close(), { icon: "pen" }) : null)));
    setFoot(btn("Create another", () => { S.name = ""; showPick(); }, { kind: "ghost", icon: "plus" }), btn("Done", () => d.close(), { kind: "primary" }));
  }

  /* ---------------- existing folder ---------------- */
  function showExisting() {
    setHead("Use an existing folder", "Pick the folder where your project already lives.");
    const path = input({ aria: "Project folder", placeholder: "/Users/you/Projects/my-app", mono: true });
    const name = input({ aria: "Site name", placeholder: "Uses the folder name" });
    let park = false;
    const submit = async () => {
      const pth = path.value.trim();
      if (!pth) { toast("Choose a folder first.", "bad"); path.focus(); return; }
      const ok = park ? await act(() => run(["park", pth]), "Folder added. Each project inside is now a site.")
        : await act(() => run(["link", pth, ...(name.value.trim() ? ["--name", name.value.trim()] : [])]), "Site added");
      if (ok) { d.close(); const n = suggestName(name.value.trim() || pth.split("/").filter(Boolean).pop() || ""); if (!park && n) opts.onLinked?.(n); }
    };
    path.addEventListener("keydown", (e) => { if (e.key === "Enter") submit(); });
    body.replaceChildren(modeTabs("existing"),
      h("label", { class: "field" }, h("span", { class: "label" }, "Project folder"),
        h("div", { class: "input-row" }, path, btn("Choose...", async () => { try { const p = await pickFolder(); if (p) path.value = p; } catch (e) { toast(friendly(e).message, "bad"); } }, { icon: "folder" })),
        h("span", { class: "hint" }, IN_TAURI ? "Tip: you can also drag a folder from Finder onto this window." : "Paste the full path of the folder.")),
      advanced("More options", field("Site name", name, "Your site opens at this name followed by .test."),
        h("div", { class: "row-trail", style: "justify-content:space-between" }, h("span", {}, "This folder holds many projects"), toggle(false, "Treat each folder inside as its own site", (v) => { park = v; }))));
    setFoot(btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Add site", submit, { kind: "primary" }));
    path.focus();
    if (IN_TAURI) import("@tauri-apps/api/webview").then((m) => m.getCurrentWebview().onDragDropEvent((e) => { if (e.payload.type === "drop" && e.payload.paths[0]) path.value = e.payload.paths[0]; }).then((un) => cleanup.push(un))).catch(() => {});
  }

  if (mode === "existing") showExisting(); else if (opts.stack) showForm(); else showPick();
  return d;
}

/** A small inline callout. */
export function note(tone: "bad" | "warn" | "info" | "ok", ico: string, text: Kid) {
  return h("div", { class: `note ${tone}`, role: tone === "bad" ? "alert" : "status" }, icon(ico, 16), h("div", {}, text));
}

/** "You need X first": friendly, with the exact command to copy and a re-check button. */
export function missingNote(missing: Row[], recheck: () => unknown) {
  return h("div", { class: "note warn", role: "status" }, icon("wrench", 16), h("div", { class: "grid", style: "gap:8px;flex:1" },
    h("b", {}, missing.length === 1 ? "One tool is needed first" : "A few tools are needed first"),
    ...missing.map((m) => h("div", { class: "grid", style: "gap:4px" },
      h("span", {}, h("b", {}, m.tool), m.why ? ` is needed: it ${m.why}` : ""),
      h("div", { class: "cmd-block" }, h("code", {}, String(m.install).split("   ")[0]), btn("Copy", () => copy(String(m.install).split("   ")[0], "Command copied"), { small: true, icon: "copy" })))),
    h("div", {}, btn("I've installed it, check again", () => recheck(), { small: true, icon: "refresh" }))));
}
