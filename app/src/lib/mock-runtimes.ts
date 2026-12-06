/* Dev-only fixtures for `paddock runtime list|which|use|install|default|remove` (the managed language runtimes).
 * Which sites use which language is fixed below; pins, installs, defaults and removals really change this state
 * so the Runtimes screens and each site's Runtimes section can be walked through. `?runtime=fail` makes installs fail. */
import { DplError, type Row } from "./api";

const params = new URLSearchParams(location.search);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export const RUNTIME_VERBS = ["list", "which", "use", "install", "default", "remove"];
const LABEL: Record<string, string> = { go: "Go", rust: "Rust", ruby: "Ruby", node: "Node.js", python: "Python", bun: "Bun", deno: "Deno", java: "Java", dotnet: ".NET SDK", elixir: "Elixir" };
const PIN_FILE: Record<string, string> = { go: "paddock.toml", rust: "rust-toolchain.toml", ruby: ".ruby-version", node: ".nvmrc", python: ".python-version", bun: ".bun-version", deno: ".dvmrc", java: ".java-version", dotnet: "global.json", elixir: "paddock.toml" };
const LANGS = Object.keys(LABEL);

const installed: Record<string, string[]> = {
  go: ["1.23.4", "1.21.9"], rust: ["1.82.0"], ruby: ["3.3.0"], node: ["22.11.0", "20.18.1"], python: ["3.12.7", "3.11.9"], bun: [], deno: [], java: ["21.0.5"], dotnet: [], elixir: ["1.17.3"],
};
const defaults: Record<string, string | null> = { go: "1.23.4", rust: "1.82.0", ruby: "3.3.0", node: "22.11.0", python: "3.12.7", bun: null, deno: null, java: "21.0.5", dotnet: null, elixir: "1.17.3" };
const available: Record<string, string[]> = {
  go: ["1.24.1", "1.23.4", "1.22.9", "1.21.9"], rust: ["1.83.0"], ruby: ["3.4.1", "3.3.0", "3.2.4"], node: ["24.0.0", "22.11.0", "20.18.1", "18.20.4"],
  python: ["3.13.1", "3.12.7", "3.11.9", "3.10.15"], bun: ["1.4.5", "1.4.4", "1.3.9"], deno: ["2.9.8", "2.9.7"], java: ["25", "21", "17", "11", "8"], dotnet: ["9.0.321", "8.0.420"], elixir: ["1.18.4", "1.17.3", "1.16.3"],
};
const VENDOR_FULL: Record<string, (v: string) => string> = { java: (v) => `${v}.0.5`, rust: (v) => v };
const exact = (lang: string, v: string) => (VENDOR_FULL[lang] && !/\./.test(v) ? VENDOR_FULL[lang](v) : v);

/** What each site's project files say, per language: a pin (file + text) or just "uses it". */
type Use = { pin?: string; file?: string; at_least?: boolean; range?: boolean; venv?: boolean };
const uses: Record<string, Record<string, Use>> = {
  beacon: { node: { pin: "22", file: ".nvmrc" } },
  ledger: { go: { pin: "1.21", file: "go.mod", at_least: true } },
  quarry: { rust: { pin: "1.82.0", file: "rust-toolchain.toml" } },
  ballast: { rust: { pin: "1.80.0", file: "rust-toolchain.toml" }, dotnet: { pin: "9.0.300", file: "global.json" } },
  fathom: { node: { pin: "20", file: ".nvmrc" }, python: { pin: ">=3.10,<3.12", file: "pyproject.toml", range: true, venv: true } },
  mast: { node: {}, bun: {}, elixir: { pin: "~> 1.17", file: "mix.exs", range: true } },
};

const dir = (lang: string, v: string) => `/Users/tom/.paddock/runtimes/${lang}/${v}`;
const matches = (have: string, want: string) => have === want || have.startsWith(want + ".");
const sat = (v: string, range: string) => {
  const m = [...range.matchAll(/(>=|<)\s*(\d+)\.(\d+)/g)];
  const [maj, min] = v.split(".").map(Number);
  return m.every(([, op, a, b]) => (op === ">=" ? maj > +a || (maj === +a && min >= +b) : maj < +a || (maj === +a && min < +b)));
};

