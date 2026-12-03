//! The one interface every deploy platform implements.
//!
//! Implementations live next to their API clients (`paddock-dply` for dply and
//! dply Edge; Forge and Laravel Cloud will follow). Every optional capability is
//! a default method that says "unsupported", plus a flag in [`Capabilities`] so a
//! UI only offers what exists. The trait is object-safe and synchronous, like
//! the clients under it.
//!
//! Contract for implementors:
//! * Errors are [`ProviderError`]s whose text has already been through
//!   [`super::clean_text`] and had the credential redacted. A remote body is
//!   hostile: it may echo the token, be huge, or contain control characters.
//! * Nothing here starts a deploy except [`Provider::deploy`], and only the CLI's
//!   confirmed path calls it.

use std::path::Path;

use serde::Serialize;

use super::preflight::Check;
use super::targets::Target;

#[derive(Debug, Clone)]
pub struct ProviderError(pub String);

impl ProviderError {
    pub fn new(msg: impl AsRef<str>) -> Self {
        ProviderError(super::clean_text(msg.as_ref(), 300))
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ProviderError {}

pub type PResult<T> = Result<T, ProviderError>;

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Capabilities {
    pub deploy: bool,
    pub status: bool,
    pub history: bool,
    pub env_keys: bool,
    pub lint: bool,
}

/// What the platform says about the remote site. Every field is optional:
/// platforms differ and responses are not trusted to be complete.
#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteInfo {
    pub name: Option<String>,
    pub url: Option<String>,
    pub php_version: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DeployRequest {
    pub commit: Option<String>,
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeployOutcome {
    pub id: Option<String>,
    pub status: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DeployStatus {
    pub id: Option<String>,
    pub status: String,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub url: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// The tail of the platform's log, capped.
    pub log_tail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RemoteDeployment {
    pub id: Option<String>,
    pub status: String,
    pub commit: Option<String>,
    pub branch: Option<String>,
    pub at: Option<String>,
}

impl DeployStatus {
    /// `true` once the platform is done, one way or the other.
    pub fn finished(&self) -> bool {
        is_terminal(&self.status)
    }
    pub fn succeeded(&self) -> bool {
        matches!(
            self.status.as_str(),
            "succeeded" | "success" | "successful" | "finished" | "live" | "completed" | "deployed"
        )
    }
}

pub fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "succeeded"
            | "success"
            | "successful"
            | "finished"
            | "live"
            | "completed"
            | "deployed"
            | "failed"
            | "failure"
            | "error"
            | "errored"
            | "cancelled"
            | "canceled"
            | "rolled_back"
    )
}

pub trait Provider {
    fn id(&self) -> &'static str;
    fn capabilities(&self) -> Capabilities;

    /// Who the stored credential belongs to; proves it works.
    fn whoami(&self) -> PResult<String>;
    fn remote_info(&self, target: &Target) -> PResult<RemoteInfo>;

    /// Names (never values) of the environment variables set on the remote.
    fn env_keys(&self, _target: &Target) -> PResult<Vec<String>> {
        Err(ProviderError::new("this provider can't list env keys"))
    }

    /// Platform-specific preflight checks (dply Edge lints its config).
    fn lint(&self, _target: &Target, _project: &Path) -> Vec<Check> {
        Vec::new()
    }

    /// Start a deployment. Called only after an explicit confirmation.
    fn deploy(&self, target: &Target, req: &DeployRequest) -> PResult<DeployOutcome>;

    /// One deployment's state: `id`, or the latest when `None`.
    fn status(&self, target: &Target, id: Option<&str>) -> PResult<DeployStatus>;

    fn deployments(&self, _target: &Target, _limit: usize) -> PResult<Vec<RemoteDeployment>> {
        Err(ProviderError::new("this provider can't list deployments"))
    }
}
