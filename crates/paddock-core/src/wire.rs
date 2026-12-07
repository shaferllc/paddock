//! `paddock wire`: plan and apply the `.env` keys that point a site at the
//! local services and the mail catcher.
//!
//! Three layers, all pure (no daemon, no network):
//!
//! * [`EnvFile`], a line-preserving `.env` editor: comments, blank lines,
//!   `export` prefixes, quoting and CRLF endings survive an edit;
//! * [`build_plan`], which turns the running services into the keys a given
//!   framework expects (names verified against the Laravel PHP, Go and Rust
//!   docs, see the notes on each target);
//! * [`diff`], which compares a plan with the file and masks secrets.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::catalog::{self, Conn};
use crate::custom::CustomService;

// ------------------------------------------------------------------ env file

#[derive(Debug, Clone)]
struct Line {
    /// The line without its terminator.
    text: String,
    /// `"\n"`, `"\r\n"` or `""` (last line without a newline).
    eol: String,
}

/// A parsed `.env` that round-trips byte for byte until edited.
#[derive(Debug, Clone, Default)]
pub struct EnvFile {
    lines: Vec<Line>,
}

/// Where the pieces of an assignment sit inside a line.
struct Span {
    key: String,
    /// Byte offset just after `=` and any spaces that follow it.
    value_start: usize,
    /// Byte offset one past the value (including closing quote).
    value_end: usize,
    /// `Some('"')` / `Some('\'')` when the value is quoted.
    quote: Option<char>,
    value: String,
}

fn span(text: &str) -> Option<Span> {
    let t = text.trim_start();
    if t.starts_with('#') || t.is_empty() {
        return None;
    }
    let lead = text.len() - t.len();
    let mut key_start = lead;
    if let Some(rest) = t.strip_prefix("export") {
        if rest.starts_with([' ', '\t']) {
            key_start = lead + (t.len() - rest.trim_start().len());
        }
    }
    let eq = text[key_start..].find('=')? + key_start;
    let key = text[key_start..eq].trim();
    if key.is_empty()
        || !key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    let after = &text[eq + 1..];
    let value_start = eq + 1 + (after.len() - after.trim_start_matches([' ', '\t']).len());
    let rest = &text[value_start..];
    let (value, value_end, quote) = match rest.chars().next() {
        Some(q @ ('"' | '\'')) => {
            let mut val = String::new();
            let mut end = None;
            let mut chars = rest.char_indices().skip(1);
            while let Some((i, c)) = chars.next() {
                if q == '"' && c == '\\' {
                    if let Some((_, n)) = chars.next() {
                        match n {
                            'n' => val.push('\n'),
                            other => val.push(other),
                        }
                    }
                } else if c == q {
                    end = Some(i + 1);
                    break;
                } else {
                    val.push(c);
                }
            }
            match end {
                Some(e) => (val, value_start + e, Some(q)),
                // Unterminated quote: treat the rest as the raw value.
                None => (rest.to_string(), text.len(), None),
            }
        }
        _ => {
            // Unquoted: ends at whitespace followed by `#`, trailing spaces trimmed.
            let mut end = rest.len();
            let bytes = rest.as_bytes();
            for i in 0..bytes.len() {
                if bytes[i] == b'#' && i > 0 && (bytes[i - 1] == b' ' || bytes[i - 1] == b'\t') {
                    end = i;
                    break;
                }
            }
            let raw = rest[..end].trim_end();
            (raw.to_string(), value_start + raw.len(), None)
        }
    };
    Some(Span {
        key: key.to_string(),
        value_start,
        value_end,
        quote,
        value,
    })
}

/// Quote a value only when it needs it, keeping `existing` quote style.
/// `$` and `\` go in single quotes (no interpolation, as the Laravel docs
/// advise) unless the value itself holds a single quote.
fn format_value(v: &str, existing: Option<char>) -> String {
    let needs = v
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '#' | '"' | '\'' | '$' | '\\' | '`'));
    let single_ok = !v.contains(['\'', '\n']);
    if existing == Some('\'') && single_ok {
        return format!("'{v}'");
    }
    if !needs && existing != Some('"') {
        return v.to_string();
    }
    if existing != Some('"') && single_ok && v.contains(['$', '\\']) {
        return format!("'{v}'");
    }
    let esc: String = v
        .chars()
        .flat_map(|c| match c {
            '"' | '\\' => vec!['\\', c],
            '\n' => vec!['\\', 'n'],
            c => vec![c],
        })
        .collect();
    format!("\"{esc}\"")
}

impl EnvFile {
    pub fn parse(text: &str) -> EnvFile {
        let lines = text
            .split_inclusive('\n')
            .map(|l| {
                if let Some(s) = l.strip_suffix("\r\n") {
                    Line {
                        text: s.to_string(),
                        eol: "\r\n".into(),
                    }
                } else if let Some(s) = l.strip_suffix('\n') {
                    Line {
                        text: s.to_string(),
                        eol: "\n".into(),
                    }
                } else {
                    Line {
                        text: l.to_string(),
                        eol: String::new(),
                    }
                }
            })
            .collect();
        EnvFile { lines }
    }

    pub fn render(&self) -> String {
        self.lines
            .iter()
            .map(|l| format!("{}{}", l.text, l.eol))
            .collect()
    }

    /// The effective value of `key` (the last assignment wins, like dotenv).
    pub fn get(&self, key: &str) -> Option<String> {
        self.lines
            .iter()
            .filter_map(|l| span(&l.text))
            .rfind(|s| s.key == key)
            .map(|s| s.value)
    }

    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The line ending new lines should use: the file's own, else `\n`.
    fn default_eol(&self) -> String {
        self.lines
            .iter()
            .map(|l| l.eol.as_str())
            .find(|e| !e.is_empty())
            .unwrap_or("\n")
            .to_string()
    }

    /// Drop every assignment of `key`.
    pub fn remove(&mut self, key: &str) {
        self.lines
            .retain(|l| span(&l.text).is_none_or(|s| s.key != key));
    }

    /// Set `key`, editing the effective assignment in place (prefix, quote
    /// style and trailing comment kept) or appending a new line.
    pub fn set(&mut self, key: &str, value: &str) {
        let idx = self
            .lines
            .iter()
            .rposition(|l| span(&l.text).is_some_and(|s| s.key == key));
        match idx {
            Some(i) => {
                let sp = span(&self.lines[i].text).expect("matched above");
                let t = &self.lines[i].text;
                let new = format!(
                    "{}{}{}",
                    &t[..sp.value_start],
                    format_value(value, sp.quote),
                    &t[sp.value_end..]
                );
                self.lines[i].text = new;
            }
            None => {
                let eol = self.default_eol();
                if let Some(last) = self.lines.last_mut() {
                    if last.eol.is_empty() {
                        last.eol = eol.clone();
                    }
                }
                self.lines.push(Line {
                    text: format!("{key}={}", format_value(value, None)),
                    eol,
                });
            }
        }
    }
}

// ------------------------------------------------------------------- masking

/// Keys whose values are secrets and must never be printed.
pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_uppercase();
    ["PASSWORD", "SECRET", "TOKEN", "KEY"]
        .iter()
        .any(|w| k.contains(w))
}

