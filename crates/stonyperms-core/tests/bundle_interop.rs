//! Proves `/stonyperms export` and `/stonyperms import` speak Gate's own bundle format.
//!
//! Two directions are checked without needing Go at runtime:
//!
//! - a file written in Gate's `manager.ExportBundle` shape (the fixture) imports into the
//!   local store, with every optional field landing where Gate puts it;
//! - a bundle this crate writes is asserted on the raw `serde_json` value, key by key,
//!   against the json tags in `stonyperms-gate/model/*.go`. A round trip through our own
//!   structs would pass even with the wrong field names, so the assertions below read the
//!   document as JSON rather than through [`ExportBundle`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use stonyperms_core::local::backend::LocalBackend;
use stonyperms_core::local::bundle::{
    EXPORT_SCHEMA_VERSION, ExportBundle, decode, encode, read_export, resolve_export_path,
    write_export,
};
use stonyperms_core::local::engine::EngineConfig;
use stonyperms_core::local::model::User;
use stonyperms_core::local::storage::JsonStorage;
use uuid::Uuid;

/// Actor recorded for scripted writes.
const ACTOR: &str = "tester";

/// Player UUID used by the export-shape test.
const USER: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";

/// Gate's top-level bundle keys: `schemaVersion`, `exportedAt`, `exportedBy` (`omitempty`),
/// `groups`, `tracks`, `users`.
const BUNDLE_KEYS: [&str; 6] = [
    "schemaVersion",
    "exportedAt",
    "exportedBy",
    "groups",
    "tracks",
    "users",
];

/// `model.Group` json tags from `stonyperms-gate/model/group.go`.
const GROUP_KEYS: [&str; 9] = [
    "name",
    "displayName",
    "weight",
    "parents",
    "nodes",
    "meta",
    "metaEntries",
    "prefixes",
    "suffixes",
];

/// `model.Node` json tags from `stonyperms-gate/model/node.go`.
const NODE_KEYS: [&str; 4] = ["key", "value", "expiry", "contexts"];

/// `model.Inheritance` json tags from `stonyperms-gate/model/inheritance.go`.
const INHERITANCE_KEYS: [&str; 3] = ["group", "expiry", "contexts"];

/// `model.MetaEntry` json tags from `stonyperms-gate/model/affix_meta.go`.
const META_ENTRY_KEYS: [&str; 5] = ["key", "value", "priority", "expiry", "contexts"];

/// `model.PriorityMeta` json tags from `stonyperms-gate/model/node.go`.
const AFFIX_KEYS: [&str; 4] = ["priority", "value", "expiry", "contexts"];

/// `model.Track` json tags from `stonyperms-gate/model/track.go`.
const TRACK_KEYS: [&str; 2] = ["name", "groups"];

/// `model.User` json tags from `stonyperms-gate/model/user.go`.
const USER_KEYS: [&str; 9] = [
    "uuid",
    "username",
    "primaryGroup",
    "parents",
    "nodes",
    "meta",
    "metaEntries",
    "prefixes",
    "suffixes",
];

/// JSON backend rooted at `directory`.
fn backend(directory: &Path) -> LocalBackend<JsonStorage> {
    let store = JsonStorage::open(directory).unwrap();
    LocalBackend::new(store, EngineConfig::default(), ACTOR).unwrap()
}

/// Directory holding the checked-in Gate-format fixture.
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Fails with the offending key set when `value` carries a key Gate does not define.
fn assert_keys_within(value: &Value, allowed: &[&str], what: &str) {
    let object = value
        .as_object()
        .unwrap_or_else(|| panic!("{what} must be a JSON object, got {value}"));
    let allowed: BTreeSet<&str> = allowed.iter().copied().collect();
    for key in object.keys() {
        assert!(
            allowed.contains(key.as_str()),
            "{what} carries '{key}', which is not one of Gate's json tags {allowed:?}"
        );
    }
}

/// Reads one required field of a JSON object, naming it when absent.
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("expected '{key}' in {value}"))
}

