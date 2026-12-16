//! Diagnostics, cache control, checks, and the audit log.

use std::collections::BTreeMap;

use pumpkin_plugin_api::command::ConsumedArgs;
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest, SearchHit, SearchResponse};
use uuid::Uuid;

use super::args;
use super::{Ctx, format, records};

/// Nodes this adapter answers, offered to StonyPermsWeb as editor vocabulary.
const PLUGIN_PERMISSIONS: [&str; 2] = ["stonyperms-pumpkin:admin", "stonyperms.bridge.admin"];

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
    "&7search &8<&fquery&8> [&fpage&8] &8- &ffind matching permission nodes",
    "&7editor &8- &fopen StonyPermsWeb in a browser",
    "&7applyedits &8<&fcode&8> &8- &fapply a portable sp1_/sp2_ code",
    "&7tree &8[&froot&8] &8- &fopen the permission tree viewer",
    "&7bulkupdate &8<&fall|users|groups&8> <&fupdate <field> <value>|delete&8> [&fwhere ...&8] [&f--confirm&8]",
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
    let source = if context.runtime.is_standalone() {
        config
            .storage_dir(context.runtime.data_folder())
            .display()
            .to_string()
    } else {
        config.api.base_url.clone()
    };
    context.send(format_args!(
        "&7Mode: &f{} &8| &7Server: &f{} &8| &7Source: &f{}",
        context.runtime.mode_name(),
        config.server_name,
        source
    ));
    context.send(format_args!(
        "&7Revision: &f{} &8| &7Write: &f{} &8| &7Cache: &f{} snapshot(s)",
        status.revision.max(status.polled_revision),
        context.runtime.write_enabled(),
        status.cache_entries
    ));
    if context.runtime.is_standalone() {
        context.send(format_args!(
            "&7Policy: &flocal engine &8| &7Stale grace: &fn/a"
        ));
    } else {
        context.send(format_args!(
            "&7Refresh: &f{} &8| &7Poll: &f{} &8| &7Policy: &f{}",
            age_text(status.refresh_age()),
            age_text(status.poll_age()),
            if config.bridge.fail_closed {
                "fail-closed"
            } else {
                "open"
            }
        ));
    }
    context.send(format_args!(
        "&7Config: &f{}",
        context.runtime.data_folder().join("config.toml").display()
    ));
    if context.runtime.is_standalone() {
        return;
    }
    match (status.last_error, status.last_refresh) {
        (Some(error), _) => context.send(format_args!("&cLast error: &f{error}")),
        (None, Some(_)) => context.send("&aLast refresh: ok"),
        (None, None) => context.send("&7Last refresh: &fnever"),
    }
}

