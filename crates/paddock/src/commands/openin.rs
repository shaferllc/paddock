//! `paddock open <site> --in <app>`: the apps in [`paddock_core::openin`], run with an argv
//! array and no shell. Nothing here prints a connection URL, so no password reaches a log.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use paddock_core::openin::{self, App, Category, Db, Target, APPS};
use paddock_core::studio;
use paddock_core::wire::EnvFile;

use crate::commands::{backup, local};

fn roots() -> Vec<PathBuf> {
    openin::app_roots(&paddock_core::paths::home(None).unwrap_or_default())
}

/// Run a planned argv. `open` is waited for; a bundled program is left running.
pub fn launch(app: &App, argv: &[String]) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("opening apps is only supported on macOS");
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let failed = || format!("couldn't open {}", app.label);
    if argv[0] == "open" {
        if !cmd.status().with_context(failed)?.success() {
            bail!(failed());
        }
    } else {
        // Its own process group, so it outlives whatever stops the CLI.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        cmd.spawn().with_context(failed)?;
    }
    Ok(())
}

/// The site's database from its `.env`, if Paddock can see one.
fn site_db(t: &backup::Target) -> Option<Db> {
    let found = t.db.as_ref()?;
    if found.engine == "sqlite" {
        return Some(Db {
            engine: "sqlite".into(),
            host: String::new(),
            port: 0,
            user: String::new(),
            password: None,
            database: t.path.join(&found.name).to_string_lossy().into_owned(),
        });
    }
    let env = std::fs::read_to_string(t.path.join(".env"))
        .map(|s| EnvFile::parse(&s))
        .unwrap_or_default();
    let c = studio::connection(&found.engine, &found.name, found.port, |k| env.get(k));
    Some(Db {
        engine: c.engine,
        host: c.host,
        port: c.port,
        user: c.user,
        password: c.password,
        database: c.database,
    })
}

pub fn open_in(
    home: Option<&str>,
    name: Option<String>,
    dir: Option<PathBuf>,
    want: &str,
) -> Result<()> {
    let defaults = openin::load_defaults(home);
    let roots = roots();
    let category = Category::parse(want);
    // Refuse an unknown id before touching the site.
    let named = match category {
        Some(_) => None,
        None => Some(
            openin::find(want)
                .with_context(|| format!("unknown app `{want}` (see `paddock open --list`)"))?,
        ),
    };
    let category = category.or_else(|| named.map(|a| a.category)).unwrap();
    // With no saved browser, "browser" is the system's own.
    if named.is_none() && category == Category::Browser && !defaults.contains_key("browser") {
        return local::open(home, name);
    }
    let site = match (&dir, category) {
        (Some(_), Category::Database | Category::Browser) => {
            bail!("--dir is for folders; name a site instead")
        }
        (Some(_), _) | (None, Category::Browser) => None,
        (None, _) => Some(backup::target(home, name.as_deref())?),
    };
    let db = if category == Category::Database {
        let t = site.as_ref().context("name a site")?;
        Some(site_db(t).with_context(|| {
            format!(
                "`{}` has no database Paddock can see; set DB_* or DATABASE_URL in its .env",
                t.name
            )
        })?)
    } else {
        None
    };
    let app = match named {
        Some(a) => a,
        None => openin::pick(
            category,
            db.as_ref().map(|d| d.engine.as_str()),
            &defaults,
            &roots,
        )
        .with_context(|| format!("no {} app is installed", category.id()))?,
    };
    let bundle =
        openin::installed(app, &roots).with_context(|| format!("{} isn't installed", app.label))?;
    let target = match (db, dir, site) {
        (Some(d), _, _) => Target::Db(d),
        (None, Some(d), _) => Target::Dir(std::path::absolute(d)?),
        (None, None, Some(t)) => Target::Dir(t.path),
        (None, None, None) => Target::Web(local::site_url(home, name)?),
    };
    let argv = openin::plan(app, &bundle, &target).map_err(anyhow::Error::msg)?;
    launch(app, &argv)?;
    if app.connects() {
        println!("Opened in {}.", app.label);
    } else {
        println!(
            "Opened {}. It has no way to take a connection; copy the settings from Paddock.",
            app.label
        );
    }
    if app.category == Category::Terminal
        && !paddock_core::shims::shims_dir(home).is_ok_and(|d| d.is_dir())
    {
        println!(
            "For this site's PHP and Node in the terminal, run `paddock shell-init --install`."
        );
    }
    Ok(())
}

pub fn set_default(home: Option<&str>, id: &str) -> Result<()> {
    let app = openin::find(id)
        .with_context(|| format!("unknown app `{id}` (see `paddock open --list`)"))?;
    openin::set_default(home, app).context("saving the default")?;
    println!(
        "{} is now the default {} app.",
        app.label,
        app.category.id()
    );
    Ok(())
}

pub fn list(home: Option<&str>, name: Option<String>, json: bool) -> Result<()> {
    let roots = roots();
    let defaults = openin::load_defaults(home);
    // For a named site, only the database apps that take its engine.
    let engine = match name.as_deref() {
        Some(n) => Some(site_db(&backup::target(home, Some(n))?).map(|d| d.engine)),
        None => None,
    };
    let fits = |a: &App| match &engine {
        Some(e) if a.category == Category::Database => e.as_deref().is_some_and(|e| a.takes(e)),
        _ => true,
    };
    let apps: Vec<&App> = if cfg!(target_os = "macos") {
        APPS.iter()
            .filter(|a| fits(a) && openin::installed(a, &roots).is_some())
            .collect()
    } else {
        Vec::new()
    };
    // What each category means right now: the saved choice, else the fallback.
    let effective: openin::Defaults = Category::ALL
        .into_iter()
        .filter_map(|c| {
            let e = engine.as_ref().and_then(|e| e.as_deref());
            let e = e.filter(|_| c == Category::Database);
            let saved_only = c == Category::Browser && !defaults.contains_key("browser");
            let app = openin::pick(c, e, &defaults, &roots).filter(|a| !saved_only && fits(a))?;
            Some((c.id().to_string(), app.id.to_string()))
        })
        .collect();
    if json {
        let apps: Vec<_> = apps
            .iter()
            .map(|a| {
                serde_json::json!({
                    "id": a.id, "label": a.label,
                    "category": a.category.id(), "connects": a.connects(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(
                &serde_json::json!({ "apps": apps, "defaults": effective })
            )?
        );
        return Ok(());
    }
    for a in apps {
        let star = if effective.get(a.category.id()).map(String::as_str) == Some(a.id) {
            "*"
        } else {
            " "
        };
        println!("{star} {:<9} {:<16} {}", a.category.id(), a.id, a.label);
    }
    Ok(())
}
