//! Wire models for the StonyPerms HTTP API and the standalone storage format.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

/// Maximum number of shorthand expansions for one permission pattern.
pub const MAX_SHORTHAND_EXPANSIONS: usize = 128;

/// Three-valued permission result, matching the Gate engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tri {
    /// Explicitly granted.
    True,
    /// Explicitly denied.
    False,
    /// No matching node was found.
    Undefined,
}

impl Tri {
    /// Returns the wire name used by the HTTP API.
    #[must_use]
    pub const fn wire(self) -> &'static str {
        match self {
            Self::True => "true",
            Self::False => "false",
            Self::Undefined => "undefined",
        }
    }

    /// Parses a wire value, defaulting to [`Tri::Undefined`] for unknown input.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "true" => Self::True,
            "false" => Self::False,
            _ => Self::Undefined,
        }
    }

    /// Returns the boolean value for defined results.
    #[must_use]
    pub const fn as_bool(self) -> Option<bool> {
        match self {
            Self::True => Some(true),
            Self::False => Some(false),
            Self::Undefined => None,
        }
    }
}

/// A health response from `GET /v1/health`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Health {
    /// `"ok"` when the API is serving requests.
    pub status: String,
    /// Schema version, always `1` for this client.
    #[serde(default)]
    pub schema_version: u32,
    /// Current manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Whether the write tier is enabled on Gate.
    #[serde(default)]
    pub write_enabled: bool,
    /// Whether SSE is enabled on Gate.
    #[serde(default)]
    pub sse_enabled: bool,
}

/// A revision response from `GET /v1/revision`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Revision {
    /// Current manager revision.
    #[serde(default)]
    pub revision: u64,
}

/// The effective user object embedded in a snapshot.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInfo {
    /// Player UUID.
    #[serde(default)]
    pub uuid: Option<Uuid>,
    /// Last known username.
    #[serde(default)]
    pub username: String,
    /// Stored primary group key.
    #[serde(default)]
    pub primary_group: String,
    /// True when the user is synthesized from the default group.
    #[serde(default)]
    pub synthetic: bool,
    /// Resolved metadata for the active contexts.
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
    /// Active stacked prefix.
    #[serde(default)]
    pub prefix: String,
    /// Active stacked suffix.
    #[serde(default)]
    pub suffix: String,
}

/// A group reference embedded in a snapshot, ordered by descending weight.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRef {
    /// Lowercase group key.
    #[serde(default)]
    pub name: String,
    /// Human-readable display name.
    #[serde(default)]
    pub display_name: String,
    /// Sorting weight; higher wins.
    #[serde(default)]
    pub weight: i32,
}

/// A resolved permission node embedded in a snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// Permission key, wildcard, shorthand, or `r=` regex.
    #[serde(default)]
    pub key: String,
    /// true for a grant, false for a denial.
    #[serde(default)]
    pub value: bool,
    /// Context constraints that were satisfied when the snapshot was built.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contexts: BTreeMap<String, String>,
    /// Unix expiry seconds, or 0 for permanent.
    #[serde(default)]
    pub expiry: i64,
    /// Source label, e.g. `user`, `group:vip`, or `group:vip:wildcard (vip.*)`.
    #[serde(default)]
    pub source: String,
    /// Weight of the source group, or 0 for direct user nodes.
    #[serde(default)]
    pub weight: i32,
    /// True when the node belongs to the direct user record.
    #[serde(default)]
    pub user: bool,
}

/// Result of matching one node against a requested permission.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MatchResult {
    /// Whether the node matches at all.
    pub matched: bool,
    /// Whether the match was an exact key.
    pub exact: bool,
    /// Higher values are more specific wildcards.
    pub specificity: usize,
}

impl Node {
    /// Returns true when the node has an expiry that has passed.
    #[must_use]
    pub const fn is_expired(&self, now_epoch_seconds: i64) -> bool {
        self.expiry > 0 && now_epoch_seconds >= self.expiry
    }

