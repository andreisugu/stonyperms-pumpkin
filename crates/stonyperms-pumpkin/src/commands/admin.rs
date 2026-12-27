//! Diagnostics, cache control, checks, and the audit log.

use std::collections::BTreeMap;
use std::path::Path;

use pumpkin_plugin_api::command::ConsumedArgs;
use stonyperms_core::local::bundle;
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest, SearchHit, SearchResponse};
use uuid::Uuid;

use super::args;
use super::{Ctx, format, records};

/// Nodes this adapter answers, offered to StonyPermsWeb as editor vocabulary.
const PLUGIN_PERMISSIONS: [&str; 1] = ["stonyperms-pumpkin:admin"];

/// Help lines shown by `/stonyperms` and `/stonyperms help`.
const HELP: &[&str] = &[
    "&6StonyPerms &7(Pumpkin) &8- &f/stonyperms <subcommand>",
    "&7info&8, &7status &8- &fconnection, revision, cache size, refresh age",
    "&7sync&8, &7networksync&8, &7reload&8, &7reloadconfig &8- &frefresh caches or reload storage",
    "&7check &8<&fplayer&8> <&fpermission&8> &8- &fauthoritative single check",
    "&7search &8<&fquery&8> [&fpage&8] &8- &ffind matching permission nodes",
    "&7creategroup &8<&fname&8> [&fweight&8] [&fdisplay&8] &8| &7deletegroup &8<&fname&8> &8| &7listgroups",
    "&7createtrack &8<&fname&8> &8| &7deletetrack &8<&fname&8> &8| &7listtracks",
    "&7user &8<&fplayer&8> &8- &finfo|permission|parent|meta|promote|demote|showtracks|clone|clear|editor",
    "&7group &8<&fname&8> &8- &finfo|listmembers|showtracks|setweight|setdisplayname|rename|clone|clear|permission|parent|meta|editor",
    "&7track &8<&fname&8> &8- &finfo|append|insert|remove|clear|rename|clone|editor",
    "&7log &8<&frecent|search|userhistory|grouphistory|trackhistory|notify&8> ...",
    "&7editor &8[&ffilter&8] &8| &7applyedits &8<&fcode|file <name>&8> &8- &fStonyPermsWeb live or portable session",
    "&7tree &8[&froot&8] [&fplayer&8] &8- &fopen the permission tree viewer",
    "&7bulkupdate &8<&fall|users|groups&8> <&fupdate <field> <value>|delete&8> [&fwhere ...&8] [&f--confirm&8]",
    "&7verbose &8<&fon|off|record|paste|show|clear&8> &8- &fwhy a node resolved the way it did",
    "&7export &8[&fname&8] &8| &7import &8[&fluckperms&8] <&fname&8> [&f--replace&8] &8- &fbackup, restore, or LuckPerms import",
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
            .storage_source(context.runtime.data_folder())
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
        if config.api.sse_enabled {
            context.send(format_args!(
                "&7Events: &f{} &8| &7Last event: &f{} &8| &7Interval: &f{}s",
                status.events_received,
                age_text(status.event_age()),
                config.api.sse_poll_seconds.max(1)
            ));
        }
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
    if !context.allow_read() {
        return;
    }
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
    if !context.allow_read() {
        return;
    }
    if context.runtime.is_standalone() {
        match context.runtime.refresh_all(context.server).await {
            Ok(count) => context.send(format_args!(
                "&aStandalone mode evaluates the local store live; refreshed display names for &f{count}&a online player(s). Use &f/stonyperms reload&a to re-read storage."
            )),
            Err(error) => context.send(format_args!("&cRefresh failed: {error}")),
        }
        return;
    }
    match context.runtime.refresh_all(context.server).await {
        Ok(count) => context.send(format_args!("&aRefreshed &f{count}&a player snapshots")),
        Err(error) => context.send(format_args!("&cRefresh failed: {error}")),
    }
}

