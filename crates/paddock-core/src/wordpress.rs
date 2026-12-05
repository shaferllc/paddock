//! WordPress support: layout detection, the per-request PHP limits, the
//! `wp-config.php` editor behind `paddock wire`, and the mu-plugin that points
//! `wp_mail()` at the mail catcher.
//!
//! Everything here is pure (strings and paths in, strings out) so the CLI, the
//! daemon and the tests share one definition of "is this WordPress, and where
//! is everything".

use std::path::{Path, PathBuf};

/// Which kind of multisite network a config declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Multisite {
    No,
    /// `*.site.test` sub-sites (`SUBDOMAIN_INSTALL` true).
    Subdomain,
    /// `site.test/sub/` sub-sites.
    Subdirectory,
}

/// Where the pieces of a WordPress project live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Directory served as the document root (holds `index.php`).
    pub docroot: PathBuf,
    /// Directory holding `wp-load.php`: what `wp --path` wants.
    pub core: PathBuf,
    /// `wp-config.php` (may not exist yet).
    pub config: PathBuf,
    /// `wp-content` (Bedrock: `web/app`).
    pub content: PathBuf,
    /// Roots/Bedrock: configuration lives in `.env`, not `wp-config.php`.
    pub bedrock: bool,
    pub multisite: Multisite,
}

impl Layout {
    /// `wp-content/debug.log`, where `WP_DEBUG_LOG => true` writes.
    pub fn debug_log(&self) -> PathBuf {
        self.content.join("debug.log")
    }

    /// The mu-plugin Paddock installs.
    pub fn mu_plugin(&self) -> PathBuf {
        self.content.join("mu-plugins").join(MU_FILE)
    }

    /// Short label for the site's `stack` line.
    pub fn stack(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.bedrock {
            parts.push("Bedrock");
        }
        match self.multisite {
            Multisite::Subdomain => parts.push("Multisite (subdomains)"),
            Multisite::Subdirectory => parts.push("Multisite (subdirectories)"),
            Multisite::No => {}
        }
        (!parts.is_empty()).then(|| parts.join(" + "))
    }
}

/// Recognise a WordPress project: classic (`wp-config.php` / `wp-content` at the
/// root or in `public/`), Bedrock (`web/wp` core, `web/app` content) or core in
/// a `wordpress/` subfolder (the `johnpbloch/wordpress` Composer layout).
pub fn detect(project: &Path) -> Option<Layout> {
    let has = |p: &Path, f: &str| p.join(f).exists();
    let finish =
        |docroot: PathBuf, core: PathBuf, config: PathBuf, content: PathBuf, bedrock: bool| {
            let multisite = multisite_of(&[
                std::fs::read_to_string(&config).unwrap_or_default(),
                if bedrock {
                    std::fs::read_to_string(project.join("config/application.php"))
                        .unwrap_or_default()
                } else {
                    String::new()
                },
            ]);
            Layout {
                docroot,
                core,
                config,
                content,
                bedrock,
                multisite,
            }
        };
    // Bedrock
    let web = project.join("web");
    if web.join("wp/wp-load.php").is_file()
        || (project.join("config/application.php").is_file() && web.join("app").is_dir())
    {
        return Some(finish(
            web.clone(),
            web.join("wp"),
            web.join("wp-config.php"),
            web.join("app"),
            true,
        ));
    }
    // Classic, at the root or in public/
    for base in [project.to_path_buf(), project.join("public")] {
        if has(&base, "wp-config.php")
            || has(&base, "wp-load.php")
            || (has(&base, "wp-content") && has(&base, "wp-includes"))
        {
            let config = config_near(&base);
            return Some(finish(
                base.clone(),
                base.clone(),
                config,
                base.join("wp-content"),
                false,
            ));
        }
    }
    // Core in a subfolder
    let sub = project.join("wordpress");
    if sub.join("wp-load.php").is_file() {
        let config = config_near(&sub);
        return Some(finish(
            sub.clone(),
            sub.clone(),
            config,
            sub.join("wp-content"),
            false,
        ));
    }
    None
}

