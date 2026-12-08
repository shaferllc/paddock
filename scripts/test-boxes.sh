#!/usr/bin/env bash
# End-to-end isolation test for `paddock box` against a real engine: Docker or
# OrbStack, or Podman with PADDOCK_BOX_ENGINE=podman.
# Uses a throwaway config folder and project; never talks to a running Paddock.
# Fails if anything that must be blocked is reachable.
#   scripts/test-boxes.sh [path/to/paddock]
set -u
BIN=${1:-target/debug/paddock}
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")
TMP=$(mktemp -d "${TMPDIR:-/tmp}/paddock-box-test.XXXXXX")
export PADDOCK_BOX_LABEL=paddock-box-test
ENGINE=${PADDOCK_BOX_ENGINE:-docker}
INGEST_PORT=$((20000 + RANDOM % 10000))
SECRET_PORT=$((30000 + RANDOM % 10000))
export PADDOCK_INGEST_PORT=$INGEST_PORT
FAILS=0

pdk() { "$BIN" --config-dir "$TMP/cfg" "$@"; }
ok() { echo "  ok   $1"; }
bad() { echo "  FAIL $1"; FAILS=$((FAILS + 1)); }
# check <description> <expected-substring> <command...>
has() { local d=$1 w=$2; shift 2; local o; o=$("$@" 2>&1); case $o in *"$w"*) ok "$d" ;; *) bad "$d (got: $(echo "$o" | head -3))" ;; esac; }
hasnt() { local d=$1 w=$2; shift 2; local o; o=$("$@" 2>&1); case $o in *"$w"*) bad "$d" ;; *) ok "$d" ;; esac; }
in_box() { pdk box exec "$BOX" -- sh -c "$1"; }

cleanup() {
  kill $HOST_PIDS 2>/dev/null
  # Only what this script made: everything carries the test label.
  $ENGINE ps -aq --filter label=paddock-box-test | xargs $ENGINE rm -f -v >/dev/null 2>&1
  $ENGINE network ls -q --filter label=paddock-box-test | xargs $ENGINE network rm >/dev/null 2>&1
  rm -rf "$TMP"
}
HOST_PIDS=""
trap cleanup EXIT

# Stand-ins for host services: a "secret" one on loopback and one on every
# interface, plus a recorder where Paddock's ingest listener would be.
cat >"$TMP/host.py" <<'PY'
import http.server, sys
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self): self.reply()
    def do_POST(self): self.reply()
    def reply(self):
        body = self.rfile.read(int(self.headers.get("content-length") or 0))
        if len(sys.argv) > 3:
            with open(sys.argv[3], "a") as f:
                f.write("%s %s auth=%s %s\n" % (self.command, self.path, self.headers.get("authorization"), body.decode("utf-8", "replace")[:300].replace("\n", " ")))
        self.send_response(200); self.end_headers(); self.wfile.write(b"HOST-SERVICE-REACHED")
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer((sys.argv[1], int(sys.argv[2])), H).serve_forever()
PY
python3 "$TMP/host.py" 127.0.0.1 "$INGEST_PORT" "$TMP/ingest.log" & HOST_PIDS="$HOST_PIDS $!"
python3 "$TMP/host.py" 0.0.0.0 "$SECRET_PORT" & HOST_PIDS="$HOST_PIDS $!"

APP="$TMP/shop"
mkdir -p "$APP/public" "$APP/database" "$APP/vendor/acme"
cd "$APP" || exit 1
echo '<?php echo "hello from the box";' >public/index.php
echo '{}' >composer.json
printf '.env\n/vendor\n/database/*.sqlite\n' >.gitignore
printf 'APP_NAME=Shop\nSTRIPE_SECRET=sk_live_SENTINEL\nDB_CONNECTION=sqlite\n' >.env
echo '{"token":"AUTHJSON_SENTINEL"}' >vendor/acme/auth.json
echo '<?php // lib' >vendor/acme/lib.php
sqlite3 database/database.sqlite "create table users(id integer, email text, password text); insert into users values (1,'real@person.test','PASSWORD_SENTINEL');"
g() { git -c user.name=t -c user.email=t@t.invalid -c commit.gpgsign=false "$@"; }
g init -q && g add -A && g commit -qm init
ORIG_HEAD=$(git rev-parse HEAD)
cd "$TMP" || exit 1
mkdir -p "$TMP/cfg/.paddock"
printf '[boxes]\nbackend = "%s"\n' "$ENGINE" >"$TMP/cfg/.paddock/config.toml"

