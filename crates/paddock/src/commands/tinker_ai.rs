//! `paddock tinker ai …`: the Tinker AI assistant backend.
//!
//! API keys live here, never in the webview. The UI shells out to this module:
//!
//! * `ai key set|clear|status` store/remove/report keys (stdin only, OS keychain).
//! * `ai chat --provider P --model M` reads one JSON request on stdin and streams
//!   NDJSON `{t:"delta",text}` / `{t:"done"}` / `{t:"error",message}` on stdout.
//! * `ai files` / `ai file` list and read project files under a site root (size capped),
//!   which the UI shows to the user before they are sent.
//!
//! Nothing here ever prints, logs or returns a key: error text is run through [`redact`]
//! and the key type has a redacting `Debug`.

use anyhow::{bail, Context, Result};
use clap::{Subcommand, ValueEnum};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt;
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};

pub const KEY_SERVICE: &str = "paddock-ai";
const MAX_STDIN: u64 = 4 * 1024 * 1024;
const MAX_CODE: usize = 60_000;
const MAX_OUTPUT: usize = 40_000;
const MAX_FILE_BYTES: u64 = 64 * 1024;
const MAX_FILES: usize = 6;
const MAX_MESSAGES: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Provider {
    Anthropic,
    Openai,
    Mistral,
    Custom,
}

impl Provider {
    pub fn id(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::Openai => "openai",
            Provider::Mistral => "mistral",
            Provider::Custom => "custom",
        }
    }
    const ALL: [Provider; 4] = [
        Provider::Anthropic,
        Provider::Openai,
        Provider::Mistral,
        Provider::Custom,
    ];
}

#[derive(Subcommand, Debug)]
pub enum AiCmd {
    /// Store or remove an API key (the key is read from stdin, never from argv).
    Key {
        #[command(subcommand)]
        cmd: KeyCmd,
    },
    /// Stream a chat completion. Reads a JSON request from stdin; prints NDJSON.
    Chat {
        #[arg(long, value_enum)]
        provider: Provider,
        #[arg(long)]
        model: String,
        /// Base URL for `custom` (OpenAI-compatible), e.g. http://localhost:11434/v1
        #[arg(long)]
        base_url: Option<String>,
        /// Accepted for symmetry with the docs; output is always streamed NDJSON.
        #[arg(long)]
        stream: bool,
        /// Print the exact request that would be sent (without any key) and exit.
        #[arg(long)]
        dry_run: bool,
    },
    /// List project files under a site root (for the `@file` picker).
    Files {
        #[arg(long)]
        root: String,
        #[arg(long, default_value = "")]
        query: String,
    },
    /// Read one project file under a site root, size capped.
    File {
        #[arg(long)]
        root: String,
        #[arg(long)]
        path: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum KeyCmd {
    /// Read a key from stdin and store it in the OS keychain.
    Set {
        #[arg(value_enum)]
        provider: Provider,
    },
    /// Remove a stored key.
    Clear {
        #[arg(value_enum)]
        provider: Provider,
    },
    /// Which providers have a key (never the key itself).
    Status,
}

pub fn run(home: Option<&str>, cmd: AiCmd) -> Result<()> {
    match cmd {
        AiCmd::Key { cmd } => match cmd {
            KeyCmd::Set { provider } => {
                let mut s = String::new();
                std::io::stdin()
                    .take(8192)
                    .read_to_string(&mut s)
                    .context("reading the key from stdin")?;
                key_set(home, provider, &s)?;
                println!("{}", json!({ "ok": true, "provider": provider.id() }));
                Ok(())
            }
            KeyCmd::Clear { provider } => {
                key_clear(home, provider)?;
                println!("{}", json!({ "ok": true, "provider": provider.id() }));
                Ok(())
            }
            KeyCmd::Status => {
                let m: serde_json::Map<String, Value> = Provider::ALL
                    .iter()
                    .map(|p| (p.id().to_string(), Value::Bool(key_get(home, *p).is_some())))
                    .collect();
                println!("{}", Value::Object(m));
                Ok(())
            }
        },
        AiCmd::Chat {
            provider,
            model,
            base_url,
            dry_run,
            ..
        } => chat(home, provider, &model, base_url.as_deref(), dry_run),
        AiCmd::Files { root, query } => {
            let list = list_files(Path::new(&root), &query)?;
            println!("{}", serde_json::to_string(&list)?);
            Ok(())
        }
        AiCmd::File { root, path } => {
            let f = read_file(Path::new(&root), &path)?;
            println!("{}", serde_json::to_string(&f)?);
            Ok(())
        }
    }
}

// ----------------------------------------------------------------- secrets

/// A secret that cannot be printed by accident.
#[derive(Clone)]
pub struct Secret(String);
impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Secret(s.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}
impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret([REDACTED])")
    }
}
impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Remove every occurrence of `key` from text that is about to be shown.
pub fn redact(text: &str, key: Option<&Secret>) -> String {
    let mut out = text.to_string();
    if let Some(k) = key {
        if k.expose().len() >= 4 {
            out = out.replace(k.expose(), "[redacted]");
        }
    }
    out
}

