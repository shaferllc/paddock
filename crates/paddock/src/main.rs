//! `paddock` — the command-line entry point. Parses the tree in [`cli`], then
//! either round-trips a control verb to the `paddockd` daemon or dispatches into
//! the `paddock dply …` platform commands.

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
mod checks;
mod cli;
mod commands;
mod daemon;
mod output;

use anyhow::Result;
use clap::Parser;
use paddock_core::ipc::{Request, Response};

use cli::{Cli, Command};

fn main() {
    if let Err(e) = run() {
        // Print the whole error chain, most-specific last.
        eprintln!("error: {e}");
        for cause in e.chain().skip(1) {
            eprintln!("  caused by: {cause}");
        }
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // The terminal shims call `paddock __shim <tool> ...`. Handle that before
    // clap and the migration check: it must start fast and never print help.
    let mut argv = std::env::args_os().skip(1);
    if argv.next().is_some_and(|a| a == "__shim") {
        if let Some(tool) = argv.next() {
            commands::terminal::exec_shim(&tool.to_string_lossy(), argv.collect());
        }
    }

    let args = Cli::parse();
    // Plugin hooks fire here, in the CLI (never in the daemon), after success.
    let event = commands::plugin::event_for(&args.command);
    let home = args.config_dir.clone();
    dispatch(args)?;
    if let Some(e) = event {
        commands::plugin::fire(home.as_deref(), &e);
    }
    Ok(())
}

fn dispatch(args: Cli) -> Result<()> {
    #[cfg(feature = "dply")]
    let host = args.host.as_deref();
    let home = args.config_dir.clone();

    // Before anything creates ~/.paddock: move a pre-rename ~/.dpl into place.
    // (`migrate` runs it itself so it can report.)
    if !matches!(args.command, Command::Migrate) {
        commands::migrate::ensure(home.as_deref());
    }

    match args.command {
        Command::Plugin { cmd } => commands::plugin::run(home.as_deref(), cmd, args.json),
        Command::External(argv) => commands::plugin::external(home.as_deref(), argv),
        Command::Migrate => commands::migrate::run(home.as_deref()),
        Command::Ping => daemon_ping(home.as_deref()),
        Command::Status => daemon_status(home.as_deref()),

        // Local .test site management (talks to paddockd).
        Command::Sites { no_health } => {
            commands::local::sites(home.as_deref(), args.json, no_health)
        }
        Command::Park { path } => commands::local::park(home.as_deref(), path),
        Command::Unpark { path } => commands::local::unpark(home.as_deref(), path),
        Command::Link { path, name } => commands::local::link(home.as_deref(), path, name),
        Command::Unlink { name, missing } => {
            if missing {
                commands::local::unlink_missing(home.as_deref())
            } else {
                commands::local::unlink(home.as_deref(), name)
            }
        }
        Command::Relink { name, path } => commands::local::relink(home.as_deref(), name, path),
        Command::Secure { name } => commands::local::secure(home.as_deref(), name, true),
        Command::Unsecure { name } => commands::local::secure(home.as_deref(), name, false),
        Command::New {
            name,
            stack,
            starter,
            php,
            db,
            dir,
            no_secure,
            no_open,
            dry_run,
            from,
        } => commands::new::run(commands::new::Args {
            name,
            stack,
            starter,
            php,
            db,
            dir,
            secure: !no_secure,
            open: !no_open,
            dry_run,
            from,
            json: args.json,
            config_dir: home.clone(),
        }),
        Command::Open {
            name,
            in_app,
            dir,
            list,
            set_default,
        } => {
            let home = home.as_deref();
            if list {
                commands::openin::list(home, name, args.json)
            } else if let Some(id) = set_default {
                commands::openin::set_default(home, &id)
            } else if let Some(want) = in_app {
                commands::openin::open_in(home, name, dir, &want)
            } else if dir.is_some() {
                anyhow::bail!("--dir needs --in <app>")
            } else {
                commands::local::open(home, name)
            }
        }
        Command::Proxy {
            name,
            target,
            secure,
            command,
        } => commands::local::proxy_set(home.as_deref(), name, target, secure, command),
        Command::Adapters => commands::site_types::list(home.as_deref(), args.json),
        Command::Adapter { cmd } => match cmd {
            cli::AdapterCmd::Set { site, adapter } => {
                commands::site_types::set(home.as_deref(), site, Some(adapter))
            }
            cli::AdapterCmd::Clear { site } => {
                commands::site_types::set(home.as_deref(), site, None)
            }
        },
        Command::Rust { cmd } => match cmd {
            cli::RustCmd::Install { toolchain, with } => {
                commands::site_types::rust_install(&toolchain, with.as_deref())
            }
            cli::RustCmd::Status => commands::site_types::rust_status(),
            cli::RustCmd::Kit { site, args } => commands::site_types::console(
                home.as_deref(),
                Some("ruskit"),
                site.as_deref(),
                args,
            ),
            cli::RustCmd::Rnx { site, args } => {
                commands::site_types::console(home.as_deref(), Some("renox"), site.as_deref(), args)
            }
        },
        Command::Go { cmd } => match cmd {
            cli::GoCmd::Install { no_air } => commands::site_types::go_install(no_air),
            cli::GoCmd::Status => commands::site_types::go_status(),
        },
        Command::Goravel { cmd } => match cmd {
            cli::GoravelCmd::Artisan { site, args } => commands::site_types::console(
                home.as_deref(),
                Some("goravel"),
                site.as_deref(),
                args,
            ),
        },
        Command::Laravel { cmd } => match cmd {
            cli::LaravelCmd::Install { yes } => commands::site_types::laravel_install(yes),
            cli::LaravelCmd::New {
                name,
                go,
                rust,
                extra,
            } => commands::site_types::laravel_new(&name, go, rust, &extra),
            cli::LaravelCmd::Status => commands::site_types::laravel_status(),
            cli::LaravelCmd::Console { site, args } => {
                commands::site_types::console(home.as_deref(), None, site.as_deref(), args)
            }
        },
        Command::Unproxy { name } => commands::local::proxy_remove(home.as_deref(), name),
        Command::Proxies => commands::local::proxies(home.as_deref(), args.json),
        Command::Php { cmd } => match cmd {
            None => commands::local::php_list_home(home.as_deref(), args.json),
            Some(cli::PhpCmd::Available) => commands::local::php_available(args.json),
            Some(cli::PhpCmd::Install { version }) => commands::local::php_install(&version),
            Some(cli::PhpCmd::Upgrade { version }) => commands::local::php_upgrade(&version),
            Some(cli::PhpCmd::Uninstall { version }) => commands::local::php_uninstall(&version),
            Some(cli::PhpCmd::Repair { version }) => commands::local::php_repair(&version),
            Some(cli::PhpCmd::Fix { version }) => commands::local::php_fix(&version),
            Some(cli::PhpCmd::Ini { cmd }) => {
                commands::phpini::run(home.as_deref(), cmd, args.json)
            }
            Some(cli::PhpCmd::Ext { cmd }) => {
                commands::phpext::run(home.as_deref(), cmd, args.json)
            }
            Some(cli::PhpCmd::ExtAvailable { version }) => {
                commands::local::php_ext_available(&version, args.json)
            }
            Some(cli::PhpCmd::ExtInstall { version, name }) => {
                commands::local::php_ext_install(&version, &name)
            }
            Some(cli::PhpCmd::ExtUninstall { version, name }) => {
                commands::local::php_ext_uninstall(&version, &name)
            }
        },
        Command::Workflow { cmd } => match cmd {
            None => commands::workflow::status(home.as_deref(), None, args.json, true),
            Some(cli::WorkflowCmd::Status { site, no_probe }) => {
                commands::workflow::status(home.as_deref(), site, args.json, !no_probe)
            }
            Some(cli::WorkflowCmd::Up {
                site,
                run,
                apply_env,
            }) => commands::workflow::up(home.as_deref(), site, run, apply_env, args.json),
            Some(cli::WorkflowCmd::Env { site, write }) => {
                commands::workflow::env(home.as_deref(), site, write, args.json)
            }
            Some(cli::WorkflowCmd::Open { site }) => {
                commands::workflow::open(home.as_deref(), site, args.json)
            }
            Some(cli::WorkflowCmd::ServerUrl { name, port }) => {
                commands::workflow::server_url(&name, port, args.json)
            }
        },
        Command::Valet { cmd } => match cmd {
            cli::ValetCmd::List => commands::valet::list(args.json),
            cli::ValetCmd::Import {
                links_only,
                parks_only,
                match_tld,
                manifest,
            } => {
                let parks = !links_only;
                let links = !parks_only;
                commands::valet::import(
                    home.as_deref(),
                    parks,
                    links,
                    match_tld,
                    manifest.as_deref(),
                )
            }
            cli::ValetCmd::Remove { manifest } => {
                commands::valet::remove(home.as_deref(), manifest.as_deref())
            }
        },
        Command::Import {
            tool,
            apply,
            path,
            into,
            write_env,
            approve,
            match_tld: _,
        } if matches!(tool.as_str(), "sail" | "compose") => commands::sail::run(
            home.as_deref(),
            commands::sail::Opts {
                apply,
                path: path.as_deref(),
                into: into.as_deref(),
                write_env,
                json: args.json,
                approve: approve.as_deref(),
            },
        ),
        Command::Import {
            tool,
            apply,
            path,
            match_tld,
            ..
        } => commands::import::run(
            home.as_deref(),
            &tool,
            apply,
            path.as_deref(),
            match_tld,
            args.json,
        ),
        Command::Use {
            version,
            name,
            default,
        } => commands::local::use_php(home.as_deref(), version, name, default),
        Command::Logs {
            name,
            lines,
            follow,
        } => commands::local::logs(home.as_deref(), name, lines, follow),
        Command::Tinker { web: true, .. } => commands::local::tinker_web(home.as_deref()),
        Command::Tinker { site, cmd: None, .. } => commands::local::tinker(home.as_deref(), site),
        Command::Tinker { cmd: Some(cmd), .. } => {
            commands::tinker::run(home.as_deref(), cmd, args.json)
        }
        Command::Start => commands::daemon::manage(home.as_deref(), "start".into()),
        Command::Stop => commands::daemon::manage(home.as_deref(), "stop".into()),
        Command::Reload => commands::local::restart(home.as_deref()),
        Command::Restart => commands::local::restart(home.as_deref()),
        Command::Repair => commands::local::repair_backends(home.as_deref()),
        Command::Paths => commands::local::paths(home.as_deref()),
        Command::ShellInit {
            shell,
            install,
            uninstall,
            dry_run,
        } => commands::terminal::shell_init(home.as_deref(), shell, install, uninstall, dry_run),
        Command::Which { tool } => commands::terminal::which(home.as_deref(), &tool, args.json),
        Command::Shims { command } => match command {
            None | Some(cli::ShimsCmd::List) => {
                commands::terminal::shims_list(home.as_deref(), args.json)
            }
            Some(cli::ShimsCmd::Sync) => commands::terminal::shims_sync(home.as_deref(), args.json),
        },
        Command::Mock { cmd } => commands::mock::run(home.as_deref(), cmd, args.json),
        Command::Audit { site } => commands::audit::run(home.as_deref(), site, args.json),
        Command::Minio { cmd } => commands::minio::run(home.as_deref(), cmd, args.json),
        Command::Redis { cmd } => commands::redis::run(home.as_deref(), cmd, args.json),
        Command::Doctor { site, fix: true } => {
            commands::doctor::fix(home.as_deref(), site.as_deref(), args.json)
        }
        Command::Doctor { site: None, .. } => commands::doctor::run(home.as_deref(), args.json),
        Command::Doctor {
            site: Some(site), ..
        } => commands::doctor::site(home.as_deref(), &site, args.json),
        Command::BugReport { file } => commands::support::bug_report(home.as_deref(), file),
        Command::Cleanup { apply, older_than } => {
            commands::support::cleanup(home.as_deref(), apply, older_than, args.json)
        }
        Command::Repo { cmd } => commands::repo::run(home.as_deref(), args.json, cmd),
        Command::Env { cmd } => match cmd {
            None | Some(cli::EnvCmd::List) => commands::env::list(home.as_deref(), args.json),
            Some(cli::EnvCmd::Use {
                profile,
                site,
                dry_run,
            }) => commands::env::use_profile(home.as_deref(), profile, site, dry_run, args.json),
        },
        Command::History { since, site } => {
            commands::history::run(home.as_deref(), since, site, args.json)
        }
        Command::Health { site, fix } => {
            commands::health::run(home.as_deref(), site, fix, args.json)
        }
        #[cfg(feature = "dply")]
        Command::Parity { site, remote } => commands::parity::run(
            home.as_deref(),
            args.host.as_deref(),
            site,
            remote,
            args.json,
        ),
        Command::Setup { no_ports, as_user } => {
            commands::local::setup(home.as_deref(), !no_ports, as_user.as_deref())
        }
        Command::Runtime { cmd: Some(cmd), .. } => {
            commands::runtime::run(home.as_deref(), cmd, args.json)
        }
        Command::Debug { cmd } => commands::debug::run(home.as_deref(), cmd, args.json),
        Command::Runtime {
            site: Some(site),
            runtime: Some(runtime),
            ..
        } => commands::local::set_runtime(home.as_deref(), site, runtime),
        Command::Runtime { .. } => anyhow::bail!(
            "usage: paddock runtime <site> <runtime>, or paddock runtime list|install|use|default|remove|which"
        ),
        Command::Traces { cmd } => commands::traces::run(home.as_deref(), cmd, args.json),
        Command::Webhooks { cmd } => commands::webhooks::run(home.as_deref(), cmd, args.json),
        Command::Share { command } => {
            use cli::ShareCmd;
            let home = home.as_deref();
            match command {
                None | Some(ShareCmd::Status) => commands::share::status(home, args.json),
                Some(ShareCmd::On {
                    site,
                    label_pos,
                    provider,
                    label,
                    hostname,
                    token_stdin,
                    auth,
                    password_stdin,
                    expires,
                }) => commands::share::on(
                    home,
                    args.json,
                    commands::share::OnArgs {
                        site,
                        provider,
                        label: label.or(label_pos),
                        hostname,
                        token_stdin,
                        auth,
                        password_stdin,
                        expires,
                    },
                ),
                Some(ShareCmd::Off { site }) => commands::share::off(home, &site),
                Some(ShareCmd::Restart { site }) => commands::share::restart(home, &site),
                Some(ShareCmd::Providers) => commands::share::providers(home, args.json),
                Some(ShareCmd::Token { command }) => commands::share::token(command),
                Some(ShareCmd::Auth {
                    site,
                    user,
                    password_stdin,
                    off,
                }) => commands::share::auth(home, args.json, &site, user, password_stdin, off),
                Some(ShareCmd::Expires { site, duration }) => {
                    commands::share::expires(home, &site, &duration)
                }
                Some(ShareCmd::Qr { site }) => commands::share::qr(home, &site),
                Some(ShareCmd::Quick { site }) => commands::local::share(home, site),
                Some(ShareCmd::Logs {
                    site,
                    lines,
                    follow,
                }) => commands::share::logs(home, &site, lines, follow),
            }
        }
        Command::Mcp {
            command,
            allow_tinker,
            allow_actions,
            allow_manage,
            allow_boxes,
            tinker_conn,
        } => {
            use cli::McpCmd;
            let home = home.as_deref();
            match command {
                None => commands::mcp::serve(
                    home,
                    commands::mcp::McpOpts {
                        allow_tinker,
                        allow_actions,
                        allow_manage,
                        allow_boxes,
                        home: None,
                        tinker_conns: if allow_tinker { tinker_conn } else { vec![] },
                        plugins: paddock_core::paths::paddock_dir(home).ok(),
                    },
                ),
                Some(McpCmd::Install {
                    client,
                    command,
                    with_tinker,
                    with_actions,
                    with_manage,
                    with_boxes,
                }) => commands::mcp::install(
                    home,
                    client,
                    command,
                    with_tinker,
                    with_actions,
                    with_manage,
                    with_boxes,
                ),
                Some(McpCmd::Uninstall { client }) => commands::mcp::uninstall(home, client),
                Some(McpCmd::Status { client }) => commands::mcp::status(home, client, args.json),
            }
        }
        Command::Api { command } => {
            let token = match command {
                cli::ApiCmd::Token => paddock_core::api::ensure_token(home.as_deref())?,
                cli::ApiCmd::Rotate => {
                    let t = paddock_core::api::rotate_token(home.as_deref())?;
                    eprintln!("Rotated. The old token no longer works.");
                    t
                }
            };
            println!("{token}");
            eprintln!("Dashboard: http://127.0.0.1:9912/dashboard");
            Ok(())
        }
        Command::Snapshot { command } => {
            commands::backup::snapshot(home.as_deref(), command, args.json)
        }
        Command::Template { command } => {
            commands::backup::template(home.as_deref(), command, args.json)
        }
        Command::Export {
            out,
            include_commands,
        } => commands::backup::export(home.as_deref(), out, include_commands, args.json),
        Command::ImportSetup { file, apply, .. } => {
            commands::backup::import_setup(home.as_deref(), &file, apply, args.json)
        }
        Command::Podman { command } => commands::podman::run(command, args.json),
        Command::Box {
            restricted,
            as_agent,
            command,
        } => match as_agent {
            Some(id) => commands::boxes::run_agent(home.as_deref(), &id, command),
            None => commands::boxes::run(home.as_deref(), command, args.json, restricted),
        },
        Command::Worktree { command } => {
            use cli::WorktreeCmd;
            let home = home.as_deref();
            match command {
                WorktreeCmd::Add {
                    branch,
                    site,
                    base,
                    path,
                    db,
                    open,
                } => commands::worktree::add(home, branch, site, base, path, db, open),
                WorktreeCmd::Auto { state, site } => {
                    commands::worktree::auto(home, site, state == "on")
                }
                WorktreeCmd::List { site } => commands::worktree::list(home, site, args.json),
                WorktreeCmd::Open { branch, site } => commands::worktree::open(home, branch, site),
                WorktreeCmd::Remove {
                    branch,
                    site,
                    force,
                    drop_db,
                } => commands::worktree::remove(home, branch, site, force, drop_db),
            }
        }
        Command::Fpm { command } => match command {
            None | Some(cli::FpmCmd::Status) => commands::fpm::status(home.as_deref(), args.json),
            Some(cli::FpmCmd::Reload) => commands::fpm::reload(home.as_deref()),
            Some(cli::FpmCmd::Restart) => commands::fpm::restart(home.as_deref()),
            Some(cli::FpmCmd::Slow { lines, follow }) => {
                commands::fpm::slow(home.as_deref(), lines, follow)
            }
        },
        Command::Octane { command } => match command {
            None | Some(cli::OctaneCmd::Status) => {
                commands::octane::status(home.as_deref(), args.json)
            }
            Some(cli::OctaneCmd::Install { site, server }) => {
                commands::octane::install(home.as_deref(), &site, &server)
            }
            Some(cli::OctaneCmd::Reload { site }) => {
                commands::octane::reload(home.as_deref(), site)
            }
            Some(cli::OctaneCmd::Restart { site }) => {
                commands::octane::restart(home.as_deref(), site)
            }
            Some(cli::OctaneCmd::Watch { site, state }) => {
                commands::octane::watch(home.as_deref(), site, state)
            }
            Some(cli::OctaneCmd::Logs {
                site,
                lines,
                follow,
            }) => commands::octane::logs(home.as_deref(), site, lines, follow),
        },
        Command::Queue { command } => commands::queue::run(home.as_deref(), args.json, command),
        Command::Pause { name } => commands::worker::pause(home.as_deref(), name, true),
        Command::Unpause { name } => commands::worker::pause(home.as_deref(), name, false),
        Command::BrowserLogs { command } => {
            commands::debugbar::browser_logs(home.as_deref(), command, args.json)
        }
        Command::Worker { command } => commands::worker::run(home.as_deref(), args.json, command),
        Command::Schedule { command } => {
            commands::schedule::run(home.as_deref(), args.json, command)
        }
        Command::Profile { command } => match command {
            None | Some(cli::ProfileCmd::Status) => {
                commands::profile::status(home.as_deref(), args.json)
            }
            Some(cli::ProfileCmd::On { site }) => {
                commands::profile::set(home.as_deref(), site, true)
            }
            Some(cli::ProfileCmd::Off { site }) => {
                commands::profile::set(home.as_deref(), site, false)
            }
            Some(cli::ProfileCmd::Open { site }) => commands::profile::open(home.as_deref(), site),
        },
        Command::Preload { command } => match command {
            None | Some(cli::PreloadCmd::Status) => {
                commands::preload::status(home.as_deref(), args.json)
            }
            Some(cli::PreloadCmd::Generate { site }) => {
                commands::preload::generate(home.as_deref(), site)
            }
            Some(cli::PreloadCmd::On { site, script }) => {
                commands::preload::set(home.as_deref(), site, Some(script))
            }
            Some(cli::PreloadCmd::Off { site }) => {
                commands::preload::set(home.as_deref(), site, None)
            }
        },
        Command::Domains { command } => {
            commands::domains::run(home.as_deref(), command, args.json)
        }
        Command::Tags { command } => match command {
            None | Some(cli::TagsCmd::List) => commands::tags::list(home.as_deref(), args.json),
            Some(cli::TagsCmd::Show { site }) => commands::tags::show(home.as_deref(), site),
            Some(cli::TagsCmd::Add { site, tags }) => {
                commands::tags::add(home.as_deref(), site, tags)
            }
            Some(cli::TagsCmd::Rm { site, tags }) => {
                commands::tags::remove(home.as_deref(), site, tags)
            }
            Some(cli::TagsCmd::Set { site, tags }) => {
                commands::tags::set(home.as_deref(), site, tags)
            }
            Some(cli::TagsCmd::Rename { from, to }) => {
                commands::tags::rename(home.as_deref(), from, to)
            }
            Some(cli::TagsCmd::Delete { tag }) => commands::tags::delete(home.as_deref(), tag),
        },
        Command::Project { command } => {
            commands::org::run(home.as_deref(), "project", command, args.json)
        }
        Command::Group { command } => {
            commands::org::run(home.as_deref(), "group", command, args.json)
        }
        Command::Links { command } => commands::links::run(home.as_deref(), command, args.json),
        Command::Device { command, site } => {
            use cli::DeviceCmd;
            let home = home.as_deref();
            match command {
                None => commands::device::status(home, site, args.json),
                Some(DeviceCmd::Status { site }) => commands::device::status(home, site, args.json),
                Some(DeviceCmd::On {
                    site,
                    allow_insecure,
                }) => commands::device::on(home, site, allow_insecure, args.json),
                Some(DeviceCmd::Off) => commands::device::off(home, args.json),
                Some(DeviceCmd::Url { site }) => commands::device::url(home, site, args.json),
            }
        }
        Command::Queries { command: cli::QueriesCmd::Findings { site } } => {
            commands::queries::findings(home.as_deref(), site, args.json)
        }
        Command::Outbound { cmd } => commands::outbound::run(home.as_deref(), cmd, args.json),
        Command::Ingest { command } => commands::ingest::run(home.as_deref(), command, args.json),
        Command::Loadtest { site, path, url, i_own_this, rps, duration, concurrency } => {
            commands::loadtest::run(home.as_deref(), site, path, url, i_own_this, rps, duration, concurrency, args.json)
        }
        Command::Lighthouse { site, path, env, url, i_own_this, full } => {
            commands::lighthouse::run(home.as_deref(), site, path, env, url, i_own_this, full, args.json)
        }
        Command::Debugbar { command } => commands::debugbar::run(home.as_deref(), command, args.json),
        Command::Errorpage { command } => commands::errorpage::run(home.as_deref(), command, args.json),
        Command::Flags { command } => commands::flags::run(home.as_deref(), command, args.json),
        Command::Requests { command } => {
            commands::requests::run(home.as_deref(), command, args.json)
        }
        Command::Dev { command } => match command {
            None | Some(cli::DevCmd::Status) => commands::dev::status(home.as_deref(), args.json),
            Some(cli::DevCmd::On { site, script }) => {
                commands::dev::on(home.as_deref(), site, script)
            }
            Some(cli::DevCmd::Off { site }) => commands::dev::off(home.as_deref(), site),
            Some(cli::DevCmd::Restart { site }) => commands::dev::restart(home.as_deref(), site),
            Some(cli::DevCmd::Logs {
                site,
                lines,
                follow,
            }) => commands::dev::logs(home.as_deref(), site, lines, follow),
        },
        Command::Reverb { command } => match command {
            None => commands::reverb::status(home.as_deref(), None, args.json),
            Some(cli::ReverbCmd::Status { site }) => {
                commands::reverb::status(home.as_deref(), site, args.json)
            }
            Some(cli::ReverbCmd::On { site }) => {
                commands::reverb::on(home.as_deref(), site, args.json)
            }
            Some(cli::ReverbCmd::Off { site }) => {
                commands::reverb::off(home.as_deref(), site, args.json)
            }
            Some(cli::ReverbCmd::Restart { site }) => {
                commands::reverb::restart(home.as_deref(), site, args.json)
            }
            Some(cli::ReverbCmd::Logs {
                site,
                lines,
                follow,
            }) => commands::reverb::logs(home.as_deref(), site, lines, follow),
        },
        Command::Node { command } => match command {
            None | Some(cli::NodeCmd::Status) => commands::node::status(home.as_deref(), args.json),
            Some(cli::NodeCmd::Use { version, site }) => {
                commands::node::use_version(home.as_deref(), version, site)
            }
            Some(cli::NodeCmd::Install { version }) => commands::node::install(&version),
            Some(cli::NodeCmd::Detect { site }) => commands::node::detect(home.as_deref(), site),
            Some(cli::NodeCmd::Deps { fan, frozen }) => commands::node::fan_out(
                home.as_deref(),
                fan.into(),
                commands::node::Job::Install { frozen },
            ),
            Some(cli::NodeCmd::Run {
                fan,
                script,
                args: extra,
            }) => commands::node::fan_out(
                home.as_deref(),
                fan.into(),
                commands::node::Job::Script {
                    name: script,
                    extra,
                },
            ),
            Some(cli::NodeCmd::Exec { fan, args: words }) => commands::node::fan_out(
                home.as_deref(),
                fan.into(),
                commands::node::Job::Verbatim(words),
            ),
            // `npm` is `exec` with the agent nailed down, so the fan-out never
            // detects its way to pnpm on a site the user asked npm for.
            Some(cli::NodeCmd::Npm {
                mut fan,
                args: words,
            }) => {
                fan.agent = Some("npm".to_string());
                commands::node::fan_out(
                    home.as_deref(),
                    fan.into(),
                    commands::node::Job::Verbatim(words),
                )
            }
            Some(cli::NodeCmd::Scripts { site }) => {
                commands::node::scripts(home.as_deref(), site, args.json)
            }
        },
        Command::Xdebug { command } => match command {
            None | Some(cli::XdebugCmd::Status) => {
                commands::xdebug::status(home.as_deref(), args.json)
            }
            Some(cli::XdebugCmd::On { site }) => {
                commands::xdebug::set_mode(home.as_deref(), "debug", site)
            }
            Some(cli::XdebugCmd::Off { site }) => {
                commands::xdebug::set_mode(home.as_deref(), "off", site)
            }
            Some(cli::XdebugCmd::Mode { mode, site }) => {
                commands::xdebug::set_mode(home.as_deref(), &mode, site)
            }
            Some(cli::XdebugCmd::Port { port }) => {
                commands::xdebug::set_port(home.as_deref(), port)
            }
            Some(cli::XdebugCmd::Ide { key }) => commands::xdebug::set_ide(home.as_deref(), key),
        },
        Command::Resolution { mode } => commands::local::resolution(home.as_deref(), mode),
        Command::Takeover => commands::local::takeover(home.as_deref()),
        Command::Untakeover => commands::local::untakeover(home.as_deref()),
        Command::Unsetup => commands::local::unsetup(home.as_deref()),
        Command::Trust => commands::local::trust(home.as_deref(), true),
        Command::Untrust => commands::local::trust(home.as_deref(), false),
        Command::Wp { args } => commands::wp::run(home.as_deref(), args),
        Command::Wire {
            site,
            target,
            dry_run: _,
            apply,
            remove,
        } => commands::wire::run(home.as_deref(), &site, &target, apply, remove, args.json),
        Command::Studio { site, tool, run } => {
            commands::studio::run(home.as_deref(), site.as_deref(), tool.as_deref(), run, args.json)
        }
        Command::Completions { shell } => {
            use clap::CommandFactory;
            let mut cmd = cli::Cli::command();
            clap_complete::generate(shell, &mut cmd, "paddock", &mut std::io::stdout());
            Ok(())
        }
        Command::Changelog { since } => commands::update::changelog(since.as_deref(), args.json),
        Command::Update { cmd } => match cmd {
            None | Some(cli::UpdateCmd::Check) => {
                commands::update::check(home.as_deref(), args.json)
            }
            Some(cli::UpdateCmd::Channel { channel: None }) => {
                commands::update::channel_show(home.as_deref(), args.json)
            }
            Some(cli::UpdateCmd::Channel { channel: Some(c) }) => {
                commands::update::channel_set(home.as_deref(), &c, args.json)
            }
        },
        Command::Services {
            cmd: Some(cli::ServicesCmd::Custom),
        } => commands::local::services_custom(home.as_deref(), args.json),
        Command::Services { cmd: None } => commands::local::services(home.as_deref(), args.json),
        Command::Services {
            cmd: Some(cli::ServicesCmd::CreateDb { service, name }),
        } => commands::local::services_create_db(home.as_deref(), &service, &name),
        Command::Service {
            action,
            name,
            arg,
            db,
            file,
            with_app,
            yes,
            ..
        } if commands::dbman::handles(&action) => commands::dbman::run(
            home.as_deref(),
            commands::dbman::Args {
                action,
                name,
                arg,
                db,
                file,
                with: with_app,
                json: args.json,
                yes,
            },
        ),
        Command::Service {
            action,
            name,
            engine,
            version,
            port,
            ..
        } => commands::local::service(
            home.as_deref(),
            action,
            name,
            engine,
            version,
            port,
            args.json,
        ),
        Command::Up { path, save } => commands::local::up(home.as_deref(), path, save),
        Command::Db {
            action,
            name,
            branch,
            file,
            token,
            workers,
            data,
            with_site,
            site,
            no_data,
            redact,
            yes,
            trust,
            ..
        } if commands::dbshare::handles(&action) => commands::dbshare::run(
            home.as_deref(),
            commands::dbshare::Args {
                action,
                name,
                verb: branch,
                token,
                workers,
                data,
                with: with_site,
                site,
                no_data,
                redact,
                file,
                yes,
                trust,
            },
        ),
        Command::Db {
            action,
            name: Some(service),
            branch: Some(db),
            rest,
            limit,
            write,
            ..
        } if action == "browse" => {
            use commands::dbbrowse::Verb;
            let usage = "usage: paddock db browse <service> <database> tables | describe <table> | rows <table> [--limit N] | query \"<sql>\" [--write]";
            let arg = |i: usize| rest.get(i).cloned().ok_or_else(|| anyhow::anyhow!(usage));
            let verb = match rest.first().map(String::as_str) {
                Some("tables") => Verb::Tables,
                Some("describe") => Verb::Describe(arg(1)?),
                Some("rows") => Verb::Rows(arg(1)?, limit),
                Some("query") => Verb::Query(arg(1)?, write),
                _ => anyhow::bail!(usage),
            };
            commands::dbbrowse::browse(home.as_deref(), &service, &db, verb, args.json)
        }
        Command::Db {
            action,
            name,
            branch,
            engine,
            port,
            file,
            database,
            ..
        } => commands::local::db(
            home.as_deref(),
            action,
            engine,
            name,
            branch,
            port,
            file,
            database,
        ),
        Command::Mail { command } => {
            use cli::MailCmd;
            let home = home.as_deref();
            match command.unwrap_or(MailCmd::List {
                mailbox: None,
                search: None,
            }) {
                MailCmd::List { mailbox, search } => {
                    commands::mail::list(home, mailbox, search, args.json)
                }
                MailCmd::Mailboxes => commands::mail::mailboxes(home, args.json),
                MailCmd::Show { id, part } => {
                    commands::mail::show(home, &id, part.parse()?, args.json)
                }
                MailCmd::Attachments { id } => commands::mail::attachments(home, &id, args.json),
                MailCmd::Save { id, index, out } => commands::mail::save(home, &id, index, out),
                MailCmd::Links { id } => commands::mail::links(home, &id, args.json),
                MailCmd::CheckLinks { id, allow_private } => {
                    commands::mail_links::run(home, &id, args.json, allow_private)
                }
                MailCmd::Spam { id } => commands::mail_spam::run(home, &id, args.json),
                MailCmd::Forward {
                    id,
                    to,
                    smtp_profile,
                } => {
                    commands::mail_smtp::forward(home, &id, &to, smtp_profile.as_deref(), args.json)
                }
                MailCmd::Smtp(cmd) => {
                    use cli::SmtpCmd;
                    match cmd {
                        SmtpCmd::Add {
                            name,
                            host,
                            port,
                            username,
                            tls,
                            from,
                            password_stdin,
                        } => commands::mail_smtp::smtp_add(
                            home,
                            commands::mail_smtp::AddArgs {
                                name,
                                host,
                                port,
                                username,
                                tls: tls.parse()?,
                                from,
                                password_stdin,
                            },
                            args.json,
                        ),
                        SmtpCmd::List => commands::mail_smtp::smtp_list(home, args.json),
                        SmtpCmd::Remove { name } => commands::mail_smtp::smtp_remove(home, &name),
                        SmtpCmd::Test { name } => {
                            commands::mail_smtp::smtp_test(home, &name, args.json)
                        }
                    }
                }
                MailCmd::Send {
                    to,
                    from,
                    subject,
                    mailbox,
                    html,
                    body,
                } => commands::mail::send(to, from, subject, mailbox, html, body),
                MailCmd::Clear { mailbox } => commands::mail::clear(home, mailbox),
                MailCmd::Latest { mailbox, search } => {
                    commands::mail::latest(home, mailbox, search, args.json)
                }
                MailCmd::Wait {
                    mailbox,
                    search,
                    timeout,
                    new,
                } => commands::mail::wait(home, mailbox, search, timeout, new, args.json),
                MailCmd::Delete { id } => commands::mail::delete(home, &id),
                MailCmd::Config { site } => commands::mail::config(site, args.json),
            }
        }
        Command::Sms { command } => commands::sms::run(home.as_deref(), command, args.json),
        Command::Daemon { action } => commands::daemon::manage(home.as_deref(), action),
        Command::Tld { action, name } => {
            commands::local::tld(home.as_deref(), action, name, args.json)
        }
        Command::Version => {
            println!("paddock {}", env!("CARGO_PKG_VERSION"));
            // Best-effort: also report the daemon's version if it's up.
            if let Ok(Response::Version { version }) =
                daemon::call(Request::Version, home.as_deref())
            {
                println!("paddockd {version}");
            } else {
                println!("paddockd (not running)");
            }
            Ok(())
        }

        // Top-level auth aliases delegate into the dply auth handlers.
        #[cfg(feature = "dply")]
        Command::Login(a) => commands::dply::auth::login(host, home, a.no_browser),
        #[cfg(feature = "dply")]
        Command::Logout => commands::dply::auth::logout(host, home),
        #[cfg(feature = "dply")]
        Command::Whoami => commands::dply::auth::whoami(host, home, args.json),

        #[cfg(feature = "dply")]
        Command::Dply(cmd) => commands::dply::run(cmd, host, home, args.json),
        Command::Keel(cmd) => commands::keel::run(cmd, home, args.json),
        #[cfg(feature = "dply")]
        Command::Deploy(cmd) => commands::deploy::run(cmd, host, home.as_deref(), args.json),
    }
}

fn daemon_ping(home: Option<&str>) -> Result<()> {
    match daemon::call(Request::Ping, home)? {
        Response::Pong => {
            println!("pong");
            Ok(())
        }
        other => unexpected(other),
    }
}

fn daemon_status(home: Option<&str>) -> Result<()> {
    match daemon::call(Request::Status, home)? {
        Response::Status { status } => {
            println!("paddockd {}", status.version);
            println!("uptime      {}s", status.uptime_secs);
            println!(
                "proxy       {}",
                if status.proxy_running {
                    "running"
                } else {
                    "stopped"
                }
            );
            println!("sites       {}", status.site_count);
            Ok(())
        }
        other => unexpected(other),
    }
}

fn unexpected(resp: Response) -> Result<()> {
    match resp {
        Response::Error { message } => anyhow::bail!("daemon error: {message}"),
        other => anyhow::bail!("unexpected daemon response: {other:?}"),
    }
}
