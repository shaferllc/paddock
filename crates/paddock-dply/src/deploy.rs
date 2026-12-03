//! The `dply` (servers/sites) and `dply Edge` deploy providers, over the
//! existing endpoint wrappers. Credentials come from the shared
//! `~/.dply/config.json` (0600) or `$DPLY_TOKEN` through [`DplyClient`]; nothing
//! is copied anywhere.
//!
//! Everything the server says is untrusted. Strings are cleaned and capped, the
//! bearer token is scrubbed from every string and error before it leaves this
//! module (a hostile host may echo the `Authorization` header back), and the
//! host the token is sent to must be https (loopback http is allowed for local
//! fakes and self-hosted development).
//!
//! The response field names below follow the dply API reference as the existing
//! CLI reads it, with the aliases that CLI tolerates. They have not been checked
//! against a live server from here.

use std::path::Path;

use paddock_core::deploy::preflight::{Check, Status};
use paddock_core::deploy::provider::{
    Capabilities, DeployOutcome, DeployRequest, DeployStatus, PResult, Provider, ProviderError,
    RemoteDeployment, RemoteInfo,
};
use paddock_core::deploy::{clean_text, targets, Target};
use paddock_core::models;
use serde_json::Value;

use crate::{endpoints as ep, ConfigStore, DplyApiError, DplyClient};

pub struct DplyProvider {
    client: DplyClient,
    edge: bool,
}

/// Open the provider for `target`. The host is, in order: the target's, the
/// `--host` flag, `$DPLY_HOST`, the stored default, then dply.io.
pub fn open(
    target: &Target,
    host_flag: Option<&str>,
    home: Option<String>,
) -> PResult<DplyProvider> {
    let edge = match target.provider.as_str() {
        "dply" => false,
        "dply-edge" => true,
        other => {
            return Err(ProviderError::new(format!(
                "`{other}` isn't a dply provider"
            )))
        }
    };
    let store = ConfigStore::new(home.clone());
    let own_host = store
        .resolve_host(host_flag)
        .map_err(|e| ProviderError::new(e.to_string()))?;
    // paddock.toml is committed and may come from anyone: a host named there is
    // not one the user chose, so `$DPLY_TOKEN` is never sent to it. Only a token
    // the user stored for that very host (by logging in to it) is.
    let from_file = target
        .host_origin()
        .filter(|h| ConfigStore::normalize_host(h) != ConfigStore::normalize_host(&own_host));
    let host = target.host_origin().unwrap_or(own_host);
    if !targets::valid_host(&host) {
        return Err(ProviderError::new(
            "refusing to send a token to that host: it must be https:// (http:// only for localhost)",
        ));
    }
    let client = if from_file.is_some() {
        let stored = store
            .host_entry(&host)
            .map_err(|e| ProviderError::new(e.to_string()))?
            .map(|e| e.token)
            .filter(|t| !t.is_empty());
        DplyClient::new(host, stored)
    } else {
        DplyClient::for_active(Some(&host), home)
    }
    .map_err(|e| ProviderError::new(e.to_string()))?;
    Ok(DplyProvider { client, edge })
}

impl DplyProvider {
    pub fn authenticated(&self) -> bool {
        self.client.is_authenticated()
    }

    pub fn host(&self) -> &str {
        &self.client.host
    }

    fn redact(&self, s: &str) -> String {
        match self.client.require_token() {
            Ok(t) if !t.is_empty() => s.replace(t, "***"),
            _ => s.to_string(),
        }
    }

    /// A server-supplied string: scrubbed, flattened, capped.
    fn text(&self, s: &str, max: usize) -> String {
        clean_text(&self.redact(s), max)
    }

    fn err(&self, e: DplyApiError) -> ProviderError {
        let msg = match &e {
            DplyApiError::NotAuthenticated { .. } => {
                "not signed in to dply. Run `paddock dply login`.".to_string()
            }
            // Not `raw`: that is the response body, which can be anything.
            DplyApiError::Api {
                status, message, ..
            } => format!("dply answered {status}: {message}"),
            other => other.to_string(),
        };
        ProviderError::new(self.redact(&msg))
    }

