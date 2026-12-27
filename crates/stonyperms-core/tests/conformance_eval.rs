//! Executes every case in `spec/conformance/eval.json` against the standalone engine.
//!
//! Mirrors `stonyperms-gate/manager/conformance_test.go::TestSpecConformanceEval`: the same
//! checks, group checks, primary group, affixes, metadata map, and metadata queries are
//! asserted for every case, and every failure is reported in one pass.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use stonyperms_core::local::engine::{EngineConfig, LocalEngine, PrimaryGroupMode, StackConfig};
use stonyperms_core::local::model::{Group, User};
use stonyperms_core::local::storage::DataBundle;
use stonyperms_core::model::{GroupRef, Node, Snapshot, Tri, UserInfo};
use stonyperms_core::resolver::resolve_at;

#[derive(Debug, Deserialize)]
struct EvalFile {
    groups: Vec<Group>,
    cases: Vec<EvalCase>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct EvalCase {
    name: String,
    user: Option<User>,
    contexts: BTreeMap<String, String>,
    now: i64,
    primary_group_calculation: Option<String>,
    stack: Option<StackConfig>,
    checks: Vec<CheckSpec>,
    group_checks: Vec<GroupCheckSpec>,
    expected_primary_group: Option<String>,
    expected_prefix: Option<String>,
    expected_suffix: Option<String>,
    expected_meta: Option<BTreeMap<String, String>>,
    meta_queries: Vec<MetaQuerySpec>,
}

#[derive(Debug, Deserialize)]
struct CheckSpec {
    permission: String,
    expected: String,
    source: String,
}

#[derive(Debug, Deserialize)]
struct GroupCheckSpec {
    group: String,
    permission: String,
    expected: String,
    source: String,
}

#[derive(Debug, Deserialize)]
struct MetaQuerySpec {
    key: String,
    found: bool,
    value: String,
}

fn conformance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/conformance")
}

fn expect_result(
    failures: &mut Vec<String>,
    assertions: &mut usize,
    label: &str,
    expected: &str,
    source: &str,
    value: Tri,
    actual_source: &str,
) {
    *assertions += 1;
    if value.wire() != expected || actual_source != source {
        failures.push(format!(
            "{label}: got ({}, {actual_source:?}), want ({expected}, {source:?})",
            value.wire()
        ));
    }
}

