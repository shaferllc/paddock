/* The WordPress section of a site's Server tab: what Paddock found, what `wire` has put in place, and the
 * few things worth a button (wire, cron, import a dump, wp-admin, debug.log, a read-only wp box).
 * Only for WordPress sites. Everything that changes something asks first. */
import { h, btn, pill, toggle, input, card, dialog, confirmDialog, field, toast, copy, listRow, listCard, mono, type Tone } from "../lib/dom";
import { invalidate, json, run, openTool, openWpAdmin, pickDump, wpImport, wpRead, friendly, type Row } from "../lib/api";
import { pre, note, type DAct } from "../lib/ui";
import { app } from "../lib/ctx";

export const isWordPress = (s: Row) => /^WordPress/.test(s.framework ?? "");

const LAYOUT: Record<string, string> = { classic: "Classic", bedrock: "Bedrock", subfolder: "Core in wordpress/" };
const MULTI: Record<string, string> = { none: "Single site", subdomains: "Multisite (subdomains)", subdirectories: "Multisite (subdirectories)" };
const LIMIT_LABEL: Record<string, string> = { upload_max_filesize: "uploads", post_max_size: "post", memory_limit: "memory", max_execution_time: "seconds", max_input_vars: "input vars" };

/** The read-only wp-cli commands the box offers. Rust (`wp_read_args`) is the real gate; this is the friendly one. */
export const WP_READ_ONLY = ["plugin list", "theme list", "option get", "core version", "cron event list", "user list"];
export const wpAllowed = (line: string) => { const l = line.trim().replace(/\s+/g, " "); return WP_READ_ONLY.some((c) => l === c || l.startsWith(c + " ")); };

const WIRE: Record<string, { label: string; title: string; message: string; done: string }> = {
  database: { label: "Wire database", title: "Write the database settings?", done: "Database wired",
    message: "DB_HOST, DB_NAME, DB_USER and DB_PASSWORD from your running MySQL or MariaDB go into one marked block (Bedrock: .env). The file as it is now is saved under ~/.paddock/state first." },
  mail: { label: "Wire mail", title: "Send this site's mail to the catcher?", done: "Mail wired",
    message: "Installs a small mu-plugin (paddock.php) that points wp_mail() at the Paddock mail catcher. A file of that name that Paddock didn't write is left alone." },
  all: { label: "Wire everything", title: "Wire this site to Paddock?", done: "WordPress wired",
    message: "Writes the settings block (URLs, debug log, database), installs the mail mu-plugin, makes the site https, and turns WP's own cron off in favour of the Paddock scheduler. The file as it is now is saved under ~/.paddock/state first." },
};

