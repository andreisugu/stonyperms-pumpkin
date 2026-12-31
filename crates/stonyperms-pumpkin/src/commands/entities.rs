//! Shared `permission`, `parent`, `meta`, `prefix`, and `suffix` handling.
//!
//! Users and groups expose the same verb groups in the Paper/Fabric bridge, so the logic lives
//! here once and each entity tree only routes to it.
//!
//! # Write capability
//!
//! `StonyPermsClient` sends what the Gate write routes accept. A few bridge verbs carry a duration
//! or a modifier the typed client methods cannot express (`settemp`, `settempprefix`, and the
//! `replace`/`deny` modifiers). Those verbs answer with an explicit refusal instead of silently
//! dropping the duration, so an operator never believes a temporary grant was applied.

use std::collections::BTreeMap;

use pumpkin_plugin_api::command::ConsumedArgs;
use serde_json::Value;
use stonyperms_core::Error;
use stonyperms_core::api::{ParentMode, TempModifier};
use stonyperms_core::model::MutationResponse;

use super::args::{self, parse_duration_seconds};
use super::format;
use super::{Ctx, records};

/// Reports a user mutation and returns whether it succeeded.
fn report_user(
    context: &Ctx<'_>,
    target: &str,
    summary: &str,
    result: Result<MutationResponse, Error>,
) -> bool {
    match result {
        Ok(response) => {
            context.send(format_args!(
                "{}{summary} for {target} (rev {})",
                format::OK,
                response.revision
            ));
            true
        }
        Err(error) => {
            context.send_err(&format!("Operation failed for {target}"), &error);
            false
        }
    }
}

/// Reports a group mutation and returns whether it succeeded.
fn report_group(context: &Ctx<'_>, summary: &str, result: Result<MutationResponse, Error>) -> bool {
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

/// Formats an error for a token left over after the route's positional arguments.
fn leftover_token_error(token: &str) -> String {
    if token.contains('=') {
        format!("Invalid context '{token}': expected key=value")
    } else {
        format!("Unexpected argument '{token}': expected trailing key=value contexts")
    }
}

/// Parses a tail that may contain only trailing contexts, rejecting any other token.
fn contexts_only(rest: &str) -> Result<BTreeMap<String, String>, String> {
    let (positional, contexts) = args::split_contexts(rest);
    if let Some(token) = positional.first() {
        return Err(leftover_token_error(token));
    }
    Ok(contexts)
}

/// Runnable examples offered with `permission settemp` usage errors.
const PERMISSION_SETTEMP_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms user Steve permission settemp fly.use true 1h",
        "Grant a temporary permission for one hour",
    ),
    (
        "/stonyperms group vip permission settemp kit.vip true 7d accumulate server=survival",
        "Stack a temporary group permission in one context",
    ),
];

/// Runnable examples offered with `permission set` usage errors.
const PERMISSION_SET_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms user Steve permission set fly.use true",
        "Grant a permanent permission",
    ),
    (
        "/stonyperms user Steve permission unset fly.use",
        "Remove a direct permission",
    ),
];

/// Runnable examples offered with `parent addtemp` usage errors.
const PARENT_ADDTEMP_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms user Steve parent addtemp vip 30d",
        "Attach a parent group for 30 days",
    ),
    (
        "/stonyperms user Steve parent addtemp vip 7d accumulate server=lobby",
        "Stack a temporary parent in one context",
    ),
];

/// Runnable examples offered with `parent settrack` usage errors.
const PARENT_SETTRACK_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms user Steve parent settrack staff mod",
        "Move a user to a group on a track",
    ),
    (
        "/stonyperms user Steve parent settrack donors vip server=survival",
        "Scope a track position to one context",
    ),
];

/// Runnable examples offered with affix (`prefix`/`suffix`) usage errors.
const AFFIX_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms group vip meta setprefix 100 \"&a[VIP] \"",
        "Set a stacked group prefix at a priority",
    ),
    (
        "/stonyperms user Steve meta addtempprefix 200 \"&e[EVENT] \" 2h replace",
        "Stack a temporary prefix with an explicit modifier",
    ),
];

/// Drops or refreshes the cache entries a user write affected.
///
/// An online target is refreshed immediately, which also updates `{prefix}`/`{suffix}` derived
/// display names. An offline target is invalidated by UUID when the operator named one; a username
/// cannot be mapped to a cache key without another request, and the periodic refresh covers it.
pub(crate) async fn after_user_write(context: &Ctx<'_>, target: &str) {
    if let Some(player) = context.online_player(target) {
        if let Err(error) = context.runtime.refresh_player(&player).await {
            tracing::warn!(%error, %target, "stonyperms refresh after write failed");
            return;
        }
        context.runtime.update_display_name(&player);
        return;
    }
    if let Ok(uuid) = uuid::Uuid::parse_str(target.trim()) {
        context.runtime.invalidate_user(uuid);
    }
}

/// Drops the whole cache after a group or track write and rebuilds it for online players.
///
/// Group and track changes reach an unbounded set of users, so there is no targeted invalidation
/// to perform; the rebuild keeps `check` answering from a warm cache instead of failing closed
/// until the next scheduler tick.
pub(crate) async fn after_global_write(context: &Ctx<'_>) {
    context.runtime.invalidate_all();
    if let Err(error) = context.runtime.refresh_all(context.server).await {
        context.send_err("Cache rebuild after write failed", &error);
    }
}

/// Resolves the identifier a user route should use for writes.
///
/// When the name belongs to an online player, the record is ensured first so a write cannot fail
/// because the player has no Gate record yet; the bridge reaches the same state by retrying after
/// `user_not_found`. Otherwise the target is passed through, because Gate accepts a UUID or a
/// username in the same position.
/// Remaining seconds for a cloned record's expiry as of `now`.
///
/// Returns `Some(0)` for permanent entries (`expiry <= 0`), `Some(remaining)` for future
/// expiries, and `None` for entries that have already expired so callers skip them instead of
/// clamping them to `1s`.
pub(crate) fn remaining_duration_at(record: &Value, now: i64) -> Option<i64> {
    let expiry = records::number(record, "expiry");
    if expiry <= 0 {
        return Some(0);
    }
    let remaining = expiry - now;
    (remaining > 0).then_some(remaining)
}

/// Remaining seconds for a cloned record's expiry against the current clock.
pub(crate) fn remaining_duration(record: &Value) -> Option<i64> {
    remaining_duration_at(record, args::now_epoch_seconds())
}

pub(crate) async fn resolve_user_id(context: &Ctx<'_>, target: &str) -> String {
    let Some(player) = context.online_player(target) else {
        return target.to_owned();
    };
    let uuid = crate::runtime::uuid_of(&player);
    let actor = context.actor();
    let result = if context.runtime.is_standalone() {
        context
            .runtime
            .ensure_online_user(uuid, &player.get_name())
            .await
    } else {
        context
            .runtime
            .ensure_user(Some(uuid), &player.get_name(), false, Some(&actor))
            .await
    };
    if let Err(error) = result {
        // Not fatal: the write still succeeds when the record already exists.
        tracing::debug!(%error, "stonyperms ensure_user failed");
    }
    uuid.to_string()
}

