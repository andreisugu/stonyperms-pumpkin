//! The allowlisted inter-plugin IPC surface.
//!
//! Another plugin addresses this one by id through `send-ipc-message` and awaits the reply, which
//! the host routes into `Plugin::handle_ipc_message`. The wire is JSON in and JSON out, versioned
//! in both directions:
//!
//! ```json
//! { "v": 1, "op": "check", "uuid": "069a79f4-...", "permission": "build.use" }
//! ```
//!
//! Deliberate properties:
//!
//! - **Separate read and write consent.** `ipc.allowed_plugins` names readers;
//!   `ipc.write_plugins` names writers. Both default to empty, and granting read never implies
//!   write consent.
//! - **Operational reads and writes mirror the command/API surface.** Snapshot reads stay local;
//!   administrative reads and mutations are awaited through the same runtime methods the
//!   `/stonyperms` command tree uses, so answers cannot disagree.
//! - **No push.** The host has no plugin-defined events or subscriptions, so response envelopes
//!   carry the current revision for callers to poll.
//!
//! [`handle`] takes the sender and raw bytes and returns raw bytes, so the whole surface is
//! testable without the host; the `Plugin` impl is a thin adapter over it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stonyperms_core::local::url_escape_simple;
use stonyperms_core::model::BulkConstraint;
use stonyperms_core::{Error as CoreError, ParentMode};
use tracing::warn;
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
/// A caller allowed by neither list is refused before the body is parsed. A read-only caller
/// attempting a write op is refused with `forbidden` after the op is identified. Every answer
/// carries the current revision (or a mutation's returned revision), so a caller can detect
/// change without asking a second question.
pub(crate) async fn handle(runtime: &Runtime, sender: &str, body: &[u8]) -> Vec<u8> {
    let config = runtime.config();
    let ipc = &config.ipc;
    let allowed_read = ipc.allows(sender);
    let allowed_write = ipc.allows_write(sender);
    let outcome = if allowed_read || allowed_write {
        respond(runtime, sender, body, allowed_read, allowed_write).await
    } else {
        Err(Failure::forbidden_read(
            sender,
            ipc.allowed_plugins.is_empty(),
        ))
    };
    let revision = outcome
        .as_ref()
        .ok()
        .and_then(|result| result.get("revision"))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| runtime.status().revision);
    encode(outcome, revision)
}

/// Decoded request.
///
/// Unknown fields are ignored, which is what lets a caller written against a newer protocol talk
/// to this server without failing.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    /// Protocol version. Read as a `Value` so a wrong version is reported as a version problem
    /// rather than as a broken body.
    v: Option<Value>,
    /// Operation name.
    op: Option<String>,
    /// Subject UUID, for the subject-scoped operations.
    uuid: Option<String>,
    /// Permission node, for `check` and permission writes.
    permission: Option<String>,
    /// Group name, for `inGroup` and group operations.
    group: Option<String>,
    /// Permission node key for user/group permission writes.
    key: Option<String>,
    /// Explicit contexts for a write, or extra contexts for a read.
    contexts: Option<BTreeMap<String, String>>,
    /// User id or username for user operations.
    id: Option<String>,
    /// Username for `ensureUser` / `resolveUser`.
    username: Option<String>,
    /// Group or track name for named operations.
    name: Option<String>,
    /// Parent group name.
    parent: Option<String>,
    /// Track name.
    track: Option<String>,
    /// Existing name for renames.
    old_name: Option<String>,
    /// New name for renames.
    new_name: Option<String>,
    /// Boolean value for permission writes or string value for meta/affix writes.
    value: Option<Value>,
    /// Duration in seconds for temporary records (`0` = permanent).
    duration_seconds: Option<i64>,
    /// Priority for affix/meta writes.
    priority: Option<i32>,
    /// Weight for group create/patch.
    weight: Option<i32>,
    /// Display name for group create/patch.
    display_name: Option<String>,
    /// Parent mode (`add`, `set`, `accumulate`, `replace`, `deny`).
    mode: Option<String>,
    /// Only touch temporary entries for unset operations.
    temporary: Option<bool>,
    /// Primary-group flag for `addParent`.
    set_primary: Option<bool>,
    /// Allow creating an offline user for `ensureUser`.
    create_offline: Option<bool>,
    /// Clear scope for `clearUser`.
    scope: Option<String>,
    /// Ordered group list for track writes.
    groups: Option<Vec<String>>,
    /// Search query or log filters.
    query: Option<String>,
    /// Page size for list operations.
    limit: Option<usize>,
    /// Page offset for list operations.
    offset: Option<usize>,
    /// Audit log target type filter.
    target_type: Option<String>,
    /// Audit log target filter.
    target: Option<String>,
    /// Actor recorded on mutations; falls back to the configured default actor.
    actor: Option<String>,
    /// Bulk-update action.
    action: Option<String>,
    /// Bulk-update field or audit log actor filter.
    field: Option<String>,
    /// Bulk-update dry-run flag.
    dry_run: Option<bool>,
    /// Bulk-update predicates.
    constraints: Option<Vec<BulkConstraint>>,
}