    /// Returns true when every node context is present in the query with a case-insensitive value match.
    #[must_use]
    pub fn matches_context(&self, query: &BTreeMap<String, String>) -> bool {
        if self.contexts.is_empty() {
            return true;
        }
        if query.is_empty() {
            return false;
        }
        self.contexts.iter().all(|(key, value)| {
            query
                .get(key)
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(value))
        })
    }

    /// Returns true when the node is active for the supplied time and contexts.
    #[must_use]
    pub fn active(&self, now_epoch_seconds: i64, contexts: &BTreeMap<String, String>) -> bool {
        !self.is_expired(now_epoch_seconds) && self.matches_context(contexts)
    }

    /// Evaluates whether this node matches a normalized lowercase permission.
    #[must_use]
    pub fn evaluate_match(&self, permission: &str) -> MatchResult {
        let target = permission.trim().to_ascii_lowercase();
        if target.is_empty() || self.key.trim().is_empty() {
            return MatchResult::default();
        }
        let raw_key = self.key.trim();
        if raw_key
            .get(..2)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("r="))
        {
            let pattern = raw_key[2..].trim();
            if pattern.is_empty() {
                return MatchResult::default();
            }
            return match compile_regex(pattern) {
                Some(regex) if regex.is_match(&target) => MatchResult {
                    matched: true,
                    exact: false,
                    specificity: pattern.len(),
                },
                _ => MatchResult::default(),
            };
        }

        let key = raw_key.to_ascii_lowercase();
        if !key.contains(['{', '(']) {
            if key == target {
                return MatchResult {
                    matched: true,
                    exact: true,
                    specificity: target.len() + 1,
                };
            }
            if key == "*" {
                return MatchResult {
                    matched: true,
                    exact: false,
                    specificity: 1,
                };
            }
            if key.ends_with(".*") {
                let prefix = &key[..key.len() - 1];
                if target.starts_with(prefix) {
                    return MatchResult {
                        matched: true,
                        exact: false,
                        specificity: prefix.len(),
                    };
                }
            }
            return MatchResult::default();
        }

        let mut matched = false;
        let mut specificity = 0;
        for candidate in expand_shorthand(&key) {
            if candidate == target {
                return MatchResult {
                    matched: true,
                    exact: true,
                    specificity: target.len(),
                };
            }
            if candidate == "*" && specificity < 1 {
                matched = true;
                specificity = 1;
            } else if candidate.ends_with(".*") {
                let prefix = &candidate[..candidate.len() - 1];
                if target.starts_with(prefix) && prefix.len() > specificity {
                    matched = true;
                    specificity = prefix.len();
                }
            }
        }
        MatchResult {
            matched,
            exact: false,
            specificity,
        }
    }

    /// Returns true when this node matches the permission.
    #[must_use]
    pub fn matches_permission(&self, permission: &str) -> bool {
        self.evaluate_match(permission).matched
    }

    /// Returns true for `*` or `prefix.*` keys.
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        let key = self.key.to_ascii_lowercase();
        key == "*" || key.ends_with(".*")
    }

    /// Returns true for wildcard, regex, or shorthand keys.
    #[must_use]
    pub fn is_pattern(&self) -> bool {
        let key = self.key.to_ascii_lowercase();
        self.is_wildcard() || key.starts_with("r=") || key.contains(['{', '('])
    }
}

/// Maximum number of compiled regexes kept in the process-wide cache, matching
/// `maxCompiledRegexCache` in SPEC.md.
const MAX_REGEX_CACHE: usize = 1024;

/// Bounded FIFO cache of compiled permission regexes.
#[derive(Default)]
struct RegexCache {
    entries: BTreeMap<String, Regex>,
    order: Vec<String>,
}

fn regex_cache() -> &'static Mutex<RegexCache> {
    static CACHE: OnceLock<Mutex<RegexCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RegexCache::default()))
}

