//! In-process stand-in for the Gate HTTP API, so the adapter can run without Gate.
//!
//! Standalone mode owns its storage directly, but the adapter's command surface is
//! written against [`StonyPermsClient`](crate::api::StonyPermsClient) and decodes the wire
//! models in [`crate::model`]. [`LocalBackend`] answers the same questions and performs the
//! same mutations against any [`LocalStorage`] — the canonical JSON directory, or Gate's
//! SQLite schema behind the `sqlite` feature — returning the identical typed responses, so
//! callers cannot tell bridge mode from standalone mode apart.
//!
//! | HTTP route | Method |
//! | :--- | :--- |
//! | `GET /v1/health` | [`LocalBackend::health`] |
//! | `GET /v1/revision` | [`LocalBackend::revision`] |
//! | `POST /v1/check` | [`LocalBackend::check`] |
//! | `GET /v1/users` | [`LocalBackend::users_page`] |
//! | `GET /v1/users/{id}` | [`LocalBackend::user_record`] |
//! | `GET /v1/groups` | [`LocalBackend::groups`] |
//! | `GET /v1/groups/{name}` | [`LocalBackend::group_record`] |
//! | `GET /v1/groups/{name}/members` | [`LocalBackend::group_members`] |
//! | `GET /v1/tracks` | [`LocalBackend::tracks`] |
//! | `GET /v1/tracks/{name}` | [`LocalBackend::track_record`] |
//! | `GET /v1/logs` | [`LocalBackend::logs`] |
//!
//! Validation, status codes, error codes, audit entry kinds and actions, weight ordering, and
//! the `409 track_conflict` progression rules follow the Go manager in `stonyperms-gate`.
//!
//! Write helpers take a duration, not an absolute expiry: `duration_seconds <= 0` stores a
//! permanent record (`expiry = 0`), anything positive stores `now + duration_seconds`, the
//! same resolution `resolveExpiry` performs for `durationSeconds`. Temporary writes honour
//! Gate's `replace`, `accumulate`, and `deny` collision modifiers and never shorten an active
//! permanent entry. [`ParentMode::Set`] clears other parents with the same contexts before
//! installing the requested link, matching the reference write route.
//!
//! `createOffline` uses the canonical vanilla Minecraft offline identifier: a raw MD5 of
//! `OfflinePlayer:<exact-case name>` with RFC 4122 v3 version/variant bits (no namespace
//! prefix). Existing users are matched case-insensitively first.
//!
//! Concurrency: reads share the engine behind an [`RwLock`] and never block each other.
//! Writes serialise on a dedicated gate, then persist, append the audit entry, reload the
//! engine from storage, and swap it in, holding the engine lock only to clone the record
//! being mutated and to install the reloaded engine.

use std::collections::{BTreeMap, BTreeSet};
use std::iter::Peekable;
use std::str::Chars;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard};

use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::api::{ParentMode, TempModifier, WriteResponse};
use crate::context::validate_contexts;
use crate::local::bundle::{ExportBundle, ImportSummary};
use crate::local::editor::{
    self, EditorApplySummary, EditorSavePayload, EditorSessionData, EditorSessionMetadata,
    TreeSessionData, TreeSessionMetadata,
};
use crate::local::engine::{EngineConfig, LocalEngine, now_unix};
use crate::local::model::{Affix, Group, Inheritance, LogEntry, MetaEntry, Node, Track, User};
use crate::local::storage::{BatchChanges, DEFAULT_GROUP, JsonStorage, LocalStorage};
use crate::model::{
    BulkConstraint, BulkUpdateRequest, BulkUpdateSummary, CheckResponse, CreatedSession,
    GroupRecordResponse, GroupRef, Health, MutationResponse, Revision, SearchHit, SearchResponse,
    Snapshot, TrackRecordResponse, UserRecordResponse, UserSummary, UsersPage,
};
use crate::{Error, Result};

/// Actor recorded for writes that do not name one.
pub const DEFAULT_ACTOR: &str = "standalone";

/// Page size used by [`LocalBackend::users_page`] when the caller passes `0`.
pub const DEFAULT_USERS_PAGE_LIMIT: usize = 50;

/// Largest page size honoured by [`LocalBackend::users_page`].
pub const MAX_USERS_PAGE_LIMIT: usize = 200;

/// Number of audit entries returned by [`LocalBackend::logs`] when the filter asks for `0`.
pub const DEFAULT_LOG_LIMIT: usize = 50;

/// Largest number of audit entries returned by [`LocalBackend::logs`].
pub const MAX_LOG_LIMIT: usize = 1000;

/// Revision reported by a freshly opened backend, matching `manager.New`.
const INITIAL_REVISION: u64 = 2;

/// Longest accepted group, track, or parent name, matching Gate's `^[a-z0-9_+-]{1,64}$`.
const MAX_ENTITY_NAME_LEN: usize = 64;

/// Longest accepted permission key in bytes.
const MAX_PERMISSION_KEY_LEN: usize = 256;

/// Longest accepted metadata key in bytes.
const MAX_META_KEY_LEN: usize = 64;

/// Longest accepted metadata value in bytes.
const MAX_META_VALUE_LEN: usize = 1024;

/// Longest accepted prefix, suffix, or display name in bytes.
const MAX_AFFIX_VALUE_LEN: usize = 256;

/// Longest accepted username in bytes.
const MAX_USERNAME_LEN: usize = 64;

/// Filters accepted by [`LocalBackend::logs`], mirroring `GET /v1/logs` query parameters.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LogFilters {
    /// Maximum entries to return; `0` uses [`DEFAULT_LOG_LIMIT`] and values above
    /// [`MAX_LOG_LIMIT`] are capped.
    pub limit: usize,
    /// Keep entries whose target type matches case-insensitively (`user`, `group`, `track`,
    /// `general`).
    pub target_type: Option<String>,
    /// Keep entries whose target matches case-insensitively.
    pub target: Option<String>,
    /// Keep entries recorded for this actor, matched case-insensitively.
    pub actor: Option<String>,
}

impl LogFilters {
    /// Returns true when `entry` satisfies every configured filter.
    fn matches(&self, entry: &LogEntry) -> bool {
        matches_filter(self.target_type.as_deref(), &entry.target_type)
            && matches_filter(self.target.as_deref(), &entry.target)
            && matches_filter(self.actor.as_deref(), &entry.actor)
    }

    /// Returns the effective page size.
    fn limit(&self) -> usize {
        match self.limit {
            0 => DEFAULT_LOG_LIMIT,
            limit => limit.min(MAX_LOG_LIMIT),
        }
    }
}

/// Scope accepted by [`LocalBackend::clear_user`], mirroring `POST /v1/users/{id}/clear`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClearScope {
    /// Drop every direct node, parent, metadata entry, and affix, then reset the primary
    /// group to the configured default.
    #[default]
    All,
    /// Drop direct permission nodes only.
    Permissions,
    /// Drop direct parent groups only, then reset the primary group to the configured
    /// default.
    Parents,
    /// Drop static metadata, metadata entries, prefixes, and suffixes.
    Meta,
}

impl ClearScope {
    /// Parses a `scope` value, returning a `400 invalid_scope` error for unknown input.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "all" => Ok(Self::All),
            "permissions" => Ok(Self::Permissions),
            "parents" => Ok(Self::Parents),
            "meta" => Ok(Self::Meta),
            _ => Err(Error::api(
                400,
                "invalid_scope",
                "scope must be all, permissions, parents, or meta",
            )),
        }
    }

    /// Returns the wire spelling of this scope.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Permissions => "permissions",
            Self::Parents => "parents",
            Self::Meta => "meta",
        }
    }

    /// Returns the audit action recorded for this scope.
    const fn audit_action(self) -> &'static str {
        match self {
            Self::All => "Cleared all user data",
            Self::Permissions => "Cleared user permissions",
            Self::Parents => "Cleared user parents",
            Self::Meta => "Cleared user metadata",
        }
    }
}

/// Gate's API surface backed by a local store.
///
/// The store is a type parameter so one implementation serves both the canonical JSON
/// directory and, behind the `sqlite` feature, Gate's relational schema: see
/// [`StandaloneStore`](crate::local::storage::StandaloneStore). Construct with
/// [`LocalBackend::new`] (or [`LocalBackend::with_defaults`]) and reuse the single instance:
/// it owns the revision counter and the engine snapshot every read uses.
#[derive(Debug)]
pub struct LocalBackend<S = JsonStorage> {
    storage: S,
    engine: RwLock<LocalEngine>,
    revision: AtomicU64,
    actor: String,
    write_gate: Mutex<()>,
}

impl<S: LocalStorage> LocalBackend<S> {
    /// Seeds storage defaults, then loads the engine that serves every read.
    ///
    /// `actor` labels audit entries for writes that do not name an actor of their own.
    pub fn new(storage: S, config: EngineConfig, actor: impl Into<String>) -> Result<Self> {
        storage.ensure_defaults()?;
        let engine = LocalEngine::from_storage(&storage, config.clone())?;
        let actor = actor.into();
        Ok(Self {
            storage,
            engine: RwLock::new(engine),
            revision: AtomicU64::new(INITIAL_REVISION),
            actor: if actor.trim().is_empty() {
                DEFAULT_ACTOR.to_owned()
            } else {
                actor
            },
            write_gate: Mutex::new(()),
        })
    }

    /// Opens a backend with default engine settings and the [`DEFAULT_ACTOR`] label.
    pub fn with_defaults(storage: S) -> Result<Self> {
        Self::new(storage, EngineConfig::default(), DEFAULT_ACTOR)
    }

    /// Returns the storage this backend reads and writes.
    #[must_use]
    pub const fn storage(&self) -> &S {
        &self.storage
    }

    /// Returns the engine settings used for evaluation and for every reload.
    #[must_use]
    pub fn config(&self) -> EngineConfig {
        self.engine().config().clone()
    }

    /// Returns the actor label used when a write does not name one.
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// Reports whether audit logging is currently enabled for this backend.
    #[must_use]
    pub fn is_audit_log_enabled(&self) -> bool {
        self.engine().config().audit_log_enabled
    }

    /// Enables or disables recording administrative audit log entries, matching Gate's
    /// `SetAuditLogEnabled`.
    pub fn set_audit_log_enabled(&self, enabled: bool) {
        self.engine
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .config_mut()
            .audit_log_enabled = enabled;
    }

    /// Removes expired temporary nodes, parents, affixes, and metadata across all users and
    /// groups at the current Unix time, returning how many entities changed.
    pub fn cleanup_expired(&self) -> Result<usize> {
        self.cleanup_expired_at(now_unix())
    }

    /// Removes expired temporary records across all users and groups as of `now` (Unix seconds).
    ///
    /// Persists only modified records, reloads the engine, and bumps the revision when at least
    /// one entity had expired entries removed (matching Gate's `cleanupExpired`).
    pub fn cleanup_expired_at(&self, now: i64) -> Result<usize> {
        let _gate = self.write_gate();
        let mut changed_users = Vec::new();
        let mut changed_groups = Vec::new();
        {
            let engine = self.engine();
            let data = engine.data();
            for user in data.users.values() {
                let mut copy = user.clone();
                if copy.clean_expired(now) > 0 {
                    changed_users.push(copy);
                }
            }
            for group in data.groups.values() {
                let mut copy = group.clone();
                if copy.clean_expired(now) > 0 {
                    changed_groups.push(copy);
                }
            }
        }
        let changed = changed_users.len() + changed_groups.len();
        if changed == 0 {
            return Ok(0);
        }
        for user in &changed_users {
            self.storage.save_user(user)?;
        }
        for group in &changed_groups {
            self.storage.save_group(group)?;
        }
        self.reload_engine()?;
        self.bump_revision();
        Ok(changed)
    }

    // -------------------------------------------------------------------------
    // Reads
    // -------------------------------------------------------------------------

    /// Mirrors `GET /v1/health`.
    #[must_use]
    pub fn health(&self) -> Health {
        Health {
            status: "ok".to_owned(),
            schema_version: 1,
            revision: self.current_revision(),
            write_enabled: true,
            sse_enabled: false,
        }
    }

    /// Mirrors `GET /v1/revision`.
    #[must_use]
    pub fn revision(&self) -> Revision {
        Revision {
            revision: self.current_revision(),
        }
    }

    /// Re-reads the backing store from disk and swaps in a fresh engine.
    ///
    /// This is the standalone counterpart of Gate's `POST /v1/reload`: external edits
    /// to the JSON directory or SQLite file become visible without restarting the server.
    pub fn reload_from_storage(&self, actor: Option<&str>) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let _gate = self.write_gate();
        // Validate the backing store before recording success, then reload once more so the
        // fresh audit entry is visible in the in-memory engine immediately.
        self.reload_engine()?;
        self.append_entry(
            &actor,
            "general",
            "system",
            "Reloaded permissions from storage",
        )?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `POST /v1/check` by evaluating through the local engine.
    ///
    /// The returned `source` label is byte-identical to Gate's, for example `user:direct`,
    /// `group:vip`, or `group:vip:wildcard (kit.*)`.
    #[must_use]
    pub fn check(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> CheckResponse {
        let result = self.engine().check(uuid, permission, contexts);
        CheckResponse {
            value: result.value.wire().to_owned(),
            source: result.source,
            revision: self.current_revision(),
        }
    }

    /// Evaluates a permission for a group through the full engine.
    ///
    /// Considers direct nodes, inherited parents, wildcards, `r=` regexes, contexts, and
    /// expiry. Returns a `404 group_not_found` error for an unknown group.
    pub fn group_check(
        &self,
        name: &str,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Result<CheckResponse> {
        let group = self.find_group(name)?;
        let result =
            self.engine()
                .group_permission_value_at(Some(&group), permission, contexts, now_unix());
        Ok(CheckResponse {
            value: result.value.wire().to_owned(),
            source: result.source,
            revision: self.current_revision(),
        })
    }

    /// Mirrors `GET /v1/users/{id}` for a UUID or a stored username.
    ///
    /// Returns a `404 user_not_found` API error when the identifier matches nothing.
    pub fn user_record(&self, id: &str) -> Result<UserRecordResponse> {
        let user = self.find_user(id)?;
        Ok(UserRecordResponse {
            revision: self.current_revision(),
            user: to_value(&user, "user")?,
        })
    }

    /// Mirrors `GET /v1/users?group=&limit=&offset=`.
    ///
    /// `limit` is clamped to `1..=200` with `0` meaning [`DEFAULT_USERS_PAGE_LIMIT`], and
    /// `group` filters on the primary group or an unexpired direct parent. Users are ordered
    /// by lowercase username, then UUID, exactly like `Manager.ListUsers`.
    #[must_use]
    pub fn users_page(&self, limit: usize, offset: usize, group: Option<&str>) -> UsersPage {
        let revision = self.current_revision();
        let limit = match limit {
            0 => DEFAULT_USERS_PAGE_LIMIT,
            limit => limit.clamp(1, MAX_USERS_PAGE_LIMIT),
        };
        let filter = group
            .map(|group| group.trim().to_ascii_lowercase())
            .filter(|group| !group.is_empty());
        let now = now_unix();

        let engine = self.engine();
        let mut matched: Vec<&User> = engine
            .data()
            .users
            .values()
            .filter(|user| match filter.as_deref() {
                Some(group) => user_in_group(user, group, now),
                None => true,
            })
            .collect();
        matched.sort_by(|left, right| {
            left.username
                .to_lowercase()
                .cmp(&right.username.to_lowercase())
                .then_with(|| left.uuid.to_string().cmp(&right.uuid.to_string()))
        });

        let total = matched.len();
        let users = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|user| UserSummary {
                uuid: Some(user.uuid),
                username: user.username.clone(),
                primary_group: user.primary_group.clone(),
                parents: to_value(&user.parents, "parents")
                    .unwrap_or_else(|_| Value::Array(Vec::new())),
                node_count: user.nodes.len(),
            })
            .collect();

        UsersPage {
            revision,
            total,
            limit,
            offset,
            users,
        }
    }

    /// Mirrors `GET /v1/groups`.
    ///
    /// Groups are ordered by descending weight, then ascending name.
    #[must_use]
    pub fn groups(&self) -> Value {
        let revision = self.current_revision();
        let engine = self.engine();
        let mut groups: Vec<&Group> = engine.data().groups.values().collect();
        groups.sort_by(|left, right| {
            right
                .weight
                .cmp(&left.weight)
                .then_with(|| left.name.cmp(&right.name))
        });
        json!({ "revision": revision, "groups": groups })
    }

    /// Returns sorted unique permission node keys stored on groups and users.
    #[must_use]
    pub fn stored_permission_keys(&self) -> Vec<String> {
        let engine = self.engine();
        let data = engine.data();
        let mut keys = BTreeSet::new();
        for group in data.groups.values() {
            for node in &group.nodes {
                let key = node.key.trim();
                if !key.is_empty() {
                    keys.insert(key.to_owned());
                }
            }
        }
        for user in data.users.values() {
            for node in &user.nodes {
                let key = node.key.trim();
                if !key.is_empty() {
                    keys.insert(key.to_owned());
                }
            }
        }
        keys.into_iter().collect()
    }

    /// Mirrors `GET /v1/groups/{name}`.
    ///
    /// Returns a `404 group_not_found` API error for unknown groups.
    pub fn group_record(&self, name: &str) -> Result<GroupRecordResponse> {
        let group = self.find_group(name)?;
        Ok(GroupRecordResponse {
            revision: self.current_revision(),
            group: to_value(&group, "group")?,
        })
    }

    /// Mirrors `GET /v1/groups/{name}/members`.
    ///
    /// Each member reports `permanent`, plus `expiry` and `contexts` when the parent link
    /// carries them. Returns a `404 group_not_found` API error for unknown groups.
    pub fn group_members(&self, name: &str) -> Result<Value> {
        let name = self.normalize_group_name(name)?;
        let revision = self.current_revision();
        let engine = self.engine();
        if !engine.data().groups.contains_key(&name) {
            return Err(group_not_found());
        }
        let now = now_unix();

        let mut members: Vec<(&User, Option<&Inheritance>)> = Vec::new();
        for user in engine.data().users.values() {
            if user.primary_group.eq_ignore_ascii_case(&name) {
                members.push((user, None));
                continue;
            }
            let best = user
                .parents
                .iter()
                .filter(|parent| {
                    parent.group.eq_ignore_ascii_case(&name) && !parent.is_expired(now)
                })
                .max_by_key(|parent| match parent.expiry {
                    0 => i64::MAX,
                    expiry => expiry,
                });
            if let Some(parent) = best {
                members.push((user, Some(parent)));
            }
        }
        members.sort_by(|left, right| {
            left.0
                .username
                .to_lowercase()
                .cmp(&right.0.username.to_lowercase())
                .then_with(|| left.0.uuid.to_string().cmp(&right.0.uuid.to_string()))
        });

        let entries: Vec<Value> = members
            .into_iter()
            .map(|(user, parent)| {
                let mut object = Map::new();
                object.insert("uuid".to_owned(), json!(user.uuid));
                object.insert("username".to_owned(), json!(user.username));
                object.insert("primaryGroup".to_owned(), json!(user.primary_group));
                match parent {
                    Some(parent) => {
                        object.insert("permanent".to_owned(), json!(parent.expiry <= 0));
                        if parent.expiry > 0 {
                            object.insert("expiry".to_owned(), json!(parent.expiry));
                        }
                        if !parent.contexts.is_empty() {
                            object.insert("contexts".to_owned(), json!(parent.contexts));
                        }
                    }
                    None => {
                        object.insert("permanent".to_owned(), json!(true));
                    }
                }
                Value::Object(object)
            })
            .collect();

        Ok(json!({ "revision": revision, "group": name, "members": entries }))
    }

    /// Mirrors `GET /v1/tracks`, ordered by ascending track name.
    #[must_use]
    pub fn tracks(&self) -> Value {
        let revision = self.current_revision();
        let engine = self.engine();
        let mut tracks: Vec<&Track> = engine.data().tracks.values().collect();
        tracks.sort_by(|left, right| left.name.cmp(&right.name));
        json!({ "revision": revision, "tracks": tracks })
    }

    /// Mirrors `GET /v1/tracks/{name}`.
    ///
    /// Returns a `404 track_not_found` API error for unknown tracks.
    pub fn track_record(&self, name: &str) -> Result<TrackRecordResponse> {
        let track = self.find_track(name)?;
        Ok(TrackRecordResponse {
            revision: self.current_revision(),
            track: to_value(&track, "track")?,
        })
    }

    /// Mirrors `GET /v1/logs`, newest entry first.
    #[must_use]
    pub fn logs(&self, filters: &LogFilters) -> Value {
        let revision = self.current_revision();
        let limit = filters.limit();
        let engine = self.engine();
        let entries: Vec<&LogEntry> = engine
            .data()
            .logs
            .iter()
            .rev()
            .filter(|entry| filters.matches(entry))
            .take(limit)
            .collect();
        json!({ "revision": revision, "logs": entries })
    }
    // -------------------------------------------------------------------------
    // User writes
    // -------------------------------------------------------------------------

    /// Mirrors `POST /v1/users`.
    ///
    /// A supplied UUID creates or updates that record; otherwise `username` is resolved to a
    /// stored user, and an unknown name requires `create_offline`, which standalone mode
    /// cannot synthesize and reports as [`Error::Unsupported`]. An explicit `primary_group`
    /// must already exist.
    pub fn ensure_user(
        &self,
        uuid: Option<Uuid>,
        username: &str,
        primary_group: Option<&str>,
        create_offline: bool,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let username = username.trim().to_owned();
        if username.len() > MAX_USERNAME_LEN || !safe_text(&username) {
            return Err(Error::api(
                400,
                "invalid_username",
                "username must be 1-64 printable characters",
            ));
        }

        let explicit_primary = match primary_group
            .map(str::trim)
            .filter(|group| !group.is_empty())
        {
            Some(group) => Some(self.require_group_exists(group)?),
            None => None,
        };

        let subject = match uuid {
            Some(uuid) => {
                if uuid.is_nil() {
                    return Err(Error::api(400, "invalid_uuid", "uuid cannot be nil"));
                }
                uuid
            }
            None => {
                if username.is_empty() {
                    return Err(Error::api(
                        400,
                        "invalid_body",
                        "either uuid or username is required",
                    ));
                }
                match self.find_user(&username) {
                    Ok(user) => user.uuid,
                    Err(_) if create_offline => offline_player_uuid(&username),
                    Err(error) => return Err(error),
                }
            }
        };

        let _gate = self.write_gate();
        let existing = self.user_by_uuid(subject);
        let created = existing.is_none();
        let mut user = existing.unwrap_or_else(|| {
            let mut user = User::new(subject, String::new());
            user.primary_group = self.default_group();
            user
        });

        let audit = if created {
            user.username = username;
            if let Some(group) = &explicit_primary {
                user.primary_group = group.clone();
            }
            Some(format!(
                "Created user (primaryGroup: {})",
                user.primary_group
            ))
        } else {
            let mut renamed = false;
            if !username.is_empty() && user.username != username {
                user.username = username;
                renamed = true;
            }
            let mut primary_changed = false;
            if let Some(group) = &explicit_primary
                && !user.primary_group.eq_ignore_ascii_case(group)
            {
                user.primary_group = group.clone();
                primary_changed = true;
            }
            if renamed {
                Some(format!("Updated username to {}", user.username))
            } else if primary_changed {
                Some(format!("Set primary group to '{}'", user.primary_group))
            } else {
                None
            }
        };

        self.finish_user(user, &actor, audit)
    }

    /// Creates or renames an online player record on join without appending an audit-log entry.
    ///
    /// Routine player joins and username updates must not evict real administrative audit entries
    /// from the 1000-entry cap (matching Gate's `EnsureOnlineUser`).
    pub fn ensure_online_user(&self, uuid: Uuid, username: &str) -> Result<MutationResponse> {
        if uuid.is_nil() {
            return Err(Error::api(400, "invalid_uuid", "uuid cannot be nil"));
        }
        let username = username.trim().to_owned();
        if username.len() > MAX_USERNAME_LEN || !safe_text(&username) {
            return Err(Error::api(
                400,
                "invalid_username",
                "username must be 1-64 printable characters",
            ));
        }
        let _gate = self.write_gate();
        let mut user = match self.user_by_uuid(uuid) {
            Some(existing) => {
                if username.is_empty() || existing.username == username {
                    return Ok(self.idle_response());
                }
                let mut updated = existing;
                updated.username = username;
                updated
            }
            None => {
                let mut created = User::new(uuid, username);
                created.primary_group = self.default_group();
                created
            }
        };
        if user.primary_group.trim().is_empty() {
            user.primary_group = self.default_group();
        }
        self.storage.save_user(&user)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `DELETE /v1/users/{id}`.
    ///
    /// Returns a `404 user_not_found` API error when the record is absent.
    pub fn delete_user(&self, id: &str, actor: Option<&str>) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let subject = self.write_subject(id)?;
        let _gate = self.write_gate();
        let Some(user) = self.user_by_uuid(subject) else {
            return Err(user_not_found());
        };
        let target = user_target(&user);
        self.storage.delete_user(subject)?;
        self.append_entry(&actor, "user", &target, "Deleted user")?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `POST /v1/users/{id}/permissions`.
    ///
    /// A matching key with equal contexts is replaced in place, otherwise the node is
    /// appended. `duration_seconds` above zero stores a temporary node that expires that
    /// many seconds from now; `0` or a negative value stores a permanent one. An unknown
    /// UUID creates the user record, like Gate's write path.
    pub fn set_permission(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.set_permission_with_modifier(
            id,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
    }

    /// Mirrors `POST /v1/users/{id}/permissions` with an explicit collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn set_permission_with_modifier(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_user(id, actor, |user| {
            push_node(
                &mut user.nodes,
                Node {
                    key: key.clone(),
                    value,
                    expiry,
                    contexts: contexts.clone(),
                },
                modifier,
                now,
            )?;
            Ok(Some(format!("Set permission '{key}' to {value}")))
        })
    }

