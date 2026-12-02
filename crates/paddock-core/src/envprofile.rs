//! Named per-site environment profiles (`fast`, `debug`, `profile`, or your own).
//!
//! A profile is a bundle of the settings that already have their own verbs:
//! Xdebug mode, the SPX profiler, opcache preload, and the pinned PHP. Applying
//! one is a *plan* — the list of those existing verbs needed to move a site from
//! its current state to the profile's — computed here as a pure function and
//! executed by the CLI through the same code paths as `paddock xdebug`,
//! `paddock profile`, `paddock preload`, and `paddock use`.
//!
//! User profiles live in `config.toml` under `[env_profiles.<name>]` and shadow
//! built-ins of the same name. Which profile a site last applied is recorded in
//! `[site_env_profile]`, keyed by site name (like tags, so it needs no link).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What a profile sets. Absent fields are left as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EnvProfile {
    /// Xdebug mode (`off`, `debug`, `debug,develop`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xdebug: Option<String>,
    /// SPX flame-graph profiler on/off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<bool>,
    /// Opcache preload on/off (on uses the project's existing preload script).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preload: Option<bool>,
    /// Pin a PHP version (`8.3`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub php: Option<String>,
}

/// The built-in profiles.
pub fn builtin() -> BTreeMap<String, EnvProfile> {
    let p = |xdebug: &str, profile: bool, preload: bool| EnvProfile {
        xdebug: Some(xdebug.into()),
        profile: Some(profile),
        preload: Some(preload),
        php: None,
    };
    BTreeMap::from([
        ("fast".to_string(), p("off", false, true)),
        ("debug".to_string(), p("debug", false, false)),
        ("profile".to_string(), p("off", true, false)),
    ])
}

/// Built-ins overlaid with the user's profiles.
pub fn all(user: &BTreeMap<String, EnvProfile>) -> BTreeMap<String, EnvProfile> {
    let mut m = builtin();
    for (k, v) in user {
        m.insert(k.to_lowercase(), v.clone());
    }
    m
}

/// A site's current settings, as far as profiles care.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteState {
    /// Effective Xdebug mode (`off` when none).
    pub xdebug: String,
    pub profile: bool,
    /// Preload script path, if preload is on.
    pub preload: Option<String>,
    /// Pinned PHP, if any.
    pub php: Option<String>,
}

/// One existing verb to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum Step {
    /// `paddock use <version> <site>`
    UsePhp { version: String },
    /// `paddock xdebug mode <mode> <site>`
    Xdebug { mode: String },
    /// `paddock profile on|off <site>`
    Profile { on: bool },
    /// `paddock preload on <site> --script <script>` / `paddock preload off <site>`
    Preload { script: Option<String> },
}

