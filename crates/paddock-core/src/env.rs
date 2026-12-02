//! Environment variables, with the pre-rename `DPL_*` names still honoured.
//!
//! Everything is read as `PADDOCK_*` first; if that is unset, the old name
//! (`PADDOCK_X` -> `DPL_X`, `PADDOCKD_X` -> `DPLD_X`) is consulted and a
//! one-line deprecation note goes to stderr, once per variable per process.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::sync::Mutex;

/// The pre-rename name of a `PADDOCK_*` / `PADDOCKD_*` variable, if it has one.
pub fn legacy_name(name: &str) -> Option<String> {
    if let Some(rest) = name.strip_prefix("PADDOCKD_") {
        Some(format!("DPLD_{rest}"))
    } else {
        name.strip_prefix("PADDOCK_")
            .map(|rest| format!("DPL_{rest}"))
    }
}

static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn warn_once(old: &str, new: &str) {
    if let Ok(mut seen) = WARNED.lock() {
        if seen.insert(old.to_string()) {
            eprintln!("note: {old} is deprecated; set {new} instead.");
        }
    }
}

/// `std::env::var_os`, falling back to the legacy name.
pub fn var_os(name: &str) -> Option<OsString> {
    var_os_with(name, |n| std::env::var_os(n), true)
}

/// `std::env::var(..).ok()`, falling back to the legacy name.
pub fn var(name: &str) -> Option<String> {
    var_os(name).and_then(|v| v.into_string().ok())
}

fn var_os_with(
    name: &str,
    get: impl Fn(&str) -> Option<OsString>,
    announce: bool,
) -> Option<OsString> {
    if let Some(v) = get(name) {
        return Some(v);
    }
    let old = legacy_name(name)?;
    let v = get(&old)?;
    if announce {
        warn_once(&old, name);
    }
    Some(v)
}

/// Legacy `DPL_*` / `DPLD_*` variables set in this process (for `doctor`).
pub fn legacy_in_use() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .filter(|k| k.starts_with("DPL_") || k.starts_with("DPLD_"))
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(map: HashMap<&'static str, &'static str>) -> impl Fn(&str) -> Option<OsString> {
        move |k| map.get(k).map(OsString::from)
    }

    #[test]
    fn legacy_names_map_by_prefix() {
        assert_eq!(
            legacy_name("PADDOCK_HTTP_PORT").as_deref(),
            Some("DPL_HTTP_PORT")
        );
        assert_eq!(
            legacy_name("PADDOCKD_SELF_LOG").as_deref(),
            Some("DPLD_SELF_LOG")
        );
        assert_eq!(legacy_name("HOME"), None);
    }

    #[test]
    fn new_name_wins_over_old() {
        let get = lookup(HashMap::from([
            ("PADDOCK_HTTP_PORT", "1"),
            ("DPL_HTTP_PORT", "2"),
        ]));
        assert_eq!(
            var_os_with("PADDOCK_HTTP_PORT", get, false),
            Some("1".into())
        );
    }

    #[test]
    fn old_name_is_the_fallback() {
        let get = lookup(HashMap::from([
            ("DPL_HTTP_PORT", "2"),
            ("DPLD_LOG", "debug"),
        ]));
        assert_eq!(
            var_os_with("PADDOCK_HTTP_PORT", &get, false),
            Some("2".into())
        );
        assert_eq!(
            var_os_with("PADDOCKD_LOG", &get, false),
            Some("debug".into())
        );
        assert_eq!(var_os_with("PADDOCK_DNS_PORT", &get, false), None);
    }
}
