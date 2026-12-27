//! Platform-neutral core for the StonyPerms Pumpkin adapter.
//!
//! The crate is intentionally free of WASI and Pumpkin dependencies so its
//! models, resolver, cache, and API client can be tested with ordinary
//! `cargo test` on the host.

#![deny(missing_docs)]
#![deny(clippy::panic)]
#![deny(clippy::unwrap_used)]
#![deny(clippy::expect_used)]

pub mod api;
pub mod cache;
pub mod command_args;
pub mod config;
pub mod context;
pub mod duration;
pub mod error;
pub mod local;
pub mod model;
pub mod resolver;
pub mod sse;

pub use api::{
    HttpRequest, HttpResponse, ParentMode, SnapshotFetch, StonyPermsClient, TempModifier, Transport,
};
pub use cache::{CachedSnapshot, Lookup, SnapshotCache};
pub use config::Config;
pub use error::{Error, Result};
pub use model::{CheckResponse, Snapshot, Tri};

/// The version this build reports, derived from git at build time by `build.rs`.
///
/// `Cargo.toml` carries a neutral placeholder because Cargo cannot derive a version from a
/// tag; this constant is the number that means something, and it is what the plugin reports to
/// Pumpkin. See `docs/versioning.md`.
pub const VERSION: &str = env!("STONYPERMS_VERSION");