echo "== create (allow-list)"
pdk box create "$APP" allow --allow-host localtest.me --allow-host .nip.io --cpus 1 --memory 1g || exit 1
BOX=shop--allow
CID=$($ENGINE ps --filter label=paddock.box=$BOX --filter label=paddock-box-test --format '{{.Names}}' | grep -v -- '-gw$')
PORT=$(pdk box list | grep -o '127.0.0.1:[0-9]*' | head -1)
sleep 2
has "app is served on loopback" "hello from the box" curl -s -m 10 "http://$PORT/"

echo "== nothing of the host is inside"
hasnt ".env secret is absent" sk_live_SENTINEL in_box 'cat .env; env'
has "safe .env keys survive" "APP_NAME=Shop" in_box 'cat .env'
hasnt "vendor auth.json is absent" AUTHJSON_SENTINEL in_box 'cat vendor/acme/auth.json'
has "vendor code is present" lib in_box 'cat vendor/acme/lib.php'
hasnt "database copy is redacted" PASSWORD_SENTINEL in_box 'cat database/database.sqlite'
has "no mounts" "[]" $ENGINE inspect -f '{{json .Mounts}}' "$CID"
if [ "$ENGINE" = podman ]; then
  has "no effective capabilities" 'null' $ENGINE inspect -f '{{json .EffectiveCaps}}' "$CID"
else
  has "all capabilities dropped" '["ALL"]' $ENGINE inspect -f '{{json .HostConfig.CapDrop}}' "$CID"
fi
has "empty bounding set" "CapBnd:	0000000000000000" in_box 'grep CapBnd /proc/self/status'
has "memory limit" 1073741824 $ENGINE inspect -f '{{.HostConfig.Memory}}' "$CID"
has "runs unprivileged" "uid=1000" in_box id
has "no docker socket" "absent" in_box '[ -e /var/run/docker.sock ] || [ -e /run/podman/podman.sock ] || echo absent'

echo "== direct network (proxy variables removed): nothing"
D='env -u HTTP_PROXY -u HTTPS_PROXY -u http_proxy -u https_proxy'
for u in http://1.1.1.1/ https://registry.npmjs.org/ http://169.254.169.254/latest/meta-data/ \
  "http://host.docker.internal:$SECRET_PORT/" "http://host.orb.internal:$SECRET_PORT/" \
  "http://0.250.250.254:$SECRET_PORT/" "http://192.168.215.1:$SECRET_PORT/" "http://172.17.0.1:$SECRET_PORT/"; do
  has "direct $u fails" "BLOCKED" in_box "$D curl -s -m 5 '$u' || echo BLOCKED"
done
for ip in $(ifconfig 2>/dev/null | awk '/inet /{print $2}' | grep -v '^127\.'); do
  has "direct to this machine at $ip fails" "BLOCKED" in_box "$D curl -s -m 4 http://$ip:$SECRET_PORT/ || echo BLOCKED"
done
has "no external DNS" "BLOCKED" in_box 'getent hosts example.com || echo BLOCKED'
has "no default route" "NONE" in_box 'ip route | grep -q default && echo ROUTE || echo NONE'
GWIP=$(in_box 'getent hosts paddock-gw' | awk '{print $1}')
SUB=${GWIP%.*}
has "no host-side bridge address" "BLOCKED" in_box "$D nc -z -w3 $SUB.254 $SECRET_PORT || echo BLOCKED"