/** `link`: add "Open in WordPress screen" (off inside that screen itself). */
export async function wordpressBlock(s: Row, dact: DAct, link = true): Promise<Node | null> {
  if (!isWordPress(s)) return null;
  const st = await json(["wp", "status", s.name]);
  const w = (st.wired ?? {}) as Record<string, boolean>;
  // The scheduler is the daemon's; if it can't say, the toggle still works and shows off.
  let cron = false;
  try { cron = !!(await json(["schedule", "status", s.name])).schedule?.enabled; } catch { /* optional */ }
  const bedrock = st.layout === "bedrock";
  const limits = (st.php_limits as Row[]).map((l) => `${LIMIT_LABEL[l.name] ?? l.name} ${l.value}`).join("  ·  ");
  const state = (on: boolean, yes = "wired", no = "not yet") => pill(on ? yes : no, on ? "ok" : "warn", true);

  const wire = (target: string) => async () => {
    const c = WIRE[target];
    if (!(await confirmDialog({ title: c.title, message: c.message, confirm: c.label }))) return;
    await dact(async () => {
      const r = await json(["wire", s.name, target, "--apply"]);
      invalidate(); // `wp status` is cached for a few seconds, and it just changed
      const warn = (r.notes as string[] | undefined)?.find((n) => /^WARNING/.test(n));
      if (warn) toast(warn.replace(/^WARNING:?\s*/, ""), "bad", 8000);
    }, c.done);
  };

  const setCron = async (on: boolean) => {
    const ok = await confirmDialog({ title: on ? "Run WordPress cron from the scheduler?" : "Stop the scheduler for this site?",
      message: on ? "Every minute Paddock runs the events that are due (wp cron event run --due-now). Turn off WP's own cron with Wire everything so it doesn't also run on page loads."
        : "Scheduled posts, update checks and plugin tasks only run when WP's own cron does. If Wire turned that off, nothing will run them.", confirm: on ? "Turn on" : "Turn off", danger: !on });
    if (!ok) throw new Error("declined");
    await dact(() => run(["schedule", on ? "on" : "off", s.name]), on ? "WP cron is on" : "WP cron is off");
  };

  const out = pre("");
  out.hidden = true;
  const cmd = input({ aria: "wp command", placeholder: "plugin list", mono: true, width: "100%", onenter: () => go() });
  const go = async () => {
    const line = cmd.value.trim();
    if (!wpAllowed(line)) { toast(`Only read-only commands run here: ${WP_READ_ONLY.join(", ")}`, "bad", 6000); return; }
    out.hidden = false; out.textContent = "Running…";
    try { out.textContent = (await wpRead(s.name, line)).trim() || "(no output)"; } catch (e) { out.textContent = friendly(e).message; }
  };

  const rows: Node[] = [
    listRow({ icon: "globe", title: "WordPress", badge: pill(LAYOUT[st.layout] ?? st.layout, "info"), desc: [MULTI[st.multisite] ?? st.multisite, st.url].join("  ·  "),
      trailing: [btn("Open wp-admin", () => openWpAdmin(st.admin_url).catch((e) => toast(friendly(e).message, "bad")), { small: true, icon: "external" }),
      link ? btn("Open in WordPress screen", () => app.go("wordpress"), { small: true, kind: "ghost", icon: "pen" }) : null] }),
    listRow({ icon: "gauge", title: "PHP limits in effect", desc: limits, trailing: [pill("WordPress only", "dim")] }),
    listRow({ icon: "file", title: bedrock ? "Settings in .env" : "Settings in wp-config.php", desc: "URLs, WP_DEBUG and the debug log, and database name and login.", badge: state(!!w.config_block) }),
    listRow({ icon: "db", title: "Database login", desc: "DB_HOST, DB_NAME, DB_USER, DB_PASSWORD from your local MySQL or MariaDB.", badge: state(!!w.database) }),
    listRow({ icon: "mail", title: "Mail goes to the catcher", desc: "The paddock.php mu-plugin.", badge: state(!!w.mu_plugin, "installed", "not yet") }),
    listRow({ icon: "refresh", title: "Cron runs on the scheduler", badge: cron && w.wp_cron_disabled ? pill("on", "ok", true) : cron ? pill("both run", "warn", true) : pill("off", "dim", true),
      desc: cron ? (w.wp_cron_disabled ? "Every minute, due events only. WP's own cron is off." : "The scheduler is on, but WP's own cron also runs on page loads. Wire everything turns it off.") : "Scheduled posts and plugin tasks wait for a page load until this is on.",
      trailing: [toggle(cron, `WP cron for ${s.name}`, setCron)] }),
    listRow({ icon: "bug", title: "debug.log feeds Exceptions and Live logs", tone: w.debug_log ? undefined : "warn", badge: state(!!w.debug_log && !!st.debug_log?.exists, "on", w.debug_log ? "no log yet" : "off"),
      desc: mono(st.debug_log?.path ?? ""),
      trailing: [btn(null, () => copy(st.debug_log.path, "Path copied"), { icon: "copy", aria: "Copy debug.log path", kind: "ghost", small: true }),
        btn("Live logs", async () => { try { await openTool("logs"); toast(`Pick "${s.name}" debug.log in the source list`, "info", 6000); } catch (e) { toast(friendly(e).message, "bad"); } }, { small: true, icon: "terminal", disabled: !st.debug_log?.exists, title: st.debug_log?.exists ? undefined : "debug.log is created on the first warning or error" })] }),
  ];

  const wireRow = h("div", { class: "toolbar", style: "margin:0" },
    btn(WIRE.database.label, wire("database"), { icon: "db" }), btn(WIRE.mail.label, wire("mail"), { icon: "mail" }),
    btn(WIRE.all.label, wire("all"), { icon: "link", kind: "primary" }), h("span", { class: "grow" }),
    btn("Import a database dump", () => importDialog(s, st, dact), { icon: "upload" }));

  const box = h("div", { class: "grid", "data-testid": "wp-box" },
    field("Run wp-cli (read-only)", h("div", { class: "toolbar", style: "margin:0" }, cmd, btn("Run", go, { icon: "play" })), `Allowed: ${WP_READ_ONLY.join(", ")}.`),
    out);
  return h("div", { class: "grid", "data-testid": "wp-panel" }, listCard(...rows), wireRow, card(h("div", { style: "padding:12px 16px" }, box)));
}

