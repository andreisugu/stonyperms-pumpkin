//! Exercises `storage_type = "sqlite"` against Gate's relational schema.
//!
//! Two claims are checked here. The first is behavioural: a SQLite-backed backend answers
//! exactly what the JSON-backed one answers, for the same scripted writes, including the
//! revision counter and the audit trail. The second is the parity claim that motivates the
//! backend at all: the file it writes is ordinary SQLite, readable by an independent
//! connection that only knows Gate's table and column names.
#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{Value, json};
use stonyperms_core::api::ParentMode;
use stonyperms_core::local::backend::{ClearScope, LocalBackend, LogFilters};
use stonyperms_core::local::engine::{EngineConfig, now_unix};
use stonyperms_core::local::model::{Group, Track, User};
use stonyperms_core::local::sqlite::SqliteStorage;
use stonyperms_core::local::storage::{JsonStorage, LocalStorage, StandaloneStore};
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

/// Actor recorded for scripted writes.
const ACTOR: &str = "tester";

/// A stable player UUID, the same one the JSON backend tests use.
const USER: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";

/// The 16 base tables Gate's `ddlStatements` creates for SQLite.
const GATE_TABLES: [&str; 16] = [
    "group_affixes",
    "group_meta",
    "group_meta_entries",
    "group_nodes",
    "group_parents",
    "groups",
    "logs",
    "schema_meta",
    "track_groups",
    "tracks",
    "user_affixes",
    "user_meta",
    "user_meta_entries",
    "user_nodes",
    "user_parents",
    "users",
];

/// SQLite backend over `<directory>/stonyperms.db`, plus the file path.
fn sqlite_backend(directory: &Path) -> (LocalBackend<StandaloneStore>, PathBuf) {
    let file = directory.join("stonyperms.db");
    let store = SqliteStorage::open(&file).unwrap();
    let backend = LocalBackend::new(
        StandaloneStore::Sqlite(store),
        EngineConfig::default(),
        ACTOR,
    )
    .unwrap();
    (backend, file)
}

/// JSON backend over `<directory>/json`.
fn json_backend(directory: &Path) -> LocalBackend<JsonStorage> {
    let store = JsonStorage::open(directory.join("json")).unwrap();
    LocalBackend::new(store, EngineConfig::default(), ACTOR).unwrap()
}

/// Builds a context map from `key=value` pairs.
fn contexts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// Decodes a stored user record out of a raw-record response.
fn user(backend: &LocalBackend<StandaloneStore>, id: &str) -> User {
    serde_json::from_value(backend.user_record(id).unwrap().user).unwrap()
}

/// Decodes a stored group record out of a raw-record response.
fn group(backend: &LocalBackend<StandaloneStore>, name: &str) -> Group {
    serde_json::from_value(backend.group_record(name).unwrap().group).unwrap()
}

/// Decodes a stored track record out of a raw-record response.
fn track(backend: &LocalBackend<StandaloneStore>, name: &str) -> Track {
    serde_json::from_value(backend.track_record(name).unwrap().track).unwrap()
}

#[test]
fn an_empty_directory_becomes_gates_sixteen_tables() {
    let temp = tempfile::tempdir().unwrap();
    let (_backend, file) = sqlite_backend(temp.path());

    let connection = Connection::open(&file).unwrap();
    let tables: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'stonyperms_%' \
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<String>>>()
        .unwrap();
    let expected: Vec<String> = GATE_TABLES
        .iter()
        .map(|name| format!("stonyperms_{name}"))
        .collect();
    assert_eq!(
        tables, expected,
        "the database must hold exactly Gate's 16 tables behind the default prefix"
    );

    let indexes: Vec<String> = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<String>>>()
        .unwrap();
    assert_eq!(
        indexes,
        vec![
            "idx_stonyperms_group_nodes_key".to_owned(),
            "idx_stonyperms_logs_ts_id".to_owned(),
            "idx_stonyperms_user_nodes_key".to_owned(),
            "idx_stonyperms_users_username".to_owned(),
        ],
        "the four non-MySQL indexes Gate creates must exist"
    );

    let version: i64 = connection
        .query_row("SELECT version FROM stonyperms_schema_meta", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(version, 1, "schema_meta must record schema version 1");

    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        journal_mode.to_ascii_lowercase(),
        "delete",
        "the store must never leave the file in WAL mode"
    );

    // The same DDL under a different prefix is a different, complete schema.
    let prefixed = temp.path().join("prefixed.db");
    SqliteStorage::with_prefix(&prefixed, "gate_").unwrap();
    let connection = Connection::open(&prefixed).unwrap();
    let prefixed_tables: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE 'gate_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        prefixed_tables, 16,
        "a custom prefix must rename every table, not just the first"
    );
    let leftover: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
             AND name LIKE 'stonyperms_%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(leftover, 0, "the default prefix must not leak in");
}

