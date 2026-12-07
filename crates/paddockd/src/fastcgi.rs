//! A minimal FastCGI responder client — just enough to gateway one HTTP
//! request to a php-fpm pool and read the response back. We hand-roll the
//! protocol (rather than depend on an unstable crate) because the responder
//! flow is small and well-specified: BEGIN_REQUEST → PARAMS → STDIN → read
//! STDOUT until END_REQUEST.

use std::net::SocketAddr;

use anyhow::{bail, Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

// Record types.
const FCGI_BEGIN_REQUEST: u8 = 1;
const FCGI_END_REQUEST: u8 = 3;
const FCGI_PARAMS: u8 = 4;
const FCGI_STDIN: u8 = 5;
const FCGI_STDOUT: u8 = 6;
const FCGI_RESPONDER: u8 = 1;
const REQUEST_ID: u16 = 1;

/// The parsed CGI response from php-fpm.
pub struct FcgiResponse {
    /// The concatenated STDOUT stream. The proxy splits it into the raw header
    /// block + body. (FastCGI STDERR is read off the socket but discarded — it's
    /// unused today.)
    pub stdout: Vec<u8>,
}

/// Execute one responder request against a php-fpm listening at `addr`.
/// `params` are the CGI/FastCGI name/value pairs; `body` is the request body.
pub async fn request(
    addr: SocketAddr,
    params: &[(String, String)],
    body: &[u8],
) -> Result<FcgiResponse> {
    // Bounded connect: a wedged php-fpm master must not hang the request
    // forever (a truly dead port refuses fast; a stuck one would hang).
    //
    // A master spawned a moment ago (daemon start, first request to a site) is
    // not listening yet and refuses connections for a few hundred ms. Nothing
    // has been sent at that point, so retrying is safe, and beats a 502.
    let started = std::time::Instant::now();
    let mut stream = loop {
        let attempt =
            tokio::time::timeout(std::time::Duration::from_secs(5), TcpStream::connect(addr))
                .await
                .map_err(|_| anyhow::anyhow!("timed out connecting to php-fpm at {addr}"))?;
        match attempt {
            Ok(s) => break s,
            Err(e)
                if e.kind() == std::io::ErrorKind::ConnectionRefused
                    && started.elapsed() < std::time::Duration::from_secs(3) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }
            Err(e) => {
                return Err(e).with_context(|| format!("connecting to php-fpm at {addr}"));
            }
        }
    };

    // One packet, one syscall: the whole request is assembled first. Written record by
    // record (header and content separately) it was ~8 small writes per request, which
    // Nagle + delayed ACK on loopback can stall on.
    stream.set_nodelay(true).ok();
    let mut out = Vec::with_capacity(512 + body.len());
    // BEGIN_REQUEST: role=RESPONDER, flags=0 (close after request).
    push_record(
        &mut out,
        FCGI_BEGIN_REQUEST,
        &[0u8, FCGI_RESPONDER, 0, 0, 0, 0, 0, 0],
    )?;
    // PARAMS (chunked if large), then an empty PARAMS to terminate.
    let mut param_bytes = Vec::new();
    for (k, v) in params {
        encode_pair(&mut param_bytes, k.as_bytes(), v.as_bytes());
    }
    push_stream(&mut out, FCGI_PARAMS, &param_bytes)?;
    push_record(&mut out, FCGI_PARAMS, &[])?;
    // STDIN (the body), then an empty STDIN to terminate.
    push_stream(&mut out, FCGI_STDIN, body)?;
    push_record(&mut out, FCGI_STDIN, &[])?;
    stream.write_all(&out).await?;
    // Replies come as many small records; read them through a buffer.
    let mut stream = tokio::io::BufReader::new(stream);

    // Read records until END_REQUEST.
    let mut stdout = Vec::new();
    loop {
        let mut header = [0u8; 8];
        stream
            .read_exact(&mut header)
            .await
            .context("reading FastCGI record header")?;
        let rtype = header[1];
        let content_len = u16::from_be_bytes([header[4], header[5]]) as usize;
        let padding = header[6] as usize;

        let mut content = vec![0u8; content_len];
        if content_len > 0 {
            stream
                .read_exact(&mut content)
                .await
                .context("reading FastCGI content")?;
        }
        if padding > 0 {
            let mut pad = vec![0u8; padding];
            stream.read_exact(&mut pad).await.ok();
        }

        match rtype {
            FCGI_STDOUT => stdout.extend_from_slice(&content),
            FCGI_END_REQUEST => break,
            // FCGI_STDERR and anything else: consumed above, discarded.
            _ => {}
        }
    }

    Ok(FcgiResponse { stdout })
}

/// Append one FastCGI record with the given type and content (<= 64KB).
fn push_record(out: &mut Vec<u8>, rtype: u8, content: &[u8]) -> Result<()> {
    if content.len() > u16::MAX as usize {
        bail!("FastCGI record too large");
    }
    let len = content.len() as u16;
    out.extend_from_slice(&[
        1, // version
        rtype,
        (REQUEST_ID >> 8) as u8,
        (REQUEST_ID & 0xff) as u8,
        (len >> 8) as u8,
        (len & 0xff) as u8,
        0, // padding length
        0, // reserved
    ]);
    out.extend_from_slice(content);
    Ok(())
}

/// Append a possibly-large payload as a sequence of records of <= 32KB each.
fn push_stream(out: &mut Vec<u8>, rtype: u8, data: &[u8]) -> Result<()> {
    for chunk in data.chunks(32 * 1024) {
        push_record(out, rtype, chunk)?;
    }
    Ok(())
}

/// Encode one FastCGI name/value pair (1- or 4-byte lengths).
fn encode_pair(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    encode_len(out, name.len());
    encode_len(out, value.len());
    out.extend_from_slice(name);
    out.extend_from_slice(value);
}

fn encode_len(out: &mut Vec<u8>, len: usize) {
    if len < 128 {
        out.push(len as u8);
    } else {
        let l = len as u32;
        out.push((l >> 24) as u8 | 0x80);
        out.push((l >> 16) as u8);
        out.push((l >> 8) as u8);
        out.push(l as u8);
    }
}

#[cfg(test)]
mod framing_tests {
    use super::*;

    #[test]
    fn records_are_framed_and_large_payloads_are_chunked() {
        let mut out = Vec::new();
        push_record(&mut out, FCGI_PARAMS, &[]).unwrap();
        assert_eq!(out, [1, FCGI_PARAMS, 0, 1, 0, 0, 0, 0]);
        out.clear();
        push_stream(&mut out, FCGI_STDIN, &vec![7u8; 32 * 1024 + 5]).unwrap();
        assert_eq!(out.len(), 2 * 8 + 32 * 1024 + 5);
        assert_eq!(u16::from_be_bytes([out[4], out[5]]) as usize, 32 * 1024);
        assert_eq!(
            out[8 + 32 * 1024 + 5],
            5,
            "second record carries the remainder"
        );
        out.clear();
        push_stream(&mut out, FCGI_STDIN, &[]).unwrap();
        assert!(
            out.is_empty(),
            "an empty body writes nothing; the terminator is separate"
        );
        assert!(push_record(&mut out, FCGI_STDIN, &vec![0u8; 65536]).is_err());
    }
}
