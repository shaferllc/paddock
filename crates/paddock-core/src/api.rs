//! The management API (`/api/v1`): one table of allow-listed operations.
//!
//! The daemon routes from it, the OpenAPI document is generated from it and
//! `paddock mcp` builds its management tools from it, so the three cannot drift.
//! [`plan`] turns a validated call into an [`Action`]: either one IPC request,
//! one `paddock` CLI argv (never a shell) or a few daemon-local reads. Nothing
//! outside this table can be executed.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use subtle::ConstantTimeEq;

use crate::ipc::Request;

pub const PREFIX: &str = "/api/v1";

// ------------------------------------------------------------------ token

/// The API bearer token's file. Persistent (unlike the Tinker token), mode 0600.
pub fn token_path(home: Option<&str>) -> Result<PathBuf> {
    Ok(crate::paths::paddock_dir(home)?.join("api-token"))
}

/// The current token, if the file holds one. A group/world readable file is tightened.
pub fn read_token(home: Option<&str>) -> Option<String> {
    let p = token_path(home).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::symlink_metadata(&p).ok()?;
        if !m.is_file() {
            return None;
        }
        if m.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).ok()?;
        }
    }
    let t = std::fs::read_to_string(p).ok()?.trim().to_string();
    (t.len() >= 32).then_some(t)
}

/// Write a fresh random token (atomically, 0600). The old one stops working at once.
pub fn rotate_token(home: Option<&str>) -> Result<String> {
    let mut raw = [0u8; 32];
    getrandom::getrandom(&mut raw).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let path = token_path(home)?;
    let dir = path.parent().context("no parent directory")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".api-token.{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    std::io::Write::write_all(&mut o.open(&tmp)?, token.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(token)
}

/// The token, creating one on first use.
pub fn ensure_token(home: Option<&str>) -> Result<String> {
    read_token(home).map_or_else(|| rotate_token(home), Ok)
}

/// Constant-time comparison (length is not secret: it is always 64).
pub fn token_matches(given: &str, want: &str) -> bool {
    !want.is_empty() && bool::from(given.as_bytes().ct_eq(want.as_bytes()))
}

// ------------------------------------------------------------ the table

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// A site/service/database/extension name: `[A-Za-z0-9_.-]`, no leading `-`/`.`.
    Name,
    /// A version: digits and dots, optionally a `-suffix`.
    Version,
    /// An absolute path.
    Path,
    /// Free text on one line (labels, search).
    Text,
    Bool,
    Int,
    Enum(&'static [&'static str]),
    /// A list of names.
    Names,
    /// A JSON object.
    Object,
    /// A repo approval token (from a dry run). Never offered over MCP.
    Approval,
}

#[derive(Debug)]
pub struct Param {
    pub name: &'static str,
    pub kind: Kind,
    pub required: bool,
}

#[derive(Debug)]
pub struct Op {
    pub id: &'static str,
    pub method: &'static str,
    /// Below [`PREFIX`]; `{x}` segments are path parameters.
    pub path: &'static str,
    pub summary: &'static str,
    pub params: &'static [Param],
    /// Destructive: the body's `confirm` must equal this template filled with the params.
    pub confirm: Option<&'static str>,
    /// Runs as a job: the reply is `202 {job}`.
    pub job: bool,
    /// `?reveal=true` returns it without secret masking (audited).
    pub reveal: bool,
    /// Offered as an MCP tool (false where `paddock mcp` already has one, or it is meta).
    pub mcp: bool,
}

impl Op {
    pub fn is_write(&self) -> bool {
        self.method != "GET"
    }
}

const fn req(name: &'static str, kind: Kind) -> Param {
    Param {
        name,
        kind,
        required: true,
    }
}
const fn opt(name: &'static str, kind: Kind) -> Param {
    Param {
        name,
        kind,
        required: false,
    }
}

const fn op(
    id: &'static str,
    method: &'static str,
    path: &'static str,
    summary: &'static str,
    params: &'static [Param],
) -> Op {
    Op {
        id,
        method,
        path,
        summary,
        params,
        confirm: None,
        job: false,
        reveal: false,
        mcp: true,
    }
}
const fn confirm(mut o: Op, c: &'static str) -> Op {
    o.confirm = Some(c);
    o
}
const fn job(mut o: Op) -> Op {
    o.job = true;
    o
}
const fn reveal(mut o: Op) -> Op {
    o.reveal = true;
    o
}
const fn no_mcp(mut o: Op) -> Op {
    o.mcp = false;
    o
}

use Kind::{Approval, Bool, Enum, Int, Name, Names, Object, Path, Text, Version};

const SITE: Param = req("site", Name);
const RUNTIMES: &[&str] = &[
    "fpm",
    "octane-swoole",
    "octane-roadrunner",
    "octane-frankenphp",
];
const ENGINES: &[&str] = &["postgres", "mysql", "mariadb"];
const APPROVE: Param = opt("approve", Approval);
const REPO_VERBS: &[&str] = &["setup", "start", "stop", "update", "reset", "action"];

