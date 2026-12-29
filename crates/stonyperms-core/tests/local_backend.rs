//! Exercises [`LocalBackend`] as the in-process stand-in for the Gate HTTP API.
//!
//! Assertions decode the responses back into the stored records, so a change here means
//! bridge mode and standalone mode have drifted apart.

use std::collections::BTreeMap;

use stonyperms_core::Error;
use stonyperms_core::api::ParentMode;
use stonyperms_core::local::backend::{ClearScope, LocalBackend, LogFilters};
use stonyperms_core::local::engine::{EngineConfig, LocalEngine, now_unix};
use stonyperms_core::local::model::{Group, Track, User};
use stonyperms_core::local::storage::JsonStorage;
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest};
use uuid::Uuid;

const USER: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";

fn backend() -> (tempfile::TempDir, LocalBackend) {
    let temp = tempfile::tempdir().unwrap();
    let storage = JsonStorage::new(temp.path()).unwrap();
    let backend = LocalBackend::new(storage, EngineConfig::default(), "tester").unwrap();
    (temp, backend)
}

fn user(backend: &LocalBackend, id: &str) -> User {
    serde_json::from_value(backend.user_record(id).unwrap().user).unwrap()
}

fn group(backend: &LocalBackend, name: &str) -> Group {
    serde_json::from_value(backend.group_record(name).unwrap().group).unwrap()
}

fn track(backend: &LocalBackend, name: &str) -> Track {
    serde_json::from_value(backend.track_record(name).unwrap().track).unwrap()
}

fn contexts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn group_names(backend: &LocalBackend) -> Vec<String> {
    backend.groups()["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["name"].as_str().unwrap().to_owned())
        .collect()
}

fn api_status(error: &Error) -> Option<u16> {
    match error {
        Error::Api { status, .. } => Some(*status),
        _ => None,
    }
}

/// Builds one bulk request with no `where` clauses and no dry run.
fn bulk(scope: &str, action: &str, field: &str, value: &str) -> BulkUpdateRequest {
    BulkUpdateRequest {
        scope: scope.to_owned(),
        action: action.to_owned(),
        field: field.to_owned(),
        value: value.to_owned(),
        ..BulkUpdateRequest::default()
    }
}

/// Builds one `where` clause.
fn clause(field: &str, operator: &str, pattern: &str) -> BulkConstraint {
    BulkConstraint {
        field: field.to_owned(),
        operator: operator.to_owned(),
        pattern: pattern.to_owned(),
    }
}

/// Runs a request expected to be rejected, returning its status, code, and message.
fn bulk_error(backend: &LocalBackend, request: &BulkUpdateRequest) -> (u16, String, String) {
    match backend.bulk_update(request, None).unwrap_err() {
        Error::Api {
            status,
            code,
            message,
        } => (status, code, message),
        other => panic!("expected a bulk validation error, got {other:?}"),
    }
}

/// Returns the stored node keys of a user record, in stored order.
fn node_keys(record: &User) -> Vec<String> {
    record.nodes.iter().map(|node| node.key.clone()).collect()
}

#[test]
fn seeds_defaults_and_reports_a_writable_health() {
    let (_temp, backend) = backend();

    let health = backend.health();
    assert_eq!(health.status, "ok");
    assert_eq!(health.schema_version, 1);
    assert_eq!(health.revision, 2);
    assert!(health.write_enabled);
    assert!(!health.sse_enabled);

    assert_eq!(backend.revision().revision, 2);
    assert_eq!(group_names(&backend), vec!["admin", "default"]);
    assert_eq!(group(&backend, "admin").parents[0].group, "default");

    let tracks = backend.tracks();
    assert_eq!(tracks["revision"], 2);
    let tracks = tracks["tracks"].as_array().unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0]["name"], "ranks");
    assert_eq!(tracks[0]["groups"][1], "admin");

    let logs = backend.logs(&LogFilters::default());
    let logs = logs["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0]["targetType"], "general");
    assert_eq!(logs[0]["action"], "Initialized StonyPerms storage");
}

#[test]
fn creates_a_user_and_reads_it_back_by_uuid_and_name() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();

    let response = backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    assert_eq!(response.revision, 3);
    assert!(!response.replayed);

    let by_uuid = backend.user_record(&uuid.to_string()).unwrap();
    assert_eq!(by_uuid.revision, 3);
    assert_eq!(user(&backend, &uuid.to_string()).username, "Notch");
    assert_eq!(user(&backend, &uuid.to_string()).primary_group, "default");
    assert_eq!(user(&backend, "Notch").uuid, uuid);
    assert_eq!(
        user(&backend, "notch").uuid,
        uuid,
        "usernames resolve case-insensitively like the API"
    );

    let unknown = backend.user_record("missing").unwrap_err();
    assert_eq!(api_status(&unknown), Some(404));

    // A second ensure with the same UUID updates the username without creating anything.
    let renamed = backend
        .ensure_user(Some(uuid), "Notch2", None, false, Some("store"))
        .unwrap();
    assert_eq!(renamed.revision, 4);
    assert_eq!(user(&backend, USER).username, "Notch2");

    let page = backend.users_page(0, 0, None);
    assert_eq!(page.total, 1);
    assert_eq!(page.limit, 50);
    assert_eq!(page.users[0].username, "Notch2");
    assert_eq!(page.users[0].node_count, 0);
    assert_eq!(page.users[0].uuid, Some(uuid));

    // An explicit primary group must exist before it can be assigned.
    assert_eq!(
        api_status(
            &backend
                .ensure_user(Some(uuid), "Notch2", Some("ghost"), false, None)
                .unwrap_err()
        ),
        Some(404)
    );
}

#[test]
fn set_and_unset_permission_round_trip() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();

    let set = backend
        .set_permission(USER, "Kit.VIP", true, 0, &contexts(&[]), None)
        .unwrap();
    assert_eq!(set.revision, 4);

    let record = user(&backend, USER);
    assert_eq!(record.nodes.len(), 1);
    assert_eq!(record.nodes[0].key, "kit.vip");
    assert!(record.nodes[0].value);

    let checked = backend.check(uuid, "kit.vip", &contexts(&[]));
    assert_eq!(checked.value, "true");
    assert_eq!(checked.source, "user:direct");
    assert_eq!(checked.revision, 4);

    backend
        .unset_permission(USER, "kit.vip", &contexts(&[]), None)
        .unwrap();
    assert!(user(&backend, USER).nodes.is_empty());
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).value,
        "undefined"
    );

    let missing = backend
        .unset_permission(USER, "kit.vip", &contexts(&[]), None)
        .unwrap_err();
    assert_eq!(api_status(&missing), Some(404));

    // Replacing an existing node keeps one entry per key and context set.
    backend
        .set_permission(USER, "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(USER, "kit.vip", false, 0, &contexts(&[]), None)
        .unwrap();
    assert_eq!(user(&backend, USER).nodes.len(), 1);
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).value,
        "false"
    );

    // Contextual nodes live alongside the global one.
    backend
        .set_permission(
            USER,
            "kit.vip",
            true,
            0,
            &contexts(&[("server", "lobby")]),
            None,
        )
        .unwrap();
    assert_eq!(user(&backend, USER).nodes.len(), 2);
    assert_eq!(
        backend
            .check(uuid, "kit.vip", &contexts(&[("server", "lobby")]))
            .value,
        "true"
    );
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).value,
        "false"
    );

    assert_eq!(
        api_status(
            &backend
                .set_permission(USER, "bad key", true, 0, &contexts(&[]), None)
                .unwrap_err()
        ),
        Some(400)
    );
}

