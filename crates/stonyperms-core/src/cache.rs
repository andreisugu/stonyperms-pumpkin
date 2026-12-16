//! Revision-aware snapshot cache with a stale grace window.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use uuid::Uuid;

use crate::context::cache_key;
use crate::model::Snapshot;

/// A cached effective snapshot for one UUID and context set.
#[derive(Clone, Debug)]
pub struct CachedSnapshot {
    /// Snapshot returned by Gate.
    pub snapshot: Snapshot,
    /// Context set the snapshot was evaluated with.
    pub contexts: BTreeMap<String, String>,
    /// Local instant when the snapshot was stored.
    pub fetched_at: Instant,
    /// Local instant when the snapshot becomes stale.
    pub expires_at: Instant,
    /// Local instant after which the snapshot must not be served.
    pub stale_until: Instant,
    /// ETag from the Gate response, if any.
    pub etag: Option<String>,
}

impl CachedSnapshot {
    /// Returns true when the snapshot is still fresh.
    #[must_use]
    pub fn is_fresh(&self, now: Instant) -> bool {
        now < self.expires_at
    }

    /// Returns true when the snapshot may be served under the stale grace policy.
    #[must_use]
    pub fn is_usable(&self, now: Instant) -> bool {
        now < self.stale_until
    }
}

/// The outcome of a cache lookup.
#[derive(Clone, Debug)]
pub enum Lookup {
    /// A fresh snapshot was found.
    Fresh(CachedSnapshot),
    /// A stale snapshot within the grace window was found.
    Stale(CachedSnapshot),
    /// Nothing usable was found.
    Missing,
}

/// Thread-safe snapshot cache keyed by `(uuid, contexts)`.
#[derive(Debug, Default)]
pub struct SnapshotCache {
    entries: BTreeMap<(Uuid, String), CachedSnapshot>,
    revision: u64,
}

impl SnapshotCache {
    /// Creates an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the highest revision observed so far.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Stores a fresh snapshot, ignoring revisions older than the current one.
    pub fn put(
        &mut self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        mut snapshot: Snapshot,
        ttl: Duration,
        stale_grace: Duration,
        etag: Option<String>,
    ) {
        if snapshot.revision < self.revision {
            return;
        }
        self.revision = self.revision.max(snapshot.revision);
        let now = Instant::now();
        let key = (uuid, cache_key(contexts));
        // Fill the UUID if the API omitted it so downstream adapters always have it.
        if snapshot.user.uuid.is_none() {
            snapshot.user.uuid = Some(uuid);
        }
        self.entries.insert(
            key,
            CachedSnapshot {
                snapshot,
                contexts: contexts.clone(),
                fetched_at: now,
                expires_at: now + ttl,
                stale_until: now + ttl + stale_grace,
                etag,
            },
        );
    }

    /// Marks an existing entry fresh after a `304 Not Modified` response.
    pub fn touch(
        &mut self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        ttl: Duration,
        stale_grace: Duration,
        etag: Option<String>,
    ) {
        let key = (uuid, cache_key(contexts));
        if let Some(entry) = self.entries.get_mut(&key) {
            let now = Instant::now();
            entry.fetched_at = now;
            entry.expires_at = now + ttl;
            entry.stale_until = now + ttl + stale_grace;
            if etag.is_some() {
                entry.etag = etag;
            }
        }
    }

    /// Looks up a snapshot without refreshing it.
    #[must_use]
    pub fn lookup(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        now: Instant,
    ) -> Lookup {
        let key = (uuid, cache_key(contexts));
        match self.entries.get(&key) {
            Some(entry) if entry.is_fresh(now) => Lookup::Fresh(entry.clone()),
            Some(entry) if entry.is_usable(now) => Lookup::Stale(entry.clone()),
            _ => Lookup::Missing,
        }
    }

    /// Returns a fresh or stale entry, preferring fresh.
    #[must_use]
    pub fn lookup_any(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<CachedSnapshot> {
        let key = (uuid, cache_key(contexts));
        self.entries.get(&key).cloned()
    }

    /// Returns the ETag for a cached entry, if present.
    #[must_use]
    pub fn etag(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
    ) -> Option<String> {
        let key = (uuid, cache_key(contexts));
        self.entries.get(&key).and_then(|entry| entry.etag.clone())
    }

    /// Drops every cached context set for one user.
    pub fn invalidate_user(&mut self, uuid: Uuid) {
        self.entries.retain(|(cached_uuid, _), _| *cached_uuid != uuid);
    }

    /// Drops every cached snapshot.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the number of cached snapshots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when the cache is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns all cached snapshots for one user.
    #[must_use]
    pub fn user_entries(&self, uuid: Uuid) -> Vec<CachedSnapshot> {
        self.entries
            .iter()
            .filter(|((cached_uuid, _), _)| *cached_uuid == uuid)
            .map(|(_, entry)| entry.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(revision: u64) -> Snapshot {
        Snapshot {
            schema_version: 1,
            revision,
            ..Snapshot::default()
        }
    }

    #[test]
    fn ignores_older_revisions_and_honours_ttl() {
        let mut cache = SnapshotCache::new();
        let uuid = Uuid::nil();
        let contexts = BTreeMap::new();
        cache.put(
            uuid,
            &contexts,
            snapshot(10),
            Duration::from_secs(30),
            Duration::from_secs(60),
            None,
        );
        cache.put(
            uuid,
            &contexts,
            snapshot(9),
            Duration::from_secs(30),
            Duration::from_secs(60),
            None,
        );
        assert_eq!(cache.revision(), 10);
        assert!(matches!(
            cache.lookup(uuid, &contexts, Instant::now()),
            Lookup::Fresh(_)
        ));
        assert!(matches!(
            cache.lookup(uuid, &contexts, Instant::now() + Duration::from_secs(100)),
            Lookup::Missing
        ));
    }
}
