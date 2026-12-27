//! `/stonyperms user <target> ...` routing.

use std::collections::{BTreeMap, BTreeSet};

use pumpkin_plugin_api::command::ConsumedArgs;
use serde_json::Value;
use stonyperms_core::api::ParentMode;

use super::admin;
use super::args;
use super::entities;
use super::format;
use super::group;
use super::{Ctx, records};

/// Usage line shown by `/stonyperms user` and `/stonyperms user <target>` without an action.
const USAGE: &str = "&6Usage: &f/stonyperms user <player> <info|permission|parent|meta|promote|demote|showtracks|editor|clear|clone|primarygroup>";

pub(crate) async fn route(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    let target = args::word(args, "target");
    // Every entity route starts with the `target` argument node.
    let Some((_, rest)) = path.split_first() else {
        context.send(USAGE);
        return;
    };
    if is_record_route(rest) {
        // A bare `/stonyperms user <player>` shows the user record, matching Gate and Java.
        info(context, &target).await;
        return;
    }
    match rest {
        ["groups"] | ["parents"] => entities::parent_info(context, true, &target).await,
        ["perms"] => entities::permission_info(context, true, &target, "").await,
        ["add", "group"] => {
            entities::user_parent_add(context, &target, "add", &args::word(args, "group"), "")
                .await;
        }
        ["add", "group", "rest"] => {
            let tail = args::greedy(args, "rest");
            entities::user_parent_add(context, &target, "add", &args::word(args, "group"), &tail)
                .await;
        }
        ["remove", "group"] => {
            entities::user_parent_remove(context, &target, &args::word(args, "group"), "", false)
                .await;
        }
        ["remove", "group", "rest"] => {
            let tail = args::greedy(args, "rest");
            entities::user_parent_remove(
                context,
                &target,
                &args::word(args, "group"),
                &tail,
                false,
            )
            .await;
        }
        ["setprimary", "group"] | ["primarygroup", "group"] => {
            entities::user_set_primary(context, &target, &args::word(args, "group")).await;
        }
        ["promote", "track"] => track_move(context, &target, "promote", args).await,
        ["demote", "track"] => track_move(context, &target, "demote", args).await,
        ["showtracks"] => show_tracks(context, &target).await,
        ["editor"] | ["ed"] => admin::editor_scoped(context, "user", &target).await,
        ["clone", "dest"] => clone_user(context, &target, &args::word(args, "dest")).await,
        ["clear"] => clear(context, &target, "").await,
        ["clear", "scope"] => clear(context, &target, &args::word(args, "scope")).await,
        // The verb groups shared with `/stonyperms group` come last so the entity-specific arms
        // win.
        [verb, ..] if is_shared(verb) => {
            if !entities::route(context, true, &target, rest, args).await {
                context.send(USAGE);
            }
        }
        _ => context.send(USAGE),
    }
}

