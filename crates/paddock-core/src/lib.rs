//! Shared types for the `paddock` toolchain: filesystem paths, the CLI↔daemon
//! IPC protocol, local-dev configuration, errors, and the cross-platform
//! seams (service manager, DNS resolver, trust store) whose concrete
//! implementations live in `paddockd`/`paddock-helper`.
//!
//! Nothing here needs privilege or the network — it is the vocabulary the
//! rest of the workspace speaks.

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
pub mod adapter;
pub mod api;
pub mod boxes;
pub mod branchdb;
pub mod catalog;
pub mod changelog;
pub mod config;
pub mod constraint;
pub mod containers;
pub mod custom;
pub mod dbshare;
pub mod dbtools;
pub mod dburl;
pub mod debugbar;
pub mod deploy;
pub mod device;
pub mod domains;
pub mod env;
pub mod envprofile;
pub mod error;
pub mod errorpage;
pub mod events;
pub mod flags;
pub mod health;
pub mod ingest;
pub mod ipc;
pub mod migrate;
pub mod mock;
pub mod models;
pub mod newproject;
pub mod node;
pub mod openin;
pub mod organize;
pub mod paths;
pub mod php;
pub mod phpext;
pub mod phpini;
pub mod platform;
pub mod plugin;
pub mod probe;
pub mod querydetect;
pub mod redis;
pub mod repo;
pub mod reqlog;
pub mod reverb;
pub mod runtimes;
pub mod runtimes_plans;
pub mod s3;
pub mod scrub;
pub mod seams;
pub mod secrets;
pub mod setup;
pub mod share;
pub mod shellinit;
pub mod shims;
pub mod sites;
pub mod sms;
pub mod snapshot;
pub mod spec;
pub mod spx;
pub mod sqlitefiles;
pub mod studio;
pub mod target;
pub mod template;
pub mod tinker;
pub mod tools;
pub mod update;
pub mod wire;
pub mod wordpress;
pub mod workers;
pub mod workflow;
pub mod worktree;
pub mod xdebug;

pub use error::{CoreError, Result};

/// Version of the IPC wire protocol. Bumped when [`ipc::Request`] or
/// [`ipc::Response`] change shape incompatibly; the daemon rejects a
/// mismatched client so a stale binary fails loudly instead of silently
/// misbehaving.
pub const PROTOCOL_VERSION: u32 = 1;

/// `str::floor_char_boundary`, which needs a newer Rust than our MSRV.
pub fn floor_char_boundary(s: &str, max: usize) -> usize {
    (0..=max.min(s.len()))
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0)
}