impl Request {
    /// Contexts to resolve read operations with: operator defaults overlaid with the caller's.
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

    /// Contexts for a mutation: only what the caller sent, normalized like HTTP API writes.
    fn write_contexts(&self) -> BTreeMap<String, String> {
        stonyperms_core::context::normalize(self.contexts.clone().unwrap_or_default())
    }

    /// Rejects a non-empty `contexts` map for operations that cannot scope by context.
    fn reject_contexts(&self) -> Result<(), Failure> {
        if self
            .contexts
            .as_ref()
            .is_some_and(|contexts| !contexts.is_empty())
        {
            return Err(Failure::invalid_body(
                "this operation does not accept `contexts`",
            ));
        }
        Ok(())
    }

    /// Parses the subject UUID.
    fn uuid(&self) -> Result<Uuid, Failure> {
        let raw = field(self.uuid.as_ref(), "uuid")?;
        Uuid::parse_str(raw).map_err(|error| {
            Failure::invalid_body(format!("`uuid` is not a UUID ({raw}): {error}"))
        })
    }

    /// Actor override, or `None` so the runtime applies its configured default.
    fn actor(&self) -> Option<&str> {
        self.actor
            .as_deref()
            .map(str::trim)
            .filter(|actor| !actor.is_empty())
    }

    /// Required user id or username.
    fn user_target(&self, name: &str) -> Result<&str, Failure> {
        field(self.id.as_ref().or(self.username.as_ref()), name)
    }

    /// Required named subject (`name`, then `id`).
    fn named_target(&self, name: &str) -> Result<&str, Failure> {
        field(self.name.as_ref().or(self.id.as_ref()), name)
    }

    /// Required group name or id fallback.
    fn group_name(&self) -> Result<&str, Failure> {
        field(self.group.as_ref().or(self.name.as_ref()), "group")
    }

    /// Required group field without falling back to a different `name`.
    fn group_field(&self) -> Result<&str, Failure> {
        field(self.group.as_ref(), "group")
    }

    /// Required permission key.
    fn key(&self) -> Result<&str, Failure> {
        field(self.key.as_ref().or(self.permission.as_ref()), "key")
    }

    /// Required parent group, falling back to `group` for user parent writes.
    fn parent_name(&self) -> Result<&str, Failure> {
        field(self.parent.as_ref().or(self.group.as_ref()), "parent")
    }

    /// Required track field without falling back to a different `name`.
    fn track_field(&self) -> Result<&str, Failure> {
        field(self.track.as_ref(), "track")
    }

    /// Required boolean `value`.
    fn bool_value(&self) -> Result<bool, Failure> {
        match self.value.as_ref() {
            Some(Value::Bool(value)) => Ok(*value),
            Some(other) => Err(Failure::invalid_body(format!(
                "`value` must be a boolean, got {other}"
            ))),
            None => Err(Failure::invalid_body(
                "this operation needs a boolean `value`",
            )),
        }
    }

    /// Required string `value`.
    fn text_value(&self) -> Result<&str, Failure> {
        match self.value.as_ref() {
            Some(Value::String(value)) => Ok(value.as_str()),
            Some(other) => Err(Failure::invalid_body(format!(
                "`value` must be a string, got {other}"
            ))),
            None => Err(Failure::invalid_body(
                "this operation needs a string `value`",
            )),
        }
    }

    /// Optional duration in seconds, defaulting to permanent (`0`).
    fn duration_seconds(&self) -> i64 {
        self.duration_seconds.unwrap_or(0)
    }

    /// Optional priority, defaulting to zero.
    fn priority(&self) -> i32 {
        self.priority.unwrap_or(0)
    }

    /// Parses the parent mode, rejecting unknown spellings.
    fn parent_mode(&self) -> Result<ParentMode, Failure> {
        let raw = self.mode.as_deref().unwrap_or("add").trim();
        match raw.to_ascii_lowercase().as_str() {
            "add" | "set" | "accumulate" | "accum" | "replace" | "deny" => {
                Ok(ParentMode::parse(raw))
            }
            _ => Err(Failure::invalid_body(format!(
                "unknown parent mode '{raw}'; expected add, set, accumulate, replace, or deny"
            ))),
        }
    }

    /// Builds the query string `Runtime::logs` expects from the optional filters.
    fn log_query(&self) -> String {
        let mut parts = Vec::new();
        if let Some(limit) = self.limit {
            parts.push(format!("limit={limit}"));
        }
        if let Some(target_type) = self.target_type.as_deref().filter(|v| !v.trim().is_empty()) {
            parts.push(format!(
                "targetType={}",
                url_escape_simple(target_type.trim())
            ));
        }
        if let Some(target) = self.target.as_deref().filter(|v| !v.trim().is_empty()) {
            parts.push(format!("target={}", url_escape_simple(target.trim())));
        }
        if let Some(actor) = self.actor.as_deref().filter(|v| !v.trim().is_empty()) {
            parts.push(format!("actor={}", url_escape_simple(actor.trim())));
        }
        parts.join("&")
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
    code: String,
    /// Detail for the caller's operator: names the offending field, op, or version.
    message: String,
}

impl Failure {
    fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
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

