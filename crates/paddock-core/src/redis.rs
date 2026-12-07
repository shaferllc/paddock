//! A minimal RESP2 client for the cache browser (`paddock redis`, `/redis`).
//!
//! No dependency: framing/parsing is pure and unit-tested; I/O is a std
//! `TcpStream` to loopback with 2 s connect/read/write timeouts. Reads are
//! bounded: a value is cut at [`MAX_VALUE`] bytes and a collection at
//! [`MAX_ITEMS`] elements, with `truncated` set. Keys are only ever listed
//! with `SCAN` (never `KEYS`); hashes and sets are read with `HSCAN`/`SSCAN`
//! so a huge one is never pulled whole.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::Serialize;

use crate::ipc::ServiceInfo;

pub const MAX_VALUE: usize = 64 * 1024;
pub const MAX_ITEMS: usize = 200;
const TIMEOUT: Duration = Duration::from_secs(2);
/// A reply array bigger than this is a protocol error, not data.
const MAX_ARRAY: i64 = 1_000_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Simple(String),
    Error(String),
    Int(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<Value>>),
}

impl Value {
    fn text(&self) -> String {
        match self {
            Value::Simple(s) => s.clone(),
            Value::Bulk(Some(b)) => String::from_utf8_lossy(b).into_owned(),
            Value::Int(i) => i.to_string(),
            _ => String::new(),
        }
    }
    fn items(&self) -> &[Value] {
        match self {
            Value::Array(Some(v)) => v,
            _ => &[],
        }
    }
}

/// Encode a command as a RESP array of bulk strings.
pub fn encode(args: &[&[u8]]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for a in args {
        out.extend(format!("${}\r\n", a.len()).as_bytes());
        out.extend_from_slice(a);
        out.extend(b"\r\n");
    }
    out
}

fn line<R: BufRead>(r: &mut R) -> Result<String> {
    let mut l = Vec::new();
    if r.take(MAX_VALUE as u64).read_until(b'\n', &mut l)? == 0 {
        bail!("connection closed");
    }
    if !l.ends_with(b"\r\n") {
        bail!("malformed reply line");
    }
    l.truncate(l.len() - 2);
    Ok(String::from_utf8_lossy(&l).into_owned())
}

/// Read one reply. A bulk longer than [`MAX_VALUE`] keeps its first
/// [`MAX_VALUE`] bytes, the rest is drained (so the stream stays in sync) and
/// `*truncated` is set.
pub fn read_value<R: BufRead>(r: &mut R, truncated: &mut bool, depth: u8) -> Result<Value> {
    let l = line(r)?;
    let (kind, rest) = l.split_at(l.chars().next().map_or(0, char::len_utf8));
    let num = || {
        rest.parse::<i64>()
            .map_err(|_| anyhow!("bad RESP number `{rest}`"))
    };
    Ok(match kind {
        "+" => Value::Simple(rest.into()),
        "-" => Value::Error(rest.into()),
        ":" => Value::Int(num()?),
        "$" => {
            let n = num()?;
            if n < 0 {
                return Ok(Value::Bulk(None));
            }
            let n = n as u64;
            let keep = n.min(MAX_VALUE as u64);
            let mut buf = Vec::new();
            r.take(keep).read_to_end(&mut buf)?;
            if n > keep {
                *truncated = true;
                std::io::copy(&mut r.take(n - keep), &mut std::io::sink())?;
            }
            let mut crlf = [0u8; 2];
            r.read_exact(&mut crlf)?;
            if &crlf != b"\r\n" || buf.len() as u64 != keep {
                bail!("malformed bulk string");
            }
            Value::Bulk(Some(buf))
        }
        "*" => {
            let n = num()?;
            if n < 0 {
                return Ok(Value::Array(None));
            }
            if n > MAX_ARRAY || depth > 3 {
                bail!("unreasonable RESP array");
            }
            Value::Array(Some(
                (0..n)
                    .map(|_| read_value(r, truncated, depth + 1))
                    .collect::<Result<_>>()?,
            ))
        }
        _ => bail!(
            "not a RESP2 reply: `{}`",
            l.chars().take(40).collect::<String>()
        ),
    })
}

// ---------------------------------------------------------------- results

#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct KeyView {
    pub key: String,
    #[serde(rename = "type")]
    pub ty: String,
    /// Milliseconds left; `None` = no expiry.
    pub ttl_ms: Option<i64>,
    /// Element count (string: byte length).
    pub size: i64,
    /// string -> `[text]`; list/set -> items; hash/zset -> flattened `field, value` / `member, score` pairs.
    pub value: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Default)]
pub struct Stats {
    pub version: String,
    pub hits: u64,
    pub misses: u64,
    /// `hits / (hits + misses)`, `None` before the first lookup.
    pub hit_rate: Option<f64>,
    pub used_memory_human: String,
    pub connected_clients: u64,
    /// `(db, keys, expires)`.
    pub databases: Vec<(String, u64, u64)>,
}