    /// Mirrors `DELETE /v1/users/{id}/permissions`.
    ///
    /// Returns a `404 node_not_found` API error when no node matches the key and contexts.
    pub fn unset_permission(
        &self,
        id: &str,
        key: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        self.mutate_user(id, actor, |user| {
            if !remove_node(&mut user.nodes, &key, contexts) {
                return Err(Error::api(
                    404,
                    "node_not_found",
                    "permission node does not exist",
                ));
            }
            Ok(Some(format!("Unset permission '{key}'")))
        })
    }

    /// Mirrors `POST /v1/users/{id}/parents`.
    ///
    /// The parent group must exist and the link is stored with `contexts`. `mode` decides
    /// what happens to an existing link with the same group and contexts: [`ParentMode::Add`]
    /// and [`ParentMode::Set`] give it the requested expiry, while
    /// [`ParentMode::Accumulate`] stacks `duration_seconds` onto it the way Gate's
    /// `accumulate` modifier does. `set_primary` also points the primary group at the
    /// parent.
    #[allow(clippy::too_many_arguments)]
    pub fn add_parent(
        &self,
        id: &str,
        group: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        set_primary: bool,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let group = self.require_group_exists(group)?;
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_user(id, actor, |user| {
            push_parent(
                &mut user.parents,
                Inheritance {
                    group: group.clone(),
                    expiry,
                    contexts: contexts.clone(),
                },
                mode,
                now,
            )?;
            if set_primary || (mode == ParentMode::Set && contexts.is_empty()) {
                user.primary_group = group.clone();
            }
            Ok(Some(match mode {
                ParentMode::Accumulate => format!("Accumulated parent group '{group}'"),
                ParentMode::Add | ParentMode::Set | ParentMode::Replace | ParentMode::Deny => {
                    format!("Added parent group '{group}'")
                }
            }))
        })
    }

    /// Serializes the whole store as Gate's export bundle, for `/stonyperms export`.
    ///
    /// Groups, tracks, and users are sorted by name and by UUID string like `ExportToFile`,
    /// so two exports of the same store produce the same file.
    pub fn export_bundle(&self, exported_by: Option<&str>) -> Result<ExportBundle> {
        let engine = self.engine();
        let data = engine.data();
        let mut bundle = ExportBundle::new(now_unix(), self.resolve_actor(exported_by));
        bundle.groups = data.groups.values().cloned().collect();
        bundle.tracks = data.tracks.values().cloned().collect();
        bundle.users = data.users.values().cloned().collect();
        drop(engine);
        bundle
            .groups
            .sort_by(|left, right| left.name.cmp(&right.name));
        bundle
            .tracks
            .sort_by(|left, right| left.name.cmp(&right.name));
        bundle.users.sort_by_key(|user| user.uuid.to_string());
        Ok(bundle)
    }

    /// Loads groups, tracks, and users from Gate's export bundle, for `/stonyperms import`.
    ///
    /// `replace` deletes every group, track, and user the bundle does not carry — the
    /// `default` group always survives — which is what Gate's `--replace` does. Without it
    /// the bundle is merged over the store. The audit log is left alone either way: it
    /// records what happened on this server, and a restore should not erase its own history.
    pub fn import_bundle(
        &self,
        bundle: &ExportBundle,
        replace: bool,
        actor: Option<&str>,
    ) -> Result<ImportSummary> {
        bundle.validate()?;
        let actor = self.resolve_actor(actor);
        let _gate = self.write_gate();
        let engine = self.engine();
        let mut candidate_groups = engine.data().groups.clone();
        let mut candidate_tracks = engine.data().tracks.clone();
        let mut candidate_users = engine.data().users.clone();
        let default_group = engine.default_group().to_owned();
        drop(engine);
        let had_default = candidate_groups
            .keys()
            .any(|name| name.eq_ignore_ascii_case(&default_group));

        let mut clean_groups = Vec::new();
        let mut imported_group_names = BTreeSet::new();
        for group in &bundle.groups {
            let mut record = group.clone();
            record.name = record.name.trim().to_ascii_lowercase();
            if record.name.is_empty() {
                continue;
            }
            let sanitized = editor::sanitize_editor_group(record)?;
            imported_group_names.insert(sanitized.name.clone());
            clean_groups.push(sanitized);
        }
        let add_default = !had_default && !imported_group_names.contains(&default_group);

        let mut deleted_group_set = BTreeSet::new();
        let mut batch = BatchChanges::default();
        if replace {
            for name in candidate_groups.keys() {
                if !imported_group_names.contains(name)
                    && !name.eq_ignore_ascii_case(&default_group)
                {
                    deleted_group_set.insert(name.clone());
                    batch.delete_groups.push(name.clone());
                }
            }
            for name in &deleted_group_set {
                candidate_groups.remove(name);
            }
        }
        for group in &clean_groups {
            candidate_groups.insert(group.name.clone(), group.clone());
        }
        if add_default {
            let fallback = Group::new(&default_group, 0);
            candidate_groups.insert(default_group.clone(), fallback.clone());
            batch.save_groups.push(fallback);
        }

        let final_group_names: BTreeSet<String> = candidate_groups.keys().cloned().collect();
        let mut clean_tracks = Vec::new();
        let mut imported_track_names = BTreeSet::new();
        for track in &bundle.tracks {
            let mut record = track.clone();
            record.name = record.name.trim().to_ascii_lowercase();
            if record.name.is_empty() {
                continue;
            }
            let sanitized = editor::sanitize_editor_track(record, &final_group_names)?;
            imported_track_names.insert(sanitized.name.clone());
            clean_tracks.push(sanitized);
        }
        if replace {
            for name in candidate_tracks.keys() {
                if !imported_track_names.contains(name) {
                    batch.delete_tracks.push(name.clone());
                }
            }
            for name in &batch.delete_tracks {
                candidate_tracks.remove(name);
            }
        }
        for track in &clean_tracks {
            candidate_tracks.insert(track.name.clone(), track.clone());
        }

        let mut clean_users = Vec::new();
        let mut imported_user_ids = BTreeSet::new();
        for user in &bundle.users {
            if user.uuid.is_nil() {
                continue;
            }
            let sanitized =
                editor::sanitize_editor_user_with_default(user.clone(), &default_group)?;
            imported_user_ids.insert(sanitized.uuid);
            clean_users.push(sanitized);
        }
        if replace {
            for uuid in candidate_users.keys() {
                if !imported_user_ids.contains(uuid) {
                    batch.delete_users.push(*uuid);
                }
            }
            for uuid in &batch.delete_users {
                candidate_users.remove(uuid);
            }
        }
        for user in &clean_users {
            candidate_users.insert(user.uuid, user.clone());
        }

        // Cascade any groups removed by `--replace` out of surviving groups, tracks, and users.
        let mut cascaded_groups = Vec::new();
        let mut cascaded_tracks = Vec::new();
        let mut cascaded_users = Vec::new();
        if !deleted_group_set.is_empty() {
            (cascaded_groups, cascaded_tracks, cascaded_users) = cascade_deleted_group_refs(
                &mut candidate_groups,
                &mut candidate_tracks,
                &mut candidate_users,
                &deleted_group_set,
                &default_group,
            );
        }

        if detect_inheritance_cycle(&candidate_groups).is_some() {
            return Err(inheritance_cycle());
        }

        let mut saved_groups: BTreeMap<String, Group> = BTreeMap::new();
        for group in clean_groups {
            saved_groups.insert(group.name.clone(), group);
        }
        for group in cascaded_groups {
            saved_groups.insert(group.name.clone(), group);
        }
        let groups = saved_groups.len();
        batch.save_groups.extend(saved_groups.into_values());

        let mut saved_tracks: BTreeMap<String, Track> = BTreeMap::new();
        for track in clean_tracks {
            saved_tracks.insert(track.name.clone(), track);
        }
        for track in cascaded_tracks {
            saved_tracks.insert(track.name.clone(), track);
        }
        let tracks = saved_tracks.len();
        batch.save_tracks.extend(saved_tracks.into_values());

        let mut saved_users: BTreeMap<Uuid, User> = BTreeMap::new();
        for user in clean_users {
            saved_users.insert(user.uuid, user);
        }
        for user in cascaded_users {
            saved_users.insert(user.uuid, user);
        }
        let users = saved_users.len();
        batch.save_users.extend(saved_users.into_values());

        if let Some(entry) = self.maybe_audit_entry(
            &actor,
            "general",
            "system",
            &format!(
                "Imported {groups} groups, {tracks} tracks, {users} users (replace={replace})"
            ),
        ) {
            batch.append_logs.push(entry);
        }

        self.storage.apply_batch(&batch)?;
        self.reload_engine()?;
        let revision = self.bump_revision();
        Ok(ImportSummary {
            groups,
            tracks,
            users,
            replaced: replace,
            revision,
        })
    }

    /// Mirrors `POST /v1/users/{id}/tracks/{track}`.
    ///
    /// Every parent link that belongs to the track and carries the same contexts is replaced by
    /// one link to `group`, and the primary group follows when it was the default or another
    /// member of the track — the same rules as `SetUserTrackGroup` in the Go manager.
    pub fn set_track(
        &self,
        id: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let actor = self.resolve_actor(actor);
        let track_name = entity_name(track).ok_or_else(invalid_track)?;
        let subject = self.write_subject(id)?;
        let Some(track) = self.track_by_name(&track_name) else {
            return Err(track_not_found());
        };
        let members = track_group_set(&track);
        let target = entity_name(group).ok_or_else(invalid_group)?;
        if !members.contains(&target) {
            return Err(Error::api(
                400,
                "invalid_request",
                format!("group '{target}' is not part of track '{}'", track.name),
            ));
        }
        let _gate = self.write_gate();
        let target = self.require_group_exists(&target)?;
        let default_group = self.default_group();
        let Some(mut user) = self.user_by_uuid(subject) else {
            return Err(user_not_found());
        };
        user.parents.retain(|parent| {
            !(members.contains(&parent.group.to_ascii_lowercase())
                && same_contexts(&parent.contexts, contexts))
        });
        push_parent(
            &mut user.parents,
            Inheritance {
                group: target.clone(),
                expiry: 0,
                contexts: contexts.clone(),
            },
            ParentMode::Add,
            now_unix(),
        )?;
        if contexts.is_empty() {
            let primary = user.primary_group.to_ascii_lowercase();
            if primary.is_empty()
                || primary == "default"
                || primary == default_group.to_ascii_lowercase()
                || members.contains(&primary)
            {
                user.primary_group = target.clone();
            }
        }
        self.finish_user(
            user,
            &actor,
            Some(format!("Set track '{}' group to '{target}'", track.name)),
        )
    }

    /// Mirrors `DELETE /v1/users/{id}/tracks/{track}`.
    pub fn clear_track(
        &self,
        id: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let actor = self.resolve_actor(actor);
        let track_name = entity_name(track).ok_or_else(invalid_track)?;
        let subject = self.write_subject(id)?;
        let Some(track) = self.track_by_name(&track_name) else {
            return Err(track_not_found());
        };
        let members = track_group_set(&track);
        let _gate = self.write_gate();
        let Some(mut user) = self.user_by_uuid(subject) else {
            return Err(user_not_found());
        };
        let before = user.parents.len();
        user.parents.retain(|parent| {
            !(members.contains(&parent.group.to_ascii_lowercase())
                && same_contexts(&parent.contexts, contexts))
        });
        let mut removed = user.parents.len() != before;
        if contexts.is_empty() && members.contains(&user.primary_group.to_ascii_lowercase()) {
            user.primary_group = self.default_group();
            removed = true;
        }
        if !removed {
            return Ok(self.idle_response());
        }
        self.finish_user(
            user,
            &actor,
            Some(format!("Cleared track '{}'", track.name)),
        )
    }

