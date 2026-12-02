//! Windows: a stub. Every operation fails with a clear "not yet implemented"
//! so `dpl setup` / `dpl doctor` degrade with a message rather than a panic or
//! a silent no-op. A later change fills these in (a Windows service or Task
//! Scheduler job, the NRPT for `.test`, `certutil -addstore Root`).

use std::path::{Path, PathBuf};

use super::{PlatformError, PlatformOps, PlatformResult};

pub struct Windows;

fn nope<T>(op: &'static str) -> PlatformResult<T> {
    Err(PlatformError::NotImplemented { os: "windows", op })
}

impl PlatformOps for Windows {
    fn os(&self) -> &'static str {
        "windows"
    }
    fn service_manager(&self) -> &'static str {
        "the Windows service manager"
    }
    fn trust_store(&self) -> &'static str {
        "the Windows certificate store"
    }

    fn service_install(&self, _dpld: &Path) -> PlatformResult<String> {
        nope("installing the dpld service")
    }
    fn service_uninstall(&self) -> PlatformResult<String> {
        nope("removing the dpld service")
    }
    fn service_start(&self) -> PlatformResult<String> {
        nope("starting the dpld service")
    }
    fn service_stop(&self) -> PlatformResult<String> {
        nope("stopping the dpld service")
    }
    fn service_status(&self) -> PlatformResult<String> {
        nope("checking the dpld service")
    }

    fn low_ports_supported(&self) -> bool {
        false
    }
    fn low_ports_installed(&self) -> bool {
        false
    }
    fn low_ports_install(&self, _user: &str, _home: &str, _dpld: &str) -> PlatformResult<String> {
        nope("binding :80/:443")
    }
    fn low_ports_remove(&self) -> PlatformResult<String> {
        nope("releasing :80/:443")
    }

    fn resolver_install(&self, _tld: &str, _port: u16) -> PlatformResult<String> {
        nope("configuring the .test resolver")
    }
    fn resolver_remove(&self, _tld: &str) -> PlatformResult<String> {
        nope("removing the .test resolver")
    }
    fn resolver_location(&self, _tld: &str) -> Option<PathBuf> {
        None
    }

    fn ca_trust_install(&self, _pem: &Path) -> PlatformResult<String> {
        nope("trusting the local CA")
    }
    fn ca_trust_remove(&self, _pem: &Path) -> PlatformResult<String> {
        nope("untrusting the local CA")
    }
    fn ca_trusted(&self, _pem: &Path) -> Option<bool> {
        None
    }
}