#[test]
fn a_gate_written_bundle_imports_into_the_local_store() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    // A record the bundle does not carry, to prove `replace` deletes it and a merge keeps it.
    backend.create_group("scratch", 5, "", Some(ACTOR)).unwrap();

    // The name carries no suffix, so this also exercises Gate's `.json` fallback on read.
    let (path, bundle) = read_export(&fixture_dir(), "gate_export").unwrap();
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "gate_export.json"
    );
    assert_eq!(bundle.counts(), (2, 1, 2));

    let summary = backend.import_bundle(&bundle, true, Some(ACTOR)).unwrap();
    assert_eq!((summary.groups, summary.tracks, summary.users), (2, 1, 2));
    assert!(summary.replaced);

    let admin = backend.group_record("admin").unwrap().group;
    assert_eq!(field(&admin, "displayName"), "&cAdmin");
    assert_eq!(field(&admin, "weight"), 100);
    assert_eq!(field(&admin, "parents")[0]["group"], "default");
    let nodes = field(&admin, "nodes").as_array().unwrap();
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[1]["value"], false, "an explicit deny must survive");
    assert_eq!(nodes[2]["expiry"], 1_798_761_600_i64);
    assert_eq!(nodes[2]["contexts"]["server"], "lobby");
    assert_eq!(field(&admin, "meta")["tier"], "gold");
    let entries = field(&admin, "metaEntries").as_array().unwrap();
    assert_eq!(entries[0]["priority"], 9);
    assert_eq!(entries[0]["contexts"]["world"], "world_nether");
    assert!(
        entries[1].get("priority").is_none(),
        "a zero priority is omitted, exactly like Go's omitempty"
    );
    assert_eq!(field(&admin, "prefixes")[0]["value"], "&c[Admin] ");
    assert_eq!(field(&admin, "suffixes")[0]["expiry"], 1_798_761_600_i64);

    let track = backend.track_record("ranks").unwrap().track;
    assert_eq!(track["groups"], serde_json::json!(["default", "admin"]));

    let user = backend
        .user_record("550e8400-e29b-41d4-a716-446655440000")
        .unwrap();
    assert_eq!(field(&user.user, "username"), "Notch");
    assert_eq!(field(&user.user, "parents")[0]["group"], "admin");
    assert_eq!(field(&user.user, "parents")[0]["expiry"], 1_798_761_600_i64);
    assert_eq!(field(&user.user, "metaEntries")[0]["priority"], 2);
    assert_eq!(field(&user.user, "prefixes")[0]["value"], "&b[V] ");
    assert_eq!(field(&user.user, "suffixes")[0]["value"], "&7!");

    let bare = backend
        .user_record("11111111-2222-3333-4444-555555555555")
        .unwrap();
    assert_eq!(field(&bare.user, "primaryGroup"), "admin");
    assert!(
        bare.user.get("parents").is_none(),
        "a user with no parents must not carry the key: {}",
        bare.user
    );

    assert!(
        backend.group_record("scratch").is_err(),
        "replace must delete a group the bundle does not carry"
    );
    assert!(
        backend.group_record("default").is_ok(),
        "the default group survives a replace"
    );
}

#[test]
fn a_merge_keeps_records_the_bundle_does_not_carry() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    backend.create_group("scratch", 5, "", Some(ACTOR)).unwrap();
    let (_, bundle) = read_export(&fixture_dir(), "gate_export.json").unwrap();

    let summary = backend.import_bundle(&bundle, false, Some(ACTOR)).unwrap();
    assert!(!summary.replaced);
    assert!(
        backend.group_record("scratch").is_ok(),
        "without --replace nothing is deleted"
    );
    assert!(backend.group_record("admin").is_ok());
}

#[test]
fn an_import_without_a_default_group_leaves_the_stored_one_alone() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    let before = backend.group_record("default").unwrap().group;

    let bundle = ExportBundle::new(0, "");
    let summary = backend.import_bundle(&bundle, true, Some(ACTOR)).unwrap();
    assert_eq!((summary.groups, summary.tracks, summary.users), (0, 0, 0));

    let after = backend.group_record("default").unwrap().group;
    assert_eq!(
        after, before,
        "Gate recreates `default` only when the store has none, so an import that omits it \
         must not replace the stored group"
    );
    assert!(
        backend.group_record("admin").is_err(),
        "replace still drops the groups the bundle does not carry"
    );
}

