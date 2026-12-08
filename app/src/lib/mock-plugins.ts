/** Fixtures for `paddock plugin …` in plain `vite dev`. */
type Row = Record<string, any>;

const mk = (name: string, status: string, manifest: Row, capabilities: string[]): Row => ({
  name, status, hash: `hash-of-${name}`, error: null, dir: `/Users/tom/.paddock/plugins/${name}`,
  source: `/Users/tom/plugins/${name}`, commit: null, files: ["paddock-plugin.toml", "run.sh"], manifest, capabilities,
});
let plugins: Row[] = [
  mk("disk-report", "enabled", { description: "How big a project is.", pages: [{ id: "sizes", title: "Disk use", site: true }, { id: "history", title: "Disk history", site: false }] }, ['site tab "Disk use" runs ["sh", "run.sh"]']),
  mk("env-check", "needs approval", { description: "Missing .env keys.", mcp: [{ name: "missing", read_only: true }] }, ['hook: on site.linked runs ["sh", "run.sh"]']),
];

export function pluginJson(args: string[]): any {
  const [, verb, name, id] = args;
  if (verb === "list") return plugins;
  if (verb === "info") return plugins.find((p) => p.name === name);
  // Hostile on purpose: the frame must not run it.
  if (verb === "page") return { title: id, html: `<p>Report for ${name}</p><script>parent.__escaped = true</script>` };
}

export function pluginRun(args: string[]): string {
  const [, verb, name] = args;
  (window as any).__pluginRuns = [...((window as any).__pluginRuns ?? []), args.join(" ")];
  const p = plugins.find((x) => x.name === name);
  if (verb === "install") plugins.push(mk(name.split("/").pop()!, "needs approval", { description: "New." }, ['command x:y runs ["sh"]']));
  if (verb === "approve" || verb === "enable") p!.status = "enabled";
  if (verb === "disable") p!.status = "disabled";
  if (verb === "remove") plugins = plugins.filter((x) => x.name !== name);
  return "ok";
}