/// `****` for a non-empty secret; `null`/empty are shown as-is (they carry no
/// secret and tell the reader the key is unset). URL passwords are masked.
pub fn mask(key: &str, value: &str) -> String {
    let v = value.trim();
    if let Some((scheme, rest)) = v.split_once("://") {
        if let Some((cred, host)) = rest.split_once('@') {
            if let Some((user, _pw)) = cred.split_once(':') {
                return format!("{scheme}://{user}:****@{host}");
            }
        }
    }
    if is_secret_key(key) && !v.is_empty() && !v.eq_ignore_ascii_case("null") {
        "****".to_string()
    } else {
        value.to_string()
    }
}

// --------------------------------------------------------------------- plan

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Mail,
    /// The local SMS catcher (explicit only; not part of `all`).
    Sms,
    S3,
    Redis,
    Cache,
    Search,
    Database,
    /// WordPress only: URLs, debug logging, cron (the rest of `all` covers DB and mail).
    Wordpress,
    /// A `[[services.custom]]` service by name.
    Custom(String),
    /// A newer engine by catalog name (rabbitmq, nats, clickhouse, surrealdb,
    /// influxdb): explicit only, never part of `all`.
    Extra(String),
}

/// Engines `paddock wire <site> <name>` accepts by name, beyond the fixed targets.
fn extra_engine(name: &str) -> Option<&'static str> {
    let d = catalog::find(name)?;
    matches!(
        d.conn,
        Conn::ClickHouse
            | Conn::Surreal
            | Conn::Amqp
            | Conn::Nats
            | Conn::Influx
            | Conn::Cockroach
            | Conn::Qdrant
            | Conn::Ollama
            | Conn::Kafka
            | Conn::Temporal
            | Conn::Centrifugo
            | Conn::Keycloak
            | Conn::Neo4j
    )
    .then_some(d.name)
}

impl Target {
    pub fn label(&self) -> String {
        match self {
            Target::Mail => "mail".into(),
            Target::Sms => "sms".into(),
            Target::S3 => "s3".into(),
            Target::Redis => "redis".into(),
            Target::Cache => "cache".into(),
            Target::Search => "search".into(),
            Target::Database => "database".into(),
            Target::Wordpress => "wordpress".into(),
            Target::Custom(n) => n.clone(),
            Target::Extra(n) => n.clone(),
        }
    }
}

/// Parse `mail|s3|redis|cache|search|database|all` or a custom service name.
/// `all` is everything except `cache` and `sms` (cache/queue changes and the
/// SMS dummy credentials are made only when asked for).
pub fn parse_target(s: &str, custom: &[CustomService]) -> Result<Vec<Target>, String> {
    match s.trim().to_lowercase().as_str() {
        "all" => Ok(vec![
            Target::Mail,
            Target::S3,
            Target::Redis,
            Target::Search,
            Target::Database,
            Target::Wordpress,
        ]),
        "mail" => Ok(vec![Target::Mail]),
        "sms" => Ok(vec![Target::Sms]),
        "s3" => Ok(vec![Target::S3]),
        "redis" => Ok(vec![Target::Redis]),
        "cache" => Ok(vec![Target::Cache]),
        "search" => Ok(vec![Target::Search]),
        "database" | "db" => Ok(vec![Target::Database]),
        "wordpress" | "wp" => Ok(vec![Target::Wordpress]),
        other if extra_engine(other).is_some() => {
            Ok(vec![Target::Extra(extra_engine(other).unwrap().into())])
        }
        other => custom
            .iter()
            .find(|c| c.name == other)
            .map(|c| vec![Target::Custom(c.name.clone())])
            .ok_or_else(|| {
                let mut names = vec![
                    "mail",
                    "sms",
                    "s3",
                    "redis",
                    "cache",
                    "search",
                    "database",
                    "wordpress",
                    "all",
                    "rabbitmq",
                    "nats",
                    "clickhouse",
                    "surrealdb",
                    "influxdb",
                    "cockroachdb",
                ]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>();
                names.extend(custom.iter().map(|c| c.name.clone()));
                format!("unknown target `{other}` (one of: {})", names.join(", "))
            }),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Framework {
    LaravelPhp,
    LaravelGo,
    LaravelRust,
    WordPress,
    /// Roots/Bedrock: WordPress configured through `.env` like Laravel.
    Bedrock,
    /// Unrecognised; Laravel PHP key names are used.
    Other,
}

impl Framework {
    /// Either WordPress layout.
    pub fn is_wp(self) -> bool {
        matches!(self, Framework::WordPress | Framework::Bedrock)
    }

    pub fn label(self) -> &'static str {
        match self {
            Framework::LaravelPhp => "Laravel (PHP)",
            Framework::LaravelGo => "Laravel Go",
            Framework::LaravelRust => "Laravel Rust",
            Framework::WordPress => "WordPress",
            Framework::Bedrock => "WordPress (Bedrock)",
            Framework::Other => "unrecognised (using Laravel PHP key names)",
        }
    }
}

/// Identify the project from its manifests.
pub fn detect_framework(dir: &Path) -> Framework {
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    let gomod = read("go.mod");
    if gomod.contains("go.laravel.com") {
        return Framework::LaravelGo;
    }
    let cargo = read("Cargo.toml");
    if cargo.lines().any(|l| {
        let l = l.trim_start();
        l.starts_with("laravel-rust") || l.starts_with("laravel ") || l.starts_with("laravel=")
    }) {
        return Framework::LaravelRust;
    }
    if let Some(l) = crate::wordpress::detect(dir) {
        return if l.bedrock {
            Framework::Bedrock
        } else {
            Framework::WordPress
        };
    }
    if dir.join("wp-config-sample.php").exists() {
        return Framework::WordPress;
    }
    let composer = read("composer.json");
    if composer.contains("\"laravel/framework\"") {
        return Framework::LaravelPhp;
    }
    if composer.contains("johnpbloch/wordpress") || composer.contains("roots/wordpress") {
        return Framework::WordPress;
    }
    Framework::Other
}

/// A service as the daemon reports it.
#[derive(Debug, Clone)]
pub struct Svc {
    pub name: String,
    pub engine: String,
    pub port: u16,
    pub running: bool,
    /// Generated credentials ([`crate::secrets::of`]); empty when it has none.
    pub secrets: crate::secrets::Secrets,
}

/// What a plan wants in the file.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// `(target label, key, value)` in file order.
    pub keys: Vec<(String, String, String)>,
    /// Things to tell the user (nothing running, unsupported, suggestions).
    pub notes: Vec<String>,
    /// WordPress only: constants to put in `wp-config.php` by hand.
    pub wp_constants: Vec<(String, String)>,
    /// WordPress: install the mu-plugin that sends `wp_mail()` to this SMTP port.
    pub wp_mail_port: Option<u16>,
    /// WordPress: the plan turns off WP's own pseudo-cron, so the Paddock
    /// scheduler has to be on or scheduled posts and plugin jobs never run.
    pub wp_cron: bool,
}