fn file_store(home: Option<&str>) -> Result<PathBuf> {
    Ok(paddock_core::paths::paddock_dir(home)?
        .join("tinker")
        .join("ai-keys.json"))
}

/// The macOS keychain is only used for the real home; an explicit `--home` (tests, sandboxes)
/// never touches the user's keychain.
fn use_keychain(home: Option<&str>) -> bool {
    cfg!(target_os = "macos") && home.is_none() && std::env::var_os("PADDOCK_AI_KEYSTORE").is_none()
}

fn read_store(path: &Path) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn write_store(path: &Path, m: &serde_json::Map<String, Value>) -> Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("tmp");
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(serde_json::to_string(m)?.as_bytes())?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn clean_key(raw: &str) -> Result<String> {
    let k = raw.trim();
    if k.is_empty() {
        bail!("no key was provided on stdin");
    }
    if k.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("that doesn't look like an API key (it contains whitespace or control characters)");
    }
    Ok(k.to_string())
}

pub fn key_set(home: Option<&str>, p: Provider, raw: &str) -> Result<()> {
    let key = clean_key(raw)?;
    if use_keychain(home) {
        // `security -i` reads commands from stdin, so the key never appears in argv.
        let mut child = std::process::Command::new("security")
            .arg("-i")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("running `security`")?;
        let quoted = key.replace('\\', "\\\\").replace('"', "\\\"");
        let cmd = format!(
            "add-generic-password -U -s {KEY_SERVICE} -a {} -w \"{quoted}\"\n",
            p.id()
        );
        child
            .stdin
            .take()
            .context("no stdin")?
            .write_all(cmd.as_bytes())?;
        if !child.wait()?.success() {
            bail!("the macOS keychain refused to store the key");
        }
        return Ok(());
    }
    let path = file_store(home)?;
    let mut m = read_store(&path);
    m.insert(p.id().into(), Value::String(key));
    write_store(&path, &m)
}

