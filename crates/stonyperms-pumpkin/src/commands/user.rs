//! `/spb user <target> ...` routing.

use pumpkin_plugin_api::command::ConsumedArgs;

use super::args;
use super::entities;
use super::format;
use super::{Ctx, records};

/// Usage line shown by `/spb user` and `/spb user <target>` without an action.
const USAGE: &str = "&6Usage: &f/spb user <player> <info|groups|parents|perms|permission|parent|meta|prefix|suffix|add|remove|setprimary|promote|demote|clear>";

pub(crate) async fn route(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    let target = args::word(args, "target");
    // Every entity route starts with the `target` argument node.
    let Some((_, rest)) = path.split_first() else {
        context.send(USAGE);
        return;
    };
    match rest {
        ["info"] => info(context, &target).await,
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
            entities::user_parent_remove(context, &target, &args::word(args, "group"), "").await;
        }
        ["remove", "group", "rest"] => {
            let tail = args::greedy(args, "rest");
            entities::user_parent_remove(context, &target, &args::word(args, "group"), &tail).await;
        }
        ["setprimary", "group"] | ["primarygroup", "group"] => {
            entities::user_set_primary(context, &target, &args::word(args, "group")).await;
        }
        ["promote", "track"] => track_move(context, &target, "promote", args).await,
        ["demote", "track"] => track_move(context, &target, "demote", args).await,
        ["clear"] => clear(context, &target, "").await,
        ["clear", "scope"] => clear(context, &target, &args::word(args, "scope")).await,
        // The verb groups shared with `/spb group` come last so the entity-specific arms win.
        [verb, ..] if is_shared(verb) => {
            if !entities::route(context, true, &target, rest, args).await {
                context.send(USAGE);
            }
        }
        _ => context.send(USAGE),
    }
}

/// True when `verb` is one of the groups shared with `/spb group`.
fn is_shared(verb: &str) -> bool {
    matches!(
        verb,
        "permission" | "perm" | "permissions" | "parent" | "parents" | "meta" | "prefix" | "suffix"
    )
}

async fn info(context: &Ctx<'_>, target: &str) {
    match context.runtime.client().user(target).await {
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
    let client = context.runtime.client();
    let result = if direction == "promote" {
        client.promote(&id, &track, Some(&actor)).await
    } else {
        client.demote(&id, &track, Some(&actor)).await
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

async fn clear(context: &Ctx<'_>, target: &str, scope: &str) {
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
    match context
        .runtime
        .client()
        .clear_user(&id, scope, Some(&actor))
        .await
    {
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
