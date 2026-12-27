//! Stored flat-file records shared with `stonyperms-gate` and `stonyperms-java`.
//!
//! Field order, `camelCase` names, and omit-empty behaviour mirror the Go structs in
//! `stonyperms-gate/model`, so records written by this crate stay byte-compatible with the
//! canonical JSON backend described in `spec/SPEC.md` section 8.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// `omitempty` predicate for the optional integer fields of the Go structs.
fn is_zero(value: &i64) -> bool {
    *value == 0
}

/// A stored permission node (SPEC section 4).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// Permission key: literal, wildcard, shorthand, or `r=<pattern>` regex.
    #[serde(default)]
    pub key: String,
    /// `true` grants the permission, `false` denies it.
    #[serde(default)]
    pub value: bool,
    /// Unix expiry in seconds; `0` means permanent (SPEC section 2).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub expiry: i64,
    /// Context constraints; an empty map applies in every context (SPEC section 3).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, String>,
}

impl Node {
    /// Returns true when the node has an expiry that has passed at `now`, per SPEC section 2.
    #[must_use]
    pub const fn is_expired(&self, now: i64) -> bool {
        self.expiry > 0 && now >= self.expiry
    }

    /// Returns true when every node context matches `query` case-insensitively (SPEC section 3).
    #[must_use]
    pub fn matches_context(&self, query: &BTreeMap<String, String>) -> bool {
        matches_context(&self.contexts, query)
    }

    /// Returns true when the node is both unexpired and context-matching.
    #[must_use]
    pub fn active(&self, now: i64, contexts: &BTreeMap<String, String>) -> bool {
        !self.is_expired(now) && self.matches_context(contexts)
    }
}

/// Applies SPEC section 3: empty entry contexts are global, otherwise every key must match.
#[must_use]
pub fn matches_context(entry: &BTreeMap<String, String>, query: &BTreeMap<String, String>) -> bool {
    if entry.is_empty() {
        return true;
    }
    if query.is_empty() {
        return false;
    }
    entry.iter().all(|(key, value)| {
        query
            .get(key)
            .is_some_and(|candidate| candidate.eq_ignore_ascii_case(value))
    })
}

/// A parent group relationship with optional expiry and context (SPEC section 6.1).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Inheritance {
    /// Lowercase parent group name.
    #[serde(default)]
    pub group: String,
    /// Unix expiry in seconds; `0` means permanent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub expiry: i64,
    /// Context constraints; an empty map applies in every context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, String>,
}

impl Inheritance {
    /// Returns true when the inheritance has expired at `now`.
    #[must_use]
    pub const fn is_expired(&self, now: i64) -> bool {
        self.expiry > 0 && now >= self.expiry
    }

    /// Returns true when the inheritance applies to `query` contexts.
    #[must_use]
    pub fn matches_context(&self, query: &BTreeMap<String, String>) -> bool {
        matches_context(&self.contexts, query)
    }

    /// Returns true when the inheritance is both unexpired and context-matching.
    #[must_use]
    pub fn active(&self, now: i64, contexts: &BTreeMap<String, String>) -> bool {
        !self.is_expired(now) && self.matches_context(contexts)
    }
}

/// A prioritized prefix or suffix (the Go `PriorityMeta` record, SPEC section 7).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Affix {
    /// Higher priority wins when several affixes are active.
    #[serde(default)]
    pub priority: i32,
    /// Affix text, joined as-is into the final prefix/suffix.
    #[serde(default)]
    pub value: String,
    /// Unix expiry in seconds; `0` means permanent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub expiry: i64,
    /// Context constraints; an empty map applies in every context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, String>,
}

impl Affix {
    /// Returns true when the affix has expired at `now`.
    #[must_use]
    pub const fn is_expired(&self, now: i64) -> bool {
        self.expiry > 0 && now >= self.expiry
    }

    /// Returns true when the affix applies to `query` contexts.
    #[must_use]
    pub fn matches_context(&self, query: &BTreeMap<String, String>) -> bool {
        matches_context(&self.contexts, query)
    }

    /// Returns true when the affix is both unexpired and context-matching.
    #[must_use]
    pub fn active(&self, now: i64, contexts: &BTreeMap<String, String>) -> bool {
        !self.is_expired(now) && self.matches_context(contexts)
    }
}

/// A contextual or temporary metadata entry (SPEC section 7.3).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaEntry {
    /// Metadata key; case is preserved when stored.
    #[serde(default)]
    pub key: String,
    /// Metadata value.
    #[serde(default)]
    pub value: String,
    /// Higher priority wins when two entries match equally well.
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    /// Unix expiry in seconds; `0` means permanent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub expiry: i64,
    /// Context constraints; an empty map applies in every context.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, String>,
}

/// `omitempty` predicate for `MetaEntry::priority`, which uses `int` in Go.
fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

impl MetaEntry {
    /// Returns true when the entry has expired at `now`.
    #[must_use]
    pub const fn is_expired(&self, now: i64) -> bool {
        self.expiry > 0 && now >= self.expiry
    }

    /// Returns true when the entry applies to `query` contexts.
    #[must_use]
    pub fn matches_context(&self, query: &BTreeMap<String, String>) -> bool {
        matches_context(&self.contexts, query)
    }

