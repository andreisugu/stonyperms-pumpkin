//! Diagnostics, cache control, checks, and the audit log.

use std::collections::BTreeMap;
use std::path::Path;

use pumpkin_plugin_api::command::ConsumedArgs;
use stonyperms_core::local::bundle;
use stonyperms_core::model::{BulkConstraint, BulkUpdateRequest, SearchHit, SearchResponse};
use uuid::Uuid;

use super::args;
use super::{Ctx, format, records};
use crate::runtime::ConfigReloadSummary;

/// Nodes this adapter answers, offered to StonyPermsWeb as editor vocabulary.
fn plugin_permissions() -> Vec<&'static str> {
    let mut nodes = vec![crate::ADMIN_PERMISSION, crate::WRITE_PERMISSION];
    nodes.extend(crate::COMMAND_PERMISSIONS);
    nodes
}

/// Command prefix used in help text and click commands, matching the crate's usage lines.
const BASE: &str = "stonyperms";

/// Number of numbered help pages (`1`..`4`).
const HELP_PAGES: usize = 4;

/// One resolved help destination: one of the four numbered pages or one of the five named topics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HelpTopic {
    /// Page 1 — general overview and diagnostics.
    General,
    /// Page 2 — user commands.
    User,
    /// Page 3 — group commands.
    Group,
    /// Page 4 — track commands.
    Track,
    /// Meta keys and stacked affixes.
    Meta,
    /// Bulk update / delete workflow.
    BulkUpdate,
    /// Web editor, applyedits, and the tree viewer.
    Editor,
    /// Audit log commands.
    Log,
    /// Duration tokens, temp modifiers, and context rules.
    Contexts,
}

impl HelpTopic {
    /// The canonical name used in `help <topic>` and the topic strip.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::User => "user",
            Self::Group => "group",
            Self::Track => "track",
            Self::Meta => "meta",
            Self::BulkUpdate => "bulkupdate",
            Self::Editor => "editor",
            Self::Log => "log",
            Self::Contexts => "contexts",
        }
    }

    /// The numeric page (1..=4) when this topic is one of the four paged pages.
    pub(crate) const fn page(self) -> Option<usize> {
        match self {
            Self::General => Some(1),
            Self::User => Some(2),
            Self::Group => Some(3),
            Self::Track => Some(4),
            Self::Meta | Self::BulkUpdate | Self::Editor | Self::Log | Self::Contexts => None,
        }
    }

    /// The page title shown in the help header.
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::User => "Users",
            Self::Group => "Groups",
            Self::Track => "Tracks",
            Self::Meta => "Meta & Affixes",
            Self::BulkUpdate => "Bulk Update",
            Self::Editor => "Web Editor",
            Self::Log => "Audit Log",
            Self::Contexts => "Contexts & Durations",
        }
    }
}

/// Resolves raw help input — a page number, a topic name, or an alias — to a topic.
///
/// Empty input lands on page 1 (`general`). Returns `None` for unknown input so the caller can
/// answer with an error plus the `[Help Index]` chip.
pub(crate) fn resolve_help_topic(raw: &str) -> Option<HelpTopic> {
    let key = raw.trim().to_ascii_lowercase();
    Some(match key.as_str() {
        "" | "1" | "general" | "gen" | "overview" => HelpTopic::General,
        "2" | "user" | "users" | "u" => HelpTopic::User,
        "3" | "group" | "groups" | "g" => HelpTopic::Group,
        "4" | "track" | "tracks" | "t" => HelpTopic::Track,
        "meta" | "affix" | "affixes" | "prefix" | "suffix" | "m" => HelpTopic::Meta,
        "bulkupdate" | "bulk" | "bu" => HelpTopic::BulkUpdate,
        "editor" | "ed" | "web" | "applyedits" | "tree" => HelpTopic::Editor,
        "log" | "logs" | "history" | "audit" => HelpTopic::Log,
        "contexts" | "context" | "ctx" | "duration" | "temp" => HelpTopic::Contexts,
        _ => return None,
    })
}

/// `/stonyperms help [topic]` — the unified 4-page / 9-topic rich help system.
pub(crate) fn help(context: &Ctx<'_>, raw_topic: &str) {
    if !context.allow_nodes(&["stonyperms.use", "stonyperms.write"]) {
        return;
    }
    match resolve_help_topic(raw_topic) {
        Some(topic) => render_help(context, topic),
        None => unknown_help_topic(context, raw_topic),
    }
}

/// Renders one help topic: header, command entries, topic strip, and (for pages) pagination.
fn render_help(context: &Ctx<'_>, topic: HelpTopic) {
    // Pages 1-4 show their position in the header, matching the pagination footer; named
    // topics have no page number and keep the plain header.
    let page_suffix = topic
        .page()
        .map_or(String::new(), |page| format!(" (Page {page}/{HELP_PAGES})"));
    context.send(format::header(&format!(
        "StonyPerms Help: {}{page_suffix}",
        topic.title()
    )));
    match topic {
        HelpTopic::General => help_general(context),
        HelpTopic::User => help_user(context),
        HelpTopic::Group => help_group(context),
        HelpTopic::Track => help_track(context),
        HelpTopic::Meta => help_meta(context),
        HelpTopic::BulkUpdate => help_bulkupdate(context),
        HelpTopic::Editor => help_editor(context),
        HelpTopic::Log => help_log(context),
        HelpTopic::Contexts => help_contexts(context),
    }
    context.send(format::SEPARATOR);
    context.send_button_row(&format::topic_strip_plan(
        context.sender.is_player(),
        BASE,
        topic.name(),
    ));
    if let Some(page) = topic.page() {
        context.send_pagination(&format!("{BASE} help"), page, HELP_PAGES);
    }
}

/// Answers an unknown help topic with the error, the valid topic list, and the index chip.
fn unknown_help_topic(context: &Ctx<'_>, raw: &str) {
    // List only the named topics; the four numbered pages are summarised as a range so the
    // error does not read like `1, 2, 3, 4, general, ...`.
    let named: Vec<&str> = super::HELP_TOPICS
        .iter()
        .copied()
        .filter(|topic| !topic.chars().all(|character| character.is_ascii_digit()))
        .collect();
    let error = format!(
        "{}Unknown help topic '{raw}'. Pages 1-{} or topics: {}.",
        format::ERROR,
        HELP_PAGES,
        named.join(", ")
    );
    context.send_error_with_hint(&error, "", &[]);
}

