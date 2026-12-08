//! `paddock mcp` — a Model Context Protocol server over stdio, so an AI coding
//! assistant can see what your local environment is doing: the `.test` sites,
//! their logs, `dumps()` output, captured mail, installed PHP versions and the
//! database/cache services (and start or stop those).
//!
//! The server is hand-rolled newline-delimited JSON-RPC 2.0. **stdout carries
//! protocol messages only** — nothing in this module's serving path may
//! `println!`; diagnostics go to stderr.
//!
//! `paddock mcp install|uninstall|status` writes (or removes, or reports) the entry
//! that makes each client launch `paddock mcp`.

use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use paddock_core::ipc::{Request, Response};
use serde_json::{json, Value};

use crate::daemon;

/// The name our entry is registered under in every client's config.
const SERVER_NAME: &str = "paddock";
/// The server key before the rename. Only an entry that runs `<cmd> mcp` is
/// treated as ours; a same-named server someone else configured is left alone.
const LEGACY_SERVER_NAME: &str = "dpl";

fn is_ours_json(e: &Value) -> bool {
    let a = e.get("args").and_then(Value::as_array);
    a.is_some_and(|a| {
        a.first().and_then(Value::as_str) == Some("mcp")
            && a[1..].iter().all(|f| {
                matches!(
                    f.as_str(),
                    Some("--allow-tinker" | "--allow-actions" | "--allow-manage" | "--allow-boxes")
                )
            })
    })
}
const LATEST_PROTOCOL: &str = "2025-06-18";
const KNOWN_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "Inspect and debug the user's local paddock dev environment: .test sites, logs, dumps, mail, PHP versions, database/cache services, and the debug tools (queries and N+1, exceptions, requests, request timeline, performance, traces, webhooks, mocks, cron, flags, snapshots, load tests, page speed). Start with get_exceptions or get_queries when asked why something is slow or broken. The api_* tools read the management API (sites, projects, services, databases, PHP, runtimes, health). Tools that change state exist only when the user started the server with --allow-actions (debug tools) or --allow-manage (the machine: sites, services, databases, PHP). Destructive tools need a `confirm` argument naming the target; ask the user before using one.";
/// Cap on any one tool's text, so a chatty log can't flood the model's context.
const MAX_TEXT: usize = 60_000;

// ============================================================ JSON-RPC server

/// Serve MCP on stdin/stdout until the client closes the pipe.
pub fn serve(home: Option<&str>, mut opts: McpOpts) -> Result<()> {
    opts.home = home.map(str::to_string);
    // Nothing this server starts may install, approve or enable a plugin.
    std::env::set_var(paddock_core::plugin::NO_TRUST_ENV, "1");
    let tools = Tools {
        home: home.map(str::to_string),
        opts: opts.clone(),
        api: super::mcp_debug::Api::from_env(home),
        session: super::mcp_boxes::session(),
    };
    if opts.allow_boxes {
        super::mcp_boxes::watch(tools.home.clone());
    }
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.context("reading stdin")?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle_line(&line, &opts, &|name, args| tools.call(name, args)) {
            // A client that stopped reading is a client that left.
            if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    }
    if opts.allow_boxes {
        paddock_core::boxes::agent::end_session(home, &tools.session);
    }
    Ok(())
}

/// One inbound line → the line to send back, if any.
fn handle_line(
    line: &str,
    opts: &McpOpts,
    call: &dyn Fn(&str, &Value) -> Result<String>,
) -> Option<String> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => {
            return Some(
                error_reply(&Value::Null, -32700, &format!("parse error: {e}")).to_string(),
            )
        }
    };
    let reply = match msg {
        Value::Array(batch) => {
            let replies: Vec<Value> = batch.iter().filter_map(|m| handle(m, opts, call)).collect();
            (!replies.is_empty()).then_some(Value::Array(replies))
        }
        single => handle(&single, opts, call),
    };
    reply.map(|v| v.to_string())
}

/// One JSON-RPC message → its reply. `None` for notifications (no `id`).
fn handle(
    msg: &Value,
    opts: &McpOpts,
    call: &dyn Fn(&str, &Value) -> Result<String>,
) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str);
    // A message without a method is a response to us; we never send requests.
    let method = method?;
    let id = id?;
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    Some(match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let version = KNOWN_PROTOCOLS
                .iter()
                .find(|v| **v == asked)
                .copied()
                .unwrap_or(LATEST_PROTOCOL);
            ok_reply(
                &id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
                    "instructions": if opts.allow_boxes { super::mcp_boxes::INSTRUCTIONS } else { INSTRUCTIONS },
                }),
            )
        }
        "ping" => ok_reply(&id, json!({})),
        "tools/list" => ok_reply(&id, json!({ "tools": tool_definitions(opts) })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error_reply(&id, -32602, "tools/call needs a tool `name`"));
            };
            if !tool_definitions(opts).iter().any(|t| t["name"] == name) {
                return Some(error_reply(&id, -32602, &format!("unknown tool `{name}`")));
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            // A failing tool is a *result* with isError, so the model sees why.
            let (text, is_error) = match call(name, &args) {
                Ok(t) => (t, false),
                Err(e) => (format!("{e:#}"), true),
            };
            ok_reply(
                &id,
                json!({ "content": [{ "type": "text", "text": clip(text) }], "isError": is_error }),
            )
        }
        other => error_reply(&id, -32601, &format!("method not found: {other}")),
    })
}

fn ok_reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_reply(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn clip(mut text: String) -> String {
    if text.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (truncated)");
    }
    text
}

pub(super) fn tool(
    name: &str,
    description: &str,
    props: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": props, "required": required },
        "annotations": { "readOnlyHint": read_only },
    })
}

pub(super) fn tool_definitions(opts: &McpOpts) -> Vec<Value> {
    // Boxes only, whatever else is set: that is the point of the mode.
    if opts.allow_boxes {
        return super::mcp_boxes::tools(opts.home.as_deref());
    }
    let mut v = base_tool_definitions();
    v.extend(super::mcp_debug::read_tools());
    v.extend(super::mcp_manage::tools(opts.allow_manage));
    if opts.allow_actions || opts.allow_manage {
        v.extend(service_tool_definitions());
    }
    if opts.allow_actions {
        v.extend(super::mcp_debug::action_tools());
    }
    if opts.allow_tinker {
        v.extend(tinker_tool_definitions(opts));
    }
    if let Some(dir) = &opts.plugins {
        v.extend(super::plugin::mcp_tools(
            dir,
            opts.allow_actions || opts.allow_manage,
        ));
    }
    v
}

