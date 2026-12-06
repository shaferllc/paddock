//! Install plans for the runtimes whose vendors publish a checksum next to
//! each build: Python (python-build-standalone), Bun, Deno and Java (Temurin,
//! through the Adoptium API). Same contract as the plans in [`crate::runtimes`]:
//! a listing in, a [`Plan`] out, with the vendor's own published sha256, and
//! nothing fetched here (the caller owns the [`crate::runtimes::Fetcher`]).
//!
//! Not here, on purpose: .NET (its official route is the `dotnet-install`
//! script, a remote script we never run; the release manifests publish sha512
//! only) and Elixir/Erlang (no official prebuilt macOS archive with a
//! published checksum; a source build needs OpenSSL and autotools). Both are
//! documented in `docs/runtimes.md`.

use serde::Deserialize;

use crate::error::{CoreError, Result};
use crate::runtimes::{
    hex64, matches_line, normalize, valid_version, version_key, Kind, Lang, Plan, Platform,
};

fn msg(s: impl Into<String>) -> CoreError {
    CoreError::Message(s.into())
}

/// `tag` out of python-build-standalone's `latest-release.json`: eight digits,
/// nothing else, so it can be put in a URL as is.
pub const PYTHON_LATEST_URL: &str =
    "https://raw.githubusercontent.com/astral-sh/python-build-standalone/latest-release/latest-release.json";

pub fn python_tag(json: &str) -> Result<String> {
    #[derive(Deserialize)]
    struct L {
        tag: String,
    }
    let l: L = serde_json::from_str(json)?;
    if l.tag.len() == 8 && l.tag.chars().all(|c| c.is_ascii_digit()) {
        Ok(l.tag)
    } else {
        Err(msg("python-build-standalone gave an odd release tag"))
    }
}

pub fn python_sums_url(tag: &str) -> String {
    format!(
        "https://github.com/astral-sh/python-build-standalone/releases/download/{tag}/SHA256SUMS"
    )
}

/// `(version, file name, sha256)` of the plain `install_only` CPython builds
/// for `triple` in a `SHA256SUMS` listing. Free-threaded, stripped and debug
/// variants do not match.
fn python_entries(sums: &str, tag: &str, triple: &str) -> Vec<(String, String, String)> {
    let tail = format!("+{tag}-{triple}-install_only.tar.gz");
    let mut out: Vec<(String, String, String)> = sums
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (sha, name) = (it.next()?, it.next()?);
            let ver = name.strip_prefix("cpython-")?.strip_suffix(tail.as_str())?;
            let parts: Vec<&str> = ver.split('.').collect();
            let ok = parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
            ok.then(|| Some((ver.to_string(), name.to_string(), hex64(sha)?)))
                .flatten()
        })
        .collect();
    out.sort_by(|a, b| version_key(&b.0).cmp(&version_key(&a.0)));
    out
}

pub fn python_versions(sums: &str, tag: &str, platform: Platform) -> Vec<String> {
    match platform.rust_triple() {
        Some(t) => python_entries(sums, tag, &t)
            .into_iter()
            .map(|e| e.0)
            .collect(),
        None => vec![],
    }
}

/// Plan the CPython of `version` (`3.12` picks the newest 3.12.x).
pub fn python_plan(sums: &str, tag: &str, version: &str, platform: Platform) -> Result<Plan> {
    let triple = platform
        .rust_triple()
        .ok_or_else(|| msg("managed Python installs support macOS and Linux (x86_64, aarch64)"))?;
    let want = normalize(version);
    let (ver, name, sha) = python_entries(sums, tag, &triple)
        .into_iter()
        .find(|e| want == "latest" || want == "stable" || matches_line(&e.0, &want))
        .ok_or_else(|| {
            msg(format!(
                "python-build-standalone lists no Python {version} for {triple}"
            ))
        })?;
    Ok(Plan {
        lang: Lang::Python,
        version: ver,
        url: format!(
            "https://github.com/astral-sh/python-build-standalone/releases/download/{tag}/{}",
            name.replace('+', "%2B")
        ),
        sha256: sha,
        kind: Kind::Prebuilt,
        triple: Some(triple),
    })
}

// ---- GitHub-hosted single-binary tools ---------------------------------------

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
}

pub const BUN_LIST_URL: &str = "https://api.github.com/repos/oven-sh/bun/releases?per_page=60";
pub const DENO_LIST_URL: &str = "https://api.github.com/repos/denoland/deno/releases?per_page=60";

