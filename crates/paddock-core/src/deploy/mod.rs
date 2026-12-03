//! Deploying a site from Paddock: the vocabulary every provider shares.
//!
//! A **target** says where a site deploys (provider, remote site id, branch). A
//! **provider** is the thing that talks to the remote platform. A deploy is
//! never automatic: [`Plan`] describes what would happen, and only an explicit
//! confirmation by a person (the CLI's `--confirm`, the app's confirm dialog)
//! turns a plan into a request. Nothing in the daemon, the file watcher, a hook
//! or an MCP tool starts one.
//!
//! Secrets never live here. A target holds no token; credentials come from the
//! provider's own store (dply's `~/.dply/config.json`, or [`secrets`]), and every
//! string that came from a remote server passes through [`clean_text`] before it
//! is shown or written down.

pub mod fsafe;
pub mod history;
pub mod preflight;
pub mod provider;
pub mod secrets;
pub mod targets;

pub use history::Record;
pub use preflight::{Check, GitState, Report, Status};
pub use provider::{
    Capabilities, DeployOutcome, DeployRequest, DeployStatus, Provider, ProviderError,
    RemoteDeployment, RemoteInfo,
};
pub use targets::{DeploySpec, Target};

use serde::Serialize;

/// Providers Paddock knows. The Forge and Laravel Cloud ones slot in here later.
pub const PROVIDERS: &[(&str, &str)] = &[("dply", "dply"), ("dply-edge", "dply Edge")];

pub fn provider_label(id: &str) -> &str {
    PROVIDERS
        .iter()
        .find(|(i, _)| *i == id)
        .map(|(_, l)| *l)
        .unwrap_or(id)
}

/// Text from a remote server (or a failed command) made safe to print and store:
/// control characters dropped, length capped. UIs must still render it as text.
pub fn clean_text(s: &str, max_chars: usize) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// What `deploy run` shows without `--confirm`, and what the app's confirm
/// dialog renders: the whole effect of confirming, in words.
#[derive(Debug, Clone, Serialize)]
pub struct Plan {
    pub site: String,
    pub target: Target,
    pub provider_label: String,
    pub branch: Option<String>,
    pub commit: Option<String>,
    /// Exactly what confirming does, one sentence per step.
    pub steps: Vec<String>,
    pub preflight: Report,
    /// A failed preflight check blocks the deploy even with `--confirm`.
    pub blocked: bool,
}

impl Plan {
    pub fn new(site: &str, target: &Target, git: &GitState, preflight: Report) -> Plan {
        let label = provider_label(&target.provider).to_string();
        let host = target.host.as_deref().unwrap_or("its default host");
        // Only dply Edge can be told which commit; dply sites deploy whatever
        // their configured branch points at.
        let pins = target.provider == "dply-edge";
        let branch = if pins {
            target.branch.clone().or_else(|| git.branch.clone())
        } else {
            target.branch.clone()
        };
        let commit = if pins { git.commit.clone() } else { None };
        let at = match (&branch, &commit) {
            (Some(b), Some(c)) if pins => format!(" from branch `{b}` at commit {c}"),
            (Some(b), _) => format!(" from the branch `{b}`"),
            _ if !pins => " from the branch configured on the platform".to_string(),
            _ => String::new(),
        };
        let steps = vec![
            format!("Ask {label} ({host}) to deploy `{}`{at}.", target.remote),
            "The platform builds what is pushed to git, not your working tree.".into(),
            "Nothing else runs on this machine, and no .env values are sent.".into(),
        ];
        let blocked = !preflight.ok;
        Plan {
            site: site.to_string(),
            target: target.clone(),
            provider_label: label,
            branch,
            commit,
            steps,
            preflight,
            blocked,
        }
    }
}
