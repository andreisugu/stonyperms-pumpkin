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
pub mod paste_e2e;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod storage;

pub use backend::{
    ClearScope, LocalBackend, LogFilters, PreparedEditorSession, PreparedTreeSession,
    apply_temp_affix_modifier, apply_temp_meta_modifier, apply_temp_node_modifier,
    apply_temp_parent_modifier,
};
pub use bundle::{
    EXPORT_SCHEMA_VERSION, ExportBundle, ImportSummary, decode, encode, read_export,
    resolve_export_path, write_export,
};
pub use editor::{
    DEFAULT_KNOWN_PERMISSIONS, MAX_KNOWN_PERMISSIONS, MAX_PORTABLE_CODE_BYTES,
    PortableVerboseEntry, build_portable_verbose_url, build_verbose_session_json,
    encode_portable_json, join_web_path, url_escape_simple,
};
pub use engine::{
    CheckResult, EngineConfig, LocalEngine, PrimaryGroupMode, StackConfig, evaluate_node_match,
    now_unix, select_best_node,
};
pub use model::{Affix, Group, Inheritance, LogEntry, MetaEntry, Node, Track, User};
#[cfg(feature = "sqlite")]
pub use sqlite::SqliteStorage;
pub use storage::{
    BatchChanges, DataBundle, JsonStorage, LocalStorage, MAX_LOG_ENTRIES, StandaloneStore,
    to_canonical_json,
};

/// Standalone backend over whichever store `standalone.storage_type` selected.
pub type StandaloneBackend = LocalBackend<StandaloneStore>;

/// Canonical vanilla Minecraft offline UUID for a username.
///
/// Vanilla derives `UUID.nameUUIDFromBytes(("OfflinePlayer:" + name).getBytes(UTF_8))`:
/// a raw MD5 digest of the exact-case name (no namespace prefix), with RFC 4122 version 3
/// and IETF variant bits applied. Existing stored users must be looked up case-insensitively
/// before deriving a new identifier.
pub fn offline_player_uuid(username: &str) -> uuid::Uuid {
    use md5::{Digest, Md5};
    let digest = Md5::digest(format!("OfflinePlayer:{username}").as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest);
    bytes[6] = (bytes[6] & 0x0f) | 0x30;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::offline_player_uuid;

    #[test]
    fn offline_player_uuid_does_not_trim_raw_bytes() {
        assert_ne!(offline_player_uuid("Notch"), offline_player_uuid(" Notch "));
    }
}
