//! Control socket: accept connections on the per-user unix socket, decode a
//! length-prefixed [`Envelope<Request>`], dispatch, and reply with an
//! [`Envelope<Response>`]. One request/response per connection keeps the CLI
//! side trivial. Site-management verbs mutate the shared [`Registry`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{bail, Context};
use paddock_core::ipc::{DaemonStatus, Envelope, Request, Response, MAX_FRAME};
use paddock_core::PROTOCOL_VERSION;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Mutex};

use crate::registry::Registry;
use crate::services::Services;

#[derive(Clone)]
pub struct DaemonState {
    pub started: Instant,
    pub registry: Arc<Mutex<Registry>>,
    pub services: Arc<Mutex<Services>>,
    pub http_port: u16,
}

/// The control-channel transport: a unix socket, or a named pipe on Windows.
/// Everything above it speaks length-prefixed JSON over any `AsyncRead + AsyncWrite`.
#[cfg(unix)]
mod transport {
    use std::path::Path;
    use tokio::net::{UnixListener, UnixStream};

    pub type Conn = UnixStream;

    pub struct Listener(UnixListener);

    impl Listener {
        pub fn bind(path: &Path) -> anyhow::Result<Self> {
            use anyhow::Context;
            let l =
                UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
            super::restrict_socket(path)?;
            Ok(Listener(l))
        }
        pub async fn accept(&mut self) -> std::io::Result<Conn> {
            self.0.accept().await.map(|(s, _)| s)
        }
    }

    pub async fn connect(path: &Path) -> std::io::Result<Conn> {
        UnixStream::connect(path).await
    }
}

#[cfg(windows)]
mod transport {
    use std::path::Path;
    use tokio::net::windows::named_pipe::{
        ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
    };

    pub type Conn = NamedPipeServer;

    /// A named pipe serves one client per *instance*, so the listener keeps one
    /// instance waiting and swaps in a fresh one as each client connects.
    pub struct Listener {
        name: String,
        next: NamedPipeServer,
    }

    impl Listener {
        pub fn bind(path: &Path) -> anyhow::Result<Self> {
            use anyhow::Context;
            let name = path.to_string_lossy().into_owned();
            // `first_pipe_instance` makes a second paddockd fail here instead of
            // silently joining the first one's pipe. Remote clients are
            // rejected by default; the default DACL grants write to the creator,
            // SYSTEM and administrators only.
            let next = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)
                .with_context(|| format!("creating {name} (is another paddockd running?)"))?;
            Ok(Listener { name, next })
        }
        pub async fn accept(&mut self) -> std::io::Result<Conn> {
            self.next.connect().await?;
            let fresh = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            Ok(std::mem::replace(&mut self.next, fresh))
        }
    }

    pub async fn connect(path: &Path) -> std::io::Result<NamedPipeClient> {
        ClientOptions::new().open(path)
    }
}

/// Whether a live paddockd already owns the control socket.
///
/// Startup does destructive things — `kill_orphans()` reaps php-fpm masters by
/// pattern, which cannot tell *our* orphans from another daemon's live pools.
/// A second instance must therefore find this out and bail *before* it touches
/// anything, not when it finally gets around to binding the socket.
pub async fn instance_already_running() -> bool {
    let current = match paddock_core::paths::daemon_socket(None) {
        Ok(path) => (cfg!(windows) || path.exists()) && probe_alive(&path).await,
        Err(_) => false,
    };
    if current {
        return true;
    }
    // A pre-rename `dpld` still answering on its old socket name holds the
    // same ports and php-fpm pools; starting beside it would fight it.
    #[cfg(unix)]
    for path in paddock_core::paths::legacy_daemon_sockets(None) {
        if path.exists() && probe_alive(&path).await {
            tracing::error!(
                "a pre-rename dpld is still running ({}); run `paddock setup` (or `paddock daemon install`) to replace it",
                path.display()
            );
            return true;
        }
    }
    false
}