/// Page 1 — general overview, diagnostics, and storage tools.
fn help_general(context: &Ctx<'_>) {
    context.send_command_line(
        "/stonyperms info",
        "/stonyperms info",
        "Show system stats, mode, and write state",
        true,
    );
    context.send_command_line(
        "/stonyperms health",
        "/stonyperms health",
        "Check local store or hub health and revision",
        true,
    );
    context.send_command_line(
        "/stonyperms sync",
        "/stonyperms sync",
        "Hot-reload permissions data and rebuild caches",
        true,
    );
    context.send_command_line(
        "/stonyperms reload [remote]",
        "/stonyperms reload",
        "Reload storage (`remote` pings Gate in bridge mode)",
        true,
    );
    context.send_command_line(
        "/stonyperms check <player> <permission>",
        "/stonyperms check ",
        "Authoritative single permission check",
        false,
    );
    context.send_command_line(
        "/stonyperms search <query> [page]",
        "/stonyperms search ",
        "Find matching permission nodes",
        false,
    );
    context.send_command_line(
        "/stonyperms verbose <record|stop|paste|show|clear>",
        "/stonyperms verbose ",
        "Record and inspect permission decisions",
        false,
    );
    context.send_command_line(
        "/stonyperms editor [filter]",
        "/stonyperms editor",
        "Open the StonyPermsWeb editor",
        true,
    );
    context.send_command_line(
        "/stonyperms applyedits <code|file <name>>",
        "/stonyperms applyedits ",
        "Apply saved web edits or a .spedit file",
        false,
    );
    context.send_command_line(
        "/stonyperms tree [root] [player]",
        "/stonyperms tree",
        "Open the permission tree viewer",
        true,
    );
    context.send_command_line(
        "/stonyperms creategroup <name> [weight] [display]",
        "/stonyperms creategroup ",
        "Create a permission group",
        false,
    );
    context.send_command_line(
        "/stonyperms listgroups",
        "/stonyperms listgroups",
        "List all groups ordered by weight",
        true,
    );
    context.send_command_line(
        "/stonyperms export [name]",
        "/stonyperms export ",
        "Export the store to a backup bundle",
        false,
    );
    context.send_command_line(
        "/stonyperms import [luckperms] <name> [--replace]",
        "/stonyperms import ",
        "Import a backup bundle or LuckPerms export",
        false,
    );
    context.send_command_line(
        "/stonyperms createtrack <name> [groups...]",
        "/stonyperms createtrack ",
        "Create a promotion track",
        false,
    );
    context.send_command_line(
        "/stonyperms listtracks",
        "/stonyperms listtracks",
        "List all promotion tracks",
        true,
    );
}

/// Page 2 — user commands.
fn help_user(context: &Ctx<'_>) {
    let line = |context: &Ctx<'_>, display: &str, description: &str| {
        context.send_command_line(display, "/stonyperms user ", description, false);
    };
    line(
        context,
        "/stonyperms user <player> info",
        "UUID, primary group, parents, and nodes",
    );
    line(
        context,
        "/stonyperms user <player> permission set <node> [true|false] [duration] [contexts...]",
        "Set a permission node",
    );
    line(
        context,
        "/stonyperms user <player> permission unset <node> [contexts...]",
        "Remove a direct node",
    );
    line(
        context,
        "/stonyperms user <player> permission settemp <node> [value] <duration> [modifier] [contexts...]",
        "Set a temporary permission",
    );
    line(
        context,
        "/stonyperms user <player> permission info [page]",
        "List direct permission nodes",
    );
    line(
        context,
        "/stonyperms user <player> parent add <group> [duration] [contexts...]",
        "Add an inherited parent group",
    );
    line(
        context,
        "/stonyperms user <player> parent remove <group> [contexts...]",
        "Remove a parent group",
    );
    line(
        context,
        "/stonyperms user <player> parent addtemp <group> <duration> [modifier] [contexts...]",
        "Add a temporary parent",
    );
    line(
        context,
        "/stonyperms user <player> parent settrack <track> <group> [contexts...]",
        "Set position on a track",
    );
    line(
        context,
        "/stonyperms user <player> primarygroup <group>",
        "Switch the primary group",
    );
    line(
        context,
        "/stonyperms user <player> meta <info|set|settemp|unset|setprefix|addprefix|...>",
        "Manage meta keys and stacked affixes",
    );
    line(
        context,
        "/stonyperms user <player> promote|demote <track>",
        "Move along a promotion track",
    );
    line(
        context,
        "/stonyperms user <player> showtracks",
        "Show position in all tracks",
    );
    line(
        context,
        "/stonyperms user <player> clone <target>",
        "Clone user data to another user",
    );
    line(
        context,
        "/stonyperms user <player> clear [scope]",
        "Clear permissions, parents, or metadata",
    );
    line(
        context,
        "/stonyperms user <player> editor",
        "Open this user in the web editor",
    );
}

/// Page 3 — group commands.
fn help_group(context: &Ctx<'_>) {
    let line = |context: &Ctx<'_>, display: &str, description: &str| {
        context.send_command_line(display, "/stonyperms group ", description, false);
    };
    line(
        context,
        "/stonyperms group list",
        "List all groups ordered by weight",
    );
    line(
        context,
        "/stonyperms group <name> info",
        "Weight, display name, parents, and nodes",
    );
    line(
        context,
        "/stonyperms group <name> listmembers",
        "List all members of the group",
    );
    line(
        context,
        "/stonyperms group <name> create [weight] [display]",
        "Create a group from this name",
    );
    line(
        context,
        "/stonyperms group <name> delete",
        "Delete the group",
    );
    line(
        context,
        "/stonyperms group <name> setweight <weight>",
        "Set the group weight priority",
    );
    line(
        context,
        "/stonyperms group <name> setdisplayname <name>",
        "Set the colored display name",
    );
    line(
        context,
        "/stonyperms group <name> permission set <node> [true|false] [duration] [contexts...]",
        "Set a group permission",
    );
    line(
        context,
        "/stonyperms group <name> parent add <group> [contexts...]",
        "Inherit from a parent group",
    );
    line(
        context,
        "/stonyperms group <name> meta setprefix <priority> <value>",
        "Set a stacked group prefix",
    );
    line(
        context,
        "/stonyperms group <name> rename <newName>",
        "Rename the group",
    );
    line(
        context,
        "/stonyperms group <name> clone <newName>",
        "Clone the group to a new name",
    );
    line(
        context,
        "/stonyperms group <name> showtracks",
        "Show tracks containing this group",
    );
    line(
        context,
        "/stonyperms group <name> clear [scope]",
        "Clear group nodes, parents, or metadata",
    );
    line(
        context,
        "/stonyperms group <name> editor",
        "Open this group in the web editor",
    );
}

/// Page 4 — track commands, plus a quick link into the audit log.
fn help_track(context: &Ctx<'_>) {
    let line = |context: &Ctx<'_>, display: &str, description: &str| {
        context.send_command_line(display, "/stonyperms track ", description, false);
    };
    line(
        context,
        "/stonyperms track list",
        "List all promotion tracks",
    );
    line(
        context,
        "/stonyperms track <name> info",
        "View the progression sequence of groups",
    );
    line(
        context,
        "/stonyperms track <name> create [groups...]",
        "Create a track",
    );
    line(
        context,
        "/stonyperms track <name> delete",
        "Delete the track",
    );
    line(
        context,
        "/stonyperms track <name> set <group...>",
        "Replace the whole group chain",
    );
    line(
        context,
        "/stonyperms track <name> append <group>",
        "Append a group to the end",
    );
    line(
        context,
        "/stonyperms track <name> insert <group> <pos>",
        "Insert a group at a 1-based position",
    );
    line(
        context,
        "/stonyperms track <name> remove <group>",
        "Remove a group from the track",
    );
    line(
        context,
        "/stonyperms track <name> rename <newName>",
        "Rename the track",
    );
    line(
        context,
        "/stonyperms track <name> clone <newName>",
        "Clone the track to a new name",
    );
    line(
        context,
        "/stonyperms track <name> clear",
        "Clear all groups from the track",
    );
    line(
        context,
        "/stonyperms track <name> editor",
        "Open this track in the web editor",
    );
    context.send_command_line(
        "/stonyperms log trackhistory <track>",
        "/stonyperms log trackhistory ",
        "Audit changes for one track",
        false,
    );
}

