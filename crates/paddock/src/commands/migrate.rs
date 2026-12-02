//! `paddock migrate` — move a pre-rename (`dpl`) install onto Paddock's layout.
//!
//! What it does, and what it deliberately leaves to `paddock setup`:
//!
//! * Moves `~/.dpl` to `~/.paddock` and leaves a `~/.dpl` symlink (see
//!   `paddock_core::migrate` for the guarantees; nothing is ever deleted).
//! * *Reports* old service definitions (the `com.dply.dpld` LaunchDaemon, the
//!   `com.tomshafer.dpld` LaunchAgent, old systemd units) and `DPL_*`
//!   variables. It does not remove them: that would leave no daemon running
//!   until the new one is installed. `paddock setup` (or `paddock daemon
//!   install`) replaces them in one step.
//!
//! The same data move also runs automatically at the start of every command
//! ([`ensure`]) and of `paddockd`.

use anyhow::{bail, Result};
use paddock_core::migrate::{DataState, Outcome};

use crate::checks::{Checks, Status};

/// Run the data migration as a side effect of some other command. Never fails
/// that command: a problem is reported on stderr and it carries on against
/// whatever is at the new path.
pub fn ensure(home: Option<&str>) {
    match paddock_core::migrate::migrate_home(home) {
        Ok(out) => {
            if let Some(m) = out.message() {
                eprintln!("note: {m}");
            }
        }
        Err(e) => eprintln!("warning: could not migrate the old data directory: {e}"),
    }
}

/// `paddock migrate`.
pub fn run(home: Option<&str>) -> Result<()> {
    let outcome = paddock_core::migrate::migrate_home(home)?;
    match &outcome {
        Outcome::Nothing => println!("Nothing to migrate: no pre-rename ~/.dpl found."),
        Outcome::AlreadyMigrated => println!("Data directory is already on the Paddock layout."),
        other => {
            if let Some(m) = other.message() {
                println!("{m}");
            }
        }
    }

    let services = legacy_services(home);
    if services.is_empty() {
        println!("No pre-rename services found.");
    } else {
        println!("\nPre-rename services still installed:");
        for s in &services {
            println!("  - {s}");
        }
        println!(
            "\nRun `paddock setup` (privileged ports) or `paddock daemon install` (:8080 only)"
        );
        println!("to replace them with the Paddock daemon.");
    }
    let env = paddock_core::env::legacy_in_use();
    if !env.is_empty() {
        println!(
            "\nDeprecated environment variables set: {} — rename DPL_* to PADDOCK_* (DPLD_* to PADDOCKD_*).",
            env.join(", ")
        );
    }
    if let Outcome::Conflict(why) = outcome {
        bail!("{why}");
    }
    Ok(())
}

/// Descriptions of pre-rename service definitions on this machine.
fn legacy_services(home: Option<&str>) -> Vec<String> {
    let Ok(h) = paddock_core::paths::home(home) else {
        return Vec::new();
    };
    paddock_core::platform::current()
        .legacy_artifacts(&h)
        .into_iter()
        .map(|a| format!("{} ({})", a.what, a.path.display()))
        .collect()
}

/// The verdict on the data directories, shared by `doctor` and the tests.
pub fn data_verdict(state: &DataState) -> (Status, String, Option<(&'static str, &'static str)>) {
    match state {
        DataState::Fresh => (Status::Pass, "no pre-rename data directory".into(), None),
        DataState::Current { legacy_link: true } => (
            Status::Info,
            "migrated; ~/.dpl is a compatibility symlink to ~/.paddock".into(),
            None,
        ),
        DataState::Current { legacy_link: false } => {
            (Status::Pass, "on the Paddock layout".into(), None)
        }
        DataState::NeedsMigration | DataState::NeedsLink(_) => (
            Status::Warn,
            "a pre-rename ~/.dpl exists and ~/.paddock does not".into(),
            Some(("Migrate it", "paddock migrate")),
        ),
        DataState::Conflict(why) => (Status::Fail, why.clone(), None),
    }
}

/// `doctor`'s legacy-install checks.
pub fn check_legacy(c: &mut Checks, home: Option<&str>) {
    let cat = "System";
    match paddock_core::migrate::inspect_home(home) {
        Ok(state) => {
            let (status, detail, fix) = data_verdict(&state);
            c.add("system.legacy_data", cat, "Pre-rename data", status, detail);
            if matches!(state, DataState::Conflict(_)) {
                c.hint("Both ~/.dpl and ~/.paddock hold data. Nothing is merged automatically: move what you need into ~/.paddock, then remove ~/.dpl.");
            }
            if let Some((label, cmd)) = fix {
                c.fix(label, cmd);
            }
        }
        Err(e) => c.add(
            "system.legacy_data",
            cat,
            "Pre-rename data",
            Status::Info,
            e.to_string(),
        ),
    }

    let services = legacy_services(home);
    if services.is_empty() {
        c.add(
            "system.legacy_services",
            cat,
            "Pre-rename services",
            Status::Pass,
            "none installed",
        );
    } else {
        c.add(
            "system.legacy_services",
            cat,
            "Pre-rename services",
            Status::Warn,
            services.join("; "),
        );
        c.hint("An old dpld service is still installed. It holds the ports and the old control socket.");
        c.fix("Replace it with the Paddock daemon", "sudo paddock setup");
    }

    let env = paddock_core::env::legacy_in_use();
    if !env.is_empty() {
        c.add(
            "system.legacy_env",
            cat,
            "Deprecated environment",
            Status::Warn,
            format!("{} still set", env.join(", ")),
        );
        c.hint(
            "DPL_* is read as a fallback for now; rename it to PADDOCK_* (DPLD_* to PADDOCKD_*).",
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use paddock_core::migrate::{inspect, migrate_dir};

    fn tmp(tag: &str) -> std::path::PathBuf {
        let p =
            std::env::temp_dir().join(format!("paddock-cli-migrate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn doctor_verdicts_follow_the_data_state() {
        let root = tmp("verdict");
        let (old, new) = (root.join(".dpl"), root.join(".paddock"));

        let (s, _, fix) = data_verdict(&inspect(&old, &new));
        assert_eq!(s, Status::Pass);
        assert!(fix.is_none());

        std::fs::create_dir_all(old.join("certs")).unwrap();
        std::fs::write(old.join("config.toml"), "x").unwrap();
        let (s, _, fix) = data_verdict(&inspect(&old, &new));
        assert_eq!(s, Status::Warn);
        assert_eq!(fix.map(|f| f.1), Some("paddock migrate"));

        migrate_dir(&old, &new).unwrap();
        let (s, detail, _) = data_verdict(&inspect(&old, &new));
        assert_eq!(s, Status::Info);
        assert!(detail.contains("symlink"));

        // Both populated: a failure, never an automatic merge.
        let both = tmp("verdict-both");
        std::fs::create_dir_all(both.join(".dpl")).unwrap();
        std::fs::write(both.join(".dpl/a"), "x").unwrap();
        std::fs::create_dir_all(both.join(".paddock")).unwrap();
        std::fs::write(both.join(".paddock/b"), "y").unwrap();
        let (s, _, _) = data_verdict(&inspect(&both.join(".dpl"), &both.join(".paddock")));
        assert_eq!(s, Status::Fail);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&both);
    }
}
