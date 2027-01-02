//! Scoped HTTP client for the StonyPerms Gate API.
//!
//! The client is transport-agnostic: the Pumpkin adapter supplies a
//! `wasi:http` implementation, while tests use an in-memory transport.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use http::Method;
use serde::de::DeserializeOwned;
use serde_json::json;
use uuid::Uuid;

use crate::config::Config;
use crate::context::{self, validate_contexts};
use crate::model::{
    BatchSnapshots, BulkUpdateRequest, CheckResponse, CreatedSession, GroupRecordResponse, Health,
    Revision, SearchResponse, Snapshot, TrackRecordResponse, UserRecordResponse, UsersPage,
};
use crate::{Error, Result};

/// A boxed, non-`Send` future used by the WASI transport.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// An HTTP request produced by [`StonyPermsClient`].
#[derive(Clone, Debug)]
pub struct HttpRequest {
    /// Request method.
    pub method: Method,
    /// Absolute URL.
    pub url: String,
    /// Request headers.
    pub headers: BTreeMap<String, String>,
    /// Optional request body.
    pub body: Option<Vec<u8>>,
}

/// An HTTP response returned by a [`Transport`].
#[derive(Clone, Debug)]
pub struct HttpResponse {
    /// Status code.
    pub status: u16,
    /// Response headers, keyed by lowercase name.
    pub headers: BTreeMap<String, String>,
    /// Response body.
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Returns a header value by case-insensitive name.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// Platform HTTP transport.
pub trait Transport: Send + Sync {
    /// Sends one request and returns the complete response.
    fn send<'a>(&'a self, request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>>;

    /// Sends one request and passes each body chunk to `sink` as it arrives.
    ///
    /// `sink` returns `false` to stop the body early. `deadline` bounds the
    /// whole read: a transport must stop waiting for a body that stays silent
    /// that long, so a caller can never be left holding a response across host
    /// ticks. A transport that can only buffer whole responses keeps this
    /// default and reports [`Error::Unsupported`], so streaming is an opt-in
    /// capability.
    fn stream<'a>(
        &'a self,
        _request: HttpRequest,
        _deadline: Duration,
        _sink: &'a mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async {
            Err(Error::Unsupported(
                "this transport cannot stream response bodies".to_owned(),
            ))
        })
    }
}

/// A fetch result that distinguishes `304 Not Modified`.
// Boxed variants would change every caller's match arms, so the size skew is
// accepted instead.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum SnapshotFetch {
    /// The cached snapshot is still current.
    NotModified {
        /// ETag supplied by the server, if any.
        etag: Option<String>,
    },
    /// A new snapshot and its ETag.
    Modified {
        /// Effective snapshot.
        snapshot: Snapshot,
        /// ETag for conditional requests.
        etag: Option<String>,
    },
}

/// A write response with revision and replay metadata.
#[derive(Clone, Debug, Default)]
pub struct WriteResponse {
    /// Response body.
    pub body: serde_json::Value,
    /// Manager revision from the body or `X-StonyPerms-Revision`.
    pub revision: u64,
    /// True when the server replayed an idempotent request.
    pub replayed: bool,
}

/// StonyPerms HTTP API client.
#[derive(Clone)]
pub struct StonyPermsClient {
    transport: Arc<dyn Transport>,
    config: Config,
}

impl std::fmt::Debug for StonyPermsClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("StonyPermsClient")
            .field("base_url", &self.config.api.base_url)
            .field("write_enabled", &self.config.api.write_enabled)
            .finish_non_exhaustive()
    }
}

