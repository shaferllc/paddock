//! `paddock mail forward` and `paddock mail smtp ...` — send a captured message
//! on to a real mailbox through an SMTP server you configure.
//!
//! The captured mail never leaves the machine on its own: nothing here runs
//! unless the user asked (CLI command or the confirmed dialog in the viewer).
//!
//! ## Credentials
//!
//! Profiles (host, port, username, tls, from) live in `~/.paddock/mail-smtp.toml`
//! (0600). The **password is never in that file**. On macOS it is a Keychain item
//! (written through `security -i` on stdin, so it is never on a command line);
//! elsewhere it is a 0600 file under `~/.paddock/secrets/`. It is read from stdin
//! (`--password-stdin`), never from an argument, is never printed, and is
//! scrubbed from any error message before it can reach a terminal or the UI.
//! `PADDOCK_SECRETS=file` forces the file store (tests use it, so they never
//! touch the real Keychain).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use super::mail;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_REPLY_LINE: u64 = 8 * 1024;
/// Forwarding refuses messages bigger than most servers accept anyway.
const MAX_FORWARD_BYTES: u64 = 25 * 1024 * 1024;
const KEYCHAIN_SERVICE: &str = "paddock-smtp";

// ------------------------------------------------------------------- profiles

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// Plain connection upgraded with STARTTLS (usually port 587).
    Starttls,
    /// TLS from the first byte (SMTPS, usually port 465).
    #[serde(rename = "tls")]
    Implicit,
    /// No encryption. Only sensible for a local relay.
    None,
}

impl std::str::FromStr for Tls {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "starttls" => Ok(Tls::Starttls),
            "tls" => Ok(Tls::Implicit),
            "none" => Ok(Tls::None),
            o => bail!("unknown --tls `{o}` (starttls|tls|none)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub tls: Tls,
    /// Envelope sender. Defaults to the message's own From address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfileFile {
    #[serde(default)]
    profiles: BTreeMap<String, Profile>,
}

/// Profile names become file names and Keychain accounts.
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn profiles_path(home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_core::paths::paddock_dir(home)?.join("mail-smtp.toml"))
}

fn load_profiles(home: Option<&str>) -> Result<ProfileFile> {
    let path = profiles_path(home)?;
    match std::fs::read_to_string(&path) {
        Ok(raw) if raw.trim().is_empty() => Ok(ProfileFile::default()),
        Ok(raw) => toml::from_str(&raw).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ProfileFile::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

fn save_profiles(home: Option<&str>, f: &ProfileFile) -> Result<()> {
    let path = profiles_path(home)?;
    write_private(&path, toml::to_string_pretty(f)?.as_bytes())
}

/// Create/replace `path` with mode 0600 from the first byte (no window where it
/// is world-readable), via a temp file and rename.
fn write_private(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .with_context(|| format!("writing {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all().ok();
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

// -------------------------------------------------------------- secret storage

fn use_keychain() -> bool {
    cfg!(target_os = "macos")
        && std::env::var("PADDOCK_SECRETS").map_or(true, |v| !v.eq_ignore_ascii_case("file"))
}

fn secret_file(home: Option<&str>, name: &str) -> Result<PathBuf> {
    Ok(paddock_core::paths::paddock_dir(home)?
        .join("secrets")
        .join(format!("smtp-{name}")))
}

/// Run one `security` command given on stdin, so a password in it never
/// appears in the process list.
fn security_stdin(command: &str) -> Result<std::process::Output> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running the `security` tool")?;
    child
        .stdin
        .take()
        .context("no stdin")?
        .write_all(format!("{command}\n").as_bytes())?;
    Ok(child.wait_with_output()?)
}

fn secret_set(home: Option<&str>, name: &str, password: &str) -> Result<()> {
    if !valid_name(name) {
        bail!("invalid profile name");
    }
    if use_keychain() {
        // Base64 keeps the value free of quotes and non-printable bytes, which
        // is also what makes it round-trip through `find-generic-password -w`.
        let cmd = format!(
            "add-generic-password -U -s \"{KEYCHAIN_SERVICE}\" -a \"{name}\" -w \"{}\"",
            B64.encode(password)
        );
        let out = security_stdin(&cmd)?;
        // `security -i` exits 0 even when the command failed; look at stderr.
        let err = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() || err.contains("security:") || err.contains("error") {
            bail!("the Keychain refused to store the password");
        }
        return Ok(());
    }
    write_private(&secret_file(home, name)?, password.as_bytes())
}

fn secret_get(home: Option<&str>, name: &str) -> Result<Option<String>> {
    if !valid_name(name) {
        bail!("invalid profile name");
    }
    if use_keychain() {
        let out = std::process::Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                name,
                "-w",
            ])
            .output()
            .context("running the `security` tool")?;
        if !out.status.success() {
            return Ok(None);
        }
        let b64 = String::from_utf8_lossy(&out.stdout);
        let raw = B64.decode(b64.trim()).context("unreadable Keychain item")?;
        return Ok(Some(
            String::from_utf8(raw).context("unreadable Keychain item")?,
        ));
    }
    match std::fs::read_to_string(secret_file(home, name)?) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).context("reading the stored password"),
    }
}