/// WordPress also reads `wp-config.php` from the directory above the core.
fn config_near(base: &Path) -> PathBuf {
    let own = base.join("wp-config.php");
    match base.parent().map(|p| p.join("wp-config.php")) {
        Some(up) if !own.exists() && up.is_file() => up,
        _ => own,
    }
}

fn multisite_of(texts: &[String]) -> Multisite {
    let on = |name: &str| {
        texts
            .iter()
            .any(|t| define_value(t, name).is_some_and(|v| v.eq_ignore_ascii_case("true")))
    };
    if !on("MULTISITE") {
        return Multisite::No;
    }
    if on("SUBDOMAIN_INSTALL") {
        Multisite::Subdomain
    } else {
        Multisite::Subdirectory
    }
}

/// The document root for `project` when it is WordPress.
pub fn docroot(project: &Path) -> Option<PathBuf> {
    detect(project).map(|l| l.docroot)
}

/// php.ini limits a WordPress dev site needs: media uploads, big imports, slow
/// plugin activations. Sent as the FastCGI `PHP_VALUE` param, so they apply per
/// request to WordPress sites only (php-fpm accepts the PERDIR ones this way).
/// The proxy still gives up on a request after 60 s.
pub const PHP_VALUES: &str = "upload_max_filesize=256M\npost_max_size=256M\nmemory_limit=512M\nmax_execution_time=120\nmax_input_vars=5000";

// ------------------------------------------------------------ wp-config.php

const BEGIN: &str = "// BEGIN Paddock (managed by `paddock wire`; remove with `paddock wire <site> wordpress --remove`)";
const END: &str = "// END Paddock";
/// Prefix on a line Paddock switched off because the managed block now defines it.
const OFF: &str = "// [paddock] ";

/// Constants written as PHP booleans when their value is `true`/`false`.
const BOOLS: [&str; 4] = [
    "WP_DEBUG",
    "WP_DEBUG_LOG",
    "WP_DEBUG_DISPLAY",
    "DISABLE_WP_CRON",
];

/// How a constant's value is written in PHP: bare `true`/`false` for the boolean
/// ones, else a quoted, escaped string.
pub fn php_literal(name: &str, value: &str) -> String {
    if BOOLS.contains(&name) && matches!(value, "true" | "false") {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// `define( 'NAME', <value> );` on an uncommented line: the value text, trimmed.
pub fn define_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (n, rest) = define_head(l)?;
        (n == name).then(|| {
            rest.trim()
                .trim_end_matches(';')
                .trim_end_matches(')')
                .trim()
                .trim_matches(|c| c == '\'' || c == '"')
                .to_string()
        })
    })
}

/// If `line` is `define( 'NAME', ...` (not commented), `(NAME, text after the comma)`.
fn define_head(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    let t = t
        .strip_prefix("define")?
        .trim_start()
        .strip_prefix('(')?
        .trim_start();
    let q = t.chars().next().filter(|c| *c == '\'' || *c == '"')?;
    let t = &t[1..];
    let end = t.find(q)?;
    let rest = t[end + 1..].trim_start().strip_prefix(',')?;
    Some((&t[..end], rest))
}

/// The constants a previous Paddock block holds, in order, as the plain values
/// [`apply_block`] was given (`true`, `db_name`, ...).
pub fn block_defines(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut inside = false;
    for l in text.lines() {
        if l.starts_with("// BEGIN Paddock") {
            inside = true;
        } else if l.starts_with(END) {
            inside = false;
        } else if let (true, Some((name, rest))) = (inside, define_head(l)) {
            let v = rest
                .trim()
                .trim_end_matches(';')
                .trim_end()
                .trim_end_matches(')')
                .trim();
            let plain = match v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
                Some(q) => q.replace("\\'", "'").replace("\\\\", "\\"),
                None => v.to_string(),
            };
            out.push((name.to_string(), plain));
        }
    }
    out
}

