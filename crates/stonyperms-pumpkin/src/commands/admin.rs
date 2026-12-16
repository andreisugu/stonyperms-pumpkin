//! Diagnostics, cache control, checks, and the audit log.

use pumpkin_plugin_api::command::ConsumedArgs;

use super::args;
use super::{Ctx, records};

/// Help lines shown by `/spb` and `/spb help`.
const HELP: &[&str] = &[
    "&6StonyPerms &7(Pumpkin) &8- &f/spb <subcommand>",
    "&7status&8, &7info &8- &fconnection, revision, cache size, refresh age",
    "&7health &8- &fGET /v1/health from Gate",
    "&7refresh &8[&fplayer&8] &8- &fre-fetch evaluated snapshots",
    "&7check &8<&fplayer&8> <&fpermission&8> &8- &fauthoritative single check",
    "&7user &8<&fplayer&8> &8- &finfo|groups|parents|perms|permission|parent|meta|prefix|suffix",
    "&7user &8<&fplayer&8> &8- &fadd|remove|setprimary|promote|demote|clear",
    "&7group &8<&flist&8|&8<&fname&8>> &8- &finfo|members|create|delete|setweight|displayname",
    "&7group &8<&fname&8> &8- &fpermission|parent|meta|prefix|suffix",
    "&7track &8<&flist&8|&8<&fname&8>> &8- &finfo|create|delete|set",
    "&7log &8[&flimit&8] [&ftargetType=&8..] [&ftarget=&8..] [&factor=&8..]",
    "&7reload &8[&fremote&8] &8- &frefresh caches, or ask Gate to reload",
    "&7sync&8, &7networksync &8- &fremote reload plus local refresh",
    "&7Duration tokens&8: &f30d&8, &f12h&8, &f30d12h&8, &fpermanent &8| &7Contexts&8: &fkey=value",
];

pub(crate) fn help(context: &Ctx<'_>) {
    for line in HELP {
        context.send(line);
    }
}

pub(crate) fn status(context: &Ctx<'_>) {
    let status = context.runtime.status();
    let config = context.runtime.config();
    context.send("&6StonyPerms status");
    context.send(format_args!(
        "&7Mode: &f{:?} &8| &7Server: &f{} &8| &7API: &f{}",
        config.mode, config.server_name, config.api.base_url
    ));
    context.send(format_args!(
        "&7Revision: &f{} &8| &7Write: &f{} &8| &7Cache: &f{} snapshot(s)",
        status.revision.max(status.polled_revision),
        context.runtime.client().write_enabled(),
        status.cache_entries
    ));
    context.send(format_args!(
        "&7Refresh: &f{} &8| &7Poll: &f{}",
        age_text(status.refresh_age()),
        age_text(status.poll_age())
    ));
    context.send(format_args!(
        "&7Config: &f{}",
        context.runtime.data_folder().join("config.toml").display()
    ));
    match (status.last_error, status.last_refresh) {
        (Some(error), _) => context.send(format_args!("&cLast error: &f{error}")),
        (None, Some(_)) => context.send("&aLast refresh: ok"),
        (None, None) => context.send("&7Last refresh: &fnever"),
    }
}

pub(crate) async fn health(context: &Ctx<'_>) {
    match context.runtime.client().health().await {
        Ok(health) => context.send(format_args!(
            "&aGate health: &f{} &7schema &f{} &7revision &f{} &7write &f{} &7sse &f{}",
            health.status,
            health.schema_version,
            health.revision,
            health.write_enabled,
            health.sse_enabled
        )),
        Err(error) => context.send(format_args!("&cHealth failed: {error}")),
    }
}

fn age_text(age: Option<std::time::Duration>) -> String {
    match age {
        Some(age) => format!("{}s ago", age.as_secs()),
        None => "never".to_owned(),
    }
}

pub(crate) async fn refresh_all(context: &Ctx<'_>) {
    match context.runtime.refresh_all(context.server).await {
        Ok(count) => context.send(format_args!("&aRefreshed &f{count}&a player snapshots")),
        Err(error) => context.send(format_args!("&cRefresh failed: {error}")),
    }
}