fn running_with(services: &[Svc], pred: impl Fn(Conn) -> bool) -> (Vec<&Svc>, Vec<&Svc>) {
    let matching: Vec<&Svc> = services
        .iter()
        .filter(|s| catalog::find(&s.engine).is_some_and(|d| pred(d.conn)))
        .collect();
    let running = matching.iter().copied().filter(|s| s.running).collect();
    let stopped = matching.iter().copied().filter(|s| !s.running).collect();
    (running, stopped)
}

/// Pick the first running service; note extras and stopped ones.
fn pick<'a>(
    services: &'a [Svc],
    what: &str,
    pred: impl Fn(Conn) -> bool,
    notes: &mut Vec<String>,
) -> Option<&'a Svc> {
    let (running, stopped) = running_with(services, pred);
    match running.first() {
        Some(first) => {
            if running.len() > 1 {
                let others: Vec<_> = running[1..].iter().map(|s| s.name.as_str()).collect();
                notes.push(format!(
                    "{what}: using `{}`; also running: {}",
                    first.name,
                    others.join(", ")
                ));
            }
            Some(first)
        }
        None => {
            if stopped.is_empty() {
                notes.push(format!(
                    "{what}: no such service is set up (see `paddock service create`)"
                ));
            } else {
                let names: Vec<_> = stopped.iter().map(|s| s.name.as_str()).collect();
                notes.push(format!(
                    "{what}: not running ({}); start it with `paddock service start <name>`",
                    names.join(", ")
                ));
            }
            None
        }
    }
}

/// Database name: the file's `DB_DATABASE` when set, else the site name made
/// safe for a SQL identifier.
fn database_name(site: &str, env: &EnvFile) -> String {
    match env.get("DB_DATABASE") {
        Some(d) if !d.trim().is_empty() => d,
        _ => site
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect(),
    }
}