/// Put `defs` into `text` as one managed block, before the "stop editing"
/// marker. Constants from an earlier block are kept (a later `wire` of another
/// target adds to it, and a repeated one replaces its value), so applying twice
/// is a no-op. Existing single-line defines of the same constants are commented
/// out (and restored by [`remove_block`]). Errors when the file has no place to
/// insert, or defines a constant across several lines.
pub fn apply_block(text: &str, defs: &[(String, String)]) -> Result<String, String> {
    let mut merged = block_defines(text);
    for (n, v) in defs {
        match merged.iter_mut().find(|(m, _)| m == n) {
            Some(old) => old.1 = v.clone(),
            None => merged.push((n.clone(), v.clone())),
        }
    }
    let defs = &merged[..];
    let mut text = remove_block(text);
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (name, _) in defs {
        for l in lines.iter_mut() {
            if define_head(l).is_some_and(|(n, _)| n == name) {
                if !l.trim_end().ends_with(';') {
                    return Err(format!("`{name}` is defined across several lines in wp-config.php; make it one line, or remove it, and run again"));
                }
                *l = format!("{OFF}{l}");
            }
        }
    }
    let at = lines
        .iter()
        .position(|l| l.contains("stop editing"))
        .or_else(|| lines.iter().position(|l| l.trim_start().starts_with("require_once") && l.contains("wp-settings.php")))
        .ok_or("wp-config.php has no `That's all, stop editing` line or `require_once ABSPATH . 'wp-settings.php'` to insert before")?;
    let mut block = vec![BEGIN.to_string()];
    block.extend(
        defs.iter()
            .map(|(n, v)| format!("define( '{n}', {} );", php_literal(n, v))),
    );
    block.push(END.to_string());
    block.push(String::new());
    lines.splice(at..at, block);
    text = lines.join(eol);
    text.push_str(eol);
    Ok(text)
}

/// Undo [`apply_block`]: drop the block and switch back the lines it disabled.
pub fn remove_block(text: &str) -> String {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out: Vec<String> = Vec::new();
    let (mut skipping, mut after_end) = (false, false);
    for l in text.lines() {
        // The blank line apply_block puts after the block goes with it.
        if std::mem::take(&mut after_end) && l.is_empty() {
            continue;
        }
        if l.starts_with("// BEGIN Paddock") {
            skipping = true;
        } else if skipping {
            if l.starts_with(END) {
                skipping = false;
                after_end = true;
            }
        } else if let Some(orig) = l.strip_prefix(OFF) {
            out.push(orig.to_string());
        } else {
            out.push(l.to_string());
        }
    }
    let mut s = out.join(eol);
    if text.ends_with('\n') {
        s.push_str(eol);
    }
    s
}

/// Whether a paddock block is present.
pub fn has_block(text: &str) -> bool {
    text.lines().any(|l| l.starts_with("// BEGIN Paddock"))
}

// -------------------------------------------------------------- mu-plugin

pub const MU_FILE: &str = "paddock.php";
const MU_MARK: &str = "Managed by Paddock";

/// The mu-plugin: mail goes to the catcher (mailbox = site name), and a request
/// that arrived over https through a proxy or tunnel counts as https, so WP
/// builds https URLs (no mixed content).
pub fn mu_plugin(site: &str, smtp_port: u16) -> String {
    let site = site.replace('\\', "").replace('\'', "");
    format!(
        "<?php\n/**\n * Plugin Name: Paddock local dev\n * Description: {MU_MARK}: sends wp_mail() to the Paddock mail catcher. Remove with `paddock wire {site} wordpress --remove`.\n */\n\
if ( ( $_SERVER['HTTP_X_FORWARDED_PROTO'] ?? '' ) === 'https' ) {{\n\t$_SERVER['HTTPS'] = 'on';\n}}\n\
add_action( 'phpmailer_init', function ( $m ) {{\n\t$m->isSMTP();\n\t$m->Host = '127.0.0.1';\n\t$m->Port = {smtp_port};\n\t$m->SMTPAuth = true;\n\t$m->Username = '{site}';\n\t$m->Password = 'paddock';\n\t$m->SMTPSecure = '';\n\t$m->SMTPAutoTLS = false;\n}} );\n"
    )
}