#[test]
fn a_wal_database_is_converted_back_to_delete_mode() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("gate.db");
    {
        // Gate sets `journal_mode=WAL` on every SQLite open, so this is the state a shared
        // database file arrives in.
        let connection = Connection::open(&file).unwrap();
        let mode: String = connection
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            mode.to_ascii_lowercase(),
            "wal",
            "the fixture must start in WAL mode for this test to mean anything"
        );
        connection
            .execute_batch("CREATE TABLE probe (id INTEGER); INSERT INTO probe VALUES (1);")
            .unwrap();
    }

    let store = SqliteStorage::open(&file).unwrap();
    let connection = Connection::open(&file).unwrap();
    let mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        mode.to_ascii_lowercase(),
        "delete",
        "opening a WAL file must put it back in rollback-journal mode"
    );
    let rows: i64 = connection
        .query_row("SELECT COUNT(*) FROM probe", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1, "the existing content must survive the conversion");
    drop(store);
}

#[test]
fn user_verbs_survive_a_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let uuid = Uuid::parse_str(USER).unwrap();
    let directory = temp.path().to_path_buf();
    let file = directory.join("stonyperms.db");

    {
        let (backend, written) = sqlite_backend(&directory);
        assert_eq!(written, file);
        backend
            .ensure_user(Some(uuid), "Notch", None, false, None)
            .unwrap();
        backend.create_group("vip", 10, "&aVIP", None).unwrap();
        backend
            .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
            .unwrap();
        backend
            .set_permission(USER, "essentials.home", true, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .set_permission(
                USER,
                "essentials.home.nether",
                false,
                0,
                &contexts(&[("world", "lobby")]),
                None,
            )
            .unwrap();
        backend
            .set_meta(USER, "tag", "&aHero", Some(5), 0, &contexts(&[]), None)
            .unwrap();
        backend
            .add_prefix(USER, "&a[H] ", 20, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .add_suffix(USER, " &7<hero>", 20, 0, &contexts(&[]), None)
            .unwrap();
        backend.set_primary_group(USER, "vip", None).unwrap();
    }

    // A fresh connection on the same file sees the same records.
    let (backend, _) = sqlite_backend(&directory);

    let stored = user(&backend, USER);
    assert_eq!(stored.username, "Notch");
    assert_eq!(stored.primary_group, "vip");
    assert_eq!(stored.nodes.len(), 2, "both nodes must round trip");
    assert_eq!(stored.nodes[0].key, "essentials.home");
    assert!(stored.nodes[0].value);
    assert_eq!(stored.nodes[1].key, "essentials.home.nether");
    assert!(!stored.nodes[1].value);
    assert_eq!(
        stored.nodes[1].contexts.get("world").map(String::as_str),
        Some("lobby")
    );
    assert_eq!(
        stored
            .parents
            .iter()
            .map(|parent| parent.group.as_str())
            .collect::<Vec<_>>(),
        vec!["vip"],
        "the parent link must round trip"
    );
    assert_eq!(stored.meta.get("tag").map(String::as_str), Some("&aHero"));
    assert_eq!(
        stored.meta_entries.first().map(|entry| entry.priority),
        Some(5),
        "a priority written through set_meta must survive"
    );
    assert_eq!(stored.prefixes[0].value, "&a[H] ");
    assert_eq!(stored.suffixes[0].value, " &7<hero>");

    assert_eq!(
        backend.check(uuid, "essentials.home", &contexts(&[])).value,
        "true"
    );
    assert_eq!(
        backend
            .check(uuid, "essentials.home", &contexts(&[]))
            .source,
        "user:direct"
    );
    assert_eq!(backend.check(uuid, "kit.vip", &contexts(&[])).value, "true");
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).source,
        "group:vip"
    );
    assert_eq!(
        backend
            .check(
                uuid,
                "essentials.home.nether",
                &contexts(&[("world", "lobby")])
            )
            .value,
        "false",
        "a contextual denial must survive the relational layout"
    );

    // Removal verbs go through the child tables too.
    backend
        .unset_permission(
            USER,
            "essentials.home.nether",
            &contexts(&[("world", "lobby")]),
            None,
        )
        .unwrap();
    backend
        .unset_meta(USER, "tag", &contexts(&[]), None)
        .unwrap();
    backend.remove_prefix(USER, 20, None).unwrap();
    backend.remove_suffix(USER, 20, None).unwrap();
    backend
        .remove_parent(USER, "vip", &contexts(&[]), None)
        .unwrap();
    let stored = user(&backend, USER);
    assert_eq!(stored.nodes.len(), 1);
    assert!(stored.meta.is_empty(), "static metadata must be gone");
    assert!(
        stored.meta_entries.is_empty(),
        "metadata entries must be gone"
    );
    assert!(stored.prefixes.is_empty());
    assert!(stored.suffixes.is_empty());
    assert!(stored.parents.is_empty());
    assert_eq!(
        stored.primary_group, "default",
        "removing the primary parent resets the primary group"
    );

    // Progression and clearing reuse the same write path.
    backend
        .create_track("staff", &["default".to_owned(), "vip".to_owned()], None)
        .unwrap();
    backend.promote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "vip");
    assert!(
        backend.promote(USER, "staff", None).is_err(),
        "promoting past the top of the track is a conflict"
    );
    backend.demote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "default");

    backend
        .set_permission(USER, "temp.node", true, 0, &contexts(&[]), None)
        .unwrap();
    backend.clear_user(USER, ClearScope::All, None).unwrap();
    let stored = user(&backend, USER);
    assert!(stored.nodes.is_empty());
    assert_eq!(stored.primary_group, "default");

    // A delete removes the row and every child row.
    backend
        .set_permission(USER, "left.behind", true, 0, &contexts(&[]), None)
        .unwrap();
    backend.delete_user(USER, None).unwrap();
    assert!(
        backend.user_record(USER).is_err(),
        "the record must be gone after delete_user"
    );
    let connection = Connection::open(&file).unwrap();
    let children: i64 = connection
        .query_row("SELECT COUNT(*) FROM stonyperms_user_nodes", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(children, 0, "child rows must be deleted with the user");
}

