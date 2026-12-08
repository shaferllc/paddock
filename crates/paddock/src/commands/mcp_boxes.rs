//! `paddock mcp --allow-boxes`: the box tools and nothing else.
//!
//! Each call runs `paddock box --as-agent <session> ...`, so the rules are the
//! ones in `paddock_core::boxes::agent`, whatever this file offers. No daemon or
//! API token is involved.

use anyhow::{bail, Context, Result};
use paddock_core::boxes::{self, agent};
use serde_json::{json, Value};

use super::mcp::{run_self, tool};

pub const INSTRUCTIONS: &str = "Isolated boxes to run code in: a container with its own git workspace, no access to the user's machine, and either no network or an allow-list of package registries. Create one (empty, or a copy of a site the user allowed), run commands with box_exec (files live in /work), read box_diff, and box_discard it when done. Boxes expire, and are stopped when this server exits. Saving work onto the user's machine is theirs to do: tell them the box's name.";

/// Who this server process is. Its boxes are its own.
pub fn session() -> String {
    let mut raw = [0u8; 6];
    getrandom::getrandom(&mut raw).expect("os randomness");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn tools(home: Option<&str>) -> Vec<Value> {
    let name = json!({ "type": "string", "description": "A box name from box_create or box_list" });
    let mut v = vec![
        tool(
            "box_create",
            "Make an isolated box. Without `site` it starts with an empty git workspace. The first box of a runtime takes minutes to build.",
            json!({
                "name": { "type": "string", "description": "Short label; the box is `<site or empty>--<name>`" },
                "site": { "type": "string", "description": "A site the user allowed (see box_list)" },
                "runtime": { "type": "string", "enum": boxes::RUNTIMES },
                "net": { "type": "string", "enum": ["allow", "off"], "description": "Default allow: package registries and model APIs" },
                "db": { "type": "string", "enum": ["none", "copy"], "description": "Site boxes: a redacted copy of the database (default none)" },
                "lifetime_minutes": { "type": "integer", "description": format!("Default {}, at most {}", agent::DEFAULT_MINUTES, agent::MAX_MINUTES) },
            }),
            &["name"],
            false,
        ),
        tool("box_list", "Your boxes, and the sites you may copy.", json!({}), &[], true),
        tool(
            "box_exec",
            "Run a shell command inside your box (in /work, 5 minute limit). Never runs on the user's machine.",
            json!({ "box": name, "command": { "type": "string" } }),
            &["box", "command"],
            false,
        ),
        tool("box_diff", "What changed in your box since it was made.", json!({ "box": name }), &["box"], true),
        tool("box_stop", "Stop your box now.", json!({ "box": name }), &["box"], false),
        tool("box_discard", "Delete your box and everything in it.", json!({ "box": name }), &["box"], false),
    ];
    if agent::allowed(home).values().any(|s| s.keep) {
        v.push(tool(
            "box_keep",
            "Save your box's work as the branch box/<name> in its site's repository (only sites the user allowed this for). Never merges or pushes.",
            json!({ "box": name }),
            &["box"],
            false,
        ));
    }
    v
}

/// The `paddock` arguments for one tool call. Values a model chose either follow
/// `--`, are one of a fixed set, or passed the box-name check.
fn argv(tool: &str, args: &Value, session: &str) -> Result<Vec<String>> {
    let text = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let one_of = |k: &str, ok: &[&str]| match text(k) {
        Some(v) if !ok.contains(&v) => bail!("`{k}` is one of {}", ok.join(", ")),
        v => Ok(v),
    };
    let name = || {
        text("box")
            .filter(|n| boxes::valid_name(n))
            .context("`box` must be a box name")
    };
    let mut a: Vec<String> = ["box", "--as-agent", session].map(String::from).to_vec();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    match tool {
        "box_create" => {
            let label = text("name").context("`name` is required")?;
            push(&["create"]);
            push(&[&format!(
                "--net={}",
                one_of("net", &["allow", "off"])?.unwrap_or("allow")
            )]);
            push(&[&format!(
                "--db={}",
                one_of("db", &["none", "copy"])?.unwrap_or("none")
            )]);
            if let Some(r) = one_of("runtime", boxes::RUNTIMES)? {
                push(&[&format!("--runtime={r}")]);
            }
            if let Some(m) = args.get("lifetime_minutes").and_then(Value::as_u64) {
                push(&[&format!("--minutes={m}")]);
            }
            match text("site") {
                Some(site) => push(&["--", site, label]),
                None => push(&["--empty", "--", label]),
            }
        }
        "box_list" => push(&["list"]),
        "box_exec" => {
            let command = text("command").context("`command` is required")?;
            push(&["exec", name()?, "--", "sh", "-c", command]);
        }
        "box_diff" => push(&["diff", name()?]),
        "box_stop" => push(&["stop", name()?]),
        "box_discard" => push(&["discard", "--yes", name()?]),
        "box_keep" => push(&["keep", name()?]),
        other => bail!("unknown tool `{other}`"),
    }
    Ok(a)
}

pub fn call(home: Option<&str>, tool: &str, args: &Value, session: &str) -> Result<String> {
    run_self(home, &argv(tool, args, session)?, None)
}

/// Stops expired boxes while the server runs.
pub fn watch(home: Option<String>) {
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_secs(30));
        agent::sweep(home.as_deref());
    });
}

