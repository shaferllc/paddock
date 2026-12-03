/* Message viewer for Debug → Mail.
 *
 * An email is hostile input. Nothing from a message is ever put into this
 * document as HTML: text goes in through textContent (the `h()` builder), and
 * the HTML body is shown only inside a sandboxed iframe (no allow-scripts, no
 * allow-same-origin, no top navigation) whose srcdoc carries its own strict CSP.
 * Remote content is off until the user opts in for that one message.
 * Nothing here visits a link or sends mail until a button is pressed. */
import { h, btn, pill, tabs, dialog, toast, copy, field, select, input, type Tone } from "../lib/dom";
import { json, run, invalidate, friendly, type Row } from "../lib/api";

const MAX_HTML = 1024 * 1024; // render at most 1 MB of HTML
const MAX_SOURCE = 512 * 1024; // show at most 512 KB of source
const MAX_HEADERS = 300;

/** Messages the user opted in to remote images for (this session only). */
const remoteOk = new Set<string>();

/* ---------------------------------------------------------------- srcdoc */

/** Neutralise `url(...)` and `@import` that point off-device. */
function stripRemoteCss(css: string): string {
  return css
    .replace(/@import[^;]*;?/gi, "")
    .replace(/url\(\s*(['"]?)\s*(?:https?:)?\/\/[^)]*\)/gi, "url()");
}

const isRemote = (v: string) => /^\s*(?:https?:)?\/\//i.test(v);

/**
 * Turn a message's HTML into the document for the preview iframe.
 *
 * The HTML is parsed into a detached document (DOMParser documents have no
 * browsing context: nothing loads, nothing runs), cleaned, and serialised back
 * to a string. The CSP meta comes first and is the backstop; the cleaning is
 * what keeps the blocked requests from being attempted (and logged) at all.
 */
export function buildSrcdoc(html: string, allowRemote: boolean): string {
  const capped = html.length > MAX_HTML ? html.slice(0, MAX_HTML) : html;
  const doc = new DOMParser().parseFromString(capped, "text/html");

  doc.querySelectorAll("script, noscript, iframe, frame, frameset, object, embed, applet, link, meta, base, form, template").forEach((n) => n.remove());
  doc.querySelectorAll("*").forEach((el) => {
    for (const a of [...el.attributes]) {
      const name = a.name.toLowerCase();
      if (name.startsWith("on")) { el.removeAttribute(a.name); continue; }
      if (name === "style") { if (!allowRemote) el.setAttribute("style", stripRemoteCss(a.value)); continue; }
      if (name === "href" || name === "xlink:href") {
        // Links stay visible but cannot navigate anything (no scripts, no popups).
        if (/^\s*javascript:/i.test(a.value)) el.removeAttribute(a.name);
        continue;
      }
      if (["src", "srcset", "background", "poster", "data", "action", "formaction"].includes(name)) {
        if (!allowRemote && !/^\s*data:/i.test(a.value) && !/^\s*cid:/i.test(a.value)) el.removeAttribute(a.name);
        else if (allowRemote && !isRemote(a.value) && !/^\s*(data|cid):/i.test(a.value)) el.removeAttribute(a.name);
      }
    }
    if (el.tagName === "A") el.setAttribute("target", "_blank");
  });
  if (!allowRemote) doc.querySelectorAll("style").forEach((s) => { s.textContent = stripRemoteCss(s.textContent ?? ""); });

  const csp = ["default-src 'none'", `img-src data:${allowRemote ? " https: http:" : ""}`, "style-src 'unsafe-inline'", "font-src data:"].join("; ");
  const base = "body{margin:12px;font:14px/1.5 -apple-system,system-ui,sans-serif;color:#111;background:#fff;word-wrap:break-word}img{max-width:100%;height:auto}";
  return `<!doctype html><html><head><meta http-equiv="Content-Security-Policy" content="${csp}">` +
    `<meta http-equiv="x-dns-prefetch-control" content="off"><meta name="referrer" content="no-referrer"><base target="_blank">` +
    `<style>${base}</style>${doc.head.innerHTML}</head><body>${doc.body.innerHTML}</body></html>`;
}

/* --------------------------------------------------------------- helpers */

const WIDTHS: { id: string; label: string; px: string }[] = [
  { id: "mobile", label: "Mobile", px: "375px" },
  { id: "tablet", label: "Tablet", px: "768px" },
  { id: "desktop", label: "Desktop", px: "100%" },
];

function seg(label: string, items: { id: string; label: string }[], cur: string, on: (id: string) => void) {
  const el = h("div", { class: "seg", role: "group", "aria-label": label });
  const paint = () => el.replaceChildren(...items.map((i) => h("button", { type: "button", "aria-pressed": String(i.id === cur), onclick: () => { cur = i.id; paint(); on(i.id); } }, i.label)));
  paint();
  return el;
}

const label = (t: string) => h("span", { class: "label dimmer", style: "font-size:11px;font-weight:600;text-transform:uppercase;letter-spacing:.06em" }, t);

function table(head: string[], rows: (string | Node)[][]) {
  return h("table", { class: "mail-table" },
    h("thead", {}, h("tr", {}, head.map((c) => h("th", { scope: "col" }, c)))),
    h("tbody", {}, rows.map((r) => h("tr", {}, r.map((c) => h("td", {}, c))))));
}

const toneOf = (score: number, threshold: number): Tone => (score >= threshold ? "bad" : score >= threshold / 2 ? "warn" : "ok");

/* ------------------------------------------------------------- dialogs */

function spamDialog(r: Row) {
  const rules: Row[] = r.rules ?? [];
  dialog({
    title: "Spam score", sub: r.estimate ? "Estimate from Paddock's built-in checks, not a real spam filter." : `Scored by ${r.engine}.`,
    body: h("div", { style: "display:grid;gap:12px" },
      h("div", { style: "display:flex;gap:8px;align-items:center" }, pill(`${Number(r.score).toFixed(1)} / ${Number(r.threshold).toFixed(1)}`, toneOf(r.score, r.threshold)), pill(r.spam ? "Likely spam" : "Looks fine", r.spam ? "bad" : "ok"), r.estimate ? pill("estimate", "dim") : pill(String(r.engine), "info")),
      rules.length ? table(["Points", "Rule", "Why"], rules.map((x) => [Number(x.points).toFixed(1), h("code", {}, String(x.name)), String(x.description)])) : h("p", { class: "dim" }, "No rules triggered."),
      r.note ? h("p", { class: "dim" }, String(r.note)) : null),
  });
}

function linksDialog(id: string, linkCount: number) {
  let allow = false;
  const out = h("div", { "aria-live": "polite" });
  const box = h("input", { type: "checkbox", id: "allow-private", onchange: (e: Event) => { allow = (e.target as HTMLInputElement).checked; } }) as HTMLInputElement;
  const go = btn(`Check ${linkCount} link${linkCount === 1 ? "" : "s"}`, async () => {
    out.replaceChildren(h("div", { class: "skel skel-row" }));
    try {
      invalidate();
      const rep = await json<Row>(["mail", "check-links", id, ...(allow ? ["--allow-private"] : [])]);
      const rs: Row[] = rep.results ?? [];
      out.replaceChildren(rs.length ? h("div", { style: "display:grid;gap:8px" },
        table(["Status", "Link", "Final URL", "Time"], rs.map((r) => [
          pill(r.blocked ? "Blocked" : r.status != null ? String(r.status) : "Error", r.blocked ? "warn" : r.ok ? "ok" : "bad"),
          h("span", { class: "mono wrap" }, String(r.url)),
          h("span", { class: "mono wrap" }, r.blocked || r.error ? String(r.error ?? "") : r.final_url && r.final_url !== r.url ? String(r.final_url) : ""),
          `${r.ms} ms`])),
        rep.skipped ? h("p", { class: "dim" }, `${rep.skipped} more link(s) were not checked (limit 50).`) : null) : h("p", { class: "dim" }, "No http(s) links in this message."));
    } catch (e) { out.replaceChildren(h("p", { class: "dim", role: "alert" }, friendly(e).message)); }
  }, { kind: "primary", disabled: linkCount === 0 });
  dialog({
    title: "Check links", wide: true,
    sub: "This visits the links in the message.",
    body: h("div", { style: "display:grid;gap:12px" },
      h("p", { class: "confirm-msg" }, `Paddock will request up to 50 of this message's links from your computer (a HEAD request, then GET), waiting at most 5 seconds each and following at most 5 redirects. No cookies or logins are sent. Links to your own .test sites work; links to other private or internal addresses are blocked unless you allow them below.`),
      h("label", { style: "display:flex;gap:8px;align-items:flex-start;font-size:13px" }, box,
        h("span", {}, "Also check links to private network addresses", h("br"), h("span", { class: "dim" }, "Only if you trust this message: a link in an email can point at services on your network. Cloud metadata addresses stay blocked."))),
      out),
    actions: [go],
  });
}

async function forwardDialog(id: string, subject: string) {
  let profiles: Row[] = [];
  try { profiles = (await json<Row[]>(["mail", "smtp", "list"])) ?? []; } catch (e) { toast(friendly(e).message, "bad"); return; }
  const body = h("div", { style: "display:grid;gap:12px" });
  const foot = h("div", { style: "display:contents" });
  const dlg = dialog({ title: "Forward this email", sub: "Sends a real copy through your SMTP server.", body, actions: [] });
  const footer = () => dlg.el.querySelector(".dlg-foot") as HTMLElement | null;
  const setActions = (...a: Node[]) => {
    let f = footer();
    if (!f) { f = h("footer", { class: "dlg-foot" }); dlg.el.append(f); }
    f.replaceChildren(...a);
  };
  void foot;

  if (!profiles.length) {
    const cmd = "printf '%s\\n' \"$SMTP_PASSWORD\" | paddock mail smtp add work --host smtp.example.com --username you@example.com --password-stdin";
    body.replaceChildren(
      h("p", { class: "confirm-msg" }, "No SMTP server is set up yet. Add one in a terminal; the password is read from stdin and stored in your Keychain, never in a config file."),
      h("div", { class: "cmd" }, h("code", {}, cmd), btn(null, () => copy(cmd, "Command copied"), { icon: "copy", aria: "Copy command", small: true, kind: "ghost" })));
    setActions(btn("Close", () => dlg.close(), { kind: "ghost" }));
    return;
  }
  let profile = String(profiles[0].name);
  const to = input({ aria: "Send to", placeholder: "name@example.com", type: "email", onenter: () => review() });
  const sel = select({ aria: "SMTP profile", value: profile, options: profiles.map((p) => ({ value: String(p.name), label: `${p.name} (${p.host}:${p.port})` })), onchange: (v) => { profile = v; } });
  const err = h("p", { class: "dim", role: "alert" });
  const form = () => {
    body.replaceChildren(field("Send to", to), field("Send through", sel), err);
    setActions(btn("Cancel", () => dlg.close(), { kind: "ghost" }), btn("Review", review, { kind: "primary" }));
    to.focus();
  };
  const review = () => {
    const addr = to.value.trim();
    if (!/^[^\s@<>"(),;:\\]+@[^\s@<>"(),;:\\]+\.[^\s@<>"(),;:\\]+$/.test(addr)) { err.textContent = "Enter one valid email address."; to.focus(); return; }
    err.textContent = "";
    const p = profiles.find((x) => String(x.name) === profile) ?? profiles[0];
    body.replaceChildren(
      h("p", { class: "confirm-msg" }, "This will send a real email to ", h("strong", {}, addr), ` through ${p.host}:${p.port} (${p.name}).`),
      h("p", { class: "dim" }, `Message: "${subject || "(no subject)"}". It is re-sent as captured, with an added X-Forwarded-By header.`));
    setActions(btn("Back", form, { kind: "ghost" }), btn(`Send to ${addr}`, async () => {
      try {
        await run(["mail", "forward", id, "--to", addr, "--smtp-profile", profile]);
        toast(`Forwarded to ${addr}`);
        dlg.close();
      } catch (e) { body.replaceChildren(h("p", { class: "confirm-msg", role: "alert" }, friendly(e).message)); setActions(btn("Back", form, { kind: "ghost" })); }
    }, { kind: "danger" }));
  };
  form();
}

/* ---------------------------------------------------------------- viewer */

export function renderMessage(m: Row, ago: (iso: string) => string): HTMLElement {
  const id = String(m.id);
  const hasHtml = typeof m.html === "string" && m.html.length > 0;
  let tab = hasHtml ? "html" : "text";
  let width = "desktop";
  const pane = h("div", { class: "mail-pane" });
  const strip = h("div");
  const spamSlot = h("span");

  const paintTabs = () => strip.replaceChildren(tabs([{ id: "html", label: "HTML" }, { id: "text", label: "Text" }, { id: "source", label: "Source" }, { id: "headers", label: "Headers" }], tab, (t) => { tab = t; paintTabs(); paint(); }));

  const htmlPane = () => {
    const loaded = remoteOk.has(id);
    const remote = Number(m.remote_resources) || 0;
    if (!hasHtml) return h("p", { class: "dim" }, "This message has no HTML part.");
    const frame = h("iframe", { class: "mail-frame", title: "Message preview", referrerpolicy: "no-referrer" }) as HTMLIFrameElement;
    // Set explicitly: an empty sandbox attribute is the most restrictive policy.
    frame.setAttribute("sandbox", "");
    frame.srcdoc = buildSrcdoc(String(m.html), loaded);
    const box = h("div", { class: "mail-frame-wrap", style: `max-width:${WIDTHS.find((w) => w.id === width)!.px}` }, frame);
    return h("div", { style: "display:grid;gap:10px" },
      h("div", { class: "toolbar", style: "padding:0" },
        seg("Preview width", WIDTHS, width, (w) => { width = w; (box as HTMLElement).style.maxWidth = WIDTHS.find((x) => x.id === w)!.px; }),
        h("span", { class: "grow" }),
        remote ? (loaded
          ? h("span", { style: "display:flex;gap:8px;align-items:center" }, pill("Remote images loaded", "warn"), btn("Block again", () => { remoteOk.delete(id); paint(); }, { small: true, kind: "ghost" }))
          : h("span", { style: "display:flex;gap:8px;align-items:center" }, h("span", { class: "dim" }, `${remote} remote resource${remote === 1 ? "" : "s"} blocked`),
            btn("Load remote images", () => { remoteOk.add(id); paint(); }, { small: true, title: "Fetches images from the sender's servers, which tells them you opened this email." }))) : null),
      box);
  };

  const textPane = () => h("pre", { class: "mail-text" }, m.text ?? (hasHtml ? "(No plain-text part. See the HTML tab.)" : "(empty)"));

  const sourcePane = () => {
    const pre = h("pre", { class: "mail-text mono" }, "Loading…");
    run(["mail", "show", id, "--part", "raw"]).then((t) => { pre.textContent = t.length > MAX_SOURCE ? t.slice(0, MAX_SOURCE) + "\n\n… truncated" : t; })
      .catch((e) => { pre.textContent = friendly(e).message; });
    return pre;
  };

  const headersPane = () => {
    const hs: [string, string][] = (m.headers ?? []).slice(0, MAX_HEADERS);
    return hs.length ? table(["Header", "Value"], hs.map(([k, v]) => [h("span", { class: "mono" }, String(k)), h("span", { class: "mono wrap" }, String(v))])) : h("p", { class: "dim" }, "No headers.");
  };

  const paint = () => pane.replaceChildren(tab === "html" ? htmlPane() : tab === "text" ? textPane() : tab === "source" ? sourcePane() : headersPane());

  const spamBtn = () => btn("Spam score", async () => {
    try {
      const r = await json<Row>(["mail", "spam", id]);
      spamSlot.replaceChildren(h("button", { type: "button", class: "pill-btn", "aria-label": `Spam score ${Number(r.score).toFixed(1)} of ${Number(r.threshold).toFixed(1)}${r.estimate ? ", estimate" : ""}`, onclick: () => spamDialog(r) },
        pill(`Spam ${Number(r.score).toFixed(1)}/${Number(r.threshold).toFixed(1)}${r.estimate ? " (estimate)" : ""}`, toneOf(r.score, r.threshold))));
      spamDialog(r);
    } catch (e) { toast(friendly(e).message, "bad"); }
  }, { small: true, kind: "ghost", icon: "shield" });
  spamSlot.append(spamBtn());

  const links: string[] = m.links ?? [];
  const atts: Row[] = m.attachments ?? [];
  paintTabs(); paint();
  return h("div", {},
    h("div", { class: "item", style: "align-items:flex-start" }, h("div", { class: "main" },
      h("div", { class: "t", style: "font-size:15px" }, m.subject || "(no subject)"),
      h("div", { class: "d", style: "white-space:normal" }, `From ${m.from} to ${m.to}${m.cc ? `, cc ${m.cc}` : ""}  ·  ${ago(m.date)}`))),
    h("div", { class: "toolbar", style: "padding:6px 16px" },
      btn("Check links", () => linksDialog(id, links.length), { small: true, kind: "ghost", icon: "link", title: "Visits this message's links" }),
      spamSlot,
      btn("Forward…", () => forwardDialog(id, String(m.subject ?? "")), { small: true, kind: "ghost", icon: "send" })),
    h("div", { class: "mail-body" },
      strip, pane,
      links.length ? h("div", { style: "display:grid;gap:6px" }, label("Links"),
        ...links.slice(0, 50).map((l) => h("div", { class: "cmd" }, h("code", {}, l), btn(null, () => copy(l, "Link copied"), { icon: "copy", aria: "Copy link", small: true, kind: "ghost" })))) : null,
      atts.length ? h("div", { class: "dim" }, `${atts.length} attachment${atts.length > 1 ? "s" : ""}: ${atts.map((a) => a.name ?? a.filename).join(", ")}`) : null));
}