/// Bind the socket and serve until a `Shutdown` request (or SIGINT/SIGTERM)
/// arrives. Cleans up a stale socket file left by a previous crash.
pub async fn run(state: DaemonState) -> anyhow::Result<()> {
    let socket_path = paddock_core::paths::daemon_socket(None).context("resolving socket path")?;
    #[cfg(unix)]
    prepare_socket_dir(&socket_path)?;

    // A leftover socket file from an unclean shutdown would make bind() fail
    // with EADDRINUSE even though nobody is listening — remove it first.
    // (A named pipe vanishes with its last handle, so Windows has no such file.)
    #[cfg(unix)]
    if socket_path.exists() {
        if probe_alive(&socket_path).await {
            bail!(
                "another paddockd is already listening on {}",
                socket_path.display()
            );
        }
        let _ = std::fs::remove_file(&socket_path);
    }

    let mut listener = transport::Listener::bind(&socket_path)?;
    tracing::info!(socket = %socket_path.display(), "paddockd control socket listening");

    let (shutdown_tx, mut shutdown_rx) = mpsc::channel::<()>(1);

    loop {
        tokio::select! {
            accepted = listener.accept() => {
                match accepted {
                    Ok(stream) => {
                        let state = state.clone();
                        let shutdown_tx = shutdown_tx.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle(stream, state, shutdown_tx).await {
                                tracing::warn!(error = %e, "connection error");
                            }
                        });
                    }
                    Err(e) => tracing::warn!(error = %e, "accept failed"),
                }
            }
            _ = shutdown_rx.recv() => {
                tracing::info!("shutting down");
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("received ctrl-c, shutting down");
                break;
            }
        }
    }

    #[cfg(unix)]
    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}

async fn handle<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    state: DaemonState,
    shutdown_tx: mpsc::Sender<()>,
) -> anyhow::Result<()> {
    let env: Envelope<Request> = read_frame(&mut stream).await?;

    if env.protocol != PROTOCOL_VERSION {
        let resp = Envelope::new(Response::Error {
            message: format!(
                "protocol mismatch: daemon v{PROTOCOL_VERSION}, client v{}",
                env.protocol
            ),
        });
        write_frame(&mut stream, &resp).await?;
        return Ok(());
    }

    let response = dispatch(env.payload, &state, &shutdown_tx).await;
    write_frame(&mut stream, &Envelope::new(response)).await
}