impl Step {
    /// The equivalent paddock command, for display and `--json`.
    pub fn argv(&self, site: &str) -> Vec<String> {
        let v = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        match self {
            Step::UsePhp { version } => v(&["paddock", "use", version, site]),
            Step::Xdebug { mode } => v(&["paddock", "xdebug", "mode", mode, site]),
            Step::Profile { on } => {
                v(&["paddock", "profile", if *on { "on" } else { "off" }, site])
            }
            Step::Preload { script: Some(s) } => {
                v(&["paddock", "preload", "on", site, "--script", s])
            }
            Step::Preload { script: None } => v(&["paddock", "preload", "off", site]),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub steps: Vec<Step>,
    /// Things the profile asked for that couldn't be planned.
    pub warnings: Vec<String>,
}

/// Work out the verbs that move `state` to `profile`. Settings already in place
/// produce no step, so applying a profile twice is a no-op.
///
/// `preload_script` is the project's existing preload script, if it has one.
/// A profile never *creates* one: scaffolding writes into the user's repo, so
/// without a script the preload request becomes a warning.
pub fn plan(profile: &EnvProfile, state: &SiteState, preload_script: Option<&str>) -> Plan {
    let mut plan = Plan::default();

    if let Some(want) = &profile.php {
        if state.php.as_deref() != Some(want.as_str()) {
            plan.steps.push(Step::UsePhp {
                version: want.clone(),
            });
        }
    }

    if let Some(raw) = &profile.xdebug {
        match crate::xdebug::Mode::parse(raw) {
            Ok(want) => {
                let have = crate::xdebug::Mode::parse(&state.xdebug).unwrap_or_default();
                if want != have {
                    plan.steps.push(Step::Xdebug {
                        mode: want.as_str().to_string(),
                    });
                }
            }
            Err(e) => plan.warnings.push(format!("xdebug `{raw}` skipped: {e}")),
        }
    }

    if let Some(on) = profile.profile {
        if on != state.profile {
            plan.steps.push(Step::Profile { on });
        }
    }

    match profile.preload {
        Some(true) if state.preload.is_none() => match preload_script {
            Some(script) => plan.steps.push(Step::Preload {
                script: Some(script.to_string()),
            }),
            None => plan.warnings.push(
                "preload skipped: no paddock-preload.php in the project \
                 (create one with `paddock preload generate`)"
                    .into(),
            ),
        },
        Some(false) if state.preload.is_some() => plan.steps.push(Step::Preload { script: None }),
        _ => {}
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(xdebug: &str, profile: bool, preload: Option<&str>) -> SiteState {
        SiteState {
            xdebug: xdebug.into(),
            profile,
            preload: preload.map(str::to_string),
            php: Some("8.3".into()),
        }
    }

    #[test]
    fn builtins_exist_and_user_shadows() {
        let b = builtin();
        assert_eq!(b["fast"].xdebug.as_deref(), Some("off"));
        assert_eq!(b["fast"].preload, Some(true));
        assert_eq!(b["debug"].xdebug.as_deref(), Some("debug"));
        assert_eq!(b["profile"].profile, Some(true));
        let user = BTreeMap::from([(
            "Debug".to_string(),
            EnvProfile {
                xdebug: Some("debug,develop".into()),
                ..Default::default()
            },
        )]);
        let a = all(&user);
        assert_eq!(a["debug"].xdebug.as_deref(), Some("debug,develop"));
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn fast_from_debug_turns_xdebug_off_and_preload_on() {
        let p = plan(
            &builtin()["fast"],
            &state("debug", false, None),
            Some("paddock-preload.php"),
        );
        assert_eq!(
            p.steps,
            [
                Step::Xdebug { mode: "off".into() },
                Step::Preload {
                    script: Some("paddock-preload.php".into())
                }
            ]
        );
        assert!(p.warnings.is_empty());
    }

    #[test]
    fn already_applied_is_a_noop() {
        let p = plan(
            &builtin()["fast"],
            &state("off", false, Some("paddock-preload.php")),
            Some("paddock-preload.php"),
        );
        assert!(p.steps.is_empty() && p.warnings.is_empty());
    }

    #[test]
    fn profile_profile_switches_spx_on_and_preload_off() {
        let p = plan(
            &builtin()["profile"],
            &state("off", false, Some("p.php")),
            None,
        );
        assert_eq!(
            p.steps,
            [Step::Profile { on: true }, Step::Preload { script: None }]
        );
    }

    #[test]
    fn missing_preload_script_warns_instead_of_planning() {
        let p = plan(&builtin()["fast"], &state("off", false, None), None);
        assert!(p.steps.is_empty());
        assert_eq!(p.warnings.len(), 1);
    }

    #[test]
    fn xdebug_modes_compare_canonically_and_bad_modes_warn() {
        let want = EnvProfile {
            xdebug: Some("develop,debug".into()),
            ..Default::default()
        };
        assert!(plan(&want, &state("debug,develop", false, None), None)
            .steps
            .is_empty());
        let bad = EnvProfile {
            xdebug: Some("bogus".into()),
            ..Default::default()
        };
        let p = plan(&bad, &state("off", false, None), None);
        assert!(p.steps.is_empty() && p.warnings.len() == 1);
    }

    #[test]
    fn php_pin_comes_first_and_argv_matches_existing_verbs() {
        let prof = EnvProfile {
            php: Some("8.4".into()),
            xdebug: Some("debug".into()),
            profile: Some(true),
            preload: Some(true),
        };
        let p = plan(
            &prof,
            &state("off", false, None),
            Some("paddock-preload.php"),
        );
        let argv: Vec<String> = p.steps.iter().map(|s| s.argv("blog").join(" ")).collect();
        assert_eq!(
            argv,
            [
                "paddock use 8.4 blog",
                "paddock xdebug mode debug blog",
                "paddock profile on blog",
                "paddock preload on blog --script paddock-preload.php",
            ]
        );
    }

    #[test]
    fn toml_roundtrip() {
        let t = "[mine]\nxdebug = \"debug,develop\"\nprofile = false\n";
        let m: BTreeMap<String, EnvProfile> = toml::from_str(t).unwrap();
        assert_eq!(m["mine"].profile, Some(false));
        assert_eq!(m["mine"].preload, None);
    }
}