fn compile_regex(pattern: &str) -> Option<Regex> {
    let mut guard = regex_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(cached) = guard.entries.get(pattern) {
        return Some(cached.clone());
    }
    let compiled = RegexBuilder::new(&format!("^(?:{pattern})$"))
        .case_insensitive(true)
        .build()
        .ok()?;
    if guard.order.len() >= MAX_REGEX_CACHE
        && let Some(oldest) = guard.order.first().cloned()
    {
        guard.order.remove(0);
        guard.entries.remove(&oldest);
    }
    guard.order.push(pattern.to_owned());
    guard.entries.insert(pattern.to_owned(), compiled.clone());
    Some(compiled)
}

/// Expands `{a,b}`, `(a|b)`, and `{1-5}` shorthand patterns.
#[must_use]
pub fn expand_shorthand(pattern: &str) -> Vec<String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.len() > 2 && trimmed[..2].eq_ignore_ascii_case("r=") {
        return vec![trimmed.to_owned()];
    }
    let mut current = vec![trimmed.to_ascii_lowercase()];
    for _ in 0..8 {
        let mut changed = false;
        let mut next = Vec::new();
        for item in &current {
            let Some((start, end)) = find_first_group(item) else {
                next.push(item.clone());
                continue;
            };
            let variants = expand_segment(&item[start + 1..end]);
            if variants.is_empty() {
                next.push(item.clone());
                continue;
            }
            changed = true;
            let prefix = &item[..start];
            let suffix = &item[end + 1..];
            for variant in variants {
                next.push(format!("{prefix}{variant}{suffix}"));
                if next.len() >= MAX_SHORTHAND_EXPANSIONS {
                    break;
                }
            }
            if next.len() >= MAX_SHORTHAND_EXPANSIONS {
                break;
            }
        }
        current = next;
        if !changed || current.len() >= MAX_SHORTHAND_EXPANSIONS {
            break;
        }
    }
    current
}

fn find_first_group(value: &str) -> Option<(usize, usize)> {
    for (start, ch) in value.char_indices() {
        let close = match ch {
            '{' => '}',
            '(' => ')',
            _ => continue,
        };
        let rest_start = start + ch.len_utf8();
        for (rel, candidate) in value[rest_start..].char_indices() {
            if candidate == close {
                return Some((start, rest_start + rel));
            }
        }
    }
    None
}

fn expand_segment(inner: &str) -> Vec<String> {
    let separator = if inner.contains('|') {
        '|'
    } else if !inner.contains(',') {
        if let Some((start, end)) = inner.split_once('-')
            && let (Ok(start), Ok(end)) = (start.trim().parse::<i64>(), end.trim().parse::<i64>())
            && start >= 0
            && end >= 0
        {
            let step: i64 = if end >= start { 1 } else { -1 };
            let mut values = Vec::new();
            let mut value = start;
            loop {
                values.push(value.to_string());
                if value == end || values.len() >= MAX_SHORTHAND_EXPANSIONS {
                    break;
                }
                let Some(next) = value.checked_add(step) else {
                    break;
                };
                value = next;
            }
            return values;
        }
        return Vec::new();
    } else {
        ','
    };
    let parts: Vec<String> = inner
        .split(separator)
        .map(|part| part.trim().to_owned())
        .collect();
    if parts.len() <= 1 { Vec::new() } else { parts }
}

/// An evaluation-ordered snapshot returned by `/v1/players/{uuid}`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    /// Schema version, always `1`.
    #[serde(default)]
    pub schema_version: u32,
    /// Manager revision that produced the snapshot.
    #[serde(default)]
    pub revision: u64,
    /// RFC 3339 generation timestamp.
    #[serde(default)]
    pub generated_at: String,
    /// Recommended cache TTL in seconds.
    #[serde(default)]
    pub ttl_seconds: i64,
    /// Effective user details.
    #[serde(default)]
    pub user: UserInfo,
    /// Inherited groups in descending weight order.
    #[serde(default)]
    pub groups: Vec<GroupRef>,
    /// Evaluation-ordered nodes.
    #[serde(default)]
    pub nodes: Vec<Node>,
}

