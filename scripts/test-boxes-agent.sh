#!/usr/bin/env bash
# End-to-end test of empty boxes and `paddock mcp --allow-boxes` against a real
# Docker/OrbStack, or Podman with PADDOCK_BOX_ENGINE=podman (set through the
# config file). Throwaway config folder; never talks to a running Paddock.
#   scripts/test-boxes-agent.sh [path/to/paddock]
set -u
BIN=${1:-target/debug/paddock}
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")
TMP=$(mktemp -d "${TMPDIR:-/tmp}/paddock-box-agent.XXXXXX")
LABEL=paddock-box-agent-test-$$
export PADDOCK_BOX_LABEL=$LABEL
export ENGINE=${PADDOCK_BOX_ENGINE:-docker}

cleanup() {
  # Only what this script made: everything carries its label.
  $ENGINE ps -aq --filter "label=$LABEL" | xargs $ENGINE rm -f -v >/dev/null 2>&1
  $ENGINE network ls -q --filter "label=$LABEL" | xargs $ENGINE network rm >/dev/null 2>&1
  $ENGINE image ls -q --filter "label=$LABEL" | xargs $ENGINE image rm >/dev/null 2>&1
  rm -rf "$TMP"
}
trap cleanup EXIT

APP="$TMP/shop"
mkdir -p "$APP" "$TMP/cfg/.paddock"
echo hello >"$APP/readme"
echo 'STRIPE_SECRET=sk_live_SENTINEL' >"$APP/.env"
echo .env >"$APP/.gitignore"
g() { git -C "$APP" -c user.name=t -c user.email=t@t.invalid -c commit.gpgsign=false "$@"; }
g init -q && g add -A && g commit -qm init
printf '[links.shop]\npath = "%s"\n[boxes]\nbackend = "%s"\n' "$APP" "$ENGINE" >"$TMP/cfg/.paddock/config.toml"

python3 -I - "$BIN" "$TMP" "$LABEL" <<'PY'
import json, os, subprocess, sys
BIN, TMP, LABEL = sys.argv[1:]
CFG = TMP + "/cfg"
fails = 0

def check(what, ok, got=""):
    global fails
    print("  %s %s%s" % ("ok  " if ok else "FAIL", what, "" if ok else " (got: %s)" % str(got)[:400]))
    fails += not ok

def pdk(*args):
    r = subprocess.run([BIN, "--config-dir", CFG, *args], capture_output=True, text=True, cwd=TMP)
    return r.returncode, r.stdout + r.stderr

def docker(*args):
    return subprocess.run([os.environ["ENGINE"], *args], capture_output=True, text=True).stdout.strip()

class Mcp:
    def __init__(self):
        self.p = subprocess.Popen([BIN, "--config-dir", CFG, "mcp", "--allow-boxes"],
                                  stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18"})
    def rpc(self, method, params=None):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params or {}}) + "\n")
        self.p.stdin.flush()
        return json.loads(self.p.stdout.readline())
    def call(self, tool, **args):
        r = self.rpc("tools/call", {"name": tool, "arguments": args})
        if "error" in r:
            return True, r["error"]["message"]
        return r["result"]["isError"], r["result"]["content"][0]["text"]
    def close(self):
        self.p.stdin.close()
        self.p.wait(timeout=60)

print("== empty box from the terminal")
code, out = pdk("box", "create", "--empty", "scratch", "--runtime", "python", "--no-capture")
check("created", code == 0, out)
code, out = pdk("box", "diff", "empty--scratch")
check("fresh box has no changes", "No changes" in out, out)
code, out = pdk("box", "exec", "empty--scratch", "--", "sh", "-c",
                "git log --oneline && python -c 'print(6*7)' && echo 'print(1)' > main.py && ln -s /etc/passwd escape && ls -a")
check("git workspace and runtime", "baseline" in out and "42" in out, out)
check("no .env", ".env" not in out.split(), out)
code, out = pdk("box", "diff", "empty--scratch")
check("diff shows the work", "main.py" in out, out)
code, out = pdk("box", "keep", "empty--scratch")
check("keep needs --to", code != 0 and "--to" in out, out)
os.mkdir(TMP + "/taken")
code, out = pdk("box", "keep", "empty--scratch", "--to", TMP + "/taken")
check("never into an existing folder", code != 0 and os.listdir(TMP + "/taken") == [], out)
code, out = pdk("box", "keep", "empty--scratch", "--to", TMP + "/exported")
check("exported", code == 0 and os.path.exists(TMP + "/exported/main.py"), out)
check("no symlink exported", not os.path.lexists(TMP + "/exported/escape"))

print("== MCP over stdio")
a = Mcp()
tools = sorted(t["name"] for t in a.rpc("tools/list")["result"]["tools"])
check("only box tools", tools == ["box_create", "box_diff", "box_discard", "box_exec", "box_list", "box_stop"], tools)
for other in ("list_sites", "db_query", "api_site_unlink", "box_keep"):
    err, out = a.call(other)
    check("%s is not there" % other, err and "unknown tool" in out, out)
err, out = a.call("box_create", name="open", net="open")
check("open network refused", err, out)
err, out = a.call("box_create", name="x", site="shop")
check("site refused before opt-in", err and "box allow" in out, out)
err, out = a.call("box_create", name="x", site=TMP + "/shop")
check("a folder is never a site", err and "no site named" in out, out)
err, out = a.call("box_create", name="one", runtime="python")
check("agent creates an empty box", not err, out)
err, out = a.call("box_exec", box="empty--one", command="python -c 'print(6*7)'; echo hi > f; exit 3")
check("exec returns output and status", not err and "42" in out and "exit: 3" in out, out)
err, out = a.call("box_exec", box="empty--one", command="yes | head -c 5000000")
check("output is capped", not err and len(out) < 61000 and "truncated" in out, len(out))
err, out = a.call("box_diff", box="empty--one")
check("diff over MCP", not err and '"f"' in out, out)
for tool in ("box_exec", "box_diff", "box_stop", "box_discard"):
    err, out = a.call(tool, box="empty--scratch", command="id")
    check("%s refused on the user's box" % tool, err and "you have no box" in out, out)