    /// Mirrors `POST /v1/groups/{name}/tracks/{track}`.
    pub fn set_group_track(
        &self,
        name: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let name = self.normalize_group_name(name)?;
        let track_name = entity_name(track).ok_or_else(invalid_track)?;
        let Some(track) = self.track_by_name(&track_name) else {
            return Err(track_not_found());
        };
        let members = track_group_set(&track);
        let target = entity_name(group).ok_or_else(invalid_group)?;
        if !members.contains(&target) {
            return Err(Error::api(
                400,
                "invalid_request",
                format!("group '{target}' is not part of track '{}'", track.name),
            ));
        }
        let target = self.require_group_exists(&target)?;
        if self.would_create_cycle(&name, &target) {
            return Err(inheritance_cycle());
        }
        let audit = format!("Set track '{}' parent to '{target}'", track.name);
        let contexts = contexts.clone();
        self.mutate_group(&name, actor, move |record| {
            record.parents.retain(|parent| {
                !(members.contains(&parent.group.to_ascii_lowercase())
                    && same_contexts(&parent.contexts, &contexts))
            });
            push_parent(
                &mut record.parents,
                Inheritance {
                    group: target.clone(),
                    expiry: 0,
                    contexts: contexts.clone(),
                },
                ParentMode::Add,
                now_unix(),
            )?;
            Ok(Some(audit.clone()))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/tracks/{track}`.
    pub fn clear_group_track(
        &self,
        name: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let track_name = entity_name(track).ok_or_else(invalid_track)?;
        let Some(track) = self.track_by_name(&track_name) else {
            return Err(track_not_found());
        };
        let members = track_group_set(&track);
        let audit = format!("Cleared track '{}'", track.name);
        let contexts = contexts.clone();
        self.mutate_group(name, actor, move |record| {
            let before = record.parents.len();
            record.parents.retain(|parent| {
                !(members.contains(&parent.group.to_ascii_lowercase())
                    && same_contexts(&parent.contexts, &contexts))
            });
            if record.parents.len() == before {
                return Ok(None);
            }
            Ok(Some(audit.clone()))
        })
    }

    /// Mirrors `DELETE /v1/users/{id}/parents/{group}`.
    ///
    /// Removing the current primary group resets it to the configured default. Returns a
    /// `404 parent_not_found` API error when no link matches, and `404 user_not_found` when
    /// the UUID has no stored record.
    pub fn remove_parent(
        &self,
        id: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.remove_parent_if(id, group, false, contexts, actor)
    }

    /// Mirrors `DELETE /v1/users/{id}/parents/{group}` with `tempOnly`.
    pub fn remove_parent_if(
        &self,
        id: &str,
        group: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let group = entity_name(group).ok_or_else(invalid_group)?;
        let default_group = self.default_group();
        self.mutate_user(id, actor, move |user| {
            if !remove_parent_if(&mut user.parents, &group, contexts, temp_only) {
                return Err(Error::api(
                    404,
                    "parent_not_found",
                    "parent group link does not exist",
                ));
            }
            if !temp_only && user.primary_group.eq_ignore_ascii_case(&group) {
                user.primary_group = default_group;
            }
            Ok(Some(format!("Removed parent group '{group}'")))
        })
    }

    /// Mirrors `PUT /v1/users/{id}/primary-group`.
    ///
    /// Adds a permanent global parent link when the user does not already inherit the group
    /// that way, then stores it as the primary group. An unchanged assignment is a no-op and
    /// does not bump the revision.
    pub fn set_primary_group(
        &self,
        id: &str,
        group: &str,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let group = self.require_group_exists(group)?;
        self.mutate_user(id, actor, |user| {
            let now = now_unix();
            let has_global_parent = user.parents.iter().any(|parent| {
                parent.group.eq_ignore_ascii_case(&group)
                    && parent.contexts.is_empty()
                    && !parent.is_expired(now)
            });
            if !has_global_parent {
                push_parent(
                    &mut user.parents,
                    Inheritance {
                        group: group.clone(),
                        expiry: 0,
                        contexts: BTreeMap::new(),
                    },
                    ParentMode::Add,
                    now_unix(),
                )?;
            }
            let unchanged = has_global_parent && user.primary_group.eq_ignore_ascii_case(&group);
            user.primary_group = group.clone();
            if unchanged {
                return Ok(None);
            }
            Ok(Some(format!("Set primary group to '{group}'")))
        })
    }

    /// Mirrors `PUT /v1/users/{id}/meta/{key}`.
    ///
    /// Metadata without contexts and without a duration lands in the static map and is
    /// mirrored by a permanent entry, matching the Go manager; contextual or temporary
    /// metadata is stored as an entry. `priority` breaks ties between entries that match
    /// equally well and defaults to `0`, the value Gate's route uses when the field is
    /// omitted.
    #[allow(clippy::too_many_arguments)]
    pub fn set_meta(
        &self,
        id: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.set_meta_with_modifier(
            id,
            key,
            value,
            priority,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
    }

    /// Mirrors `PUT /v1/users/{id}/meta/{key}` with an explicit collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn set_meta_with_modifier(
        &self,
        id: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        if value.len() > MAX_META_VALUE_LEN || !safe_text(value) {
            return Err(Error::api(
                400,
                "invalid_meta_value",
                "meta value must be at most 1024 bytes without control characters",
            ));
        }
        validate_api_contexts(contexts)?;
        let now = now_unix();
        let entry = MetaEntry {
            key: key.clone(),
            value: value.to_owned(),
            priority: priority.unwrap_or(0),
            expiry: resolve_expiry(now, duration_seconds),
            contexts: contexts.clone(),
        };
        self.mutate_user(id, actor, |user| {
            set_meta_entry(
                &mut user.meta,
                &mut user.meta_entries,
                &entry,
                modifier,
                now,
            )?;
            Ok(Some(format!("Set meta '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/users/{id}/permissions` with `tempOnly`.
    ///
    /// With `temp_only` a permanent node is left in place and only a temporary one is removed;
    /// without it the matching node goes regardless of expiry.
    pub fn unset_permission_if(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        self.mutate_user(id, actor, |user| {
            if !remove_node_if(&mut user.nodes, &key, contexts, temp_only) {
                return Err(Error::api(
                    404,
                    "node_not_found",
                    "permission node does not exist",
                ));
            }
            Ok(Some(format!("Unset permission '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/permissions` with `tempOnly`.
    pub fn group_unset_permission_if(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        self.mutate_group(name, actor, |group| {
            if !remove_node_if(&mut group.nodes, &key, contexts, temp_only) {
                return Err(Error::api(
                    404,
                    "node_not_found",
                    "permission node does not exist",
                ));
            }
            Ok(Some(format!("Unset permission '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/users/{id}/meta/{key}`.
    ///
    /// Without contexts every entry for the key is dropped; with contexts only matching
    /// entries are. Returns a `404 meta_not_found` API error when nothing matched.
    pub fn unset_meta(
        &self,
        id: &str,
        key: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        validate_api_contexts(contexts)?;
        self.mutate_user(id, actor, |user| {
            if !unset_meta_entry(&mut user.meta, &mut user.meta_entries, &key, contexts) {
                return Err(Error::api(404, "meta_not_found", "meta key does not exist"));
            }
            Ok(Some(format!("Unset meta '{key}'")))
        })
    }

    /// Mirrors `POST /v1/users/{id}/prefixes`.
    ///
    /// A matching priority with equal contexts is replaced, otherwise the affix is appended.
    /// A positive `duration_seconds` stores an affix that expires that many seconds from now.
    pub fn add_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
            TempModifier::Replace,
        )
    }

    /// Mirrors `POST /v1/users/{id}/prefixes` with `mode=set` and/or a collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn add_prefix_with_modifier(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
            modifier,
        )
    }

    /// Mirrors `POST /v1/users/{id}/prefixes` with `mode=set`.
    pub fn set_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            true,
            TempModifier::Replace,
        )
    }

    /// Mirrors `DELETE /v1/users/{id}/prefixes/{priority}`.
    ///
    /// Removes every prefix with that priority. Returns a `404 prefix_not_found` API error
    /// when none matched.
    pub fn remove_prefix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.remove_affix_match_impl(
            id,
            priority,
            None,
            false,
            &BTreeMap::new(),
            actor,
            AffixKind::Prefix,
            true,
        )
    }

    /// Mirrors `DELETE /v1/users/{id}/prefixes/{priority}` with value/contexts/tempOnly filters.
    #[allow(clippy::too_many_arguments)]
    pub fn remove_prefix_match(
        &self,
        id: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        self.remove_affix_match_impl(
            id,
            priority,
            value,
            temp_only,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
        )
    }

    /// Mirrors `POST /v1/users/{id}/suffixes`.
    pub fn add_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
            TempModifier::Replace,
        )
    }

    /// Mirrors `POST /v1/users/{id}/suffixes` with a collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn add_suffix_with_modifier(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
            modifier,
        )
    }

    /// Mirrors `POST /v1/users/{id}/suffixes` with `mode=set`.
    pub fn set_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.add_prefix_with_modifier_impl(
            id,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            true,
            TempModifier::Replace,
        )
    }

    /// Mirrors `DELETE /v1/users/{id}/suffixes/{priority}`.
    ///
    /// Returns a `404 suffix_not_found` API error when no suffix had that priority.
    pub fn remove_suffix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.remove_affix_match_impl(
            id,
            priority,
            None,
            false,
            &BTreeMap::new(),
            actor,
            AffixKind::Suffix,
            true,
        )
    }

    /// Mirrors `DELETE /v1/users/{id}/suffixes/{priority}` with value/contexts/tempOnly filters.
    #[allow(clippy::too_many_arguments)]
    pub fn remove_suffix_match(
        &self,
        id: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        self.remove_affix_match_impl(
            id,
            priority,
            value,
            temp_only,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
        )
    }

    /// Mirrors `POST /v1/users/{id}/promote`.
    ///
    /// Returns `409 track_conflict` at the top of the track, and `404 track_not_found` for an
    /// unknown track. A UUID without a stored record is created first, like Gate.
    pub fn promote(&self, id: &str, track: &str, actor: Option<&str>) -> Result<MutationResponse> {
        self.step_track(id, track, true, actor)
    }

    /// Mirrors `POST /v1/users/{id}/demote`.
    ///
    /// Returns `409 track_conflict` when the user is at the bottom of the track or is not on
    /// it at all, and `404 user_not_found` when the UUID has no stored record.
    pub fn demote(&self, id: &str, track: &str, actor: Option<&str>) -> Result<MutationResponse> {
        self.step_track(id, track, false, actor)
    }

    /// Mirrors `POST /v1/users/{id}/clear`.
    ///
    /// See [`ClearScope`] for what each scope drops.
    pub fn clear_user(
        &self,
        id: &str,
        scope: ClearScope,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let default_group = self.default_group();
        self.mutate_user(id, actor, move |user| {
            match scope {
                ClearScope::All => {
                    user.nodes.clear();
                    user.parents.clear();
                    user.meta.clear();
                    user.meta_entries.clear();
                    user.prefixes.clear();
                    user.suffixes.clear();
                    user.primary_group = default_group;
                }
                ClearScope::Permissions => user.nodes.clear(),
                ClearScope::Parents => {
                    user.parents.clear();
                    user.primary_group = default_group;
                }
                ClearScope::Meta => {
                    user.meta.clear();
                    user.meta_entries.clear();
                    user.prefixes.clear();
                    user.suffixes.clear();
                }
            }
            Ok(Some(scope.audit_action().to_owned()))
        })
    }

    // -------------------------------------------------------------------------
    // Group writes
    // -------------------------------------------------------------------------

    /// Mirrors `POST /v1/groups`.
    ///
    /// Returns `409 group_exists` when the name is taken.
    pub fn create_group(
        &self,
        name: &str,
        weight: i32,
        display_name: &str,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let name = entity_name(name).ok_or_else(invalid_group)?;
        if display_name.len() > MAX_AFFIX_VALUE_LEN || !safe_text(display_name) {
            return Err(Error::api(
                400,
                "invalid_body",
                "displayName must be at most 256 bytes without control characters",
            ));
        }
        let _gate = self.write_gate();
        if self.group_by_name(&name).is_some() {
            return Err(Error::api(409, "group_exists", "group already exists"));
        }
        let mut group = Group::new(&name, weight);
        group.display_name = display_name.to_owned();
        self.storage.save_group(&group)?;
        self.append_entry(
            &actor,
            "group",
            &name,
            &format!("Created group {name} (weight: {weight})"),
        )?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `PATCH /v1/groups/{name}`.
    ///
    /// At least one field is required; fields that already match are ignored, and an entirely
    /// unchanged patch is a no-op that leaves the revision alone.
    pub fn patch_group(
        &self,
        name: &str,
        weight: Option<i32>,
        display_name: Option<&str>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        if weight.is_none() && display_name.is_none() {
            return Err(Error::api(
                400,
                "invalid_body",
                "at least one of weight or displayName must be provided",
            ));
        }
        if let Some(display_name) = display_name
            && (display_name.len() > MAX_AFFIX_VALUE_LEN || !safe_text(display_name))
        {
            return Err(Error::api(
                400,
                "invalid_body",
                "displayName must be at most 256 bytes without control characters",
            ));
        }
        self.mutate_group(name, actor, move |group| {
            let mut changed = false;
            if let Some(weight) = weight
                && group.weight != weight
            {
                group.weight = weight;
                changed = true;
            }
            if let Some(display_name) = display_name
                && group.display_name != display_name
            {
                group.display_name = display_name.to_owned();
                changed = true;
            }
            if !changed {
                return Ok(None);
            }
            Ok(Some(format!(
                "Updated group settings (weight: {})",
                group.weight
            )))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}`.
    ///
    /// Returns `400 cannot_delete_default` for the default group and `404 group_not_found`
    /// for unknown names.
    pub fn delete_group(&self, name: &str, actor: Option<&str>) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let name = self.normalize_group_name(name)?;
        let default_group = self.default_group();
        if name == DEFAULT_GROUP || name == default_group {
            return Err(Error::api(
                400,
                "cannot_delete_default",
                "cannot delete the default group",
            ));
        }
        let _gate = self.write_gate();
        if self.group_by_name(&name).is_none() {
            return Err(group_not_found());
        }

        let engine = self.engine();
        let data = engine.data();
        let mut other_groups = Vec::new();
        for group in data.groups.values() {
            if group.name.eq_ignore_ascii_case(&name) {
                continue;
            }
            if group
                .parents
                .iter()
                .any(|parent| parent.group.eq_ignore_ascii_case(&name))
            {
                let mut copy = group.clone();
                copy.parents
                    .retain(|parent| !parent.group.eq_ignore_ascii_case(&name));
                other_groups.push(copy);
            }
        }
        let mut tracks = Vec::new();
        for track in data.tracks.values() {
            if track
                .groups
                .iter()
                .any(|group| group.eq_ignore_ascii_case(&name))
            {
                let mut copy = track.clone();
                copy.groups
                    .retain(|group| !group.eq_ignore_ascii_case(&name));
                tracks.push(copy);
            }
        }
        let mut users = Vec::new();
        for user in data.users.values() {
            let primary_match = user.primary_group.eq_ignore_ascii_case(&name);
            let parent_match = user
                .parents
                .iter()
                .any(|parent| parent.group.eq_ignore_ascii_case(&name));
            if !primary_match && !parent_match {
                continue;
            }
            let mut copy = user.clone();
            if primary_match {
                copy.primary_group.clone_from(&default_group);
            }
            if parent_match {
                copy.parents
                    .retain(|parent| !parent.group.eq_ignore_ascii_case(&name));
            }
            users.push(copy);
        }
        drop(engine);

        let mut batch = BatchChanges {
            save_groups: other_groups,
            save_tracks: tracks,
            save_users: users,
            delete_groups: vec![name.clone()],
            ..BatchChanges::default()
        };
        if let Some(entry) =
            self.maybe_audit_entry(&actor, "group", &name, &format!("Deleted group {name}"))
        {
            batch.append_logs.push(entry);
        }
        self.storage.apply_batch(&batch)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Renames a group, cascading every parent, track, and user reference.
    ///
    /// Mirrors Gate's `RenameGroup`: the configured default group and the literal
    /// `default` cannot be renamed, a missing source returns `404 group_not_found`, and
    /// a taken destination returns `409 group_exists`. All stored fields, including
    /// `metaEntries`, move with the group.
    pub fn rename_group(
        &self,
        old_name: &str,
        new_name: &str,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let old_name = old_name.trim().to_ascii_lowercase();
        let new_name = entity_name(new_name).ok_or_else(invalid_group)?;
        if old_name.is_empty() {
            return Err(invalid_group());
        }
        let default_group = self.default_group();
        if old_name == DEFAULT_GROUP || old_name == default_group {
            return Err(Error::api(
                400,
                "cannot_rename_default",
                "cannot rename the default group",
            ));
        }
        let _gate = self.write_gate();
        let Some(old_group) = self.group_by_name(&old_name) else {
            return Err(group_not_found());
        };
        if old_name == new_name {
            return Ok(self.idle_response());
        }
        if self.group_by_name(&new_name).is_some() {
            return Err(Error::api(409, "group_exists", "group already exists"));
        }

        let engine = self.engine();
        let data = engine.data();
        let mut other_groups = Vec::new();
        for group in data.groups.values() {
            if group.name.eq_ignore_ascii_case(&old_name) {
                continue;
            }
            if group
                .parents
                .iter()
                .any(|parent| parent.group.eq_ignore_ascii_case(&old_name))
            {
                let mut copy = group.clone();
                rewrite_inheritance_refs(&mut copy.parents, &old_name, &new_name);
                other_groups.push(copy);
            }
        }
        let mut tracks = Vec::new();
        for track in data.tracks.values() {
            if track
                .groups
                .iter()
                .any(|group| group.eq_ignore_ascii_case(&old_name))
            {
                let mut copy = track.clone();
                for group in &mut copy.groups {
                    if group.eq_ignore_ascii_case(&old_name) {
                        *group = new_name.clone();
                    }
                }
                tracks.push(copy);
            }
        }
        let mut users = Vec::new();
        for user in data.users.values() {
            let primary_match = user.primary_group.eq_ignore_ascii_case(&old_name);
            let parent_match = user
                .parents
                .iter()
                .any(|parent| parent.group.eq_ignore_ascii_case(&old_name));
            if !primary_match && !parent_match {
                continue;
            }
            let mut copy = user.clone();
            if primary_match {
                copy.primary_group.clone_from(&new_name);
            }
            if parent_match {
                rewrite_inheritance_refs(&mut copy.parents, &old_name, &new_name);
            }
            users.push(copy);
        }
        drop(engine);

        let mut renamed = old_group;
        renamed.name.clone_from(&new_name);
        rewrite_inheritance_refs(&mut renamed.parents, &old_name, &new_name);

        let mut save_groups = Vec::with_capacity(other_groups.len() + 1);
        save_groups.push(renamed);
        save_groups.extend(other_groups);
        let mut batch = BatchChanges {
            save_groups,
            save_tracks: tracks,
            save_users: users,
            delete_groups: vec![old_name.clone()],
            ..BatchChanges::default()
        };
        if let Some(entry) = self.maybe_audit_entry(
            &actor,
            "group",
            &new_name,
            &format!("Renamed group '{old_name}' to '{new_name}'"),
        ) {
            batch.append_logs.push(entry);
        }
        self.storage.apply_batch(&batch)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `POST /v1/groups/{name}/permissions`.
    ///
    /// `duration_seconds` above zero stores a temporary node, `0` or a negative value a
    /// permanent one.
    pub fn group_set_permission(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_set_permission_with_modifier(
            name,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/permissions` with an explicit collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn group_set_permission_with_modifier(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_group(name, actor, |group| {
            push_node(
                &mut group.nodes,
                Node {
                    key: key.clone(),
                    value,
                    expiry,
                    contexts: contexts.clone(),
                },
                modifier,
                now,
            )?;
            Ok(Some(format!("Set permission '{key}' to {value}")))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/permissions`.
    ///
    /// Returns a `404 node_not_found` API error when no node matches.
    pub fn group_unset_permission(
        &self,
        name: &str,
        key: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let key = permission_key(key)?;
        self.mutate_group(name, actor, |group| {
            if !remove_node(&mut group.nodes, &key, contexts) {
                return Err(Error::api(
                    404,
                    "node_not_found",
                    "permission node does not exist",
                ));
            }
            Ok(Some(format!("Unset permission '{key}'")))
        })
    }

    /// Mirrors `POST /v1/groups/{name}/parents`.
    ///
    /// The parent must exist and the inheritance graph must stay acyclic.
    pub fn group_add_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_parent_with_mode(name, parent, ParentMode::Add, 0, contexts, actor)
    }

    /// Mirrors `POST /v1/groups/{name}/parents` with duration and collision mode.
    #[allow(clippy::too_many_arguments)]
    pub fn group_add_parent_with_mode(
        &self,
        name: &str,
        parent: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let name = self.normalize_group_name(name)?;
        let parent = self.require_group_exists(parent)?;
        if parent == name {
            return Err(Error::api(
                400,
                "invalid_parent",
                "a group cannot inherit from itself",
            ));
        }
        if self.would_create_cycle(&name, &parent) {
            return Err(inheritance_cycle());
        }
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_group(&name, actor, |group| {
            push_parent(
                &mut group.parents,
                Inheritance {
                    group: parent.clone(),
                    expiry,
                    contexts: contexts.clone(),
                },
                mode,
                now,
            )?;
            Ok(Some(match mode {
                ParentMode::Accumulate => format!("Accumulated parent group '{parent}'"),
                ParentMode::Add | ParentMode::Set | ParentMode::Replace | ParentMode::Deny => {
                    format!("Added parent group '{parent}'")
                }
            }))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/parents/{parent}`.
    ///
    /// Returns a `404 parent_not_found` API error when no link matches.
    pub fn group_remove_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_remove_parent_if(name, parent, false, contexts, actor)
    }

    /// Mirrors `DELETE /v1/groups/{name}/parents/{parent}` with `tempOnly`.
    pub fn group_remove_parent_if(
        &self,
        name: &str,
        parent: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        let parent = entity_name(parent).ok_or_else(invalid_group)?;
        self.mutate_group(name, actor, |group| {
            if !remove_parent_if(&mut group.parents, &parent, contexts, temp_only) {
                return Err(Error::api(
                    404,
                    "parent_not_found",
                    "parent group link does not exist",
                ));
            }
            Ok(Some(format!("Removed parent group '{parent}'")))
        })
    }

    /// Mirrors `PUT /v1/groups/{name}/meta/{key}`.
    ///
    /// `priority` defaults to `0`, the value Gate's route uses when the field is omitted,
    /// and a positive `duration_seconds` stores an expiring entry.
    #[allow(clippy::too_many_arguments)]
    pub fn group_set_meta(
        &self,
        name: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_set_meta_with_modifier(
            name,
            key,
            value,
            priority,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
    }

    /// Mirrors `PUT /v1/groups/{name}/meta/{key}` with an explicit collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn group_set_meta_with_modifier(
        &self,
        name: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        if value.len() > MAX_META_VALUE_LEN || !safe_text(value) {
            return Err(Error::api(
                400,
                "invalid_meta_value",
                "meta value must be at most 1024 bytes without control characters",
            ));
        }
        validate_api_contexts(contexts)?;
        let now = now_unix();
        let entry = MetaEntry {
            key: key.clone(),
            value: value.to_owned(),
            priority: priority.unwrap_or(0),
            expiry: resolve_expiry(now, duration_seconds),
            contexts: contexts.clone(),
        };
        self.mutate_group(name, actor, |group| {
            set_meta_entry(
                &mut group.meta,
                &mut group.meta_entries,
                &entry,
                modifier,
                now,
            )?;
            Ok(Some(format!("Set meta '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/users/{id}/meta/{key}` with `tempOnly`.
    pub fn unset_meta_if(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        validate_api_contexts(contexts)?;
        self.mutate_user(id, actor, |user| {
            if !unset_meta_entry_if(
                &mut user.meta,
                &mut user.meta_entries,
                &key,
                contexts,
                temp_only,
            ) {
                return Err(Error::api(404, "meta_not_found", "meta key does not exist"));
            }
            Ok(Some(format!("Unset meta '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/meta/{key}` with `tempOnly`.
    pub fn group_unset_meta_if(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        validate_api_contexts(contexts)?;
        self.mutate_group(name, actor, |group| {
            if !unset_meta_entry_if(
                &mut group.meta,
                &mut group.meta_entries,
                &key,
                contexts,
                temp_only,
            ) {
                return Err(Error::api(404, "meta_not_found", "meta key does not exist"));
            }
            Ok(Some(format!("Unset meta '{key}'")))
        })
    }

    /// Mirrors `DELETE /v1/groups/{name}/meta/{key}`.
    ///
    /// Returns a `404 meta_not_found` API error when nothing matched.
    pub fn group_unset_meta(
        &self,
        name: &str,
        key: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let key = meta_key(key)?;
        validate_api_contexts(contexts)?;
        self.mutate_group(name, actor, |group| {
            if !unset_meta_entry(&mut group.meta, &mut group.meta_entries, &key, contexts) {
                return Err(Error::api(404, "meta_not_found", "meta key does not exist"));
            }
            Ok(Some(format!("Unset meta '{key}'")))
        })
    }

    /// Mirrors `POST /v1/groups/{name}/prefixes`.
    pub fn group_add_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
            TempModifier::Replace,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/prefixes` with a collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn group_add_prefix_with_modifier(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
            modifier,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/prefixes` with `mode=set`.
    pub fn group_set_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Prefix,
            true,
            TempModifier::Replace,
        )
    }

    /// Mirrors `DELETE /v1/groups/{name}/prefixes/{priority}`.
    pub fn group_remove_prefix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_remove_affix_match_impl(
            name,
            priority,
            None,
            false,
            &BTreeMap::new(),
            actor,
            AffixKind::Prefix,
            true,
        )
    }

    /// Mirrors `DELETE /v1/groups/{name}/prefixes/{priority}` with filters.
    #[allow(clippy::too_many_arguments)]
    pub fn group_remove_prefix_match(
        &self,
        name: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        self.group_remove_affix_match_impl(
            name,
            priority,
            value,
            temp_only,
            contexts,
            actor,
            AffixKind::Prefix,
            false,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/suffixes`.
    pub fn group_add_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
            TempModifier::Replace,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/suffixes` with a collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub fn group_add_suffix_with_modifier(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
            modifier,
        )
    }

    /// Mirrors `POST /v1/groups/{name}/suffixes` with `mode=set`.
    pub fn group_set_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_add_prefix_with_modifier_impl(
            name,
            value,
            priority,
            duration_seconds,
            contexts,
            actor,
            AffixKind::Suffix,
            true,
            TempModifier::Replace,
        )
    }

    /// Mirrors `DELETE /v1/groups/{name}/suffixes/{priority}`.
    pub fn group_remove_suffix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.group_remove_affix_match_impl(
            name,
            priority,
            None,
            false,
            &BTreeMap::new(),
            actor,
            AffixKind::Suffix,
            true,
        )
    }

    /// Mirrors `DELETE /v1/groups/{name}/suffixes/{priority}` with filters.
    #[allow(clippy::too_many_arguments)]
    pub fn group_remove_suffix_match(
        &self,
        name: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        validate_api_contexts(contexts)?;
        self.group_remove_affix_match_impl(
            name,
            priority,
            value,
            temp_only,
            contexts,
            actor,
            AffixKind::Suffix,
            false,
        )
    }

    // -------------------------------------------------------------------------
    // Track writes
    // -------------------------------------------------------------------------

    /// Mirrors `POST /v1/tracks`.
    ///
    /// Every progression group must exist, must be unique, and must match Gate's name
    /// pattern. Returns `409 track_exists` when the track name is taken.
    pub fn create_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let name = entity_name(name).ok_or_else(invalid_track)?;
        let normalized = self.validate_track_groups(groups)?;
        let _gate = self.write_gate();
        if self.track_by_name(&name).is_some() {
            return Err(Error::api(409, "track_exists", "track already exists"));
        }
        let mut track = Track::new(&name);
        track.groups = normalized;
        self.storage.save_track(&track)?;
        self.append_entry(&actor, "track", &name, &format!("Created track {name}"))?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Mirrors `PUT /v1/tracks/{name}`.
    ///
    /// Replaces the progression after validating every group. Returns `404 track_not_found`
    /// for unknown tracks.
    pub fn put_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        self.mutate_track(name, actor, |track| {
            track.groups = self.validate_track_groups(groups)?;
            Ok(Some(format!(
                "Updated track groups ({})",
                track.groups.len()
            )))
        })
    }

    /// Mirrors `DELETE /v1/tracks/{name}`.
    ///
    /// Returns `404 track_not_found` for unknown tracks.
    pub fn delete_track(&self, name: &str, actor: Option<&str>) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let name = self.normalize_track_name(name)?;
        let _gate = self.write_gate();
        if self.track_by_name(&name).is_none() {
            return Err(track_not_found());
        }
        self.storage.delete_track(&name)?;
        self.append_entry(&actor, "track", &name, &format!("Deleted track {name}"))?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Renames a track, persisting the new record and rolling it back if deleting the
    /// old name fails. Mirrors Gate's `RenameTrack`.
    pub fn rename_track(
        &self,
        old_name: &str,
        new_name: &str,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let old_name = old_name.trim().to_ascii_lowercase();
        let new_name = entity_name(new_name).ok_or_else(invalid_track)?;
        if old_name.is_empty() {
            return Err(invalid_track());
        }
        let _gate = self.write_gate();
        let Some(old_track) = self.track_by_name(&old_name) else {
            return Err(track_not_found());
        };
        if old_name == new_name {
            return Ok(self.idle_response());
        }
        if self.track_by_name(&new_name).is_some() {
            return Err(Error::api(409, "track_exists", "track already exists"));
        }
        let mut renamed = old_track;
        renamed.name.clone_from(&new_name);
        self.storage.save_track(&renamed)?;
        if let Err(error) = self.storage.delete_track(&old_name) {
            let _ = self.storage.delete_track(&new_name);
            return Err(error);
        }
        self.append_entry(
            &actor,
            "track",
            &new_name,
            &format!("Renamed track '{old_name}' to '{new_name}'"),
        )?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    // -------------------------------------------------------------------------
    // Bulk updates
    // -------------------------------------------------------------------------

    /// Mirrors `POST /v1/bulkupdate`.
    ///
    /// Validation, matching, and the reported counts follow `manager.runBulkUpdate`: `scope`
    /// selects users, groups, or both, `action` either rewrites every matching node or
    /// removes it, and every `where` clause must hold. A dry run reports the same counts
    /// without writing, auditing, or bumping the revision, so its summary carries the current
    /// revision while an applied run carries the new one.
    pub fn bulk_update(
        &self,
        request: &BulkUpdateRequest,
        actor: Option<&str>,
    ) -> Result<BulkUpdateSummary> {
        let plan = BulkPlan::validate(request)?;
        let actor = self.resolve_actor(actor);
        let _gate = self.write_gate();
        let mut summary = BulkUpdateSummary {
            dry_run: plan.dry_run,
            revision: self.current_revision(),
            ..BulkUpdateSummary::default()
        };
        let mut groups = Vec::new();
        let mut users = Vec::new();
        {
            let engine = self.engine();
            let data = engine.data();
            if matches!(plan.scope, BulkScope::All | BulkScope::Groups) {
                for group in data.groups.values() {
                    let (nodes, affected, changed) = apply_bulk_to_nodes(&group.nodes, &plan);
                    if !changed {
                        continue;
                    }
                    summary.groups_changed += 1;
                    summary.nodes_affected += affected;
                    if !plan.dry_run {
                        let mut next = group.clone();
                        next.nodes = nodes;
                        groups.push(next);
                    }
                }
            }
            if matches!(plan.scope, BulkScope::All | BulkScope::Users) {
                for user in data.users.values() {
                    let (nodes, affected, changed) = apply_bulk_to_nodes(&user.nodes, &plan);
                    if !changed {
                        continue;
                    }
                    summary.users_changed += 1;
                    summary.nodes_affected += affected;
                    if !plan.dry_run {
                        let mut next = user.clone();
                        next.nodes = nodes;
                        users.push(next);
                    }
                }
            }
        }
        if plan.dry_run || (groups.is_empty() && users.is_empty()) {
            return Ok(summary);
        }
        let mut batch = BatchChanges {
            save_groups: groups,
            save_users: users,
            ..BatchChanges::default()
        };
        if let Some(entry) =
            self.maybe_audit_entry(&actor, "general", "bulkupdate", &plan.audit(&summary))
        {
            batch.append_logs.push(entry);
        }
        self.storage.apply_batch(&batch)?;
        self.reload_engine()?;
        summary.revision = self.bump_revision();
        Ok(summary)
    }

    // -------------------------------------------------------------------------
    // Shared write path
    // -------------------------------------------------------------------------

    /// Applies `action` to a stored user, then persists, audits, reloads, and bumps.
    ///
    /// `Ok(None)` from `action` means nothing changed: no write, audit entry, or revision
    /// bump happens. A UUID without a record is created first, matching Gate's write path;
    /// usernames must already resolve.
    fn mutate_user<F>(&self, id: &str, actor: Option<&str>, action: F) -> Result<MutationResponse>
    where
        F: FnOnce(&mut User) -> Result<Option<String>>,
    {
        let actor = self.resolve_actor(actor);
        let subject = self.write_subject(id)?;
        let _gate = self.write_gate();
        let mut user = match self.user_by_uuid(subject) {
            Some(user) => user,
            None => {
                let mut user = User::new(subject, String::new());
                user.primary_group = self.default_group();
                user
            }
        };
        let audit = action(&mut user)?;
        self.finish_user(user, &actor, audit)
    }

    /// Persists `user` and its audit entry when `audit` reports a change, then reloads.
    fn finish_user(
        &self,
        user: User,
        actor: &str,
        audit: Option<String>,
    ) -> Result<MutationResponse> {
        let Some(audit) = audit else {
            return Ok(self.idle_response());
        };
        let target = user_target(&user);
        self.storage.save_user(&user)?;
        self.append_entry(actor, "user", &target, &audit)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Applies `action` to a stored group, then persists, audits, reloads, and bumps.
    fn mutate_group<F>(
        &self,
        name: &str,
        actor: Option<&str>,
        action: F,
    ) -> Result<MutationResponse>
    where
        F: FnOnce(&mut Group) -> Result<Option<String>>,
    {
        let actor = self.resolve_actor(actor);
        let name = self.normalize_group_name(name)?;
        let _gate = self.write_gate();
        let Some(mut group) = self.group_by_name(&name) else {
            return Err(group_not_found());
        };
        let Some(audit) = action(&mut group)? else {
            return Ok(self.idle_response());
        };
        self.storage.save_group(&group)?;
        self.append_entry(&actor, "group", &name, &audit)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Applies `action` to a stored track, then persists, audits, reloads, and bumps.
    fn mutate_track<F>(
        &self,
        name: &str,
        actor: Option<&str>,
        action: F,
    ) -> Result<MutationResponse>
    where
        F: FnOnce(&mut Track) -> Result<Option<String>>,
    {
        let actor = self.resolve_actor(actor);
        let name = self.normalize_track_name(name)?;
        let _gate = self.write_gate();
        let Some(mut track) = self.track_by_name(&name) else {
            return Err(track_not_found());
        };
        let Some(audit) = action(&mut track)? else {
            return Ok(self.idle_response());
        };
        self.storage.save_track(&track)?;
        self.append_entry(&actor, "track", &name, &audit)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Moves a user one step along `track`, mirroring `Manager.stepUserOnTrack`.
    fn step_track(
        &self,
        id: &str,
        track: &str,
        promote: bool,
        actor: Option<&str>,
    ) -> Result<MutationResponse> {
        let actor = self.resolve_actor(actor);
        let track_name = entity_name(track).ok_or_else(invalid_track)?;
        let subject = self.write_subject(id)?;
        let _gate = self.write_gate();

        let Some(track) = self.track_by_name(&track_name) else {
            return Err(track_not_found());
        };
        if track.groups.is_empty() {
            return Err(track_conflict("track contains no groups"));
        }

        let mut user = match self.user_by_uuid(subject) {
            Some(user) => user,
            None if promote => {
                let mut user = User::new(subject, String::new());
                user.primary_group = self.default_group();
                user
            }
            None => return Err(user_not_found()),
        };

        let now = now_unix();
        let mut current = String::new();
        for group in &track.groups {
            let on_group = user.primary_group.eq_ignore_ascii_case(group)
                || user.parents.iter().any(|parent| {
                    parent.contexts.is_empty()
                        && parent.group.eq_ignore_ascii_case(group)
                        && (parent.expiry <= 0 || parent.expiry > now)
                });
            if on_group {
                current = group.clone();
            }
        }

        let position = track
            .groups
            .iter()
            .position(|group| group.eq_ignore_ascii_case(&current));
        let next = if promote {
            match position {
                Some(index) => match track.groups.get(index + 1) {
                    Some(next) => next.clone(),
                    None => {
                        return Err(track_conflict(
                            "user is already at the highest group on track",
                        ));
                    }
                },
                None => track.groups[0].clone(),
            }
        } else {
            let Some(index) = position else {
                return Err(track_conflict("user is not on track"));
            };
            match index.checked_sub(1) {
                Some(index) => track.groups[index].clone(),
                None => {
                    return Err(track_conflict(
                        "user is already at the lowest group on track",
                    ));
                }
            }
        };

        let mut preserved_expiry: i64 = 0;
        if !current.is_empty() {
            let mut has_permanent = false;
            for parent in &user.parents {
                if parent.contexts.is_empty() && parent.group.eq_ignore_ascii_case(&current) {
                    if parent.expiry <= 0 {
                        has_permanent = true;
                        break;
                    }
                    if parent.expiry > now && parent.expiry > preserved_expiry {
                        preserved_expiry = parent.expiry;
                    }
                }
            }
            if has_permanent {
                preserved_expiry = 0;
            }
            remove_parent_if(&mut user.parents, &current, &BTreeMap::new(), false);
        }
        push_parent(
            &mut user.parents,
            Inheritance {
                group: next.clone(),
                expiry: preserved_expiry,
                contexts: BTreeMap::new(),
            },
            ParentMode::Add,
            now,
        )?;
        user.primary_group = next.clone();

        let verb = if promote { "Promoted" } else { "Demoted" };
        let target = user_target(&user);
        let audit = format!("{verb} along track '{track_name}' ({current} -> {next})");
        self.storage.save_user(&user)?;
        self.append_entry(&actor, "user", &target, &audit)?;
        self.reload_engine()?;
        Ok(self.mutation_response())
    }

    /// Adds or sets a prefix or suffix on a user.
    #[allow(clippy::too_many_arguments)]
    fn add_prefix_with_modifier_impl(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
        kind: AffixKind,
        set_in_context: bool,
        modifier: TempModifier,
    ) -> Result<MutationResponse> {
        validate_affix(value, contexts)?;
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_user(id, actor, |user| {
            push_affix(
                user_affixes_mut(user, kind),
                Affix {
                    priority,
                    value: value.to_owned(),
                    expiry,
                    contexts: contexts.clone(),
                },
                set_in_context,
                modifier,
                now,
            )?;
            Ok(Some(format!("Set {} (priority {priority})", kind.noun())))
        })
    }

    /// Removes matching prefixes or suffixes from a user.
    #[allow(clippy::too_many_arguments)]
    fn remove_affix_match_impl(
        &self,
        id: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
        kind: AffixKind,
        legacy_priority_only: bool,
    ) -> Result<MutationResponse> {
        self.mutate_user(id, actor, |user| {
            let removed = if legacy_priority_only {
                remove_affix(user_affixes_mut(user, kind), priority)
            } else {
                remove_affix_match(
                    user_affixes_mut(user, kind),
                    priority,
                    value.unwrap_or_default(),
                    contexts,
                    temp_only,
                )
            };
            if !removed {
                return Err(Error::api(
                    404,
                    kind.not_found_code(),
                    kind.not_found_message(),
                ));
            }
            Ok(Some(format!(
                "Removed {} (priority {priority})",
                kind.noun()
            )))
        })
    }

    /// Adds or sets a prefix or suffix on a group.
    #[allow(clippy::too_many_arguments)]
    fn group_add_prefix_with_modifier_impl(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
        kind: AffixKind,
        set_in_context: bool,
        modifier: TempModifier,
    ) -> Result<MutationResponse> {
        validate_affix(value, contexts)?;
        let now = now_unix();
        let expiry = resolve_expiry(now, duration_seconds);
        self.mutate_group(name, actor, |group| {
            push_affix(
                group_affixes_mut(group, kind),
                Affix {
                    priority,
                    value: value.to_owned(),
                    expiry,
                    contexts: contexts.clone(),
                },
                set_in_context,
                modifier,
                now,
            )?;
            Ok(Some(format!("Set {} (priority {priority})", kind.noun())))
        })
    }

    /// Removes matching prefixes or suffixes from a group.
    #[allow(clippy::too_many_arguments)]
    fn group_remove_affix_match_impl(
        &self,
        name: &str,
        priority: i32,
        value: Option<&str>,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
        kind: AffixKind,
        legacy_priority_only: bool,
    ) -> Result<MutationResponse> {
        self.mutate_group(name, actor, |group| {
            let removed = if legacy_priority_only {
                remove_affix(group_affixes_mut(group, kind), priority)
            } else {
                remove_affix_match(
                    group_affixes_mut(group, kind),
                    priority,
                    value.unwrap_or_default(),
                    contexts,
                    temp_only,
                )
            };
            if !removed {
                return Err(Error::api(
                    404,
                    kind.not_found_code(),
                    kind.not_found_message(),
                ));
            }
            Ok(Some(format!(
                "Removed {} (priority {priority})",
                kind.noun()
            )))
        })
    }

    /// Returns true when adding `name -> parent` would make the inheritance graph cyclic.
    fn would_create_cycle(&self, name: &str, parent: &str) -> bool {
        let engine = self.engine();
        let data = engine.data();
        let target = name.trim().to_ascii_lowercase();
        let mut stack = vec![parent.trim().to_ascii_lowercase()];
        let mut visited = BTreeSet::new();
        while let Some(current) = stack.pop() {
            if current == target {
                return true;
            }
            if !visited.insert(current.clone()) {
                continue;
            }
            if let Some(group) = data.groups.get(&current) {
                for inherited in &group.parents {
                    let next = inherited.group.trim().to_ascii_lowercase();
                    if next == target {
                        return true;
                    }
                    stack.push(next);
                }
            }
        }
        false
    }

    /// Validates a track progression and returns it lowercased.
    fn validate_track_groups(&self, groups: &[String]) -> Result<Vec<String>> {
        let mut normalized = Vec::with_capacity(groups.len());
        for raw in groups {
            let name = entity_name(raw).ok_or_else(invalid_group)?;
            if normalized.contains(&name) {
                return Err(Error::api(
                    400,
                    "invalid_track",
                    format!("duplicate group '{name}' in track"),
                ));
            }
            if self.group_by_name(&name).is_none() {
                return Err(group_not_found());
            }
            normalized.push(name);
        }
        Ok(normalized)
    }

    // -------------------------------------------------------------------------
    // Lookups and small helpers
    // -------------------------------------------------------------------------

    /// Takes the shared engine guard, recovering from a poisoned writer.
    fn engine(&self) -> RwLockReadGuard<'_, LocalEngine> {
        self.engine.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Serialises writers; readers are unaffected while a write is in flight.
    fn write_gate(&self) -> MutexGuard<'_, ()> {
        self.write_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns the current revision.
    fn current_revision(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    /// Advances the revision and returns the new value.
    fn bump_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Returns the response for a completed mutation.
    fn mutation_response(&self) -> MutationResponse {
        MutationResponse {
            revision: self.bump_revision(),
            replayed: false,
        }
    }

    /// Returns the response for a request that changed nothing.
    fn idle_response(&self) -> MutationResponse {
        MutationResponse {
            revision: self.current_revision(),
            replayed: false,
        }
    }

    /// Resolves the actor label for one write.
    fn resolve_actor(&self, actor: Option<&str>) -> String {
        actor
            .map(str::trim)
            .filter(|actor| !actor.is_empty())
            .map_or_else(|| self.actor.clone(), str::to_owned)
    }

    /// Returns the configured default group.
    fn default_group(&self) -> String {
        self.engine().default_group().to_owned()
    }

    /// Appends one audit entry to storage unless audit logging is disabled.
    /// Builds an audit entry when audit logging is enabled.
    fn maybe_audit_entry(
        &self,
        actor: &str,
        target_type: &str,
        target: &str,
        action: &str,
    ) -> Option<LogEntry> {
        self.is_audit_log_enabled()
            .then(|| LogEntry::new(now_unix(), actor, target_type, target, action))
    }

    fn append_entry(
        &self,
        actor: &str,
        target_type: &str,
        target: &str,
        action: &str,
    ) -> Result<()> {
        let Some(entry) = self.maybe_audit_entry(actor, target_type, target, action) else {
            return Ok(());
        };
        self.storage.append_log(&entry)
    }

    /// Rebuilds the engine from storage and swaps it in.
    fn reload_engine(&self) -> Result<()> {
        let reloaded = LocalEngine::from_storage(&self.storage, self.config())?;
        *self.engine.write().unwrap_or_else(PoisonError::into_inner) = reloaded;
        Ok(())
    }

    /// Clones the stored user with `uuid`, if any.
    fn user_by_uuid(&self, uuid: Uuid) -> Option<User> {
        self.engine().data().users.get(&uuid).cloned()
    }

    /// Resolves a UUID string or username to one user record.
    fn find_user(&self, id: &str) -> Result<User> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(Error::api(
                400,
                "invalid_user",
                "user identifier cannot be empty",
            ));
        }
        let engine = self.engine();
        if let Ok(uuid) = Uuid::parse_str(trimmed) {
            return engine
                .data()
                .users
                .get(&uuid)
                .cloned()
                .ok_or_else(user_not_found);
        }
        engine
            .data()
            .users
            .values()
            .find(|user| user.username.eq_ignore_ascii_case(trimmed))
            .cloned()
            .ok_or_else(user_not_found)
    }

    /// Resolves a write subject to a UUID, failing closed for unknown usernames.
    fn write_subject(&self, id: &str) -> Result<Uuid> {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(Error::api(
                400,
                "invalid_user",
                "user identifier cannot be empty",
            ));
        }
        if let Ok(uuid) = Uuid::parse_str(trimmed) {
            if uuid.is_nil() {
                return Err(Error::api(400, "invalid_uuid", "uuid cannot be nil"));
            }
            return Ok(uuid);
        }
        self.find_user(trimmed).map(|user| user.uuid)
    }

    /// Clones the stored group with a normalized name, if any.
    fn group_by_name(&self, name: &str) -> Option<Group> {
        self.engine()
            .data()
            .groups
            .get(&name.trim().to_ascii_lowercase())
            .cloned()
    }

    /// Clones the stored track with a normalized name, if any.
    fn track_by_name(&self, name: &str) -> Option<Track> {
        self.engine()
            .data()
            .tracks
            .get(&name.trim().to_ascii_lowercase())
            .cloned()
    }

    /// Returns a stored group, or the `404 group_not_found` API error.
    fn find_group(&self, name: &str) -> Result<Group> {
        let name = self.normalize_group_name(name)?;
        self.group_by_name(&name).ok_or_else(group_not_found)
    }

    /// Returns a stored track, or the `404 track_not_found` API error.
    fn find_track(&self, name: &str) -> Result<Track> {
        let name = self.normalize_track_name(name)?;
        self.track_by_name(&name).ok_or_else(track_not_found)
    }

    /// Validates a group name referenced by a write and requires the group to exist.
    fn require_group_exists(&self, raw: &str) -> Result<String> {
        let name = entity_name(raw).ok_or_else(invalid_group)?;
        if self.group_by_name(&name).is_none() {
            return Err(group_not_found());
        }
        Ok(name)
    }

    /// Trims and lowercases a group name, rejecting the empty case like the API does.
    fn normalize_group_name(&self, raw: &str) -> Result<String> {
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(Error::api(
                400,
                "invalid_group",
                "group name cannot be empty",
            ));
        }
        Ok(name)
    }

    /// Trims and lowercases a track name, rejecting the empty case like the API does.
    fn normalize_track_name(&self, raw: &str) -> Result<String> {
        let name = raw.trim().to_ascii_lowercase();
        if name.is_empty() {
            return Err(Error::api(
                400,
                "invalid_track",
                "track name cannot be empty",
            ));
        }
        Ok(name)
    }
}

/// Which affix list a helper touches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AffixKind {
    /// Prefix list.
    Prefix,
    /// Suffix list.
    Suffix,
}

impl AffixKind {
    /// Returns the audit noun for this kind.
    const fn noun(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Suffix => "suffix",
        }
    }

    /// Returns the `404` code Gate uses when no affix matches.
    const fn not_found_code(self) -> &'static str {
        match self {
            Self::Prefix => "prefix_not_found",
            Self::Suffix => "suffix_not_found",
        }
    }

    /// Returns the `404` message Gate uses when no affix matches.
    const fn not_found_message(self) -> &'static str {
        match self {
            Self::Prefix => "prefix priority does not exist",
            Self::Suffix => "suffix priority does not exist",
        }
    }
}

/// Returns the mutable prefix or suffix list of a user.
fn user_affixes_mut(user: &mut User, kind: AffixKind) -> &mut Vec<Affix> {
    match kind {
        AffixKind::Prefix => &mut user.prefixes,
        AffixKind::Suffix => &mut user.suffixes,
    }
}

/// Returns the mutable prefix or suffix list of a group.
fn group_affixes_mut(group: &mut Group, kind: AffixKind) -> &mut Vec<Affix> {
    match kind {
        AffixKind::Prefix => &mut group.prefixes,
        AffixKind::Suffix => &mut group.suffixes,
    }
}

/// Resolves a write duration into an absolute Unix expiry, mirroring `resolveExpiry`.
///
/// A duration of `0` or less stores a permanent record (`0`), the same value Gate derives
/// from `durationSeconds: 0`; anything positive expires `duration_seconds` after `now`.
fn resolve_expiry(now: i64, duration_seconds: i64) -> i64 {
    if duration_seconds <= 0 {
        0
    } else {
        now.saturating_add(duration_seconds)
    }
}

/// Serializes a record for a raw-record response.
fn to_value<T: serde::Serialize>(value: &T, field: &str) -> Result<Value> {
    serde_json::to_value(value)
        .map_err(|error| Error::Storage(format!("failed to encode {field}: {error}")))
}

/// Trims and lowercases an entity name, rejecting names outside `^[a-z0-9_+-]{1,64}$`.
fn entity_name(raw: &str) -> Option<String> {
    let name = raw.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > MAX_ENTITY_NAME_LEN {
        return None;
    }
    let valid = name.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'+' | b'-')
    });
    valid.then_some(name)
}

/// Validates and canonicalizes a permission key: 1-256 non-whitespace printable ASCII bytes.
///
/// Regex keys preserve the exact case of the pattern after `r=` so classes such as `\D`
/// are not inverted; every other key is lowercased.
fn permission_key(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.len() > MAX_PERMISSION_KEY_LEN || !printable_ascii(raw) {
        return Err(Error::api(
            400,
            "invalid_permission",
            "permission key must be 1-256 non-whitespace printable ASCII characters",
        ));
    }
    if raw
        .get(..2)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("r="))
    {
        return Ok(format!("r={}", raw[2..].trim()));
    }
    Ok(raw.to_ascii_lowercase())
}

/// Validates a metadata key against `^[a-zA-Z0-9._:-]{1,64}$`.
fn meta_key(raw: &str) -> Result<String> {
    let valid = !raw.is_empty()
        && raw.len() <= MAX_META_KEY_LEN
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'));
    if !valid {
        return Err(Error::api(
            400,
            "invalid_meta_key",
            "meta key must match ^[a-zA-Z0-9._:-]{1,64}$",
        ));
    }
    Ok(raw.to_owned())
}

/// Validates an affix value and its contexts.
fn validate_affix(value: &str, contexts: &BTreeMap<String, String>) -> Result<()> {
    if value.len() > MAX_AFFIX_VALUE_LEN || !safe_text(value) {
        return Err(Error::api(
            400,
            "invalid_affix",
            "prefix/suffix must be at most 256 bytes without control characters",
        ));
    }
    validate_api_contexts(contexts)
}

/// Maps a context validation failure to Gate's `400 invalid_context` API error.
fn validate_api_contexts(contexts: &BTreeMap<String, String>) -> Result<()> {
    match validate_contexts(contexts) {
        Ok(()) => Ok(()),
        Err(Error::Config(message)) => Err(Error::api(400, "invalid_context", message)),
        Err(error) => Err(Error::api(400, "invalid_context", error.to_string())),
    }
}

/// Returns true when `value` holds no control characters.
fn safe_text(value: &str) -> bool {
    value.bytes().all(|byte| byte >= 0x20 && byte != 0x7f)
}

/// Returns true when every byte is printable, non-whitespace ASCII.
fn printable_ascii(value: &str) -> bool {
    value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
}

/// Compares two context maps the way the Go manager's `SameContexts` does.
fn same_contexts(left: &BTreeMap<String, String>, right: &BTreeMap<String, String>) -> bool {
    left.len() == right.len()
        && left.iter().all(|(key, value)| {
            right
                .get(key)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(value))
        })
}

/// Applies a temporary node write using `modifier` (`replace`, `accumulate`, or `deny`) at `now`.
pub fn apply_temp_node_modifier(
    nodes: &mut Vec<Node>,
    node: Node,
    modifier: &str,
    now: i64,
) -> Result<()> {
    let modifier = TempModifier::parse(modifier);
    push_node(nodes, node, modifier, now)
}

/// Applies a temporary parent write using `modifier` (`replace`, `accumulate`, or `deny`) at `now`.
pub fn apply_temp_parent_modifier(
    parents: &mut Vec<Inheritance>,
    parent: Inheritance,
    modifier: &str,
    now: i64,
) -> Result<()> {
    let mode = match TempModifier::parse(modifier) {
        TempModifier::Accumulate => ParentMode::Accumulate,
        TempModifier::Deny => ParentMode::Deny,
        TempModifier::Replace => ParentMode::Replace,
    };
    push_parent(parents, parent, mode, now)
}

/// Applies a temporary affix write using `modifier` (`replace`, `accumulate`, or `deny`) at `now`.
pub fn apply_temp_affix_modifier(
    affixes: &mut Vec<Affix>,
    affix: Affix,
    modifier: &str,
    now: i64,
) -> Result<()> {
    let modifier = TempModifier::parse(modifier);
    push_affix(affixes, affix, false, modifier, now)
}

/// Applies a temporary metadata write using `modifier` (`replace`, `accumulate`, or `deny`) at `now`.
pub fn apply_temp_meta_modifier(
    meta: &mut BTreeMap<String, String>,
    entries: &mut Vec<MetaEntry>,
    entry: &MetaEntry,
    modifier: &str,
    now: i64,
) -> Result<()> {
    let modifier = TempModifier::parse(modifier);
    set_meta_entry(meta, entries, entry, modifier, now)
}

/// Inserts a node, replacing a matching key and context set in place.
///
/// Incoming permanent nodes overwrite unconditionally. Temporary writes resolve their
/// collision against an existing entry through [`resolve_expiry_with_modifier`], which
/// keeps an active permanent entry permanent and honours `deny`.
fn push_node(nodes: &mut Vec<Node>, node: Node, modifier: TempModifier, now: i64) -> Result<()> {
    if node.expiry <= 0 {
        let matching = nodes.iter_mut().find(|existing| {
            existing.key == node.key && same_contexts(&existing.contexts, &node.contexts)
        });
        match matching {
            Some(existing) => *existing = node,
            None => nodes.push(node),
        }
        return Ok(());
    }
    if let Some(existing) = nodes.iter_mut().find(|existing| {
        existing.key == node.key && same_contexts(&existing.contexts, &node.contexts)
    }) {
        let expired = existing.is_expired(now);
        if existing.expiry <= 0 && !expired && modifier == TempModifier::Deny {
            return Err(temp_entry_exists());
        }
        let expiry =
            resolve_expiry_with_modifier(existing.expiry, node.expiry, expired, modifier, now)?;
        *existing = Node { expiry, ..node };
        return Ok(());
    }
    nodes.push(node);
    Ok(())
}

/// Removes the node with `key` and `contexts`, reporting whether one was removed.
/// Groups belonging to `track`, lowercased for membership tests.
fn track_group_set(track: &Track) -> std::collections::BTreeSet<String> {
    track
        .groups
        .iter()
        .map(|group| group.to_ascii_lowercase())
        .collect()
}

/// Removes the matching node, honouring `tempOnly` by requiring a stored expiry.
fn remove_node_if(
    nodes: &mut Vec<Node>,
    key: &str,
    contexts: &BTreeMap<String, String>,
    temp_only: bool,
) -> bool {
    match nodes.iter().position(|node| {
        node.key == key
            && same_contexts(&node.contexts, contexts)
            && (!temp_only || node.expiry > 0)
    }) {
        Some(index) => {
            nodes.remove(index);
            true
        }
        None => false,
    }
}

fn remove_node(nodes: &mut Vec<Node>, key: &str, contexts: &BTreeMap<String, String>) -> bool {
    match nodes
        .iter()
        .position(|node| node.key == key && same_contexts(&node.contexts, contexts))
    {
        Some(index) => {
            nodes.remove(index);
            true
        }
        None => false,
    }
}

// -----------------------------------------------------------------------------
// Bulk updates
// -----------------------------------------------------------------------------

/// Returns Gate's `400 invalid_bulk_update` API error for a rejected bulk request.
fn invalid_bulk(message: String) -> Error {
    Error::api(400, "invalid_bulk_update", message)
}

/// Resource set a bulk update walks, mirroring `BulkUpdateOptions.Scope`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BulkScope {
    /// Every group and every user.
    All,
    /// Users only.
    Users,
    /// Groups only.
    Groups,
}

impl BulkScope {
    /// Parses a request scope, treating blank input as [`BulkScope::All`].
    fn parse(raw: &str) -> Result<Self> {
        let scope = raw.trim().to_ascii_lowercase();
        match scope.as_str() {
            "" | "all" => Ok(Self::All),
            "users" => Ok(Self::Users),
            "groups" => Ok(Self::Groups),
            _ => Err(invalid_bulk(format!(
                "invalid bulkupdate scope \"{scope}\" (expected all, users, or groups)"
            ))),
        }
    }

    /// Returns the wire spelling of this scope.
    const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Users => "users",
            Self::Groups => "groups",
        }
    }
}

/// Field a bulk `update` writes, mirroring the update half of `BulkUpdateOptions.Field`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BulkField {
    /// The permission key itself.
    Permission,
    /// The `server` context value.
    Server,
    /// The `world` context value.
    World,
}

impl BulkField {
    /// Parses an update field.
    fn parse(raw: &str) -> Result<Self> {
        let field = raw.trim().to_ascii_lowercase();
        match field.as_str() {
            "permission" => Ok(Self::Permission),
            "server" => Ok(Self::Server),
            "world" => Ok(Self::World),
            _ => Err(invalid_bulk(format!(
                "invalid bulkupdate field \"{field}\" (expected permission, server, or world)"
            ))),
        }
    }
}

/// Field a bulk `where` clause compares, mirroring `BulkConstraint.Field`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BulkMatchField {
    /// The permission key.
    Permission,
    /// The stored grant, compared as `true` or `false`.
    Value,
    /// The `server` context value.
    Server,
    /// The `world` context value.
    World,
}

/// Comparison a bulk `where` clause applies, mirroring `BulkConstraint.Operator`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BulkOperator {
    /// Exact match.
    Equal,
    /// Inequality; a node without the field satisfies it.
    NotEqual,
    /// Glob or substring match.
    Matches,
    /// Negated [`BulkOperator::Matches`]; a node without the field satisfies it.
    NotMatches,
}

