//! `paddock php ini list|set|unset`.

use anyhow::Result;
use paddock_core::config::LocalConfig;
use paddock_core::ipc::{Request, Response};

use crate::cli::PhpIniCmd;
use crate::daemon;

pub fn run(home: Option<&str>, cmd: PhpIniCmd, json: bool) -> Result<()> {
    let (site, key, value) = match cmd {
        PhpIniCmd::List { site } => return list(home, site, json),
        PhpIniCmd::Set { key, value, site } => (site, key, Some(value)),
        PhpIniCmd::Unset { key, site } => (site, key, None),
    };
    match daemon::call(Request::SetPhpIni { site, key, value }, home)? {
        Response::Message { text } => {
            println!("{text}");
            Ok(())
        }
        Response::Ok => Ok(()),
        other => crate::commands::unexpected(other),
    }
}

fn list(home: Option<&str>, site: Option<String>, json: bool) -> Result<()> {
    let cfg = LocalConfig::load(&paddock_core::paths::local_config(home)?)?;
    let site = site.map(|s| s.to_lowercase());
    let own = site.as_ref().and_then(|s| cfg.site_php_ini.get(s));
    let mut all = cfg.php_ini.clone();
    all.extend(
        own.into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let scope = |k: &str| {
        if own.is_some_and(|o| o.contains_key(k)) {
            "site"
        } else {
            "global"
        }
    };
    if json {
        let rows: Vec<_> = all
            .iter()
            .map(|(k, v)| serde_json::json!({"key": k, "value": v, "scope": scope(k)}))
            .collect();
        println!("{}", serde_json::json!({"site": site, "settings": rows}));
    } else if all.is_empty() {
        println!("No php.ini settings. Add one with `paddock php ini set <name> <value>`.");
    } else {
        for (k, v) in &all {
            println!("{k:<32} {v}  ({})", scope(k));
        }
    }
    Ok(())
}