fn secret_delete(home: Option<&str>, name: &str) -> Result<()> {
    if !valid_name(name) {
        return Ok(());
    }
    if use_keychain() {
        let _ = std::process::Command::new("/usr/bin/security")
            .args([
                "delete-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                name,
            ])
            .output();
        return Ok(());
    }
    let _ = std::fs::remove_file(secret_file(home, name)?);
    Ok(())
}

/// Remove every occurrence of the password (and its base64, which is what
/// AUTH PLAIN/LOGIN put on the wire) from text about to be shown.
fn scrub(text: &str, password: Option<&str>) -> String {
    let mut out = text.to_string();
    if let Some(p) = password.filter(|p| !p.is_empty()) {
        out = out.replace(p, "***");
        out = out.replace(&B64.encode(p), "***");
    }
    out
}

// ------------------------------------------------------------------ transport

enum Stream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // An extra trust anchor, for a relay with a private CA (and for tests).
    if let Some(path) = std::env::var_os("PADDOCK_SMTP_CA_FILE") {
        let pem = std::fs::read(&path).context("reading PADDOCK_SMTP_CA_FILE")?;
        for cert in rustls_pemfile::certs(&mut pem.as_slice()).flatten() {
            roots.add(cert).ok();
        }
    }
    // Name the provider: the build also pulls in other rustls backends, and
    // `builder()` panics when it cannot pick one.
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .context("TLS setup")?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(cfg))
}

fn wrap_tls(tcp: TcpStream, host: &str) -> Result<Stream> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| anyhow::anyhow!("`{host}` is not a valid server name"))?;
    let conn = rustls::ClientConnection::new(tls_config()?, name).context("TLS setup")?;
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
}

struct Client {
    r: BufReader<Stream>,
}

/// A parsed SMTP reply: the three-digit code and every line's text.
struct Reply {
    code: u16,
    lines: Vec<String>,
}

impl Reply {
    fn text(&self) -> String {
        self.lines.join(" ")
    }
    fn advertises(&self, ext: &str) -> bool {
        self.lines.iter().any(|l| {
            let u = l.to_ascii_uppercase();
            u == ext || u.starts_with(&format!("{ext} ")) || u.starts_with(&format!("{ext}="))
        })
    }
}

impl Client {
    fn send(&mut self, line: &str) -> Result<()> {
        let w = self.r.get_mut();
        w.write_all(line.as_bytes())?;
        w.write_all(b"\r\n")?;
        w.flush()?;
        Ok(())
    }