/// `/stonyperms <user|group> <target> permission info [page]`
pub(crate) async fn permission_info(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    requested_page: &str,
) {
    let read_node = if is_user {
        "stonyperms.user"
    } else {
        "stonyperms.group"
    };
    if !context.allow_nodes(&[read_node, "stonyperms.write"]) {
        return;
    }
    let page = args::parse_page(requested_page);
    if is_user {
        match context.runtime.user(target).await {
            Ok(response) => {
                let nodes = records::array(&response.user, "nodes");
                context.send_record(&records::permission_lines(
                    &format!("User '{}'", records::text(&response.user, "username")),
                    nodes,
                    page,
                ));
                send_info_pagination(context, true, target, page, nodes.len());
            }
            Err(error) => {
                context.send_err("User lookup failed", &error);
            }
        }
        return;
    }
    match context.runtime.group(target).await {
        Ok(response) => {
            let nodes = records::array(&response.group, "nodes");
            context.send_record(&records::permission_lines(
                &format!("Group '{}'", records::text(&response.group, "name")),
                nodes,
                page,
            ));
            send_info_pagination(context, false, target, page, nodes.len());
        }
        Err(error) => {
            context.send_err("Group lookup failed", &error);
        }
    }
}

/// Sends the pagination footer for `permission info` when more than one page exists.
fn send_info_pagination(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    requested: usize,
    items: usize,
) {
    let resolved = format::page(requested, items);
    if resolved.total > 1 {
        let kind = if is_user { "user" } else { "group" };
        context.send_pagination(
            &format!("stonyperms {kind} {target} permission info"),
            resolved.number,
            resolved.total,
        );
    }
}

/// Parsed `[true|false] [duration] [modifier]` tail of a `permission set` route.
#[derive(Debug, Eq, PartialEq)]
struct PermissionArgs {
    /// Node value.
    value: bool,
    /// Expiry in seconds, `0` for permanent.
    duration: i64,
    /// Temporary collision modifier (`replace`, `accumulate`, or `deny`).
    modifier: TempModifier,
}

fn parse_permission_args(rest: &str) -> Result<(PermissionArgs, BTreeMap<String, String>), String> {
    let (positional, contexts) = args::split_contexts(rest);
    let mut parsed = PermissionArgs {
        value: true,
        duration: 0,
        modifier: TempModifier::Replace,
    };
    let mut index = 0;
    if let Some(token) = positional.first() {
        match token.to_ascii_lowercase().as_str() {
            "true" => {
                index = 1;
            }
            "false" => {
                parsed.value = false;
                index = 1;
            }
            _ => {}
        }
    }
    let parse_modifier = |token: &str| match token.to_ascii_lowercase().as_str() {
        "accumulate" | "accum" => Some(TempModifier::Accumulate),
        "replace" => Some(TempModifier::Replace),
        "deny" => Some(TempModifier::Deny),
        _ => None,
    };
    if let Some(token) = positional.get(index) {
        if let Some(modifier) = parse_modifier(token) {
            parsed.modifier = modifier;
            index += 1;
        } else {
            let duration = parse_duration_seconds(token).map_err(|_| {
                if token.contains('=') {
                    leftover_token_error(token)
                } else if index == 0 {
                    format!(
                        "Invalid value or duration '{token}': expected true, false, or a duration like 30m, 1h, 7d"
                    )
                } else {
                    format!(
                        "Invalid duration '{token}': expected a duration like 30m, 2h, 7d, or permanent"
                    )
                }
            })?;
            parsed.duration = duration;
            index += 1;
            if let Some(next) = positional.get(index)
                && let Some(modifier) = parse_modifier(next)
            {
                parsed.modifier = modifier;
                index += 1;
            }
        }
    }
    if let Some(token) = positional.get(index) {
        return Err(leftover_token_error(token));
    }
    Ok((parsed, contexts))
}

/// `/stonyperms <user|group> <target> permission set|settemp <node> [true|false] [duration]
/// [contexts...]`
/// `'node' = value`, with the expiry appended when the write is temporary.
fn permission_summary(node: &str, value: bool, duration_seconds: i64) -> String {
    if duration_seconds > 0 {
        format!(
            "'{node}' = {value} for {}",
            args::format_duration(duration_seconds)
        )
    } else {
        format!("'{node}' = {value}")
    }
}

