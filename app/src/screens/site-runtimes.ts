/* Per-site language versions. The Runtimes section of a site's Server tab lists each language the project uses
 * (found by its files: go.mod, pyproject.toml, package.json, pom.xml, global.json, mix.exs...), the version it resolves to and why, and
 * a picker to pin another installed version or install one first. Pinning is `paddock runtime use`, which writes the
 * language's own pin file (.python-version, .nvmrc, ...) in the project. Installing asks first and says where it
 * comes from. Also exports the managed-versions list the Runtimes screens share. */
import { h, btn, pill, select, card, empty, dialog, confirmDialog, toast, listRow, listCard, mono, type Tone } from "../lib/dom";
import { json, run, toArray, friendly, type Row } from "../lib/api";
import { act } from "../lib/ctx";
import { note, type DAct } from "../lib/ui";

/** Languages Paddock installs and where each comes from (shown in the confirm). */
export const LANGS: Record<string, { label: string; icon: string; from: string; pins: string }> = {
  go: { label: "Go", icon: "terminal", from: "go.dev", pins: "go.mod or paddock.toml" },
  rust: { label: "Rust", icon: "box", from: "static.rust-lang.org", pins: "rust-toolchain.toml" },
  ruby: { label: "Ruby", icon: "sparkle", from: "cache.ruby-lang.org (built from source)", pins: ".ruby-version" },
  node: { label: "Node.js", icon: "node", from: "nodejs.org", pins: ".nvmrc" },
  python: { label: "Python", icon: "terminal", from: "github.com/astral-sh/python-build-standalone", pins: ".python-version" },
  bun: { label: "Bun", icon: "bolt", from: "github.com/oven-sh/bun", pins: ".bun-version" },
  deno: { label: "Deno", icon: "box", from: "github.com/denoland/deno", pins: ".dvmrc" },
  java: { label: "Java (Temurin JDK)", icon: "cog", from: "Adoptium (github.com/adoptium)", pins: ".java-version" },
  dotnet: { label: ".NET SDK", icon: "cpu", from: "builds.dotnet.microsoft.com (Microsoft's release metadata, sha512)", pins: "global.json" },
  elixir: { label: "Elixir", icon: "gauge", from: "github.com/elixir-lang/elixir, with Erlang/OTP from github.com/erlef/otp_builds (macOS)", pins: "mix.exs or paddock.toml" },
};

const INSTALL_MORE = "__install__";

/** "Install a version": ask the vendor what exists, confirm, install, optionally pin it for `site`. */
export async function installDialog(lang: string, opts: { site?: string; onDone?: () => void } = {}) {
  const meta = LANGS[lang] ?? { label: lang, icon: "box", from: "the vendor", pins: "" };
  const box = h("div", { class: "grid" }, h("p", { class: "dim", style: "margin:0" }, "Looking up versions…"));
  const d = dialog({ title: `Install ${meta.label}`, sub: opts.site ? `For ${opts.site}` : undefined, body: box, actions: [btn("Cancel", () => d.close(), { kind: "ghost" })] });
  let versions: string[] = [];
  try { versions = toArray((toArray(await json(["runtime", "list", lang, "--available"]))[0] ?? {}).available).map(String); }
  catch (e) { box.replaceChildren(h("p", { class: "dim", style: "margin:0" }, friendly(e).message)); return; }
  if (!versions.length) { box.replaceChildren(h("p", { class: "dim", style: "margin:0" }, "Couldn't get the list of versions. Check your connection and try again.")); return; }
  const pick = select({ aria: `${meta.label} version to install`, value: versions[0], options: versions.map((v) => ({ value: v, label: v })) });
  box.replaceChildren(pick, h("p", { class: "dim", style: "margin:0" }, `Downloaded over HTTPS from ${meta.from} and checked against the vendor's published checksum before anything is unpacked.`));
  d.el.querySelector(".dlg-foot")?.append(btn("Install", async () => {
    const v = pick.value;
    const ok = await confirmDialog({ title: `Install ${meta.label} ${v}?`, confirm: "Download and install",
      message: `Paddock downloads ${meta.label} ${v} from ${meta.from}, verifies its checksum and keeps it under ~/.paddock/runtimes.${opts.site ? ` Then it pins ${opts.site} to it (${meta.pins}).` : ""} Nothing outside ~/.paddock is changed.` });
    if (!ok) return;
    d.close();
    toast(`Installing ${meta.label} ${v}…`);
    const done = await act(async () => {
      const r = JSON.parse((await run(["runtime", "install", lang, v, "--json"])) || "{}");
      if (opts.site && r.version) await run(["runtime", "use", lang, r.version, "--site", opts.site]);
    }, `${meta.label} ${v} installed${opts.site ? ` and pinned for ${opts.site}` : ""}`, { reload: false });
    if (done) opts.onDone?.();
  }, { kind: "primary", icon: "download" }));
}