fn base_tool_definitions() -> Vec<Value> {
    let site =
        json!({ "type": "string", "description": "Site name, e.g. `myapp` (see list_sites)" });
    let svc =
        json!({ "type": "string", "description": "Service instance name (see list_services)" });
    vec![
        tool("list_sites", "List the local .test sites: URL, path, PHP version, framework, whether it is being served.", json!({}), &[], true),
        tool(
            "read_logs",
            "Read the tail of a site's log.",
            json!({ "site": site, "lines": { "type": "integer", "description": "How many trailing lines (default 100, max 1000)" } }),
            &["site"],
            true,
        ),
        tool(
            "read_dumps",
            "Recent dumps() / dump output captured from the user's PHP sites by the paddock debug bridge.",
            json!({ "limit": { "type": "integer", "description": "Most recent N dumps (default 20, max 200)" } }),
            &[],
            true,
        ),
        tool(
            "list_mail",
            "List captured local mail, newest first.",
            json!({
                "mailbox": { "type": "string", "description": "Only this mailbox (a site name; `-` for mail with no username)" },
                "search": { "type": "string", "description": "Match subject, sender, recipient, body" },
                "limit": { "type": "integer", "description": "Max messages (default 20, max 100)" },
            }),
            &[],
            true,
        ),
        tool(
            "read_mail",
            "Read one captured message (from list_mail), including the links in it.",
            json!({
                "id": { "type": "string", "description": "Message id from list_mail" },
                "part": { "type": "string", "enum": ["text", "html", "headers"], "description": "Which representation (default text)" },
            }),
            &["id"],
            true,
        ),
        tool("list_php", "List installed PHP versions and which is the default.", json!({}), &[], true),
        tool("list_services", "List database/cache services (Postgres, MySQL, Redis…) and whether they are running.", json!({}), &[], true),
        tool(
            "db_tables",
            "List the tables in a Postgres/MySQL/MariaDB database of a running service.",
            json!({ "service": svc, "database": { "type": "string", "description": "Database name" } }),
            &["service", "database"],
            true,
        ),
        tool(
            "db_query",
            "Run ONE read-only SQL statement (SELECT/SHOW/EXPLAIN/WITH) against a Postgres/MySQL/MariaDB database. Mutations are refused; the session is read-only.",
            json!({
                "service": svc,
                "database": { "type": "string", "description": "Database name" },
                "sql": { "type": "string", "description": "A single read-only statement" },
            }),
            &["service", "database", "sql"],
            true,
        ),
    ]
}

/// Write tools, so never in the read-only default.
fn service_tool_definitions() -> Vec<Value> {
    let svc =
        json!({ "type": "string", "description": "Service instance name (see list_services)" });
    vec![
        tool(
            "start_service",
            "Start a database/cache service.",
            json!({ "name": svc }),
            &["name"],
            false,
        ),
        tool(
            "stop_service",
            "Stop a database/cache service.",
            json!({ "name": svc }),
            &["name"],
            false,
        ),
        tool(
            "restart_service",
            "Restart a database/cache service.",
            json!({ "name": svc }),
            &["name"],
            false,
        ),
    ]
}

// ================================================================== tinker

const TINKER_MAX_CODE: usize = 20_000;
/// Only the languages whose read-only mode cannot be committed away. A Django or
/// Rails rollback can (`execute("COMMIT")`), so Python and Ruby are not here.
const MCP_LANGUAGES: [&str; 2] = ["php", "sql"];
const TINKER_MAX_MS: usize = 10_000;

/// Names of the tools `tools/list` would show.
#[cfg(test)]
pub(super) fn tool_names(opts: &McpOpts) -> Vec<String> {
    tool_definitions(opts)
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

/// Server-start options. Tinker executes PHP, so it is opt-in and the model cannot widen it.
#[derive(Clone, Debug, Default)]
pub struct McpOpts {
    /// `paddock mcp --allow-tinker`
    pub allow_tinker: bool,
    /// `paddock mcp --allow-actions`: tools that change local state (webhooks, mocks, flags, load tests, ...).
    pub allow_actions: bool,
    /// `paddock mcp --allow-manage`: management-API writes (sites, services, databases, PHP, runtimes).
    pub allow_manage: bool,
    /// `--tinker-conn <id>` (repeatable): the only remote connections a model may name.
    pub tinker_conns: Vec<String>,
    /// `paddock mcp --allow-boxes`: ONLY the box tools.
    pub allow_boxes: bool,
    /// The `--config-dir`, for what the box tools list depends on.
    pub home: Option<String>,
    /// The paddock folder to load plugin tools from (`None`: no plugins).
    pub plugins: Option<std::path::PathBuf>,
}

fn tinker_tool_definitions(opts: &McpOpts) -> Vec<Value> {
    let site =
        json!({ "type": "string", "description": "Site name, e.g. `myapp` (see list_sites)" });
    let mut run_props = json!({
        "code": { "type": "string", "description": "PHP statements, without the opening <?php tag (max 20 KB)" },
        "site": site,
        "timeout_ms": { "type": "integer", "description": "Kill the run after this many ms (default and max 10000)" },
    });
    let mut complete_props = json!({
        "code": { "type": "string", "description": "The PHP source" },
        "cursor": { "type": "integer", "description": "Byte offset of the cursor in `code`" },
        "site": site,
    });
    run_props["language"] = json!({ "type": "string", "enum": MCP_LANGUAGES, "description": "Default php. sql is read-only." });
    if !opts.tinker_conns.is_empty() {
        let conn = json!({ "type": "string", "enum": opts.tinker_conns, "description": "One of the connections the user allowed for MCP; omit to run locally" });
        run_props["conn"] = conn.clone();
        complete_props["conn"] = conn;
    }
    vec![
        tool(
            "tinker_run",
            "Executes code (PHP by default) in the site's application context. Read-only mode is best-effort (database writes are rolled back and obvious write calls refused) and is NOT a sandbox: the code can still read files and make network requests.",
            run_props,
            &["code"],
            false,
        ),
        tool(
            "tinker_complete",
            "Code completions (classes, methods, properties, functions) at a cursor position, resolved by booting the site's application.",
            complete_props,
            &["code", "cursor"],
            false,
        ),
        tool(
            "tinker_history",
            "Recent Tinker runs (code, site, time, outcome), newest first.",
            json!({
                "site": site,
                "limit": { "type": "integer", "description": "How many entries (default 20, max 200)" },
            }),
            &[],
            true,
        ),
    ]
}

/// Build the `paddock tinker …` argv (and optional stdin) for a Tinker MCP tool call.
/// Code travels on stdin, never argv. Runs are always `--read-only` and local unless the
/// user allowlisted a connection at server start; model-supplied `allow_write` or any other
/// unknown property is rejected, never honoured.
fn tinker_argv(name: &str, args: &Value, opts: &McpOpts) -> Result<(Vec<String>, Option<String>)> {
    let allowed: &[&str] = match name {
        "tinker_run" => &["code", "site", "timeout_ms", "conn", "language"],
        "tinker_complete" => &["code", "cursor", "site", "conn"],
        "tinker_history" => &["site", "limit"],
        other => bail!("unknown tinker tool `{other}`"),
    };
    if let Some(obj) = args.as_object() {
        if let Some(bad) = obj.keys().find(|k| !allowed.contains(&k.as_str())) {
            bail!("unsupported argument `{bad}`");
        }
    }
    let mut argv: Vec<String> = vec!["tinker".into()];
    let site = str_arg(args, "site");
    if let Some(v) = site {
        if v.starts_with('-') || v.contains(['\0', '\n']) {
            bail!("`{v}` isn't a valid site name");
        }
    }
    let conn = match str_arg(args, "conn") {
        None => None,
        Some(c) if opts.tinker_conns.iter().any(|x| x == c) => Some(c),
        Some(c) => bail!("connection `{c}` isn't allowed over MCP"),
    };
    let code = || -> Result<String> {
        let code = str_arg(args, "code").context("`code` is required")?;
        if code.len() > TINKER_MAX_CODE {
            bail!(
                "`code` is too large ({} bytes, max {TINKER_MAX_CODE})",
                code.len()
            );
        }
        Ok(code.to_string())
    };
    match name {
        "tinker_run" => {
            let code = code()?;
            argv.push("run".into());
            if let Some(s) = site {
                argv.push(s.into());
            }
            // Only languages that can honour read-only; never `--write`.
            let language = str_arg(args, "language").unwrap_or("php");
            if !MCP_LANGUAGES.contains(&language) {
                bail!("language `{language}` isn't available over MCP");
            }
            argv.extend(["--lang".into(), language.into()]);
            if let Some(c) = conn {
                argv.extend(["--conn".into(), c.into()]);
            }
            let t = int_arg(args, "timeout_ms", TINKER_MAX_MS, TINKER_MAX_MS);
            argv.extend([
                "--read-only".into(),
                "--source".into(),
                "mcp".into(),
                "--timeout".into(),
                t.to_string(),
                "--stream".into(),
            ]);
            Ok((argv, Some(code)))
        }
        "tinker_complete" => {
            let code = code()?;
            let cursor = args
                .get("cursor")
                .and_then(Value::as_u64)
                .context("`cursor` is required")?;
            argv.push("complete".into());
            // Completion in other languages stays out of MCP (§9, §12).
            argv.extend(["--lang".into(), "php".into()]);
            if let Some(s) = site {
                argv.push(s.into());
            }
            if let Some(c) = conn {
                argv.extend(["--conn".into(), c.into()]);
            }
            argv.extend(["--cursor".into(), cursor.to_string(), "--json".into()]);
            Ok((argv, Some(code)))
        }
        _ => {
            argv.push("history".into());
            if let Some(s) = site {
                argv.push(s.into());
            }
            argv.extend([
                "--limit".into(),
                int_arg(args, "limit", 20, 200).to_string(),
                "--json".into(),
            ]);
            Ok((argv, None))
        }
    }
}

/// Run this same binary with `argv`, feeding `stdin`. A runner that fails is a tool error.
pub(super) fn run_self(home: Option<&str>, argv: &[String], stdin: Option<&str>) -> Result<String> {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().context("finding the paddock binary")?;
    let mut cmd = Command::new(exe);
    if let Some(h) = home {
        cmd.args(["--config-dir", h]);
    }
    let mut child = cmd
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting `paddock`")?;
    if let Some(mut si) = child.stdin.take() {
        if let Some(text) = stdin {
            let _ = si.write_all(text.as_bytes());
        }
    }
    let out = child.wait_with_output()?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim().trim_start_matches("error: "));
    }
    Ok(stdout)
}