pub const OPS: &[Op] = &[
    no_mcp(op("index", "GET", "/", "List the operations.", &[])),
    no_mcp(op(
        "openapi",
        "GET",
        "/openapi.json",
        "This API as OpenAPI 3.1.",
        &[],
    )),
    op(
        "status",
        "GET",
        "/status",
        "Daemon version, uptime and site count.",
        &[],
    ),
    // sites
    no_mcp(op(
        "sites_list",
        "GET",
        "/sites",
        "Every site with PHP, runtime, HTTPS, project, group and links.",
        &[],
    )),
    op("site_get", "GET", "/sites/{site}", "One site.", &[SITE]),
    op(
        "site_link",
        "POST",
        "/sites",
        "Link a project directory as a site.",
        &[req("path", Path), opt("name", Name)],
    ),
    confirm(
        op(
            "site_unlink",
            "DELETE",
            "/sites/{site}",
            "Unlink a site (files stay).",
            &[SITE],
        ),
        "{site}",
    ),
    op(
        "parked_add",
        "POST",
        "/parked",
        "Park a directory: each subdirectory becomes a site.",
        &[req("path", Path)],
    ),
    confirm(
        op(
            "parked_remove",
            "DELETE",
            "/parked",
            "Unpark a directory.",
            &[req("path", Path)],
        ),
        "{path}",
    ),
    op(
        "site_set_php",
        "POST",
        "/sites/{site}/php",
        "Pin a site's PHP version.",
        &[SITE, req("version", Version)],
    ),
    // These start the project's code with no approval gate, so MCP does not get
    // them; `repo_start` is its way in.
    no_mcp(op(
        "site_set_runtime",
        "POST",
        "/sites/{site}/runtime",
        "Serve a linked site with php-fpm or an Octane server.",
        &[SITE, req("runtime", Enum(RUNTIMES))],
    )),
    op(
        "site_set_https",
        "POST",
        "/sites/{site}/https",
        "Turn HTTPS on or off.",
        &[SITE, req("secure", Bool)],
    ),
    no_mcp(reveal(op(
        "site_logs",
        "GET",
        "/sites/{site}/logs",
        "Tail of a site's log.",
        &[SITE, opt("lines", Int)],
    ))),
    no_mcp(op(
        "site_dev_start",
        "POST",
        "/sites/{site}/dev/start",
        "Supervise a package.json script as the site's dev server.",
        &[SITE, req("script", Name)],
    )),
    op(
        "site_dev_stop",
        "POST",
        "/sites/{site}/dev/stop",
        "Stop the site's dev server.",
        &[SITE],
    ),
    no_mcp(op(
        "site_dev_restart",
        "POST",
        "/sites/{site}/dev/restart",
        "Restart the site's dev server.",
        &[SITE],
    )),
    no_mcp(op(
        "site_queue",
        "POST",
        "/sites/{site}/queue",
        "Start, stop or restart the queue worker.",
        &[SITE, req("action", Enum(&["on", "off", "restart"]))],
    )),
    no_mcp(op(
        "site_schedule",
        "POST",
        "/sites/{site}/schedule",
        "Turn the scheduler on or off, or run it now.",
        &[SITE, req("action", Enum(&["on", "off", "run-now"]))],
    )),
    no_mcp(op(
        "site_reverb",
        "POST",
        "/sites/{site}/reverb",
        "Turn Laravel Reverb on or off.",
        &[SITE, req("on", Bool)],
    )),
    // repo actions: anything that runs repository code passes the CLI's approval gate
    op(
        "repo_actions",
        "GET",
        "/sites/{site}/repo/actions",
        "The [actions] a site's paddock.toml defines.",
        &[SITE],
    ),
    op(
        "repo_plan",
        "GET",
        "/sites/{site}/repo/plan",
        "Dry run of a repo command: steps, the repository's commands and, if unapproved, the approval token.",
        &[SITE, req("action", Enum(REPO_VERBS)), opt("name", Name)],
    ),
    job(op(
        "repo_setup",
        "POST",
        "/sites/{site}/repo/setup",
        "Set a checkout up (runtimes, services, .env, dependencies, database). Runs only approved code.",
        &[SITE, APPROVE],
    )),
    job(op(
        "repo_start",
        "POST",
        "/sites/{site}/repo/start",
        "Start a site's services, dev server and queue worker. Runs only approved code.",
        &[SITE, APPROVE],
    )),
    job(op(
        "repo_stop",
        "POST",
        "/sites/{site}/repo/stop",
        "Stop a site's dev server and queue worker (with services, its databases too).",
        &[SITE, opt("services", Bool)],
    )),
    job(op(
        "repo_update",
        "POST",
        "/sites/{site}/repo/update",
        "Fast-forward pull, install, migrate, restart. Runs only approved code.",
        &[SITE, APPROVE],
    )),
    confirm(
        job(op(
            "repo_reset",
            "POST",
            "/sites/{site}/repo/reset",
            "Snapshot, then wipe and reseed the site's database. Runs only approved code.",
            &[SITE, APPROVE],
        )),
        "{site}",
    ),
    job(op(
        "repo_action",
        "POST",
        "/sites/{site}/repo/actions/{name}",
        "Run one of the site's [actions]. Runs only approved code.",
        &[SITE, req("name", Name), APPROVE],
    )),
    // A clone in a parked folder is served at once, so MCP does not get it.
    no_mcp(job(op(
        "repo_clone",
        "POST",
        "/repo/clone",
        "Clone an https or ssh URL into a parked folder; setup then waits for approval.",
        &[req("url", Text), opt("name", Name), opt("dir", Path)],
    ))),
    op(
        "project_plan",
        "GET",
        "/projects/{name}/plan",
        "Dry run of starting or stopping every site in a project.",
        &[req("name", Text), req("action", Enum(&["start", "stop"]))],
    ),
    job(op(
        "project_start",
        "POST",
        "/projects/{name}/start",
        "Start every site in a project. Runs only approved code.",
        &[req("name", Text), APPROVE],
    )),
    job(op(
        "project_stop",
        "POST",
        "/projects/{name}/stop",
        "Stop every site in a project.",
        &[req("name", Text), opt("services", Bool)],
    )),
    // organisation
    op(
        "organization",
        "GET",
        "/organization",
        "Projects, groups and tags with their sites.",
        &[],
    ),
    op(
        "site_set_project",
        "POST",
        "/sites/{site}/project",
        "Put a site in a project (omit name to remove it).",
        &[SITE, opt("name", Text)],
    ),
    op(
        "site_set_group",
        "POST",
        "/sites/{site}/group",
        "File a site under a group (omit name to remove it).",
        &[SITE, opt("name", Text)],
    ),
    op(
        "site_set_tags",
        "POST",
        "/sites/{site}/tags",
        "Replace a site's tags.",
        &[SITE, req("tags", Names)],
    ),
    op(
        "site_set_links",
        "PUT",
        "/sites/{site}/links",
        "Replace a site's links and notes.",
        &[SITE, req("links", Object)],
    ),
    op(
        "project_rename",
        "POST",
        "/projects/{name}/rename",
        "Rename a project.",
        &[req("name", Text), req("to", Text)],
    ),
    confirm(
        op(
            "project_delete",
            "DELETE",
            "/projects/{name}",
            "Dissolve a project (sites stay).",
            &[req("name", Text)],
        ),
        "{name}",
    ),
    op(
        "group_rename",
        "POST",
        "/groups/{name}/rename",
        "Rename a group.",
        &[req("name", Text), req("to", Text)],
    ),
    confirm(
        op(
            "group_delete",
            "DELETE",
            "/groups/{name}",
            "Dissolve a group (sites stay).",
            &[req("name", Text)],
        ),
        "{name}",
    ),
    // services and databases
    no_mcp(op(
        "services_list",
        "GET",
        "/services",
        "Database and cache services.",
        &[],
    )),
    op(
        "service_versions",
        "GET",
        "/services/versions",
        "Engine versions a new instance can use.",
        &[opt("engine", Name)],
    ),
    job(op(
        "service_create",
        "POST",
        "/services",
        "Create a service instance.",
        &[
            req("name", Name),
            req("engine", Name),
            opt("version", Version),
            opt("port", Int),
        ],
    )),
    no_mcp(op(
        "service_start",
        "POST",
        "/services/{name}/start",
        "Start a service.",
        &[req("name", Name)],
    )),
    no_mcp(op(
        "service_stop",
        "POST",
        "/services/{name}/stop",
        "Stop a service.",
        &[req("name", Name)],
    )),
    no_mcp(op(
        "service_restart",
        "POST",
        "/services/{name}/restart",
        "Restart a service.",
        &[req("name", Name)],
    )),
    confirm(
        op(
            "service_delete",
            "DELETE",
            "/services/{name}",
            "Delete an instance (its data is kept).",
            &[req("name", Name)],
        ),
        "{name}",
    ),
    confirm(
        op(
            "service_purge",
            "DELETE",
            "/services/{name}/data",
            "Delete an instance. Its data is moved to ~/.paddock/backups/purged.",
            &[req("name", Name)],
        ),
        "{name}",
    ),
    job(op(
        "service_backup",
        "POST",
        "/services/{name}/backups",
        "Back an instance up.",
        &[req("name", Name), opt("label", Name)],
    )),
    confirm(
        job(op(
            "service_restore",
            "POST",
            "/services/{name}/restore",
            "Restore an instance from a backup, overwriting it.",
            &[req("name", Name), opt("backup", Name)],
        )),
        "{name}",
    ),
    op(
        "databases_list",
        "GET",
        "/databases",
        "Databases of one engine.",
        &[req("engine", Enum(ENGINES)), opt("port", Int)],
    ),
    op(
        "database_create",
        "POST",
        "/databases",
        "Create a database.",
        &[
            req("engine", Enum(ENGINES)),
            req("name", Name),
            opt("port", Int),
        ],
    ),
    confirm(
        op(
            "database_drop",
            "DELETE",
            "/databases/{name}",
            "Drop a database (a SQL dump is saved to ~/.paddock/backups/auto first).",
            &[
                req("name", Name),
                req("engine", Enum(ENGINES)),
                opt("port", Int),
            ],
        ),
        "{name}",
    ),
    // PHP
    no_mcp(op(
        "php_list",
        "GET",
        "/php",
        "Installed PHP versions.",
        &[],
    )),
    op(
        "php_available",
        "GET",
        "/php/available",
        "PHP versions that can be installed.",
        &[],
    ),
    op(
        "php_set_default",
        "POST",
        "/php/default",
        "Set the default PHP version.",
        &[req("version", Version)],
    ),
    job(op(
        "php_install",
        "POST",
        "/php/{version}/install",
        "Install a PHP version (Homebrew).",
        &[req("version", Version)],
    )),
    job(op(
        "php_upgrade",
        "POST",
        "/php/{version}/upgrade",
        "Upgrade a PHP version (Homebrew).",
        &[req("version", Version)],
    )),
    confirm(
        job(op(
            "php_uninstall",
            "DELETE",
            "/php/{version}",
            "Uninstall a PHP version.",
            &[req("version", Version)],
        )),
        "{version}",
    ),
    op(
        "ext_list",
        "GET",
        "/php/extensions",
        "PHP extensions: loaded, installed, installable.",
        &[opt("php", Version), opt("site", Name)],
    ),
    job(op(
        "ext_install",
        "POST",
        "/php/extensions/{name}/install",
        "Install an allow-listed extension (Homebrew).",
        &[req("name", Name), opt("php", Version)],
    )),
    job(op(
        "ext_enable",
        "POST",
        "/php/extensions/{name}/enable",
        "Load an extension, globally or for one site.",
        &[req("name", Name), opt("php", Version), opt("site", Name)],
    )),
    job(op(
        "ext_disable",
        "POST",
        "/php/extensions/{name}/disable",
        "Stop loading an extension, globally or for one site.",
        &[req("name", Name), opt("php", Version), opt("site", Name)],
    )),
    // language runtimes
    op(
        "runtimes_list",
        "GET",
        "/runtimes",
        "Installed language runtimes.",
        &[],
    ),
    job(op(
        "runtime_install",
        "POST",
        "/runtimes/{lang}/install",
        "Download and install a runtime version.",
        &[req("lang", Name), opt("version", Version)],
    )),
    op(
        "runtime_default",
        "POST",
        "/runtimes/{lang}/default",
        "Set a language's default version.",
        &[req("lang", Name), req("version", Version)],
    ),
    confirm(
        job(op(
            "runtime_remove",
            "DELETE",
            "/runtimes/{lang}/{version}",
            "Delete an installed runtime version.",
            &[req("lang", Name), req("version", Version)],
        )),
        "{lang}/{version}",
    ),
    // mail
    no_mcp(reveal(op(
        "mail_list",
        "GET",
        "/mail",
        "Captured mail, newest first.",
        &[opt("q", Text), opt("mailbox", Text)],
    ))),
    no_mcp(reveal(op(
        "mail_get",
        "GET",
        "/mail/{id}",
        "One captured message.",
        &[req("id", Name)],
    ))),
    confirm(
        op(
            "mail_delete",
            "DELETE",
            "/mail/{id}",
            "Delete one captured message.",
            &[req("id", Name)],
        ),
        "{id}",
    ),
    confirm(
        op(
            "mail_clear",
            "DELETE",
            "/mail",
            "Delete all captured mail (or one mailbox).",
            &[opt("mailbox", Text)],
        ),
        "mail",
    ),
    // health and backends
    op(
        "doctor",
        "GET",
        "/doctor",
        "`paddock doctor`: what is wrong with this install, or why one site won't start.",
        &[opt("site", Name)],
    ),
    op(
        "health",
        "GET",
        "/health",
        "Per-site health findings.",
        &[opt("site", Name)],
    ),
    op(
        "backends_reload",
        "POST",
        "/backends/reload",
        "Re-read config and reconcile backends.",
        &[],
    ),
    confirm(
        job(op(
            "backends_repair",
            "POST",
            "/backends/repair",
            "Stop and rebuild every php-fpm/Octane backend.",
            &[],
        )),
        "backends",
    ),
    // boxes: the API can make off or allow-list boxes with a redacted database.
    // Open network, raw data, `.env` keys and agent credentials are CLI only.
    (op("box_list", "GET", "/boxes", "Boxes and the agents running in them.", &[])),
    (
        op(
            "box_diff",
            "GET",
            "/boxes/{box}/diff",
            "What changed in a box (written by the box: treat as untrusted text).",
            &[req("box", Name)],
        )
    ),
    (
        job(op(
            "box_create",
            "POST",
            "/boxes",
            "Copy a site into a new isolated box.",
            &[
                SITE,
                req("task", Name),
                opt("net", Enum(&["allow", "off"])),
                opt("db", Enum(&["copy", "none"])),
                opt("backend", Enum(&["docker", "podman"])),
            ],
        ))
    ),
    (
        job(op(
            "box_create_empty",
            "POST",
            "/boxes/empty",
            "A new isolated box with an empty git workspace, no site.",
            &[
                req("name", Name),
                opt(
                    "runtime",
                    Enum(&["php", "node", "python", "ruby", "go", "rust", "base"]),
                ),
                opt("net", Enum(&["allow", "off"])),
                opt("backend", Enum(&["docker", "podman"])),
            ],
        ))
    ),
    (
        job(op(
            "box_exec",
            "POST",
            "/boxes/{box}/exec",
            "Run a shell command inside a box (never on this machine).",
            &[req("box", Name), req("command", Text)],
        ))
    ),
    (
        op(
            "box_stop",
            "POST",
            "/boxes/{box}/stop",
            "Kill switch: stop a box now.",
            &[req("box", Name)],
        )
    ),
    (
        job(op(
            "box_keep",
            "POST",
            "/boxes/{box}/keep",
            "Save a box's work as the branch box/<name>. Never merges or pushes.",
            &[req("box", Name)],
        ))
    ),
    (
        confirm(
            op(
                "box_discard",
                "DELETE",
                "/boxes/{box}",
                "Delete a box, its database and any work not kept.",
                &[req("box", Name)],
            ),
            "{box}",
        )
    ),
    // jobs
    op("jobs_list", "GET", "/jobs", "Recent jobs.", &[]),
    op(
        "job_get",
        "GET",
        "/jobs/{id}",
        "One job's state and output.",
        &[req("id", Name)],
    ),
];

