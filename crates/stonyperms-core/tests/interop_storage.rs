//! Loads `spec/conformance/interop_storage` with the standalone backend and verifies the
//! canonical values, snapshots, checks, and on-disk byte layout.
//!
//! Mirrors `stonyperms-gate/manager/conformance_test.go::TestSpecConformanceInteropStorage`:
//! the fixture is copied into a temporary directory first so the repository files are never
//! touched.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use stonyperms_core::local::engine::{EngineConfig, LocalEngine};
use stonyperms_core::local::model::LogEntry;
use stonyperms_core::local::storage::{JsonStorage, MAX_LOG_ENTRIES, to_canonical_json};
use stonyperms_core::model::Tri;
use stonyperms_core::resolver;
use uuid::Uuid;

/// Fixed evaluation instant for the fixture: after `stale.perm` expired (1e9) and before
/// `arena.enter` and `temp_badge` expire (2e9), so the scenarios are deterministic.
const FIXED_NOW: i64 = 1_700_000_000;

const INTEROP_USER: &str = "550e8400-e29b-41d4-a716-446655440000";

fn conformance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/conformance")
}

fn copy_tree(source: &Path, target: &Path) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let destination = target.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &destination);
        } else {
            std::fs::copy(entry.path(), &destination).unwrap();
        }
    }
}

fn fixture_copy() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    copy_tree(&conformance_dir().join("interop_storage"), temp.path());
    temp
}

