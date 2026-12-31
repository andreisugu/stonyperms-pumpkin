//! `/stonyperms group ...` routing.

use std::collections::{BTreeMap, BTreeSet};

use pumpkin_plugin_api::command::ConsumedArgs;
use serde_json::Value;
use stonyperms_core::api::ParentMode;
use stonyperms_core::model::MutationResponse;

use super::admin;
use super::args;
use super::entities;
use super::format;
use super::{Ctx, records};

/// Usage line shown by `/stonyperms group` and by a name without an action.
const USAGE: &str = "&6[SP]&r &cUsage: /stonyperms group <list|<name> <info|listmembers|showtracks|create|delete|rename|clone|clear|setweight|setdisplayname|permission|parent|meta|prefix|suffix|editor>>&r";

pub(crate) async fn route(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    match path {
        [] => context.send(USAGE),
        ["list"] => list(context).await,
        ["name", rest @ ..] => entity(context, rest, args).await,
        _ => context.send(USAGE),
    }
}

async fn entity(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    let name = args::word(args, "name");
    match path {
        ["info"] => info(context, &name).await,
        ["members"] | ["listmembers"] => members(context, &name).await,
        ["showtracks"] => show_tracks(context, &name).await,
        ["create"] => create(context, &name, "", "").await,
        ["create", "weight"] => create(context, &name, &args::word(args, "weight"), "").await,
        ["create", "weight", "rest"] => {
            let weight = args::word(args, "weight");
            let rest = args::greedy(args, "rest");
            create(context, &name, &weight, &rest).await;
        }
        ["delete"] => delete(context, &name).await,
        ["rename", "new_name"] => rename(context, &name, &args::word(args, "new_name")).await,
        ["clone", "new_name"] => clone_group(context, &name, &args::word(args, "new_name")).await,
        ["clear"] => clear(context, &name, "all").await,
        ["clear", "scope"] => clear(context, &name, &args::word(args, "scope")).await,
        ["setweight", "weight"] | ["weight", "weight"] => {
            set_weight(context, &name, &args::word(args, "weight")).await;
        }
        ["displayname", "value"] | ["setdisplayname", "value"] => {
            set_display_name(context, &name, &args::greedy(args, "value")).await;
        }
        ["editor"] | ["ed"] => admin::editor_scoped(context, "group", &name).await,
        // The verb groups shared with `/stonyperms user` come last so the group-specific arms
        // win.
        [verb, ..] if is_shared(verb) => {
            if !entities::route(context, false, &name, path, args).await {
                context.send(USAGE);
            }
        }
        _ => context.send(USAGE),
    }
}

/// True when `verb` is one of the groups shared with `/stonyperms user`.
fn is_shared(verb: &str) -> bool {
    matches!(
        verb,
        "permission"
            | "perm"
            | "permissions"
            | "perms"
            | "p"
            | "parent"
            | "parents"
            | "meta"
            | "m"
            | "prefix"
            | "suffix"
    )
}

pub(crate) async fn list(context: &Ctx<'_>) {
    if !context.allow_nodes(&[
        "stonyperms.listgroups",
        "stonyperms.group",
        "stonyperms.write",
    ]) {
        return;
    }
    match context.runtime.groups().await {
        Ok(response) => {
            let groups = records::array(&response, "groups");
            if context.sender.is_player() {
                group_list_interactive(context, groups);
            } else {
                context.send_record(&records::group_list_lines(groups));
            }
        }
        Err(error) => context.send_err("Failed to list groups", &error),
    }
}

/// Sends the group listing with clickable `[Info]` / `[Members]` chips for in-game players.
fn group_list_interactive(context: &Ctx<'_>, groups: &[Value]) {
    let sorted = records::sorted_by_weight(groups);
    context.send(format::header(&format!("Groups ({})", sorted.len())));
    if sorted.is_empty() {
        context.send("  &7(none)&r");
    }
    for group in sorted {
        let name = records::text(group, "name");
        let node_count = records::array(group, "nodes").len();
        let line = format!(
            "  &6• &e{name} &7(weight: &b{}&7, nodes: &a{node_count}&7)&r",
            records::number(group, "weight"),
        );
        context.send_button_row(&format::ButtonRowPlan::Interactive {
            prefix: line,
            buttons: vec![
                format::ChatButton::run(
                    "[Info]",
                    &format!("/stonyperms group {name} info"),
                    &format!("Show details for '{name}'"),
                ),
                format::ChatButton::run(
                    "[Members]",
                    &format!("/stonyperms group {name} listmembers"),
                    &format!("List members of '{name}'"),
                ),
            ],
        });
    }
    context.send(format::SEPARATOR);
}