#[test]
fn every_eval_case_matches_the_canonical_engine() {
    let path = conformance_dir().join("eval.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let spec: EvalFile = serde_json::from_str(&raw)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));

    let groups: BTreeMap<String, Group> = spec
        .groups
        .iter()
        .map(|group| (group.name.to_ascii_lowercase(), group.clone()))
        .collect();
    assert!(
        !spec.cases.is_empty(),
        "eval.json must contain at least one case"
    );

    let mut failures = Vec::new();
    let mut assertions = 0_usize;
    let mut executed = 0_usize;

    for case in &spec.cases {
        executed += 1;
        let mut config = EngineConfig::default();
        if let Some(mode) = &case.primary_group_calculation {
            config.primary_group_calculation = PrimaryGroupMode::parse(mode);
        }
        if let Some(stack) = &case.stack {
            config.stack = stack.clone();
        }
        let engine = LocalEngine::new(
            DataBundle {
                groups: groups.clone(),
                ..DataBundle::default()
            },
            config,
        );
        let label = |what: &str| {
            if what.is_empty() {
                format!("case {:?}", case.name)
            } else {
                format!("case {:?} {what}", case.name)
            }
        };

        for check in &case.checks {
            let result = engine.evaluate_at(
                case.user.as_ref(),
                &check.permission,
                &case.contexts,
                case.now,
            );
            expect_result(
                &mut failures,
                &mut assertions,
                &label(&format!("perm {:?}", check.permission)),
                &check.expected,
                &check.source,
                result.value,
                &result.source,
            );
        }

        for group_check in &case.group_checks {
            let group = groups.get(&group_check.group.to_ascii_lowercase());
            assert!(
                group.is_some(),
                "case {:?} group check references unknown group {:?}",
                case.name,
                group_check.group
            );
            let result = engine.group_permission_value_at(
                group,
                &group_check.permission,
                &case.contexts,
                case.now,
            );
            expect_result(
                &mut failures,
                &mut assertions,
                &label(&format!(
                    "group {:?} perm {:?}",
                    group_check.group, group_check.permission
                )),
                &group_check.expected,
                &group_check.source,
                result.value,
                &result.source,
            );
        }

        if let Some(expected) = &case.expected_primary_group {
            assertions += 1;
            let actual =
                engine.resolve_primary_group_at(case.user.as_ref(), &case.contexts, case.now);
            if &actual != expected {
                failures.push(format!(
                    "{} primaryGroup: got {actual:?}, want {expected:?}",
                    label("")
                ));
            }
        }

        if let Some(expected) = &case.expected_prefix {
            assertions += 1;
            let actual = engine.prefix_at(case.user.as_ref(), &case.contexts, case.now);
            if &actual != expected {
                failures.push(format!(
                    "{} prefix: got {actual:?}, want {expected:?}",
                    label("")
                ));
            }
        }

        if let Some(expected) = &case.expected_suffix {
            assertions += 1;
            let actual = engine.suffix_at(case.user.as_ref(), &case.contexts, case.now);
            if &actual != expected {
                failures.push(format!(
                    "{} suffix: got {actual:?}, want {expected:?}",
                    label("")
                ));
            }
        }

        if let Some(expected) = &case.expected_meta {
            assertions += 1;
            let actual = engine.resolve_all_meta_at(case.user.as_ref(), &case.contexts, case.now);
            if actual.len() != expected.len() {
                failures.push(format!(
                    "{} meta: got {actual:?}, want {expected:?}",
                    label("")
                ));
            } else {
                for (key, value) in expected {
                    if actual.get(key) != Some(value) {
                        failures.push(format!(
                            "{} meta[{key:?}]: got {:?}, want {value:?}",
                            label(""),
                            actual.get(key)
                        ));
                    }
                }
            }
        }

        for query in &case.meta_queries {
            assertions += 1;
            let actual = engine.meta_with_context_at(
                case.user.as_ref(),
                &query.key,
                &case.contexts,
                case.now,
            );
            let matches = match (&actual, query.found) {
                (Some(value), true) => value == &query.value,
                (None, false) => true,
                _ => false,
            };
            if !matches {
                failures.push(format!(
                    "{} metaQuery({:?}): got {actual:?}, want (found={}, {:?})",
                    label(""),
                    query.key,
                    query.found,
                    query.value
                ));
            }
        }
    }

    assert_eq!(
        executed,
        spec.cases.len(),
        "every case in eval.json must be executed"
    );
    assert!(
        assertions >= 40,
        "the harness must execute every assertion in eval.json, saw {assertions}"
    );
    assert!(
        failures.is_empty(),
        "{} conformance assertion(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn every_eval_case_matches_the_bridge_resolver() {
    let path = conformance_dir().join("eval.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let spec: EvalFile = serde_json::from_str(&raw)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
    let groups: BTreeMap<String, Group> = spec
        .groups
        .iter()
        .map(|group| (group.name.to_ascii_lowercase(), group.clone()))
        .collect();

    let mut failures = Vec::new();
    let mut assertions = 0_usize;
    let mut executed = 0_usize;

    for case in &spec.cases {
        executed += 1;
        let mut config = EngineConfig::default();
        if let Some(mode) = &case.primary_group_calculation {
            config.primary_group_calculation = PrimaryGroupMode::parse(mode);
        }
        let engine = LocalEngine::new(
            DataBundle {
                groups: groups.clone(),
                ..DataBundle::default()
            },
            config,
        );
        let snapshot = if let Some(user) = &case.user {
            let resolved = engine.resolve_inherited_groups(user, &case.contexts, case.now);
            let mut nodes = Vec::new();
            for node in &user.nodes {
                nodes.push(Node {
                    key: node.key.clone(),
                    value: node.value,
                    contexts: node.contexts.clone(),
                    expiry: node.expiry,
                    source: "user".to_owned(),
                    weight: 0,
                    user: true,
                });
            }
            let mut group_refs = Vec::new();
            for group in &resolved {
                group_refs.push(GroupRef {
                    name: group.name.clone(),
                    display_name: group.display_name().to_owned(),
                    weight: group.weight,
                });
                let source = format!("group:{}", group.name);
                for node in &group.nodes {
                    nodes.push(Node {
                        key: node.key.clone(),
                        value: node.value,
                        contexts: node.contexts.clone(),
                        expiry: node.expiry,
                        source: source.clone(),
                        weight: group.weight,
                        user: false,
                    });
                }
            }
            Snapshot {
                schema_version: 1,
                revision: 1,
                user: UserInfo {
                    uuid: Some(user.uuid),
                    username: user.username.clone(),
                    primary_group: engine.resolve_primary_group_at(
                        Some(user),
                        &case.contexts,
                        case.now,
                    ),
                    ..UserInfo::default()
                },
                groups: group_refs,
                nodes,
                ..Snapshot::default()
            }
        } else {
            Snapshot::default()
        };

        for check in &case.checks {
            let result = resolve_at(&snapshot, &check.permission, &case.contexts, case.now);
            expect_result(
                &mut failures,
                &mut assertions,
                &format!("bridge case {:?} perm {:?}", case.name, check.permission),
                &check.expected,
                &check.source,
                result.value,
                &result.source,
            );
        }

        for group_check in &case.group_checks {
            let group = groups.get(&group_check.group.to_ascii_lowercase());
            assert!(
                group.is_some(),
                "bridge case {:?} group check references unknown group {:?}",
                case.name,
                group_check.group
            );
            let group_snapshot = if let Some(group) = group {
                let resolved = engine.resolve_group_hierarchy(group, &case.contexts, case.now);
                let mut group_refs = Vec::new();
                let mut nodes = Vec::new();
                for current in &resolved {
                    group_refs.push(GroupRef {
                        name: current.name.clone(),
                        display_name: current.display_name().to_owned(),
                        weight: current.weight,
                    });
                    let source = format!("group:{}", current.name);
                    for node in &current.nodes {
                        nodes.push(Node {
                            key: node.key.clone(),
                            value: node.value,
                            contexts: node.contexts.clone(),
                            expiry: node.expiry,
                            source: source.clone(),
                            weight: current.weight,
                            user: false,
                        });
                    }
                }
                Snapshot {
                    schema_version: 1,
                    revision: 1,
                    groups: group_refs,
                    nodes,
                    ..Snapshot::default()
                }
            } else {
                Snapshot::default()
            };
            let result = resolve_at(
                &group_snapshot,
                &group_check.permission,
                &case.contexts,
                case.now,
            );
            expect_result(
                &mut failures,
                &mut assertions,
                &format!(
                    "bridge case {:?} group {:?} perm {:?}",
                    case.name, group_check.group, group_check.permission
                ),
                &group_check.expected,
                &group_check.source,
                result.value,
                &result.source,
            );
        }
    }

    assert_eq!(executed, spec.cases.len());
    assert!(assertions >= 28);
    assert!(
        failures.is_empty(),
        "{} bridge conformance assertion(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[derive(Debug, Deserialize)]
struct OfflineUuidFile {
    vectors: Vec<OfflineUuidVector>,
}

#[derive(Debug, Deserialize)]
struct OfflineUuidVector {
    name: String,
    uuid: String,
}

#[test]
fn every_offline_uuid_vector_matches_vanilla_spec() {
    let path = conformance_dir().join("offline_uuids.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let doc: OfflineUuidFile = serde_json::from_str(&raw)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
    assert!(
        !doc.vectors.is_empty(),
        "offline_uuids.json must contain vectors"
    );

    let mut seen = BTreeMap::new();
    for vector in &doc.vectors {
        let got = stonyperms_core::local::offline_player_uuid(&vector.name);
        assert_eq!(
            got.to_string(),
            vector.uuid,
            "offline UUID mismatch for {:?}",
            vector.name
        );
        assert_eq!(
            got.get_version_num(),
            3,
            "offline UUID version for {:?}",
            vector.name
        );
        assert_eq!(
            got.get_variant(),
            uuid::Variant::RFC4122,
            "offline UUID variant for {:?}",
            vector.name
        );
        if let Some(prev) = seen.insert(got.to_string(), vector.name.clone()) {
            panic!("{prev:?} and {:?} collided on UUID {got}", vector.name);
        }
    }
}