/// Build the plan for `targets`. `mail_port` is the daemon's SMTP sink port.
pub fn build_plan(
    site: &str,
    fw: Framework,
    targets: &[Target],
    services: &[Svc],
    mail_port: u16,
    env: &EnvFile,
    custom: &[CustomService],
) -> Plan {
    let mut plan = Plan::default();
    let add = |plan: &mut Plan, t: &Target, k: &str, v: String| {
        plan.keys.push((t.label(), k.to_string(), v));
    };
    let go_or_rust = matches!(fw, Framework::LaravelGo | Framework::LaravelRust);

    for t in targets {
        let mut notes = Vec::new();
        match t {
            Target::Mail => match fw {
                Framework::LaravelGo | Framework::LaravelRust => notes.push(format!(
                    "mail: {} has no built-in SMTP transport (only Resend, SES or a custom transport), so the mail catcher on 127.0.0.1:{mail_port} cannot receive its mail; keys left alone",
                    fw.label()
                )),
                Framework::WordPress | Framework::Bedrock => {
                    // A one-file mu-plugin sets PHPMailer to the catcher; no plugin to install.
                    plan.wp_mail_port = Some(mail_port);
                }
                _ => {
                    add(&mut plan, t, "MAIL_MAILER", "smtp".into());
                    add(&mut plan, t, "MAIL_HOST", "127.0.0.1".into());
                    add(&mut plan, t, "MAIL_PORT", mail_port.to_string());
                    // The username names the site's mailbox in `paddock mail`.
                    add(&mut plan, t, "MAIL_USERNAME", site.to_lowercase());
                    add(&mut plan, t, "MAIL_PASSWORD", "null".into());
                    // Laravel <= 10 defaults the encryption to `tls` when the key is
                    // absent, so say `null` outright; the sink offers no STARTTLS.
                    add(&mut plan, t, "MAIL_ENCRYPTION", "null".into());
                    // Laravel 11+ spells it MAIL_SCHEME; only touch it if already set.
                    if env.has("MAIL_SCHEME") {
                        add(&mut plan, t, "MAIL_SCHEME", "null".into());
                    }
                    // The skeleton's `hello@example.com` is not a sender worth keeping.
                    let from = env.get("MAIL_FROM_ADDRESS").unwrap_or_default();
                    if from.trim().is_empty() || from.trim() == "hello@example.com" {
                        add(
                            &mut plan,
                            t,
                            "MAIL_FROM_ADDRESS",
                            format!("hello@{}.test", site.to_lowercase()),
                        );
                    }
                }
            },
            Target::Sms => match fw {
                Framework::LaravelGo | Framework::LaravelRust => notes.push(format!(
                    "sms: {} has no Twilio/Vonage client to redirect; post to {} /sms from your own code (see docs/sms.md)",
                    fw.label(),
                    crate::sms::base_url(crate::sms::port())
                )),
                Framework::WordPress | Framework::Bedrock => notes.push(format!(
                    "sms: WordPress has no Laravel-style .env; point your SMS plugin at {} (see docs/sms.md)",
                    crate::sms::base_url(crate::sms::port())
                )),
                _ => {
                    add(&mut plan, t, "PADDOCK_SMS_URL", crate::sms::base_url(crate::sms::port()));
                    // Dummy credentials: the catcher accepts anything. A value the
                    // file already has is kept, so a real token is never overwritten.
                    let dummies = [
                        ("TWILIO_ACCOUNT_SID", "ACpaddock00000000000000000000000"),
                        ("TWILIO_AUTH_TOKEN", "paddock"),
                        ("TWILIO_FROM", "+15005550006"),
                        ("VONAGE_KEY", "paddock"),
                        ("VONAGE_SECRET", "paddock"),
                        ("VONAGE_SMS_FROM", "Paddock"),
                    ];
                    let mut kept = Vec::new();
                    for (k, v) in dummies {
                        match env.get(k) {
                            Some(cur) if !cur.trim().is_empty() => kept.push(k),
                            _ => add(&mut plan, t, k, v.into()),
                        }
                    }
                    if !kept.is_empty() {
                        notes.push(format!(
                            "sms: kept your existing {} (the catcher accepts any credentials)",
                            kept.join(", ")
                        ));
                    }
                    notes.push("sms: .env alone does not redirect the Twilio/Vonage SDKs; see the snippet below or docs/sms.md".into());
                }
            },
            Target::S3 => {
                if fw.is_wp() {
                    notes.push("s3: WordPress has no .env; use an S3 offload plugin with the endpoint from `paddock services --json`".into());
                } else if let Some(s) = pick(services, "s3", |c| c == Conn::S3, &mut notes) {
                    if let Some(def) = catalog::find(&s.engine) {
                        for (k, v) in catalog::env_vars(def, s.port, None) {
                            add(&mut plan, t, &k, v);
                        }
                        notes.push("s3: the bucket `local` must exist (create it in the RustFS/MinIO console)".into());
                        if matches!(fw, Framework::LaravelRust) {
                            notes.push("s3: Laravel Rust needs the `s3` cargo feature enabled".into());
                        }
                    }
                }
            }
            Target::Redis => {
                if fw.is_wp() {
                    notes.push("redis: WordPress object cache is configured with WP_REDIS_HOST/WP_REDIS_PORT in wp-config.php".into());
                    if let Some(s) = pick(services, "redis", |c| c == Conn::Redis, &mut notes) {
                        plan.wp_constants.push(("WP_REDIS_HOST".into(), "127.0.0.1".into()));
                        plan.wp_constants.push(("WP_REDIS_PORT".into(), s.port.to_string()));
                    }
                } else if let Some(s) = pick(services, "redis", |c| c == Conn::Redis, &mut notes) {
                    if go_or_rust {
                        add(&mut plan, t, "REDIS_URL", format!("redis://127.0.0.1:{}", s.port));
                        if fw == Framework::LaravelRust {
                            notes.push("redis: Laravel Rust needs the `redis` cargo feature enabled".into());
                        }
                    } else if let Some(def) = catalog::find(&s.engine) {
                        for (k, v) in catalog::env_vars(def, s.port, None) {
                            add(&mut plan, t, &k, v);
                        }
                    }
                }
            }
            Target::Cache => {
                if fw.is_wp() {
                    notes.push("cache: WordPress has no .env cache driver; see the redis target".into());
                } else if pick(services, "cache", |c| c == Conn::Redis, &mut notes).is_some() {
                    add(&mut plan, t, "CACHE_STORE", "redis".into());
                    // QUEUE_CONNECTION is documented for Laravel PHP and Go; the
                    // Rust configuration page does not list it, so leave it.
                    if !matches!(fw, Framework::LaravelRust) {
                        add(&mut plan, t, "QUEUE_CONNECTION", "redis".into());
                    }
                    notes.push("cache: suggestion only; also run `paddock wire <site> redis` so the connection keys are set".into());
                }
            }
            Target::Search => {
                if go_or_rust || fw.is_wp() {
                    notes.push(format!("search: {} has no documented .env keys for Meilisearch, Typesense or OpenSearch; keys left alone", fw.label()));
                } else if let Some(s) = pick(
                    services,
                    "search",
                    |c| matches!(c, Conn::Meilisearch | Conn::Typesense | Conn::OpenSearch | Conn::Elasticsearch),
                    &mut notes,
                ) {
                    if let Some(def) = catalog::find(&s.engine) {
                        for (k, v) in catalog::env_vars(def, s.port, None) {
                            add(&mut plan, t, &k, v);
                        }
                    }
                }
            }
            Target::Database => {
                let db = database_name(site, env);
                // WordPress can only use MySQL or MariaDB.
                let wp = fw.is_wp();
                if let Some(s) = pick(
                    services,
                    "database",
                    |c| matches!(c, Conn::Mysql(_)) || (!wp && matches!(c, Conn::Pgsql | Conn::Cockroach)),
                    &mut notes,
                ) {
                    if let Some(def) = catalog::find(&s.engine) {
                        let vars = catalog::env_vars(def, s.port, Some(&db));
                        if go_or_rust && def.conn != Conn::Cockroach {
                            // Same keys the daemon gives adapter sites: Laravel Go
                            // reads DATABASE_URL; Laravel Rust also DB_CONNECTION.
                            let style = if fw == Framework::LaravelGo { "url" } else { "url+conn" };
                            for (k, v) in crate::adapter::db_env_vars(style, def.name, s.port, &db) {
                                add(&mut plan, t, &k, v);
                            }
                        } else if fw.is_wp() {
                            plan.wp_constants.push(("DB_HOST".into(), format!("127.0.0.1:{}", s.port)));
                            plan.wp_constants.push(("DB_NAME".into(), db.clone()));
                            plan.wp_constants.push(("DB_USER".into(), vars.get("DB_USERNAME").cloned().unwrap_or_default()));
                            plan.wp_constants.push(("DB_PASSWORD".into(), vars.get("DB_PASSWORD").cloned().unwrap_or_default()));
                        } else {
                            for (k, v) in vars {
                                add(&mut plan, t, &k, v);
                            }
                        }
                        if def.conn == Conn::Cockroach {
                            notes.push(format!("database: `{db}` must exist (`cockroach sql --insecure --host 127.0.0.1:{} -e 'CREATE DATABASE {db}'`)", s.port));
                        } else {
                            notes.push(format!("database: `{db}` must exist (`paddock services create-db {} {db}`)", s.name));
                        }
                    }
                }
            }
            // Planned by `wordpress_plan` (it needs the site's layout and URL).
            Target::Wordpress => {}
            Target::Extra(engine) => {
                let picked = pick(services, engine, |c| catalog::find(engine).is_some_and(|d| d.conn == c), &mut notes)
                    .filter(|s| s.engine == *engine);
                if let Some((s, def)) = picked.and_then(|s| catalog::find(&s.engine).map(|d| (s, d))) {
                    let db = (def.conn == Conn::Cockroach).then(|| database_name(site, env));
                    for (k, v) in catalog::env_vars(def, s.port, db.as_deref()) {
                        let filled = crate::secrets::fill(&v, &s.secrets);
                        // An adopted instance has no generated secret: leave the
                        // key alone rather than blank a real one in `.env`.
                        if !filled.is_empty() || v.is_empty() {
                            add(&mut plan, t, &k, filled);
                        }
                    }
                    if def.conn == Conn::Influx {
                        notes.push("influxdb: run `influx setup` once and put the token it prints in INFLUXDB_TOKEN".into());
                    }
                }
            }
            Target::Custom(name) => {
                match custom.iter().find(|c| &c.name == name) {
                    Some(c) => {
                        for (k, v) in c.env_vars(c.port) {
                            add(&mut plan, t, &k, v);
                        }
                        notes.push(format!("{name}: custom services are not supervised by the daemon yet; values assume port {}", c.port));
                    }
                    None => notes.push(format!("{name}: no such custom service")),
                }
            }
        }
        plan.notes.append(&mut notes);
    }
    match fw {
        // Classic WordPress has no .env: its settings go into wp-config.php.
        Framework::WordPress => plan.keys.clear(),
        // Bedrock reads the same names from .env.
        Framework::Bedrock => {
            for (k, v) in std::mem::take(&mut plan.wp_constants) {
                plan.keys.push(("wordpress".into(), k, v));
            }
        }
        _ => {}
    }
    plan
}

/// The WordPress-only part of a plan (`paddock wire <site> wordpress`): the
/// site's URLs, debug logging into `wp-content/debug.log`, and WP's pseudo-cron
/// handed to the Paddock scheduler. `url` is the browser URL, `host` its host.
/// A Bedrock plan gets `.env` keys; a classic one gets `wp-config.php` constants.
pub fn wordpress_plan(
    plan: &mut Plan,
    fw: Framework,
    layout: &crate::wordpress::Layout,
    url: &str,
) {
    use crate::wordpress::Multisite;
    let mut kv: Vec<(&str, String)> = Vec::new();
    if fw == Framework::Bedrock {
        kv.push(("WP_ENV", "development".into()));
    } else {
        kv.push(("WP_ENVIRONMENT_TYPE", "local".into()));
    }
    if layout.multisite == Multisite::No {
        kv.push(("WP_HOME", url.into()));
        kv.push((
            "WP_SITEURL",
            if fw == Framework::Bedrock {
                "${WP_HOME}/wp".into()
            } else {
                url.into()
            },
        ));
    } else {
        // A network's sites carry their own URLs in the database; only the main host is pinned.
        kv.push(("DOMAIN_CURRENT_SITE", crate::wordpress::host_of(url).into()));
    }
    kv.push(("WP_DEBUG", "true".into()));
    kv.push(("WP_DEBUG_LOG", "true".into()));
    kv.push(("WP_DEBUG_DISPLAY", "false".into()));
    kv.push(("DISABLE_WP_CRON", "true".into()));
    for (k, v) in kv {
        if fw == Framework::Bedrock {
            plan.keys.push(("wordpress".into(), k.into(), v));
        } else {
            plan.wp_constants.push((k.into(), v));
        }
    }
    plan.wp_cron = true;
    if layout.multisite == Multisite::Subdomain {
        plan.notes.push("wordpress: subdomain multisite: turned on wildcard domains so `*.<site>` reaches this site (needs wildcard DNS, the default)".into());
    }
}

