//! Paddock Tinker engine: runner script, request/event types, execution,
//! history and snippets. Wire contract: `docs/tinker-protocol.md`.

pub mod transport;

use anyhow::Result;
pub use transport::{Local, Spawn, Transport};

/// Pick the transport for a connection id.
///
/// TODO(connections agent): replace the `Some(_)` arm with a lookup into
/// `conn.rs` (`~/.paddock/tinker/connections.toml`) returning ssh/docker/etc.
/// `None` means "run locally"; callers that know the site's php binary and
/// directory build [`Local`] themselves, so this placeholder only exists to
/// give the connections work a single registration point.
pub fn transport_for(conn_id: Option<&str>) -> Result<Box<dyn Transport>> {
    match conn_id {
        None => Ok(Box::new(Local {
            php: std::path::PathBuf::from("php"),
            cwd: std::env::current_dir()?,
        })),
        Some(_) => anyhow::bail!("connections not available yet"),
    }
}