    fn reply(&mut self) -> Result<Reply> {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            // Bounded: a hostile server cannot make us buffer without limit.
            let n = (&mut self.r).take(MAX_REPLY_LINE).read_line(&mut line)?;
            if n == 0 {
                bail!("the server closed the connection");
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.len() < 3 || !line.is_char_boundary(3) {
                bail!("unexpected reply from the server");
            }
            let code: u16 = line[..3]
                .parse()
                .map_err(|_| anyhow::anyhow!("unexpected reply from the server"))?;
            let more = line.as_bytes().get(3) == Some(&b'-');
            lines.push(line.get(4..).unwrap_or("").to_string());
            if !more {
                return Ok(Reply { code, lines });
            }
            if lines.len() > 200 {
                bail!("the server sent an endless reply");
            }
        }
    }

    fn expect(&mut self, class: u16) -> Result<Reply> {
        let r = self.reply()?;
        if r.code / 100 != class {
            bail!("the server replied {} {}", r.code, r.text());
        }
        Ok(r)
    }

    /// A login step. A rejection reports only the code: servers sometimes echo
    /// the credentials they were sent, and this text reaches the terminal and the UI.
    fn auth(&mut self, line: &str, class: u16) -> Result<Reply> {
        self.send(line)?;
        let r = self.reply()?;
        if r.code / 100 != class {
            bail!("the server rejected the login ({})", r.code);
        }
        Ok(r)
    }

    fn command(&mut self, line: &str, class: u16) -> Result<Reply> {
        self.send(line)?;
        self.expect(class)
    }

    /// Replace the transport with `f(old)`. Nothing may be buffered: bytes that
    /// arrived before the TLS handshake were not sent over TLS.
    fn upgrade(self, host: &str) -> Result<Client> {
        if !self.r.buffer().is_empty() {
            bail!("the server sent data before the TLS handshake; refusing to continue");
        }
        let Stream::Plain(tcp) = self.r.into_inner() else {
            bail!("already using TLS");
        };
        Ok(Client {
            r: BufReader::new(wrap_tls(tcp, host)?),
        })
    }
}

fn connect(p: &Profile) -> Result<Client> {
    let addr = (p.host.as_str(), p.port)
        .to_socket_addrs()
        .with_context(|| format!("looking up {}", p.host))?
        .next()
        .with_context(|| format!("no address for {}", p.host))?;
    let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .with_context(|| format!("connecting to {}:{}", p.host, p.port))?;
    tcp.set_read_timeout(Some(IO_TIMEOUT))?;
    tcp.set_write_timeout(Some(IO_TIMEOUT))?;
    let stream = match p.tls {
        Tls::Implicit => wrap_tls(tcp, &p.host)?,
        _ => Stream::Plain(tcp),
    };
    Ok(Client {
        r: BufReader::new(stream),
    })
}

/// Greeting, EHLO, optional STARTTLS, optional AUTH. Returns a client that is
/// ready for `MAIL FROM`. Never downgrades: if STARTTLS was asked for and the
/// server does not offer it, this fails instead of sending credentials in clear.
fn open(p: &Profile, password: Option<&str>) -> Result<Client> {
    let mut c = connect(p)?;
    c.expect(2)?;
    let mut ehlo = c.command("EHLO paddock.local", 2)?;
    if p.tls == Tls::Starttls {
        if !ehlo.advertises("STARTTLS") {
            bail!("the server does not offer STARTTLS; refusing to send without encryption");
        }
        c.command("STARTTLS", 2)?;
        c = c.upgrade(&p.host)?;
        ehlo = c.command("EHLO paddock.local", 2)?;
    }
    if let (Some(user), Some(pw)) = (p.username.as_deref(), password) {
        if !ehlo.advertises("AUTH") {
            bail!("the server does not offer authentication, but the profile has a username");
        }
        let mechs = ehlo
            .lines
            .iter()
            .filter(|l| l.to_ascii_uppercase().starts_with("AUTH"))
            .map(|l| l.to_ascii_uppercase())
            .collect::<Vec<_>>()
            .join(" ");
        if mechs.contains("PLAIN") {
            let blob = B64.encode(format!("\0{user}\0{pw}"));
            c.auth(&format!("AUTH PLAIN {blob}"), 2)?;
        } else if mechs.contains("LOGIN") {
            c.auth("AUTH LOGIN", 3)?;
            c.auth(&B64.encode(user), 3)?;
            c.auth(&B64.encode(pw), 2)?;
        } else {
            bail!("the server offers no supported login method (PLAIN or LOGIN)");
        }
    }
    Ok(c)
}

