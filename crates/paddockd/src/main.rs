//! `paddockd` — the per-user paddock daemon.
//!
//! Owns the control socket (lifecycle + site-management verbs) and the local
//! HTTP reverse proxy that serves `.test` sites from per-site `php -S`
//! backends. Later phases attach DNS, HTTPS, multi-PHP, and DB services to this
//! same process.

// House style: these lints fight readable code in a few places; revisit per-site.
#![allow(
    clippy::type_complexity,
    clippy::large_enum_variant,
    clippy::ptr_arg,
    clippy::single_match,
    clippy::option_map_unit_fn,
    clippy::unnecessary_sort_by,
    clippy::field_reassign_with_default,
    clippy::redundant_guards,
    clippy::map_entry
)]
mod access;
mod apiclient;
mod appserver;
mod autoworktree;
mod branchdb;
mod ca;
#[cfg(any(windows, test))]
mod cgipool;
mod cron;
mod dbbrowse;
mod dbgp;
mod debugbar;
mod debugger;
mod device;
mod devserver;
mod dns;
mod dumps;
mod dumpview;
mod envtarget;
mod errorpage;
mod events;
mod exceptions;
mod fastcgi;
#[cfg(test)]
mod fastcgi_bench;
mod flags;
mod fpm;
mod frontend;
mod interim;
mod jetty;
mod jscapture;
mod langtrace;
mod launchd;
mod lighthouse;
mod loadtest;
mod logs;
mod mail;
mod mailview;
mod manage;
mod mocks;
mod notify;
mod openapi;
mod outbound;
mod perf;
mod plugins;
mod proc;
mod procs;
mod proxy;
mod pulse;
mod queue;
mod queues;
mod redis;
mod registry;
mod remote;
mod requests;
mod schedule;
mod server;
mod services;
mod shareauth;
mod siteworkers;
mod sms;
mod snapshots;
mod storage;
mod timeline;
mod tinker;
mod tls;
mod traces;
mod webhook_samples;
mod webhooks;
#[cfg(windows)]
mod winsys;

use std::sync::Arc;
use std::time::Instant;

use anyhow::Context;
use tokio::sync::Mutex;