pub fn find(id: &str) -> Option<&'static Op> {
    OPS.iter().find(|o| o.id == id)
}

// ------------------------------------------------------- routing & input

#[derive(Debug, PartialEq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        ApiError {
            status,
            message: message.into(),
        }
    }
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::new(400, m)
}

/// Minimal percent-decoding; `+` stays `+` in paths.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The operation for `method path` (path includes [`PREFIX`]) and its path parameters.
/// Literal segments beat `{x}` ones. 404 unknown path, 405 wrong method.
pub fn route(method: &str, path: &str) -> Result<(&'static Op, Map<String, Value>), ApiError> {
    let rest = path
        .strip_prefix(PREFIX)
        .filter(|r| r.is_empty() || r.starts_with('/'))
        .ok_or_else(|| ApiError::new(404, "not found"))?;
    let segs: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    let mut path_known = false;
    let mut best: Option<(usize, &'static Op, Map<String, Value>)> = None;
    for o in OPS {
        let pat: Vec<&str> = o.path.split('/').filter(|s| !s.is_empty()).collect();
        if pat.len() != segs.len() {
            continue;
        }
        let mut args = Map::new();
        let mut literals = 0;
        let hit = pat.iter().zip(&segs).all(|(p, s)| {
            match p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                Some(k) => {
                    args.insert(k.into(), Value::from(percent_decode(s)));
                    true
                }
                None => {
                    literals += 1;
                    p == s
                }
            }
        });
        if !hit {
            continue;
        }
        path_known = true;
        if o.method == method && best.as_ref().is_none_or(|b| literals > b.0) {
            best = Some((literals, o, args));
        }
    }
    match best {
        Some((_, o, a)) => Ok((o, a)),
        None if path_known => Err(ApiError::new(405, "method not allowed")),
        None => Err(ApiError::new(404, "not found")),
    }
}

