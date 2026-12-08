//! Scheduled plugin jobs. The daemon never loads or runs plugin code itself: it
//! only starts `paddock plugin tick` as its own user, once a minute, and that
//! process re-checks every approval.

use std::time::Duration;

use paddock_core::plugin;

pub fn schedule() {
    // A daemon that ended up as root runs no plugin jobs at all.
    if plugin::refuse_root(plugin::euid()).is_err() {
        return;
    }
    tokio::spawn(async {
        let mut every = tokio::time::interval(Duration::from_secs(60));
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            let installed = paddock_core::paths::paddock_dir(None)
                .is_ok_and(|d| plugin::Store::new(&d).exists());
            let Ok(me) = std::env::current_exe() else {
                return;
            };
            let cli = me.with_file_name(if cfg!(windows) {
                "paddock.exe"
            } else {
                "paddock"
            });
            if installed && cli.is_file() {
                let _ = tokio::process::Command::new(cli)
                    .args(["plugin", "tick"])
                    .stdin(std::process::Stdio::null())
                    .env("PATH", crate::devserver::path_with_toolchains())
                    .status()
                    .await;
            }
        }
    });
}