/// A short Laravel snippet that points the Twilio and Vonage SDKs at the
/// catcher (they have no base-URL option, so Twilio goes through a small HTTP
/// client wrapper). Printed by `paddock wire <site> sms`; full examples are in
/// docs/sms.md.
pub const LARAVEL_SMS_SNIPPET: &str = r#"// config/services.php
'paddock_sms' => env('PADDOCK_SMS_URL'),

// app/Providers/AppServiceProvider.php  (register)
if ($url = config('services.paddock_sms')) {
    // Twilio: swap the transport so https://api.twilio.com becomes the catcher.
    $this->app->singleton(\Twilio\Rest\Client::class, function () use ($url) {
        $http = new class($url) extends \Twilio\Http\CurlClient {
            public function __construct(private string $base) { parent::__construct(); }
            public function request($method, $url, $params = [], $data = [], $headers = [], $user = null, $password = null, $timeout = null): \Twilio\Http\Response {
                return parent::request($method, preg_replace('#^https://api\.twilio\.com#', $this->base, $url), $params, $data, $headers, $user, $password, $timeout);
            }
        };
        return new \Twilio\Rest\Client(env('TWILIO_ACCOUNT_SID'), env('TWILIO_AUTH_TOKEN'), null, null, $http);
    });
    // Vonage: the SDK takes both base URLs as client options.
    $this->app->singleton(\Vonage\Client::class, fn () => new \Vonage\Client(
        new \Vonage\Client\Credentials\Basic(env('VONAGE_KEY'), env('VONAGE_SECRET')),
        ['base_rest_url' => $url, 'base_api_url' => $url],
    ));
}"#;

// --------------------------------------------------------------------- diff

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Add,
    Update,
    Unchanged,
}

/// One planned key. Real values are kept for applying but never serialised;
/// `old`/`new` are the masked, printable forms.
#[derive(Debug, Clone, Serialize)]
pub struct Change {
    pub target: String,
    pub key: String,
    pub status: Status,
    pub secret: bool,
    pub old: Option<String>,
    pub new: String,
    #[serde(skip)]
    pub new_raw: String,
}

/// Compare a plan with the file. Later duplicates of a key in the plan win.
pub fn diff(env: &EnvFile, keys: &[(String, String, String)]) -> Vec<Change> {
    let mut last: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, (_, k, _)) in keys.iter().enumerate() {
        last.insert(k, i);
    }
    keys.iter()
        .enumerate()
        .filter(|(i, (_, k, _))| last[k.as_str()] == *i)
        .map(|(_, (target, key, value))| {
            let old = env.get(key);
            let status = match &old {
                None => Status::Add,
                Some(o) if o == value => Status::Unchanged,
                Some(_) => Status::Update,
            };
            Change {
                target: target.clone(),
                key: key.clone(),
                status,
                secret: is_secret_key(key),
                old: old.as_deref().map(|o| mask(key, o)),
                new: mask(key, value),
                new_raw: value.clone(),
            }
        })
        .collect()
}

