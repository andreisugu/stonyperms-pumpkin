//! Portable StonyPermsWeb editor/tree sessions for standalone mode.
//!
//! Covers the canonical `sp1_` conformance code, snapshot round-tripping between two
//! local stores, delta/deletion handling, and portable tree payloads.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use stonyperms_core::Error;
use stonyperms_core::local::backend::{LocalBackend, LogFilters};
use stonyperms_core::local::engine::EngineConfig;
use stonyperms_core::local::model::{Group, Track, User};
use stonyperms_core::local::storage::JsonStorage;
use uuid::Uuid;

const USER: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";

fn backend() -> (tempfile::TempDir, LocalBackend) {
    let temp = tempfile::tempdir().unwrap();
    let storage = JsonStorage::new(temp.path()).unwrap();
    let backend = LocalBackend::new(storage, EngineConfig::default(), "tester").unwrap();
    (temp, backend)
}

fn spec_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/conformance")
}

fn group(backend: &LocalBackend, name: &str) -> Group {
    serde_json::from_value(backend.group_record(name).unwrap().group).unwrap()
}

fn track(backend: &LocalBackend, name: &str) -> Track {
    serde_json::from_value(backend.track_record(name).unwrap().track).unwrap()
}

fn user(backend: &LocalBackend, id: &str) -> User {
    serde_json::from_value(backend.user_record(id).unwrap().user).unwrap()
}

fn api_code(error: Error) -> String {
    match error {
        Error::Api { code, .. } => code,
        other => panic!("expected API error, got {other:?}"),
    }
}

fn base64url_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from);
        let b2 = chunk.get(2).copied().map(u32::from);
        out.push(char::from(ALPHABET[(b0 >> 2) as usize]));
        out.push(char::from(
            ALPHABET[((((b0 & 3) << 4) | (b1.unwrap_or(0) >> 4)) & 0x3f) as usize],
        ));
        if b1.is_some() {
            out.push(char::from(
                ALPHABET
                    [((((b1.unwrap_or(0) & 0x0f) << 2) | (b2.unwrap_or(0) >> 6)) & 0x3f) as usize],
            ));
        }
        if b2.is_some() {
            out.push(char::from(ALPHABET[(b2.unwrap_or(0) & 0x3f) as usize]));
        }
    }
    out
}

fn base64url_decode(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut accumulator = 0u32;
    let mut bits = 0u8;
    for byte in input.trim_end_matches('=').bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => panic!("invalid base64url byte"),
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    out
}

fn portable_code(prefix: &str, payload: &Value) -> String {
    let raw = serde_json::to_vec(payload).unwrap();
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&raw).unwrap();
    let compressed = encoder.finish().unwrap();
    format!("{prefix}{}", base64url_encode(&compressed))
}

fn decode_portable(code: &str) -> Value {
    let encoded = code
        .strip_prefix("sp1_")
        .or_else(|| code.strip_prefix("sp2_"))
        .expect("portable prefix");
    let compressed = base64url_decode(encoded);
    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut raw = Vec::new();
    decoder.read_to_end(&mut raw).unwrap();
    serde_json::from_slice(&raw).unwrap()
}

