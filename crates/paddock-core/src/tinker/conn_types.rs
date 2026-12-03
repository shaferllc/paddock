//! Local stand-in for the engine's `transport.rs` (`Transport` + `Spawn`).
//!
//! The engine workstream owns the canonical definitions; this file mirrors that
//! exact shape so the connections code compiles on its own. At merge, delete
//! this file and change the single `use super::conn_types::{..}` in `conn.rs`
//! to point at `super::transport`.

use std::path::PathBuf;

/// A process to start so the runner can execute somewhere. The runner script is
/// written to the child's stdin when `stdin_script` is true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub stdin_script: bool,
}

/// Plans how to start a PHP process for a given request.
pub trait Transport {
    /// `req_b64` is the base64 `PADDOCK_TINKER_REQ` value; `php_args` are the
    /// arguments between the php binary and the trailing `-`.
    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> anyhow::Result<Spawn>;
}
