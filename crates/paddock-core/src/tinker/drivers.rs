//! The framework drivers the runner knows. Detection and booting live in
//! `runner.php` (one source of truth, and the only place that can see the
//! target's filesystem when the app is remote); this is the static catalogue
//! plus the glue to ask the runner which drivers match a directory.

use anyhow::{bail, Result};
use serde::Serialize;

use super::events::{DriverInfo, Event};
use super::request::Request;
use super::transport::Transport;
use super::{execute, php_args, ExecOptions};

/// `(id, label)` in detection order. Must match `PaddockTinkerDrivers::table()`
/// in `runner.php` (a unit test enforces it).
pub const DRIVERS: &[(&str, &str)] = &[
    ("custom", "Custom driver (paddock-tinker-driver.php)"),
    ("statamic", "Statamic"),
    ("october", "October / Winter CMS"),
    ("laravel", "Laravel / Laravel Zero / Lumen"),
    ("craft", "Craft CMS"),
    ("magento2", "Magento 2"),
    ("drupal8", "Drupal 8+"),
    ("typo3", "TYPO3"),
    ("prestashop", "PrestaShop"),
    ("moodle", "Moodle"),
    ("wordpress", "WordPress"),
    ("symfony", "Symfony"),
    ("kirby", "Kirby"),
    ("composer", "Composer project"),
    ("plain", "Plain PHP"),
];

pub fn is_known(id: &str) -> bool {
    id == "auto" || DRIVERS.iter().any(|(d, _)| *d == id)
}

/// Detection result for one directory.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Detection {
    pub selected: String,
    pub drivers: Vec<DriverInfo>,
}

/// Ask the runner (through `transport`) which drivers match `cwd`. Nothing is
/// booted; a custom `paddock-tinker-driver.php` is consulted.
pub fn detect(transport: &dyn Transport, cwd: &str) -> Result<Detection> {
    let mut req = Request::detect(cwd);
    if let Some(c) = transport.remote_cwd() {
        req.cwd = c;
    }
    let spawn = transport.spawn_plan(&req.to_base64(), &php_args(&req.options))?;
    let mut found = None;
    let outcome = execute(
        &spawn,
        &ExecOptions {
            wall_timeout_ms: 15_000,
            ..Default::default()
        },
        &mut |ev, _| {
            if let Event::Drivers { selected, drivers } = ev {
                found = Some(Detection { selected, drivers });
            }
        },
    )?;
    match found {
        Some(d) => Ok(d),
        None => bail!(
            "driver detection failed{}",
            if outcome.stderr.trim().is_empty() {
                String::new()
            } else {
                format!(": {}", outcome.stderr.trim())
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogue_matches_the_runner() {
        let php = include_str!("runner.php");
        let start = php
            .find("public static function table()")
            .expect("table() exists");
        let table = &php[start..start + php[start..].find("];\n    }").unwrap()];
        let ids: Vec<String> = table
            .split("'id' => '")
            .skip(1)
            .map(|s| s.split('\'').next().unwrap().to_string())
            .collect();
        let rust: Vec<String> = DRIVERS.iter().map(|(i, _)| i.to_string()).collect();
        assert_eq!(ids, rust);
    }

    #[test]
    fn knows_auto_and_every_driver() {
        assert!(is_known("auto") && is_known("laravel") && is_known("plain"));
        assert!(!is_known("rails"));
    }
}
