/* The site list as the app keeps it: last known copy first (so screens paint at once), then the
 * quick list, then health. Also what only the app knows: pins, sort order, what you opened here. */
import { json, toArray, type Row } from "./api";

const read = <T>(k: string, d: T): T => { try { return JSON.parse(localStorage.getItem(k) ?? "null") ?? d; } catch { return d; } };
const write = (k: string, v: unknown) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch { /* private mode or full: just no memory */ } };

const LIST = "paddock.sites.cache", HEALTH = "paddock.sites.health", PHP = "paddock.sites.php";
let list: Row[] | null = null;

/** Last known sites, with last known health. Null before the first load ever. */
export const cachedSites = (): Row[] | null => (list ??= read<Row[] | null>(LIST, null));
const health = () => read<Record<string, Row>>(HEALTH, {});
const withHealth = (rows: Row[]) => { const h = health(); return rows.map((s) => ({ ...s, health: h[s.name] ?? s.health })); };

/** The quick list: everything but health, which `loadHealth` brings after. */
export async function loadSites(): Promise<Row[]> {
  // An older CLI doesn't know the flag; its full list is slower but works.
  list = withHealth(toArray(await json(["sites", "--no-health"]).catch(() => json("sites"))));
  write(LIST, list);
  return list;
}
/** `paddock health --json`: per-site findings. Folded into the cached list. */
export async function loadHealth(): Promise<Row[]> {
  const rows = toArray((await json<Row>("health")).sites);
  write(HEALTH, Object.fromEntries(rows.map((r) => [r.name, r.summary])));
  if (list) { list = withHealth(list); write(LIST, list); }
  return rows;
}

export const cachedPhp = (): string[] => read<string[]>(PHP, []);
export async function loadPhp(): Promise<string[]> {
  const v = toArray(await json("php")).map((p) => String(p.version));
  write(PHP, v);
  return v;
}

export const unhealthy = (s: Row) => !!s.health && s.health.ok === false && s.health.warnings + s.health.errors > 0;

/* ---- pins, order ---- */
export const pins = (): string[] => read<string[]>("paddock.sites.pins", []);
export const togglePin = (name: string) => { const p = pins(); write("paddock.sites.pins", p.includes(name) ? p.filter((x) => x !== name) : [...p, name]); };

export type Sort = "recent" | "name";
export const sortPref = (): Sort => (read<Sort>("paddock.sites.sort", "recent") === "name" ? "name" : "recent");
export const setSortPref = (v: Sort) => write("paddock.sites.sort", v);

/** Opening a site's panel here counts as using it; requests are counted by the daemon's access log (`last_used`). */
export const noteOpened = (name: string) => write("paddock.sites.opened", { ...read<Record<string, number>>("paddock.sites.opened", {}), [name]: Math.floor(Date.now() / 1000) });

/** Most recently used first; sites never used follow by name. */
export function sortSites(rows: Row[], by: Sort): Row[] {
  const opened = read<Record<string, number>>("paddock.sites.opened", {});
  const used = (s: Row) => (by === "recent" ? Math.max(s.last_used ?? 0, opened[s.name] ?? 0) : 0);
  return [...rows].sort((a, b) => used(b) - used(a) || String(a.name).localeCompare(String(b.name)));
}