fn name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.starts_with(['-', '.'])
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '@'))
}

fn text_ok(s: &str) -> bool {
    !s.is_empty() && s.len() <= 200 && !s.starts_with('-') && !s.chars().any(char::is_control)
}

/// Check one value, coercing query-string text to the declared type.
fn coerce(p: &Param, v: Value) -> Result<Value, ApiError> {
    let wrong = || bad(format!("invalid `{}`", p.name));
    let s = v.as_str();
    Ok(match p.kind {
        Name => s.filter(|s| name_ok(s)).ok_or_else(wrong)?.into(),
        Version => s
            .filter(|s| name_ok(s) && s.starts_with(|c: char| c.is_ascii_digit()))
            .ok_or_else(wrong)?
            .into(),
        Text => s.filter(|s| text_ok(s)).ok_or_else(wrong)?.into(),
        Path => s
            .filter(|s| {
                s.len() <= 4096
                    && std::path::Path::new(s).is_absolute()
                    && !s.chars().any(char::is_control)
            })
            .ok_or_else(wrong)?
            .into(),
        Bool => match (v.as_bool(), s) {
            (Some(b), _) => b.into(),
            (None, Some("true")) => true.into(),
            (None, Some("false")) => false.into(),
            _ => return Err(wrong()),
        },
        Int => v
            .as_u64()
            .or_else(|| s.and_then(|s| s.parse().ok()))
            .ok_or_else(wrong)?
            .into(),
        Enum(allowed) => s
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| {
                bad(format!(
                    "`{}` must be one of {}",
                    p.name,
                    allowed.join(", ")
                ))
            })?
            .into(),
        Names => {
            let a = v.as_array().filter(|a| a.len() <= 50).ok_or_else(wrong)?;
            if !a.iter().all(|x| x.as_str().is_some_and(text_ok)) {
                return Err(wrong());
            }
            v
        }
        Approval => s
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(wrong)?
            .into(),
        Object => {
            if !v.is_object() {
                return Err(wrong());
            }
            v
        }
    })
}

/// A call ready to execute.
#[derive(Debug)]
pub struct Call {
    pub op: &'static Op,
    pub args: Map<String, Value>,
    pub reveal: bool,
}

/// Validate path, query and body parameters and the `confirm` field.
pub fn check(
    o: &'static Op,
    path_args: Map<String, Value>,
    query: &str,
    body: &[u8],
) -> Result<Call, ApiError> {
    let mut raw = Map::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        raw.insert(
            percent_decode(k),
            Value::from(percent_decode(&v.replace('+', " "))),
        );
    }
    if !body.is_empty() {
        if !o.is_write() {
            return Err(bad("GET takes no body"));
        }
        match serde_json::from_slice::<Value>(body) {
            Ok(Value::Object(m)) => raw.extend(m),
            _ => return Err(bad("body must be a JSON object")),
        }
    }
    let reveal = match raw.remove("reveal") {
        None => false,
        Some(v) if o.reveal => v == "true",
        Some(_) => return Err(bad("this operation has nothing to reveal")),
    };
    let given_confirm = raw.remove("confirm");
    // The path wins: a body cannot redirect an operation at another target.
    if let Some(k) = path_args.keys().find(|k| raw.contains_key(*k)) {
        return Err(bad(format!("`{k}` comes from the path")));
    }
    raw.extend(path_args);
    let mut args = Map::new();
    for p in o.params {
        match raw.remove(p.name).filter(|v| !v.is_null()) {
            Some(v) => {
                args.insert(p.name.into(), coerce(p, v)?);
            }
            None if p.required => return Err(bad(format!("`{}` is required", p.name))),
            None => {}
        }
    }
    if let Some(k) = raw.keys().next() {
        return Err(bad(format!("unknown parameter `{k}`")));
    }
    if let Some(template) = o.confirm {
        let want = fill(template, &args);
        if given_confirm.as_ref().and_then(Value::as_str) != Some(want.as_str()) {
            return Err(bad(format!(
                "destructive operation: set \"confirm\" to \"{want}\""
            )));
        }
    }
    Ok(Call {
        op: o,
        args,
        reveal,
    })
}

fn fill(template: &str, args: &Map<String, Value>) -> String {
    args.iter().fold(template.to_string(), |t, (k, v)| {
        t.replace(&format!("{{{k}}}"), v.as_str().unwrap_or(""))
    })
}

// ------------------------------------------------------------------ plan

#[derive(Debug)]
pub enum Action {
    /// One daemon request, exactly as the CLI would send it.
    Ipc(Request),
    /// This `paddock` binary with a fixed argv; `json` = its stdout is JSON.
    Cli {
        argv: Vec<String>,
        json: bool,
    },
    /// `paddock repo ... --json`, one JSON event per line. The daemon appends
    /// `--`, `positional` and then `site`'s folder (never a bare name, which
    /// the CLI would also read as a relative path).
    Repo {
        flags: Vec<String>,
        positional: Vec<String>,
        site: Option<String>,
        /// A clone: the requested destination, checked by [`clone_dir`].
        clone_into: Option<Option<String>>,
    },
    Index,
    OpenApi,
    SiteGet(String),
    Organization,
    MailList {
        q: String,
        mailbox: String,
    },
    MailGet(String),
    MailDelete(String),
    MailClear(String),
    Jobs,
    Job(String),
}