/// An address safe to put inside `<...>` in an SMTP command.
pub fn valid_address(a: &str) -> bool {
    let a = a.trim();
    a.len() <= 254
        && a.matches('@').count() == 1
        && !a.starts_with('@')
        && !a.ends_with('@')
        && !a.contains(|c: char| c.is_whitespace() || c.is_control() || "<>\"(),;:\\".contains(c))
}

fn send_message(c: &mut Client, from: &str, to: &[String], data: &[u8]) -> Result<String> {
    c.command(&format!("MAIL FROM:<{from}>"), 2)?;
    for r in to {
        c.command(&format!("RCPT TO:<{r}>"), 2)?;
    }
    c.command("DATA", 3)?;
    {
        let w = c.r.get_mut();
        w.write_all(data)?;
        w.write_all(b".\r\n")?;
        w.flush()?;
    }
    let done = c.expect(2)?;
    let _ = c.send("QUIT");
    Ok(done.text())
}

// --------------------------------------------------------------- message data

/// Headers the sink adds for its own bookkeeping. They are not part of the
/// original message and `X-Envelope-To` would leak the original recipients.
const INTERNAL_HEADERS: &[&str] = &[
    "x-paddock-mailbox",
    "x-dpl-mailbox",
    "x-envelope-from",
    "x-envelope-to",
];

/// Turn a stored `.eml` into SMTP DATA: internal headers dropped,
/// `X-Forwarded-By` added, CRLF line endings, dot-stuffed, CRLF-terminated.
pub fn prepare_data(raw: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(raw);
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let (head, body) = match normalized.split_once("\n\n") {
        Some((h, b)) => (h.to_string(), Some(b.to_string())),
        None => (normalized.clone(), None),
    };

    let mut kept: Vec<&str> = Vec::new();
    let mut dropping = false;
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if !dropping {
                kept.push(line);
            }
            continue;
        }
        let name = line.split(':').next().unwrap_or("").to_ascii_lowercase();
        dropping = INTERNAL_HEADERS.contains(&name.as_str());
        if !dropping {
            kept.push(line);
        }
    }

    let mut out = format!("X-Forwarded-By: paddock {}\n", env!("CARGO_PKG_VERSION"));
    out.push_str(&kept.join("\n"));
    out.push_str("\n\n");
    if let Some(b) = body {
        out.push_str(&b);
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }

    let mut wire = Vec::with_capacity(out.len() + out.len() / 40);
    for line in out.lines() {
        if line.starts_with('.') {
            wire.push(b'.');
        }
        wire.extend_from_slice(line.as_bytes());
        wire.extend_from_slice(b"\r\n");
    }
    wire
}

/// The bare address inside a `From` value such as `Name <a@b.test>`.
fn bare_address(s: &str) -> String {
    let s = s.split(',').next().unwrap_or("").trim();
    match (s.find('<'), s.rfind('>')) {
        (Some(a), Some(b)) if a < b => s[a + 1..b].trim().to_string(),
        _ => s.to_string(),
    }
}

// ------------------------------------------------------------------- commands

pub struct AddArgs {
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub tls: Tls,
    pub from: Option<String>,
    pub password_stdin: bool,
}

fn read_password_stdin() -> Result<String> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .take(4096)
        .read_line(&mut line)
        .context("reading the password from stdin")?;
    let pw = line.trim_end_matches(['\r', '\n']).to_string();
    if pw.is_empty() {
        bail!("no password on stdin");
    }
    Ok(pw)
}

