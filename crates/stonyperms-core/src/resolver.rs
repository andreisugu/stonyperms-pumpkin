//! Resolution of a permission against an evaluation-ordered snapshot.
//!
//! Gate has already sorted nodes by source and specificity. The resolver only
//! has to preserve that order, filter expired/context-mismatched nodes, and
//! choose the first matching node per source. This mirrors
//! `stonyperms-java/core PermissionResolver` and `engine.Evaluate`.

use std::collections::BTreeMap;

use crate::model::{Node, Snapshot, Tri};

/// Result of resolving one permission from a cached snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Tri-state result.
    pub value: Tri,
    /// Source label for diagnostics.
    pub source: String,
    /// Matching node, when one was found.
    pub node: Option<Node>,
}

impl Decision {
    fn undefined(source: impl Into<String>) -> Self {
        Self {
            value: Tri::Undefined,
            source: source.into(),
            node: None,
        }
    }

    /// Returns true when the decision has a concrete true/false result.
    #[must_use]
    pub const fn defined(&self) -> bool {
        !matches!(self.value, Tri::Undefined)
    }
}

/// Resolves a permission against a snapshot at the current Unix time.
#[must_use]
pub fn resolve(
    snapshot: &Snapshot,
    permission: &str,
    contexts: &BTreeMap<String, String>,
) -> Decision {
    resolve_at(
        snapshot,
        permission,
        contexts,
        time::OffsetDateTime::now_utc().unix_timestamp(),
    )
}

/// Resolves a permission against a snapshot at a fixed Unix time.
#[must_use]
pub fn resolve_at(
    snapshot: &Snapshot,
    permission: &str,
    contexts: &BTreeMap<String, String>,
    now_epoch_seconds: i64,
) -> Decision {
    if snapshot.user.uuid.is_none()
        && snapshot.user.username.is_empty()
        && snapshot.user.primary_group.is_empty()
        && snapshot.groups.is_empty()
        && snapshot.nodes.is_empty()
    {
        return Decision::undefined("none (nil user)");
    }
    let target = permission.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Decision::undefined("default (undefined)");
    }

    // Preserve the evaluation order of the snapshot by walking sources in the
    // order they first appear. User nodes always come first.
    let mut sources: Vec<(String, Vec<&Node>)> = vec![("user".to_owned(), Vec::new())];
    for group in &snapshot.groups {
        let key = format!("group:{}", group.name);
        if !sources.iter().any(|(name, _)| name == &key) {
            sources.push((key, Vec::new()));
        }
    }
    for node in &snapshot.nodes {
        let key = if node.user {
            "user".to_owned()
        } else {
            node.source.clone()
        };
        if let Some((_, nodes)) = sources.iter_mut().find(|(name, _)| name == &key) {
            nodes.push(node);
        } else {
            sources.push((key, vec![node]));
        }
    }

    for (source, nodes) in sources {
        let mut best: Option<(&Node, crate::model::MatchResult)> = None;
        for node in nodes {
            if !node.active(now_epoch_seconds, contexts) {
                continue;
            }
            let matched = node.evaluate_match(&target);
            if !matched.matched {
                continue;
            }
            let replace = match best {
                None => true,
                Some((current, current_match)) => {
                    better_match(node, matched, current, current_match)
                }
            };
            if replace {
                best = Some((node, matched));
            }
        }
        if let Some((node, matched)) = best {
            let label = if matched.exact {
                if source == "user" {
                    "user:direct".to_owned()
                } else {
                    source
                }
            } else {
                format!("{source}:wildcard ({})", node.key)
            };
            return Decision {
                value: if node.value { Tri::True } else { Tri::False },
                source: label,
                node: Some(node.clone()),
            };
        }
    }

    if let Some(decision) = synthetic_group_permission(snapshot, &target) {
        return decision;
    }

    Decision::undefined("default (undefined)")
}

/// LuckPerms-style synthetic group permissions evaluated only when no explicit node matched.
fn synthetic_group_permission(snapshot: &Snapshot, target: &str) -> Option<Decision> {
    let mut primary = snapshot.user.primary_group.trim().to_ascii_lowercase();
    if primary.is_empty() {
        primary = "default".to_owned();
    }
    let primary_granted = |name: &str| {
        Some(Decision {
            value: Tri::True,
            source: format!("synthetic:primarygroup:{name}"),
            node: None,
        })
    };
    let group_granted = |name: &str| {
        Some(Decision {
            value: Tri::True,
            source: format!("synthetic:group:{name}"),
            node: None,
        })
    };
    if let Some(name) = target.strip_prefix("stonyperms.primarygroup.") {
        let name = name.trim();
        if !name.is_empty() && primary == name {
            return primary_granted(name);
        }
        return None;
    }
    let name = target
        .strip_prefix("stonyperms.group.")
        .or_else(|| target.strip_prefix("group."))?
        .trim();
    if name.is_empty() {
        return None;
    }
    if primary == name
        || snapshot
            .groups
            .iter()
            .any(|group| group.name.eq_ignore_ascii_case(name))
    {
        return group_granted(name);
    }
    None
}

