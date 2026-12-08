/* Mock mode: two boxes, in memory. No engine, no daemon. */
type Row = Record<string, any>;

const boxes: Row[] = [
  { name: "acme-shop--checkout", net: "allow", running: true, port: 32770, sessions: ["claude"], root: "/Users/tom/Sites/acme-shop", db: { engine: "postgres", redacted: true } },
  { name: "blog--upgrade", net: "off", running: false, port: null, sessions: [], root: "/Users/tom/Sites/blog", db: null },
  { name: "empty--spike", net: "allow", running: true, port: 32771, sessions: [], root: "", db: null, empty: true, creator: "agent:3f9a1c" },
];
const find = (n: string) => boxes.find((b) => b.name === n);

export function boxJson(args: string[]) {
  if (args[1] === "diff") {
    return { name: args[2], files: ["app/Checkout.php", "composer.json"], review: ["composer.json"], warnings: ["skipped new or changed symlink escape"], truncated: false,
      patch: "diff --git a/app/Checkout.php b/app/Checkout.php\n-return false;\n+return true; // <img src=x onerror=alert(1)>\n" };
  }
  return { boxes: boxes.map((b) => ({ ...b })) };
}

export function boxRun(args: string[]): string {
  const [, verb] = args;
  if (verb === "create") {
    const rest = args.slice(args.indexOf("--") + 1);
    const empty = args.includes("--empty");
    const [site, task] = empty ? ["empty", rest[0]] : rest;
    const net = args.find((a) => a.startsWith("--net="))!.slice(6);
    boxes.push({ name: `${site}--${task}`, net, running: true, port: 32800, sessions: [], root: empty ? "" : `/Users/tom/Sites/${site}`, db: null, empty });
    return "Box is up";
  }
  if (verb === "logs") return args.includes("--gateway") ? "ALLOW registry.npmjs.org:443\nDENY http://example.com/ not on the allow-list" : "PHP 8.4 Development Server started";
  const b = find(args[2]);
  if (!b) throw new Error(`no box named \`${args[2]}\``);
  if (verb === "stop") { b.running = false; b.sessions = []; }
  if (verb === "start") b.running = true;
  if (verb === "discard") boxes.splice(boxes.indexOf(b), 1);
  return "ok";
}
