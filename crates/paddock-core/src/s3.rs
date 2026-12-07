//! A minimal S3 client for the local MinIO/RustFS services (`paddock minio`, `/storage`).
//!
//! Only what the viewer and the bucket helper need: ListBuckets, ListObjectsV2,
//! GetObject and CreateBucket, path-style, over plain HTTP to loopback with
//! std sockets and AWS Signature V4 (HMAC/SHA-256 from `ring`, which the
//! workspace already builds). Every read is bounded; names that reach the URL
//! are validated first ([`valid_bucket`], [`clean_prefix`], [`clean_key`]).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use ring::{digest, hmac};
use serde::Serialize;

pub const REGION: &str = "us-east-1";
/// Largest object the viewer will download.
pub const MAX_OBJECT: usize = 32 * 1024 * 1024;
/// Largest listing/error reply read.
const MAX_XML: usize = 4 * 1024 * 1024;
const MAX_HEAD: usize = 64 * 1024;
/// Entries per ListObjectsV2 page.
pub const PAGE: usize = 200;
const TIMEOUT: Duration = Duration::from_secs(5);

// ------------------------------------------------------------ SigV4

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(digest::digest(&digest::SHA256, data).as_ref())
}

fn hmac256(key: &[u8], data: &[u8]) -> Vec<u8> {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
        .as_ref()
        .to_vec()
}

/// `kSigning` of the SigV4 key-derivation chain.
pub fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    let k = hmac256(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k = hmac256(&k, region.as_bytes());
    let k = hmac256(&k, service.as_bytes());
    hmac256(&k, b"aws4_request")
}

/// RFC 3986 percent-encoding as SigV4 wants it (`/` kept in paths only).
pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b'/' if keep_slash => out.push('/'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The query string as signed and as sent: encoded, sorted.
pub fn canonical_query(query: &[(&str, &str)]) -> String {
    let mut q: Vec<(String, String)> = query
        .iter()
        .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
        .collect();
    q.sort();
    q.iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

pub struct Signed {
    pub canonical_request: String,
    pub signed_headers: String,
    pub signature: String,
    /// The `Authorization` header value.
    pub authorization: String,
}

/// Sign one request. `path` is the raw (unencoded) path; `headers` are every
/// header to sign (`host`, `x-amz-date`, `x-amz-content-sha256`, ...).
#[allow(clippy::too_many_arguments)]
pub fn sign(
    method: &str,
    path: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
    payload_hash: &str,
    (access, secret): (&str, &str),
    region: &str,
    service: &str,
    amz_date: &str,
) -> Signed {
    let mut hs: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    hs.sort();
    let canonical_headers: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = hs
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        uri_encode(path, true),
        canonical_query(query),
    );
    let date = &amz_date[..8.min(amz_date.len())];
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signature = hex(&hmac256(
        &signing_key(secret, date, region, service),
        to_sign.as_bytes(),
    ));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    Signed {
        canonical_request,
        signed_headers,
        signature,
        authorization,
    }
}

// ------------------------------------------------------- name safety

/// S3 bucket naming: 3-63 of `a-z 0-9 . -`, alphanumeric at both ends, no `..`.
pub fn valid_bucket(name: &str) -> bool {
    let b = name.as_bytes();
    (3..=63).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'.' || *c == b'-')
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && !name.contains("..")
}

fn clean_path(p: &str) -> bool {
    p.len() <= 1024
        && !p.starts_with('/')
        && !p.chars().any(|c| c.is_control() || c == '\\')
        && p.trim_end_matches('/')
            .split('/')
            .all(|seg| !matches!(seg, "" | "." | ".."))
}

/// A listing prefix the viewer may use: empty, or `a/b/` (a trailing `/` is
/// added). No control characters, backslashes, leading `/`, empty or dot
/// segments, so a crafted prefix can never climb or alias another one.
pub fn clean_prefix(p: &str) -> Option<String> {
    if p.is_empty() {
        return Some(String::new());
    }
    clean_path(p).then(|| format!("{}/", p.trim_end_matches('/')))
}

/// An object key the viewer may fetch: same rules, and not a directory marker.
pub fn clean_key(k: &str) -> Option<&str> {
    (!k.is_empty() && !k.ends_with('/') && clean_path(k)).then_some(k)
}

/// One level up: `a/b/` -> `a/`, `a/` -> ``.
pub fn parent_prefix(p: &str) -> String {
    let t = p.trim_end_matches('/');
    t.rfind('/').map_or(String::new(), |i| t[..=i].to_string())
}