/// One validated `where` clause from a bulk update request.
#[derive(Clone, Debug)]
struct BulkPredicate {
    /// Field the clause compares.
    field: BulkMatchField,
    /// Comparison the clause applies.
    operator: BulkOperator,
    /// Trimmed, lowercased pattern the clause compares against.
    pattern: String,
}

impl BulkPredicate {
    /// Validates one clause, mirroring the constraint loop in `validateBulkOptions`.
    fn validate(constraint: &BulkConstraint) -> Result<Self> {
        let field = match constraint.field.trim().to_ascii_lowercase().as_str() {
            "permission" => BulkMatchField::Permission,
            "value" => BulkMatchField::Value,
            "server" => BulkMatchField::Server,
            "world" => BulkMatchField::World,
            _ => {
                return Err(invalid_bulk(format!(
                    "invalid constraint field \"{}\"",
                    constraint.field
                )));
            }
        };
        let operator = match constraint.operator.trim() {
            "==" => BulkOperator::Equal,
            "!=" => BulkOperator::NotEqual,
            "~~" => BulkOperator::Matches,
            "!~" => BulkOperator::NotMatches,
            _ => {
                return Err(invalid_bulk(format!(
                    "invalid constraint operator \"{}\" (expected ==, !=, ~~, or !~)",
                    constraint.operator
                )));
            }
        };
        // `validateBulkOptions` lowercases `permission` and `value` patterns and the matcher
        // lowercases every pattern again, so one lowercase step covers both of them.
        Ok(Self {
            field,
            operator,
            pattern: constraint.pattern.trim().to_ascii_lowercase(),
        })
    }