impl StonyPermsClient {
    /// Creates a client from a configuration and transport.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, config: Config) -> Self {
        Self { transport, config }
    }

    /// Returns the active configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns true when writes are enabled and a token is present.
    #[must_use]
    pub fn write_enabled(&self) -> bool {
        self.config.api.write_enabled && self.config.api.write_token.trim().len() >= 16
    }

    /// Returns the configured base URL.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.config.api.base_url
    }

    /// Returns the transport, so the change-stream subscriber can share it.
    pub(crate) fn shared_transport(&self) -> Arc<dyn Transport> {
        Arc::clone(&self.transport)
    }

    /// Fetches `GET /v1/health`.
    pub async fn health(&self) -> Result<Health> {
        let response = self
            .request(Method::GET, "/v1/health", None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches `GET /v1/revision`.
    pub async fn revision(&self) -> Result<Revision> {
        let response = self
            .request(Method::GET, "/v1/revision", None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches an evaluated snapshot, using `If-None-Match` when an ETag is supplied.
    pub async fn snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        etag: Option<&str>,
    ) -> Result<SnapshotFetch> {
        validate_contexts(contexts)?;
        let mut path = format!("/v1/players/{uuid}");
        if !contexts.is_empty() {
            path.push('?');
            path.push_str(&context::query_string(contexts));
        }
        let response = self
            .request(Method::GET, &path, None, false, None, etag, None)
            .await?;
        if response.status == 304 {
            return Ok(SnapshotFetch::NotModified {
                etag: response.header("etag").map(str::to_owned),
            });
        }
        let etag = response.header("etag").map(str::to_owned);
        let mut snapshot: Snapshot = decode_response(response, false)?;
        snapshot.normalize(uuid)?;
        Ok(SnapshotFetch::Modified { snapshot, etag })
    }

    /// Fetches up to 100 snapshots in one `POST /v1/players/batch` request.
    pub async fn batch_snapshots(
        &self,
        uuids: &[Uuid],
        contexts: &BTreeMap<String, String>,
    ) -> Result<BatchSnapshots> {
        if uuids.is_empty() || uuids.len() > 100 {
            return Err(Error::Config(
                "batch snapshots require 1..100 UUIDs".to_owned(),
            ));
        }
        validate_contexts(contexts)?;
        let body = json!({
            "uuids": uuids.iter().map(Uuid::to_string).collect::<Vec<_>>(),
            "contexts": contexts,
        });
        let mut response = self
            .request(
                Method::POST,
                "/v1/players/batch",
                Some(body),
                false,
                None,
                None,
                None,
            )
            .await?;
        if response.status != 200 {
            return Err(api_error(response));
        }
        // The batch revision is carried by `X-StonyPerms-Revision` as well as the
        // body. Prefer the header when it parses, and never clobber a body
        // revision with a malformed header value.
        if let Some(revision) = response
            .header("x-stonyperms-revision")
            .and_then(|header| header.parse::<u64>().ok())
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&response.body)
            && let Ok(encoded) = serde_json::to_vec(&with_revision(value, revision))
        {
            response.body = encoded;
        }
        decode_response(response, false)
    }

    /// Performs `POST /v1/check`.
    pub async fn check(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Result<CheckResponse> {
        validate_contexts(contexts)?;
        let body = json!({
            "uuid": uuid.to_string(),
            "permission": permission,
            "contexts": contexts,
        });
        let response = self
            .request(
                Method::POST,
                "/v1/check",
                Some(body),
                false,
                None,
                None,
                None,
            )
            .await?;
        decode_response(response, false)
    }

    /// Lists stored users, optionally filtered by group.
    pub async fn list_users(
        &self,
        group: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<UsersPage> {
        let mut query = Vec::new();
        if let Some(group) = group.filter(|group| !group.trim().is_empty()) {
            query.push(format!("group={}", percent_encode(group.trim())));
        }
        query.push(format!("limit={}", limit.clamp(1, 200)));
        query.push(format!("offset={offset}"));
        let path = format!("/v1/users?{}", query.join("&"));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Looks up a stored user by username.
    pub async fn user_by_name(&self, username: &str) -> Result<UserRecordResponse> {
        let path = format!("/v1/users/by-name/{}", percent_encode(username.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Looks up a stored user by UUID or username.
    pub async fn user(&self, id: &str) -> Result<UserRecordResponse> {
        let path = format!("/v1/users/{}", percent_encode(id.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches all group records.
    pub async fn groups(&self) -> Result<serde_json::Value> {
        let response = self
            .request(Method::GET, "/v1/groups", None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches one group record.
    pub async fn group(&self, name: &str) -> Result<GroupRecordResponse> {
        let path = format!("/v1/groups/{}", percent_encode(name.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches one group's direct members.
    pub async fn group_members(&self, name: &str) -> Result<serde_json::Value> {
        let path = format!("/v1/groups/{}/members", percent_encode(name.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches all tracks.
    pub async fn tracks(&self) -> Result<serde_json::Value> {
        let response = self
            .request(Method::GET, "/v1/tracks", None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Fetches one track.
    pub async fn track(&self, name: &str) -> Result<TrackRecordResponse> {
        let path = format!("/v1/tracks/{}", percent_encode(name.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Ensures a user record exists.
    pub async fn ensure_user(
        &self,
        uuid: Option<Uuid>,
        username: &str,
        create_offline: bool,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = json!({
            "username": username,
            "createOffline": create_offline,
        });
        if let Some(uuid) = uuid {
            body["uuid"] = json!(uuid.to_string());
        }
        self.write(Method::POST, "/v1/users", Some(body), actor, None)
            .await
    }

    /// Deletes a user record.
    pub async fn delete_user(&self, id: &str, actor: Option<&str>) -> Result<WriteResponse> {
        self.write(
            Method::DELETE,
            &format!("/v1/users/{}", percent_encode(id.trim())),
            None,
            actor,
            None,
        )
        .await
    }

    /// Adds or stacks a parent group.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_parent(
        &self,
        id: &str,
        group: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        set_primary: bool,
        actor: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let body = json!({
            "group": group,
            "mode": mode.as_str(),
            "durationSeconds": duration_seconds,
            "contexts": contexts,
            "setPrimary": set_primary,
        });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/parents", percent_encode(id.trim())),
            Some(body),
            actor,
            idempotency_key,
        )
        .await
    }

    /// Removes a direct parent group.
    pub async fn remove_parent(
        &self,
        id: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.remove_parent_if(id, group, false, contexts, actor)
            .await
    }

    /// Removes a direct parent group with optional `tempOnly` filtering.
    pub async fn remove_parent_if(
        &self,
        id: &str,
        group: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let mut path = format!(
            "/v1/users/{}/parents/{}",
            percent_encode(id.trim()),
            percent_encode(group.trim())
        );
        let mut query = Vec::new();
        if temp_only {
            query.push("tempOnly=true".to_owned());
        }
        if !contexts.is_empty() {
            query.push(context::query_string(contexts));
        }
        if !query.is_empty() {
            path.push('?');
            path.push_str(&query.join("&"));
        }
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Sets the stored primary group.
    pub async fn set_primary_group(
        &self,
        id: &str,
        group: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "group": group });
        self.write(
            Method::PUT,
            &format!("/v1/users/{}/primary-group", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Sets a direct permission node.
    pub async fn set_permission(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.set_permission_with_modifier(
            id,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
        .await
    }

    /// Sets a direct permission node with an explicit temporary collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_permission_with_modifier(
        &self,
        id: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = json!({
            "key": key,
            "value": value,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        if modifier != TempModifier::Replace {
            body["modifier"] = json!(modifier.as_str());
        }
        self.write(
            Method::POST,
            &format!("/v1/users/{}/permissions", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a direct permission node.
    pub async fn unset_permission(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "key": key,
            "tempOnly": temp_only,
            "contexts": contexts,
        });
        self.write(
            Method::DELETE,
            &format!("/v1/users/{}/permissions", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }
    /// Sets a user metadata value.
    #[allow(clippy::too_many_arguments)]
    pub async fn set_meta(
        &self,
        id: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = json!({
            "value": value,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        if let Some(priority) = priority
            && priority != 0
        {
            body["priority"] = json!(priority);
        }
        self.write(
            Method::PUT,
            &format!(
                "/v1/users/{}/meta/{}",
                percent_encode(id.trim()),
                percent_encode(key)
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a user metadata value.
    pub async fn unset_meta(
        &self,
        id: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "tempOnly": temp_only, "contexts": contexts });
        self.write(
            Method::DELETE,
            &format!(
                "/v1/users/{}/meta/{}",
                percent_encode(id.trim()),
                percent_encode(key)
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Adds a user prefix.
    pub async fn add_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/prefixes", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Sets a user prefix in replace mode, replacing every prefix sharing its contexts.
    pub async fn set_prefix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
            "mode": "set",
        });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/prefixes", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a user prefix by priority.
    pub async fn remove_prefix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.remove_prefix_with_contexts(id, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user prefix by priority with optional contexts and temp-only filtering.
    pub async fn remove_prefix_with_contexts(
        &self,
        id: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/users/{}/prefixes/{priority}",
                percent_encode(id.trim())
            ),
            contexts,
            temp_only,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Adds a user suffix.
    pub async fn add_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/suffixes", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Sets a user suffix in replace mode, replacing every suffix sharing its contexts.
    pub async fn set_suffix(
        &self,
        id: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
            "mode": "set",
        });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/suffixes", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a user suffix by priority.
    pub async fn remove_suffix(
        &self,
        id: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.remove_suffix_with_contexts(id, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user suffix by priority with optional contexts and temp-only filtering.
    pub async fn remove_suffix_with_contexts(
        &self,
        id: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/users/{}/suffixes/{priority}",
                percent_encode(id.trim())
            ),
            contexts,
            temp_only,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Promotes a user along a track.
    pub async fn promote(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "track": track });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/promote", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Demotes a user along a track.
    pub async fn demote(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "track": track });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/demote", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Clears parts of a user record.
    pub async fn clear_user(
        &self,
        id: &str,
        scope: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "scope": scope });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/clear", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Executes a batch of user operations.
    pub async fn batch_user(
        &self,
        id: &str,
        operations: serde_json::Value,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "operations": operations });
        self.write(
            Method::POST,
            &format!("/v1/users/{}/batch", percent_encode(id.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Creates a group.
    pub async fn create_group(
        &self,
        name: &str,
        weight: i32,
        display_name: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "name": name, "weight": weight, "displayName": display_name });
        self.write(Method::POST, "/v1/groups", Some(body), actor, None)
            .await
    }

    /// Patches group weight and/or display name.
    pub async fn patch_group(
        &self,
        name: &str,
        weight: Option<i32>,
        display_name: Option<&str>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = serde_json::Map::new();
        if let Some(weight) = weight {
            body.insert("weight".to_owned(), json!(weight));
        }
        if let Some(display_name) = display_name {
            body.insert("displayName".to_owned(), json!(display_name));
        }
        self.write(
            Method::PATCH,
            &format!("/v1/groups/{}", percent_encode(name.trim())),
            Some(serde_json::Value::Object(body)),
            actor,
            None,
        )
        .await
    }

    /// Deletes a group.
    pub async fn delete_group(&self, name: &str, actor: Option<&str>) -> Result<WriteResponse> {
        self.write(
            Method::DELETE,
            &format!("/v1/groups/{}", percent_encode(name.trim())),
            None,
            actor,
            None,
        )
        .await
    }

    /// Adds a group permission node.
    pub async fn group_set_permission(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.group_set_permission_with_modifier(
            name,
            key,
            value,
            duration_seconds,
            TempModifier::Replace,
            contexts,
            actor,
        )
        .await
    }

    /// Adds a group permission node with an explicit temporary collision modifier.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_set_permission_with_modifier(
        &self,
        name: &str,
        key: &str,
        value: bool,
        duration_seconds: i64,
        modifier: TempModifier,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = json!({
            "key": key,
            "value": value,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        if modifier != TempModifier::Replace {
            body["modifier"] = json!(modifier.as_str());
        }
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/permissions", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a group permission node.
    pub async fn group_unset_permission(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "key": key,
            "tempOnly": temp_only,
            "contexts": contexts,
        });
        self.write(
            Method::DELETE,
            &format!("/v1/groups/{}/permissions", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Adds a group parent.
    pub async fn group_add_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.group_add_parent_with_mode(name, parent, ParentMode::Add, 0, contexts, actor)
            .await
    }

    /// Adds a group parent with an explicit association mode and optional duration.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_add_parent_with_mode(
        &self,
        name: &str,
        parent: &str,
        mode: ParentMode,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let mut body = json!({
            "group": parent,
            "mode": mode.as_str(),
            "contexts": contexts,
        });
        if duration_seconds > 0 {
            body["durationSeconds"] = json!(duration_seconds);
        }
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/parents", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a group parent.
    pub async fn group_remove_parent(
        &self,
        name: &str,
        parent: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.group_remove_parent_if(name, parent, false, contexts, actor)
            .await
    }

    /// Removes a group parent with optional `tempOnly` filtering.
    pub async fn group_remove_parent_if(
        &self,
        name: &str,
        parent: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let body = json!({
            "group": parent,
            "tempOnly": temp_only,
            "contexts": contexts,
        });
        self.write(
            Method::DELETE,
            &format!("/v1/groups/{}/parents", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }
    /// Sets group metadata.
    #[allow(clippy::too_many_arguments)]
    pub async fn group_set_meta(
        &self,
        name: &str,
        key: &str,
        value: &str,
        priority: Option<i32>,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let mut body = json!({
            "value": value,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        if let Some(priority) = priority
            && priority != 0
        {
            body["priority"] = json!(priority);
        }
        self.write(
            Method::PUT,
            &format!(
                "/v1/groups/{}/meta/{}",
                percent_encode(name.trim()),
                percent_encode(key)
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes group metadata.
    pub async fn group_unset_meta(
        &self,
        name: &str,
        key: &str,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "tempOnly": temp_only, "contexts": contexts });
        self.write(
            Method::DELETE,
            &format!(
                "/v1/groups/{}/meta/{}",
                percent_encode(name.trim()),
                percent_encode(key)
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Adds a group prefix.
    pub async fn group_add_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/prefixes", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Sets a group prefix in replace mode, replacing every prefix sharing its contexts.
    pub async fn group_set_prefix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
            "mode": "set",
        });
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/prefixes", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a group prefix.
    pub async fn group_remove_prefix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.group_remove_prefix_with_contexts(name, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group prefix with optional contexts and temp-only filtering.
    pub async fn group_remove_prefix_with_contexts(
        &self,
        name: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/groups/{}/prefixes/{priority}",
                percent_encode(name.trim())
            ),
            contexts,
            temp_only,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Adds a group suffix.
    pub async fn group_add_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
        });
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/suffixes", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Sets a group suffix in replace mode, replacing every suffix sharing its contexts.
    pub async fn group_set_suffix(
        &self,
        name: &str,
        value: &str,
        priority: i32,
        duration_seconds: i64,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({
            "value": value,
            "priority": priority,
            "durationSeconds": duration_seconds,
            "contexts": contexts,
            "mode": "set",
        });
        self.write(
            Method::POST,
            &format!("/v1/groups/{}/suffixes", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a group suffix.
    pub async fn group_remove_suffix(
        &self,
        name: &str,
        priority: i32,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.group_remove_suffix_with_contexts(name, priority, false, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group suffix with optional contexts and temp-only filtering.
    pub async fn group_remove_suffix_with_contexts(
        &self,
        name: &str,
        priority: i32,
        temp_only: bool,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/groups/{}/suffixes/{priority}",
                percent_encode(name.trim())
            ),
            contexts,
            temp_only,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Creates a track.
    pub async fn create_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "name": name, "groups": groups });
        self.write(Method::POST, "/v1/tracks", Some(body), actor, None)
            .await
    }

    /// Replaces a track definition.
    pub async fn put_track(
        &self,
        name: &str,
        groups: &[String],
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body = json!({ "groups": groups });
        self.write(
            Method::PUT,
            &format!("/v1/tracks/{}", percent_encode(name.trim())),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Deletes a track.
    pub async fn delete_track(&self, name: &str, actor: Option<&str>) -> Result<WriteResponse> {
        self.write(
            Method::DELETE,
            &format!("/v1/tracks/{}", percent_encode(name.trim())),
            None,
            actor,
            None,
        )
        .await
    }

    /// Fetches audit logs.
    pub async fn logs(&self, query: &str) -> Result<serde_json::Value> {
        let path = if query.trim().is_empty() {
            "/v1/logs".to_owned()
        } else {
            format!("/v1/logs?{}", query.trim_start_matches('?'))
        };
        let response = self
            .request(Method::GET, &path, None, true, None, None, None)
            .await?;
        decode_response(response, true)
    }

    /// Searches group and user records: `GET /v1/search`.
    pub async fn search(&self, query: &str) -> Result<SearchResponse> {
        let path = format!("/v1/search?q={}", context::percent_encode(query.trim()));
        let response = self
            .request(Method::GET, &path, None, false, None, None, None)
            .await?;
        decode_response(response, false)
    }

    /// Reports this backend's node and context vocabulary: `POST /v1/backends/catalog`.
    ///
    /// The push is non-authoritative: Gate only uses it to widen autocomplete and the tree
    /// viewer, so a failure here must never block startup.
    pub async fn report_catalog(
        &self,
        server: &str,
        permissions: &[String],
        contexts: &BTreeMap<String, Vec<String>>,
    ) -> Result<serde_json::Value> {
        let body = json!({
            "server": server,
            "permissions": permissions,
            "contexts": contexts,
        });
        let response = self
            .request(
                Method::POST,
                "/v1/backends/catalog",
                Some(body),
                false,
                None,
                None,
                None,
            )
            .await?;
        decode_response(response, false)
    }

    /// Assigns a user to a group through a track: `POST /v1/users/{id}/tracks/{track}`.
    pub async fn set_user_track(
        &self,
        id: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let body = json!({ "group": group, "contexts": contexts });
        self.write(
            Method::POST,
            &format!(
                "/v1/users/{}/tracks/{}",
                context::percent_encode(id.trim()),
                context::percent_encode(track.trim())
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a user's track assignment: `DELETE /v1/users/{id}/tracks/{track}`.
    pub async fn clear_user_track(
        &self,
        id: &str,
        track: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.clear_user_track_with_contexts(id, track, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a user's track assignment scoped to contexts.
    pub async fn clear_user_track_with_contexts(
        &self,
        id: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/users/{}/tracks/{}",
                context::percent_encode(id.trim()),
                context::percent_encode(track.trim())
            ),
            contexts,
            false,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Assigns a group to a group through a track: `POST /v1/groups/{name}/tracks/{track}`.
    pub async fn set_group_track(
        &self,
        name: &str,
        track: &str,
        group: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        validate_contexts(contexts)?;
        let body = json!({ "group": group, "contexts": contexts });
        self.write(
            Method::POST,
            &format!(
                "/v1/groups/{}/tracks/{}",
                context::percent_encode(name.trim()),
                context::percent_encode(track.trim())
            ),
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Removes a group's track assignment: `DELETE /v1/groups/{name}/tracks/{track}`.
    pub async fn clear_group_track(
        &self,
        name: &str,
        track: &str,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        self.clear_group_track_with_contexts(name, track, &BTreeMap::new(), actor)
            .await
    }

    /// Removes a group's track assignment scoped to contexts.
    pub async fn clear_group_track_with_contexts(
        &self,
        name: &str,
        track: &str,
        contexts: &BTreeMap<String, String>,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let path = with_context_query(
            format!(
                "/v1/groups/{}/tracks/{}",
                context::percent_encode(name.trim()),
                context::percent_encode(track.trim())
            ),
            contexts,
            false,
        );
        self.write(Method::DELETE, &path, None, actor, None).await
    }

    /// Applies a mass update or delete: `POST /v1/bulkupdate`.
    ///
    /// `dry_run` asks Gate to report the affected counts without mutating anything, which is how
    /// the console shows a preview before a confirmed run.
    pub async fn bulk_update(
        &self,
        request: &BulkUpdateRequest,
        actor: Option<&str>,
    ) -> Result<WriteResponse> {
        let body =
            serde_json::to_value(request).map_err(|error| Error::Decode(error.to_string()))?;
        self.write(Method::POST, "/v1/bulkupdate", Some(body), actor, None)
            .await
    }

    /// Opens a StonyPermsWeb editor session: `POST /v1/editor/sessions`.
    pub async fn create_editor_session(
        &self,
        request: serde_json::Value,
        actor: Option<&str>,
    ) -> Result<CreatedSession> {
        let response = self
            .write(
                Method::POST,
                "/v1/editor/sessions",
                Some(request),
                actor,
                None,
            )
            .await?;
        created_session(response.body)
    }

    /// Opens a permission-tree session: `POST /v1/tree/sessions`.
    pub async fn create_tree_session(
        &self,
        request: serde_json::Value,
        actor: Option<&str>,
    ) -> Result<CreatedSession> {
        let response = self
            .write(
                Method::POST,
                "/v1/tree/sessions",
                Some(request),
                actor,
                None,
            )
            .await?;
        created_session(response.body)
    }

    /// Applies a portable edit code: `POST /v1/editor/applyedits`.
    pub async fn apply_edits(&self, code: &str, actor: Option<&str>) -> Result<WriteResponse> {
        let body = json!({ "code": code });
        self.write(
            Method::POST,
            "/v1/editor/applyedits",
            Some(body),
            actor,
            None,
        )
        .await
    }

    /// Triggers a remote manager reload.
    pub async fn reload(&self, actor: Option<&str>) -> Result<WriteResponse> {
        self.write(Method::POST, "/v1/reload", None, actor, None)
            .await
    }

    async fn write(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
        actor: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<WriteResponse> {
        if !self.write_enabled() {
            return Err(Error::WriteDisabled);
        }
        let actor = actor
            .map(str::trim)
            .filter(|actor| !actor.is_empty())
            .unwrap_or(self.config.bridge.default_actor.as_str());
        let response = self
            .request(method, path, body, true, Some(actor), None, idempotency_key)
            .await?;
        if !(200..300).contains(&response.status) {
            return Err(api_error(response));
        }
        let replayed = response
            .header("x-idempotency-replayed")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
        let revision = response
            .header("x-stonyperms-revision")
            .and_then(|value| value.parse().ok())
            .unwrap_or_default();
        let body = if response.body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&response.body)
                .map_err(|error| Error::Decode(error.to_string()))?
        };
        let revision = body
            .get("revision")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(revision);
        Ok(WriteResponse {
            body,
            revision,
            replayed,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<serde_json::Value>,
        write: bool,
        actor: Option<&str>,
        if_none_match: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<HttpResponse> {
        // Token rotation: try each resolved tier token in order; only a 401
        // (the hub rejected the credential before handling) advances to the
        // next one, so replaying the request is safe for every method. The
        // last token's response is returned as-is when none is accepted.
        let tokens = self.config.api.tokens(write);
        if tokens.is_empty() {
            // Surface the same errors `base_request` would have raised.
            return Err(match base_request(&self.config, method, path, write) {
                Err(error) => error,
                Ok(_) => Error::Config("missing StonyPerms token".to_owned()),
            });
        }
        let body_bytes = body
            .map(|value| serde_json::to_vec(&value))
            .transpose()
            .map_err(|error| Error::Decode(error.to_string()))?;
        let token_count = tokens.len();
        for (index, token) in tokens.iter().enumerate() {
            let mut request = base_request_with_token(&self.config, method.clone(), path, token)?;
            if body_bytes.is_some() {
                request
                    .headers
                    .insert("content-type".to_owned(), "application/json".to_owned());
            }
            if let Some(actor) = actor.filter(|actor| !actor.trim().is_empty()) {
                request
                    .headers
                    .insert("x-stonyperms-actor".to_owned(), actor.trim().to_owned());
            }
            if let Some(etag) = if_none_match.filter(|etag| !etag.trim().is_empty()) {
                request
                    .headers
                    .insert("if-none-match".to_owned(), etag.to_owned());
            }
            if let Some(key) = idempotency_key.filter(|key| !key.trim().is_empty()) {
                request
                    .headers
                    .insert("idempotency-key".to_owned(), key.trim().to_owned());
            }
            request.body = body_bytes.clone();
            let response = self.transport.send(request).await?;
            if response.status == 401 && index + 1 < token_count {
                continue;
            }
            return Ok(response);
        }
        Err(Error::Config("missing StonyPerms token".to_owned()))
    }
}

/// Parent association mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParentMode {
    /// Add without stacking (replace timer).
    #[default]
    Add,
    /// Replace an existing association.
    Set,
    /// Stack duration onto an existing association.
    Accumulate,
    /// Replace an existing association, keeping a longer active expiry.
    Replace,
    /// Reject a temporary addition when a matching active entry exists.
    Deny,
}

impl ParentMode {
    /// Returns the wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Set => "set",
            Self::Accumulate => "accumulate",
            Self::Replace => "replace",
            Self::Deny => "deny",
        }
    }

    /// Parses a mode, defaulting to add.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "set" => Self::Set,
            "accumulate" | "accum" => Self::Accumulate,
            "replace" => Self::Replace,
            "deny" => Self::Deny,
            _ => Self::Add,
        }
    }
}

/// Collision modifier applied when writing a temporary entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TempModifier {
    /// Replace an existing entry, keeping the longer active expiry.
    #[default]
    Replace,
    /// Add the requested duration to an active existing expiry.
    Accumulate,
    /// Refuse the write when an active or permanent matching entry exists.
    Deny,
}

impl TempModifier {
    /// Returns the wire value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Accumulate => "accumulate",
            Self::Deny => "deny",
        }
    }

    /// Parses a modifier, defaulting to replace.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "accumulate" | "accum" => Self::Accumulate,
            "deny" => Self::Deny,
            _ => Self::Replace,
        }
    }
}

/// Builds a request for `path`, adding the tier's first token and the default headers.
fn base_request(config: &Config, method: Method, path: &str, write: bool) -> Result<HttpRequest> {
    let tokens = config.api.tokens(write);
    let Some(token) = tokens.first() else {
        return Err(if write {
            Error::WriteDisabled
        } else {
            Error::Config("missing StonyPerms read token".to_owned())
        });
    };
    base_request_with_token(config, method, path, token)
}

/// Builds a request for `path` with an explicit bearer token.
fn base_request_with_token(
    config: &Config,
    method: Method,
    path: &str,
    token: &str,
) -> Result<HttpRequest> {
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    headers.insert("accept".to_owned(), "application/json".to_owned());
    headers.insert("user-agent".to_owned(), "stonyperms-pumpkin".to_owned());
    Ok(HttpRequest {
        method,
        url: format!("{}{}", config.api.base_url, path),
        headers,
        body: None,
    })
}

/// Builds the `GET /v1/events` request a [`crate::sse::BoundedSseReader`] opens.
///
/// A non-empty `last_event_id` resumes the stream through `Last-Event-ID`, so the
/// next read replays the changes recorded while no request was open.
pub(crate) fn events_request(config: &Config, last_event_id: Option<&str>) -> Result<HttpRequest> {
    let mut request = base_request(config, Method::GET, "/v1/events", false)?;
    request
        .headers
        .insert("accept".to_owned(), "text/event-stream".to_owned());
    if let Some(id) = last_event_id.map(str::trim).filter(|id| !id.is_empty()) {
        request
            .headers
            .insert("last-event-id".to_owned(), id.to_owned());
    }
    Ok(request)
}

fn decode_response<T: DeserializeOwned>(response: HttpResponse, write: bool) -> Result<T> {
    if !(200..300).contains(&response.status) {
        return Err(api_error(response));
    }
    let _ = write;
    serde_json::from_slice(&response.body).map_err(|error| Error::Decode(error.to_string()))
}

/// Decodes the `{token, url, …}` body returned by a session-create endpoint.
fn created_session(body: serde_json::Value) -> Result<CreatedSession> {
    serde_json::from_value(body).map_err(|error| Error::Decode(error.to_string()))
}

/// Replaces the `revision` member of a JSON object body.
fn with_revision(mut value: serde_json::Value, revision: u64) -> serde_json::Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("revision".to_owned(), json!(revision));
    }
    value
}

fn api_error(response: HttpResponse) -> Error {
    let status = response.status;
    if status == 404 {
        return Error::NotFound("object not found".to_owned());
    }
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(&response.body) {
        let code = value
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("api_error")
            .to_owned();
        let message = value
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("request failed")
            .to_owned();
        return Error::Api {
            status,
            code,
            message,
        };
    }
    Error::Api {
        status,
        code: "api_error".to_owned(),
        message: String::from_utf8_lossy(&response.body)
            .chars()
            .take(256)
            .collect(),
    }
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn with_context_query(
    mut path: String,
    contexts: &BTreeMap<String, String>,
    temp_only: bool,
) -> String {
    let mut query = context::query_string(contexts);
    if temp_only {
        if !query.is_empty() {
            query.push('&');
        }
        query.push_str("tempOnly=true");
    }
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query);
    }
    path
}
