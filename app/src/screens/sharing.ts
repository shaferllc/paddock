/* Sharing: give a site a public URL through Jetty or Cloudflare, with the same controls either way.
 *
 * Three ways to share, one screen:
 *   Jetty             a name your crew reserved, so the link never changes
 *   Cloudflare quick  no account, a random link that CHANGES whenever it restarts
 *   Cloudflare named  your own hostname in Cloudflare, signed in with a connector token
 *
 * The token is never typed here: the GUI has no stdin channel and a secret must not ride in an
 * argument, so the screen shows the one terminal command that stores it. */
import { h, btn, pill, toggle, select, input, field, card, empty, tabs, dialog, toast, copy, sectionTitle, mono, heroHead, listRow, listCard, type Kid, type Tone } from "../lib/dom";
import { icon } from "../lib/icons";
import { json, run, invalidate, toArray, friendly, type Row } from "../lib/api";
import { act, app } from "../lib/ctx";
import { pre } from "../lib/ui";
import { registerCommands, type Cmd } from "../lib/palette";

type Mode = "jetty" | "cf-quick" | "cf-named" | "ngrok" | "expose" | "pinggy";
const MODES: { id: Mode; label: string }[] = [{ id: "jetty", label: "Jetty" }, { id: "cf-quick", label: "Cloudflare quick" }, { id: "cf-named", label: "Cloudflare named" }, { id: "ngrok", label: "ngrok" }, { id: "expose", label: "Expose" }, { id: "pinggy", label: "Pinggy" }];
const EXPIRY = [{ value: "", label: "Never" }, { value: "30m", label: "In 30 minutes" }, { value: "2h", label: "In 2 hours" }, { value: "8h", label: "In 8 hours" }, { value: "1d", label: "In a day" }];

const INSTALL_CF = "brew install cloudflared";
const TOKEN_CMD = "pbpaste | paddock share token set cloudflare";

/** Palette entries pick a provider here, then jump to the screen. */
let presetMode: Mode | null = null;
let lastShares: Row[] = [];
registerCommands((): Cmd[] => [
  { id: "share-new", label: "Share a site…", group: "Sharing", icon: "share", keywords: "public link tunnel expose url", run: () => app.go("sharing") },
  { id: "share-jetty", label: "Share a site with Jetty", group: "Sharing", icon: "share", keywords: "reserved name permanent tunnel", run: () => { presetMode = "jetty"; app.go("sharing"); } },
  { id: "share-cf-quick", label: "Share a site with a Cloudflare quick tunnel", group: "Sharing", icon: "share", keywords: "cloudflared trycloudflare throwaway", run: () => { presetMode = "cf-quick"; app.go("sharing"); } },
  { id: "share-cf-named", label: "Share a site with a Cloudflare named tunnel", group: "Sharing", icon: "share", keywords: "cloudflared hostname token", run: () => { presetMode = "cf-named"; app.go("sharing"); } },
  ...lastShares.flatMap((s): Cmd[] => [
    ...(s.url ? [{ id: `share-copy-${s.site}`, label: `Copy public link for ${s.site}`, group: "Sharing", icon: "copy", hint: providerLabel(s), run: () => copy(s.url, "Link copied") }] : []),
    { id: `share-restart-${s.site}`, label: `Restart the tunnel for ${s.site}`, group: "Sharing", icon: "refresh", hint: s.url_changes ? "link changes" : undefined, run: () => act(() => run(["share", "restart", s.site]), "Reconnecting") },
    { id: `share-stop-${s.site}`, label: `Stop sharing ${s.site}`, group: "Sharing", icon: "stop", run: () => act(() => run(["share", "off", s.site]), "Sharing stopped") },
  ]),
]);

const stateTone = (s: string): Tone => (s === "live" ? "ok" : s === "failed" ? "bad" : "warn");
const stateLabel = (s: string) => ({ live: "Live", connecting: "Connecting", reconnecting: "Reconnecting", failed: "Gave up" } as Record<string, string>)[s] ?? s;
const AGENTS: Record<string, string> = { ngrok: "ngrok", expose: "Expose", pinggy: "Pinggy" };
const providerLabel = (s: Row) => AGENTS[s.provider] ?? (s.provider === "jetty" ? "Jetty" : s.mode === "named" ? "Cloudflare named" : "Cloudflare quick");

/** "1h 59m" until a unix-seconds time, or "" if it has passed. */
export function until(at: number | null | undefined, nowMs = Date.now()): string {
  if (!at) return "";
  const s = Math.floor(at - nowMs / 1000);
  if (s <= 0) return "any moment";
  if (s < 90) return `${s}s`;
  if (s < 5400) return `${Math.round(s / 60)}m`;
  const hrs = Math.floor(s / 3600), m = Math.round((s % 3600) / 60);
  return m && hrs < 24 ? `${hrs}h ${m}m` : `${hrs}h`;
}

