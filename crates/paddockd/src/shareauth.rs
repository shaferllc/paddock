//! Basic-auth protection for a shared site.
//!
//! A public tunnel hands your dev site to the internet; a password in front of
//! it is the cheapest thing that keeps a link you pasted in Slack from becoming
//! a link anyone can crawl. The proxy enforces it *before* anything is
//! forwarded, so it covers every kind of site (PHP, static, reverse-proxied,
//! WebSockets) without the app knowing.
//!
//! Decisions worth knowing:
//!
//! * **Stored as a hash.** `PBKDF2-HMAC-SHA256`, 100 000 iterations, a random
//!   16-byte salt per credential (`ring::pbkdf2`; `ring` is already in the tree
//!   via rustls). Config holds `user`, `salt`, `hash`, `iterations` — never the
//!   password. A generated password is returned once, to the CLI that asked.
//! * **Constant-time compare.** `ring::pbkdf2::verify` compares in constant time
//!   and so does the username check (`subtle`); both are always evaluated, so a wrong
//!   username and a wrong password are indistinguishable by timing.
//! * **Never forwarded.** The proxy removes `Authorization` before the request
//!   goes upstream, so the app (and anything it logs) never sees the shared
//!   secret. The flip side: while a site is gated, an `Authorization` header the
//!   *app* wanted (its own basic auth, a bearer token) is not delivered.
//! * **Applies to every request for the site, local ones too.** With a
//!   `Host` rewrite (`--http-host-header`), tunnel traffic and local traffic
//!   arrive from 127.0.0.1 looking identical, so the proxy can't tell them apart
//!   and — deliberately — doesn't try. Headers like `X-Forwarded-For` and
//!   `CF-Connecting-IP` are *never* consulted for this: anyone can send them.
//!   The gate is lifted when sharing is switched off.
//! * Successful checks are cached by `sha256(stored hash ‖ header)`, so a page
//!   with fifty assets costs one PBKDF2 rather than fifty. The cache key
//!   includes the stored hash, so changing the password invalidates it.

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::sync::{Mutex, OnceLock};

use base64::Engine;
use paddock_core::share::ShareAuth;
use ring::{digest, pbkdf2};
use subtle::ConstantTimeEq;

pub const ITERATIONS: u32 = 100_000;
const REALM: &str = "Paddock share";
static ALGO: pbkdf2::Algorithm = pbkdf2::PBKDF2_HMAC_SHA256;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

/// A random password: 20 characters from an alphabet without lookalikes, about
/// 100 bits — comfortably out of reach for online guessing against PBKDF2.
pub fn generate_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut buf = [0u8; 20];
    getrandom::getrandom(&mut buf).expect("OS randomness");
    // Reject values that would bias the modulo (256 % 56 != 0).
    let limit = 256 - (256 % ALPHABET.len());
    let mut out = String::with_capacity(20);
    let mut extra = [0u8; 1];
    for b in buf {
        let mut v = b as usize;
        while v >= limit {
            getrandom::getrandom(&mut extra).expect("OS randomness");
            v = extra[0] as usize;
        }
        out.push(ALPHABET[v % ALPHABET.len()] as char);
    }
    out
}

/// Hash `password` for storage under `user`.
pub fn hash_password(user: &str, password: &str) -> ShareAuth {
    hash_with(user, password, ITERATIONS)
}

fn hash_with(user: &str, password: &str, iterations: u32) -> ShareAuth {
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt).expect("OS randomness");
    let mut out = [0u8; 32];
    pbkdf2::derive(
        ALGO,
        NonZeroU32::new(iterations).expect("iterations > 0"),
        &salt,
        password.as_bytes(),
        &mut out,
    );
    ShareAuth {
        user: user.to_string(),
        salt: hex(&salt),
        hash: hex(&out),
        iterations,
    }
}

/// Does `header` (the raw `Authorization` value) carry the stored credentials?
pub fn check(auth: &ShareAuth, header: Option<&str>) -> bool {
    let Some((user, password)) = header.and_then(parse_basic) else {
        return false;
    };
    // The cached verdict is only ever "this exact header was right".
    let key = cache_key(auth, header.unwrap_or_default());
    if cache().lock().map(|c| c.contains(&key)).unwrap_or(false) {
        return true;
    }
    let ok = verify(auth, &user, &password);
    if ok {
        if let Ok(mut c) = cache().lock() {
            if c.len() >= 256 {
                c.clear();
            }
            c.insert(key);
        }
    }
    ok
}

/// Pure credential check, no cache. Both halves are always evaluated.
pub fn verify(auth: &ShareAuth, user: &str, password: &str) -> bool {
    // Digest both sides first so the compare is over equal-length values and
    // the username's length can't be probed either.
    let d = |s: &str| digest::digest(&digest::SHA256, s.as_bytes());
    let user_ok = bool::from(d(user).as_ref().ct_eq(d(&auth.user).as_ref()));
    let pw_ok = match (
        unhex(&auth.salt),
        unhex(&auth.hash),
        NonZeroU32::new(auth.iterations),
    ) {
        (Some(salt), Some(hash), Some(iter)) => {
            pbkdf2::verify(ALGO, iter, &salt, password.as_bytes(), &hash).is_ok()
        }
        _ => false,
    };
    user_ok & pw_ok
}