async fn info(context: &Ctx<'_>, name: &str) {
    if !context.allow_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    match context.runtime.group(name).await {
        Ok(response) => context.send_record(&records::group_lines(&response.group)),
        Err(error) => context.send_err("Group lookup failed", &error),
    }
}

async fn members(context: &Ctx<'_>, name: &str) {
    if !context.allow_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    match context.runtime.group_members(name).await {
        Ok(response) => context.send_record(&records::member_lines(
            name,
            records::array(&response, "members"),
        )),
        Err(error) => context.send_err("Group members lookup failed", &error),
    }
}

pub(crate) async fn create(context: &Ctx<'_>, name: &str, weight: &str, display_name: &str) {
    if !context.allow_write_nodes(&[
        "stonyperms.creategroup",
        "stonyperms.group",
        "stonyperms.write",
    ]) {
        return;
    }
    let weight = if weight.trim().is_empty() {
        0
    } else {
        match args::parse_i32(weight) {
            Ok(parsed) => parsed,
            Err(message) => {
                context.send(format_args!("{}{message}", format::ERROR));
                return;
            }
        }
    };
    let actor = context.actor();
    let result = context
        .runtime
        .create_group(name, weight, display_name.trim(), Some(&actor))
        .await;
    let summary = format!("Created group '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

pub(crate) async fn delete(context: &Ctx<'_>, name: &str) {
    if !context.allow_write_nodes(&[
        "stonyperms.deletegroup",
        "stonyperms.group",
        "stonyperms.write",
    ]) {
        return;
    }
    let actor = context.actor();
    let result = context.runtime.delete_group(name, Some(&actor)).await;
    let summary = format!("Deleted group '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set_weight(context: &Ctx<'_>, name: &str, weight: &str) {
    if !context.allow_write_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    let Ok(weight) = args::parse_i32(weight) else {
        context.send(format_args!(
            "{}Expected an integer argument",
            format::ERROR
        ));
        return;
    };
    let actor = context.actor();
    let result = context
        .runtime
        .patch_group(name, Some(weight), None, Some(&actor))
        .await;
    let summary = format!("Updated weight for '{name}' to {weight}");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set_display_name(context: &Ctx<'_>, name: &str, display_name: &str) {
    if !context.allow_write_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    if display_name.trim().is_empty() {
        context.send(format_args!("{}A display name is required", format::ERROR));
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .patch_group(name, None, Some(display_name), Some(&actor))
        .await;
    let summary = format!("Updated displayName for '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn show_tracks(context: &Ctx<'_>, name: &str) {
    if !context.allow_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    let lower = name.to_ascii_lowercase();
    match context.runtime.tracks().await {
        Ok(response) => {
            let mut lines = Vec::new();
            for track in records::array(&response, "tracks") {
                let groups = records::track_groups(track);
                if groups.iter().any(|g| g.eq_ignore_ascii_case(&lower)) {
                    let chain = groups
                        .iter()
                        .map(|g| {
                            if g.eq_ignore_ascii_case(&lower) {
                                format!("&a[{g}]&f")
                            } else {
                                g.clone()
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" &8-> ");
                    lines.push(format!(
                        "  &6• &b{}&7: {chain}",
                        records::text(track, "name")
                    ));
                }
            }
            if lines.is_empty() {
                context.send(format_args!(
                    "{}Group '{name}' is not on any tracks.&r",
                    format::WARNING
                ));
                return;
            }
            lines.insert(
                0,
                format::header(&format!("Tracks for group '{name}' ({})", lines.len())),
            );
            lines.push(format::SEPARATOR.to_owned());
            context.send_record(&lines);
        }
        Err(error) => context.send_err("Showtracks failed", &error),
    }
}

pub(crate) fn json_contexts(record: &Value) -> BTreeMap<String, String> {
    record
        .get("contexts")
        .and_then(Value::as_object)
        .map(|obj| {
            obj.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

async fn copy_group_into(
    context: &Ctx<'_>,
    src: &Value,
    dest: &str,
    actor: &str,
) -> stonyperms_core::Result<MutationResponse> {
    let weight = i32::try_from(records::number(src, "weight")).unwrap_or(0);
    let display = records::text(src, "displayName");
    let mut last = context
        .runtime
        .create_group(dest, weight, &display, Some(actor))
        .await?;
    for parent in records::array(src, "parents") {
        let p_group = records::text(parent, "group");
        let Some(duration) = entities::remaining_duration(parent) else {
            continue;
        };
        if !p_group.is_empty() {
            last = context
                .runtime
                .group_add_parent_with_mode(
                    dest,
                    &p_group,
                    ParentMode::Add,
                    duration,
                    &json_contexts(parent),
                    Some(actor),
                )
                .await?;
        }
    }
    for node in records::array(src, "nodes") {
        let key = records::text(node, "key");
        let Some(duration) = entities::remaining_duration(node) else {
            continue;
        };
        if !key.is_empty() {
            last = context
                .runtime
                .group_set_permission(
                    dest,
                    &key,
                    records::flag(node, "value"),
                    duration,
                    &json_contexts(node),
                    Some(actor),
                )
                .await?;
        }
    }
    let mut cloned_global_meta_keys = BTreeSet::new();
    for entry in records::array(src, "metaEntries") {
        let key = records::text(entry, "key");
        if key.is_empty() {
            continue;
        }
        let Some(duration) = entities::remaining_duration(entry) else {
            continue;
        };
        let value = records::text(entry, "value");
        let raw_priority = i32::try_from(records::number(entry, "priority")).unwrap_or(0);
        let priority = (raw_priority != 0).then_some(raw_priority);
        let contexts = json_contexts(entry);
        if contexts.is_empty() && duration == 0 {
            cloned_global_meta_keys.insert(key.to_ascii_lowercase());
        }
        last = context
            .runtime
            .group_set_meta(
                dest,
                &key,
                &value,
                priority,
                duration,
                &contexts,
                Some(actor),
            )
            .await?;
    }
    if let Some(meta_obj) = src.get("meta").and_then(Value::as_object) {
        for (k, v) in meta_obj {
            if cloned_global_meta_keys.contains(&k.to_ascii_lowercase()) {
                continue;
            }
            if let Some(val) = v.as_str() {
                last = context
                    .runtime
                    .group_set_meta(dest, k, val, None, 0, &BTreeMap::new(), Some(actor))
                    .await?;
            }
        }
    }
    for prefix in records::array(src, "prefixes") {
        let Some(duration) = entities::remaining_duration(prefix) else {
            continue;
        };
        let priority = i32::try_from(records::number(prefix, "priority")).unwrap_or(0);
        let value = records::text(prefix, "value");
        last = context
            .runtime
            .group_add_prefix(
                dest,
                &value,
                priority,
                duration,
                &json_contexts(prefix),
                Some(actor),
            )
            .await?;
    }
    for suffix in records::array(src, "suffixes") {
        let Some(duration) = entities::remaining_duration(suffix) else {
            continue;
        };
        let priority = i32::try_from(records::number(suffix, "priority")).unwrap_or(0);
        let value = records::text(suffix, "value");
        last = context
            .runtime
            .group_add_suffix(
                dest,
                &value,
                priority,
                duration,
                &json_contexts(suffix),
                Some(actor),
            )
            .await?;
    }
    Ok(last)
}

/// Validates source and destination names for `group clone` before mutating storage.
fn validate_group_clone_names(source: &str, dest: &str) -> Result<String, String> {
    let src = source.trim().to_ascii_lowercase();
    let dst = dest.trim().to_ascii_lowercase();
    if dst.is_empty()
        || dst.len() > 64
        || !dst.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'+' | b'-')
        })
    {
        return Err("Group name must be 1-64 characters matching [a-z0-9_+-].".to_owned());
    }
    if src == dst {
        return Err("Cannot clone a group onto itself.".to_owned());
    }
    Ok(dst)
}

async fn clone_group(context: &Ctx<'_>, name: &str, new_name: &str) {
    if !context.allow_write_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    let dest = match validate_group_clone_names(name, new_name) {
        Ok(dest) => dest,
        Err(reason) => {
            context.send(format_args!("{}{reason}", format::ERROR));
            return;
        }
    };
    let actor = context.actor();
    let src = match context.runtime.group(name).await {
        Ok(resp) => resp.group,
        Err(error) => {
            context.send_err("Group lookup failed", &error);
            return;
        }
    };
    if context.runtime.group(&dest).await.is_ok() {
        context.send(format_args!(
            "{}Group '{dest}' already exists.",
            format::ERROR
        ));
        return;
    }
    let result = copy_group_into(context, &src, &dest, &actor).await;
    let summary = format!("Cloned group '{name}' to '{dest}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn rename(context: &Ctx<'_>, name: &str, new_name: &str) {
    if !context.allow_write_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    let dest = new_name.to_ascii_lowercase();
    let actor = context.actor();
    let result = context
        .runtime
        .rename_group(name, &dest, Some(&actor))
        .await;
    let summary = format!("Renamed group '{name}' to '{dest}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

pub(crate) async fn clear(context: &Ctx<'_>, name: &str, scope: &str) {
    if !context.allow_write_nodes(&["stonyperms.group", "stonyperms.write"]) {
        return;
    }
    let scope_norm = if scope.trim().is_empty() {
        "all".to_owned()
    } else {
        scope.to_ascii_lowercase()
    };
    let all = scope_norm == "all";
    let clear_perms = all || scope_norm == "permissions" || scope_norm == "perms";
    let clear_parents = all || scope_norm == "parents";
    let clear_meta = all || scope_norm == "meta";
    let clear_prefixes = all || clear_meta || scope_norm == "prefixes" || scope_norm == "prefix";
    let clear_suffixes = all || clear_meta || scope_norm == "suffixes" || scope_norm == "suffix";
    let actor = context.actor();
    let src = match context.runtime.group(name).await {
        Ok(resp) => resp.group,
        Err(error) => {
            context.send_err("Group lookup failed", &error);
            return;
        }
    };
    let mut last: Option<MutationResponse> = None;
    if clear_perms {
        for node in records::array(&src, "nodes") {
            let key = records::text(node, "key");
            if !key.is_empty() {
                match context
                    .runtime
                    .group_unset_permission(name, &key, false, &json_contexts(node), Some(&actor))
                    .await
                {
                    Ok(resp) => last = Some(resp),
                    Err(error) => {
                        context.send_err("Clear failed", &error);
                        return;
                    }
                }
            }
        }
    }
    if clear_parents {
        for parent in records::array(&src, "parents") {
            let p_group = records::text(parent, "group");
            if !p_group.is_empty() {
                match context
                    .runtime
                    .group_remove_parent(name, &p_group, &json_contexts(parent), Some(&actor))
                    .await
                {
                    Ok(resp) => last = Some(resp),
                    Err(error) => {
                        context.send_err("Clear failed", &error);
                        return;
                    }
                }
            }
        }
    }
    if clear_meta {
        let mut cleared_keys = BTreeSet::new();
        if let Some(meta_obj) = src.get("meta").and_then(Value::as_object) {
            for key in meta_obj.keys() {
                if !cleared_keys.insert(key.to_ascii_lowercase()) {
                    continue;
                }
                match context
                    .runtime
                    .group_unset_meta(name, key, false, &BTreeMap::new(), Some(&actor))
                    .await
                {
                    Ok(resp) => last = Some(resp),
                    Err(error) => {
                        context.send_err("Clear failed", &error);
                        return;
                    }
                }
            }
        }
        for entry in records::array(&src, "metaEntries") {
            let key = records::text(entry, "key");
            if key.is_empty() || !cleared_keys.insert(key.to_ascii_lowercase()) {
                continue;
            }
            match context
                .runtime
                .group_unset_meta(name, &key, false, &BTreeMap::new(), Some(&actor))
                .await
            {
                Ok(resp) => last = Some(resp),
                Err(error) => {
                    context.send_err("Clear failed", &error);
                    return;
                }
            }
        }
    }
    if clear_prefixes {
        let mut seen = BTreeSet::new();
        for prefix in records::array(&src, "prefixes") {
            let priority = i32::try_from(records::number(prefix, "priority")).unwrap_or(0);
            if !seen.insert(priority) {
                continue;
            }
            match context
                .runtime
                .group_remove_prefix(name, priority, Some(&actor))
                .await
            {
                Ok(resp) => last = Some(resp),
                Err(error) => {
                    context.send_err("Clear failed", &error);
                    return;
                }
            }
        }
    }
    if clear_suffixes {
        let mut seen = BTreeSet::new();
        for suffix in records::array(&src, "suffixes") {
            let priority = i32::try_from(records::number(suffix, "priority")).unwrap_or(0);
            if !seen.insert(priority) {
                continue;
            }
            match context
                .runtime
                .group_remove_suffix(name, priority, Some(&actor))
                .await
            {
                Ok(resp) => last = Some(resp),
                Err(error) => {
                    context.send_err("Clear failed", &error);
                    return;
                }
            }
        }
    }
    let rev = last.map_or(0, |r| r.revision);
    context.send(format_args!(
        "{}Cleared group '{name}' ({scope_norm}) (rev {rev})",
        format::OK
    ));
    entities::after_global_write(context).await;
}

fn report(
    context: &Ctx<'_>,
    summary: &str,
    result: stonyperms_core::Result<MutationResponse>,
) -> bool {
    match result {
        Ok(response) => {
            context.send(format_args!(
                "{}{summary} (rev {})",
                format::OK,
                response.revision
            ));
            true
        }
        Err(error) => {
            context.send_err("Operation failed", &error);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_clone_validation_rejects_self_and_invalid_names() {
        assert!(validate_group_clone_names("vip", "vip").is_err());
        assert!(validate_group_clone_names("VIP", "vip").is_err());
        assert!(validate_group_clone_names("vip", "").is_err());
        assert!(validate_group_clone_names("vip", "bad name!").is_err());
        assert!(validate_group_clone_names("vip", &"a".repeat(65)).is_err());
        assert_eq!(
            validate_group_clone_names("vip", "VIP_Plus+1"),
            Ok("vip_plus+1".to_owned())
        );
    }
}