    /// Returns true when `node` satisfies this clause, mirroring `nodeMatchesAllConstraints`.
    fn matches(&self, node: &Node) -> bool {
        let (actual, present) = self.actual(node);
        match self.operator {
            BulkOperator::Equal => present && actual == self.pattern,
            BulkOperator::NotEqual => !present || actual != self.pattern,
            BulkOperator::Matches => present && wildcard_or_contains(&actual, &self.pattern),
            BulkOperator::NotMatches => !present || !wildcard_or_contains(&actual, &self.pattern),
        }
    }

    /// Returns the compared value, lowercased, and whether the node carries the field.
    fn actual(&self, node: &Node) -> (String, bool) {
        match self.field {
            BulkMatchField::Permission => (node.key.to_ascii_lowercase(), true),
            BulkMatchField::Value => ((if node.value { "true" } else { "false" }).to_owned(), true),
            BulkMatchField::Server => context_value(node, "server"),
            BulkMatchField::World => context_value(node, "world"),
        }
    }
}

/// Returns one node context value lowercased, and whether the node carries the key.
fn context_value(node: &Node, key: &str) -> (String, bool) {
    match node.contexts.get(key) {
        Some(value) => (value.to_ascii_lowercase(), true),
        None => (String::new(), false),
    }
}

/// Returns true when `node` satisfies every clause.
fn node_matches(node: &Node, predicates: &[BulkPredicate]) -> bool {
    predicates.iter().all(|predicate| predicate.matches(node))
}

/// A validated bulk update, ready to apply to stored node lists.
#[derive(Clone, Debug)]
struct BulkPlan {
    /// Records to walk.
    scope: BulkScope,
    /// Field an `update` writes; `None` for a `delete`.
    field: Option<BulkField>,
    /// Value an `update` writes, trimmed and lowercased for a permission key.
    value: String,
    /// Clauses every touched node must satisfy.
    predicates: Vec<BulkPredicate>,
    /// Report the counts instead of writing.
    dry_run: bool,
}

