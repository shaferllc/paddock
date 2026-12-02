# Paddock desktop app (Tauri 2)

Cross-platform GUI (macOS, Windows, Linux) for Paddock. It owns no dply
logic: the Rust side shells out to the `paddock` binary, using `--json` for reads,
the same contract as the SwiftUI app (`gui/Sources/Paddock/PaddockCLI.swift`).

Screens: Sites (secure toggle, PHP version, open, link/park), Services
(start/stop/restart), PHP, Mail, Dumps, Doctor (fix buttons), plus a tray icon
(left-click shows the window; closing the window hides it to the tray).
Keys: `1`-`6` switch screens, arrows move through the sidebar.

## Build

Needs Node 20+, Rust 1.82+, and the [Tauri system deps](https://tauri.app/start/prerequisites/).
The Tauri CLI is the local npm devDependency; nothing global.

    cd app
    npm install
    npm run tauri dev      # hot-reload
    npm run tauri build    # installers under src-tauri/target/release/bundle

`src-tauri` is excluded from the root cargo workspace so
`cargo build --workspace` is unaffected.

## Finding `paddock`

`$PADDOCK_BIN`, then a `paddock` next to the app executable, then the newest
`target/{release,debug}/paddock` of this checkout, then `PATH`. The daemon (`paddockd`)
must be running; Dumps reads its stream on `127.0.0.1:9912`.

## Notes

- Doctor fixes run in-app only when they are plain `paddock ...` commands. `sudo`,
  placeholder and non-paddock fixes are copied to the clipboard instead.
- Not yet covered vs the SwiftUI app: Keel/dply cloud, mail send, DB branches,
  Octane/Xdebug controls, native folder picker (paths are typed).
