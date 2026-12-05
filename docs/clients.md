# Client kits

Paddock's debug tools are fed by plain HTTP, so any app can send data. The
`clients/` directory has small, dependency-free kits for Go, Rust, PHP, Node,
Python and Ruby (dumps, timers, queries, request timing, uncaught-error
reporting and log forwarding). See [clients/README.md](../clients/README.md) for the
capability table and copy-paste quickstarts, and [dumps-view.md](dumps-view.md) for
the wire protocol.

Check them all with `bash clients/test.sh` (a local capture server; languages
whose toolchain is missing are skipped).