impl BulkPlan {
    /// Validates `request` the way `validateBulkOptions` does.
    fn validate(request: &BulkUpdateRequest) -> Result<Self> {
        let scope = BulkScope::parse(&request.scope)?;
        let action = request.action.trim().to_ascii_lowercase();
        let (field, value) = match action.as_str() {
            "update" => {
                let field = BulkField::parse(&request.field)?;
                let trimmed = request.value.trim();
                let value = match field {
                    BulkField::Permission => permission_key(trimmed).map_err(|_| {
                        invalid_bulk(
                            "bulkupdate permission value must be 1-256 non-whitespace printable ASCII characters"
                                .to_owned(),
                        )
                    })?,
                    BulkField::Server | BulkField::World => trimmed.to_owned(),
                };
                if value.is_empty() {
                    return Err(invalid_bulk(
                        "bulkupdate value cannot be empty for update action".to_owned(),
                    ));
                }
                (Some(field), value)
            }
            "delete" => (None, String::new()),
            _ => {
                return Err(invalid_bulk(format!(
                    "invalid bulkupdate action \"{action}\" (expected update or delete)"
                )));
            }
        };
        let predicates = request
            .constraints
            .iter()
            .map(BulkPredicate::validate)
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            scope,
            field,
            value,
            predicates,
            dry_run: request.dry_run,
        })
    }

    /// Returns the audit description recorded for an applied run.
    fn audit(&self, summary: &BulkUpdateSummary) -> String {
        format!(
            "BulkUpdate {} {} ({} nodes across {} groups, {} users)",
            self.scope.as_str(),
            if self.field.is_some() {
                "update"
            } else {
                "delete"
            },
            summary.nodes_affected,
            summary.groups_changed,
            summary.users_changed
        )
    }
}

/// Applies `plan` to one node list, mirroring `applyBulkToNodeSlice`.
///
/// Returns the replacement nodes, how many matched the clauses, and whether the record
/// actually changed. A matched node counts as affected even when an `update` rewrites it to
/// the value it already held, but the record is only reported when at least one node differs.
fn apply_bulk_to_nodes(nodes: &[Node], plan: &BulkPlan) -> (Vec<Node>, usize, bool) {
    let mut next = Vec::with_capacity(nodes.len());
    let mut affected = 0;
    let mut changed = false;
    for node in nodes {
        if !node_matches(node, &plan.predicates) {
            next.push(node.clone());
            continue;
        }
        let Some(field) = plan.field else {
            affected += 1;
            changed = true;
            continue;
        };
        let mut rewritten = node.clone();
        match field {
            BulkField::Permission => {
                if rewritten.key != plan.value {
                    rewritten.key.clone_from(&plan.value);
                    changed = true;
                }
            }
            BulkField::Server => {
                if set_context(&mut rewritten.contexts, "server", &plan.value) {
                    changed = true;
                }
            }
            BulkField::World => {
                if set_context(&mut rewritten.contexts, "world", &plan.value) {
                    changed = true;
                }
            }
        }
        affected += 1;
        next.push(rewritten);
    }
    (next, affected, changed)
}

/// Writes one context value, reporting whether it differed case-insensitively.
fn set_context(contexts: &mut BTreeMap<String, String>, key: &str, value: &str) -> bool {
    if contexts
        .get(key)
        .is_some_and(|existing| existing.eq_ignore_ascii_case(value))
    {
        return false;
    }
    contexts.insert(key.to_owned(), value.to_owned());
    true
}

/// Returns true when `value` matches `pattern` as a glob or contains it, mirroring
/// `wildcardOrContains`.
///
/// A pattern holding `*`, `?`, or `[` is matched with [`path_match`] instead of being
/// searched for, and `%` behaves as `*` in both cases.
fn wildcard_or_contains(value: &str, pattern: &str) -> bool {
    let alternative = pattern.replace('%', "*");
    if pattern.contains(['*', '?', '[']) {
        return path_match(pattern, value)
            || (pattern.contains('%') && path_match(&alternative, value));
    }
    (pattern.contains('%') && path_match(&alternative, value)) || value.contains(pattern)
}

/// One element of a Go `path.Match` pattern.
#[derive(Clone, Debug, Eq, PartialEq)]
enum GlobToken {
    /// `*`: any run of characters other than `/`.
    Star,
    /// `?`: exactly one character other than `/`.
    Any,
    /// A literal character, possibly escaped with `\`.
    Literal(char),
    /// `[...]`: a character class, optionally negated with `^`.
    Class {
        /// Inclusive character ranges the class accepts.
        ranges: Vec<(char, char)>,
        /// True when the class accepts everything the ranges exclude.
        negated: bool,
    },
}

/// Matches a whole name against a Go `path.Match` pattern.
///
/// `*` spans characters other than `/`, `?` matches one of them, `[...]` is a class with
/// optional `^` negation and `lo-hi` ranges, and `\` escapes the next character. A malformed
/// pattern never matches, which is how the Go manager treats a `path.Match` error.
fn path_match(pattern: &str, name: &str) -> bool {
    let Some(tokens) = parse_glob(pattern) else {
        return false;
    };
    glob_match(&tokens, &name.chars().collect::<Vec<char>>())
}

/// Parses a Go `path.Match` pattern, returning `None` when it is malformed.
fn parse_glob(pattern: &str) -> Option<Vec<GlobToken>> {
    let mut tokens = Vec::new();
    let mut chars = pattern.chars().peekable();
    while let Some(character) = chars.next() {
        tokens.push(match character {
            '*' => GlobToken::Star,
            '?' => GlobToken::Any,
            '\\' => GlobToken::Literal(chars.next()?),
            '[' => parse_glob_class(&mut chars)?,
            literal => GlobToken::Literal(literal),
        });
    }
    Some(tokens)
}

/// Parses one `[...]` class, consuming the closing `]`.
fn parse_glob_class(chars: &mut Peekable<Chars<'_>>) -> Option<GlobToken> {
    let mut negated = false;
    if chars.peek() == Some(&'^') {
        chars.next();
        negated = true;
    }
    let mut ranges = Vec::new();
    loop {
        if chars.peek() == Some(&']') && !ranges.is_empty() {
            chars.next();
            break;
        }
        let low = parse_glob_member(chars)?;
        let high = if chars.peek() == Some(&'-') {
            chars.next();
            parse_glob_member(chars)?
        } else {
            low
        };
        ranges.push((low, high));
    }
    Some(GlobToken::Class { ranges, negated })
}

/// Parses one class member, rejecting `-`, `]`, and the end of the pattern like `getEsc`.
fn parse_glob_member(chars: &mut Peekable<Chars<'_>>) -> Option<char> {
    match chars.peek() {
        None | Some('-' | ']') => return None,
        Some(_) => {}
    }
    let escaped = chars.next()?;
    let member = if escaped == '\\' {
        chars.next()?
    } else {
        escaped
    };
    // Go requires another character after a member, so a class cannot be closed here.
    chars.peek()?;
    Some(member)
}

/// Matches parsed tokens against the whole name, backtracking over `*` without crossing `/`.
fn glob_match(tokens: &[GlobToken], name: &[char]) -> bool {
    let (mut token, mut index) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while index < name.len() {
        let matched = match tokens.get(token) {
            Some(GlobToken::Star) => {
                star = Some((token, index));
                token += 1;
                continue;
            }
            Some(GlobToken::Any) => name[index] != '/',
            Some(GlobToken::Literal(literal)) => *literal == name[index],
            Some(GlobToken::Class { ranges, negated }) => {
                let inside = ranges
                    .iter()
                    .any(|(low, high)| *low <= name[index] && name[index] <= *high);
                inside != *negated
            }
            None => false,
        };
        if matched {
            token += 1;
            index += 1;
            continue;
        }
        match star {
            Some((star_token, star_index))
                if star_index < name.len() && name[star_index] != '/' =>
            {
                star = Some((star_token, star_index + 1));
                token = star_token + 1;
                index = star_index + 1;
            }
            _ => return false,
        }
    }
    tokens[token..]
        .iter()
        .all(|token| matches!(token, GlobToken::Star))
}

/// Inserts a parent link, applying `mode` to a link with the same group and contexts.
///
/// [`ParentMode::Set`] clears every other parent sharing the requested contexts before
/// installing the link. The remaining modes map onto Gate's temporary collision modifiers
/// through [`resolve_expiry_with_modifier`], so an active permanent link stays permanent.
fn push_parent(
    parents: &mut Vec<Inheritance>,
    parent: Inheritance,
    mode: ParentMode,
    now: i64,
) -> Result<()> {
    if mode == ParentMode::Set {
        parents.retain(|existing| !same_contexts(&existing.contexts, &parent.contexts));
        parents.push(parent);
        return Ok(());
    }
    let modifier = match mode {
        ParentMode::Accumulate => TempModifier::Accumulate,
        ParentMode::Deny => TempModifier::Deny,
        ParentMode::Add | ParentMode::Replace | ParentMode::Set => TempModifier::Replace,
    };
    if parent.expiry <= 0 {
        let matching = parents.iter_mut().find(|existing| {
            existing.group == parent.group && same_contexts(&existing.contexts, &parent.contexts)
        });
        match matching {
            Some(existing) => *existing = parent,
            None => parents.push(parent),
        }
        return Ok(());
    }
    if let Some(existing) = parents.iter_mut().find(|existing| {
        existing.group == parent.group && same_contexts(&existing.contexts, &parent.contexts)
    }) {
        let expired = existing.is_expired(now);
        if existing.expiry <= 0 && !expired && modifier == TempModifier::Deny {
            return Err(temp_entry_exists());
        }
        existing.expiry =
            resolve_expiry_with_modifier(existing.expiry, parent.expiry, expired, modifier, now)?;
        existing.contexts = parent.contexts;
        return Ok(());
    }
    parents.push(parent);
    Ok(())
}

/// Resolves the expiry of a temporary write against an existing entry, mirroring Gate's
/// `resolveExpiryWithModifier`.
///
/// A permanent existing entry stays permanent under `replace`/`accumulate` and errors under
/// `deny`. `accumulate` adds the requested duration to an active timer, restarts an expired
/// one, and leaves an active timer alone when the request is permanent. `replace` keeps the
/// longer of two active expiries. `requested` is the already resolved expiry, so a permanent
/// request arrives here as `0`.
fn resolve_expiry_with_modifier(
    existing: i64,
    requested: i64,
    expired: bool,
    modifier: TempModifier,
    now: i64,
) -> Result<i64> {
    if existing <= 0 {
        if modifier == TempModifier::Deny {
            return Err(temp_entry_exists());
        }
        return Ok(0);
    }
    match modifier {
        TempModifier::Deny => {
            if !expired {
                return Err(temp_entry_exists());
            }
            Ok(requested)
        }
        TempModifier::Accumulate => {
            if expired || existing <= now {
                return Ok(requested);
            }
            if requested <= now {
                return Ok(existing);
            }
            Ok(existing.saturating_add(requested - now))
        }
        TempModifier::Replace => {
            if !expired && existing > 0 && requested > 0 && existing > requested {
                Ok(existing)
            } else {
                Ok(requested)
            }
        }
    }
}

/// Kept for compatibility with callers that accumulated expiries directly.
#[allow(dead_code)]
fn accumulate_expiry(existing: i64, requested: i64, now: i64) -> i64 {
    if existing <= 0 {
        return 0;
    }
    if existing <= now {
        return requested;
    }
    if requested <= now {
        return existing;
    }
    existing.saturating_add(requested - now)
}

/// Removes the parent link with `group` and `contexts`, honouring `tempOnly`.
fn remove_parent_if(
    parents: &mut Vec<Inheritance>,
    group: &str,
    contexts: &BTreeMap<String, String>,
    temp_only: bool,
) -> bool {
    match parents.iter().position(|parent| {
        parent.group.eq_ignore_ascii_case(group)
            && same_contexts(&parent.contexts, contexts)
            && (!temp_only || parent.expiry > 0)
    }) {
        Some(index) => {
            parents.remove(index);
            true
        }
        None => false,
    }
}

/// Adds or sets an affix, mirroring Gate's `addAffixWithModifier` and `setAffixInContext`.
///
/// With `set_in_context`, every affix sharing the requested contexts is removed regardless of
/// priority before the new entry is appended. Otherwise a matching priority and contexts is
/// replaced, preserving an active permanent entry and applying `modifier`.
fn push_affix(
    affixes: &mut Vec<Affix>,
    affix: Affix,
    set_in_context: bool,
    modifier: TempModifier,
    now: i64,
) -> Result<()> {
    if set_in_context {
        if affix.expiry > 0 {
            let has_active = affixes.iter().any(|existing| {
                same_contexts(&existing.contexts, &affix.contexts) && !existing.is_expired(now)
            });
            if modifier == TempModifier::Deny && has_active {
                return Err(temp_entry_exists());
            }
            let has_active_permanent = affixes.iter().any(|existing| {
                same_contexts(&existing.contexts, &affix.contexts) && existing.expiry <= 0
            });
            if has_active_permanent {
                return Err(temp_entry_exists());
            }
            let matching_temp_expiry = affixes
                .iter()
                .filter(|existing| {
                    same_contexts(&existing.contexts, &affix.contexts)
                        && existing.priority == affix.priority
                        && existing.expiry > 0
                })
                .map(|existing| (existing.expiry, existing.is_expired(now)))
                .max_by_key(|(expiry, _)| *expiry);
            let expiry = match matching_temp_expiry {
                Some((existing_expiry, expired)) => resolve_expiry_with_modifier(
                    existing_expiry,
                    affix.expiry,
                    expired,
                    modifier,
                    now,
                )?,
                None => affix.expiry,
            };
            affixes.retain(|existing| !same_contexts(&existing.contexts, &affix.contexts));
            affixes.push(Affix { expiry, ..affix });
            return Ok(());
        }
        affixes.retain(|existing| !same_contexts(&existing.contexts, &affix.contexts));
        affixes.push(affix);
        return Ok(());
    }
    if affix.expiry <= 0 {
        let matching = affixes.iter_mut().find(|existing| {
            existing.priority == affix.priority
                && same_contexts(&existing.contexts, &affix.contexts)
        });
        match matching {
            Some(existing) => *existing = affix,
            None => affixes.push(affix),
        }
        return Ok(());
    }
    if let Some(existing) = affixes.iter_mut().find(|existing| {
        existing.priority == affix.priority && same_contexts(&existing.contexts, &affix.contexts)
    }) {
        let expired = existing.is_expired(now);
        if existing.expiry <= 0 && !expired && modifier == TempModifier::Deny {
            return Err(temp_entry_exists());
        }
        let expiry =
            resolve_expiry_with_modifier(existing.expiry, affix.expiry, expired, modifier, now)?;
        *existing = Affix { expiry, ..affix };
        return Ok(());
    }
    affixes.push(affix);
    Ok(())
}

/// Removes every affix with `priority`, reporting whether any matched.
fn remove_affix(affixes: &mut Vec<Affix>, priority: i32) -> bool {
    let before = affixes.len();
    affixes.retain(|affix| affix.priority != priority);
    affixes.len() != before
}

/// Removes affixes matching priority and optional value/contexts/tempOnly filters.
fn remove_affix_match(
    affixes: &mut Vec<Affix>,
    priority: i32,
    value: &str,
    contexts: &BTreeMap<String, String>,
    temp_only: bool,
) -> bool {
    let before = affixes.len();
    affixes.retain(|existing| {
        !(existing.priority == priority
            && (!temp_only || existing.expiry > 0)
            && (value.is_empty() || existing.value == value)
            && (contexts.is_empty() || same_contexts(&existing.contexts, contexts)))
    });
    affixes.len() != before
}

/// Sets a metadata entry and keeps the static map aligned like the Go manager does.
///
/// A permanent, non-contextual entry lands in `meta` and replaces the aligned global entry;
/// a contextual or temporary one is stored as an entry only, so its contexts, priority, and
/// expiry survive the round trip. Temporary collisions mirror [`resolve_expiry_with_modifier`].
fn set_meta_entry(
    meta: &mut BTreeMap<String, String>,
    entries: &mut Vec<MetaEntry>,
    entry: &MetaEntry,
    modifier: TempModifier,
    now: i64,
) -> Result<()> {
    if entry.expiry <= 0 && entry.contexts.is_empty() {
        meta.retain(|existing_key, _| !existing_key.eq_ignore_ascii_case(&entry.key));
        meta.insert(entry.key.clone(), entry.value.clone());
        let mut replaced = false;
        entries.retain_mut(|existing| {
            let is_global_match = existing.key.eq_ignore_ascii_case(&entry.key)
                && existing.contexts.is_empty()
                && existing.expiry <= 0;
            if is_global_match {
                if !replaced {
                    *existing = entry.clone();
                    replaced = true;
                    true
                } else {
                    false
                }
            } else {
                true
            }
        });
        if !replaced {
            entries.push(entry.clone());
        }
        return Ok(());
    }

    if let Some(existing) = entries.iter_mut().find(|existing| {
        existing.key.eq_ignore_ascii_case(&entry.key)
            && same_contexts(&existing.contexts, &entry.contexts)
    }) {
        let mut stored = entry.clone();
        if stored.expiry > 0 {
            let expired = existing.is_expired(now);
            if existing.expiry <= 0 && !expired && modifier == TempModifier::Deny {
                return Err(temp_entry_exists());
            }
            stored.expiry = resolve_expiry_with_modifier(
                existing.expiry,
                stored.expiry,
                expired,
                modifier,
                now,
            )?;
        }
        let keeps_permanent_global = stored.expiry <= 0 && stored.contexts.is_empty();
        *existing = stored.clone();
        if keeps_permanent_global {
            meta.retain(|existing_key, _| !existing_key.eq_ignore_ascii_case(&stored.key));
            meta.insert(stored.key.clone(), stored.value.clone());
        }
        return Ok(());
    }
    entries.push(entry.clone());
    Ok(())
}

/// Removes metadata matching `key` and `contexts`, honouring `tempOnly`.
///
/// A temp-only delete skips the static map, which only ever holds permanent values, and keeps
/// entries that carry no expiry. With empty contexts a non-temp delete removes every entry
/// for the key, while a temp-only delete only removes the global temporary entry.
fn unset_meta_entry_if(
    meta: &mut BTreeMap<String, String>,
    entries: &mut Vec<MetaEntry>,
    key: &str,
    contexts: &BTreeMap<String, String>,
    temp_only: bool,
) -> bool {
    let mut removed = false;
    if !temp_only && contexts.is_empty() {
        let before = meta.len();
        meta.retain(|candidate, _| !candidate.eq_ignore_ascii_case(key));
        if meta.len() != before {
            removed = true;
        }
    }

    entries.retain(|entry| {
        let matching = entry.key.eq_ignore_ascii_case(key)
            && (!temp_only || entry.expiry > 0)
            && ((contexts.is_empty() && !temp_only) || same_contexts(&entry.contexts, contexts));
        if matching {
            removed = true;
        }
        !matching
    });
    removed
}

/// Removes metadata matching `key` and `contexts`, reporting whether anything matched.
fn unset_meta_entry(
    meta: &mut BTreeMap<String, String>,
    entries: &mut Vec<MetaEntry>,
    key: &str,
    contexts: &BTreeMap<String, String>,
) -> bool {
    unset_meta_entry_if(meta, entries, key, contexts, false)
}

/// Returns Gate's `400 inheritance_cycle` API error.
fn inheritance_cycle() -> Error {
    Error::api(
        400,
        "inheritance_cycle",
        "adding this parent would create an inheritance cycle",
    )
}

/// Rewrites every inheritance reference from `old_name` to `new_name`.
fn rewrite_inheritance_refs(parents: &mut [Inheritance], old_name: &str, new_name: &str) {
    for parent in parents {
        if parent.group.eq_ignore_ascii_case(old_name) {
            parent.group = new_name.to_owned();
        }
    }
}

/// Returns true when the user lists `group` as primary or as an unexpired parent.
fn user_in_group(user: &User, group: &str, now: i64) -> bool {
    user.primary_group.eq_ignore_ascii_case(group)
        || user
            .parents
            .iter()
            .any(|parent| parent.group.eq_ignore_ascii_case(group) && !parent.is_expired(now))
}

/// Returns the audit target used for a user, matching `userLogTarget`.
fn user_target(user: &User) -> String {
    if user.username.is_empty() {
        user.uuid.to_string()
    } else {
        user.username.clone()
    }
}

/// Matches one optional filter against a log field, case-insensitively.
fn matches_filter(filter: Option<&str>, value: &str) -> bool {
    match filter.map(str::trim).filter(|filter| !filter.is_empty()) {
        Some(filter) => filter.eq_ignore_ascii_case(value),
        None => true,
    }
}

/// Returns Gate's `404 user_not_found` API error.
fn user_not_found() -> Error {
    Error::api(404, "user_not_found", "user not found")
}

/// Returns Gate's `404 group_not_found` API error.
fn group_not_found() -> Error {
    Error::api(404, "group_not_found", "group not found")
}

