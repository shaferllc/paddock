use std::{env, fs, path::PathBuf};

/// `bundle.externalBin` makes tauri-build demand paddock/paddockd/paddock-helper at compile time.
/// Debug builds and `cargo check` don't need real ones, so drop empty placeholders;
/// release builds must have run scripts/stage-binaries.sh (the beforeBuildCommand does).
fn main() {
    let triple = env::var("TARGET").unwrap_or_default();
    let ext = if triple.contains("windows") { ".exe" } else { "" };
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("binaries");
    let release = env::var("PROFILE").map(|p| p == "release").unwrap_or(false);
    for name in ["paddock", "paddockd", "paddock-helper"] {
        let p = dir.join(format!("{name}-{triple}{ext}"));
        if p.exists() {
            continue;
        }
        if release {
            panic!("{} is missing; run app/scripts/stage-binaries.sh first", p.display());
        }
        fs::create_dir_all(&dir).ok();
        fs::write(&p, b"").ok();
        println!("cargo:warning=placeholder {} (run scripts/stage-binaries.sh for a real one)", p.display());
    }
    println!("cargo:rerun-if-changed=binaries");
    tauri_build::build()
}
