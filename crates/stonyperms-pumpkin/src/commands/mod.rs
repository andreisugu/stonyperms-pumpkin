//! `/spb` and `/stonyperms` command trees.
//!
//! The tree is declared once as a [`Spec`] graph and turned into Brigadier nodes at load time, so
//! every literal and argument name lives in exactly one place. Dispatch matches the *route* (the
//! literal and argument names that were consumed) rather than the raw input, which keeps handlers
//! free of hand-rolled index arithmetic and mirrors the Paper/Fabric bridge verb groups:
//!
//! ```text
//! /spb user <target> parent add <group> [duration] [contexts...]
//! /spb group <name> permission set <node> [true|false]
//! /spb track <name> set <group...>
//! ```

mod admin;
mod args;
mod entities;
mod format;
mod group;
mod records;
mod track;
mod user;

use std::sync::Arc;

use pumpkin_plugin_api::command::{
    ArgumentType, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
    CommandSuggestions, ConsumedArgs, StringType, SuggestionRequest,
};
use pumpkin_plugin_api::commands::{CommandHandler, CommandSuggestionHandler};
use pumpkin_plugin_api::{Server, TextComponent};

use crate::runtime::Runtime;

/// Shared per-invocation context passed to every route handler.
pub(crate) struct Ctx<'a> {
    /// Adapter state.
    pub(crate) runtime: &'a Runtime,
    /// Server handle used for player lookups.
    pub(crate) server: &'a Server,
    /// Whoever ran the command.
    pub(crate) sender: &'a CommandSender,
}

impl Ctx<'_> {
    /// Sends one legacy-formatted line to the sender.
    pub(crate) fn send(&self, message: impl std::fmt::Display) {
        self.sender
            .send_message(TextComponent::from_legacy_string_with_code(
                &message.to_string(),
                '&',
            ));
    }

    /// Sends a multi-line record: header in the accent colour, detail lines in grey.
    pub(crate) fn send_record(&self, lines: &[String]) {
        for (index, line) in lines.iter().enumerate() {
            if index == 0 {
                self.send(format_args!("{}{line}", format::ACCENT));
            } else {
                self.send(format_args!("{}{line}", format::LABEL));
            }
        }
    }

    /// Name recorded as the `X-StonyPerms-Actor` of writes issued by this sender.
    pub(crate) fn actor(&self) -> String {
        self.sender.get_name()
    }

    /// Returns false after telling the sender that the write tier is disabled.
    ///
    /// Every mutating route funnels through this, so a server with `write_enabled = false`, or a
    /// write token below the API minimum, can never reach the API with an unchecked write.
    pub(crate) fn allow_write(&self) -> bool {
        if !self.runtime.write_enabled() {
            self.send(format_args!(
                "{}StonyPerms writes are disabled on this server (write.enabled=false).",
                format::ERROR
            ));
            return false;
        }
        // A player sender must hold the write node, exactly as both Java siblings require
        // `stonyperms.bridge.write` with no toggle. `bridge.require_write_node = false`
        // restores the older veto-only behaviour, where only an explicit denial stops a
        // player. A console sender has no player to evaluate, so it is gated by
        // `api.write_enabled` alone, which is how Bukkit's console also bypasses
        // `hasPermission`.
        let name = self.sender.get_name();
        if let Some(player) = self.online_player(&name) {
            let contexts = self.runtime.contexts_for(&player);
            let decision = self.runtime.check_cached(
                crate::runtime::uuid_of(&player),
                crate::WRITE_PERMISSION,
                &contexts,
            );
            let required = self.runtime.config().bridge.require_write_node;
            let denied = decision.value == stonyperms_core::Tri::False
                || (required && decision.value != stonyperms_core::Tri::True);
            if denied {
                self.send(format_args!(
                    "{}You do not have permission (requires {}).",
                    format::ERROR,
                    crate::WRITE_PERMISSION
                ));
                return false;
            }
        }
        true
    }

    /// Looks up an online player by name.
    pub(crate) fn online_player(&self, name: &str) -> Option<pumpkin_plugin_api::Player> {
        self.server.get_player_by_name(name)
    }
}

/// What a declared node is.
enum Kind {
    /// A fixed subcommand name.
    Literal,
    /// A single-word argument.
    Word,
    /// A greedy argument that consumes the rest of the input.
    Greedy,
}

/// Values offered for an argument.
#[derive(Clone, Copy)]
enum Suggestions {
    /// No server-side suggestions.
    None,
    /// A fixed list, filtered by the typed prefix.
    Fixed(&'static [&'static str]),
    /// Names of the players currently online.
    OnlinePlayers,
}