// ===================================================================== tools

struct Tools {
    home: Option<String>,
    opts: McpOpts,
    api: super::mcp_debug::Api,
    /// Owner of the boxes made through this server.
    session: String,
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn int_arg(args: &Value, key: &str, default: usize, max: usize) -> usize {
    args.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(default)
        .clamp(1, max)
}

/// A site/mail id becomes part of a file name; refuse anything path-like.
fn safe_component(s: &str) -> Result<&str> {
    if s.is_empty() || s.contains(['/', '\\']) || s.contains("..") {
        bail!("`{s}` isn't a valid name");
    }
    Ok(s)
}

impl Tools {
    fn home(&self) -> Option<&str> {
        self.home.as_deref()
    }

    fn call(&self, name: &str, args: &Value) -> Result<String> {
        if self.opts.allow_boxes {
            return super::mcp_boxes::call(self.home(), name, args, &self.session);
        }
        if let Some((plugin, tool)) = name.strip_prefix("plugin_").and_then(|n| n.split_once('_')) {
            return run_self(
                self.home(),
                &["plugin", "mcp-call", plugin, tool].map(str::to_string),
                Some(&args.to_string()),
            );
        }
        match name {
            "list_sites" => self.list_sites(),
            "read_logs" => self.read_logs(args),
            "read_dumps" => read_dumps(int_arg(args, "limit", 20, 200)),
            "list_mail" => self.list_mail(args),
            "read_mail" => self.read_mail(args),
            "list_php" => self.list_php(),
            "list_services" => self.list_services(),
            "db_tables" | "db_query" => {
                let service = str_arg(args, "service").context("`service` is required")?;
                let database = str_arg(args, "database").context("`database` is required")?;
                if name == "db_tables" {
                    super::dbbrowse::mcp_tables(self.home(), service, database)
                } else {
                    let sql = str_arg(args, "sql").context("`sql` is required")?;
                    super::dbbrowse::mcp_query(self.home(), service, database, sql)
                }
            }
            n if super::mcp_debug::is_read(n) => super::mcp_debug::call(&self.api, n, args),
            n if super::mcp_debug::is_action(n) => {
                if !self.opts.allow_actions {
                    bail!("unknown tool `{n}`");
                }
                super::mcp_debug::call(&self.api, n, args)
            }
            "tinker_run" | "tinker_complete" | "tinker_history" => {
                if !self.opts.allow_tinker {
                    bail!("unknown tool `{name}`");
                }
                let (argv, stdin) = tinker_argv(name, args, &self.opts)?;
                run_self(self.home(), &argv, stdin.as_deref())
            }
            n if super::mcp_manage::op_for(n).is_some() => {
                super::mcp_manage::call(&self.api, self.home(), n, args, self.opts.allow_manage)
            }
            "start_service" | "stop_service" | "restart_service" => {
                if !(self.opts.allow_actions || self.opts.allow_manage) {
                    bail!("unknown tool `{name}`");
                }
                let action = name.trim_end_matches("_service");
                let svc = str_arg(args, "name").context("`name` is required")?;
                self.service_action(action, svc)
            }
            other => bail!("unknown tool `{other}`"),
        }
    }

