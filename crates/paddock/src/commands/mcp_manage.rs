//! MCP's management tools: one per operation in [`paddock_core::api`], each a
//! plain call to the daemon's `/api/v1`, so validation, confirm, redaction and
//! the audit log happen in one place. Writes exist only with `--allow-manage`.

use anyhow::{bail, Context, Result};
use paddock_core::api::{self, Kind, Op, Param};
use serde_json::{json, Map, Value};

use super::mcp_debug::Api;

const PREFIX: &str = "api_";

/// A model can plan and run approved code, never approve it.
fn offered(p: &Param) -> bool {
    p.kind != Kind::Approval
}

pub fn op_for(tool: &str) -> Option<&'static Op> {
    api::find(tool.strip_prefix(PREFIX)?).filter(|o| o.mcp)
}

pub fn tools(allow_manage: bool) -> Vec<Value> {
    api::OPS
        .iter()
        .filter(|o| o.mcp && (allow_manage || !o.is_write()))
        .map(|o| {
            let (mut props, mut required) = api::input_schema(o, offered);
            let mut description = o.summary.to_string();
            if let Some(c) = api::confirm_property(o) {
                props["confirm"] = c;
                required.push("confirm");
                description.push_str(" DESTRUCTIVE: ask the user first.");
            }
            if o.job {
                description.push_str(" Returns a job id; poll api_job_get.");
            }
            if o.params.iter().any(|p| !offered(p)) {
                description.push_str(
                    " Cannot approve: if it needs approval, ask the user to do it in the dashboard.",
                );
            }
            super::mcp::tool(
                &format!("{PREFIX}{}", o.id),
                &description,
                props,
                &required,
                !o.is_write(),
            )
        })
        .collect()
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// The HTTP request for a tool call. Only declared arguments (and `confirm`) are
/// forwarded: a model cannot ask for `reveal`.
fn request(o: &Op, args: &Value) -> Result<(String, Option<Value>)> {
    let mut rest: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    if let Some(bad) = rest.keys().find(|k| {
        !(o.params.iter().any(|p| offered(p) && p.name == *k)
            || *k == "confirm" && o.confirm.is_some())
    }) {
        bail!("unsupported argument `{bad}`");
    }
    if let Some(c) = o.confirm {
        if !rest.get("confirm").is_some_and(Value::is_string) {
            bail!("destructive: `confirm` must equal `{c}` (the target)");
        }
    }
    let mut path = format!("{}{}", api::PREFIX, o.path);
    for p in o.params {
        let slot = format!("{{{}}}", p.name);
        if path.contains(&slot) {
            let v = rest.remove(p.name);
            let v = v
                .as_ref()
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty() && *v != "." && *v != "..")
                .with_context(|| format!("`{}` is required", p.name))?;
            path = path.replace(&slot, &encode(v));
        }
    }
    if o.is_write() {
        return Ok((path, (!rest.is_empty()).then_some(Value::Object(rest))));
    }
    let query: Vec<String> = rest
        .iter()
        .map(|(k, v)| {
            let v = v.as_str().map_or_else(|| v.to_string(), str::to_string);
            format!("{k}={}", encode(&v))
        })
        .collect();
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    Ok((path, None))
}