/// Release versions in a GitHub releases listing whose tags look like
/// `<prefix>1.2.3` (so `canary` and the like are dropped), newest first.
pub fn gh_versions(json: &str, prefix: &str) -> Result<Vec<String>> {
    let rel: Vec<GhRelease> = serde_json::from_str(json)?;
    let mut v: Vec<String> = rel
        .into_iter()
        .filter(|r| !r.prerelease && !r.draft)
        .filter_map(|r| r.tag_name.strip_prefix(prefix).map(str::to_string))
        .filter(|t| {
            let parts: Vec<&str> = t.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    v.sort_by(|a, b| version_key(b).cmp(&version_key(a)));
    v.dedup();
    Ok(v)
}

fn gh_resolve(json: &str, prefix: &str, what: &str, version: &str) -> Result<String> {
    let want = normalize(version);
    let all = gh_versions(json, prefix)?;
    match want.as_str() {
        "latest" | "stable" => all.first().cloned(),
        w => all.iter().find(|v| matches_line(v, w)).cloned(),
    }
    .ok_or_else(|| msg(format!("GitHub lists no {what} {version}")))
}

/// Bun's `bun-<os>-<arch>.zip` naming.
fn bun_target(p: Platform) -> Result<String> {
    let os = match p.os {
        "macos" => "darwin",
        "linux" => "linux",
        _ => return Err(msg("managed Bun installs support macOS and Linux")),
    };
    let arch = match p.arch {
        "aarch64" => "aarch64",
        "x86_64" => "x64",
        _ => return Err(msg("managed Bun installs support x86_64 and aarch64")),
    };
    Ok(format!("bun-{os}-{arch}"))
}

/// The exact Bun version for `version`, from the releases listing.
pub fn bun_resolve(json: &str, version: &str) -> Result<String> {
    gh_resolve(json, "bun-v", "Bun", version)
}

pub fn bun_sums_url(version: &str) -> String {
    format!("https://github.com/oven-sh/bun/releases/download/bun-v{version}/SHASUMS256.txt")
}

pub fn bun_plan(sums: &str, version: &str, platform: Platform) -> Result<Plan> {
    let target = bun_target(platform)?;
    let file = format!("{target}.zip");
    let sha = sums
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            Some((it.next()?, it.next()?))
        })
        .find(|(_, n)| *n == file)
        .and_then(|(h, _)| hex64(h))
        .ok_or_else(|| msg(format!("SHASUMS256.txt has no checksum for {file}")))?;
    Ok(Plan {
        lang: Lang::Bun,
        version: version.to_string(),
        url: format!("https://github.com/oven-sh/bun/releases/download/bun-v{version}/{file}"),
        sha256: sha,
        // `bun-darwin-aarch64/bun` inside the zip.
        kind: Kind::SingleBinary { strip: 1 },
        triple: None,
    })
}

pub fn deno_resolve(json: &str, version: &str) -> Result<String> {
    gh_resolve(json, "v", "Deno", version)
}

pub fn deno_file(version: &str, platform: Platform) -> Result<String> {
    let triple = platform
        .rust_triple()
        .ok_or_else(|| msg("managed Deno installs support macOS and Linux (x86_64, aarch64)"))?;
    let _ = version;
    Ok(format!("deno-{triple}.zip"))
}

/// Deno publishes `<file>.sha256sum` beside each archive.
pub fn deno_sum_url(version: &str, file: &str) -> String {
    format!("https://github.com/denoland/deno/releases/download/v{version}/{file}.sha256sum")
}

pub fn deno_plan(sum_text: &str, version: &str, platform: Platform) -> Result<Plan> {
    let file = deno_file(version, platform)?;
    let sha = sum_text
        .split_whitespace()
        .next()
        .and_then(hex64)
        .ok_or_else(|| msg("Deno's .sha256sum has no usable checksum"))?;
    Ok(Plan {
        lang: Lang::Deno,
        version: version.to_string(),
        url: format!("https://github.com/denoland/deno/releases/download/v{version}/{file}"),
        sha256: sha,
        // The zip holds just `deno`, no top directory.
        kind: Kind::SingleBinary { strip: 0 },
        triple: None,
    })
}

// ---- Java: Temurin through the Adoptium API ---------------------------------------

