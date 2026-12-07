//! The request the runner receives (`PADDOCK_TINKER_REQ`, base64 of JSON).
//! See `docs/tinker-protocol.md` §2.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// Run-time knobs. Unknown keys are ignored by the runner, and missing keys
/// take the defaults below, so the struct can grow without breaking either side.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub trace_queries: bool,
    pub max_depth: u32,
    pub max_items: u32,
    pub max_string: u32,
    pub magic_comments: bool,
    pub timeout_ms: u64,
    pub xdebug: bool,
    /// Additive: wrap the default DB connection in a transaction that is rolled
    /// back, and refuse obvious write statements (Laravel drivers).
    pub read_only: bool,
    /// Additive: set by the host (never by callers) only when the project's
    /// `paddock-tinker-driver.php` is in the trust store with a matching hash.
    pub custom_driver_trusted: bool,
    /// SQL only: allow statements that change data (never set by MCP).
    pub allow_write: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            trace_queries: true,
            max_depth: 6,
            max_items: 200,
            max_string: 20_000,
            magic_comments: true,
            timeout_ms: 30_000,
            xdebug: false,
            read_only: false,
            custom_driver_trusted: false,
            allow_write: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<usize>,
    pub cwd: String,
    pub driver: String,
    /// A [`super::lang::LANGUAGES`] id; requests without one are PHP.
    #[serde(default = "php")]
    pub language: String,
    /// Non-PHP only, set by the host: the project is trusted, so boot it.
    #[serde(default)]
    pub project: bool,
    pub options: Options,
    /// Additive: a per-run secret the runner stamps on every event as `"n"`.
    /// Lines on stdout without it (user code writing to STDOUT directly) are
    /// treated as output, never as events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
}

fn php() -> String {
    "php".into()
}

impl Request {
    pub fn run(code: impl Into<String>, cwd: impl Into<String>) -> Self {
        Request {
            v: PROTOCOL_VERSION,
            mode: None,
            code: code.into(),
            cursor: None,
            cwd: cwd.into(),
            driver: "auto".into(),
            language: php(),
            project: false,
            options: Options::default(),
            nonce: None,
        }
    }

    pub fn complete(code: impl Into<String>, cursor: usize, cwd: impl Into<String>) -> Self {
        let mut r = Request::run(code, cwd);
        r.mode = Some("complete".into());
        r.cursor = Some(cursor);
        r
    }

    /// Driver detection only: the runner answers with one `drivers` event.
    pub fn detect(cwd: impl Into<String>) -> Self {
        let mut r = Request::run("", cwd);
        r.mode = Some("detect".into());
        r
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("request serialises")
    }

    /// The value of `PADDOCK_TINKER_REQ`.
    pub fn to_base64(&self) -> String {
        base64_encode(self.to_json().as_bytes())
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (the runner decodes with `base64_decode`).
pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A random 128-bit hex token for [`Request::nonce`].
pub fn new_nonce() -> String {
    let mut b = [0u8; 16];
    if getrandom::getrandom(&mut b).is_err() {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        b = t.to_le_bytes();
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn defaults_match_the_protocol_doc() {
        let json = Request::run("1+1", "/app").to_json();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["v"], 1);
        assert_eq!(v["driver"], "auto");
        assert_eq!(v["options"]["max_depth"], 6);
        assert_eq!(v["options"]["max_items"], 200);
        assert_eq!(v["options"]["max_string"], 20000);
        assert_eq!(v["options"]["timeout_ms"], 30000);
        assert_eq!(v["options"]["trace_queries"], true);
        assert!(v.get("mode").is_none() && v.get("cursor").is_none() && v.get("nonce").is_none());
    }

    #[test]
    fn complete_request_carries_mode_and_cursor() {
        let v: serde_json::Value =
            serde_json::from_str(&Request::complete("User::", 6, "/app").to_json()).unwrap();
        assert_eq!(v["mode"], "complete");
        assert_eq!(v["cursor"], 6);
    }

    #[test]
    fn partial_options_fill_in_defaults() {
        let o: Options = serde_json::from_str(r#"{"max_depth":2,"future":1}"#).unwrap();
        assert_eq!(o.max_depth, 2);
        assert_eq!(o.max_items, 200);
    }

    #[test]
    fn base64_roundtrips_unicode_json() {
        let r = Request::run("echo 'héllo 😀';", "/a b");
        let enc = r.to_base64();
        assert!(enc
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c)));
    }

    #[test]
    fn requests_without_a_language_are_php() {
        let r: Request =
            serde_json::from_str(r#"{"v":1,"code":"","cwd":"/","driver":"auto","options":{}}"#)
                .unwrap();
        assert_eq!(r.language, "php");
    }

    #[test]
    fn nonces_differ() {
        assert_ne!(new_nonce(), new_nonce());
        assert_eq!(new_nonce().len(), 32);
    }
}
