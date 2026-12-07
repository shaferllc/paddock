//! Install plans for the runtimes whose vendors publish a checksum next to
//! each build: Python (python-build-standalone), Bun, Deno and Java (Temurin,
//! through the Adoptium API). Same contract as the plans in [`crate::runtimes`]:
//! a listing in, a [`Plan`] out, with the vendor's own published sha256, and
//! nothing fetched here (the caller owns the [`crate::runtimes::Fetcher`]).
//!
//!
//! Also here: .NET (Microsoft's release-metadata JSON, which publishes sha512
//! only, so the plan carries a sha512; the `dotnet-install` script is never
//! run) and Elixir with its Erlang/OTP (Elixir's precompiled zip, checksummed
//! by the release's `.sha256sum`, plus a macOS Erlang/OTP tarball from
//! erlef/otp_builds, checksummed by GitHub's asset digest).

use serde::Deserialize;

use crate::error::{CoreError, Result};
use crate::runtimes::{
    allowed_host, hex64, matches_line, normalize, valid_version, version_key, Extra, Fetcher, Kind,
    Lang, Plan, Platform,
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
        sha512: None,
        extra: None,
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
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    /// `sha256:<hex>`, which GitHub computes for every release asset.
    #[serde(default)]
    digest: Option<String>,
}

fn asset_sha256(a: &GhAsset) -> Option<String> {
    hex64(a.digest.as_deref()?.strip_prefix("sha256:")?)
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
        sha512: None,
        extra: None,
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
        sha512: None,
        extra: None,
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
        sha512: None,
        extra: None,
    })
}

// ---- .NET: Microsoft's release metadata ---------------------------------------------

pub const DOTNET_INDEX_URL: &str =
    "https://builds.dotnet.microsoft.com/dotnet/release-metadata/releases-index.json";

#[derive(Deserialize)]
struct DIndex {
    #[serde(rename = "releases-index")]
    releases_index: Vec<DChannel>,
}
#[derive(Deserialize)]
struct DChannel {
    #[serde(rename = "channel-version")]
    channel: String,
    #[serde(rename = "latest-sdk", default)]
    latest_sdk: String,
    #[serde(rename = "releases.json", default)]
    releases_json: String,
}
#[derive(Deserialize)]
struct DReleases {
    releases: Vec<DRelease>,
}
#[derive(Deserialize)]
struct DRelease {
    #[serde(default)]
    sdk: Option<DSdk>,
    #[serde(default)]
    sdks: Vec<DSdk>,
}
#[derive(Deserialize)]
struct DSdk {
    #[serde(default)]
    version: String,
    #[serde(default)]
    files: Vec<DFile>,
}
#[derive(Deserialize)]
struct DFile {
    name: String,
    url: String,
    #[serde(default)]
    hash: String,
}

/// `9.0.321`: three numbers, no preview suffix.
fn plain_version(v: &str) -> bool {
    let p: Vec<&str> = v.split('.').collect();
    p.len() == 3
        && p.iter()
            .all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
}

fn dotnet_channels(index: &str) -> Result<Vec<DChannel>> {
    let mut i: DIndex = serde_json::from_str(index)?;
    i.releases_index
        .sort_by(|a, b| version_key(&b.channel).cmp(&version_key(&a.channel)));
    Ok(i.releases_index)
}

/// The newest SDK of each channel (`11.0.100`, `10.0.404`, ...), newest first.
pub fn dotnet_versions(index: &str) -> Result<Vec<String>> {
    Ok(dotnet_channels(index)?
        .into_iter()
        .map(|c| c.latest_sdk)
        .filter(|v| plain_version(v))
        .collect())
}

/// The `releases.json` URL of the channel `version` lives in (`9.0.300` and
/// `9.0` -> 9.0; `9` -> the newest 9.x; `latest` -> the newest channel).
pub fn dotnet_channel_url(index: &str, version: &str) -> Result<String> {
    let want = normalize(version);
    let chans = dotnet_channels(index)?;
    let parts: Vec<&str> = want.split('.').collect();
    let hit = match want.as_str() {
        "latest" | "stable" | "lts" => chans.iter().find(|c| plain_version(&c.latest_sdk)),
        _ if parts.len() >= 2 => {
            let ch = format!("{}.{}", parts[0], parts[1]);
            chans.iter().find(|c| c.channel == ch)
        }
        _ => chans
            .iter()
            .find(|c| c.channel.split('.').next() == parts.first().copied()),
    };
    hit.map(|c| c.releases_json.clone())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| msg(format!("Microsoft lists no .NET {version}")))
}

