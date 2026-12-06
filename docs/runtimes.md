# Language runtimes and per-site versions

Paddock installs several versions of a language side by side under
`~/.paddock/runtimes/<language>/<version>` and lets every site choose its own.
Two sites can use different Node, Go, Rust, Ruby, Python, Java, Bun, Deno, .NET
and Elixir versions at the same moment, in the terminal and in the processes the daemon
supervises.

Managed languages: **Go, Rust, Ruby, Node.js, Python, Bun, Deno, Java, .NET,
Elixir** (Elixir brings its own Erlang/OTP). PHP has
its own machinery (`paddock php ...`, Homebrew).

```sh
paddock runtime list [lang] [--available]    # installed versions; --available asks the vendor
paddock runtime install python 3.12          # newest 3.12.x; the first install becomes the default
paddock runtime use python 3.11 --site api   # writes the pin file (.python-version) in api's folder
paddock runtime default node 22              # used outside any pinned project
paddock runtime remove go 1.21.9
paddock runtime which --site api             # every language the site uses: version and why
paddock runtime which go                     # one language, for the current folder
```

`paddock runtime <site> <runtime>` (PHP: fpm or an Octane server) still works;
the verbs above take over only when the first word is one of them. `--json`
works on all of them.

## Which version does a site get

For a folder, the nearest pin file wins (searching up to the site's root), and
a pin that names something not installed warns and falls back to the default.
With no pin, Paddock's default for the language; with no default, whatever is
on `PATH`.

| Language | Pin files, in order | Notes |
| --- | --- | --- |
| any | `paddock.toml` (`python = "3.12"`, `go = "1.23"` ...) | beats the language's own files |
| Go | `go.mod` `toolchain` line (exact), then `go` line (a minimum) | |
| Rust | `rust-toolchain.toml` `channel`, legacy `rust-toolchain` | `stable` means the newest installed |
| Ruby | `.ruby-version`, `Gemfile` `ruby "3.3.0"` | |
| Node.js | `.nvmrc`, `.node-version`, `package.json` `engines.node` | |
| Python | `.python-version`, `runtime.txt` (`python-3.11.4`), `pyproject.toml` `requires-python` or Poetry's `python` | a range (`>=3.11,<3.13`, `^3.12`, `~=3.10`) picks the newest installed version that satisfies it; pyenv's `system` is ignored |
| Bun | `.bun-version`, `package.json` `packageManager: bun@1.2.0` | |
| Deno | `.dvmrc` | |
| Java | `.java-version`, `.sdkmanrc` (`java=21.0.5-tem`), Gradle `JavaLanguageVersion.of(21)`, Maven `maven.compiler.release` / `java.version` | the Maven/Gradle-compiler forms are a minimum |
| .NET | `global.json` `sdk.version` (`//` comment lines allowed) | with the default roll-forward (`latestPatch`) a later patch in the same feature band satisfies it (`8.0.300` is met by `8.0.308`); `rollForward` of `feature`, `minor`, `major` or the `latest*` forms makes it a minimum. No `.tool-versions` reader |
| Elixir | `mix.exs` `elixir: "~> 1.17"` (also `>=`, `<`, `and`, `or`, or a plain `1.17.3`) | a requirement picks the newest installed version that satisfies it. No `.elixir-version` and no `.tool-versions` reader |

A Python project's own `.venv` (with a `pyvenv.cfg` and an interpreter) always
wins for `python` and `pip`: its `bin` leads `PATH` and `VIRTUAL_ENV` is set.

`paddock runtime use` writes the language's own file (`.python-version`,
`.nvmrc`, `.ruby-version`, `rust-toolchain.toml` keeping its other keys,
`.bun-version`, `.dvmrc`, `.java-version`; Go and Elixir go in `paddock.toml`, since
`go.mod` and `mix.exs` are those tools' files; .NET goes in `global.json`, keeping its other keys, and
in `paddock.toml` when the version is not a full `x.y.z`).

## What a process gets

One function, `runtimes::site_env`, builds it. Every language that has an install
resolves its own version for the folder; all their `bin` directories lead
`PATH` (ahead of Homebrew and `~/.cargo/bin`); and per language:

