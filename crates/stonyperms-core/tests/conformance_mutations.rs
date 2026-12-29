//! Executes `spec/conformance/mutations.json` against `LocalBackend` and verifies
//! group-deletion cascade cleanup and track stepping safety invariants.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use stonyperms_core::ParentMode;
use stonyperms_core::local::engine::EngineConfig;
use stonyperms_core::local::model::{Affix, Inheritance, MetaEntry, Node, User};
use stonyperms_core::local::storage::JsonStorage;
use stonyperms_core::local::{
    LocalBackend, apply_temp_affix_modifier, apply_temp_meta_modifier, apply_temp_node_modifier,
    apply_temp_parent_modifier, now_unix,
};
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest};
use uuid::Uuid;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MutationsFile {
    base_time: i64,
    temp_modifiers: Vec<TempModifierCase>,
    track_and_rename_flow: TrackAndRenameFlow,
    bulk_and_search: BulkAndSearchSpec,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TempModifierCase {
    kind: String,
    initial_expiry: i64,
    new_expiry: i64,
    modifier: String,
    expected_expiry: i64,
    expect_error: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackAndRenameFlow {
    groups: Vec<String>,
    track_name: String,
    track_groups: Vec<String>,
    user: UserSeed,
    steps: Vec<TrackStep>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserSeed {
    uuid: Uuid,
    username: String,
    primary_group: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TrackStep {
    op: String,
    track: String,
    old: String,
    new: String,
    expect_primary: String,
    expect_track_groups: Vec<String>,
    expect_error: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkAndSearchSpec {
    search_query: String,
    expected_group_hit_count: usize,
    preview: BulkStep,
    apply: BulkStep,
    delete: BulkStep,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct BulkStep {
    scope: String,
    action: String,
    field: String,
    value: String,
    constraints: Vec<BulkConstraint>,
    dry_run: bool,
    expect_groups_changed: usize,
    expect_nodes_affected: usize,
}

fn conformance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/conformance")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn every_mutation_conformance_vector_matches_spec() {
    let path = conformance_dir().join("mutations.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let doc: MutationsFile = serde_json::from_str(&raw)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));

    let now = doc.base_time;
    for (idx, tm) in doc.temp_modifiers.iter().enumerate() {
        match tm.kind.as_str() {
            "node" => {
                let mut nodes = Vec::new();
                apply_temp_node_modifier(
                    &mut nodes,
                    Node {
                        key: "test.perm".to_owned(),
                        value: true,
                        expiry: tm.initial_expiry,
                        contexts: BTreeMap::new(),
                    },
                    "replace",
                    now,
                )
                .expect("seed node");
                let res = apply_temp_node_modifier(
                    &mut nodes,
                    Node {
                        key: "test.perm".to_owned(),
                        value: true,
                        expiry: tm.new_expiry,
                        contexts: BTreeMap::new(),
                    },
                    &tm.modifier,
                    now,
                );
                if tm.expect_error {
                    assert!(res.is_err(), "tempModifier[{idx}] (node) expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("tempModifier[{idx}] (node) failed: {e}"));
                    assert_eq!(
                        nodes[0].expiry, tm.expected_expiry,
                        "tempModifier[{idx}] (node) expiry"
                    );
                }
            }
            "parent" => {
                let mut parents = Vec::new();
                apply_temp_parent_modifier(
                    &mut parents,
                    Inheritance {
                        group: "vip".to_owned(),
                        expiry: tm.initial_expiry,
                        contexts: BTreeMap::new(),
                    },
                    "replace",
                    now,
                )
                .expect("seed parent");
                let res = apply_temp_parent_modifier(
                    &mut parents,
                    Inheritance {
                        group: "vip".to_owned(),
                        expiry: tm.new_expiry,
                        contexts: BTreeMap::new(),
                    },
                    &tm.modifier,
                    now,
                );
                if tm.expect_error {
                    assert!(res.is_err(), "tempModifier[{idx}] (parent) expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("tempModifier[{idx}] (parent) failed: {e}"));
                    assert_eq!(
                        parents[0].expiry, tm.expected_expiry,
                        "tempModifier[{idx}] (parent) expiry"
                    );
                }
            }
            "affix" => {
                let mut affixes = Vec::new();
                apply_temp_affix_modifier(
                    &mut affixes,
                    Affix {
                        priority: 10,
                        value: "A".to_owned(),
                        expiry: tm.initial_expiry,
                        contexts: BTreeMap::new(),
                    },
                    "replace",
                    now,
                )
                .expect("seed affix");
                let res = apply_temp_affix_modifier(
                    &mut affixes,
                    Affix {
                        priority: 10,
                        value: "A".to_owned(),
                        expiry: tm.new_expiry,
                        contexts: BTreeMap::new(),
                    },
                    &tm.modifier,
                    now,
                );
                if tm.expect_error {
                    assert!(res.is_err(), "tempModifier[{idx}] (affix) expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("tempModifier[{idx}] (affix) failed: {e}"));
                    assert_eq!(
                        affixes[0].expiry, tm.expected_expiry,
                        "tempModifier[{idx}] (affix) expiry"
                    );
                }
            }
            "meta" => {
                let mut meta = BTreeMap::new();
                let mut entries = Vec::new();
                apply_temp_meta_modifier(
                    &mut meta,
                    &mut entries,
                    &MetaEntry {
                        key: "tag".to_owned(),
                        value: "v1".to_owned(),
                        priority: 0,
                        expiry: tm.initial_expiry,
                        contexts: BTreeMap::new(),
                    },
                    "replace",
                    now,
                )
                .expect("seed meta");
                let res = apply_temp_meta_modifier(
                    &mut meta,
                    &mut entries,
                    &MetaEntry {
                        key: "tag".to_owned(),
                        value: "v2".to_owned(),
                        priority: 0,
                        expiry: tm.new_expiry,
                        contexts: BTreeMap::new(),
                    },
                    &tm.modifier,
                    now,
                );
                if tm.expect_error {
                    assert!(res.is_err(), "tempModifier[{idx}] (meta) expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("tempModifier[{idx}] (meta) failed: {e}"));
                    assert_eq!(
                        entries[0].expiry, tm.expected_expiry,
                        "tempModifier[{idx}] (meta) expiry"
                    );
                }
            }
            other => panic!("unknown tempModifier kind {other:?}"),
        }
    }

    // Track & rename cascade flow
    let track_dir = TempDir::new("stonyperms-conformance-track");
    let backend = LocalBackend::new(
        JsonStorage::new(track_dir.path()).expect("open json storage"),
        EngineConfig::default(),
        "conformance",
    )
    .expect("init backend");
    for group in &doc.track_and_rename_flow.groups {
        if backend.group_record(group).is_err() {
            backend
                .create_group(group, 10, group, Some("conformance"))
                .expect("create group");
        }
    }
    backend
        .create_track(
            &doc.track_and_rename_flow.track_name,
            &doc.track_and_rename_flow.track_groups,
            Some("conformance"),
        )
        .expect("create track");
    backend
        .ensure_user(
            Some(doc.track_and_rename_flow.user.uuid),
            &doc.track_and_rename_flow.user.username,
            Some(&doc.track_and_rename_flow.user.primary_group),
            true,
            Some("conformance"),
        )
        .expect("seed user");

    let uid_str = doc.track_and_rename_flow.user.uuid.to_string();
    let mut active_track = doc.track_and_rename_flow.track_name.clone();
    for (idx, step) in doc.track_and_rename_flow.steps.iter().enumerate() {
        match step.op.as_str() {
            "promote" => {
                let res = backend.promote(&uid_str, &step.track, Some("conformance"));
                if step.expect_error {
                    assert!(res.is_err(), "step[{idx}] promote expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("step[{idx}] promote failed: {e}"));
                    let user = backend.user_record(&uid_str).expect("fetch user").user;
                    assert_eq!(
                        user["primaryGroup"].as_str(),
                        Some(step.expect_primary.as_str()),
                        "step[{idx}] primaryGroup"
                    );
                }
            }
            "demote" => {
                let res = backend.demote(&uid_str, &step.track, Some("conformance"));
                if step.expect_error {
                    assert!(res.is_err(), "step[{idx}] demote expected error");
                } else {
                    res.unwrap_or_else(|e| panic!("step[{idx}] demote failed: {e}"));
                    let user = backend.user_record(&uid_str).expect("fetch user").user;
                    assert_eq!(
                        user["primaryGroup"].as_str(),
                        Some(step.expect_primary.as_str()),
                        "step[{idx}] primaryGroup"
                    );
                }
            }
            "renameGroup" => {
                backend
                    .rename_group(&step.old, &step.new, Some("conformance"))
                    .expect("rename group");
                let user = backend.user_record(&uid_str).expect("fetch user").user;
                assert_eq!(
                    user["primaryGroup"].as_str(),
                    Some(step.expect_primary.as_str()),
                    "step[{idx}] primaryGroup after renameGroup"
                );
                let track = backend
                    .track_record(&active_track)
                    .expect("fetch track")
                    .track;
                let got_groups: Vec<String> = track["groups"]
                    .as_array()
                    .expect("track groups")
                    .iter()
                    .map(|value| value.as_str().unwrap_or_default().to_owned())
                    .collect();
                assert_eq!(got_groups, step.expect_track_groups, "step[{idx}] track");
            }
            "renameTrack" => {
                backend
                    .rename_track(&step.old, &step.new, Some("conformance"))
                    .expect("rename track");
                active_track = step.new.clone();
            }
            other => panic!("unknown track step op {other:?}"),
        }
    }

    // Bulk update & search on fresh default storage with fixture gate.command.* nodes
    let bulk_dir = TempDir::new("stonyperms-conformance-bulk");
    let bulk_storage = JsonStorage::new(bulk_dir.path()).expect("open json storage");
    bulk_storage.ensure_defaults().expect("seed defaults");
    let bulk_backend = LocalBackend::new(bulk_storage, EngineConfig::default(), "conformance")
        .expect("init bulk backend");
    for key in [
        "gate.command.server",
        "gate.command.glist",
        "gate.command.ping",
    ] {
        bulk_backend
            .group_set_permission(
                "default",
                key,
                true,
                0,
                &BTreeMap::new(),
                Some("conformance"),
            )
            .expect("seed conformance fixture node");
    }
    let bs = &doc.bulk_and_search;
    let search = bulk_backend.search(&bs.search_query);
    assert_eq!(
        search.group_hits.len(),
        bs.expected_group_hit_count,
        "search group hits"
    );

    for (label, step) in [
        ("preview", &bs.preview),
        ("apply", &bs.apply),
        ("delete", &bs.delete),
    ] {
        let req = BulkUpdateRequest {
            scope: step.scope.clone(),
            action: step.action.clone(),
            field: step.field.clone(),
            value: step.value.clone(),
            constraints: step.constraints.clone(),
            dry_run: step.dry_run,
        };
        let summary = bulk_backend
            .bulk_update(&req, Some("conformance"))
            .unwrap_or_else(|e| panic!("bulk {label} failed: {e}"));
        assert_eq!(
            summary.groups_changed, step.expect_groups_changed,
            "bulk {label} groupsChanged"
        );
        assert_eq!(
            summary.nodes_affected, step.expect_nodes_affected,
            "bulk {label} nodesAffected"
        );
        assert_eq!(summary.dry_run, step.dry_run, "bulk {label} dryRun");
    }
}

#[test]
fn delete_group_cascades_dangling_refs_so_recreate_cannot_revive_memberships() {
    let dir = TempDir::new("stonyperms-delete-cascade");
    let backend = LocalBackend::new(
        JsonStorage::new(dir.path()).expect("open storage"),
        EngineConfig::default(),
        "admin",
    )
    .expect("init backend");

    backend
        .create_group("vip", 50, "", Some("admin"))
        .expect("create vip");
    backend
        .create_group("child", 10, "", Some("admin"))
        .expect("create child");
    backend
        .group_add_parent("child", "vip", &BTreeMap::new(), Some("admin"))
        .expect("add child->vip parent");
    backend
        .create_track(
            "tiers",
            &["default".to_owned(), "vip".to_owned()],
            Some("admin"),
        )
        .expect("create track");

    let uid = Uuid::new_v4();
    let uid_str = uid.to_string();
    backend
        .ensure_user(Some(uid), "VipPlayer", Some("default"), true, Some("admin"))
        .expect("seed user");
    backend
        .add_parent(
            &uid_str,
            "vip",
            ParentMode::Add,
            0,
            &BTreeMap::new(),
            true,
            Some("admin"),
        )
        .expect("add user->vip parent");

    backend
        .delete_group("vip", Some("admin"))
        .expect("delete vip");

    let user = backend.user_record(&uid_str).expect("fetch user").user;
    assert_eq!(user["primaryGroup"].as_str(), Some("default"));
    assert!(
        user["parents"]
            .as_array()
            .is_none_or(|arr| arr.iter().all(|p| p["group"].as_str() != Some("vip")))
    );
    let child = backend.group_record("child").expect("fetch child").group;
    assert!(
        child["parents"]
            .as_array()
            .is_none_or(|arr| arr.iter().all(|p| p["group"].as_str() != Some("vip")))
    );
    let track = backend.track_record("tiers").expect("fetch track").track;
    assert_eq!(
        track["groups"].as_array().map(Vec::len),
        Some(1),
        "vip must be stripped from track"
    );

    // Recreate vip and reload from disk to prove no zombie memberships revive.
    backend
        .create_group("vip", 99, "", Some("admin"))
        .expect("recreate vip");
    let reopened = LocalBackend::new(
        JsonStorage::new(dir.path()).expect("reopen storage"),
        EngineConfig::default(),
        "admin",
    )
    .expect("reopen backend");
    let reloaded_user = reopened
        .user_record(&uid_str)
        .expect("fetch reloaded user")
        .user;
    assert_eq!(reloaded_user["primaryGroup"].as_str(), Some("default"));
    assert!(
        reloaded_user["parents"]
            .as_array()
            .is_none_or(|arr| arr.iter().all(|p| p["group"].as_str() != Some("vip")))
    );
    let reloaded_child = reopened
        .group_record("child")
        .expect("fetch reloaded child")
        .group;
    assert!(
        reloaded_child["parents"]
            .as_array()
            .is_none_or(|arr| arr.iter().all(|p| p["group"].as_str() != Some("vip")))
    );
    let reloaded_track = reopened
        .track_record("tiers")
        .expect("fetch reloaded track")
        .track;
    assert_eq!(reloaded_track["groups"], serde_json::json!(["default"]));
}

#[test]
fn step_track_ignores_expired_and_contextual_parents() {
    let dir = TempDir::new("stonyperms-track-expiry");
    let storage = JsonStorage::new(dir.path()).expect("open storage");
    let backend = LocalBackend::new(storage, EngineConfig::default(), "admin").expect("init");

    backend
        .create_group("vip", 50, "", Some("admin"))
        .expect("create vip");
    backend
        .create_group("mvp", 60, "", Some("admin"))
        .expect("create mvp");
    backend
        .create_track(
            "donors",
            &["vip".to_owned(), "mvp".to_owned()],
            Some("admin"),
        )
        .expect("create track");

    // Seed a user with an expired global `vip` parent and a contextual `mvp` parent.
    let uid = Uuid::new_v4();
    let uid_str = uid.to_string();
    let mut seeded = User::new(uid, "Donor");
    seeded.primary_group = "default".to_owned();
    seeded.parents.push(Inheritance {
        group: "vip".to_owned(),
        expiry: now_unix() - 60,
        contexts: BTreeMap::new(),
    });
    let mut ctx = BTreeMap::new();
    ctx.insert("server".to_owned(), "lobby".to_owned());
    seeded.parents.push(Inheritance {
        group: "mvp".to_owned(),
        expiry: 0,
        contexts: ctx,
    });
    JsonStorage::new(dir.path())
        .expect("storage")
        .save_user(&seeded)
        .expect("save seeded user");

    let reloaded = LocalBackend::new(
        JsonStorage::new(dir.path()).expect("reopen"),
        EngineConfig::default(),
        "admin",
    )
    .expect("reopen backend");

    // Neither the expired `vip` nor contextual `mvp` counts as active global track membership,
    // so promoting starts at the bottom (`vip`) with permanent expiry (not expired timestamp).
    reloaded
        .promote(&uid_str, "donors", Some("admin"))
        .expect("promote should enter at vip");
    let user = reloaded.user_record(&uid_str).expect("fetch user").user;
    assert_eq!(user["primaryGroup"].as_str(), Some("vip"));
    let global_vip = user["parents"]
        .as_array()
        .expect("parents")
        .iter()
        .find(|p| {
            p["group"].as_str() == Some("vip")
                && p["contexts"]
                    .as_object()
                    .is_none_or(serde_json::Map::is_empty)
        })
        .expect("global vip parent");
    assert_eq!(global_vip["expiry"].as_i64().unwrap_or(0), 0);
}