/// Topic — meta keys and stacked prefix/suffix affixes.
fn help_meta(context: &Ctx<'_>) {
    context.send_command_line(
        "/stonyperms <user|group> <target> meta info",
        "/stonyperms user ",
        "Show meta keys, prefixes, and suffixes",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> meta set <key> <value> [contexts...]",
        "/stonyperms user ",
        "Set a meta key",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> meta settemp <key> <value> <duration> [contexts...]",
        "/stonyperms user ",
        "Set a temporary meta key",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> meta unset <key> [contexts...]",
        "/stonyperms user ",
        "Remove a meta key",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> meta clear [scope]",
        "/stonyperms user ",
        "Clear meta, prefixes, or suffixes",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> prefix set <priority> <value> [contexts...]",
        "/stonyperms user ",
        "Set a prefix (replaces the entry at that priority)",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> prefix add <priority> <value> [contexts...]",
        "/stonyperms user ",
        "Stack a prefix at a priority",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> prefix addtemp <priority> <value> <duration>",
        "/stonyperms user ",
        "Stack a temporary prefix",
        false,
    );
    context.send_command_line(
        "/stonyperms <user|group> <target> suffix set <priority> <value> [contexts...]",
        "/stonyperms user ",
        "Set a suffix (same rules as prefixes)",
        false,
    );
    context
        .send("&7Stacking: &fset&7 replaces the entry at that priority; &fadd&7 stacks another.");
    context.send("&7Groups also answer the &fprefix&7/&fsuffix&7 shorthand directly.");
    context.send_command_line(
        "/stonyperms group vip meta settempprefix 100 \"&a[VIP] \" 7d",
        "/stonyperms group vip meta settempprefix 100 \"&a[VIP] \" 7d",
        "Example: temporary stacked prefix on a group",
        false,
    );
    context.send_command_line(
        "/stonyperms user Steve prefix addtemp 200 \"&e[EVENT] \" 2h",
        "/stonyperms user Steve prefix addtemp 200 \"&e[EVENT] \" 2h",
        "Example: temporary stacked prefix on a user",
        false,
    );
    context.send_command_line(
        "/stonyperms user Steve meta unset rank",
        "/stonyperms user Steve meta unset rank",
        "Example: remove one meta key",
        false,
    );
}

/// Topic — the two-step bulk update / delete workflow.
fn help_bulkupdate(context: &Ctx<'_>) {
    context.send_command_line(
        "/stonyperms bulkupdate <all|users|groups> <update <field> <value>|delete> [where ...] [--confirm]",
        "/stonyperms bulkupdate ",
        "Mass update or delete matching nodes (preview first)",
        false,
    );
    context.send_command_line(
        "/stonyperms bulkupdate confirm <code>",
        "/stonyperms bulkupdate confirm ",
        "Apply a cached preview (codes stay valid for 60s)",
        false,
    );
    context.send("&7Scopes: &fall&8|&fusers&8|&fgroups &7| Actions: &fupdate <permission|server|world> <value>&7, &fdelete");
    context.send("&7Operators: &f==&8, &f!=&8, &f~~ &8(matches), &f!~ &8(does not match) &7| Constraints: &fwhere&8/&fand &f<field> <op> <pattern>");
    context.send_command_line(
        "/stonyperms bulkupdate groups update server survival where server == lobby",
        "/stonyperms bulkupdate groups update server survival where server == lobby",
        "Example: update the server field for matching groups",
        false,
    );
    context.send_command_line(
        "/stonyperms bulkupdate all delete where permission ~~ oldplugin.*",
        "/stonyperms bulkupdate all delete where permission ~~ oldplugin.*",
        "Example: delete every node matching a pattern",
        false,
    );
    context.send_command_line(
        "/stonyperms bulkupdate users update world hub --confirm",
        "/stonyperms bulkupdate users update world hub --confirm",
        "Example: apply immediately without the confirm step",
        false,
    );
}

/// Topic — the web editor, applyedits, and the tree viewer.
fn help_editor(context: &Ctx<'_>) {
    context.send_command_line(
        "/stonyperms editor [filter]",
        "/stonyperms editor",
        "Open the StonyPermsWeb editor for everything",
        true,
    );
    context.send_command_line(
        "/stonyperms user <player> editor",
        "/stonyperms user ",
        "Open the editor scoped to one user",
        false,
    );
    context.send_command_line(
        "/stonyperms group <name> editor",
        "/stonyperms group ",
        "Open the editor scoped to one group",
        false,
    );
    context.send_command_line(
        "/stonyperms track <name> editor",
        "/stonyperms track ",
        "Open the editor scoped to one track",
        false,
    );
    context.send_command_line(
        "/stonyperms applyedits <code|file <name>>",
        "/stonyperms applyedits ",
        "Apply a portable edit code or a .spedit file",
        false,
    );
    context.send_command_line(
        "/stonyperms tree [root] [player]",
        "/stonyperms tree",
        "Open the permission tree viewer",
        true,
    );
    context.send("&7Live sessions save straight to the store; portable &f#data=&7 links export the diff to apply with &fapplyedits&7.");
    context.send_command_line(
        "/stonyperms editor",
        "/stonyperms editor",
        "Example: open the full web editor",
        true,
    );
    context.send_command_line(
        "/stonyperms applyedits file changes",
        "/stonyperms applyedits file changes",
        "Example: apply edits from imports/changes.spedit",
        false,
    );
}

/// Topic — the audit log commands.
fn help_log(context: &Ctx<'_>) {
    let line = |context: &Ctx<'_>, display: &str, command: &str, description: &str, run: bool| {
        context.send_command_line(display, command, description, run);
    };
    line(
        context,
        "/stonyperms log recent [limit]",
        "/stonyperms log recent",
        "Recent administrative actions",
        true,
    );
    line(
        context,
        "/stonyperms log search <query> [limit]",
        "/stonyperms log search ",
        "Search audit entries",
        false,
    );
    line(
        context,
        "/stonyperms log userhistory <user> [limit]",
        "/stonyperms log userhistory ",
        "Changes for one user",
        false,
    );
    line(
        context,
        "/stonyperms log grouphistory <group> [limit]",
        "/stonyperms log grouphistory ",
        "Changes for one group",
        false,
    );
    line(
        context,
        "/stonyperms log trackhistory <track> [limit]",
        "/stonyperms log trackhistory ",
        "Changes for one track",
        false,
    );
    line(
        context,
        "/stonyperms log notify <on|off>",
        "/stonyperms log notify ",
        "Toggle editor diff broadcasts",
        false,
    );
    context.send("&7Filters: &ftype=&8, &ftarget=&8, &factor=&8, &flimit= &7(key=value tokens work anywhere).");
    context.send_command_line(
        "/stonyperms log recent 50",
        "/stonyperms log recent 50",
        "Example: the 50 most recent entries",
        false,
    );
    context.send_command_line(
        "/stonyperms log search fly target=Steve",
        "/stonyperms log search fly target=Steve",
        "Example: Steve's fly-related changes",
        false,
    );
}