| Language | Set | Dropped | Left alone, on purpose |
| --- | --- | --- | --- |
| Go | `GOROOT` of that install, `GOTOOLCHAIN=local` (never a silent download of another toolchain) | | `GOPATH`: the module cache and `go install` binaries are not tied to a compiler version |
| Rust | | `RUSTUP_TOOLCHAIN` (so a leftover export cannot point a rustup proxy at another toolchain) | `CARGO_HOME`: the registry cache is shared; Paddock never replaces rustup itself |
| Ruby | `GEM_HOME` inside the install (`.../ruby/3.3.0/gems-home`), its `bin` on `PATH` | `GEM_PATH` (keeps the default gem dir) | |
| Python | the project's `.venv` bin and `VIRTUAL_ENV` | `PYTHONHOME` | |
| Java | `JAVA_HOME` (on macOS `.../Contents/Home`) | | |
| .NET | `DOTNET_ROOT` (the install), its directory on `PATH` | `DOTNET_ROOT_X64`, `DOTNET_ROOT_ARM64` (they would win over `DOTNET_ROOT`) | `DOTNET_CLI_TELEMETRY_OPTOUT` and every other `DOTNET_*`: telemetry stays your choice; `~/.dotnet/tools` and NuGet's cache are shared |
| Elixir | `MIX_HOME` and `HEX_HOME` inside the install (`.../elixir/1.18.4/mix-home`, `hex-home`), the bundled Erlang/OTP `bin` (`.../otp/bin`), Elixir's `bin` and `mix-home/escripts` on `PATH` | | `ERL_LIBS` and `ERL_AFLAGS`; `rebar3` is not bundled, `mix local.rebar` fetches it into `MIX_HOME`, and Hex the same way (`mix local.hex`) |
| Node.js | | | `npm`, `npx` and `corepack` ship in the archive; `pnpm`/`yarn` run from `PATH`, or through that Node's corepack when `package.json` has a matching `packageManager` (or none is installed) |
| Bun, Deno | | | `bunx` is `bun x` |

**Terminal.** `paddock shims sync` writes launchers for `go gofmt cargo rustc
ruby gem bundle rails node npm npx pnpm yarn corepack python python3 pip pip3
bun bunx deno java javac jar jshell dotnet elixir iex mix elixirc` (plus the PHP ones; `erl`
and `escript` are on `PATH` through the same environment when an Elixir runs, but have no launcher of their own). A launcher runs
`paddock __shim <tool>`, which resolves the folder as above and execs, setting
and dropping the variables of that one language. If nothing is pinned and no
default is set it runs the tool `PATH` finds, so installing the shims changes
nothing for a language you have not set up. `paddock which <tool>` explains the
choice.

**Daemon.** Sites served by a command (adapters such as Go, Django, Rails, Axum
and custom ones) and Node dev servers start with the full environment for the
site's folder, so a Go site pinned to 1.21 and another to 1.23 each run their
own `go`, and a Django site finds its `.venv`. A managed Node satisfying the
pin takes over from fnm/nvm. The adapter's own `env` table is applied after
and can override. Queue workers, the scheduler and php-fpm are PHP and
unaffected.

## Installing

Every download is HTTPS from the vendor, checked against the vendor's own
published checksum **before anything is unpacked**, staged in a private
(0700) directory beside the destination and renamed into place, so a failed or
tampered download leaves nothing behind. No remote script is ever piped to a
shell.

| Language | Source | Checksum |
| --- | --- | --- |
| Go | go.dev JSON listing | sha256 in the listing |
| Rust | static.rust-lang.org channel manifests | sha256 in the manifest; the combined installer's own `install.sh` runs *after* verification |
| Node.js | nodejs.org `index.json` | `SHASUMS256.txt` |
| Ruby | cache.ruby-lang.org `index.txt` (built from source with `./configure && make`, or with `ruby-build` when you have it) | sha256 in the index |
| Python | astral-sh/python-build-standalone, the `install_only` CPython builds (not free-threaded, not stripped, not debug) of the newest release | the release's `SHA256SUMS` |
| Bun | oven-sh/bun releases | `SHASUMS256.txt` of that release |
| Deno | denoland/deno releases | the `.zip.sha256sum` beside each archive |
| Java | Temurin JDK through the Adoptium API (`api.adoptium.net`) | `checksum` (sha256) in the API answer |
| .NET | the SDK tarball (`dotnet-sdk-<rid>.tar.gz`) found through Microsoft's release metadata: `builds.dotnet.microsoft.com/dotnet/release-metadata/releases-index.json`, then the channel's `releases.json` | the **sha512** in that JSON, checked by Paddock (a sha512 verifier next to the sha256 one) before unpacking. The `dotnet-install` script is never fetched or run |
| Elixir | the precompiled `elixir-otp-<N>.zip` of a release of `github.com/elixir-lang/elixir` (the newest OTP major both it and erlef publish for), plus the newest `OTP-<N>.x` macOS tarball of `github.com/erlef/otp_builds`, unpacked into the install's `otp/` | Elixir: the release's `elixir-otp-<N>.zip.sha256sum` (the GitHub asset digest when a release has none); Erlang/OTP: the sha256 digest GitHub holds for that release asset. Both are verified before either is unpacked |

Guards (all unit-tested): the download URL must be HTTPS, on the vendor's own
host and, for GitHub (where anyone can publish), in the vendor's own repository
path (`github.com/astral-sh/python-build-standalone/releases/download/`,
`github.com/oven-sh/bun/releases/download/`,
`github.com/denoland/deno/releases/download/`,
`github.com/adoptium/temurin<N>-binaries/releases/download/`, `github.com/elixir-lang/elixir/releases/download/`,
`github.com/erlef/otp_builds/releases/download/`; for .NET `builds.dotnet.microsoft.com/dotnet/` or
`dotnetcli.blob.core.windows.net/dotnet/`, for the metadata too); no userinfo,
port, query, fragment, backslash or `..`. The client follows redirects only over
HTTPS to a fixed list of vendor and GitHub CDN hosts, caps text at 16 MiB and
files at 1.5 GiB, and has connect and total timeouts. Version arguments are
checked against a strict pattern before they reach a URL or a directory name,
and the command line is an argv array everywhere.

