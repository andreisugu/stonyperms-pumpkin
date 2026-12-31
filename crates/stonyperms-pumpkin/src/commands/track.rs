//! `/stonyperms track ...` routing.

use pumpkin_plugin_api::command::ConsumedArgs;
use serde_json::Value;
use stonyperms_core::model::MutationResponse;

use super::admin;
use super::args;
use super::entities;
use super::format;
use super::{Ctx, records};

/// Usage line shown by `/stonyperms track` and by a name without an action.
const USAGE: &str = "&6[SP]&r &cUsage: /stonyperms track <list|<name> <info|create|delete|set|append|insert|remove|clear|rename|clone|editor>>&r";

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
        ["create"] => create(context, &name, &[]).await,
        ["create", "groups"] => {
            let groups = split_groups(&args::greedy(args, "groups"));
            create(context, &name, &groups).await;
        }
        ["delete"] => delete(context, &name).await,
        ["set", "groups"] => {
            let groups = split_groups(&args::greedy(args, "groups"));
            set(context, &name, &groups).await;
        }
        ["set"] => context.send(format_args!(
            "{}Usage: &f/stonyperms track {name} set <group1> [group2 ...]",
            format::ERROR
        )),
        ["append", "group"] | ["add", "group"] => {
            append(context, &name, &args::word(args, "group")).await;
        }
        ["insert", "group", "pos"] => {
            insert(
                context,
                &name,
                &args::word(args, "group"),
                &args::word(args, "pos"),
            )
            .await;
        }
        ["remove", "group"] => remove(context, &name, &args::word(args, "group")).await,
        ["clear"] => clear(context, &name).await,
        ["rename", "new_name"] => rename(context, &name, &args::word(args, "new_name")).await,
        ["clone", "new_name"] => clone_track(context, &name, &args::word(args, "new_name")).await,
        ["editor"] | ["ed"] => admin::editor_scoped(context, "track", &name).await,
        _ => context.send(USAGE),
    }
}

pub(crate) fn split_groups(groups: &str) -> Vec<String> {
    groups
        .split_whitespace()
        .map(|group| group.to_ascii_lowercase())
        .collect()
}

pub(crate) async fn list(context: &Ctx<'_>) {
    if !context.allow_nodes(&[
        "stonyperms.listtracks",
        "stonyperms.track",
        "stonyperms.write",
    ]) {
        return;
    }
    match context.runtime.tracks().await {
        Ok(response) => {
            let tracks = records::array(&response, "tracks");
            if context.sender.is_player() {
                track_list_interactive(context, tracks);
            } else {
                context.send_record(&records::track_list_lines(tracks));
            }
        }
        Err(error) => context.send_err("Failed to list tracks", &error),
    }
}

/// Sends the track listing with clickable track names for in-game players.
fn track_list_interactive(context: &Ctx<'_>, tracks: &[Value]) {
    context.send(format::header(&format!("Tracks ({})", tracks.len())));
    if tracks.is_empty() {
        context.send("  &7(none)&r");
    }
    for track in tracks {
        let name = records::text(track, "name");
        let groups = records::track_groups(track);
        let chain = if groups.is_empty() {
            "(empty)".to_owned()
        } else {
            groups.join(" -> ")
        };
        let button = format::ChatButton::run(
            &name,
            &format!("/stonyperms track {name} info"),
            &format!("Show track '{name}'"),
        );
        context.send_link_line("  ", &button, &format!("&7 - {chain}&r"));
    }
    context.send(format::SEPARATOR);
}

async fn info(context: &Ctx<'_>, name: &str) {
    if !context.allow_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    match context.runtime.track(name).await {
        Ok(response) => {
            let groups = records::track_groups(&response.track);
            context.send(format::header(&format!(
                "Track Info: {}",
                records::text(&response.track, "name")
            )));
            if groups.is_empty() {
                context.send("  &7(empty)&r");
            } else {
                context.send(format_args!(
                    "  &bGroups:&r &e{}&r",
                    groups.join(" &7-> &e")
                ));
            }
            context.send(format::SEPARATOR);
        }
        Err(error) => context.send_err("Track lookup failed", &error),
    }
}