/// Topic — duration tokens, temp modifiers, and context rules.
fn help_contexts(context: &Ctx<'_>) {
    context.send("&7Duration tokens: &f10m&8, &f1h&8, &f7d&8, &f30d12h&8, &f1y&8, &fpermanent&7 (capped at 10 years).");
    context.send(
        "&7Temp modifiers: &faccumulate&8, &freplace&8, &fdeny &7(control temporary collisions).",
    );
    context.send("&7Contexts: trailing &fkey=value &7tokens (up to 16 pairs, keys &f[a-z0-9_-]&7, values 128 bytes).");
    context.send_command_line(
        "/stonyperms user Steve permission settemp fly.use true 1h accumulate",
        "/stonyperms user Steve permission settemp fly.use true 1h accumulate",
        "Example: temporary permission that stacks with existing ones",
        false,
    );
    context.send_command_line(
        "/stonyperms user Steve parent add vip 30d server=lobby",
        "/stonyperms user Steve parent add vip 30d server=lobby",
        "Example: a parent group scoped to one server",
        false,
    );
    context.send_command_line(
        "/stonyperms group vip permission set kit.vip true 7d world=survival",
        "/stonyperms group vip permission set kit.vip true 7d world=survival",
        "Example: a temporary group permission scoped to one world",
        false,
    );
}

pub(crate) fn status(context: &Ctx<'_>) {
    if !context.allow_nodes(&["stonyperms.info", "stonyperms.write"]) {
        return;
    }
    let status = context.runtime.status();
    let config = context.runtime.config();
    context.send(format::header("StonyPerms System Info"));
    context.send(format_args!(
        "&bVersion:&r &ev{}&r &8| &bPlatform:&r &fPumpkinMC&r",
        stonyperms_core::VERSION.trim_start_matches('v')
    ));
    let source = if context.runtime.is_standalone() {
        let resolved = config.storage_source(context.runtime.data_folder());
        format::standalone_storage_source(
            &config.standalone.storage_type,
            context.runtime.data_folder(),
            &resolved,
        )
    } else {
        config.api.base_url.clone()
    };
    let source_label = if context.runtime.is_standalone() {
        "Storage"
    } else {
        "API"
    };
    let server_label = if config.server_name.is_empty() {
        "(none)"
    } else {
        config.server_name.as_str()
    };
    context.send(format_args!(
        "&bMode:&r &e{}&r &8| &b{source_label}:&r &f{source}&r",
        context.runtime.mode_name(),
    ));
    context.send(format_args!(
        "&bRevision:&r &e#{}&r &8| &bWrite:&r {} &8| &bServer:&r &f{server_label}&r",
        status.revision.max(status.polled_revision),
        format::format_bool(context.runtime.write_enabled()),
    ));
    context.send(format_args!(
        "&bCache:&r &e{}&7 snapshot(s)&r &8| &bObserved Perms:&r &e{}&r",
        status.cache_entries,
        context.runtime.observed_permissions().len()
    ));
    if context.runtime.is_standalone() {
        context.send("&bPolicy:&r &flocal engine&r &8| &bStale Grace:&r &7n/a&r");
    } else {
        context.send(format_args!(
            "&bRefresh:&r &f{}&r &8| &bPoll:&r &f{}&r &8| &bPolicy:&r &f{}&r",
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
                "&bSSE Events:&r &e{}&r &8| &bLast Event:&r &f{}&r &8| &bInterval:&r &e{}s&r",
                status.events_received,
                age_text(status.event_age()),
                config.api.sse_poll_seconds.max(1)
            ));
        }
    }
    context.send(format_args!(
        "&bConfig:&r &7{}&r",
        context.runtime.data_folder().join("config.toml").display()
    ));
    if !context.runtime.is_standalone() {
        match (status.last_error, status.last_refresh) {
            (Some(error), _) => context.send(format_args!("&bLast Error:&r &c{error}&r")),
            (None, Some(_)) => context.send("&bLast Refresh:&r &aok&r"),
            (None, None) => context.send("&bLast Refresh:&r &7never&r"),
        }
    }
    context.send(format::SEPARATOR);
}

pub(crate) async fn health(context: &Ctx<'_>) {
    if !context.allow_nodes(&["stonyperms.info", "stonyperms.write"]) {
        return;
    }
    let standalone = context.runtime.is_standalone();
    let label = if standalone {
        "Standalone health"
    } else {
        "Hub health"
    };
    match context.runtime.health().await {
        Ok(health) if standalone => context.send(format_args!(
            "{}{label}: &f{} &7| schema &f{} &7| revision &f{} &7| write &f{}&r",
            format::OK,
            health.status,
            health.schema_version,
            health.revision,
            health.write_enabled
        )),
        Ok(health) => context.send(format_args!(
            "{}{label}: &f{} &7| schema &f{} &7| revision &f{} &7| write &f{} &7| sse &f{}&r",
            format::OK,
            health.status,
            health.schema_version,
            health.revision,
            health.write_enabled,
            health.sse_enabled
        )),
        Err(error) => context.send_err("Health failed", &error),
    }
}

fn age_text(age: Option<std::time::Duration>) -> String {
    match age {
        Some(age) => format!("{}s ago", age.as_secs()),
        None => "never".to_owned(),
    }
}

pub(crate) async fn refresh_all(context: &Ctx<'_>) {
    if !context.allow_nodes(&["stonyperms.info", "stonyperms.write"]) {
        return;
    }
    if context.runtime.is_standalone() {
        match context.runtime.refresh_all(context.server).await {
            Ok(count) => context.send(format_args!(
                "{}Standalone mode evaluates the local store live; refreshed display names for &f{count}&a online player(s). Use &b/stonyperms reload&a to re-read storage.&r",
                format::OK
            )),
            Err(error) => context.send_err("Refresh failed", &error),
        }
        return;
    }
    match context.runtime.refresh_all(context.server).await {
        Ok(count) => context.send(format_args!(
            "{}Refreshed &e{count}&a player snapshots&r",
            format::OK
        )),
        Err(error) => context.send_err("Refresh failed", &error),
    }
}

