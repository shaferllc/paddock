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
# Contract tests: the real CLI/daemon's --json output against the goldens in app/tests/contracts
# (refresh with UPDATE_CONTRACTS=1). The UI step below then holds the dev mocks to the same goldens.
step "contract tests (real --json vs goldens)" cargo test --offline -p paddockd --test contract
# UI tests: Playwright against the mock-mode dev server (needs `npm install` and
# `npx playwright install chromium` once).
step "UI tests (Playwright, mock mode)" bash -c 'cd app && npm test --silent'

echo
echo "==== summary ===="
printf '%s\n' "${results[@]}"
if [ "$fail" -eq 0 ]; then echo "ALL PASSED"; else echo "FAILED"; fi
exit "$fail"