pub const ADOPTIUM_RELEASES_URL: &str = "https://api.adoptium.net/v3/info/available_releases";

/// Feature releases Adoptium builds, newest first (`["27", ..., "8"]`).
pub fn java_versions(json: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct A {
        available_releases: Vec<u32>,
    }
    let a: A = serde_json::from_str(json)?;
    let mut v = a.available_releases;
    v.sort_unstable_by(|x, y| y.cmp(x));
    Ok(v.into_iter().map(|n| n.to_string()).collect())
}

/// The feature release (major) a Java pin names: `21`, `21.0.5` -> 21; `1.8` -> 8.
pub fn java_major(version: &str) -> Result<u32> {
    let want = normalize(version);
    let mut parts = want.split('.');
    let first = parts.next().unwrap_or("");
    let n = if first == "1" {
        parts.next().unwrap_or("")
    } else {
        first
    };
    n.parse::<u32>()
        .ok()
        .filter(|n| (8..=99).contains(n))
        .ok_or_else(|| msg(format!("`{version}` is not a Java version")))
}

fn java_target(p: Platform) -> Result<(&'static str, &'static str)> {
    let os = match p.os {
        "macos" => "mac",
        "linux" => "linux",
        _ => return Err(msg("managed Java installs support macOS and Linux")),
    };
    let arch = match p.arch {
        "aarch64" => "aarch64",
        "x86_64" => "x64",
        _ => return Err(msg("managed Java installs support x86_64 and aarch64")),
    };
    Ok((os, arch))
}

/// The Adoptium query for the GA JDKs of one feature release on this host.
pub fn java_assets_url(major: u32, platform: Platform) -> Result<String> {
    let (os, arch) = java_target(platform)?;
    Ok(format!(
        "https://api.adoptium.net/v3/assets/feature_releases/{major}/ga?architecture={arch}&image_type=jdk&os={os}&jvm_impl=hotspot&vendor=eclipse&page_size=20&sort_order=DESC&heap_size=normal"
    ))
}

#[derive(Deserialize)]
struct JRelease {
    #[serde(default)]
    release_name: String,
    #[serde(default)]
    version_data: JVersionData,
    #[serde(default)]
    binaries: Vec<JBinary>,
}
#[derive(Deserialize, Default)]
struct JVersionData {
    #[serde(default)]
    semver: String,
}
#[derive(Deserialize)]
struct JBinary {
    #[serde(default)]
    image_type: String,
    #[serde(default)]
    package: Option<JPackage>,
}
#[derive(Deserialize)]
struct JPackage {
    name: String,
    link: String,
    checksum: String,
}

/// `jdk-21.0.13.1+2` -> `21.0.13.1`; Java 8's `jdk8u432-b06` has no such form,
/// so its semver (`8.0.432+6`) stands in.
fn java_version_of(r: &JRelease) -> Option<String> {
    let v = match r.release_name.strip_prefix("jdk-") {
        Some(rest) => rest.split('+').next()?.to_string(),
        None => r.version_data.semver.split('+').next()?.to_string(),
    };
    valid_version(&v).then_some(v)
}

/// Plan the newest Temurin JDK matching `version` out of a feature-release listing.
pub fn java_plan(json: &str, version: &str) -> Result<Plan> {
    let rel: Vec<JRelease> = serde_json::from_str(json)?;
    let want = normalize(version);
    let major = java_major(version)?.to_string();
    let hit = rel
        .iter()
        .filter_map(|r| Some((java_version_of(r)?, r)))
        .filter(|(v, _)| want == major || want == "latest" || matches_line(v, &want))
        .max_by_key(|(v, _)| version_key(v))
        .ok_or_else(|| msg(format!("Adoptium lists no Java {version}")))?;
    let pkg = hit
        .1
        .binaries
        .iter()
        .find(|b| b.image_type == "jdk")
        .and_then(|b| b.package.as_ref())
        .ok_or_else(|| msg("Adoptium has no JDK archive for this machine"))?;
    if !pkg.name.ends_with(".tar.gz") {
        return Err(msg("Adoptium offered an archive Paddock does not unpack"));
    }
    let sha256 = hex64(&pkg.checksum).ok_or_else(|| msg("Adoptium gave no usable sha256"))?;
    Ok(Plan {
        lang: Lang::Java,
        version: hit.0,
        url: pkg.link.clone(),
        sha256,
        kind: Kind::Prebuilt,
        triple: None,
    })
}