/** A callout with an optional copyable command. */
function callout(tone: "warn" | "bad" | "info", title: string, body: Kid, cmd?: string, extra: Kid[] = []): HTMLElement {
  return h("div", { class: `note ${tone}`, role: tone === "bad" ? "alert" : "note", "data-help": title },
    icon(tone === "info" ? "info" : "alert", 16),
    h("div", { style: "display:grid;gap:6px;min-width:0" }, h("b", {}, title), h("span", {}, body),
      cmd || extra.length ? h("div", { class: "toolbar", style: "margin:0;flex-wrap:wrap" }, cmd ? mono(cmd) : null, cmd ? btn("Copy command", () => copy(cmd, "Command copied"), { small: true, icon: "copy" }) : null, ...extra) : null));
}

/** What went wrong with a tunnel, as something the user can act on. */
function problemHelp(s: Row, pickAnother: () => void): HTMLElement | null {
  switch (s.problem) {
    case "label_not_reserved":
      return callout("bad", "That name isn't reserved for your crew",
        h("span", {}, s.detail ?? "Jetty only serves names your crew has reserved."), "jetty domains",
        [btn("Pick another name", pickAnother, { small: true, icon: "pen" })]);
    case "cloudflared_missing": return callout("warn", "cloudflared isn't installed", "Paddock never installs it for you.", INSTALL_CF);
    case "token_missing": return callout("warn", "No Cloudflare token stored", "A named tunnel signs in with a connector token from Zero Trust, under Networks, Tunnels.", TOKEN_CMD);
    case "token_invalid": return callout("bad", "Cloudflare rejected the token", s.detail ?? "Copy a fresh token and store it again.", TOKEN_CMD);
    case "jetty_missing": return callout("warn", "Jetty isn't set up", s.detail ?? "Install cpx or the jetty CLI.", "composer global require cpx/cpx");
    default: return null;
  }
}

async function showPassword(site: string, user: string, password: string) {
  await new Promise<void>((res) => {
    const dlg = dialog({ title: `Password for ${site}`, sub: "Shown once. Paddock keeps only a hash of it.", onclose: () => res(),
      body: h("div", { class: "grid", "data-testid": "share-password" }, h("div", {}, h("span", { class: "dim" }, "Username  "), mono(user)), h("div", {}, h("span", { class: "dim" }, "Password  "), mono(password))),
      actions: [btn("Copy password", () => copy(password, "Password copied"), { icon: "copy" }), btn("Done", () => dlg.close(), { kind: "primary" })] });
  });
}

/** Run a command that may hand back a one-time password, and show it. */
async function withPassword(args: string[], user: string, site: string, okMsg: string) {
  try {
    const r = await json(args);
    invalidate();
    toast(okMsg);
    app.reload();
    if (r?.password) await showPassword(site, user, r.password);
  } catch (e) { toast(friendly(e).message, "bad"); }
}

const qrLines = (t: string) => t.split("\n").filter((l) => /^[\s▀-▟]+$/.test(l) && /[▀-▟]/.test(l));

