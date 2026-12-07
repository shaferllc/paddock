//! `paddock studio <site>`: detect the site's ORM / data tool and print (or `--run`) the
//! command wired to its Paddock database. Detection, env and argv live in
//! [`paddock_core::studio`] (table-tested); this file only reads the project and starts the
//! process, with an argv array and no shell.

use std::io::Read;
use std::path::Path;
use std::process::Command;

use anyhow::{bail, Context, Result};
use paddock_core::studio::{self, Files, Plan};
use paddock_core::wire::EnvFile;

use crate::commands::backup;

/// Files are only searched for a few markers; never slurp something huge.
const READ_CAP: u64 = 256 * 1024;

fn read_capped(dir: &Path, rel: &str) -> Option<String> {
    let mut buf = String::new();
    std::fs::File::open(dir.join(rel))
        .ok()?
        .take(READ_CAP)
        .read_to_string(&mut buf)
        .ok()?;
    Some(buf)
}

pub fn run(
    home: Option<&str>,
    site: Option<&str>,
    tool: Option<&str>,
    run: bool,
    json: bool,
) -> Result<()> {
    let t = backup::target(home, site)?;
    let db = t.db.clone().with_context(|| {
        format!(
            "`{}` has no database Paddock can see; set DB_* or DATABASE_URL in its .env (`paddock wire {} database --apply`)",
            t.name, t.name
        )
    })?;
    if db.engine == "sqlite" {
        bail!(
            "`{}` uses SQLite (a file: {}); open it directly with your tool",
            t.name,
            db.name
        );
    }
    let dir = t.path.clone();
    let has = |p: &str| dir.join(p).exists();
    let read = |p: &str| read_capped(&dir, p);
    let mut tools = studio::detect(&Files {
        has: &has,
        read: &read,
    });
    if tools.is_empty() {
        bail!(
            "no known ORM or data tool found in {} (looked for Prisma, Drizzle, Django, Rails, Laravel, Diesel, SeaORM, sqlx, Go and Ecto projects)",
            dir.display()
        );
    }
    if let Some(want) = tool {
        let want = want.to_lowercase();
        tools.retain(|x| x.id() == want);
        if tools.is_empty() {
            bail!("`{want}` was not detected in `{}`", t.name);
        }
    }
    let env = std::fs::read_to_string(dir.join(".env"))
        .map(|s| EnvFile::parse(&s))
        .unwrap_or_default();
    let conn = studio::connection(&db.engine, &db.name, db.port, |k| env.get(k));
    let plans: Vec<Plan> = tools.iter().map(|&x| studio::plan(x, &conn)).collect();

    if run {
        return run_plan(&t.name, &dir, &plans);
    }
    if json {
        let v: Vec<_> = plans
            .iter()
            .map(|p| {
                serde_json::json!({
                    "tool": p.tool.id(),
                    "label": p.tool.label(),
                    "dir": dir,
                    "env": p.env.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
                    "commands": p.commands,
                    "runnable": p.run_argv().is_some(),
                    "notes": p.notes,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    println!(
        "{}: {} {} database `{}` at {}:{}",
        t.name,
        conn.engine,
        if conn.engine == "postgres" {
            "(Postgres)"
        } else {
            "(MySQL)"
        },
        conn.database,
        conn.host,
        conn.port
    );
    for p in &plans {
        println!("\n# {}", p.tool.label());
        println!("cd {}", studio::shell_quote(&dir.to_string_lossy()));
        for c in &p.commands {
            println!("{}", studio::shell_line(&p.env, c));
        }
        for n in &p.notes {
            println!("  note: {n}");
        }
        if p.commands.is_empty() {
            println!(
                "  (nothing to run: set DATABASE_URL={} in your code)",
                p.env.first().map(|e| e.1.as_str()).unwrap_or("")
            );
        }
        if p.run_argv().is_some() {
            println!(
                "  run it with: paddock studio {} --tool {} --run",
                t.name,
                p.tool.id()
            );
        } else {
            println!("  (print only: Paddock does not run this one for you)");
        }
    }
    Ok(())
}

fn run_plan(site: &str, dir: &Path, plans: &[Plan]) -> Result<()> {
    let [plan] = plans else {
        let ids: Vec<_> = plans.iter().map(|p| p.tool.id()).collect();
        bail!(
            "`{site}` has several tools ({}); pick one with --tool",
            ids.join(", ")
        );
    };
    let Some(argv) = plan.run_argv() else {
        bail!(
            "{} is print-only (it changes schema or generates code); run `paddock studio {site}` and copy the command",
            plan.tool.label()
        );
    };
    println!(
        "running in {}: {}",
        dir.display(),
        studio::shell_line(&plan.env, argv)
    );
    // argv array, explicit env, the site directory: no shell is involved.
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .envs(plan.env.iter().map(|(k, v)| (k, v)))
        .current_dir(dir)
        .status()
        .with_context(|| format!("starting `{}` (is it installed and on PATH?)", argv[0]))?;
    if !status.success() {
        bail!("`{}` exited with {status}", argv.join(" "));
    }
    Ok(())
}