/// Write the mu-plugin. Refuses to overwrite a file that is not ours.
pub fn install_mu_plugin(layout: &Layout, site: &str, smtp_port: u16) -> Result<PathBuf, String> {
    let path = layout.mu_plugin();
    if let Ok(old) = std::fs::read_to_string(&path) {
        if !old.contains(MU_MARK) {
            return Err(format!(
                "{} exists and is not Paddock's; not overwriting",
                path.display()
            ));
        }
    }
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, mu_plugin(site, smtp_port)).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Delete the mu-plugin if (and only if) Paddock wrote it. True when removed.
pub fn remove_mu_plugin(layout: &Layout) -> bool {
    let path = layout.mu_plugin();
    match std::fs::read_to_string(&path) {
        Ok(t) if t.contains(MU_MARK) => std::fs::remove_file(&path).is_ok(),
        _ => false,
    }
}

// ----------------------------------------------------------------- wp-cli

/// Arguments for a wp-cli run in `layout`: `--path` is added unless the caller
/// passed one, and `--url` when the site is a multisite network (wp-cli needs it).
pub fn wp_args(layout: &Layout, url: &str, args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = args.to_vec();
    if !args
        .iter()
        .any(|a| a == "--path" || a.starts_with("--path="))
    {
        out.push(format!("--path={}", layout.core.display()));
    }
    if layout.multisite != Multisite::No
        && !args.iter().any(|a| a == "--url" || a.starts_with("--url="))
    {
        out.push(format!("--url={url}"));
    }
    out
}

/// A pure-Rust `host` out of a URL (`https://a.test:8443/x` -> `a.test`).
pub fn host_of(url: &str) -> &str {
    let s = url.split_once("://").map_or(url, |(_, r)| r);
    s.split(['/', ':', '?']).next().unwrap_or(s)
}

