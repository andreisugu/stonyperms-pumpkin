//! Standalone local mode: canonical storage and the Gate permission engine.
//!
//! The modules mirror the reference implementation in `stonyperms-gate`:
//!
//! - [`model`] holds the stored records with Go-compatible `camelCase` JSON tags.
//! - [`storage`] reads and writes `groups.json`, `tracks.json`, `logs.json`, and
//!   `users/<uuid>.json` atomically, behind the [`LocalStorage`] trait the backend is
//!   generic over.
//! - [`sqlite`] implements that same trait over Gate's relational schema, so
//!   `storage_type = "sqlite"` writes a database file Gate and the Java bridge also read.
//!   It is behind the `sqlite` cargo feature because it compiles SQLite's C sources.
//! - [`engine`] evaluates contexts, inheritance, affixes, and metadata exactly as
//!   `spec/SPEC.md` sections 3-7 require.
//! - [`bundle`] reads and writes the portable export file `/stonyperms export` and
//!   `/stonyperms import`
//!   share with Gate.

pub mod backend;
pub mod bundle;
mod editor;
pub mod engine;
pub mod model;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod storage;

pub use backend::{ClearScope, LocalBackend, LogFilters};
pub use bundle::{
    EXPORT_SCHEMA_VERSION, ExportBundle, ImportSummary, decode, encode, read_export,
    resolve_export_path, write_export,
};
pub use engine::{
    CheckResult, EngineConfig, LocalEngine, PrimaryGroupMode, StackConfig, evaluate_node_match,
    now_unix, select_best_node,
};
pub use model::{Affix, Group, Inheritance, LogEntry, MetaEntry, Node, Track, User};
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteStorage;
pub use storage::{
    DataBundle, JsonStorage, LocalStorage, MAX_LOG_ENTRIES, StandaloneStore, to_canonical_json,
};

/// Standalone backend over whichever store `standalone.storage_type` selected.
pub type StandaloneBackend = LocalBackend<StandaloneStore>;