pub(crate) async fn refresh_player(context: &Ctx<'_>, name: &str) {
    if !context.allow_read() {
        return;
    }
    if context.runtime.is_standalone() {
        if let Some(player) = context.online_player(name) {
            context.runtime.update_display_name(&player);
        }
        context.send(format_args!(
            "&7Standalone mode evaluates the local store live; no snapshot refresh is needed for &f{name}&7. Use &f/stonyperms reload&7 to re-read storage."
        ));
        return;
    }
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
    if !context.allow_read() {
        return;
    }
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

pub(crate) async fn reload(context: &Ctx<'_>, remote: bool, reload_config: bool) {
    if !context.allow_admin() {
        return;
    }
    if context.runtime.is_standalone() {
        let actor = context.actor();
        match context.runtime.reload(Some(&actor)).await {
            Ok(response) => {
                let _ = context.runtime.refresh_all(context.server).await;
                if reload_config {
                    match context.runtime.reload_standalone_config() {
                        Ok(summary) => {
                            let mut notes = Vec::new();
                            if summary.web_base_url_changed {
                                notes.push("web_base_url updated".to_owned());
                            }
                            if summary.web_paste_url_changed {
                                notes.push("web_paste_url updated".to_owned());
                            }
                            let url_note = if notes.is_empty() {
                                "web URLs unchanged".to_owned()
                            } else {
                                notes.join(", ")
                            };
                            context.send(format_args!(
                                "&aReloaded StonyPerms standalone storage (revision {}) and config ({url_note})",
                                response.revision
                            ));
                            if !summary.restart_required_fields.is_empty() {
                                context.send(format_args!(
                                    "&eNote: changes to {} still require a plugin restart.",
                                    summary.restart_required_fields.join(", ")
                                ));
                            }
                        }
                        Err(error) => {
                            context.send(format_args!(
                                "&eReloaded standalone storage (revision {}), but config reload failed (keeping previous web URLs): {error}",
                                response.revision
                            ));
                        }
                    }
                } else {
                    context.send(format_args!(
                        "&aReloaded StonyPerms standalone storage from disk (revision {}); use /stonyperms reloadconfig for web URL changes",
                        response.revision
                    ));
                }
            }
            Err(error) => context.send(format_args!("&cReload failed: {error}")),
        }
        return;
    }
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
    if !context.allow_admin() || !context.allow_write() {
        return;
    }
    let actor = context.actor();
    if context.runtime.is_standalone() {
        match context.runtime.reload(Some(&actor)).await {
            Ok(response) => {
                let _ = context.runtime.refresh_all(context.server).await;
                context.send(format_args!(
                    "&aReloaded StonyPerms standalone storage from disk (revision {})",
                    response.revision
                ));
            }
            Err(error) => context.send(format_args!("&cSync failed: {error}")),
        }
        return;
    }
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
    if !context.allow_admin() {
        return;
    }
    let mut limit = 20usize;
    let mut query: Vec<String> = Vec::new();
    let mut search_term: Option<String> = None;
    let tokens: Vec<&str> = filters.split_whitespace().collect();
    match tokens
        .first()
        .map(|tok| tok.to_ascii_lowercase())
        .as_deref()
    {
        Some("recent") => {
            if let Some(raw) = tokens.get(1)
                && let Ok(parsed) = raw.parse::<usize>()
                && parsed > 0
            {
                limit = parsed.min(1000);
            }
        }
        Some("search") => {
            let Some(term) = tokens.get(1) else {
                context.send("&cUsage: /stonyperms log search <query> [limit]");
                return;
            };
            search_term = Some(term.to_ascii_lowercase());
            if let Some(raw) = tokens.get(2)
                && let Ok(parsed) = raw.parse::<usize>()
                && parsed > 0
            {
                limit = parsed.min(1000);
            }
        }
        Some("userhistory" | "user") => {
            let Some(target) = tokens.get(1) else {
                context.send("&cUsage: /stonyperms log userhistory <user> [limit]");
                return;
            };
            query.push("targetType=user".to_owned());
            query.push(format!("target={}", encode(target)));
            if let Some(raw) = tokens.get(2)
                && let Ok(parsed) = raw.parse::<usize>()
                && parsed > 0
            {
                limit = parsed.min(1000);
            }
        }
        Some("grouphistory" | "group") => {
            let Some(target) = tokens.get(1) else {
                context.send("&cUsage: /stonyperms log grouphistory <group> [limit]");
                return;
            };
            query.push("targetType=group".to_owned());
            query.push(format!("target={}", encode(target)));
            if let Some(raw) = tokens.get(2)
                && let Ok(parsed) = raw.parse::<usize>()
                && parsed > 0
            {
                limit = parsed.min(1000);
            }
        }
        Some("trackhistory" | "track") => {
            let Some(target) = tokens.get(1) else {
                context.send("&cUsage: /stonyperms log trackhistory <track> [limit]");
                return;
            };
            query.push("targetType=track".to_owned());
            query.push(format!("target={}", encode(target)));
            if let Some(raw) = tokens.get(2)
                && let Ok(parsed) = raw.parse::<usize>()
                && parsed > 0
            {
                limit = parsed.min(1000);
            }
        }
        Some("notify") => {
            let mode = tokens.get(1).copied().unwrap_or("status");
            context.send(format_args!("&aAudit log notify acknowledged ({mode})."));
            return;
        }
        _ => {
            for token in &tokens {
                match token.split_once('=') {
                    Some((key, value)) => match key.to_ascii_lowercase().as_str() {
                        "type" | "targettype" => {
                            query.push(format!("targetType={}", encode(value)))
                        }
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
        }
    }
    let fetch_limit = if search_term.is_some() {
        (limit.saturating_mul(5)).clamp(200, 1000)
    } else {
        limit.clamp(1, 1000)
    };
    let mut query_string = format!("limit={fetch_limit}");
    for part in query {
        query_string.push('&');
        query_string.push_str(&part);
    }
    match context.runtime.logs(&query_string).await {
        Ok(response) => {
            let all = records::array(&response, "logs");
            if let Some(needle) = search_term {
                let filtered: Vec<serde_json::Value> = all
                    .iter()
                    .filter(|entry| {
                        let blob = format!(
                            "{} {} {} {}",
                            records::text(entry, "actor"),
                            records::text(entry, "targetType"),
                            records::text(entry, "target"),
                            records::text(entry, "action")
                        )
                        .to_ascii_lowercase();
                        blob.contains(&needle)
                    })
                    .take(limit)
                    .cloned()
                    .collect();
                context.send_record(&records::log_lines(&filtered));
            } else {
                context.send_record(&records::log_lines(all));
            }
        }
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

/// Directory under the plugin data folder where `/stonyperms export` writes bundles.
fn exports_dir(context: &Ctx<'_>) -> std::path::PathBuf {
    context.runtime.data_folder().join("exports")
}

/// The file name shown back to the sender, matching the `filepath.Base` Gate prints.
fn file_label(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Splits `/stonyperms import [luckperms] <name> [--replace]` into (filename, replace, force_luckperms).
///
/// `--replace` deletes whatever the bundle does not carry, exactly like `/sp import
/// <filename> --replace`; without it the bundle merges over the store.
fn split_import_args(raw: &str) -> (String, bool, bool) {
    let mut name = String::new();
    let mut replace = false;
    let mut force_luckperms = false;
    for token in raw.split_whitespace() {
        if token.eq_ignore_ascii_case("--replace") {
            replace = true;
        } else if name.is_empty()
            && !force_luckperms
            && (token.eq_ignore_ascii_case("luckperms") || token.eq_ignore_ascii_case("lp"))
        {
            force_luckperms = true;
        } else if name.is_empty() {
            name = token.to_owned();
        }
    }
    (name, replace, force_luckperms)
}

/// `/stonyperms export [name]` — writes the local store in Gate's export bundle format.
///
/// The file lands in `exports/` under the plugin data folder. `name` follows Gate's rules —
/// a bare file name, with `.json` appended unless it already ends in `.json` or `.gz` — and
/// defaults to a timestamped name, which Gate requires explicitly instead.
pub(crate) fn export(context: &Ctx<'_>, name: &str) {
    if !context.allow_admin() {
        return;
    }
    if !context.runtime.is_standalone() {
        context.send("&cExport needs a local store; bridge mode keeps its data on Gate.");
        return;
    }
    let requested = name.trim();
    let target = if requested.is_empty() {
        format!("export-{}.json", args::now_epoch_seconds())
    } else {
        requested.to_owned()
    };
    let actor = context.actor();
    let bundle = match context.runtime.export_bundle(Some(&actor)) {
        Ok(bundle) => bundle,
        Err(error) => {
            context.send(format_args!("&cExport failed: {error}"));
            return;
        }
    };
    let path = match bundle::write_export(&exports_dir(context), &target, &bundle) {
        Ok(path) => path,
        Err(error) => {
            context.send(format_args!("&cExport failed: {error}"));
            return;
        }
    };
    let (groups, tracks, users) = bundle.counts();
    context.send(format_args!(
        "&aExported &f{groups}&a groups, &f{tracks}&a tracks, &f{users}&a users to &f{}",
        file_label(&path)
    ));
}

/// `/stonyperms import <name> [--replace]` — loads a bundle into the local store.
pub(crate) fn import(context: &Ctx<'_>, raw: &str) {
    if !context.allow_admin() || !context.allow_write() {
        return;
    }
    if !context.runtime.is_standalone() {
        context.send("&cImport needs a local store; bridge mode keeps its data on Gate.");
        return;
    }
    let (name, replace, force_luckperms) = split_import_args(raw);
    if name.is_empty() {
        context.send(
            "&cUsage: /stonyperms import [luckperms] <name> [--replace] (a file in the exports folder)",
        );
        return;
    }
    let loaded = if force_luckperms {
        bundle::read_luckperms_export(&exports_dir(context), &name)
    } else {
        bundle::read_export(&exports_dir(context), &name)
    };
    let (path, bundle) = match loaded {
        Ok(found) => found,
        Err(error) => {
            context.send(format_args!("&cImport failed: {error}"));
            return;
        }
    };
    let actor = context.actor();
    match context.runtime.import_bundle(&bundle, replace, Some(&actor)) {
        Ok(summary) => context.send(format_args!(
            "&aImported &f{}&a groups, &f{}&a tracks, &f{}&a users from &f{}&8 (replace={}, rev {})",
            summary.groups,
            summary.tracks,
            summary.users,
            file_label(&path),
            summary.replaced,
            summary.revision
        )),
        Err(error) => context.send(format_args!("&cImport failed: {error}")),
    }
}

/// `/stonyperms verbose [record|stop|paste|show [n]|clear]`
///
/// A local ring buffer of resolved decisions. Turn recording on, exercise the server,
/// then either inspect recent checks inline (`show`) or stop recording and export a
/// StonyPermsWeb viewer link (`paste`), preferring the `SP1E` paste relay when enabled.
pub(crate) async fn verbose(context: &Ctx<'_>, raw: &str) {
    if !context.allow_read() {
        return;
    }
    let usage = "&cUsage: /stonyperms verbose [record|stop|paste|show [n]|clear]";
    let mut tokens = raw.split_whitespace();
    let action = tokens.next().unwrap_or("show").to_ascii_lowercase();
    match action.as_str() {
        "record" | "on" | "start" => {
            context.runtime.start_verbose();
            context.send(
                "&aRecording permission decisions. Run &f/stonyperms verbose paste &aor &fstop &ato finish.",
            );
        }
        "stop" | "off" => {
            let held = context.runtime.stop_verbose();
            context.send(format_args!(
                "&7Recording stopped; &f{held} &7decision(s) held. Run &f/stonyperms verbose paste &7or &fshow&7."
            ));
        }
        "paste" | "upload" => {
            let actor = context.actor();
            let alias = if context.runtime.is_standalone() {
                "sp"
            } else {
                "stonyperms"
            };
            match context.runtime.verbose_paste_url(&actor, alias).await {
                Ok(Some((url, count))) => {
                    let prefix = format!("&6[StonyPerms] &fVerbose viewer ({count} checks):");
                    context.send_url(
                        &prefix,
                        "Open Verbose Viewer",
                        &url,
                        "Click to open recorded checks in StonyPermsWeb",
                    );
                }
                Ok(None) => {
                    context
                        .send("&7Nothing recorded yet. Start with &f/stonyperms verbose record&7.");
                }
                Err(error) => {
                    context.send(format_args!(
                        "&cFailed to build verbose viewer link: {error}"
                    ));
                }
            }
        }
        "clear" => {
            context.runtime.clear_verbose();
            context.send("&7Cleared the verbose buffer.");
        }
        "show" | "list" => {
            let limit = tokens
                .next()
                .and_then(|token| token.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            let entries = context.runtime.verbose_entries(limit);
            if entries.is_empty() {
                context.send("&7Nothing recorded yet. Start with &f/stonyperms verbose record&7.");
                return;
            }
            let mut lines = vec![format!("&6Verbose ({} recent):", entries.len())];
            for entry in entries {
                let contexts: Vec<String> = entry
                    .contexts
                    .iter()
                    .map(|(key, value)| format!("{key}={value}"))
                    .collect();
                let suffix = if contexts.is_empty() {
                    String::new()
                } else {
                    format!(" &8[{}]", contexts.join(", "))
                };
                lines.push(format!(
                    "  &7{} &8{} &f{} &8= &f{}{suffix} &8({})",
                    clock(entry.at),
                    &entry.uuid.to_string()[..8],
                    entry.permission,
                    entry.value.wire(),
                    entry.source
                ));
            }
            context.send_record(&lines);
        }
        _ => context.send(usage),
    }
}

/// `HH:MM:SS` in UTC for a Unix timestamp, without pulling in a formatter.
fn clock(at: i64) -> String {
    let secs = at.rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

const BULK_USAGE: &str = "&cUsage: /stonyperms bulkupdate <all|users|groups> <update <permission|server|world> <value>|delete> [where] [<field> <==|!=|~~|!~> <pattern>...] [--confirm] | confirm <code>";

/// Parses the non-confirm form of `/stonyperms bulkupdate`, accepting an optional `where` keyword.
fn parse_bulk_args(raw: &str) -> Result<BulkUpdateRequest, String> {
    let tokens = stonyperms_core::command_args::normalize_quoted_args(raw);
    let confirm = tokens
        .iter()
        .any(|token| token.eq_ignore_ascii_case("--confirm"));
    let positional: Vec<&str> = tokens
        .iter()
        .filter(|token| !token.starts_with("--"))
        .map(String::as_str)
        .collect();

    let Some(scope) = positional.first().map(|token| token.to_ascii_lowercase()) else {
        return Err(BULK_USAGE.to_owned());
    };
    if !matches!(scope.as_str(), "all" | "users" | "groups") {
        return Err(format!(
            "&cInvalid scope '{scope}'. Expected all|users|groups"
        ));
    }
    let Some(action) = positional.get(1).map(|token| token.to_ascii_lowercase()) else {
        return Err(BULK_USAGE.to_owned());
    };
    if !matches!(action.as_str(), "update" | "delete") {
        return Err(format!(
            "&cInvalid action '{action}'. Expected update|delete"
        ));
    }

    let mut index = 2;
    let (field, value) = if action == "update" {
        let (Some(field), Some(value)) = (positional.get(index), positional.get(index + 1)) else {
            return Err(BULK_USAGE.to_owned());
        };
        index += 2;
        let field = field.to_ascii_lowercase();
        if !matches!(field.as_str(), "permission" | "server" | "world") {
            return Err(format!(
                "&cInvalid field '{field}'. Expected permission|server|world"
            ));
        }
        if value.is_empty() {
            return Err("&cAn update needs a value (e.g. server=lobby)".to_owned());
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
    }
    while index < positional.len() {
        if index + 2 >= positional.len() {
            return Err(
                "&cEach `where` clause needs a field, an operator, and a pattern".to_owned(),
            );
        }
        let field = positional[index].to_ascii_lowercase();
        let operator = positional[index + 1];
        let pattern = positional[index + 2];
        if !matches!(field.as_str(), "permission" | "value" | "server" | "world") {
            return Err(format!(
                "&cInvalid constraint field '{field}'. Expected permission|value|server|world"
            ));
        }
        if !matches!(operator, "==" | "!=" | "~~" | "!~") {
            return Err(format!(
                "&cInvalid operator '{operator}'. Expected ==, !=, ~~, or !~"
            ));
        }
        constraints.push(BulkConstraint {
            field,
            operator: operator.to_owned(),
            pattern: pattern.to_owned(),
        });
        index += 3;
    }

    Ok(BulkUpdateRequest {
        scope,
        action,
        field,
        value,
        constraints,
        dry_run: !confirm,
    })
}

/// `/stonyperms bulkupdate <scope> <update <field> <value>|delete> [where] [...] [--confirm]`
/// or `/stonyperms bulkupdate confirm <code>`.
///
/// Without `--confirm` the run is a preview: Gate/local storage reports the affected counts and
/// caches a short-lived (60s), actor-bound, one-time confirmation code for `bulkupdate confirm <code>`.
pub(crate) async fn bulk_update(context: &Ctx<'_>, raw: &str) {
    if !context.allow_write() {
        return;
    }

    let tokens = stonyperms_core::command_args::normalize_quoted_args(raw);
    let actor = context.actor();
    if tokens
        .first()
        .is_some_and(|token| token.eq_ignore_ascii_case("confirm"))
    {
        let Some(code) = tokens.get(1) else {
            context.send("&cUsage: /stonyperms bulkupdate confirm <code>");
            return;
        };
        let request = match context.runtime.take_pending_bulk(&actor, code) {
            Ok(mut req) => {
                req.dry_run = false;
                req
            }
            Err(reason) => {
                context.send(format_args!("&cBulk confirm failed: {reason}"));
                return;
            }
        };
        match context.runtime.bulk_update(&request, Some(&actor)).await {
            Ok(response) => {
                let body = &response.body;
                let groups = records::number(body, "groupsChanged");
                let users = records::number(body, "usersChanged");
                let nodes = records::number(body, "nodesAffected");
                context.send(format_args!(
                    "&aBulk applied (rev #{}): &f{groups}&a groups, &f{users}&a users, &f{nodes}&a nodes",
                    response.revision
                ));
            }
            Err(error) => context.send(format_args!("&cBulk update failed: {error}")),
        }
        return;
    }

    let request = match parse_bulk_args(raw) {
        Ok(request) => request,
        Err(message) => {
            context.send(message);
            return;
        }
    };
    let confirm = !request.dry_run;
    match context.runtime.bulk_update(&request, Some(&actor)).await {
        Ok(response) => {
            let body = &response.body;
            let groups = records::number(body, "groupsChanged");
            let users = records::number(body, "usersChanged");
            let nodes = records::number(body, "nodesAffected");
            if body["dryRun"].as_bool().unwrap_or(!confirm) {
                let code = context.runtime.store_pending_bulk(&actor, request);
                context.send(format_args!(
                    "&6Bulk preview&7: &f{groups}&7 groups, &f{users}&7 users, &f{nodes}&7 nodes would change"
                ));
                context.send(format_args!(
                    "&7Run &f/stonyperms bulkupdate confirm {code} &7within 60s (or re-run with &f--confirm&7) to apply."
                ));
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

/// `/stonyperms search <query> [page]`, matching the bridge's paged hit listing.
pub(crate) async fn search(context: &Ctx<'_>, raw: &str) {
    if !context.allow_read() {
        return;
    }
    let (query, page) = split_search_args(raw);
    if query.is_empty() {
        context.send("&cUsage: /stonyperms search <permission|group.<group>> [page]");
        return;
    }
    match context.runtime.search(&query).await {
        Ok(response) => context.send_record(&search_lines(&response, page)),
        Err(error) => context.send(format_args!("&cSearch failed: {error}")),
    }
}

/// Splits a trailing page number off a search query, as `/stonyperms search vip fly 2` allows.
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

/// `/stonyperms editor`, opening a StonyPermsWeb session for this sender.
pub(crate) async fn editor(context: &Ctx<'_>) {
    editor_scoped(context, "all", "").await;
}

/// Opens a StonyPermsWeb session scoped to `target_type` (`all`, `user`, `group`, `track`).
pub(crate) async fn editor_scoped(context: &Ctx<'_>, target_type: &str, target: &str) {
    if !context.allow_write() {
        return;
    }
    let actor = context.actor();
    let mut body = serde_json::json!({
        "actor": actor,
        "commandAlias": "stonyperms",
        "targetType": target_type,
        "extraPermissions": PLUGIN_PERMISSIONS,
    });
    if !target.is_empty()
        && let Some(obj) = body.as_object_mut()
    {
        obj.insert(
            "target".to_owned(),
            serde_json::Value::String(target.to_owned()),
        );
    }
    match context
        .runtime
        .create_editor_session(body, Some(&actor))
        .await
    {
        Ok(session) => {
            context.send_url(
                "&6[StonyPerms] &fWeb Editor:",
                "Open Web Editor",
                &session.url,
                "Click to open StonyPermsWeb in your browser",
            );
            if !session.live_save {
                context.send("&7After saving in the browser, run &f/stonyperms applyedits <code>");
            }
        }
        Err(error) => context.send(format_args!("&cFailed to open web editor: {error}")),
    }
}

/// `/stonyperms tree [root] [player]`, opening the permission tree viewer.
pub(crate) async fn tree(context: &Ctx<'_>, raw: &str) {
    if !context.allow_read() {
        return;
    }
    let actor = context.actor();
    let mut parts = raw.split_whitespace();
    let root = parts.next().unwrap_or(".");
    let player = parts.next().unwrap_or("");

    let mut body = serde_json::json!({
        "actor": actor,
        "commandAlias": "stonyperms",
        "root": root,
        "extraPermissions": PLUGIN_PERMISSIONS,
    });
    if !player.is_empty() {
        body["player"] = serde_json::Value::String(player.to_owned());
        let contexts = match context.online_player(player) {
            Some(online) => context.runtime.contexts_for(&online),
            None => context.runtime.operator_contexts(),
        };
        if !contexts.is_empty() {
            body["contexts"] = serde_json::json!(contexts);
        }
    }
    match context
        .runtime
        .create_tree_session(body, Some(&actor))
        .await
    {
        Ok(session) => {
            let prefix = if player.is_empty() {
                format!(
                    "&6[StonyPerms] &fPermission tree ({} nodes):",
                    session.count
                )
            } else {
                format!(
                    "&6[StonyPerms] &fPermission tree for &e{player}&f ({} nodes):",
                    session.count
                )
            };
            context.send_url(
                &prefix,
                "Open Permission Tree",
                &session.url,
                "Click to open Permission Tree Viewer",
            );
        }
        Err(error) => context.send(format_args!(
            "&cFailed to generate permission tree: {error}"
        )),
    }
}

/// `/stonyperms applyedits <code|file <name>>`, applying a portable `sp1_`/`sp2_` edit code.
pub(crate) async fn apply_edits(context: &Ctx<'_>, code: &str) {
    if !context.allow_write() {
        return;
    }
    let raw = code.trim();
    if raw.is_empty() {
        context.send("&cUsage: /stonyperms applyedits <code|file <name>>");
        return;
    }
    let mut parts = raw.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let code = if first.eq_ignore_ascii_case("file") {
        if rest.is_empty() {
            context.send("&cUsage: /stonyperms applyedits file <name>");
            return;
        }
        match read_spedit_file(context.runtime.data_folder(), rest) {
            Ok(code) => code,
            Err(error) => {
                context.send(format_args!("&cFailed to apply edits: {error}"));
                return;
            }
        }
    } else {
        raw.to_owned()
    };
    if code.is_empty() {
        context.send("&cThe .spedit file is empty");
        return;
    }
    let actor = context.actor();
    match context.runtime.apply_edits(&code, Some(&actor)).await {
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

/// Largest `.spedit` file accepted, matching Gate's portable-code bound.
const MAX_SPEDIT_BYTES: u64 = 2 * 64 * 1024;

/// Reads a `.spedit` code from `<data_folder>/imports/<name>`.
fn read_spedit_file(data_folder: &Path, raw_name: &str) -> Result<String, String> {
    let raw = raw_name.trim();
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw.bytes().any(|byte| byte < 0x20 || byte == 0x7f)
    {
        return Err("invalid .spedit file name".to_owned());
    }
    let clean = if raw.to_ascii_lowercase().ends_with(".spedit") {
        raw.to_owned()
    } else {
        format!("{raw}.spedit")
    };
    let imports_dir = data_folder.join("imports");
    let canonical_dir = std::fs::canonicalize(&imports_dir)
        .map_err(|error| format!("could not read {clean}: {error}"))?;
    let path = imports_dir.join(&clean);
    let metadata = std::fs::symlink_metadata(&path)
        .map_err(|error| format!("could not read {clean}: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(format!("{clean} must be a regular file"));
    }
    let canonical =
        std::fs::canonicalize(&path).map_err(|error| format!("could not read {clean}: {error}"))?;
    if !canonical.starts_with(&canonical_dir) {
        return Err(format!("{clean} escapes the imports directory"));
    }
    if metadata.len() > MAX_SPEDIT_BYTES {
        return Err(format!("{clean} is too large"));
    }
    let content = std::fs::read_to_string(&canonical)
        .map_err(|error| format!("could not read {clean}: {error}"))?;
    Ok(content.trim().to_owned())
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

    #[test]
    fn import_arguments_split_the_replace_flag() {
        assert_eq!(
            split_import_args("backup"),
            ("backup".to_owned(), false, false)
        );
        assert_eq!(
            split_import_args(" backup --replace "),
            ("backup".to_owned(), true, false)
        );
        assert_eq!(
            split_import_args("--replace backup"),
            ("backup".to_owned(), true, false),
            "the flag may come first, like Gate's argument walk"
        );
        assert_eq!(
            split_import_args("luckperms lp-export.json.gz --replace"),
            ("lp-export.json.gz".to_owned(), true, true),
            "explicit luckperms prefix selects LuckPerms conversion"
        );
        assert_eq!(
            split_import_args("backup.json.gz --REPLACE"),
            ("backup.json.gz".to_owned(), true, false),
            "the flag is case-insensitive"
        );
        assert_eq!(split_import_args(""), (String::new(), false, false));
        assert_eq!(
            split_import_args("backup extra --replace"),
            ("backup".to_owned(), true, false),
            "only the first bare token is the file name"
        );
    }

    #[test]
    fn file_labels_are_base_names() {
        assert_eq!(
            file_label(std::path::Path::new("/data/stonyperms/exports/backup.json")),
            "backup.json"
        );
    }

    #[test]
    fn spedit_files_are_read_from_imports_without_traversal() {
        let directory = std::env::temp_dir().join(format!("stonyperms-spedit-{}", Uuid::new_v4()));
        let imports = directory.join("imports");
        assert!(std::fs::create_dir_all(&imports).is_ok());
        assert!(std::fs::write(imports.join("changes.spedit"), " sp1_abc \n").is_ok());

        assert_eq!(
            read_spedit_file(&directory, "changes").unwrap_or_default(),
            "sp1_abc"
        );
        assert_eq!(
            read_spedit_file(&directory, "changes.spedit").unwrap_or_default(),
            "sp1_abc"
        );
        for bad in ["", ".", "..", "../changes", "sub/changes", "bad\nname"] {
            assert!(
                read_spedit_file(&directory, bad).is_err(),
                "expected rejection for {bad:?}"
            );
        }
        assert!(read_spedit_file(&directory, "missing").is_err());

        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn bulkupdate_accepts_optional_where_keyword() {
        let with_where = parse_bulk_args("groups update server survival where permission == foo")
            .unwrap_or_else(|err| unreachable!("{err}"));
        let without_where = parse_bulk_args("groups update server survival permission == foo")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(with_where.scope, "groups");
        assert_eq!(with_where.action, "update");
        assert_eq!(with_where.field, "server");
        assert_eq!(with_where.value, "survival");
        assert_eq!(with_where.constraints.len(), 1);
        assert_eq!(with_where.constraints[0].field, "permission");
        assert_eq!(with_where.constraints[0].operator, "==");
        assert_eq!(with_where.constraints[0].pattern, "foo");
        assert_eq!(without_where.constraints.len(), 1);
        assert_eq!(without_where.constraints[0].field, "permission");
        assert_eq!(without_where.constraints[0].operator, "==");
        assert_eq!(without_where.constraints[0].pattern, "foo");
        assert!(with_where.dry_run);

        let no_constraints =
            parse_bulk_args("users delete --confirm").unwrap_or_else(|err| unreachable!("{err}"));
        assert!(no_constraints.constraints.is_empty());
        assert!(!no_constraints.dry_run);

        assert!(parse_bulk_args("groups delete permission ==").is_err());
    }
}