/// A declared command node.
struct Spec {
    /// Literal name, or argument name.
    name: &'static str,
    /// Node kind.
    kind: Kind,
    /// Argument suggestions; ignored for literals.
    suggestions: Suggestions,
    /// Child nodes.
    children: Vec<Self>,
}

impl Spec {
    /// Adds one child node.
    fn with_child(mut self, child: Self) -> Self {
        self.children.push(child);
        self
    }

    /// Replaces the children of this node.
    fn with_children(mut self, children: Vec<Self>) -> Self {
        self.children = children;
        self
    }
}

fn lit(name: &'static str) -> Spec {
    Spec {
        name,
        kind: Kind::Literal,
        suggestions: Suggestions::None,
        children: Vec::new(),
    }
}

fn lit_with(name: &'static str, children: Vec<Spec>) -> Spec {
    Spec {
        name,
        kind: Kind::Literal,
        suggestions: Suggestions::None,
        children,
    }
}

fn word(name: &'static str) -> Spec {
    Spec {
        name,
        kind: Kind::Word,
        suggestions: Suggestions::None,
        children: Vec::new(),
    }
}

fn word_from(name: &'static str, suggestions: Suggestions) -> Spec {
    Spec {
        name,
        kind: Kind::Word,
        suggestions,
        children: Vec::new(),
    }
}

fn greedy(name: &'static str) -> Spec {
    Spec {
        name,
        kind: Kind::Greedy,
        suggestions: Suggestions::None,
        children: Vec::new(),
    }
}

/// `name <first> [rest]`, where `<rest>` is an optional greedy tail.
fn verb(name: &'static str, first: Spec) -> Spec {
    lit_with(name, vec![first.with_child(greedy("rest"))])
}

/// `name <first> <value>`, both required.
fn verb_value(name: &'static str, first: &'static str, value: &'static str) -> Spec {
    lit_with(name, vec![word(first).with_child(greedy(value))])
}

/// `name <group> [duration] [contexts...]` for the group-attachment verbs.
fn parent_verb(name: &'static str) -> Spec {
    lit_with(
        name,
        vec![word("group").with_child(word_from("duration", DURATIONS).with_child(greedy("rest")))],
    )
}

/// Player-name suggestions, shared by every `<player>`/`<target>` argument.
const PLAYERS: Suggestions = Suggestions::OnlinePlayers;
/// Duration suggestions, mirroring the bridge's tab completion.
const DURATIONS: Suggestions = Suggestions::Fixed(&["30d", "7d", "24h", "1h", "permanent"]);
/// `clear` scopes.
const SCOPES: Suggestions = Suggestions::Fixed(&["all", "permissions", "parents", "meta"]);

fn permission_actions() -> Vec<Spec> {
    vec![
        lit_with("info", vec![word("page")]),
        verb("set", word("node")),
        verb("settemp", word("node")),
        verb("unset", word("node")),
        verb("unsettemp", word("node")),
    ]
}

fn user_parent_actions() -> Vec<Spec> {
    vec![
        lit("info"),
        parent_verb("add"),
        parent_verb("addtemp"),
        parent_verb("accumulate"),
        parent_verb("set"),
        parent_verb("remove"),
        parent_verb("removetemp"),
        lit_with("setprimary", vec![word("group")]),
        lit_with("switchprimarygroup", vec![word("group")]),
        track_verb("settrack"),
        lit_with("cleartrack", vec![word("track")]),
    ]
}

/// `settrack <track> <group> [contexts...]`, shared by users and groups.
fn track_verb(name: &'static str) -> Spec {
    lit_with(
        name,
        vec![word("track").with_child(word("group").with_child(greedy("rest")))],
    )
}

fn group_parent_actions() -> Vec<Spec> {
    vec![
        lit("info"),
        verb("add", word("group")),
        verb("remove", word("group")),
        track_verb("settrack"),
        lit_with("cleartrack", vec![word("track")]),
    ]
}

fn meta_actions() -> Vec<Spec> {
    vec![
        verb_value("set", "key", "value"),
        verb_value("settemp", "key", "value"),
        verb("unset", word("key")),
        verb("unsettemp", word("key")),
        verb_value("setprefix", "priority", "value"),
        verb_value("addprefix", "priority", "value"),
        verb_value("settempprefix", "priority", "value"),
        verb_value("addtempprefix", "priority", "value"),
        verb("removeprefix", word("priority")),
        verb("removetempprefix", word("priority")),
        verb_value("setsuffix", "priority", "value"),
        verb_value("addsuffix", "priority", "value"),
        verb_value("settempsuffix", "priority", "value"),
        verb_value("addtempsuffix", "priority", "value"),
        verb("removesuffix", word("priority")),
        verb("removetempsuffix", word("priority")),
    ]
}