    fn list_sites(&self) -> Result<String> {
        match daemon::call(Request::ListSites, self.home())? {
            Response::Sites {
                sites,
                http_port,
                tld,
            } => {
                let rows: Vec<Value> = sites
                    .iter()
                    .map(|s| {
                        json!({
                            "name": s.name, "url": s.url, "path": s.path, "source": s.source,
                            "php": s.php, "framework": s.framework, "secure": s.secure,
                            "serving": s.serving, "runtime": s.runtime, "tags": s.tags,
                            "database": s.database, "db_branch": s.db_branch,
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(
                    &json!({ "tld": tld, "http_port": http_port, "sites": rows }),
                )?)
            }
            Response::Error { message } => bail!("{message}"),
            other => bail!("unexpected daemon response: {other:?}"),
        }
    }

    fn read_logs(&self, args: &Value) -> Result<String> {
        let site =
            safe_component(str_arg(args, "site").context("`site` is required")?)?.to_lowercase();
        let lines = int_arg(args, "lines", 100, 1000);
        let path = paddock_core::paths::logs_dir(self.home())?.join(format!("{site}.log"));
        if !path.exists() {
            bail!("no log for `{site}` yet — is the site being served? (list_sites)");
        }
        tail_lines(&path, lines)
    }

    fn list_mail(&self, args: &Value) -> Result<String> {
        let dir = paddock_core::paths::mail_dir(self.home())?;
        let limit = int_arg(args, "limit", 20, 100);
        let all = super::mail::load_all(&dir, str_arg(args, "mailbox"), str_arg(args, "search"))?;
        let rows: Vec<Value> = all
            .iter()
            .take(limit)
            .map(|m| {
                let preview: String = m
                    .text
                    .clone()
                    .unwrap_or_default()
                    .chars()
                    .take(160)
                    .collect();
                json!({
                    "id": m.id, "mailbox": m.mailbox, "from": m.from, "to": m.to,
                    "subject": m.subject, "date": m.date, "preview": preview,
                    "has_html": m.html.is_some(),
                    "attachments": m.attachments.iter().filter(|a| !a.inline).count(),
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(
            &json!({ "total": all.len(), "messages": rows }),
        )?)
    }

    fn read_mail(&self, args: &Value) -> Result<String> {
        let id = safe_component(str_arg(args, "id").context("`id` is required")?)?;
        let path = paddock_core::paths::mail_dir(self.home())?.join(format!("{id}.eml"));
        if !path.is_file() {
            bail!("no message `{id}` (list_mail)");
        }
        let m = super::mail::parse(&path)?;
        let body = match str_arg(args, "part").unwrap_or("text") {
            "text" => m.text.clone().unwrap_or_else(|| "(no text part)".into()),
            "html" => m.html.clone().unwrap_or_else(|| "(no html part)".into()),
            "headers" => m
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join("\n"),
            other => bail!("unknown part `{other}` (text|html|headers)"),
        };
        Ok(format!(
            "From: {}\nTo: {}\nSubject: {}\nLinks: {}\n\n{body}",
            m.from,
            m.to,
            m.subject,
            if m.links.is_empty() {
                "(none)".to_string()
            } else {
                m.links.join(" ")
            }
        ))
    }

    fn list_php(&self) -> Result<String> {
        let versions = paddock_core::php::detect();
        let default = super::local::current_default_php(self.home(), &versions);
        let rows: Vec<Value> = versions
            .iter()
            .map(|v| json!({ "version": v.version, "binary": v.binary, "source": v.source, "default": Some(&v.version) == default.as_ref() }))
            .collect();
        Ok(serde_json::to_string_pretty(
            &json!({ "default": default, "versions": rows }),
        )?)
    }

    fn list_services(&self) -> Result<String> {
        let req = Request::Service {
            action: "list".into(),
            name: None,
            engine: None,
            version: None,
            port: None,
        };
        match daemon::call(req, self.home())? {
            Response::ServiceList { services } => {
                let rows: Vec<Value> = services
                    .iter()
                    .map(|s| json!({
                        "name": s.name, "engine": s.engine, "port": s.port, "version": s.version,
                        "installed": s.installed, "running": s.running, "external": s.external,
                    }))
                    .collect();
                Ok(serde_json::to_string_pretty(&rows)?)
            }
            Response::Error { message } => bail!("{message}"),
            other => bail!("unexpected daemon response: {other:?}"),
        }
    }

    fn service_action(&self, action: &str, name: &str) -> Result<String> {
        let req = Request::Service {
            action: action.into(),
            name: Some(name.to_string()),
            engine: None,
            version: None,
            port: None,
        };
        match daemon::call(req, self.home())? {
            Response::Message { text } => Ok(text),
            Response::Ok => Ok(format!("{action} {name}: done")),
            Response::Error { message } => bail!("{message}"),
            other => bail!("unexpected daemon response: {other:?}"),
        }
    }
}

/// The last `n` lines of a file, reading only its tail.
fn tail_lines(path: &Path, n: usize) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    const WINDOW: u64 = 512 * 1024;
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(WINDOW)))?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    // When we started mid-file, the first line is probably partial.
    let skip_first = len > WINDOW && !all.is_empty();
    let usable = &all[usize::from(skip_first)..];
    let start = usable.len().saturating_sub(n);
    let out = usable[start..].join("\n");
    Ok(if out.is_empty() {
        "(log is empty)".to_string()
    } else {
        out
    })
}

/// Recent dumps from the receiver's NDJSON stream. The stream backfills the
/// ring and then tails live forever, so read for a moment and stop.
fn read_dumps(limit: usize) -> Result<String> {
    let dumps = fetch_dumps()?;
    if dumps.is_empty() {
        return Ok("No dumps captured yet. Call dumps($value) in a served .test site.".into());
    }
    let start = dumps.len().saturating_sub(limit);
    Ok(serde_json::to_string_pretty(&dumps[start..])?)
}

/// The receiver's whole ring (up to 1000 payloads), oldest first.
pub fn fetch_dumps() -> Result<Vec<Value>> {
    use std::net::{SocketAddr, TcpStream};
    use std::time::{Duration, Instant};

    let port = paddock_core::env::var("PADDOCK_DUMPS_PORT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9912u16);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_millis(500)).with_context(|| {
            format!("the dumps receiver isn't listening on :{port} — is paddockd running?")
        })?;
    stream.set_read_timeout(Some(Duration::from_millis(250)))?;
    // HTTP/1.0 so the body isn't chunk-framed.
    stream.write_all(
        b"GET /dumps/stream HTTP/1.0\r\nHost: localhost\r\nAccept: application/x-ndjson\r\n\r\n",
    )?;

    let deadline = Instant::now() + Duration::from_millis(800);
    let mut raw = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    while Instant::now() < deadline && raw.len() < 4 * 1024 * 1024 {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(parse_ndjson_body(&raw))
}

/// The JSON objects in an HTTP response body, ignoring the headers and any line
/// that isn't a JSON object (a cut-off final line, chunk-size lines).
fn parse_ndjson_body(raw: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(raw);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    body.lines()
        .map(str::trim)
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

// ================================================================== installer

/// An MCP client paddock knows how to configure.
#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum ClientArg {
    ClaudeCode,
    Cursor,
    Vscode,
    Windsurf,
    Codex,
    /// Every client above.
    All,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Client {
    ClaudeCode,
    Cursor,
    Vscode,
    Windsurf,
    Codex,
}

/// How a client stores its servers.
enum Format {
    /// JSON object holding servers under `key`.
    Json { key: &'static str },
    /// TOML `[mcp_servers.<name>]` tables.
    Toml,
}

impl ClientArg {
    fn clients(self) -> Vec<Client> {
        match self {
            ClientArg::ClaudeCode => vec![Client::ClaudeCode],
            ClientArg::Cursor => vec![Client::Cursor],
            ClientArg::Vscode => vec![Client::Vscode],
            ClientArg::Windsurf => vec![Client::Windsurf],
            ClientArg::Codex => vec![Client::Codex],
            ClientArg::All => vec![
                Client::ClaudeCode,
                Client::Cursor,
                Client::Vscode,
                Client::Windsurf,
                Client::Codex,
            ],
        }
    }
}

impl Client {
    fn label(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude-code",
            Client::Cursor => "cursor",
            Client::Vscode => "vscode",
            Client::Windsurf => "windsurf",
            Client::Codex => "codex",
        }
    }

    /// Every client's config location and shape, in one place.
    fn config(self, home: &Path) -> (PathBuf, Format) {
        match self {
            // User-scope servers live in the top-level `mcpServers` of ~/.claude.json.
            Client::ClaudeCode => (
                home.join(".claude.json"),
                Format::Json { key: "mcpServers" },
            ),
            Client::Cursor => (
                home.join(".cursor/mcp.json"),
                Format::Json { key: "mcpServers" },
            ),
            Client::Windsurf => (
                home.join(".codeium/windsurf/mcp_config.json"),
                Format::Json { key: "mcpServers" },
            ),
            // VS Code's user-level mcp.json uses `servers`.
            Client::Vscode => {
                let dir = if cfg!(target_os = "macos") {
                    home.join("Library/Application Support/Code/User")
                } else {
                    home.join(".config/Code/User")
                };
                (dir.join("mcp.json"), Format::Json { key: "servers" })
            }
            Client::Codex => (home.join(".codex/config.toml"), Format::Toml),
        }
    }

    /// The server entry this client expects.
    #[cfg(test)]
    fn entry(self, command: &str) -> Value {
        self.entry_with(command, false)
    }

    #[cfg(test)]
    fn entry_with(self, command: &str, tinker: bool) -> Value {
        self.entry_flags(command, tinker, false, false)
    }

    fn boxes_entry(self, command: &str) -> Value {
        let mut v = self.entry_flags(command, false, false, false);
        v["args"] = json!(["mcp", "--allow-boxes"]);
        v
    }

    fn entry_flags(self, command: &str, tinker: bool, actions: bool, manage: bool) -> Value {
        let mut args = vec!["mcp"];
        if tinker {
            args.push("--allow-tinker");
        }
        if actions {
            args.push("--allow-actions");
        }
        if manage {
            args.push("--allow-manage");
        }
        let args = json!(args);
        match self {
            Client::ClaudeCode | Client::Vscode => {
                json!({ "type": "stdio", "command": command, "args": args })
            }
            _ => json!({ "command": command, "args": args }),
        }
    }
}

/// What a client's config says about us.
#[derive(Debug, PartialEq, Eq)]
enum State {
    Installed { command: String },
    Absent,
}

/// Insert our entry under `key`, keeping every other key in the file. Fails on
/// content that isn't a JSON object (VS Code's mcp.json may be JSONC with
/// comments — better to stop than to rewrite it lossily).
fn json_install(existing: Option<&str>, key: &str, entry: Value) -> Result<String> {
    let mut root = parse_json_object(existing)?;
    let servers = root
        .as_object_mut()
        .expect("checked object")
        .entry(key)
        .or_insert_with(|| json!({}));
    let Some(servers) = servers.as_object_mut() else {
        bail!("`{key}` in the config isn't an object; not touching it");
    };
    servers.insert(SERVER_NAME.into(), entry);
    if servers.get(LEGACY_SERVER_NAME).is_some_and(is_ours_json) {
        servers.remove(LEGACY_SERVER_NAME);
    }
    Ok(serde_json::to_string_pretty(&root)? + "\n")
}

/// Remove our entry. `None` when there was nothing to remove.
fn json_uninstall(existing: &str, key: &str) -> Result<Option<String>> {
    let mut root = parse_json_object(Some(existing))?;
    let removed = root
        .get_mut(key)
        .and_then(Value::as_object_mut)
        .map(|s| {
            let legacy = s
                .get(LEGACY_SERVER_NAME)
                .is_some_and(is_ours_json)
                .then(|| s.remove(LEGACY_SERVER_NAME))
                .is_some();
            s.remove(SERVER_NAME).is_some() | legacy
        })
        .unwrap_or(false);
    if !removed {
        return Ok(None);
    }
    Ok(Some(serde_json::to_string_pretty(&root)? + "\n"))
}

fn json_state(existing: &str, key: &str) -> Result<State> {
    let root = parse_json_object(Some(existing))?;
    Ok(match root.get(key).and_then(|s| s.get(SERVER_NAME)) {
        Some(e) => State::Installed {
            command: e
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string(),
        },
        None => State::Absent,
    })
}

fn parse_json_object(existing: Option<&str>) -> Result<Value> {
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(json!({})),
        Some(text) => {
            let v: Value = serde_json::from_str(text)
                .context("the config isn't plain JSON (comments?); edit it by hand rather than have paddock rewrite it")?;
            if !v.is_object() {
                bail!("the config's top level isn't a JSON object");
            }
            Ok(v)
        }
    }
}

fn is_ours_toml(e: &toml_edit::Item) -> bool {
    e.get("args").and_then(|a| a.as_array()).is_some_and(|a| {
        a.get(0).and_then(|v| v.as_str()) == Some("mcp")
            && a.iter().skip(1).all(|v| {
                matches!(
                    v.as_str(),
                    Some("--allow-tinker" | "--allow-actions" | "--allow-manage" | "--allow-boxes")
                )
            })
    })
}

#[cfg(test)]
fn toml_install(existing: Option<&str>, command: &str) -> Result<String> {
    toml_install_with(existing, command, false)
}

#[cfg(test)]
fn toml_install_with(existing: Option<&str>, command: &str, tinker: bool) -> Result<String> {
    toml_install_flags(existing, command, tinker, false, false)
}

fn toml_boxes(existing: Option<&str>, command: &str) -> Result<String> {
    let text = toml_install_flags(existing, command, false, false, false)?;
    let mut doc: toml_edit::DocumentMut = text.parse()?;
    let args: toml_edit::Array = ["mcp", "--allow-boxes"].into_iter().collect();
    doc["mcp_servers"][SERVER_NAME]["args"] = toml_edit::value(args);
    Ok(doc.to_string())
}

fn toml_install_flags(
    existing: Option<&str>,
    command: &str,
    tinker: bool,
    actions: bool,
    manage: bool,
) -> Result<String> {
    use toml_edit::{value, Array, DocumentMut, Item, Table};
    let mut doc: DocumentMut = existing
        .unwrap_or("")
        .parse()
        .context("the config isn't valid TOML")?;
    let servers = doc.entry("mcp_servers").or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    let Some(servers) = servers.as_table_mut() else {
        bail!("`mcp_servers` in the config isn't a table; not touching it");
    };
    let mut entry = Table::new();
    entry.insert("command", value(command));
    let mut args = Array::new();
    args.push("mcp");
    if tinker {
        args.push("--allow-tinker");
    }
    if actions {
        args.push("--allow-actions");
    }
    if manage {
        args.push("--allow-manage");
    }
    entry.insert("args", value(args));
    servers.insert(SERVER_NAME, Item::Table(entry));
    if servers.get(LEGACY_SERVER_NAME).is_some_and(is_ours_toml) {
        servers.remove(LEGACY_SERVER_NAME);
    }
    Ok(doc.to_string())
}

fn toml_uninstall(existing: &str) -> Result<Option<String>> {
    let mut doc: toml_edit::DocumentMut =
        existing.parse().context("the config isn't valid TOML")?;
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(|s| s.as_table_mut())
        .map(|t| {
            let legacy = t
                .get(LEGACY_SERVER_NAME)
                .is_some_and(is_ours_toml)
                .then(|| t.remove(LEGACY_SERVER_NAME))
                .is_some();
            t.remove(SERVER_NAME).is_some() | legacy
        })
        .unwrap_or(false);
    Ok(removed.then(|| doc.to_string()))
}

fn toml_state(existing: &str) -> Result<State> {
    let doc: toml_edit::DocumentMut = existing.parse().context("the config isn't valid TOML")?;
    Ok(
        match doc.get("mcp_servers").and_then(|s| s.get(SERVER_NAME)) {
            Some(e) => State::Installed {
                command: e
                    .get("command")
                    .and_then(|c| c.as_str())
                    .unwrap_or("?")
                    .to_string(),
            },
            None => State::Absent,
        },
    )
}

/// Write via a temp file in the same directory, keeping the original's
/// permissions (`~/.claude.json` is 0600).
fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("paddock-tmp");
    // Stale temp from a crashed run is ours to replace; create_new then refuses symlinks/pre-planted files.
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        if let Ok(meta) = std::fs::metadata(path) {
            let _ = f.set_permissions(meta.permissions());
        }
        f.write_all(content.as_bytes())
            .with_context(|| format!("writing {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

fn read_existing(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn user_home(home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_core::paths::home(home)?)
}

/// The interactive confirmation for `--with-tinker`. Refuses when there is no terminal.
fn confirm_tinker() -> Result<bool> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("--with-tinker needs an interactive terminal to confirm");
    }
    eprintln!(
        "This lets AI assistants run PHP code inside your local sites (read-only mode is best-effort,\n\
         NOT a sandbox: the code can still read files and use the network). Type `yes` to allow it:"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

fn confirm_boxes() -> Result<bool> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("--with-boxes lets an assistant start containers on this machine; run it in a terminal to confirm");
    }
    eprintln!(
        "The assistant will be able to make isolated boxes (containers) and run commands in them:"
    );
    eprintln!(
        "empty ones, and copies of sites you open with `paddock box allow <site>`. Nothing else."
    );
    eprint!("Allow that? [y/N] ");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes"))
}

/// The interactive confirmation for `--with-manage`.
fn confirm_manage() -> Result<bool> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("--with-manage needs an interactive terminal to confirm");
    }
    eprintln!(
        "This lets AI assistants manage Paddock on this machine: link and unlink sites, change PHP and\n\
         runtimes, create, delete and DROP databases and services, install and remove software.\n\
         Destructive tools need the target's name, which an assistant can supply itself. Type `yes` to allow it:"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

/// The interactive confirmation for `--with-actions`. Refuses when there is no terminal.
fn confirm_actions() -> Result<bool> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("--with-actions needs an interactive terminal to confirm");
    }
    eprintln!(
        "This lets AI assistants change local state: send test webhooks to your sites, add mocks, set\n\
         feature flags, run load tests and audits, create snapshots and triage exceptions. Type `yes` to allow it:"
    );
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim() == "yes")
}

pub fn install(
    home: Option<&str>,
    client: ClientArg,
    command: Option<String>,
    with_tinker: bool,
    with_actions: bool,
    with_manage: bool,
    with_boxes: bool,
) -> Result<()> {
    let h = user_home(home)?;
    if with_boxes && !confirm_boxes()? {
        bail!("not enabling boxes for MCP; run again without --with-boxes");
    }
    if with_manage && !confirm_manage()? {
        bail!("not enabling management for MCP; run again without --with-manage");
    }
    if with_actions && !confirm_actions()? {
        bail!("not enabling actions for MCP; run again without --with-actions");
    }
    if with_tinker && !confirm_tinker()? {
        bail!("not enabling Tinker for MCP; run again without --with-tinker");
    }
    let command = match command {
        Some(c) => c,
        // GUI clients don't inherit the shell's PATH, so name the binary outright.
        None => std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "paddock".into()),
    };
    let mut failed = 0;
    for c in client.clients() {
        let (path, fmt) = c.config(&h);
        let result = (|| -> Result<()> {
            let existing = read_existing(&path)?;
            let out = match &fmt {
                Format::Json { key } => json_install(
                    existing.as_deref(),
                    key,
                    if with_boxes {
                        c.boxes_entry(&command)
                    } else {
                        c.entry_flags(&command, with_tinker, with_actions, with_manage)
                    },
                )?,
                Format::Toml if with_boxes => toml_boxes(existing.as_deref(), &command)?,
                Format::Toml => toml_install_flags(
                    existing.as_deref(),
                    &command,
                    with_tinker,
                    with_actions,
                    with_manage,
                )?,
            };
            write_atomic(&path, &out)
        })();
        match result {
            Ok(()) => println!("{:<12} installed  {}", c.label(), path.display()),
            Err(e) => {
                failed += 1;
                println!("{:<12} FAILED     {}: {e:#}", c.label(), path.display());
            }
        }
    }
    let flag = if with_boxes {
        println!("The `{SERVER_NAME}` entry now serves the box tools only.");
        " --allow-boxes"
    } else {
        ""
    };
    println!(
        "Restart the client to pick up the `{SERVER_NAME}` server (it runs `{command} mcp{flag}`)."
    );
    if failed > 0 {
        bail!("{failed} client(s) could not be configured");
    }
    Ok(())
}

