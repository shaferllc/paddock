//! End-to-end `paddock wire` against a scratch home. No daemon is running, so
//! only daemon-free targets (mail) are planned; the .env editing is the point.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pdk-wire-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join(".paddock")).unwrap();
    d
}

fn paddock(home: &Path, args: &[&str]) -> (String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_paddock"))
        .args(["--config-dir", home.to_str().unwrap()])
        .args(args)
        .env("HOME", home)
        .env("PADDOCK_NO_UPDATE_CHECK", "1")
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        out.status.success(),
    )
}

#[test]
fn dry_run_then_apply_preserves_everything_else() {
    let home = scratch("apply");
    let proj = home.join("blog");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("composer.json"),
        r#"{"require":{"laravel/framework":"^12"}}"#,
    )
    .unwrap();
    let original = "# keep me\r\nAPP_NAME=\"My Blog\"\r\nexport MAIL_MAILER=log # was log\r\nDB_PASSWORD=hunter2\r\n";
    std::fs::write(proj.join(".env"), original).unwrap();
    std::fs::write(
        home.join(".paddock/config.toml"),
        format!("[links.blog]\npath = \"{}\"\n", proj.display()),
    )
    .unwrap();

    // Dry run changes nothing and says so.
    let (out, ok) = paddock(&home, &["wire", "blog", "mail"]);
    assert!(ok, "{out}");
    assert!(out.contains("Dry run"), "{out}");
    assert_eq!(
        std::fs::read_to_string(proj.join(".env")).unwrap(),
        original
    );
    assert!(!proj.join(".env.paddock.bak").exists());

    let (out, ok) = paddock(&home, &["wire", "blog", "mail", "--apply"]);
    assert!(ok, "{out}");
    let now = std::fs::read_to_string(proj.join(".env")).unwrap();
    assert!(now
        .starts_with("# keep me\r\nAPP_NAME=\"My Blog\"\r\nexport MAIL_MAILER=smtp # was log\r\n"));
    assert!(now.contains("DB_PASSWORD=hunter2\r\n"));
    assert!(now.contains("MAIL_USERNAME=blog\r\n"));
    assert!(
        !now.replace("\r\n", "").contains('\n'),
        "mixed line endings"
    );
    assert_eq!(
        std::fs::read_to_string(proj.join(".env.paddock.bak")).unwrap(),
        original
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(proj.join(".env.paddock.bak"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Idempotent: nothing left to do.
    let (out, _) = paddock(&home, &["wire", "blog", "mail"]);
    assert!(out.contains("Already wired"), "{out}");

    // JSON never carries secret values.
    let (out, ok) = paddock(&home, &["--json", "wire", "blog", "database"]);
    assert!(ok);
    assert!(!out.contains("hunter2"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn wordpress_apply_writes_a_reversible_block_and_never_creates_an_env_file() {
    let home = scratch("wp");
    let proj = home.join("wp");
    std::fs::create_dir_all(&proj).unwrap();
    let cfg = "<?php\ndefine( 'WP_DEBUG', false );\n/* That's all, stop editing! */\nrequire_once ABSPATH . 'wp-settings.php';\n";
    std::fs::write(proj.join("wp-config.php"), cfg).unwrap();
    std::fs::write(
        home.join(".paddock/config.toml"),
        format!("[links.wp]\npath = \"{}\"\n", proj.display()),
    )
    .unwrap();
    // Dry run changes nothing.
    let (out, ok) = paddock(&home, &["wire", "wp", "wordpress"]);
    assert!(ok && out.contains("Would write to"), "{out}");
    assert_eq!(
        std::fs::read_to_string(proj.join("wp-config.php")).unwrap(),
        cfg
    );
    // Apply (no daemon: the scheduler step warns instead of failing).
    let (out, ok) = paddock(&home, &["wire", "wp", "wordpress", "--apply"]);
    assert!(ok && out.contains("WARNING"), "{out}");
    let now = std::fs::read_to_string(proj.join("wp-config.php")).unwrap();
    assert!(
        now.contains("define( 'WP_DEBUG', true );")
            && now.contains("// [paddock] define( 'WP_DEBUG', false );"),
        "{now}"
    );
    assert!(!proj.join(".env").exists());
    assert!(
        !proj.join("wp-config.php.paddock.bak").exists() && !proj.join(".env.paddock.bak").exists()
    );
    assert!(home
        .join(".paddock/state/wire-backups/wp-wp-config.php.bak")
        .exists());
    let (_, ok) = paddock(&home, &["wire", "wp", "mail", "--apply"]);
    assert!(ok);
    assert!(proj.join("wp-content/mu-plugins/paddock.php").exists());
    let (_, ok) = paddock(&home, &["wire", "wp", "wordpress", "--remove"]);
    assert!(ok);
    assert_eq!(
        std::fs::read_to_string(proj.join("wp-config.php")).unwrap(),
        cfg
    );
    assert!(!proj.join("wp-content/mu-plugins/paddock.php").exists());
    // A config with nowhere to insert is refused and left alone.
    std::fs::write(proj.join("wp-config.php"), "<?php\necho 1;\n").unwrap();
    let (_, ok) = paddock(&home, &["wire", "wp", "wordpress", "--apply"]);
    assert!(!ok);
    assert_eq!(
        std::fs::read_to_string(proj.join("wp-config.php")).unwrap(),
        "<?php\necho 1;\n"
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn changelog_and_update_work_offline() {
    let home = scratch("upd");
    let (out, ok) = paddock(&home, &["changelog", "--since", "0.5.2"]);
    assert!(
        ok && out.contains("Unreleased") && out.contains("0.5.3"),
        "{out}"
    );
    assert!(!out.contains("0.5.2 ("));
    let (out, ok) = paddock(&home, &["update", "check"]);
    assert!(ok && out.contains("disabled"), "{out}");
    let (_, ok) = paddock(&home, &["update", "channel", "beta"]);
    assert!(ok);
    let (out, _) = paddock(&home, &["update", "channel"]);
    assert!(out.contains("beta"));
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn sms_target_previews_then_applies_with_backup() {
    let home = scratch("sms");
    let proj = home.join("clinic");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        proj.join("composer.json"),
        r#"{"require":{"laravel/framework":"^12"}}"#,
    )
    .unwrap();
    let original = "APP_NAME=Clinic\nTWILIO_AUTH_TOKEN=real-token\n";
    std::fs::write(proj.join(".env"), original).unwrap();
    std::fs::write(
        home.join(".paddock/config.toml"),
        format!("[links.clinic]\npath = \"{}\"\n", proj.display()),
    )
    .unwrap();

    let (out, ok) = paddock(&home, &["wire", "clinic", "sms"]);
    assert!(ok, "{out}");
    assert!(
        out.contains("Dry run") && out.contains("PADDOCK_SMS_URL"),
        "{out}"
    );
    assert!(
        out.contains("Twilio\\Http\\CurlClient"),
        "snippet missing: {out}"
    );
    assert!(!out.contains("real-token"));
    assert_eq!(
        std::fs::read_to_string(proj.join(".env")).unwrap(),
        original
    );

    let (_, ok) = paddock(&home, &["wire", "clinic", "sms", "--apply"]);
    assert!(ok);
    let now = std::fs::read_to_string(proj.join(".env")).unwrap();
    assert!(now.contains("PADDOCK_SMS_URL=http://127.0.0.1:"), "{now}");
    assert!(now.contains("TWILIO_AUTH_TOKEN=real-token\n"));
    assert!(now.contains("VONAGE_KEY=paddock"));
    assert_eq!(
        std::fs::read_to_string(proj.join(".env.paddock.bak")).unwrap(),
        original
    );
    let _ = std::fs::remove_dir_all(&home);
}
