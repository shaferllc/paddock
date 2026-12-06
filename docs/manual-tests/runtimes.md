# Language runtimes: manual checks

**Get data in:** use a scratch home so nothing real is touched: `export HOME=$(mktemp -d)` (or run the e2e harness). Real installs need network; they land under `$HOME/.paddock/runtimes`. For the sites, make throwaway projects under `~/Projects/Apps/paddock-demos/demo-*` and link them by absolute path (`paddock link /Users/you/Projects/Apps/paddock-demos/demo-py --name demo-py`). Do not restart your installed daemon; use a scratch one (`cargo test -p paddockd --test e2e_runtimes` shows how).

**Expected:**
- `paddock runtime list` prints Go, Rust, Ruby, Node.js, Python, Bun, Deno, Java, each "none installed". `paddock runtime list python --available --json` lists the vendor's versions (newest first).
- `paddock runtime install python 3.12` prints the URL and sha256 it will check, then "Installed Python 3.12.x" and "It is now the default". `~/.paddock/runtimes/python/3.12.x/bin/python3 --version` runs. Repeat for `bun`, `deno`, `java 21` (on macOS the JDK is under `Contents/Home`), `node 22`, `go 1.23`.
- In `demo-py` write `.python-version` = `3.12`. `paddock runtime which --site demo-py` says `Python 3.12.x (.python-version says 3.12)`. `python3 --version` after `paddock shims sync` and the shell-init PATH prints the managed version. Install a second Python (`3.11`), `paddock runtime use python 3.11 --site demo-py`: the file now says `3.11.x` and `python3 --version` follows.
- Two sites at once: `demo-go-a` with `go.mod` `toolchain go1.21.9` and `demo-go-b` with `go1.23.4`, each with a `command` adapter (`go run .` printing `runtime.Version()` on its page). Visit both `.test` hosts: each shows its own Go version. `paddock runtime which --site demo-go-a` and `-b` disagree, correctly.
- A `.venv` in `demo-py` (`python3 -m venv .venv`): `paddock runtime which --site demo-py` mentions the venv; `python3 -c 'import sys;print(sys.prefix)'` from the folder prints the `.venv`; `echo $VIRTUAL_ENV` inside a Django adapter's `command` is the `.venv`.
- Java: `.java-version` = `21`; `java -version` and `echo $JAVA_HOME` agree. `pom.xml` with `<maven.compiler.release>17</maven.compiler.release>` and only 21 installed: resolves to 21 ("or newer").
- App: Runtimes lists Python, Ruby, Java, Bun and Deno with their counts. Open Python: Make default, Remove (asks first). **Install a version** shows the vendor's versions; Install asks, naming the source (`github.com/astral-sh/python-build-standalone`) and what it changes. A site's drawer, **Server** tab, **Runtimes**: one row per language it uses, the version, the reason, a picker; picking an installed version writes the pin file and the row updates; **Install another version...** installs, then pins that site.

**Negative checks:**
- `paddock runtime install python '../../etc'`, `'3.12;ls'`, `'$(x)'` are refused before any request ("not a version"). `paddock runtime install elixir` says it is not a managed runtime. No `~/.paddock/runtimes/**/.staging-*` is left after a refused or failed install.
- A tampered download installs nothing: point a test at a wrong hash (the unit test `installs_bun_and_deno_zips_with_and_without_a_top_directory` does) and see "checksum mismatch ... Nothing was installed."
- `paddock runtime use python 3.9 --site demo-py` (not installed) fails with the install hint and leaves `.python-version` as it was.
- A `.python-version` that says `system` or a venv name is ignored (falls to the default, no warning).
- With `RUSTUP_TOOLCHAIN=nightly` exported, `cargo` from a site pinned to a managed Rust runs without it (`env | grep RUSTUP` inside `paddock-run`/a build script prints nothing).
- `paddock runtime beacon fpm` (the PHP form) still works with the daemon up.

**Automated:** `cargo test -p paddock-core` (runtimes, shims); `cargo test -p paddock --test runtimes_cli` (two sites, five languages, concurrent shims, fake installs); `cargo test -p paddockd --test e2e_runtimes` (a scratch daemon supervising two sites with different Go/Python/Ruby pins); `cd app && npx playwright test tests/runtimes.spec.ts`.
