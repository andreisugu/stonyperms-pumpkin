//! Rendering of the raw JSON records returned by the Gate read endpoints.
//!
//! The read endpoints return stored records rather than the evaluated snapshot model, so fields
//! are read defensively: a missing key renders as empty instead of failing the command. Layout
//! follows the Paper/Fabric bridge (`sendUserInfo`, `sendGroupInfo`, `sendPermissionInfo`).

use serde_json::Value;

use super::args::{format_duration, now_epoch_seconds};
use super::format;

/// Rows shown inline before the node list is truncated, matching the bridge.
const NODE_PREVIEW: usize = 15;

/// Returns the object stored under `key`, or a shared null value.
pub(crate) fn inner<'a>(record: &'a Value, key: &str) -> &'a Value {
    record.get(key).unwrap_or(&Value::Null)
}

/// Reads a string field, defaulting to empty.
pub(crate) fn text(record: &Value, key: &str) -> String {
    record
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Reads an integer field, defaulting to zero.
pub(crate) fn number(record: &Value, key: &str) -> i64 {
    record.get(key).and_then(Value::as_i64).unwrap_or_default()
}

/// Reads a boolean field, defaulting to false.
pub(crate) fn flag(record: &Value, key: &str) -> bool {
    record.get(key).and_then(Value::as_bool).unwrap_or(false)
}

/// Reads an array field, defaulting to empty.
pub(crate) fn array<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    record
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// Renders a contexts object as `{key=value, ...}`, the shape the bridge appends to rows.
pub(crate) fn contexts(record: &Value) -> String {
    let Some(map) = record.get("contexts").and_then(Value::as_object) else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let body = map
        .iter()
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" {{{body}}}")
}