impl Snapshot {
    /// Validates the schema version and fills the user UUID when the API omitted it.
    pub fn normalize(&mut self, uuid: Uuid) -> crate::Result<()> {
        if self.schema_version != 0 && self.schema_version != 1 {
            return Err(crate::Error::Schema(self.schema_version));
        }
        self.schema_version = 1;
        if self.user.uuid.is_none() {
            self.user.uuid = Some(uuid);
        }
        Ok(())
    }
}

/// Response from `POST /v1/players/batch`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchSnapshots {
    /// Schema version.
    #[serde(default)]
    pub schema_version: u32,
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Snapshots keyed by UUID string.
    #[serde(default)]
    pub players: BTreeMap<String, Snapshot>,
}

/// Response from `POST /v1/check`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckResponse {
    /// Tri-state value.
    #[serde(default)]
    pub value: String,
    /// Human-readable source.
    #[serde(default)]
    pub source: String,
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
}

/// A stored user summary from `GET /v1/users`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSummary {
    /// Player UUID.
    #[serde(default)]
    pub uuid: Option<Uuid>,
    /// Username.
    #[serde(default)]
    pub username: String,
    /// Primary group key.
    #[serde(default)]
    pub primary_group: String,
    /// Direct parent count or entries, platform-dependent.
    #[serde(default)]
    pub parents: serde_json::Value,
    /// Number of direct nodes.
    #[serde(default)]
    pub node_count: usize,
}

/// Paginated users response.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsersPage {
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Total matching users.
    #[serde(default)]
    pub total: usize,
    /// Page size.
    #[serde(default)]
    pub limit: usize,
    /// Page offset.
    #[serde(default)]
    pub offset: usize,
    /// User summaries.
    #[serde(default)]
    pub users: Vec<UserSummary>,
}

/// A raw user record returned by `GET /v1/users/{id}`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRecordResponse {
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Raw stored user.
    #[serde(default)]
    pub user: serde_json::Value,
}

/// A group record returned by `GET /v1/groups/{name}`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRecordResponse {
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Raw stored group.
    #[serde(default)]
    pub group: serde_json::Value,
}

/// A track record returned by `GET /v1/tracks/{name}`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackRecordResponse {
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Raw stored track.
    #[serde(default)]
    pub track: serde_json::Value,
}

/// One hit from `GET /v1/search`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    /// `user` or `group`.
    #[serde(default)]
    pub target_type: String,
    /// Group name, or username for a user hit.
    #[serde(default)]
    pub target: String,
    /// Player UUID, present on user hits.
    #[serde(default)]
    pub uuid: String,
    /// Matched permission key or parent name.
    #[serde(default)]
    pub node_key: String,
    /// true for a grant, false for a denial.
    #[serde(default)]
    pub value: bool,
    /// Unix expiry seconds, or 0 for permanent.
    #[serde(default)]
    pub expiry: i64,
    /// Context constraints on the matched entry.
    #[serde(default)]
    pub contexts: BTreeMap<String, String>,
}

/// Response for `GET /v1/search`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    /// Manager revision that answered the query.
    #[serde(default)]
    pub revision: u64,
    /// Normalised query that was searched for.
    #[serde(default)]
    pub query: String,
    /// Hits on group records.
    #[serde(default, deserialize_with = "null_as_default")]
    pub group_hits: Vec<SearchHit>,
    /// Hits on user records.
    #[serde(default, deserialize_with = "null_as_default")]
    pub user_hits: Vec<SearchHit>,
}