/// The static files a browser must never be handed from a WordPress tree: logs,
/// backups and SQL dumps, wherever they sit under the docroot (`wp db export`
/// with no file name writes into it). Decided on the file that resolved, not on
/// the URL, so `/./wp-content/debug.log` and `/shop/wp-content/debug.log` count.
pub fn is_private_file(file: &Path) -> bool {
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    [".log", ".bak", ".sql", ".sql.gz", ".orig", ".swp"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// Subdirectory multisite: `/sub/wp-admin/x.php` -> `/wp-admin/x.php`. Returns
/// the rewritten path when its first segment is a sub-site prefix in front of a
/// core directory or a root PHP file that exists under `docroot`.
pub fn strip_subsite_prefix(docroot: &Path, url_path: &str) -> Option<String> {
    let rest = url_path.strip_prefix('/')?;
    let (first, tail) = rest.split_once('/')?;
    if first.is_empty() || first.starts_with("wp-") || first.contains('.') {
        return None;
    }
    let core = tail.starts_with("wp-admin/")
        || tail.starts_with("wp-includes/")
        || tail.starts_with("wp-content/")
        || (tail.starts_with("wp-") && tail.ends_with(".php") && !tail.contains('/'))
        || tail == "xmlrpc.php"
        || tail == "wp-admin";
    let rewritten = format!("/{tail}");
    (core && docroot.join(tail).exists()).then_some(rewritten)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdk-wp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn touch(d: &Path, f: &str, body: &str) {
        let p = d.join(f);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn detects_classic_bedrock_subfolder_and_multisite() {
        let d = tmp("classic");
        assert!(detect(&d).is_none());
        touch(
            &d,
            "wp-config.php",
            "<?php\ndefine( 'MULTISITE', true );\ndefine( 'SUBDOMAIN_INSTALL', true );\n",
        );
        let l = detect(&d).unwrap();
        assert_eq!(
            (l.docroot.clone(), l.bedrock, l.multisite),
            (d.clone(), false, Multisite::Subdomain)
        );
        assert_eq!(l.content, d.join("wp-content"));
        assert_eq!(l.stack().as_deref(), Some("Multisite (subdomains)"));

        let b = tmp("bedrock");
        touch(&b, "web/wp/wp-load.php", "<?php");
        touch(&b, "web/wp-config.php", "<?php");
        touch(&b, "web/index.php", "<?php");
        let l = detect(&b).unwrap();
        assert_eq!(
            (
                l.docroot.clone(),
                l.core.clone(),
                l.content.clone(),
                l.bedrock
            ),
            (b.join("web"), b.join("web/wp"), b.join("web/app"), true)
        );
        assert_eq!(l.stack().as_deref(), Some("Bedrock"));

        let s = tmp("sub");
        touch(&s, "wordpress/wp-load.php", "<?php");
        touch(&s, "composer.json", "{}");
        assert_eq!(detect(&s).unwrap().docroot, s.join("wordpress"));

        let m = tmp("subdir");
        touch(&m, "wp-config.php", "<?php\ndefine('MULTISITE', true);\ndefine('SUBDOMAIN_INSTALL', false);\n// define('SUBDOMAIN_INSTALL', true);\n");
        assert_eq!(detect(&m).unwrap().multisite, Multisite::Subdirectory);
    }

    const CFG: &str = "<?php\ndefine( 'DB_NAME', 'old' );\ndefine( 'DB_HOST', 'localhost' );\n// define( 'WP_DEBUG', true );\ndefine( 'WP_DEBUG', false );\n\n/* That's all, stop editing! Happy publishing. */\nrequire_once ABSPATH . 'wp-settings.php';\n";

    fn defs() -> Vec<(String, String)> {
        vec![
            ("DB_NAME".into(), "demo".into()),
            ("WP_DEBUG".into(), "true".into()),
            ("WP_HOME".into(), "https://a.test".into()),
        ]
    }

    #[test]
    fn block_replaces_defines_is_idempotent_and_reversible() {
        let once = apply_block(CFG, &defs()).unwrap();
        assert!(once.contains("define( 'DB_NAME', 'demo' );"));
        assert!(
            once.contains("define( 'WP_DEBUG', true );"),
            "bools are bare"
        );
        assert!(once.contains("// [paddock] define( 'DB_NAME', 'old' );"));
        assert!(
            once.contains("// define( 'WP_DEBUG', true );\n"),
            "an already-commented line is left alone"
        );
        assert!(
            once.contains("define( 'DB_HOST', 'localhost' );\n"),
            "unmanaged constants untouched"
        );
        assert!(once.find("BEGIN Paddock").unwrap() < once.find("stop editing").unwrap());
        assert_eq!(apply_block(&once, &defs()).unwrap(), once);
        // another wire target adds to the block and a repeated constant takes the new value
        let more = apply_block(
            &once,
            &[
                ("DB_NAME".into(), "other".into()),
                ("DB_HOST".into(), "127.0.0.1:3306".into()),
            ],
        )
        .unwrap();
        assert_eq!(
            block_defines(&more),
            vec![
                ("DB_NAME".into(), "other".into()),
                ("WP_DEBUG".into(), "true".into()),
                ("WP_HOME".into(), "https://a.test".into()),
                ("DB_HOST".into(), "127.0.0.1:3306".into())
            ]
        );
        assert_eq!(
            remove_block(&more),
            CFG,
            "and one --remove undoes all of it"
        );
        assert_eq!(remove_block(&once), CFG);
        assert!(has_block(&once) && !has_block(CFG));
        assert_eq!(
            define_value(&once, "DB_NAME").as_deref(),
            Some("demo"),
            "the disabled original is a comment"
        );
    }

    #[test]
    fn block_refuses_multiline_defines_and_files_with_no_anchor() {
        let multi =
            "<?php\ndefine( 'DB_NAME',\n 'x' );\nrequire_once ABSPATH . 'wp-settings.php';\n";
        assert!(apply_block(multi, &defs())
            .unwrap_err()
            .contains("several lines"));
        assert!(apply_block("<?php\necho 1;\n", &defs())
            .unwrap_err()
            .contains("no `That's all"));
        let crlf = "<?php\r\nrequire_once ABSPATH . 'wp-settings.php';\r\n";
        let r = apply_block(crlf, &defs()).unwrap();
        assert!(r.contains("\r\n") && !r.replace("\r\n", "").contains('\n'));
        assert_eq!(remove_block(&r), crlf);
    }

    #[test]
    fn values_are_php_escaped() {
        let r = apply_block(
            "<?php\nrequire_once ABSPATH . 'wp-settings.php';\n",
            &[("DB_PASSWORD".into(), "it's\\x".into())],
        )
        .unwrap();
        assert!(r.contains(r"define( 'DB_PASSWORD', 'it\'s\\x' );"));
    }

    #[test]
    fn mu_plugin_installs_removes_and_never_touches_foreign_files() {
        let d = tmp("mu");
        touch(&d, "wp-config.php", "<?php");
        let l = detect(&d).unwrap();
        let p = install_mu_plugin(&l, "blog", 1025).unwrap();
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(
            body.contains("$m->Port = 1025;")
                && body.contains("$m->Username = 'blog';")
                && body.contains("X_FORWARDED_PROTO")
        );
        assert!(remove_mu_plugin(&l) && !p.exists());
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "<?php // mine").unwrap();
        assert!(install_mu_plugin(&l, "blog", 1025).is_err());
        assert!(!remove_mu_plugin(&l) && p.exists());
        // php -l the real thing when php exists
        if let Ok(php) = which_php() {
            std::fs::write(&p, mu_plugin("blog", 1025)).unwrap();
            let out = std::process::Command::new(php)
                .arg("-l")
                .arg(&p)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }

    fn which_php() -> Result<PathBuf, ()> {
        [
            "/opt/homebrew/bin/php",
            "/usr/local/bin/php",
            "/usr/bin/php",
        ]
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_file())
        .ok_or(())
    }

    #[test]
    fn wp_args_add_path_and_url_once() {
        let d = tmp("args");
        touch(&d, "wp-config.php", "<?php\ndefine('MULTISITE', true);\n");
        let l = detect(&d).unwrap();
        let a = wp_args(
            &l,
            "https://a.test",
            &["option".into(), "get".into(), "home".into()],
        );
        assert_eq!(a[3], format!("--path={}", d.display()));
        assert_eq!(a[4], "--url=https://a.test");
        let b = wp_args(
            &l,
            "https://a.test",
            &["--path=/x".into(), "--url=https://b.a.test".into()],
        );
        assert_eq!(b.len(), 2);
        assert_eq!(host_of("https://a.test:8443/x"), "a.test");
    }

    #[test]
    fn private_files_and_subsite_prefixes() {
        assert!(is_private_file(Path::new("/s/wp-content/debug.log")));
        assert!(is_private_file(Path::new("/s/wp-content/uploads/dump.SQL")));
        assert!(is_private_file(Path::new("/s/wp-config.php.bak")));
        assert!(is_private_file(Path::new("/s/demo-2026-12-05.sql.gz")));
        assert!(!is_private_file(Path::new("/s/wp-content/uploads/a.jpg")));
        assert!(!is_private_file(Path::new("/s/wp-config.php")));
        let d = tmp("prefix");
        touch(&d, "wp-admin/load-styles.php", "<?php");
        touch(&d, "wp-content/themes/x/s.css", "");
        touch(&d, "wp-login.php", "<?php");
        assert_eq!(
            strip_subsite_prefix(&d, "/shop/wp-admin/load-styles.php").as_deref(),
            Some("/wp-admin/load-styles.php")
        );
        assert_eq!(
            strip_subsite_prefix(&d, "/shop/wp-content/themes/x/s.css").as_deref(),
            Some("/wp-content/themes/x/s.css")
        );
        assert_eq!(
            strip_subsite_prefix(&d, "/shop/wp-login.php").as_deref(),
            Some("/wp-login.php")
        );
        assert_eq!(strip_subsite_prefix(&d, "/shop/some-post/"), None);
        assert_eq!(strip_subsite_prefix(&d, "/wp-admin/x.php"), None);
    }
}