pub fn plan(c: &Call) -> Result<Action, ApiError> {
    let s = |k: &str| c.args.get(k).and_then(Value::as_str).map(str::to_string);
    let n = |k: &str| s(k).unwrap_or_default();
    let flag = |k: &str| c.args.get(k).and_then(Value::as_bool).unwrap_or(false);
    let port = match c.args.get("port").and_then(Value::as_u64) {
        Some(p) => Some(u16::try_from(p).map_err(|_| bad("invalid `port`"))?),
        None => None,
    };
    let ipc = |r: Request| Ok(Action::Ipc(r));
    // `--` ends option parsing, so a value can never become a flag.
    let cli = |flags: &[&str], json: bool, positional: Vec<String>| {
        let mut argv: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
        if json {
            argv.push("--json".into());
        }
        if !positional.is_empty() {
            argv.push("--".into());
            argv.extend(positional);
        }
        Ok(Action::Cli { argv, json })
    };
    let service = |action: &str, name: Option<String>| Request::Service {
        action: action.into(),
        name,
        engine: s("engine"),
        version: s("version"),
        port,
    };
    let service_op = |action: &str, arg: Option<String>| Request::ServiceOp {
        action: action.into(),
        name: n("name"),
        arg,
        file: None,
        db: None,
    };
    let db = |action: &str| Request::Db {
        action: action.into(),
        engine: n("engine"),
        name: s("name"),
        port,
        file: None,
    };
    let org = |kind: &str| (kind.to_string(), n("name"));
    // `--site x` / `--php 8.3` pairs; the values passed `check`, so never start with `-`.
    let with = |base: &[&str], keys: &[&str]| -> Vec<String> {
        let mut v: Vec<String> = base.iter().map(|f| f.to_string()).collect();
        for k in keys {
            if let Some(x) = s(k) {
                v.push(format!("--{k}={x}"));
            }
        }
        v
    };
    let ext = |verb: &str, extra: &[&str]| {
        let mut flags = with(&["php", "ext", verb], &["php", "site"]);
        flags.extend(extra.iter().map(|f| f.to_string()));
        let refs: Vec<&str> = flags.iter().map(String::as_str).collect();
        cli(&refs, false, vec![n("name")])
    };
    let repo = |verb: &str, extra: Vec<String>, positional: Vec<String>| {
        let mut flags = vec!["repo".to_string(), verb.into(), "--json".into()];
        flags.extend(extra);
        Ok(Action::Repo {
            flags,
            positional,
            site: s("site"),
            clone_into: None,
        })
    };
    // The flags a run takes; `--approve` only when the caller sent a token.
    let run_flags = |verb: &str| {
        let mut f: Vec<String> = s("approve")
            .map(|a| format!("--approve={a}"))
            .into_iter()
            .collect();
        match verb {
            "setup" => f.push("--no-open".into()),
            // `check` has already matched `confirm` against the site.
            "reset" => f.push("--yes".into()),
            "stop" if flag("services") => f.push("--services".into()),
            _ => {}
        }
        f
    };
    match c.op.id {
        "repo_actions" => repo("actions", vec![], vec![]),
        "repo_plan" => {
            let verb = n("action");
            let positional = match (verb.as_str(), s("name")) {
                ("action", Some(name)) => vec![name],
                ("action", None) => return Err(bad("`name` is required for an action")),
                _ => vec![],
            };
            repo(&verb, vec!["--dry-run".into()], positional)
        }
        "repo_setup" | "repo_start" | "repo_stop" | "repo_update" | "repo_reset" => {
            let verb = c.op.id.trim_start_matches("repo_");
            repo(verb, run_flags(verb), vec![])
        }
        "repo_action" => repo("action", run_flags("action"), vec![n("name")]),
        "repo_clone" => {
            let url = n("url");
            crate::repo::validate_url(&url).map_err(bad)?;
            let mut flags: Vec<String> = ["repo", "clone", "--json", "--no-open"]
                .map(String::from)
                .into();
            flags.extend(s("name").map(|n| format!("--name={n}")));
            Ok(Action::Repo {
                flags,
                positional: vec![url],
                site: None,
                clone_into: Some(s("dir")),
            })
        }
        "project_plan" => {
            let flags = vec!["--dry-run".into(), format!("--project={}", n("name"))];
            repo(&n("action"), flags, vec![])
        }
        "project_start" | "project_stop" => {
            let verb = c.op.id.trim_start_matches("project_");
            let mut flags = run_flags(verb);
            flags.push(format!("--project={}", n("name")));
            repo(verb, flags, vec![])
        }
        "index" => Ok(Action::Index),
        "openapi" => Ok(Action::OpenApi),
        "status" => ipc(Request::Status),
        "sites_list" => ipc(Request::ListSites),
        "site_get" => Ok(Action::SiteGet(n("site"))),
        "site_link" => ipc(Request::Link {
            name: s("name"),
            path: n("path"),
        }),
        "site_unlink" => ipc(Request::Unlink { name: n("site") }),
        "parked_add" => ipc(Request::Park { path: n("path") }),
        "parked_remove" => ipc(Request::Unpark { path: n("path") }),
        "site_set_php" => ipc(Request::UsePhp {
            version: n("version"),
            site: s("site"),
        }),
        "site_set_runtime" => ipc(Request::SetRuntime {
            site: n("site"),
            runtime: n("runtime"),
        }),
        "site_set_https" => ipc(Request::Secure {
            name: n("site"),
            secure: flag("secure"),
        }),
        "site_logs" => {
            let lines = c.args.get("lines").and_then(Value::as_u64).unwrap_or(100);
            cli(
                &["logs", &format!("--lines={}", lines.clamp(1, 1000))],
                false,
                vec![n("site")],
            )
        }
        "site_dev_start" => ipc(Request::SetDev {
            site: n("site"),
            script: s("script"),
        }),
        "site_dev_stop" => ipc(Request::SetDev {
            site: n("site"),
            script: None,
        }),
        "site_dev_restart" => ipc(Request::RestartDev { site: n("site") }),
        "site_queue" => ipc(Request::QueueCtl {
            site: n("site"),
            action: n("action"),
            args: Vec::new(),
        }),
        "site_schedule" => ipc(Request::ScheduleCtl {
            site: n("site"),
            action: n("action"),
        }),
        "site_reverb" => ipc(Request::SetReverb {
            site: n("site"),
            on: flag("on"),
        }),
        "organization" => Ok(Action::Organization),
        "site_set_project" | "site_set_group" => ipc(Request::SetOrg {
            kind: c.op.id.trim_start_matches("site_set_").into(),
            site: n("site"),
            name: s("name"),
        }),
        "site_set_tags" => ipc(Request::SetTags {
            site: n("site"),
            tags: serde_json::from_value(c.args["tags"].clone())
                .map_err(|_| bad("invalid tags"))?,
        }),
        "site_set_links" => ipc(Request::SetLinks {
            site: n("site"),
            links: serde_json::from_value(c.args["links"].clone())
                .map_err(|e| bad(format!("invalid links: {e}")))?,
        }),
        "project_rename" | "group_rename" => {
            let (kind, from) = org(c.op.id.trim_end_matches("_rename"));
            ipc(Request::RenameOrg {
                kind,
                from,
                to: n("to"),
            })
        }
        "project_delete" | "group_delete" => {
            let (kind, name) = org(c.op.id.trim_end_matches("_delete"));
            ipc(Request::DeleteOrg { kind, name })
        }
        "services_list" => ipc(service("list", None)),
        "service_versions" => ipc(service("versions", None)),
        "service_create" => ipc(service("create", s("name"))),
        "service_start" => ipc(service("start", s("name"))),
        "service_stop" => ipc(service("stop", s("name"))),
        "service_restart" => ipc(service("restart", s("name"))),
        "service_delete" => ipc(service("delete", s("name"))),
        "service_purge" => ipc(service_op("purge", None)),
        "service_backup" => ipc(service_op("backup", s("label"))),
        "service_restore" => ipc(service_op("restore", s("backup"))),
        "databases_list" => ipc(db("list")),
        "database_create" => ipc(db("create")),
        "database_drop" => ipc(db("drop")),
        "php_list" => cli(&["php"], true, vec![]),
        "php_available" => cli(&["php", "available"], true, vec![]),
        "php_set_default" => ipc(Request::UsePhp {
            version: n("version"),
            site: None,
        }),
        "php_install" => cli(&["php", "install"], false, vec![n("version")]),
        "php_upgrade" => cli(&["php", "upgrade"], false, vec![n("version")]),
        "php_uninstall" => cli(&["php", "uninstall"], false, vec![n("version")]),
        "ext_list" => {
            let flags = with(&["php", "ext", "list"], &["php", "site"]);
            let refs: Vec<&str> = flags.iter().map(String::as_str).collect();
            cli(&refs, true, vec![])
        }
        "ext_install" => {
            if crate::phpext::allowed(&n("name")).is_none() {
                return Err(bad("that extension is not on the install allow-list"));
            }
            ext("install", &["--yes"])
        }
        "ext_enable" => ext("enable", &[]),
        "ext_disable" => ext("disable", &[]),
        "runtimes_list" => cli(&["runtime", "list"], true, vec![]),
        "runtime_install" => {
            let mut pos = vec![n("lang")];
            pos.extend(s("version"));
            cli(&["runtime", "install"], false, pos)
        }
        "runtime_default" => cli(
            &["runtime", "default"],
            false,
            vec![n("lang"), n("version")],
        ),
        "runtime_remove" => cli(&["runtime", "remove"], false, vec![n("lang"), n("version")]),
        "mail_list" => Ok(Action::MailList {
            q: n("q"),
            mailbox: n("mailbox"),
        }),
        "mail_get" => Ok(Action::MailGet(n("id"))),
        "mail_delete" => Ok(Action::MailDelete(n("id"))),
        "mail_clear" => Ok(Action::MailClear(n("mailbox"))),
        "doctor" => cli(&["doctor"], true, s("site").into_iter().collect()),
        "health" => cli(&["health"], true, s("site").into_iter().collect()),
        "backends_reload" => ipc(Request::Reload),
        "backends_repair" => ipc(Request::RepairBackends),
        "box_list" => cli(&["box", "--restricted", "list"], true, vec![]),
        "box_diff" => cli(&["box", "--restricted", "diff"], true, vec![n("box")]),
        "box_create" => {
            let net = format!("--net={}", s("net").unwrap_or_else(|| "allow".into()));
            let db = format!("--db={}", s("db").unwrap_or_else(|| "copy".into()));
            let backend = s("backend").map(|b| format!("--backend={b}"));
            let mut args = vec!["box", "--restricted", "create", "--site-only", &net, &db];
            args.extend(backend.as_deref());
            cli(&args, false, vec![n("site"), n("task")])
        }
        "box_create_empty" => {
            let runtime = format!(
                "--runtime={}",
                s("runtime").unwrap_or_else(|| "base".into())
            );
            let net = format!("--net={}", s("net").unwrap_or_else(|| "allow".into()));
            let backend = s("backend").map(|b| format!("--backend={b}"));
            let mut args = vec!["box", "--restricted", "create", "--empty", &runtime, &net];
            args.extend(backend.as_deref());
            cli(&args, false, vec![n("name")])
        }
        // `box` is a `Name` (never starts with `-`); the command runs in the box.
        "box_exec" => Ok(Action::Cli {
            argv: [
                "box",
                "--restricted",
                "exec",
                &n("box"),
                "--",
                "sh",
                "-c",
                &n("command"),
            ]
            .map(String::from)
            .to_vec(),
            json: false,
        }),
        "box_stop" => cli(&["box", "--restricted", "stop"], false, vec![n("box")]),
        "box_keep" => cli(&["box", "--restricted", "keep"], false, vec![n("box")]),
        "box_discard" => cli(
            &["box", "--restricted", "discard", "--yes"],
            false,
            vec![n("box")],
        ),
        "jobs_list" => Ok(Action::Jobs),
        "job_get" => Ok(Action::Job(n("id"))),
        _ => Err(ApiError::new(404, "not found")),
    }
}