pub fn uninstall(home: Option<&str>, client: ClientArg) -> Result<()> {
    let h = user_home(home)?;
    let mut failed = 0;
    for c in client.clients() {
        let (path, fmt) = c.config(&h);
        let result = (|| -> Result<bool> {
            let Some(existing) = read_existing(&path)? else {
                return Ok(false);
            };
            let out = match &fmt {
                Format::Json { key } => json_uninstall(&existing, key)?,
                Format::Toml => toml_uninstall(&existing)?,
            };
            match out {
                Some(text) => write_atomic(&path, &text).map(|_| true),
                None => Ok(false),
            }
        })();
        match result {
            Ok(true) => println!("{:<12} removed    {}", c.label(), path.display()),
            Ok(false) => println!("{:<12} not installed", c.label()),
            Err(e) => {
                failed += 1;
                println!("{:<12} FAILED     {}: {e:#}", c.label(), path.display());
            }
        }
    }
    if failed > 0 {
        bail!("{failed} client(s) could not be updated");
    }
    Ok(())
}

pub fn status(home: Option<&str>, client: ClientArg, json: bool) -> Result<()> {
    let h = user_home(home)?;
    let mut rows = Vec::new();
    for c in client.clients() {
        let (path, fmt) = c.config(&h);
        let state = (|| -> Result<State> {
            let Some(text) = read_existing(&path)? else {
                return Ok(State::Absent);
            };
            match &fmt {
                Format::Json { key } => json_state(&text, key),
                Format::Toml => toml_state(&text),
            }
        })();
        rows.push((c, path, state));
    }
    if json {
        let arr: Vec<Value> = rows
            .iter()
            .map(|(c, p, s)| match s {
                Ok(State::Installed { command }) => json!({ "client": c.label(), "config": p, "installed": true, "command": command }),
                Ok(State::Absent) => json!({ "client": c.label(), "config": p, "installed": false }),
                Err(e) => json!({ "client": c.label(), "config": p, "installed": false, "error": format!("{e:#}") }),
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&arr)?);
        return Ok(());
    }
    for (c, p, s) in rows {
        match s {
            Ok(State::Installed { command }) => println!(
                "{:<12} installed      {} ({command})",
                c.label(),
                p.display()
            ),
            Ok(State::Absent) => println!("{:<12} not installed  {}", c.label(), p.display()),
            Err(e) => println!("{:<12} unreadable     {}: {e:#}", c.label(), p.display()),
        }
    }
    Ok(())
}