const WHY = (l: Row): string => {
  if (l.why === "pin") return `${l.file} says ${l.pin}${l.at_least ? " or newer" : ""}`;
  if (l.why === "default") return l.file ? `${l.file} says ${l.pin}, which isn't installed. Using Paddock's default.` : "Nothing pins it here. Using Paddock's default.";
  return l.file ? `${l.file} says ${l.pin}, which isn't installed` : "No version is installed";
};

/** The Runtimes section of a site: one row per language the project uses. */
export async function runtimesBlock(s: Row, dact: DAct): Promise<Node> {
  const wrap = h("div", { class: "grid", "data-testid": "site-runtimes" });
  const paint = async () => {
    const r = await json(["runtime", "which", "--site", s.name]);
    const langs = toArray(r.langs);
    if (!langs.length) { wrap.replaceChildren(card(empty("cpu", "No languages found", "Paddock looks for go.mod, package.json, pyproject.toml, Gemfile, pom.xml and the like."))); return; }
    wrap.replaceChildren(listCard(...langs.map((l) => {
      const meta = LANGS[l.lang] ?? { label: l.label, icon: "box", from: "", pins: "" };
      const installed = toArray(l.installed).map(String);
      const tone: Tone = l.version ? (l.warnings?.length ? "warn" : "ok") : "bad";
      const opts = [...(l.version ? [] : [{ value: "", label: "Not installed" }]), ...installed.map((v) => ({ value: v, label: v })), { value: INSTALL_MORE, label: "Install another version…" }];
      const picker = select({ aria: `${meta.label} version for ${s.name}`, value: l.version ?? "", small: true, options: opts, onchange: async (v) => {
        if (v === INSTALL_MORE) { picker.value = l.version ?? ""; installDialog(l.lang, { site: s.name, onDone: () => { paint(); } }); return; }
        if (!v || v === l.version) return;
        await dact(() => run(["runtime", "use", l.lang, v, "--site", s.name]), `${meta.label} ${v} pinned for ${s.name}`);
        paint();
      } });
      const details = [WHY(l), ...(l.venv ? [`Python runs from the project's .venv`] : []), ...toArray(l.warnings).map((w) => String(w))].join(". ");
      return listRow({ icon: meta.icon, tone: tone === "ok" ? "on" : tone, title: meta.label,
        badge: l.version ? pill(l.version, tone === "ok" ? "ok" : "warn") : pill("none", "bad"), desc: details, trailing: [picker] });
    })), note("Picking a version writes the project's own pin file, so the terminal, your teammates and Paddock all agree."));
  };
  await paint();
  return wrap;
}

/** Managed versions of one language, with make-default and remove, for the Runtimes screens. */
export async function managedList(lang: string): Promise<Node> {
  const meta = LANGS[lang] ?? { label: lang, icon: "box", from: "", pins: "" };
  const wrap = h("div", { class: "grid", "data-testid": `managed-${lang}` });
  const paint = async () => {
    const row = toArray(await json(["runtime", "list", lang]))[0] ?? {};
    const inst = toArray(row.installed);
    wrap.replaceChildren(inst.length ? listCard(...inst.map((i) => listRow({ icon: h("div", { class: `row-ico ${i.default ? "on" : ""}` }, String(i.version).split(".").slice(0, 2).join(".")),
      title: `${meta.label} ${i.version}`, badge: i.default ? pill("Default", "accent") : null, desc: mono(String(i.dir).replace(/^.*\/\.paddock\//, "~/.paddock/")),
      trailing: [
        i.default ? null : btn("Make default", () => act(() => run(["runtime", "default", lang, i.version]), `${meta.label} ${i.version} is now the default`, { reload: false }).then(paint), { small: true }),
        btn(null, async () => { if (await confirmDialog({ title: `Remove ${meta.label} ${i.version}?`, message: "Projects pinned to it fall back to another version until you install it again.", confirm: "Remove", danger: true })) { await act(() => run(["runtime", "remove", lang, i.version]), `${meta.label} ${i.version} removed`, { reload: false }); paint(); } },
          { icon: "trash", aria: `Remove ${meta.label} ${i.version}`, kind: "ghost", small: true })] })))
      : card(empty(meta.icon, `No ${meta.label} installed`, `Install one and ${meta.pins ? `pin it per project with ${meta.pins}` : "choose it per project"}.`, btn(`Install ${meta.label}`, () => installDialog(lang, { onDone: paint }), { kind: "primary", icon: "download" }))));
  };
  await paint();
  return wrap;
}