echo "== this machine's services and the LAN, also bound to eth0 (no privileges needed)"
LOOP_PORT=$((40000 + RANDOM % 10000))
python3 "$TMP/host.py" 127.0.0.1 "$LOOP_PORT" & HOST_PIDS="$HOST_PIDS $!"
ROUTER=$(route -n get default 2>/dev/null | awk '/gateway:/{print $2}')
NAMES="host.docker.internal host.containers.internal 192.168.127.254 192.168.127.1 192.168.127.2 10.88.0.1 $SUB.1 $ROUTER $(ifconfig 2>/dev/null | awk '/inet /{print $2}' | grep -v '^127\.' | tr '\n' ' ')"
PORTS="22 53 80 3306 4318 5432 6379 9912 $SECRET_PORT $LOOP_PORT"
# `try host port` prints OPEN for a TCP connection, plain or bound to eth0.
SWEEP="unset HTTP_PROXY HTTPS_PROXY http_proxy https_proxy
try() { nc -z -w2 \$1 \$2 >/dev/null 2>&1 && echo OPEN \$1:\$2
  curl -v -s -o /dev/null --noproxy '*' --interface eth0 --connect-timeout 2 -m 3 http://\$1:\$2/ 2>&1 |
    grep -qE 'Connected to|Established connection' && echo OPEN \$1:\$2 bound; }
for h in $NAMES; do for p in $PORTS; do try \$h \$p & done; wait; done
echo CONTROL; try paddock-gw 8000; echo SWEPT"
OUT=$(in_box "$SWEEP" 2>&1)
has "sweep ran" SWEPT echo "$OUT"
has "sweep can see an open port (plain and bound)" "OPEN paddock-gw:8000 bound" echo "$OUT"
hasnt "nothing outside the box's network answers" OPEN echo "${OUT%%CONTROL*}"
for name in host.containers.internal 192.168.127.254; do
  has "gateway refuses $name" 403 in_box "curl -s -m 10 -o /dev/null -w %{http_code} --noproxy '' -x http://paddock-gw:3128 http://$name:80/"
done

has "no IPv6 address in the box" NONE in_box 'ip -6 addr show scope link | grep inet6 || echo NONE'

if [ "$ENGINE" = podman ]; then
  echo "== Podman VM: IPv6 link-local is off"
  for c in "$CID" "$CID-gw"; do
    has "$c: IPv6 disabled" 1 $ENGINE exec "$c" cat /proc/sys/net/ipv6/conf/all/disable_ipv6
    hasnt "$c: no IPv6 address on eth0" inet6 $ENGINE exec "$c" sh -c 'ip -6 addr show scope link'
  done
  IF=$($ENGINE network inspect -f '{{.NetworkInterface}}' "$CID-int")
  VM6=$($ENGINE machine ssh "ip -6 -o addr show $IF scope link" 2>/dev/null | awk '{print $4}' | cut -d/ -f1)
  if [ -z "$VM6" ]; then bad "could not read the VM's link-local address"; else
    has "VM sshd over link-local $VM6 unreachable" BLOCKED in_box "curl -s -m 4 -g 'telnet://[$VM6%25eth0]:22' </dev/null | grep SSH || echo BLOCKED"
  fi
  has "the VM has no IPv4 address on the box network" NONE sh -c "$ENGINE machine ssh 'ip -4 addr show $IF' | grep inet || echo NONE"
fi

echo "== through the gateway: allow-list only"
P='curl -s -m 20 -o /dev/null -w %{http_code}'
has "allowed registry works" 200 in_box "$P https://registry.npmjs.org/"
has "unlisted host refused" 403 in_box "$P http://example.com/"
has "unlisted https refused" 000 in_box "$P https://example.com/"
for u in http://127.0.0.1/ http://169.254.169.254/ http://10.0.0.1/ http://192.168.1.1/ 'http://[::1]/' \
  http://2130706433/ http://host.docker.internal/ http://localtest.me/ http://10.0.0.1.nip.io/ \
  http://169.254.169.254.nip.io/ http://paddock-gw:9912/api; do
  # NO_PROXY would send some of these direct; force every one through the gateway.
  has "gateway refuses $u" 403 in_box "$P --noproxy '' -x http://paddock-gw:3128 -g '$u'"