/// Turn a request into a response, mutating the registry for site verbs.
pub(crate) async fn dispatch(
    request: Request,
    state: &DaemonState,
    shutdown_tx: &mpsc::Sender<()>,
) -> Response {
    match request {
        Request::Ping => Response::Pong,
        Request::Version => Response::Version {
            version: env!("CARGO_PKG_VERSION").to_string(),
        },
        Request::Status => {
            let reg = state.registry.lock().await;
            Response::Status {
                status: DaemonStatus {
                    version: env!("CARGO_PKG_VERSION").to_string(),
                    uptime_secs: state.started.elapsed().as_secs(),
                    proxy_running: true,
                    site_count: reg.serving_count(),
                },
            }
        }
        Request::Shutdown => {
            let _ = shutdown_tx.send(()).await;
            Response::Ok
        }
        Request::ListSites => {
            let reg = state.registry.lock().await;
            let mut sites = reg.site_infos();
            let targets: Vec<crate::queue::Target> =
                reg.worker_targets().into_iter().map(Into::into).collect();
            let tld = reg.primary_tld();
            drop(reg);
            // Queue/scheduler state lives outside the registry.
            let queues = crate::queue::infos(&targets);
            let schedules = crate::schedule::infos(&targets);
            for s in &mut sites {
                s.queue = queues.iter().find(|q| q.site == s.name).cloned();
                s.schedule = schedules.iter().find(|q| q.site == s.name).cloned();
            }
            Response::Sites {
                sites,
                http_port: state.http_port,
                tld,
            }
        }
        Request::WorkersStatus => {
            let targets: Vec<crate::queue::Target> = state
                .registry
                .lock()
                .await
                .worker_targets()
                .into_iter()
                .map(Into::into)
                .collect();
            Response::Workers {
                queues: crate::queue::infos(&targets),
                schedules: crate::schedule::infos(&targets),
            }
        }
        Request::QueueCtl { site, action, args } => {
            crate::queue::ctl(state, &site, &action, &args).await
        }
        Request::SetWorktreeAuto { site, on } => {
            mutate(state, |r| r.set_worktree_auto(&site, on)).await
        }
        Request::SetPaused { site, on } => mutate(state, |r| r.set_paused(&site, on)).await,
        Request::WorkerCtl {
            site,
            action,
            name,
            source,
        } => crate::siteworkers::ctl(state, &site, &action, &name, source).await,
        Request::QueueFailed { site } => crate::queue::failed(state, &site).await,
        Request::ScheduleCtl { site, action } => crate::schedule::ctl(state, &site, &action).await,
        Request::ScheduleDetail { site } => crate::schedule::detail(state, &site).await,
        Request::Park { path } => mutate(state, |r| r.park(&path)).await,
        Request::Unpark { path } => mutate(state, |r| r.unpark(&path)).await,
        Request::ImportSites { parked, links } => {
            mutate(state, |r| r.import_sites(&parked, &links)).await
        }
        Request::RemoveSites { parked, links } => {
            mutate(state, |r| r.remove_sites(&parked, &links)).await
        }
        Request::SetResolution { mode } => mutate(state, |r| r.set_resolution(&mode)).await,
        Request::SetRuntime { site, runtime } => {
            mutate(state, |r| r.set_runtime(&site, &runtime)).await
        }
        Request::OctaneStatus => {
            let servers = state
                .registry
                .lock()
                .await
                .octane_statuses()
                .into_iter()
                .map(|s| paddock_core::ipc::AppServerInfo {
                    site: s.site,
                    runtime: s.runtime,
                    port: s.port,
                    running: s.running,
                    watch: s.watch,
                    reloads: s.reloads,
                    detail: s.detail,
                    log: s.log,
                })
                .collect();
            Response::AppServers { servers }
        }
        // Reload and restart act on the running process, not the config, so
        // they don't go through `mutate` — there is nothing to save.
        Request::ReloadOctane { site } => match state.registry.lock().await.reload_octane(&site) {
            Ok(text) => Response::Message { text },
            Err(e) => Response::Error {
                message: format!("{e:#}"),
            },
        },
        Request::RestartOctane { site } => {
            match state.registry.lock().await.restart_octane(&site) {
                Ok(text) => Response::Message { text },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            }
        }
        Request::SetOctaneWatch { site, on } => {
            mutate(state, |r| r.set_octane_watch(&site, on)).await
        }
        Request::SetTags { site, tags } => mutate(state, |r| r.set_tags(&site, &tags)).await,
        Request::RenameTag { from, to } => mutate(state, |r| r.rename_tag(&from, &to)).await,
        Request::SetOrg { kind, site, name } => {
            mutate(state, |r| r.set_org(&kind, &site, name.as_deref())).await
        }
        Request::RenameOrg { kind, from, to } => {
            mutate(state, |r| r.rename_org(&kind, &from, &to)).await
        }
        Request::DeleteOrg { kind, name } => mutate(state, |r| r.delete_org(&kind, &name)).await,
        Request::SetLinks { site, links } => mutate(state, |r| r.set_links(&site, &links)).await,
        Request::DeleteTag { tag } => mutate(state, |r| r.delete_tag(&tag)).await,
        Request::Domains { action, site, name } => {
            if action == "list" {
                let lines = state.registry.lock().await.domains_list(site.as_deref());
                return Response::Lines { lines };
            }
            mutate(state, |r| {
                r.domains_edit(&action, site.as_deref(), name.as_deref())
            })
            .await
        }
        Request::SetDev { site, script } => {
            mutate(state, |r| r.set_dev(&site, script.as_deref())).await
        }
        Request::RestartDev { site } => mutate(state, |r| r.restart_dev(&site)).await,
        Request::SetReverb { site, on } => mutate(state, |r| r.set_reverb(&site, on)).await,
        Request::RestartReverb { site } => mutate(state, |r| r.restart_reverb(&site)).await,
        Request::ReverbStatus => Response::Reverb {
            sites: state.registry.lock().await.reverb_infos(),
        },
        Request::DevStatus => {
            let servers = state
                .registry
                .lock()
                .await
                .dev_statuses()
                .into_iter()
                .map(|d| paddock_core::ipc::DevServerInfo {
                    site: d.site,
                    script: d.script,
                    agent: d.agent,
                    running: d.running,
                    pgid: d.pgid,
                    port: d.port,
                    detail: d.detail,
                    log: d.log,
                })
                .collect();
            Response::DevServers { servers }
        }
        Request::SetXdebug {
            mode,
            site,
            port,
            ide_key,
        } => {
            mutate(state, |r| {
                r.set_xdebug(mode.as_deref(), site.as_deref(), port, ide_key.as_deref())
            })
            .await
        }
        Request::Link { name, path } => mutate(state, |r| r.link(name.as_deref(), &path)).await,
        Request::Unlink { name } => mutate(state, |r| r.unlink(&name)).await,
        Request::Relink { name, path } => mutate(state, |r| r.relink(&name, &path)).await,
        Request::Secure { name, secure } => mutate(state, |r| r.set_secure(&name, secure)).await,
        Request::SetProfile { site, on } => mutate(state, |r| r.set_profile(&site, on)).await,
        Request::SetEnvProfile { site, profile } => {
            mutate(state, |r| r.set_env_profile(&site, profile)).await
        }
        Request::SetPhpIni { site, key, value } => {
            mutate(state, |r| {
                r.set_php_ini(site.as_deref(), &key, value.as_deref())
            })
            .await
        }
        Request::SetSitePhpExt {
            site,
            name,
            state: want,
        } => mutate(state, |r| r.set_site_php_ext(&site, &name, &want)).await,
        Request::SetPreload { site, script } => {
            mutate(state, |r| r.set_preload(&site, script)).await
        }
        Request::Proxy {
            action,
            name,
            target,
            secure,
            command,
            cwd,
        } => match action.as_str() {
            "set" => match target {
                Some(t) => {
                    mutate(state, |r| {
                        r.proxy_set(&name, &t, secure, command.as_deref(), cwd.as_deref())
                    })
                    .await
                }
                None => Response::Error {
                    message: "usage: paddock proxy <host> <target>".into(),
                },
            },
            "remove" => mutate(state, |r| r.proxy_remove(&name)).await,
            other => Response::Error {
                message: format!("unknown proxy action: {other}"),
            },
        },
        Request::SetAdapter { site, adapter } => {
            mutate(state, |r| r.set_adapter(&site, adapter.as_deref())).await
        }
        Request::UsePhp { version, site } => {
            mutate(state, |r| r.use_php(&version, site.as_deref())).await
        }
        Request::Reload => mutate(state, |r| r.reload()).await,
        Request::ReloadMocks => mutate(state, |r| r.reload_mocks()).await,
        Request::ReconcileBackends => {
            mutate(state, |r| {
                Ok(format!("Reconciled; serving {} site(s).", r.reconcile()))
            })
            .await
        }
        Request::ShareStatus => {
            let shares = state.registry.lock().await.share_statuses();
            Response::Shares { shares }
        }
        Request::ShareOn {
            site,
            provider,
            label,
            hostname,
            auth,
            expires_secs,
        } => {
            let mut reg = state.registry.lock().await;
            share_result(reg.share_on(
                &site,
                &provider,
                label.as_deref(),
                hostname.as_deref(),
                auth.as_ref(),
                expires_secs,
            ))
        }
        Request::ShareAuth { site, auth } => {
            let mut reg = state.registry.lock().await;
            share_result(reg.share_auth(&site, auth.as_ref()))
        }
        Request::ShareExpiry { site, secs } => mutate(state, |r| r.share_expiry(&site, secs)).await,
        Request::ShareProviders => {
            // Spawns `--version` probes, so it runs off the registry lock and
            // off the async threads.
            match tokio::task::spawn_blocking(crate::jetty::providers).await {
                Ok(providers) => Response::ShareProviders { providers },
                Err(e) => Response::Error {
                    message: format!("provider probe failed: {e}"),
                },
            }
        }
        Request::SetShare { site, label } => {
            mutate(state, |r| r.set_share(&site, label.as_deref())).await
        }
        Request::RestartShare { site } => mutate(state, |r| r.restart_share(&site)).await,
        Request::FpmStatus => {
            let pools = state.registry.lock().await.fpm_pools();
            Response::FpmPools { pools }
        }
        Request::ReloadFpm => mutate(state, |r| r.reload_fpm()).await,
        Request::RestartFpm => mutate(state, |r| r.restart_fpm()).await,
        Request::RepairBackends => mutate(state, |r| r.repair_backends()).await,
        Request::Tld { action, name } => {
            let mut reg = state.registry.lock().await;
            match action.as_str() {
                "list" => Response::Lines {
                    lines: reg.tld_list(),
                },
                "add" => match name {
                    Some(t) => svc_result(Some(reg.tld_add(&t))),
                    None => Response::Error {
                        message: "usage: paddock tld add <name>".into(),
                    },
                },
                "remove" => match name {
                    Some(t) => svc_result(Some(reg.tld_remove(&t))),
                    None => Response::Error {
                        message: "usage: paddock tld remove <name>".into(),
                    },
                },
                "primary" => match name {
                    Some(t) => svc_result(Some(reg.tld_primary(&t))),
                    None => Response::Error {
                        message: "usage: paddock tld primary <name>".into(),
                    },
                },
                other => Response::Error {
                    message: format!("unknown tld action: {other}"),
                },
            }
        }
        Request::Service {
            action,
            name,
            engine,
            version,
            port,
        } => {
            let mut svc = state.services.lock().await;
            match action.as_str() {
                "list" => Response::ServiceList {
                    services: svc.list(),
                },
                "versions" => Response::Versions {
                    versions: svc.available_versions(engine.as_deref().or(name.as_deref())),
                },
                "create" => match (name.as_deref(), engine.as_deref()) {
                    (Some(n), Some(e)) => {
                        svc_result(Some(svc.create(n, e, version.as_deref(), port)))
                    }
                    _ => Response::Error {
                        message: "usage: create <name> --engine <e> [--version v] [--port p]"
                            .into(),
                    },
                },
                "start" => svc_result(name.as_deref().map(|n| svc.start(n))),
                "stop" => svc_result(name.as_deref().map(|n| svc.stop(n))),
                "restart" => svc_result(name.as_deref().map(|n| svc.restart(n))),
                "delete" => svc_result(name.as_deref().map(|n| svc.delete(n))),
                other => Response::Error {
                    message: format!("unknown service action: {other}"),
                },
            }
        }
        Request::ServiceOp {
            action,
            name,
            arg,
            file,
            db,
        } => {
            let mut svc = state.services.lock().await;
            let need = |v: &Option<String>, what: &str| {
                v.clone()
                    .ok_or_else(|| anyhow::anyhow!("{action} needs {what}"))
            };
            let r: anyhow::Result<String> = (|| match action.as_str() {
                "autostart" => match need(&arg, "on or off")?.as_str() {
                    "on" | "true" | "yes" => svc.set_autostart(&name, true),
                    "off" | "false" | "no" => svc.set_autostart(&name, false),
                    other => anyhow::bail!("autostart takes on or off, not `{other}`"),
                },
                "port" => {
                    let p: u16 = need(&arg, "a port")?
                        .parse()
                        .map_err(|_| anyhow::anyhow!("that isn't a valid port"))?;
                    svc.set_port(&name, p)
                }
                "clone" => svc.clone_instance(&name, &need(&arg, "a new name")?),
                "import" => svc.import_external(&name, arg.as_deref()),
                "purge" => svc.purge(&name),
                "dump" => svc.dump(&name, &need(&db, "a database")?, &need(&file, "a file")?),
                "load" => svc.load(&name, &need(&db, "a database")?, &need(&file, "a file")?),
                "backup" => svc.backup(&name, arg.as_deref()),
                "restore" => svc.restore(&name, arg.as_deref()),
                "upgrade" => svc.upgrade(&name, &need(&arg, "a version")?),
                "rollback" => svc.rollback(&name),
                other => anyhow::bail!("unknown service action: {other}"),
            })();
            svc_result(Some(r))
        }
        Request::Db {
            action,
            engine,
            name,
            port,
            file,
        } => {
            let svc = state.services.lock().await;
            match svc.db(&action, &engine, name.as_deref(), port, file.as_deref()) {
                Ok(text) => {
                    if action == "list" {
                        Response::Lines {
                            lines: text.lines().map(str::to_string).collect(),
                        }
                    } else {
                        Response::Message { text }
                    }
                }
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            }
        }
        Request::DbQuery {
            engine,
            port,
            database,
            sql,
            write,
        } => {
            let svc = state.services.lock().await;
            match svc.db_query(&engine, port, &database, &sql, write) {
                Ok(text) => Response::Message { text },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            }
        }
        Request::BranchDb {
            action,
            site,
            branch,
            database,
            port,
        } => crate::branchdb::dispatch(state, &action, &site, branch, database, port).await,
        Request::ApplySpec { path, spec } => apply_spec(state, &path, spec).await,
        Request::ExportSpec { path } => {
            let reg = state.registry.lock().await;
            match reg.export_spec(&path) {
                Ok(spec) => Response::Message {
                    text: spec.to_toml(),
                },
                Err(e) => Response::Error {
                    message: format!("{e:#}"),
                },
            }
        }
        Request::Device {
            action,
            site,
            allow_insecure,
        } => crate::device::dispatch(state, &action, site, allow_insecure).await,
        Request::Requests {
            action,
            site,
            id,
            limit,
            raw,
            persist,
        } => crate::requests::dispatch(state, &action, site, id, limit, raw, persist).await,
        Request::Loadtest {
            action,
            site,
            path,
            secs,
            conc,
            url,
            confirm,
            rps,
        } => crate::loadtest::dispatch(&action, site, path, secs, conc, url, confirm, rps).await,
        Request::Outbound { action, site } => crate::outbound::dispatch(state, &action, site).await,
        Request::Unknown => Response::Error {
            message: "unknown operation (client is newer than daemon?)".into(),
        },
    }
}

