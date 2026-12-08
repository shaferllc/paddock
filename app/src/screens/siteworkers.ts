/* Custom supervised workers and the Stripe webhook listener: everything is `paddock worker`.
 * A paddock.toml command goes through the same trust prompt as repo actions (repoRun). */
import { h, btn, pill, toggle, input, field, dialog, confirmDialog, toast, listRow, listCard, type Tone } from "../lib/dom";
import { json, run, toArray, type Row } from "../lib/api";
import { repoRun } from "../lib/repo";
import { pre, type DAct } from "../lib/ui";

const state = (w: Row): [string, Tone] => w.running ? ["running", "ok"] : w.needs_approval ? ["needs approval", "warn"] : w.on ? ["starting", "warn"] : ["off", "dim"];

async function logs(site: string, name: string) {
  const view = pre("Loading…");
  const d = dialog({ title: `${name} log`, wide: true, body: view, actions: [btn("Close", () => d.close(), { kind: "primary" })] });
  view.textContent = (await run(["worker", "logs", site, name, "--lines", "200"])) || "Nothing logged yet.";
}

function addDialog(site: string, dact: DAct) {
  const name = input({ aria: "Worker name", placeholder: "ssr", mono: true });
  const command = input({ aria: "Command", placeholder: "php artisan inertia:start-ssr", mono: true });
  const d = dialog({ title: "Add a worker", sub: "Runs in the project folder and restarts if it exits.",
    body: h("div", { class: "grid" }, field("Name", name, "a-z, 0-9, - and _"), field("Command", command)),
    actions: [btn("Cancel", () => d.close(), { kind: "ghost" }), btn("Add", () => {
      const n = name.value.trim(), c = command.value.trim();
      if (!n || !c) { toast("Enter a name and a command.", "bad"); return; }
      d.close();
      dact(() => run(["worker", "add", site, n, "--", c]), "Worker added");
    }, { kind: "primary" })] });
  name.focus();
}

export async function workersBlock(s: Row, dact: DAct): Promise<Node> {
  const workers = toArray((await json(["worker", "list", s.name])).workers);
  const rows: Node[] = workers.map((w) => {
    const [label, tone] = state(w);
    const fromRepo = w.source === "paddock.toml";
    return listRow({ icon: "bolt", tone: w.running ? "ok" : undefined, title: w.name, badge: pill(label, tone, true),
      desc: `${w.detail ?? w.command}  ·  from ${w.source}`,
      trailing: [
        ...(w.on ? [btn("Restart", () => fromRepo ? repoRun(["worker", "restart", s.name, w.name], `Restart ${w.name}`) : dact(() => run(["worker", "restart", s.name, w.name]), "Restarted"), { small: true, icon: "refresh" })] : []),
        btn("Log", () => logs(s.name, w.name), { small: true, icon: "terminal", aria: `${w.name} log` }),
        ...(fromRepo ? [] : [btn(null, async () => { if (await confirmDialog({ title: `Remove ${w.name}?`, message: "The worker is stopped and forgotten.", confirm: "Remove", danger: true })) dact(() => run(["worker", "remove", s.name, w.name]), "Removed"); }, { small: true, kind: "ghost", icon: "trash", aria: `Remove ${w.name}` })]),
        toggle(!!w.on, `Worker ${w.name}`, (v) => v && fromRepo ? repoRun(["worker", "on", s.name, w.name], `Start ${w.name}`) : dact(() => run(["worker", v ? "on" : "off", s.name, w.name]), v ? "Worker started" : "Worker stopped")),
      ] });
  });
  return h("div", { class: "grid" },
    rows.length ? listCard(...rows) : h("p", { class: "dim" }, "No workers. Add one here, or under [workers] in paddock.toml."),
    h("div", { class: "toolbar", style: "margin:0" },
      btn("Add worker", () => addDialog(s.name, dact), { small: true, icon: "plus" }),
      ...(workers.some((w) => w.source === "stripe") ? [] : [btn("Listen for Stripe webhooks", () => dact(() => run(["worker", "stripe", s.name]), "Stripe listener started"), { small: true, icon: "bolt", title: "stripe listen, forwarding to /stripe/webhook" })])));
}