#[test]
fn parent_links_are_visible_through_check() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "&aVIP", None).unwrap();
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();

    backend
        .add_parent(USER, "VIP", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    assert_eq!(user(&backend, USER).parents[0].group, "vip");

    let checked = backend.check(uuid, "kit.vip", &contexts(&[]));
    assert_eq!(checked.value, "true");
    assert_eq!(checked.source, "group:vip");

    let members = backend.group_members("vip").unwrap();
    assert_eq!(members["group"], "vip");
    let entries = members["members"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["username"], "Notch");
    assert_eq!(entries[0]["permanent"], true);

    // Group membership filters the user listing, and inheritance shows up there too.
    assert_eq!(backend.users_page(10, 0, Some("vip")).total, 1);

    backend
        .remove_parent(USER, "vip", &contexts(&[]), None)
        .unwrap();
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).value,
        "undefined"
    );
    assert_eq!(backend.users_page(10, 0, Some("vip")).total, 0);

    let missing = backend
        .remove_parent(USER, "vip", &contexts(&[]), None)
        .unwrap_err();
    assert_eq!(api_status(&missing), Some(404));

    let unknown_group = backend
        .add_parent(
            USER,
            "ghost",
            ParentMode::Add,
            0,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap_err();
    assert_eq!(api_status(&unknown_group), Some(404));

    let bad_contexts = backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Add,
            0,
            &contexts(&[("bad key", "x")]),
            false,
            None,
        )
        .unwrap_err();
    assert_eq!(api_status(&bad_contexts), Some(400));
}

#[test]
fn primary_group_is_stored_and_inherited() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "&aVIP", None).unwrap();
    backend
        .group_set_permission("vip", "vip.fly", true, 0, &contexts(&[]), None)
        .unwrap();

    backend.set_primary_group(USER, "vip", None).unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.primary_group, "vip");
    assert_eq!(record.parents[0].group, "vip");
    assert_eq!(backend.check(uuid, "vip.fly", &contexts(&[])).value, "true");

    // Repeating the same assignment is a no-op: no revision bump, no new parent.
    let revision = backend.revision().revision;
    let idle = backend.set_primary_group(USER, "vip", None).unwrap();
    assert_eq!(idle.revision, revision);
    assert_eq!(user(&backend, USER).parents.len(), 1);

    let unknown = backend.set_primary_group(USER, "ghost", None).unwrap_err();
    assert_eq!(api_status(&unknown), Some(404));

    // add_parent with setPrimary moves the primary group too.
    backend.create_group("builder", 20, "", None).unwrap();
    backend
        .add_parent(
            USER,
            "builder",
            ParentMode::Add,
            0,
            &contexts(&[]),
            true,
            None,
        )
        .unwrap();
    assert_eq!(user(&backend, USER).primary_group, "builder");
}

#[test]
fn meta_and_affixes_round_trip() {
    let (_temp, backend) = backend();
    backend
        .ensure_user(
            Some(Uuid::parse_str(USER).unwrap()),
            "Notch",
            None,
            false,
            None,
        )
        .unwrap();

    backend
        .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.meta.get("rank").map(String::as_str), Some("gold"));
    assert_eq!(record.meta_entries[0].key, "rank");
    assert_eq!(record.meta_entries[0].value, "gold");

    backend
        .set_meta(
            USER,
            "rank",
            "diamond",
            None,
            0,
            &contexts(&[("server", "lobby")]),
            None,
        )
        .unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.meta.get("rank").map(String::as_str), Some("gold"));
    assert_eq!(record.meta_entries.len(), 2);

    backend
        .unset_meta(USER, "rank", &contexts(&[]), None)
        .unwrap();
    let record = user(&backend, USER);
    assert!(record.meta.is_empty());
    assert!(record.meta_entries.is_empty());
    assert_eq!(
        api_status(
            &backend
                .unset_meta(USER, "rank", &contexts(&[]), None)
                .unwrap_err()
        ),
        Some(404)
    );

    backend
        .add_prefix(USER, "&a[VIP] ", 10, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_suffix(USER, " &7*", 5, 0, &contexts(&[]), None)
        .unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.prefixes[0].value, "&a[VIP] ");
    assert_eq!(record.prefixes[0].priority, 10);
    assert_eq!(record.suffixes[0].value, " &7*");

    // Same priority and contexts replaces instead of duplicating.
    backend
        .add_prefix(USER, "&a[VIP+] ", 10, 0, &contexts(&[]), None)
        .unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.prefixes.len(), 1);
    assert_eq!(record.prefixes[0].value, "&a[VIP+] ");

    backend.remove_prefix(USER, 10, None).unwrap();
    backend.remove_suffix(USER, 5, None).unwrap();
    let record = user(&backend, USER);
    assert!(record.prefixes.is_empty());
    assert!(record.suffixes.is_empty());
    assert_eq!(
        api_status(&backend.remove_prefix(USER, 10, None).unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(&backend.remove_suffix(USER, 5, None).unwrap_err()),
        Some(404)
    );

    let bad_affix = backend
        .add_prefix(USER, "bad\nvalue", 1, 0, &contexts(&[]), None)
        .unwrap_err();
    assert_eq!(api_status(&bad_affix), Some(400));
    let bad_meta = backend
        .set_meta(USER, "bad key", "value", None, 0, &contexts(&[]), None)
        .unwrap_err();
    assert_eq!(api_status(&bad_meta), Some(400));
}

#[test]
fn promotes_and_demotes_across_a_track() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    for name in ["helper", "mod", "admin_staff"] {
        backend.create_group(name, 10, "", None).unwrap();
    }
    backend
        .create_track(
            "staff",
            &[
                "helper".to_owned(),
                "mod".to_owned(),
                "admin_staff".to_owned(),
            ],
            None,
        )
        .unwrap();
    backend
        .group_set_permission("mod", "staff.ban", true, 0, &contexts(&[]), None)
        .unwrap();

    backend.promote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "helper");
    assert_eq!(
        backend.check(uuid, "staff.ban", &contexts(&[])).value,
        "undefined"
    );

    backend.promote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "mod");
    assert_eq!(
        backend.check(uuid, "staff.ban", &contexts(&[])).source,
        "group:mod"
    );
    assert_eq!(
        user(&backend, USER).parents.len(),
        1,
        "the previous step is replaced, not stacked"
    );

    backend.promote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "admin_staff");
    assert_eq!(
        api_status(&backend.promote(USER, "staff", None).unwrap_err()),
        Some(409),
        "promoting past the top is a track conflict"
    );

    backend.demote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "mod");
    backend.demote(USER, "staff", None).unwrap();
    assert_eq!(user(&backend, USER).primary_group, "helper");
    assert_eq!(
        api_status(&backend.demote(USER, "staff", None).unwrap_err()),
        Some(409),
        "demoting past the bottom is a track conflict"
    );

    assert_eq!(
        api_status(&backend.demote(USER, "ghost", None).unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .demote(&Uuid::nil().to_string(), "staff", None)
                .unwrap_err()
        ),
        Some(400)
    );
}

#[test]
fn promote_and_demote_preserve_temporary_group_expiry() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "TempDonor", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();
    backend.create_group("mvp", 60, "", None).unwrap();
    backend
        .create_track("donors", &["vip".to_owned(), "mvp".to_owned()], None)
        .unwrap();

    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Add,
            3600,
            &contexts(&[]),
            true,
            None,
        )
        .unwrap();
    let initial_expiry = user(&backend, USER).parents[0].expiry;
    assert!(initial_expiry > 0, "expected temporary expiry on vip");

    backend.promote(USER, "donors", None).unwrap();
    let promoted = user(&backend, USER);
    assert_eq!(promoted.primary_group, "mvp");
    assert_eq!(promoted.parents.len(), 1);
    assert_eq!(promoted.parents[0].group, "mvp");
    assert_eq!(promoted.parents[0].expiry, initial_expiry);

    backend.demote(USER, "donors", None).unwrap();
    let demoted = user(&backend, USER);
    assert_eq!(demoted.primary_group, "vip");
    assert_eq!(demoted.parents.len(), 1);
    assert_eq!(demoted.parents[0].group, "vip");
    assert_eq!(demoted.parents[0].expiry, initial_expiry);
}