pub(crate) async fn refresh_player(context: &Ctx<'_>, name: &str) {
    if !context.allow_nodes(&["stonyperms.info", "stonyperms.write"]) {
        return;
    }
    if context.runtime.is_standalone() {
        if let Some(player) = context.online_player(name) {
            context.runtime.update_display_name(&player);
        }
        context.send(format_args!(
            "{}&7Standalone mode evaluates the local store live; no snapshot refresh is needed for &e{name}&7. Use &b/stonyperms reload&7 to re-read storage.&r",
            format::PREFIX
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
            context.send(format_args!(
                "{}Refreshed snapshot for &e{name}&r",
                format::OK
            ));
        }
        Err(error) => context.send_err("Refresh failed", &error),
    }
}

pub(crate) async fn check(context: &Ctx<'_>, args: &ConsumedArgs) {
    if !context.allow_nodes(&["stonyperms.check", "stonyperms.write"]) {
        return;
    }
    let name = args::word(args, "player");
    let raw_permission = args::greedy(args, "permission");
    let (permission, rest) = super::entities::split_first_token(&raw_permission);
    if permission.is_empty() || !rest.is_empty() {
        context.send(format_args!(
            "{}Usage: /stonyperms check <player> <permission>&r",
            format::ERROR
        ));
        return;
    }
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
        .check_authoritative(uuid, permission, &contexts)
        .await
    {
        Ok(result) => {
            let val_colored = match result.value.as_str() {
                "true" => "&atrue&r".to_owned(),
                "false" => "&cfalse&r".to_owned(),
                other => format!("&7{other}&r"),
            };
            context.send(format_args!(
                "{}&f{permission} &7= {val_colored} &8({})&r",
                format::PREFIX,
                result.source
            ));
        }
        Err(error) => context.send_err("Check failed", &error),
    }
}

fn send_config_reload_summary(context: &Ctx<'_>, summary: &ConfigReloadSummary) {
    let mut applied = summary.applied_fields.clone();
    if summary.web_base_url_changed {
        applied.push("web_base_url");
    }
    if summary.web_paste_url_changed {
        applied.push("web_paste_url");
    }
    if !applied.is_empty() {
        context.send(format_args!(
            "{}Applied configuration changes: &f{}&r",
            format::OK,
            applied.join(", ")
        ));
    }
    if !summary.restart_required_fields.is_empty() {
        context.send(format_args!(
            "{}Note: changes to {} still require a plugin restart.&r",
            format::WARNING,
            summary.restart_required_fields.join(", ")
        ));
    }
}

pub(crate) async fn reload(context: &Ctx<'_>, remote: bool, reload_config: bool) {
    if !context.allow_nodes(&["stonyperms.sync"]) {
        return;
    }
    if remote && reload_config {
        context.send("&cUsage: /stonyperms reloadconfig (local configuration only)");
        return;
    }
    let mut resend_command_trees = false;
    let mut restore_display_names = false;
    if reload_config {
        match context.runtime.reload_config() {
            Ok(summary) => {
                resend_command_trees = summary.contexts_changed;
                restore_display_names = summary.display_disabled;
                send_config_reload_summary(context, &summary);
            }
            Err(error) => {
                context.send_err(
                    "Config reload failed; keeping the previous configuration",
                    &error,
                );
                return;
            }
        }
    }
    if resend_command_trees {
        // Context changes can grant or revoke root literals. Resend immediately,
        // before the subsequent storage reload, so even a failed data reload cannot
        // leave standalone players with the old command graph.
        context.runtime.reload_commands().await;
    }
    if restore_display_names {
        context.runtime.restore_display_names(context.server);
    }
    if context.runtime.is_standalone() {
        let actor = context.actor();
        match context.runtime.reload(Some(&actor)).await {
            Ok(response) => {
                let _ = context.runtime.refresh_all(context.server).await;
                if reload_config {
                    context.send(format_args!(
                        "{}Reloaded StonyPerms standalone storage &7(revision {})&a and configuration&r",
                        format::OK,
                        response.revision
                    ));
                } else {
                    context.send(format_args!(
                        "{}Reloaded StonyPerms standalone storage from disk &7(revision {})&a; use &b/stonyperms reloadconfig&a for config changes&r",
                        format::OK,
                        response.revision
                    ));
                }
            }
            Err(error) => context.send_err("Reload failed", &error),
        }
        return;
    }
    if remote {
        if !context.allow_write_nodes(&["stonyperms.sync"]) {
            return;
        }
        let actor = context.actor();
        match context.runtime.reload(Some(&actor)).await {
            Ok(response) => context.send(format_args!(
                "{}Remote StonyPerms reload triggered &7(revision {})&r",
                format::OK,
                response.revision
            )),
            Err(error) => context.send_err("Remote reload failed", &error),
        }
        return;
    }
    context.runtime.invalidate_all();
    match context.runtime.refresh_all(context.server).await {
        Ok(count) => {
            if reload_config {
                context.send(format_args!(
                    "{}StonyPerms bridge configuration and caches reloaded ({count} snapshots)&r",
                    format::OK
                ));
            } else {
                context.send(format_args!(
                    "{}StonyPerms bridge caches reloaded ({count} snapshots)&r",
                    format::OK
                ));
            }
        }
        Err(error) => context.send_err("Reload failed", &error),
    }
}

pub(crate) async fn sync(context: &Ctx<'_>) {
    if !context.allow_write_nodes(&["stonyperms.sync"]) {
        return;
    }
    let actor = context.actor();
    if context.runtime.is_standalone() {
        match context.runtime.reload(Some(&actor)).await {
            Ok(response) => {
                let _ = context.runtime.refresh_all(context.server).await;
                context.send(format_args!(
                    "{}Reloaded StonyPerms standalone storage from disk &7(revision {})&r",
                    format::OK,
                    response.revision
                ));
            }
            Err(error) => context.send_err("Sync failed", &error),
        }
        return;
    }
    match context.runtime.reload(Some(&actor)).await {
        Ok(response) => {
            context.runtime.invalidate_all();
            match context.runtime.refresh_all(context.server).await {
                Ok(count) => context.send(format_args!(
                    "{}Synced StonyPerms proxy and local cache &7(revision {}, {count} snapshots)&r",
                    format::OK,
                    response.revision
                )),
                Err(error) => context.send(format_args!(
                    "{}Hub reloaded (revision {}), but the local refresh failed: {}&r",
                    format::WARNING,
                    response.revision,
                    context.format_error(&error)
                )),
            }
        }
        Err(error) => context.send_err("Sync failed", &error),
    }
}

pub(crate) async fn log(context: &Ctx<'_>, filters: &str) {
    if !context.allow_nodes(&["stonyperms.log"]) {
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
                context.send(format_args!(
                    "{}Usage: /stonyperms log search <query> [limit]&r",
                    format::ERROR
                ));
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
                context.send(format_args!(
                    "{}Usage: /stonyperms log userhistory <user> [limit]&r",
                    format::ERROR
                ));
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
                context.send(format_args!(
                    "{}Usage: /stonyperms log grouphistory <group> [limit]&r",
                    format::ERROR
                ));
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
                context.send(format_args!(
                    "{}Usage: /stonyperms log trackhistory <track> [limit]&r",
                    format::ERROR
                ));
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
            context.send(format_args!(
                "{}Audit log notify acknowledged ({mode}).&r",
                format::OK
            ));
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
                                context.send(format_args!(
                                    "{}Invalid log limit: {value}&r",
                                    format::ERROR
                                ));
                                return;
                            }
                        },
                        other => {
                            context.send(format_args!(
                                "{}Unknown log filter '{other}'&r",
                                format::ERROR
                            ));
                            return;
                        }
                    },
                    None => match token.parse::<usize>() {
                        Ok(parsed) if parsed > 0 => limit = parsed.min(1000),
                        _ => {
                            context.send(format_args!(
                                "{}Invalid log argument: {token}&r",
                                format::ERROR
                            ));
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
        Err(error) => context.send_err("Failed to fetch logs", &error),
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
                        context.send(format_args!(
                            "{}Player not found: {trimmed}&r",
                            format::ERROR
                        ));
                        return None;
                    }
                }
            }
            Err(error) => {
                context.send(format_args!(
                    "{}Player not found: {trimmed} &8({})&r",
                    format::ERROR,
                    context.format_error(&error)
                ));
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
    if !context.allow_nodes(&["stonyperms.export"]) {
        return;
    }
    if !context.runtime.is_standalone() {
        context.send_error_with_hint(
            "&cExport needs a local store; bridge mode keeps its data on Gate.",
            "general",
            &[(
                "/stonyperms export backup.json.gz",
                "Export the local store to a backup bundle",
            )],
        );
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
            context.send_err("Export failed", &error);
            return;
        }
    };
    let path = match bundle::write_export(&exports_dir(context), &target, &bundle) {
        Ok(path) => path,
        Err(error) => {
            context.send_err("Export failed", &error);
            return;
        }
    };
    let (groups, tracks, users) = bundle.counts();
    context.send(format_args!(
        "{}Exported &e{groups}&a groups, &e{tracks}&a tracks, &e{users}&a users to &f{}&r",
        format::OK,
        file_label(&path)
    ));
}