/// Parse `INFO` text.
pub fn parse_info(text: &str) -> Stats {
    let mut s = Stats::default();
    for l in text.lines() {
        let Some((k, v)) = l.trim().split_once(':') else {
            continue;
        };
        let n = || v.parse::<u64>().unwrap_or(0);
        match k {
            "redis_version" | "valkey_version" if s.version.is_empty() => s.version = v.into(),
            "keyspace_hits" => s.hits = n(),
            "keyspace_misses" => s.misses = n(),
            "used_memory_human" => s.used_memory_human = v.into(),
            "connected_clients" => s.connected_clients = n(),
            _ if k.len() > 2
                && k.starts_with("db")
                && k[2..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                let f = |name: &str| {
                    v.split(',')
                        .find_map(|p| p.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
                        .unwrap_or(0)
                };
                s.databases.push((k.into(), f("keys"), f("expires")));
            }
            _ => {}
        }
    }
    let total = s.hits + s.misses;
    s.hit_rate = (total > 0).then(|| s.hits as f64 / total as f64);
    s
}

// ----------------------------------------------------------------- client

pub struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
    truncated: bool,
}

impl Client {
    /// Connect to loopback `port`. Callers must have validated the port.
    pub fn connect(port: u16) -> Result<Client> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let w = TcpStream::connect_timeout(&addr, TIMEOUT)
            .map_err(|e| anyhow!("can't reach 127.0.0.1:{port}: {e}"))?;
        w.set_read_timeout(Some(TIMEOUT))?;
        w.set_write_timeout(Some(TIMEOUT))?;
        Ok(Client {
            r: BufReader::new(w.try_clone()?),
            w,
            truncated: false,
        })
    }

    /// Send one command; a server `-ERR` becomes an `Err`.
    pub fn cmd(&mut self, args: &[&str]) -> Result<Value> {
        let a: Vec<&[u8]> = args.iter().map(|s| s.as_bytes()).collect();
        self.w.write_all(&encode(&a))?;
        match read_value(&mut self.r, &mut self.truncated, 0)? {
            Value::Error(e) => bail!("{e}"),
            v => Ok(v),
        }
    }

    /// One `SCAN` step: `(next cursor, keys)`. Cursor `"0"` again means done.
    pub fn scan(
        &mut self,
        cursor: &str,
        pattern: Option<&str>,
        count: usize,
    ) -> Result<(String, Vec<String>)> {
        let c = count.clamp(1, MAX_ITEMS).to_string();
        let mut args = vec!["SCAN", cursor];
        if let Some(p) = pattern.filter(|p| !p.is_empty()) {
            args.extend(["MATCH", p]);
        }
        args.extend(["COUNT", &c]);
        let v = self.cmd(&args)?;
        let [next, keys] = v.items() else {
            bail!("bad SCAN reply")
        };
        Ok((next.text(), keys.items().iter().map(Value::text).collect()))
    }

    pub fn del(&mut self, key: &str) -> Result<i64> {
        match self.cmd(&["DEL", key])? {
            Value::Int(n) => Ok(n),
            _ => bail!("bad DEL reply"),
        }
    }

    pub fn stats(&mut self) -> Result<Stats> {
        Ok(parse_info(&self.cmd(&["INFO"])?.text()))
    }

    /// Type, TTL, size and a capped copy of the value.
    pub fn key(&mut self, key: &str) -> Result<KeyView> {
        let ty = self.cmd(&["TYPE", key])?.text();
        let mut kv = KeyView {
            key: key.into(),
            ty: ty.clone(),
            ..Default::default()
        };
        if ty == "none" {
            return Ok(kv);
        }
        kv.ttl_ms = match self.cmd(&["PTTL", key])? {
            Value::Int(n) if n >= 0 => Some(n),
            _ => None,
        };
        let last = (MAX_ITEMS - 1).to_string();
        let cnt = MAX_ITEMS.to_string();
        let (len_cmd, read): (&str, Vec<&str>) = match ty.as_str() {
            "string" => ("STRLEN", vec!["GET", key]),
            "list" => ("LLEN", vec!["LRANGE", key, "0", &last]),
            "set" => ("SCARD", vec!["SSCAN", key, "0", "COUNT", &cnt]),
            "hash" => ("HLEN", vec!["HSCAN", key, "0", "COUNT", &cnt]),
            "zset" => ("ZCARD", vec!["ZRANGE", key, "0", &last, "WITHSCORES"]),
            _ => return Ok(kv), // streams, modules: type and TTL only
        };
        if let Value::Int(n) = self.cmd(&[len_cmd, key])? {
            kv.size = n;
        }
        self.truncated = false;
        let v = self.cmd(&read)?;
        let mut items: Vec<String> = match ty.as_str() {
            "string" => vec![v.text()],
            "set" | "hash" => match v.items() {
                [_, batch] => batch.items().iter().map(Value::text).collect(),
                _ => vec![],
            },
            _ => v.items().iter().map(Value::text).collect(),
        };
        let per = if ty == "hash" || ty == "zset" { 2 } else { 1 };
        let cap = MAX_ITEMS * per;
        kv.truncated =
            self.truncated || items.len() > cap || (ty != "string" && kv.size as usize > MAX_ITEMS);
        items.truncate(cap);
        kv.value = items;
        Ok(kv)
    }
}