function resolve(lang: string, u: Use) {
  const all = installed[lang];
  const warnings: string[] = [];
  if (u.pin) {
    const hit = u.range ? all.find((v) => sat(v, u.pin!)) : all.find((v) => matches(v, u.pin!)) ?? (u.at_least ? all.find((v) => parseFloat(v) >= parseFloat(u.pin!)) : undefined);
    if (hit) return { version: hit, why: "pin", warnings };
    warnings.push(`${u.file} asks for ${LABEL[lang]} ${u.pin}, which is not installed; falling back`);
  }
  const d = defaults[lang];
  return d && all.includes(d) ? { version: d, why: "default", warnings } : { version: null as string | null, why: "none", warnings };
}

function report(lang: string, u: Use): Row {
  const r = resolve(lang, u);
  return { lang, label: LABEL[lang], detected: true, version: r.version, dir: r.version ? dir(lang, r.version) : null, why: r.why, file: u.file ?? null, pin: u.pin ?? null,
    at_least: !!u.at_least, range: !!u.range, installed: [...installed[lang]], default: defaults[lang], venv: u.venv ? "/Users/tom/Projects/app/.venv" : null, warnings: r.warnings };
}

export function runtimeJson(args: string[], siteNamed: (n: string) => Row | undefined): any {
  const [, verb] = args;
  const opt = (k: string) => { const i = args.indexOf(k); return i > 0 ? args[i + 1] : undefined; };
  if (verb === "list") {
    const only = args[2] && !args[2].startsWith("--") ? args[2] : null;
    return LANGS.filter((l) => !only || l === only).map((l) => ({ lang: l, label: LABEL[l], default: defaults[l],
      installed: installed[l].map((v) => ({ version: v, dir: dir(l, v), default: defaults[l] === v })), available: args.includes("--available") ? available[l] : null }));
  }
  if (verb === "which") {
    const name = opt("--site");
    const s = name ? siteNamed(name) : undefined;
    if (name && !s) throw new DplError(`no site named \`${name}\` (see \`paddock sites\`)`);
    const u = (name && uses[name]) || {};
    return { path: s?.path ?? "/Users/tom/Projects", site: name ?? null, langs: Object.entries(u).map(([l, x]) => report(l, x)) };
  }
  if (verb === "install") return installRun(args);
  throw new DplError(`Not available in preview: paddock ${args.join(" ")}`);
}

async function installRun(args: string[]): Promise<string> {
  const [, , lang, want] = args;
  if (!LABEL[lang]) throw new DplError(`\`${lang}\` is not a managed runtime (${LANGS.join(", ")})`);
  await sleep(500);
  if (params.get("runtime") === "fail") throw new DplError(`could not fetch the ${LABEL[lang]} listing: connection refused`);
  const v = exact(lang, !want || want === "latest" ? available[lang][0] : available[lang].find((a) => matches(a, want)) ?? want);
  if (installed[lang].includes(v)) throw new DplError(`${LABEL[lang]} ${v} is already installed`);
  installed[lang] = [v, ...installed[lang]];
  const first = !defaults[lang];
  if (first) defaults[lang] = v;
  return JSON.stringify({ lang, version: v, dir: dir(lang, v), default: first });
}

export async function runtimeRun(args: string[]): Promise<string> {
  const [, verb, lang, ver] = args;
  if (verb === "install") return installRun(args);
  if (!LABEL[lang]) throw new DplError(`\`${lang}\` is not a managed runtime (${LANGS.join(", ")})`);
  const hit = ver ? installed[lang].find((v) => matches(v, ver)) : undefined;
  if (verb === "use") {
    if (!hit) throw new DplError(`${LABEL[lang]} ${ver} is not installed (\`paddock runtime install ${lang} ${ver}\`)`);
    const site = args[args.indexOf("--site") + 1];
    (uses[site] ??= {})[lang] = { pin: hit, file: PIN_FILE[lang], venv: uses[site]?.[lang]?.venv };
    return JSON.stringify({ lang, version: hit, file: `/Users/tom/Projects/${site}/${PIN_FILE[lang]}`, site });
  }
  if (verb === "default") {
    if (!hit) throw new DplError(`${LABEL[lang]} ${ver} is not installed`);
    defaults[lang] = hit;
    return `Default ${LABEL[lang]}: ${hit}`;
  }
  if (verb === "remove") {
    if (!hit) throw new DplError(`${LABEL[lang]} ${ver} is not installed`);
    installed[lang] = installed[lang].filter((v) => v !== hit);
    if (defaults[lang] === hit) defaults[lang] = installed[lang][0] ?? null;
    return `Removed ${LABEL[lang]} ${hit}`;
  }
  throw new DplError(`Not available in preview: paddock ${args.join(" ")}`);
}