function shareBlock(s: Row, pickAnother: () => void): HTMLElement {
  const qrBox = h("div", {});
  let qrOn = false;
  const toggleQr = async () => {
    qrOn = !qrOn;
    if (!qrOn) { qrBox.replaceChildren(); return; }
    try {
      const lines = qrLines(await run(["share", "qr", s.site]));
      qrBox.replaceChildren(h("div", { class: "qr-wrap" }, h("pre", { class: "qr", "aria-label": `QR code for ${s.site}'s public link` }, lines.join("\n")), h("p", { class: "dim", style: "margin:0" }, "Scan to open the public link on a phone.")));
    } catch (e) { qrOn = false; toast(friendly(e).message, "bad"); }
  };
  const showLogs = async () => {
    let text = "";
    try { text = await run(["share", "logs", s.site, "--lines", "80"]); } catch (e) { text = friendly(e).message; }
    const dlg = dialog({ title: `${s.site} tunnel log`, wide: true, body: pre(text || "Nothing logged yet."), actions: [btn("Close", () => dlg.close(), { kind: "primary" })] });
  };
  const authUser = input({ aria: `Username for ${s.site}`, value: s.auth_user ?? "paddock", width: "120px" });
  const badges = h("span", { class: "row-badges", style: "display:inline-flex;gap:6px;flex-wrap:wrap" },
    pill(stateLabel(s.state), stateTone(s.state), true), pill(providerLabel(s), "dim"),
    s.auth ? pill("Password", "accent") : null, s.expires_at ? pill(`Stops in ${until(s.expires_at)}`, "info") : null);
  const desc: Kid[] = [s.url ? mono(s.url) : (s.problem ? "See below." : (s.detail ?? (s.state === "connecting" ? "Waiting for the tunnel to announce its link…" : "No public link yet.")))];
  const running = s.state === "live" || s.state === "connecting";
  return h("div", { class: "share-block", "data-site": s.site, "data-state": s.state, "data-provider": s.provider, style: "display:grid;gap:10px" },
    listCard(listRow({ icon: "share", tone: s.state === "live" ? "ok" : s.state === "failed" ? "bad" : undefined, title: s.site, badge: badges, desc: h("span", {}, ...desc),
      trailing: [
        s.url ? btn(null, () => copy(s.url, "Link copied"), { icon: "copy", aria: `Copy link for ${s.site}`, kind: "ghost" }) : null,
        s.url ? btn(null, toggleQr, { icon: "box", aria: `QR code for ${s.site}`, kind: "ghost" }) : null,
        btn(null, showLogs, { icon: "file", aria: `Logs for ${s.site}`, kind: "ghost" }),
        btn(running ? "Restart" : "Try again", () => act(() => run(["share", "restart", s.site]), s.url_changes ? "Restarted. The link is new." : "Reconnecting"), { small: true, icon: "refresh", aria: `Restart ${s.site}` }),
        btn("Stop", () => act(() => run(["share", "off", s.site]), "Sharing stopped"), { small: true, aria: `Stop sharing ${s.site}` }),
      ] })),
    s.url_changes && s.state !== "failed" ? callout("info", "This link changes when it restarts", "Quick tunnels are throwaway. Share the new link after any restart, or use a Jetty name or a Cloudflare named tunnel for one that stays.") : null,
    problemHelp(s, pickAnother) ?? (s.detail && !s.url ? callout("warn", "Not connected", s.detail) : null),
    qrBox,
    h("div", { class: "toolbar", style: "margin:0;flex-wrap:wrap;gap:14px;align-items:center" },
      h("label", { class: "field", style: "display:flex;gap:8px;align-items:center;margin:0" }, h("span", { class: "label" }, "Ask for a password"),
        toggle(!!s.auth, `Password for ${s.site}`, (on) => on
          ? withPassword(["share", "auth", s.site, "--user", authUser.value.trim() || "paddock"], authUser.value.trim() || "paddock", s.site, "Password turned on")
          : act(() => run(["share", "auth", s.site, "--off"]), "Password removed")), authUser),
      h("label", { class: "field", style: "display:flex;gap:8px;align-items:center;margin:0" }, h("span", { class: "label" }, "Stop sharing"),
        select({ aria: `Auto-off for ${s.site}`, small: true, value: "", options: s.expires_at ? [{ value: "keep", label: `In ${until(s.expires_at)}` }, ...EXPIRY.map((x) => (x.value ? x : { value: "off", label: "Never" }))] : EXPIRY,
          onchange: (v) => { if (v === "keep") return; return act(() => run(["share", "expires", s.site, v === "" ? "off" : v]), v === "" || v === "off" ? "Will stay shared" : "Auto-off set"); } }))));
}