pub(crate) async fn create(context: &Ctx<'_>, name: &str, groups: &[String]) {
    if !context.allow_write_nodes(&[
        "stonyperms.createtrack",
        "stonyperms.track",
        "stonyperms.write",
    ]) {
        return;
    }
    let actor = context.actor();
    let result = context
        .runtime
        .create_track(name, groups, Some(&actor))
        .await;
    let summary = format!("Created track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

pub(crate) async fn delete(context: &Ctx<'_>, name: &str) {
    if !context.allow_write_nodes(&[
        "stonyperms.deletetrack",
        "stonyperms.track",
        "stonyperms.write",
    ]) {
        return;
    }
    let actor = context.actor();
    let result = context.runtime.delete_track(name, Some(&actor)).await;
    let summary = format!("Deleted track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn set(context: &Ctx<'_>, name: &str, groups: &[String]) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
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
    let result = context.runtime.put_track(name, groups, Some(&actor)).await;
    let summary = format!("Updated track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn append(context: &Ctx<'_>, name: &str, group: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let group_lc = group.to_ascii_lowercase();
    let mut groups = match context.runtime.track(name).await {
        Ok(resp) => records::track_groups(&resp.track),
        Err(error) => {
            context.send_err("Track lookup failed", &error);
            return;
        }
    };
    if groups.iter().any(|g| g.eq_ignore_ascii_case(&group_lc)) {
        context.send(format_args!(
            "{}Group '{group_lc}' is already on track '{name}'",
            format::ERROR
        ));
        return;
    }
    groups.push(group_lc.clone());
    let actor = context.actor();
    let result = context.runtime.put_track(name, &groups, Some(&actor)).await;
    let summary = format!("Appended '{group_lc}' to track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn insert(context: &Ctx<'_>, name: &str, group: &str, pos_raw: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let Ok(pos) = pos_raw.parse::<usize>() else {
        context.send(format_args!(
            "{}Position must be a 1-based integer",
            format::ERROR
        ));
        return;
    };
    if pos < 1 {
        context.send(format_args!("{}Position must be >= 1", format::ERROR));
        return;
    }
    let group_lc = group.to_ascii_lowercase();
    let mut groups = match context.runtime.track(name).await {
        Ok(resp) => records::track_groups(&resp.track),
        Err(error) => {
            context.send_err("Track lookup failed", &error);
            return;
        }
    };
    if groups.iter().any(|g| g.eq_ignore_ascii_case(&group_lc)) {
        context.send(format_args!(
            "{}Group '{group_lc}' is already on track '{name}'",
            format::ERROR
        ));
        return;
    }
    let idx = (pos - 1).min(groups.len());
    groups.insert(idx, group_lc.clone());
    let actor = context.actor();
    let result = context.runtime.put_track(name, &groups, Some(&actor)).await;
    let summary = format!("Inserted '{group_lc}' into track '{name}' at #{pos}");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn remove(context: &Ctx<'_>, name: &str, group: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let group_lc = group.to_ascii_lowercase();
    let mut groups = match context.runtime.track(name).await {
        Ok(resp) => records::track_groups(&resp.track),
        Err(error) => {
            context.send_err("Track lookup failed", &error);
            return;
        }
    };
    let before = groups.len();
    groups.retain(|g| !g.eq_ignore_ascii_case(&group_lc));
    if groups.len() == before {
        context.send(format_args!(
            "{}Group '{group_lc}' is not on track '{name}'",
            format::ERROR
        ));
        return;
    }
    let actor = context.actor();
    let result = context.runtime.put_track(name, &groups, Some(&actor)).await;
    let summary = format!("Removed '{group_lc}' from track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn clear(context: &Ctx<'_>, name: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let actor = context.actor();
    let result = context.runtime.put_track(name, &[], Some(&actor)).await;
    let summary = format!("Cleared track '{name}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn clone_track(context: &Ctx<'_>, name: &str, new_name: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let dest = new_name.to_ascii_lowercase();
    let groups = match context.runtime.track(name).await {
        Ok(resp) => records::track_groups(&resp.track),
        Err(error) => {
            context.send_err("Track lookup failed", &error);
            return;
        }
    };
    let actor = context.actor();
    let result = context
        .runtime
        .create_track(&dest, &groups, Some(&actor))
        .await;
    let summary = format!("Cloned track '{name}' to '{dest}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
}

async fn rename(context: &Ctx<'_>, name: &str, new_name: &str) {
    if !context.allow_write_nodes(&["stonyperms.track", "stonyperms.write"]) {
        return;
    }
    let dest = new_name.to_ascii_lowercase();
    let actor = context.actor();
    let result = context
        .runtime
        .rename_track(name, &dest, Some(&actor))
        .await;
    let summary = format!("Renamed track '{name}' to '{dest}'");
    if report(context, &summary, result) {
        entities::after_global_write(context).await;
    }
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
    fn groups_are_lowercased_and_split() {
        assert_eq!(
            split_groups("default  VIP"),
            vec!["default".to_owned(), "vip".to_owned()]
        );
        assert!(split_groups("   ").is_empty());
    }
}
