//! The `/stonyperms` command tree.
//!
//! The tree is declared once as a [`Spec`] graph and turned into Brigadier nodes at load time, so
//! every literal and argument name lives in exactly one place. Dispatch matches the *route* (the
//! literal and argument names that were consumed) rather than the raw input, which keeps handlers
//! free of hand-rolled index arithmetic and mirrors the Paper/Fabric bridge verb groups:
//!
//! ```text
//! /stonyperms user <target> parent add <group> [duration] [contexts...]
//! /stonyperms group <name> permission set <node> [true|false]
//! /stonyperms track <name> set <group...>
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
use pumpkin_plugin_api::common::NamedColor;
use pumpkin_plugin_api::{Server, TextComponent};
use stonyperms_core::Tri;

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

    /// Sends a clickable URL line for in-game players (compact `[Open ...]` + `[Copy URL]`
    /// buttons for long portable `#data=sp1_...` links, clickable short URL + `[Copy]` for
    /// live-session links) or prints the raw URL for console senders.
    pub(crate) fn send_url(&self, prefix: &str, button_label: &str, url: &str, hover_hint: &str) {
        let plan = url_display_plan(self.sender.is_player(), button_label, url, hover_hint);
        match plan {
            UrlDisplayPlan::ConsoleRaw => {
                self.send(prefix);
                self.send(format_args!("&b{url}"));
            }
            UrlDisplayPlan::Interactive {
                open_label,
                open_hover,
                copy_label,
                compact,
            } => {
                let open = TextComponent::text(&open_label)
                    .color_named(NamedColor::Aqua)
                    .underlined(true)
                    .click_open_url(url)
                    .hover_show_text(TextComponent::from_legacy_string_with_code(
                        &open_hover,
                        '&',
                    ));

                let copy = TextComponent::text(&copy_label)
                    .color_named(if compact {
                        NamedColor::Yellow
                    } else {
                        NamedColor::Gray
                    })
                    .click_copy_to_clipboard(url)
                    .hover_show_text(TextComponent::from_legacy_string_with_code(
                        "&7Click to copy the full URL to your clipboard",
                        '&',
                    ));

                let root = TextComponent::from_legacy_string_with_code(&format!("{prefix} "), '&')
                    .add_child(open)
                    .add_text(" ")
                    .add_child(copy);

                self.sender.send_message(root);
            }
        }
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
            let reason = if self.runtime.is_standalone() {
                "standalone.write_enabled=false"
            } else {
                "api.write_enabled=false or missing write token"
            };
            self.send(format_args!(
                "{}StonyPerms writes are disabled on this server ({reason}).",
                format::ERROR
            ));
            return false;
        }
        // Operators are break-glass writers, matching the admin-node fallback and both Java
        // siblings' `isOp` checks. This happens before StonyPerms data so a missing or
        // misconfigured snapshot cannot lock an operator out of writes.
        let name = self.sender.get_name();
        if let Some(player) = self.online_player(&name) {
            if crate::runtime::is_operator(&player) {
                return true;
            }
            let contexts = self.runtime.contexts_for(&player);
            let uuid = crate::runtime::uuid_of(&player);
            let write = self
                .runtime
                .check_cached(uuid, crate::WRITE_PERMISSION, &contexts);
            let admin = self
                .runtime
                .check_cached(uuid, crate::ADMIN_PERMISSION, &contexts);
            let required = self.runtime.config().bridge.require_write_node;
            if !write_allowed(write.value, admin.value, required) {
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

    /// Returns false after telling a non-admin, non-operator sender that admin access is required.
    ///
    /// Unlike [`Self::allow_write`], this does not consult `write_enabled`, so read-only admin
    /// commands (`log`, `export`) and `reload` remain available on a read-only standalone store.
    pub(crate) fn allow_admin(&self) -> bool {
        let name = self.sender.get_name();
        if let Some(player) = self.online_player(&name) {
            if crate::runtime::is_operator(&player) {
                return true;
            }
            let contexts = self.runtime.contexts_for(&player);
            let uuid = crate::runtime::uuid_of(&player);
            let admin = self
                .runtime
                .check_cached(uuid, crate::ADMIN_PERMISSION, &contexts);
            if !admin_allowed(admin.value) {
                self.send(format_args!(
                    "{}You do not have permission (requires {}).",
                    format::ERROR,
                    crate::ADMIN_PERMISSION
                ));
                return false;
            }
        }
        true
    }

    /// Returns false after telling an unprivileged player that read/diagnostic access is required.
    ///
    /// Console and operators pass as break-glass. Non-operator players must hold either
    /// `stonyperms-pumpkin:admin` or `stonyperms-pumpkin:write` so unprivileged players cannot
    /// read/stop/clear/paste the global verbose stream or enumerate server permissions.
    pub(crate) fn allow_read(&self) -> bool {
        let name = self.sender.get_name();
        if let Some(player) = self.online_player(&name) {
            if crate::runtime::is_operator(&player) {
                return true;
            }
            let contexts = self.runtime.contexts_for(&player);
            let uuid = crate::runtime::uuid_of(&player);
            let write = self
                .runtime
                .check_cached(uuid, crate::WRITE_PERMISSION, &contexts);
            let admin = self
                .runtime
                .check_cached(uuid, crate::ADMIN_PERMISSION, &contexts);
            if !read_allowed(write.value, admin.value) {
                self.send(format_args!(
                    "{}You do not have permission (requires {} or {}).",
                    format::ERROR,
                    crate::WRITE_PERMISSION,
                    crate::ADMIN_PERMISSION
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

/// Decides whether a non-operator player has admin access from the resolved admin node.
fn admin_allowed(admin: Tri) -> bool {
    admin == Tri::True
}

/// Decides whether a non-operator player has read/diagnostic access.
///
/// Operators and console are handled before this check; non-operator players must hold either
/// `stonyperms-pumpkin:admin` or `stonyperms-pumpkin:write`.
fn read_allowed(write: Tri, admin: Tri) -> bool {
    admin == Tri::True || write == Tri::True
}

/// Decides whether a player has write access from the resolved write/admin nodes.
///
/// Matches the Java siblings: `admin` implies write, and when `require_write_node` is on a
/// player must have one of those nodes (operators were already handled as break-glass).
/// When it is off, only an explicit `false` on the write node vetoes.
fn write_allowed(write: Tri, admin: Tri, required: bool) -> bool {
    if admin == Tri::True || write == Tri::True {
        return true;
    }
    if required {
        return false;
    }
    write != Tri::False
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
        lit_with("check", vec![word("node")]),
        verb("set", word("node")),
        verb("settemp", word("node")),
        verb("unset", word("node")),
        verb("unsettemp", word("node")),
        lit("clear"),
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
        lit("clear"),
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
        parent_verb("add"),
        parent_verb("addtemp"),
        parent_verb("accumulate"),
        parent_verb("set"),
        parent_verb("remove"),
        parent_verb("removetemp"),
        track_verb("settrack"),
        lit_with("cleartrack", vec![word("track")]),
        lit("clear"),
    ]
}

fn meta_actions() -> Vec<Spec> {
    vec![
        lit("info"),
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
        lit_with("clear", vec![word("scope")]),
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

fn user_tree_named(root: &'static str) -> Spec {
    lit_with(
        root,
        vec![word_from("target", PLAYERS).with_children(vec![
            lit("info"),
            lit("groups"),
            lit("parents"),
            lit("perms"),
            lit_with("permission", permission_actions()),
            lit_with("perm", permission_actions()),
            lit_with("p", permission_actions()),
            lit_with("parent", user_parent_actions()),
            lit_with("meta", meta_actions()),
            lit_with("m", meta_actions()),
            lit_with("prefix", affix_actions()),
            lit_with("suffix", affix_actions()),
            verb("add", word("group")),
            verb("remove", word("group")),
            lit_with("setprimary", vec![word("group")]),
            lit_with("primarygroup", vec![word("group")]),
            lit_with("promote", vec![word("track")]),
            lit_with("demote", vec![word("track")]),
            lit("showtracks"),
            lit("editor"),
            lit("ed"),
            lit_with("clone", vec![word_from("dest", PLAYERS)]),
            lit_with("clear", vec![word_from("scope", SCOPES)]),
        ])],
    )
}

fn group_tree_named(root: &'static str) -> Spec {
    lit_with(
        root,
        vec![
            lit("list"),
            word("name").with_children(vec![
                lit("info"),
                lit("members"),
                lit("listmembers"),
                lit("showtracks"),
                verb("create", word("weight")),
                lit("delete"),
                lit_with("rename", vec![word("new_name")]),
                lit_with("clone", vec![word("new_name")]),
                lit_with("clear", vec![word_from("scope", SCOPES)]),
                lit_with("setweight", vec![word("weight")]),
                lit_with("weight", vec![word("weight")]),
                lit_with("displayname", vec![greedy("value")]),
                lit_with("setdisplayname", vec![greedy("value")]),
                lit("editor"),
                lit("ed"),
                lit_with("permission", permission_actions()),
                lit_with("perm", permission_actions()),
                lit_with("p", permission_actions()),
                lit_with("parent", group_parent_actions()),
                lit_with("meta", meta_actions()),
                lit_with("m", meta_actions()),
                lit_with("prefix", affix_actions()),
                lit_with("suffix", affix_actions()),
            ]),
        ],
    )
}

fn track_tree_named(root: &'static str) -> Spec {
    lit_with(
        root,
        vec![
            lit("list"),
            word("name").with_children(vec![
                lit("info"),
                lit_with("create", vec![greedy("groups")]),
                lit("delete"),
                lit_with("set", vec![greedy("groups")]),
                lit_with("append", vec![word("group")]),
                lit_with("add", vec![word("group")]),
                lit_with("insert", vec![word("group").with_child(word("pos"))]),
                lit_with("remove", vec![word("group")]),
                lit("clear"),
                lit_with("rename", vec![word("new_name")]),
                lit_with("clone", vec![word("new_name")]),
                lit("editor"),
                lit("ed"),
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
        lit("reloadconfig"),
        lit("sync"),
        lit("networksync"),
        lit_with(
            "creategroup",
            vec![word("name").with_child(word("weight").with_child(greedy("rest")))],
        ),
        lit_with("deletegroup", vec![word("name")]),
        lit("listgroups"),
        lit("groups"),
        lit_with(
            "createtrack",
            vec![word("name").with_child(greedy("groups"))],
        ),
        lit_with("deletetrack", vec![word("name")]),
        lit("listtracks"),
        lit("tracks"),
        lit("editor"),
        lit("ed"),
        lit_with("bulkupdate", vec![greedy("args")]),
        lit_with("verbose", vec![greedy("args")]),
        lit_with("v", vec![greedy("args")]),
        lit_with("export", vec![greedy("name")]),
        lit_with("import", vec![greedy("name")]),
        lit_with("search", vec![greedy("query")]),
        lit_with("applyedits", vec![greedy("code")]),
        lit_with("applyedit", vec![greedy("code")]),
        lit_with("tree", vec![greedy("root")]),
        lit_with("log", vec![greedy("filters")]),
        lit_with("logs", vec![greedy("filters")]),
        lit_with("history", vec![greedy("filters")]),
        user_tree_named("user"),
        user_tree_named("u"),
        group_tree_named("group"),
        group_tree_named("g"),
        track_tree_named("track"),
        track_tree_named("t"),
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
        ["reload"] => admin::reload(context, false, false).await,
        ["reloadconfig"] => admin::reload(context, false, true).await,
        ["reload", "target"] => {
            admin::reload(
                context,
                args::word(args, "target").eq_ignore_ascii_case("remote"),
                false,
            )
            .await;
        }
        ["sync"] | ["networksync"] => admin::sync(context).await,
        ["creategroup"] => {
            context.send("&cUsage: /stonyperms creategroup <name> [weight] [displayName]")
        }
        ["creategroup", "name"] => group::create(context, &args::word(args, "name"), "", "").await,
        ["creategroup", "name", "weight"] => {
            group::create(
                context,
                &args::word(args, "name"),
                &args::word(args, "weight"),
                "",
            )
            .await;
        }
        ["creategroup", "name", "weight", "rest"] => {
            let name = args::word(args, "name");
            let weight = args::word(args, "weight");
            let rest = args::greedy(args, "rest");
            group::create(context, &name, &weight, &rest).await;
        }
        ["deletegroup"] => context.send("&cUsage: /stonyperms deletegroup <name>"),
        ["deletegroup", "name"] => group::delete(context, &args::word(args, "name")).await,
        ["listgroups"] | ["groups"] => group::list(context).await,
        ["createtrack"] => context.send("&cUsage: /stonyperms createtrack <name> [groups...]"),
        ["createtrack", "name"] => track::create(context, &args::word(args, "name"), &[]).await,
        ["createtrack", "name", "groups"] => {
            let name = args::word(args, "name");
            let groups = track::split_groups(&args::greedy(args, "groups"));
            track::create(context, &name, &groups).await;
        }
        ["deletetrack"] => context.send("&cUsage: /stonyperms deletetrack <name>"),
        ["deletetrack", "name"] => track::delete(context, &args::word(args, "name")).await,
        ["listtracks"] | ["tracks"] => track::list(context).await,
        ["log"] | ["logs"] | ["history"] => admin::log(context, "").await,
        ["log", "filters"] | ["logs", "filters"] | ["history", "filters"] => {
            admin::log(context, &args::greedy(args, "filters")).await;
        }
        ["editor"] | ["ed"] => admin::editor(context).await,
        ["export"] => admin::export(context, ""),
        ["export", "name"] => admin::export(context, &args::greedy(args, "name")),
        ["import"] => admin::import(context, ""),
        ["import", "name"] => admin::import(context, &args::greedy(args, "name")),
        ["verbose"] | ["v"] => admin::verbose(context, "").await,
        ["verbose", "args"] | ["v", "args"] => {
            admin::verbose(context, &args::greedy(args, "args")).await;
        }
        ["bulkupdate", "args"] => admin::bulk_update(context, &args::greedy(args, "args")).await,
        ["search", "query"] => admin::search(context, &args::greedy(args, "query")).await,
        ["applyedits", "code"] | ["applyedit", "code"] => {
            admin::apply_edits(context, &args::greedy(args, "code")).await;
        }
        ["tree"] => admin::tree(context, "").await,
        ["tree", "root"] => admin::tree(context, &args::greedy(args, "root")).await,
        ["user", ..] | ["u", ..] => user::route(context, &path[1..], args).await,
        ["group", ..] | ["g", ..] => group::route(context, &path[1..], args).await,
        ["track", ..] | ["t", ..] => track::route(context, &path[1..], args).await,
        _ => admin::help(context),
    }
}

/// Builds the `/stonyperms` command tree.
/// Returns the primary name and aliases for this mode.
///
/// Bridge mode must not claim `/sp` because Gate owns it; standalone has no Gate
/// and mirrors the Java standalone adapters by also answering `/sp`.
fn command_names(standalone: bool) -> Vec<String> {
    if standalone {
        vec!["stonyperms".to_owned(), "sp".to_owned()]
    } else {
        crate::COMMAND_NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }
}

#[must_use]
pub fn build(runtime: Arc<Runtime>) -> Command {
    let names = command_names(runtime.is_standalone());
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

/// How a web URL should be rendered for a command sender.
#[derive(Debug, PartialEq, Eq)]
enum UrlDisplayPlan {
    /// Non-player / console sender: emit the raw URL on its own line so terminal users can copy it.
    ConsoleRaw,
    /// In-game player: render clickable `[Open ...]` + `[Copy URL]` (for long portable URLs)
    /// or clickable short URL + `[Copy]`.
    Interactive {
        open_label: String,
        open_hover: String,
        copy_label: String,
        compact: bool,
    },
}

/// Returns `true` for portable `#data=` URLs or long links that would wrap across many chat lines.
pub(crate) fn is_compact_url(url: &str) -> bool {
    url.contains("#data=") || url.len() > 120
}

/// Truncates very long URLs cleanly for chat hover tooltips.
pub(crate) fn url_hover_preview(url: &str) -> String {
    let char_count = url.chars().count();
    if char_count <= 120 {
        return url.to_owned();
    }
    let head: String = url.chars().take(116).collect();
    format!("{head}... ({char_count} chars)")
}

fn url_display_plan(
    is_player: bool,
    button_label: &str,
    url: &str,
    hover_hint: &str,
) -> UrlDisplayPlan {
    if !is_player {
        return UrlDisplayPlan::ConsoleRaw;
    }
    let compact = is_compact_url(url);
    let label = button_label.trim();
    let open_label = if compact {
        if label.is_empty() {
            "[Open Link]".to_owned()
        } else {
            format!("[{label}]")
        }
    } else {
        url.to_owned()
    };
    let hint = if hover_hint.trim().is_empty() {
        "Click to open in browser"
    } else {
        hover_hint.trim()
    };
    let open_hover = format!("&e{hint}\n&8{}", url_hover_preview(url));
    let copy_label = if compact {
        "[Copy URL]".to_owned()
    } else {
        "[Copy]".to_owned()
    };
    UrlDisplayPlan::Interactive {
        open_label,
        open_hover,
        copy_label,
        compact,
    }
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
            "info",
            "clear",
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

    #[test]
    fn luckperms_parity_routes_are_registered() {
        let tree = spec_tree();
        let top: Vec<&str> = tree.iter().map(|spec| spec.name).collect();
        for expected in [
            "help",
            "info",
            "status",
            "sync",
            "networksync",
            "reload",
            "reloadconfig",
            "check",
            "search",
            "verbose",
            "editor",
            "applyedits",
            "tree",
            "bulkupdate",
            "export",
            "import",
            "creategroup",
            "deletegroup",
            "listgroups",
            "createtrack",
            "deletetrack",
            "listtracks",
            "user",
            "u",
            "group",
            "g",
            "track",
            "t",
            "log",
            "logs",
            "history",
        ] {
            assert!(
                top.contains(&expected),
                "missing top-level route {expected}"
            );
        }

        let user_spec = tree.iter().find(|s| s.name == "user");
        assert!(user_spec.is_some(), "missing user spec");
        if let Some(spec) = user_spec
            && let Some(target_arg) = spec.children.first()
        {
            let user_children: Vec<&str> = target_arg.children.iter().map(|s| s.name).collect();
            for expected in [
                "info",
                "permission",
                "p",
                "parent",
                "meta",
                "m",
                "promote",
                "demote",
                "showtracks",
                "clone",
                "clear",
                "editor",
            ] {
                assert!(
                    user_children.contains(&expected),
                    "missing user action {expected}"
                );
            }
        }

        let group_spec = tree.iter().find(|s| s.name == "group");
        assert!(group_spec.is_some(), "missing group spec");
        if let Some(spec) = group_spec
            && let Some(name_arg) = spec.children.iter().find(|s| s.name == "name")
        {
            let group_children: Vec<&str> = name_arg.children.iter().map(|s| s.name).collect();
            for expected in [
                "info",
                "listmembers",
                "members",
                "showtracks",
                "setweight",
                "setdisplayname",
                "rename",
                "clone",
                "clear",
                "permission",
                "p",
                "parent",
                "meta",
                "m",
                "editor",
            ] {
                assert!(
                    group_children.contains(&expected),
                    "missing group action {expected}"
                );
            }
        }

        let track_spec = tree.iter().find(|s| s.name == "track");
        assert!(track_spec.is_some(), "missing track spec");
        if let Some(spec) = track_spec
            && let Some(name_arg) = spec.children.iter().find(|s| s.name == "name")
        {
            let track_children: Vec<&str> = name_arg.children.iter().map(|s| s.name).collect();
            for expected in [
                "info", "append", "add", "insert", "remove", "clear", "rename", "clone", "editor",
            ] {
                assert!(
                    track_children.contains(&expected),
                    "missing track action {expected}"
                );
            }
        }
    }

    #[test]
    fn write_gate_accepts_write_admin_and_veto_only_when_required_is_off() {
        assert!(!write_allowed(Tri::Undefined, Tri::Undefined, true));
        assert!(write_allowed(Tri::True, Tri::Undefined, true));
        assert!(write_allowed(Tri::Undefined, Tri::True, true));
        assert!(write_allowed(Tri::False, Tri::True, true));
        assert!(write_allowed(Tri::Undefined, Tri::Undefined, false));
        assert!(!write_allowed(Tri::False, Tri::Undefined, false));
        assert!(write_allowed(Tri::False, Tri::True, false));
    }
    #[test]
    fn standalone_claims_sp_alias_but_bridge_does_not() {
        assert_eq!(command_names(true), vec!["stonyperms", "sp"]);
        assert_eq!(command_names(false), vec!["stonyperms"]);
    }

    #[test]
    fn admin_gate_requires_explicit_admin_node() {
        assert!(admin_allowed(Tri::True));
        assert!(!admin_allowed(Tri::False));
        assert!(!admin_allowed(Tri::Undefined));
    }

    #[test]
    fn read_gate_requires_write_or_admin_node() {
        assert!(read_allowed(Tri::True, Tri::Undefined));
        assert!(read_allowed(Tri::Undefined, Tri::True));
        assert!(read_allowed(Tri::False, Tri::True));
        assert!(!read_allowed(Tri::False, Tri::Undefined));
        assert!(!read_allowed(Tri::Undefined, Tri::Undefined));
        assert!(!read_allowed(Tri::False, Tri::False));
    }

    #[test]
    fn group_parent_actions_include_set_and_temp_verbs() {
        let names: Vec<&str> = group_parent_actions()
            .iter()
            .map(|spec| spec.name)
            .collect();
        for expected in [
            "info",
            "add",
            "addtemp",
            "accumulate",
            "set",
            "remove",
            "removetemp",
            "settrack",
            "cleartrack",
            "clear",
        ] {
            assert!(
                names.contains(&expected),
                "missing group parent action {expected}"
            );
        }
    }

    #[test]
    fn url_display_plan_uses_compact_buttons_for_player_portable_urls() {
        let portable = format!(
            "https://stonyperms.192015145.xyz/editor#data=sp1_{}",
            "A".repeat(400)
        );
        assert!(is_compact_url(&portable));
        assert_eq!(
            url_display_plan(false, "Open Web Editor", &portable, "Open in browser"),
            UrlDisplayPlan::ConsoleRaw
        );
        let plan = url_display_plan(true, "Open Web Editor", &portable, "Open in browser");
        assert_eq!(
            plan,
            UrlDisplayPlan::Interactive {
                open_label: "[Open Web Editor]".to_owned(),
                open_hover: format!("&eOpen in browser\n&8{}", url_hover_preview(&portable)),
                copy_label: "[Copy URL]".to_owned(),
                compact: true,
            }
        );

        let live = "https://stonyperms.192015145.xyz/editor?session=abc123";
        assert!(!is_compact_url(live));
        assert_eq!(
            url_display_plan(true, "Open Web Editor", live, "Open in browser"),
            UrlDisplayPlan::Interactive {
                open_label: live.to_owned(),
                open_hover: format!("&eOpen in browser\n&8{live}"),
                copy_label: "[Copy]".to_owned(),
                compact: false,
            }
        );
    }

    #[test]
    fn url_hover_preview_keeps_urls_up_to_120_chars_intact() {
        let len_98 = format!(
            "https://stonyperms.192015145.xyz/editor#p={}",
            "a".repeat(56)
        );
        assert_eq!(len_98.len(), 98);
        assert_eq!(url_hover_preview(&len_98), len_98);

        let len_120 = "x".repeat(120);
        assert_eq!(url_hover_preview(&len_120), len_120);

        let len_121 = "x".repeat(121);
        let truncated = url_hover_preview(&len_121);
        assert_eq!(truncated, format!("{}... (121 chars)", "x".repeat(116)));
    }
}
