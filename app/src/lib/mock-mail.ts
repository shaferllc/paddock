/* Mock data for the mail viewer commands (`paddock mail show|check-links|spam|forward|smtp`).
 * The first message is deliberately hostile: a script, an inline handler, a tracking pixel
 * and a remote CSS url(), next to a data: image, so the tests can prove none of it runs or loads. */
import type { Row } from "./api";

const PX = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const esc = (s: string) => s.replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" })[c]!);

export const mockSmtpProfiles: Row[] = [
  { name: "work", host: "smtp.example.com", port: 587, username: "ada", tls: "starttls", from: "ada@example.com", has_password: true },
];
let profiles = [...mockSmtpProfiles];
/** `?smtp=none` simulates a machine with no SMTP profile yet. */
const noProfiles = typeof location !== "undefined" && new URLSearchParams(location.search).get("smtp") === "none";

function full(msg: Row, first: boolean): Row {
  // The real `mail show` has no list-only summary fields.
  const { preview: _p, has_html: _h, attachments_n: _n, ...m } = msg;
  const link = m.links?.[0] ?? "https://example.test/";
  const html = first
    ? `<html><head><style>body{font-family:sans-serif}.x{background:url(https://tracker.example/bg.png)}</style><script>document.title='pwned'</script></head>` +
      `<body onload="document.title='pwned'"><h2 id="subject">${esc(m.subject)}</h2><p id="copy">${esc(String(m.text ?? "").split("\n")[0])}</p>` +
      `<img id="tracker" src="https://tracker.example/pixel.gif" width="1" height="1"><img id="logo" alt="logo" src="data:image/png;base64,${PX}">` +
      `<a id="cta" href="${esc(link)}">Open the link</a><script>document.title='pwned2'</script></body></html>`
    : `<html><body><h2>${esc(m.subject)}</h2><p>${esc(String(m.text ?? "").split("\n")[0])}</p><a href="${esc(link)}">Open</a></body></html>`;
  return {
    ...m, html, text: m.text, remote_resources: first ? 2 : 0, raw_available: true,
    attachments: (m.attachments ?? []).map((a: Row, i: number) => ({ index: i, name: a.filename ?? a.name, mime: "application/pdf", size: a.size, inline: false, cid: null })),
    headers: [["From", m.from], ["To", m.to], ["Subject", m.subject], ["Date", m.date], ["Message-ID", `<${m.id}@mock.test>`], ["Content-Type", "multipart/alternative"], ...(m.headers ?? [])],
  };
}

const raw = (m: Row) => `X-Paddock-Mailbox: ${m.mailbox}\nFrom: ${m.from}\nTo: ${m.to}\nSubject: ${m.subject}\nDate: ${m.date}\nMessage-ID: <${m.id}@mock.test>\nContent-Type: text/plain\n\n${m.text}\n`;

/** JSON reads. Returns `undefined` for anything this module doesn't own. */
export async function mailJson(args: string[], mails: Row[]): Promise<any> {
  const [, b, id] = args;
  const idx = mails.findIndex((m) => m.id === id);
  const m = mails[idx] ?? mails[0];
  if (b === "show") return full(m, mails.indexOf(m) === 0);
  if (b === "spam") {
    await sleep(250);
    const bulk = idx % 2 === 0;
    return bulk
      ? { engine: "builtin", estimate: true, score: 2.0, threshold: 5.0, spam: false, note: null, rules: [{ name: "MISSING_MID", points: 1.0, description: "No Message-ID: header" }, { name: "HTML_ONLY", points: 1.0, description: "HTML body with no plain-text alternative" }] }
      : { engine: "builtin", estimate: true, score: 0.0, threshold: 5.0, spam: false, note: null, rules: [] };
  }
  if (b === "check-links") {
    await sleep(350);
    const links: string[] = m.links ?? [];
    const results = links.map((url, i) => i % 3 === 1
      ? { url, status: 200, ok: true, blocked: false, final_url: `${url}?r=1`, redirects: 1, method: "HEAD", ms: 88, error: null }
      : i % 3 === 2
        ? { url, status: 404, ok: false, blocked: false, final_url: url, redirects: 0, method: "GET", ms: 41, error: null }
        : { url, status: 200, ok: true, blocked: false, final_url: url, redirects: 0, method: "HEAD", ms: 23, error: null });
    return { id: m.id, checked: results.length, skipped: 0, results };
  }
  if (b === "smtp") return args[2] === "list" ? (noProfiles ? [] : profiles) : { ok: true };
  return undefined;
}

/** Commands that return text. Returns `undefined` for anything this module doesn't own. */
export async function mailRun(args: string[], mails: Row[]): Promise<string | undefined> {
  const [, b, id] = args;
  if (b === "forward") {
    await sleep(400);
    const to = args[args.indexOf("--to") + 1];
    return `Forwarded ${id} to ${to} through \`work\` (250 2.0.0 queued).`;
  }
  if (b === "show" && args.includes("--part")) return raw(mails.find((m) => m.id === id) ?? mails[0]);
  if (b === "smtp") { if (args[2] === "remove") profiles = profiles.filter((p) => p.name !== args[3]); return "ok"; }
  return undefined;
}
