/* Dev-only fixtures for the WordPress panel: `paddock wp status`, wire --apply, the read-only wp box and
 * the dump import. `wpd-site` is a classic site nothing has wired yet; `bedrock-net` is a wired Bedrock
 * subdomain network. `?wp=fail` makes every wp-cli read and import fail, for the error paths. */
import { DplError, type Row } from "./api";

const params = new URLSearchParams(location.search);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const LIMITS = [["upload_max_filesize", "256M"], ["post_max_size", "256M"], ["memory_limit", "512M"], ["max_execution_time", "120"], ["max_input_vars", "5000"]];
const off = { config_block: false, database: false, mu_plugin: false, wp_cron_disabled: false, debug_log: false };
const state: Record<string, { layout: string; multisite: string; wired: Record<string, boolean>; log: boolean }> = {
  "wpd-site": { layout: "classic", multisite: "none", wired: { ...off }, log: false },
  "bedrock-net": { layout: "bedrock", multisite: "subdomains", wired: { config_block: true, database: true, mu_plugin: true, wp_cron_disabled: true, debug_log: true }, log: true },
};

export function wpStatus(s: Row): Row {
  const w = state[s.name];
  if (!w) throw new DplError(`\`${s.name}\` is not a WordPress site (no wp-config.php or wp-content in ${s.path})`);
  const url = w.wired.config_block ? `https://${s.host}` : s.url;
  return { site: s.name, layout: w.layout, multisite: w.multisite, url, admin_url: `${url}/wp-admin/`, php_limits: LIMITS.map(([name, value]) => ({ name, value })), wired: { ...w.wired },
    debug_log: { path: `${s.path}/${w.layout === "bedrock" ? "web/app" : "wp-content"}/debug.log`, exists: w.log } };
}

/** What `paddock wire <site> <target> --apply` changes. Returns true when the scheduler is turned on too. */
export function wpApply(name: string, target: string): boolean {
  const w = state[name];
  if (!w) return false;
  const all = target === "all", wp = all || target === "wordpress" || target === "wp";
  if (all || target === "database" || target === "db") w.wired.database = true;
  if (all || target === "mail") w.wired.mu_plugin = true;
  if (wp) { Object.assign(w.wired, { config_block: true, wp_cron_disabled: true, debug_log: true }); w.log = true; }
  return wp;
}

/** Pretend wp-cli output for the allow-listed commands. Anything else is refused, as in Rust. */
const OUT: [RegExp, string][] = [
  [/^plugin list/, "name\tstatus\tupdate\tversion\nakismet\tactive\tnone\t5.3\nwoocommerce\tactive\tavailable\t9.4.1\nhello\tinactive\tnone\t1.7.2"],
  [/^theme list/, "name\tstatus\tupdate\tversion\ntwentytwentyfive\tactive\tnone\t1.0\ntwentytwentyfour\tinactive\tnone\t1.3"],
  [/^core version/, "6.7.1"],
  [/^cron event list/, "hook\tnext_run_gmt\tnext_run_relative\nwp_version_check\t2026-12-05 18:00:00\t2 hours 4 minutes\nwp_update_plugins\t2026-12-05 18:00:00\t2 hours 4 minutes"],
  [/^user list/, "ID\tuser_login\tdisplay_name\troles\n1\tadmin\tadmin\tadministrator\n2\teditor\tEditor\teditor"],
  [/^option get \S+/, ""],
];
export async function mockWpRead(site: string, line: string): Promise<string> {
  await sleep(250);
  if (!state[site]) throw new DplError("Not a WordPress site");
  if (params.get("wp") === "fail") throw new DplError("wp-cli not found. Install it (`brew install wp-cli`, or https://wp-cli.org) and try again");
  const l = line.trim().replace(/\s+/g, " ");
  const bad = l.split(" ").find((w) => /[;&|`$<>\\"']/.test(w) || /^--(exec|path|ssh|require|url)\b/.test(w));
  if (bad) throw new DplError(`\`${bad}\` isn't allowed here`);
  const hit = OUT.find(([re]) => re.test(l));
  if (!hit) throw new DplError("Only read-only commands run here: plugin list, theme list, core version, cron event list, user list, option get");
  const opt = /^option get (\S+)/.exec(l);
  return opt ? (opt[1] === "siteurl" || opt[1] === "home" ? `https://${site}.test` : opt[1] === "blogname" ? "Demo blog" : "") : hit[1];
}

export const mockWpAdmin = async (url: string) => { (window as any).__wpAdminOpened = url; };
export const mockPickDump = async () => { await sleep(150); return params.get("pick") === "cancel" ? null : "/Users/tom/Downloads/blog-prod.sql.gz"; };

/** `paddock wp import <site> <file> [--from URL]`, as the CLI prints it. */
export async function wpImportStream(args: string[], on: (e: Row) => void): Promise<number> {
  const [, , site, file] = args;
  const at = args.indexOf("--from");
  const from = at > 0 ? args[at + 1] : "https://blog.example.com";
  const say = async (line: string, ms = 350) => { await sleep(ms); on({ event: "raw", line }); };
  await say("$ wp db create", 200);
  await say(`$ wp db import ${file.split("/").pop()}`, 500);
  if (params.get("wp") === "fail" || /bad/.test(file)) { on({ event: "stderr", line: "ERROR 1064 (42000) at line 12: You have an error in your SQL syntax" }); return 1; }
  await say(`Replacing ${from} with https://${site}.test`);
  await say(`$ wp search-replace ${from} https://${site}.test --skip-columns=guid --all-tables`, 500);
  await say(`Imported into \`${site}\`. Serialized values were rewritten by wp-cli.`);
  return 0;
}