/// `paddock up`: apply a project's `paddock.toml` in one registry pass, then do the
/// environment-side checks — ensure the branch database exists and report any
/// required services that aren't listening. Settings warnings degrade, they
/// don't fail; the site should come up as far as this machine allows.
async fn apply_spec(
    state: &DaemonState,
    path: &str,
    spec: paddock_core::spec::SiteSpec,
) -> Response {
    let (name, mut warnings) = {
        let mut reg = state.registry.lock().await;
        match reg.apply_spec(path, &spec) {
            Ok(r) => r,
            Err(e) => {
                return Response::Error {
                    message: format!("{e:#}"),
                }
            }
        }
    };

    // Branch database: make sure the base exists (like `paddock db attach`).
    if let Some(db) = spec.database.clone() {
        let port = spec.db_port.unwrap_or(5432);
        if crate::services::port_open(port) {
            match tokio::task::spawn_blocking(move || crate::services::pg_ensure_db(port, &db))
                .await
            {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => warnings.push(format!("branch database: {e:#}")),
                Err(e) => warnings.push(format!("branch database: {e}")),
            }
        } else {
            warnings.push(format!(
                "branch database: nothing listening on Postgres port {port}"
            ));
        }
    }

    // Required services: check, don't create — versions and data are choices.
    for engine in &spec.services {
        match crate::services::default_port_of(engine) {
            Some(port) if crate::services::port_open(port) => {}
            Some(port) => warnings.push(format!(
                "service `{engine}` isn't listening on :{port} — start it, or `paddock service create <name> --engine {engine}`"
            )),
            None => warnings.push(format!("unknown service `{engine}` in paddock.toml")),
        }
    }

    let mut text = format!("Up: {name}.test matches paddock.toml.");
    for w in &warnings {
        text.push_str(&format!("\n  ⚠ {w}"));
    }
    Response::Message { text }
}