    fn forbidden_read(sender: &str, list_is_empty: bool) -> Self {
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

    fn forbidden_write(sender: &str, list_is_empty: bool) -> Self {
        let message = if list_is_empty {
            format!(
                "plugin '{sender}' is not allowed to write StonyPerms: ipc.write_plugins is \
                 empty, so every mutation is refused"
            )
        } else {
            format!("plugin '{sender}' is not listed in ipc.write_plugins")
        };
        Self::new("forbidden", message)
    }

    fn from_core(error: CoreError) -> Self {
        match error {
            CoreError::Api { code, message, .. } => Self::new(code, message),
            CoreError::WriteDisabled => Self::new("write_disabled", error.to_string()),
            CoreError::NotFound(message) => Self::new("not_found", message),
            CoreError::Unsupported(message) => Self::new("unsupported", message),
            CoreError::Transport(message) => Self::new("transport_error", message),
            CoreError::Config(message) => Self::new("invalid_config", message),
            CoreError::Storage(message) => Self::new("storage_error", message),
            other => Self::new("backend_error", other.to_string()),
        }
    }
}

/// Returns true for operations that require `ipc.write_plugins`.
fn is_write_op(op: &str) -> bool {
    matches!(
        op,
        "reload"
            | "ensureUser"
            | "deleteUser"
            | "setPrimaryGroup"
            | "addParent"
            | "removeParent"
            | "setPermission"
            | "unsetPermission"
            | "setMeta"
            | "unsetMeta"
            | "setPrefix"
            | "addPrefix"
            | "removePrefix"
            | "setSuffix"
            | "addSuffix"
            | "removeSuffix"
            | "clearUser"
            | "promote"
            | "demote"
            | "setUserTrack"
            | "clearUserTrack"
            | "createGroup"
            | "patchGroup"
            | "deleteGroup"
            | "renameGroup"
            | "setGroupPermission"
            | "unsetGroupPermission"
            | "addGroupParent"
            | "removeGroupParent"
            | "setGroupMeta"
            | "unsetGroupMeta"
            | "setGroupPrefix"
            | "addGroupPrefix"
            | "removeGroupPrefix"
            | "setGroupSuffix"
            | "addGroupSuffix"
            | "removeGroupSuffix"
            | "setGroupTrack"
            | "clearGroupTrack"
            | "createTrack"
            | "putTrack"
            | "renameTrack"
            | "deleteTrack"
            | "bulkUpdate"
    )
}

/// Returns true for global writes (groups, tracks, bulk edits, reload) that require rebuilding
/// all online snapshots rather than refreshing one user target.
fn is_global_write_op(op: &str) -> bool {
    matches!(
        op,
        "reload"
            | "createGroup"
            | "patchGroup"
            | "deleteGroup"
            | "renameGroup"
            | "setGroupPermission"
            | "unsetGroupPermission"
            | "addGroupParent"
            | "removeGroupParent"
            | "setGroupMeta"
            | "unsetGroupMeta"
            | "setGroupPrefix"
            | "addGroupPrefix"
            | "removeGroupPrefix"
            | "setGroupSuffix"
            | "addGroupSuffix"
            | "removeGroupSuffix"
            | "setGroupTrack"
            | "clearGroupTrack"
            | "createTrack"
            | "putTrack"
            | "renameTrack"
            | "deleteTrack"
            | "bulkUpdate"
    )
}

/// Returns true for writes targeting one user subject.
fn is_user_write_op(op: &str) -> bool {
    matches!(
        op,
        "ensureUser"
            | "deleteUser"
            | "setPrimaryGroup"
            | "addParent"
            | "removeParent"
            | "setPermission"
            | "unsetPermission"
            | "setMeta"
            | "unsetMeta"
            | "setPrefix"
            | "addPrefix"
            | "removePrefix"
            | "setSuffix"
            | "addSuffix"
            | "removeSuffix"
            | "clearUser"
            | "promote"
            | "demote"
            | "setUserTrack"
            | "clearUserTrack"
    )
}

/// Refreshes or invalidates cached snapshots after a successful IPC mutation.
async fn sync_after_ipc_write(runtime: &Runtime, op: &str, request: &Request) {
    if is_global_write_op(op) {
        if let Err(error) = runtime.sync_after_global_write().await {
            warn!(%error, %op, "stonyperms IPC cache rebuild after write failed");
        }
        return;
    }
    if !is_user_write_op(op) {
        return;
    }
    let target = request
        .id
        .as_deref()
        .or(request.username.as_deref())
        .or(request.uuid.as_deref())
        .map(str::trim)
        .filter(|target| !target.is_empty());
    if let Some(target) = target {
        runtime.sync_after_user_write(target).await;
    }
}

/// Converts one typed result into JSON, preserving serialization failures as a refusal.
fn as_json<T: Serialize>(value: T) -> Result<Value, Failure> {
    serde_json::to_value(value)
        .map_err(|error| Failure::new("internal", format!("response encoding failed: {error}")))
}

/// Parses one message and dispatches it to its operation.
async fn respond(
    runtime: &Runtime,
    sender: &str,
    body: &[u8],
    allowed_read: bool,
    allowed_write: bool,
) -> Result<Value, Failure> {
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
    if is_write_op(op) {
        if !allowed_write {
            let empty = runtime.config().ipc.write_plugins.is_empty();
            return Err(Failure::forbidden_write(sender, empty));
        }
        if !runtime.write_enabled() {
            return Err(Failure::new(
                "write_disabled",
                "StonyPerms write tier is disabled",
            ));
        }
    } else if !allowed_read {
        let empty = runtime.config().ipc.allowed_plugins.is_empty();
        return Err(Failure::forbidden_read(sender, empty));
    }
    let contexts = request.contexts(runtime);
    let outcome = match op {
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
        "health" => as_json(runtime.health().await.map_err(Failure::from_core)?),
        "status" => status(runtime),
        "search" => {
            let query = field(request.query.as_ref(), "query")?;
            as_json(runtime.search(query).await.map_err(Failure::from_core)?)
        }
        "listUsers" => {
            let group = request.group.as_deref();
            let limit = request.limit.unwrap_or(50);
            let offset = request.offset.unwrap_or(0);
            as_json(
                runtime
                    .list_users(group, limit, offset)
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "user" => {
            let target = field(request.id.as_ref().or(request.username.as_ref()), "id")?;
            as_json(runtime.user(target).await.map_err(Failure::from_core)?)
        }
        "resolveUser" => {
            let username = field(request.username.as_ref(), "username")?;
            as_json(
                runtime
                    .user_by_name(username)
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "listGroups" => as_json(runtime.groups().await.map_err(Failure::from_core)?),
        "group" => {
            let name = field(request.name.as_ref().or(request.group.as_ref()), "name")?;
            as_json(runtime.group(name).await.map_err(Failure::from_core)?)
        }
        "groupMembers" => {
            let name = field(request.name.as_ref().or(request.group.as_ref()), "name")?;
            as_json(
                runtime
                    .group_members(name)
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "listTracks" => as_json(runtime.tracks().await.map_err(Failure::from_core)?),
        "track" => {
            let name = field(request.name.as_ref().or(request.track.as_ref()), "name")?;
            as_json(runtime.track(name).await.map_err(Failure::from_core)?)
        }
        "logs" => {
            let query = request.log_query();
            as_json(runtime.logs(&query).await.map_err(Failure::from_core)?)
        }
        "checkAuthoritative" => {
            let uuid = request.uuid()?;
            let permission = field(request.permission.as_ref(), "permission")?;
            as_json(
                runtime
                    .check_authoritative(uuid, permission, &contexts)
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "reload" => {
            request.reject_contexts()?;
            as_json(
                runtime
                    .reload(request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "ensureUser" => {
            request.reject_contexts()?;
            let uuid = request.uuid.as_deref().map(Uuid::parse_str);
            let uuid = match uuid {
                Some(Ok(uuid)) => Some(uuid),
                Some(Err(error)) => {
                    return Err(Failure::invalid_body(format!("`uuid` is invalid: {error}")));
                }
                None => None,
            };
            let username = field(request.username.as_ref(), "username")?;
            let create_offline = request.create_offline.unwrap_or(false);
            as_json(
                runtime
                    .ensure_user(uuid, username, create_offline, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "deleteUser" => {
            request.reject_contexts()?;
            let id = request.user_target("id")?;
            let actor = request.actor();
            as_json(
                runtime
                    .delete_user(id, actor)
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setPrimaryGroup" => {
            request.reject_contexts()?;
            let id = request.user_target("id")?;
            let group = request.group_name()?;
            as_json(
                runtime
                    .set_primary_group(id, group, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addParent" => {
            let id = request.user_target("id")?;
            let group = request.group_name()?;
            let mode = request.parent_mode()?;
            as_json(
                runtime
                    .add_parent(
                        id,
                        group,
                        mode,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.set_primary.unwrap_or(false),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removeParent" => {
            let id = request.user_target("id")?;
            let group = request.group_name()?;
            as_json(
                runtime
                    .remove_parent_if(
                        id,
                        group,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setPermission" => {
            let id = request.user_target("id")?;
            let key = request.key()?;
            as_json(
                runtime
                    .set_permission(
                        id,
                        key,
                        request.bool_value()?,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "unsetPermission" => {
            let id = request.user_target("id")?;
            let key = request.key()?;
            as_json(
                runtime
                    .unset_permission(
                        id,
                        key,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setMeta" => {
            let id = request.user_target("id")?;
            let key = request.key()?;
            as_json(
                runtime
                    .set_meta(
                        id,
                        key,
                        request.text_value()?,
                        request.priority,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "unsetMeta" => {
            let id = request.user_target("id")?;
            let key = request.key()?;
            as_json(
                runtime
                    .unset_meta(
                        id,
                        key,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setPrefix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .set_prefix(
                        id,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addPrefix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .add_prefix(
                        id,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removePrefix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .remove_prefix_with_contexts(
                        id,
                        request.priority(),
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setSuffix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .set_suffix(
                        id,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addSuffix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .add_suffix(
                        id,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removeSuffix" => {
            let id = request.user_target("id")?;
            as_json(
                runtime
                    .remove_suffix_with_contexts(
                        id,
                        request.priority(),
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "clearUser" => {
            request.reject_contexts()?;
            let id = request.user_target("id")?;
            let scope = request.scope.as_deref().unwrap_or("all");
            as_json(
                runtime
                    .clear_user(id, scope, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "promote" => {
            request.reject_contexts()?;
            let id = request.user_target("id")?;
            let track = request.track_field()?;
            as_json(
                runtime
                    .promote(id, track, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "demote" => {
            request.reject_contexts()?;
            let id = request.user_target("id")?;
            let track = request.track_field()?;
            as_json(
                runtime
                    .demote(id, track, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setUserTrack" => {
            let id = request.user_target("id")?;
            let track = request.track_field()?;
            let group = request.group_field()?;
            as_json(
                runtime
                    .set_track(id, track, group, &request.write_contexts(), request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "clearUserTrack" => {
            let id = request.user_target("id")?;
            let track = request.track_field()?;
            as_json(
                runtime
                    .clear_track_with_contexts(
                        id,
                        track,
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "createGroup" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .create_group(
                        name,
                        request.weight.unwrap_or(0),
                        request.display_name.as_deref().unwrap_or(""),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "patchGroup" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .patch_group(
                        name,
                        request.weight,
                        request.display_name.as_deref(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "deleteGroup" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .delete_group(name, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "renameGroup" => {
            request.reject_contexts()?;
            let old = field(
                request.old_name.as_ref().or(request.name.as_ref()),
                "oldName",
            )?;
            let new = field(request.new_name.as_ref(), "newName")?;
            as_json(
                runtime
                    .rename_group(old, new, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setGroupPermission" => {
            let name = request.named_target("name")?;
            let key = request.key()?;
            as_json(
                runtime
                    .group_set_permission(
                        name,
                        key,
                        request.bool_value()?,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "unsetGroupPermission" => {
            let name = request.named_target("name")?;
            let key = request.key()?;
            as_json(
                runtime
                    .group_unset_permission(
                        name,
                        key,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addGroupParent" => {
            let name = request.named_target("name")?;
            let parent = request.parent_name()?;
            as_json(
                runtime
                    .group_add_parent_with_mode(
                        name,
                        parent,
                        request.parent_mode()?,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removeGroupParent" => {
            let name = request.named_target("name")?;
            let parent = request.parent_name()?;
            as_json(
                runtime
                    .group_remove_parent_if(
                        name,
                        parent,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setGroupMeta" => {
            let name = request.named_target("name")?;
            let key = request.key()?;
            as_json(
                runtime
                    .group_set_meta(
                        name,
                        key,
                        request.text_value()?,
                        request.priority,
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "unsetGroupMeta" => {
            let name = request.named_target("name")?;
            let key = request.key()?;
            as_json(
                runtime
                    .group_unset_meta(
                        name,
                        key,
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setGroupPrefix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_set_prefix(
                        name,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addGroupPrefix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_add_prefix(
                        name,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removeGroupPrefix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_remove_prefix_with_contexts(
                        name,
                        request.priority(),
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setGroupSuffix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_set_suffix(
                        name,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "addGroupSuffix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_add_suffix(
                        name,
                        request.text_value()?,
                        request.priority(),
                        request.duration_seconds(),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "removeGroupSuffix" => {
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .group_remove_suffix_with_contexts(
                        name,
                        request.priority(),
                        request.temporary.unwrap_or(false),
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "setGroupTrack" => {
            let name = request.named_target("name")?;
            let track = request.track_field()?;
            let group = request.group_field()?;
            as_json(
                runtime
                    .set_group_track(
                        name,
                        track,
                        group,
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "clearGroupTrack" => {
            let name = request.named_target("name")?;
            let track = request.track_field()?;
            as_json(
                runtime
                    .clear_group_track_with_contexts(
                        name,
                        track,
                        &request.write_contexts(),
                        request.actor(),
                    )
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "createTrack" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            let groups = request.groups.clone().unwrap_or_default();
            as_json(
                runtime
                    .create_track(name, &groups, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "putTrack" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            let groups = request
                .groups
                .clone()
                .ok_or_else(|| Failure::invalid_body("this operation needs `groups`"))?;
            as_json(
                runtime
                    .put_track(name, &groups, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "renameTrack" => {
            request.reject_contexts()?;
            let old = field(
                request.old_name.as_ref().or(request.name.as_ref()),
                "oldName",
            )?;
            let new = field(request.new_name.as_ref(), "newName")?;
            as_json(
                runtime
                    .rename_track(old, new, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "deleteTrack" => {
            request.reject_contexts()?;
            let name = request.named_target("name")?;
            as_json(
                runtime
                    .delete_track(name, request.actor())
                    .await
                    .map_err(Failure::from_core)?,
            )
        }
        "bulkUpdate" => {
            request.reject_contexts()?;
            let request_body = stonyperms_core::model::BulkUpdateRequest {
                scope: field(request.scope.as_ref(), "scope")?.to_owned(),
                action: field(request.action.as_ref(), "action")?.to_owned(),
                field: request.field.clone().unwrap_or_default(),
                value: match request.value.as_ref() {
                    Some(Value::String(value)) => value.clone(),
                    Some(Value::Bool(value)) => value.to_string(),
                    Some(Value::Number(value)) => value.to_string(),
                    Some(other) => {
                        return Err(Failure::invalid_body(format!(
                            "bulk update `value` must be a string, number, or boolean, got {other}"
                        )));
                    }
                    None => String::new(),
                },
                constraints: request.constraints.clone().unwrap_or_default(),
                dry_run: request.dry_run.unwrap_or(false),
            };
            let response = runtime
                .bulk_update(&request_body, request.actor())
                .await
                .map_err(Failure::from_core)?;
            Ok(json!({
                "body": response.body,
                "revision": response.revision,
                "replayed": response.replayed,
            }))
        }
        other => Err(Failure::unknown_op(other)),
    };
    if let Ok(value) = &outcome {
        if let Some(revision) = value.get("revision").and_then(Value::as_u64) {
            runtime.observe_revision(revision);
        }
        sync_after_ipc_write(runtime, op, &request).await;
    }
    outcome
}

/// `status`: adapter mode, write state, default actor, and discovered vocabulary counts.
fn status(runtime: &Runtime) -> Result<Value, Failure> {
    let config = runtime.config();
    let status = runtime.status();
    Ok(json!({
        "version": stonyperms_core::VERSION,
        "mode": runtime.mode_name(),
        "standalone": runtime.is_standalone(),
        "writeEnabled": runtime.write_enabled(),
        "defaultActor": config.bridge.default_actor,
        "server": config.server_name,
        "revision": status.revision.max(status.polled_revision),
        "cachedSnapshots": runtime.cache_len(),
        "observedPermissions": runtime.observed_permissions().len(),
        "knownPermissions": runtime.known_permissions().len(),
    }))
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
        config_with(allowed, &[])
    }

    fn config_with(allowed: &[&str], writers: &[&str]) -> Config {
        let mut config = Config::with_defaults();
        config.mode = Mode::Standalone;
        config.ipc.allowed_plugins = allowed.iter().map(|name| (*name).to_owned()).collect();
        config.ipc.write_plugins = writers.iter().map(|name| (*name).to_owned()).collect();
        config
    }

    impl Fixture {
        /// Opens an empty store with the supplied configuration.
        fn empty_config(config: Config) -> Self {
            let directory = std::env::temp_dir().join(format!("stonyperms-ipc-{}", Uuid::new_v4()));
            let runtime = Runtime::standalone(config, directory.clone());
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
            Self::seeded_with(allowed, &[])
        }

        fn seeded_with(allowed: &[&str], writers: &[&str]) -> Self {
            Self::seeded_config(config_with(allowed, writers))
        }

        fn seeded_config(config: Config) -> Self {
            let fixture = Self::empty_config(config);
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
        let reply = block_on(handle(runtime, sender, &body));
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
            let reply = block_on(handle(&fixture.runtime, SENDER, body));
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

    #[test]
    fn write_ops_require_the_separate_write_allowlist() {
        let read_only = Fixture::seeded(&[SENDER]);
        let refused = read_only.error(
            json!({
                "v": 1,
                "op": "setPermission",
                "id": read_only.uuid.to_string(),
                "key": "ipc.try",
                "value": true,
            }),
            "forbidden",
        );
        let message = refused["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("write_plugins") && message.contains("empty"),
            "a write refusal must name the write allowlist: {message}"
        );

        let write_only = Fixture::seeded_with(&[], &[SENDER]);
        let refused_read = write_only.error(subject_request("check", write_only.uuid), "forbidden");
        let message = refused_read["error"]["message"]
            .as_str()
            .unwrap_or_default();
        assert!(
            message.contains("allowed_plugins"),
            "a read refusal must name the read allowlist: {message}"
        );
        let written = write_only.result(json!({
            "v": 1,
            "op": "setPermission",
            "id": write_only.uuid.to_string(),
            "key": "ipc.try",
            "value": true,
        }));
        assert!(written["revision"].as_u64().unwrap_or(0) > 0);
    }

    #[test]
    fn admin_reads_and_core_mutations_round_trip() {
        let fixture = Fixture::seeded_with(&[SENDER], &[SENDER]);
        let uuid = fixture.uuid.to_string();

        let status = fixture.result(json!({"v": 1, "op": "status"}));
        assert_eq!(status["mode"], "standalone");
        assert_eq!(status["standalone"], true);
        assert_eq!(status["writeEnabled"], true);
        let health = fixture.result(json!({"v": 1, "op": "health"}));
        assert_eq!(health["status"], "ok");
        assert_eq!(health["schemaVersion"], 1);

        let ensured = fixture.result(json!({
            "v": 1,
            "op": "ensureUser",
            "uuid": uuid,
            "username": "IpcUser",
            "createOffline": false,
        }));
        assert!(ensured["revision"].as_u64().unwrap_or(0) > 0);
        let resolved = fixture.result(json!({
            "v": 1, "op": "resolveUser", "username": "IpcUser",
        }));
        assert_eq!(resolved["user"]["username"], "IpcUser");
        let user = fixture.result(json!({"v": 1, "op": "user", "id": uuid}));
        assert_eq!(user["user"]["username"], "IpcUser");
        let users = fixture.result(json!({"v": 1, "op": "listUsers", "limit": 10}));
        assert!(
            users["users"]
                .as_array()
                .is_some_and(|list| !list.is_empty())
        );

        fixture.result(json!({
            "v": 1,
            "op": "setPermission",
            "id": uuid,
            "key": "ipc.node",
            "value": true,
        }));
        let checked = fixture.result(json!({
            "v": 1,
            "op": "checkAuthoritative",
            "uuid": uuid,
            "permission": "ipc.node",
        }));
        assert_eq!(checked["value"], "true");
        fixture.result(json!({
            "v": 1,
            "op": "setMeta",
            "id": uuid,
            "key": "ipcTag",
            "value": "gold",
        }));
        fixture.result(json!({
            "v": 1,
            "op": "setPrefix",
            "id": uuid,
            "value": "[IPC] ",
            "priority": 5,
        }));
        fixture.result(json!({
            "v": 1,
            "op": "createGroup",
            "name": "ipcgroup",
            "weight": 5,
            "displayName": "IPC Group",
        }));
        fixture.result(json!({
            "v": 1,
            "op": "setGroupPermission",
            "name": "ipcgroup",
            "key": "ipc.group.node",
            "value": true,
        }));
        fixture.result(json!({
            "v": 1,
            "op": "addParent",
            "id": uuid,
            "group": "ipcgroup",
            "setPrimary": true,
        }));
        let groups = fixture.result(json!({
            "v": 1, "op": "groups", "uuid": uuid,
        }));
        assert!(
            groups["groups"]
                .as_array()
                .is_some_and(|list| list.iter().any(|group| group == "ipcgroup")),
            "new parent must resolve: {groups}"
        );
        let group = fixture.result(json!({"v": 1, "op": "group", "name": "ipcgroup"}));
        assert_eq!(group["group"]["name"], "ipcgroup");
        let members = fixture.result(json!({"v": 1, "op": "groupMembers", "name": "ipcgroup"}));
        assert!(members["members"].is_array());
        let all_groups = fixture.result(json!({"v": 1, "op": "listGroups"}));
        assert!(all_groups["groups"].is_array());

        fixture.result(json!({
            "v": 1,
            "op": "createTrack",
            "name": "ipctrack",
            "groups": ["ipcgroup"],
        }));
        fixture.result(json!({
            "v": 1,
            "op": "putTrack",
            "name": "ipctrack",
            "groups": ["ipcgroup"],
        }));
        let track = fixture.result(json!({"v": 1, "op": "track", "name": "ipctrack"}));
        assert_eq!(track["track"]["name"], "ipctrack");
        let all_tracks = fixture.result(json!({"v": 1, "op": "listTracks"}));
        assert!(all_tracks["tracks"].is_array());

        let search = fixture.result(json!({
            "v": 1, "op": "search", "query": "ipc.node",
        }));
        assert!(search["userHits"].is_array());
        let logs = fixture.result(json!({
            "v": 1, "op": "logs", "limit": 5, "targetType": "group",
        }));
        assert!(logs["logs"].is_array());

        let dry_run = fixture.result(json!({
            "v": 1,
            "op": "bulkUpdate",
            "scope": "groups",
            "action": "delete",
            "field": "permission",
            "value": "ipc.group.node",
            "constraints": [],
            "dryRun": true,
        }));
        assert_eq!(dry_run["body"]["dryRun"], true);

        fixture.result(json!({"v": 1, "op": "reload"}));
        fixture.result(json!({"v": 1, "op": "deleteUser", "id": uuid}));
        let gone = fixture.error(json!({"v": 1, "op": "user", "id": uuid}), "user_not_found");
        assert_eq!(gone["ok"], false);
    }

    #[test]
    fn allowlisted_writer_is_refused_when_write_tier_is_disabled() {
        let mut config = config_with(&[SENDER], &[SENDER]);
        config.standalone.write_enabled = false;
        let fixture = Fixture::seeded_config(config);
        let response = fixture.error(
            json!({
                "v": 1,
                "op": "deleteUser",
                "id": fixture.uuid.to_string(),
            }),
            "write_disabled",
        );
        let message = response["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("disabled"),
            "unexpected message: {message}"
        );
        let user = block_on(fixture.runtime.user(&fixture.uuid.to_string()));
        assert!(
            user.is_ok(),
            "read-only IPC writer must not delete the user: {:?}",
            user.as_ref().err()
        );
    }

    #[test]
    fn scoped_removals_preserve_contexts_and_reject_unsupported_contexts() {
        let fixture = Fixture::seeded_with(&[SENDER], &[SENDER]);
        let uuid = fixture.uuid.to_string();

        fixture.error(
            json!({
                "v": 1,
                "op": "setPrimaryGroup",
                "id": uuid,
                "group": "vip",
                "contexts": {"world": "lobby"},
            }),
            "invalid_body",
        );

        fixture.result(json!({
            "v": 1,
            "op": "addPrefix",
            "id": uuid,
            "value": "L ",
            "priority": 100,
            "contexts": {"world": "lobby"},
        }));
        fixture.result(json!({
            "v": 1,
            "op": "addPrefix",
            "id": uuid,
            "value": "N ",
            "priority": 100,
            "contexts": {"world": "nether"},
        }));
        assert_eq!(
            fixture.result(json!({
                "v": 1, "op": "prefix", "uuid": uuid, "contexts": {"world": "lobby"},
            }))["prefix"],
            "L "
        );
        assert_eq!(
            fixture.result(json!({
                "v": 1, "op": "prefix", "uuid": uuid, "contexts": {"world": "nether"},
            }))["prefix"],
            "N "
        );
        fixture.result(json!({
            "v": 1,
            "op": "removePrefix",
            "id": uuid,
            "priority": 100,
            "contexts": {"world": "lobby"},
        }));
        let lobby = fixture.result(json!({
            "v": 1, "op": "prefix", "uuid": uuid, "contexts": {"world": "lobby"},
        }));
        assert_ne!(
            lobby["prefix"], "L ",
            "lobby prefix must be removed: {lobby}"
        );
        let nether = fixture.result(json!({
            "v": 1, "op": "prefix", "uuid": uuid, "contexts": {"world": "nether"},
        }));
        assert_eq!(
            nether["prefix"], "N ",
            "nether prefix must survive: {nether}"
        );

        fixture.result(json!({
            "v": 1,
            "op": "addGroupPrefix",
            "name": "vip",
            "value": "GL ",
            "priority": 100,
            "contexts": {"world": "lobby"},
        }));
        fixture.result(json!({
            "v": 1,
            "op": "addGroupPrefix",
            "name": "vip",
            "value": "GN ",
            "priority": 100,
            "contexts": {"world": "nether"},
        }));
        fixture.result(json!({
            "v": 1,
            "op": "removeGroupPrefix",
            "name": "vip",
            "priority": 100,
            "contexts": {"world": "lobby"},
        }));
        let group = block_on(fixture.runtime.group("vip"));
        assert!(
            group.is_ok(),
            "group read failed: {:?}",
            group.as_ref().err()
        );
        if let Ok(group) = group {
            let prefixes = group.group["prefixes"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                !prefixes
                    .iter()
                    .any(|entry| entry["value"] == "GL " && entry["contexts"]["world"] == "lobby")
            );
            assert!(
                prefixes
                    .iter()
                    .any(|entry| entry["value"] == "GN " && entry["contexts"]["world"] == "nether")
            );
        }

        fixture.result(json!({
            "v": 1, "op": "createTrack", "name": "ctxstaff", "groups": ["vip"],
        }));
        fixture.result(json!({
            "v": 1,
            "op": "setUserTrack",
            "id": uuid,
            "track": "ctxstaff",
            "group": "vip",
            "contexts": {"world": "lobby"},
        }));
        fixture.result(json!({
            "v": 1,
            "op": "clearUserTrack",
            "id": uuid,
            "track": "ctxstaff",
            "contexts": {"world": "lobby"},
        }));
        let user = block_on(fixture.runtime.user(&uuid));
        assert!(user.is_ok(), "user read failed: {:?}", user.as_ref().err());
        if let Ok(user) = user {
            let parents = user.user["parents"].as_array().cloned().unwrap_or_default();
            assert!(
                !parents.iter().any(
                    |parent| parent["group"] == "vip" && parent["contexts"]["world"] == "lobby"
                ),
                "lobby track assignment must be cleared: {parents:?}"
            );
        }

        fixture.result(json!({
            "v": 1, "op": "createGroup", "name": "ctxparent",
        }));
        fixture.result(json!({
            "v": 1, "op": "createTrack", "name": "grouptrack", "groups": ["ctxparent"],
        }));
        fixture.result(json!({
            "v": 1,
            "op": "setGroupTrack",
            "name": "vip",
            "track": "grouptrack",
            "group": "ctxparent",
            "contexts": {"world": "lobby"},
        }));
        fixture.result(json!({
            "v": 1,
            "op": "clearGroupTrack",
            "name": "vip",
            "track": "grouptrack",
            "contexts": {"world": "lobby"},
        }));
        let group = block_on(fixture.runtime.group("vip"));
        if let Ok(group) = group {
            let parents = group.group["parents"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            assert!(
                !parents.iter().any(|parent| parent["group"] == "ctxparent"
                    && parent["contexts"]["world"] == "lobby"),
                "lobby group-track assignment must be cleared: {parents:?}"
            );
        }
    }
}
