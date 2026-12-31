//! The read-only inter-plugin IPC surface.
//!
//! Another plugin addresses this one by id through `send-ipc-message` and awaits the reply, which
//! the host routes into `Plugin::handle_ipc_message`. The wire is JSON in and JSON out, versioned
//! in both directions:
//!
//! ```json
//! { "v": 1, "op": "check", "uuid": "069a79f4-...", "permission": "build.use" }
//! ```
//!
//! Three properties are deliberate:
//!
//! - **Read-only.** No operation writes. The surface exists so a caller can read what a permission
//!   check would answer; a mutating operation would need its own argument about consent.
//! - **No I/O.** The sender is blocked on the reply, so every operation answers from state the
//!   runtime already holds. `fetchSnapshot` therefore reports the copy the adapter has and its age
//!   rather than waiting on Gate.
//! - **Allowlisted.** `ipc.allowed_plugins` names the plugin ids that may call, and it is empty by
//!   default: a snapshot carries every resolved permission, so enabling the surface is a
//!   deliberate act of naming who reads it.
//!
//! [`handle`] takes the sender and raw bytes and returns raw bytes, so the whole surface is
//! testable without the host; the `Plugin` impl is a thin adapter over it.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::runtime::Runtime;

/// Protocol version this build speaks, in both directions.
pub(crate) const VERSION: u64 = 1;

/// Frame answered when a `serde_json::Value` somehow cannot be encoded.
///
/// Serializing a `Value` cannot fail in practice, but a panic is not an option and neither is an
/// empty reply, so the caller at least gets a well-formed refusal.
const INTERNAL: &[u8] = br#"{"v":1,"ok":false,"error":{"code":"internal","message":"the response could not be encoded"},"revision":0}"#;

/// Answers one IPC message from `sender`.
///
/// Authorisation is settled before the body is parsed: a caller that is not named in
/// `ipc.allowed_plugins` gets `forbidden`, whatever it sent, and an empty list refuses everyone.
/// Every answer, including a refusal, carries the current revision, so a caller can detect change
/// without asking a second question.
#[must_use]
pub(crate) fn handle(runtime: &Runtime, sender: &str, body: &[u8]) -> Vec<u8> {
    let revision = runtime.status().revision;
    let config = runtime.config();
    let ipc = &config.ipc;
    let outcome = if ipc.allows(sender) {
        respond(runtime, body)
    } else {
        Err(Failure::forbidden(sender, ipc.allowed_plugins.is_empty()))
    };
    encode(outcome, revision)
}

/// Decoded request.
///
/// Unknown fields are ignored, which is what lets a caller written against a newer protocol talk
/// to this server without failing.
#[derive(Debug, Deserialize)]
struct Request {
    /// Protocol version. Read as a `Value` so a wrong version is reported as a version problem
    /// rather than as a broken body.
    v: Option<Value>,
    /// Operation name.
    op: Option<String>,
    /// Subject UUID, for the subject-scoped operations.
    uuid: Option<String>,
    /// Permission node, for `check`.
    permission: Option<String>,
    /// Group name, for `inGroup`.
    group: Option<String>,
    /// Metadata key, for `meta`.
    key: Option<String>,
    /// Contexts the caller wants the answer resolved with.
    contexts: Option<BTreeMap<String, String>>,
}

impl Request {
    /// Contexts to resolve with: the adapter's operator defaults, overlaid with the caller's.
    ///
    /// Starting from the operator defaults keeps `server` and every `chat.contexts` entry present,
    /// exactly as they are for a permission check, so a caller adds only what the adapter cannot
    /// know — in practice `world`. Keys are lowercased and blanks dropped, the same normalisation
    /// the API client applies to the contexts it sends Gate.
    fn contexts(&self, runtime: &Runtime) -> BTreeMap<String, String> {
        let mut contexts = runtime.operator_contexts();
        if let Some(extra) = &self.contexts {
            contexts.extend(stonyperms_core::context::normalize(extra.clone()));
        }
        contexts
    }

    /// Parses the subject UUID.
    fn uuid(&self) -> Result<Uuid, Failure> {
        let raw = field(self.uuid.as_ref(), "uuid")?;
        Uuid::parse_str(raw).map_err(|error| {
            Failure::invalid_body(format!("`uuid` is not a UUID ({raw}): {error}"))
        })
    }
}