/// `/stonyperms import <name> [--replace]` — loads a bundle into the local store.
pub(crate) fn import(context: &Ctx<'_>, raw: &str) {
    if !context.allow_write_nodes(&["stonyperms.import"]) {
        return;
    }
    if !context.runtime.is_standalone() {
        context.send_error_with_hint(
            &format!(
                "{}Import needs a local store; bridge mode keeps its data on Gate.",
                format::ERROR
            ),
            "general",
            &[(
                "/stonyperms import luckperms lp-export.json.gz --replace",
                "Import a LuckPerms export, replacing the store",
            )],
        );
        return;
    }
    let (name, replace, force_luckperms) = split_import_args(raw);
    if name.is_empty() {
        context.send_error_with_hint(
            &format!("{}Usage: /stonyperms import [luckperms] <name> [--replace] (a file in the exports folder)", format::ERROR),
            "general",
            &[
                ("/stonyperms import backup.json", "Import a StonyPerms export bundle"),
                (
                    "/stonyperms import luckperms lp-export.json.gz --replace",
                    "Import a LuckPerms export, replacing the store",
                ),
            ],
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
            context.send_err("Import failed", &error);
            return;
        }
    };
    let actor = context.actor();
    match context.runtime.import_bundle(&bundle, replace, Some(&actor)) {
        Ok(summary) => context.send(format_args!(
            "{}Imported &e{}&a groups, &e{}&a tracks, &e{}&a users from &f{} &7(replace={}, rev {})&r",
            format::OK,
            summary.groups,
            summary.tracks,
            summary.users,
            file_label(&path),
            summary.replaced,
            summary.revision
        )),
        Err(error) => context.send_err("Import failed", &error),
    }
}

/// `/stonyperms verbose [record|stop|paste|show [n]|clear]`
///
/// A local ring buffer of resolved decisions. Turn recording on, exercise the server,
/// then either inspect recent checks inline (`show`) or stop recording and export a
/// StonyPermsWeb viewer link (`paste`), preferring the `SP1E` paste relay when enabled.
pub(crate) async fn verbose(context: &Ctx<'_>, raw: &str) {
    if !context.allow_nodes(&["stonyperms.verbose", "stonyperms.write"]) {
        return;
    }
    let usage = format!(
        "{}Usage: /stonyperms verbose [record|stop|paste|show [n]|clear]",
        format::ERROR
    );
    let mut tokens = raw.split_whitespace();
    let action = tokens.next().unwrap_or("show").to_ascii_lowercase();
    match action.as_str() {
        "record" | "on" | "start" => {
            context.runtime.start_verbose();
            context.send(format_args!(
                "{}Recording permission decisions. Run &b/stonyperms verbose paste &aor &bstop &ato finish.&r",
                format::OK
            ));
        }
        "stop" | "off" => {
            let held = context.runtime.stop_verbose();
            context.send(format_args!(
                "{}Recording stopped (&e{held} &adecision(s) held). Run &b/stonyperms verbose paste &aor &bshow&a.&r",
                format::OK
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
                    let prefix = format!("{}&aVerbose log (&e{count}&a checks):&r", format::PREFIX);
                    context.send_url(
                        &prefix,
                        "Open Verbose Viewer",
                        &url,
                        "Click to open recorded checks in StonyPermsWeb",
                    );
                }
                Ok(None) => {
                    context.send(format_args!(
                        "{}Nothing recorded yet. Start with &b/stonyperms verbose record&e.&r",
                        format::WARNING
                    ));
                }
                Err(error) => {
                    context.send_err("Failed to build verbose viewer link", &error);
                }
            }
        }
        "clear" => {
            context.runtime.clear_verbose();
            context.send(format_args!("{}Cleared the verbose buffer.&r", format::OK));
        }
        "show" | "list" => {
            let limit = tokens
                .next()
                .and_then(|token| token.parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 200);
            let entries = context.runtime.verbose_entries(limit);
            if entries.is_empty() {
                context.send(format_args!(
                    "{}Nothing recorded yet. Start with &b/stonyperms verbose record&e.&r",
                    format::WARNING
                ));
                return;
            }
            let mut lines = vec![format::header(&format!(
                "Verbose ({} recent)",
                entries.len()
            ))];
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
                    "  &6• &8{} &7{} &f{} &7= &f{}{suffix} &8({})&r",
                    clock(entry.at),
                    &entry.uuid.to_string()[..8],
                    entry.permission,
                    entry.value.wire(),
                    entry.source
                ));
            }
            lines.push(format::SEPARATOR.to_owned());
            context.send_record(&lines);
        }
        _ => context.send_error_with_hint(&usage, "general", &VERBOSE_EXAMPLES),
    }
}

/// Runnable examples offered with the `verbose` usage error.
const VERBOSE_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms verbose record",
        "Start recording permission decisions",
    ),
    (
        "/stonyperms verbose paste",
        "Build a web viewer link from the recording",
    ),
];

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

/// Runnable examples offered with every `bulkupdate` usage or confirm error.
const BULK_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms bulkupdate groups update server survival where server == lobby",
        "Update the server field for matching groups",
    ),
    (
        "/stonyperms bulkupdate all delete where permission ~~ oldplugin.*",
        "Delete every node matching a pattern",
    ),
];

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
        let token = positional[index];
        // An optional `and` between constraints is skipped, matching Gate and Java.
        if token.eq_ignore_ascii_case("and") {
            index += 1;
            continue;
        }
        // A repeated bare `where` between constraints is skipped, matching Gate.
        if token.eq_ignore_ascii_case("where") {
            index += 1;
            continue;
        }
        // A quoted token may carry a whole clause: `"<field> <op> <pattern>"`, optionally
        // prefixed with the `where` keyword (only for the first clause, like Gate).
        let words: Vec<&str> = token.split_whitespace().collect();
        let words =
            if words.len() == 4 && words[0].eq_ignore_ascii_case("where") && constraints.is_empty()
            {
                &words[1..]
            } else {
                &words[..]
            };
        let (field, operator, pattern) = if words.len() == 3 {
            (words[0], words[1], words[2])
        } else if words.len() == 1 && index + 2 < positional.len() {
            (
                positional[index],
                positional[index + 1],
                positional[index + 2],
            )
        } else {
            return Err(
                "&cEach `where` clause needs a field, an operator, and a pattern".to_owned(),
            );
        };
        let field = field.to_ascii_lowercase();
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
        index += if words.len() == 3 { 1 } else { 3 };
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
    if !context.allow_write_nodes(&["stonyperms.bulkupdate", "stonyperms.write"]) {
        return;
    }

    let tokens = stonyperms_core::command_args::normalize_quoted_args(raw);
    let actor = context.actor();
    if tokens
        .first()
        .is_some_and(|token| token.eq_ignore_ascii_case("confirm"))
    {
        let Some(code) = tokens.get(1) else {
            context.send_error_with_hint(
                "&cUsage: /stonyperms bulkupdate confirm <code>",
                "bulkupdate",
                &BULK_EXAMPLES,
            );
            return;
        };
        let request = match context.runtime.take_pending_bulk(&actor, code) {
            Ok(mut req) => {
                req.dry_run = false;
                req
            }
            Err(reason) => {
                context.send_error_with_hint(
                    &format!("&cBulk confirm failed: {reason}"),
                    "bulkupdate",
                    &BULK_EXAMPLES,
                );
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
                    "{}Bulk update complete &7(rev #{})&a: &f{groups} groups, {users} users, {nodes} nodes updated&r",
                    format::OK,
                    response.revision
                ));
            }
            Err(error) => context.send_err("Bulk update failed", &error),
        }
        return;
    }

    let request = match parse_bulk_args(raw) {
        Ok(request) => request,
        Err(message) => {
            context.send_error_with_hint(&message, "bulkupdate", &BULK_EXAMPLES);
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
                if groups == 0 && users == 0 && nodes == 0 {
                    context.send(format_args!(
                        "{}Bulk update preview: 0 matching nodes found; nothing to change.&r",
                        format::WARNING
                    ));
                    return;
                }
                let code = context.runtime.store_pending_bulk(&actor, request);
                context.send(format_args!(
                    "{}Bulk update preview (expires in 60s): &f{groups} groups, {users} users, {nodes} nodes matched.&r",
                    format::WARNING
                ));
                let confirm_cmd = format!("/{BASE} bulkupdate confirm {code}");
                if context.sender.is_player() {
                    context.send_button_row(&format::ButtonRowPlan::Interactive {
                        prefix: "&7Confirm:&r".to_owned(),
                        buttons: vec![format::ChatButton::run(
                            "[Confirm Bulk Update]",
                            &confirm_cmd,
                            &format!("Run {confirm_cmd} within 60s to apply."),
                        )],
                    });
                } else {
                    context.send(format_args!("Run {confirm_cmd} to apply."));
                }
            } else {
                context.send(format_args!(
                    "{}Bulk update complete &7(rev #{})&a: &f{groups} groups, {users} users, {nodes} nodes updated&r",
                    format::OK,
                    response.revision
                ));
            }
        }
        Err(error) => context.send_err("Bulk update failed", &error),
    }
}