export async function sharingScreen(): Promise<Node> {
  const [shares, sites, providers] = await Promise.all([
    json("share").then((r) => toArray(r.shares)),
    json("sites").then(toArray),
    json(["share", "providers"]).then((r) => toArray(r.providers)).catch(() => [] as Row[]),
  ]);
  const linked = sites.filter((s) => s.source !== "parked");
  const cf = providers.find((p) => p.id === "cloudflare");
  const jetty = providers.find((p) => p.id === "jetty");
  const cfMissing = !!cf && !cf.installed, tokenMissing = !!cf && !cf.token, jettyMissing = !!jetty && !jetty.installed;

  let mode: Mode = presetMode ?? "jetty";
  presetMode = null;
  lastShares = shares;
  const site = select({ aria: "Site to share", options: linked.map((s) => s.name) });
  const label = input({ aria: "Link name", placeholder: "my-demo", onenter: () => start() });
  const hostname = input({ aria: "Public hostname", placeholder: "demo.example.com", onenter: () => start() });
  const authUser = input({ aria: "Username", value: "paddock", width: "140px" });
  const expiry = select({ aria: "Stop sharing after", options: EXPIRY });
  let wantAuth = false;
  const help = h("div", { style: "display:grid;gap:10px" });
  const fields = h("div", { class: "form-row" });
  const authRow = h("div", { class: "form-row" });
  const startBtn = btn("Start sharing", () => start(), { kind: "primary", icon: "share", big: true, disabled: !linked.length });

  const paintAuth = () => authRow.replaceChildren(
    field("Ask visitors for a password", toggle(wantAuth, "Ask for a password", (v) => { wantAuth = v; paintAuth(); }), wantAuth ? "A strong password is generated and shown once." : "Off: anyone with the link can open the site."),
    ...(wantAuth ? [field("Username", authUser)] : []), field("Stop sharing automatically", expiry, "Off by default."));

  const paint = () => {
    const agent = AGENTS[mode] ? providers.find((p) => p.id === mode) : undefined;
    const blocked = (agent && !agent.installed) || (mode.startsWith("cf-") && cfMissing) || (mode === "cf-named" && tokenMissing) || (mode === "jetty" && jettyMissing);
    fields.replaceChildren(field("Which site", site, linked.length ? undefined : "Only linked sites can be shared."),
      ...(mode === "jetty" ? [field("Link name", label, "Becomes name.tunnels.usejetty.online. The name must be reserved for your crew.")]
        : mode === "cf-named" ? [field("Public hostname", hostname, "The hostname you mapped to the tunnel in Cloudflare.")] : []));
    const notes: Node[] = [];
    if (mode === "jetty") {
      notes.push(callout("info", "A link that never changes", "Jetty serves the name your crew reserved, so what you shared last week still works."));
      if (jettyMissing) notes.push(callout("warn", "Jetty isn't installed", jetty?.hint ?? "Install cpx or the jetty CLI.", "composer global require cpx/cpx"));
    } else if (AGENTS[mode]) {
      notes.push(callout("info", `Shared with ${AGENTS[mode]}`, mode === "pinggy" ? "No account needed. Free links change on every restart and expire after an hour." : `Uses your own ${AGENTS[mode]} login. Paddock stores no token for it.`));
      if (agent && !agent.installed) notes.push(callout("warn", `${AGENTS[mode]} isn't installed`, agent.hint ?? "Install it, then come back."));
    } else {
      if (cfMissing) notes.push(callout("warn", "cloudflared isn't installed", "Install it, then come back. Paddock never installs it for you.", INSTALL_CF));
      if (mode === "cf-quick") notes.push(callout("info", "The link changes every time it restarts", "No account needed. Good for a quick look; share the new link whenever the tunnel reconnects."));
      if (mode === "cf-named") {
        if (tokenMissing && !cfMissing) notes.push(callout("warn", "No Cloudflare token stored", "Copy the connector token from Zero Trust, under Networks, Tunnels, then store it. It goes to your keychain, never a config file.", TOKEN_CMD));
        notes.push(callout("info", "Point the hostname at Paddock", "In Cloudflare, set the hostname's service to http://127.0.0.1:80 (or the port Paddock serves on)."));
      }
    }
    help.replaceChildren(...notes);
    // Setup help is shown above; starting would only fail, so don't offer it.
    startBtn.disabled = !linked.length || blocked;
  };

  const start = async () => {
    if (!linked.length) return;
    if (mode === "jetty" && !label.value.trim()) { toast("Pick a name for the link first.", "bad"); label.focus(); return; }
    if (mode === "cf-named" && !hostname.value.trim()) { toast("Enter the hostname you set up in Cloudflare.", "bad"); hostname.focus(); return; }
    const args = ["share", "on", site.value, ...(AGENTS[mode] ? ["--provider", mode] : mode === "jetty" ? ["--provider", "jetty", "--label", label.value.trim()] : ["--provider", "cloudflare", ...(mode === "cf-named" ? ["--hostname", hostname.value.trim()] : [])])];
    const user = authUser.value.trim() || "paddock";
    if (wantAuth) args.push("--auth", user);
    if (expiry.value) args.push("--expires", expiry.value);
    await withPassword(args, user, site.value, mode === "cf-quick" ? "Sharing started. The link appears in a moment." : "Sharing started");
  };

  const modeTabs = h("div", { "data-testid": "provider-chooser" });
  const paintTabs = () => modeTabs.replaceChildren(tabs(MODES, mode, (id) => { mode = id as Mode; paintTabs(); paint(); }));
  paintTabs(); paint(); paintAuth();

  const pickAnother = () => { mode = "jetty"; paintTabs(); paint(); label.focus(); window.scrollTo({ top: 0 }); };
  const parked = sites.length - linked.length;

  return h("div", { "data-screen": "sharing" },
    heroHead("share", "Sharing", "Give a site a public link so a teammate, a client or a webhook can reach it from outside your Mac.", startBtn),
    linked.length
      ? card(h("div", { class: "card pad", style: "border:0;box-shadow:none;display:grid;gap:14px" }, modeTabs, fields, help, authRow))
      : card(empty("share", "No site to share yet", parked ? "Parked sites can't be shared. Link a project first." : "Add a site first, then you can share it here.", btn("Go to Sites", () => app.go("sites"), { icon: "globe" }))),
    shares.length
      ? [sectionTitle("Shared right now"), h("div", { style: "display:grid;gap:16px", "data-testid": "shares" }, ...shares.map((s) => shareBlock(s, pickAnother)))]
      : (linked.length ? card(empty("share", "Nothing is shared", "Choose a site and a provider above, then press Start sharing.")) : null));
}