// ====================================================================== tests

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> Value {
        run_with(line, &McpOpts::default())
    }

    fn run_with(line: &str, opts: &McpOpts) -> Value {
        let call = |name: &str, args: &Value| -> Result<String> {
            match name {
                "list_php" => Ok("php!".into()),
                "read_logs" => bail!("no log for {}", args["site"]),
                _ => Ok("ok".into()),
            }
        };
        serde_json::from_str(&handle_line(line, opts, &call).expect("a reply")).unwrap()
    }

    #[test]
    fn initialize_negotiates_version() {
        let r = run(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        );
        assert_eq!(r["id"], 1);
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "paddock");
        let r = run(
            r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
        );
        assert_eq!(r["id"], "a");
        assert_eq!(r["result"]["protocolVersion"], LATEST_PROTOCOL);
    }

    #[test]
    fn notifications_get_no_reply() {
        let call = |_: &str, _: &Value| -> Result<String> { Ok(String::new()) };
        assert!(handle_line(
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            &McpOpts::default(),
            &call
        )
        .is_none());
    }

    #[test]
    fn lists_tools_with_schemas() {
        let r = run(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
        let tools = r["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        for want in [
            "list_sites",
            "read_logs",
            "read_dumps",
            "list_mail",
            "read_mail",
            "list_php",
        ] {
            assert!(names.contains(&want), "missing {want}");
        }
        assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    }

    #[test]
    fn tool_call_success_and_failure() {
        let r = run(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"list_php","arguments":{}}}"#,
        );
        assert_eq!(r["result"]["content"][0]["text"], "php!");
        assert_eq!(r["result"]["isError"], false);
        // A tool failure is a result, not a JSON-RPC error.
        let r = run(
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"read_logs","arguments":{"site":"x"}}}"#,
        );
        assert_eq!(r["result"]["isError"], true);
        assert!(r.get("error").is_none());
    }

    fn on() -> McpOpts {
        McpOpts {
            allow_tinker: true,
            ..Default::default()
        }
    }

    fn listed(opts: &McpOpts) -> Vec<String> {
        let r = run_with(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#, opts);
        r["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn tinker_tools_are_absent_without_the_flag() {
        let names = listed(&McpOpts::default());
        assert!(names.contains(&"list_sites".to_string()));
        assert!(!names.iter().any(|n| n.starts_with("tinker_")));
        let r = run(
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"tinker_run","arguments":{"code":"1"}}}"#,
        );
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn tinker_tools_are_listed_with_the_flag_and_a_narrow_schema() {
        let names = listed(&on());
        for n in ["tinker_run", "tinker_complete", "tinker_history"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        let defs = tool_definitions(&on());
        let run = defs.iter().find(|t| t["name"] == "tinker_run").unwrap();
        let props = run["inputSchema"]["properties"].as_object().unwrap();
        assert!(props.contains_key("code") && props.contains_key("site"));
        assert!(!props.contains_key("allow_write") && !props.contains_key("conn"));
        let d = run["description"].as_str().unwrap();
        assert!(!d.to_lowercase().contains("safe") && d.contains("NOT a sandbox"));
        let with_conn = McpOpts {
            allow_tinker: true,
            tinker_conns: vec!["staging".into()],
            ..Default::default()
        };
        let defs = tool_definitions(&with_conn);
        let run = defs.iter().find(|t| t["name"] == "tinker_run").unwrap();
        assert_eq!(
            run["inputSchema"]["properties"]["conn"]["enum"],
            json!(["staging"])
        );
        assert!(run["inputSchema"]["properties"]
            .get("allow_write")
            .is_none());
    }

    #[test]
    fn tinker_run_is_always_read_only_local_and_marked_mcp() {
        let (a, stdin) = tinker_argv(
            "tinker_run",
            &json!({"code": "User::count()", "site": "blog"}),
            &on(),
        )
        .unwrap();
        assert_eq!(a[..3], ["tinker", "run", "blog"]);
        assert!(a.contains(&"--read-only".to_string()));
        assert!(!a.contains(&"--conn".to_string()));
        let s = a.iter().position(|x| x == "--source").unwrap();
        assert_eq!(a[s + 1], "mcp");
        assert_eq!(stdin.as_deref(), Some("User::count()"));
        assert!(!a.iter().any(|x| x.contains("User::count")));
        let (a, _) = tinker_argv(
            "tinker_run",
            &json!({"code": "x", "timeout_ms": 999999}),
            &on(),
        )
        .unwrap();
        let t = a.iter().position(|x| x == "--timeout").unwrap();
        assert_eq!(a[t + 1], "10000");
    }

    #[test]
    fn model_cannot_widen_tinker() {
        let j = |v: Value| tinker_argv("tinker_run", &v, &on());
        assert!(j(json!({"code": "1", "allow_write": true})).is_err());
        assert!(j(json!({"code": "1", "read_only": false})).is_err());
        assert!(j(json!({"code": "1", "conn": "x"})).is_err());
        assert!(j(json!({"code": "1", "site": "--conn"})).is_err());
        let allow = McpOpts {
            allow_tinker: true,
            tinker_conns: vec!["staging".into()],
            ..Default::default()
        };
        assert!(tinker_argv("tinker_run", &json!({"code": "1", "conn": "prod"}), &allow).is_err());
        let (a, _) = tinker_argv(
            "tinker_run",
            &json!({"code": "1", "conn": "staging"}),
            &allow,
        )
        .unwrap();
        assert!(a.contains(&"--read-only".to_string()));
        let c = a.iter().position(|x| x == "--conn").unwrap();
        assert_eq!(a[c + 1], "staging");
    }

    #[test]
    fn mcp_only_offers_languages_that_can_stay_read_only() {
        let j = |l: &str| tinker_argv("tinker_run", &json!({"code": "1", "language": l}), &on());
        for l in [
            "bash",
            "javascript",
            "python",
            "ruby",
            "go",
            "auto",
            "--write",
        ] {
            assert!(j(l).is_err(), "{l}");
        }
        let (a, _) = j("sql").unwrap();
        assert!(a.contains(&"--read-only".to_string()) && !a.contains(&"--write".to_string()));
    }

    #[test]
    fn tinker_input_is_bounded_and_validated() {
        assert!(tinker_argv("tinker_run", &json!({}), &on()).is_err());
        let big = "a".repeat(TINKER_MAX_CODE + 1);
        assert!(tinker_argv("tinker_run", &json!({"code": big}), &on()).is_err());
        assert!(tinker_argv("tinker_complete", &json!({"code": "x"}), &on()).is_err());
        let (a, s) = tinker_argv(
            "tinker_complete",
            &json!({"code": "User::", "cursor": 6}),
            &on(),
        )
        .unwrap();
        assert_eq!(
            a,
            ["tinker", "complete", "--lang", "php", "--cursor", "6", "--json"]
        );
        assert_eq!(s.as_deref(), Some("User::"));
        let (a, s) = tinker_argv(
            "tinker_history",
            &json!({"site": "blog", "limit": 5000}),
            &on(),
        )
        .unwrap();
        assert_eq!(a, ["tinker", "history", "blog", "--limit", "200", "--json"]);
        assert!(s.is_none());
    }

    #[test]
    fn install_entry_only_has_the_tinker_flag_when_asked() {
        assert_eq!(Client::Cursor.entry("/bin/paddock")["args"], json!(["mcp"]));
        assert_eq!(
            Client::Cursor.entry_with("/bin/paddock", true)["args"],
            json!(["mcp", "--allow-tinker"])
        );
        assert!(is_ours_json(&Client::Cursor.entry_with("p", true)));
        assert!(!is_ours_json(
            &json!({"command":"p","args":["mcp","--evil"]})
        ));
        assert!(toml_install_with(None, "p", true)
            .unwrap()
            .contains("--allow-tinker"));
        assert!(!toml_install(None, "p").unwrap().contains("--allow-tinker"));
    }

    #[test]
    fn install_entry_carries_the_actions_flag_only_when_asked() {
        let e = Client::Cursor.entry_flags("p", true, true, false);
        assert_eq!(
            e["args"],
            json!(["mcp", "--allow-tinker", "--allow-actions"])
        );
        assert!(is_ours_json(&e));
        assert_eq!(
            Client::Cursor.entry_flags("p", false, false, false)["args"],
            json!(["mcp"])
        );
        assert!(toml_install_flags(None, "p", false, true, false)
            .unwrap()
            .contains("--allow-actions"));
        assert!(!toml_install_flags(None, "p", false, false, false)
            .unwrap()
            .contains("--allow-actions"));
    }

    #[test]
    fn protocol_errors() {
        let r = run(r#"{"jsonrpc":"2.0","id":5,"method":"nope"}"#);
        assert_eq!(r["error"]["code"], -32601);
        let r = run(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"bogus"}}"#);
        assert_eq!(r["error"]["code"], -32602);
        let r = run("not json");
        assert_eq!(r["error"]["code"], -32700);
        assert_eq!(r["id"], Value::Null);
        assert_eq!(
            run(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#)["result"],
            json!({})
        );
    }

    #[test]
    fn path_like_names_are_refused() {
        assert!(safe_component("../etc/passwd").is_err());
        assert!(safe_component("a/b").is_err());
        assert!(safe_component("").is_err());
        assert!(safe_component("1700000000000-abc").is_ok());
    }

    #[test]
    fn dumps_body_parsing_skips_headers_and_noise() {
        let raw = b"HTTP/1.0 200 OK\r\ncontent-type: application/x-ndjson\r\n\r\n{\"id\":1}\n{\"id\":2}\nnot json\n{\"id\":3";
        let d = parse_ndjson_body(raw);
        assert_eq!(d.len(), 2);
        assert_eq!(d[1]["id"], 2);
        assert!(parse_ndjson_body(b"").is_empty());
    }

    #[test]
    fn json_install_keeps_other_servers_and_is_idempotent() {
        let existing = r#"{"theme":"dark","mcpServers":{"other":{"command":"x"}}}"#;
        let entry = Client::Cursor.entry("/bin/paddock");
        let once = json_install(Some(existing), "mcpServers", entry.clone()).unwrap();
        let twice = json_install(Some(&once), "mcpServers", entry).unwrap();
        assert_eq!(once, twice);
        let v: Value = serde_json::from_str(&once).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["paddock"]["args"], json!(["mcp"]));
        assert_eq!(
            json_state(&once, "mcpServers").unwrap(),
            State::Installed {
                command: "/bin/paddock".into()
            }
        );
    }

    #[test]
    fn json_install_creates_from_nothing_and_uses_client_shape() {
        let out = json_install(None, "servers", Client::Vscode.entry("paddock")).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["servers"]["paddock"]["type"], "stdio");
        let out =
            json_install(Some("  "), "mcpServers", Client::Windsurf.entry("paddock")).unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["mcpServers"]["paddock"].get("type").is_none());
    }

    #[test]
    fn json_install_refuses_what_it_cannot_round_trip() {
        assert!(json_install(Some("{ // comment\n}"), "servers", json!({})).is_err());
        assert!(json_install(Some("[1]"), "servers", json!({})).is_err());
        assert!(json_install(Some(r#"{"servers": 3}"#), "servers", json!({})).is_err());
    }

    #[test]
    fn json_uninstall_removes_only_ours() {
        let existing = r#"{"mcpServers":{"paddock":{"command":"d"},"other":{"command":"x"}}}"#;
        let out = json_uninstall(existing, "mcpServers").unwrap().unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["mcpServers"].get("paddock").is_none());
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert!(json_uninstall(&out, "mcpServers").unwrap().is_none());
        assert_eq!(json_state(&out, "mcpServers").unwrap(), State::Absent);
    }

    #[test]
    fn install_replaces_a_legacy_dpl_entry_and_uninstall_removes_both() {
        let existing = r#"{"mcpServers":{"dpl":{"command":"/old/dpl","args":["mcp"]},"other":{"command":"x"}}}"#;
        let out = json_install(
            Some(existing),
            "mcpServers",
            json!({"command":"/new/paddock","args":["mcp"]}),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["mcpServers"].get("dpl").is_none());
        assert_eq!(v["mcpServers"]["paddock"]["command"], "/new/paddock");
        assert_eq!(v["mcpServers"]["other"]["command"], "x");

        // Uninstall with only the legacy entry present.
        let out = json_uninstall(existing, "mcpServers").unwrap().unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert!(v["mcpServers"].get("dpl").is_none());
        assert_eq!(v["mcpServers"]["other"]["command"], "x");

        // A different tool's server that happens to be called `dpl` is not ours.
        let foreign = r#"{"mcpServers":{"dpl":{"command":"x","args":["serve"]}}}"#;
        assert!(json_uninstall(foreign, "mcpServers").unwrap().is_none());
        let out = json_install(
            Some(foreign),
            "mcpServers",
            json!({"command":"p","args":["mcp"]}),
        )
        .unwrap();
        assert!(serde_json::from_str::<Value>(&out).unwrap()["mcpServers"]
            .get("dpl")
            .is_some());
    }

    #[test]
    fn toml_legacy_entry_is_replaced_and_removed() {
        let existing = "[mcp_servers.dpl]\ncommand = \"/old/dpl\"\nargs = [\"mcp\"]\n";
        let out = toml_install(Some(existing), "/bin/paddock").unwrap();
        assert!(!out.contains("mcp_servers.dpl"), "{out}");
        assert!(out.contains("[mcp_servers.paddock]"));
        let gone = toml_uninstall(existing).unwrap().unwrap();
        assert!(!gone.contains("dpl"), "{gone}");
    }

    #[test]
    fn toml_install_preserves_comments_and_other_tables() {
        let existing =
            "# my codex config\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"npx\"\n";
        let out = toml_install(Some(existing), "/bin/paddock").unwrap();
        assert!(out.contains("# my codex config"));
        assert!(out.contains("[mcp_servers.other]"));
        assert!(out.contains("[mcp_servers.paddock]"));
        assert!(out.contains("command = \"/bin/paddock\""));
        assert!(out.contains("args = [\"mcp\"]"));
        assert_eq!(
            toml_install(Some(&out), "/bin/paddock").unwrap(),
            out,
            "idempotent"
        );
        assert_eq!(
            toml_state(&out).unwrap(),
            State::Installed {
                command: "/bin/paddock".into()
            }
        );

        let back = toml_uninstall(&out).unwrap().unwrap();
        assert!(!back.contains("paddock]"));
        assert!(back.contains("[mcp_servers.other]") && back.contains("# my codex config"));
        assert!(toml_uninstall(&back).unwrap().is_none());
    }

    #[test]
    fn toml_install_from_empty_has_no_stray_header() {
        let out = toml_install(None, "paddock").unwrap();
        assert!(out.contains("[mcp_servers.paddock]"));
        assert!(!out.contains("[mcp_servers]\n"));
    }

    #[test]
    fn install_status_uninstall_round_trip_on_disk() {
        let home = std::env::temp_dir().join(format!("paddock-mcp-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let h = home.to_string_lossy().into_owned();
        // A pre-existing 0600-style config with unrelated content must survive.
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".claude.json"), r#"{"projects":{"a":1}}"#).unwrap();

        install(
            Some(&h),
            ClientArg::All,
            Some("/x/paddock".into()),
            false,
            false,
            false,
            false,
        )
        .unwrap();
        // `--with-boxes` writes the boxes-only server, and we still know it as ours.
        let text = toml_boxes(None, "/x/paddock").unwrap();
        assert!(
            text.contains(r#"args = ["mcp", "--allow-boxes"]"#),
            "{text}"
        );
        let entry = Client::ClaudeCode.boxes_entry("/x/paddock");
        assert_eq!(entry["args"], json!(["mcp", "--allow-boxes"]));
        assert!(is_ours_json(&entry));
        for c in ClientArg::All.clients() {
            let (path, fmt) = c.config(&home);
            let text = std::fs::read_to_string(&path).unwrap();
            let state = match fmt {
                Format::Json { key } => json_state(&text, key).unwrap(),
                Format::Toml => toml_state(&text).unwrap(),
            };
            assert_eq!(
                state,
                State::Installed {
                    command: "/x/paddock".into()
                },
                "{}",
                c.label()
            );
        }
        let claude: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(claude["projects"]["a"], 1);

        uninstall(Some(&h), ClientArg::All).unwrap();
        let claude: Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert!(claude["mcpServers"].get("paddock").is_none());
        let _ = std::fs::remove_dir_all(&home);
    }
}
