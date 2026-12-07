//! Domain suffixes, per-site aliases and wildcard subdomains.
//!
//! Everything here is pure (no I/O, no privilege) so the daemon, the CLI and
//! the tests all share one definition of "what is a valid suffix", "how risky
//! is it", "which site does this host belong to" and "what would changing the
//! suffix rename".
//!
//! A *suffix* is what follows the site name: `test`, `localhost`, or a
//! multi-label one such as `home.arpa` or `dev.lan`. (The config key and the
//! older commands still call it a TLD.)

use std::collections::{BTreeMap, BTreeSet};

/// Why a suffix is (or is not) a good idea.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Reserved for local use (RFC 6761 / RFC 8375 / ICANN `.internal`).
    Safe,
    /// Allowed, with a note: not reserved, or known to misbehave (`.local`).
    Note,
    /// Real, browser-preloaded HSTS (`.dev`, `.app`): HTTPS is forced and the
    /// name may belong to someone else on the real internet.
    Hsts,
    /// A real public suffix you almost certainly do not control.
    Public,
}

use serde::{Deserialize, Serialize};

/// The verdict on a suffix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assessment {
    pub suffix: String,
    pub risk: Risk,
    /// The OS already resolves it to loopback (`localhost`): no DNS setup.
    pub native: bool,
    /// Adding it needs an explicit confirmation (`Hsts` and `Public`).
    pub needs_confirm: bool,
    /// One plain sentence a person can read.
    pub message: String,
}

/// Reserved last labels that are safe for local use.
const SAFE: &[&str] = &["test", "localhost", "internal", "example", "invalid"];

/// Labels commonly used on private networks: not reserved, not preloaded.
const PRIVATE_USE: &[&str] = &[
    "lan",
    "home",
    "corp",
    "intranet",
    "private",
    "localdomain",
    "box",
    "dev-local",
];

/// Browser-preloaded HSTS TLDs (Google registry). Every `https://` name under
/// these is forced to HTTPS, and `http://` never loads.
const HSTS_TLDS: &[&str] = &[
    "dev", "app", "page", "new", "day", "foo", "how", "soy", "ing", "meme", "nexus", "zip", "mov",
    "phd", "prof", "esq", "channel", "boo", "dad", "rsvp", "here",
];

/// Common public gTLDs. Every two-letter label is also treated as a ccTLD.
const PUBLIC_TLDS: &[&str] = &[
    "com",
    "net",
    "org",
    "edu",
    "gov",
    "mil",
    "int",
    "info",
    "biz",
    "name",
    "pro",
    "mobi",
    "io",
    "ai",
    "xyz",
    "online",
    "site",
    "tech",
    "store",
    "shop",
    "blog",
    "cloud",
    "club",
    "live",
    "link",
    "click",
    "top",
    "vip",
    "work",
    "world",
    "today",
    "email",
    "network",
    "systems",
    "software",
    "digital",
    "agency",
    "solutions",
    "services",
    "company",
    "global",
    "life",
    "space",
    "website",
    "pub",
    "social",
    "codes",
    "tools",
    "zone",
    "rocks",
    "ninja",
    "guru",
    "academy",
    "design",
    "studio",
    "run",
    "wiki",
    "cc",
    "tv",
    "me",
    "fm",
    "co",
];

