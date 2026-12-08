//! `paddock.toml` — a project's committable environment spec.
//!
//! One file at the repo root captures everything paddock knows about a site that
//! isn't already a repo file (PHP pin, HTTPS, runtime, Xdebug, profiler,
//! preload, branch-aware database, required services, dev server), so a teammate
//! runs `paddock up` and gets an identical environment.
//!
//! The Node *version* is deliberately absent — that pin already lives in
//! `.nvmrc`/`.node-version`, which the repo carries. The dev *script* is here,
//! though, because no repo file says which of a project's scripts should be
//! supervised: `package.json` lists `dev`, `watch` and `build` without ranking
//! them, and picking one is a decision about the environment, not the code.
//!
//! Semantics are declarative: `paddock up` makes the site match the file exactly —
//! an absent key means "default/off", not "leave as is" — so re-running it is
//! idempotent and the file is the single source of truth.

use serde::{Deserialize, Serialize};

pub const FILE_NAME: &str = "paddock.toml";

/// The pre-rename name. Still read (with a deprecation note) when no
/// `paddock.toml` exists; never written.
pub const LEGACY_FILE_NAME: &str = "dpl.toml";

/// The spec file in `dir`: `paddock.toml`, else the legacy `dpl.toml`.
/// The flag says the legacy name was used.
pub fn locate(dir: &std::path::Path) -> Option<(std::path::PathBuf, bool)> {
    let new = dir.join(FILE_NAME);
    if new.is_file() {
        return Some((new, false));
    }
    let old = dir.join(LEGACY_FILE_NAME);
    old.is_file().then_some((old, true))
}

/// Everything `paddock up` applies. Field names are the file's keys.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteSpec {
    /// Site name (`<name>.test`). Default: the folder name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// PHP version pin, e.g. `"8.3"`. Absent = the machine default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
    /// Serve over HTTPS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secure: bool,
    /// Application server: absent/`"fpm"` = php-fpm, else `"octane-swoole"`,
    /// `"octane-roadrunner"`, `"octane-frankenphp"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    /// Watch this project's PHP sources and reload the Octane workers on change.
    /// Absent = the default, which is on; only a project that deliberately turns
    /// it off needs the key. Ignored without an Octane `runtime`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<bool>,
    /// Go version pin for managed runtimes (`paddock runtime`), e.g. `"1.23"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub go: Option<String>,
    /// Rust toolchain pin, e.g. `"1.82.0"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rust: Option<String>,
    /// Ruby version pin, e.g. `"3.3"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruby: Option<String>,
    /// Node version pin, e.g. `"22"`. `.nvmrc` stays the portable way; this is
    /// for projects that keep everything in `paddock.toml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Xdebug mode for the site, e.g. `"debug"`. Absent = off/default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xdebug: Option<String>,
    /// SPX profiler on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub profile: bool,
    /// Opcache preload script, relative to the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preload: Option<String>,
    /// Branch-aware database base name (see `paddock db attach`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
    /// Postgres port for `database`, when not 5432.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_port: Option<u16>,
    /// Engines this project needs running (checked, not auto-created):
    /// `["postgres", "redis", ...]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    /// package.json script the daemon supervises as this project's dev server
    /// (see `paddock dev`), e.g. `"dev"`. Absent = no dev server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<String>,
    /// `[queue]` — how the daemon runs this project's queue worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<crate::workers::QueueSpec>,
    /// `[schedule]` — how the daemon runs this project's scheduler.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<crate::workers::ScheduleSpec>,
    /// `[workers]` — long-running commands the daemon can supervise, e.g.
    /// `ssr = "php artisan inertia:start-ssr"`. Repository code: started only
    /// after `paddock worker on` and the same approval as `[actions]`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub workers: std::collections::BTreeMap<String, String>,
    /// `[deploy]` — where this project deploys. Never holds a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy: Option<crate::deploy::DeploySpec>,
    /// `[run]` — commands `paddock repo` runs for this project. Repository
    /// code: only ever run after the user confirms it, never by the daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunSpec>,
    /// `[actions]` — named one-click commands, e.g. `test = "php artisan test"`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub actions: std::collections::BTreeMap<String, String>,
}

/// Shell commands from `[run]`. Each list replaces Paddock's default for that
/// phase (setup/update: migrate and build; reset: `migrate:fresh --seed`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub update: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reset: Vec<String>,
}

impl SiteSpec {
    pub fn from_toml(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// Serialize with a header comment, ready to commit.
    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).unwrap_or_default();
        format!(
            "# paddock.toml — this project's local environment, applied with `paddock up`.\n\
             # Commit it: a teammate with paddock gets the same site in one command.\n\
             {body}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_toml() {
        let spec = SiteSpec {
            name: Some("myapp".into()),
            php: Some("8.3".into()),
            secure: true,
            runtime: Some("octane-swoole".into()),
            watch: Some(false),
            xdebug: Some("debug".into()),
            profile: false,
            preload: Some("preload.php".into()),
            database: Some("myapp".into()),
            db_port: None,
            services: vec!["postgres".into(), "redis".into()],
            dev: Some("dev".into()),
            go: Some("1.23".into()),
            rust: Some("1.82.0".into()),
            ruby: Some("3.3".into()),
            node: Some("22".into()),
            queue: Some(crate::workers::QueueSpec {
                tries: Some(5),
                ..Default::default()
            }),
            schedule: None,
            workers: [("ssr".to_string(), "node ssr.js".to_string())].into(),
            deploy: Some(crate::deploy::DeploySpec {
                pre: Some("composer test".into()),
                targets: vec![crate::deploy::Target {
                    name: "production".into(),
                    provider: "dply".into(),
                    remote: "my-app".into(),
                    branch: Some("main".into()),
                    host: None,
                }],
            }),
            run: Some(RunSpec {
                setup: vec!["php artisan migrate".into()],
                ..RunSpec::default()
            }),
            actions: [("test".to_string(), "php artisan test".to_string())].into(),
        };
        let text = spec.to_toml();
        assert_eq!(SiteSpec::from_toml(&text).unwrap(), spec);
    }

    #[test]
    fn locate_prefers_the_new_name_and_falls_back_to_the_legacy_one() {
        let dir = std::env::temp_dir().join(format!("paddock-spec-locate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(locate(&dir), None);
        std::fs::write(dir.join(LEGACY_FILE_NAME), "php = \"8.3\"\n").unwrap();
        assert_eq!(locate(&dir), Some((dir.join(LEGACY_FILE_NAME), true)));
        std::fs::write(dir.join(FILE_NAME), "php = \"8.4\"\n").unwrap();
        assert_eq!(locate(&dir), Some((dir.join(FILE_NAME), false)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_file_is_all_defaults() {
        let spec = SiteSpec::from_toml("").unwrap();
        assert_eq!(spec, SiteSpec::default());
    }

    #[test]
    fn defaults_are_omitted_from_output() {
        let text = SiteSpec {
            php: Some("8.4".into()),
            ..Default::default()
        }
        .to_toml();
        assert!(text.contains("php = \"8.4\""));
        for absent in [
            "secure", "profile", "runtime", "watch", "database", "services", "name", "dev",
        ] {
            assert!(
                !text.contains(absent),
                "default field `{absent}` leaked into output:\n{text}"
            );
        }
    }

    #[test]
    fn unknown_keys_are_rejected_loudly() {
        // A typo (`datbase = ...`) must fail, not silently apply nothing.
        assert!(SiteSpec::from_toml("datbase = \"oops\"").is_err());
    }
}