// ----------------------------------------------------------- instances

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Instance {
    pub name: String,
    pub engine: String,
    pub port: u16,
}

/// The running Redis/Valkey instances among the daemon's services — the only
/// ports the browser may connect to.
pub fn instances(services: &[ServiceInfo]) -> Vec<Instance> {
    services
        .iter()
        .filter(|s| s.running && matches!(s.engine.as_str(), "redis" | "valkey" | "keydb"))
        .map(|s| Instance {
            name: s.name.clone(),
            engine: s.engine.clone(),
            port: s.port,
        })
        .collect()
}

pub fn is_known(known: &[Instance], port: u16) -> bool {
    known.iter().any(|i| i.port == port)
}

/// Default instance: the one a project's `.env` points at (loopback host), else the first.
pub fn default_instance<'a>(known: &'a [Instance], env_text: Option<&str>) -> Option<&'a Instance> {
    let env = env_text.map(crate::health::parse_env).unwrap_or_default();
    let local = env
        .get("REDIS_HOST")
        .is_none_or(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1"));
    let wanted = env.get("REDIS_PORT").and_then(|p| p.parse::<u16>().ok());
    wanted
        .filter(|_| local)
        .and_then(|p| known.iter().find(|i| i.port == p))
        .or_else(|| known.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(b: &[u8]) -> Result<Value> {
        read_value(&mut &b[..], &mut false, 0)
    }

    #[test]
    fn encodes_commands() {
        assert_eq!(encode(&[b"GET", b"k"]), b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n");
    }

    #[test]
    fn parses_every_type() {
        assert_eq!(rd(b"+OK\r\n").unwrap(), Value::Simple("OK".into()));
        assert_eq!(rd(b"-ERR no\r\n").unwrap(), Value::Error("ERR no".into()));
        assert_eq!(rd(b":-7\r\n").unwrap(), Value::Int(-7));
        assert_eq!(rd(b"$-1\r\n").unwrap(), Value::Bulk(None));
        assert_eq!(
            rd(b"$3\r\na\r\n\r\n").unwrap(),
            Value::Bulk(Some(b"a\r\n".to_vec()))
        );
        assert_eq!(
            rd(b"*2\r\n$1\r\n0\r\n*1\r\n:1\r\n").unwrap(),
            Value::Array(Some(vec![
                Value::Bulk(Some(b"0".to_vec())),
                Value::Array(Some(vec![Value::Int(1)]))
            ]))
        );
        assert!(rd(b"?what\r\n").is_err());
        assert!(rd(b"$5\r\nab").is_err());
        assert!(rd(b"*99999999\r\n").is_err());
    }

    #[test]
    fn oversized_bulk_is_capped_and_stream_stays_in_sync() {
        let mut data = format!("${}\r\n", MAX_VALUE + 10).into_bytes();
        data.extend(vec![b'x'; MAX_VALUE + 10]);
        data.extend(b"\r\n:5\r\n");
        let mut cur = &data[..];
        let mut t = false;
        match read_value(&mut cur, &mut t, 0).unwrap() {
            Value::Bulk(Some(b)) => assert_eq!(b.len(), MAX_VALUE),
            v => panic!("{v:?}"),
        }
        assert!(t);
        assert_eq!(read_value(&mut cur, &mut t, 0).unwrap(), Value::Int(5));
    }

    #[test]
    fn info_parses_and_computes_hit_rate() {
        let s = parse_info("# Server\r\nredis_version:7.2.4\r\nconnected_clients:3\r\nused_memory_human:1.50M\r\nkeyspace_hits:75\r\nkeyspace_misses:25\r\ndb0:keys=10,expires=2,avg_ttl=0\r\ndbfoo:x:y\r\n");
        assert_eq!(
            (s.version.as_str(), s.hits, s.connected_clients),
            ("7.2.4", 75, 3)
        );
        assert_eq!(s.hit_rate, Some(0.75));
        assert_eq!(s.databases, vec![("db0".to_string(), 10, 2)]);
        assert_eq!(parse_info("").hit_rate, None);
    }

    fn svc(name: &str, engine: &str, port: u16, running: bool) -> ServiceInfo {
        ServiceInfo {
            name: name.into(),
            engine: engine.into(),
            port,
            installed: true,
            running,
            external: false,
            version: String::new(),
            autostart: true,
            adopted: false,
        }
    }

    #[test]
    fn only_running_redis_like_instances_are_known() {
        let k = instances(&[
            svc("pg", "postgres", 5432, true),
            svc("cache", "valkey", 6380, true),
            svc("old", "redis", 6379, false),
            svc("r", "redis", 6381, true),
        ]);
        assert_eq!(
            k.iter().map(|i| i.port).collect::<Vec<_>>(),
            vec![6380, 6381]
        );
        assert!(is_known(&k, 6381));
        assert!(!is_known(&k, 5432));
        assert!(!is_known(&k, 6379));
    }

    #[test]
    fn default_follows_the_env_file() {
        let k = instances(&[
            svc("a", "valkey", 6380, true),
            svc("b", "redis", 6381, true),
        ]);
        assert_eq!(
            default_instance(&k, Some("REDIS_PORT=6381\n"))
                .unwrap()
                .port,
            6381
        );
        assert_eq!(
            default_instance(&k, Some("REDIS_PORT=9999\n"))
                .unwrap()
                .port,
            6380
        );
        // A remote REDIS_HOST isn't one of ours.
        assert_eq!(
            default_instance(&k, Some("REDIS_HOST=cache.prod\nREDIS_PORT=6381\n"))
                .unwrap()
                .port,
            6380
        );
        assert_eq!(default_instance(&k, None).unwrap().port, 6380);
        assert!(default_instance(&[], None).is_none());
    }

    /// Fake server: answers each command from a script.
    fn fake(script: Vec<Vec<u8>>) -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            for reply in script {
                if read_value(&mut r, &mut false, 0).is_err() {
                    return;
                }
                s.write_all(&reply).unwrap();
            }
        });
        port
    }

    #[test]
    fn client_caps_collections_and_flags_truncation() {
        let mut list = format!("*{}\r\n", MAX_ITEMS).into_bytes();
        for i in 0..MAX_ITEMS {
            list.extend(format!("$2\r\n{:02}\r\n", i % 100).bytes());
        }
        let port = fake(vec![
            b"+list\r\n".to_vec(),
            b":-1\r\n".to_vec(),
            b":500\r\n".to_vec(),
            list,
        ]);
        let kv = Client::connect(port).unwrap().key("q").unwrap();
        assert_eq!(
            (kv.ty.as_str(), kv.ttl_ms, kv.size, kv.value.len()),
            ("list", None, 500, MAX_ITEMS)
        );
        assert!(kv.truncated);
    }

    /// Real server, only when `PADDOCK_TEST_REDIS_BIN` names redis-server/valkey-server.
    #[test]
    #[ignore]
    fn real_server_roundtrip() {
        let Some(bin) = std::env::var_os("PADDOCK_TEST_REDIS_BIN") else {
            return;
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = std::env::temp_dir().join(format!("paddock-redis-{port}"));
        std::fs::create_dir_all(&dir).unwrap();
        let mut child = std::process::Command::new(bin)
            .args([
                "--port",
                &port.to_string(),
                "--bind",
                "127.0.0.1",
                "--save",
                "",
                "--appendonly",
                "no",
                "--dir",
            ])
            .arg(&dir)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let result = std::panic::catch_unwind(|| {
            let mut c = (0..50)
                .find_map(|_| {
                    Client::connect(port).ok().or_else(|| {
                        std::thread::sleep(Duration::from_millis(100));
                        None
                    })
                })
                .unwrap();
            c.cmd(&["SET", "a", "1", "EX", "100"]).unwrap();
            c.cmd(&["HSET", "h", "f", "v"]).unwrap();
            c.cmd(&["RPUSH", "l", "x", "y"]).unwrap();
            c.cmd(&["ZADD", "z", "1.5", "m"]).unwrap();
            c.cmd(&["SADD", "s", "m"]).unwrap();
            let (cur, keys) = c.scan("0", None, 100).unwrap();
            assert_eq!(cur, "0");
            assert_eq!(keys.len(), 5);
            let a = c.key("a").unwrap();
            assert_eq!((a.value, a.size), (vec!["1".to_string()], 1));
            assert!(a.ttl_ms.unwrap() > 0);
            assert_eq!(c.key("h").unwrap().value, vec!["f", "v"]);
            assert_eq!(c.key("l").unwrap().value, vec!["x", "y"]);
            assert_eq!(c.key("z").unwrap().value, vec!["m", "1.5"]);
            assert_eq!(c.key("s").unwrap().value, vec!["m"]);
            assert_eq!(c.key("nope").unwrap().ty, "none");
            assert_eq!(c.del("a").unwrap(), 1);
            assert_eq!(c.stats().unwrap().databases.len(), 1);
        });
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        result.unwrap();
    }
}