#[test]
fn group_and_track_verbs_survive_a_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().to_path_buf();

    {
        let (backend, _) = sqlite_backend(&directory);
        backend.create_group("vip", 10, "&aVIP", None).unwrap();
        backend
            .create_group("builder", 20, "&eBuilder", None)
            .unwrap();
        backend
            .group_add_parent("builder", "vip", &contexts(&[]), None)
            .unwrap();
        backend
            .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .group_set_meta("vip", "color", "&a", Some(3), 0, &contexts(&[]), None)
            .unwrap();
        backend
            .group_add_prefix("vip", "&a[VIP] ", 10, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .group_add_suffix("vip", " &a*", 10, 0, &contexts(&[]), None)
            .unwrap();
        backend
            .patch_group("vip", Some(30), Some("&aVIP+"), None)
            .unwrap();
        backend
            .create_track("staff", &["vip".to_owned(), "builder".to_owned()], None)
            .unwrap();
    }

    let (backend, _) = sqlite_backend(&directory);
    let vip = group(&backend, "vip");
    assert_eq!(vip.weight, 30, "patch_group must persist the weight");
    assert_eq!(vip.display_name, "&aVIP+");
    assert_eq!(vip.nodes[0].key, "kit.vip");
    assert_eq!(vip.meta.get("color").map(String::as_str), Some("&a"));
    assert_eq!(vip.meta_entries[0].priority, 3);
    assert_eq!(vip.prefixes[0].value, "&a[VIP] ");
    assert_eq!(vip.suffixes[0].value, " &a*");

    let builder = group(&backend, "builder");
    assert_eq!(
        builder
            .parents
            .iter()
            .map(|parent| parent.group.as_str())
            .collect::<Vec<_>>(),
        vec!["vip"],
        "group parents live in their own table"
    );

    let staff = track(&backend, "staff");
    assert_eq!(staff.groups, vec!["vip".to_owned(), "builder".to_owned()]);

    backend
        .put_track("staff", &["builder".to_owned()], None)
        .unwrap();
    assert_eq!(track(&backend, "staff").groups, vec!["builder".to_owned()]);

    backend
        .group_remove_parent("builder", "vip", &contexts(&[]), None)
        .unwrap();
    backend
        .group_unset_permission("vip", "kit.vip", &contexts(&[]), None)
        .unwrap();
    backend
        .group_unset_meta("vip", "color", &contexts(&[]), None)
        .unwrap();
    backend.group_remove_prefix("vip", 10, None).unwrap();
    backend.group_remove_suffix("vip", 10, None).unwrap();
    let vip = group(&backend, "vip");
    assert!(vip.nodes.is_empty());
    assert!(vip.meta.is_empty());
    assert!(vip.prefixes.is_empty());
    assert!(vip.suffixes.is_empty());
    let builder = group(&backend, "builder");
    assert!(builder.parents.is_empty());

    backend.delete_track("staff", None).unwrap();
    assert!(
        backend.track_record("staff").is_err(),
        "the track must be gone"
    );
    backend.delete_group("vip", None).unwrap();
    assert!(
        backend.group_record("vip").is_err(),
        "the group must be gone"
    );

    // Seeded records survive both deletes.
    assert!(backend.group_record("default").is_ok());
    assert!(backend.track_record("ranks").is_ok());
}