/// `osx-arm64`, `linux-x64`...
fn dotnet_rid(p: Platform) -> Result<String> {
    let os = match p.os {
        "macos" => "osx",
        "linux" => "linux",
        _ => return Err(msg("managed .NET installs support macOS and Linux")),
    };
    let arch = match p.arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return Err(msg("managed .NET installs support x86_64 and aarch64")),
    };
    Ok(format!("{os}-{arch}"))
}

fn hex128(s: &str) -> Option<String> {
    let s = s.trim().to_lowercase();
    (s.len() == 128 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s)
}

/// Plan the newest SDK matching `version` out of one channel's `releases.json`,
/// with the **sha512** Microsoft publishes for its tarball.
pub fn dotnet_plan(releases: &str, version: &str, platform: Platform) -> Result<Plan> {
    let want = normalize(version);
    let any = matches!(want.as_str(), "latest" | "stable" | "lts");
    let rid = dotnet_rid(platform)?;
    let file = format!("dotnet-sdk-{rid}.tar.gz");
    let docs: DReleases = serde_json::from_str(releases)?;
    let sdk = docs
        .releases
        .into_iter()
        .flat_map(|r| r.sdk.into_iter().chain(r.sdks))
        .filter(|s| plain_version(&s.version))
        .filter(|s| any || matches_line(&s.version, &want))
        .max_by_key(|s| version_key(&s.version))
        .ok_or_else(|| msg(format!("Microsoft lists no .NET SDK {version}")))?;
    let f = sdk
        .files
        .iter()
        .find(|f| f.name == file)
        .ok_or_else(|| msg(format!("Microsoft has no {file} for SDK {}", sdk.version)))?;
    let sha512 = hex128(&f.hash).ok_or_else(|| msg("Microsoft gave no usable sha512"))?;
    Ok(Plan {
        lang: Lang::Dotnet,
        version: sdk.version,
        url: f.url.clone(),
        sha256: String::new(),
        kind: Kind::Dotnet,
        triple: None,
        sha512: Some(sha512),
        extra: None,
    })
}

pub fn dotnet_plan_for(version: &str, platform: Platform, fetcher: &dyn Fetcher) -> Result<Plan> {
    let index = fetcher.text(DOTNET_INDEX_URL)?;
    let url = dotnet_channel_url(&index, version)?;
    // The index is not trusted to send us somewhere else.
    if !allowed_host(Lang::Dotnet, &url) {
        return Err(msg(format!("refusing to read {url}")));
    }
    dotnet_plan(&fetcher.text(&url)?, version, platform)
}

// ---- Elixir + Erlang/OTP -----------------------------------------------------------

pub const ELIXIR_LIST_URL: &str =
    "https://api.github.com/repos/elixir-lang/elixir/releases?per_page=100";

fn otp_list_url(page: u32) -> String {
    format!("https://api.github.com/repos/erlef/otp_builds/releases?per_page=100&page={page}")
}

/// One Elixir release: which OTP majors it has a precompiled zip for, and the
/// checksum GitHub holds for each zip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElixirRelease {
    pub version: String,
    /// OTP majors with an `elixir-otp-<n>.zip`, newest first.
    pub majors: Vec<u32>,
    /// Majors whose zip has a `.sha256sum` asset beside it.
    sums: Vec<u32>,
    digests: Vec<(u32, String)>,
}

/// Resolve `version` (`1.18`, `latest`...) in the releases listing.
pub fn elixir_release(json: &str, version: &str) -> Result<ElixirRelease> {
    let exact = gh_resolve(json, "v", "Elixir", version)?;
    let rels: Vec<GhRelease> = serde_json::from_str(json)?;
    let rel = rels
        .into_iter()
        .find(|r| r.tag_name == format!("v{exact}"))
        .ok_or_else(|| msg("GitHub lists no such Elixir release"))?;
    let (mut majors, mut sums, mut digests) = (vec![], vec![], vec![]);
    for a in &rel.assets {
        let Some(rest) = a.name.strip_prefix("elixir-otp-") else {
            continue;
        };
        if let Some(n) = rest
            .strip_suffix(".zip")
            .and_then(|n| n.parse::<u32>().ok())
        {
            majors.push(n);
            if let Some(d) = asset_sha256(a) {
                digests.push((n, d));
            }
        } else if let Some(n) = rest
            .strip_suffix(".zip.sha256sum")
            .and_then(|n| n.parse::<u32>().ok())
        {
            sums.push(n);
        }
    }
    majors.sort_unstable_by(|a, b| b.cmp(a));
    Ok(ElixirRelease {
        version: exact,
        majors,
        sums,
        digests,
    })
}