/// The last label of a suffix.
fn last_label(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// Lowercase, strip surrounding dots, and check it is a valid (possibly
/// multi-label) DNS suffix. Never returns something that could escape the
/// directory it is turned into a file name in (`/etc/resolver/<suffix>`).
pub fn normalize_suffix(input: &str) -> Result<String, String> {
    let s = input.trim().trim_start_matches('.').to_lowercase();
    let s = s.trim_end_matches('.').to_string();
    if s.is_empty() {
        return Err("a suffix can't be empty".into());
    }
    if s.len() > 253 {
        return Err("a suffix can be at most 253 characters".into());
    }
    for label in s.split('.') {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !ok {
            return Err(format!(
                "`{input}` isn't a valid suffix: use letters, digits and hyphens, with dots between labels (e.g. test, lan, home.arpa)"
            ));
        }
    }
    Ok(s)
}

/// How risky `suffix` (already normalised) is.
pub fn assess(suffix: &str) -> Assessment {
    let last = last_label(suffix);
    let native = suffix == "localhost" || suffix.ends_with(".localhost");
    let (risk, message): (Risk, String) = if suffix == "home.arpa" || suffix.ends_with(".home.arpa")
    {
        (
            Risk::Safe,
            "home.arpa is reserved for home networks (RFC 8375). Safe.".into(),
        )
    } else if SAFE.contains(&last) {
        (
            Risk::Safe,
            format!(".{last} is reserved for local use and will never be a real domain. Safe."),
        )
    } else if last == "local" {
        (
            Risk::Note,
            ".local is reserved for multicast DNS (Bonjour/Avahi). Lookups can stall for seconds and conflict with the system resolver; prefer .test.".into(),
        )
    } else if HSTS_TLDS.contains(&last) {
        (
            Risk::Hsts,
            format!(
                ".{last} is a real, browser-preloaded HTTPS-only domain: http:// will never load, and names under it may belong to someone else on the internet. Use .test unless you know you need this."
            ),
        )
    } else if PUBLIC_TLDS.contains(&last) || last.len() == 2 {
        (
            Risk::Public,
            format!(
                ".{last} is a real public domain. Pointing it at your own machine hides the real site (and sends you to a stranger's if the setup breaks). Only do this for a domain you control."
            ),
        )
    } else if PRIVATE_USE.contains(&last) {
        (
            Risk::Note,
            format!(".{last} is common on private networks but isn't reserved; it could be delegated publicly one day."),
        )
    } else {
        (
            Risk::Note,
            format!(".{last} isn't reserved for local use; if it is ever delegated publicly, those names would stop reaching your machine."),
        )
    };
    Assessment {
        suffix: suffix.to_string(),
        risk,
        native,
        needs_confirm: matches!(risk, Risk::Hsts | Risk::Public),
        message,
    }
}

/// Validate and assess in one step. `confirm` is the caller's explicit
/// acknowledgement of a risky suffix; without it `Hsts`/`Public` are refused.
pub fn vet_suffix(input: &str, confirm: bool) -> Result<Assessment, String> {
    let suffix = normalize_suffix(input)?;
    let a = assess(&suffix);
    if a.needs_confirm && !confirm {
        return Err(format!(
            "{} Re-run with --confirm-risk if you really mean it.",
            a.message
        ));
    }
    Ok(a)
}

// ---------------------------------------------------------------- aliases

/// Normalise an alias: lowercase, no trailing dot, optional leading `*.`.
/// Aliases are host names; they either already end in a configured suffix
/// (`shop.myapp.test`) or are *relative* (`shop`), in which case they answer
/// on every configured suffix.
pub fn normalize_alias(input: &str) -> Result<String, String> {
    let s = input.trim().to_lowercase();
    let s = s.trim_end_matches('.');
    let (wild, rest) = match s.strip_prefix("*.") {
        Some(r) => (true, r),
        None => (false, s),
    };
    let rest = normalize_suffix(rest).map_err(|_| {
        format!("`{input}` isn't a valid alias: use host labels such as shop, api.shop or *.shop")
    })?;
    Ok(if wild { format!("*.{rest}") } else { rest })
}

/// Every full host an alias answers on, given the configured suffixes.
pub fn alias_hosts(alias: &str, suffixes: &[String]) -> Vec<String> {
    if suffixes
        .iter()
        .any(|s| alias == s || alias.ends_with(&format!(".{s}")))
    {
        return vec![alias.to_string()];
    }
    suffixes.iter().map(|s| format!("{alias}.{s}")).collect()
}

/// Does `host` fall under `alias` (exact, or wildcard `*.base`)?
pub fn alias_matches(alias: &str, host: &str, suffixes: &[String]) -> bool {
    alias_hosts(alias, suffixes).iter().any(|full| {
        match full.strip_prefix("*.") {
            // A wildcard covers any depth below the base, never the base itself.
            Some(base) => host
                .strip_suffix(base)
                .is_some_and(|p| p.ends_with('.') && p.len() > 1),
            None => full == host,
        }
    })
}

/// The site a host belongs to, by aliases (`site -> aliases`). Exact aliases
/// beat wildcard ones; among wildcards the most specific (longest) wins.
pub fn site_for_alias(
    host: &str,
    aliases: &BTreeMap<String, Vec<String>>,
    suffixes: &[String],
) -> Option<String> {
    let mut best: Option<(usize, bool, &String)> = None;
    for (site, list) in aliases {
        for a in list {
            for full in alias_hosts(a, suffixes) {
                let wild = full.starts_with("*.");
                let hit = match full.strip_prefix("*.") {
                    Some(base) => host
                        .strip_suffix(base)
                        .is_some_and(|p| p.ends_with('.') && p.len() > 1),
                    None => full == host,
                };
                if !hit {
                    continue;
                }
                let key = (full.len(), !wild);
                if best.is_none_or(|(l, e, _)| key > (l, e)) {
                    best = Some((key.0, key.1, site));
                }
            }
        }
    }
    best.map(|(_, _, s)| s.clone())
}

/// Pick the site for `prefix` (the host with its suffix removed) when the
/// historical left-most-label rule doesn't find one: the nearest ancestor that
/// is a known site with wildcard subdomains on.
///
/// `a.b.blog` -> tries `b.blog` (a worktree / nested site), then `blog`.
pub fn wildcard_parent<'a>(
    prefix: &'a str,
    is_wildcard_site: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    let mut rest = prefix;
    while let Some((_, tail)) = rest.split_once('.') {
        if is_wildcard_site(tail) {
            return Some(tail);
        }
        rest = tail;
    }
    None
}