pub fn key_clear(home: Option<&str>, p: Provider) -> Result<()> {
    if use_keychain(home) {
        let _ = std::process::Command::new("security")
            .args(["delete-generic-password", "-s", KEY_SERVICE, "-a", p.id()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        return Ok(());
    }
    let path = file_store(home)?;
    let mut m = read_store(&path);
    m.remove(p.id());
    write_store(&path, &m)
}

pub fn key_get(home: Option<&str>, p: Provider) -> Option<Secret> {
    if use_keychain(home) {
        let out = std::process::Command::new("security")
            .args([
                "find-generic-password",
                "-s",
                KEY_SERVICE,
                "-a",
                p.id(),
                "-w",
            ])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return (!s.is_empty()).then(|| Secret::new(s));
    }
    let m = read_store(&file_store(home).ok()?);
    m.get(p.id())
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(Secret::new)
}

// ---------------------------------------------------------------- requests

#[derive(Debug, Deserialize, Default)]
pub struct ChatRequest {
    #[serde(default)]
    pub messages: Vec<Msg>,
    #[serde(default)]
    pub context: ChatContext,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}
#[derive(Debug, Deserialize, Clone)]
pub struct Msg {
    pub role: String,
    pub content: String,
}
#[derive(Debug, Deserialize, Default)]
pub struct ChatContext {
    pub code: Option<String>,
    pub output: Option<String>,
    #[serde(default)]
    pub files: Vec<CtxFile>,
    pub site: Option<String>,
}
#[derive(Debug, Deserialize)]
pub struct CtxFile {
    pub path: String,
    pub content: String,
}

fn cap(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut c = max;
    while !s.is_char_boundary(c) {
        c -= 1;
    }
    format!("{}\n… (truncated)", &s[..c])
}

/// The system prompt, with exactly the context the user opted into appended.
pub fn compose_system(ctx: &ChatContext) -> String {
    let mut s = String::from(
        "You are the assistant inside Paddock Tinker, a PHP scratchpad that runs code inside the user's \
         application (often Laravel). Answer concisely. When you give code, give runnable PHP statements \
         in a ```php fenced block without the opening <?php tag, suitable for pasting into the scratchpad.",
    );
    if let Some(site) = ctx.site.as_deref().filter(|x| !x.is_empty()) {
        s.push_str(&format!("\n\nThe active site is `{}`.", cap(site, 200)));
    }
    if let Some(code) = ctx.code.as_deref() {
        s.push_str(&format!(
            "\n\n<current_code>\n{}\n</current_code>",
            cap(code, MAX_CODE)
        ));
    }
    if let Some(out) = ctx.output.as_deref() {
        s.push_str(&format!(
            "\n\n<last_output>\n{}\n</last_output>",
            cap(out, MAX_OUTPUT)
        ));
    }
    for f in ctx.files.iter().take(MAX_FILES) {
        s.push_str(&format!(
            "\n\n<file path=\"{}\">\n{}\n</file>",
            f.path.replace('"', ""),
            cap(&f.content, MAX_FILE_BYTES as usize)
        ));
    }
    s
}

pub struct Built {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Where a provider's chat endpoint lives.
pub fn endpoint(p: Provider, base_url: Option<&str>) -> Result<String> {
    Ok(match p {
        Provider::Anthropic => "https://api.anthropic.com/v1/messages".into(),
        Provider::Openai => "https://api.openai.com/v1/chat/completions".into(),
        Provider::Mistral => "https://api.mistral.ai/v1/chat/completions".into(),
        Provider::Custom => {
            let b = base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .context("a base URL is required for the custom provider")?;
            if !(b.starts_with("http://") || b.starts_with("https://")) {
                bail!("the base URL must start with http:// or https://");
            }
            let b = b.trim_end_matches('/');
            if b.ends_with("/chat/completions") {
                b.to_string()
            } else {
                format!("{b}/chat/completions")
            }
        }
    })
}

/// Build the HTTP request. The key is passed separately and only placed in a header, so
/// nothing returned here contains it unless `key` is supplied.
pub fn build_request(
    p: Provider,
    model: &str,
    base_url: Option<&str>,
    req: &ChatRequest,
    key: Option<&Secret>,
) -> Result<Built> {
    if model.trim().is_empty() {
        bail!("choose a model first");
    }
    let url = endpoint(p, base_url)?;
    let system = compose_system(&req.context);
    let mut msgs: Vec<Value> = req
        .messages
        .iter()
        .filter(|m| m.role == "user" || m.role == "assistant")
        .map(|m| json!({ "role": m.role, "content": m.content }))
        .collect();
    if msgs.len() > MAX_MESSAGES {
        msgs = msgs.split_off(msgs.len() - MAX_MESSAGES);
    }
    if msgs.is_empty() {
        bail!("there is nothing to send");
    }
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    let body = match p {
        Provider::Anthropic => {
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            if let Some(k) = key {
                headers.push(("x-api-key".into(), k.expose().into()));
            }
            json!({
                "model": model, "max_tokens": req.max_tokens.unwrap_or(4096).clamp(16, 32_000),
                "stream": true, "system": system, "messages": msgs,
            })
        }
        _ => {
            if let Some(k) = key {
                headers.push(("authorization".into(), format!("Bearer {}", k.expose())));
            }
            let mut all = vec![json!({ "role": "system", "content": system })];
            all.extend(msgs);
            let mut b = json!({ "model": model, "stream": true, "messages": all });
            if let Some(m) = req.max_tokens {
                b["max_tokens"] = json!(m.clamp(16, 32_000));
            }
            b
        }
    };
    Ok(Built { url, headers, body })
}

// -------------------------------------------------------------- SSE parsing

/// One decoded step of a provider stream.
#[derive(Debug, PartialEq)]
pub enum Step {
    Delta(String),
    Done,
    Error(String),
    Skip,
}

/// Decode the JSON payload of one SSE `data:` line.
pub fn decode(p: Provider, data: &str) -> Step {
    let data = data.trim();
    if data == "[DONE]" {
        return Step::Done;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return Step::Skip;
    };
    if let Some(e) = v.get("error") {
        let m = e
            .get("message")
            .and_then(Value::as_str)
            .or_else(|| e.as_str())
            .unwrap_or("the provider reported an error");
        return Step::Error(m.to_string());
    }
    match p {
        Provider::Anthropic => match v.get("type").and_then(Value::as_str) {
            Some("content_block_delta") => match v.pointer("/delta/text").and_then(Value::as_str) {
                Some(t) if !t.is_empty() => Step::Delta(t.to_string()),
                _ => Step::Skip,
            },
            Some("message_stop") => Step::Done,
            _ => Step::Skip,
        },
        _ => {
            if let Some(t) = v
                .pointer("/choices/0/delta/content")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
            {
                return Step::Delta(t.to_string());
            }
            match v.pointer("/choices/0/finish_reason") {
                Some(Value::String(_)) => Step::Done,
                _ => Step::Skip,
            }
        }
    }
}

/// Read an SSE body line by line, calling `emit` with `{t:…}` events. Ends with exactly one
/// `done` (or `error`). All provider text is run through [`redact`].
pub fn pump<R: BufRead>(p: Provider, reader: R, key: Option<&Secret>, emit: &mut dyn FnMut(Value)) {
    for line in reader.lines() {
        let Ok(line) = line else {
            emit(json!({ "t": "error", "message": "the connection was interrupted" }));
            return;
        };
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        match decode(p, data) {
            Step::Delta(t) => emit(json!({ "t": "delta", "text": t })),
            Step::Done => {
                emit(json!({ "t": "done" }));
                return;
            }
            Step::Error(m) => {
                emit(json!({ "t": "error", "message": redact(&m, key) }));
                return;
            }
            Step::Skip => {}
        }
    }
    emit(json!({ "t": "done" }));
}

/// A readable message from a non-2xx body.
pub fn error_message(status: u16, body: &str, key: Option<&Secret>) -> String {
    let m = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let hint = match status {
        401 | 403 => " Check the API key in Settings.",
        404 => " Check the model name and the base URL.",
        429 => " Rate limited, try again shortly.",
        _ => "",
    };
    let m = if m.is_empty() {
        format!("the provider answered HTTP {status}.{hint}")
    } else {
        format!("{} (HTTP {status}).{hint}", cap(&m, 500))
    };
    redact(&m, key)
}

fn chat(
    home: Option<&str>,
    p: Provider,
    model: &str,
    base_url: Option<&str>,
    dry_run: bool,
) -> Result<()> {
    let mut raw = String::new();
    std::io::stdin()
        .take(MAX_STDIN)
        .read_to_string(&mut raw)
        .context("reading the request from stdin")?;
    let req: ChatRequest = serde_json::from_str(&raw).context("the request is not valid JSON")?;
    let mut out = std::io::stdout().lock();
    let mut emit = |v: Value| {
        let _ = writeln!(out, "{v}");
        let _ = out.flush();
    };
    let key = if dry_run { None } else { key_get(home, p) };
    let built = match build_request(p, model, base_url, &req, key.as_ref()) {
        Ok(b) => b,
        Err(e) => {
            emit(json!({ "t": "error", "message": redact(&format!("{e:#}"), key.as_ref()) }));
            return Ok(());
        }
    };
    if dry_run {
        emit(json!({ "t": "request", "provider": p.id(), "url": built.url, "body": built.body }));
        return Ok(());
    }
    if key.is_none() && p != Provider::Custom {
        emit(
            json!({ "t": "error", "message": format!("no API key is set for {}. Add one in the AI settings.", p.id()) }),
        );
        return Ok(());
    }
    #[cfg(feature = "ai")]
    {
        let client = match reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .timeout(std::time::Duration::from_secs(600))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                emit(
                    json!({ "t": "error", "message": redact(&e.without_url().to_string(), key.as_ref()) }),
                );
                return Ok(());
            }
        };
        let mut rb = client.post(&built.url).body(built.body.to_string());
        for (k, v) in &built.headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        match rb.send() {
            Err(e) => emit(json!({
                "t": "error",
                "message": redact(&format!("couldn't reach the provider: {}", e.without_url()), key.as_ref())
            })),
            Ok(resp) if !resp.status().is_success() => {
                let status = resp.status().as_u16();
                let mut body = String::new();
                let _ = resp.take(8192).read_to_string(&mut body);
                emit(
                    json!({ "t": "error", "message": error_message(status, &body, key.as_ref()) }),
                );
            }
            Ok(resp) => pump(p, std::io::BufReader::new(resp), key.as_ref(), &mut emit),
        }
        Ok(())
    }
    #[cfg(not(feature = "ai"))]
    {
        let _ = built;
        emit(
            json!({ "t": "error", "message": "this build of paddock was compiled without the AI assistant" }),
        );
        Ok(())
    }
}

// ------------------------------------------------------------ project files

const SKIP_DIRS: [&str; 9] = [
    "node_modules",
    "vendor",
    ".git",
    "storage",
    "target",
    "dist",
    "build",
    ".idea",
    "bootstrap/cache",
];

fn is_secret_name(name: &str) -> bool {
    let n = name.to_lowercase();
    n == ".env"
        || n.starts_with(".env.")
        || n.ends_with(".pem")
        || n.ends_with(".key")
        || n.contains("id_rsa")
        || n == "auth.json"
}

/// Resolve `rel` under `root`, refusing escapes through `..` or symlinks and secret files.
pub fn resolve_under(root: &Path, rel: &str) -> Result<PathBuf> {
    let root = root
        .canonicalize()
        .with_context(|| format!("{} isn't a folder", root.display()))?;
    if rel.contains('\0') {
        bail!("invalid path");
    }
    let joined = root.join(rel.trim_start_matches('/'));
    let real = joined.canonicalize().context("no such file")?;
    if !real.starts_with(&root) {
        bail!("that file is outside the project");
    }
    if real
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_secret_name)
    {
        bail!("secret files (.env, keys) are never shared with the assistant");
    }
    Ok(real)
}

