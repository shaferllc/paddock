/* Debug → SMS: every text message your sites "send" lands here instead of a phone.
 * A message body is hostile input. Everything goes in through the `h()` builder
 * (textContent); nothing from a message is ever parsed as HTML. */
import { h, btn, pill, card, heroHead, empty, confirmDialog, copy, type Tone } from "../lib/dom";
import { json, run, toArray, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import type { Screen } from "../lib/types";

const ago = (iso: string) => {
  const s = (Date.now() - Date.parse(iso)) / 1000;
  if (!Number.isFinite(s)) return iso ?? "";
  if (s < 60) return "just now"; if (s < 3600) return `${Math.floor(s / 60)}m ago`; if (s < 86400) return `${Math.floor(s / 3600)}h ago`; return `${Math.floor(s / 86400)}d ago`;
};
const TONE: Record<string, Tone> = { twilio: "accent", vonage: "info", "vonage-messages": "info", generic: "dim" };

async function smsScreen(): Promise<Node> {
  const [list, cfg] = await Promise.all([json(["sms", "list"]).then(toArray), json<Row>(["sms", "config"]).catch(() => ({ base_url: "http://127.0.0.1:1026" } as Row))]);
  const base = String(cfg.base_url);
  const rows = list.map((m) => h("div", { class: "item", "data-testid": "sms-row", style: "align-items:flex-start" },
    h("div", { class: "main" },
      h("div", { class: "t" }, h("span", { class: "mono" }, String(m.to)), h("span", { class: "dim" }, `  from ${m.from || "(none)"}  ·  ${ago(m.date)}`)),
      h("div", { class: "d sms-body", style: "white-space:pre-wrap;word-break:break-word" }, String(m.body)),
      m.status === "failed" ? h("div", { class: "d", role: "status" }, `Failed: ${m.error_message ?? "simulated failure"}`) : null),
    pill(String(m.provider), TONE[m.provider] ?? "dim"),
    m.status === "failed" ? pill("failed", "bad") : null,
    btn(null, () => copy(String(m.body), "Message copied"), { icon: "copy", aria: "Copy message body", small: true, kind: "ghost" })));

  const testBtn = btn("Send test SMS", () => act(() => run(["sms", "send"]), "Test SMS sent"), { icon: "mail", kind: list.length ? undefined : "primary", big: true });
  return h("div", {},
    heroHead("mail", "SMS", "Every text message your sites send lands here instead of going out to a phone.", testBtn),
    list.length ? h("div", { class: "toolbar" },
      h("span", { class: "dim" }, `${list.length} message${list.length === 1 ? "" : "s"}  ·  catcher at `), h("code", { class: "mono" }, base), h("span", { class: "grow" }),
      btn("Delete all", async () => { if (await confirmDialog({ title: "Delete all text messages?", message: `${list.length} messages will be removed.`, confirm: "Delete all", danger: true })) act(() => run(["sms", "clear"]), "SMS cleared"); }, { icon: "trash", kind: "ghost", small: true })) : null,
    list.length ? card(h("div", { class: "rows", "aria-label": "Text messages" }, ...rows))
      : card(empty("mail", "No text messages yet", "Point your app's SMS provider at this URL (Twilio, Vonage, or POST /sms), or send a test to see how it looks. Any credentials work and are never stored.",
        h("div", { class: "cmd" }, h("code", { "data-testid": "sms-base-url" }, base), btn(null, () => copy(base, "URL copied"), { icon: "copy", aria: "Copy catcher URL", small: true, kind: "ghost" })))));
}

export const smsScreens: Screen[] = [
  { id: "sms", title: "SMS", home: "debug", tab: "SMS", icon: "mail", keywords: "sms text twilio vonage messages phone", render: smsScreen },
];
