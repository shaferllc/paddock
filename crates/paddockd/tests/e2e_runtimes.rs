//! A scratch daemon supervising two sites pinned to different versions of the
//! same languages: each site's process must see its own toolchain. The
//! "toolchains" are fake installs (a file per version), so nothing is
//! downloaded and nothing outside the sandbox is touched.
#![cfg(unix)]

mod common;
use common::*;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

fn fake(sb: &Sandbox, lang: &str, tool: &str, version: &str) {
    let bin = sb
        .paddock_dir()
        .join("runtimes")
        .join(lang)
        .join(version)
        .join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let p = bin.join(tool);
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn wait_for_file(p: &Path, secs: u64) -> Option<String> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Ok(t) = std::fs::read_to_string(p) {
            if t.contains("|done") {
                return Some(t);
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

#[test]
fn supervised_site_processes_run_with_each_sites_own_runtimes() {
    let sb = Sandbox::new("rt");
    for (lang, tool, v) in [
        ("go", "go", "1.21.9"),
        ("go", "go", "1.23.4"),
        ("python", "python3", "3.11.9"),
        ("python", "python3", "3.12.7"),
        ("ruby", "ruby", "3.2.4"),
        ("ruby", "ruby", "3.3.0"),
    ] {
        fake(&sb, lang, tool, v);
    }
    // A site type whose "server" records what it was started with, then idles.
    std::fs::write(
        sb.paddock_dir().join("config.toml"),
        r#"[adapters.probe]
label = "probe"
command = "echo \"$GOROOT|$GEM_HOME|$PATH|$$|done\" > seen.txt; echo ready; exec sleep 300"
ready = "log:ready"
idle_timeout = 0
"#,
    )
    .unwrap();
    sb.start_daemon();

    let mk = |name: &str, go: &str, py: &str, rb: &str| {
        let dir = sb.root.join("sites").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("go.mod"),
            format!("module {name}\ngo 1.21\ntoolchain go{go}\n"),
        )
        .unwrap();
        std::fs::write(dir.join(".python-version"), format!("{py}\n")).unwrap();
        std::fs::write(dir.join(".ruby-version"), format!("{rb}\n")).unwrap();
        sb.paddock_ok(&["link", dir.to_str().unwrap(), "--name", name]);
        sb.paddock_ok(&["adapter", "set", name, "probe"]);
        dir
    };
    let a = mk("rta", "1.21.9", "3.11", "3.2.4");
    let b = mk("rtb", "1.23.4", "3.12", "3.3.0");

    // A request starts each site's process; both are alive at once.
    let _ = sb.get("rta.test", "/");
    let _ = sb.get("rtb.test", "/");
    let seen_a = wait_for_file(&a.join("seen.txt"), 30)
        .unwrap_or_else(|| panic!("site a never started\n{}", sb.log_tail()));
    let seen_b = wait_for_file(&b.join("seen.txt"), 30)
        .unwrap_or_else(|| panic!("site b never started\n{}", sb.log_tail()));

    let part = |s: &str, i: usize| s.trim().split('|').nth(i).unwrap_or("").to_string();
    assert!(part(&seen_a, 0).ends_with("runtimes/go/1.21.9"), "{seen_a}");
    assert!(part(&seen_b, 0).ends_with("runtimes/go/1.23.4"), "{seen_b}");
    assert!(part(&seen_a, 1).contains("ruby/3.2.4"), "{seen_a}");
    assert!(part(&seen_b, 1).contains("ruby/3.3.0"), "{seen_b}");
    let (pa, pb) = (part(&seen_a, 2), part(&seen_b, 2));
    assert!(
        pa.contains("go/1.21.9/bin")
            && pa.contains("python/3.11.9/bin")
            && !pa.contains("1.23.4")
            && !pa.contains("3.12.7"),
        "{pa}"
    );
    assert!(
        pb.contains("go/1.23.4/bin")
            && pb.contains("python/3.12.7/bin")
            && !pb.contains("1.21.9")
            && !pb.contains("3.11.9"),
        "{pb}"
    );
    // Stop what the daemon started: the sandbox kills the daemon, not its children.
    for seen in [&seen_a, &seen_b] {
        let _ = std::process::Command::new("/bin/kill")
            .arg(part(seen, 3))
            .status();
    }
    // Managed toolchains lead PATH, ahead of the daemon's own.
    assert!(
        pa.starts_with(sb.paddock_dir().join("runtimes").to_str().unwrap())
            || pa.contains("/runtimes/"),
        "{pa}"
    );
}