#[test]
fn an_export_carries_exactly_the_keys_gate_reads() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, Some(ACTOR))
        .unwrap();
    backend
        .set_permission(USER, "kit.old", true, 0, &BTreeMap::new(), Some(ACTOR))
        .unwrap();
    let mut denied = BTreeMap::new();
    denied.insert("server".to_owned(), "lobby".to_owned());
    backend
        .group_set_permission(
            "default",
            "gate.command.fly",
            false,
            0,
            &denied,
            Some(ACTOR),
        )
        .unwrap();

    let bundle = backend.export_bundle(Some("Tester")).unwrap();
    let document = serde_json::to_value(&bundle).unwrap();

    let keys: BTreeSet<&str> = document
        .as_object()
        .expect("a bundle is a JSON object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BUNDLE_KEYS.iter().copied().collect::<BTreeSet<_>>(),
        "the top-level key set is Gate's ExportBundle and nothing else"
    );
    assert_eq!(field(&document, "schemaVersion"), EXPORT_SCHEMA_VERSION);
    assert!(
        field(&document, "schemaVersion").is_u64(),
        "Go decodes schemaVersion into an int, so it must be a JSON number"
    );
    assert!(
        field(&document, "exportedAt").is_i64(),
        "exportedAt is Unix seconds"
    );
    assert_eq!(field(&document, "exportedBy"), "Tester");
    for array in ["groups", "tracks", "users"] {
        assert!(
            field(&document, array).is_array(),
            "{array} must always be an array"
        );
    }

    for group in field(&document, "groups").as_array().unwrap() {
        assert_keys_within(group, &GROUP_KEYS, "group");
        assert!(field(group, "name").is_string());
        assert!(
            field(group, "weight").is_i64(),
            "weight is an int and is never omitted"
        );
        for node in group
            .get("nodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            assert_keys_within(node, &NODE_KEYS, "node");
            assert!(field(node, "key").is_string());
            assert!(
                field(node, "value").is_boolean(),
                "value has no omitempty, so a false node still writes it"
            );
        }
        for parent in group
            .get("parents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            assert_keys_within(parent, &INHERITANCE_KEYS, "parent");
        }
        for entry in group
            .get("metaEntries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            assert_keys_within(entry, &META_ENTRY_KEYS, "meta entry");
        }
        for affix in ["prefixes", "suffixes"] {
            for value in group
                .get(affix)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                assert_keys_within(value, &AFFIX_KEYS, affix);
                assert!(field(value, "priority").is_i64());
            }
        }
    }

    for track in field(&document, "tracks").as_array().unwrap() {
        assert_keys_within(track, &TRACK_KEYS, "track");
        assert!(
            field(track, "groups").is_array(),
            "groups has no omitempty in Go"
        );
    }

    let users = field(&document, "users").as_array().unwrap();
    assert_eq!(users.len(), 1);
    assert_keys_within(&users[0], &USER_KEYS, "user");
    assert_eq!(*field(&users[0], "uuid"), uuid.to_string());
    assert_eq!(field(&users[0], "username"), "Notch");
    assert_eq!(field(&users[0], "primaryGroup"), "default");
    assert!(
        users[0].get("meta").is_none(),
        "an empty metadata map is omitted, exactly like Go's omitempty"
    );
    assert_eq!(field(&users[0], "nodes")[0]["key"], "kit.old");

    // The deny node proves `value: false` is written rather than dropped.
    let default = field(&document, "groups")
        .as_array()
        .unwrap()
        .iter()
        .find(|group| field(group, "name") == "default")
        .expect("the default group is exported");
    let deny = field(default, "nodes")
        .as_array()
        .unwrap()
        .iter()
        .find(|node| field(node, "key") == "gate.command.fly")
        .expect("the deny node is exported");
    assert_eq!(field(deny, "value"), false);
    assert_eq!(field(deny, "contexts")["server"], "lobby");
}

