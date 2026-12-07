/* Mock `paddock open --list | --in | --set-default`: a Mac with a handful of apps installed. */
const APPS = ([
  ["cursor", "Cursor", "editor"], ["zed", "Zed", "editor"], ["iterm", "iTerm", "terminal"], ["terminal", "Terminal", "terminal"],
  ["tableplus", "TablePlus", "db"], ["dbngin", "DBngin", "db"], ["tower", "Tower", "git"], ["safari", "Safari", "browser"], ["finder", "Finder", "files"],
] as const).map(([id, label, category]) => ({ id, label, category, connects: id !== "dbngin" }));

const defaults: Record<string, string> = { editor: "cursor", terminal: "iterm", db: "tableplus", git: "tower", files: "finder" };

export const isOpenIn = (args: string[]) => args[0] === "open" && args.some((a) => a === "--list" || a === "--in" || a === "--set-default");

/** The listing object, or the line the CLI prints. */
export function openInMock(args: string[]): any {
  if (args.includes("--list")) return { apps: APPS, defaults: { ...defaults } };
  const want = args[args.indexOf(args.includes("--in") ? "--in" : "--set-default") + 1];
  const app = APPS.find((a) => a.id === want) ?? APPS.find((a) => a.id === defaults[want]);
  if (!app) throw new Error(`unknown app \`${want}\``);
  if (args.includes("--set-default")) { defaults[app.category] = app.id; return `${app.label} is now the default ${app.category} app.`; }
  (window as any).__openedIn = args.join(" ");
  return `Opened in ${app.label}.`;
}