/// `/stonyperms search <query> [page]`, matching the bridge's paged hit listing.
pub(crate) async fn search(context: &Ctx<'_>, raw: &str) {
    if !context.allow_nodes(&["stonyperms.search", "stonyperms.write"]) {
        return;
    }
    let (query, page) = split_search_args(raw);
    if query.is_empty() {
        context.send_error_with_hint(
            &format!(
                "{}Usage: /stonyperms search <permission|group.<group>> [page]",
                format::ERROR
            ),
            "general",
            &[
                ("/stonyperms search vip", "Find nodes matching 'vip'"),
                (
                    "/stonyperms search group.vip",
                    "Find groups named like 'vip'",
                ),
            ],
        );
        return;
    }
    match context.runtime.search(&query).await {
        Ok(response) => {
            context.send_record(&search_lines(&response, page));
            let hits = response.group_hits.len() + response.user_hits.len();
            let resolved = format::page(page, hits);
            if resolved.total > 1 {
                context.send_pagination(
                    &format!("{BASE} search {query}"),
                    resolved.number,
                    resolved.total,
                );
            }
        }
        Err(error) => context.send_err("Search failed", &error),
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
    let mut lines = vec![format::header(&format!(
        "Search '{}' (Page {}/{} - {} hits)",
        response.query,
        page.number,
        page.total,
        hits.len()
    ))];
    if hits.is_empty() {
        lines.push("  &7(no matching permissions or parents found)&r".to_owned());
        lines.push(format::SEPARATOR.to_owned());
        return lines;
    }
    let now = args::now_epoch_seconds();
    for hit in &hits[page.start..page.end] {
        let tag = if hit.target_type.eq_ignore_ascii_case("user") {
            format!("&b[U]&r &e{}&r", hit.target)
        } else {
            format!("&6[G]&r &e{}&r", hit.target)
        };
        let sign = if hit.value { "&a+" } else { "&c-" };
        let exp = format::expiry_suffix(hit.expiry, now);
        let exp_fmt = if exp.is_empty() {
            String::new()
        } else {
            format!("&e{exp}&r")
        };
        let mut line = format!("  &6• {tag} &7-> {sign}&f{}&r{exp_fmt}", hit.node_key);
        if !hit.contexts.is_empty() {
            let contexts: Vec<String> = hit
                .contexts
                .iter()
                .map(|(key, value)| format!("{key}={value}"))
                .collect();
            line.push_str(&format!(" &8{{{}}}&r", contexts.join(", ")));
        }
        lines.push(line);
    }
    lines.push(format::SEPARATOR.to_owned());
    lines
}

/// `/stonyperms editor`, opening a StonyPermsWeb session for this sender.
pub(crate) async fn editor(context: &Ctx<'_>) {
    editor_scoped(context, "all", "").await;
}

/// Opens a StonyPermsWeb session scoped to `target_type` (`all`, `user`, `group`, `track`).
pub(crate) async fn editor_scoped(context: &Ctx<'_>, target_type: &str, target: &str) {
    if !context.allow_write_nodes(&["stonyperms.editor", "stonyperms.write"]) {
        return;
    }
    let actor = context.actor();
    let mut body = serde_json::json!({
        "actor": actor,
        "commandAlias": "stonyperms",
        "targetType": target_type,
        "extraPermissions": plugin_permissions(),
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
                &format!("{}&aWeb Editor link:&r", format::PREFIX),
                "Open Web Editor",
                &session.url,
                "Click to open StonyPermsWeb in your browser",
            );
            if !session.live_save {
                context
                    .send("&7After saving in the browser, run &b/stonyperms applyedits <code>&r");
            }
        }
        Err(error) => context.send_err("Failed to open web editor", &error),
    }
}

/// `/stonyperms tree [root] [player]`, opening the permission tree viewer.
pub(crate) async fn tree(context: &Ctx<'_>, raw: &str) {
    if !context.allow_nodes(&["stonyperms.tree", "stonyperms.write"]) {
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
        "extraPermissions": plugin_permissions(),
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
                    "{}&aPermission tree (&e{}&a nodes):&r",
                    format::PREFIX,
                    session.count
                )
            } else {
                format!(
                    "{}&aPermission tree for &e{player}&a (&e{}&a nodes):&r",
                    format::PREFIX,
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
        Err(error) => context.send_err("Failed to generate permission tree", &error),
    }
}

/// Runnable examples offered with the `applyedits` usage errors.
const APPLY_EDITS_EXAMPLES: [(&str, &str); 2] = [
    (
        "/stonyperms applyedits sp1_abc123",
        "Apply a portable edit code from the web editor",
    ),
    (
        "/stonyperms applyedits file changes",
        "Apply edits from imports/changes.spedit",
    ),
];