/// Returns a required string field, naming it when it is missing or blank.
fn field<'a>(value: Option<&'a String>, name: &str) -> Result<&'a str, Failure> {
    value
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            Failure::invalid_body(format!("this operation needs a non-empty `{name}` string"))
        })
}

/// Why a request could not be answered.
struct Failure {
    /// Machine-readable code, stable for as long as `v` is `1`.
    code: &'static str,
    /// Detail for the caller's operator: names the offending field, op, or version.
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid_body(message: impl Into<String>) -> Self {
        Self::new("invalid_body", message)
    }

    fn unsupported_version(sent: &Value) -> Self {
        Self::new(
            "unsupported_version",
            format!("`v` is {sent} and this adapter speaks v {VERSION}"),
        )
    }

    fn unknown_op(op: &str) -> Self {
        Self::new("unknown_op", format!("no operation is named '{op}'"))
    }

    fn unavailable(uuid: Uuid) -> Self {
        Self::new(
            "unavailable",
            format!(
                "no snapshot is available for {uuid}: the subject has not been refreshed yet, or \
                 the cached copy outlived its stale grace window"
            ),
        )
    }

    fn forbidden(sender: &str, list_is_empty: bool) -> Self {
        let message = if list_is_empty {
            format!(
                "plugin '{sender}' is not allowed to read StonyPerms: ipc.allowed_plugins is \
                 empty, so every caller is refused"
            )
        } else {
            format!("plugin '{sender}' is not listed in ipc.allowed_plugins")
        };
        Self::new("forbidden", message)
    }
}

/// Parses one message and dispatches it to its operation.
fn respond(runtime: &Runtime, body: &[u8]) -> Result<Value, Failure> {
    let parsed: Value = serde_json::from_slice(body)
        .map_err(|error| Failure::invalid_body(format!("the body is not JSON: {error}")))?;
    if !parsed.is_object() {
        return Err(Failure::invalid_body("the body must be a JSON object"));
    }
    let request: Request = serde_json::from_value(parsed).map_err(|error| {
        Failure::invalid_body(format!(
            "the body does not match the request shape: {error}"
        ))
    })?;
    match &request.v {
        Some(Value::Number(version)) if version.as_u64() == Some(VERSION) => {}
        Some(version) => return Err(Failure::unsupported_version(version)),
        None => {
            return Err(Failure::invalid_body(format!(
                "`v` is required and this adapter speaks v {VERSION}"
            )));
        }
    }
    let op = field(request.op.as_ref(), "op")?;
    let contexts = request.contexts(runtime);
    match op {
        "check" => check(runtime, &request, &contexts),
        "snapshot" => snapshot(runtime, &request, &contexts),
        "primaryGroup" => primary_group(runtime, &request, &contexts),
        "groups" => groups(runtime, &request, &contexts),
        "inGroup" => in_group(runtime, &request, &contexts),
        "prefix" => prefix(runtime, &request, &contexts),
        "suffix" => suffix(runtime, &request, &contexts),
        "meta" => meta(runtime, &request, &contexts),
        "allMeta" => all_meta(runtime, &request, &contexts),
        "fetchSnapshot" => fetch_snapshot(runtime, &request, &contexts),
        other => Err(Failure::unknown_op(other)),
    }
}

/// Encodes one outcome into the response envelope.
fn encode(outcome: Result<Value, Failure>, revision: u64) -> Vec<u8> {
    let envelope = match outcome {
        Ok(result) => json!({
            "v": VERSION,
            "ok": true,
            "result": result,
            "revision": revision,
        }),
        Err(failure) => json!({
            "v": VERSION,
            "ok": false,
            "error": { "code": failure.code, "message": failure.message },
            "revision": revision,
        }),
    };
    serde_json::to_vec(&envelope).unwrap_or_else(|_| INTERNAL.to_vec())
}

