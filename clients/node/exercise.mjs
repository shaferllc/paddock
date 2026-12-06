import { EventEmitter } from "node:events";
import * as p from "./paddock.mjs";

if (process.env.PADDOCK_EXERCISE === "log") {
  p.log("warning", "remote slow 12 password=hunter2", "t");
  await p.flush();
  process.exit(0);
}

p.dump({ a: 1 }, { label: "lbl", color: "green", request: "/x" });
p.dump(1n, { label: "bigint" });
p.measure("work")();
p.query("select * from users where id = ?", [1], 12);
const mw = p.expressMiddleware(), res = new EventEmitter();
res.statusCode = 201;
mw({ method: "GET", originalUrl: "/hello?x=1" }, res, () => {});
res.emit("finish");
await p.fetchMiddleware(async () => new Response("ok", { status: 202 }))(new Request("http://x/fetch"));
p.installExceptionHook();
process.emit("uncaughtExceptionMonitor", new Error("boom"));
await p.flush();
