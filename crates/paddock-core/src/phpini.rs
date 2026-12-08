//! The user's own php.ini settings, for every site or for one.
//!
//! A site with any of them gets a php-fpm pool whose scan dir ends in
//! `zz-paddock-user.ini`, so the values beat the system ini and `ini_set()`
//! still works. They travel as `=key=value` pool tokens next to the extension
//! `+name`/`-name` ones, which is what keys one pool per distinct set.

use std::collections::BTreeMap;

pub type Values = BTreeMap<String, String>;

/// A directive Paddock will write, or why not.
pub fn validate(key: &str, value: &str) -> Result<(), String> {
    let ok_key = key.len() <= 128
        && key.starts_with(|c: char| c.is_ascii_alphabetic())
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if !ok_key {
        return Err(format!(
            "`{}` is not a php.ini setting name",
            key.escape_debug()
        ));
    }
    if matches!(
        key.to_ascii_lowercase().as_str(),
        "extension" | "zend_extension"
    ) {
        return Err("extensions are switched with `paddock php ext enable`".into());
    }
    // One setting is one line: nothing that could start another or open a section.
    if value.len() > 1024 || value.chars().any(char::is_control) {
        return Err("the value must be one line of at most 1024 characters".into());
    }
    Ok(())
}

/// Global settings overlaid with the site's, as sorted `=key=value` tokens.
pub fn tokens(global: &Values, site: Option<&Values>) -> Vec<String> {
    let mut all = global.clone();
    all.extend(
        site.into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    all.iter()
        .filter(|(k, v)| validate(k, v).is_ok())
        .map(|(k, v)| format!("={k}={v}"))
        .collect()
}

/// The ini file body for the `=` tokens in `tokens`, if there are any.
pub fn render(tokens: &[String]) -> Option<String> {
    let lines: String = tokens
        .iter()
        .filter_map(|t| t.strip_prefix('=')?.split_once('='))
        .map(|(k, v)| format!("{k} = {v}\n"))
        .collect();
    (!lines.is_empty()).then(|| format!("; Managed by paddock (`paddock php ini`).\n{lines}"))
}

/// `defaults` (`key=value` lines) without the keys the user has set themselves.
pub fn without_user_keys(defaults: &str, tokens: &[String]) -> String {
    defaults
        .lines()
        .filter(|l| {
            let key = l.split('=').next().unwrap_or_default();
            !tokens.iter().any(|t| t.starts_with(&format!("={key}=")))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_injection_and_extension_loading() {
        assert!(validate("memory_limit", "512M").is_ok());
        assert!(validate("error_reporting", "E_ALL & ~E_NOTICE").is_ok());
        for (k, v) in [
            ("memory_limit", "1\nextension=evil.so"),
            ("a\nb", "1"),
            ("[PATH=/]", "1"),
            ("extension", "evil.so"),
            ("Zend_Extension", "evil.so"),
        ] {
            assert!(validate(k, v).is_err(), "{k:?}={v:?}");
        }
    }

    #[test]
    fn site_beats_global_and_renders() {
        let m = |p: &[(&str, &str)]| -> Values {
            p.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        let global = m(&[("memory_limit", "256M"), ("max_execution_time", "60")]);
        let t = tokens(&global, Some(&m(&[("memory_limit", "1G")])));
        assert_eq!(t, ["=max_execution_time=60", "=memory_limit=1G"]);
        assert!(render(&t).unwrap().contains("memory_limit = 1G\n"));
        assert_eq!(render(&["+redis".into()]), None);
        assert_eq!(
            without_user_keys("memory_limit=512M\nupload_max_filesize=256M", &t),
            "upload_max_filesize=256M"
        );
    }
}