/// Where the API may clone: a parked folder itself (the first one by default),
/// compared after resolving links and `..`.
pub fn clone_dir(parked: &[PathBuf], dir: Option<&str>) -> Result<PathBuf, ApiError> {
    let mut parked = parked.iter().filter_map(|p| p.canonicalize().ok());
    let found = match dir {
        None => parked.next(),
        Some(d) => {
            let d = std::path::Path::new(d).canonicalize().ok();
            parked.find(|p| Some(p) == d.as_ref())
        }
    };
    found.ok_or_else(|| bad("the API only clones into a parked folder (`paddock park <dir>`)"))
}

// ------------------------------------------------------------- redaction

/// Mask values under secret-looking keys, and credentials inside URLs.
pub fn redact(v: &mut Value) {
    const KEYS: &[&str] = &[
        "password",
        "passwd",
        "secret",
        "authorization",
        "cookie",
        "token",
        "api_key",
        "apikey",
        "private_key",
        "app_key",
    ];
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                let k = k.to_ascii_lowercase();
                if x.is_string() && KEYS.iter().any(|s| k.contains(s)) {
                    *x = "***".into();
                } else {
                    redact(x);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(redact),
        Value::String(s) => {
            if let Some(masked) = redact_userinfo(s) {
                *s = masked;
            }
        }
        _ => {}
    }
}

/// `scheme://user:pass@host` → `scheme://***@host`. `None` when there is nothing to hide.
fn redact_userinfo(s: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = s;
    let mut hit = false;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || c == '"')
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                rest = &tail[at..];
                hit = true;
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);
    hit.then_some(out)
}

// --------------------------------------------------------------- schemas

