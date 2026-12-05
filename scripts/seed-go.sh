#!/usr/bin/env bash
# Run the Go demo (dump, timer, queries, panic, OTLP protobuf trace) against the local daemon. Needs `go`.
set -euo pipefail
cd "${PADDOCK_DEMOS:-$HOME/Projects/Apps/paddock-demos}/demo-go" && go run .
