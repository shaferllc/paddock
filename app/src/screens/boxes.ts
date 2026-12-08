/* Boxes: disposable, isolated copies of a site where a coding agent can work. Everything shown from
 * inside a box (diff, logs) is untrusted text; it only ever goes into the DOM as text. */
import { h, btn, pill, select, input, field, card, empty, dialog, confirmDialog, copy, heroHead, listRow, listCard, mono, toast } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import type { Screen } from "../lib/types";

const NET: Record<string, string> = { off: "No network", allow: "Allow-list", open: "Open internet" };

const by = (c: unknown) => !c ? "made by you" : String(c).startsWith("agent:") ? `made by an agent (${String(c).slice(6)})` : "made over the API";

async function boxesScreen(): Promise<Node> {
  const boxes = toArray(((await json(["box", "list"])) as Row).boxes);
  const add = btn("New box", () => createDialog(), { kind: "primary", icon: "plus", big: true });
  const row = (b: Row) => listRow({
    icon: h("div", { class: `row-ico ${b.running ? "on" : ""}` }, icon("box", 18)),
    title: b.name,
    badge: pill(NET[b.net] ?? b.net, b.net === "open" ? "warn" : "info"),
    desc: [b.running ? "running" : "stopped", by(b.creator), b.running && b.port ? `127.0.0.1:${b.port}` : null, toArray(b.sessions).length ? `agents: ${b.sessions.join(", ")}` : null].filter(Boolean).join("  ·  "),
    label: b.name,
    go: () => boxDialog(b),
  });
  return h("div", {},
    heroHead("box", "Boxes", "A throwaway, isolated copy of a site for a coding agent. Keep its work as a branch, or discard it.", add),
    boxes.length ? listCard(...boxes.map(row))
      : card(empty("box", "No boxes yet", "A box gets a copy of the code and database and cannot see your other files or services. Needs Docker, OrbStack or Podman.", btn("New box", () => createDialog(), { kind: "primary", icon: "plus" }))));
}

