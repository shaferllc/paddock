//! End-to-end: a PHP extension masked for one site only, against a real
//! `paddockd` and real php-fpm in a sandbox. Skips (with a reason) when this
//! machine has no php-fpm or no extension from the allow-list loaded by the
//! system ini, since masking needs something to mask.
#![cfg(unix)]

mod common;
use common::*;

fn loaded_modules() -> Vec<String> {
    let out = std::process::Command::new("php")
        .args(["-m"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase())
        .unwrap_or_default();
    out.lines().map(|l| l.trim().to_string()).collect()
}

fn site(sb: &Sandbox, name: &str) -> std::path::PathBuf {
    let dir = sb.root.join("sites").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.php"),
        "<?php echo 'loaded:', implode(',', array_map('strtolower', get_loaded_extensions())), ':end';",
    )
    .unwrap();
    sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", name]);
    dir
}

fn has(sb: &Sandbox, host: &str, ext: &str) -> Option<bool> {
    let (status, body) = sb.get(host, "/");
    (status == 200).then(|| {
        body.split("loaded:")
            .nth(1)
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .split(',')
            .any(|e| e == ext)
    })
}

#[test]
fn an_extension_can_be_masked_for_one_site_and_restored() {
    if !have("php") || !have("php-fpm") {
        return skip("php/php-fpm not installed");
    }
    let mods = loaded_modules();
    let Some(ext) = [
        "redis", "igbinary", "msgpack", "pcov", "apcu", "imagick", "yaml", "ssh2",
    ]
    .into_iter()
    .find(|e| mods.iter().any(|m| m == e)) else {
        return skip("no allow-listed extension is loaded by this php");
    };
    let sb = Sandbox::new("phpext");
    sb.start_daemon();
    site(&sb, "extmask");
    site(&sb, "extkeep");
    let Some(true) = has(&sb, "extmask.test", ext) else {
        return skip("php-fpm not usable here, or the extension is not loaded in fpm");
    };

    // Mask it for one site: the CLI verifies with php -m and php-fpm -t first.
    let out = sb.paddock(&["php", "ext", "disable", ext, "--site", "extmask"]);
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        has(&sb, "extmask.test", ext),
        Some(false),
        "masked for the site"
    );
    assert_eq!(
        has(&sb, "extkeep.test", ext),
        Some(true),
        "other sites untouched"
    );

    // The override is visible to `sites` and `ext list --site`.
    let sites = sb.json(&["sites"]);
    let off = sites
        .as_array()
        .or_else(|| sites["sites"].as_array())
        .and_then(|a| a.iter().find(|s| s["name"] == "extmask"))
        .map(|s| s["php_ext_off"].clone())
        .unwrap_or_default();
    assert_eq!(off[0], ext, "{sites}");
    let list = sb.json(&["php", "ext", "list", "--site", "extmask"]);
    let row = list["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == ext)
        .unwrap();
    assert_eq!(row["site"], "off");

    // Reset: the site follows the system again.
    sb.paddock_ok(&["php", "ext", "reset", ext, "--site", "extmask"]);
    assert_eq!(has(&sb, "extmask.test", ext), Some(true), "restored");

    // Refusals leave nothing behind.
    let out = sb.paddock(&["php", "ext", "install", "not-on-the-list", "--dry-run"]);
    assert!(!out.status.success());
}

/// `paddock php ini`: global and per-site values reach real php-fpm.
#[test]
fn user_ini_settings_apply_globally_and_per_site() {
    if !have("php") || !have("php-fpm") {
        return skip("php/php-fpm not installed");
    }
    let sb = Sandbox::new("phpini");
    sb.start_daemon();
    for name in ["inione", "initwo"] {
        let dir = sb.root.join("sites").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let body = "<?php echo 'm=', ini_get('memory_limit');";
        std::fs::write(dir.join("index.php"), body).unwrap();
        sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", name]);
    }
    let limit = |host: &str| sb.get(host, "/").1;
    let wait = |host: &str, want: &str| {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while limit(host) != want {
            assert!(std::time::Instant::now() < end, "{host}: {}", limit(host));
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    };
    if !limit("inione.test").starts_with("m=") {
        return skip("php-fpm not usable here");
    }
    sb.paddock_ok(&["php", "ini", "set", "memory_limit", "321M"]);
    wait("inione.test", "m=321M");
    sb.paddock_ok(&[
        "php",
        "ini",
        "set",
        "memory_limit",
        "777M",
        "--site",
        "initwo",
    ]);
    wait("initwo.test", "m=777M");
    wait("inione.test", "m=321M");
    let listed = sb.paddock_ok(&["php", "ini", "list", "--site", "initwo"]);
    assert!(listed.contains("(site)"), "{listed}");
    let bad = sb.paddock(&["php", "ini", "set", "memory_limit", "1M\nextension=x.so"]);
    assert!(!bad.status.success());
    sb.paddock_ok(&["php", "ini", "unset", "memory_limit", "--site", "initwo"]);
    wait("initwo.test", "m=321M");
}