#[test]
fn an_idempotent_write_does_not_bump_the_revision() {
    let temp = tempfile::tempdir().unwrap();
    let (backend, _) = sqlite_backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 10, "&aVIP", None).unwrap();

    let before = backend.revision().revision;
    backend.set_primary_group(USER, "vip", None).unwrap();
    let after_first = backend.revision().revision;
    assert!(after_first > before, "a real change must bump the revision");

    let response = backend.set_primary_group(USER, "vip", None).unwrap();
    assert_eq!(
        response.revision, after_first,
        "repeating the same primary group must not bump the revision"
    );
    assert_eq!(
        backend.revision().revision,
        after_first,
        "the counter itself must be unchanged"
    );

    let response = backend
        .patch_group("vip", Some(10), Some("&aVIP"), None)
        .unwrap();
    assert_eq!(
        response.revision, after_first,
        "an unchanged patch is a no-op"
    );

    let response = backend
        .ensure_user(Some(uuid), "Notch", Some("vip"), false, None)
        .unwrap();
    assert_eq!(
        response.revision, after_first,
        "re-writing the same user, name, and primary group is a no-op"
    );

    // The counter is runtime state, like Gate's, not something derived from the file.
    drop(backend);
    let (reopened, _) = sqlite_backend(temp.path());
    assert_eq!(reopened.revision().revision, 2);
    let stored = user(&reopened, USER);
    assert_eq!(stored.username, "Notch");
    assert_eq!(stored.primary_group, "vip");
}

#[test]
fn audit_rows_land_in_gates_logs_table() {
    let temp = tempfile::tempdir().unwrap();
    let (backend, file) = sqlite_backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 10, "&aVIP", None).unwrap();
    backend.delete_group("vip", None).unwrap();

    let connection = Connection::open(&file).unwrap();
    let rows: Vec<(i64, String, String, String, String)> = connection
        .prepare(
            "SELECT timestamp, actor, target_type, target, action FROM stonyperms_logs \
             ORDER BY id ASC",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(rows.len(), 4, "the seed entry plus three writes");
    assert_eq!(rows[0].1, "System");
    assert_eq!(rows[0].4, "Initialized StonyPerms storage");
    assert_eq!(
        (rows[1].1.as_str(), rows[1].2.as_str(), rows[1].4.as_str()),
        ("tester", "user", "Created user (primaryGroup: default)")
    );
    assert_eq!(rows[2].4, "Created group vip (weight: 10)");
    assert_eq!(rows[3].4, "Deleted group vip");
    assert_eq!(
        rows[3].3, "vip",
        "the audit target column must name the group"
    );
    assert!(rows[1].0 > 0, "every row must carry a timestamp");

    // The backend reads the same rows back, newest first.
    let logs = backend.logs(&LogFilters {
        limit: 2,
        ..LogFilters::default()
    });
    let actions: Vec<&str> = logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        vec!["Deleted group vip", "Created group vip (weight: 10)"],
        "GET /v1/logs must serve the newest entries"
    );
}