/// JSON Schema for one operation's inputs (shared by OpenAPI and MCP).
pub fn input_schema(o: &Op, params: impl Fn(&Param) -> bool) -> (Value, Vec<&'static str>) {
    let mut props = Map::new();
    let mut required = Vec::new();
    for p in o.params.iter().filter(|p| params(p)) {
        let s = match p.kind {
            Name | Version | Text => json!({ "type": "string" }),
            Path => json!({ "type": "string", "description": "Absolute path" }),
            Bool => json!({ "type": "boolean" }),
            Int => json!({ "type": "integer", "minimum": 0 }),
            Enum(v) => json!({ "type": "string", "enum": v }),
            Names => json!({ "type": "array", "items": { "type": "string" } }),
            Object => json!({ "type": "object" }),
            Approval => {
                json!({ "type": "string", "description": "The `approve` token from a dry run" })
            }
        };
        props.insert(p.name.into(), s);
        if p.required {
            required.push(p.name);
        }
    }
    (Value::Object(props), required)
}

fn confirm_schema(template: &str) -> Value {
    json!({ "type": "string", "description": format!("Must equal `{template}`: the target being destroyed") })
}

/// The `confirm` property for MCP schemas.
pub fn confirm_property(o: &Op) -> Option<Value> {
    o.confirm.map(confirm_schema)
}