pub(crate) async fn permission_set(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    node: &str,
    rest: &str,
    temporary: bool,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let examples = if temporary {
        &PERMISSION_SETTEMP_EXAMPLES[..]
    } else {
        &PERMISSION_SET_EXAMPLES[..]
    };
    let (parsed, contexts) = match parse_permission_args(rest) {
        Ok(parsed) => parsed,
        Err(message) => {
            context.send_error_with_hint(
                &format!("{}{message}", format::ERROR),
                "contexts",
                examples,
            );
            return;
        }
    };
    if temporary && parsed.duration <= 0 {
        context.send_error_with_hint(
            &format!(
                "{}A positive duration is required (e.g. 30d, 1h)",
                format::ERROR
            ),
            "contexts",
            examples,
        );
        return;
    }
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context
            .runtime
            .set_permission_with_modifier(
                &id,
                node,
                parsed.value,
                parsed.duration,
                parsed.modifier,
                &contexts,
                Some(&actor),
            )
            .await;
        let summary = format!(
            "Set permission {}",
            permission_summary(node, parsed.value, parsed.duration)
        );
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .group_set_permission_with_modifier(
            target,
            node,
            parsed.value,
            parsed.duration,
            parsed.modifier,
            &contexts,
            Some(&actor),
        )
        .await;
    let summary = format!(
        "Set group '{target}' permission {}",
        permission_summary(node, parsed.value, parsed.duration)
    );
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms <user|group> <target> permission unset <node> [contexts...]`
pub(crate) async fn permission_unset(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    node: &str,
    rest: &str,
    temporary: bool,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let contexts = match contexts_only(rest) {
        Ok(contexts) => contexts,
        Err(message) => {
            context.send(format_args!("{}{message}", format::ERROR));
            return;
        }
    };
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context
            .runtime
            .unset_permission(&id, node, temporary, &contexts, Some(&actor))
            .await;
        let summary = format!("Unset permission '{node}'");
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .group_unset_permission(target, node, temporary, &contexts, Some(&actor))
        .await;
    let summary = format!("Unset group '{target}' permission '{node}'");
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms <user|group> <target> parent info`
pub(crate) async fn parent_info(context: &Ctx<'_>, is_user: bool, target: &str) {
    let read_node = if is_user {
        "stonyperms.user"
    } else {
        "stonyperms.group"
    };
    if !context.allow_nodes(&[read_node, "stonyperms.write"]) {
        return;
    }
    if is_user {
        match context.runtime.user(target).await {
            Ok(response) => context.send_record(&records::parent_lines(
                &format!(
                    "User '{}' (primaryGroup={})",
                    records::text(&response.user, "username"),
                    records::text(&response.user, "primaryGroup")
                ),
                records::array(&response.user, "parents"),
            )),
            Err(error) => {
                context.send_err("User lookup failed", &error);
            }
        }
        return;
    }
    match context.runtime.group(target).await {
        Ok(response) => context.send_record(&records::parent_lines(
            &format!("Group '{}'", records::text(&response.group, "name")),
            records::array(&response.group, "parents"),
        )),
        Err(error) => {
            context.send_err("Group lookup failed", &error);
        }
    }
}

/// Parsed `[duration] [accumulate|set]` tail of a parent route.
struct ParentArgs {
    /// Association mode.
    mode: ParentMode,
    /// Expiry in seconds, `0` for permanent.
    duration: i64,
}

fn parse_parent_args(
    action: &str,
    rest: &str,
) -> Result<(ParentArgs, BTreeMap<String, String>), String> {
    let (positional, contexts) = args::split_contexts(rest);
    let mut parsed = ParentArgs {
        mode: match action {
            "accumulate" => ParentMode::Accumulate,
            "set" => ParentMode::Set,
            "replace" => ParentMode::Replace,
            "deny" => ParentMode::Deny,
            _ => ParentMode::Add,
        },
        duration: 0,
    };
    let parse_mode = |token: &str| match token.to_ascii_lowercase().as_str() {
        "accumulate" | "accum" => Some(ParentMode::Accumulate),
        "set" => Some(ParentMode::Set),
        "replace" => Some(ParentMode::Replace),
        "deny" => Some(ParentMode::Deny),
        _ => None,
    };
    let mut index = 0;
    if let Some(token) = positional.first() {
        if let Some(mode) = parse_mode(token) {
            parsed.mode = mode;
            index = 1;
        } else {
            let duration = parse_duration_seconds(token).map_err(|_| {
                if token.contains('=') {
                    leftover_token_error(token)
                } else {
                    format!(
                        "Invalid duration '{token}': expected a duration like 30m, 2h, 7d, or permanent"
                    )
                }
            })?;
            parsed.duration = duration;
            index = 1;
        }
    }
    if let Some(token) = positional.get(index)
        && let Some(mode) = parse_mode(token)
    {
        parsed.mode = mode;
        index += 1;
    }
    if let Some(token) = positional.get(index) {
        return Err(leftover_token_error(token));
    }
    Ok((parsed, contexts))
}

/// Decides whether `parent set` should also update the global `primary_group`.
///
/// Contextual `parent set` only replaces parents inside that context set and must not clobber
/// the user's global primary group.
fn should_set_primary(mode: ParentMode, contexts: &BTreeMap<String, String>) -> bool {
    mode == ParentMode::Set && contexts.is_empty()
}

/// `/stonyperms user <target> parent add|addtemp|accumulate|set <group> [duration] [mode]
/// [contexts...]`
pub(crate) async fn user_parent_add(
    context: &Ctx<'_>,
    target: &str,
    action: &str,
    group: &str,
    rest: &str,
) {
    if !context.allow_entity_write(true) {
        return;
    }
    let (parsed, contexts) = match parse_parent_args(action, rest) {
        Ok(parsed) => parsed,
        Err(message) => {
            context.send_error_with_hint(
                &format!("{}{message}", format::ERROR),
                "contexts",
                &PARENT_ADDTEMP_EXAMPLES,
            );
            return;
        }
    };
    if action == "addtemp" && parsed.duration <= 0 {
        context.send_error_with_hint(
            &format!(
                "{}A positive duration is required for `addtemp` (e.g. 30d, 1h)",
                format::ERROR
            ),
            "contexts",
            &PARENT_ADDTEMP_EXAMPLES,
        );
        return;
    }
    let actor = context.actor();
    let id = resolve_user_id(context, target).await;
    let result = context
        .runtime
        .add_parent(
            &id,
            group,
            parsed.mode,
            parsed.duration,
            &contexts,
            should_set_primary(parsed.mode, &contexts),
            Some(&actor),
        )
        .await;
    let summary = if parsed.duration > 0 {
        format!(
            "Set parent '{group}' for {}",
            args::format_duration(parsed.duration)
        )
    } else {
        format!("Set parent '{group}'")
    };
    if report_user(context, target, &summary, result) {
        after_user_write(context, target).await;
    }
}

/// `/stonyperms user <target> parent remove|removetemp <group> [contexts...]`
pub(crate) async fn user_parent_remove(
    context: &Ctx<'_>,
    target: &str,
    group: &str,
    rest: &str,
    temp_only: bool,
) {
    if !context.allow_entity_write(true) {
        return;
    }
    let contexts = match contexts_only(rest) {
        Ok(contexts) => contexts,
        Err(message) => {
            context.send(format_args!("{}{message}", format::ERROR));
            return;
        }
    };
    let actor = context.actor();
    let id = resolve_user_id(context, target).await;
    let result = context
        .runtime
        .remove_parent_if(&id, group, temp_only, &contexts, Some(&actor))
        .await;
    let summary = if temp_only {
        format!("Removed temporary parent '{group}'")
    } else {
        format!("Removed parent '{group}'")
    };
    if report_user(context, target, &summary, result) {
        after_user_write(context, target).await;
    }
}

/// `/stonyperms user <target> setprimary|primarygroup <group>`
pub(crate) async fn user_set_primary(context: &Ctx<'_>, target: &str, group: &str) {
    if !context.allow_entity_write(true) {
        return;
    }
    let actor = context.actor();
    let id = resolve_user_id(context, target).await;
    let result = context
        .runtime
        .set_primary_group(&id, group, Some(&actor))
        .await;
    let summary = format!("Set primary group to '{group}'");
    if report_user(context, target, &summary, result) {
        after_user_write(context, target).await;
    }
}

/// `/stonyperms group <name> parent add|addtemp|accumulate|set <group> [duration] [mode]
/// [contexts...]`
pub(crate) async fn group_parent_add(
    context: &Ctx<'_>,
    name: &str,
    action: &str,
    parent: &str,
    rest: &str,
) {
    if !context.allow_entity_write(false) {
        return;
    }
    let (parsed, contexts) = match parse_parent_args(action, rest) {
        Ok(parsed) => parsed,
        Err(message) => {
            context.send_error_with_hint(
                &format!("{}{message}", format::ERROR),
                "contexts",
                &PARENT_ADDTEMP_EXAMPLES,
            );
            return;
        }
    };
    if action == "addtemp" && parsed.duration <= 0 {
        context.send_error_with_hint(
            &format!(
                "{}A positive duration is required for `addtemp` (e.g. 30d, 1h)",
                format::ERROR
            ),
            "contexts",
            &PARENT_ADDTEMP_EXAMPLES,
        );
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .group_add_parent_with_mode(
            name,
            parent,
            parsed.mode,
            parsed.duration,
            &contexts,
            Some(&actor),
        )
        .await;
    let summary = if parsed.duration > 0 {
        format!(
            "Set parent '{parent}' on group '{name}' for {}",
            args::format_duration(parsed.duration)
        )
    } else if parsed.mode == ParentMode::Set {
        format!("Set parent '{parent}' on group '{name}'")
    } else {
        format!("Added parent '{parent}' to group '{name}'")
    };
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms group <name> parent remove|removetemp <group> [contexts...]`
pub(crate) async fn group_parent_remove(
    context: &Ctx<'_>,
    name: &str,
    parent: &str,
    rest: &str,
    temp_only: bool,
) {
    if !context.allow_entity_write(false) {
        return;
    }
    let contexts = match contexts_only(rest) {
        Ok(contexts) => contexts,
        Err(message) => {
            context.send(format_args!("{}{message}", format::ERROR));
            return;
        }
    };
    let actor = context.actor();
    let result = context
        .runtime
        .group_remove_parent_if(name, parent, temp_only, &contexts, Some(&actor))
        .await;
    let summary = if temp_only {
        format!("Removed temporary parent '{parent}' from group '{name}'")
    } else {
        format!("Removed parent '{parent}' from group '{name}'")
    };
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms <user|group> <target> meta set|settemp <key> <value> [contexts...]`
pub(crate) async fn meta_set(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    key: &str,
    value_and_contexts: &str,
    temporary: bool,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let (value, duration, contexts) = split_value_duration_contexts(value_and_contexts, temporary);
    if value.is_empty() {
        context.send(format_args!("{}A meta value is required", format::ERROR));
        return;
    }
    if temporary && duration <= 0 {
        context.send(format_args!(
            "{}A positive duration is required (e.g. 30d, 1h)",
            format::ERROR
        ));
        return;
    }
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context
            .runtime
            .set_meta(&id, key, &value, None, duration, &contexts, Some(&actor))
            .await;
        let summary = value_summary("meta", key, duration);
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .group_set_meta(target, key, &value, None, duration, &contexts, Some(&actor))
        .await;
    let summary = format!(
        "Set group '{target}' meta {}",
        value_summary("meta", key, duration)
    );
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms <user|group> <target> meta unset <key> [contexts...]`
pub(crate) async fn meta_unset(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    key: &str,
    rest: &str,
    temporary: bool,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let contexts = match contexts_only(rest) {
        Ok(contexts) => contexts,
        Err(message) => {
            context.send(format_args!("{}{message}", format::ERROR));
            return;
        }
    };
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context
            .runtime
            .unset_meta(&id, key, temporary, &contexts, Some(&actor))
            .await;
        let summary = unset_summary("meta", key, temporary);
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .group_unset_meta(target, key, temporary, &contexts, Some(&actor))
        .await;
    let summary = format!(
        "Unset group '{target}' {}",
        unset_summary("meta", key, temporary)
    );
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// Returns true when any existing affix entry in `items` is an active permanent affix
/// matching `contexts`.
fn has_active_permanent_affix(items: &[Value], contexts: &BTreeMap<String, String>) -> bool {
    items.iter().any(|item| {
        if records::number(item, "expiry") > 0 {
            return false;
        }
        let existing_ctx = super::group::json_contexts(item);
        existing_ctx.len() == contexts.len()
            && existing_ctx.iter().all(|(key, value)| {
                contexts
                    .get(key)
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(value))
            })
    })
}

/// `/stonyperms <user|group> <target> prefix|suffix set|add <priority> <value> [contexts...]`
#[allow(clippy::too_many_arguments)]
pub(crate) async fn affix_set(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    is_prefix: bool,
    priority: &str,
    rest: &str,
    temporary: bool,
    replace: bool,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let Ok(priority) = args::parse_i32(priority) else {
        context.send_error_with_hint(
            &format!("{}Priority must be an integer", format::ERROR),
            "meta",
            &AFFIX_EXAMPLES,
        );
        return;
    };
    // An affix value may contain spaces, so only the trailing `key=value` run is split off.
    let (value, duration, contexts) = split_value_duration_contexts(rest, temporary);
    if temporary && duration <= 0 {
        context.send_error_with_hint(
            &format!(
                "{}A positive duration is required (e.g. 30d, 1h)",
                format::ERROR
            ),
            "meta",
            &AFFIX_EXAMPLES,
        );
        return;
    }
    if value.is_empty() {
        context.send_error_with_hint(
            &format!("{}A prefix or suffix value is required", format::ERROR),
            "meta",
            &AFFIX_EXAMPLES,
        );
        return;
    }
    let noun = if is_prefix { "prefix" } else { "suffix" };
    let field = if is_prefix { "prefixes" } else { "suffixes" };
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        if temporary
            && replace
            && let Ok(existing) = context.runtime.user(&id).await
            && has_active_permanent_affix(records::array(&existing.user, field), &contexts)
        {
            context.send(format_args!(
                "{}Cannot run temporary set: an active permanent {noun} exists in that context. Use addtemp or remove the permanent {noun} first.",
                format::ERROR
            ));
            return;
        }
        let runtime = context.runtime;
        let result = match (is_prefix, replace) {
            (true, true) => {
                runtime
                    .set_prefix(&id, &value, priority, duration, &contexts, Some(&actor))
                    .await
            }
            (true, false) => {
                runtime
                    .add_prefix(&id, &value, priority, duration, &contexts, Some(&actor))
                    .await
            }
            (false, true) => {
                runtime
                    .set_suffix(&id, &value, priority, duration, &contexts, Some(&actor))
                    .await
            }
            (false, false) => {
                runtime
                    .add_suffix(&id, &value, priority, duration, &contexts, Some(&actor))
                    .await
            }
        };
        let summary = affix_summary(noun, priority, duration);
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    if temporary
        && replace
        && let Ok(existing) = context.runtime.group(target).await
        && has_active_permanent_affix(records::array(&existing.group, field), &contexts)
    {
        context.send(format_args!(
            "{}Cannot run temporary set: an active permanent {noun} exists in that context. Use addtemp or remove the permanent {noun} first.",
            format::ERROR
        ));
        return;
    }
    let runtime = context.runtime;
    let result = match (is_prefix, replace) {
        (true, true) => {
            runtime
                .group_set_prefix(target, &value, priority, duration, &contexts, Some(&actor))
                .await
        }
        (true, false) => {
            runtime
                .group_add_prefix(target, &value, priority, duration, &contexts, Some(&actor))
                .await
        }
        (false, true) => {
            runtime
                .group_set_suffix(target, &value, priority, duration, &contexts, Some(&actor))
                .await
        }
        (false, false) => {
            runtime
                .group_add_suffix(target, &value, priority, duration, &contexts, Some(&actor))
                .await
        }
    };
    let summary = format!(
        "Set group '{target}' {}",
        affix_summary(noun, priority, duration)
    );
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms <user|group> <target> prefix|suffix remove <priority> [contexts...]`
pub(crate) async fn affix_remove(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    is_prefix: bool,
    priority: &str,
    rest: &str,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let Ok(priority) = args::parse_i32(priority) else {
        context.send(format_args!("{}Priority must be an integer", format::ERROR));
        return;
    };
    let (_, contexts) = args::split_contexts(rest);
    if !contexts.is_empty() {
        context.send(format_args!(
            "{}Removal selects the entry by priority; the contexts are ignored.",
            format::WARNING
        ));
    }
    let noun = if is_prefix { "prefix" } else { "suffix" };
    let actor = context.actor();
    if is_user {
        let id = resolve_user_id(context, target).await;
        let runtime = context.runtime;
        let result = if is_prefix {
            runtime.remove_prefix(&id, priority, Some(&actor)).await
        } else {
            runtime.remove_suffix(&id, priority, Some(&actor)).await
        };
        let summary = format!("Removed {noun} (priority {priority})");
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let runtime = context.runtime;
    let result = if is_prefix {
        runtime
            .group_remove_prefix(target, priority, Some(&actor))
            .await
    } else {
        runtime
            .group_remove_suffix(target, priority, Some(&actor))
            .await
    };
    let summary = format!("Removed group '{target}' {noun} (priority {priority})");
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// Splits a free-form value from its trailing `key=value` contexts.
/// `meta 'key'`, marked `temporary` when the delete targets expiring values only.
fn unset_summary(noun: &str, key: &str, temporary: bool) -> String {
    if temporary {
        format!("temporary {noun} '{key}'")
    } else {
        format!("{noun} '{key}'")
    }
}

/// `'key'` with the expiry appended when the write is temporary.
fn value_summary(noun: &str, key: &str, duration_seconds: i64) -> String {
    if duration_seconds > 0 {
        format!(
            "{noun} '{key}' for {}",
            args::format_duration(duration_seconds)
        )
    } else {
        format!("{noun} '{key}'")
    }
}

/// `prefix (priority 10)` with the expiry appended when the write is temporary.
fn affix_summary(noun: &str, priority: i32, duration_seconds: i64) -> String {
    if duration_seconds > 0 {
        format!(
            "{noun} (priority {priority}) for {}",
            args::format_duration(duration_seconds)
        )
    } else {
        format!("{noun} (priority {priority})")
    }
}

fn split_value_contexts(rest: &str) -> (String, BTreeMap<String, String>) {
    let (positional, contexts) = args::split_contexts(rest);
    (positional.join(" "), contexts)
}

/// Splits `value [duration] [contexts...]` for the temp verbs.
///
/// Contexts are taken first, then a trailing duration, but only when the verb is temporary: a
/// permanent write keeps every token inside its value, so a metadata value that happens to read
/// like `30d` is never mistaken for an expiry. A temp verb with no duration returns `0`, which
/// the caller rejects.
fn split_value_duration_contexts(
    rest: &str,
    temporary: bool,
) -> (String, i64, BTreeMap<String, String>) {
    let (value, contexts) = split_value_contexts(rest);
    if !temporary {
        return (value, 0, contexts);
    }
    match value.rsplit_once(' ') {
        Some((head, tail)) => match parse_duration_seconds(tail) {
            Ok(duration) => (head.trim().to_owned(), duration, contexts),
            Err(_) => (value, 0, contexts),
        },
        None => (value, 0, contexts),
    }
}

/// Routes the verbs both entity kinds share.
///
/// Returns false when `path` is not one of them, so the caller can answer with its own usage.
pub(crate) async fn route(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    path: &[&'static str],
    args: &ConsumedArgs,
) -> bool {
    let Some((group, tail)) = path.split_first() else {
        return false;
    };
    match *group {
        "permission" | "perm" | "permissions" | "perms" | "p" => {
            route_permission(context, is_user, target, tail, args).await;
        }
        "parent" | "parents" => {
            route_parent(context, is_user, target, tail, args).await;
        }
        "meta" | "m" => route_meta(context, is_user, target, tail, args).await,
        "prefix" => route_affix(context, is_user, target, true, tail, args).await,
        "suffix" => route_affix(context, is_user, target, false, tail, args).await,
        _ => return false,
    }
    true
}

/// Splits a greedy `<node> [rest...]` argument into its first whitespace-delimited token and
/// the trimmed remainder so colon-containing permission nodes work unquoted.
pub(crate) fn split_first_token(raw: &str) -> (&str, &str) {
    let trimmed = raw.trim();
    match trimmed.find(char::is_whitespace) {
        Some(index) => (&trimmed[..index], trimmed[index..].trim_start()),
        None => (trimmed, ""),
    }
}

async fn route_permission(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    path: &[&'static str],
    args: &ConsumedArgs,
) {
    match path {
        [] | ["info"] => permission_info(context, is_user, target, "").await,
        ["info", "page"] => {
            permission_info(context, is_user, target, &args::word(args, "page")).await;
        }
        ["check"] => {
            let kind = if is_user { "user" } else { "group" };
            context.send_error_with_hint(
                &format!(
                    "{}Usage: /stonyperms {kind} {target} permission check <node>",
                    format::ERROR
                ),
                kind,
                &PERMISSION_SET_EXAMPLES,
            );
        }
        ["check", "node"] => {
            let raw = args::greedy(args, "node");
            let (node, rest) = split_first_token(&raw);
            if node.is_empty() {
                context.send(format_args!(
                    "{}Usage: /stonyperms {} {} permission check <node>",
                    format::ERROR,
                    if is_user { "user" } else { "group" },
                    target
                ));
                return;
            }
            if !rest.is_empty() {
                context.send(format_args!(
                    "{}Unexpected argument '{rest}'",
                    format::ERROR
                ));
                return;
            }
            permission_check(context, is_user, target, node).await;
        }
        ["clear"] => {
            if is_user {
                super::user::clear(context, target, "permissions").await;
            } else {
                super::group::clear(context, target, "permissions").await;
            }
        }
        [action @ ("set" | "settemp" | "unset" | "unsettemp")] => {
            let kind = if is_user { "user" } else { "group" };
            let (usage, examples) = match *action {
                "settemp" => (
                    format!(
                        "{}Usage: /stonyperms {kind} {target} permission settemp <node> [true|false] <duration> [contexts...]",
                        format::ERROR
                    ),
                    &PERMISSION_SETTEMP_EXAMPLES[..],
                ),
                "set" => (
                    format!(
                        "{}Usage: /stonyperms {kind} {target} permission set <node> [true|false] [duration] [contexts...]",
                        format::ERROR
                    ),
                    &PERMISSION_SET_EXAMPLES[..],
                ),
                _ => (
                    format!(
                        "{}Usage: /stonyperms {kind} {target} permission {action} <node> [contexts...]",
                        format::ERROR
                    ),
                    &PERMISSION_SET_EXAMPLES[..],
                ),
            };
            context.send_error_with_hint(&usage, kind, examples);
        }
        [action, "node"] => {
            let raw = args::greedy(args, "node");
            let (node, rest) = split_first_token(&raw);
            if node.is_empty() {
                context.send(format_args!(
                    "{}Expected a permission node for '{action}'",
                    format::ERROR
                ));
                return;
            }
            permission_verb(context, is_user, target, action, node, rest).await;
        }
        _ => context.send(format_args!(
            "{}Expected info|check|set|settemp|unset|unsettemp|clear",
            format::ERROR
        )),
    }
}

async fn permission_check(context: &Ctx<'_>, is_user: bool, target: &str, node: &str) {
    let read_node = if is_user {
        "stonyperms.user"
    } else {
        "stonyperms.group"
    };
    if !context.allow_nodes(&[read_node, "stonyperms.write"]) {
        return;
    }
    if is_user {
        let (uuid, contexts) = match context.online_player(target) {
            Some(player) => (
                crate::runtime::uuid_of(&player),
                context.runtime.contexts_for(&player),
            ),
            None => match context.runtime.user(target).await {
                Ok(resp) => match uuid::Uuid::parse_str(&records::text(&resp.user, "uuid")) {
                    Ok(u) => (u, context.runtime.operator_contexts()),
                    Err(_) => {
                        context.send(format_args!("{}Player not found: {target}", format::ERROR));
                        return;
                    }
                },
                Err(error) => {
                    context.send_err("User lookup failed", &error);
                    return;
                }
            },
        };
        match context
            .runtime
            .check_authoritative(uuid, node, &contexts)
            .await
        {
            Ok(result) => context.send(format_args!(
                "&f{node} &7= &f{} &8({})",
                result.value, result.source
            )),
            Err(error) => context.send_err("Check failed", &error),
        }
        return;
    }
    let contexts = context.runtime.operator_contexts();
    match context.runtime.group_check(target, node, &contexts).await {
        Ok(result) => context.send(format_args!(
            "&f{node} &7= &f{} &8({})",
            result.value, result.source
        )),
        Err(error) => context.send_err("Group check failed", &error),
    }
}

async fn permission_verb(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    action: &str,
    node: &str,
    rest: &str,
) {
    match action {
        "set" => permission_set(context, is_user, target, node, rest, false).await,
        "settemp" => permission_set(context, is_user, target, node, rest, true).await,
        "unset" => permission_unset(context, is_user, target, node, rest, false).await,
        "unsettemp" => permission_unset(context, is_user, target, node, rest, true).await,
        other => context.send(format_args!(
            "{}Unknown permission action '{other}'. Expected info|set|settemp|unset|unsettemp",
            format::ERROR
        )),
    }
}

async fn route_parent(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    path: &[&'static str],
    args: &ConsumedArgs,
) {
    match path {
        // Users take `[duration] [contexts...]`; groups take `[contexts...]` directly.
        [] | ["info"] => parent_info(context, is_user, target).await,
        ["clear"] => {
            if is_user {
                super::user::clear(context, target, "parents").await;
            } else {
                super::group::clear(context, target, "parents").await;
            }
        }
        ["settrack", "track", "group"] => {
            track_set(
                context,
                is_user,
                target,
                &args::word(args, "track"),
                &args::word(args, "group"),
                "",
            )
            .await;
        }
        ["settrack", "track", "group", "rest"] => {
            track_set(
                context,
                is_user,
                target,
                &args::word(args, "track"),
                &args::word(args, "group"),
                &args::greedy(args, "rest"),
            )
            .await;
        }
        ["cleartrack", "track"] => {
            track_clear(context, is_user, target, &args::word(args, "track")).await;
        }
        [action, "group"] => parent_verb(context, is_user, target, action, args, "").await,
        // `duration` is its own argument node, but the token may also be the first context, so
        // both are forwarded as the tail the shared parser already understands.
        [action, "group", "duration"] => {
            let tail = args::word(args, "duration");
            parent_verb(context, is_user, target, action, args, &tail).await;
        }
        [action, "group", "rest"] => {
            let rest = args::greedy(args, "rest");
            parent_verb(context, is_user, target, action, args, &rest).await;
        }
        [action, "group", "duration", "rest"] => {
            let tail = format!(
                "{} {}",
                args::word(args, "duration"),
                args::greedy(args, "rest")
            );
            parent_verb(context, is_user, target, action, args, &tail).await;
        }
        _ => context.send(format_args!(
            "{}Expected info|add|addtemp|accumulate|set|remove|removetemp|settrack|cleartrack",
            format::ERROR
        )),
    }
}

async fn parent_verb(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    action: &str,
    args: &ConsumedArgs,
    rest: &str,
) {
    let group = args::word(args, "group");
    if is_user {
        match action {
            "add" | "addtemp" | "accumulate" | "set" => {
                user_parent_add(context, target, action, &group, rest).await;
            }
            "remove" | "removetemp" => {
                user_parent_remove(context, target, &group, rest, action == "removetemp").await;
            }
            "setprimary" | "switchprimarygroup" => {
                user_set_primary(context, target, &group).await;
            }
            other => context.send(format_args!(
                "{}Unknown parent action '{other}'",
                format::ERROR
            )),
        }
        return;
    }
    match action {
        "add" | "addtemp" | "accumulate" | "set" => {
            group_parent_add(context, target, action, &group, rest).await;
        }
        "remove" | "removetemp" => {
            group_parent_remove(context, target, &group, rest, action == "removetemp").await;
        }
        other => context.send(format_args!(
            "{}Unknown group parent action '{other}'. Expected add|addtemp|accumulate|set|remove|removetemp",
            format::ERROR
        )),
    }
}

/// `/stonyperms user|group <target> parent settrack <track> <group> [contexts...]`
async fn track_set(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    track: &str,
    group: &str,
    rest: &str,
) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let contexts = match contexts_only(rest) {
        Ok(contexts) => contexts,
        Err(message) => {
            context.send_error_with_hint(
                &format!("{}{message}", format::ERROR),
                "track",
                &PARENT_SETTRACK_EXAMPLES,
            );
            return;
        }
    };
    let actor = context.actor();
    let summary = if is_user {
        format!("Moved to '{group}' on track '{track}'")
    } else {
        format!("Moved '{target}' to '{group}' on track '{track}'")
    };
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context
            .runtime
            .set_track(&id, track, group, &contexts, Some(&actor))
            .await;
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .set_group_track(target, track, group, &contexts, Some(&actor))
        .await;
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

/// `/stonyperms user|group <target> parent cleartrack <track>`
async fn track_clear(context: &Ctx<'_>, is_user: bool, target: &str, track: &str) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let actor = context.actor();
    let summary = format!("Cleared track '{track}' for '{target}'");
    if is_user {
        let id = resolve_user_id(context, target).await;
        let result = context.runtime.clear_track(&id, track, Some(&actor)).await;
        if report_user(context, target, &summary, result) {
            after_user_write(context, target).await;
        }
        return;
    }
    let result = context
        .runtime
        .clear_group_track(target, track, Some(&actor))
        .await;
    if report_group(context, &summary, result) {
        after_global_write(context).await;
    }
}

async fn route_meta(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    path: &[&'static str],
    args: &ConsumedArgs,
) {
    match path {
        [] | ["info"] => meta_info(context, is_user, target).await,
        ["clear"] => meta_clear(context, is_user, target, "meta").await,
        ["clear", "scope"] => {
            meta_clear(context, is_user, target, &args::word(args, "scope")).await;
        }
        [action, "key"] => {
            let key = args::word(args, "key");
            meta_verb(context, is_user, target, action, &key, "").await;
        }
        [action, "key", "value"] => {
            let key = args::word(args, "key");
            let value = args::greedy(args, "value");
            meta_verb(context, is_user, target, action, &key, &value).await;
        }
        [action, "key", "rest"] => {
            let key = args::word(args, "key");
            let rest = args::greedy(args, "rest");
            meta_verb(context, is_user, target, action, &key, &rest).await;
        }
        [action, "priority"] => {
            let priority = args::word(args, "priority");
            match meta_noun(action) {
                Some((is_prefix, verb)) => {
                    let edit = AffixEdit {
                        is_prefix,
                        action: verb,
                        priority: &priority,
                        value: "",
                        has_value: false,
                    };
                    affix_by_name(context, is_user, target, edit).await;
                }
                None => context.send(format_args!(
                    "{}Unknown meta action '{action}'",
                    format::ERROR
                )),
            }
        }
        [action, "priority", "value"] => {
            let priority = args::word(args, "priority");
            let value = args::greedy(args, "value");
            match meta_noun(action) {
                Some((is_prefix, verb)) => {
                    let edit = AffixEdit {
                        is_prefix,
                        action: verb,
                        priority: &priority,
                        value: &value,
                        has_value: true,
                    };
                    affix_by_name(context, is_user, target, edit).await;
                }
                None => context.send(format_args!(
                    "{}Unknown meta action '{action}'",
                    format::ERROR
                )),
            }
        }
        _ => context.send(format_args!(
            "{}Expected info|set|settemp|unset|setprefix|addprefix|setsuffix|addsuffix|clear|...",
            format::ERROR
        )),
    }
}

async fn meta_clear(context: &Ctx<'_>, is_user: bool, target: &str, scope: &str) {
    if !context.allow_entity_write(is_user) {
        return;
    }
    let normalized = match scope.trim().to_ascii_lowercase().as_str() {
        "prefix" | "prefixes" => "prefixes",
        "suffix" | "suffixes" => "suffixes",
        _ => "meta",
    };
    if !is_user {
        super::group::clear(context, target, normalized).await;
        return;
    }
    if normalized == "meta" {
        super::user::clear(context, target, "meta").await;
        return;
    }
    let actor = context.actor();
    let id = resolve_user_id(context, target).await;
    let src = match context.runtime.user(&id).await {
        Ok(response) => response.user,
        Err(error) => {
            context.send_err("User lookup failed", &error);
            return;
        }
    };
    let is_prefix = normalized == "prefixes";
    let field = if is_prefix { "prefixes" } else { "suffixes" };
    let mut seen = std::collections::BTreeSet::new();
    let mut last = None;
    for item in records::array(&src, field) {
        let priority = i32::try_from(records::number(item, "priority")).unwrap_or(0);
        if !seen.insert(priority) {
            continue;
        }
        let result = if is_prefix {
            context
                .runtime
                .remove_prefix(&id, priority, Some(&actor))
                .await
        } else {
            context
                .runtime
                .remove_suffix(&id, priority, Some(&actor))
                .await
        };
        match result {
            Ok(response) => last = Some(response),
            Err(error) => {
                context.send_err("Clear failed", &error);
                return;
            }
        }
    }
    let rev = last.map_or(0, |response| response.revision);
    let noun = if is_prefix { "prefixes" } else { "suffixes" };
    context.send(format_args!(
        "{}Cleared user '{target}' {noun} (rev {rev})",
        format::OK
    ));
    after_user_write(context, target).await;
}

async fn meta_info(context: &Ctx<'_>, is_user: bool, target: &str) {
    let read_node = if is_user {
        "stonyperms.user"
    } else {
        "stonyperms.group"
    };
    if !context.allow_nodes(&[read_node, "stonyperms.write"]) {
        return;
    }
    let record = if is_user {
        match context.runtime.user(target).await {
            Ok(resp) => resp.user,
            Err(error) => {
                context.send_err("User lookup failed", &error);
                return;
            }
        }
    } else {
        match context.runtime.group(target).await {
            Ok(resp) => resp.group,
            Err(error) => {
                context.send_err("Group lookup failed", &error);
                return;
            }
        }
    };
    let kind = if is_user { "User" } else { "Group" };
    let prefixes = records::array(&record, "prefixes");
    let suffixes = records::array(&record, "suffixes");
    let entries = records::array(&record, "metaEntries");
    let meta_obj = record.get("meta").and_then(serde_json::Value::as_object);
    let meta = meta_obj.map_or(0, serde_json::Map::len);
    let mut lines = vec![
        format::header(&format!("{kind} '{target}' Metadata")),
        format::sub_header(&format!("Prefixes ({})", prefixes.len())),
    ];
    if prefixes.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for p in prefixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'{}",
                records::number(p, "priority"),
                records::text(p, "value"),
                records::contexts(p)
            ));
        }
    }
    lines.push(format::sub_header(&format!(
        "Suffixes ({})",
        suffixes.len()
    )));
    if suffixes.is_empty() {
        lines.push("  &7(none)&r".to_owned());
    } else {
        for s in suffixes {
            lines.push(format!(
                "  &6• &b(priority {})&r '&f{}&r'{}",
                records::number(s, "priority"),
                records::text(s, "value"),
                records::contexts(s)
            ));
        }
    }
    if !entries.is_empty() {
        lines.push(format::sub_header(&format!(
            "Meta Entries ({})",
            entries.len()
        )));
        let now = args::now_epoch_seconds();
        for entry in entries {
            let priority = records::number(entry, "priority");
            let expiry = records::number(entry, "expiry");
            let mut detail = String::new();
            if priority != 0 {
                detail.push_str(&format!(" &8(priority {priority})"));
            }
            detail.push_str(&format::expiry_suffix(expiry, now));
            lines.push(format!(
                "  &6• &b{} &7= &f{}&r{detail}{}",
                records::text(entry, "key"),
                records::text(entry, "value"),
                records::contexts(entry)
            ));
        }
    }
    if !meta_obj.is_some_and(serde_json::Map::is_empty) || entries.is_empty() {
        lines.push(format::sub_header(&format!("Meta ({meta})")));
        if let Some(map) = meta_obj
            && !map.is_empty()
        {
            for (k, v) in map {
                lines.push(format!(
                    "  &6• &b{k} &7= &f{}&r",
                    v.as_str().unwrap_or_default()
                ));
            }
        } else {
            lines.push("  &7(none)&r".to_owned());
        }
    }
    lines.push(format::SEPARATOR.to_owned());
    context.send_record(&lines);
}

async fn meta_verb(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    action: &str,
    key: &str,
    tail: &str,
) {
    match action {
        "set" => meta_set(context, is_user, target, key, tail, false).await,
        "settemp" => meta_set(context, is_user, target, key, tail, true).await,
        "unset" => meta_unset(context, is_user, target, key, tail, false).await,
        "unsettemp" => meta_unset(context, is_user, target, key, tail, true).await,
        other => context.send(format_args!(
            "{}Unknown meta action '{other}'",
            format::ERROR
        )),
    }
}

/// Maps a `meta` affix action to its prefix flag and the matching affix verb.
fn meta_noun(action: &str) -> Option<(bool, &'static str)> {
    let is_prefix = action.contains("prefix");
    let verb = if action.starts_with("addtemp") {
        "addtemp"
    } else if action.starts_with("add") {
        "add"
    } else if action.starts_with("settem") {
        "settemp"
    } else if action.starts_with("set") {
        "set"
    } else if action.starts_with("removetemp") {
        "removetemp"
    } else if action.starts_with("remove") {
        "remove"
    } else {
        return None;
    };
    Some((is_prefix, verb))
}

async fn route_affix(
    context: &Ctx<'_>,
    is_user: bool,
    target: &str,
    is_prefix: bool,
    path: &[&'static str],
    args: &ConsumedArgs,
) {
    match path {
        [action, "priority"] => {
            let priority = args::word(args, "priority");
            let edit = AffixEdit {
                is_prefix,
                action,
                priority: &priority,
                value: "",
                has_value: false,
            };
            affix_by_name(context, is_user, target, edit).await;
        }
        [action, "priority", "rest"] => {
            let priority = args::word(args, "priority");
            let rest = args::greedy(args, "rest");
            let edit = AffixEdit {
                is_prefix,
                action,
                priority: &priority,
                value: &rest,
                has_value: true,
            };
            affix_by_name(context, is_user, target, edit).await;
        }
        _ => context.send(format_args!(
            "{}Expected set|add|settemp|addtemp|remove|removetemp",
            format::ERROR
        )),
    }
}

/// One `prefix`/`suffix` edit parsed out of a route.
struct AffixEdit<'a> {
    /// True for `prefix`, false for `suffix`.
    is_prefix: bool,
    /// `set`, `add`, `settemp`, `addtemp`, `remove`, or `removetemp`.
    action: &'a str,
    /// Affix priority.
    priority: &'a str,
    /// Affix value, empty for a removal.
    value: &'a str,
    /// Whether a value was supplied at all.
    has_value: bool,
}

async fn affix_by_name(context: &Ctx<'_>, is_user: bool, target: &str, edit: AffixEdit<'_>) {
    let AffixEdit {
        is_prefix,
        action,
        priority,
        value,
        has_value,
    } = edit;
    let temporary = action.contains("temp");
    if matches!(action, "set" | "add" | "settemp" | "addtemp") {
        if !has_value {
            context.send_error_with_hint(
                &format!("{}A prefix or suffix value is required", format::ERROR),
                "meta",
                &AFFIX_EXAMPLES,
            );
            return;
        }
        let replace = action.starts_with("set");
        affix_set(
            context, is_user, target, is_prefix, priority, value, temporary, replace,
        )
        .await;
        return;
    }
    if temporary {
        // `removetemp` has no equivalent write route; refuse rather than removing a permanent entry.
        context.send(format_args!(
            "{}`removetemp` is not supported; remove the entry by priority.",
            format::ERROR
        ));
        return;
    }
    affix_remove(context, is_user, target, is_prefix, priority, "").await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_permission_args_preserves_temp_modifiers() {
        let (parsed, ctx) = parse_permission_args("true 1h accumulate server=lobby")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert!(parsed.value);
        assert_eq!(parsed.duration, 3600);
        assert_eq!(parsed.modifier, TempModifier::Accumulate);
        assert_eq!(ctx.get("server").map(String::as_str), Some("lobby"));

        let (parsed, _) =
            parse_permission_args("false 30m deny").unwrap_or_else(|err| unreachable!("{err}"));
        assert!(!parsed.value);
        assert_eq!(parsed.duration, 1800);
        assert_eq!(parsed.modifier, TempModifier::Deny);

        let (parsed, _) =
            parse_permission_args("replace").unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(parsed.modifier, TempModifier::Replace);
        assert_eq!(parsed.duration, 0);
    }

    #[test]
    fn parse_permission_args_reports_clear_value_and_duration_errors() {
        let Err(bad_value) = parse_permission_args("notabool") else {
            unreachable!("expected error for non-boolean value");
        };
        assert!(
            bad_value.contains("Invalid value or duration 'notabool'"),
            "unexpected message: {bad_value}"
        );

        let Err(bad_duration) = parse_permission_args("true notaduration") else {
            unreachable!("expected error for invalid duration");
        };
        assert!(
            bad_duration.contains("Invalid duration 'notaduration'"),
            "unexpected message: {bad_duration}"
        );

        let Err(bad_context) = parse_permission_args("true =broken") else {
            unreachable!("expected error for malformed context");
        };
        assert!(
            bad_context.contains("Invalid context '=broken'"),
            "unexpected message: {bad_context}"
        );
    }

    #[test]
    fn parse_parent_args_reports_clear_duration_error() {
        let Err(bad_duration) = parse_parent_args("addtemp", "notaduration") else {
            unreachable!("expected error for invalid parent duration");
        };
        assert!(
            bad_duration.contains("Invalid duration 'notaduration'"),
            "unexpected message: {bad_duration}"
        );
    }

    #[test]
    fn parse_parent_args_honors_mode_and_duration() {
        let (parsed, ctx) = parse_parent_args("addtemp", "2h accumulate server=skyblock")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(parsed.duration, 7200);
        assert_eq!(parsed.mode, ParentMode::Accumulate);
        assert_eq!(ctx.get("server").map(String::as_str), Some("skyblock"));

        let (parsed, _) =
            parse_parent_args("addtemp", "1h deny").unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(parsed.duration, 3600);
        assert_eq!(parsed.mode, ParentMode::Deny);
    }

    #[test]
    fn parent_set_only_updates_primary_group_without_contexts() {
        let empty = BTreeMap::new();
        let mut scoped = BTreeMap::new();
        scoped.insert("server".to_owned(), "survival".to_owned());

        assert!(should_set_primary(ParentMode::Set, &empty));
        assert!(!should_set_primary(ParentMode::Set, &scoped));
        assert!(!should_set_primary(ParentMode::Add, &empty));
    }

    #[test]
    fn remaining_duration_skips_already_expired_records() {
        assert_eq!(remaining_duration_at(&json!({"expiry": 0}), 1000), Some(0));
        assert_eq!(remaining_duration_at(&json!({}), 1000), Some(0));
        assert_eq!(remaining_duration_at(&json!({"expiry": 999}), 1000), None);
        assert_eq!(remaining_duration_at(&json!({"expiry": 1000}), 1000), None);
        assert_eq!(
            remaining_duration_at(&json!({"expiry": 1060}), 1000),
            Some(60)
        );
    }

    #[test]
    fn meta_noun_distinguishes_replace_and_add_affixes() {
        assert_eq!(meta_noun("setprefix"), Some((true, "set")));
        assert_eq!(meta_noun("setsuffix"), Some((false, "set")));
        assert_eq!(meta_noun("settempprefix"), Some((true, "settemp")));
        assert_eq!(meta_noun("settempsuffix"), Some((false, "settemp")));
        assert_eq!(meta_noun("addprefix"), Some((true, "add")));
        assert_eq!(meta_noun("addsuffix"), Some((false, "add")));
        assert_eq!(meta_noun("addtempprefix"), Some((true, "addtemp")));
        assert_eq!(meta_noun("addtempsuffix"), Some((false, "addtemp")));
    }

    #[test]
    fn detects_active_permanent_affix_in_matching_context() {
        let global = BTreeMap::new();
        let mut lobby = BTreeMap::new();
        lobby.insert("server".to_owned(), "Lobby".to_owned());

        let items = vec![
            json!({"priority": 10, "value": "[Temp]", "expiry": 1999999999}),
            json!({"priority": 20, "value": "[VIP]", "expiry": 0, "contexts": {"server": "lobby"}}),
        ];
        assert!(!has_active_permanent_affix(&items, &global));
        assert!(has_active_permanent_affix(&items, &lobby));
    }

    #[test]
    fn split_first_token_handles_unquoted_colon_nodes() {
        assert_eq!(
            split_first_token("minecraft:command.teleport true server=lobby"),
            ("minecraft:command.teleport", "true server=lobby")
        );
        assert_eq!(
            split_first_token("  rtp:admin false  "),
            ("rtp:admin", "false")
        );
        assert_eq!(
            split_first_token("pveinminer:reload"),
            ("pveinminer:reload", "")
        );
        assert_eq!(split_first_token("   "), ("", ""));
    }
}