pub(crate) async fn health(context: &Ctx<'_>) {
    match context.runtime.health().await {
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
    let (uuid, contexts) = match context.online_player(name) {
        Some(player) => (
            crate::runtime::uuid_of(&player),
            context.runtime.contexts_for(&player),
        ),
        None => match offline_target(context, name).await {
            Some(target) => target,
            None => return,
        },
    };
    match context.runtime.refresh_uuid(uuid, &contexts).await {
        Ok(()) => {
            if let Some(player) = context.online_player(name) {
                context.runtime.update_display_name(&player);
            }
            context.send(format_args!("&aRefreshed snapshot for &f{name}"));
        }
        Err(error) => context.send(format_args!("&cRefresh failed: {error}")),
    }
}

pub(crate) async fn check(context: &Ctx<'_>, args: &ConsumedArgs) {
    let name = args::word(args, "player");
    let permission = args::word(args, "permission");
    let (uuid, contexts) = match context.online_player(&name) {
        Some(player) => (
            crate::runtime::uuid_of(&player),
            context.runtime.contexts_for(&player),
        ),
        None => match offline_target(context, &name).await {
            Some(target) => target,
            None => return,
        },
    };
    match context
        .runtime
        .check_authoritative(uuid, &permission, &contexts)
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
        match context.runtime.reload(Some(&actor)).await {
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
    match context.runtime.reload(Some(&actor)).await {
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
    match context.runtime.logs(&query_string).await {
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

/// Resolves a player who is not online, so diagnostics match the bridge's offline checks.
///
/// A UUID is used verbatim; a name is looked up through the API. An offline target carries no
/// world, so the operator context set (`server` plus configured keys) is the one Gate evaluates.
async fn offline_target(context: &Ctx<'_>, name: &str) -> Option<(Uuid, BTreeMap<String, String>)> {
    let trimmed = name.trim();
    let uuid = match Uuid::parse_str(trimmed) {
        Ok(uuid) => uuid,
        Err(_) => match context.runtime.user_by_name(trimmed).await {
            Ok(record) => {
                let raw = records::text(&record.user, "uuid");
                match Uuid::parse_str(&raw) {
                    Ok(uuid) => uuid,
                    Err(_) => {
                        context.send(format_args!("&cPlayer not found: {trimmed}"));
                        return None;
                    }
                }
            }
            Err(error) => {
                context.send(format_args!("&cPlayer not found: {trimmed} &8({error})"));
                return None;
            }
        },
    };
    Some((uuid, context.runtime.operator_contexts()))
}

/// `/spb bulkupdate <scope> <update <field> <value>|delete> [where ...] [--confirm]`
///
/// Without `--confirm` the run is a preview: Gate reports the affected counts and nothing is
/// written. The Paper/Fabric bridge hands out a short-lived code instead of a flag; this console
/// asks for the same command again with `--confirm`, which keeps the safety property without
/// server-side pending state.
pub(crate) async fn bulk_update(context: &Ctx<'_>, raw: &str) {
    if !context.allow_write() {
        return;
    }
    const USAGE: &str = "&cUsage: /spb bulkupdate <all|users|groups> <update <permission|server|world> <value>|delete> [where <field> <==|!=|~~|!~> <pattern>...] [--confirm]";

    let tokens: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
    let confirm = tokens
        .iter()
        .any(|token| token.eq_ignore_ascii_case("--confirm"));
    let positional: Vec<&str> = tokens
        .iter()
        .filter(|token| !token.starts_with("--"))
        .map(String::as_str)
        .collect();

    let Some(scope) = positional.first().map(|token| token.to_ascii_lowercase()) else {
        context.send(USAGE);
        return;
    };
    if !matches!(scope.as_str(), "all" | "users" | "groups") {
        context.send(format_args!(
            "&cInvalid scope '{scope}'. Expected all|users|groups"
        ));
        return;
    }
    let Some(action) = positional.get(1).map(|token| token.to_ascii_lowercase()) else {
        context.send(USAGE);
        return;
    };
    if !matches!(action.as_str(), "update" | "delete") {
        context.send(format_args!(
            "&cInvalid action '{action}'. Expected update|delete"
        ));
        return;
    }

    let mut index = 2;
    let (field, value) = if action == "update" {
        let (Some(field), Some(value)) = (positional.get(index), positional.get(index + 1)) else {
            context.send(USAGE);
            return;
        };
        index += 2;
        let field = field.to_ascii_lowercase();
        if !matches!(field.as_str(), "permission" | "server" | "world") {
            context.send(format_args!(
                "&cInvalid field '{field}'. Expected permission|server|world"
            ));
            return;
        }
        if value.is_empty() {
            context.send("&cAn update needs a value (e.g. server=lobby)");
            return;
        }
        (field, (*value).to_owned())
    } else {
        (String::new(), String::new())
    };

    let mut constraints = Vec::new();
    if positional
        .get(index)
        .is_some_and(|token| token.eq_ignore_ascii_case("where"))
    {
        index += 1;
        while index < positional.len() {
            if index + 2 >= positional.len() {
                context.send("&cEach `where` clause needs a field, an operator, and a pattern");
                return;
            }
            let field = positional[index].to_ascii_lowercase();
            let operator = positional[index + 1];
            let pattern = positional[index + 2];
            if !matches!(field.as_str(), "permission" | "value" | "server" | "world") {
                context.send(format_args!(
                    "&cInvalid constraint field '{field}'. Expected permission|value|server|world"
                ));
                return;
            }
            if !matches!(operator, "==" | "!=" | "~~" | "!~") {
                context.send(format_args!(
                    "&cInvalid operator '{operator}'. Expected ==, !=, ~~, or !~"
                ));
                return;
            }
            constraints.push(BulkConstraint {
                field,
                operator: operator.to_owned(),
                pattern: pattern.to_owned(),
            });
            index += 3;
        }
    }
    if index != positional.len() {
        context.send(USAGE);
        return;
    }

    let request = BulkUpdateRequest {
        scope,
        action,
        field,
        value,
        constraints,
        dry_run: !confirm,
    };
    let actor = context.actor();
    match context.runtime.bulk_update(&request, Some(&actor)).await {
        Ok(response) => {
            let body = &response.body;
            let groups = records::number(body, "groupsChanged");
            let users = records::number(body, "usersChanged");
            let nodes = records::number(body, "nodesAffected");
            if body["dryRun"].as_bool().unwrap_or(!confirm) {
                context.send(format_args!(
                    "&6Bulk preview&7: &f{groups}&7 groups, &f{users}&7 users, &f{nodes}&7 nodes would change"
                ));
                context.send("&7Re-run the same command with &f--confirm &7to apply it.");
            } else {
                context.send(format_args!(
                    "&aBulk applied (rev #{}): &f{groups}&a groups, &f{users}&a users, &f{nodes}&a nodes",
                    response.revision
                ));
            }
        }
        Err(error) => context.send(format_args!("&cBulk update failed: {error}")),
    }
}

/// `/spb search <query> [page]`, matching the bridge's paged hit listing.
pub(crate) async fn search(context: &Ctx<'_>, raw: &str) {
    let (query, page) = split_search_args(raw);
    if query.is_empty() {
        context.send("&cUsage: /spb search <permission|group.<group>> [page]");
        return;
    }
    match context.runtime.search(&query).await {
        Ok(response) => context.send_record(&search_lines(&response, page)),
        Err(error) => context.send(format_args!("&cSearch failed: {error}")),
    }
}

/// Splits a trailing page number off a search query, as `/spb search vip fly 2` allows.
fn split_search_args(raw: &str) -> (String, usize) {
    let raw = raw.trim();
    if let Some((head, tail)) = raw.rsplit_once(' ')
        && let Ok(page) = tail.parse::<usize>()
        && page > 0
    {
        return (head.trim().to_owned(), page);
    }
    (raw.to_owned(), 1)
}

fn search_lines(response: &SearchResponse, requested: usize) -> Vec<String> {
    let hits: Vec<&SearchHit> = response
        .group_hits
        .iter()
        .chain(response.user_hits.iter())
        .collect();
    let page = format::page(requested, hits.len());
    let mut lines = vec![format!(
        "&6Search '&f{}&6' &7(Page {}/{}) &8- &f{} hits",
        response.query,
        page.number,
        page.total,
        hits.len()
    )];
    if hits.is_empty() {
        lines.push("  &7(no matching permissions or parents found)".to_owned());
        return lines;
    }
    let now = args::now_epoch_seconds();
    for hit in &hits[page.start..page.end] {
        let mut line = format!(
            "  &7{}&8:&f{} &8{} &7= &f{}{}",
            hit.target_type,
            hit.target,
            hit.node_key,
            hit.value,
            format::expiry_suffix(hit.expiry, now)
        );
        if !hit.contexts.is_empty() {
            let contexts: Vec<String> = hit
                .contexts
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            line.push_str(&format!(" &8[{}]", contexts.join(", ")));
        }
        lines.push(line);
    }
    lines
}

/// `/spb editor`, opening a StonyPermsWeb session for this sender.
pub(crate) async fn editor(context: &Ctx<'_>) {
    if !context.allow_write() {
        return;
    }
    let actor = context.actor();
    let body = serde_json::json!({
        "actor": actor,
        "commandAlias": "spb",
        "extraPermissions": PLUGIN_PERMISSIONS,
    });
    match context
        .runtime
        .create_editor_session(body, Some(&actor))
        .await
    {
        Ok(session) => {
            context.send("&6[StonyPerms] &fWeb Editor link:");
            context.send(format_args!("&b{}", session.url));
            if !session.live_save {
                context.send("&7After saving in the browser, run &f/spb applyedits <code>");
            }
        }
        Err(error) => context.send(format_args!("&cFailed to open web editor: {error}")),
    }
}

/// `/spb tree [root]`, opening the permission tree viewer.
pub(crate) async fn tree(context: &Ctx<'_>, root: &str) {
    if !context.allow_write() {
        return;
    }
    let actor = context.actor();
    let root = match root.trim() {
        "" => ".",
        given => given,
    };
    let body = serde_json::json!({
        "actor": actor,
        "commandAlias": "spb",
        "root": root,
        "extraPermissions": PLUGIN_PERMISSIONS,
    });
    match context
        .runtime
        .create_tree_session(body, Some(&actor))
        .await
    {
        Ok(session) => {
            context.send(format_args!(
                "&6[StonyPerms] &fPermission tree ({} nodes):",
                session.count
            ));
            context.send(format_args!("&b{}", session.url));
        }
        Err(error) => context.send(format_args!(
            "&cFailed to generate permission tree: {error}"
        )),
    }
}

/// `/spb applyedits <code>`, applying a portable `sp1_`/`sp2_` edit code.
pub(crate) async fn apply_edits(context: &Ctx<'_>, code: &str) {
    if !context.allow_write() {
        return;
    }
    let code = code.trim();
    if code.is_empty() {
        context.send("&cUsage: /spb applyedits <code>");
        return;
    }
    let actor = context.actor();
    match context.runtime.apply_edits(code, Some(&actor)).await {
        Ok(response) => {
            let body = &response.body;
            context.send(format_args!(
                "&aApplied web edits (rev #{}): {} groups (-{}), {} tracks (-{}), {} users (-{})",
                response.revision,
                records::number(body, "groupsUpdated"),
                records::number(body, "groupsDeleted"),
                records::number(body, "tracksUpdated"),
                records::number(body, "tracksDeleted"),
                records::number(body, "usersUpdated"),
                records::number(body, "usersDeleted"),
            ));
        }
        Err(error) => context.send(format_args!("&cFailed to apply edits: {error}")),
    }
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