/// Breadcrumbs for a prefix: `a/b/` -> [(a, a/), (b, a/b/)].
pub fn crumbs(p: &str) -> Vec<(String, String)> {
    let mut acc = String::new();
    p.split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            acc.push_str(s);
            acc.push('/');
            (s.to_string(), acc.clone())
        })
        .collect()
}

/// A continuation token is opaque; only accept something that is safe in a URL query.
pub fn clean_token(t: &str) -> bool {
    !t.is_empty() && t.len() <= 1024 && !t.chars().any(|c| c.is_control())
}

// ------------------------------------------------------- XML parsing

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bucket {
    pub name: String,
    pub created: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Object {
    pub key: String,
    pub size: u64,
    pub modified: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
pub struct Listing {
    pub prefixes: Vec<String>,
    pub objects: Vec<Object>,
    pub truncated: bool,
    pub next: Option<String>,
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';').filter(|e| *e <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => ent
                .strip_prefix("#x")
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| ent.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&rest[..=end]),
        }
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Inner text of every `<tag>..</tag>` in `xml` (no nesting of the same tag).
fn blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let body = &rest[i + open.len()..];
        let Some(j) = body.find(&close) else { break };
        out.push(&body[..j]);
        rest = &body[j + close.len()..];
    }
    out
}

fn first(xml: &str, tag: &str) -> Option<String> {
    blocks(xml, tag).first().map(|s| unescape(s))
}

pub fn parse_buckets(xml: &str) -> Vec<Bucket> {
    blocks(xml, "Bucket")
        .into_iter()
        .filter_map(|b| {
            Some(Bucket {
                name: first(b, "Name")?,
                created: first(b, "CreationDate").unwrap_or_default(),
            })
        })
        .collect()
}

pub fn parse_listing(xml: &str) -> Listing {
    Listing {
        prefixes: blocks(xml, "CommonPrefixes")
            .into_iter()
            .filter_map(|b| first(b, "Prefix"))
            .collect(),
        objects: blocks(xml, "Contents")
            .into_iter()
            .filter_map(|b| {
                Some(Object {
                    key: first(b, "Key")?,
                    size: first(b, "Size").and_then(|s| s.parse().ok()).unwrap_or(0),
                    modified: first(b, "LastModified").unwrap_or_default(),
                })
            })
            .collect(),
        truncated: first(xml, "IsTruncated").is_some_and(|t| t == "true"),
        next: first(xml, "NextContinuationToken").filter(|t| !t.is_empty()),
    }
}

/// `<Error><Code>..</Code><Message>..</Message>`.
pub fn parse_error(xml: &str) -> Option<String> {
    let code = first(xml, "Code")?;
    Some(match first(xml, "Message") {
        Some(m) if !m.is_empty() => format!("{code}: {m}"),
        _ => code,
    })
}

// ---------------------------------------------------------- HTTP

#[derive(Debug)]
pub struct Reply {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

fn dechunk(mut b: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let nl = b
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow!("bad chunked body"))?;
        let size = std::str::from_utf8(&b[..nl])?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let n = usize::from_str_radix(size, 16)?;
        b = &b[nl + 2..];
        if n == 0 {
            return Ok(out);
        }
        if b.len() < n + 2 {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&b[..n]);
        b = &b[n + 2..];
    }
}

/// Read an HTTP/1.1 reply that ends at EOF (`Connection: close`), keeping at most `max` body bytes.
pub fn read_reply(r: &mut impl Read, max: usize) -> Result<Reply> {
    let mut buf = Vec::new();
    r.take((MAX_HEAD + max + 1024) as u64)
        .read_to_end(&mut buf)?;
    let split = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("no HTTP reply"))?;
    if split > MAX_HEAD {
        bail!("reply headers too large");
    }
    let head = String::from_utf8_lossy(&buf[..split]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow!("bad status line"))?;
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let raw = &buf[split + 4..];
    let body = if headers
        .get("transfer-encoding")
        .is_some_and(|t| t.contains("chunked"))
    {
        dechunk(raw)?
    } else {
        raw.to_vec()
    };
    if body.len() > max {
        bail!("response larger than {} MB", max / 1024 / 1024);
    }
    Ok(Reply {
        status,
        headers,
        body,
    })
}

pub struct Client {
    pub port: u16,
    access: String,
    secret: String,
}

impl Client {
    pub fn new(port: u16, access: &str, secret: &str) -> Self {
        Client {
            port,
            access: access.into(),
            secret: secret.into(),
        }
    }

    /// A client with the catalog's credentials for this engine.
    pub fn for_engine(def: &crate::catalog::ServiceDef, port: u16) -> Self {
        let (a, s) = crate::catalog::s3_credentials(def);
        Self::new(port, a, s)
    }