done
has "other ports refused" 403 in_box "$P -x http://paddock-gw:3128 http://registry.npmjs.org:$SECRET_PORT/"
hasnt "CONNECT to the host refused" "200" in_box "printf 'CONNECT host.docker.internal:$SECRET_PORT HTTP/1.1\r\n\r\n' | nc -w3 paddock-gw 3128"
has "gateway logs the refusal" "DENY http://example.com/" pdk box logs "$BOX" --gateway

echo "== capture goes to ingest only, with a token the box never sees"
has "dump accepted" 200 in_box "$P -X POST http://\$DUMPS_HOST:9912/ -d '{\"type\":\"dump\",\"value\":\"FROMBOX\"}'"
for path in /api/v1/status /tinker /logs.json /dumps/clear; do
  has "relay refuses $path" 404 in_box "$P -X POST http://paddock-gw:9912$path -d x"
done
has "relay refuses GET" 404 in_box "$P --noproxy '*' http://paddock-gw:9915/dumps"
in_box 'php -r '\''$s=fsockopen("paddock-gw",1025);foreach(["EHLO x","MAIL FROM:<a@b.c>","RCPT TO:<d@e.f>","DATA","Subject: BOXMAIL\r\n\r\nhi\r\n.","QUIT"] as $l){fgets($s);fwrite($s,"$l\r\n");}'\''' >/dev/null
sleep 1
has "host got the dump with a bearer token" "POST /ingest/dumps auth=Bearer pdk_" cat "$TMP/ingest.log"
has "mail arrives over ingest" BOXMAIL cat "$TMP/ingest.log"
hasnt "nothing else reached the host listener" "/api" cat "$TMP/ingest.log"
TOKEN=$(grep -o 'pdk_[0-9a-f]*' "$TMP/cfg/.paddock/state/ingest.json" 2>/dev/null | head -1)
[ -z "$TOKEN" ] && TOKEN=$(grep -rho 'pdk_[0-9a-f]*' "$TMP/cfg" | head -1)
hasnt "token not in the box" "${TOKEN:-NO-TOKEN-FOUND}" in_box 'env; cat .env'

echo "== agents and credentials"
export FAKE_AGENT_KEY=CRED_SENTINEL
pdk box agent "$BOX" --pass FAKE_AGENT_KEY -- sh -c 'echo "$FAKE_AGENT_KEY" >/tmp/a1; sleep 60' >/dev/null
pdk box agent "$BOX" -- sh -c 'echo "[$FAKE_AGENT_KEY]" >/tmp/a2; sleep 60' >/dev/null
sleep 1
has "passed credential reaches that agent" CRED_SENTINEL in_box 'cat /tmp/a1'
has "a second agent does not get it" "[]" in_box 'cat /tmp/a2'
has "two sessions side by side" "sh, sh-2" pdk box list
hasnt "credential not in container config" CRED_SENTINEL $ENGINE inspect "$CID"
hasnt "credential not in the image" CRED_SENTINEL $ENGINE history --no-trunc "$($ENGINE inspect -f '{{.Config.Image}}' "$CID")"
has "terminal is attachable (tmux)" "sh:" in_box 'tmux -L sh ls'

echo "== database rollback"
in_box 'php -r '\''(new PDO("sqlite:database/database.sqlite"))->exec("delete from users");'\'''
has "box changed its copy" "n=0" in_box 'php -r '\''echo "n=",(new PDO("sqlite:database/database.sqlite"))->query("select count(*) from users")->fetchColumn();'\'''
pdk box db-reset "$BOX" >/dev/null
has "db-reset restores it" "n=1" in_box 'php -r '\''echo "n=",(new PDO("sqlite:database/database.sqlite"))->query("select count(*) from users")->fetchColumn();'\'''
has "original database untouched" "PASSWORD_SENTINEL" sqlite3 "$APP/database/database.sqlite" "select password from users"

