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

/// Builds the canonical framed `User Info` card for `/stonyperms user <target> info`.
pub(crate) fn user_lines(record: &Value) -> Vec<String> {
    let now = now_epoch_seconds();
    let parents_items = array(record, "parents");
    let nodes_items = array(record, "nodes");
    let mut lines = vec![
        format::header(&format!("User Info: {}", text(record, "username"))),
        format!("&bUUID:&r &7{}&r", text(record, "uuid")),
        format!("&bPrimary Group:&r &e{}&r", text(record, "primaryGroup")),
        format::SEPARATOR.to_owned(),
        format::sub_header(&format!("Parents ({})", parents_items.len())),
    ];
    if parents_items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for item in parents_items {
            let exp = format::expiry_suffix(number(item, "expiry"), now);
            let exp_fmt = if exp.is_empty() {
                String::new()
            } else {
                format!("&e{exp}&r")
            };
            let ctx = contexts(item);
            let ctx_fmt = if ctx.is_empty() {
                String::new()
            } else {
                format!("&8{ctx}&r")
            };
            lines.push(format!(
                "  &6• &e{}&r{exp_fmt}{ctx_fmt}",
                text(item, "group")
            ));
        }
    }
    lines.push(format::sub_header(&format!(
        "Direct Nodes ({})",
        nodes_items.len()
    )));
    if nodes_items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for item in nodes_items.iter().take(NODE_PREVIEW) {
            let sign = if flag(item, "value") { "&a+" } else { "&c-" };
            let exp = format::expiry_suffix(number(item, "expiry"), now);
            let exp_fmt = if exp.is_empty() {
                String::new()
            } else {
                format!("&e{exp}&r")
            };
            let ctx = contexts(item);
            let ctx_fmt = if ctx.is_empty() {
                String::new()
            } else {
                format!("&8{ctx}&r")
            };
            lines.push(format!(
                "  &6• {sign} &f{}&r{exp_fmt}{ctx_fmt}",
                text(item, "key")
            ));
        }
        if nodes_items.len() > NODE_PREVIEW {
            lines.push(format!(
                "  &7... +{} more&r",
                nodes_items.len() - NODE_PREVIEW
            ));
        }
    }
    let prefixes = array(record, "prefixes");
    if !prefixes.is_empty() {
        lines.push(format::sub_header(&format!(
            "Prefixes ({})",
            prefixes.len()
        )));
        for item in prefixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'",
                number(item, "priority"),
                text(item, "value")
            ));
        }
    }
    let suffixes = array(record, "suffixes");
    if !suffixes.is_empty() {
        lines.push(format::sub_header(&format!(
            "Suffixes ({})",
            suffixes.len()
        )));
        for item in suffixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'",
                number(item, "priority"),
                text(item, "value")
            ));
        }
    }
    if let Some(map) = inner(record, "meta").as_object()
        && !map.is_empty()
    {
        lines.push(format::sub_header(&format!("Meta ({})", map.len())));
        for (key, value) in map {
            lines.push(format!(
                "  &6• &b{key} &7= &f{}&r",
                value.as_str().unwrap_or_default()
            ));
        }
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Builds the canonical framed `Group Info` card for `/stonyperms group <name> info`.
pub(crate) fn group_lines(record: &Value) -> Vec<String> {
    let now = now_epoch_seconds();
    let parents_items = array(record, "parents");
    let nodes_items = array(record, "nodes");
    let name = text(record, "name");
    let display = text(record, "displayName");
    let effective_display = if display.is_empty() { &name } else { &display };
    let mut lines = vec![
        format::header(&format!("Group Info: {name}")),
        format!("&bDisplay Name:&r &f{effective_display}&r"),
        format!("&bWeight:&r &e{}&r", number(record, "weight")),
        format::SEPARATOR.to_owned(),
        format::sub_header(&format!("Parents ({})", parents_items.len())),
    ];
    if parents_items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for item in parents_items {
            let exp = format::expiry_suffix(number(item, "expiry"), now);
            let exp_fmt = if exp.is_empty() {
                String::new()
            } else {
                format!("&e{exp}&r")
            };
            let ctx = contexts(item);
            let ctx_fmt = if ctx.is_empty() {
                String::new()
            } else {
                format!("&8{ctx}&r")
            };
            lines.push(format!(
                "  &6• &e{}&r{exp_fmt}{ctx_fmt}",
                text(item, "group")
            ));
        }
    }
    lines.push(format::sub_header(&format!(
        "Direct Nodes ({})",
        nodes_items.len()
    )));
    if nodes_items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for item in nodes_items.iter().take(NODE_PREVIEW) {
            let sign = if flag(item, "value") { "&a+" } else { "&c-" };
            let exp = format::expiry_suffix(number(item, "expiry"), now);
            let exp_fmt = if exp.is_empty() {
                String::new()
            } else {
                format!("&e{exp}&r")
            };
            let ctx = contexts(item);
            let ctx_fmt = if ctx.is_empty() {
                String::new()
            } else {
                format!("&8{ctx}&r")
            };
            lines.push(format!(
                "  &6• {sign} &f{}&r{exp_fmt}{ctx_fmt}",
                text(item, "key")
            ));
        }
        if nodes_items.len() > NODE_PREVIEW {
            lines.push(format!(
                "  &7... +{} more&r",
                nodes_items.len() - NODE_PREVIEW
            ));
        }
    }
    let prefixes = array(record, "prefixes");
    if !prefixes.is_empty() {
        lines.push(format::sub_header(&format!(
            "Prefixes ({})",
            prefixes.len()
        )));
        for item in prefixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'",
                number(item, "priority"),
                text(item, "value")
            ));
        }
    }
    let suffixes = array(record, "suffixes");
    if !suffixes.is_empty() {
        lines.push(format::sub_header(&format!(
            "Suffixes ({})",
            suffixes.len()
        )));
        for item in suffixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'",
                number(item, "priority"),
                text(item, "value")
            ));
        }
    }
    if let Some(map) = inner(record, "meta").as_object()
        && !map.is_empty()
    {
        lines.push(format::sub_header(&format!("Meta ({})", map.len())));
        for (key, value) in map {
            lines.push(format!(
                "  &6• &b{key} &7= &f{}&r",
                value.as_str().unwrap_or_default()
            ));
        }
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Builds the paged `Permissions (Page n/m - total)` card for one entity.
pub(crate) fn permission_lines(
    subject: &str,
    items: &[Value],
    requested_page: usize,
) -> Vec<String> {
    let page = format::page(requested_page, items.len());
    let mut lines = vec![format::header(&format!(
        "{subject} Permissions (Page {}/{} - {} total)",
        page.number,
        page.total,
        items.len()
    ))];
    if items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
        lines.push(format::SEPARATOR.to_owned());
        return lines;
    }
    let now = now_epoch_seconds();
    for item in &items[page.start..page.end] {
        let val = flag(item, "value");
        let sign = if val { "&a+" } else { "&c-" };
        let exp = format::expiry_suffix(number(item, "expiry"), now);
        let exp_fmt = if exp.is_empty() {
            String::new()
        } else {
            format!("&e{exp}&r")
        };
        let ctx = contexts(item);
        let ctx_fmt = if ctx.is_empty() {
            String::new()
        } else {
            format!("&8{ctx}&r")
        };
        lines.push(format!(
            "  &6• {sign} &f{}&r &7= {}{exp_fmt}{ctx_fmt}",
            text(item, "key"),
            format::format_bool(val)
        ));
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Builds the parent listing card for one entity.
pub(crate) fn parent_lines(subject: &str, items: &[Value]) -> Vec<String> {
    let mut lines = vec![format::header(&format!(
        "{subject} Parents ({})",
        items.len()
    ))];
    if items.is_empty() {
        lines.push("  &7(none)&r".to_owned());
        lines.push(format::SEPARATOR.to_owned());
        return lines;
    }
    let now = now_epoch_seconds();
    for item in items {
        let expiry = number(item, "expiry");
        let suffix = if expiry <= 0 {
            " &7(permanent)&r".to_owned()
        } else {
            format!("&e{}&r", format::expiry_suffix(expiry, now))
        };
        let ctx = contexts(item);
        let ctx_fmt = if ctx.is_empty() {
            String::new()
        } else {
            format!("&8{ctx}&r")
        };
        lines.push(format!(
            "  &6• &e{}&r{suffix}{ctx_fmt}",
            text(item, "group")
        ));
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Returns the groups sorted by descending weight, the order [`group_list_lines`] prints.
pub(crate) fn sorted_by_weight(groups: &[Value]) -> Vec<&Value> {
    let mut sorted: Vec<&Value> = groups.iter().collect();
    sorted.sort_by_key(|group| std::cmp::Reverse(number(group, "weight")));
    sorted
}

/// Builds the `Groups (n)` listing, sorted by descending weight, for console senders.
pub(crate) fn group_list_lines(groups: &[Value]) -> Vec<String> {
    let sorted = sorted_by_weight(groups);
    let mut lines = vec![format::header(&format!("Groups ({})", sorted.len()))];
    if sorted.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    }
    for group in sorted {
        let name = text(group, "name");
        let display = text(group, "displayName");
        let effective_display = if display.is_empty() { &name } else { &display };
        lines.push(format!(
            "  {name} (weight={}, display={})",
            number(group, "weight"),
            format::strip_legacy_codes(effective_display)
        ));
    }
    lines.push(format::SEPARATOR.to_owned());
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

/// Builds the `Tracks (n)` listing.
pub(crate) fn track_list_lines(tracks: &[Value]) -> Vec<String> {
    let mut lines = vec![format::header(&format!("Tracks ({})", tracks.len()))];
    if tracks.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    }
    for track in tracks {
        let groups = track_groups(track);
        let chain = if groups.is_empty() {
            "(empty)".to_owned()
        } else {
            groups.join(" -> ")
        };
        lines.push(format!("  {} - {chain}", text(track, "name")));
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Builds the `Members of '<group>' (n)` card.
pub(crate) fn member_lines(group: &str, members: &[Value]) -> Vec<String> {
    let now = now_epoch_seconds();
    let mut lines = vec![format::header(&format!(
        "Members of '{group}' ({})",
        members.len()
    ))];
    if members.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    }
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
        let ctx = contexts(member);
        let ctx_fmt = if ctx.is_empty() {
            String::new()
        } else {
            format!("&8{ctx}&r")
        };
        lines.push(format!("  &6• &e{name} &7[{duration}]&r{ctx_fmt}"));
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// Builds the `Audit Logs (n)` card, newest entries as Gate returned them.
pub(crate) fn log_lines(entries: &[Value]) -> Vec<String> {
    let mut lines = vec![format::header(&format!("Audit Logs ({})", entries.len()))];
    if entries.is_empty() {
        lines.push("  &7(no matching log entries)&r".to_owned());
    }
    for entry in entries {
        lines.push(format!(
            "  &6• &8[{}] &e{} &7-> &b{}:{} &8| &f{}&r",
            timestamp(number(entry, "timestamp")),
            text(entry, "actor"),
            text(entry, "targetType"),
            text(entry, "target"),
            text(entry, "action")
        ));
    }
    lines.push(format::SEPARATOR.to_owned());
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
    fn renders_a_user_record_in_canonical_house_style() {
        let record = serde_json::json!({
            "uuid": "550e8400-e29b-41d4-a716-446655440000",
            "username": "InterOper",
            "primaryGroup": "vip",
            "parents": [{"group": "vip"}],
            "nodes": [{"key": "essentials.fly", "value": false}],
            "prefixes": [{"priority": 50, "value": "&a[VIP] "}]
        });
        let lines = user_lines(&record);
        assert!(format::strip_legacy_codes(&lines[0]).contains("User Info: InterOper"));
        assert!(
            format::strip_legacy_codes(&lines[1]).contains("550e8400-e29b-41d4-a716-446655440000")
        );
        assert!(format::strip_legacy_codes(&lines[2]).contains("Primary Group: vip"));
        assert!(lines.iter().any(|l| l.contains("&6• &evip&r")));
        assert!(
            lines
                .iter()
                .any(|l| l.contains("&6• &c- &fessentials.fly&r"))
        );
        assert!(lines.iter().any(|l| l.contains("'&f&a[VIP] &r'")));
    }

    #[test]
    fn missing_fields_render_as_empty_rather_than_failing() {
        let lines = user_lines(&Value::Null);
        assert!(format::strip_legacy_codes(&lines[0]).contains("User Info:"));
        assert!(lines.iter().any(|l| l.contains("(none)")));
    }

    #[test]
    fn node_lists_truncate_with_a_remainder() {
        let items: Vec<Value> = (0..20)
            .map(|index| serde_json::json!({"key": format!("node.{index}"), "value": true}))
            .collect();
        let record = serde_json::json!({"name": "vip", "nodes": items});
        let lines = group_lines(&record);
        assert!(lines.iter().any(|l| l.contains("... +5 more")));
    }

    #[test]
    fn group_lists_sort_by_descending_weight() {
        let groups = vec![
            serde_json::json!({"name": "default", "weight": 0, "displayName": "D"}),
            serde_json::json!({"name": "admin", "weight": 100, "displayName": "A"}),
        ];
        let lines = group_list_lines(&groups);
        assert!(format::strip_legacy_codes(&lines[0]).contains("Groups (2)"));
        assert!(lines[1].contains("admin"));
        assert!(lines[2].contains("default"));
    }

    #[test]
    fn timestamps_are_utc_and_stable() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(timestamp(1_700_000_000), "2023-11-14 22:13:20");
    }
}