/// Renders a `meta` object as `{key=value, ...}`.
fn meta_text(value: &Value) -> String {
    let Some(map) = value.as_object() else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let body = map
        .iter()
        .map(|(key, value)| format!("{key}={}", value.as_str().unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("{{{body}}}")
}

/// Renders `[priority]='value'` rows for prefixes or suffixes, resetting back to label grey before
/// the closing quote so trailing colour codes inside an affix value do not bleed into it.
fn affixes(items: &[Value]) -> String {
    if items.is_empty() {
        return "(none)".to_owned();
    }
    items
        .iter()
        .map(|item| {
            format!(
                "[{}]='{}{}'",
                number(item, "priority"),
                text(item, "value"),
                format::LABEL
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Renders parent rows as `group (expires in ...){contexts}`, joined with commas.
fn parents(items: &[Value]) -> String {
    if items.is_empty() {
        return "(none)".to_owned();
    }
    let now = now_epoch_seconds();
    items
        .iter()
        .map(|item| {
            let group = text(item, "group");
            let expiry = number(item, "expiry");
            format!(
                "{group}{}{}",
                format::expiry_suffix(expiry, now),
                contexts(item)
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Renders node rows as `key=value (expires in ...){contexts}`, truncated to [`NODE_PREVIEW`].
fn nodes(items: &[Value]) -> String {
    if items.is_empty() {
        return "(none)".to_owned();
    }
    let now = now_epoch_seconds();
    let mut rendered: Vec<String> = items
        .iter()
        .take(NODE_PREVIEW)
        .map(|item| {
            let expiry = number(item, "expiry");
            format!(
                "{}={}{}{}",
                text(item, "key"),
                flag(item, "value"),
                format::expiry_suffix(expiry, now),
                contexts(item)
            )
        })
        .collect();
    if items.len() > NODE_PREVIEW {
        rendered.push(format!("... +{} more", items.len() - NODE_PREVIEW));
    }
    rendered.join(", ")
}

/// Builds the `User: ...` listing for `/stonyperms user <target> info`.
pub(crate) fn user_lines(record: &Value) -> Vec<String> {
    let parents_items = array(record, "parents");
    let nodes_items = array(record, "nodes");
    let mut lines = vec![
        format!(
            "User: {} ({})",
            text(record, "username"),
            text(record, "uuid")
        ),
        format!("  primaryGroup: {}", text(record, "primaryGroup")),
        format!(
            "  parents ({}): {}",
            parents_items.len(),
            parents(parents_items)
        ),
        format!("  nodes ({}): {}", nodes_items.len(), nodes(nodes_items)),
    ];
    let meta = meta_text(inner(record, "meta"));
    if !meta.is_empty() {
        lines.push(format!("  meta: {meta}"));
    }
    let prefixes = array(record, "prefixes");
    if !prefixes.is_empty() {
        lines.push(format!("  prefixes: {}", affixes(prefixes)));
    }
    let suffixes = array(record, "suffixes");
    if !suffixes.is_empty() {
        lines.push(format!("  suffixes: {}", affixes(suffixes)));
    }
    lines
}

/// Builds the `Group: ...` listing for `/stonyperms group <name> info`.
pub(crate) fn group_lines(record: &Value) -> Vec<String> {
    let parents_items = array(record, "parents");
    let nodes_items = array(record, "nodes");
    let mut lines = vec![
        format!(
            "Group: {} (weight={}, display={})",
            text(record, "name"),
            number(record, "weight"),
            text(record, "displayName")
        ),
        format!(
            "  parents ({}): {}",
            parents_items.len(),
            parents(parents_items)
        ),
        format!("  nodes ({}): {}", nodes_items.len(), nodes(nodes_items)),
    ];
    let meta = meta_text(inner(record, "meta"));
    if !meta.is_empty() {
        lines.push(format!("  meta: {meta}"));
    }
    let prefixes = array(record, "prefixes");
    if !prefixes.is_empty() {
        lines.push(format!("  prefixes: {}", affixes(prefixes)));
    }
    let suffixes = array(record, "suffixes");
    if !suffixes.is_empty() {
        lines.push(format!("  suffixes: {}", affixes(suffixes)));
    }
    lines
}

/// Builds the paged `permissions (Page n/m - total)` listing for one entity.
pub(crate) fn permission_lines(
    subject: &str,
    items: &[Value],
    requested_page: usize,
) -> Vec<String> {
    let page = format::page(requested_page, items.len());
    let mut lines = vec![format!(
        "{subject} permissions (Page {}/{} - {} total):",
        page.number,
        page.total,
        items.len()
    )];
    if items.is_empty() {
        lines.push("  (none)".to_owned());
        return lines;
    }
    let now = now_epoch_seconds();
    for item in &items[page.start..page.end] {
        lines.push(format!(
            "  {} = {}{}{}",
            text(item, "key"),
            flag(item, "value"),
            format::expiry_suffix(number(item, "expiry"), now),
            contexts(item)
        ));
    }
    lines
}

/// Builds the parent listing for one entity.
pub(crate) fn parent_lines(subject: &str, items: &[Value]) -> Vec<String> {
    let mut lines = vec![format!("{subject} parents ({}):", items.len())];
    if items.is_empty() {
        lines.push("  (none)".to_owned());
        return lines;
    }
    let now = now_epoch_seconds();
    for item in items {
        let expiry = number(item, "expiry");
        let suffix = if expiry <= 0 {
            " (permanent)".to_owned()
        } else {
            format::expiry_suffix(expiry, now)
        };
        lines.push(format!(
            "  {}{suffix}{}",
            text(item, "group"),
            contexts(item)
        ));
    }
    lines
}

/// Returns the groups sorted by descending weight, the order [`group_list_lines`] prints.
pub(crate) fn sorted_by_weight(groups: &[Value]) -> Vec<&Value> {
    let mut sorted: Vec<&Value> = groups.iter().collect();
    sorted.sort_by_key(|group| std::cmp::Reverse(number(group, "weight")));
    sorted
}

/// Builds the `StonyPerms groups (n):` listing, sorted by descending weight.
pub(crate) fn group_list_lines(groups: &[Value]) -> Vec<String> {
    let sorted = sorted_by_weight(groups);
    let mut lines = vec![format!("StonyPerms groups ({}):", sorted.len())];
    for group in sorted {
        lines.push(format!(
            "  {} (weight={}, display={})",
            text(group, "name"),
            number(group, "weight"),
            text(group, "displayName")
        ));
    }
    lines
}

/// Reads the `groups` array of a track record.
pub(crate) fn track_groups(record: &Value) -> Vec<String> {
    record
        .get("groups")
        .and_then(Value::as_array)
        .map(|groups| {
            groups
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Builds the `StonyPerms tracks (n):` listing.
pub(crate) fn track_list_lines(tracks: &[Value]) -> Vec<String> {
    let mut lines = vec![format!("StonyPerms tracks ({}):", tracks.len())];
    for track in tracks {
        lines.push(format!(
            "  {}: {}",
            text(track, "name"),
            track_groups(track).join(" -> ")
        ));
    }
    lines
}

/// Builds the `Members of '<group>' (n):` listing.
pub(crate) fn member_lines(group: &str, members: &[Value]) -> Vec<String> {
    let now = now_epoch_seconds();
    let mut lines = vec![format!("Members of '{group}' ({}):", members.len())];
    for member in members {
        let uuid = text(member, "uuid");
        let username = text(member, "username");
        let name = if username.is_empty() { uuid } else { username };
        let expiry = number(member, "expiry");
        let duration = if flag(member, "permanent") || expiry <= 0 {
            "permanent".to_owned()
        } else {
            let remaining = expiry - now;
            if remaining > 0 {
                format!("expires in {}", format_duration(remaining))
            } else {
                "expired".to_owned()
            }
        };
        lines.push(format!("  {name} [{duration}]{}", contexts(member)));
    }
    lines
}

/// Builds the `StonyPerms audit logs (n):` listing, newest entries as Gate returned them.
pub(crate) fn log_lines(entries: &[Value]) -> Vec<String> {
    let mut lines = vec![format!("StonyPerms audit logs ({}):", entries.len())];
    for entry in entries {
        lines.push(format!(
            "  [{}] {} -> {}:{} | {}",
            timestamp(number(entry, "timestamp")),
            text(entry, "actor"),
            text(entry, "targetType"),
            text(entry, "target"),
            text(entry, "action")
        ));
    }
    lines
}

/// Formats a Unix timestamp as UTC `yyyy-MM-dd HH:mm:ss`, matching the bridge's `TS_FMT`.
fn timestamp(epoch: i64) -> String {
    let description =
        time::macros::format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    match time::OffsetDateTime::from_unix_timestamp(epoch) {
        Ok(value) => value
            .format(description)
            .unwrap_or_else(|_| epoch.to_string()),
        Err(_) => epoch.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_a_user_record_in_bridge_layout() {
        let record = serde_json::json!({
            "uuid": "550e8400-e29b-41d4-a716-446655440000",
            "username": "InterOper",
            "primaryGroup": "vip",
            "parents": [{"group": "vip"}],
            "nodes": [{"key": "essentials.fly", "value": false}],
            "prefixes": [{"priority": 50, "value": "&a[VIP] "}]
        });
        let lines = user_lines(&record);
        assert_eq!(
            lines[0],
            "User: InterOper (550e8400-e29b-41d4-a716-446655440000)"
        );
        assert_eq!(lines[1], "  primaryGroup: vip");
        assert_eq!(lines[2], "  parents (1): vip");
        assert_eq!(lines[3], "  nodes (1): essentials.fly=false");
        assert_eq!(lines[4], "  prefixes: [50]='&a[VIP] &7'");
    }

    #[test]
    fn missing_fields_render_as_empty_rather_than_failing() {
        let lines = user_lines(&Value::Null);
        assert_eq!(lines[0], "User:  ()");
        assert_eq!(lines[2], "  parents (0): (none)");
    }

    #[test]
    fn node_lists_truncate_with_a_remainder() {
        let items: Vec<Value> = (0..20)
            .map(|index| serde_json::json!({"key": format!("node.{index}"), "value": true}))
            .collect();
        let rendered = nodes(&items);
        assert!(rendered.ends_with("... +5 more"));
    }

    #[test]
    fn group_lists_sort_by_descending_weight() {
        let groups = vec![
            serde_json::json!({"name": "default", "weight": 0, "displayName": "D"}),
            serde_json::json!({"name": "admin", "weight": 100, "displayName": "A"}),
        ];
        let lines = group_list_lines(&groups);
        assert_eq!(lines[0], "StonyPerms groups (2):");
        assert!(lines[1].contains("admin"));
        assert!(lines[2].contains("default"));
    }

    #[test]
    fn timestamps_are_utc_and_stable() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(timestamp(1_700_000_000), "2023-11-14 22:13:20");
    }
}
