/* Mock-mode `paddock php ext ...`: the same JSON the CLI prints, kept in memory. */
import type { Row } from "./api";
import { DplError } from "./api";

type Ext = { name: string; status: string; system: boolean; global: string; installable: boolean; note: string };
const e = (name: string, status: string, o: Partial<Ext> = {}): Ext => ({ name, status, system: false, global: "", installable: false, note: "", ...o });
const MSSQL = "Needs Microsoft's ODBC driver: `brew tap microsoft/mssql-release` then `HOMEBREW_ACCEPT_EULA=Y brew install msodbcsql18`.";

/** Per PHP version, because extensions are per version. */
const byVersion: Record<string, Ext[]> = {};
const seed = (): Ext[] => [
  e("redis", "loaded", { system: true }), e("igbinary", "loaded", { system: true }), e("pcov", "loaded", { system: true }),
  e("imagick", "available"), e("xdebug", "available", { note: "Xdebug is switched per site with `paddock xdebug mode`, not here." }),
  e("swoole", "installable", { installable: true }), e("mongodb", "installable", { installable: true }), e("apcu", "installable", { installable: true }),
  e("memcached", "installable", { installable: true }), e("yaml", "installable", { installable: true }),
  e("grpc", "installable", { installable: true, note: "grpc compiles from source and can take 10+ minutes." }),
  e("sqlsrv", "installable", { installable: true, note: MSSQL }),
];
const exts = (v: string) => (byVersion[v] ??= seed());
const FORMULA: Record<string, string> = { redis: "phpredis" };

const flag = (a: string[], n: string) => { const i = a.indexOf(n); return i >= 0 ? a[i + 1] : undefined; };
const VERSION = "8.4";

/** `php ext <sub> ...` -> JSON for list/doctor. */
export function phpExtJson(args: string[], sites: Row[]): any {
  const sub = args[2];
  const siteName = flag(args, "--site");
  const site = siteName ? sites.find((s) => s.name === siteName) : undefined;
  const v = flag(args, "--php") ?? site?.php ?? VERSION;
  if (sub === "list") {
    return { php: v, site: siteName ?? null, extensions: exts(v).map((x) => ({ ...x, site: site?.php_ext_on?.includes(x.name) ? "on" : site?.php_ext_off?.includes(x.name) ? "off" : "" })) };
  }
  if (sub === "doctor") {
    const f: Row[] = [];
    if (exts(v).find((x) => x.name === "imagick")?.status === "available") f.push({ ext: "imagick", problem: "imagick needs `imagemagick`, which Homebrew does not have installed", fix: "brew install imagemagick" });
    return { php: v, findings: f };
  }
  return null;
}

/** install / enable / disable / reset. Returns the CLI's text. */
export function phpExtRun(args: string[], sites: Row[]): string {
  const [, , sub, name] = args;
  const siteName = flag(args, "--site");
  const site = siteName ? sites.find((s) => s.name === siteName) : undefined;
  if (siteName && !site) throw new DplError(`no site named \`${siteName}\`. See \`paddock sites\`.`, false);
  const v = flag(args, "--php") ?? site?.php ?? VERSION;
  const x = exts(v).find((y) => y.name === name);
  if (sub === "install") {
    if (!x || !x.installable) throw new DplError(`\`${name}\` is not on Paddock's install list.`, false);
    const plan = `To install ${name} for PHP ${v}, Paddock will run:\n  brew tap shivammathur/extensions\n  brew install shivammathur/extensions/${FORMULA[name] ?? name}@${v}`;
    if (args.includes("--dry-run")) return plan;
    x.status = "available"; x.installable = false;
    return `${plan}\nInstalled. It is not loaded yet: \`paddock php ext enable ${name} --php ${v}\`.`;
  }
  if (!x) throw new DplError(`${name} is not installed for PHP ${v}: \`paddock php ext install ${name} --php ${v}\``, false);
  if (name === "xdebug") throw new DplError("xdebug is switched per site with `paddock xdebug mode`.", false);
  if (x.status === "installable") throw new DplError(`${name} is not installed for PHP ${v}: \`paddock php ext install ${name} --php ${v}\``, false);
  if (site) {
    site.php_ext_on = (site.php_ext_on ?? []).filter((n: string) => n !== name);
    site.php_ext_off = (site.php_ext_off ?? []).filter((n: string) => n !== name);
    if (sub === "enable") site.php_ext_on.push(name);
    if (sub === "disable") site.php_ext_off.push(name);
    return `${name} is ${sub === "enable" ? "on" : sub === "disable" ? "off" : "inherit"} for ${site.name}.test. (PHP ${v}; verified with php -m and php-fpm -t)`;
  }
  if (sub === "enable") x.global = x.system ? "" : "on";
  if (sub === "disable") x.global = x.system ? "off" : "";
  return `${name} ${sub === "enable" ? "enabled" : "disabled"} globally for PHP ${v} (verified with php -m and php-fpm -t).`;
}

const ini: Row[] = [];
/** `php ini list|set|unset`: kept in memory, keyed by scope. */
export function phpIni(args: string[]): any {
  const sub = args[2], site = flag(args, "--site") ?? "";
  if (sub === "list") {
    const mine = ini.filter((x) => x.site === "" || x.site === site);
    const own = new Set(mine.filter((x) => x.site).map((x) => x.key));
    return { site: site || null, settings: mine.filter((x) => x.site || !own.has(x.key)).map((x) => ({ key: x.key, value: x.value, scope: x.site ? "site" : "global" })) };
  }
  const i = ini.findIndex((x) => x.key === args[3] && x.site === site);
  if (i >= 0) ini.splice(i, 1);
  if (sub === "set") ini.push({ key: args[3], value: args[4], site });
  return "ok";
}
