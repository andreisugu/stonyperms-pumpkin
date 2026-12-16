//! Shared runtime state for the Pumpkin adapter.
//!
//! Cache and status live behind `std::sync::Mutex`. Every method that awaits releases its lock
//! first: the Wasm component may interleave callbacks, so holding a guard across an `.await`
//! would risk a deadlock against the scheduler tick.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pumpkin_plugin_api::{Player, Server};
use stonyperms_core::resolver::Decision;
use stonyperms_core::{
    CachedSnapshot, Config, Error, Lookup, SnapshotCache, SnapshotFetch, StonyPermsClient,
    Transport, Tri,
};
use uuid::Uuid;

use crate::wasi_http::WasiTransport;

/// Source label reported when no usable snapshot could answer a check.
pub(crate) const UNAVAILABLE_SOURCE: &str = "bridge:unavailable";

/// Connection and cache status shown by `/spb status`.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// When the last successful refresh completed.
    pub last_refresh: Option<Instant>,
    /// When the last revision poll completed.
    pub last_poll: Option<Instant>,
    /// Last refresh or poll error, if any.
    pub last_error: Option<String>,
    /// Highest revision observed from Gate.
    pub revision: u64,
    /// Revision reported by the last poll.
    pub polled_revision: u64,
    /// Number of players refreshed by the last cycle.
    pub last_player_count: usize,
    /// Number of cached snapshots at the time the status was read.
    pub cache_entries: usize,
}

impl Status {
    /// Age of the last successful refresh, used by `/spb status`.
    #[must_use]
    pub fn refresh_age(&self) -> Option<Duration> {
        self.last_refresh.map(|at| at.elapsed())
    }

    /// Age of the last revision poll.
    #[must_use]
    pub fn poll_age(&self) -> Option<Duration> {
        self.last_poll.map(|at| at.elapsed())
    }
}

/// Shared adapter state.
pub struct Runtime {
    config: Config,
    data_folder: PathBuf,
    client: StonyPermsClient,
    cache: Mutex<SnapshotCache>,
    status: Mutex<Status>,
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("config", &self.config)
            .field("data_folder", &self.data_folder)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Creates the adapter runtime, including the WASI HTTP transport.
    pub fn new(
        _server: Server,
        config: Config,
        data_folder: PathBuf,
    ) -> stonyperms_core::Result<Self> {
        if config.mode == stonyperms_core::config::Mode::Standalone {
            return Err(Error::Unsupported(
                "standalone mode is not wired yet; use bridge mode".to_owned(),
            ));
        }
        Ok(Self::build(config, data_folder))
    }

    /// Wires the transport and the empty cache. The server handle is not needed here, which
    /// also keeps the failure policy testable without a live Pumpkin instance.
    fn build(config: Config, data_folder: PathBuf) -> Self {
        let transport: Arc<dyn Transport> = Arc::new(WasiTransport::new(
            Duration::from_millis(config.api.connect_timeout_ms.max(250)),
            config.request_timeout(),
        ));
        let client = StonyPermsClient::new(transport, config.clone());
        Self {
            config,
            data_folder,
            client,
            cache: Mutex::new(SnapshotCache::new()),
            status: Mutex::new(Status::default()),
        }
    }

    /// Returns the active configuration.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns the API client.
    #[must_use]
    pub fn client(&self) -> &StonyPermsClient {
        &self.client
    }

    /// Returns the plugin data folder.
    #[must_use]
    pub fn data_folder(&self) -> &std::path::Path {
        &self.data_folder
    }

    /// Returns a snapshot of connection status, including the current cache size.
    #[must_use]
    pub fn status(&self) -> Status {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        status.cache_entries = self.cache_len();
        status
    }