pub fn smtp_add(home: Option<&str>, a: AddArgs, json: bool) -> Result<()> {
    if !valid_name(&a.name) {
        bail!("profile names use letters, digits, `-`, `_` and `.` (max 40)");
    }
    if a.host.trim().is_empty() || a.host.contains(|c: char| c.is_whitespace() || c == '/') {
        bail!("invalid --host");
    }
    if let Some(f) = &a.from {
        if !valid_address(f) {
            bail!("--from is not a valid address");
        }
    }
    let port = a.port.unwrap_or(match a.tls {
        Tls::Implicit => 465,
        Tls::Starttls => 587,
        Tls::None => 25,
    });
    let password = if a.password_stdin {
        Some(read_password_stdin()?)
    } else {
        None
    };
    if password.is_some() && a.username.is_none() {
        bail!("--password-stdin needs --username");
    }
    let mut f = load_profiles(home)?;
    f.profiles.insert(
        a.name.clone(),
        Profile {
            host: a.host.trim().to_string(),
            port,
            username: a.username.filter(|u| !u.is_empty()),
            tls: a.tls,
            from: a.from,
        },
    );
    if let Some(pw) = &password {
        secret_set(home, &a.name, pw)
            .map_err(|e| anyhow::anyhow!(scrub(&format!("{e:#}"), Some(pw))))?;
    }
    save_profiles(home, &f)?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "name": a.name, "saved": true, "password_stored": password.is_some() })
        );
    } else {
        println!(
            "Saved SMTP profile `{}`{}.",
            a.name,
            if password.is_some() {
                " (password stored securely)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

pub fn smtp_list(home: Option<&str>, json: bool) -> Result<()> {
    let f = load_profiles(home)?;
    let rows: Vec<serde_json::Value> = f
        .profiles
        .iter()
        .map(|(name, p)| {
            serde_json::json!({
                "name": name, "host": p.host, "port": p.port, "username": p.username,
                "tls": p.tls, "from": p.from,
                // Whether one is stored, never what it is.
                "has_password": p.username.is_some() && secret_get(home, name).ok().flatten().is_some(),
            })
        })
        .collect();
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!("No SMTP profiles. Add one with `paddock mail smtp add <name> --host ...`.");
        return Ok(());
    }
    println!("{:<16}  {:<28}  {:<8}  USER", "NAME", "SERVER", "TLS");
    for (name, p) in &f.profiles {
        println!(
            "{name:<16}  {:<28}  {:<8}  {}",
            format!("{}:{}", p.host, p.port),
            format!("{:?}", p.tls).to_lowercase(),
            p.username.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

pub fn smtp_remove(home: Option<&str>, name: &str) -> Result<()> {
    let mut f = load_profiles(home)?;
    if f.profiles.remove(name).is_none() {
        bail!("no SMTP profile `{name}`");
    }
    save_profiles(home, &f)?;
    secret_delete(home, name)?;
    println!("Removed SMTP profile `{name}` and its stored password.");
    Ok(())
}

fn profile_and_password(home: Option<&str>, name: &str) -> Result<(Profile, Option<String>)> {
    let f = load_profiles(home)?;
    let p = f
        .profiles
        .get(name)
        .cloned()
        .with_context(|| format!("no SMTP profile `{name}` (see `paddock mail smtp list`)"))?;
    let pw = if p.username.is_some() {
        secret_get(home, name)?
    } else {
        None
    };
    if p.username.is_some() && pw.is_none() {
        bail!("profile `{name}` has a username but no stored password; re-add it with --password-stdin");
    }
    Ok((p, pw))
}

pub fn smtp_test(home: Option<&str>, name: &str, json: bool) -> Result<()> {
    let (p, pw) = profile_and_password(home, name)?;
    let result = open(&p, pw.as_deref()).map(|mut c| {
        let _ = c.send("QUIT");
    });
    if let Err(e) = result {
        return Err(anyhow::anyhow!(scrub(&format!("{e:#}"), pw.as_deref())));
    }
    if json {
        println!("{}", serde_json::json!({ "name": name, "ok": true }));
    } else {
        println!(
            "Connected to {}:{} and signed in. Profile `{name}` works.",
            p.host, p.port
        );
    }
    Ok(())
}

pub fn forward(
    home: Option<&str>,
    id: &str,
    to: &[String],
    profile: Option<&str>,
    json: bool,
) -> Result<()> {
    if to.iter().any(|t| t.contains(|c: char| c.is_control())) {
        bail!("recipient addresses cannot contain control characters");
    }
    let to: Vec<String> = to
        .iter()
        .flat_map(|t| t.split(','))
        .map(bare_address)
        .filter(|t| !t.is_empty())
        .collect();
    if to.is_empty() {
        bail!("--to is required");
    }
    if to.len() > 20 {
        bail!("too many recipients (max 20)");
    }
    if let Some(bad) = to.iter().find(|a| !valid_address(a)) {
        bail!("`{bad}` is not a valid email address");
    }

    let name = match profile {
        Some(n) => n.to_string(),
        None => {
            let f = load_profiles(home)?;
            match f.profiles.len() {
                0 => bail!(
                    "no SMTP profile yet. Add one with `paddock mail smtp add <name> --host ...`"
                ),
                1 => f.profiles.keys().next().cloned().unwrap_or_default(),
                _ => bail!(
                    "several SMTP profiles ({}); choose one with --smtp-profile",
                    f.profiles.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            }
        }
    };
    let (p, pw) = profile_and_password(home, &name)?;

    let dir = paddock_core::paths::mail_dir(home)?;
    let path = mail::path_for(&dir, id);
    let meta = std::fs::metadata(&path).with_context(|| format!("no message {id}"))?;
    if meta.len() > MAX_FORWARD_BYTES {
        bail!("message is too large to forward (limit 25 MB)");
    }
    let raw = std::fs::read(&path).with_context(|| format!("no message {id}"))?;
    let parsed = mail::parse(&path).with_context(|| format!("no message {id}"))?;
    let from = p.from.clone().unwrap_or_else(|| bare_address(&parsed.from));
    if !valid_address(&from) {
        bail!("no usable sender address: set `--from` on the SMTP profile");
    }

    let data = prepare_data(&raw);
    let result = open(&p, pw.as_deref()).and_then(|mut c| send_message(&mut c, &from, &to, &data));
    let reply = result.map_err(|e| anyhow::anyhow!(scrub(&format!("{e:#}"), pw.as_deref())))?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "forwarded": true, "id": id, "to": to, "profile": name, "reply": reply })
        );
    } else {
        println!(
            "Forwarded {id} to {} through `{name}` ({reply}).",
            to.join(", ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn profile_names_are_filename_safe() {
        assert!(valid_name("work"));
        assert!(valid_name("my-relay_2.test"));
        for bad in ["", ".hidden", "../x", "a/b", "a b", &"x".repeat(41), "a\0b"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn addresses_cannot_inject_smtp_commands() {
        assert!(valid_address("a@b.test"));
        assert!(valid_address("first.last+tag@sub.b.test"));
        for bad in [
            "a@b.test\r\nRCPT TO:<x@y>",
            "a b@c.test",
            "<a@b.test>",
            "a@b@c",
            "@b.test",
            "a@",
            "plain",
            "a@b.test>",
        ] {
            assert!(!valid_address(bad), "{bad:?}");
        }
        assert_eq!(bare_address("Ada <ada@x.test>, b@y.test"), "ada@x.test");
        assert_eq!(bare_address("ada@x.test"), "ada@x.test");
    }

    #[test]
    fn data_drops_internal_headers_and_adds_forwarded_by() {
        let raw = b"X-Paddock-Mailbox: blog\nX-Envelope-To: secret@x.test,\n other@x.test\nFrom: a@b.test\nSubject: Hi\n\nbody\n";
        let out = String::from_utf8(prepare_data(raw)).unwrap();
        assert!(out.starts_with("X-Forwarded-By: paddock "), "{out}");
        assert!(!out.to_lowercase().contains("x-paddock-mailbox"));
        assert!(!out.to_lowercase().contains("x-envelope-to"));
        assert!(
            !out.contains("other@x.test"),
            "folded continuation also dropped"
        );
        assert!(
            out.contains("From: a@b.test\r\nSubject: Hi\r\n\r\nbody\r\n"),
            "{out:?}"
        );
    }

    #[test]
    fn data_is_crlf_dot_stuffed_and_terminated() {
        let out =
            String::from_utf8(prepare_data(b"Subject: x\n\n.hidden\nline\r\n..two\nend")).unwrap();
        assert!(
            out.contains("\r\n\r\n..hidden\r\nline\r\n...two\r\nend\r\n"),
            "{out:?}"
        );
        assert!(out.ends_with("\r\n"));
        assert!(!out.contains("\n\n"));
        // Every LF is preceded by CR.
        assert_eq!(out.matches('\n').count(), out.matches("\r\n").count());
    }

    #[test]
    fn a_header_only_message_still_gets_a_blank_line() {
        let out = String::from_utf8(prepare_data(b"Subject: x")).unwrap();
        assert!(out.contains("Subject: x\r\n\r\n"), "{out:?}");
    }

    #[test]
    fn scrub_removes_the_password_and_its_base64() {
        let pw = "hunter2";
        let s = format!(
            "bad login {pw} / {} / {}",
            B64.encode(pw),
            B64.encode(format!("\0u\0{pw}"))
        );
        let out = scrub(&s, Some(pw));
        assert!(!out.contains(pw) && !out.contains(&B64.encode(pw)));
        assert_eq!(scrub("untouched", None), "untouched");
        assert_eq!(scrub("untouched", Some("")), "untouched");
    }

    #[test]
    fn tls_names_parse_and_serialize_lowercase() {
        assert_eq!("STARTTLS".parse::<Tls>().unwrap(), Tls::Starttls);
        assert_eq!("tls".parse::<Tls>().unwrap(), Tls::Implicit);
        assert_eq!("none".parse::<Tls>().unwrap(), Tls::None);
        assert!("ssl".parse::<Tls>().is_err());
        assert_eq!(
            serde_json::to_string(&Tls::Starttls).unwrap(),
            "\"starttls\""
        );
    }

    #[test]
    fn profile_file_round_trips_without_any_password_field() {
        let mut f = ProfileFile::default();
        f.profiles.insert(
            "w".into(),
            Profile {
                host: "h".into(),
                port: 587,
                username: Some("u".into()),
                tls: Tls::Starttls,
                from: None,
            },
        );
        let s = toml::to_string_pretty(&f).unwrap();
        assert!(!s.to_lowercase().contains("password"), "{s}");
        let back: ProfileFile = toml::from_str(&s).unwrap();
        assert_eq!(back.profiles["w"].port, 587);
    }

    #[test]
    fn reply_extensions_are_matched_case_insensitively() {
        let r = Reply {
            code: 250,
            lines: vec![
                "mail".into(),
                "starttls".into(),
                "AUTH PLAIN LOGIN".into(),
                "SIZE 100".into(),
            ],
        };
        assert!(r.advertises("STARTTLS") && r.advertises("AUTH") && r.advertises("SIZE"));
        assert!(!r.advertises("PIPELINING"));
        // `AUTH=PLAIN` (old servers) counts too.
        let old = Reply {
            code: 250,
            lines: vec!["AUTH=LOGIN".into()],
        };
        assert!(old.advertises("AUTH"));
    }

    /// A one-connection scripted SMTP server: returns (port, join handle that
    /// yields everything the client sent).
    fn fake_server(ehlo: &'static [&'static str]) -> (u16, std::thread::JoinHandle<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut w = s;
            let mut seen = String::new();
            w.write_all(b"220 fake\r\n").unwrap();
            let mut in_data = false;
            let mut login_steps = 0;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                seen.push_str(&line);
                if login_steps > 0 {
                    login_steps -= 1;
                    let r: &[u8] = if login_steps == 0 {
                        b"235 ok\r\n"
                    } else {
                        b"334 next\r\n"
                    };
                    w.write_all(r).unwrap();
                    continue;
                }
                if in_data {
                    if line == ".\r\n" {
                        in_data = false;
                        w.write_all(b"250 queued as 42\r\n").unwrap();
                    }
                    continue;
                }
                let u = line.to_ascii_uppercase();
                if u.starts_with("EHLO") {
                    let n = ehlo.len();
                    for (i, e) in ehlo.iter().enumerate() {
                        let sep = if i + 1 < n { '-' } else { ' ' };
                        write!(w, "250{sep}{e}\r\n").unwrap();
                    }
                } else if u.starts_with("DATA") {
                    in_data = true;
                    w.write_all(b"354 go\r\n").unwrap();
                } else if u.starts_with("QUIT") {
                    w.write_all(b"221 bye\r\n").unwrap();
                    break;
                } else if u.starts_with("AUTH LOGIN") {
                    login_steps = 2;
                    w.write_all(b"334 user\r\n").unwrap();
                } else if u.starts_with("AUTH") {
                    w.write_all(b"235 ok\r\n").unwrap();
                } else {
                    w.write_all(b"250 ok\r\n").unwrap();
                }
            }
            seen
        });
        (port, h)
    }

    fn profile(port: u16, tls: Tls, user: Option<&str>) -> Profile {
        Profile {
            host: "127.0.0.1".into(),
            port,
            username: user.map(Into::into),
            tls,
            from: None,
        }
    }

    #[test]
    fn delivers_with_auth_plain_over_a_plain_connection() {
        let (port, h) = fake_server(&["fake", "AUTH PLAIN LOGIN"]);
        let p = profile(port, Tls::None, Some("ada"));
        let mut c = open(&p, Some("s3cret")).unwrap();
        let reply = send_message(
            &mut c,
            "a@b.test",
            &["c@d.test".into()],
            &prepare_data(b"Subject: x\n\nhi\n"),
        )
        .unwrap();
        assert!(reply.contains("queued as 42"));
        let seen = h.join().unwrap();
        assert!(
            seen.contains(&format!("AUTH PLAIN {}", B64.encode("\0ada\0s3cret"))),
            "{seen}"
        );
        assert!(seen.contains("MAIL FROM:<a@b.test>\r\n"));
        assert!(seen.contains("RCPT TO:<c@d.test>\r\n"));
        assert!(seen.contains("X-Forwarded-By: paddock"));
    }

    #[test]
    fn falls_back_to_auth_login() {
        let (port, h) = fake_server(&["fake", "AUTH LOGIN"]);
        let mut c = open(&profile(port, Tls::None, Some("ada")), Some("pw")).unwrap();
        let _ = c.send("QUIT");
        let seen = h.join().unwrap();
        assert!(seen.contains("AUTH LOGIN\r\n"), "{seen}");
        assert!(seen.contains(&format!("{}\r\n", B64.encode("ada"))));
    }

    #[test]
    fn starttls_is_refused_not_downgraded_when_not_offered() {
        let (port, h) = fake_server(&["fake"]);
        let err = open(&profile(port, Tls::Starttls, Some("ada")), Some("pw"))
            .err()
            .expect("must fail");
        assert!(format!("{err:#}").contains("STARTTLS"), "{err:#}");
        let seen = h.join().unwrap_or_default();
        assert!(
            !seen.contains("AUTH"),
            "credentials must not be sent: {seen}"
        );
    }

    #[test]
    fn a_server_rejection_is_an_error_with_its_text() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.write_all(b"554 no service for you\r\n").unwrap();
        });
        let err = open(&profile(port, Tls::None, None), None).err().unwrap();
        assert!(format!("{err:#}").contains("554"), "{err:#}");
    }

    #[test]
    fn oversized_or_malformed_reply_lines_are_rejected() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let _ = s.write_all(b"hello\r\n");
        });
        let err = open(&profile(port, Tls::None, None), None).err().unwrap();
        assert!(format!("{err:#}").contains("unexpected reply"), "{err:#}");
    }
}