pub(crate) async fn refresh_player(context: &Ctx<'_>, name: &str) {
    let Some(player) = context.online_player(name) else {
        context.send(format_args!("&cPlayer not found: {name}"));
        return;
    };
    match context.runtime.refresh_player(&player).await {
        Ok(()) => {
            context.runtime.update_display_name(&player);
            context.send(format_args!("&aRefreshed snapshot for &f{name}"));
        }
        Err(error) => context.send(format_args!("&cRefresh failed: {error}")),
    }
}

pub(crate) async fn check(context: &Ctx<'_>, args: &ConsumedArgs) {
    let name = args::word(args, "player");
    let permission = args::word(args, "permission");
    let Some(player) = context.online_player(&name) else {
        context.send(format_args!("&cPlayer not found: {name}"));
        return;
    };
    let contexts = context.runtime.contexts_for(&player);
    match context
        .runtime
        .check_authoritative(crate::runtime::uuid_of(&player), &permission, &contexts)
        .await
    {
        Ok(result) => context.send(format_args!(
            "&e{permission} &7= &f{} &8({})",
            result.value, result.source
        )),
        Err(error) => context.send(format_args!("&cCheck failed: {error}")),
    }
}

pub(crate) async fn reload(context: &Ctx<'_>, remote: bool) {
    if remote {
        if !context.allow_write() {
            return;
        }
        let actor = context.actor();
        match context.runtime.client().reload(Some(&actor)).await {
            Ok(response) => context.send(format_args!(
                "&aRemote StonyPerms reload triggered (revision {})",
                response.revision
            )),
            Err(error) => context.send(format_args!("&cRemote reload failed: {error}")),
        }
        return;
    }
    context.runtime.invalidate_all();
    match context.runtime.refresh_all(context.server).await {
        Ok(count) => context.send(format_args!(
            "&aStonyPerms bridge caches reloaded ({count} snapshots); config changes need a plugin reload"
        )),
        Err(error) => context.send(format_args!("&cReload failed: {error}")),
    }
}

pub(crate) async fn sync(context: &Ctx<'_>) {
    if !context.allow_write() {
        return;
    }
    let actor = context.actor();
    match context.runtime.client().reload(Some(&actor)).await {
        Ok(response) => {
            context.runtime.invalidate_all();
            match context.runtime.refresh_all(context.server).await {
                Ok(count) => context.send(format_args!(
                    "&aSynced StonyPerms proxy and local cache (revision {}, {count} snapshots)",
                    response.revision
                )),
                Err(error) => context.send(format_args!(
                    "&eGate reloaded (revision {}), but the local refresh failed: {error}",
                    response.revision
                )),
            }
        }
        Err(error) => context.send(format_args!("&cSync failed: {error}")),
    }
}

pub(crate) async fn log(context: &Ctx<'_>, filters: &str) {
    if !context.allow_write() {
        return;
    }
    let mut limit = 20usize;
    let mut query: Vec<String> = Vec::new();
    for token in filters.split_whitespace() {
        match token.split_once('=') {
            Some((key, value)) => match key.to_ascii_lowercase().as_str() {
                "type" | "targettype" => query.push(format!("targetType={}", encode(value))),
                "target" => query.push(format!("target={}", encode(value))),
                "actor" => query.push(format!("actor={}", encode(value))),
                "limit" => match value.parse::<usize>() {
                    Ok(parsed) if parsed > 0 => limit = parsed.min(1000),
                    _ => {
                        context.send(format_args!("&cInvalid log limit: {value}"));
                        return;
                    }
                },
                other => {
                    context.send(format_args!("&cUnknown log filter '{other}'"));
                    return;
                }
            },
            None => match token.parse::<usize>() {
                Ok(parsed) if parsed > 0 => limit = parsed.min(1000),
                _ => {
                    context.send(format_args!("&cInvalid log argument: {token}"));
                    return;
                }
            },
        }
    }
    let mut query_string = format!("limit={}", limit.clamp(1, 1000));
    for part in query {
        query_string.push('&');
        query_string.push_str(&part);
    }
    match context.runtime.client().logs(&query_string).await {
        Ok(response) => context.send_record(&records::log_lines(records::array(&response, "logs"))),
        Err(error) => context.send(format_args!("&cFailed to fetch logs: {error}")),
    }
}

/// Percent-encodes a query value so a filter value cannot break the query string.
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(char::from(byte));
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_query_values() {
        assert_eq!(encode("Notch"), "Notch");
        assert_eq!(encode("a b"), "a%20b");
        assert_eq!(encode("x&y=z"), "x%26y%3Dz");
    }
}