    /// Returns true when the entry is both unexpired and context-matching.
    #[must_use]
    pub fn active(&self, now: i64, contexts: &BTreeMap<String, String>) -> bool {
        !self.is_expired(now) && self.matches_context(contexts)
    }
}

/// A stored group (`users` mirror it, minus the identity fields).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    /// Lowercase group name, unique within `groups.json`.
    #[serde(default)]
    pub name: String,
    /// Optional display name; empty falls back to `name`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    /// Inheritance weight; higher wins when ordering inherited groups.
    #[serde(default)]
    pub weight: i32,
    /// Parent group relationships.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<Inheritance>,
    /// Direct permission nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Node>,
    /// Static metadata, always applied when the resolving contexts match.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, String>,
    /// Contextual and temporary metadata entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meta_entries: Vec<MetaEntry>,
    /// Prefix candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<Affix>,
    /// Suffix candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suffixes: Vec<Affix>,
}

impl Group {
    /// Creates an empty group with a normalized lowercase name.
    #[must_use]
    pub fn new(name: impl AsRef<str>, weight: i32) -> Self {
        Self {
            name: name.as_ref().trim().to_ascii_lowercase(),
            weight,
            ..Self::default()
        }
    }

    /// Returns the display name, falling back to the group name like the Go engine.
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }

    /// Removes expired temporary nodes, parents, prefixes, suffixes, and metadata entries.
    pub fn clean_expired(&mut self, now: i64) -> usize {
        clean_expired_common(
            &mut self.nodes,
            &mut self.parents,
            &mut self.prefixes,
            &mut self.suffixes,
            &mut self.meta_entries,
            now,
        )
    }
}

/// A stored user record (`users/<uuid>.json`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct User {
    /// Player UUID.
    #[serde(default)]
    pub uuid: Uuid,
    /// Last known username.
    #[serde(default)]
    pub username: String,
    /// Stored primary group; empty falls back to the configured default group.
    #[serde(default)]
    pub primary_group: String,
    /// Parent group relationships.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<Inheritance>,
    /// Direct permission nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Node>,
    /// Static metadata, overridden by `meta_entries` and inherited groups.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, String>,
    /// Contextual and temporary metadata entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub meta_entries: Vec<MetaEntry>,
    /// Prefix candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prefixes: Vec<Affix>,
    /// Suffix candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suffixes: Vec<Affix>,
}

impl User {
    /// Creates an empty user with the canonical `default` primary group.
    #[must_use]
    pub fn new(uuid: Uuid, username: impl AsRef<str>) -> Self {
        Self {
            uuid,
            username: username.as_ref().to_owned(),
            primary_group: "default".to_owned(),
            ..Self::default()
        }
    }

    /// Removes expired temporary nodes, parents, prefixes, suffixes, and metadata entries.
    pub fn clean_expired(&mut self, now: i64) -> usize {
        clean_expired_common(
            &mut self.nodes,
            &mut self.parents,
            &mut self.prefixes,
            &mut self.suffixes,
            &mut self.meta_entries,
            now,
        )
    }
}

/// Drops expired records from every list owned by a user or group, returning how many went.
fn clean_expired_common(
    nodes: &mut Vec<Node>,
    parents: &mut Vec<Inheritance>,
    prefixes: &mut Vec<Affix>,
    suffixes: &mut Vec<Affix>,
    meta_entries: &mut Vec<MetaEntry>,
    now: i64,
) -> usize {
    let before = nodes.len() + parents.len() + prefixes.len() + suffixes.len() + meta_entries.len();
    nodes.retain(|node| !node.is_expired(now));
    parents.retain(|parent| !parent.is_expired(now));
    prefixes.retain(|affix| !affix.is_expired(now));
    suffixes.retain(|affix| !affix.is_expired(now));
    meta_entries.retain(|entry| !entry.is_expired(now));
    let after = nodes.len() + parents.len() + prefixes.len() + suffixes.len() + meta_entries.len();
    before - after
}

/// A rank progression list (`tracks.json`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    /// Lowercase track name, unique within `tracks.json`.
    #[serde(default)]
    pub name: String,
    /// Ordered group names.
    #[serde(default)]
    pub groups: Vec<String>,
}

impl Track {
    /// Creates an empty track with a normalized lowercase name.
    #[must_use]
    pub fn new(name: impl AsRef<str>) -> Self {
        Self {
            name: name.as_ref().trim().to_ascii_lowercase(),
            groups: Vec::new(),
        }
    }
}

/// One audit-log record (`logs.json`).
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    /// Unix timestamp in seconds.
    #[serde(default)]
    pub timestamp: i64,
    /// Actor that performed the change.
    #[serde(default)]
    pub actor: String,
    /// Target kind: `user`, `group`, `track`, or `general`.
    #[serde(default)]
    pub target_type: String,
    /// Target identifier: UUID, group name, track name, or `system`.
    #[serde(default)]
    pub target: String,
    /// Human-readable description of the change.
    #[serde(default)]
    pub action: String,
}

impl LogEntry {
    /// Creates a log entry at `timestamp` with the supplied target and action.
    #[must_use]
    pub fn new(
        timestamp: i64,
        actor: impl Into<String>,
        target_type: impl Into<String>,
        target: impl Into<String>,
        action: impl Into<String>,
    ) -> Self {
        Self {
            timestamp,
            actor: actor.into(),
            target_type: target_type.into(),
            target: target.into(),
            action: action.into(),
        }
    }
}