/// Write the changed keys into `env`; returns how many lines changed.
pub fn apply(env: &mut EnvFile, changes: &[Change]) -> usize {
    let mut n = 0;
    for c in changes.iter().filter(|c| c.status != Status::Unchanged) {
        env.set(&c.key, &c.new_raw);
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "# App\nAPP_NAME=\"My App\"\nexport APP_ENV=local # keep\n\nMAIL_MAILER=log\nMAIL_HOST='mailhog'\nDB_PASSWORD=hunter2\nREDIS_HOST=127.0.0.1\n";

    fn svc(name: &str, engine: &str, port: u16, running: bool) -> Svc {
        Svc {
            secrets: Default::default(),
            name: name.into(),
            engine: engine.into(),
            port,
            running,
        }
    }

    #[test]
    fn remove_drops_every_assignment_and_keeps_the_rest() {
        let mut env = EnvFile::parse("# c\nA=1\nexport B=2\nA=3\nC=4\n");
        env.remove("A");
        env.remove("B");
        env.remove("NOPE");
        assert_eq!(env.render(), "# c\nC=4\n");
    }

    #[test]
    fn round_trips_untouched() {
        for s in [
            FIXTURE,
            "A=1\r\nB=2\r\n",
            "A=1",
            "",
            "\n\n# only comments\n",
        ] {
            assert_eq!(EnvFile::parse(s).render(), s);
        }
    }

    #[test]
    fn get_handles_quotes_export_and_comments() {
        let e = EnvFile::parse(FIXTURE);
        assert_eq!(e.get("APP_NAME").as_deref(), Some("My App"));
        assert_eq!(e.get("APP_ENV").as_deref(), Some("local"));
        assert_eq!(e.get("MAIL_HOST").as_deref(), Some("mailhog"));
        assert_eq!(e.get("NOPE"), None);
        // Commented-out assignments do not count.
        assert_eq!(EnvFile::parse("# A=1\n").get("A"), None);
    }

    #[test]
    fn set_edits_in_place_without_touching_other_lines() {
        let mut e = EnvFile::parse(FIXTURE);
        e.set("MAIL_MAILER", "smtp");
        e.set("APP_ENV", "staging");
        e.set("MAIL_HOST", "127.0.0.1");
        e.set("APP_NAME", "Other App");
        let out = e.render();
        assert!(out.contains("MAIL_MAILER=smtp\n"));
        // export prefix and the trailing comment survive.
        assert!(out.contains("export APP_ENV=staging # keep\n"));
        // Single quotes are kept when the value allows it, double stay double.
        assert!(out.contains("MAIL_HOST='127.0.0.1'\n"));
        assert!(out.contains("APP_NAME=\"Other App\"\n"));
        assert!(out.starts_with("# App\n"));
        assert!(out.contains("\n\nMAIL_MAILER"));
        assert!(out.contains("DB_PASSWORD=hunter2\n"));
    }

    #[test]
    fn set_appends_and_preserves_crlf() {
        let mut e = EnvFile::parse("A=1\r\n# c\r\nB=2");
        e.set("C", "3");
        e.set("D", "has space");
        assert_eq!(
            e.render(),
            "A=1\r\n# c\r\nB=2\r\nC=3\r\nD=\"has space\"\r\n"
        );
        let mut e = EnvFile::parse("A=1\r\n");
        e.set("A", "9");
        assert_eq!(e.render(), "A=9\r\n");
    }

    #[test]
    fn set_edits_the_effective_duplicate() {
        let mut e = EnvFile::parse("A=1\nA=2\n");
        e.set("A", "3");
        assert_eq!(e.render(), "A=1\nA=3\n");
    }

    #[test]
    fn quoting_of_special_values() {
        let mut e = EnvFile::new_for_test();
        e.set("A", "p@ss$word");
        e.set("B", "a#b");
        e.set("C", "null");
        e.set("D", "");
        assert_eq!(e.render(), "A='p@ss$word'\nB=\"a#b\"\nC=null\nD=\n");
    }

    impl EnvFile {
        fn new_for_test() -> EnvFile {
            EnvFile::parse("")
        }
    }

    #[test]
    fn masking() {
        assert_eq!(mask("DB_PASSWORD", "hunter2"), "****");
        assert_eq!(mask("DB_PASSWORD", ""), "");
        assert_eq!(mask("MAIL_PASSWORD", "null"), "null");
        assert_eq!(mask("AWS_SECRET_ACCESS_KEY", "abc"), "****");
        assert_eq!(mask("DB_HOST", "127.0.0.1"), "127.0.0.1");
        assert_eq!(
            mask("DATABASE_URL", "postgres://app:s3cr@127.0.0.1/app"),
            "postgres://app:****@127.0.0.1/app"
        );
    }

    #[test]
    fn php_plan_covers_mail_s3_redis_search_database() {
        let services = vec![
            svc("pg", "postgres", 5433, true),
            svc("cache", "redis", 6380, true),
            svc("files", "rustfs", 9000, true),
            svc("search", "meilisearch", 7700, true),
        ];
        let env = EnvFile::parse("DB_DATABASE=shop\n");
        let plan = build_plan(
            "Blog",
            Framework::LaravelPhp,
            &parse_target("all", &[]).unwrap(),
            &services,
            1025,
            &env,
            &[],
        );
        let get = |k: &str| {
            plan.keys
                .iter()
                .find(|(_, key, _)| key == k)
                .map(|(_, _, v)| v.as_str())
        };
        assert_eq!(get("MAIL_MAILER"), Some("smtp"));
        assert_eq!(get("MAIL_PORT"), Some("1025"));
        assert_eq!(get("MAIL_USERNAME"), Some("blog"));
        assert_eq!(get("FILESYSTEM_DISK"), Some("s3"));
        assert_eq!(get("AWS_USE_PATH_STYLE_ENDPOINT"), Some("true"));
        assert_eq!(get("AWS_ENDPOINT"), Some("http://127.0.0.1:9000"));
        assert_eq!(get("REDIS_PORT"), Some("6380"));
        assert_eq!(get("SCOUT_DRIVER"), Some("meilisearch"));
        assert_eq!(get("DB_CONNECTION"), Some("pgsql"));
        assert_eq!(get("DB_PORT"), Some("5433"));
        // The file's own database name is kept.
        assert_eq!(get("DB_DATABASE"), Some("shop"));
        // cache/queue are never part of `all`.
        assert_eq!(get("CACHE_STORE"), None);
        assert_eq!(get("QUEUE_CONNECTION"), None);
    }

    #[test]
    fn newer_engines_wire_by_name_and_never_through_all() {
        let services = vec![
            svc("mq", "rabbitmq", 5673, true),
            svc("bus", "nats", 4222, true),
            svc("ch", "clickhouse", 8123, true),
            svc("es", "elasticsearch", 9201, true),
            svc("kdb", "keydb", 6381, true),
            svc("crdb", "cockroachdb", 26257, true),
        ];
        let plan = |t: &str, fw: Framework| {
            let targets = parse_target(t, &[]).unwrap();
            build_plan(
                "shop",
                fw,
                &targets,
                &services,
                1025,
                &EnvFile::default(),
                &[],
            )
        };
        let val = |p: &Plan, k: &str| p.keys.iter().find(|x| x.1 == k).map(|x| x.2.clone());
        assert_eq!(
            parse_target("amqp", &[]).unwrap(),
            vec![Target::Extra("rabbitmq".into())]
        );
        assert_eq!(
            val(&plan("rabbitmq", Framework::LaravelPhp), "AMQP_URL").as_deref(),
            Some("amqp://guest:guest@127.0.0.1:5673")
        );
        assert_eq!(
            val(&plan("nats", Framework::LaravelGo), "NATS_URL").as_deref(),
            Some("nats://127.0.0.1:4222")
        );
        assert_eq!(
            val(&plan("clickhouse", Framework::Other), "CLICKHOUSE_URL").as_deref(),
            Some("http://127.0.0.1:8123")
        );
        // Elasticsearch is a search engine; KeyDB a Redis.
        assert_eq!(
            val(&plan("search", Framework::LaravelPhp), "ELASTICSEARCH_URL").as_deref(),
            Some("http://127.0.0.1:9201")
        );
        assert_eq!(
            val(&plan("redis", Framework::LaravelPhp), "REDIS_PORT").as_deref(),
            Some("6381")
        );
        // CockroachDB is a database over the Postgres wire, even for Go/Rust.
        for fw in [Framework::LaravelPhp, Framework::LaravelGo] {
            let p = plan("database", fw);
            assert_eq!(val(&p, "DB_USERNAME").as_deref(), Some("root"), "{fw:?}");
            assert!(val(&p, "DATABASE_URL")
                .unwrap()
                .ends_with("/shop?sslmode=disable"));
            assert!(p.notes.iter().any(|n| n.contains("CREATE DATABASE shop")));
        }
        // `all` is unchanged: none of the new names sneak in.
        let all = plan("all", Framework::LaravelPhp);
        for k in ["AMQP_URL", "NATS_URL", "CLICKHOUSE_URL"] {
            assert!(val(&all, k).is_none(), "{k}");
        }
        // Not running -> a note, no keys.
        let stopped = vec![svc("mq", "rabbitmq", 5672, false)];
        let p = build_plan(
            "x",
            Framework::LaravelPhp,
            &parse_target("rabbitmq", &[]).unwrap(),
            &stopped,
            1025,
            &EnvFile::default(),
            &[],
        );
        assert!(p.keys.is_empty() && p.notes.iter().any(|n| n.contains("not running")));
    }

    #[test]
    fn cache_target_suggests_when_asked() {
        let services = vec![svc("cache", "redis", 6379, true)];
        let p = build_plan(
            "x",
            Framework::LaravelPhp,
            &[Target::Cache],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        let keys: Vec<_> = p.keys.iter().map(|k| k.1.as_str()).collect();
        assert_eq!(keys, vec!["CACHE_STORE", "QUEUE_CONNECTION"]);
    }

    #[test]
    fn go_and_rust_use_documented_names() {
        let services = vec![
            svc("pg", "postgres", 5432, true),
            svc("cache", "valkey", 6379, true),
        ];
        for fw in [Framework::LaravelGo, Framework::LaravelRust] {
            let p = build_plan(
                "api",
                fw,
                &[
                    Target::Database,
                    Target::Redis,
                    Target::Mail,
                    Target::Search,
                    Target::Cache,
                ],
                &services,
                1025,
                &EnvFile::default(),
                &[],
            );
            let keys: Vec<_> = p
                .keys
                .iter()
                .map(|k| (k.1.as_str(), k.2.as_str()))
                .collect();
            assert!(keys.contains(&("DATABASE_URL", "postgres://postgres@127.0.0.1:5432/api")));
            // Laravel Rust's preset also sets DB_CONNECTION; Go's does not.
            assert_eq!(
                keys.iter().any(|k| k.0 == "DB_CONNECTION"),
                fw == Framework::LaravelRust
            );
            assert!(keys.contains(&("REDIS_URL", "redis://127.0.0.1:6379")));
            assert!(keys.contains(&("CACHE_STORE", "redis")));
            assert!(!keys
                .iter()
                .any(|k| k.0.starts_with("MAIL_") || k.0.starts_with("REDIS_HOST")));
            assert!(p.notes.iter().any(|n| n.contains("no built-in SMTP")));
            assert_eq!(
                keys.iter().any(|k| k.0 == "QUEUE_CONNECTION"),
                fw == Framework::LaravelGo
            );
        }
    }

    #[test]
    fn stopped_and_missing_services_become_notes() {
        let services = vec![svc("pg", "postgres", 5432, false)];
        let p = build_plan(
            "x",
            Framework::LaravelPhp,
            &[Target::Database, Target::Redis],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        assert!(p.keys.is_empty());
        assert!(p.notes.iter().any(|n| n.contains("not running")));
        assert!(p.notes.iter().any(|n| n.contains("no such service")));
    }

    #[test]
    fn wordpress_reports_constants_and_plans_no_env_keys() {
        let services = vec![svc("my", "mysql", 3307, true)];
        let p = build_plan(
            "wp",
            Framework::WordPress,
            &[Target::Database, Target::Mail],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        assert!(p.keys.is_empty());
        assert!(p
            .wp_constants
            .contains(&("DB_HOST".into(), "127.0.0.1:3307".into())));
        assert!(p.wp_constants.contains(&("DB_NAME".into(), "wp".into())));
    }

    #[test]
    fn custom_service_target() {
        let c = CustomService {
            name: "mailpit".into(),
            versions: vec!["1".into()],
            port: 8025,
            start: vec!["mailpit".into()],
            health: None,
            env: BTreeMap::from([("MAILPIT_URL".into(), "http://{host}:{port}".into())]),
        };
        let t = parse_target("mailpit", std::slice::from_ref(&c)).unwrap();
        let p = build_plan(
            "x",
            Framework::Other,
            &t,
            &[],
            1025,
            &EnvFile::default(),
            &[c],
        );
        assert_eq!(p.keys[0].2, "http://127.0.0.1:8025");
        assert!(parse_target("nope", &[]).is_err());
    }

    #[test]
    fn diff_and_apply_preserve_unrelated_content() {
        let mut env = EnvFile::parse(FIXTURE);
        let keys = vec![
            (
                "mail".to_string(),
                "MAIL_MAILER".to_string(),
                "smtp".to_string(),
            ),
            ("mail".into(), "MAIL_HOST".into(), "mailhog".into()),
            ("database".into(), "DB_PASSWORD".into(), "newpass".into()),
            ("mail".into(), "MAIL_PORT".into(), "1025".into()),
        ];
        let changes = diff(&env, &keys);
        let st = |k: &str| changes.iter().find(|c| c.key == k).unwrap();
        assert_eq!(st("MAIL_MAILER").status, Status::Update);
        assert_eq!(st("MAIL_HOST").status, Status::Unchanged);
        assert_eq!(st("MAIL_PORT").status, Status::Add);
        // Secrets are masked on both sides and absent from the JSON form.
        assert_eq!(st("DB_PASSWORD").old.as_deref(), Some("****"));
        assert_eq!(st("DB_PASSWORD").new, "****");
        let json = serde_json::to_string(&changes).unwrap();
        assert!(!json.contains("hunter2") && !json.contains("newpass"));

        assert_eq!(apply(&mut env, &changes), 3);
        let out = env.render();
        assert!(out.contains("# App\n"));
        assert!(out.contains("export APP_ENV=local # keep\n"));
        assert!(out.contains("MAIL_MAILER=smtp\n"));
        assert!(out.contains("DB_PASSWORD=newpass\n"));
        assert!(out.ends_with("MAIL_PORT=1025\n"));
    }

    #[test]
    fn framework_detection() {
        let d = std::env::temp_dir().join(format!("pdk-wire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(detect_framework(&d), Framework::Other);
        std::fs::write(d.join("go.mod"), "module x\nrequire go.laravel.com v0\n").unwrap();
        assert_eq!(detect_framework(&d), Framework::LaravelGo);
        std::fs::remove_file(d.join("go.mod")).unwrap();
        std::fs::write(
            d.join("Cargo.toml"),
            "[dependencies]\nlaravel-rust = \"0.1\"\n",
        )
        .unwrap();
        assert_eq!(detect_framework(&d), Framework::LaravelRust);
        std::fs::remove_file(d.join("Cargo.toml")).unwrap();
        std::fs::write(
            d.join("composer.json"),
            r#"{"require":{"laravel/framework":"^12"}}"#,
        )
        .unwrap();
        assert_eq!(detect_framework(&d), Framework::LaravelPhp);
        std::fs::remove_file(d.join("composer.json")).unwrap();
        std::fs::write(d.join("wp-config.php"), "<?php").unwrap();
        assert_eq!(detect_framework(&d), Framework::WordPress);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mail_plan_matches_what_a_laravel_app_needs() {
        let env = EnvFile::parse("MAIL_FROM_ADDRESS=\"hello@example.com\"\nMAIL_SCHEME=smtps\n");
        let p = build_plan(
            "Clinic",
            Framework::LaravelPhp,
            &[Target::Mail],
            &[],
            1025,
            &env,
            &[],
        );
        let get = |k: &str| {
            p.keys
                .iter()
                .find(|(_, key, _)| key == k)
                .map(|k| k.2.as_str())
        };
        assert_eq!(get("MAIL_MAILER"), Some("smtp"));
        assert_eq!(get("MAIL_HOST"), Some("127.0.0.1"));
        assert_eq!(get("MAIL_PASSWORD"), Some("null"));
        // Absent MAIL_ENCRYPTION means `tls` on older Laravel, so it is set.
        assert_eq!(get("MAIL_ENCRYPTION"), Some("null"));
        assert_eq!(get("MAIL_SCHEME"), Some("null"));
        assert_eq!(get("MAIL_FROM_ADDRESS"), Some("hello@clinic.test"));
        // A real sender is left alone.
        let env = EnvFile::parse("MAIL_FROM_ADDRESS=team@acme.io\n");
        let p = build_plan(
            "x",
            Framework::LaravelPhp,
            &[Target::Mail],
            &[],
            1025,
            &env,
            &[],
        );
        assert!(!p.keys.iter().any(|(_, k, _)| k == "MAIL_FROM_ADDRESS"));
        assert!(!p.keys.iter().any(|(_, k, _)| k == "MAIL_SCHEME"));
    }

    #[test]
    fn sms_plan_sets_url_and_dummies_but_keeps_real_credentials() {
        let env = EnvFile::parse("TWILIO_AUTH_TOKEN=real-token\n");
        let p = build_plan(
            "x",
            Framework::LaravelPhp,
            &[Target::Sms],
            &[],
            1025,
            &env,
            &[],
        );
        let get = |k: &str| {
            p.keys
                .iter()
                .find(|(_, key, _)| key == k)
                .map(|k| k.2.as_str())
        };
        assert!(get("PADDOCK_SMS_URL")
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        assert_eq!(get("TWILIO_AUTH_TOKEN"), None);
        assert_eq!(get("VONAGE_KEY"), Some("paddock"));
        assert!(p
            .notes
            .iter()
            .any(|n| n.contains("kept your existing TWILIO_AUTH_TOKEN")));
        // Not part of `all`.
        assert!(!parse_target("all", &[]).unwrap().contains(&Target::Sms));
        // Non-PHP frameworks get a note, not keys.
        let p = build_plan(
            "x",
            Framework::LaravelGo,
            &[Target::Sms],
            &[],
            1025,
            &env,
            &[],
        );
        assert!(p.keys.is_empty() && !p.notes.is_empty());
    }

    #[test]
    fn wordpress_takes_mysql_never_postgres_and_a_real_password() {
        let services = vec![
            svc("pg", "postgres", 5432, true),
            svc("my", "mysql", 3307, true),
        ];
        let p = build_plan(
            "wp",
            Framework::WordPress,
            &[Target::Database],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        assert!(
            p.wp_constants
                .contains(&("DB_HOST".into(), "127.0.0.1:3307".into())),
            "{:?}",
            p.wp_constants
        );
        assert!(p.wp_constants.contains(&("DB_USER".into(), "root".into())));
        let only_pg = vec![svc("pg", "postgres", 5432, true)];
        let p = build_plan(
            "wp",
            Framework::WordPress,
            &[Target::Database],
            &only_pg,
            1025,
            &EnvFile::default(),
            &[],
        );
        assert!(
            p.wp_constants.is_empty() && p.notes.iter().any(|n| n.contains("no such service")),
            "{:?}",
            p.notes
        );
    }

    #[test]
    fn wordpress_mail_asks_for_the_mu_plugin_not_a_constant() {
        let p = build_plan(
            "wp",
            Framework::WordPress,
            &[Target::Mail],
            &[],
            1026,
            &EnvFile::default(),
            &[],
        );
        assert_eq!(p.wp_mail_port, Some(1026));
        assert!(p.keys.is_empty() && p.wp_constants.is_empty());
    }

    #[test]
    fn bedrock_gets_env_keys_and_classic_gets_constants() {
        use crate::wordpress::{Layout, Multisite};
        let layout = |bedrock| Layout {
            docroot: "/s".into(),
            core: "/s".into(),
            config: "/s/wp-config.php".into(),
            content: "/s/wp-content".into(),
            bedrock,
            multisite: Multisite::No,
        };
        let services = vec![svc("my", "mysql", 3306, true)];
        let mut b = build_plan(
            "b",
            Framework::Bedrock,
            &[Target::Database],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        wordpress_plan(&mut b, Framework::Bedrock, &layout(true), "https://b.test");
        let keys: Vec<(&str, &str)> = b
            .keys
            .iter()
            .map(|(_, k, v)| (k.as_str(), v.as_str()))
            .collect();
        for want in [
            ("DB_NAME", "b"),
            ("DB_HOST", "127.0.0.1:3306"),
            ("WP_ENV", "development"),
            ("WP_HOME", "https://b.test"),
            ("WP_SITEURL", "${WP_HOME}/wp"),
            ("DISABLE_WP_CRON", "true"),
        ] {
            assert!(keys.contains(&want), "{want:?} in {keys:?}");
        }
        assert!(b.wp_constants.is_empty() && b.wp_cron);
        let mut c = build_plan(
            "c",
            Framework::WordPress,
            &[Target::Database],
            &services,
            1025,
            &EnvFile::default(),
            &[],
        );
        wordpress_plan(
            &mut c,
            Framework::WordPress,
            &layout(false),
            "https://c.test",
        );
        assert!(c.keys.is_empty());
        let names: Vec<&str> = c.wp_constants.iter().map(|(k, _)| k.as_str()).collect();
        for want in [
            "DB_NAME",
            "WP_HOME",
            "WP_SITEURL",
            "WP_DEBUG",
            "WP_DEBUG_LOG",
            "DISABLE_WP_CRON",
            "WP_ENVIRONMENT_TYPE",
        ] {
            assert!(names.contains(&want), "{want} in {names:?}");
        }
    }

    #[test]
    fn a_network_pins_only_its_main_host() {
        use crate::wordpress::{Layout, Multisite};
        let l = Layout {
            docroot: "/s".into(),
            core: "/s".into(),
            config: "/s/wp-config.php".into(),
            content: "/s/wp-content".into(),
            bedrock: false,
            multisite: Multisite::Subdomain,
        };
        let mut p = Plan::default();
        wordpress_plan(&mut p, Framework::WordPress, &l, "https://net.test");
        let names: Vec<&str> = p.wp_constants.iter().map(|(k, _)| k.as_str()).collect();
        assert!(
            names.contains(&"DOMAIN_CURRENT_SITE") && !names.contains(&"WP_HOME"),
            "{names:?}"
        );
        assert!(p
            .wp_constants
            .contains(&("DOMAIN_CURRENT_SITE".into(), "net.test".into())));
        assert!(p.notes.iter().any(|n| n.contains("wildcard")));
    }

    #[test]
    fn framework_detection_sees_bedrock_and_core_in_a_subfolder() {
        let d = std::env::temp_dir().join(format!("pdk-fw-bedrock-{}", std::process::id()));
        std::fs::create_dir_all(d.join("web/wp")).unwrap();
        std::fs::write(d.join("web/wp/wp-load.php"), "<?php").unwrap();
        assert_eq!(detect_framework(&d), Framework::Bedrock);
        let s = std::env::temp_dir().join(format!("pdk-fw-sub-{}", std::process::id()));
        std::fs::create_dir_all(s.join("wordpress")).unwrap();
        std::fs::write(s.join("wordpress/wp-load.php"), "<?php").unwrap();
        assert_eq!(detect_framework(&s), Framework::WordPress);
    }

    #[test]
    fn generated_secrets_are_written_and_a_missing_one_blanks_nothing() {
        let plan = |secret: &str| {
            let mut s = svc("vectors", "qdrant", 6333, true);
            s.secrets[0] = secret.into();
            let targets = parse_target("qdrant", &[]).unwrap();
            build_plan(
                "shop",
                Framework::LaravelPhp,
                &targets,
                &[s],
                1025,
                &EnvFile::parse(""),
                &[],
            )
            .keys
        };
        let has = |keys: &[(String, String, String)], v: &str| {
            keys.iter().any(|(_, k, x)| k == "QDRANT_API_KEY" && x == v)
        };
        assert!(has(&plan("abc"), "abc"));
        assert!(!plan("").iter().any(|(_, k, _)| k == "QDRANT_API_KEY"));
    }
}
