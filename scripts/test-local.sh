#!/usr/bin/env bash
# Local CI (no hosted runners): fmt, clippy -D warnings, unit tests, and the
# end-to-end tests (real paddockd + paddock CLI in a scratch HOME on free
# ports; see crates/paddockd/tests/common/mod.rs). Everything runs offline.
set -u
cd "$(dirname "$0")/.."

results=()
fail=0
step() {
  local name=$1
  shift
  echo "==> $name"
  if "$@"; then results+=("PASS  $name"); else results+=("FAIL  $name"); fail=1; fi
}

step "fmt" cargo fmt --all -- --check
step "clippy -D warnings" cargo clippy --offline --workspace --all-targets -- -D warnings
step "unit + integration tests (workspace)" cargo test --offline --workspace --exclude paddockd
step "paddockd unit tests" cargo test --offline -p paddockd --bins
step "end-to-end tests" cargo test --offline -p paddockd --test e2e

echo
echo "==== summary ===="
printf '%s\n' "${results[@]}"
if [ "$fail" -eq 0 ]; then echo "ALL PASSED"; else echo "FAILED"; fi
exit "$fail"