    fn call(&self, method: &str, path: &str, query: &[(&str, &str)], max: usize) -> Result<Reply> {
        let amz_date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let host = format!("127.0.0.1:{}", self.port);
        let empty = sha256_hex(b"");
        let s = sign(
            method,
            path,
            query,
            &[
                ("host", &host),
                ("x-amz-content-sha256", &empty),
                ("x-amz-date", &amz_date),
            ],
            &empty,
            (&self.access, &self.secret),
            REGION,
            "s3",
            &amz_date,
        );
        let q = canonical_query(query);
        let target = format!(
            "{}{}{q}",
            uri_encode(path, true),
            if q.is_empty() { "" } else { "?" }
        );
        let req = format!(
            "{method} {target} HTTP/1.1\r\nHost: {host}\r\nx-amz-date: {amz_date}\r\nx-amz-content-sha256: {empty}\r\nAuthorization: {}\r\nContent-Length: 0\r\nConnection: close\r\nUser-Agent: paddock\r\n\r\n",
            s.authorization
        );
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
        let mut c = TcpStream::connect_timeout(&addr, TIMEOUT)?;
        c.set_read_timeout(Some(TIMEOUT))?;
        c.set_write_timeout(Some(TIMEOUT))?;
        c.write_all(req.as_bytes())?;
        let reply = read_reply(&mut c, max)?;
        if !(200..300).contains(&reply.status) {
            let xml = String::from_utf8_lossy(&reply.body);
            bail!(
                "S3 {}: {}",
                reply.status,
                parse_error(&xml).unwrap_or_else(|| "request failed".into())
            );
        }
        Ok(reply)
    }

    pub fn list_buckets(&self) -> Result<Vec<Bucket>> {
        let r = self.call("GET", "/", &[], MAX_XML)?;
        Ok(parse_buckets(&String::from_utf8_lossy(&r.body)))
    }

    /// One page of a prefix, `/`-delimited. `prefix` must come from [`clean_prefix`].
    pub fn list_objects(&self, bucket: &str, prefix: &str, token: Option<&str>) -> Result<Listing> {
        if !valid_bucket(bucket) {
            bail!("invalid bucket name");
        }
        let max = PAGE.to_string();
        let mut q = vec![
            ("list-type", "2"),
            ("delimiter", "/"),
            ("max-keys", max.as_str()),
            ("prefix", prefix),
        ];
        if let Some(t) = token {
            q.push(("continuation-token", t));
        }
        let r = self.call("GET", &format!("/{bucket}"), &q, MAX_XML)?;
        Ok(parse_listing(&String::from_utf8_lossy(&r.body)))
    }

    /// An object's bytes (at most [`MAX_OBJECT`]) and its content type.
    pub fn get_object(&self, bucket: &str, key: &str) -> Result<(Vec<u8>, String)> {
        if !valid_bucket(bucket) || clean_key(key).is_none() {
            bail!("invalid bucket or key");
        }
        let r = self.call("GET", &format!("/{bucket}/{key}"), &[], MAX_OBJECT)?;
        let ct = r.headers.get("content-type").cloned().unwrap_or_default();
        Ok((r.body, ct))
    }

