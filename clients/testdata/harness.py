#!/usr/bin/env python3
"""Capture server and payload checker for clients/test.sh.

  harness.py serve PORTFILE OUTFILE   accept POSTs on a random port, append {"path","body"} lines to OUTFILE
  harness.py checklog LANG OUTFILE        assert the single remote log post (PADDOCK_EXERCISE=log run)
  harness.py check LANG OUTFILE [nolog]  assert the payloads every client's exercise script should produce
"""
import json
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer


def serve(portfile, outfile):
    class H(BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers.get("content-length", 0))).decode("utf-8", "replace")
            with open(outfile, "a") as f:
                f.write(json.dumps({"path": self.path, "ctype": self.headers.get("content-type"), "origin": self.headers.get("origin"), "env": self.headers.get("x-paddock-env"), "auth": self.headers.get("authorization"), "body": body}) + "\n")
            self.send_response(200)
            self.send_header("content-length", "2")
            self.end_headers()
            self.wfile.write(b"ok")

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), H)
    open(portfile, "w").write(str(srv.server_port))
    srv.serve_forever()


def check(lang, outfile, nolog=False):
    posts = [json.loads(l) for l in open(outfile) if l.strip()]
    dumps, envs = [], []
    for p in posts:
        if p["path"].endswith("/logs"):
            continue
        if p["path"] == "/" or p["path"].endswith("/dumps"):
            try:
                dumps.append(json.loads(p["body"]))
            except ValueError:
                dumps.append({"_bad_json": p["body"]})
        elif p["path"].endswith("/envelope/"):
            envs.append(p)
    results = []

    def ok(name, cond):
        results.append((name, bool(cond)))

    def of(t, **kw):
        return [d for d in dumps if d.get("type") == t and all(d.get(k) == v for k, v in kw.items())]

    num = lambda x: isinstance(x, (int, float)) and not isinstance(x, bool)
    ok("every dump post is valid JSON", not any("_bad_json" in d for d in dumps))
    ok("no Origin header sent", all(p["origin"] is None for p in posts))
    ok("all events carry a site", dumps and all(isinstance(d.get("site"), str) and d["site"] for d in dumps))

    want = "staging"  # test.sh exports PADDOCK_ENV=staging
    ok("every dump carries environment=%s" % want, dumps and all(d.get("environment") == want for d in dumps))
    ok("every post carries X-Paddock-Env: %s" % want, posts and all(p["env"] == want for p in posts))

    d = of("dump", label="lbl")
    ok("dump: label/color/value", d and d[0].get("color") == "green" and "a" in json.dumps(d[0].get("value")))
    if lang != "rust":
        ok("dump: request field", d and d[0].get("request") == "/x")
    odd = {"go": "unencodable", "node": "bigint"}.get(lang, "odd")
    if lang != "rust":
        ok("dump: unencodable value still posts", of("dump", label=odd))

    for a in ("start", "stop"):
        m = of("measure", name="work", action=a)
        ok("measure: " + a, m and num(m[0].get("time_ms")))
    st = [d["action"] for d in dumps if d.get("type") == "measure"]
    ok("measure: start before stop", st[:2] == ["start", "stop"])

    q = of("query", sql="select * from users where id = ?")
    ok("query: bindings/time_ms", q and "1" in json.dumps(q[0].get("bindings")) and num(q[0].get("time_ms")) and abs(q[0]["time_ms"] - 12) < 1)
    if lang == "php" and any("pdo" in str(x).lower() or x.get("sql") == "create table t (id int)" for x in dumps for _ in [0]):
        ok("php PDO: exec + prepared execute recorded", of("query", sql="create table t (id int)") and (of("query", sql="select * from t where id = ?") or [{}])[0].get("bindings") == [7])

    r = of("request", url="/hello?x=1")
    ok("request: method/status/time_ms", r and r[0].get("method") == "GET" and r[0].get("status") in (201,) and num(r[0].get("time_ms")))
    if lang == "node":
        ok("request: fetch middleware", of("request", url="/fetch", status=202))
    if lang == "python":
        ok("request: ASGI middleware", of("request", url="/asgi", status=202))

    if lang in ("go", "python") or (lang == "rust" and not nolog):
        lg = [d for d in dumps if str(d.get("label", "")).startswith("log:")]
        ok("log: forwarded as labelled dump", lg and "slow" in json.dumps(lg[0].get("value")))

    ok("error: envelope posted", envs)
    evs = []
    for e in envs:
        ls = e["body"].split("\n")
        try:
            hdr, item, ev = json.loads(ls[0]), json.loads(ls[1]), json.loads(ls[2])
            evs.append((e, hdr, item, ev))
        except Exception:
            pass
    ok("error: envelope is header/item/event lines", envs and len(evs) == len(envs) and all(i == {"type": "event"} for _, _, i, _ in evs))
    ok("error: path is /api/1/envelope/", envs and all(e["path"] == "/api/1/envelope/" for e in envs))
    ok("error: event carries environment", evs and all(ev.get("environment") == want for _, _, _, ev in evs))
    boom = [ev for _, _, _, ev in evs if ev.get("exception", {}).get("values", [{}])[0].get("value") == "boom"]
    ok("error: exception with message", boom)
    if boom:
        v = boom[0]["exception"]["values"][0]
        fr = v["stacktrace"]["frames"]
        ok("error: stack frames with file/line/function", fr and (any if lang == "rust" else all)(f.get("filename") and f.get("lineno") for f in fr))
        ok("error: type/event_id/platform", v.get("type") and len(boom[0].get("event_id", "")) == 32 and boom[0].get("platform"))
    if lang == "go":
        ok("error: Capture(err)", any(ev["exception"]["values"][0]["value"] == "plain error" for _, _, _, ev in evs))
        fr = boom[0]["exception"]["values"][0]["stacktrace"]["frames"] if boom else []
        ok("error: Go stack names the panicking func last", fr and "TestExercise" in fr[-1]["function"] + fr[-2]["function"] + fr[-3]["function"] + fr[-4]["function"])

    bad = [n for n, c in results if not c]
    for n in bad:
        print("    FAIL", n)
    print("%d/%d" % (len(results) - len(bad), len(results)))
    sys.exit(1 if bad else 0)