#[test]
fn group_create_patch_and_delete() {
    let (_temp, backend) = backend();

    backend.create_group("vip", 50, "&aVIP", None).unwrap();
    assert_eq!(group_names(&backend), vec!["admin", "vip", "default"]);
    let record = group(&backend, "VIP");
    assert_eq!(record.name, "vip");
    assert_eq!(record.display_name, "&aVIP");
    assert_eq!(record.weight, 50);

    assert_eq!(
        api_status(&backend.create_group("vip", 1, "", None).unwrap_err()),
        Some(409)
    );

    backend.patch_group("vip", Some(200), None, None).unwrap();
    assert_eq!(group(&backend, "vip").weight, 200);
    assert_eq!(group_names(&backend), vec!["vip", "admin", "default"]);

    backend
        .patch_group("vip", None, Some("&aVIP+"), None)
        .unwrap();
    assert_eq!(group(&backend, "vip").display_name, "&aVIP+");
    assert_eq!(
        api_status(&backend.patch_group("vip", None, None, None).unwrap_err()),
        Some(400)
    );
    assert_eq!(
        api_status(
            &backend
                .patch_group("ghost", Some(1), None, None)
                .unwrap_err()
        ),
        Some(404)
    );

    backend.delete_group("vip", None).unwrap();
    assert_eq!(
        api_status(&backend.group_record("vip").unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(&backend.delete_group("vip", None).unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(&backend.delete_group("default", None).unwrap_err()),
        Some(400)
    );
    assert_eq!(group_names(&backend), vec!["admin", "default"]);
}

#[test]
fn group_verbs_edit_the_stored_record() {
    let (_temp, backend) = backend();
    backend.create_group("vip", 50, "&aVIP", None).unwrap();

    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_parent("vip", "default", &contexts(&[]), None)
        .unwrap();
    backend
        .group_set_meta("vip", "rank", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_prefix("vip", "&a[VIP] ", 50, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_suffix("vip", " &7*", 50, 0, &contexts(&[]), None)
        .unwrap();

    let record = group(&backend, "vip");
    assert_eq!(record.nodes[0].key, "kit.vip");
    assert_eq!(record.parents[0].group, "default");
    assert_eq!(record.meta.get("rank").map(String::as_str), Some("gold"));
    assert_eq!(record.prefixes[0].value, "&a[VIP] ");
    assert_eq!(record.suffixes[0].value, " &7*");

    assert_eq!(
        api_status(
            &backend
                .group_add_parent("vip", "vip", &contexts(&[]), None)
                .unwrap_err()
        ),
        Some(400),
        "a group cannot inherit from itself"
    );

    backend
        .group_unset_permission("vip", "kit.vip", &contexts(&[]), None)
        .unwrap();
    backend
        .group_remove_parent("vip", "default", &contexts(&[]), None)
        .unwrap();
    backend
        .group_unset_meta("vip", "rank", &contexts(&[]), None)
        .unwrap();
    backend.group_remove_prefix("vip", 50, None).unwrap();
    backend.group_remove_suffix("vip", 50, None).unwrap();

    let record = group(&backend, "vip");
    assert!(record.nodes.is_empty());
    assert!(record.parents.is_empty());
    assert!(record.meta.is_empty());
    assert!(record.meta_entries.is_empty());
    assert!(record.prefixes.is_empty());
    assert!(record.suffixes.is_empty());

    assert_eq!(
        api_status(&backend.group_remove_prefix("vip", 50, None).unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .group_set_permission("ghost", "a", true, 0, &contexts(&[]), None)
                .unwrap_err()
        ),
        Some(404)
    );
}

#[test]
fn track_create_put_and_delete() {
    let (_temp, backend) = backend();
    for name in ["helper", "mod", "admin_staff"] {
        backend.create_group(name, 10, "", None).unwrap();
    }

    backend
        .create_track(
            "staff",
            &[
                "helper".to_owned(),
                "mod".to_owned(),
                "admin_staff".to_owned(),
            ],
            None,
        )
        .unwrap();
    let record = track(&backend, "STAFF");
    assert_eq!(record.name, "staff");
    assert_eq!(record.groups, vec!["helper", "mod", "admin_staff"]);

    assert_eq!(
        api_status(&backend.create_track("staff", &[], None).unwrap_err()),
        Some(409)
    );
    assert_eq!(
        api_status(
            &backend
                .create_track("other", &["ghost".to_owned()], None)
                .unwrap_err()
        ),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .create_track("other", &["mod".to_owned(), "mod".to_owned()], None)
                .unwrap_err()
        ),
        Some(400),
        "duplicate progression groups are rejected"
    );

    backend
        .put_track("staff", &["mod".to_owned(), "helper".to_owned()], None)
        .unwrap();
    assert_eq!(track(&backend, "staff").groups, vec!["mod", "helper"]);
    assert_eq!(
        api_status(&backend.put_track("ghost", &[], None).unwrap_err()),
        Some(404)
    );

    assert_eq!(
        backend.tracks()["tracks"].as_array().unwrap().len(),
        2,
        "the seeded ranks track plus staff"
    );
    backend.delete_track("staff", None).unwrap();
    assert_eq!(
        api_status(&backend.track_record("staff").unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(&backend.delete_track("staff", None).unwrap_err()),
        Some(404)
    );
}

#[test]
fn revision_is_monotonic_and_idle_writes_do_not_bump() {
    let (_temp, backend) = backend();
    backend
        .ensure_user(
            Some(Uuid::parse_str(USER).unwrap()),
            "Notch",
            None,
            false,
            None,
        )
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();

    let seen = vec![
        backend.revision().revision,
        backend
            .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
            .unwrap()
            .revision,
        backend
            .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
            .unwrap()
            .revision,
        backend
            .add_prefix(USER, "&a[VIP] ", 10, 0, &contexts(&[]), None)
            .unwrap()
            .revision,
        backend
            .create_group("builder", 10, "", None)
            .unwrap()
            .revision,
        backend
            .add_parent(
                USER,
                "builder",
                ParentMode::Add,
                0,
                &contexts(&[]),
                false,
                None,
            )
            .unwrap()
            .revision,
    ];

    for pair in seen.windows(2) {
        assert!(
            pair[1] > pair[0],
            "revisions must strictly increase: {seen:?}"
        );
    }
    assert_eq!(backend.health().revision, *seen.last().unwrap());
    assert_eq!(backend.revision().revision, *seen.last().unwrap());

    // A patch that changes nothing, and every failing write, leave the revision alone.
    let stable = backend.revision().revision;
    backend.patch_group("vip", Some(50), None, None).unwrap();
    assert_eq!(backend.revision().revision, stable);
    assert!(backend.patch_group("vip", None, None, None).is_err());
    assert!(backend.remove_prefix(USER, 999, None).is_err());
    assert!(backend.delete_track("ghost", None).is_err());
    assert!(
        backend
            .set_permission(USER, "", true, 0, &contexts(&[]), None)
            .is_err()
    );
    assert_eq!(backend.revision().revision, stable);
}

#[test]
fn audit_log_grows_with_writes_and_filters() {
    let (_temp, backend) = backend();
    let seeded = backend.logs(&LogFilters::default())["logs"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(seeded, 1);

    backend
        .ensure_user(
            Some(Uuid::parse_str(USER).unwrap()),
            "Notch",
            None,
            false,
            None,
        )
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();

    let logs = backend.logs(&LogFilters::default());
    let entries = logs["logs"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0]["action"], "Added parent group 'vip'");
    assert_eq!(entries[0]["targetType"], "user");
    assert_eq!(entries[0]["target"], "Notch");
    assert_eq!(entries[0]["actor"], "tester");
    assert_eq!(entries[1]["action"], "Created group vip (weight: 50)");
    assert_eq!(entries[2]["action"], "Created user (primaryGroup: default)");
    assert_eq!(entries[3]["action"], "Initialized StonyPerms storage");

    let group_only = backend.logs(&LogFilters {
        target_type: Some("group".to_owned()),
        ..LogFilters::default()
    });
    assert_eq!(group_only["logs"].as_array().unwrap().len(), 1);

    let by_actor = backend.logs(&LogFilters {
        actor: Some("store".to_owned()),
        ..LogFilters::default()
    });
    assert!(by_actor["logs"].as_array().unwrap().is_empty());

    backend.delete_user(USER, Some("store")).unwrap();
    let by_actor = backend.logs(&LogFilters {
        actor: Some("store".to_owned()),
        ..LogFilters::default()
    });
    let entries = by_actor["logs"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["action"], "Deleted user");

    let target = backend.logs(&LogFilters {
        target: Some("vip".to_owned()),
        ..LogFilters::default()
    });
    assert_eq!(target["logs"].as_array().unwrap().len(), 1);

    let limited = backend.logs(&LogFilters {
        limit: 2,
        ..LogFilters::default()
    });
    assert_eq!(limited["logs"].as_array().unwrap().len(), 2);
}

#[test]
fn check_agrees_with_an_engine_snapshot() {
    let (temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "&aVIP", None).unwrap();
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&a[VIP] ", 100, 0, &contexts(&[]), None)
        .unwrap();

    let engine = LocalEngine::from_storage(
        &JsonStorage::open(temp.path()).unwrap(),
        EngineConfig::default(),
    )
    .unwrap();
    let lobby = contexts(&[("server", "lobby")]);

    let snapshot = engine.snapshot(uuid, &lobby);
    assert_eq!(snapshot.user.username, "Notch");
    assert_eq!(snapshot.user.primary_group, "default");
    assert_eq!(snapshot.user.prefix, "&a[VIP] ");
    assert_eq!(
        snapshot.user.meta.get("rank").map(String::as_str),
        Some("gold")
    );
    assert!(
        snapshot
            .nodes
            .iter()
            .any(|node| node.key == "kit.vip" && node.value),
        "the snapshot must expose the inherited node"
    );

    for permission in ["kit.vip", "kit.unknown", "gate.command.server"] {
        let local = backend.check(uuid, permission, &lobby);
        let expected = engine.check(uuid, permission, &lobby);
        assert_eq!(local.value, expected.value.wire(), "value for {permission}");
        assert_eq!(local.source, expected.source, "source for {permission}");
        assert_eq!(local.revision, backend.revision().revision);
    }
}

#[test]
fn clear_user_honours_each_scope() {
    let (_temp, backend) = backend();
    backend
        .ensure_user(
            Some(Uuid::parse_str(USER).unwrap()),
            "Notch",
            None,
            false,
            None,
        )
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();

    backend
        .set_permission(USER, "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&a[VIP] ", 10, 0, &contexts(&[]), None)
        .unwrap();

    backend
        .clear_user(USER, ClearScope::Permissions, None)
        .unwrap();
    let record = user(&backend, USER);
    assert!(record.nodes.is_empty());
    assert_eq!(record.parents.len(), 1);

    backend.clear_user(USER, ClearScope::Meta, None).unwrap();
    let record = user(&backend, USER);
    assert!(record.meta.is_empty());
    assert!(record.meta_entries.is_empty());
    assert!(record.prefixes.is_empty());
    assert_eq!(record.parents.len(), 1);

    backend.clear_user(USER, ClearScope::All, None).unwrap();
    let record = user(&backend, USER);
    assert!(record.parents.is_empty());
    assert_eq!(record.primary_group, "default");
    assert_eq!(ClearScope::parse("ALL").unwrap(), ClearScope::All);
    assert_eq!(ClearScope::parse("").unwrap(), ClearScope::All);
    assert_eq!(ClearScope::All.as_str(), "all");
    let invalid = ClearScope::parse("everything").unwrap_err();
    assert_eq!(api_status(&invalid), Some(400));
}

#[test]
fn unknown_subjects_fail_closed() {
    let (_temp, backend) = backend();

    assert_eq!(
        api_status(&backend.user_record("ghost").unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(&backend.delete_user("ghost", None).unwrap_err()),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .set_permission("ghost", "kit.vip", true, 0, &contexts(&[]), None)
                .unwrap_err()
        ),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .ensure_user(None, "ghost", None, false, None)
                .unwrap_err()
        ),
        Some(404)
    );
    assert_eq!(
        api_status(
            &backend
                .ensure_user(None, "", None, false, None)
                .unwrap_err()
        ),
        Some(400)
    );

    // Username-only ensure derives the vanilla offline identifier: RFC 4122 v3 (variant 1)
    // over MD5("OfflinePlayer:" + exact-case name), with no DNS namespace prefix.
    backend
        .ensure_user(None, "OfflineShopper", None, true, None)
        .unwrap();
    let offline = user(&backend, "OfflineShopper");
    assert_eq!(
        offline.uuid,
        Uuid::parse_str("e2fff211-1fb0-3dfb-ba73-041db91ce821").unwrap(),
        "createOffline must reproduce the vanilla offline UUID derivation"
    );

    // A differently-cased name resolves the same record instead of creating a second one.
    let users_before = backend.users_page(0, 0, None).total;
    backend
        .ensure_user(None, "offlineshopper", None, true, None)
        .unwrap();
    assert_eq!(
        user(&backend, "offlineshopper").uuid,
        offline.uuid,
        "the derived identifier is case-insensitive, like Gate's"
    );
    assert_eq!(
        backend.users_page(0, 0, None).total,
        users_before,
        "no duplicate record was created"
    );

    // Writes against an unknown UUID create the record, matching Gate.
    let created = Uuid::parse_str("f51d0bc4-8018-4c5c-8852-98aed2807587").unwrap();
    backend
        .set_permission(
            &created.to_string(),
            "kit.vip",
            true,
            0,
            &contexts(&[]),
            None,
        )
        .unwrap();
    let record = user(&backend, &created.to_string());
    assert_eq!(record.uuid, created);
    assert_eq!(record.username, "");
    assert_eq!(record.primary_group, "default");
    assert_eq!(record.nodes.len(), 1);
    assert_eq!(
        backend.users_page(0, 0, None).users[0].uuid,
        Some(created),
        "the synthetic record is listed like any other user"
    );
}

/// Asserts that `actual` falls inside the window a `duration_seconds` write may produce.
///
/// Timestamps are read from the wall clock, so an assertion pinning one exact second would
/// flake across a second boundary; the window is `[low, high]` around the observed reads.
fn assert_expiry(actual: i64, low: i64, high: i64) {
    assert!(
        (low..=high).contains(&actual),
        "expiry {actual} is outside {low}..={high}"
    );
}

#[test]
fn temporary_writes_store_an_expiry_and_apply_immediately() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();

    let before = now_unix();
    backend
        .set_permission(USER, "temp.node", true, 3_600, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Add,
            7_200,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    backend
        .set_meta(USER, "tag", "guest", Some(5), 1_800, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&7[G] ", 10, 900, &contexts(&[]), None)
        .unwrap();
    backend
        .add_suffix(USER, " &7*", 10, 900, &contexts(&[]), None)
        .unwrap();
    let after = now_unix();

    let record = user(&backend, USER);
    assert_expiry(record.nodes[0].expiry, before + 3_600, after + 3_600);
    assert_expiry(record.parents[0].expiry, before + 7_200, after + 7_200);
    assert_expiry(record.meta_entries[0].expiry, before + 1_800, after + 1_800);
    assert_expiry(record.prefixes[0].expiry, before + 900, after + 900);
    assert_expiry(record.suffixes[0].expiry, before + 900, after + 900);
    assert_eq!(record.meta_entries[0].priority, 5);

    // Every temporary record already drives evaluation: the direct node, the inheritable
    // group node, the metadata entry, and the prefix.
    assert_eq!(
        backend.check(uuid, "temp.node", &contexts(&[])).value,
        "true"
    );
    assert_eq!(
        backend.check(uuid, "kit.vip", &contexts(&[])).source,
        "group:vip"
    );
    let snapshot = backend.snapshot(uuid, &contexts(&[]));
    assert_eq!(
        snapshot.user.meta.get("tag").map(String::as_str),
        Some("guest")
    );
    assert_eq!(snapshot.user.prefix, "&7[G] ");
    assert_eq!(snapshot.user.suffix, " &7*");

    // Group records take durations too.
    let before = now_unix();
    backend
        .group_set_permission("vip", "kit.temp", true, 600, &contexts(&[]), None)
        .unwrap();
    backend
        .group_set_meta("vip", "tier", "gold", Some(3), 600, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_prefix("vip", "&a[VIP] ", 50, 600, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_suffix("vip", " &7[VIP]", 50, 600, &contexts(&[]), None)
        .unwrap();
    let after = now_unix();

    let record = group(&backend, "vip");
    let temporary = record
        .nodes
        .iter()
        .find(|node| node.key == "kit.temp")
        .unwrap();
    assert_expiry(temporary.expiry, before + 600, after + 600);
    assert_expiry(record.meta_entries[0].expiry, before + 600, after + 600);
    assert_eq!(record.meta_entries[0].priority, 3);
    assert_expiry(record.prefixes[0].expiry, before + 600, after + 600);
    assert_expiry(record.suffixes[0].expiry, before + 600, after + 600);
    assert_eq!(
        backend.check(uuid, "kit.temp", &contexts(&[])).value,
        "true"
    );
}

#[test]
fn a_zero_or_negative_duration_stays_permanent() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();

    backend
        .set_permission(USER, "perm.node", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(USER, "perm.negative", true, -5, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .set_meta(USER, "rank", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&a[VIP] ", 10, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_suffix(USER, " &7*", 10, -1, &contexts(&[]), None)
        .unwrap();

    let record = user(&backend, USER);
    assert_eq!(record.nodes.len(), 2);
    assert!(record.nodes.iter().all(|node| node.expiry == 0));
    assert_eq!(record.parents[0].expiry, 0);
    assert_eq!(record.meta_entries[0].expiry, 0);
    assert_eq!(record.meta.get("rank").map(String::as_str), Some("gold"));
    assert_eq!(record.prefixes[0].expiry, 0);
    assert_eq!(record.suffixes[0].expiry, 0);

    // A permanent link is reported as permanent by the members route.
    let members = backend.group_members("vip").unwrap();
    assert_eq!(members["members"][0]["permanent"], true);

    // Group records default to permanent when no duration is supplied.
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_set_meta("vip", "tier", "gold", None, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_prefix("vip", "&a[VIP] ", 50, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_add_suffix("vip", " &7*", 50, 0, &contexts(&[]), None)
        .unwrap();

    let record = group(&backend, "vip");
    assert!(record.nodes.iter().all(|node| node.expiry == 0));
    assert_eq!(record.meta_entries[0].expiry, 0);
    assert_eq!(record.prefixes[0].expiry, 0);
    assert_eq!(record.suffixes[0].expiry, 0);
    assert_eq!(backend.check(uuid, "kit.vip", &contexts(&[])).value, "true");
}

#[test]
fn parent_modes_replace_or_accumulate_the_expiry() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    for name in ["vip", "builder"] {
        backend.create_group(name, 50, "", None).unwrap();
    }

    // Accumulate with no existing link behaves like Add.
    let before = now_unix();
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Accumulate,
            600,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    let after = now_unix();
    let record = user(&backend, USER);
    assert_eq!(record.parents.len(), 1);
    let added = record.parents[0].expiry;
    assert_expiry(added, before + 600, after + 600);

    // Add replaces the expiry instead of stacking it, keeping one link.
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Add,
            3_600,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    let replaced = user(&backend, USER).parents[0].expiry;
    assert!(replaced > added, "add must replace the timer: {replaced}");
    assert_expiry(replaced, now_unix() + 3_540, now_unix() + 3_600);

    // Accumulate stacks the duration onto the running timer, exactly like Gate's modifier:
    // the resolved expiry is `now + duration`, so the stored one grows by exactly `duration`.
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Accumulate,
            600,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    assert_eq!(user(&backend, USER).parents[0].expiry, replaced + 600);
    assert_eq!(user(&backend, USER).parents.len(), 1);

    // Set replaces the matching link as well.
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Set,
            60,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    let replaced = user(&backend, USER).parents[0].expiry;
    assert_expiry(replaced, now_unix() + 60, now_unix() + 60);
    assert_eq!(user(&backend, USER).parents.len(), 1);

    // A permanent link stays permanent under accumulate, matching `resolveExpiryWithModifier`.
    backend
        .add_parent(USER, "vip", ParentMode::Add, 0, &contexts(&[]), false, None)
        .unwrap();
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Accumulate,
            600,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    assert_eq!(user(&backend, USER).parents[0].expiry, 0);

    // A contextual link is a separate association, so the modes never touch it.
    backend
        .add_parent(
            USER,
            "builder",
            ParentMode::Add,
            1_200,
            &contexts(&[("server", "lobby")]),
            false,
            None,
        )
        .unwrap();
    let record = user(&backend, USER);
    assert_eq!(record.parents.len(), 2);
    assert_eq!(record.parents[0].expiry, 0);
    assert!(record.parents[1].expiry > 0);
}

#[test]
fn metadata_priority_round_trips_and_orders_evaluation() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();

    backend
        .set_meta(USER, "tag", "global", Some(5), 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_meta(
            USER,
            "tag",
            "lobby",
            Some(1),
            0,
            &contexts(&[("server", "lobby")]),
            None,
        )
        .unwrap();
    backend
        .set_meta(
            USER,
            "tag",
            "nether",
            Some(9),
            0,
            &contexts(&[("world", "nether")]),
            None,
        )
        .unwrap();

    let record = user(&backend, USER);
    let stored: Vec<(String, i32)> = record
        .meta_entries
        .iter()
        .map(|entry| (entry.value.clone(), entry.priority))
        .collect();
    assert_eq!(
        stored,
        vec![
            ("global".to_owned(), 5),
            ("lobby".to_owned(), 1),
            ("nether".to_owned(), 9),
        ]
    );

    // Both contextual entries match the query equally well, so the higher priority wins.
    let both = contexts(&[("server", "lobby"), ("world", "nether")]);
    let snapshot = backend.snapshot(uuid, &both);
    assert_eq!(
        snapshot.user.meta.get("tag").map(String::as_str),
        Some("nether")
    );
    let only_lobby = contexts(&[("server", "lobby")]);
    let snapshot = backend.snapshot(uuid, &only_lobby);
    assert_eq!(
        snapshot.user.meta.get("tag").map(String::as_str),
        Some("lobby")
    );
    let snapshot = backend.snapshot(uuid, &contexts(&[]));
    assert_eq!(
        snapshot.user.meta.get("tag").map(String::as_str),
        Some("global")
    );
    assert_eq!(record.meta.get("tag").map(String::as_str), Some("global"));

    // An omitted priority stores the same `0` Gate's route defaults to.
    backend
        .set_meta(
            USER,
            "tier",
            "gold",
            None,
            0,
            &contexts(&[("server", "lobby")]),
            None,
        )
        .unwrap();
    let record = user(&backend, USER);
    let tier = record
        .meta_entries
        .iter()
        .find(|entry| entry.key == "tier")
        .unwrap();
    assert_eq!(tier.priority, 0);

    // Group records expose the priority through `group_record` as well.
    backend
        .group_set_meta("vip", "rank", "gold", Some(7), 0, &contexts(&[]), None)
        .unwrap();
    let record = group(&backend, "vip");
    assert_eq!(record.meta.get("rank").map(String::as_str), Some("gold"));
    assert_eq!(record.meta_entries[0].priority, 7);
    let background = group(&backend, "default");
    assert!(background.meta_entries.is_empty());
}

#[test]
fn expired_records_are_ignored_by_check_after_a_reload() {
    let (temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    for name in ["vip", "builder"] {
        backend.create_group(name, 50, "", None).unwrap();
    }
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .group_set_permission("builder", "build.fly", true, 3_600, &contexts(&[]), None)
        .unwrap();
    backend
        .add_parent(
            USER,
            "builder",
            ParentMode::Add,
            0,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    backend
        .add_parent(
            USER,
            "vip",
            ParentMode::Add,
            3_600,
            &contexts(&[]),
            false,
            None,
        )
        .unwrap();
    backend
        .set_permission(USER, "temp.node", true, 3_600, &contexts(&[]), None)
        .unwrap();
    backend
        .set_meta(USER, "tag", "temp", Some(4), 3_600, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(USER, "&c[T] ", 10, 3_600, &contexts(&[]), None)
        .unwrap();

    // The temporary writes are live right now and their expiry survived the trip to disk.
    assert_eq!(
        backend.check(uuid, "temp.node", &contexts(&[])).value,
        "true"
    );
    assert_eq!(
        backend.check(uuid, "build.fly", &contexts(&[])).value,
        "true"
    );
    let storage = backend.storage();
    let now = now_unix();
    let mut record = storage.load_user(uuid).unwrap().unwrap();
    let vip = record
        .parents
        .iter()
        .position(|parent| parent.group == "vip")
        .unwrap();
    let builder_link = record
        .parents
        .iter()
        .position(|parent| parent.group == "builder")
        .unwrap();
    assert!(record.nodes[0].expiry > now);
    assert!(record.parents[vip].expiry > now);
    assert_eq!(
        record.parents[builder_link].expiry, 0,
        "the permanent link must stay permanent"
    );
    assert!(record.meta_entries[0].expiry > now);
    assert!(record.prefixes[0].expiry > now);
    let mut groups = storage.load_groups().unwrap();
    let builder = groups.get_mut("builder").unwrap();
    assert!(builder.nodes[0].expiry > now);

    // Rewrite every expiry into the past through the storage layer, then reload from disk.
    record.nodes[0].expiry = 1;
    record.parents[vip].expiry = 1;
    record.meta_entries[0].expiry = 1;
    record.prefixes[0].expiry = 1;
    storage.save_user(&record).unwrap();
    builder.nodes[0].expiry = 1;
    let builder = builder.clone();
    storage.save_group(&builder).unwrap();

    let reloaded = LocalBackend::new(
        JsonStorage::open(temp.path()).unwrap(),
        EngineConfig::default(),
        "tester",
    )
    .unwrap();

    assert_eq!(
        reloaded.check(uuid, "temp.node", &contexts(&[])).value,
        "undefined",
        "an expired direct node must not grant"
    );
    assert_eq!(
        reloaded.check(uuid, "kit.vip", &contexts(&[])).value,
        "undefined",
        "an expired parent link must not inherit"
    );
    assert_eq!(
        reloaded.check(uuid, "build.fly", &contexts(&[])).value,
        "undefined",
        "an expired group node must not grant"
    );
    let snapshot = reloaded.snapshot(uuid, &contexts(&[]));
    assert!(
        !snapshot.user.meta.contains_key("tag"),
        "an expired metadata entry must not apply"
    );
    // The expired user prefix loses to the seeded default group's permanent prefix.
    let default_prefix = group(&reloaded, "default")
        .prefixes
        .into_iter()
        .find(|affix| affix.expiry == 0)
        .map(|affix| affix.value)
        .unwrap_or_default();
    assert_eq!(
        snapshot.user.prefix, default_prefix,
        "an expired prefix must not apply"
    );
    assert_ne!(snapshot.user.prefix, "&c[T] ");
    assert_eq!(reloaded.users_page(10, 0, Some("vip")).total, 0);
    let members = reloaded.group_members("vip").unwrap();
    assert!(members["members"].as_array().unwrap().is_empty());
}

#[test]
fn bulk_dry_run_reports_counts_without_mutating() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend
        .set_permission(USER, "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(
            USER,
            "essentials.home",
            true,
            0,
            &contexts(&[("server", "survival")]),
            None,
        )
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();
    backend
        .group_set_permission("vip", "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();
    assert_eq!(backend.revision().revision, 7);

    let mut request = bulk("users", "update", "permission", "kit.new");
    request.constraints = vec![clause("permission", "==", "kit.old")];
    request.dry_run = true;
    let summary = backend.bulk_update(&request, None).unwrap();

    assert!(summary.dry_run);
    assert_eq!(summary.groups_changed, 0, "the users scope skips groups");
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(summary.revision, 7, "a preview keeps the current revision");
    assert_eq!(
        backend.revision().revision,
        7,
        "a preview must not bump the revision"
    );

    assert_eq!(
        node_keys(&user(&backend, USER)),
        vec!["kit.old", "essentials.home"]
    );
    assert_eq!(group(&backend, "vip").nodes[0].key, "kit.old");

    // The same request without the dry run writes, and reports the new revision.
    request.dry_run = false;
    let applied = backend.bulk_update(&request, None).unwrap();
    assert!(!applied.dry_run);
    assert_eq!(applied.users_changed, 1);
    assert_eq!(applied.nodes_affected, 1);
    assert_eq!(applied.revision, 8);
    assert_eq!(backend.revision().revision, 8);
    assert_eq!(
        node_keys(&user(&backend, USER)),
        vec!["kit.new", "essentials.home"]
    );
}

#[test]
fn bulk_update_rewrites_keys_and_contexts() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend
        .set_permission(USER, "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(
            USER,
            "essentials.home",
            true,
            0,
            &contexts(&[("server", "survival")]),
            None,
        )
        .unwrap();

    // A permission update drops the old key and installs the new one in place.
    let mut rename = bulk("users", "update", "permission", "Kit.New");
    rename.constraints = vec![clause("permission", "==", "KIT.OLD")];
    let summary = backend.bulk_update(&rename, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(summary.revision, 6);
    assert_eq!(
        node_keys(&user(&backend, USER)),
        vec!["kit.new", "essentials.home"],
        "a rename keeps the node order"
    );
    assert_eq!(backend.check(uuid, "kit.new", &contexts(&[])).value, "true");
    assert_eq!(
        backend.check(uuid, "kit.old", &contexts(&[])).value,
        "undefined"
    );

    // A `server` update rewrites the context value, keeping the rest of the node.
    let mut rewrite = bulk("users", "update", "server", "lobby");
    rewrite.constraints = vec![clause("permission", "==", "essentials.home")];
    let summary = backend.bulk_update(&rewrite, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(summary.revision, 7);
    let record = user(&backend, USER);
    let home = record
        .nodes
        .iter()
        .find(|node| node.key == "essentials.home")
        .unwrap();
    assert_eq!(
        home.contexts.get("server").map(String::as_str),
        Some("lobby")
    );
    assert_eq!(
        backend
            .check(uuid, "essentials.home", &contexts(&[("server", "lobby")]))
            .value,
        "true"
    );

    // A node the update would rewrite to the value it already holds is not a change.
    let mut idle = bulk("users", "update", "permission", "kit.new");
    idle.constraints = vec![clause("permission", "==", "kit.new")];
    let summary = backend.bulk_update(&idle, None).unwrap();
    assert_eq!(summary.users_changed, 0);
    assert_eq!(summary.nodes_affected, 0);
    assert_eq!(summary.revision, 7, "an idle run keeps the revision");
}

#[test]
fn bulk_delete_removes_the_targeted_nodes() {
    let (_temp, backend) = backend();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Notch", None, false, None)
        .unwrap();
    backend
        .set_permission(USER, "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(USER, "essentials.home", true, 0, &contexts(&[]), None)
        .unwrap();
    backend.create_group("vip", 50, "", None).unwrap();
    backend
        .group_set_permission("vip", "kit.old", true, 0, &contexts(&[]), None)
        .unwrap();

    let mut request = bulk("all", "delete", "", "");
    request.constraints = vec![clause("permission", "==", "kit.old")];
    let summary = backend.bulk_update(&request, None).unwrap();
    assert_eq!(summary.groups_changed, 1);
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 2);
    assert_eq!(summary.revision, 8, "one revision bump covers every record");

    assert_eq!(
        node_keys(&user(&backend, USER)),
        vec!["essentials.home"],
        "the unrelated node survives"
    );
    assert!(group(&backend, "vip").nodes.is_empty());
    assert_eq!(
        group(&backend, "default").nodes.len(),
        0,
        "the seeded groups keep their nodes"
    );
    assert_eq!(
        backend.check(uuid, "kit.old", &contexts(&[])).value,
        "undefined"
    );

    let logs = backend.logs(&LogFilters::default());
    let logs = logs["logs"].as_array().unwrap();
    let last = logs.first().expect("the audit log cannot be empty");
    assert_eq!(last["targetType"], "general");
    assert_eq!(last["target"], "bulkupdate");
    assert_eq!(
        last["action"],
        "BulkUpdate all delete (2 nodes across 1 groups, 1 users)"
    );
}

#[test]
fn bulk_constraints_exclude_unmatched_records() {
    let (_temp, backend) = backend();
    let lobby = Uuid::from_u64_pair(3, 4);
    let survival = Uuid::from_u64_pair(5, 6);
    for (uuid, name) in [(lobby, "Lobby"), (survival, "Survival")] {
        backend
            .ensure_user(Some(uuid), name, None, false, None)
            .unwrap();
    }
    backend
        .set_permission(
            &lobby.to_string(),
            "kit.vip",
            true,
            0,
            &contexts(&[("server", "lobby")]),
            None,
        )
        .unwrap();
    backend
        .set_permission(
            &survival.to_string(),
            "kit.vip",
            true,
            0,
            &contexts(&[("server", "survival")]),
            None,
        )
        .unwrap();

    // Both records hold `kit.vip`, so only the `server` clause separates them.
    let mut request = bulk("users", "update", "permission", "kit.pro");
    request.constraints = vec![
        clause("permission", "==", "kit.vip"),
        clause("server", "==", "lobby"),
    ];
    let summary = backend.bulk_update(&request, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(summary.revision, 7);
    assert_eq!(
        node_keys(&user(&backend, &lobby.to_string())),
        vec!["kit.pro"]
    );
    assert_eq!(
        node_keys(&user(&backend, &survival.to_string())),
        vec!["kit.vip"]
    );

    // A clause nothing satisfies leaves every record and the revision alone.
    let mut nowhere = bulk("users", "update", "permission", "kit.none");
    nowhere.constraints = vec![clause("server", "==", "creative")];
    let summary = backend.bulk_update(&nowhere, None).unwrap();
    assert_eq!(summary.groups_changed, 0);
    assert_eq!(summary.users_changed, 0);
    assert_eq!(summary.nodes_affected, 0);
    assert_eq!(summary.revision, 7);

    // `value` compares the stored grant, so a true node is not a denial.
    let mut denied = bulk("users", "update", "permission", "kit.denied");
    denied.constraints = vec![
        clause("permission", "==", "kit.pro"),
        clause("value", "==", "false"),
    ];
    let summary = backend.bulk_update(&denied, None).unwrap();
    assert_eq!(summary.users_changed, 0);
    assert_eq!(summary.revision, 7);
}

#[test]
fn bulk_where_operators_select_matching_nodes() {
    let (_temp, backend) = backend();
    let first = Uuid::from_u64_pair(7, 8);
    let second = Uuid::from_u64_pair(9, 10);
    for (uuid, name) in [(first, "First"), (second, "Second")] {
        backend
            .ensure_user(Some(uuid), name, None, false, None)
            .unwrap();
    }
    backend
        .set_permission(&first.to_string(), "kit.vip", true, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .set_permission(
            &second.to_string(),
            "kit.mvp",
            true,
            0,
            &contexts(&[]),
            None,
        )
        .unwrap();

    // `!=` keeps the nodes whose key differs.
    let mut not_equal = bulk("users", "update", "permission", "kit.other");
    not_equal.constraints = vec![clause("permission", "!=", "kit.vip")];
    let summary = backend.bulk_update(&not_equal, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(summary.nodes_affected, 1);
    assert_eq!(
        node_keys(&user(&backend, &first.to_string())),
        vec!["kit.vip"]
    );
    assert_eq!(
        node_keys(&user(&backend, &second.to_string())),
        vec!["kit.other"]
    );

    // `~~` is a glob over the key.
    let mut matches = bulk("users", "update", "permission", "kit.pro");
    matches.constraints = vec![clause("permission", "~~", "kit.v*")];
    let summary = backend.bulk_update(&matches, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(
        node_keys(&user(&backend, &first.to_string())),
        vec!["kit.pro"]
    );
    assert_eq!(
        node_keys(&user(&backend, &second.to_string())),
        vec!["kit.other"]
    );

    // `!~` is the negation of `~~`, so it selects the other record.
    let mut not_matches = bulk("users", "update", "permission", "kit.free");
    not_matches.constraints = vec![clause("permission", "!~", "kit.p*")];
    let summary = backend.bulk_update(&not_matches, None).unwrap();
    assert_eq!(summary.users_changed, 1);
    assert_eq!(
        node_keys(&user(&backend, &first.to_string())),
        vec!["kit.pro"]
    );
    assert_eq!(
        node_keys(&user(&backend, &second.to_string())),
        vec!["kit.free"]
    );
}

#[test]
fn bulk_rejects_invalid_scope_action_field_and_operator() {
    let (_temp, backend) = backend();

    let invalid_scope = bulk("worlds", "update", "permission", "kit.vip");
    let (status, code, message) = bulk_error(&backend, &invalid_scope);
    assert_eq!((status, code.as_str()), (400, "invalid_bulk_update"));
    assert_eq!(
        message,
        "invalid bulkupdate scope \"worlds\" (expected all, users, or groups)"
    );

    let invalid_action = bulk("users", "remove", "permission", "kit.vip");
    assert_eq!(
        bulk_error(&backend, &invalid_action),
        (
            400,
            "invalid_bulk_update".to_owned(),
            "invalid bulkupdate action \"remove\" (expected update or delete)".to_owned()
        )
    );

    let invalid_field = bulk("users", "update", "context", "kit.vip");
    assert_eq!(
        bulk_error(&backend, &invalid_field).2,
        "invalid bulkupdate field \"context\" (expected permission, server, or world)"
    );

    let empty_value = bulk("users", "update", "server", "   ");
    assert_eq!(
        bulk_error(&backend, &empty_value).2,
        "bulkupdate value cannot be empty for update action"
    );

    let mut invalid_clause = bulk("users", "update", "permission", "kit.vip");
    invalid_clause.constraints = vec![clause("group", "==", "vip")];
    assert_eq!(
        bulk_error(&backend, &invalid_clause).2,
        "invalid constraint field \"group\""
    );

    let mut invalid_operator = bulk("users", "update", "permission", "kit.vip");
    invalid_operator.constraints = vec![clause("permission", "=", "kit.vip")];
    assert_eq!(
        bulk_error(&backend, &invalid_operator).2,
        "invalid constraint operator \"=\" (expected ==, !=, ~~, or !~)"
    );

    // A blank scope means `all`, and a scan that matches nothing writes nothing.
    let mut blank = bulk("", "delete", "", "");
    blank.constraints = vec![clause("permission", "==", "missing")];
    let summary = backend.bulk_update(&blank, None).unwrap();
    assert_eq!(summary.nodes_affected, 0);
    assert_eq!(summary.revision, 2);

    // None of the rejections above wrote anything.
    assert_eq!(backend.revision().revision, 2);
    assert_eq!(
        backend
            .check(Uuid::parse_str(USER).unwrap(), "kit.vip", &contexts(&[]))
            .value,
        "undefined"
    );
}

#[test]
fn contextual_parent_set_preserves_global_primary_and_other_contexts() {
    let (_temp, backend) = backend();
    backend.create_group("vip", 10, "", None).unwrap();
    backend.create_group("builder", 20, "", None).unwrap();
    backend.create_group("event", 30, "", None).unwrap();
    let uid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uid), "Notch", Some("vip"), false, None)
        .unwrap();

    let survival = contexts(&[("server", "survival")]);
    let lobby = contexts(&[("server", "lobby")]);
    backend
        .add_parent(
            &uid.to_string(),
            "builder",
            ParentMode::Add,
            0,
            &survival,
            false,
            None,
        )
        .unwrap();
    backend
        .add_parent(
            &uid.to_string(),
            "event",
            ParentMode::Add,
            0,
            &lobby,
            false,
            None,
        )
        .unwrap();

    backend
        .add_parent(
            &uid.to_string(),
            "event",
            ParentMode::Set,
            0,
            &survival,
            false,
            None,
        )
        .unwrap();

    let record = user(&backend, &uid.to_string());
    assert_eq!(
        record.primary_group, "vip",
        "contextual parent set must not overwrite global primary_group"
    );
    assert!(
        record
            .parents
            .iter()
            .any(|p| p.group == "event" && p.contexts == survival)
    );
    assert!(
        !record
            .parents
            .iter()
            .any(|p| p.group == "builder" && p.contexts == survival)
    );
    assert!(
        record
            .parents
            .iter()
            .any(|p| p.group == "event" && p.contexts == lobby),
        "parents in other contexts must survive contextual parent set"
    );
}

#[test]
fn ensure_online_user_skips_audit_log_on_join_and_rename() {
    let (_temp, backend) = backend();
    let uid = Uuid::parse_str(USER).unwrap();

    let before = backend.logs(&LogFilters::default())["logs"]
        .as_array()
        .unwrap()
        .len();
    backend.ensure_online_user(uid, "Notch").unwrap();
    backend.ensure_online_user(uid, "NotchRenamed").unwrap();
    let after = backend.logs(&LogFilters::default())["logs"]
        .as_array()
        .unwrap()
        .len();

    assert_eq!(
        after, before,
        "routine join/rename must not append audit entries"
    );
    assert_eq!(user(&backend, &uid.to_string()).username, "NotchRenamed");
}

#[test]
fn audit_log_toggle_suppresses_new_entries_when_disabled() {
    let temp = tempfile::tempdir().unwrap();
    let storage = JsonStorage::open(temp.path()).unwrap();
    let cfg = EngineConfig {
        audit_log_enabled: false,
        ..EngineConfig::default()
    };
    let backend = LocalBackend::new(storage, cfg, "tester").unwrap();

    assert!(!backend.is_audit_log_enabled());
    backend.create_group("vip", 10, "", None).unwrap();
    let logs = backend.logs(&LogFilters::default());
    let entries = logs["logs"].as_array().unwrap();
    assert!(
        !entries.iter().any(|e| e["target"] == "vip"),
        "disabled audit log must not record mutations"
    );

    backend.set_audit_log_enabled(true);
    backend.create_group("mvp", 20, "", None).unwrap();
    let logs = backend.logs(&LogFilters::default());
    let entries = logs["logs"].as_array().unwrap();
    assert!(
        entries.iter().any(|e| e["target"] == "mvp"),
        "re-enabled audit log must record mutations"
    );
}

#[test]
fn cleanup_expired_removes_expired_entries_and_bumps_revision() {
    let (_temp, backend) = backend();
    let uid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uid), "Notch", None, false, None)
        .unwrap();
    backend
        .set_permission(
            &uid.to_string(),
            "temp.node",
            true,
            10,
            &contexts(&[]),
            None,
        )
        .unwrap();
    backend
        .set_permission(&uid.to_string(), "perm.node", true, 0, &contexts(&[]), None)
        .unwrap();
    backend.create_group("vip", 10, "", None).unwrap();
    backend
        .group_set_permission("vip", "vip.temp", true, 10, &contexts(&[]), None)
        .unwrap();

    let rev_before = backend.revision().revision;
    let future = now_unix() + 60;
    let cleaned = backend.cleanup_expired_at(future).unwrap();
    assert_eq!(cleaned, 2, "both the user and vip group had expired nodes");
    assert!(backend.revision().revision > rev_before);

    let u = user(&backend, &uid.to_string());
    assert_eq!(u.nodes.len(), 1);
    assert_eq!(u.nodes[0].key, "perm.node");
    assert!(group(&backend, "vip").nodes.is_empty());

    let rev_after = backend.revision().revision;
    assert_eq!(backend.cleanup_expired_at(future).unwrap(), 0);
    assert_eq!(backend.revision().revision, rev_after);
}

#[test]
fn set_prefix_and_suffix_replace_existing_entries_in_same_context() {
    let (_temp, backend) = backend();
    let uid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uid), "Notch", None, false, None)
        .unwrap();
    let survival = contexts(&[("server", "survival")]);

    backend
        .add_prefix(&uid.to_string(), "[A] ", 10, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(&uid.to_string(), "[B] ", 20, 0, &contexts(&[]), None)
        .unwrap();
    backend
        .add_prefix(&uid.to_string(), "[S] ", 15, 0, &survival, None)
        .unwrap();
    // Temporary mode=set must not silently overwrite active permanent affixes.
    assert!(
        backend
            .set_prefix(&uid.to_string(), "[Tmp] ", 5, 3600, &contexts(&[]), None)
            .is_err()
    );
    // Permanent mode=set replaces permanent affixes in the same context.
    backend
        .set_prefix(&uid.to_string(), "[New] ", 5, 0, &contexts(&[]), None)
        .unwrap();

    let u = user(&backend, &uid.to_string());
    let global_prefixes: Vec<&str> = u
        .prefixes
        .iter()
        .filter(|p| p.contexts.is_empty())
        .map(|p| p.value.as_str())
        .collect();
    assert_eq!(global_prefixes, vec!["[New] "]);
    assert!(
        u.prefixes
            .iter()
            .any(|p| p.value == "[S] " && p.contexts == survival)
    );

    backend
        .add_suffix(&uid.to_string(), " (1)", 10, 0, &contexts(&[]), None)
        .unwrap();
    assert!(
        backend
            .set_suffix(&uid.to_string(), " (Tmp)", 20, 3600, &contexts(&[]), None)
            .is_err()
    );
    backend
        .set_suffix(&uid.to_string(), " (2)", 20, 0, &contexts(&[]), None)
        .unwrap();
    let u = user(&backend, &uid.to_string());
    assert_eq!(u.suffixes.len(), 1);
    assert_eq!(u.suffixes[0].value, " (2)");
}

#[test]
fn import_bundle_replace_preserves_configured_default_group() {
    let temp = tempfile::tempdir().unwrap();
    let storage = JsonStorage::open(temp.path()).unwrap();
    let cfg = EngineConfig {
        default_group: "member".to_owned(),
        ..EngineConfig::default()
    };
    let backend = LocalBackend::new(storage, cfg, "tester").unwrap();

    backend.create_group("member", 5, "Member", None).unwrap();
    backend.create_group("legacy", 1, "", None).unwrap();

    let mut bundle = stonyperms_core::local::ExportBundle::new(now_unix(), "tester");
    bundle.groups.push(Group::new("vip", 50));

    let summary = backend.import_bundle(&bundle, true, Some("admin")).unwrap();
    assert_eq!(summary.groups, 1);
    assert!(
        backend.group_record("member").is_ok(),
        "configured default_group must survive replace"
    );
    assert!(backend.group_record("vip").is_ok());
    assert!(
        backend.group_record("legacy").is_err(),
        "unlisted non-default group must be deleted"
    );
    assert!(
        backend.logs(&LogFilters::default())["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"]
                .as_str()
                .unwrap_or("")
                .starts_with("Imported 1 groups")),
        "import audit entry must be visible immediately after import_bundle"
    );
}