/// Which suffix a host ends in, preferring the longest (`app.test` before
/// `test`), plus the prefix before it.
pub fn split_host<'a>(host: &'a str, suffixes: &[String]) -> Option<(&'a str, String)> {
    let mut best: Option<(&str, &String)> = None;
    for s in suffixes {
        if let Some(prefix) = host.strip_suffix(&format!(".{s}")) {
            if prefix.is_empty() {
                continue;
            }
            if best.is_none_or(|(_, b)| s.len() > b.len()) {
                best = Some((prefix, s));
            }
        }
    }
    best.map(|(p, s)| (p, s.clone()))
}

/// The names to write into the hosts file: `<name>.<suffix>` for every site
/// and proxy, plus every non-wildcard alias host. A hosts file cannot express
/// a wildcard, so `*.shop` entries are left out.
pub fn hosts_file_entries(
    names: impl IntoIterator<Item = String>,
    suffixes: &[String],
    aliases: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for n in names {
        for s in suffixes {
            hosts.push(format!("{n}.{s}"));
        }
    }
    for list in aliases.values() {
        for a in list {
            hosts.extend(
                alias_hosts(a, suffixes)
                    .into_iter()
                    .filter(|h| !h.starts_with("*.")),
            );
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Validate a new alias for `site`: normalise it, then refuse any name another
/// site or alias already answers on. Returns the normalised alias.
pub fn vet_alias(
    site: &str,
    raw: &str,
    aliases: &BTreeMap<String, Vec<String>>,
    site_names: &BTreeSet<String>,
    suffixes: &[String],
) -> Result<String, String> {
    let alias = normalize_alias(raw)?;
    let mine = alias_hosts(&alias, suffixes);
    for n in site_names.iter().filter(|n| n.as_str() != site) {
        for s in suffixes {
            let canon = format!("{n}.{s}");
            if mine.contains(&canon) || alias_matches(&alias, &canon, suffixes) {
                return Err(format!("`{alias}` would shadow the site `{n}`."));
            }
        }
    }
    for (owner, list) in aliases.iter().filter(|(o, _)| o.as_str() != site) {
        if list
            .iter()
            .any(|a| alias_hosts(a, suffixes).iter().any(|h| mine.contains(h)))
        {
            return Err(format!("`{alias}` is already an alias of `{owner}`."));
        }
    }
    Ok(alias)
}

// -------------------------------------------------------------- migration

/// One host that changes when the primary suffix changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostChange {
    /// `site`, `alias`, or `proxy`.
    pub kind: String,
    pub name: String,
    pub from: String,
    pub to: String,
}

/// What switching the primary suffix to `new` renames.
///
/// `names` are every site/worktree/proxy name (their canonical host is
/// `<name>.<suffix>`); `aliases` the per-site alias list. Aliases that carry
/// their own suffix are rewritten; relative ones follow automatically.
pub fn plan_migration(
    old: &str,
    new: &str,
    sites: &BTreeSet<String>,
    proxies: &BTreeSet<String>,
    aliases: &BTreeMap<String, Vec<String>>,
) -> Vec<HostChange> {
    let mut out = Vec::new();
    for n in sites {
        out.push(HostChange {
            kind: "site".into(),
            name: n.clone(),
            from: format!("{n}.{old}"),
            to: format!("{n}.{new}"),
        });
    }
    for n in proxies {
        out.push(HostChange {
            kind: "proxy".into(),
            name: n.clone(),
            from: format!("{n}.{old}"),
            to: format!("{n}.{new}"),
        });
    }
    for (site, list) in aliases {
        for a in list {
            if let Some(base) = a.strip_suffix(&format!(".{old}")) {
                out.push(HostChange {
                    kind: "alias".into(),
                    name: site.clone(),
                    from: a.clone(),
                    to: format!("{base}.{new}"),
                });
            }
        }
    }
    out
}

/// `APP_URL` host in dotenv text, if any (`http(s)://host[:port]/…`).
pub fn env_app_url_host(text: &str) -> Option<String> {
    for line in text.lines() {
        let l = line.trim_start();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        let Some(rest) = l.strip_prefix("APP_URL") else {
            continue;
        };
        let Some(v) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let v = v.trim().trim_matches(['"', '\'']);
        let after = v.split_once("://").map(|x| x.1).unwrap_or(v);
        let host = after.split(['/', ':', '?', '#']).next().unwrap_or("");
        if !host.is_empty() {
            return Some(host.to_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sfx(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn suffix_validation_allows_multi_label_and_rejects_traversal() {
        assert_eq!(normalize_suffix(".Test").unwrap(), "test");
        assert_eq!(normalize_suffix("home.arpa").unwrap(), "home.arpa");
        assert_eq!(normalize_suffix("dev.lan.").unwrap(), "dev.lan");
        for bad in [
            "", ".", "a..b", "a/b", "../x", "a b", "-a", "a-", "a.-b", "x_y",
        ] {
            assert!(normalize_suffix(bad).is_err(), "{bad:?}");
        }
        assert!(normalize_suffix(&"a".repeat(64)).is_err());
    }

    #[test]
    fn classification_tiers() {
        let r = |s: &str| assess(s).risk;
        for s in ["test", "localhost", "internal", "home.arpa", "foo.test"] {
            assert_eq!(r(s), Risk::Safe, "{s}");
        }
        assert!(assess("localhost").native);
        assert!(assess("a.localhost").native);
        assert!(!assess("test").native);
        assert_eq!(r("local"), Risk::Note);
        assert_eq!(r("lan"), Risk::Note);
        assert_eq!(r("mydev"), Risk::Note);
        assert_eq!(r("dev.lan"), Risk::Note);
        assert_eq!(r("dev"), Risk::Hsts);
        assert_eq!(r("app"), Risk::Hsts);
        assert_eq!(r("com"), Risk::Public);
        assert_eq!(r("dev.example.com"), Risk::Public);
        assert_eq!(r("de"), Risk::Public);
        assert!(assess("com").needs_confirm && assess("dev").needs_confirm);
        assert!(!assess("test").needs_confirm && !assess("lan").needs_confirm);
    }

    #[test]
    fn risky_suffixes_need_explicit_confirmation() {
        assert!(vet_suffix("com", false).is_err());
        assert!(vet_suffix(".dev", false).is_err());
        assert!(vet_suffix("com", true).is_ok());
        assert!(vet_suffix("lan", false).is_ok());
        assert!(vet_suffix("a/b", true).is_err());
    }

    #[test]
    fn aliases_expand_and_match() {
        let s = sfx(&["test", "lan"]);
        assert_eq!(normalize_alias("*.Shop.").unwrap(), "*.shop");
        assert!(normalize_alias("a/b").is_err());
        assert_eq!(alias_hosts("shop", &s), ["shop.test", "shop.lan"]);
        assert_eq!(alias_hosts("shop.test", &s), ["shop.test"]);
        assert!(alias_matches("shop", "shop.lan", &s));
        assert!(!alias_matches("shop", "x.shop.test", &s));
        assert!(alias_matches("*.shop", "a.b.shop.test", &s));
        assert!(!alias_matches("*.shop", "shop.test", &s));
        assert!(!alias_matches("*.shop", "xshop.test", &s));
    }

    #[test]
    fn exact_alias_beats_wildcard_and_longer_wildcard_wins() {
        let s = sfx(&["test"]);
        let mut m = BTreeMap::new();
        m.insert("a".to_string(), vec!["*.shop".to_string()]);
        m.insert("b".to_string(), vec!["api.shop".to_string()]);
        m.insert("c".to_string(), vec!["*.api.shop".to_string()]);
        assert_eq!(
            site_for_alias("api.shop.test", &m, &s).as_deref(),
            Some("b")
        );
        assert_eq!(
            site_for_alias("x.api.shop.test", &m, &s).as_deref(),
            Some("c")
        );
        assert_eq!(
            site_for_alias("other.shop.test", &m, &s).as_deref(),
            Some("a")
        );
        assert_eq!(site_for_alias("nope.test", &m, &s), None);
    }

    #[test]
    fn longest_suffix_wins_when_suffixes_overlap() {
        let s = sfx(&["test", "app.test"]);
        assert_eq!(
            split_host("blog.app.test", &s),
            Some(("blog", "app.test".to_string()))
        );
        assert_eq!(
            split_host("blog.test", &s),
            Some(("blog", "test".to_string()))
        );
        assert_eq!(split_host("test", &s), None);
    }

    #[test]
    fn wildcard_parent_walks_toward_the_root() {
        let known = |n: &str| n == "blog" || n == "feat.blog";
        assert_eq!(wildcard_parent("t.blog", known), Some("blog"));
        assert_eq!(wildcard_parent("x.feat.blog", known), Some("feat.blog"));
        assert_eq!(wildcard_parent("blog", known), None);
        assert_eq!(wildcard_parent("a.other", known), None);
    }

    #[test]
    fn migration_plan_renames_sites_proxies_and_absolute_aliases() {
        let sites: BTreeSet<String> = ["blog".to_string(), "x.blog".to_string()].into();
        let proxies: BTreeSet<String> = ["api".to_string()].into();
        let mut al = BTreeMap::new();
        al.insert(
            "blog".to_string(),
            vec!["shop.test".to_string(), "rel".to_string()],
        );
        let p = plan_migration("test", "lan", &sites, &proxies, &al);
        assert!(p
            .iter()
            .any(|c| c.from == "x.blog.test" && c.to == "x.blog.lan"));
        assert!(p.iter().any(|c| c.kind == "proxy" && c.to == "api.lan"));
        assert!(p
            .iter()
            .any(|c| c.kind == "alias" && c.from == "shop.test" && c.to == "shop.lan"));
        assert_eq!(p.iter().filter(|c| c.kind == "alias").count(), 1);
    }

    #[test]
    fn hosts_entries_cover_aliases_but_not_wildcards() {
        let s = sfx(&["test", "home.arpa"]);
        let mut al = BTreeMap::new();
        al.insert(
            "blog".to_string(),
            vec!["shop".to_string(), "*.cdn".into(), "x.other".into()],
        );
        let h = hosts_file_entries(["blog".to_string()], &s, &al);
        assert!(h.contains(&"blog.home.arpa".to_string()));
        assert!(h.contains(&"shop.test".to_string()));
        // A suffix-less name is relative, so it follows every suffix.
        assert!(h.contains(&"x.other.test".to_string()));
        assert!(h.iter().all(|x| !x.contains('*')));
    }

    #[test]
    fn vet_alias_refuses_collisions() {
        let s = sfx(&["test"]);
        let sites: BTreeSet<String> = ["blog".to_string(), "api".to_string()].into();
        let mut al = BTreeMap::new();
        al.insert("api".to_string(), vec!["v1".to_string()]);
        assert_eq!(
            vet_alias("blog", " Shop ", &al, &sites, &s).unwrap(),
            "shop"
        );
        assert_eq!(
            vet_alias("blog", "*.Shop.", &al, &sites, &s).unwrap(),
            "*.shop"
        );
        assert!(vet_alias("blog", "api", &al, &sites, &s).is_err());
        assert!(vet_alias("blog", "api.test", &al, &sites, &s).is_err());
        assert!(vet_alias("blog", "v1", &al, &sites, &s).is_err());
        assert!(vet_alias("api", "v1", &al, &sites, &s).is_ok());
        assert!(vet_alias("blog", "not valid!", &al, &sites, &s).is_err());
    }

    #[test]
    fn app_url_host_is_read_from_dotenv() {
        assert_eq!(
            env_app_url_host("A=1\nAPP_URL=\"https://Blog.test:8443/x\"\n").as_deref(),
            Some("blog.test")
        );
        assert_eq!(
            env_app_url_host("export APP_URL = http://a.b.test").as_deref(),
            Some("a.b.test")
        );
        assert_eq!(env_app_url_host("# APP_URL=http://x\nAPP_URL_X=y"), None);
    }
}