/// Returns Gate's `409 temp_entry_exists` API error for a `deny` collision.
fn temp_entry_exists() -> Error {
    Error::api(
        409,
        "temp_entry_exists",
        "matching temporary entry already exists",
    )
}

/// Returns Gate's `404 track_not_found` API error.
fn track_not_found() -> Error {
    Error::api(404, "track_not_found", "track not found")
}

/// Returns Gate's `400 invalid_group` API error for a malformed name.
fn invalid_group() -> Error {
    Error::api(
        400,
        "invalid_group",
        "group name must match ^[a-z0-9_+-]{1,64}$",
    )
}

/// Returns Gate's `400 invalid_track` API error for a malformed name.
fn invalid_track() -> Error {
    Error::api(
        400,
        "invalid_track",
        "track name must match ^[a-z0-9_+-]{1,64}$",
    )
}

/// Returns Gate's `409 track_conflict` API error for a progression failure.
fn track_conflict(message: &str) -> Error {
    Error::api(409, "track_conflict", message)
}

// -----------------------------------------------------------------------------
// Portable StonyPermsWeb sessions
//
// Standalone hosts have no inbound HTTP server, so editor and tree sessions are
// encoded as `sp1_` snapshots in the static web app's URL hash and applied back
// through `applyedits`. The payload and sanitizers mirror Gate and Java.
// -----------------------------------------------------------------------------

/// Serialized editor session ready for either `SP1E` paste upload or inline `#data=sp1_` fallback.
#[derive(Clone, Debug)]
pub struct PreparedEditorSession {
    /// Session token.
    pub token: String,
    /// Optional editor target query value (e.g. `group:vip`).
    pub target_query: String,
    /// Raw UTF-8 JSON payload for encryption or portable encoding.
    pub payload_json: Vec<u8>,
    /// Unix-millisecond session expiry.
    pub expires_at: i64,
}

/// Serialized tree viewer session ready for either `SP1E` paste upload or inline `#data=sp1_` fallback.
#[derive(Clone, Debug)]
pub struct PreparedTreeSession {
    /// Session token.
    pub token: String,
    /// Raw UTF-8 JSON payload for encryption or portable encoding.
    pub payload_json: Vec<u8>,
    /// Unix-millisecond session expiry.
    pub expires_at: i64,
    /// Number of permission nodes included in the tree.
    pub count: usize,
}

impl<S: LocalStorage> LocalBackend<S> {
    /// Builds the serialized JSON payload for a StonyPermsWeb editor session.
    pub fn prepare_editor_session(
        &self,
        request: &Value,
        actor: Option<&str>,
    ) -> Result<PreparedEditorSession> {
        let now_ms = now_unix().saturating_mul(1000);
        let actor = actor
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let value = request_string(request, "actor");
                (!value.is_empty()).then_some(value)
            })
            .unwrap_or_else(|| "Console".to_owned());
        let command_alias = request_string_or(request, "commandAlias", "sp");
        let target_type = request_string(request, "targetType")
            .trim()
            .to_ascii_lowercase();
        let target_type = if target_type.is_empty() {
            "all".to_owned()
        } else {
            target_type
        };
        let mut target = request_string(request, "target").trim().to_owned();
        let filter = request_string(request, "filter").trim().to_owned();
        let plugin_version = request_string(request, "pluginVersion").trim().to_owned();
        let revision = self.current_revision();
        let default_group = self.default_group();

        let engine = self.engine();
        let data = engine.data();
        let mut target_uuid = None;
        if target_type == "user" && !target.is_empty() {
            target_uuid = Uuid::parse_str(&target)
                .ok()
                .filter(|uuid| data.users.contains_key(uuid))
                .or_else(|| {
                    data.users
                        .values()
                        .find(|user| user.username.eq_ignore_ascii_case(&target))
                        .map(|user| user.uuid)
                });
            if let Some(uuid) = target_uuid {
                target = uuid.to_string();
            }
        }

        let mut groups: Vec<Group> = data.groups.values().cloned().collect();
        groups.sort_by(|left, right| left.name.cmp(&right.name));
        let mut tracks: Vec<Track> = data.tracks.values().cloned().collect();
        tracks.sort_by(|left, right| left.name.cmp(&right.name));
        let mut users: Vec<User> = data.users.values().cloned().collect();
        users.sort_by(|left, right| {
            left.username
                .to_ascii_lowercase()
                .cmp(&right.username.to_ascii_lowercase())
                .then_with(|| left.uuid.cmp(&right.uuid))
        });
        users.truncate(editor::MAX_EDITOR_USERS);
        if let Some(uuid) = target_uuid
            && !users.iter().any(|user| user.uuid == uuid)
            && let Some(user) = data.users.get(&uuid)
        {
            users.push(user.clone());
        }
        drop(engine);

        let extra_permissions = request_strings(request, "extraPermissions");
        let extra_servers = request_strings(request, "servers");
        let extra_contexts = request_string_lists_map(request, "extraContexts");
        let known_permissions =
            editor::collect_known_permissions(&groups, &users, &extra_permissions);
        let potential_contexts =
            editor::collect_potential_contexts(&groups, &users, &extra_servers, &extra_contexts);

        let token = editor::new_session_token();
        let expires_at = editor::session_expiry_millis(now_ms);
        let session = EditorSessionData {
            token: token.clone(),
            metadata: EditorSessionMetadata {
                command_alias,
                actor,
                target_type: target_type.clone(),
                target: target.clone(),
                filter,
                time: now_ms,
                expires_at,
                default_group,
                revision,
                live_save: false,
                plugin_version,
            },
            groups,
            tracks,
            users,
            known_permissions,
            potential_contexts,
        };
        let payload_json = serde_json::to_vec(&session)
            .map_err(|error| Error::Storage(format!("failed to encode editor payload: {error}")))?;
        let target_query = match target_type.as_str() {
            "group" if !target.is_empty() => format!("group:{}", target.to_ascii_lowercase()),
            "user" if !target.is_empty() => format!("user:{target}"),
            "track" if !target.is_empty() => format!("track:{}", target.to_ascii_lowercase()),
            _ => String::new(),
        };
        Ok(PreparedEditorSession {
            token,
            target_query,
            payload_json,
            expires_at,
        })
    }

    /// Builds a portable StonyPermsWeb editor session for `POST /v1/editor/sessions`.
    ///
    /// The returned URL points at the static web app with an `sp1_` snapshot in the
    /// hash, so no API server is needed. Saving in the browser yields an `sp1_`/`sp2_`
    /// code for [`LocalBackend::apply_editor_code`].
    pub fn create_editor_session(
        &self,
        request: &Value,
        actor: Option<&str>,
        base_url: &str,
    ) -> Result<CreatedSession> {
        let prepared = self.prepare_editor_session(request, actor)?;
        if prepared.payload_json.len() > editor::MAX_PORTABLE_CODE_BYTES {
            return Err(Error::api(
                413,
                "payload_too_large",
                format!(
                    "editor payload ({} bytes) exceeds the {}-byte inline #data=sp1_ limit; configure standalone.web_paste_url, narrow with a filter, or use bridge mode",
                    prepared.payload_json.len(),
                    editor::MAX_PORTABLE_CODE_BYTES
                ),
            ));
        }
        let code = editor::encode_portable_json(&prepared.payload_json)?;
        let path = if prepared.target_query.is_empty() {
            format!("/editor#data={code}")
        } else {
            format!(
                "/editor?target={}#data={code}",
                editor::url_escape_simple(&prepared.target_query)
            )
        };
        Ok(CreatedSession {
            token: prepared.token,
            url: editor::join_web_path(base_url, &path),
            apply_code: String::new(),
            expires_at: prepared.expires_at,
            live_save: false,
            count: 0,
        })
    }

    /// Builds the serialized JSON payload for a permission-tree viewer session.
    pub fn prepare_tree_session(
        &self,
        request: &Value,
        actor: Option<&str>,
    ) -> Result<PreparedTreeSession> {
        let now_ms = now_unix().saturating_mul(1000);
        let actor = actor
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let value = request_string(request, "actor");
                (!value.is_empty()).then_some(value)
            })
            .unwrap_or_else(|| "Console".to_owned());
        let command_alias = request_string_or(request, "commandAlias", "sp");
        let root = normalize_tree_root(&request_string(request, "root"));
        let player = request_string(request, "player").trim().to_owned();
        let contexts: BTreeMap<String, String> = request
            .get("contexts")
            .and_then(Value::as_object)
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| {
                        value.as_str().map(|value| (key.clone(), value.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let engine = self.engine();
        let data = engine.data();
        let target_user = if player.is_empty() {
            None
        } else {
            let found = if let Ok(uuid) = Uuid::parse_str(&player) {
                data.users.get(&uuid)
            } else {
                data.users
                    .values()
                    .find(|user| user.username.eq_ignore_ascii_case(&player))
            };
            Some(found.cloned().ok_or_else(|| {
                Error::api(404, "user_not_found", format!("user '{player}' not found"))
            })?)
        };

        let mut permissions: BTreeSet<String> = editor::DEFAULT_KNOWN_PERMISSIONS
            .iter()
            .map(|value| (*value).to_owned())
            .collect();
        for group in data.groups.values() {
            for node in &group.nodes {
                let key = node.key.trim();
                if !key.is_empty() {
                    permissions.insert(key.to_owned());
                }
            }
        }
        for user in data.users.values() {
            for node in &user.nodes {
                let key = node.key.trim();
                if !key.is_empty() {
                    permissions.insert(key.to_owned());
                }
            }
        }
        for extra in request_strings(request, "extraPermissions") {
            let trimmed = extra.trim();
            if !trimmed.is_empty()
                && trimmed.len() <= 256
                && trimmed.bytes().all(|byte| byte >= 0x20 && byte != 0x7f)
            {
                permissions.insert(trimmed.to_owned());
            }
        }

        let prefix = root.trim_matches('.').to_ascii_lowercase();
        let filtered: Vec<String> = permissions
            .into_iter()
            .filter(|permission| {
                if root == "." || prefix.is_empty() {
                    return true;
                }
                let lower = permission.to_ascii_lowercase();
                lower == prefix || lower.starts_with(&format!("{prefix}."))
            })
            .collect();

        let now = now_unix();
        let mut results = BTreeMap::new();
        if let Some(user) = &target_user {
            for permission in &filtered {
                let decision = engine.evaluate_at(Some(user), permission, &contexts, now);
                results.insert(permission.to_string(), decision.value.wire().to_owned());
            }
        }
        let count = filtered.len();
        let target_username = target_user
            .as_ref()
            .map(|user| user.username.clone())
            .unwrap_or_default();
        let target_uuid = target_user
            .as_ref()
            .map(|user| user.uuid.to_string())
            .unwrap_or_default();
        drop(engine);

        let token = editor::new_session_token();
        let expires_at = editor::session_expiry_millis(now_ms);
        let payload = TreeSessionData {
            token: token.clone(),
            metadata: TreeSessionMetadata {
                uploaded_by: actor,
                command_alias,
                time: now_ms,
                root,
                count,
                expires_at,
                target_username,
                target_uuid,
            },
            permissions: filtered,
            results,
        };
        let payload_json = serde_json::to_vec(&payload)
            .map_err(|error| Error::Storage(format!("failed to encode tree payload: {error}")))?;
        Ok(PreparedTreeSession {
            token,
            payload_json,
            expires_at,
            count,
        })
    }

    /// Builds a portable permission-tree viewer session for `POST /v1/tree/sessions`.
    pub fn create_tree_session(
        &self,
        request: &Value,
        actor: Option<&str>,
        base_url: &str,
    ) -> Result<CreatedSession> {
        let prepared = self.prepare_tree_session(request, actor)?;
        if prepared.payload_json.len() > editor::MAX_PORTABLE_CODE_BYTES {
            return Err(Error::api(
                413,
                "payload_too_large",
                format!(
                    "tree payload ({} bytes) exceeds the {}-byte inline #data=sp1_ limit; configure standalone.web_paste_url, narrow with a filter, or use bridge mode",
                    prepared.payload_json.len(),
                    editor::MAX_PORTABLE_CODE_BYTES
                ),
            ));
        }
        let code = editor::encode_portable_json(&prepared.payload_json)?;
        let path = format!("/tree#data={code}");
        Ok(CreatedSession {
            token: prepared.token,
            url: editor::join_web_path(base_url, &path),
            apply_code: String::new(),
            expires_at: prepared.expires_at,
            live_save: false,
            count: prepared.count,
        })
    }

    /// Decodes an `sp1_`/`sp2_` portable code and applies it locally.
    pub fn apply_editor_code(&self, code: &str, actor: Option<&str>) -> Result<WriteResponse> {
        let payload = editor::decode_editor_payload(code)?;
        self.apply_editor_save_payload(payload, actor)
    }

    /// Decodes a raw UTF-8 JSON `EditorSavePayload` (for example from an `SP1E` paste) and applies it locally.
    pub fn apply_editor_json(
        &self,
        json_bytes: &[u8],
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let payload: EditorSavePayload = serde_json::from_slice(json_bytes).map_err(|error| {
            Error::api(
                400,
                "invalid_apply_code",
                format!("invalid JSON payload: {error}"),
            )
        })?;
        self.apply_editor_save_payload(payload, actor)
    }

    fn apply_editor_save_payload(
        &self,
        payload: EditorSavePayload,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let actor = actor
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                let value = payload.actor.trim();
                (!value.is_empty()).then(|| value.to_owned())
            })
            .unwrap_or_else(|| "web-editor".to_owned());
        let summary = self.apply_editor_payload(&actor, payload)?;
        let revision = summary.revision;
        let body = serde_json::to_value(&summary)
            .map_err(|error| Error::Storage(format!("failed to encode editor summary: {error}")))?;
        Ok(WriteResponse {
            body,
            revision,
            replayed: false,
        })
    }

    /// Validates and applies one decoded editor payload.
    fn apply_editor_payload(
        &self,
        actor: &str,
        payload: EditorSavePayload,
    ) -> Result<EditorApplySummary> {
        let default_group = self.default_group();
        let mut deleted_groups = Vec::new();
        let mut deleted_group_set = BTreeSet::new();
        for raw_name in payload.deleted_groups {
            let name = raw_name.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            if name == "default" || name == default_group {
                return Err(Error::api(
                    400,
                    "cannot_delete_default",
                    "cannot delete the default group",
                ));
            }
            let name = entity_name(&name).ok_or_else(|| {
                Error::api(
                    400,
                    "invalid_editor_payload",
                    format!("invalid deleted group name '{raw_name}'"),
                )
            })?;
            if deleted_group_set.insert(name.clone()) {
                deleted_groups.push(name);
            }
        }

        let mut deleted_tracks = Vec::new();
        let mut deleted_track_set = BTreeSet::new();
        for raw_name in payload.deleted_tracks {
            let name = raw_name.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let name = entity_name(&name).ok_or_else(|| {
                Error::api(
                    400,
                    "invalid_editor_payload",
                    format!("invalid deleted track name '{raw_name}'"),
                )
            })?;
            if deleted_track_set.insert(name.clone()) {
                deleted_tracks.push(name);
            }
        }

        let deleted_user_set: BTreeSet<Uuid> = payload
            .deleted_users
            .into_iter()
            .filter(|uuid| !uuid.is_nil())
            .collect();

        let mut clean_groups = Vec::new();
        let mut upserted_group_names = BTreeSet::new();
        for raw in payload.groups {
            let group = editor::sanitize_editor_group(raw)?;
            if deleted_group_set.contains(&group.name) {
                continue;
            }
            upserted_group_names.insert(group.name.clone());
            clean_groups.push(group);
        }

        let mut clean_users = Vec::new();
        for raw in payload.users {
            let user = editor::sanitize_editor_user_with_default(raw, &default_group)?;
            if deleted_user_set.contains(&user.uuid) {
                continue;
            }
            clean_users.push(user);
        }

        let _gate = self.write_gate();
        let mut current_groups = self.engine().data().groups.clone();
        let mut current_tracks = self.engine().data().tracks.clone();
        let mut current_users = self.engine().data().users.clone();

        let mut final_groups: BTreeSet<String> = current_groups
            .keys()
            .filter(|name| !deleted_group_set.contains(*name))
            .cloned()
            .collect();
        final_groups.extend(upserted_group_names.iter().cloned());

        let mut clean_tracks = Vec::new();
        for raw in payload.tracks {
            let track = editor::sanitize_editor_track(raw, &final_groups)?;
            if deleted_track_set.contains(&track.name) {
                continue;
            }
            clean_tracks.push(track);
        }

        let mut summary = EditorApplySummary {
            applied: true,
            revision: self.current_revision(),
            ..EditorApplySummary::default()
        };

        let mut batch = BatchChanges::default();
        let mut saved_groups: BTreeMap<String, Group> = BTreeMap::new();
        let mut saved_tracks: BTreeMap<String, Track> = BTreeMap::new();
        let mut saved_users: BTreeMap<Uuid, User> = BTreeMap::new();

        for group in clean_groups {
            if current_groups.get(&group.name) == Some(&group) {
                continue;
            }
            current_groups.insert(group.name.clone(), group.clone());
            saved_groups.insert(group.name.clone(), group);
            summary.groups_updated += 1;
        }
        for name in deleted_groups {
            if current_groups.remove(&name).is_none() {
                continue;
            }
            batch.delete_groups.push(name);
            summary.groups_deleted += 1;
        }
        for track in clean_tracks {
            if current_tracks.get(&track.name) == Some(&track) {
                continue;
            }
            current_tracks.insert(track.name.clone(), track.clone());
            saved_tracks.insert(track.name.clone(), track);
            summary.tracks_updated += 1;
        }
        for name in deleted_tracks {
            if current_tracks.remove(&name).is_none() {
                continue;
            }
            batch.delete_tracks.push(name);
            summary.tracks_deleted += 1;
        }
        for user in clean_users {
            if current_users.get(&user.uuid) == Some(&user) {
                continue;
            }
            current_users.insert(user.uuid, user.clone());
            saved_users.insert(user.uuid, user);
            summary.users_updated += 1;
        }
        for uuid in deleted_user_set {
            if current_users.remove(&uuid).is_none() {
                continue;
            }
            batch.delete_users.push(uuid);
            summary.users_deleted += 1;
        }

        if !deleted_group_set.is_empty() {
            let (cascaded_groups, cascaded_tracks, cascaded_users) = cascade_deleted_group_refs(
                &mut current_groups,
                &mut current_tracks,
                &mut current_users,
                &deleted_group_set,
                &default_group,
            );
            for group in cascaded_groups {
                saved_groups.insert(group.name.clone(), group);
            }
            for track in cascaded_tracks {
                saved_tracks.insert(track.name.clone(), track);
            }
            for user in cascaded_users {
                saved_users.insert(user.uuid, user);
            }
        }

        if detect_inheritance_cycle(&current_groups).is_some() {
            return Err(inheritance_cycle());
        }

        batch.save_groups = saved_groups.into_values().collect();
        batch.save_tracks = saved_tracks.into_values().collect();
        batch.save_users = saved_users.into_values().collect();

        let total_changes = summary.groups_updated
            + summary.groups_deleted
            + summary.tracks_updated
            + summary.tracks_deleted
            + summary.users_updated
            + summary.users_deleted;
        if total_changes == 0 {
            return Ok(summary);
        }
        if let Some(entry) = self.maybe_audit_entry(
            actor,
            "general",
            "web-editor",
            &format!(
                "Applied web edits ({} groups updated, {} groups deleted, {} tracks updated, {} tracks deleted, {} users updated, {} users deleted)",
                summary.groups_updated,
                summary.groups_deleted,
                summary.tracks_updated,
                summary.tracks_deleted,
                summary.users_updated,
                summary.users_deleted
            ),
        ) {
            batch.append_logs.push(entry);
        }
        self.storage.apply_batch(&batch)?;
        self.reload_engine()?;
        summary.revision = self.bump_revision();
        Ok(summary)
    }
}