#[test]
fn an_independent_connection_reads_every_table() {
    let temp = tempfile::tempdir().unwrap();
    let (backend, file) = sqlite_backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 42, "&aVIP", None).unwrap();
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(
            USER,
            "essentials.home",
            false,
            0,
            &contexts(&[("world", "lobby")]),
            None,
        )
        .unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .set_meta(USER, "nickname", "&aNotch", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_meta(
            USER,
            "tag",
            "&aHero",
            Some(7),
            0,
            &contexts(&[("world", "lobby")]),
            None,
        )
        .unwrap();
    backend
        .add_prefix(USER, "&a[H] ", 30, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_suffix(USER, " &7<hero>", 30, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .create_track("staff", &["default".to_owned(), "vip".to_owned()], None)
        .unwrap();

    // Nothing below goes through this crate: it is Gate's schema, read by name.
    let connection = Connection::open(&file).unwrap();

    let (username, primary): (String, String) = connection
        .query_row(
            "SELECT username, primary_group FROM stonyperms_users WHERE uuid = ?",
            [uuid.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(username, "Notch");
    assert_eq!(primary, "default");

    let (group_name, display_name, weight): (String, String, i32) = connection
        .query_row(
            "SELECT name, display_name, weight FROM stonyperms_groups WHERE name = 'vip'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (group_name.as_str(), display_name.as_str(), weight),
        ("vip", "&aVIP", 42)
    );

    let (key, value, expiry, stored_contexts): (String, bool, i64, String) = connection
        .query_row(
            "SELECT perm_key, value, expiry, contexts FROM stonyperms_group_nodes \
             WHERE group_name = 'vip' AND position = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(key, "kit.vip");
    assert!(value, "a grant must be stored as boolean true");
    assert_eq!(expiry, 0, "a permanent node stores expiry 0");
    assert_eq!(
        stored_contexts, "{}",
        "an empty context set is the JSON object {{}}"
    );

    let (node_key, node_value, node_contexts, position): (String, bool, String, i64) = connection
        .query_row(
            "SELECT perm_key, value, contexts, position FROM stonyperms_user_nodes \
             WHERE user_uuid = ? ORDER BY position ASC",
            [uuid.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(node_key, "essentials.home");
    assert!(!node_value, "a denial must be stored as boolean false");
    assert_eq!(
        node_contexts, r#"{"world":"lobby"}"#,
        "contexts must be the compact JSON object Gate and the Java bridge write"
    );
    assert_eq!(position, 0);

    let (parent, parent_contexts): (String, String) = connection
        .query_row(
            "SELECT parent_group, contexts FROM stonyperms_user_parents WHERE user_uuid = ?",
            [uuid.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((parent.as_str(), parent_contexts.as_str()), ("vip", "{}"));

    let (meta_key, meta_value): (String, String) = connection
        .query_row(
            "SELECT meta_key, meta_value FROM stonyperms_user_meta WHERE user_uuid = ?",
            [uuid.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (meta_key.as_str(), meta_value.as_str()),
        ("nickname", "&aNotch"),
        "a permanent global set_meta lands in the static metadata table"
    );

    let (entry_key, entry_value, priority, entry_contexts): (String, String, i32, String) =
        connection
            .query_row(
                "SELECT meta_key, meta_value, priority, contexts FROM stonyperms_user_meta_entries \
                 WHERE user_uuid = ? AND meta_key = 'tag'",
                [uuid.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
    assert_eq!(entry_key, "tag");
    assert_eq!(entry_value, "&aHero");
    assert_eq!(priority, 7);
    assert_eq!(entry_contexts, r#"{"world":"lobby"}"#);

    let affixes: Vec<(String, i64, i32, String)> = connection
        .prepare(
            "SELECT kind, position, priority, value FROM stonyperms_user_affixes \
             WHERE user_uuid = ? ORDER BY kind ASC, position ASC",
        )
        .unwrap()
        .query_map([uuid.to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        affixes,
        vec![
            ("prefix".to_owned(), 0, 30, "&a[H] ".to_owned()),
            ("suffix".to_owned(), 0, 30, " &7<hero>".to_owned()),
        ],
        "affixes share one table, split by the kind column"
    );

    let ordered: Vec<(i64, String)> = connection
        .prepare(
            "SELECT position, group_name FROM stonyperms_track_groups \
             WHERE track_name = 'staff' ORDER BY position ASC",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        ordered,
        vec![(0, "default".to_owned()), (1, "vip".to_owned())],
        "track order must be the position column"
    );

    // Foreign keys are declared and enforced, as in Gate.
    let orphan = connection.execute(
        "INSERT INTO stonyperms_group_nodes \
         (group_name, position, perm_key, value, expiry, contexts) \
         VALUES ('nope', 0, 'x', 1, 0, '{}')",
        [],
    );
    assert!(
        orphan.is_err(),
        "the declared foreign keys must reject rows for a missing group"
    );
}

#[test]
fn bulk_updates_and_bundles_use_the_same_tables() {
    let temp = tempfile::tempdir().unwrap();
    let (backend, _) = sqlite_backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend
        .set_permission(USER, "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();

    let request = BulkUpdateRequest {
        scope: "users".to_owned(),
        action: "update".to_owned(),
        field: "permission".to_owned(),
        value: "kit.new".to_owned(),
        constraints: vec![BulkConstraint {
            field: "permission".to_owned(),
            operator: "==".to_owned(),
            pattern: "kit.old".to_owned(),
        }],
        dry_run: false,
    };
    let summary = backend.bulk_update(&request, None).unwrap();
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(user(&backend, USER).nodes[0].key, "kit.new");

    let bundle = backend.export_bundle(Some(ACTOR)).unwrap();
    backend.delete_user(USER, None).unwrap();
    assert!(backend.user_record(USER).is_err());
    backend.import_bundle(&bundle, true, Some(ACTOR)).unwrap();
    assert_eq!(user(&backend, USER).nodes[0].key, "kit.new");
    assert_eq!(backend.users_page(10, 0, None).total, 1);
}

/// Records everything a client can observe after one scripted step.
fn observe<S: LocalStorage>(
    observations: &mut Vec<Value>,
    step: &str,
    backend: &LocalBackend<S>,
    uuid: Uuid,
) {
    let check = |permission: &str, contexts: &BTreeMap<String, String>| {
        let response = backend.check(uuid, permission, contexts);
        json!([response.value, response.source, response.revision])
    };
    let logs = backend.logs(&LogFilters {
        limit: 1000,
        ..LogFilters::default()
    });
    let logs: Vec<Value> = logs["logs"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    // Timestamps are wall-clock and differ between the two runs.
                    json!([
                        entry["actor"],
                        entry["targetType"],
                        entry["target"],
                        entry["action"]
                    ])
                })
                .collect()
        })
        .unwrap_or_default();

    let mut snapshot =
        serde_json::to_value(backend.snapshot(uuid, &contexts(&[]))).unwrap_or(Value::Null);
    normalise_generated_at(&mut snapshot);
    let mut snapshot_lobby =
        serde_json::to_value(backend.snapshot(uuid, &contexts(&[("world", "lobby")])))
            .unwrap_or(Value::Null);
    normalise_generated_at(&mut snapshot_lobby);

    observations.push(json!({
        "step": step,
        "revision": backend.revision().revision,
        "health": backend.health().revision,
        "permissions": check("kit.vip", &contexts(&[])),
        "denials": check("essentials.home.nether", &contexts(&[("world", "lobby")])),
        "unknown": check("nothing.here", &contexts(&[])),
        "user": backend
            .user_record(USER)
            .map(|response| response.user)
            .unwrap_or(Value::Null),
        "group": backend
            .group_record("vip")
            .map(|response| response.group)
            .unwrap_or(Value::Null),
        "track": backend
            .track_record("staff")
            .map(|response| response.track)
            .unwrap_or(Value::Null),
        "groups": backend.groups(),
        "tracks": backend.tracks(),
        "members": backend.group_members("vip").unwrap_or(Value::Null),
        "users": backend.users_page(10, 0, None).total,
        "snapshot": snapshot,
        "snapshot_lobby": snapshot_lobby,
        "logs": logs,
    }));
}

/// Checks a snapshot's `generatedAt` names the second the call ran in, then replaces it with a
/// fixed marker so snapshots taken at different times compare equal everywhere else.
///
/// `LocalBackend::snapshot` stamps `generatedAt` with the wall clock, and the two scripted
/// sessions this test compares run one after the other, so a second boundary falling between
/// them gives the same step two different - and both correct - timestamps. Comparing those
/// strings as they are made this test fail at random, at whichever step the boundary happened
/// to land in. The field is the one thing in a snapshot that cannot agree between two calls,
/// so it is checked against the clock here rather than dropped from the comparison.
fn normalise_generated_at(snapshot: &mut Value) {
    let stamp = snapshot["generatedAt"]
        .as_str()
        .unwrap_or_else(|| panic!("snapshot carries no generatedAt: {snapshot}"))
        .to_owned();
    let parsed = OffsetDateTime::parse(&stamp, &Rfc3339)
        .unwrap_or_else(|error| panic!("generatedAt {stamp} is not RFC 3339: {error}"));
    // The snapshot read its own clock first, so the skew is 0 or 1; the second extra second
    // covers a call resumed on the far side of a boundary.
    let skew = now_unix() - parsed.unix_timestamp();
    assert!(
        (0..=2).contains(&skew),
        "generatedAt {stamp} is {skew}s from the clock the snapshot was asked at"
    );
    snapshot["generatedAt"] = json!("<taken at call time>");
}

/// Replays one scripted session against any store and returns what it observed.
///
/// Every write is permanent (`duration_seconds = 0`), so no node expiry or audit timestamp can
/// differ between two runs of the same script. The snapshot's own `generatedAt` is wall-clock
/// by definition and is normalised in [`observe`].
fn scripted_observations<S: LocalStorage>(backend: &LocalBackend<S>) -> Vec<Value> {
    let uuid = Uuid::parse_str(USER).unwrap();
    let mut observations = Vec::new();
    observe(&mut observations, "fresh", backend, uuid);

    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    observe(&mut observations, "user", backend, uuid);

    backend.create_group("vip", 10, "&aVIP", None).unwrap();
    observe(&mut observations, "group", backend, uuid);

    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .set_permission(USER, "essentials.home", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(
            USER,
            "essentials.home.nether",
            false,
            0,
            &contexts(&[("world", "lobby")]),
            None,
        )
        .unwrap();
    observe(&mut observations, "nodes", backend, uuid);

    backend
        .set_meta(USER, "tag", "&aHero", Some(5), 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&a[H] ", 20, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_suffix(USER, " &7<hero>", 20, 0, &contexts(&[]), None)
        .unwrap();
    backend.set_primary_group(USER, "vip", None).unwrap();
    observe(&mut observations, "meta", backend, uuid);

    // The same primary group and an unchanged patch are no-ops in both stores.
    backend.set_primary_group(USER, "vip", None).unwrap();
    backend
        .patch_group("vip", Some(10), Some("&aVIP"), None)
        .unwrap();
    observe(&mut observations, "idempotent", backend, uuid);

    backend
        .patch_group("vip", Some(30), Some("&aVIP+"), None)
        .unwrap();
    backend
        .create_track("staff", &["vip".to_owned(), "admin".to_owned()], None)
        .unwrap();
    observe(&mut observations, "track", backend, uuid);

    backend.promote(USER, "staff", None).unwrap();
    observe(&mut observations, "promote", backend, uuid);

    backend.demote(USER, "staff", None).unwrap();
    observe(&mut observations, "demote", backend, uuid);

    backend
        .unset_permission(USER, "essentials.home", &contexts(&[]), None)
        .unwrap();
    backend
        .unset_meta(USER, "tag", &contexts(&[]), None)
        .unwrap();
    backend.remove_prefix(USER, 20, None).unwrap();
    backend.remove_suffix(USER, 20, None).unwrap();
    observe(&mut observations, "removed", backend, uuid);

    backend.delete_group("vip", None).unwrap();
    backend.delete_track("staff", None).unwrap();
    observe(&mut observations, "deleted", backend, uuid);

    observations
}

#[test]
fn the_json_and_sqlite_backends_answer_identically() {
    let json_temp = tempfile::tempdir().unwrap();
    let sqlite_temp = tempfile::tempdir().unwrap();
    let json = json_backend(json_temp.path());
    let (sqlite, _) = sqlite_backend(sqlite_temp.path());

    let json_observations = scripted_observations(&json);
    let sqlite_observations = scripted_observations(&sqlite);

    assert_eq!(
        json_observations.len(),
        sqlite_observations.len(),
        "both backends must be observed the same number of times"
    );
    for (json_step, sqlite_step) in json_observations.iter().zip(&sqlite_observations) {
        assert_eq!(
            json_step, sqlite_step,
            "step '{}' diverged between the JSON and SQLite backends",
            json_step["step"]
        );
    }

    // The scenario reached the states it was meant to reach, so the comparison above is not
    // vacuously true.
    let last = json_observations.last().unwrap();
    assert_eq!(last["step"], "deleted");
    assert!(last["revision"].as_u64().unwrap() > 10);
    assert_eq!(last["group"], Value::Null, "vip was deleted");
    assert_eq!(last["track"], Value::Null, "staff was deleted");
    assert_eq!(last["permissions"][0], "undefined");
}

/// The ordinary case is untouched: a fresh rollback-journal database opens.
#[test]
fn a_rollback_journal_database_still_opens() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("plain.db");
    let storage = SqliteStorage::open(&path).unwrap();
    assert_eq!(storage.table_prefix(), "stonyperms_");
}

#[test]
fn rejects_newer_schema_version_on_open() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("future.db");
    let _ = SqliteStorage::open(&path).unwrap();

    let connection = Connection::open(&path).unwrap();
    connection
        .execute(
            "INSERT INTO stonyperms_schema_meta (version, applied_at) VALUES (2, 1234567890)",
            [],
        )
        .unwrap();
    drop(connection);

    let err = SqliteStorage::open(&path).unwrap_err();
    let message = err.to_string();
    assert!(
        message.contains("schema version 2"),
        "expected clear schema version error, got: {message}"
    );
}

#[test]
fn apply_batch_is_atomic_on_error_and_commits_all_changes_together() {
    use stonyperms_core::local::storage::{BatchChanges, LocalStorage};
    use stonyperms_core::local::{Group, LogEntry, Track};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("batch.db");
    let storage = SqliteStorage::open(&path).unwrap();
    storage.ensure_defaults().unwrap();

    // Failing batch (empty group name) must roll back earlier writes in the same transaction.
    let bad = BatchChanges {
        save_groups: vec![Group::new("should_rollback", 10), Group::new("", 1)],
        save_tracks: vec![Track::new("t_bad")],
        append_logs: vec![LogEntry::new(100, "test", "general", "batch", "bad")],
        ..BatchChanges::default()
    };
    assert!(storage.apply_batch(&bad).is_err());
    let loaded = storage.load_all().unwrap();
    assert!(!loaded.groups.contains_key("should_rollback"));
    assert!(!loaded.tracks.contains_key("t_bad"));

    // Valid batch commits all saves, deletes, and log rows together.
    let good = BatchChanges {
        save_groups: vec![Group::new("vip", 20)],
        save_tracks: vec![Track::new("donors")],
        append_logs: vec![LogEntry::new(101, "test", "general", "batch", "good")],
        ..BatchChanges::default()
    };
    storage.apply_batch(&good).unwrap();
    let loaded = storage.load_all().unwrap();
    assert!(loaded.groups.contains_key("vip"));
    assert!(loaded.tracks.contains_key("donors"));
    assert!(loaded.logs.iter().any(|l| l.action == "good"));
    assert!(
        loaded.groups["default"].nodes.is_empty(),
        "default group must start with no seeded permission nodes"
    );
}