/// Map a service action's `Option<Result<String>>` to a response (None means
/// the action needed a name that wasn't given).
fn svc_result(r: Option<anyhow::Result<String>>) -> Response {
    match r {
        Some(Ok(text)) => Response::Message { text },
        Some(Err(e)) => Response::Error {
            message: format!("{e:#}"),
        },
        None => Response::Error {
            message: "this action requires a service name".into(),
        },
    }
}

/// Run a registry mutation and map its `Result<String>` to a response.
fn share_result(r: anyhow::Result<crate::registry::ShareOnResult>) -> Response {
    match r {
        Ok(r) => Response::ShareResult {
            message: r.message,
            password: r.password.map(paddock_core::ipc::Secret),
            url: r.url,
        },
        Err(e) => Response::Error {
            message: format!("{e:#}"),
        },
    }
}

async fn mutate(
    state: &DaemonState,
    f: impl FnOnce(&mut Registry) -> anyhow::Result<String>,
) -> Response {
    let mut reg = state.registry.lock().await;
    match f(&mut reg) {
        Ok(text) => Response::Message { text },
        Err(e) => Response::Error {
            message: format!("{e:#}"),
        },
    }
}

async fn read_frame<T: serde::de::DeserializeOwned, S: AsyncRead + Unpin>(
    stream: &mut S,
) -> anyhow::Result<T> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .await
        .context("reading frame length")?;
    let len = u32::from_be_bytes(len_buf);
    if len > MAX_FRAME {
        bail!("frame too large: {len} bytes");
    }
    let mut buf = vec![0u8; len as usize];
    stream
        .read_exact(&mut buf)
        .await
        .context("reading frame body")?;
    serde_json::from_slice(&buf).context("decoding frame")
}

async fn write_frame<T: serde::Serialize, S: AsyncWrite + Unpin>(
    stream: &mut S,
    value: &T,
) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value).context("encoding frame")?;
    let len = u32::try_from(bytes.len()).context("frame too large to encode")?;
    stream.write_all(&len.to_be_bytes()).await?;
    stream.write_all(&bytes).await?;
    stream.flush().await?;
    Ok(())
}

async fn probe_alive(path: &PathBuf) -> bool {
    match transport::connect(path).await {
        Ok(mut stream) => {
            write_frame(&mut stream, &Envelope::new(Request::Ping))
                .await
                .is_ok()
                && read_frame::<Envelope<Response>, _>(&mut stream)
                    .await
                    .is_ok()
        }
        Err(_) => false,
    }
}

#[cfg(unix)]
fn prepare_socket_dir(socket_path: &PathBuf) -> anyhow::Result<()> {
    if let Some(dir) = socket_path.parent() {
        if !dir.exists() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn restrict_socket(socket_path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .context("restricting socket permissions")?;
    Ok(())
}