/// `Basic <base64(user:password)>` → `(user, password)`.
fn parse_basic(header: &str) -> Option<(String, String)> {
    let (scheme, rest) = header.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(rest.trim())
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (u, p) = text.split_once(':')?;
    Some((u.to_string(), p.to_string()))
}

type Cache = Mutex<HashSet<Vec<u8>>>;

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashSet::new()))
}

fn cache_key(auth: &ShareAuth, header: &str) -> Vec<u8> {
    let mut ctx = digest::Context::new(&digest::SHA256);
    ctx.update(auth.hash.as_bytes());
    ctx.update(&[0]);
    ctx.update(header.as_bytes());
    ctx.finish().as_ref().to_vec()
}

/// The 401 sent when credentials are missing or wrong.
pub fn challenge() -> hyper::Response<crate::proxy::ProxyBody> {
    use http_body_util::BodyExt;
    let body = "Authentication required.\n";
    let mut resp = hyper::Response::new(
        http_body_util::Full::new(bytes::Bytes::from(body))
            .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { match e {} })
            .boxed(),
    );
    *resp.status_mut() = hyper::StatusCode::UNAUTHORIZED;
    let h = resp.headers_mut();
    h.insert(
        "www-authenticate",
        hyper::header::HeaderValue::from_str(&format!(
            "Basic realm=\"{REALM}\", charset=\"UTF-8\""
        ))
        .expect("static header"),
    );
    h.insert(
        "content-type",
        hyper::header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    // A 401 must never be cached by the edge or a browser as the page.
    h.insert(
        "cache-control",
        hyper::header::HeaderValue::from_static("no-store"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basic(user: &str, pw: &str) -> String {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"))
        )
    }

    // Few iterations: the algorithm is the same, and a debug build of PBKDF2
    // at 100k would make the suite crawl.
    fn fast(user: &str, pw: &str) -> ShareAuth {
        hash_with(user, pw, 1_000)
    }

    #[test]
    fn the_stored_form_never_contains_the_password() {
        let a = hash_with("demo", "correct horse battery", 1_000);
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("correct horse"));
        assert_eq!(a.salt.len(), 32);
        assert_eq!(a.hash.len(), 64);
        // Two hashes of one password differ: the salt is per credential.
        let b = hash_with("demo", "correct horse battery", 1_000);
        assert_ne!(a.salt, b.salt);
        assert_ne!(a.hash, b.hash);
    }

    #[test]
    fn the_production_cost_is_what_the_docs_say() {
        assert_eq!(ITERATIONS, 100_000);
        assert_eq!(hash_password("u", "p").iterations, 100_000);
    }

    #[test]
    fn right_credentials_pass_and_every_wrong_one_fails() {
        let a = fast("demo", "s3cret-pass");
        assert!(check(&a, Some(&basic("demo", "s3cret-pass"))));
        assert!(!check(&a, Some(&basic("demo", "wrong"))));
        assert!(!check(&a, Some(&basic("other", "s3cret-pass"))));
        assert!(!check(&a, Some(&basic("", ""))));
        assert!(!check(&a, Some("Bearer s3cret-pass")));
        assert!(!check(&a, Some("Basic not-base64!!")));
        assert!(!check(&a, Some("Basic")));
        assert!(!check(&a, None));
        // Scheme is case-insensitive per RFC 7235; a colon in the password is fine.
        let b = fast("demo", "pa:ss");
        assert!(check(
            &b,
            Some(&basic("demo", "pa:ss").replace("Basic", "basic"))
        ));
    }

    #[test]
    fn a_proxy_header_cannot_stand_in_for_credentials() {
        // The gate reads Authorization and nothing else; there is no code path
        // from CF-Connecting-IP / X-Forwarded-For to a pass. This pins the
        // contract at the only function that decides.
        let a = fast("demo", "pw-pw-pw-pw");
        assert!(!check(&a, Some("127.0.0.1")));
        assert!(!check(&a, Some("CF-Connecting-IP: 127.0.0.1")));
    }

    #[test]
    fn changing_the_password_invalidates_cached_passes() {
        let old = fast("demo", "first-password");
        let header = basic("demo", "first-password");
        assert!(check(&old, Some(&header)));
        assert!(check(&old, Some(&header)), "second hit comes from cache");
        let new = fast("demo", "second-password");
        assert!(!check(&new, Some(&header)));
    }

    #[test]
    fn a_corrupt_stored_hash_denies_rather_than_panics() {
        let mut a = fast("demo", "pw");
        a.hash = "zz".into();
        assert!(!verify(&a, "demo", "pw"));
        a.iterations = 0;
        assert!(!verify(&a, "demo", "pw"));
    }

    #[test]
    fn generated_passwords_are_long_and_distinct() {
        let a = generate_password();
        let b = generate_password();
        assert_eq!(a.len(), 20);
        assert_ne!(a, b);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn the_challenge_is_a_401_with_a_basic_realm_and_no_caching() {
        let r = challenge();
        assert_eq!(r.status(), 401);
        assert!(r
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("Basic realm="));
        assert_eq!(r.headers().get("cache-control").unwrap(), "no-store");
    }
}