cid = docker("ps", "-q", "--filter", "label=paddock.box=empty--one", "--filter", "label=" + LABEL).split()
names = [docker("inspect", "-f", "{{.Name}}", c) for c in cid]
box = next(n for n in names if not n.endswith("-gw")).lstrip("/")
check("cpu and memory caps", docker("inspect", "-f", "{{.HostConfig.NanoCpus}} {{.HostConfig.Memory}}", box) == "2000000000 2147483648")
check("no mounts", docker("inspect", "-f", "{{json .Mounts}}", box) == "[]")
env = docker("inspect", "-f", "{{json .Config.Env}}", box)
check("no capture into Paddock", "INGEST" not in env and "DUMPS" not in env, env)
check("gateway holds no ingest token", "PBX_INGEST" not in docker("inspect", "-f", "{{json .Config.Env}}", box + "-gw"))

print("== the box cannot reach Paddock's API or MCP")
# 9912 is the API and dashboard; the real daemon may well be listening there.
D = "env -u HTTP_PROXY -u HTTPS_PROXY -u http_proxy -u https_proxy "
P = "curl -s -m 5 -o /dev/null -w %{http_code} "
for what, cmd, ok in [
    ("direct to the host", D + P + "http://host.docker.internal:9912/api/v1/status", ["000"]),
    ("direct to podman's host name", D + P + "http://host.containers.internal:9912/api/v1/status", ["000"]),
    ("direct to orbstack's host name", D + P + "http://host.orb.internal:9912/api/v1/status", ["000"]),
    ("through the proxy to the host", P + "--noproxy '' -x http://paddock-gw:3128 http://host.docker.internal:9912/api/v1/status", ["403"]),
    ("through the proxy to loopback", P + "--noproxy '' -x http://paddock-gw:3128 http://127.0.0.1:9912/api/v1/status", ["403"]),
    ("the gateway's relay", D + P + "http://paddock-gw:9912/api/v1/status", ["404"]),
    ("a POST to the relay", D + P + "-X POST http://paddock-gw:9912/api/v1/boxes -d '{}'", ["404"]),
]:
    err, out = a.call("box_exec", box="empty--one", command=cmd + "; true")
    got = out.split("--- stdout ---\n")[-1].split("\n")[0]
    check(what, got in ok, out)

print("== a site, once allowed")
code, out = pdk("box", "allow", "shop")
check("allow", code == 0, out)
err, out = a.call("box_create", name="two", site="shop", net="off")
check("agent boxes the site", not err, out)
err, out = a.call("box_exec", box="shop--two", command="cat readme .env")
check("code is there, the secret is not", "hello" in out and "SENTINEL" not in out, out)

print("== limits and ownership")
err, out = a.call("box_create", name="three")
check("third box", not err, out)
b = Mcp()
err, out = b.call("box_create", name="four")
check("fourth box refused", err and "already live" in out, out)
err, out = b.call("box_exec", box="empty--one", command="id")
check("another session cannot exec", err and "you have no box" in out, out)
err, out = b.call("box_discard", box="empty--one")
check("nor discard", err and "you have no box" in out, out)
check("nor see it", '"boxes":[]' in b.call("box_list")[1])
b.close()
code, out = pdk("box", "list")
check("list says who made each", "by=agent:" in out and "by=you" in out, out)
code, out = pdk("box", "agent", "empty--one", "--", "true")
check("your terminal agent is refused in it", code != 0, out)

err, out = a.call("box_discard", box="empty--three")
check("agent discards its own", not err, out)
check("containers gone", docker("ps", "-aq", "--filter", "label=paddock.box=empty--three", "--filter", "label=" + LABEL) == "")

print("== expiry")
meta = CFG + "/.paddock/boxes/shop--two/box.json"
m = json.load(open(meta))
m["expires"] = 1
json.dump(m, open(meta, "w"))
err, out = a.call("box_exec", box="shop--two", command="id")
check("expired box refuses exec", err and "expired" in out, out)
check("and is stopped", docker("ps", "-q", "--filter", "label=paddock.box=shop--two", "--filter", "label=" + LABEL) == "")

a.close()
check("the session's boxes stop when it ends", docker("ps", "-q", "--filter", "label=paddock.box=empty--one", "--filter", "label=" + LABEL) == "")
c = Mcp()
err, out = c.call("box_create", name="five")
check("ended sessions give their slots back", not err, out)
code, out = pdk("box", "stop", "--all")
check("stop --all stops everything", code == 0 and docker("ps", "-q", "--filter", "label=" + LABEL) == "", out)
c.close()

code, out = pdk("box", "audit", "--lines", "200")
for want in ('"action":"create"', '"action":"exec"', '"action":"discard"', '"action":"expire"', '"action":"allow"', "you have no box"):
    check("audit has %s" % want, want in out)

for n in ("empty--scratch", "empty--one", "shop--two", "empty--five"):
    pdk("box", "discard", n, "--yes")
check("nothing left", docker("ps", "-aq", "--filter", "label=" + LABEL) == "" and docker("network", "ls", "-q", "--filter", "label=" + LABEL) == "")
print("\nAll agent box checks passed." if not fails else "\n%d check(s) failed." % fails)
sys.exit(1 if fails else 0)
PY