fn contexts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedFile {
    user_uuid: String,
    username: String,
    scenarios: Vec<Scenario>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scenario {
    name: String,
    contexts: BTreeMap<String, String>,
    primary_group: String,
    groups: Vec<String>,
    prefix: String,
    suffix: String,
    meta: BTreeMap<String, String>,
    checks: Vec<ScenarioCheck>,
}

#[derive(Debug, Deserialize)]
struct ScenarioCheck {
    permission: String,
    result: String,
    source: String,
}

fn expected_by_scenario() -> ExpectedFile {
    let path = conformance_dir().join("expected.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

#[test]
fn loads_the_canonical_storage_layout() {
    let fixture = fixture_copy();
    let storage = JsonStorage::open(fixture.path()).unwrap();
    let bundle = storage.load_all().unwrap();

    assert_eq!(bundle.users.len(), 1, "one user record expected");
    let user = &bundle.users[&Uuid::parse_str(INTEROP_USER).unwrap()];
    assert_eq!(user.username, "InterOper");
    assert_eq!(user.primary_group, "vip");
    assert_eq!(user.parents.len(), 1);
    assert_eq!(user.parents[0].group, "vip");
    assert_eq!(user.nodes.len(), 2);
    assert!(!user.nodes[0].value);
    assert!(user.nodes[0].contexts.is_empty());
    assert!(user.nodes[1].value);
    assert_eq!(
        user.nodes[1].contexts.get("server").map(String::as_str),
        Some("creative")
    );
    assert_eq!(user.meta.get("tier").map(String::as_str), Some("gold"));
    assert_eq!(user.meta_entries.len(), 1);
    assert_eq!(user.meta_entries[0].key, "banner");
    assert_eq!(user.meta_entries[0].priority, 10);
    assert_eq!(
        user.meta_entries[0]
            .contexts
            .get("server")
            .map(String::as_str),
        Some("lobby")
    );

    let group_names: Vec<&str> = bundle.groups.keys().map(String::as_str).collect();
    assert_eq!(group_names, ["admin", "default", "staff", "vip"]);
    for (key, group) in &bundle.groups {
        assert_eq!(&group.name, key, "group name must match its map key");
    }
    let vip = &bundle.groups["vip"];
    assert_eq!(vip.display_name(), "&aVIP");
    assert_eq!(vip.weight, 50);
    assert_eq!(vip.nodes.len(), 5);
    assert_eq!(vip.meta.get("homes").map(String::as_str), Some("3"));
    assert_eq!(vip.meta_entries.len(), 2);
    assert_eq!(vip.prefixes.len(), 1);
    assert_eq!(vip.suffixes.len(), 1);
    assert_eq!(bundle.groups["staff"].prefixes.len(), 2);
    assert_eq!(bundle.groups["admin"].parents[0].group, "default");

    assert_eq!(bundle.tracks.len(), 1);
    let ranks = &bundle.tracks["ranks"];
    assert_eq!(ranks.name, "ranks");
    assert_eq!(ranks.groups, ["default", "vip", "staff"]);

    assert_eq!(bundle.logs.len(), 2);
    assert_eq!(bundle.logs[0].timestamp, 1795297036);
    assert_eq!(bundle.logs[0].actor, "System");
    assert_eq!(bundle.logs[0].target_type, "general");
    assert_eq!(bundle.logs[0].target, "system");
    assert_eq!(bundle.logs[0].action, "Initialized StonyPerms storage");
    assert_eq!(bundle.logs[1].target_type, "track");
    assert_eq!(bundle.logs[1].target, "ranks");
    assert_eq!(bundle.logs[1].action, "Updated track groups (3)");
}

#[test]
fn expected_scenarios_match_the_canonical_engine() {
    let fixture = fixture_copy();
    let storage = JsonStorage::open(fixture.path()).unwrap();
    let engine = LocalEngine::from_storage(&storage, EngineConfig::default()).unwrap();

    let expected = expected_by_scenario();
    let uuid = Uuid::parse_str(&expected.user_uuid).unwrap();
    let (user, found) = engine.effective_user(uuid);
    assert!(found, "fixture user must exist");
    assert_eq!(user.username, expected.username);
    assert!(!expected.scenarios.is_empty());

    for scenario in &expected.scenarios {
        let primary = engine.resolve_primary_group_at(Some(&user), &scenario.contexts, FIXED_NOW);
        assert_eq!(
            primary, scenario.primary_group,
            "scenario {:?} primary group",
            scenario.name
        );
        assert_eq!(
            engine.prefix_at(Some(&user), &scenario.contexts, FIXED_NOW),
            scenario.prefix,
            "scenario {:?} prefix",
            scenario.name
        );
        assert_eq!(
            engine.suffix_at(Some(&user), &scenario.contexts, FIXED_NOW),
            scenario.suffix,
            "scenario {:?} suffix",
            scenario.name
        );

        let resolved: Vec<String> = engine
            .resolve_inherited_groups(&user, &scenario.contexts, FIXED_NOW)
            .iter()
            .map(|group| group.name.clone())
            .collect();
        assert_eq!(
            resolved, scenario.groups,
            "scenario {:?} inherited groups",
            scenario.name
        );

        let meta = engine.resolve_all_meta_at(Some(&user), &scenario.contexts, FIXED_NOW);
        assert_eq!(meta, scenario.meta, "scenario {:?} metadata", scenario.name);

        for check in &scenario.checks {
            let result = engine.check_at(uuid, &check.permission, &scenario.contexts, FIXED_NOW);
            assert_eq!(
                result.value.wire(),
                check.result,
                "scenario {:?} perm {:?} value",
                scenario.name,
                check.permission
            );
            assert_eq!(
                result.source, check.source,
                "scenario {:?} perm {:?} source",
                scenario.name, check.permission
            );
        }
    }
}

#[test]
fn builds_an_api_shaped_snapshot_that_evaluates_like_the_engine() {
    let fixture = fixture_copy();
    let storage = JsonStorage::open(fixture.path()).unwrap();
    let engine = LocalEngine::from_storage(&storage, EngineConfig::default()).unwrap();
    let uuid = Uuid::parse_str(INTEROP_USER).unwrap();
    let empty = BTreeMap::new();

    let snapshot = engine.snapshot_at(uuid, &empty, FIXED_NOW, 7, 30);
    assert_eq!(snapshot.schema_version, 1);
    assert_eq!(snapshot.revision, 7);
    assert_eq!(snapshot.ttl_seconds, 30);
    assert!(snapshot.generated_at.starts_with("2023-11-14T"));
    assert_eq!(snapshot.user.uuid, Some(uuid));
    assert_eq!(snapshot.user.username, "InterOper");
    assert_eq!(snapshot.user.primary_group, "vip");
    assert!(!snapshot.user.synthetic);
    assert_eq!(snapshot.user.prefix, "&a[VIP] ");
    assert_eq!(snapshot.user.suffix, " &a+");

    let groups: Vec<(&str, i32)> = snapshot
        .groups
        .iter()
        .map(|group| (group.name.as_str(), group.weight))
        .collect();
    assert_eq!(groups, [("vip", 50), ("default", 0)]);
    assert_eq!(snapshot.groups[0].display_name, "&aVIP");

    // User sources first, then groups in resolved order; expired and context-excluded nodes
    // are already filtered out.
    let sources: Vec<&str> = snapshot
        .nodes
        .iter()
        .map(|node| node.source.as_str())
        .collect();
    assert_eq!(sources.first(), Some(&"user"));
    assert_eq!(sources.last(), Some(&"group:default"));
    assert!(snapshot.nodes[0].user);
    assert!(
        snapshot
            .nodes
            .iter()
            .all(|node| node.expiry != 1_000_000_000)
    );
    assert!(
        !snapshot.nodes.iter().any(|node| node.key == "arena.enter"),
        "context-scoped node must be filtered for empty contexts"
    );
    assert!(
        snapshot
            .nodes
            .iter()
            .any(|node| node.source == "group:vip" && node.weight == 50)
    );

    let homes = engine.check_at(uuid, "homes.2", &empty, FIXED_NOW);
    assert_eq!(homes.value, Tri::True);
    assert_eq!(homes.source, "group:vip");

    let resolved = resolver::resolve_at(&snapshot, "homes.2", &empty, FIXED_NOW);
    assert_eq!(resolved.value, Tri::True, "snapshot must agree with check");

    let missing = engine.check_at(uuid, "homes.9", &empty, FIXED_NOW);
    assert_eq!(missing.value, Tri::Undefined);
    assert_eq!(missing.source, "default (undefined)");

    // The creative context flips both the direct user node and the contextual vip metadata.
    let creative = contexts(&[("server", "creative")]);
    let creative_snapshot = engine.snapshot_at(uuid, &creative, FIXED_NOW, 7, 30);
    assert_eq!(creative_snapshot.user.prefix, "&a[VIP] ");
    assert_eq!(
        creative_snapshot.user.meta.get("homes").map(String::as_str),
        Some("10")
    );
    assert_eq!(
        engine
            .check_at(uuid, "essentials.fly", &creative, FIXED_NOW)
            .value,
        Tri::True
    );
}

#[test]
fn new_storage_seeds_the_gate_defaults() {
    let output = tempfile::tempdir().unwrap();
    let storage = JsonStorage::new(output.path()).unwrap();
    let bundle = storage.load_all().unwrap();

    let group_names: Vec<&str> = bundle.groups.keys().map(String::as_str).collect();
    assert_eq!(group_names, ["admin", "default"]);
    let admin = &bundle.groups["admin"];
    assert_eq!(admin.display_name, "&cAdmin");
    assert_eq!(admin.weight, 100);
    assert_eq!(admin.parents[0].group, "default");
    assert_eq!(
        admin
            .nodes
            .iter()
            .map(|node| node.key.as_str())
            .collect::<Vec<_>>(),
        ["*", "stonyperms.*"]
    );
    let default = &bundle.groups["default"];
    assert_eq!(default.display_name, "&7Member");
    assert_eq!(default.nodes.len(), 3);
    assert_eq!(default.prefixes.len(), 1);

    assert_eq!(bundle.tracks["ranks"].groups, ["default", "admin"]);
    assert_eq!(bundle.logs.len(), 1);
    assert_eq!(bundle.logs[0].actor, "System");
    assert!(bundle.logs[0].timestamp > 1_600_000_000);

    let groups_json = std::fs::read_to_string(storage.groups_path()).unwrap();
    assert!(
        groups_json.contains(r#"\u0026cAdmin"#),
        "seeded output must use Go-style escaping, got: {groups_json}"
    );

    // Seeding is idempotent and never clobbers an existing layout.
    storage.ensure_defaults().unwrap();
    assert_eq!(storage.load_all().unwrap(), bundle);
}

#[test]
fn writes_match_the_canonical_fixture_bytes() {
    let fixture = fixture_copy();
    let source = JsonStorage::open(fixture.path()).unwrap();
    let bundle = source.load_all().unwrap();

    let output = tempfile::tempdir().unwrap();
    let destination = JsonStorage::open(output.path()).unwrap();
    for group in bundle.groups.values() {
        destination.save_group(group).unwrap();
    }
    for track in bundle.tracks.values() {
        destination.save_track(track).unwrap();
    }
    for user in bundle.users.values() {
        destination.save_user(user).unwrap();
    }
    for entry in &bundle.logs {
        destination.append_log(entry).unwrap();
    }

    for file in ["groups.json", "tracks.json", "logs.json"] {
        assert_same_bytes(
            &conformance_dir().join("interop_storage").join(file),
            &destination.base_dir().join(file),
        );
    }
    assert_same_bytes(
        &conformance_dir()
            .join("interop_storage")
            .join("users")
            .join(format!("{INTEROP_USER}.json")),
        &destination.user_path(Uuid::parse_str(INTEROP_USER).unwrap()),
    );

    // Saving the reloaded bundle again is idempotent.
    let reloaded = destination.load_all().unwrap();
    assert_eq!(reloaded.groups, bundle.groups);
    assert_eq!(reloaded.tracks, bundle.tracks);
    assert_eq!(reloaded.users, bundle.users);
    assert_eq!(reloaded.logs, bundle.logs);
}

#[test]
fn group_and_track_mutations_round_trip() {
    let output = tempfile::tempdir().unwrap();
    let storage = JsonStorage::open(output.path()).unwrap();
    let mut group = stonyperms_core::local::model::Group::new("Builder", 30);
    group.display_name = "&eBuilder".to_owned();
    storage.save_group(&group).unwrap();

    let stored = storage.load_groups().unwrap();
    assert!(stored.contains_key("builder"), "names are stored lowercase");
    assert_eq!(stored["builder"].display_name, "&eBuilder");

    let mut track = stonyperms_core::local::model::Track::new("Ranks");
    track.groups = vec!["default".to_owned(), "builder".to_owned()];
    storage.save_track(&track).unwrap();
    assert_eq!(storage.load_tracks().unwrap()["ranks"].groups.len(), 2);

    storage.delete_track("ranks").unwrap();
    assert!(storage.load_tracks().unwrap().is_empty());
    storage.delete_group("builder").unwrap();
    assert!(storage.load_groups().unwrap().is_empty());
    // Deleting a missing entity is not an error.
    storage.delete_group("builder").unwrap();
    storage
        .delete_user(Uuid::parse_str(INTEROP_USER).unwrap())
        .unwrap();
}

#[test]
fn log_storage_keeps_the_latest_thousand_entries() {
    let output = tempfile::tempdir().unwrap();
    let storage = JsonStorage::open(output.path()).unwrap();

    let seeded: Vec<LogEntry> = (0..MAX_LOG_ENTRIES - 1)
        .map(|index| LogEntry::new(index as i64, "Seeder", "general", "seed", "seed"))
        .collect();
    std::fs::write(
        storage.logs_path(),
        to_canonical_json(&seeded).unwrap().as_bytes(),
    )
    .unwrap();

    storage
        .append_log(&LogEntry::new(1000, "One", "group", "vip", "first append"))
        .unwrap();
    storage
        .append_log(&LogEntry::new(1001, "Two", "group", "vip", "second append"))
        .unwrap();

    let logs = storage.load_logs().unwrap();
    assert_eq!(logs.len(), MAX_LOG_ENTRIES);
    assert_eq!(logs[0].timestamp, 1, "oldest entry is trimmed");
    assert_eq!(logs[MAX_LOG_ENTRIES - 2].action, "first append");
    assert_eq!(logs[MAX_LOG_ENTRIES - 1].action, "second append");
    assert_eq!(storage.logs(1).unwrap().len(), 1);
    assert_eq!(storage.logs(0).unwrap().len(), MAX_LOG_ENTRIES);
}

fn assert_same_bytes(expected: &Path, actual: &Path) {
    let expected_bytes = std::fs::read(expected)
        .unwrap_or_else(|error| panic!("read {}: {error}", expected.display()));
    let actual_bytes =
        std::fs::read(actual).unwrap_or_else(|error| panic!("read {}: {error}", actual.display()));
    assert_eq!(
        String::from_utf8_lossy(&actual_bytes),
        String::from_utf8_lossy(&expected_bytes),
        "{} must match the canonical fixture",
        actual.display()
    );
    assert_eq!(
        actual_bytes,
        expected_bytes,
        "{} must be byte-identical to {}",
        actual.display(),
        expected.display()
    );
}
