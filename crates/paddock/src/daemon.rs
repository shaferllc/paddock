//! CLI half of the control protocol: connect to `paddockd`'s unix socket, send
//! one [`Request`], read one [`Response`]. Blocking (the CLI has no runtime).

use std::io::{Read, Write};

use anyhow::{bail, Context};
use paddock_core::ipc::{Envelope, Request, Response, MAX_FRAME};
use paddock_core::PROTOCOL_VERSION;

#[cfg(unix)]
fn connect(path: &std::path::Path) -> std::io::Result<std::os::unix::net::UnixStream> {
    std::os::unix::net::UnixStream::connect(path)
}

/// A named pipe opens like a file. paddockd serves one instance per client and
/// re-creates it immediately, but a connect can still land in the gap
/// (`ERROR_PIPE_BUSY`, 231), so retry briefly.
#[cfg(windows)]
fn connect(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut tries = 0;
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
        {
            Err(e) if e.raw_os_error() == Some(231) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            other => return other,
        }
    }
}

/// Send `request` to the daemon and return its decoded response. Surfaces a
/// friendly error if the daemon isn't running.
pub fn call(request: Request, home_override: Option<&str>) -> anyhow::Result<Response> {
    let socket = paddock_core::paths::daemon_socket(home_override)?;
    let mut stream = connect(&socket).map_err(|e| {
        anyhow::anyhow!(
            "could not reach paddockd at {} ({e}). Is the daemon running? Start it with `paddockd`.",
            socket.display()
        )
    })?;

    write_frame(&mut stream, &Envelope::new(request))?;
    let env: Envelope<Response> = read_frame(&mut stream)?;
    if env.protocol != PROTOCOL_VERSION {
        bail!(
            "protocol mismatch: client v{PROTOCOL_VERSION}, daemon v{}. Rebuild the mismatched binary.",
            env.protocol
        );
    }
    Ok(env.payload)
}

/// Ask a still-running pre-rename `dpld` (which listens on `dpld.sock`, not
/// `paddockd.sock`) to shut down. Returns whether one answered. Speaks the same
/// wire protocol, so no version check: a Shutdown is all we want from it.
#[cfg(unix)]
pub fn shutdown_legacy_daemon(home_override: Option<&str>) -> bool {
    let mut any = false;
    for socket in paddock_core::paths::legacy_daemon_sockets(home_override) {
        if !socket.exists() {
            continue;
        }
        let ask = |request: Request| -> anyhow::Result<()> {
            let mut stream = connect(&socket)?;
            write_frame(&mut stream, &Envelope::new(request))?;
            let _: Envelope<Response> = read_frame(&mut stream)?;
            Ok(())
        };
        if ask(Request::Ping).is_ok() {
            any = true;
            let _ = ask(Request::Shutdown);
        }
    }
    any
}

fn write_frame<T: serde::Serialize>(stream: &mut impl Write, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value).context("encoding request")?;
    let len = u32::try_from(bytes.len()).context("request too large")?;
    stream.write_all(&len.to_be_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

fn read_frame<T: serde::de::DeserializeOwned>(stream: &mut impl Read) -> anyhow::Result<T> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .context("reading response length")?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME {
        bail!("response frame too large: {len} bytes");
    }
    let mut buf = vec![0u8; len as usize];
    stream
        .read_exact(&mut buf)
        .context("reading response body")?;
    serde_json::from_slice(&buf).context("decoding response")
}
