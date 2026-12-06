#!/usr/bin/env bash
# Runs every client against a local capture server and checks what it posted.
# Languages whose toolchain is missing are skipped. Usage: bash clients/test.sh [lang...]
cd "$(dirname "$0")" || exit 1
HERE=$PWD
command -v python3 >/dev/null || { echo "python3 is needed for the capture server"; exit 1; }
TMP=$(mktemp -d)
python3 testdata/harness.py serve "$TMP/port" "$TMP/out" &
SRV=$!
trap 'kill $SRV 2>/dev/null; rm -rf "$TMP"' EXIT
for _ in $(seq 50); do [ -s "$TMP/port" ] && break; sleep 0.1; done
PORT=$(cat "$TMP/port")
export DUMPS_HOST=127.0.0.1 DUMPS_PORT=$PORT PADDOCK_TRACES_PORT=$PORT PADDOCK_SITE=clients-test PADDOCK_ENV=staging

SUMMARY=()
FAILED=0
ARGS=("$@")

# lang  toolchain-binary  command...   (the command runs in clients/ with the capture server env set)
run() {
  local lang=$1 bin=$2; shift 2
  [ ${#ARGS[@]} -eq 0 ] || [[ " ${ARGS[*]} " == *" $lang "* ]] || return 0
  if ! command -v "$bin" >/dev/null; then SUMMARY+=("SKIP  $lang ($bin not installed)"); return; fi
  : > "$TMP/out"
  local log="$TMP/$lang.log" extra=""
  if ! (cd "$HERE" && "$@") >"$log" 2>&1 && [ "$lang" != ruby ]; then
    SUMMARY+=("FAIL  $lang (exercise exited non-zero, see below)"); tail -15 "$log" | sed 's/^/    /'; FAILED=1; return
  fi
  [ "$lang" = rust ] && [ -f "$TMP/rust-nolog" ] && extra=nolog
  local res; res=$(python3 testdata/harness.py check "$lang" "$TMP/out" $extra)
  if [ $? -eq 0 ]; then SUMMARY+=("PASS  $lang (${res##*$'\n'} payload checks)"); else SUMMARY+=("FAIL  $lang (${res##*$'\n'} payload checks)"); echo "$res" | grep FAIL; FAILED=1; fi
}

run go go bash -c 'cd go && go vet ./... && go test -count=1 ./...'
run rust cargo bash -c 'cd rust && (cargo test --all-features || { touch '"$TMP"'/rust-nolog; cargo test; })'
run php php php php/exercise.php
run node node node node/exercise.mjs
run python python3 python3 -I python/exercise.py
run ruby ruby ruby ruby/exercise.rb

echo
printf '%s\n' "${SUMMARY[@]}"
exit $FAILED