def checklog(lang, outfile):
    posts = [json.loads(l) for l in open(outfile) if l.strip()]
    logs = [p for p in posts if p["path"] == "/ingest/logs"]
    results = []

    def ok(name, cond):
        results.append((name, bool(cond)))

    ok("remote log: exactly one POST to /ingest/logs", len(logs) == 1)
    ok("remote log: no post to /ingest/dumps", not any(p["path"].endswith("/dumps") for p in posts))
    ok("remote log: no other posts", len(posts) == len(logs))
    p = logs[0] if logs else {"auth": None, "env": None, "body": ""}
    try:
        b = json.loads(p["body"])
    except ValueError:
        b = {}
    ok("remote log: Authorization Bearer pdk_test", p["auth"] == "Bearer pdk_test")
    ok("remote log: X-Paddock-Env staging", p["env"] == "staging")
    ok("remote log: level warning", b.get("level") in ("warning", "warn"))
    ok("remote log: message", "remote slow 12" in str(b.get("message")))
    ok("remote log: environment/site", b.get("environment") == "staging" and b.get("site") == "clients-test")
    t = b.get("time")
    ok("remote log: time is integer epoch ms", isinstance(t, int) and not isinstance(t, bool) and t > 1e12)
    bad = [n for n, c in results if not c]
    for n in bad:
        print("    FAIL", lang, n)
    print("%d/%d" % (len(results) - len(bad), len(results)))
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        serve(sys.argv[2], sys.argv[3])
    elif sys.argv[1] == "checklog":
        checklog(sys.argv[2], sys.argv[3])
    else:
        check(sys.argv[2], sys.argv[3], "nolog" in sys.argv[4:])
