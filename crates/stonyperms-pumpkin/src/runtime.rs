//! Shared runtime state for the Pumpkin adapter.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pumpkin_plugin_api::{Player, Server};
use stonyperms_core::{
    CachedSnapshot, Config, Error, Lookup, SnapshotCache, SnapshotFetch, StonyPermsClient, Transport,
    Tri,
};
use uuid::Uuid;

use crate::wasi_http::WasiTransport;

/// Connection and cache status shown by `/spb status`.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// When the last successful refresh completed.
    pub last_refresh: Option<Instant>,
    /// Last refresh error, if any.
    pub last_error: Option<String>,
    /// Last revision observed from Gate.
    pub revision: u64,
    /// Number of players refreshed by the last cycle.
    pub last_player_count: usize,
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
        let transport: Arc<dyn Transport> = Arc::new(WasiTransport::new(
            Duration::from_millis(config.api.connect_timeout_ms.max(250)),
            config.request_timeout(),
        ));
        let client = StonyPermsClient::new(transport, config.clone());
        Ok(Self {
            config,
            data_folder,
            client,
            cache: Mutex::new(SnapshotCache::new()),
            status: Mutex::new(Status::default()),
        })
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

    /// Returns a snapshot of connection status.
    #[must_use]
    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Builds the context map for an online player.
    #[must_use]
    pub fn contexts_for(&self, player: &Player) -> BTreeMap<String, String> {
        let mut contexts = self.config.chat.contexts.clone();
        let server_name = self.config.server_name.trim();
        if !server_name.is_empty() {
            contexts.insert("server".to_owned(), server_name.to_owned());
        }
        let world = player.get_world().get_name();
        if !world.trim().is_empty() {
            contexts.insert("world".to_owned(), world);
        }
        contexts
    }

    /// Resolves a cached permission, applying the stale/fail-closed policy.
    #[must_use]
    pub fn check_cached(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> Option<(Tri, String)> {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match cache.lookup(uuid, contexts, Instant::now()) {
            Lookup::Fresh(entry) => Some(decision_for(&entry, permission, contexts)),
            Lookup::Stale(entry) if self.config.bridge.use_stale_on_error => {
                Some(decision_for(&entry, permission, contexts))
            }
            _ => None,
        }
    }

    /// Returns true when the cache has a fresh or usable snapshot for the player.
    #[must_use]
    pub fn has_snapshot(&self, uuid: Uuid, contexts: &BTreeMap<String, String>) -> bool {
        let cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.lookup_any(uuid, contexts).is_some()
    }

    /// Refreshes one player's snapshots, using `If-None-Match`.
    pub async fn refresh_player(&self, player: &Player) -> stonyperms_core::Result<()> {
        let wit_uuid = player.get_id();
        let uuid = Uuid::from_u64_pair(wit_uuid.high, wit_uuid.low);
        self.refresh_uuid(uuid, &self.contexts_for(player)).await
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
        match self.client.snapshot(uuid, contexts, etag.as_deref()).await? {
            SnapshotFetch::NotModified { etag } => {
                let mut cache = self
                    .cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                cache.touch(
                    uuid,
                    contexts,
                    Duration::from_secs(self.config.bridge.refresh_seconds.max(5)),
                    self.config.stale_grace(),
                    etag,
                );
            }
            SnapshotFetch::Modified { snapshot, etag } => {
                self.store_snapshot(uuid, contexts, snapshot, etag);
            }
        }
        Ok(())
    }

    fn store_snapshot(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        snapshot: stonyperms_core::Snapshot,
        etag: Option<String>,
    ) {
        let ttl = Duration::from_secs(
            u64::try_from(snapshot.ttl_seconds)
                .unwrap_or(self.config.bridge.refresh_seconds)
                .max(5),
        );
        let revision = snapshot.revision;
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
            let wit_uuid = player.get_id();
            let uuid = Uuid::from_u64_pair(wit_uuid.high, wit_uuid.low);
            let contexts = self.contexts_for(&player);
            let key = stonyperms_core::context::cache_key(&contexts);
            groups
                .entry(key)
                .or_insert_with(|| (contexts, Vec::new()))
                .1
                .push(uuid);
        }

        let mut count = 0;
        for (_, (contexts, uuids)) in groups {
            for chunk in uuids.chunks(100) {
                match self.client.batch_snapshots(chunk, &contexts).await {
                    Ok(batch) => {
                        for (uuid, snapshot) in batch.players {
                            let Ok(uuid) = Uuid::parse_str(&uuid) else {
                                continue;
                            };
                            self.store_snapshot(uuid, &contexts, snapshot, None);
                            count += 1;
                        }
                    }
                    Err(error) => {
                        let mut status = self
                            .status
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        status.last_error = Some(error.to_string());
                        return Err(error);
                    }
                }
            }
        }
        let mut status = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        status.last_player_count = count;
        status.last_refresh = Some(Instant::now());
        Ok(count)
    }

    /// Periodic refresh invoked by the scheduler.
    pub async fn periodic_refresh(&self, server: &Server) -> stonyperms_core::Result<()> {
        self.refresh_all(server).await.map(|_| ())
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

    /// Invalidates one user's cache.
    pub fn invalidate_user(&self, uuid: Uuid) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.invalidate_user(uuid);
    }

    /// Invalidates the whole cache.
    pub fn invalidate_all(&self) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.clear();
    }
}

fn decision_for(
    entry: &CachedSnapshot,
    permission: &str,
    contexts: &BTreeMap<String, String>,
) -> (Tri, String) {
    let decision = stonyperms_core::resolver::resolve(&entry.snapshot, permission, contexts);
    (decision.value, decision.source)
}