pub fn read_file(root: &Path, rel: &str) -> Result<Value> {
    let p = resolve_under(root, rel)?;
    let meta = std::fs::metadata(&p)?;
    if !meta.is_file() {
        bail!("not a file");
    }
    let mut buf = Vec::new();
    std::fs::File::open(&p)?
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut buf)?;
    if buf.contains(&0) {
        bail!("binary files can't be shared");
    }
    Ok(json!({
        "path": rel.trim_start_matches('/'),
        "size": meta.len(),
        "truncated": meta.len() > MAX_FILE_BYTES,
        "content": String::from_utf8_lossy(&buf),
    }))
}

pub fn list_files(root: &Path, query: &str) -> Result<Vec<String>> {
    let root = root
        .canonicalize()
        .with_context(|| format!("{} isn't a folder", root.display()))?;
    let q = query.to_lowercase();
    let mut out = Vec::new();
    let mut stack = vec![root.clone()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            visited += 1;
            if visited > 20_000 || out.len() >= 60 {
                out.sort();
                return Ok(out);
            }
            let name = e.file_name().to_string_lossy().to_string();
            let Ok(ft) = e.file_type() else { continue };
            let rel = e
                .path()
                .strip_prefix(&root)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                if SKIP_DIRS.contains(&name.as_str()) || SKIP_DIRS.contains(&rel.as_str()) {
                    continue;
                }
                stack.push(e.path());
            } else if ft.is_file()
                && !is_secret_name(&name)
                && (q.is_empty() || rel.to_lowercase().contains(&q))
                && e.metadata().map(|m| m.len() <= 1_000_000).unwrap_or(false)
            {
                out.push(rel);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk-test-SECRET-1234567890";

    fn req() -> ChatRequest {
        ChatRequest {
            messages: vec![Msg {
                role: "user".into(),
                content: "hi".into(),
            }],
            context: ChatContext {
                code: Some("User::count()".into()),
                output: None,
                files: vec![CtxFile {
                    path: "app/Models/User.php".into(),
                    content: "<?php class User {}".into(),
                }],
                site: Some("blog".into()),
            },
            max_tokens: None,
        }
    }

    #[test]
    fn anthropic_request_shape() {
        let k = Secret::new(KEY);
        let b = build_request(Provider::Anthropic, "claude-x", None, &req(), Some(&k)).unwrap();
        assert_eq!(b.url, "https://api.anthropic.com/v1/messages");
        assert!(b.headers.iter().any(|(n, v)| n == "x-api-key" && v == KEY));
        assert!(b.headers.iter().any(|(n, _)| n == "anthropic-version"));
        assert_eq!(b.body["stream"], true);
        assert!(b.body["system"]
            .as_str()
            .unwrap()
            .contains("<current_code>"));
        assert!(b.body["system"]
            .as_str()
            .unwrap()
            .contains("app/Models/User.php"));
        assert_eq!(b.body["messages"][0]["role"], "user");
        assert!(!b.body.to_string().contains(KEY));
    }

    #[test]
    fn openai_family_request_shape() {
        let k = Secret::new(KEY);
        for (p, url) in [
            (
                Provider::Openai,
                "https://api.openai.com/v1/chat/completions",
            ),
            (
                Provider::Mistral,
                "https://api.mistral.ai/v1/chat/completions",
            ),
        ] {
            let b = build_request(p, "m", None, &req(), Some(&k)).unwrap();
            assert_eq!(b.url, url);
            assert!(b
                .headers
                .iter()
                .any(|(n, v)| n == "authorization" && v == &format!("Bearer {KEY}")));
            assert_eq!(b.body["messages"][0]["role"], "system");
            assert_eq!(b.body["messages"][1]["content"], "hi");
            assert!(!b.body.to_string().contains(KEY));
        }
    }

    #[test]
    fn custom_endpoint_rules() {
        assert_eq!(
            endpoint(Provider::Custom, Some("http://localhost:11434/v1/")).unwrap(),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(
            endpoint(Provider::Custom, Some("https://x/v1/chat/completions")).unwrap(),
            "https://x/v1/chat/completions"
        );
        assert!(endpoint(Provider::Custom, None).is_err());
        assert!(endpoint(Provider::Custom, Some("file:///etc/passwd")).is_err());
        assert!(build_request(Provider::Openai, " ", None, &req(), None).is_err());
    }

    #[test]
    fn context_is_opt_in() {
        let s = compose_system(&ChatContext::default());
        assert!(
            !s.contains("<current_code>") && !s.contains("<last_output>") && !s.contains("<file")
        );
    }

    fn run_pump(p: Provider, body: &str) -> Vec<Value> {
        let mut ev = vec![];
        pump(p, body.as_bytes(), Some(&Secret::new(KEY)), &mut |v| {
            ev.push(v)
        });
        ev
    }

    #[test]
    fn parses_anthropic_sse() {
        let body = "event: message_start\ndata: {\"type\":\"message_start\"}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n\
event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n\
event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
        let ev = run_pump(Provider::Anthropic, body);
        assert_eq!(
            ev,
            vec![
                json!({"t":"delta","text":"Hel"}),
                json!({"t":"delta","text":"lo"}),
                json!({"t":"done"})
            ]
        );
    }

    #[test]
    fn parses_openai_sse_for_all_compatible_providers() {
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"A\"}}]}\n\n\
data: {\"choices\":[{\"delta\":{\"content\":\"B\"},\"finish_reason\":null}]}\n\n\
data: [DONE]\n\n";
        for p in [Provider::Openai, Provider::Mistral, Provider::Custom] {
            let ev = run_pump(p, body);
            assert_eq!(ev.len(), 3, "{p:?}");
            assert_eq!(ev[0]["text"], "A");
            assert_eq!(ev[2]["t"], "done");
        }
    }

    #[test]
    fn stream_errors_are_redacted() {
        let body = format!(
            "data: {{\"type\":\"error\",\"error\":{{\"message\":\"bad key {KEY} provided\"}}}}\n\n"
        );
        let ev = run_pump(Provider::Anthropic, &body);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["t"], "error");
        assert!(!ev[0].to_string().contains(KEY));
        assert!(ev[0]["message"].as_str().unwrap().contains("[redacted]"));
    }

    #[test]
    fn http_errors_are_readable_and_redacted() {
        let m = error_message(
            401,
            &format!("{{\"error\":{{\"message\":\"Incorrect API key {KEY}\"}}}}"),
            Some(&Secret::new(KEY)),
        );
        assert!(m.contains("HTTP 401") && m.contains("Check the API key"));
        assert!(!m.contains(KEY));
        assert!(error_message(500, "<html>", None).contains("HTTP 500"));
    }

    #[test]
    fn secret_never_prints() {
        let k = Secret::new(KEY);
        assert!(!format!("{k:?}").contains(KEY));
        assert!(!format!("{k}").contains(KEY));
        let b = build_request(Provider::Openai, "m", None, &req(), None).unwrap();
        assert!(!b.headers.iter().any(|(_, v)| v.contains("Bearer")));
    }

    #[test]
    fn key_store_roundtrip_in_a_private_file() {
        let dir = std::env::temp_dir().join(format!("paddock-ai-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.to_str().unwrap();
        assert!(key_get(Some(home), Provider::Openai).is_none());
        key_set(Some(home), Provider::Openai, &format!("{KEY}\n")).unwrap();
        assert_eq!(key_get(Some(home), Provider::Openai).unwrap().expose(), KEY);
        assert!(key_get(Some(home), Provider::Mistral).is_none());
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(file_store(Some(home)).unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        key_clear(Some(home), Provider::Openai).unwrap();
        assert!(key_get(Some(home), Provider::Openai).is_none());
        assert!(key_set(Some(home), Provider::Openai, "has space").is_err());
        assert!(key_set(Some(home), Provider::Openai, "  ").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_files_are_sandboxed() {
        let dir = std::env::temp_dir().join(format!("paddock-ai-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        std::fs::create_dir_all(dir.join("vendor/x")).unwrap();
        std::fs::write(dir.join("app/A.php"), "<?php echo 1;").unwrap();
        std::fs::write(dir.join(".env"), "APP_KEY=secret").unwrap();
        std::fs::write(dir.join("vendor/x/B.php"), "x").unwrap();
        std::fs::write(dir.join("big.txt"), vec![b'a'; 200_000]).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.join("link")).unwrap();
        let l = list_files(&dir, "").unwrap();
        assert!(l.contains(&"app/A.php".to_string()));
        assert!(!l
            .iter()
            .any(|f| f.contains(".env") || f.contains("vendor") || f == "link"));
        assert_eq!(list_files(&dir, "a.php").unwrap(), vec!["app/A.php"]);
        assert_eq!(
            read_file(&dir, "app/A.php").unwrap()["content"],
            "<?php echo 1;"
        );
        assert!(read_file(&dir, ".env").is_err());
        assert!(read_file(&dir, "../etc/hosts").is_err());
        assert!(read_file(&dir, "link").is_err());
        let big = read_file(&dir, "big.txt").unwrap();
        assert_eq!(big["truncated"], true);
        assert_eq!(
            big["content"].as_str().unwrap().len(),
            MAX_FILE_BYTES as usize
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
