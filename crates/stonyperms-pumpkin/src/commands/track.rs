//! `/spb track ...` routing.

use pumpkin_plugin_api::command::ConsumedArgs;

use super::args;
use super::entities;
use super::format;
use super::{Ctx, records};

/// Usage line shown by `/spb track` and by a name without an action.
const USAGE: &str = "&6Usage: &f/spb track <list|<name> <info|create|delete|set>>";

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
        ["create", "groups"] => {
            let groups = split_groups(&args::greedy(args, "groups"));
            create(context, &name, &groups).await;
        }
        ["create"] => context.send(format_args!(
            "{}Usage: &f/spb track {name} create <group1> [group2 ...]",
            format::ERROR
        )),
        ["delete"] => delete(context, &name).await,
        ["set", "groups"] => {
            let groups = split_groups(&args::greedy(args, "groups"));
            set(context, &name, &groups).await;
        }
        ["set"] => context.send(format_args!(
            "{}Usage: &f/spb track {name} set <group1> [group2 ...]",
            format::ERROR
        )),
        _ => context.send(USAGE),
    }
}

fn split_groups(groups: &str) -> Vec<String> {
    groups
        .split_whitespace()
        .map(|group| group.to_ascii_lowercase())
        .collect()
}

async fn list(context: &Ctx<'_>) {
    match context.runtime.client().tracks().await {
        Ok(response) => {
            context.send_record(&records::track_list_lines(records::array(
                &response, "tracks",
            )));
        }
        Err(error) => context.send(format_args!(
            "{}Failed to list tracks: {error}",
            format::ERROR
        )),
    }
}

async fn info(context: &Ctx<'_>, name: &str) {
    match context.runtime.client().track(name).await {
        Ok(response) => {
            let groups = records::track_groups(&response.track);
            let chain = if groups.is_empty() {
                "(empty)".to_owned()
            } else {
                groups.join(" -> ")
            };
            context.send(format_args!(
                "{}Track '{}': {chain}",
                format::ACCENT,
                records::text(&response.track, "name")
            ));
        }
        Err(error) => context.send(format_args!(
            "{}Track lookup failed: {error}",
            format::ERROR
        )),
    }
}

async fn create(context: &Ctx<'_>, name: &str, groups: &[String]) {
    if !context.allow_write() {
        return;
    }
    if groups.is_empty() {
        context.send(format_args!(
            "{}A track needs at least one group",
            format::ERROR
        ));
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .client()
        .create_track(name, groups, Some(&actor))
        .await;
    let summary = format!("Created track '{name}'");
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
        .delete_track(name, Some(&actor))
        .await;
    let summary = format!("Deleted track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set(context: &Ctx<'_>, name: &str, groups: &[String]) {
    if !context.allow_write() {
        return;
    }
    if groups.is_empty() {
        context.send(format_args!(
            "{}A track needs at least one group",
            format::ERROR
        ));
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .client()
        .put_track(name, groups, Some(&actor))
        .await;
    let summary = format!("Updated track '{name}'");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_are_lowercased_and_split() {
        assert_eq!(
            split_groups("default  VIP"),
            vec!["default".to_owned(), "vip".to_owned()]
        );
        assert!(split_groups("   ").is_empty());
    }
}