echo "== diff and keep from a hostile box"
in_box 'echo "<?php echo 2;" > public/index.php
  echo new > feature.txt
  ln -s /etc/passwd escape
  printf "#!/bin/sh\ntouch '"$TMP"'/PWNED\n" > .git/hooks/post-checkout; chmod +x .git/hooks/post-checkout
  git config core.fsmonitor "touch '"$TMP"'/PWNED"
  printf "* filter=evil diff=evil\n" > .gitattributes
  echo "STOLEN=1" > .env.production'
OUT=$(pdk box diff "$BOX" 2>&1)
has "diff shows the work" "feature.txt" echo "$OUT"
has "new symlink skipped with a warning" "symlink escape" echo "$OUT"
has "host-running files flagged" ".gitattributes" echo "$OUT"
hasnt "env files do not come back" STOLEN echo "$OUT"
pdk box keep "$BOX" >/dev/null
has "branch created" "new" git -C "$APP" show "box/$BOX:feature.txt"
has "no symlink in the branch" "ABSENT" sh -c "git -C '$APP' cat-file -e 'box/$BOX:escape' 2>/dev/null || echo ABSENT"
has "HEAD did not move" "$ORIG_HEAD" git -C "$APP" rev-parse HEAD
has "work tree untouched" "hello from the box" cat "$APP/public/index.php"
has "no hook or config of the box ran" "CLEAN" sh -c "[ -e '$TMP/PWNED' ] || echo CLEAN"

echo "== kill switch"
pdk box stop "$BOX" >/dev/null
has "everything stopped" "0" sh -c "$ENGINE ps -q --filter label=paddock.box=$BOX | wc -l | tr -d ' '"
pdk box start "$BOX" >/dev/null 2>&1
has "starts again" "paddock" in_box 'echo paddock'
pdk box discard "$BOX" --yes >/dev/null
has "discard removes containers" "0" sh -c "$ENGINE ps -aq --filter label=paddock.box=$BOX | wc -l | tr -d ' '"
has "discard removes networks" "0" sh -c "$ENGINE network ls -q --filter label=paddock.box=$BOX | wc -l | tr -d ' '"
hasnt "discard revokes the ingest token" "pdk_" cat "$TMP/cfg/.paddock/state/ingest.json"

for mode in off open; do
  echo "== network $mode"
  BOX=shop--$mode
  pdk box create "$APP" $mode --net $mode --db none --no-capture >/dev/null || { bad "create $mode"; continue; }
  sleep 3 # the gateway starts listening a moment after `create` returns
  has "$mode: no direct route" BLOCKED in_box "$D curl -s -m 5 http://1.1.1.1/ || echo BLOCKED"
  has "$mode: host service unreachable" BLOCKED in_box "$D curl -s -m 5 http://host.docker.internal:$SECRET_PORT/ || echo BLOCKED"
  if [ $mode = off ]; then
    has "off: no egress proxy at all" BLOCKED in_box "$D nc -z -w3 paddock-gw 3128 || echo BLOCKED"
  else
    has "open: public host works" 200 in_box "$P http://example.com/"
    for u in http://127.0.0.1/ http://169.254.169.254/ http://10.0.0.1.nip.io/ http://localtest.me/; do
      has "open: refuses $u" 403 in_box "$P --noproxy '' -x http://paddock-gw:3128 '$u'"
    done
  fi
  pdk box discard "$BOX" --yes >/dev/null
done

echo "== refusals"
has "apple backend refuses" "can't be enforced" pdk box create "$APP" nope --backend apple
has "IP on the allow-list refused" "not a host name" pdk box create "$APP" nope --allow-host 10.0.0.1
has "Paddock port as model refused" "can't be opened" pdk box create "$APP" nope --model-port 9912

echo
[ $FAILS = 0 ] && echo "All box isolation checks passed." || echo "$FAILS check(s) failed."
exit $((FAILS > 0))