fn affix_actions() -> Vec<Spec> {
    vec![
        verb("set", word("priority")),
        verb("add", word("priority")),
        verb("settemp", word("priority")),
        verb("addtemp", word("priority")),
        verb("remove", word("priority")),
        verb("removetemp", word("priority")),
    ]
}

fn user_tree() -> Spec {
    lit_with(
        "user",
        vec![word_from("target", PLAYERS).with_children(vec![
            lit("info"),
            lit("groups"),
            lit("parents"),
            lit("perms"),
            lit_with("permission", permission_actions()),
            lit_with("parent", user_parent_actions()),
            lit_with("meta", meta_actions()),
            lit_with("prefix", affix_actions()),
            lit_with("suffix", affix_actions()),
            verb("add", word("group")),
            verb("remove", word("group")),
            lit_with("setprimary", vec![word("group")]),
            lit_with("primarygroup", vec![word("group")]),
            lit_with("promote", vec![word("track")]),
            lit_with("demote", vec![word("track")]),
            lit_with("clear", vec![word_from("scope", SCOPES)]),
        ])],
    )
}

fn group_tree() -> Spec {
    lit_with(
        "group",
        vec![
            lit("list"),
            word("name").with_children(vec![
                lit("info"),
                lit("members"),
                verb("create", word("weight")),
                lit("delete"),
                lit_with("setweight", vec![word("weight")]),
                lit_with("displayname", vec![greedy("value")]),
                lit_with("setdisplayname", vec![greedy("value")]),
                lit_with("permission", permission_actions()),
                lit_with("perm", permission_actions()),
                lit_with("parent", group_parent_actions()),
                lit_with("meta", meta_actions()),
                lit_with("prefix", affix_actions()),
                lit_with("suffix", affix_actions()),
            ]),
        ],
    )
}

fn track_tree() -> Spec {
    lit_with(
        "track",
        vec![
            lit("list"),
            word("name").with_children(vec![
                lit("info"),
                lit_with("create", vec![greedy("groups")]),
                lit("delete"),
                lit_with("set", vec![greedy("groups")]),
            ]),
        ],
    )
}

fn spec_tree() -> Vec<Spec> {
    vec![
        lit("status"),
        lit("info"),
        lit("health"),
        lit("help"),
        lit_with("refresh", vec![word_from("player", PLAYERS)]),
        lit_with(
            "check",
            vec![word_from("player", PLAYERS).with_child(word("permission"))],
        ),
        lit_with(
            "reload",
            vec![word_from("target", Suggestions::Fixed(&["remote"]))],
        ),
        lit("sync"),
        lit("networksync"),
        lit("editor"),
        lit_with("bulkupdate", vec![greedy("args")]),
        lit_with("verbose", vec![greedy("args")]),
        lit_with("export", vec![greedy("name")]),
        lit_with("import", vec![greedy("name")]),
        lit_with("search", vec![greedy("query")]),
        lit_with("applyedits", vec![greedy("code")]),
        lit_with("tree", vec![greedy("root")]),
        lit_with("log", vec![greedy("filters")]),
        user_tree(),
        group_tree(),
        track_tree(),
    ]
}

fn build_node(spec: &Spec, runtime: &Arc<Runtime>, path: &mut Vec<&'static str>) -> CommandNode {
    let node = match spec.kind {
        Kind::Literal => CommandNode::literal(spec.name),
        Kind::Word => {
            CommandNode::argument(spec.name, &ArgumentType::String(StringType::SingleWord))
        }
        Kind::Greedy => CommandNode::argument(spec.name, &ArgumentType::String(StringType::Greedy)),
    };

    path.push(spec.name);
    let node = node.execute(SubCommand {
        runtime: runtime.clone(),
        path: path.clone(),
    });
    let mut node = match spec.suggestions {
        Suggestions::None => node,
        suggestions => node.suggest(Suggester { suggestions }),
    };

    for child in &spec.children {
        node = node.then(build_node(child, runtime, path));
    }
    path.pop();
    node
}

/// Executor attached to every node: it runs the route that node represents.
struct SubCommand {
    runtime: Arc<Runtime>,
    path: Vec<&'static str>,
}

impl CommandHandler for SubCommand {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> std::result::Result<i32, CommandError> {
        let context = Ctx {
            runtime: &self.runtime,
            server: &server,
            sender: &sender,
        };
        route(&context, &self.path, &args).await;
        Ok(1)
    }
}

/// Server-side suggestions for one argument node.
struct Suggester {
    suggestions: Suggestions,
}