/// Resolves the subject's usable snapshot, or refuses with `unavailable`.
///
/// Every subject-scoped operation goes through here, so `primaryGroup`, `groups`, `inGroup`,
/// `prefix`, `suffix`, `meta`, and `allMeta` are views of exactly the snapshot `check` resolves
/// against.
fn subject(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<stonyperms_core::Snapshot, Failure> {
    let uuid = request.uuid()?;
    runtime
        .usable_snapshot(uuid, contexts)
        .ok_or_else(|| Failure::unavailable(uuid))
}

/// `check`: the tri-state value and source a permission check reports.
fn check(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let uuid = request.uuid()?;
    let permission = field(request.permission.as_ref(), "permission")?;
    let decision = runtime.check_cached(uuid, permission, contexts);
    Ok(json!({
        "value": decision.value.wire(),
        "source": decision.source,
    }))
}

/// `snapshot`: the whole resolved snapshot, plus the contexts it was resolved with.
fn snapshot(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "snapshot": resolved, "contexts": contexts }))
}

/// `primaryGroup`: the resolved primary group name.
fn primary_group(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "primaryGroup": resolved.user.primary_group }))
}

/// `groups`: the resolved groups in descending weight order, as `getGroups` returns them.
fn groups(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    let names: Vec<&str> = resolved
        .groups
        .iter()
        .map(|group| group.name.as_str())
        .collect();
    Ok(json!({ "groups": names }))
}

/// `inGroup`: whether the group is one of the subject's resolved groups.
fn in_group(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let group = field(request.group.as_ref(), "group")?;
    let resolved = subject(runtime, request, contexts)?;
    let member = resolved.user.primary_group.eq_ignore_ascii_case(group)
        || resolved
            .groups
            .iter()
            .any(|entry| entry.name.eq_ignore_ascii_case(group));
    Ok(json!({ "group": group, "inGroup": member }))
}

/// `prefix`: the resolved prefix, the same string chat formatting uses.
fn prefix(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "prefix": resolved.user.prefix }))
}

/// `suffix`: the resolved suffix, the same string chat formatting uses.
fn suffix(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "suffix": resolved.user.suffix }))
}

/// `meta`: one resolved metadata value, or `null` when the key has none.
fn meta(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let key = field(request.key.as_ref(), "key")?;
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "key": key, "value": resolved.user.meta.get(key) }))
}

/// `allMeta`: the whole resolved metadata map.
fn all_meta(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let resolved = subject(runtime, request, contexts)?;
    Ok(json!({ "meta": resolved.user.meta }))
}