#[test]
fn canonical_portable_code_applies_to_the_standalone_store() {
    let (_temp, backend) = backend();
    let code = std::fs::read_to_string(spec_dir().join("portable_code.txt")).unwrap();
    let expected: Value =
        serde_json::from_str(&std::fs::read_to_string(spec_dir().join("expected.json")).unwrap())
            .unwrap();

    let response = backend
        .apply_editor_code(code.trim(), Some("conformance"))
        .unwrap();
    assert_eq!(response.body["applied"], true);
    assert_eq!(response.body["revision"], response.revision);
    assert!(response.body["groupsUpdated"].as_u64().unwrap() > 0);

    let expected_group = expected["portableApply"]["expectedGroup"].as_str().unwrap();
    let builder = group(&backend, expected_group);
    assert_eq!(
        i64::from(builder.weight),
        expected["portableApply"]["expectedGroupWeight"]
            .as_i64()
            .unwrap()
    );
    let ranks = track(&backend, "ranks");
    let expected_groups: Vec<String> = expected["portableApply"]["expectedTrackGroups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ranks.groups, expected_groups);
    assert_eq!(
        backend.groups()["groups"].as_array().unwrap().len() as u64,
        expected["portableApply"]["expectedGroupsCount"]
            .as_u64()
            .unwrap()
    );

    let logs = backend.logs(&LogFilters::default());
    let entries = logs["logs"].as_array().unwrap();
    assert!(
        entries[0]["action"]
            .as_str()
            .unwrap()
            .starts_with("Applied web edits")
    );
    assert_eq!(entries[0]["target"], "web-editor");
    assert_eq!(entries[0]["actor"], "conformance");

    // Applying the same payload again is a no-op and does not bump the revision.
    let revision = backend.revision().revision;
    let again = backend
        .apply_editor_code(code.trim(), Some("conformance"))
        .unwrap();
    assert_eq!(again.revision, revision);
    assert_eq!(again.body["groupsUpdated"], 0);
    assert_eq!(again.body["tracksUpdated"], 0);
    assert_eq!(again.body["usersUpdated"], 0);
    assert_eq!(
        backend.logs(&LogFilters::default())["logs"]
            .as_array()
            .unwrap()
            .len(),
        entries.len()
    );
}

#[test]
fn editor_session_url_round_trips_a_standalone_snapshot() {
    let (_temp_a, source) = backend();
    source
        .create_group("builder", 30, "&bBuilder", Some("tester"))
        .unwrap();
    let uuid = Uuid::parse_str(USER).unwrap();
    source
        .ensure_user(Some(uuid), "Alice", None, false, Some("tester"))
        .unwrap();
    source
        .set_permission(USER, "build.use", true, 0, &BTreeMap::new(), Some("tester"))
        .unwrap();

    let session = source
        .create_editor_session(
            &json!({
                "actor": "Console",
                "commandAlias": "sp",
                "targetType": "group",
                "target": "builder"
            }),
            Some("Console"),
            "https://web.example.com/",
        )
        .unwrap();
    assert!(!session.live_save);
    assert_eq!(session.count, 0);
    assert!(!session.token.is_empty());
    assert!(
        session
            .url
            .starts_with("https://web.example.com/editor?target=group%3Abuilder#data=sp1_")
    );
    let code = session.url.split_once("#data=").unwrap().1;
    let payload = decode_portable(code);
    assert_eq!(payload["metadata"]["revision"], source.revision().revision);
    assert_eq!(payload["metadata"]["actor"], "Console");
    assert!(payload["metadata"].get("uploadedBy").is_none());
    assert_eq!(payload["metadata"]["commandAlias"], "sp");
    assert_eq!(payload["metadata"]["defaultGroup"], "default");
    assert!(payload["knownPermissions"].is_array());
    assert!(payload["potentialContexts"].is_object());
    assert!(
        payload["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "builder")
    );

    let (_temp_b, target) = backend();
    let applied = target.apply_editor_code(code, Some("Console")).unwrap();
    assert_eq!(applied.body["applied"], true);
    assert_eq!(group(&target, "builder").weight, 30);
    assert_eq!(group(&target, "builder").display_name, "&bBuilder");
    assert_eq!(user(&target, USER).username, "Alice");
    assert_eq!(user(&target, USER).nodes[0].key, "build.use");
}

#[test]
fn portable_delta_deletes_records_and_refuses_the_default_group() {
    let (_temp, backend) = backend();
    let delta = portable_code(
        "sp2_",
        &json!({
            "groups": [],
            "tracks": [],
            "users": [],
            "deletedGroups": ["admin"],
            "deletedTracks": ["ranks"],
            "deletedUsers": [USER]
        }),
    );
    let response = backend.apply_editor_code(&delta, Some("Console")).unwrap();
    assert_eq!(response.body["groupsDeleted"], 1);
    assert_eq!(response.body["tracksDeleted"], 1);
    assert_eq!(response.body["usersDeleted"], 0);
    assert!(backend.group_record("admin").is_err());
    assert!(backend.track_record("ranks").is_err());

    let delete_default = portable_code(
        "sp2_",
        &json!({
            "groups": [],
            "tracks": [],
            "users": [],
            "deletedGroups": ["default"]
        }),
    );
    assert_eq!(
        api_code(
            backend
                .apply_editor_code(&delete_default, None)
                .unwrap_err()
        ),
        "cannot_delete_default"
    );
}

#[test]
fn portable_tree_session_evaluates_for_a_player_and_filters_by_root() {
    let (_temp, backend) = backend();
    backend.create_group("vip", 50, "", Some("tester")).unwrap();
    backend
        .group_set_permission("vip", "kit.vip", true, 0, &BTreeMap::new(), Some("tester"))
        .unwrap();
    let uuid = Uuid::parse_str(USER).unwrap();
    backend
        .ensure_user(Some(uuid), "Alice", Some("vip"), false, Some("tester"))
        .unwrap();

    let session = backend
        .create_tree_session(
            &json!({
                "actor": "Console",
                "commandAlias": "stonyperms",
                "root": "kit",
                "player": "Alice",
                "extraPermissions": ["stonyperms-pumpkin:admin"]
            }),
            Some("Console"),
            "https://web.example.com",
        )
        .unwrap();
    assert!(!session.live_save);
    assert!(
        session
            .url
            .starts_with("https://web.example.com/tree#data=sp1_")
    );
    assert_eq!(session.count, 1);
    let payload = decode_portable(session.url.split_once("#data=").unwrap().1);
    assert_eq!(payload["metadata"]["targetUsername"], "Alice");
    assert_eq!(payload["metadata"]["targetUuid"], USER);
    assert_eq!(payload["metadata"]["root"], "kit");
    assert_eq!(payload["permissions"], json!(["kit.vip"]));
    assert_eq!(payload["results"]["kit.vip"], "true");
}

#[test]
fn portable_editor_rejects_bad_codes_and_invalid_payloads() {
    let (_temp, backend) = backend();
    assert_eq!(
        api_code(backend.apply_editor_code("sp1_", None).unwrap_err()),
        "invalid_code"
    );
    assert_eq!(
        api_code(backend.apply_editor_code("nope", None).unwrap_err()),
        "invalid_code"
    );
    assert_eq!(
        api_code(backend.apply_editor_code("sp1_!!!!", None).unwrap_err()),
        "invalid_apply_code"
    );

    let bad_context = portable_code(
        "sp1_",
        &json!({
            "groups": [{
                "name": "vip",
                "weight": 10,
                "nodes": [{"key": "kit.vip", "value": true, "contexts": {"bad key": "x"}}]
            }],
            "tracks": [],
            "users": []
        }),
    );
    assert_eq!(
        api_code(backend.apply_editor_code(&bad_context, None).unwrap_err()),
        "invalid_editor_payload"
    );
    assert!(backend.group_record("vip").is_err());

    let unknown_track_group = portable_code(
        "sp1_",
        &json!({
            "groups": [],
            "tracks": [{"name": "ranks", "groups": ["missing"]}],
            "users": []
        }),
    );
    assert_eq!(
        api_code(
            backend
                .apply_editor_code(&unknown_track_group, None)
                .unwrap_err()
        ),
        "invalid_editor_payload"
    );
}