## In the app

*Runtimes* lists every language; each opens a screen with its installed
versions (make default, remove) and **Install a version** (asks the vendor,
then asks you to confirm, naming where it downloads from). A site's **Server
tab > Runtimes** shows each language the project uses (found by its files),
the version it resolves to, why (`.nvmrc says 20`, `Paddock's default`, a pin
that is not installed), and a picker: choose an installed version to pin it
(runs `paddock runtime use`), or **Install another version...**, which
installs and then pins the site to it.

## .NET and Elixir, in a little more detail

- **.NET** lists the newest SDK of each channel (`paddock runtime list dotnet --available`); an
  exact SDK (`9.0.300`), a channel (`9.0`, `9`) or `latest` installs. Preview and release-candidate SDKs are
  never offered. The SDK tarball has no wrapping directory and *is* the install: `dotnet` sits at its top.
  Workloads, the global tools directory (`~/.dotnet/tools`) and NuGet's package cache are not Paddock's.
- **Elixir** is two archives. Elixir publishes a precompiled zip per supported OTP major; erlef/otp_builds
  publishes relocatable Erlang/OTP builds. Paddock picks the newest OTP major both have, downloads and
  verifies both, and keeps them as one install (`runtimes/elixir/<version>/` with `otp/` inside), so removing a
  version removes its Erlang. Erlang/OTP is therefore **macOS only** here (erlef publishes macOS builds for
  releases; its Linux builds are rolling branch tags with no stable version). On Linux `paddock runtime install
  elixir` says so. Which OTP an install carries: `runtimes/elixir/<version>/otp/releases/*/OTP_VERSION`.
- Linux zips need the system `unzip` (Bun, Deno, Elixir). macOS has it; Windows is not
  supported for the new languages yet (the installer targets macOS and Linux
  x86_64/aarch64).

## Known gaps

- A pin Paddock has no install for (a `.python-version` or `.java-version`
  naming a version you did not install) warns and falls to Paddock's default.
  Only Node defers to a user's fnm/nvm in that case (the daemon and the shims
  follow the same rule); pyenv, jenv and SDKMAN are not consulted.
- Windows is not supported for the new languages.
- No `.tool-versions` (asdf/mise) reader yet, and no `.elixir-version`.
- Elixir (with Erlang/OTP) installs on macOS only; Linux needs Homebrew, `asdf` or a distro package.
- The Erlang/OTP checksum is GitHub's asset digest, not a checksum file the Erlang team publishes; its own sigstore bundle is not verified.
- `rebar3`, Phoenix and Hex are not bundled; `mix local.hex` and `mix local.rebar` install them into that Elixir's `MIX_HOME`.

## Audit of what existed

Findings that shaped this change (the commit before it, `b1dd8f6`):

- `runtimes.rs` already did Go, Rust, Ruby and Node: layout, defaults, pins,
  vendor listings to sha256 plans, a `Fetcher` seam, and a verified
  stage-then-rename install.
- `paddock runtime` as a managed-runtime command **did not exist**: the name
  was taken by `paddock runtime <site> <fpm|octane>`, and nothing implemented
  the real `Fetcher`, so `paddock runtime install ...` (quoted in the shims'
  docs) could not be run. Now both forms share the name.
- The **daemon ignored managed runtimes**: `project_bin_dirs` was written and
  never called, so a supervised dev server saw only the daemon's `PATH`
  (Homebrew, `~/.cargo/bin`), never a pinned Go, Ruby or Rust. Fixed through
  `site_env`.
- The shims set `PATH` and `GOTOOLCHAIN` only; no `GOROOT`, `GEM_HOME`,
  `JAVA_HOME`, no dropping of a stale `RUSTUP_TOOLCHAIN` or `GEM_PATH`, no
  `corepack`/`pnpm`/`yarn` handling, no Python at all.
- `allowed_host` matched hosts only; fine for go.dev and nodejs.org, not for
  GitHub-hosted assets, hence the repository-path prefixes.
- `rust` is deliberately not an `rustup` replacement; `rustup` itself still
  resolves from `PATH`.
- The app had Go, Rust and Node screens that checked system tools and never
  used managed installs; they now also show the managed versions.
- Catalog and `services.rs` (databases, caches, search engines) are unrelated
  to language runtimes and were not touched.

## Trying it without touching your real setup

```sh
export HOME=$(mktemp -d)               # a scratch home; nothing real is read
paddock runtime install python 3.12    # needs network
mkdir app && cd app && echo 3.12 > .python-version
paddock runtime which python
```

Tests: `cargo test -p paddock-core runtimes` and `cargo test -p paddock-core shims`, `cargo test -p paddock
--test runtimes_cli`, `cargo test -p paddockd --test e2e_runtimes`, and
`cd app && npx playwright test tests/runtimes.spec.ts`. Manual checklist:
`docs/manual-tests/runtimes.md`.