/// `fetchSnapshot`: the newest copy the adapter holds, and how current it is.
///
/// The reply cannot wait for Gate, so this is not a refresh: `fresh` and `ageSeconds` tell the
/// caller whether the copy is inside its TTL, and the next polling cycle replaces it. In
/// standalone mode the local engine answers, which is current by construction.
fn fetch_snapshot(
    runtime: &Runtime,
    request: &Request,
    contexts: &BTreeMap<String, String>,
) -> Result<Value, Failure> {
    let uuid = request.uuid()?;
    let newest = runtime
        .newest_snapshot(uuid, contexts)
        .ok_or_else(|| Failure::unavailable(uuid))?;
    Ok(json!({
        "snapshot": newest.snapshot,
        "contexts": contexts,
        "fresh": newest.fresh,
        "ageSeconds": newest.age_seconds,
    }))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::runtime::Runtime;
    use stonyperms_core::config::Mode;
    use stonyperms_core::{Config, ParentMode};

    /// Plugin id the tests speak as.
    const SENDER: &str = "stonyperms-web";
    /// Permission granted on the `vip` group.
    const GROUP_NODE: &str = "kit.use";
    /// Permission granted directly on the user.
    const USER_NODE: &str = "user.own";

    /// Polls a future to completion. The standalone dispatch never awaits anything, so the first
    /// poll is always ready.
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match future.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => unreachable!("the local backend never pends"),
        }
    }

    /// A standalone runtime over a real JSON store, plus the IPC allowlist under test.
    struct Fixture {
        runtime: Runtime,
        directory: PathBuf,
        uuid: Uuid,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.directory).ok();
        }
    }

    fn config(allowed: &[&str]) -> Config {
        let mut config = Config::with_defaults();
        config.mode = Mode::Standalone;
        config.ipc.allowed_plugins = allowed.iter().map(|name| (*name).to_owned()).collect();
        config
    }

    impl Fixture {
        /// Opens an empty store. Nothing is written, so the subject only has the defaults.
        fn empty(allowed: &[&str]) -> Self {
            let directory = std::env::temp_dir().join(format!("stonyperms-ipc-{}", Uuid::new_v4()));
            let runtime = Runtime::standalone(config(allowed), directory.clone());
            assert!(
                runtime.is_ok(),
                "standalone runtime failed: {:?}",
                runtime.as_ref().err()
            );
            let Ok(runtime) = runtime else {
                unreachable!("the runtime was just asserted to open")
            };
            Self {
                runtime,
                directory,
                uuid: Uuid::from_u64_pair(0x069a_79f4, 0x1234_5678),
            }
        }

        /// Opens a store and fills it through the write dispatch the command surface uses: two
        /// groups, the subject in both with `vip` primary, a group node, a user node, one metadata
        /// entry, and a prefix and suffix.
        fn seeded(allowed: &[&str]) -> Self {
            let fixture = Self::empty(allowed);
            let runtime = &fixture.runtime;
            let id = fixture.uuid.to_string();
            let contexts = BTreeMap::new();
            let actor = Some("tests");
            for (name, weight, display) in [("vip", 50, "VIP"), ("builder", 10, "")] {
                let created = block_on(runtime.create_group(name, weight, display, actor));
                assert!(
                    created.is_ok(),
                    "creating {name} failed: {:?}",
                    created.as_ref().err()
                );
            }
            for group in ["vip", "builder"] {
                let added = block_on(runtime.add_parent(
                    &id,
                    group,
                    ParentMode::Accumulate,
                    0,
                    &contexts,
                    false,
                    actor,
                ));
                assert!(
                    added.is_ok(),
                    "adding {group} failed: {:?}",
                    added.as_ref().err()
                );
            }
            let primary = block_on(runtime.set_primary_group(&id, "vip", actor));
            assert!(
                primary.is_ok(),
                "setting the primary group failed: {:?}",
                primary.as_ref().err()
            );
            let node = block_on(
                runtime.group_set_permission("vip", GROUP_NODE, true, 0, &contexts, actor),
            );
            assert!(node.is_ok(), "group node failed: {:?}", node.as_ref().err());
            let owned = block_on(runtime.set_permission(&id, USER_NODE, true, 0, &contexts, actor));
            assert!(
                owned.is_ok(),
                "user node failed: {:?}",
                owned.as_ref().err()
            );
            let meta = block_on(runtime.set_meta(&id, "rank", "gold", None, 0, &contexts, actor));
            assert!(meta.is_ok(), "metadata failed: {:?}", meta.as_ref().err());
            let prefix =
                block_on(runtime.group_add_prefix("vip", "[VIP] ", 10, 0, &contexts, actor));
            assert!(
                prefix.is_ok(),
                "group prefix failed: {:?}",
                prefix.as_ref().err()
            );
            let suffix =
                block_on(runtime.group_add_suffix("vip", " [VIP]", 10, 0, &contexts, actor));
            assert!(
                suffix.is_ok(),
                "group suffix failed: {:?}",
                suffix.as_ref().err()
            );
            fixture
        }

        /// Contexts the IPC surface resolves with when a caller sends none.
        fn contexts(&self) -> BTreeMap<String, String> {
            self.runtime.operator_contexts()
        }

        /// Sends one request as [`SENDER`] and decodes the reply.
        fn ask(&self, request: Value) -> Value {
            ask(&self.runtime, SENDER, &request)
        }

        /// Sends one request as [`SENDER`] and expects success, returning `result`.
        fn result(&self, request: Value) -> Value {
            let response = self.ask(request);
            assert_eq!(response["ok"], true, "expected success: {response}");
            response["result"].clone()
        }

        /// Sends one request as [`SENDER`] and expects the given error code.
        fn error(&self, request: Value, code: &str) -> Value {
            let response = self.ask(request);
            assert_eq!(response["ok"], false, "expected a refusal: {response}");
            assert_eq!(response["error"]["code"], code, "wrong code: {response}");
            assert!(
                response["error"]["message"].is_string(),
                "a refusal must carry a message: {response}"
            );
            response
        }
    }

    /// Sends `request` from `sender` and decodes the reply.
    fn ask(runtime: &Runtime, sender: &str, request: &Value) -> Value {
        let body = serde_json::to_vec(request).unwrap_or_default();
        let reply = handle(runtime, sender, &body);
        let decoded: Value = serde_json::from_slice(&reply).unwrap_or(Value::Null);
        assert!(
            decoded.is_object(),
            "the reply must be JSON: {}",
            String::from_utf8_lossy(&reply)
        );
        decoded
    }

    /// A subject-scoped request body.
    fn subject_request(op: &str, uuid: Uuid) -> Value {
        json!({ "v": 1, "op": op, "uuid": uuid.to_string() })
    }

    #[test]
    fn an_allowed_sender_reaches_an_operation() {
        let fixture = Fixture::seeded(&["someone-else", SENDER]);
        let result = fixture.result(json!({
            "v": 1,
            "op": "check",
            "uuid": fixture.uuid.to_string(),
            "permission": GROUP_NODE,
        }));
        assert_eq!(result["value"], "true");
        assert_eq!(result["source"], "group:vip");
    }

    #[test]
    fn an_unlisted_sender_is_refused_by_name() {
        let fixture = Fixture::seeded(&["someone-else"]);
        let response = fixture.error(subject_request("check", fixture.uuid), "forbidden");
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains(SENDER),
            "the refusal must name the sender: {message}"
        );
    }

    #[test]
    fn an_empty_allowlist_refuses_every_caller() {
        let fixture = Fixture::seeded(&[]);
        for sender in ["stonyperms-web", "stonyperms-java"] {
            let response = ask(
                &fixture.runtime,
                sender,
                &subject_request("snapshot", fixture.uuid),
            );
            assert_eq!(response["ok"], false, "nothing may be served: {response}");
            assert_eq!(response["error"]["code"], "forbidden");
            let message = response["error"]["message"].as_str().unwrap_or_default();
            assert!(
                message.contains(sender),
                "the refusal must name {sender}: {message}"
            );
            assert!(
                message.contains("empty"),
                "an empty allowlist must be said out loud: {message}"
            );
        }
    }

    #[test]
    fn an_unknown_operation_is_named() {
        let fixture = Fixture::seeded(&[SENDER]);
        let response = fixture.error(subject_request("explode", fixture.uuid), "unknown_op");
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("explode"),
            "the refusal must name the operation: {message}"
        );
    }

    #[test]
    fn a_wrong_protocol_version_is_refused() {
        let fixture = Fixture::seeded(&[SENDER]);
        for version in [json!(2), json!(0), json!("1"), json!(1.5)] {
            let response = fixture.error(
                json!({ "v": version, "op": "check", "uuid": fixture.uuid.to_string() }),
                "unsupported_version",
            );
            let message = response["error"]["message"].as_str().unwrap_or_default();
            assert!(
                message.contains('1'),
                "the refusal must name the version spoken: {message}"
            );
        }
        // A missing version is a broken frame, not an old one.
        fixture.error(json!({ "op": "check" }), "invalid_body");
    }

    #[test]
    fn a_malformed_body_is_refused() {
        let fixture = Fixture::seeded(&[SENDER]);
        for body in [
            &b""[..],
            b"not json",
            b"[]",
            b"\"check\"",
            b"{\"v\": 1, \"op\": 7}",
            b"{\"v\": 1}",
        ] {
            let reply = handle(&fixture.runtime, SENDER, body);
            let decoded: Value = serde_json::from_slice(&reply).unwrap_or(Value::Null);
            assert_eq!(
                decoded["error"]["code"],
                "invalid_body",
                "{} must be refused: {}",
                String::from_utf8_lossy(body),
                String::from_utf8_lossy(&reply)
            );
        }
    }

    #[test]
    fn unknown_extra_fields_are_ignored() {
        let fixture = Fixture::seeded(&[SENDER]);
        let result = fixture.result(json!({
            "v": 1,
            "op": "check",
            "uuid": fixture.uuid.to_string(),
            "permission": GROUP_NODE,
            "trace": true,
            "future": { "nested": ["shape"] },
        }));
        assert_eq!(result["value"], "true");
    }

    #[test]
    fn a_missing_argument_is_refused() {
        let fixture = Fixture::seeded(&[SENDER]);
        fixture.error(json!({ "v": 1, "op": "check" }), "invalid_body");
        fixture.error(
            json!({ "v": 1, "op": "check", "uuid": fixture.uuid.to_string() }),
            "invalid_body",
        );
        fixture.error(
            json!({ "v": 1, "op": "inGroup", "uuid": fixture.uuid.to_string() }),
            "invalid_body",
        );
        fixture.error(
            json!({ "v": 1, "op": "meta", "uuid": fixture.uuid.to_string() }),
            "invalid_body",
        );
        fixture.error(
            json!({ "v": 1, "op": "check", "uuid": "not-a-uuid", "permission": GROUP_NODE }),
            "invalid_body",
        );
    }

    /// Every read-only operation must agree with the path the command surface uses, because a
    /// caller should not be able to get one answer over IPC and a different one from `/stonyperms`.
    #[test]
    fn every_operation_answers_the_same_as_its_command_path() {
        let fixture = Fixture::seeded(&[SENDER]);
        let contexts = fixture.contexts();
        let uuid = fixture.uuid;
        let id = uuid.to_string();

        // The permission-check event and `/stonyperms check` both resolve through this runtime.
        let event_decision = fixture.runtime.check_cached(uuid, GROUP_NODE, &contexts);
        let checked = fixture.result(json!({
            "v": 1, "op": "check", "uuid": uuid.to_string(), "permission": GROUP_NODE,
        }));
        assert_eq!(checked["value"], event_decision.value.wire());
        assert_eq!(checked["source"], event_decision.source);

        let authoritative = block_on(
            fixture
                .runtime
                .check_authoritative(uuid, GROUP_NODE, &contexts),
        );
        assert!(
            authoritative.is_ok(),
            "the command-path check failed: {:?}",
            authoritative.as_ref().err()
        );
        let Ok(authoritative) = authoritative else {
            return;
        };
        assert_eq!(checked["value"], authoritative.value);
        assert_eq!(checked["source"], authoritative.source);

        // Chat and the player list read the affixes through `cached_affixes`.
        let (prefix, suffix) = fixture
            .runtime
            .cached_affixes(uuid, &contexts)
            .unwrap_or_default();
        assert_eq!(prefix, "[VIP] ", "the seeded prefix must resolve");
        assert_eq!(suffix, " [VIP]", "the resolved suffix must match");
        assert_eq!(
            fixture.result(subject_request("prefix", uuid))["prefix"],
            prefix
        );
        assert_eq!(
            fixture.result(subject_request("suffix", uuid))["suffix"],
            suffix
        );

        // `/stonyperms user <id> info` reads the stored record; the resolved answers must match it.
        let record = block_on(fixture.runtime.user(&id));
        assert!(
            record.is_ok(),
            "the user record failed: {:?}",
            record.as_ref().err()
        );
        let Ok(record) = record else {
            return;
        };
        assert_eq!(
            fixture.result(subject_request("primaryGroup", uuid))["primaryGroup"],
            record.user["primaryGroup"]
        );
        assert_eq!(
            fixture.result(subject_request("allMeta", uuid))["meta"]["rank"],
            record.user["metaEntries"][0]["value"]
        );
        assert_eq!(
            fixture.result(json!({
                "v": 1, "op": "meta", "uuid": uuid.to_string(), "key": "rank",
            }))["value"],
            record.user["metaEntries"][0]["value"]
        );
        assert_eq!(
            fixture.result(json!({
                "v": 1, "op": "meta", "uuid": uuid.to_string(), "key": "absent",
            }))["value"],
            Value::Null,
            "an unknown key must answer null, not an error"
        );

        // `groups` and `inGroup` are views of the same resolved snapshot.
        let groups = fixture.result(subject_request("groups", uuid));
        assert_eq!(
            groups["groups"],
            json!(["vip", "builder"]),
            "resolved groups must come back in descending weight order"
        );
        for (group, expected) in [
            ("vip", true),
            ("builder", true),
            ("admin", false),
            ("VIP", true),
        ] {
            let answer = fixture.result(json!({
                "v": 1, "op": "inGroup", "uuid": uuid.to_string(), "group": group,
            }));
            assert_eq!(answer["inGroup"], expected, "inGroup {group}");
            assert_eq!(answer["group"], group);
        }

        // `snapshot` carries the same subject the single-value operations answered for.
        let whole = fixture.result(subject_request("snapshot", uuid));
        assert_eq!(whole["snapshot"]["user"]["primaryGroup"], "vip");
        assert_eq!(whole["snapshot"]["user"]["prefix"], prefix);
        assert_eq!(whole["snapshot"]["user"]["meta"]["rank"], "gold");
        assert_eq!(whole["contexts"]["server"], "pumpkin");
        assert!(
            whole["snapshot"]["nodes"]
                .as_array()
                .is_some_and(|nodes| !nodes.is_empty()),
            "the snapshot must carry the resolved nodes: {whole}"
        );
    }

    #[test]
    fn a_callers_contexts_are_normalised_and_echoed() {
        let fixture = Fixture::seeded(&[SENDER]);
        let answer = fixture.result(json!({
            "v": 1,
            "op": "snapshot",
            "uuid": fixture.uuid.to_string(),
            "contexts": { "World": "Lobby", "blank": "  " },
        }));
        assert_eq!(
            answer["contexts"]["world"], "Lobby",
            "a caller's context key must be lowercased, the value left alone"
        );
        assert_eq!(
            answer["contexts"]["server"], "pumpkin",
            "the operator defaults must be overlaid, not replaced"
        );
        assert!(
            answer["contexts"].get("blank").is_none(),
            "a blank context must be dropped: {answer}"
        );
    }

    #[test]
    fn fetch_snapshot_reports_the_copy_it_holds() {
        let fixture = Fixture::seeded(&[SENDER]);
        let answer = fixture.result(subject_request("fetchSnapshot", fixture.uuid));
        assert_eq!(answer["fresh"], true, "a local answer is always current");
        assert_eq!(answer["ageSeconds"], 0);
        assert_eq!(answer["snapshot"]["user"]["primaryGroup"], "vip");
    }

    #[test]
    fn a_bridge_subject_without_a_cached_snapshot_is_unavailable() {
        let mut bridge = config(&[SENDER]);
        bridge.mode = Mode::Bridge;
        let runtime = Runtime::bridge(bridge, PathBuf::from("/tmp/stonyperms-ipc-bridge"));
        assert!(
            runtime
                .usable_snapshot(Uuid::nil(), &runtime.operator_contexts())
                .is_none(),
            "an empty cache holds nothing"
        );
        for op in [
            "snapshot",
            "primaryGroup",
            "groups",
            "prefix",
            "suffix",
            "allMeta",
            "fetchSnapshot",
        ] {
            let response = ask(&runtime, SENDER, &subject_request(op, Uuid::nil()));
            assert_eq!(
                response["error"]["code"], "unavailable",
                "{op} must not answer from an empty cache: {response}"
            );
        }
        // A check always answers, with the fail-closed policy the event path uses.
        let checked = ask(
            &runtime,
            SENDER,
            &json!({
                "v": 1, "op": "check", "uuid": Uuid::nil().to_string(), "permission": GROUP_NODE,
            }),
        );
        assert_eq!(
            checked["ok"], true,
            "a check always has an answer: {checked}"
        );
        assert_eq!(checked["result"]["value"], "false");
        assert_eq!(
            checked["result"]["source"],
            crate::runtime::UNAVAILABLE_SOURCE
        );
    }

    #[test]
    fn the_revision_is_present_and_moves_with_a_write() {
        let fixture = Fixture::seeded(&[SENDER]);
        let first = fixture.ask(subject_request("check", fixture.uuid));
        let revision = first["revision"].as_u64().unwrap_or(0);
        assert!(revision > 0, "the revision must be carried: {first}");
        assert_eq!(first["v"], 1);

        let write = block_on(fixture.runtime.set_permission(
            &fixture.uuid.to_string(),
            "later.node",
            true,
            0,
            &BTreeMap::new(),
            Some("tests"),
        ));
        assert!(
            write.is_ok(),
            "the write failed: {:?}",
            write.as_ref().err()
        );
        let second = fixture.ask(subject_request("check", fixture.uuid));
        assert!(
            second["revision"].as_u64().unwrap_or(0) > revision,
            "a write must move the revision a caller polls: {second}"
        );
    }

    #[test]
    fn a_refusal_carries_the_revision_too() {
        let fixture = Fixture::seeded(&["someone-else"]);
        let response = fixture.error(subject_request("check", fixture.uuid), "forbidden");
        assert!(
            response["revision"].as_u64().unwrap_or(0) > 0,
            "a refusal must still carry the revision: {response}"
        );
        assert_eq!(response["v"], 1);
    }
}
