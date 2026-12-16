//! Standalone local mode: canonical JSON storage and the Gate permission engine.
//!
//! The modules mirror the reference implementation in `gate-stonyperms`:
//!
//! - [`model`] holds the stored records with Go-compatible `camelCase` JSON tags.
//! - [`storage`] reads and writes `groups.json`, `tracks.json`, `logs.json`, and
//!   `users/<uuid>.json` atomically.
//! - [`engine`] evaluates contexts, inheritance, affixes, and metadata exactly as
//!   `spec/SPEC.md` sections 3-7 require.

pub mod backend;
pub mod engine;
pub mod model;
pub mod storage;

pub use backend::{ClearScope, LocalBackend, LogFilters};
pub use engine::{
    CheckResult, EngineConfig, LocalEngine, PrimaryGroupMode, StackConfig, evaluate_node_match,
    now_unix, select_best_node,
};
pub use model::{Affix, Group, Inheritance, LogEntry, MetaEntry, Node, Track, User};
pub use storage::{DataBundle, JsonStorage, MAX_LOG_ENTRIES, to_canonical_json};