/** Import: pick a dump, say where it came from, confirm that the database is replaced, watch it run. */
export async function importDialog(s: Row, st: Row, dact: DAct) {
  let file: string | null;
  try { file = await pickDump(); } catch (e) { toast(friendly(e).message, "bad"); return; }
  if (!file) return;
  if (!/\.sql(\.gz)?$/i.test(file)) { toast("Choose a .sql or .sql.gz dump", "bad"); return; }
  const from = input({ aria: "Old site URL", placeholder: "https://blog.example.com", mono: true, width: "100%" });
  const log = pre("");
  log.hidden = true;
  const replacing = h("p", { class: "dim", "data-testid": "wp-replacing", hidden: true });
  let running = false;
  const go = btn("Replace the database", async () => {
    const old = from.value.trim();
    if (old && !/^https?:\/\/[^\s"'`\\]+$/.test(old)) { toast("The old URL should look like https://example.com", "bad"); return; }
    running = true; go.disabled = true; cancel.disabled = true; from.disabled = true;
    log.hidden = false; log.textContent = "";
    const add = (line: string) => {
      log.textContent += line + "\n"; log.scrollTop = log.scrollHeight;
      const m = /^Replacing (\S+) with (\S+)/.exec(line);
      if (m) { replacing.hidden = false; replacing.textContent = `Replacing ${m[1]} with ${m[2]}`; }
    };
    let code = -1;
    try { code = await wpImport(s.name, file!, old || undefined, (e) => { if (e.line) add(String(e.line)); else if (e.event === "fail") add(String(e.message)); }); }
    catch (e) { add(friendly(e).message); }
    running = false; cancel.disabled = false; cancel.textContent = "Close";
    if (code === 0) { toast(`Imported into ${s.name}`); dact(async () => {}); } else { go.disabled = false; from.disabled = false; toast("The import failed. Your previous database may be partly overwritten.", "bad", 8000); }
  }, { kind: "danger", icon: "upload" });
  const cancel = btn("Cancel", () => d.close(), { kind: "ghost" });
  const d = dialog({ title: `Import into ${s.name}`, sub: file, wide: true, onclose: () => { if (running) toast("The import keeps running in the background", "info"); },
    body: h("div", { class: "grid" },
      note(`This replaces ${s.name}'s database. Every table in it is overwritten by the dump, and the posts, users and settings you have now are gone. Take a snapshot first if you may want them back.`),
      field("Old site URL (optional)", from, `Where the dump came from. Leave it empty and Paddock reads it from the dump. Every copy of it is rewritten to ${st.url}, serialized data included.`),
      replacing, log),
    actions: [cancel, go] });
}