impl CommandSuggestionHandler for Suggester {
    async fn suggest(
        &self,
        _sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let mut values: Vec<String> = match self.suggestions {
            Suggestions::None => Vec::new(),
            Suggestions::Fixed(items) => items.iter().map(|item| (*item).to_owned()).collect(),
            Suggestions::OnlinePlayers => server
                .get_all_players()
                .iter()
                .map(pumpkin_plugin_api::Player::get_name)
                .collect(),
        };
        let typed = request.remaining.to_ascii_lowercase();
        values.retain(|value| value.to_ascii_lowercase().starts_with(&typed));
        CommandSuggestions {
            start: request.start,
            length: u32::try_from(request.remaining.len()).unwrap_or(0),
            values: values
                .into_iter()
                .map(|value| CommandSuggestion {
                    value,
                    tooltip: None,
                })
                .collect(),
        }
    }
}

async fn route(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    match path {
        [] | ["help"] => admin::help(context),
        ["status"] | ["info"] => admin::status(context),
        ["health"] => admin::health(context).await,
        ["refresh"] => admin::refresh_all(context).await,
        ["refresh", "player"] => admin::refresh_player(context, &args::word(args, "player")).await,
        ["check", "player", "permission"] => admin::check(context, args).await,
        ["reload"] => admin::reload(context, false).await,
        ["reload", "target"] => {
            admin::reload(
                context,
                args::word(args, "target").eq_ignore_ascii_case("remote"),
            )
            .await;
        }
        ["sync"] | ["networksync"] => admin::sync(context).await,
        ["log"] => admin::log(context, "").await,
        ["log", "filters"] => admin::log(context, &args::greedy(args, "filters")).await,
        ["editor"] => admin::editor(context).await,
        ["export"] => admin::export(context, ""),
        ["export", "name"] => admin::export(context, &args::greedy(args, "name")),
        ["import"] => admin::import(context, ""),
        ["import", "name"] => admin::import(context, &args::greedy(args, "name")),
        ["verbose"] => admin::verbose(context, ""),
        ["verbose", "args"] => admin::verbose(context, &args::greedy(args, "args")),
        ["bulkupdate", "args"] => admin::bulk_update(context, &args::greedy(args, "args")).await,
        ["search", "query"] => admin::search(context, &args::greedy(args, "query")).await,
        ["applyedits", "code"] => admin::apply_edits(context, &args::greedy(args, "code")).await,
        ["tree"] => admin::tree(context, "").await,
        ["tree", "root"] => admin::tree(context, &args::greedy(args, "root")).await,
        ["user", ..] => user::route(context, &path[1..], args).await,
        ["group", ..] => group::route(context, &path[1..], args).await,
        ["track", ..] => track::route(context, &path[1..], args).await,
        _ => admin::help(context),
    }
}

/// Builds the `/spb` and `/stonyperms` command tree.
#[must_use]
pub fn build(runtime: Arc<Runtime>) -> Command {
    let names = crate::COMMAND_NAMES.map(str::to_owned);
    let mut command = Command::new(&names, "StonyPerms status, lookups, and administration")
        .execute(SubCommand {
            runtime: runtime.clone(),
            path: Vec::new(),
        });
    let mut path = Vec::new();
    for spec in &spec_tree() {
        command = command.then(build_node(spec, &runtime, &mut path));
    }
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(
        spec: &Spec,
        path: &mut Vec<String>,
        seen: &mut std::collections::BTreeSet<String>,
        duplicates: &mut Vec<String>,
    ) {
        path.push(spec.name.to_owned());
        if !seen.insert(path.join(" ")) {
            duplicates.push(path.join(" "));
        }
        for child in &spec.children {
            walk(child, path, seen, duplicates);
        }
        path.pop();
    }

    #[test]
    fn every_route_is_unique() {
        let mut seen = std::collections::BTreeSet::new();
        let mut duplicates = Vec::new();
        for spec in &spec_tree() {
            walk(spec, &mut Vec::new(), &mut seen, &mut duplicates);
        }
        assert!(duplicates.is_empty(), "duplicate routes: {duplicates:?}");
    }

    #[test]
    fn meta_actions_cover_both_affixes() {
        let names: Vec<&str> = meta_actions().iter().map(|spec| spec.name).collect();
        for expected in [
            "setprefix",
            "addprefix",
            "settempprefix",
            "addtempprefix",
            "removeprefix",
            "removetempprefix",
            "setsuffix",
            "addsuffix",
            "settempsuffix",
            "addtempsuffix",
            "removesuffix",
            "removetempsuffix",
        ] {
            assert!(names.contains(&expected), "missing meta action {expected}");
        }
    }
}