fn better_match(
    candidate: &Node,
    candidate_match: crate::model::MatchResult,
    current: &Node,
    current_match: crate::model::MatchResult,
) -> bool {
    if candidate_match.exact != current_match.exact {
        return candidate_match.exact;
    }
    let candidate_contexts = candidate.contexts.len();
    let current_contexts = current.contexts.len();
    if candidate_match.exact {
        if candidate_contexts != current_contexts {
            return candidate_contexts > current_contexts;
        }
        if candidate_match.specificity != current_match.specificity {
            return candidate_match.specificity > current_match.specificity;
        }
        return !candidate.value && current.value;
    }
    if candidate_match.specificity != current_match.specificity {
        return candidate_match.specificity > current_match.specificity;
    }
    if candidate_contexts != current_contexts {
        return candidate_contexts > current_contexts;
    }
    !candidate.value && current.value
}

/// Materializes defined permissions from a snapshot into a map.
#[must_use]
pub fn materialize(
    snapshot: &Snapshot,
    permissions: impl IntoIterator<Item = impl AsRef<str>>,
    contexts: &BTreeMap<String, String>,
) -> BTreeMap<String, bool> {
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let mut out = BTreeMap::new();
    for permission in permissions {
        let key = permission.as_ref().trim().to_ascii_lowercase();
        if key.is_empty() || out.contains_key(&key) {
            continue;
        }
        let decision = resolve_at(snapshot, &key, contexts, now);
        if let Some(value) = decision.value.as_bool() {
            out.insert(key, value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::model::{GroupRef, Snapshot, UserInfo};

    fn snapshot(nodes: Vec<Node>) -> Snapshot {
        Snapshot {
            schema_version: 1,
            revision: 1,
            user: UserInfo {
                username: "tester".to_owned(),
                primary_group: "default".to_owned(),
                ..UserInfo::default()
            },
            groups: vec![
                GroupRef {
                    name: "admin".to_owned(),
                    weight: 100,
                    ..GroupRef::default()
                },
                GroupRef {
                    name: "default".to_owned(),
                    weight: 0,
                    ..GroupRef::default()
                },
            ],
            nodes,
            ..Snapshot::default()
        }
    }

    #[test]
    fn exact_user_node_beats_group_wildcard() {
        let snapshot = snapshot(vec![
            Node {
                key: "vip.*".to_owned(),
                value: false,
                source: "group:default".to_owned(),
                ..Node::default()
            },
            Node {
                key: "vip.keep".to_owned(),
                value: true,
                source: "user".to_owned(),
                user: true,
                ..Node::default()
            },
        ]);
        let contexts = BTreeMap::new();
        let result = resolve(&snapshot, "vip.keep", &contexts);
        assert_eq!(result.value, Tri::True);
        assert_eq!(result.source, "user:direct");
    }

    #[test]
    fn wildcard_matches_and_negative_wins_ties() {
        let snapshot = snapshot(vec![
            Node {
                key: "demo.*".to_owned(),
                value: true,
                source: "group:admin".to_owned(),
                ..Node::default()
            },
            Node {
                key: "demo.*".to_owned(),
                value: false,
                source: "group:admin".to_owned(),
                ..Node::default()
            },
        ]);
        let contexts = BTreeMap::new();
        let result = resolve(&snapshot, "demo.fly", &contexts);
        assert_eq!(result.value, Tri::False);
    }

    #[test]
    fn expiry_and_context_are_honoured() {
        let mut context = BTreeMap::new();
        context.insert("server".to_owned(), "lobby".to_owned());
        let snapshot = snapshot(vec![Node {
            key: "lobby.only".to_owned(),
            value: true,
            expiry: 10,
            contexts: context.clone(),
            source: "user".to_owned(),
            user: true,
            ..Node::default()
        }]);
        assert_eq!(
            resolve_at(&snapshot, "lobby.only", &context, 5).value,
            Tri::True
        );
        assert_eq!(
            resolve_at(&snapshot, "lobby.only", &context, 11).value,
            Tri::Undefined
        );
        assert_eq!(
            resolve_at(&snapshot, "lobby.only", &BTreeMap::new(), 5).value,
            Tri::Undefined
        );
    }

    #[test]
    fn synthetic_group_labels_match_java_and_gate() {
        let snap = snapshot(Vec::new());
        let ctx = BTreeMap::new();

        let primary = resolve_at(&snap, "stonyperms.primarygroup.default", &ctx, 5);
        assert_eq!(primary.value, Tri::True);
        assert_eq!(primary.source, "synthetic:primarygroup:default");

        let grp = resolve_at(&snap, "stonyperms.group.admin", &ctx, 5);
        assert_eq!(grp.value, Tri::True);
        assert_eq!(grp.source, "synthetic:group:admin");

        let short = resolve_at(&snap, "group.admin", &ctx, 5);
        assert_eq!(short.value, Tri::True);
        assert_eq!(short.source, "synthetic:group:admin");
    }
}