/// Detects any transitive inheritance cycle in `groups` using iterative three-color DFS.
fn detect_inheritance_cycle(groups: &BTreeMap<String, Group>) -> Option<String> {
    // 1 = visiting (on active stack), 2 = finished (acyclic).
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    for start in groups.keys() {
        if state.contains_key(start) {
            continue;
        }
        state.insert(start.clone(), 1);
        let mut stack: Vec<(String, usize)> = vec![(start.clone(), 0)];
        while let Some((node, next_idx)) = stack.last_mut() {
            let parents = groups
                .get(node.as_str())
                .map(|g| g.parents.as_slice())
                .unwrap_or(&[]);
            if *next_idx >= parents.len() {
                state.insert(node.clone(), 2);
                stack.pop();
                continue;
            }
            let next = parents[*next_idx].group.trim().to_ascii_lowercase();
            *next_idx += 1;
            if !groups.contains_key(&next) {
                continue;
            }
            match state.get(&next).copied().unwrap_or(0) {
                1 => return Some(next),
                2 => continue,
                _ => {
                    state.insert(next.clone(), 1);
                    stack.push((next, 0));
                }
            }
        }
    }
    None
}

/// Strips references to deleted groups from surviving groups, tracks, and users.
fn cascade_deleted_group_refs(
    groups: &mut BTreeMap<String, Group>,
    tracks: &mut BTreeMap<String, Track>,
    users: &mut BTreeMap<Uuid, User>,
    deleted_groups: &BTreeSet<String>,
    default_group: &str,
) -> (Vec<Group>, Vec<Track>, Vec<User>) {
    let mut dirty_groups = Vec::new();
    for group in groups.values_mut() {
        let before = group.parents.len();
        group
            .parents
            .retain(|parent| !deleted_groups.contains(&parent.group.to_ascii_lowercase()));
        if group.parents.len() != before {
            dirty_groups.push(group.clone());
        }
    }
    let mut dirty_tracks = Vec::new();
    for track in tracks.values_mut() {
        let before = track.groups.len();
        track
            .groups
            .retain(|name| !deleted_groups.contains(&name.to_ascii_lowercase()));
        if track.groups.len() != before {
            dirty_tracks.push(track.clone());
        }
    }
    let mut dirty_users = Vec::new();
    for user in users.values_mut() {
        let primary_match = deleted_groups.contains(&user.primary_group.to_ascii_lowercase());
        let before_parents = user.parents.len();
        user.parents
            .retain(|parent| !deleted_groups.contains(&parent.group.to_ascii_lowercase()));
        let parent_match = user.parents.len() != before_parents;
        if primary_match {
            user.primary_group = default_group.to_owned();
        }
        if primary_match || parent_match {
            dirty_users.push(user.clone());
        }
    }
    (dirty_groups, dirty_tracks, dirty_users)
}

/// Reads a string request field, trimming nothing so callers decide.
fn request_string(request: &Value, key: &str) -> String {
    request
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Reads a string request field, falling back to `fallback` when absent or empty.
fn request_string_or(request: &Value, key: &str, fallback: &str) -> String {
    let value = request_string(request, key);
    if value.is_empty() {
        fallback.to_owned()
    } else {
        value
    }
}

/// Reads an array-of-strings request field, dropping non-string entries.
fn request_strings(request: &Value, key: &str) -> Vec<String> {
    request
        .get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Reads an object mapping context keys to string arrays (or single strings).
fn request_string_lists_map(request: &Value, key: &str) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let Some(object) = request.get(key).and_then(Value::as_object) else {
        return out;
    };
    for (ctx_key, value) in object {
        let items: Vec<String> = match value {
            Value::Array(array) => array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            Value::String(single) => vec![single.clone()],
            _ => Vec::new(),
        };
        if !items.is_empty() {
            out.insert(ctx_key.clone(), items);
        }
    }
    out
}

/// Normalizes a tree root the way Gate's `CreateTreeSessionForPlayer` does.
fn normalize_tree_root(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('.').unwrap_or(trimmed);
    if stripped.is_empty() {
        ".".to_owned()
    } else {
        stripped.to_owned()
    }
}

// -----------------------------------------------------------------------------
// Bridge-parity adapters
//
// These cover the routes whose HTTP shape the command surface reads directly:
// a whole evaluated snapshot, and the paged search every adapter exposes.
// -----------------------------------------------------------------------------

impl<S: LocalStorage> LocalBackend<S> {
    /// Mirrors `GET /v1/players/{uuid}` by evaluating the stored records.
    ///
    /// `contexts` select the entries and metadata that apply, exactly as the API does.
    #[must_use]
    pub fn snapshot(&self, uuid: Uuid, contexts: &BTreeMap<String, String>) -> Snapshot {
        let mut snapshot = self.engine().snapshot(uuid, contexts);
        snapshot.revision = self.current_revision();
        snapshot
    }

    /// Mirrors `GET /v1/search` by scanning groups and users.
    ///
    /// `query` matches a node key case-insensitively by exact key or by substring, and the
    /// `group.<name>` / `parent:<name>` forms select every record that belongs to a group.
    /// Results keep the API's ordering: groups before users, sorted by target then key.
    #[must_use]
    pub fn search(&self, query: &str) -> SearchResponse {
        let clean = query.trim().to_ascii_lowercase();
        let mut response = SearchResponse {
            revision: self.current_revision(),
            query: clean.clone(),
            ..SearchResponse::default()
        };
        if clean.is_empty() {
            return response;
        }
        let engine = self.engine();
        let data = engine.data();
        let now = now_unix();
        let group_query = clean
            .strip_prefix("group.")
            .or_else(|| clean.strip_prefix("parent:"))
            .map(str::to_owned);

        for (name, group) in &data.groups {
            let target = GroupRef {
                name: name.clone(),
                display_name: group.display_name().to_owned(),
                weight: group.weight,
            };
            for node in &group.nodes {
                if !node.active(now, &BTreeMap::new()) {
                    continue;
                }
                if matches_search(&clean, &group_query, &target.name, &node.key) {
                    response
                        .group_hits
                        .push(search_hit("group", name, None, node));
                }
            }
        }
        for (uuid, user) in &data.users {
            for node in &user.nodes {
                if !node.active(now, &BTreeMap::new()) {
                    continue;
                }
                if matches_search(&clean, &group_query, &user.primary_group, &node.key) {
                    response
                        .user_hits
                        .push(search_hit("user", &user.username, Some(*uuid), node));
                }
            }
        }
        response
    }
}

/// True when `key` answers `query`, either by the `group.<name>` form or by key match.
fn matches_search(query: &str, group_query: &Option<String>, group: &str, key: &str) -> bool {
    match group_query {
        Some(wanted) => group.eq_ignore_ascii_case(wanted),
        None => {
            let key = key.to_ascii_lowercase();
            key == query || wildcard_or_contains(&key, query)
        }
    }
}

fn search_hit(target_type: &str, target: &str, uuid: Option<Uuid>, node: &Node) -> SearchHit {
    SearchHit {
        target_type: target_type.to_owned(),
        target: target.to_owned(),
        uuid: uuid.map(|uuid| uuid.to_string()).unwrap_or_default(),
        node_key: node.key.clone(),
        value: node.value,
        expiry: node.expiry,
        contexts: node.contexts.clone(),
    }
}

/// Offline identifier for a username, matching vanilla Minecraft's `UUID.nameUUIDFromBytes`.
fn offline_player_uuid(username: &str) -> Uuid {
    crate::local::offline_player_uuid(username)
}

#[cfg(test)]
mod tests {
    use super::{path_match, wildcard_or_contains};

    #[test]
    fn reload_from_storage_picks_up_external_changes() -> Result<(), Box<dyn std::error::Error>> {
        use super::LocalBackend;
        use crate::local::engine::EngineConfig;
        use crate::local::model::Group;
        use crate::local::storage::JsonStorage;

        let dir = tempfile::tempdir()?;
        let storage = JsonStorage::new(dir.path())?;
        let backend = LocalBackend::new(storage.clone(), EngineConfig::default(), "tester")?;
        assert!(backend.group_record("external").is_err());

        let mut group = Group::new("external", 10);
        group.display_name = "External".to_owned();
        storage.save_group(&group)?;

        let response = backend.reload_from_storage(Some("tester"))?;
        assert!(response.revision > 1);
        assert!(backend.group_record("external").is_ok());
        Ok(())
    }

    #[test]
    fn path_match_follows_the_go_algorithm() {
        assert!(path_match("vip.*", "vip.fly"));
        assert!(!path_match("vip.*", "viptrain"));
        assert!(path_match("*", "anything.at.all"));
        assert!(!path_match("*", "a/b"), "`*` must not cross a slash");
        assert!(path_match("a?c", "abc"));
        assert!(!path_match("a?c", "a/c"), "`?` must not match a slash");
        assert!(path_match("a*b*c", "axxbyyc"));
        assert!(!path_match("a*b*c", "axxbyy"));
        assert!(path_match("[abc]", "b"));
        assert!(!path_match("[abc]", "d"));
        assert!(path_match("[a-c]x", "bx"));
        assert!(path_match("[^a-c]", "d"));
        assert!(!path_match("[^a-c]", "b"));
        assert!(
            path_match("a\\*b", "a*b"),
            "a backslash escapes a metacharacter"
        );
        assert!(!path_match("a\\*b", "axb"));
        assert!(path_match("", ""));
        assert!(!path_match("", "a"));
        assert!(!path_match("[", "a"), "a malformed pattern never matches");
        assert!(!path_match("a[", "ab"));
    }

    #[test]
    fn wildcard_or_contains_falls_back_to_substrings() {
        assert!(wildcard_or_contains("essentials.home", "essentials"));
        assert!(wildcard_or_contains("essentials.home", "tials.hom"));
        assert!(wildcard_or_contains("essentials.home", "*.home"));
        assert!(!wildcard_or_contains("essentials.home", "*.net"));
        assert!(
            wildcard_or_contains("essentials.home", "essentials%"),
            "`%` behaves as `*`"
        );
        assert!(
            !wildcard_or_contains("essentials.home", "[a-c]"),
            "a pattern with a metacharacter is never searched for as a substring"
        );
    }

    #[test]
    fn temp_set_affix_protects_permanent_and_deny() {
        use super::{TempModifier, push_affix};
        use crate::local::model::Affix;
        use std::collections::BTreeMap;

        let mut affixes = vec![Affix {
            priority: 10,
            value: "[Perm]".to_owned(),
            expiry: 0,
            contexts: BTreeMap::new(),
        }];
        let temp = Affix {
            priority: 20,
            value: "[Temp]".to_owned(),
            expiry: 2000,
            contexts: BTreeMap::new(),
        };
        assert!(
            push_affix(
                &mut affixes,
                temp.clone(),
                true,
                TempModifier::Replace,
                1000
            )
            .is_err()
        );
        assert!(push_affix(&mut affixes, temp.clone(), true, TempModifier::Deny, 1000).is_err());
        assert_eq!(affixes.len(), 1);
        assert_eq!(affixes[0].value, "[Perm]");
        assert_eq!(affixes[0].expiry, 0);

        let mut temp_only = vec![Affix {
            priority: 10,
            value: "[OldTemp]".to_owned(),
            expiry: 5000,
            contexts: BTreeMap::new(),
        }];
        assert!(push_affix(&mut temp_only, temp.clone(), true, TempModifier::Deny, 1000).is_err());
        let shorter = Affix {
            priority: 10,
            value: "[NewTemp]".to_owned(),
            expiry: 2000,
            contexts: BTreeMap::new(),
        };
        assert!(push_affix(&mut temp_only, shorter, true, TempModifier::Replace, 1000).is_ok());
        assert_eq!(temp_only[0].expiry, 5000);
    }

    #[test]
    fn meta_case_dedupes_on_write_and_removes_all_variants_on_delete() {
        use super::{TempModifier, set_meta_entry, unset_meta_entry_if};
        use crate::local::model::MetaEntry;
        use std::collections::BTreeMap;

        let mut meta = BTreeMap::new();
        meta.insert("Color".to_owned(), "red".to_owned());
        meta.insert("COLOR".to_owned(), "blue".to_owned());
        let mut entries = vec![
            MetaEntry {
                key: "Color".to_owned(),
                value: "red".to_owned(),
                priority: 0,
                expiry: 0,
                contexts: BTreeMap::new(),
            },
            MetaEntry {
                key: "COLOR".to_owned(),
                value: "blue".to_owned(),
                priority: 0,
                expiry: 0,
                contexts: BTreeMap::new(),
            },
        ];

        let replacement = MetaEntry {
            key: "color".to_owned(),
            value: "green".to_owned(),
            priority: 0,
            expiry: 0,
            contexts: BTreeMap::new(),
        };
        assert!(
            set_meta_entry(
                &mut meta,
                &mut entries,
                &replacement,
                TempModifier::Replace,
                1000
            )
            .is_ok()
        );
        assert_eq!(meta.len(), 1);
        assert_eq!(meta.get("color").map(String::as_str), Some("green"));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "color");
        assert_eq!(entries[0].value, "green");

        // Also ensure delete removes every pre-existing case variant.
        meta.insert("CoLoR".to_owned(), "yellow".to_owned());
        assert!(unset_meta_entry_if(
            &mut meta,
            &mut entries,
            "color",
            &BTreeMap::new(),
            false
        ));
        assert!(meta.is_empty());
        assert!(entries.is_empty());
    }

    #[test]
    fn import_bundle_sanitizes_cascades_and_rejects_cycles()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::LocalBackend;
        use crate::local::bundle::ExportBundle;
        use crate::local::engine::EngineConfig;
        use crate::local::model::{Affix, Group, Inheritance, Track, User};
        use crate::local::storage::JsonStorage;
        use uuid::Uuid;

        let dir = tempfile::tempdir()?;
        let storage = JsonStorage::new(dir.path())?;
        let cfg = EngineConfig {
            default_group: "member".to_owned(),
            ..EngineConfig::default()
        };
        let backend = LocalBackend::new(storage, cfg, "tester")?;

        // Seed a group/track/user referencing `legacy` so replace cascades it away.
        let mut member = Group::new("member", 0);
        let mut legacy = Group::new("legacy", 10);
        legacy.parents.push(Inheritance {
            group: "member".to_owned(),
            ..Inheritance::default()
        });
        let mut staff = Group::new("staff", 50);
        staff.parents.push(Inheritance {
            group: "legacy".to_owned(),
            ..Inheritance::default()
        });
        let mut track = Track::new("t1");
        track.groups = vec!["member".to_owned(), "legacy".to_owned()];
        let mut user = User::new(Uuid::new_v4(), "Alex");
        user.primary_group = String::new();
        // 256-byte affix must be allowed during import sanitization.
        member.prefixes.push(Affix {
            priority: 1,
            value: "p".repeat(256),
            ..Affix::default()
        });

        let mut initial = ExportBundle::new(100, "tester");
        initial.groups = vec![member.clone(), legacy, staff];
        initial.tracks = vec![track];
        initial.users = vec![user.clone()];
        let summary = backend.import_bundle(&initial, true, Some("tester"))?;
        assert_eq!(summary.groups, 3);
        let imported_user = backend.user_record("Alex")?.user;
        assert_eq!(imported_user["primaryGroup"], "member");

        // Now reject a transitive cycle (a -> b -> a) without modifying the store.
        let mut a = Group::new("a", 1);
        a.parents.push(Inheritance {
            group: "b".to_owned(),
            ..Inheritance::default()
        });
        let mut b = Group::new("b", 2);
        b.parents.push(Inheritance {
            group: "a".to_owned(),
            ..Inheritance::default()
        });
        let mut cyclic = ExportBundle::new(101, "tester");
        cyclic.groups = vec![member.clone(), a, b];
        assert!(
            backend
                .import_bundle(&cyclic, false, Some("tester"))
                .is_err()
        );
        assert!(backend.group_record("a").is_err());
        assert!(backend.group_record("legacy").is_ok());

        // Editor delete of `legacy` must cascade out of `staff` and `t1`.
        let payload = crate::local::editor::EditorSavePayload {
            deleted_groups: vec!["legacy".to_owned()],
            ..crate::local::editor::EditorSavePayload::default()
        };
        let editor_summary = backend.apply_editor_payload("tester", payload)?;
        assert_eq!(editor_summary.groups_deleted, 1);
        let staff_after = backend.group_record("staff")?.group;
        assert!(
            staff_after
                .get("parents")
                .and_then(|v| v.as_array())
                .is_none_or(Vec::is_empty),
            "expected legacy parent cascaded out of staff"
        );
        let track_after = backend.track_record("t1")?.track;
        assert_eq!(track_after["groups"], serde_json::json!(["member"]));
        Ok(())
    }

    #[test]
    fn prepare_editor_session_emits_full_editor_session_data()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{EngineConfig, ExportBundle, Group, JsonStorage, LocalBackend, Node};
        use serde_json::{Value, json};
        use std::collections::BTreeMap;

        let dir = tempfile::tempdir()?;
        let storage = JsonStorage::new(dir.path())?;
        let engine_cfg = EngineConfig {
            default_group: "member".to_owned(),
            ..EngineConfig::default()
        };
        let backend = LocalBackend::new(storage, engine_cfg, "tester")?;
        let mut member = Group::new("member", 1);
        member.nodes.push(Node {
            key: "store.custom.perm".to_owned(),
            value: true,
            expiry: 0,
            contexts: BTreeMap::from([("region".to_owned(), "eu-west".to_owned())]),
        });
        let mut bundle = ExportBundle::new(100, "tester");
        bundle.groups = vec![member];
        backend.import_bundle(&bundle, true, Some("tester"))?;

        let prepared = backend.prepare_editor_session(
            &json!({
                "actor": "AdminAlice",
                "commandAlias": "sp",
                "targetType": "group",
                "target": "member",
                "extraPermissions": ["plugin.extra.node"],
                "servers": ["pumpkin-prod"],
                "extraContexts": { "arena": ["skywars"] },
            }),
            Some("AdminAlice"),
        )?;

        let decoded: Value = serde_json::from_slice(&prepared.payload_json)?;
        assert_eq!(decoded["token"], prepared.token);
        let meta = &decoded["metadata"];
        assert!(meta.get("uploadedBy").is_none());
        assert_eq!(meta["actor"], "AdminAlice");
        assert_eq!(meta["commandAlias"], "sp");
        assert_eq!(meta["targetType"], "group");
        assert_eq!(meta["target"], "member");
        assert_eq!(meta["defaultGroup"], "member");
        assert!(meta["time"].as_i64().unwrap_or(0) > 0);
        assert!(meta["expiresAt"].as_i64().unwrap_or(0) > meta["time"].as_i64().unwrap_or(0));
        assert_eq!(meta["liveSave"], false);
        assert!(decoded["groups"].as_array().is_some_and(|g| g.len() == 1));
        assert!(decoded["tracks"].is_array());
        assert!(decoded["users"].is_array());

        let known = decoded["knownPermissions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(known.iter().any(|v| v == "store.custom.perm"));
        assert!(known.iter().any(|v| v == "plugin.extra.node"));

        let ctxs = &decoded["potentialContexts"];
        assert!(
            ctxs["region"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "eu-west"))
        );
        assert!(
            ctxs["server"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "pumpkin-prod"))
        );
        assert!(
            ctxs["arena"]
                .as_array()
                .is_some_and(|arr| arr.iter().any(|v| v == "skywars"))
        );

        // Verify apply_editor_json still accepts a bare EditorSavePayload cleanly.
        let save_json = serde_json::to_vec(&json!({
            "groups": [{
                "name": "vip",
                "weight": 20,
                "nodes": [{ "key": "chat.color", "value": true }]
            }],
            "tracks": [],
            "users": []
        }))?;
        let applied = backend.apply_editor_json(&save_json, Some("AdminAlice"))?;
        assert_eq!(applied.body["applied"], true);
        assert_eq!(applied.body["groupsUpdated"], 1);
        Ok(())
    }

    #[test]
    fn create_editor_session_rejects_inline_fallback_over_64_kib()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::{Error, ExportBundle, Group, JsonStorage, LocalBackend, Node};
        use serde_json::json;
        use std::collections::BTreeMap;

        let dir = tempfile::tempdir()?;
        let storage = JsonStorage::new(dir.path())?;
        let backend = LocalBackend::with_defaults(storage)?;
        let mut group = Group::new("default", 0);
        for i in 0..1200 {
            group.nodes.push(Node {
                key: format!("example.permission.node.number.{i:04}"),
                value: true,
                expiry: 0,
                contexts: BTreeMap::new(),
            });
        }
        let mut bundle = ExportBundle::new(100, "tester");
        bundle.groups = vec![group];
        backend.import_bundle(&bundle, true, Some("tester"))?;

        let err = backend.create_editor_session(&json!({}), Some("tester"), "https://web.example");
        assert!(matches!(
            err,
            Err(Error::Api {
                status: 413,
                ref code,
                ref message,
            }) if code == "payload_too_large" && message.contains("web_paste_url")
        ));
        Ok(())
    }
}
