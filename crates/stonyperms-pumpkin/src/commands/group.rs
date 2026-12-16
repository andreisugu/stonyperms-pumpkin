//! `/spb group ...` routing.

use pumpkin_plugin_api::command::ConsumedArgs;

use super::args;
use super::entities;
use super::format;
use super::{Ctx, records};

/// Usage line shown by `/spb group` and by a name without an action.
const USAGE: &str = "&6Usage: &f/spb group <list|<name> <info|members|create|delete|setweight|displayname|permission|parent|meta|prefix|suffix>>";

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
        ["members"] => members(context, &name).await,
        ["create"] => create(context, &name, "", "").await,
        ["create", "weight"] => create(context, &name, &args::word(args, "weight"), "").await,
        ["create", "weight", "rest"] => {
            let weight = args::word(args, "weight");
            let rest = args::greedy(args, "rest");
            create(context, &name, &weight, &rest).await;
        }
        ["delete"] => delete(context, &name).await,
        ["setweight", "weight"] => set_weight(context, &name, &args::word(args, "weight")).await,
        ["displayname", "value"] | ["setdisplayname", "value"] => {
            set_display_name(context, &name, &args::greedy(args, "value")).await;
        }
        // The verb groups shared with `/spb user` come last so the group-specific arms win.
        [verb, ..] if is_shared(verb) => {
            if !entities::route(context, false, &name, path, args).await {
                context.send(USAGE);
            }
        }
        _ => context.send(USAGE),
    }
}

/// True when `verb` is one of the groups shared with `/spb user`.
fn is_shared(verb: &str) -> bool {
    matches!(
        verb,
        "permission" | "perm" | "permissions" | "parent" | "parents" | "meta" | "prefix" | "suffix"
    )
}

async fn list(context: &Ctx<'_>) {
    match context.runtime.client().groups().await {
        Ok(response) => {
            context.send_record(&records::group_list_lines(records::array(
                &response, "groups",
            )));
        }
        Err(error) => context.send(format_args!(
            "{}Failed to list groups: {error}",
            format::ERROR
        )),
    }
}

async fn info(context: &Ctx<'_>, name: &str) {
    match context.runtime.client().group(name).await {
        Ok(response) => context.send_record(&records::group_lines(&response.group)),
        Err(error) => context.send(format_args!(
            "{}Group lookup failed: {error}",
            format::ERROR
        )),
    }
}

async fn members(context: &Ctx<'_>, name: &str) {
    match context.runtime.client().group_members(name).await {
        Ok(response) => context.send_record(&records::member_lines(
            name,
            records::array(&response, "members"),
        )),
        Err(error) => context.send(format_args!(
            "{}Group members lookup failed: {error}",
            format::ERROR
        )),
    }
}

async fn create(context: &Ctx<'_>, name: &str, weight: &str, display_name: &str) {
    if !context.allow_write() {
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
        .client()
        .create_group(name, weight, display_name.trim(), Some(&actor))
        .await;
    let summary = format!("Created group '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn delete(context: &Ctx<'_>, name: &str) {
    if !context.allow_write() {
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .client()
        .delete_group(name, Some(&actor))
        .await;
    let summary = format!("Deleted group '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set_weight(context: &Ctx<'_>, name: &str, weight: &str) {
    if !context.allow_write() {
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
        .client()
        .patch_group(name, Some(weight), None, Some(&actor))
        .await;
    let summary = format!("Updated weight for '{name}' to {weight}");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set_display_name(context: &Ctx<'_>, name: &str, display_name: &str) {
    if !context.allow_write() {
        return;
    }
    if display_name.trim().is_empty() {
        context.send(format_args!("{}A display name is required", format::ERROR));
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .client()
        .patch_group(name, None, Some(display_name), Some(&actor))
        .await;
    let summary = format!("Updated displayName for '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

fn report(
    context: &Ctx<'_>,
    summary: &str,
    result: stonyperms_core::Result<stonyperms_core::api::WriteResponse>,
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
            context.send(format_args!("{}Operation failed: {error}", format::ERROR));
            false
        }
    }
}