pub fn openapi() -> Value {
    let mut paths = Map::new();
    for o in OPS {
        let in_path = |p: &Param| o.path.contains(&format!("{{{}}}", p.name));
        let mut parameters: Vec<Value> = Vec::new();
        for p in o.params.iter().filter(|p| in_path(p) || !o.is_write()) {
            let (schema, _) = input_schema(o, |x| x.name == p.name);
            parameters.push(json!({
                "name": p.name,
                "in": if in_path(p) { "path" } else { "query" },
                "required": p.required,
                "schema": schema[p.name],
            }));
        }
        if o.reveal {
            parameters.push(json!({ "name": "reveal", "in": "query", "required": false, "schema": { "type": "boolean" } }));
        }
        let mut spec = json!({
            "operationId": o.id,
            "summary": o.summary,
            "parameters": parameters,
            "responses": {
                (if o.job { "202" } else { "200" }): { "description": if o.job { "Job accepted" } else { "OK" } },
                "400": { "description": "Invalid input or missing confirm" },
                "401": { "description": "Missing or wrong bearer token" },
                "403": { "description": "Refused Host, Origin or cross-site request" },
                "429": { "description": "Rate limited" },
            },
        });
        if o.is_write() {
            let (mut props, mut required) = input_schema(o, |p| !in_path(p));
            if let Some(c) = o.confirm {
                props["confirm"] = confirm_schema(c);
                required.push("confirm");
            }
            if props.as_object().is_some_and(|m| !m.is_empty()) {
                spec["requestBody"] = json!({
                    "required": !required.is_empty(),
                    "content": { "application/json": { "schema": {
                        "type": "object", "properties": props, "required": required, "additionalProperties": false,
                    } } },
                });
            }
        }
        let key = format!("{PREFIX}{}", if o.path == "/" { "" } else { o.path });
        paths.entry(key).or_insert_with(|| json!({}))[o.method.to_ascii_lowercase()] = spec;
    }
    json!({
        "openapi": "3.1.0",
        "info": { "title": "Paddock management API", "version": "1" },
        "servers": [{ "url": "http://127.0.0.1:9912" }],
        "components": { "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } } },
        "security": [{ "bearer": [] }],
        "paths": paths,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(method: &str, path: &str, body: &str) -> Result<Call, ApiError> {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let (o, a) = route(method, path)?;
        check(o, a, query, body.as_bytes())
    }

    /// Fill every parameter of an operation with a valid value.
    fn sample(o: &'static Op) -> Call {
        let mut args = Map::new();
        for p in o.params {
            let v = match p.kind {
                Text if p.name == "url" => json!("https://example.com/a/b.git"),
                Approval => json!("a".repeat(64)),
                Name | Text => json!("redis"),
                Version => json!("8.3"),
                Path => json!("/tmp"),
                Bool => json!(true),
                Int => json!(1),
                Enum(v) => json!(v[0]),
                Names => json!(["a"]),
                Object => json!({}),
            };
            args.insert(p.name.into(), v);
        }
        Call {
            op: o,
            args,
            reveal: false,
        }
    }

    #[test]
    fn every_operation_is_planned_and_ids_and_routes_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for o in OPS {
            assert!(seen.insert(o.id.to_string()), "{}", o.id);
            assert!(seen.insert(format!("{} {}", o.method, o.path)), "{}", o.id);
            plan(&sample(o)).unwrap_or_else(|e| panic!("{}: {e:?}", o.id));
            for p in o.params {
                // a path parameter in the template is always required
                assert!(p.required || !o.path.contains(&format!("{{{}}}", p.name)));
            }
        }
    }

    #[test]
    fn every_box_operation_is_marked_as_an_api_caller() {
        for o in OPS.iter().filter(|o| o.id.starts_with("box_")) {
            let Action::Cli { argv, .. } = plan(&sample(o)).unwrap() else {
                panic!("{}", o.id)
            };
            assert_eq!(argv[..2], ["box", "--restricted"], "{}", o.id);
        }
    }

    #[test]
    fn get_never_mutates() {
        for o in OPS.iter().filter(|o| !o.is_write()) {
            match plan(&sample(o)).unwrap() {
                Action::Ipc(r) => {
                    let read = matches!(r, Request::Status | Request::ListSites)
                        || matches!(&r, Request::Service { action, .. } if action == "list" || action == "versions")
                        || matches!(&r, Request::Db { action, .. } if action == "list");
                    assert!(read, "{}: {r:?}", o.id);
                }
                Action::Cli { argv, .. } => {
                    let words: Vec<&str> = argv
                        .iter()
                        .take_while(|a| *a != "--")
                        .filter(|a| !a.starts_with("--"))
                        .map(String::as_str)
                        .collect();
                    assert!(
                        matches!(
                            words.as_slice(),
                            ["logs"]
                                | ["php"]
                                | ["php", "available"]
                                | ["php", "ext", "list"]
                                | ["runtime", "list"]
                                | ["doctor"]
                                | ["health"]
                                | ["box", "list"]
                                | ["box", "diff"]
                        ),
                        "{}: {argv:?}",
                        o.id
                    );
                    assert!(!argv.iter().any(|a| a == "--fix" || a == "--yes"));
                }
                Action::MailDelete(_) | Action::MailClear(_) => panic!("{} deletes", o.id),
                Action::Repo { flags, .. } => {
                    assert!(
                        o.id == "repo_actions" || flags.iter().any(|f| f == "--dry-run"),
                        "{}: {flags:?}",
                        o.id
                    );
                    assert!(!flags
                        .iter()
                        .any(|f| f.starts_with("--approve") || f == "--yes"));
                }
                _ => {}
            }
            assert!(o.confirm.is_none() && !o.job, "{}", o.id);
        }
        assert_eq!(
            route("POST", "/api/v1/status").unwrap_err().status,
            405,
            "a write method on a read route"
        );
        assert_eq!(
            route("GET", "/api/v1/backends/repair").unwrap_err().status,
            405
        );
    }

    #[test]
    fn destructive_operations_need_the_target_named() {
        for o in OPS {
            if o.method == "DELETE" {
                assert!(o.confirm.is_some(), "{} deletes without confirm", o.id);
            }
        }
        let url = "/api/v1/databases/shop";
        for body in [
            r#"{"engine":"mysql"}"#,
            r#"{"engine":"mysql","confirm":"other"}"#,
            r#"{"engine":"mysql","confirm":true}"#,
        ] {
            assert_eq!(call("DELETE", url, body).unwrap_err().status, 400, "{body}");
        }
        assert!(call("DELETE", url, r#"{"engine":"mysql","confirm":"shop"}"#).is_ok());
        assert!(call(
            "DELETE",
            "/api/v1/runtimes/go/1.22.1",
            r#"{"confirm":"go/1.22.1"}"#
        )
        .is_ok());
        assert!(call("DELETE", "/api/v1/mail", r#"{"confirm":"mail"}"#).is_ok());
    }

    #[test]
    fn input_cannot_become_a_flag_a_path_or_another_target() {
        for (m, p, b) in [
            ("POST", "/api/v1/php/--config-dir=x/install", ""),
            ("POST", "/api/v1/runtimes/go/install", r#"{"version":"-x"}"#),
            ("GET", "/api/v1/sites/..%2f..%2fetc/logs", ""),
            ("POST", "/api/v1/sites", r#"{"path":"relative"}"#),
            (
                "POST",
                "/api/v1/sites/a/https",
                r#"{"secure":true,"site":"b"}"#,
            ),
            ("POST", "/api/v1/backends/reload", r#"{"command":"rm"}"#),
            ("GET", "/api/v1/sites?reveal=true", ""),
        ] {
            assert_eq!(call(m, p, b).unwrap_err().status, 400, "{m} {p} {b}");
        }
        assert_eq!(call("GET", "/api/v1/nope", "").unwrap_err().status, 404);
        assert_eq!(call("GET", "/api/v1x", "").unwrap_err().status, 404);
        // literal segments win over parameters
        assert_eq!(
            route("GET", "/api/v1/services/versions").unwrap().0.id,
            "service_versions"
        );
        assert_eq!(
            route("POST", "/api/v1/php/default").unwrap().0.id,
            "php_set_default"
        );
    }

    fn flags(method: &str, path: &str, body: &str) -> Result<Vec<String>, ApiError> {
        match plan(&call(method, path, body)?)? {
            Action::Repo { flags, .. } => Ok(flags),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn repo_runs_carry_only_the_callers_approval() {
        for path in [
            "/api/v1/sites/shop/repo/setup",
            "/api/v1/sites/shop/repo/start",
            "/api/v1/sites/shop/repo/update",
            "/api/v1/sites/shop/repo/actions/test",
            "/api/v1/projects/store/start",
        ] {
            let f = flags("POST", path, "").unwrap();
            assert!(
                !f.iter().any(|f| f.starts_with("--approve") || f == "--yes"),
                "{f:?}"
            );
            let token = "b".repeat(64);
            let with = flags("POST", path, &format!(r#"{{"approve":"{token}"}}"#)).unwrap();
            assert!(with.contains(&format!("--approve={token}")), "{with:?}");
        }
        for body in [
            r#"{"approve":"yes"}"#,
            r#"{"approve":true}"#,
            r#"{"yes":true}"#,
        ] {
            let e = flags("POST", "/api/v1/sites/shop/repo/setup", body).unwrap_err();
            assert_eq!(e.status, 400, "{body}");
        }
    }

    #[test]
    fn reset_needs_the_site_named() {
        let url = "/api/v1/sites/shop/repo/reset";
        for body in ["", r#"{"confirm":"other"}"#, r#"{"confirm":true}"#] {
            assert_eq!(flags("POST", url, body).unwrap_err().status, 400, "{body}");
        }
        let f = flags("POST", url, r#"{"confirm":"shop"}"#).unwrap();
        assert!(f.contains(&"--yes".to_string()), "{f:?}");
    }

    #[test]
    fn clone_takes_only_https_or_ssh_into_a_parked_folder() {
        let go = |url: &str| {
            let body = json!({ "url": url }).to_string();
            flags("POST", "/api/v1/repo/clone", &body)
        };
        for url in [
            "ext::sh -c id",
            "file:///etc",
            "/tmp/repo",
            "../repo",
            "--upload-pack=x",
            "http://example.com/a.git",
            "git://example.com/a.git",
        ] {
            assert_eq!(go(url).unwrap_err().status, 400, "{url}");
        }
        assert!(go("https://example.com/a/b.git").is_ok());
        assert!(go("git@example.com:a/b.git").is_ok());

        let root = std::env::temp_dir().join(format!("paddock-api-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["parked/inner", "other"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let parked = vec![root.join("parked")];
        let at = |d: &str| clone_dir(&parked, Some(root.join(d).to_str().unwrap()));
        assert_eq!(clone_dir(&parked, None).unwrap(), at("parked").unwrap());
        for d in [
            "other",
            "parked/..",
            "parked/../other",
            "parked/inner",
            "nope",
        ] {
            assert!(at(d).is_err(), "{d}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("other"), root.join("parked/out")).unwrap();
            assert!(at("parked/out").is_err());
        }
        assert!(clone_dir(&[], None).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn secrets_are_masked() {
        let mut v = json!({
            "password": "hunter2", "nested": [{ "api_token": "x", "token": true }],
            "repo": "https://user:pat@github.com/a/b", "url": "http://shop.test/a@b",
        });
        redact(&mut v);
        assert_eq!(v["password"], "***");
        assert_eq!(v["nested"][0]["api_token"], "***");
        assert_eq!(v["nested"][0]["token"], true);
        assert_eq!(v["repo"], "https://***@github.com/a/b");
        assert_eq!(v["url"], "http://shop.test/a@b");
    }

    #[test]
    fn the_token_is_private_and_rotates() {
        let home = std::env::temp_dir().join(format!("paddock-api-token-{}", std::process::id()));
        let h = home.to_str();
        assert!(read_token(h).is_none());
        let a = ensure_token(h).unwrap();
        assert_eq!(ensure_token(h).unwrap(), a);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(token_path(h).unwrap())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let b = rotate_token(h).unwrap();
        assert!(a != b && token_matches(&b, &read_token(h).unwrap()));
        assert!(!token_matches(&a, &b) && !token_matches("", "") && !token_matches("a", &b));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn the_docs_list_every_operation() {
        let docs = include_str!("../../../docs/api.md");
        for o in OPS {
            let path = if o.path == "/" { "" } else { o.path };
            let row = format!("`{} {PREFIX}{path}`", o.method);
            assert!(docs.contains(&row), "docs/api.md is missing {row}");
        }
    }

    #[test]
    fn committed_openapi_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
        let want = serde_json::to_string_pretty(&openapi()).unwrap() + "\n";
        if std::env::var_os("UPDATE_OPENAPI").is_some() {
            std::fs::write(path, &want).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(path).unwrap_or_default(),
            want,
            "run: UPDATE_OPENAPI=1 cargo test -p paddock-core openapi"
        );
    }
}