/// The client went away: nothing can use these boxes again, so stop them. They
/// stay on disk for the user to keep or discard.
pub fn close(home: Option<&str>, session: &str) {
    let Ok(me) = agent::creator(session) else {
        return;
    };
    for m in boxes::list(home) {
        if m.creator.as_deref() != Some(&me) {
            continue;
        }
        if let Ok(be) = boxes::backend(&m.backend) {
            if be.running(&m) {
                let r = be.stop(&m);
                agent::audit(home, &me, "session-end", &m.name, "", r.as_ref().err());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{BoxCmd, Cli, Command};
    use crate::commands::mcp::{tool_names, McpOpts};
    use clap::Parser;

    fn only_boxes() -> McpOpts {
        McpOpts {
            allow_boxes: true,
            ..Default::default()
        }
    }

    #[test]
    fn only_box_tools_are_offered() {
        let names = tool_names(&only_boxes());
        assert!(names.iter().all(|n| n.starts_with("box_")), "{names:?}");
        assert!(!names.contains(&"box_keep".to_string()));
        assert!(!tool_names(&McpOpts::default())
            .iter()
            .any(|n| n == "box_create"));
    }

    #[test]
    fn the_flag_excludes_every_other_grant() {
        for other in ["--allow-manage", "--allow-actions", "--allow-tinker"] {
            assert!(Cli::try_parse_from(["paddock", "mcp", "--allow-boxes", other]).is_err());
        }
    }

    #[test]
    fn model_text_cannot_become_a_flag() {
        for bad in ["--all", "-x", "shop--x --pass HOME", "../x"] {
            assert!(argv("box_exec", &json!({"box": bad, "command": "id"}), "a1").is_err());
        }
        assert!(argv("box_create", &json!({"name": "t", "net": "open"}), "a1").is_err());
        assert!(argv("box_create", &json!({"name": "t", "db": "raw"}), "a1").is_err());
        // A site or label that looks like a flag stays a value, after `--`.
        let a = argv(
            "box_create",
            &json!({"name": "--model-port=11434", "site": "--net=open"}),
            "a1",
        )
        .unwrap();
        let cli = Cli::try_parse_from(std::iter::once("paddock".to_string()).chain(a)).unwrap();
        let Command::Box {
            command: BoxCmd::Create(c),
            ..
        } = cli.command
        else {
            panic!("not a create")
        };
        assert_eq!((c.net.as_str(), c.model_port), ("allow", None));
        assert_eq!(c.site, "--net=open");
    }
}