async function createDialog() {
  const sites = toArray(await json("sites").catch(() => [])).filter((s) => s.source !== "proxy");
  const site = select({ aria: "Site", options: [...sites.map((s) => ({ value: String(s.name), label: String(s.name) })), { value: "", label: "Empty box (no site)" }], onchange: () => paint() });
  const task = input({ aria: "Task", placeholder: "fix-checkout", mono: true });
  const net = select({ aria: "Network", options: [{ value: "allow", label: "Allow-list: package registries and model APIs" }, { value: "off", label: "No network" }, { value: "open", label: "Open internet (never your Mac or local network)" }] });
  const db = select({ aria: "Database", options: [{ value: "copy", label: "A copy with passwords, tokens and emails redacted" }, { value: "raw", label: "An exact copy, including real data" }, { value: "none", label: "No database" }] });
  const runtime = select({ aria: "Runtime", options: ["base", "php", "node", "python", "ruby", "go", "rust"] });
  const agent = select({ aria: "Agent", options: [{ value: "", label: "None (install it yourself)" }, { value: "claude", label: "Claude Code" }, { value: "codex", label: "Codex" }] });
  const engine = select({ aria: "Engine", options: [{ value: "", label: "Default" }, { value: "docker", label: "Docker or OrbStack" }, { value: "podman", label: "Podman" }] });
  const dbField = field("Database", db), runtimeField = field("Runtime", runtime);
  // "" is the empty box.
  const paint = () => { dbField.style.display = site.value ? "" : "none"; runtimeField.style.display = site.value ? "none" : ""; };
  const create = async () => {
    const t = task.value.trim();
    if (!t) { task.focus(); return; }
    const args = ["box", "create", `--net=${net.value}`, ...(agent.value ? [`--agent=${agent.value}`] : []), ...(engine.value ? [`--backend=${engine.value}`] : []),
      ...(site.value ? [`--db=${db.value}`, "--site-only", "--", site.value, t] : ["--empty", `--runtime=${runtime.value}`, "--", t])];
    d.close();
    toast("Building the box. The first one for a runtime takes a few minutes.");
    await act(() => run(args), "Box is up");
  };
  const d = dialog({ title: "New box", sub: "Secrets in .env are left out. Nothing of your Mac is mounted.",
    body: h("div", { class: "grid" }, field("Site", site), field("Task", task), field("Network", net), dbField, runtimeField, field("Agent", agent), field("Engine", engine)),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Create", create, { kind: "primary" })] });
  paint();
}

/* An empty box has no repository: its work goes to a folder that doesn't exist yet. */
function exportDialog(name: string) {
  const to = input({ aria: "New folder", placeholder: `~/Sites/${name.replace("empty--", "")}`, mono: true });
  const save = async () => {
    const path = to.value.trim();
    if (!/^(\/|~\/)/.test(path)) { toast("Give a full path, such as ~/Sites/name", "bad"); to.focus(); return; }
    if (await act(() => run(["box", "keep", name, `--to=${path}`]), `Saved to ${path}`)) d.close();
  };
  const d = dialog({ title: `Save ${name}`, sub: "A new folder. Nothing existing is overwritten. Read the code before you run it.",
    body: h("div", { class: "grid" }, field("New folder", to)),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Save", save, { kind: "primary" })] });
}

function textDialog(title: string, sub: string, text: string) {
  dialog({ title, sub, wide: true, body: h("pre", { class: "mono", style: "max-height:60vh;overflow:auto;white-space:pre-wrap" }, text || "Nothing yet.") });
}

async function showDiff(name: string) {
  try {
    const r = (await json(["box", "diff", name])) as Row;
    const notes = [
      toArray(r.review).length ? `Read before running anything from the branch: ${r.review.join(", ")}` : "",
      ...toArray(r.warnings).map(String),
      r.truncated ? "The diff is cut off; run `paddock box diff` to see all of it." : "",
    ].filter(Boolean);
    textDialog(`Changes in ${name}`, `${toArray(r.files).length} file(s)`, [...notes, "", String(r.patch ?? "")].join("\n").trim());
  } catch (e) { toast(friendly(e).message, "bad"); }
}

async function showLogs(name: string, gateway: boolean) {
  try {
    textDialog(gateway ? `Network activity of ${name}` : `Output of ${name}`, gateway ? "What the box tried to reach, and what was refused." : "The app's output.",
      await run(["box", "logs", name, ...(gateway ? ["--gateway"] : [])]));
  } catch (e) { toast(friendly(e).message, "bad"); }
}

function boxDialog(b: Row) {
  const name = String(b.name);
  const after = async (args: string[], done: string) => { if (await act(() => run(args), done)) d.close(); };
  const agentCmd = `paddock box agent ${name} --pass ANTHROPIC_API_KEY -- claude`;
  const d = dialog({ title: name, sub: `${NET[b.net] ?? b.net}  ·  ${b.empty ? "empty workspace" : `copy of ${b.root}`}  ·  ${by(b.creator)}`, body: h("div", { class: "grid" },
    listCard(
      listRow({ icon: "copy", title: "Start an agent", desc: agentCmd, go: () => copy(agentCmd, "Command copied") }),
      ...toArray(b.sessions).map((s) => listRow({ icon: "copy", title: `Attach to ${s}`, desc: `paddock box attach ${name} ${s}`, go: () => copy(`paddock box attach ${name} ${s}`, "Command copied") }))),
    listCard(
      listRow({ icon: "search", title: "Show changes", desc: "The diff against the moment the box was made.", go: () => showDiff(name) }),
      b.empty ? listRow({ icon: "check", title: "Save to a new folder", desc: "Writes the work to a folder you name. Nothing is overwritten.", go: () => exportDialog(name) })
        : listRow({ icon: "check", title: "Keep as a branch", desc: `Creates box/${name} in your repository. Nothing is merged or pushed.`, go: () => after(["box", "keep", name], `Saved as box/${name}`) }),
      listRow({ icon: "bug", title: "App output", go: () => showLogs(name, false) }),
      listRow({ icon: "route", title: "Network activity", go: () => showLogs(name, true) }),
      b.db ? listRow({ icon: "refresh", title: "Reset the database", desc: b.db.redacted ? "Back to the redacted copy it started with." : "Back to the copy it started with.", go: async () => { if (await confirmDialog({ title: "Reset the database?", message: "Everything the box changed in its database is lost.", confirm: "Reset", danger: true })) after(["box", "db-reset", name], "Database reset"); } }) : null),
    listCard(
      b.running ? listRow({ icon: "x", tone: "bad", title: "Stop now", desc: "Kills the box, its database and its network.", go: () => after(["box", "stop", name], `${name} stopped`) })
        : listRow({ icon: "play", title: "Start again", go: () => after(["box", "start", name], `${name} started`) }),
      listRow({ icon: "trash", tone: "bad", title: "Discard", desc: "Deletes the box and any work you did not keep.", go: async () => { if (await confirmDialog({ title: `Discard ${name}?`, message: "The box, its database and any work not kept as a branch are deleted. This can't be undone.", confirm: "Discard", danger: true })) after(["box", "discard", name, "--yes"], `${name} discarded`); } })),
    h("p", { class: "dim" }, "Credentials you pass to an agent can be read by everything in its box. Dumps, errors and mail from the box show under Debug as ", mono(name), ".")) });
}

export const boxScreens: Screen[] = [
  { id: "boxes", title: "Boxes", home: "boxes", icon: "box", keywords: "agent sandbox claude codex isolated container copy diff discard", render: boxesScreen },
];