fn otp_arch(p: Platform) -> Result<&'static str> {
    if p.os != "macos" {
        return Err(msg(
            "managed Elixir installs support macOS: the Erlang/OTP builds (erlef/otp_builds) are macOS only",
        ));
    }
    match p.arch {
        "aarch64" => Ok("arm64"),
        "x86_64" => Ok("amd64"),
        _ => Err(msg("managed Elixir installs support x86_64 and aarch64")),
    }
}

/// The newest `OTP-<major>.x` build for `platform` in an erlef/otp_builds
/// listing: `(version, sha256)`.
pub fn otp_pick(json: &str, major: u32, platform: Platform) -> Result<Option<(String, String)>> {
    let arch = otp_arch(platform)?;
    let rels: Vec<GhRelease> = serde_json::from_str(json)?;
    Ok(rels
        .iter()
        .filter(|r| !r.prerelease && !r.draft)
        .filter_map(|r| {
            let v = r.tag_name.strip_prefix("OTP-")?;
            let numeric = !v.is_empty()
                && v.split('.')
                    .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
            if !numeric || v.split('.').next()?.parse::<u32>().ok()? != major {
                return None;
            }
            let want = format!("OTP-{v}-macos-{arch}.tar.gz");
            let sha = r
                .assets
                .iter()
                .find(|a| a.name == want)
                .and_then(asset_sha256)?;
            Some((v.to_string(), sha))
        })
        .max_by_key(|(v, _)| version_key(v)))
}

/// Put the Elixir release, a chosen OTP major and its Erlang build together.
/// `sums` is the text of the zip's `.sha256sum` asset when the release has one.
pub fn elixir_build(
    rel: &ElixirRelease,
    major: u32,
    sums: Option<&str>,
    otp: (String, String),
    platform: Platform,
) -> Result<Plan> {
    let arch = otp_arch(platform)?;
    let sha256 = match sums {
        Some(t) => t.split_whitespace().next().and_then(hex64),
        None => rel
            .digests
            .iter()
            .find(|d| d.0 == major)
            .map(|d| d.1.clone()),
    }
    .ok_or_else(|| msg("GitHub has no usable sha256 for that Elixir build"))?;
    let (otp_version, otp_sha) = otp;
    Ok(Plan {
        lang: Lang::Elixir,
        version: rel.version.clone(),
        url: format!(
            "https://github.com/elixir-lang/elixir/releases/download/v{}/elixir-otp-{major}.zip",
            rel.version
        ),
        sha256,
        kind: Kind::Elixir,
        triple: None,
        sha512: None,
        extra: Some(Extra {
            url: format!(
                "https://github.com/erlef/otp_builds/releases/download/OTP-{otp_version}/OTP-{otp_version}-macos-{arch}.tar.gz"
            ),
            sha256: otp_sha,
            dir: "otp",
            version: otp_version,
        }),
    })
}

pub fn elixir_plan_for(version: &str, platform: Platform, fetcher: &dyn Fetcher) -> Result<Plan> {
    otp_arch(platform)?;
    let rel = elixir_release(&fetcher.text(ELIXIR_LIST_URL)?, version)?;
    // The newest OTP major both Elixir and erlef publish for. erlef lists
    // newest first, but old branches are patched later, so look a few pages.
    let mut best: Option<(u32, (String, String))> = None;
    for page in 1..=4 {
        let json = fetcher.text(&otp_list_url(page))?;
        for &m in &rel.majors {
            if let Some(hit) = otp_pick(&json, m, platform)? {
                let better = best.as_ref().is_none_or(|b| {
                    m > b.0 || (m == b.0 && version_key(&hit.0) > version_key(&b.1 .0))
                });
                if better {
                    best = Some((m, hit));
                }
            }
        }
        if best
            .as_ref()
            .is_some_and(|b| Some(&b.0) == rel.majors.first())
        {
            break;
        }
    }
    let (major, otp) = best.ok_or_else(|| {
        msg(format!(
            "no Erlang/OTP build for Elixir {} (it ships for OTP {:?})",
            rel.version, rel.majors
        ))
    })?;
    let sums = if rel.sums.contains(&major) {
        Some(fetcher.text(&format!(
            "https://github.com/elixir-lang/elixir/releases/download/v{}/elixir-otp-{major}.zip.sha256sum",
            rel.version
        ))?)
    } else {
        None
    };
    elixir_build(&rel, major, sums.as_deref(), otp, platform)
}