#[test]
fn a_bundle_this_crate_writes_restores_what_was_exported() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, Some(ACTOR))
        .unwrap();
    let exported = backend.export_bundle(Some("Tester")).unwrap();

    let path = write_export(temp.path(), "backup", &exported).unwrap();
    assert_eq!(path.file_name().unwrap().to_string_lossy(), "backup.json");
    let (read_path, reread) = read_export(temp.path(), "backup").unwrap();
    assert_eq!(read_path, path);
    assert_eq!(reread, exported, "every field survives the file round trip");

    // Empty the store, then restore it from the file alone.
    backend.delete_user(USER, Some(ACTOR)).unwrap();
    assert!(backend.user_record(USER).is_err());
    let summary = backend.import_bundle(&reread, true, Some(ACTOR)).unwrap();
    assert_eq!((summary.groups, summary.tracks, summary.users), (2, 1, 1));
    let user: User = serde_json::from_value(backend.user_record(USER).unwrap().user).unwrap();
    assert_eq!(user.uuid, uuid);
    assert_eq!(user.username, "Notch");
}

#[test]
fn gzip_bundles_round_trip_in_both_directions() {
    let temp = tempfile::tempdir().unwrap();
    let backend = backend(temp.path());
    let exported = backend.export_bundle(None).unwrap();

    let path = write_export(temp.path(), "squeezed.json.gz", &exported).unwrap();
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        "squeezed.json.gz"
    );
    let compressed = std::fs::read(&path).unwrap();
    assert_eq!(
        compressed[..2],
        [0x1f, 0x8b],
        "the file must be a gzip stream, not JSON with a .gz name"
    );

    // Reading the bare name has to find `squeezed.json.gz`.
    let (_, reread) = read_export(temp.path(), "squeezed").unwrap();
    assert_eq!(reread, exported);

    // The bytes decode without the extension hint, which is what Gate's reader does.
    let plain = serde_json::to_vec_pretty(&exported).unwrap();
    assert_ne!(plain, compressed);
    let from_bytes = decode(&encode(&exported, true).unwrap(), true).unwrap();
    assert_eq!(from_bytes, exported);
}

#[test]
fn an_unknown_schema_version_is_refused_instead_of_misread() {
    let temp = tempfile::tempdir().unwrap();
    let mut bundle = ExportBundle::new(0, "");
    bundle.schema_version = 2;
    write_export(temp.path(), "future", &bundle).unwrap();
    let error = read_export(temp.path(), "future").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("unsupported export schemaVersion 2"),
        "unexpected error: {error}"
    );

    let missing = serde_json::json!({ "groups": [], "tracks": [], "users": [] });
    let bytes = serde_json::to_vec(&missing).unwrap();
    assert!(
        decode(&bytes, false).is_err(),
        "a document with no schemaVersion is refused rather than assumed usable"
    );

    // Gate's own version still parses, which is the whole point of the check.
    let ok = serde_json::json!({
        "schemaVersion": 1,
        "exportedAt": 1767225600,
        "groups": [],
        "tracks": [],
        "users": []
    });
    let parsed = decode(&serde_json::to_vec(&ok).unwrap(), false).unwrap();
    assert_eq!(parsed.schema_version, EXPORT_SCHEMA_VERSION);
    assert_eq!(parsed.exported_by, "", "exportedBy is optional");
}

#[test]
fn file_names_follow_gates_resolution_rules() {
    let dir = Path::new("/exports");

    assert_eq!(
        resolve_export_path(dir, "backup", true).unwrap(),
        (dir.join("backup.json"), false),
        "a bare name gains .json on write"
    );
    assert_eq!(
        resolve_export_path(dir, " backup.json ", true).unwrap(),
        (dir.join("backup.json"), false)
    );
    assert_eq!(
        resolve_export_path(dir, "backup.gz", true).unwrap(),
        (dir.join("backup.gz"), true),
        "a .gz name is written as-is and compressed"
    );

    for bad in ["", "   ", "..", "../escape", "a/b", "a\\b"] {
        assert!(
            resolve_export_path(dir, bad, true).is_err(),
            "'{bad}' must be rejected"
        );
    }

    for (existing, requested) in [
        ("backup.json", "backup"),
        ("backup", "backup"),
        ("backup.json.gz", "backup"),
        ("weird.gz", "weird.gz"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(existing), b"{}").unwrap();
        let (path, gzip) = resolve_export_path(temp.path(), requested, false).unwrap();
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            existing,
            "reading '{requested}' must find '{existing}'"
        );
        assert_eq!(gzip, existing.ends_with(".gz"));
    }

    let temp = tempfile::tempdir().unwrap();
    let error = resolve_export_path(temp.path(), "absent", false).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("export file \"absent\" not found"),
        "unexpected error: {error}"
    );
}