    /// Number of cached snapshots. The lock is released before returning.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.len()
    }

    /// Builds the context map for an online player, including its world.
    #[must_use]
    pub fn contexts_for(&self, player: &Player) -> BTreeMap<String, String> {
        let mut contexts = self.operator_contexts();
        let world = player.get_world().get_name();
        if !world.trim().is_empty() {
            contexts.insert("world".to_owned(), world);
        }
        contexts
    }

    /// Builds the context map used when no online player is involved, e.g. console writes.
    ///
    /// This mirrors the Paper/Fabric bridge, which sends only the configured defaults plus the
    /// `server` context for operator-issued writes.
    #[must_use]
    pub fn operator_contexts(&self) -> BTreeMap<String, String> {
        let mut contexts = self.config.chat.contexts.clone();
        let server_name = self.config.server_name.trim();
        if !server_name.is_empty() {
            contexts.insert("server".to_owned(), server_name.to_owned());
        }
        contexts
    }

    /// Resolves a cached permission, applying the stale-grace and fail-closed policy.
    ///
    /// This follows `BridgeService.resolve` in the Paper/Fabric bridge: an entry that cannot be
    /// served yields an explicit deny when `bridge.fail_closed` is set, and `undefined` otherwise.
    /// Both carry the [`UNAVAILABLE_SOURCE`] label, and `undefined` leaves Pumpkin's own default in
    /// place instead of guessing a value. The cache lock is released before resolution.
    #[must_use]
    pub fn check_cached(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Decision {
        let entry = {
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match cache.lookup(uuid, contexts, Instant::now()) {
                Lookup::Fresh(entry) => Some(entry),
                Lookup::Stale(entry) if self.config.bridge.use_stale_on_error => Some(entry),
                _ => None,
            }
        };
        match entry {
            Some(entry) => decision_for(&entry, permission, contexts),
            None => Decision {
                value: if self.config.bridge.fail_closed {
                    Tri::False
                } else {
                    Tri::Undefined
                },
                source: UNAVAILABLE_SOURCE.to_owned(),
                node: None,
            },
        }
    }

    /// Returns the cached stacked prefix and suffix for a player.
    ///
    /// Chat and display-name formatting only ever read the cache: a formatting event must not
    /// issue HTTP requests, because it runs inside the chat broadcast path.
    #[must_use]
    pub fn cached_affixes(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<(String, String)> {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = cache.lookup_any(uuid, contexts)?;
        Some((entry.snapshot.user.prefix, entry.snapshot.user.suffix))
    }

    /// Refreshes one player's snapshots, using `If-None-Match`.
    pub async fn refresh_player(&self, player: &Player) -> stonyperms_core::Result<()> {
        let contexts = self.contexts_for(player);
        self.refresh_uuid(uuid_of(player), &contexts).await
    }

    /// Refreshes one UUID for a known context set.
    pub async fn refresh_uuid(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> stonyperms_core::Result<()> {
        let etag = {
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.etag(uuid, contexts)
        };
        let fetch = self.client.snapshot(uuid, contexts, etag.as_deref()).await;
        match fetch {
            Ok(SnapshotFetch::NotModified { etag }) => {
                // The guard is scoped so `record_success` cannot take the cache lock twice.
                let revision = {
                    let mut cache = self
                        .cache
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    cache.touch(
                        uuid,
                        contexts,
                        self.refresh_ttl(),
                        self.config.stale_grace(),
                        etag,
                    );
                    cache.revision()
                };
                self.record_success(0, revision);
            }
            Ok(SnapshotFetch::Modified { snapshot, etag }) => {
                self.store_snapshot(uuid, contexts, snapshot, etag);
            }
            Err(error) => {
                self.record_error(&error);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Stores one snapshot and folds its revision into the status record.
    fn store_snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        snapshot: stonyperms_core::Snapshot,
        etag: Option<String>,
    ) {
        let ttl = self.snapshot_ttl(snapshot.ttl_seconds);
        let revision = snapshot.revision;
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.put(
                uuid,
                contexts,
                snapshot,
                ttl,
                self.config.stale_grace(),
                etag,
            );
        }
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.revision = status.revision.max(revision);
        status.last_refresh = Some(Instant::now());
        status.last_error = None;
    }

    /// Refreshes every online player, grouped by context set.
    pub async fn refresh_all(&self, server: &Server) -> stonyperms_core::Result<usize> {
        let mut groups: BTreeMap<String, (BTreeMap<String, String>, Vec<Uuid>)> = BTreeMap::new();
        for player in server.get_all_players() {
            let contexts = self.contexts_for(&player);
            let key = stonyperms_core::context::cache_key(&contexts);
            groups
                .entry(key)
                .or_insert_with(|| (contexts, Vec::new()))
                .1
                .push(uuid_of(&player));
        }

        let mut count = 0;
        let mut revision = self.current_revision();
        for (_, (contexts, uuids)) in groups {
            for chunk in uuids.chunks(100) {
                match self.client.batch_snapshots(chunk, &contexts).await {
                    Ok(batch) => {
                        revision = revision.max(batch.revision);
                        for (id, snapshot) in batch.players {
                            let Ok(uuid) = Uuid::parse_str(&id) else {
                                continue;
                            };
                            self.store_snapshot(uuid, &contexts, snapshot, None);
                            count += 1;
                        }
                    }
                    Err(error) => {
                        self.record_error(&error);
                        return Err(error);
                    }
                }
            }
        }
        self.record_success(count, revision);
        // Refresh the player-list display names from the snapshots that were just stored, so a
        // prefix change reaches the tab list at the same cadence as permission checks.
        for player in server.get_all_players() {
            self.update_display_name(&player);
        }
        Ok(count)
    }

    /// Periodic refresh invoked by the scheduler.
    ///
    /// The revision poll decides whether Gate moved since the last cycle; the cadence check keeps
    /// snapshot TTLs from lapsing while Gate is idle. Neither step holds a cache lock across the
    /// awaits, and the whole body is one short request pair, so the server tick is never blocked:
    /// the task is scheduled by the host and every call it makes is asynchronous.
    ///
    /// An SSE subscription is not possible with this transport: `WasiTransport` collects the whole
    /// `wasi:http` response body before returning, so `GET /v1/events` would never yield a frame.
    /// `stonyperms-core`'s `sse` module is likewise reserved for the core API workstream. Polling
    /// `/v1/revision` plus the batch snapshot refresh covers the same invalidation need at the
    /// configured `bridge.refresh_seconds` cadence.
    pub async fn periodic_refresh(&self, server: &Server) -> stonyperms_core::Result<()> {
        let interval = self.config.refresh_interval();
        let due = self
            .status()
            .last_refresh
            .is_none_or(|at| at.elapsed() >= interval / 2);

        let polled = match self.client.revision().await {
            Ok(revision) => {
                let mut status = self
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                status.last_poll = Some(Instant::now());
                status.polled_revision = revision.revision;
                Some(revision.revision)
            }
            Err(error) => {
                self.record_error(&error);
                None
            }
        };
        let moved = polled.is_some_and(|revision| revision > self.current_revision());
        if due || moved {
            self.refresh_all(server).await?;
        }
        Ok(())
    }

    /// Fetches an authoritative check for `/spb check`.
    pub async fn check_authoritative(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> stonyperms_core::Result<stonyperms_core::CheckResponse> {
        self.client.check(uuid, permission, contexts).await
    }

    /// Invalidates one user's cache, used after a user write.
    pub fn invalidate_user(&self, uuid: Uuid) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.invalidate_user(uuid);
    }

    /// Invalidates the whole cache, used after a group or track write.
    pub fn invalidate_all(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }

    /// Refreshes the display name of one online player when `chat.display` is enabled.
    pub fn update_display_name(&self, player: &Player) {
        if !self.config.chat.display {
            return;
        }
        let contexts = self.contexts_for(player);
        let Some((prefix, suffix)) = self.cached_affixes(uuid_of(player), &contexts) else {
            return;
        };
        let name = player.get_name();
        let display = crate::chat::format_display_name(&self.config, &prefix, &name, &suffix);
        player.set_display_name(
            pumpkin_plugin_api::TextComponent::from_legacy_string_with_code(&display, '&'),
        );
    }

    /// Highest revision the cache has accepted.
    fn current_revision(&self) -> u64 {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.revision()
    }

    /// TTL applied when a snapshot does not carry its own, or carries a non-positive one.
    fn refresh_ttl(&self) -> Duration {
        self.config.refresh_interval()
    }

    /// Honours the TTL Gate recommends, falling back to the configured refresh interval.
    ///
    /// Gate's `ttlSeconds` is authoritative when present, because it already reflects
    /// `api_snapshot_ttl_seconds`; the local interval only covers a snapshot without one.
    fn snapshot_ttl(&self, ttl_seconds: i64) -> Duration {
        if ttl_seconds <= 0 {
            return self.refresh_ttl();
        }
        let seconds = u64::try_from(ttl_seconds).unwrap_or(0).max(5);
        Duration::from_secs(seconds)
    }

    fn record_success(&self, refreshed: usize, revision: u64) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.last_refresh = Some(Instant::now());
        status.last_error = None;
        status.revision = status.revision.max(revision);
        if refreshed > 0 {
            status.last_player_count = refreshed;
        }
    }

    fn record_error(&self, error: &Error) {
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.last_error = Some(error.to_string());
    }
}

/// Converts a Pumpkin player handle into the UUID used by the Gate API.
#[must_use]
pub(crate) fn uuid_of(player: &Player) -> Uuid {
    let id = player.get_id();
    Uuid::from_u64_pair(id.high, id.low)
}

fn decision_for(
    entry: &CachedSnapshot,
    permission: &str,
    contexts: &BTreeMap<String, String>,
) -> Decision {
    stonyperms_core::resolver::resolve(&entry.snapshot, permission, contexts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stonyperms_core::model::{Node, Snapshot, UserInfo};

    const NODE: &str = "test.allow";

    fn config(fail_closed: bool, use_stale: bool) -> Config {
        let mut config = Config::with_defaults();
        config.bridge.fail_closed = fail_closed;
        config.bridge.use_stale_on_error = use_stale;
        config
    }

    fn snapshot(granted: bool) -> Snapshot {
        Snapshot {
            schema_version: 1,
            revision: 1,
            ttl_seconds: 30,
            user: UserInfo {
                username: "Tester".to_owned(),
                primary_group: "default".to_owned(),
                ..UserInfo::default()
            },
            nodes: if granted {
                vec![Node {
                    key: NODE.to_owned(),
                    value: true,
                    source: "user".to_owned(),
                    user: true,
                    ..Node::default()
                }]
            } else {
                Vec::new()
            },
            ..Snapshot::default()
        }
    }

    /// Builds a runtime whose cache already holds one snapshot for a fixed UUID.
    fn cached(
        config: Config,
        ttl: Duration,
        grace: Duration,
        granted: bool,
    ) -> (Runtime, Uuid, BTreeMap<String, String>) {
        let runtime = Runtime::build(config, PathBuf::from("/tmp/stonyperms-test"));
        let uuid = Uuid::from_u64_pair(7, 9);
        let contexts = BTreeMap::new();
        runtime
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .put(uuid, &contexts, snapshot(granted), ttl, grace, None);
        (runtime, uuid, contexts)
    }

    #[test]
    fn fresh_snapshot_answers_from_cache() {
        let (runtime, uuid, contexts) = cached(
            config(true, true),
            Duration::from_secs(60),
            Duration::from_secs(60),
            true,
        );
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::True);
        assert_eq!(decision.source, "user");
    }

    #[test]
    fn a_snapshot_without_the_node_stays_undefined() {
        let (runtime, uuid, contexts) = cached(
            config(true, true),
            Duration::from_secs(60),
            Duration::from_secs(60),
            false,
        );
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::Undefined);
        assert!(!decision.defined());
    }

    #[test]
    fn an_empty_cache_fails_closed() {
        let runtime = Runtime::build(config(true, true), PathBuf::from("/tmp/stonyperms-test"));
        let decision = runtime.check_cached(Uuid::from_u64_pair(1, 2), NODE, &BTreeMap::new());
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn an_empty_cache_stays_undefined_when_open() {
        let runtime = Runtime::build(config(false, true), PathBuf::from("/tmp/stonyperms-test"));
        let decision = runtime.check_cached(Uuid::from_u64_pair(1, 2), NODE, &BTreeMap::new());
        assert_eq!(decision.value, Tri::Undefined);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn a_stale_entry_is_served_only_with_the_stale_policy() {
        let ttl = Duration::ZERO;
        let grace = Duration::from_secs(60);
        let (allowed, uuid, contexts) = cached(config(true, true), ttl, grace, true);
        assert_eq!(allowed.check_cached(uuid, NODE, &contexts).value, Tri::True);

        let (denied, uuid, contexts) = cached(config(true, false), ttl, grace, true);
        let decision = denied.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }

    #[test]
    fn an_entry_past_the_grace_window_is_unavailable() {
        let (runtime, uuid, contexts) =
            cached(config(true, true), Duration::ZERO, Duration::ZERO, true);
        let decision = runtime.check_cached(uuid, NODE, &contexts);
        assert_eq!(decision.value, Tri::False);
        assert_eq!(decision.source, UNAVAILABLE_SOURCE);
    }
}
