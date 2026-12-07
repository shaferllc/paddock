//! The boundary between the engine and *where* the runner executes.
//!
//! The engine hands a transport the base64 request and the php argument list;
//! the transport answers with a [`Spawn`] describing the process to start. The
//! runner script itself is always piped on stdin (see `docs/tinker-protocol.md`).

use std::path::PathBuf;

use anyhow::Result;

/// Name of the env var that carries the base64 JSON request.
pub const REQ_ENV: &str = "PADDOCK_TINKER_REQ";

/// A process to start. The engine spawns it, writes the runner to stdin when
/// `stdin_script` is true, and reads NDJSON events from stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spawn {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub stdin_script: bool,
}

/// Something that can plan how to run the runner. `php_args` is the complete
/// argument list for php, e.g. `["-d","display_errors=0","-d","error_reporting=-1"]`.
/// There is deliberately **no** trailing `-`: php treats `-` as a script file
/// name and fails; with no script argument it reads the script from stdin, so
/// the process must be spawned with a piped stdin. A transport prefixes
/// `php_args` with whatever launches php (`ssh host '…'`, `docker exec …`).
pub trait Transport {
    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn>;

    /// The app directory *on the target*, when it differs from the local site
    /// directory (ssh/docker/...). The engine puts it in the request's `cwd`
    /// before encoding. Local returns `None` (the caller's directory is used).
    fn remote_cwd(&self) -> Option<String> {
        None
    }

    /// Start another program on the target with a piped stdin, for the non-PHP
    /// languages. `env` and `argv` are quoted wherever a shell is involved.
    /// User code never belongs in either, except base64 inside the request.
    fn program(&self, _env: &[(&str, String)], _argv: &[String]) -> Result<Spawn> {
        anyhow::bail!("this kind of connection runs PHP only.")
    }
}

/// Run on this machine with a given php binary and working directory.
#[derive(Debug, Clone)]
pub struct Local {
    pub php: PathBuf,
    pub cwd: PathBuf,
}

impl Transport for Local {
    fn spawn_plan(&self, req_b64: &str, php_args: &[String]) -> Result<Spawn> {
        let mut argv = vec![self.php.to_string_lossy().into_owned()];
        argv.extend(php_args.iter().cloned());
        Ok(Spawn {
            argv,
            env: vec![(REQ_ENV.to_string(), req_b64.to_string())],
            cwd: Some(self.cwd.clone()),
            stdin_script: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_plan() {
        let t = Local {
            php: "/usr/bin/php".into(),
            cwd: "/app".into(),
        };
        let args = vec!["-d".to_string(), "display_errors=0".to_string()];
        let s = t.spawn_plan("QUJD", &args).unwrap();
        assert_eq!(s.argv, vec!["/usr/bin/php", "-d", "display_errors=0"]);
        assert_eq!(s.env, vec![(REQ_ENV.to_string(), "QUJD".to_string())]);
        assert_eq!(s.cwd, Some(PathBuf::from("/app")));
        assert!(s.stdin_script);
    }
}