/// Deserializes an explicit JSON `null` as `T::default()` so nullable wire arrays are
/// tolerated instead of failing the whole response.
fn null_as_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// An ephemeral StonyPermsWeb session created through the write API.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedSession {
    /// Single-use session token.
    #[serde(default)]
    pub token: String,
    /// Browser URL to hand to the requester.
    #[serde(default)]
    pub url: String,
    /// Portable `sp1_`/`sp2_` edit code, when the server chose an offline session.
    #[serde(default)]
    pub apply_code: String,
    /// Unix expiry seconds.
    #[serde(default)]
    pub expires_at: i64,
    /// Whether edits save straight to the manager.
    #[serde(default)]
    pub live_save: bool,
    /// Number of nodes in a tree session.
    #[serde(default)]
    pub count: usize,
}

/// One predicate on a bulk update, mirroring `BulkConstraint` in the Go manager.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkConstraint {
    /// `permission`, `value`, `server`, or `world`.
    #[serde(default)]
    pub field: String,
    /// `==`, `!=`, `~~` (matches), or `!~` (does not match).
    #[serde(default)]
    pub operator: String,
    /// Value the predicate compares against.
    #[serde(default)]
    pub pattern: String,
}

/// Request body for `POST /v1/bulkupdate`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkUpdateRequest {
    /// `all`, `users`, or `groups`.
    #[serde(default)]
    pub scope: String,
    /// `update` or `delete`.
    #[serde(default)]
    pub action: String,
    /// Field to write on an `update`: `permission`, `server`, or `world`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub field: String,
    /// Value to write on an `update`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    /// Predicates every touched record must satisfy.
    #[serde(default)]
    pub constraints: Vec<BulkConstraint>,
    /// Report what would change without mutating anything.
    #[serde(default)]
    pub dry_run: bool,
}

/// Summary returned by `POST /v1/bulkupdate`, mirroring `BulkUpdateSummary` in the Go
/// manager.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkUpdateSummary {
    /// True when the request only reported what it would change.
    #[serde(default)]
    pub dry_run: bool,
    /// Number of groups the operation changed.
    #[serde(default)]
    pub groups_changed: usize,
    /// Number of users the operation changed.
    #[serde(default)]
    pub users_changed: usize,
    /// Number of nodes the operation removed or rewrote.
    #[serde(default)]
    pub nodes_affected: usize,
    /// Revision after the change, or the current one for a dry run.
    #[serde(default)]
    pub revision: u64,
}

/// A generic revision-bearing response used by write endpoints.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationResponse {
    /// Manager revision.
    #[serde(default)]
    pub revision: u64,
    /// Whether the response came from the idempotency replay cache.
    #[serde(default)]
    pub replayed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_wildcard_keeps_the_separator_dot() {
        let node = Node {
            key: "vip.*".to_owned(),
            value: true,
            ..Node::default()
        };
        assert!(node.matches_permission("vip.fly"));
        assert!(!node.matches_permission("viptrain"));
        assert!(!node.matches_permission("vip"));
        assert_eq!(node.evaluate_match("vip.fly").specificity, 4);
    }

    #[test]
    fn universal_wildcard_matches_everything() {
        let node = Node {
            key: "*".to_owned(),
            ..Node::default()
        };
        assert!(node.matches_permission("anything.at.all"));
        assert_eq!(node.evaluate_match("anything").specificity, 1);
    }

    #[test]
    fn shorthand_ranges_handle_max_i64_and_utf8_prefixes_without_overflow_or_panic() {
        let max_range = expand_shorthand("homes.{9223372036854775805-9223372036854775807}");
        assert_eq!(
            max_range,
            vec![
                "homes.9223372036854775805".to_owned(),
                "homes.9223372036854775806".to_owned(),
                "homes.9223372036854775807".to_owned(),
            ]
        );

        let huge_range = expand_shorthand("homes.{0-2147483647}");
        assert_eq!(huge_range.len(), 128);
        assert_eq!(huge_range.first().map(String::as_str), Some("homes.0"));
        assert_eq!(huge_range.last().map(String::as_str), Some("homes.127"));

        let utf8 = expand_shorthand("café.{a,b}");
        assert_eq!(utf8, vec!["café.a".to_owned(), "café.b".to_owned()]);
    }
}