/// True when `rest` — the consumed path after the `target` argument node — selects the
/// user record: a bare `/stonyperms user <player>` (empty `rest`) or an explicit `info`.
fn is_record_route(rest: &[&'static str]) -> bool {
    matches!(rest, [] | ["info"])
}

/// True when `verb` is one of the groups shared with `/stonyperms group`.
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

async fn info(context: &Ctx<'_>, target: &str) {
    if !context.allow_read() {
        return;
    }
    match context.runtime.user(target).await {
        Ok(response) => context.send_record(&records::user_lines(&response.user)),
        Err(error) => context.send(format_args!("{}User lookup failed: {error}", format::ERROR)),
    }
}

async fn track_move(context: &Ctx<'_>, target: &str, direction: &str, args: &ConsumedArgs) {
    if !context.allow_write() {
        return;
    }
    let track = args::word(args, "track");
    let actor = context.actor();
    let id = entities::resolve_user_id(context, target).await;
    let runtime = context.runtime;
    let result = if direction == "promote" {
        runtime.promote(&id, &track, Some(&actor)).await
    } else {
        runtime.demote(&id, &track, Some(&actor)).await
    };
    match result {
        Ok(response) => {
            let verb = if direction == "promote" {
                "Promoted"
            } else {
                "Demoted"
            };
            context.send(format_args!(
                "{}{verb} {target} on track '{track}' (rev {})",
                format::OK,
                response.revision
            ));
            entities::after_user_write(context, target).await;
        }
        Err(error) => context.send(format_args!(
            "{}Operation failed for {target}: {error}",
            format::ERROR
        )),
    }
}

pub(crate) async fn clear(context: &Ctx<'_>, target: &str, scope: &str) {
    if !context.allow_write() {
        return;
    }
    let scope = if scope.trim().is_empty() {
        "all"
    } else {
        scope
    };
    let actor = context.actor();
    let id = entities::resolve_user_id(context, target).await;
    match context.runtime.clear_user(&id, scope, Some(&actor)).await {
        Ok(response) => {
            context.send(format_args!(
                "{}Cleared user ({scope}) for {target} (rev {})",
                format::OK,
                response.revision
            ));
            entities::after_user_write(context, target).await;
        }
        Err(error) => context.send(format_args!(
            "{}Operation failed for {target}: {error}",
            format::ERROR
        )),
    }
}

async fn show_tracks(context: &Ctx<'_>, target: &str) {
    if !context.allow_read() {
        return;
    }
    let user = match context.runtime.user(target).await {
        Ok(resp) => resp.user,
        Err(error) => {
            context.send(format_args!("{}User lookup failed: {error}", format::ERROR));
            return;
        }
    };
    let tracks_resp = match context.runtime.tracks().await {
        Ok(resp) => resp,
        Err(error) => {
            context.send(format_args!("{}Showtracks failed: {error}", format::ERROR));
            return;
        }
    };
    let mut member_groups = BTreeSet::new();
    let primary = records::text(&user, "primaryGroup");
    if !primary.is_empty() {
        member_groups.insert(primary.to_ascii_lowercase());
    }
    for parent in records::array(&user, "parents") {
        let g = records::text(parent, "group");
        if !g.is_empty() {
            member_groups.insert(g.to_ascii_lowercase());
        }
    }
    let mut lines = Vec::new();
    for track in records::array(&tracks_resp, "tracks") {
        let groups = records::track_groups(track);
        if groups
            .iter()
            .any(|g| member_groups.contains(&g.to_ascii_lowercase()))
        {
            let chain = groups
                .iter()
                .map(|g| {
                    if member_groups.contains(&g.to_ascii_lowercase()) {
                        format!("&a[{g}]&f")
                    } else {
                        g.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" -> ");
            lines.push(format!("  &7{}&8: &f{chain}", records::text(track, "name")));
        }
    }
    let username = records::text(&user, "username");
    if lines.is_empty() {
        context.send(format_args!("&7User '{username}' is not on any tracks."));
        return;
    }
    lines.insert(
        0,
        format!("&6Tracks for user '{username}' ({}):", lines.len()),
    );
    context.send_record(&lines);
}

/// Validates a `user clone` target before clearing destination data.
fn validate_user_clone_target(
    src: &Value,
    source: &str,
    dest: &str,
    dest_id: Option<&str>,
) -> Result<(), String> {
    let dest_trimmed = dest.trim();
    if dest_trimmed.is_empty() {
        return Err("Clone destination user must not be empty.".to_owned());
    }
    let src_uuid = records::text(src, "uuid");
    let src_username = records::text(src, "username");
    if dest_trimmed.eq_ignore_ascii_case(source.trim())
        || (!src_username.is_empty() && dest_trimmed.eq_ignore_ascii_case(&src_username))
        || (!src_uuid.is_empty() && dest_trimmed.eq_ignore_ascii_case(&src_uuid))
    {
        return Err("Cannot clone a user onto itself.".to_owned());
    }
    if let Ok(parsed) = uuid::Uuid::parse_str(dest_trimmed)
        && parsed.is_nil()
    {
        return Err("Clone destination UUID must not be nil.".to_owned());
    }
    if let Some(resolved) = dest_id {
        let resolved_trimmed = resolved.trim();
        if resolved_trimmed.is_empty() {
            return Err("Clone destination user could not be resolved.".to_owned());
        }
        if let Ok(parsed) = uuid::Uuid::parse_str(resolved_trimmed)
            && parsed.is_nil()
        {
            return Err("Clone destination UUID must not be nil.".to_owned());
        }
        if !src_uuid.is_empty() && resolved_trimmed.eq_ignore_ascii_case(&src_uuid) {
            return Err("Cannot clone a user onto itself.".to_owned());
        }
    }
    Ok(())
}

async fn clone_user(context: &Ctx<'_>, source: &str, dest: &str) {
    if !context.allow_write() {
        return;
    }
    let src = match context.runtime.user(source).await {
        Ok(resp) => resp.user,
        Err(error) => {
            context.send(format_args!("{}User lookup failed: {error}", format::ERROR));
            return;
        }
    };
    if let Err(reason) = validate_user_clone_target(&src, source, dest, None) {
        context.send(format_args!("{}{reason}", format::ERROR));
        return;
    }
    let actor = context.actor();
    let dest_id = entities::resolve_user_id(context, dest).await;
    if let Err(reason) = validate_user_clone_target(&src, source, dest, Some(&dest_id)) {
        context.send(format_args!("{}{reason}", format::ERROR));
        return;
    }
    // Verify a non-UUID offline destination actually exists before calling destructive clear.
    if context.online_player(dest).is_none()
        && uuid::Uuid::parse_str(dest_id.trim()).is_err()
        && let Err(error) = context.runtime.user(&dest_id).await
    {
        context.send(format_args!(
            "{}Clone target lookup failed: {error}",
            format::ERROR
        ));
        return;
    }
    let mut last_rev = match context
        .runtime
        .clear_user(&dest_id, "all", Some(&actor))
        .await
    {
        Ok(resp) => resp.revision,
        Err(error) => {
            context.send(format_args!("{}Clone failed: {error}", format::ERROR));
            return;
        }
    };
    for parent in records::array(&src, "parents") {
        let g = records::text(parent, "group");
        let Some(duration) = entities::remaining_duration(parent) else {
            continue;
        };
        if !g.is_empty() {
            match context
                .runtime
                .add_parent(
                    &dest_id,
                    &g,
                    ParentMode::Add,
                    duration,
                    &group::json_contexts(parent),
                    false,
                    Some(&actor),
                )
                .await
            {
                Ok(resp) => last_rev = resp.revision,
                Err(error) => {
                    context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                    return;
                }
            }
        }
    }
    let primary = records::text(&src, "primaryGroup");
    if !primary.is_empty() {
        match context
            .runtime
            .set_primary_group(&dest_id, &primary, Some(&actor))
            .await
        {
            Ok(resp) => last_rev = resp.revision,
            Err(error) => {
                context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                return;
            }
        }
    }
    for node in records::array(&src, "nodes") {
        let key = records::text(node, "key");
        let Some(duration) = entities::remaining_duration(node) else {
            continue;
        };
        if !key.is_empty() {
            match context
                .runtime
                .set_permission(
                    &dest_id,
                    &key,
                    records::flag(node, "value"),
                    duration,
                    &group::json_contexts(node),
                    Some(&actor),
                )
                .await
            {
                Ok(resp) => last_rev = resp.revision,
                Err(error) => {
                    context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                    return;
                }
            }
        }
    }
    let mut cloned_global_meta_keys = BTreeSet::new();
    for entry in records::array(&src, "metaEntries") {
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
        let contexts = group::json_contexts(entry);
        if contexts.is_empty() && duration == 0 {
            cloned_global_meta_keys.insert(key.to_ascii_lowercase());
        }
        match context
            .runtime
            .set_meta(
                &dest_id,
                &key,
                &value,
                priority,
                duration,
                &contexts,
                Some(&actor),
            )
            .await
        {
            Ok(resp) => last_rev = resp.revision,
            Err(error) => {
                context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                return;
            }
        }
    }
    if let Some(meta_obj) = src.get("meta").and_then(Value::as_object) {
        for (k, v) in meta_obj {
            if cloned_global_meta_keys.contains(&k.to_ascii_lowercase()) {
                continue;
            }
            if let Some(val) = v.as_str() {
                match context
                    .runtime
                    .set_meta(&dest_id, k, val, None, 0, &BTreeMap::new(), Some(&actor))
                    .await
                {
                    Ok(resp) => last_rev = resp.revision,
                    Err(error) => {
                        context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                        return;
                    }
                }
            }
        }
    }
    for prefix in records::array(&src, "prefixes") {
        let Some(duration) = entities::remaining_duration(prefix) else {
            continue;
        };
        let priority = i32::try_from(records::number(prefix, "priority")).unwrap_or(0);
        let value = records::text(prefix, "value");
        match context
            .runtime
            .add_prefix(
                &dest_id,
                &value,
                priority,
                duration,
                &group::json_contexts(prefix),
                Some(&actor),
            )
            .await
        {
            Ok(resp) => last_rev = resp.revision,
            Err(error) => {
                context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                return;
            }
        }
    }
    for suffix in records::array(&src, "suffixes") {
        let Some(duration) = entities::remaining_duration(suffix) else {
            continue;
        };
        let priority = i32::try_from(records::number(suffix, "priority")).unwrap_or(0);
        let value = records::text(suffix, "value");
        match context
            .runtime
            .add_suffix(
                &dest_id,
                &value,
                priority,
                duration,
                &group::json_contexts(suffix),
                Some(&actor),
            )
            .await
        {
            Ok(resp) => last_rev = resp.revision,
            Err(error) => {
                context.send(format_args!("{}Clone failed: {error}", format::ERROR));
                return;
            }
        }
    }
    context.send(format_args!(
        "{}Cloned user '{source}' to '{dest}' (rev {last_rev})",
        format::OK
    ));
    entities::after_user_write(context, dest).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn user_clone_validation_rejects_self_nil_and_empty_targets() {
        let src = json!({
            "uuid": "069a79f4-44e9-4726-a5be-fca90e38aaf5",
            "username": "Notch"
        });
        assert!(validate_user_clone_target(&src, "Notch", "Notch", None).is_err());
        assert!(validate_user_clone_target(&src, "notch", "NOTCH", None).is_err());
        assert!(
            validate_user_clone_target(&src, "Notch", "069a79f4-44e9-4726-a5be-fca90e38aaf5", None)
                .is_err()
        );
        assert!(
            validate_user_clone_target(
                &src,
                "069a79f4-44e9-4726-a5be-fca90e38aaf5",
                "Alex",
                Some("069a79f4-44e9-4726-a5be-fca90e38aaf5")
            )
            .is_err()
        );
        assert!(
            validate_user_clone_target(&src, "Notch", "00000000-0000-0000-0000-000000000000", None)
                .is_err()
        );
        assert!(validate_user_clone_target(&src, "Notch", "   ", None).is_err());
        assert!(
            validate_user_clone_target(
                &src,
                "Notch",
                "Alex",
                Some("ec561538-f3fd-461d-aff5-086b22154bce")
            )
            .is_ok()
        );
    }

    #[test]
    fn bare_user_player_route_reaches_the_record_handler() {
        // Regression: the bare arm used to be `["target"] | ["info"]`, but `route` strips the
        // `target` node with `split_first` before matching, so a bare `/stonyperms user
        // <player>` (dispatched as `["target"]`) leaves an empty `rest` that could never match
        // and fell through to usage. `is_record_route` must treat the empty rest as the record.
        let dispatched: &[&'static str] = &["target"];
        let rest = match dispatched.split_first() {
            Some((_, rest)) => rest,
            None => dispatched,
        };
        assert!(
            rest.is_empty(),
            "a bare user command leaves an empty rest path"
        );
        assert!(
            is_record_route(rest),
            "bare user route must reach the record handler"
        );
        assert!(
            is_record_route(&["info"]),
            "explicit info still reaches the record handler"
        );
        assert!(
            !is_record_route(&["groups"]),
            "other actions are not the record route"
        );
        assert!(
            !is_record_route(&["meta", "set"]),
            "nested actions are not the record route"
        );
    }
}