    fn field(&self, v: &Value, names: &[&str], max: usize) -> Option<String> {
        let s = models::cell_of(v, names);
        (!s.is_empty()).then(|| self.text(&s, max))
    }

    fn deployment_status(&self, v: &Value) -> DeployStatus {
        let log = models::field(v, &["log", "output", "logs"]).and_then(|l| l.as_str());
        DeployStatus {
            id: self.field(v, &["id", "uuid", "deployment_id"], 80),
            status: self
                .field(v, &["status", "state"], 40)
                .unwrap_or_else(|| "unknown".into())
                .to_lowercase(),
            commit: self.field(v, &["git_commit", "commit", "commit_sha", "sha"], 64),
            branch: self.field(v, &["git_branch", "branch"], 120),
            url: self.field(v, &["url", "live_url", "preview_url", "hostname"], 300),
            started_at: self.field(v, &["started_at", "created_at"], 40),
            finished_at: self.field(v, &["finished_at", "completed_at"], 40),
            log_tail: log.map(|l| self.log_tail(l)),
        }
    }

    /// The last ~4 KB of a log, newlines kept, everything else control dropped.
    fn log_tail(&self, log: &str) -> String {
        let clean: String = self
            .redact(log)
            .chars()
            .filter(|c| *c == '\n' || !c.is_control())
            .collect();
        let n = clean.chars().count();
        clean.chars().skip(n.saturating_sub(4000)).collect()
    }

    fn rows(&self, v: &Value) -> Vec<Value> {
        let v = match v.get("data") {
            Some(d) if d.is_array() => d.clone(),
            _ => v.clone(),
        };
        models::rows(&v)
    }
}