    pub fn create_bucket(&self, bucket: &str) -> Result<()> {
        if !valid_bucket(bucket) {
            bail!("`{bucket}` is not a valid bucket name (3-63 of a-z, 0-9, '.', '-')");
        }
        self.call("PUT", &format!("/{bucket}"), &[], MAX_XML)
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    const AK: &str = "AKIAIOSFODNN7EXAMPLE";
    const SK: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const HOST: &str = "examplebucket.s3.amazonaws.com";
    const DATE: &str = "20130524T000000Z";

    fn vector(path: &str, query: &[(&str, &str)], extra: &[(&str, &str)]) -> Signed {
        let mut h = vec![
            ("host", HOST),
            ("x-amz-content-sha256", EMPTY),
            ("x-amz-date", DATE),
        ];
        h.extend_from_slice(extra);
        sign(
            "GET",
            path,
            query,
            &h,
            EMPTY,
            (AK, SK),
            "us-east-1",
            "s3",
            DATE,
        )
    }

    // The AWS documentation's "Examples: Signature Calculations in AWS Signature Version 4".
    #[test]
    fn sigv4_get_object_with_range_matches_the_aws_vector() {
        let s = vector("/test.txt", &[], &[("range", "bytes=0-9")]);
        assert_eq!(
            s.signed_headers,
            "host;range;x-amz-content-sha256;x-amz-date"
        );
        assert_eq!(
            s.signature,
            "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        assert_eq!(
            s.authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn sigv4_bucket_lifecycle_matches_the_aws_vector() {
        let s = vector("/", &[("lifecycle", "")], &[]);
        assert_eq!(
            s.signature,
            "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
        );
    }

    #[test]
    fn sigv4_list_objects_matches_the_aws_vector() {
        let s = vector("/", &[("max-keys", "2"), ("prefix", "J")], &[]);
        assert_eq!(
            s.signature,
            "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
    }

    #[test]
    fn signing_key_matches_the_aws_iam_vector() {
        let k = signing_key(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20150830",
            "us-east-1",
            "iam",
        );
        assert_eq!(
            hex(&k),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    #[test]
    fn uri_encoding_and_query_order() {
        assert_eq!(uri_encode("a b/c+d~é", true), "a%20b/c%2Bd~%C3%A9");
        assert_eq!(uri_encode("a/b", false), "a%2Fb");
        assert_eq!(
            canonical_query(&[("prefix", "a/b"), ("delimiter", "/"), ("list-type", "2")]),
            "delimiter=%2F&list-type=2&prefix=a%2Fb"
        );
    }

    const LIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>media</Name><Prefix>photos/</Prefix>
<KeyCount>3</KeyCount><MaxKeys>200</MaxKeys><Delimiter>/</Delimiter><IsTruncated>true</IsTruncated>
<NextContinuationToken>1abc/def==</NextContinuationToken>
<Contents><Key>photos/a &amp; b.txt</Key><LastModified>2026-12-04T10:00:00.000Z</LastModified><ETag>"x"</ETag><Size>1536</Size><StorageClass>STANDARD</StorageClass></Contents>
<Contents><Key>photos/empty</Key><LastModified>2026-12-04T10:01:00.000Z</LastModified><Size>0</Size></Contents>
<CommonPrefixes><Prefix>photos/2026/</Prefix></CommonPrefixes><CommonPrefixes><Prefix>photos/&#x41;/</Prefix></CommonPrefixes>
</ListBucketResult>"#;

    #[test]
    fn list_objects_v2_xml_is_parsed() {
        let l = parse_listing(LIST);
        assert_eq!(l.prefixes, ["photos/2026/", "photos/A/"]);
        assert_eq!(l.objects.len(), 2);
        assert_eq!(
            l.objects[0],
            Object {
                key: "photos/a & b.txt".into(),
                size: 1536,
                modified: "2026-12-04T10:00:00.000Z".into()
            }
        );
        assert!(l.truncated);
        assert_eq!(l.next.as_deref(), Some("1abc/def=="));
        // The request's own <Prefix> is not a sub-prefix.
        assert!(!l.prefixes.contains(&"photos/".to_string()));
        assert_eq!(
            parse_listing("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"),
            Listing::default()
        );
    }

    #[test]
    fn buckets_and_errors_are_parsed() {
        let b = parse_buckets("<ListAllMyBucketsResult><Owner><ID>x</ID></Owner><Buckets><Bucket><Name>one</Name><CreationDate>2026-01-01T00:00:00.000Z</CreationDate></Bucket><Bucket><Name>two</Name></Bucket></Buckets></ListAllMyBucketsResult>");
        assert_eq!(
            b.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            ["one", "two"]
        );
        assert_eq!(b[0].created, "2026-01-01T00:00:00.000Z");
        assert_eq!(parse_error("<Error><Code>NoSuchBucket</Code><Message>The specified bucket does not exist</Message></Error>").unwrap(), "NoSuchBucket: The specified bucket does not exist");
    }

    #[test]
    fn prefixes_cannot_climb_or_smuggle() {
        assert_eq!(clean_prefix("").as_deref(), Some(""));
        assert_eq!(clean_prefix("a/b").as_deref(), Some("a/b/"));
        assert_eq!(clean_prefix("a/b/").as_deref(), Some("a/b/"));
        assert_eq!(clean_prefix("a b/ü/").as_deref(), Some("a b/ü/"));
        for bad in [
            "/a",
            "a/../b",
            "..",
            "../x/",
            "a//b",
            "./a",
            "a\\b",
            "a\nb",
            "a\0b",
            &"x/".repeat(600),
        ] {
            assert_eq!(clean_prefix(bad), None, "{bad:?}");
        }
        assert_eq!(clean_key("a/b.txt"), Some("a/b.txt"));
        for bad in ["", "a/", "../etc/passwd", "a/./b", "/abs", "a\r\nb"] {
            assert_eq!(clean_key(bad), None, "{bad:?}");
        }
        assert!(
            valid_bucket("my-bucket.01")
                && !valid_bucket("ab")
                && !valid_bucket("Up")
                && !valid_bucket("a/b")
                && !valid_bucket("-ab")
                && !valid_bucket("a..b")
        );
        assert!(clean_token("1abc/def==") && !clean_token("") && !clean_token("a\nb"));
    }

    #[test]
    fn navigation_helpers() {
        assert_eq!(parent_prefix("a/b/"), "a/");
        assert_eq!(parent_prefix("a/"), "");
        assert_eq!(parent_prefix(""), "");
        assert_eq!(
            crumbs("a/b/"),
            [
                ("a".to_string(), "a/".to_string()),
                ("b".to_string(), "a/b/".to_string())
            ]
        );
        assert!(crumbs("").is_empty());
    }

    #[test]
    fn replies_parse_plain_chunked_and_oversize() {
        let plain =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello";
        let r = read_reply(&mut &plain[..], 100).unwrap();
        assert_eq!(
            (
                r.status,
                r.body.as_slice(),
                r.headers["content-type"].as_str()
            ),
            (200, &b"hello"[..], "text/plain")
        );
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=1\r\n world\r\n0\r\n\r\n";
        assert_eq!(
            read_reply(&mut &chunked[..], 100).unwrap().body,
            b"hello world"
        );
        assert!(read_reply(&mut &plain[..], 3).is_err());
        assert!(read_reply(&mut &b"garbage"[..], 10).is_err());
    }

    /// A one-shot fake S3: records the request head, answers `body`.
    fn fake(status: &str, body: &'static str) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let status = status.to_string();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut head = Vec::new();
            let mut r = BufReader::new(s.try_clone().unwrap());
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                head.push(line.trim().to_string());
            }
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            head
        });
        (port, h)
    }

    /// Against a real MinIO: `PADDOCK_LIVE_S3_PORT=19500 cargo test -p paddock-core live_minio -- --ignored`.
    #[test]
    #[ignore]
    fn live_minio_round_trip() {
        let port: u16 = std::env::var("PADDOCK_LIVE_S3_PORT")
            .unwrap()
            .parse()
            .unwrap();
        let c = Client::new(port, "minioadmin", "minioadmin");
        let _ = c.create_bucket("live-test");
        assert!(c
            .create_bucket("live-test")
            .unwrap_err()
            .to_string()
            .contains("BucketAlreadyOwnedByYou"));
        assert!(c
            .list_buckets()
            .unwrap()
            .iter()
            .any(|b| b.name == "live-test"));
        let l = c.list_objects("live-test", "", None).unwrap();
        eprintln!("{l:?}");
        if let Some(o) = l.objects.first() {
            let (bytes, _) = c.get_object("live-test", &o.key).unwrap();
            assert_eq!(bytes.len() as u64, o.size);
        }
    }

    #[test]
    fn client_signs_and_encodes_a_listing_request() {
        let (port, h) = fake("200 OK", LIST);
        let l = Client::new(port, "minioadmin", "minioadmin")
            .list_objects("media", "photos/", Some("tok/en"))
            .unwrap();
        assert_eq!(l.objects.len(), 2);
        let head = h.join().unwrap();
        assert_eq!(head[0], "GET /media?continuation-token=tok%2Fen&delimiter=%2F&list-type=2&max-keys=200&prefix=photos%2F HTTP/1.1");
        let auth = head
            .iter()
            .find(|l| l.starts_with("Authorization:"))
            .unwrap();
        assert!(
            auth.contains("Credential=minioadmin/") && auth.contains("/us-east-1/s3/aws4_request"),
            "{auth}"
        );
        assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
        assert!(head.iter().any(|l| l.starts_with("Host: 127.0.0.1:")));
    }

    #[test]
    fn client_surfaces_s3_errors_and_refuses_bad_names_before_connecting() {
        let (port, h) = fake(
            "404 Not Found",
            "<Error><Code>NoSuchBucket</Code><Message>gone</Message></Error>",
        );
        let e = Client::new(port, "a", "b")
            .list_buckets()
            .unwrap_err()
            .to_string();
        assert!(e.contains("404") && e.contains("NoSuchBucket: gone"), "{e}");
        h.join().unwrap();
        let c = Client::new(1, "a", "b"); // port 1: would fail to connect if we got that far
        assert!(c
            .create_bucket("Bad Name")
            .unwrap_err()
            .to_string()
            .contains("not a valid bucket"));
        assert!(c
            .get_object("media", "../x")
            .unwrap_err()
            .to_string()
            .contains("invalid"));
        assert!(c
            .list_objects("a/b", "", None)
            .unwrap_err()
            .to_string()
            .contains("invalid"));
    }
}
