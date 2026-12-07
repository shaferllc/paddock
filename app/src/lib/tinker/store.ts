import { DEFAULT_SETTINGS, type Settings, type Tab } from "./types";

const TABS_KEY = "paddock.tinker.tabs";
const SET_KEY = "paddock.tinker.settings";
export const STARTER = "// Paddock Tinker: write PHP, press Cmd/Ctrl+Enter to run.\n// A trailing //? shows a value inline.\n";

export const uid = () => Math.random().toString(36).slice(2, 10);

export function newTab(n: number, site = "", conn = ""): Tab {
  return { id: uid(), title: `Scratch ${n}`, code: STARTER, site, conn, messages: [] };
}

function read<T>(key: string): T | null {
  try { const s = localStorage.getItem(key); return s ? (JSON.parse(s) as T) : null; } catch { return null; }
}
function write(key: string, v: unknown) {
  try { localStorage.setItem(key, JSON.stringify(v)); } catch { /* quota or private mode: tabs just won't persist */ }
}

export function loadTabs(): { tabs: Tab[]; active: string } {
  const saved = read<{ tabs: Tab[]; active: string }>(TABS_KEY);
  const tabs = (saved?.tabs ?? []).filter((t) => t && typeof t.id === "string" && typeof t.code === "string")
    .map((t) => ({ ...t, title: String(t.title ?? "Scratch"), site: String(t.site ?? ""), conn: String(t.conn ?? ""), messages: Array.isArray(t.messages) ? t.messages.slice(-40) : [] }));
  if (!tabs.length) { const t = newTab(1); return { tabs: [t], active: t.id }; }
  return { tabs, active: tabs.some((t) => t.id === saved?.active) ? saved!.active : tabs[0].id };
}
export const saveTabs = (tabs: Tab[], active: string) => write(TABS_KEY, { tabs, active });

export function loadSettings(): Settings {
  return { ...DEFAULT_SETTINGS, ...(read<Partial<Settings>>(SET_KEY) ?? {}) };
}
export const saveSettings = (s: Settings) => write(SET_KEY, s);