/// Under the root-owned LaunchDaemon, launchd must not open our log files (it
/// would do so as root in a user-writable dir). Open it ourselves, as the user,
/// refusing symlinks, and point stdout/stderr at it.
#[cfg(unix)]
fn redirect_logs() {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if paddock_core::env::var_os("PADDOCKD_SELF_LOG").is_none() {
        return;
    }
    let Ok(dir) = paddock_core::paths::logs_dir(None) else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let Ok(f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(dir.join("paddockd.err.log"))
    else {
        return;
    };
    for fd in [1, 2] {
        let _ = nix::unistd::dup2(f.as_raw_fd(), fd);
    }
}

/// Windows: `--service` is what the Scheduled Task passes. Go headless (hide the
/// console, log to a file) and make every child die with us.
#[cfg(windows)]
fn windows_startup() {
    if std::env::args().any(|a| a == "--service") {
        if let Ok(dir) = paddock_core::paths::logs_dir(None) {
            winsys::detach_for_service(&dir.join("paddockd.err.log"));
        }
    }
    winsys::kill_children_on_exit();
}

fn main() -> anyhow::Result<()> {
    // First, before anything creates ~/.paddock (the log redirect below does):
    // move a pre-rename ~/.dpl into place. Failures are reported, not fatal —
    // the daemon then runs on a fresh ~/.paddock and the old data stays put.
    let migration = paddock_core::migrate::migrate_home(None);
    #[cfg(unix)]
    redirect_logs();
    #[cfg(windows)]
    windows_startup();
    tracing_subscriber::fmt()
        .with_env_filter(
            paddock_core::env::var("PADDOCKD_LOG")
                .and_then(|v| tracing_subscriber::EnvFilter::try_new(v).ok())
                .unwrap_or_else(|| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match &migration {
        Ok(out) => {
            if let Some(m) = out.message() {
                tracing::info!("{m}");
            }
        }
        Err(e) => tracing::error!("could not migrate the old data directory: {e}"),
    }

    // The API, dashboard and anything else this daemon starts may never
    // install, approve or enable a plugin. Set before any thread exists.
    std::env::set_var(paddock_core::plugin::NO_TRUST_ENV, "1");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("building tokio runtime")?;

    rt.block_on(async {
        // Before anything destructive: if another paddockd owns the control socket,
        // this process must not run. `kill_orphans()` below reaps php-fpm masters
        // by command-line pattern and would tear down the *live* daemon's pools,
        // leaving every site 502 while launchd respawns us into the same collision.
        if server::instance_already_running().await {
            anyhow::bail!(
                "another paddockd already owns the control socket — refusing to start \
                 (stop it first, e.g. `paddock stop`)"
            );
        }

        // Past the single-instance check: this process is the daemon. Record the
        // start (and a crash, if the last run left its marker).
        events::daemon_started();
        // Keep the terminal shims (and a `paddock` launcher) pointing at the
        // CLI that ships beside this daemon. Best effort.
        if let Ok(me) = std::env::current_exe() {
            let cli = me.with_file_name(if cfg!(windows) {
                "paddock.exe"
            } else {
                "paddock"
            });
            if cli.exists() {
                if let Ok(dir) = paddock_core::shims::shims_dir(None) {
                    if let Err(e) = paddock_core::shims::sync(&dir, &cli) {
                        tracing::warn!("could not refresh terminal shims: {e}");
                    }
                }
            }
        }
        #[cfg(unix)]
        tokio::spawn(async {
            // SIGTERM (launchd stop, `kill`) is a controlled exit, not a crash.
            if let Ok(mut term) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                term.recv().await;
                // `exit` skips the normal shutdown path, so stop the supervised
                // workers here or they outlive the daemon.
                queue::shutdown();
                siteworkers::shutdown();
                schedule::shutdown();
                events::daemon_stopped("SIGTERM");
                std::process::exit(0);
            }
        });

        plugins::schedule();

        // Bind the proxy first so we know which port we actually got.
        let (listener, http_port) = proxy::bind_preferred().await?;
        tracing::info!(port = http_port, "proxy listening");
        if http_port != 80 {
            tracing::warn!(
                "serving on :{http_port}. Run `paddock setup` (sudo) once to route .test and hand \
                 :80/:443 to this daemon via launchd, then browse http://<name>.test with no port."
            );
        }

        // Start the access-log writer so the proxy can record traffic from the
        // first request.
        access::init();
        // Per-site and supervisor logs grow without bound (659 MB on a 99-site
        // machine); trim them off the startup path.
        tokio::task::spawn_blocking(trim_logs);

        // Reap php-fpm masters leaked by a previous (SIGKILLed) daemon before
        // we spawn fresh ones, so they don't accumulate across restarts.
        fpm::FpmManager::kill_orphans();
        // Same for Octane servers: a SIGKILLed daemon never stopped them, and
        // Octane won't start a second server for a project that still has one.
        appserver::AppServers::kill_orphans();
        // Same for tunnel agents: a stray one still holds its reserved label,
        // so the new daemon's agent would be refused it.
        jetty::Tunnels::kill_orphans();
        // And queue workers / Horizon, for the same reason.
        queue::kill_orphans();
        siteworkers::kill_orphans();

        // Build the site registry and start backends for the saved config.
        // Before the first reconcile: it starts the mock servers and needs the runtime.
        mocks::init();
        let mut registry = registry::Registry::load().context("loading registry")?;
        // Tunnels forward to the proxy, so they need the port it actually bound
        // — set before the first reconcile, which is what starts them.
        registry.set_http_port(http_port);
        let serving = registry.reconcile();
        tracing::info!(sites = serving, "initial reconcile complete");
        let registry = Arc::new(Mutex::new(registry));
        // A recorded mock (web viewer) wrote a file: start/refresh its server.
        {
            let registry = registry.clone();
            tokio::spawn(async move {
                loop {
                    mocks::RELOAD.notified().await;
                    let _ = registry.lock().await.reload_mocks();
                }
            });
        }

        // HTTP server.
        let proxy_task = {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(e) = proxy::serve(listener, registry, http_port).await {
                    tracing::error!(error = %e, "http server stopped");
                }
            })
        };

        // HTTPS server (best-effort: needs the local CA; logs and continues if
        // it can't bind or build TLS).
        let tls_task = {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(e) = tls::serve(registry).await {
                    tracing::warn!(error = %e, "https server not started");
                }
            })
        };

        // Outbound proxy (loopback only): what opted-in sites send to third parties.
        {
            let registry = registry.clone();
            tokio::spawn(async move {
                if let Err(e) = outbound::serve(registry, http_port).await {
                    tracing::warn!(error = %e, "outbound proxy not started");
                }
            });
        }

        // DNS responder for *.test (used once the resolver is installed).
        let dns_task = tokio::spawn(async move {
            if let Err(e) = dns::serve().await {
                tracing::warn!(error = %e, "dns responder not started");
            }
        });

        // Mail sink (SMTP → ~/.paddock/mail).
        let mail_task = tokio::spawn(async move {
            if let Err(e) = mail::serve().await {
                tracing::warn!(error = %e, "mail sink not started");
            }
        });

        // SMS catcher (HTTP -> ~/.paddock/sms).
        let sms_task = tokio::spawn(async move {
            if let Err(e) = sms::serve().await {
                tracing::warn!(error = %e, "sms catcher not started");
            }
        });

        tinker::init();

        // Webhook capture: its own port, the only one that may be tunnelled.
        webhooks::set_http_port(http_port);
        tokio::spawn(async {
            if let Err(e) = webhooks::serve().await {
                tracing::warn!(error = %e, "webhook capture not started");
            }
        });

        // OTLP/Sentry trace ingest: loopback only, skipped if its port is taken.
        tokio::spawn(async {
            if let Err(e) = traces::serve().await {
                tracing::warn!(error = %e, "trace ingest not started");
            }
        });

        // Dumps receiver (LaraDumps-style debugger).
        let dumps_buf = dumps::Dumps::new();
        dumps::set_global(&dumps_buf);
        let exceptions_task = tokio::spawn(exceptions::watch(dumps_buf.clone()));
        tokio::spawn(pulse::run());
        // An agent's box outlives its deadline only if nothing is running to stop it.
        tokio::spawn(async {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tick.tick().await;
                let _ =
                    tokio::task::spawn_blocking(|| paddock_core::boxes::agent::sweep(None)).await;
            }
        });
        tokio::spawn(procs::run());
        // Opt-in remote ingest (loopback; binds only after `paddock ingest enable`).
        {
            let dumps_buf = dumps_buf.clone();
            tokio::spawn(async move {
                if let Err(e) = remote::watch(dumps_buf).await {
                    tracing::warn!(error = %e, "remote ingest not started");
                }
            });
        }
        let dumps_task = {
            let dumps_buf = dumps_buf.clone();
            tokio::spawn(async move {
                if let Err(e) = dumps::serve(dumps_buf).await {
                    tracing::warn!(error = %e, "dumps receiver not started");
                }
            })
        };

        let mut svc = services::Services::new();
        let started = svc.reconcile();
        tracing::info!(instances = started, "service instances reconciled");
        let services = Arc::new(Mutex::new(svc));
        let state = server::DaemonState {
            started: Instant::now(),
            registry,
            services,
            http_port,
        };
        manage::init(state.clone());

        // Auto-switch branch databases when an attached site's git HEAD moves.
        let branchdb_task = {
            let state = state.clone();
            tokio::spawn(async move { branchdb::watch(state).await })
        };

        // Keep opted-in Node dev servers alive for the daemon's lifetime.
        let devserver_task = {
            let state = state.clone();
            tokio::spawn(async move { devserver::watch(state).await })
        };

        // Keep Octane servers alive, and reload their workers when the code
        // they're holding in memory changes on disk.
        let appserver_task = {
            let state = state.clone();
            tokio::spawn(async move { appserver::watch(state).await })
        };

        // Scrape php-fpm's own status page so a saturated pool can be named as
        // such, and respawn masters that die instead of waiting for a request
        // to notice.
        let fpm_task = {
            let state = state.clone();
            tokio::spawn(async move { fpm::watch(state).await })
        };

        // Keep shared sites' Jetty tunnels connected, so a public URL that is
        // meant to be permanent behaves like it.
        let jetty_task = {
            let state = state.clone();
            tokio::spawn(async move { jetty::watch(state).await })
        };

        // Optional daily snapshots (`paddock snapshot schedule daily`); off by default.
        let snapshots_task = tokio::spawn(snapshots::watch());

        // Queue workers and Horizon: restart on crash/code change, lazy-stop.
        let queue_task = {
            let state = state.clone();
            tokio::spawn(async move { queue::watch(state).await })
        };

        // Custom per-site workers and the Stripe listener.
        let siteworkers_task = {
            let state = state.clone();
            tokio::spawn(async move { siteworkers::watch(state).await })
        };

        let worktree_task = {
            let state = state.clone();
            tokio::spawn(async move { autoworktree::watch(state).await })
        };

        // Per-site `schedule:run`, on the minute.
        let schedule_task = {
            let state = state.clone();
            tokio::spawn(async move { schedule::watch(state).await })
        };

        let result = server::run(state).await;
        snapshots_task.abort();
        queue::shutdown();
        siteworkers::shutdown();
        schedule::shutdown();

        proxy_task.abort();
        tls_task.abort();
        dns_task.abort();
        mail_task.abort();
        sms_task.abort();
        dumps_task.abort();
        exceptions_task.abort();
        branchdb_task.abort();
        devserver_task.abort();
        appserver_task.abort();
        fpm_task.abort();
        jetty_task.abort();
        events::daemon_stopped("shutdown");
        queue_task.abort();
        worktree_task.abort();
        siteworkers_task.abort();
        schedule_task.abort();
        result
    })
}

/// Keep `~/.paddock/logs` bounded: a log over 20 MB is rotated to `<name>.1`
/// (replacing the previous generation), and a log untouched for 30 days is
/// removed. Best effort; the files in use are reopened per write or by the
/// supervisors on their next start, so nothing is held open across this.
fn trim_logs() {
    const MAX: u64 = 20 * 1024 * 1024;
    const STALE: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);
    let Ok(dir) = paddock_core::paths::logs_dir(None) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".1") || !(name.ends_with(".log") || name.contains(".log.")) {
            continue;
        }
        let age = meta.modified().ok().and_then(|m| m.elapsed().ok());
        if age.is_some_and(|a| a > STALE) {
            let _ = std::fs::remove_file(&path);
        } else if meta.len() > MAX {
            let _ = std::fs::rename(&path, dir.join(format!("{name}.1")));
        }
    }
}