pub fn call(
    http: &Api,
    home: Option<&str>,
    tool: &str,
    args: &Value,
    allow_manage: bool,
) -> Result<String> {
    let o = op_for(tool)
        .filter(|o| allow_manage || !o.is_write())
        .with_context(|| format!("unknown tool `{tool}`"))?;
    let (path, body) = request(o, args)?;
    let token = api::read_token(home)
        .context("no API token yet: start paddockd or run `paddock api token`")?;
    let (status, text) = http.bearer(o.method, &path, body.as_ref(), &token)?;
    let text = text.replace(&token, "[redacted]");
    if !(200..300).contains(&status) {
        let why = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_string));
        bail!(
            "{}",
            why.unwrap_or_else(|| format!("HTTP {status}: {}", json!(text)))
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::mcp::{tool_definitions, McpOpts};

    #[test]
    fn mcp_is_read_only_by_default() {
        let tools = tool_definitions(&McpOpts::default());
        assert!(tools.iter().any(|t| t["name"] == "api_site_get"));
        for t in &tools {
            assert_eq!(t["annotations"]["readOnlyHint"], true, "{}", t["name"]);
        }
        // --allow-actions (debug tools) does not grant management writes.
        let actions = tool_definitions(&McpOpts {
            allow_actions: true,
            ..Default::default()
        });
        assert!(!actions.iter().any(|t| t["name"] == "api_site_unlink"));
        let http = Api {
            port: 1,
            token_path: None,
        };
        let err = call(&http, None, "api_site_unlink", &json!({}), false).unwrap_err();
        assert!(err.to_string().contains("unknown tool"), "{err}");
    }

    #[test]
    fn destructive_tools_require_confirm() {
        let tools = tool_definitions(&McpOpts {
            allow_manage: true,
            ..Default::default()
        });
        for o in api::OPS.iter().filter(|o| o.mcp && o.confirm.is_some()) {
            let t = tools
                .iter()
                .find(|t| t["name"] == format!("api_{}", o.id))
                .unwrap();
            let required = t["inputSchema"]["required"].as_array().unwrap();
            assert!(required.contains(&json!("confirm")), "{}", o.id);
        }
        let drop = op_for("api_database_drop").unwrap();
        assert!(request(drop, &json!({ "name": "shop", "engine": "mysql" })).is_err());
        let (path, body) = request(
            drop,
            &json!({ "name": "shop", "engine": "mysql", "confirm": "shop" }),
        )
        .unwrap();
        assert_eq!(path, "/api/v1/databases/shop");
        assert_eq!(
            body.unwrap(),
            json!({ "engine": "mysql", "confirm": "shop" })
        );
    }

    #[test]
    fn mcp_can_never_approve() {
        let tools = tool_definitions(&McpOpts {
            allow_manage: true,
            allow_actions: true,
            ..Default::default()
        });
        for t in &tools {
            assert!(
                t["inputSchema"]["properties"].get("approve").is_none(),
                "{t}"
            );
        }
        assert!(!tools.iter().any(|t| t["name"] == "api_repo_clone"));
        let gated: Vec<_> = api::OPS
            .iter()
            .filter(|o| o.params.iter().any(|p| p.kind == Kind::Approval))
            .collect();
        assert!(gated.len() >= 5);
        let args = json!({ "site": "a", "name": "a", "approve": "a".repeat(64) });
        for o in gated {
            let e = request(o, &args).unwrap_err().to_string();
            assert!(e.contains("unsupported argument"), "{}: {e}", o.id);
        }
    }

    #[test]
    fn mcp_cannot_run_project_code_around_the_gate() {
        let opts = McpOpts {
            allow_manage: true,
            allow_actions: true,
            ..Default::default()
        };
        let tools = tool_definitions(&opts);
        let http = Api {
            port: 1,
            token_path: None,
        };
        for id in [
            "site_set_runtime",
            "site_dev_start",
            "site_dev_restart",
            "site_queue",
            "site_schedule",
            "site_reverb",
        ] {
            let name = format!("api_{id}");
            assert!(!tools.iter().any(|t| t["name"] == name.as_str()), "{id}");
            let e = call(&http, None, &name, &json!({}), true).unwrap_err();
            assert!(e.to_string().contains("unknown tool"), "{id}: {e}");
        }
    }

    #[test]
    fn arguments_cannot_escape_the_route_or_reveal() {
        let get = op_for("api_site_get").unwrap();
        assert_eq!(
            request(get, &json!({ "site": "../a b?x" })).unwrap().0,
            "/api/v1/sites/..%2Fa%20b%3Fx"
        );
        assert!(request(get, &json!({ "site": ".." })).is_err());
        assert!(request(get, &json!({ "site": "a", "reveal": "true" })).is_err());
        assert!(op_for("api_mail_get").is_none() && op_for("api_site_logs").is_none());
    }
}