impl Provider for DplyProvider {
    fn id(&self) -> &'static str {
        if self.edge {
            "dply-edge"
        } else {
            "dply"
        }
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            deploy: true,
            status: true,
            history: true,
            env_keys: true,
            lint: self.edge,
        }
    }

    fn whoami(&self) -> PResult<String> {
        self.client.require_token().map_err(|e| self.err(e))?;
        let v = ep::operator::summary(&self.client).map_err(|e| self.err(e))?;
        Ok(self
            .field(
                &v,
                &["operator.name", "operator.email", "organization.name"],
                80,
            )
            .unwrap_or_else(|| "your dply account".into()))
    }

    fn remote_info(&self, t: &Target) -> PResult<RemoteInfo> {
        let v = if self.edge {
            ep::edge::show(&self.client, &t.remote)
        } else {
            ep::sites::show(&self.client, &t.remote)
        }
        .map_err(|e| self.err(e))?;
        Ok(RemoteInfo {
            name: self.field(&v, &["name", "slug"], 120),
            url: self.field(&v, &["live_url", "url", "hostname"], 300),
            php_version: self.field(&v, &["runtime_version", "php_version"], 20),
            branch: self.field(&v, &["git_branch", "branch", "deploy_branch"], 120),
        })
    }

    fn env_keys(&self, t: &Target) -> PResult<Vec<String>> {
        // Values come back too; only the key names are ever kept.
        let v = if self.edge {
            ep::edge::env_list(&self.client, &t.remote, None)
        } else {
            ep::site::env_list(&self.client, &t.remote)
        }
        .map_err(|e| self.err(e))?;
        let mut keys: Vec<String> = match v.as_object() {
            Some(map) if !map.contains_key("key") && !map.contains_key("data") => {
                map.keys().cloned().collect()
            }
            _ => self
                .rows(&v)
                .iter()
                .map(|r| models::cell_of(r, &["key", "name"]))
                .filter(|k| !k.is_empty())
                .collect(),
        };
        keys.iter_mut().for_each(|k| *k = clean_text(k, 120));
        keys.truncate(2000);
        Ok(keys)
    }

    fn lint(&self, _t: &Target, project: &Path) -> Vec<Check> {
        if !self.edge {
            return Vec::new();
        }
        let id = "remote.lint";
        let label = "dply Edge config";
        let Some(file) = ["dply.yaml", "dply.yml", "dply.json"]
            .iter()
            .map(|f| project.join(f))
            .find(|p| p.is_file())
        else {
            return vec![Check::new(
                id,
                label,
                Status::Skip,
                "no dply.yaml, dply.yml or dply.json",
            )];
        };
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("dply.yaml")
            .to_string();
        let content = match std::fs::metadata(&file) {
            Ok(m) if m.len() <= 256 * 1024 => std::fs::read_to_string(&file).unwrap_or_default(),
            _ => {
                return vec![Check::new(
                    id,
                    label,
                    Status::Warn,
                    format!("{name} is too large to lint"),
                )]
            }
        };
        match ep::edge::lint(&self.client, &name, &content) {
            Err(e) => vec![Check::new(
                id,
                label,
                Status::Warn,
                format!("couldn't lint {name}: {}", self.err(e)),
            )],
            Ok(r) => {
                let list = |k: &str| -> Vec<String> {
                    r.get(k)
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .map(|i| self.text(&models::cell(Some(i)), 160))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                let (errors, warnings) = (list("errors"), list("warnings"));
                let ok = r
                    .get("ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(errors.is_empty());
                if !ok || !errors.is_empty() {
                    let first = errors.first().cloned().unwrap_or_default();
                    vec![Check::new(
                        id,
                        label,
                        Status::Fail,
                        format!("{name}: {} error(s). {first}", errors.len().max(1)),
                    )]
                } else if !warnings.is_empty() {
                    vec![Check::new(
                        id,
                        label,
                        Status::Warn,
                        format!("{name}: {} warning(s). {}", warnings.len(), warnings[0]),
                    )]
                } else {
                    vec![Check::new(
                        id,
                        label,
                        Status::Ok,
                        format!("{name} is valid"),
                    )]
                }
            }
        }
    }

    fn deploy(&self, t: &Target, req: &DeployRequest) -> PResult<DeployOutcome> {
        let v = if self.edge {
            ep::edge::deploy(
                &self.client,
                &t.remote,
                req.commit.as_deref(),
                req.branch.as_deref(),
            )
        } else {
            // dply sites deploy the branch configured on the site; there is
            // nothing to pin.
            ep::sites::deploy(&self.client, &t.remote)
        }
        .map_err(|e| self.err(e))?;
        let s = self.deployment_status(&v);
        Ok(DeployOutcome {
            id: s.id,
            status: if s.status == "unknown" {
                "queued".into()
            } else {
                s.status
            },
            url: s.url,
        })
    }

    fn status(&self, t: &Target, id: Option<&str>) -> PResult<DeployStatus> {
        if let Some(id) = id {
            // The id is spliced into a URL path.
            if id.is_empty()
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
                || id.contains("..")
            {
                return Err(ProviderError::new("that isn't a deployment id"));
            }
            let v = if self.edge {
                ep::edge::deployment(&self.client, &t.remote, id)
            } else {
                ep::sites::deployment(&self.client, &t.remote, id)
            }
            .map_err(|e| self.err(e))?;
            return Ok(self.deployment_status(&v));
        }
        let v = if self.edge {
            ep::edge::deployments(&self.client, &t.remote, 1)
        } else {
            ep::sites::deployments(&self.client, &t.remote)
        }
        .map_err(|e| self.err(e))?;
        self.rows(&v)
            .first()
            .map(|r| self.deployment_status(r))
            .ok_or_else(|| {
                ProviderError::new("the platform lists no deployments for this site yet")
            })
    }

    fn deployments(&self, t: &Target, limit: usize) -> PResult<Vec<RemoteDeployment>> {
        let limit = limit.clamp(1, 50);
        let v = if self.edge {
            ep::edge::deployments(&self.client, &t.remote, limit as u32)
        } else {
            ep::sites::deployments(&self.client, &t.remote)
        }
        .map_err(|e| self.err(e))?;
        Ok(self
            .rows(&v)
            .iter()
            .take(limit)
            .map(|r| {
                let s = self.deployment_status(r);
                RemoteDeployment {
                    id: s.id,
                    status: s.status,
                    commit: s.commit,
                    branch: s.branch,
                    at: s.started_at,
                }
            })
            .collect())
    }
}
