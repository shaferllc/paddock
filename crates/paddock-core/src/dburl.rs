//! Parse and render `mysql://` / `postgres://` / `postgresql://` connection URLs.
//!
//! Sites that configure only `DATABASE_URL` (Prisma, Django, Rails, Go, ...)
//! carry no `DB_*` keys; this module lets branchdb, `db share` and `db test`
//! treat them like Laravel sites. Pure and bounded: a URL over 4 KiB is refused.

const MAX_LEN: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbUrl {
    /// As written (`postgres`, `postgresql`, `mysql`, `mariadb`).
    pub scheme: String,
    pub user: String,
    pub password: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub database: String,
    /// Everything after `?`, untouched (`sslmode=disable`).
    pub query: String,
}

/// The dotenv keys that can hold a connection URL, first match wins.
pub const URL_KEYS: [&str; 2] = ["DATABASE_URL", "DB_URL"];

/// The URL from a key lookup (an env file, a map), when one parses.
pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<(&'static str, DbUrl)> {
    URL_KEYS
        .iter()
        .find_map(|k| get(k).and_then(|v| parse(&v)).map(|u| (*k, u)))
}

pub fn parse(s: &str) -> Option<DbUrl> {
    let s = s.trim();
    if s.len() > MAX_LEN || s.chars().any(|c| c.is_control()) {
        return None;
    }
    let (scheme, rest) = s.split_once("://")?;
    // `postgresql+psycopg://` style driver suffixes are not Paddock's to rewrite.
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "postgres" | "postgresql" | "pgsql" | "mysql" | "mariadb"
    ) {
        return None;
    }
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    // The last `@` ends the userinfo, so a raw `@` in a password still parses.
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    let (user, password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((a, b)) => (decode(a)?, Some(decode(b)?)),
            None => (decode(u)?, None),
        },
        None => (String::new(), None),
    };
    let (host, port) = if let Some(v6) = hostport.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        (h.to_string(), after.strip_prefix(':'))
    } else {
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (hostport.to_string(), None),
        }
    };
    let port = match port {
        Some("") | None => None,
        Some(p) => Some(p.parse::<u16>().ok()?),
    };
    let database = decode(path.split('/').next().unwrap_or(""))?;
    Some(DbUrl {
        scheme: scheme.to_string(),
        user,
        password,
        host: decode(&host)?,
        port,
        database,
        query: query.to_string(),
    })
}

impl DbUrl {
    /// `postgres` or `mysql`.
    pub fn engine(&self) -> &'static str {
        match self.scheme.to_ascii_lowercase().as_str() {
            "mysql" | "mariadb" => "mysql",
            _ => "postgres",
        }
    }

    pub fn render(&self) -> String {
        let mut out = format!("{}://", self.scheme);
        if !self.user.is_empty() || self.password.is_some() {
            out.push_str(&encode(&self.user));
            if let Some(p) = &self.password {
                out.push(':');
                out.push_str(&encode(p));
            }
            out.push('@');
        }
        if self.host.contains(':') {
            out.push_str(&format!("[{}]", self.host));
        } else {
            out.push_str(&self.host);
        }
        if let Some(p) = self.port {
            out.push_str(&format!(":{p}"));
        }
        out.push('/');
        out.push_str(&encode(&self.database));
        if !self.query.is_empty() {
            out.push('?');
            out.push_str(&self.query);
        }
        out
    }

    pub fn with_scheme(&self, scheme: &str) -> DbUrl {
        DbUrl {
            scheme: scheme.to_string(),
            ..self.clone()
        }
    }

    pub fn with_database(&self, db: &str) -> DbUrl {
        DbUrl {
            database: db.to_string(),
            ..self.clone()
        }
    }

    /// This URL as the Laravel `DB_*` value for `key` (a `SHARE_KEYS` entry).
    pub fn share_value(&self, key: &str) -> Option<String> {
        match key {
            "DB_CONNECTION" => Some(
                if self.engine() == "mysql" {
                    "mysql"
                } else {
                    "pgsql"
                }
                .into(),
            ),
            "DB_HOST" => Some(self.host.clone()).filter(|h| !h.is_empty()),
            "DB_PORT" => self.port.map(|p| p.to_string()),
            "DB_DATABASE" => Some(self.database.clone()),
            "DB_USERNAME" => Some(self.user.clone()).filter(|u| !u.is_empty()),
            "DB_PASSWORD" => self.password.clone(),
            _ => None,
        }
    }
}

fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let v = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())?;
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Percent-encode everything but RFC 3986 unreserved characters.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_common_shapes() {
        let u = parse("postgres://app:s3cret@127.0.0.1:5433/shop?sslmode=disable").unwrap();
        assert_eq!(
            (
                u.user.as_str(),
                u.password.as_deref(),
                u.host.as_str(),
                u.port,
                u.database.as_str(),
                u.query.as_str()
            ),
            (
                "app",
                Some("s3cret"),
                "127.0.0.1",
                Some(5433),
                "shop",
                "sslmode=disable"
            )
        );
        assert_eq!(u.engine(), "postgres");
        let u = parse("mysql://root@localhost/blog").unwrap();
        assert_eq!((u.engine(), u.port, u.password), ("mysql", None, None));
        assert_eq!(parse("postgresql://[::1]:5432/x").unwrap().host, "::1");
        assert_eq!(parse("postgres://h").unwrap().database, "");
    }

    #[test]
    fn percent_encoded_passwords_round_trip() {
        let u = parse("postgres://me:p%40ss%3Aw%2Frd%25@h:1/d%40b").unwrap();
        assert_eq!(u.password.as_deref(), Some("p@ss:w/rd%"));
        assert_eq!(u.database, "d@b");
        assert_eq!(u.render(), "postgres://me:p%40ss%3Aw%2Frd%25@h:1/d%40b");
        // A raw `@` in the password still lands on the right host.
        let u = parse("mysql://me:a@b@db.local/x").unwrap();
        assert_eq!(
            (u.password.as_deref(), u.host.as_str()),
            (Some("a@b"), "db.local")
        );
    }

    #[test]
    fn refuses_what_it_cannot_trust() {
        for bad in [
            "",
            "sqlite:///x.db",
            "redis://h",
            "http://h/x",
            "postgres://h:99999/x",
            "postgres://h:abc/x",
            "postgres://u:%zz@h/x",
            "postgres://u:%ff@h/x",
            "postgres://h/x\nDB_X=1",
            "no scheme",
        ] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
        assert!(parse(&format!("postgres://h/{}", "a".repeat(5000))).is_none());
    }

    #[test]
    fn render_swaps_one_field_and_keeps_the_rest() {
        let u = parse("postgresql://u:p%23w@h:5432/shop?sslmode=require&x=1").unwrap();
        assert_eq!(
            u.with_database("shop_test").render(),
            "postgresql://u:p%23w@h:5432/shop_test?sslmode=require&x=1"
        );
    }

    #[test]
    fn laravel_values_come_out_decoded() {
        let u = parse("mysql://root:pw%21@127.0.0.1:3307/blog").unwrap();
        assert_eq!(u.share_value("DB_CONNECTION").unwrap(), "mysql");
        assert_eq!(u.share_value("DB_PASSWORD").unwrap(), "pw!");
        assert_eq!(u.share_value("DB_PORT").unwrap(), "3307");
        assert_eq!(
            parse("postgres://h/d").unwrap().share_value("DB_USERNAME"),
            None
        );
    }

    #[test]
    fn from_env_prefers_database_url() {
        let get = |k: &str| match k {
            "DATABASE_URL" => Some("mysql://a@h/x".to_string()),
            "DB_URL" => Some("postgres://b@h/y".to_string()),
            _ => None,
        };
        assert_eq!(from_env(get).unwrap().0, "DATABASE_URL");
        assert!(from_env(|_| Some("garbage".into())).is_none());
    }
}
