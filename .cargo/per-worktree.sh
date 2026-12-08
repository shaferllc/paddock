#!/bin/sh
# Cargo hashes this script's path into the artifact names of our own crates, so
# worktrees sharing a build-dir keep those apart (dependencies stay shared).
# Without it, one worktree silently runs another's code.
#
# ponytail: `cargo clippy` replaces this wrapper, so its cached lints can come
# from another worktree. For a trustworthy run: CARGO_BUILD_BUILD_DIR=target cargo clippy
root=$(cd "$(dirname "$0")/.." && pwd -P)
dir=$(cd "${CARGO_MANIFEST_DIR:-$root}" && pwd -P)
while [ "$dir" != / ] && [ ! -e "$dir/.git" ]; do dir=$(dirname "$dir"); done
# A nested worktree without its own .cargo/ inherits the parent's: refuse.
if [ "$dir" != / ] && [ "$dir" != "$root" ]; then
  echo "error: $dir is using $root/.cargo; merge master into it first" >&2
  exit 1
fi
exec "$@"