/// `/stonyperms applyedits <code|file <name>>`, applying a portable `sp1_`/`sp2_` edit code.
pub(crate) async fn apply_edits(context: &Ctx<'_>, code: &str) {
    if !context.allow_write_nodes(&["stonyperms.applyedits", "stonyperms.write"]) {
        return;
    }
    let raw = code.trim();
    if raw.is_empty() {
        context.send_error_with_hint(
            &format!(
                "{}Usage: /stonyperms applyedits <code|file <name>>",
                format::ERROR
            ),
            "editor",
            &APPLY_EDITS_EXAMPLES,
        );
        return;
    }
    let mut parts = raw.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    let code = if first.eq_ignore_ascii_case("file") {
        if rest.is_empty() {
            context.send_error_with_hint(
                &format!("{}Usage: /stonyperms applyedits file <name>", format::ERROR),
                "editor",
                &APPLY_EDITS_EXAMPLES,
            );
            return;
        }
        match read_spedit_file(context.runtime.data_folder(), rest) {
            Ok(code) => code,
            Err(error) => {
                context.send(format_args!(
                    "{}Failed to apply edits: {error}&r",
                    format::ERROR
                ));
                return;
            }
        }
    } else {
        raw.to_owned()
    };
    if code.is_empty() {
        context.send(format_args!("{}The .spedit file is empty&r", format::ERROR));
        return;
    }
    let actor = context.actor();
    match context.runtime.apply_edits(&code, Some(&actor)).await {
        Ok(response) => {
            let body = &response.body;
            context.send(format_args!(
                "{}Applied web edits &7(rev #{})&a: &f{} groups (-{}), {} tracks (-{}), {} users (-{})&r",
                format::OK,
                response.revision,
                records::number(body, "groupsUpdated"),
                records::number(body, "groupsDeleted"),
                records::number(body, "tracksUpdated"),
                records::number(body, "tracksDeleted"),
                records::number(body, "usersUpdated"),
                records::number(body, "usersDeleted"),
            ));
        }
        Err(error) => context.send_err("Failed to apply edits", &error),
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

    #[test]
    fn parse_bulk_args_skips_and_and_accepts_quoted_clauses() {
        // An optional `and` between constraints is skipped, matching Gate and Java.
        let chained = parse_bulk_args("all delete where permission == foo and server == lobby")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(chained.scope, "all");
        assert_eq!(chained.action, "delete");
        assert_eq!(chained.constraints.len(), 2);
        assert_eq!(chained.constraints[0].field, "permission");
        assert_eq!(chained.constraints[0].operator, "==");
        assert_eq!(chained.constraints[0].pattern, "foo");
        assert_eq!(chained.constraints[1].field, "server");
        assert_eq!(chained.constraints[1].operator, "==");
        assert_eq!(chained.constraints[1].pattern, "lobby");

        // Quoted 3-part clauses parse cleanly, mixed with bare tokens.
        let quoted = parse_bulk_args(
            r#"groups update server survival "permission == foo" "server == lobby""#,
        )
        .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(quoted.constraints.len(), 2);
        assert_eq!(quoted.constraints[0].field, "permission");
        assert_eq!(quoted.constraints[0].operator, "==");
        assert_eq!(quoted.constraints[0].pattern, "foo");
        assert_eq!(quoted.constraints[1].field, "server");
        assert_eq!(quoted.constraints[1].pattern, "lobby");

        let mixed = parse_bulk_args(r#"all delete permission == foo "server == lobby""#)
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(mixed.constraints.len(), 2);
        assert_eq!(mixed.constraints[1].field, "server");

        // A quoted clause may carry the `where` keyword when it comes first.
        let quoted_where = parse_bulk_args(r#"all delete "where permission == foo""#)
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(quoted_where.constraints.len(), 1);
        assert_eq!(quoted_where.constraints[0].field, "permission");
        assert_eq!(quoted_where.constraints[0].operator, "==");
        assert_eq!(quoted_where.constraints[0].pattern, "foo");

        // A trailing `and` is skipped like Gate and Java do.
        let trailing_and = parse_bulk_args("all delete where permission == foo and")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(trailing_and.constraints.len(), 1);

        // Incomplete clauses still fail.
        assert!(parse_bulk_args(r#"all delete "permission ==""#).is_err());
        assert!(parse_bulk_args("all delete where permission ~~").is_err());
    }

    #[test]
    fn parse_bulk_args_skips_repeated_where_between_constraints() {
        // A bare `where` repeated between constraints is skipped, matching Gate.
        let repeated = parse_bulk_args("all delete where permission == foo where server == lobby")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(repeated.constraints.len(), 2);
        assert_eq!(repeated.constraints[0].field, "permission");
        assert_eq!(repeated.constraints[0].operator, "==");
        assert_eq!(repeated.constraints[0].pattern, "foo");
        assert_eq!(repeated.constraints[1].field, "server");
        assert_eq!(repeated.constraints[1].operator, "==");
        assert_eq!(repeated.constraints[1].pattern, "lobby");

        // A trailing bare `where` is skipped too.
        let trailing = parse_bulk_args("all delete where permission == foo where")
            .unwrap_or_else(|err| unreachable!("{err}"));
        assert_eq!(trailing.constraints.len(), 1);
    }

    #[test]
    fn resolve_help_topic_covers_pages_topics_and_aliases() {
        // Empty input lands on page 1.
        assert_eq!(resolve_help_topic(""), Some(HelpTopic::General));
        assert_eq!(resolve_help_topic("  ").map(HelpTopic::page), Some(Some(1)));

        // Numeric pages.
        assert_eq!(resolve_help_topic("1").map(HelpTopic::page), Some(Some(1)));
        assert_eq!(resolve_help_topic("2").map(HelpTopic::page), Some(Some(2)));
        assert_eq!(resolve_help_topic("3").map(HelpTopic::page), Some(Some(3)));
        assert_eq!(resolve_help_topic("4").map(HelpTopic::page), Some(Some(4)));

        // Canonical names and every alias resolve to the same topic.
        for alias in ["general", "gen", "overview"] {
            assert_eq!(
                resolve_help_topic(alias),
                Some(HelpTopic::General),
                "{alias}"
            );
        }
        for alias in ["user", "users", "u"] {
            assert_eq!(resolve_help_topic(alias), Some(HelpTopic::User), "{alias}");
        }
        for alias in ["group", "groups", "g"] {
            assert_eq!(resolve_help_topic(alias), Some(HelpTopic::Group), "{alias}");
        }
        for alias in ["track", "tracks", "t"] {
            assert_eq!(resolve_help_topic(alias), Some(HelpTopic::Track), "{alias}");
        }
        for alias in ["meta", "affix", "affixes", "prefix", "suffix", "m"] {
            assert_eq!(resolve_help_topic(alias), Some(HelpTopic::Meta), "{alias}");
        }
        for alias in ["bulkupdate", "bulk", "bu"] {
            assert_eq!(
                resolve_help_topic(alias),
                Some(HelpTopic::BulkUpdate),
                "{alias}"
            );
        }
        for alias in ["editor", "ed", "web", "applyedits", "tree"] {
            assert_eq!(
                resolve_help_topic(alias),
                Some(HelpTopic::Editor),
                "{alias}"
            );
        }
        for alias in ["log", "logs", "history", "audit"] {
            assert_eq!(resolve_help_topic(alias), Some(HelpTopic::Log), "{alias}");
        }
        for alias in ["contexts", "context", "ctx", "duration", "temp"] {
            assert_eq!(
                resolve_help_topic(alias),
                Some(HelpTopic::Contexts),
                "{alias}"
            );
        }

        // Topic names are case-insensitive.
        assert_eq!(
            resolve_help_topic("BulkUpdate"),
            Some(HelpTopic::BulkUpdate)
        );
        assert_eq!(resolve_help_topic("CONTEXTS"), Some(HelpTopic::Contexts));

        // Named topics have no numeric page.
        assert_eq!(resolve_help_topic("meta").map(HelpTopic::page), Some(None));

        // Unknown input is rejected so the caller can offer the help index.
        assert_eq!(resolve_help_topic("nonsense"), None);
        assert_eq!(resolve_help_topic("5"), None);
        assert_eq!(resolve_help_topic("0"), None);
    }
}
