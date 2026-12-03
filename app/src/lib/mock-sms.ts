/* Mock data for the SMS catcher (`paddock sms ...`). Shaped like the real CLI's --json output (see
 * tests/contracts/sms-*.json). The first message carries markup on purpose: the screen must show it as text. */
import type { Row } from "./api";

const iso = (ago: number) => new Date(Date.now() - ago * 60000).toISOString().replace(/\.\d+Z/, "Z");
const sms = (n: number, provider: string, to: string, from: string, body: string, ago: number, status = "queued"): Row => ({
  id: `17945968${n}000-${n}`, provider, provider_id: provider === "twilio" ? `SM${String(n).padStart(32, "0")}` : `MID${n}`,
  to, from, body, media_urls: [], status, error_code: status === "failed" ? 21211 : null, error_message: status === "failed" ? "The 'To' number is not a valid phone number." : null,
  messaging_service_sid: null, status_callback: null, account: provider === "twilio" ? "ACpaddock00000000000000000000000" : null,
  received_at: Date.now() - ago * 60000, date: iso(ago),
});

export const mockSms: Row[] = [
  sms(4, "twilio", "+15551234567", "+15005550006", "Your clinic code is 482913 <img src=x onerror=\"document.title='pwned'\"><b>bold?</b>", 2),
  sms(3, "vonage", "15551230002", "Clinic", "Reminder: your appointment is tomorrow at 9:30.", 35),
  sms(2, "generic", "+15559990000", "Paddock", "This one hit a simulated failure.", 120, "failed"),
  sms(1, "twilio", "+15551234567", "+15005550006", "Survey: how was your visit? Reply 1-5.", 600),
];
/** `?sms=none` simulates a fresh machine with no messages. */
const none = typeof location !== "undefined" && new URLSearchParams(location.search).get("sms") === "none";
if (none) mockSms.length = 0;

const digits = (s: string) => s.replace(/\D/g, "");

export function smsConfig(): Row {
  const base = "http://127.0.0.1:1026";
  return {
    port: 1026, base_url: base, proxy_url: "http://sms.test",
    endpoints: { twilio: `${base}/2010-04-01/Accounts/{sid}/Messages.json`, vonage: `${base}/sms/json`, vonage_messages: `${base}/v1/messages`, generic: `${base}/sms` },
    env: { PADDOCK_SMS_URL: base, TWILIO_ACCOUNT_SID: "ACpaddock00000000000000000000000", TWILIO_AUTH_TOKEN: "paddock", TWILIO_FROM: "+15005550006", VONAGE_KEY: "paddock", VONAGE_SECRET: "paddock", VONAGE_SMS_FROM: "Paddock" },
    fail_numbers: "recipients ending in 0000",
  };
}

/** JSON reads. Returns `undefined` for anything this module doesn't own. */
export function smsJson(args: string[]): any {
  const b = args[1];
  if (b === "config") return smsConfig();
  if (b === "show") return mockSms.find((m) => m.id === args[2]) ?? mockSms[0];
  if (b === "latest") return mockSms[0];
  if (b === undefined || b === "list") {
    const to = args.includes("--to") ? digits(args[args.indexOf("--to") + 1] ?? "") : "";
    return mockSms.filter((m) => !to || digits(m.to).endsWith(to));
  }
  return undefined;
}

/** Commands that return text. */
export function smsRun(args: string[]): string | undefined {
  const b = args[1];
  if (b === "clear") { mockSms.length = 0; return "ok"; }
  if (b === "send") {
    mockSms.unshift(sms(mockSms.length + 10, "generic", "+15551234567", "+15557654321", "Test message from paddock", 0));
    return "Sent test SMS";
  }
  if (b === "fail-next") return "ok";
  return undefined;
}
