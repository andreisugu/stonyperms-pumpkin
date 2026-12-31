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
    /// Sends one legacy-formatted line to the sender (rich color for players, plain text for console).
    pub(crate) fn send(&self, message: impl std::fmt::Display) {
        let rendered = message.to_string();
        if self.sender.is_player() {
            self.sender
                .send_message(TextComponent::from_legacy_string_with_code(&rendered, '&'));
        } else {
            self.sender
                .send_message(TextComponent::text(&format::strip_legacy_codes(&rendered)));
        }
    }

    /// Formats a core/API error for operator chat output, stripping bridge HTTP jargon in
    /// standalone mode while preserving status and code in bridge mode.
    pub(crate) fn format_error(&self, error: &stonyperms_core::Error) -> String {
        format::friendly_error(error, self.runtime.is_standalone())
    }

    /// Sends a formatted core/API failure line (`&c<prefix>: <error>`).
    pub(crate) fn send_err(&self, prefix: &str, error: &stonyperms_core::Error) {
        self.send(format_args!(
            "{}{prefix}: {}",
            format::ERROR,
            self.format_error(error)
        ));
    }

    /// Sends a clickable URL line for in-game players (compact `[Open ...]` + `[Copy URL]`
    /// buttons for long portable `#data=sp1_...` links, clickable short URL + `[Copy]` for
    /// live-session links) or prints the raw URL for console senders.
    pub(crate) fn send_url(&self, prefix: &str, button_label: &str, url: &str, hover_hint: &str) {
        let plan = url_display_plan(self.sender.is_player(), button_label, url, hover_hint);
        match plan {
            UrlDisplayPlan::ConsoleRaw => {
                let plain_prefix = format::strip_legacy_codes(prefix);
                if plain_prefix.is_empty() {
                    self.sender.send_message(TextComponent::text(url));
                } else {
                    self.sender
                        .send_message(TextComponent::text(&format!("{plain_prefix} {url}")));
                }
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

    /// Sends a pre-formatted multi-line card or record.
    pub(crate) fn send_record(&self, lines: &[String]) {
        for line in lines {
            self.send(line);
        }
    }

    /// Sends one help/example command line: clickable with a hover tooltip for in-game players,
    /// clean plain text for console.
    ///
    /// `command` is a full click payload starting with `/`; safe zero-argument commands pass
    /// `run_on_click = true`, templated commands pass `false` so a click inserts them into chat.
    pub(crate) fn send_command_line(
        &self,
        display_syntax: &str,
        command: &str,
        description: &str,
        run_on_click: bool,
    ) {
        match format::command_line_plan(
            self.sender.is_player(),
            display_syntax,
            command,
            description,
            run_on_click,
        ) {
            format::CommandLinePlan::ConsolePlain(line) => {
                // The console line is literal command text — example values such as
                // `"&e[EVENT] "` must survive verbatim — so it bypasses legacy `&`-code parsing.
                self.sender.send_message(TextComponent::text(&line));
            }
            format::CommandLinePlan::Interactive {
                display_syntax,
                command,
                description,
                run_on_click,
            } => {
                let action = if run_on_click { "run" } else { "insert" };
                let hover = TextComponent::from_legacy_string_with_code(
                    &format!("&eClick to {action} this command"),
                    '&',
                );
                let mut line = TextComponent::text(&display_syntax)
                    .color_named(NamedColor::Aqua)
                    .hover_show_text(hover);
                line = if run_on_click {
                    line.click_run_command(&command)
                } else {
                    line.click_suggest_command(&command)
                };
                let mut root = TextComponent::text("  ").add_child(line);
                if !description.trim().is_empty() {
                    root = root.add_child(TextComponent::from_legacy_string_with_code(
                        &format!("&7 - {description}"),
                        '&',
                    ));
                }
                self.sender.send_message(root);
            }
        }
    }

    /// Sends a horizontal button row (topic strip, pagination footer, action chips): clickable
    /// buttons for in-game players, one clean plain line for console.
    pub(crate) fn send_button_row(&self, plan: &format::ButtonRowPlan) {
        match plan {
            format::ButtonRowPlan::ConsolePlain(line) => self.send(line),
            format::ButtonRowPlan::Interactive { prefix, buttons } => {
                let mut root = if prefix.is_empty() {
                    TextComponent::text("")
                } else {
                    TextComponent::from_legacy_string_with_code(&format!("{prefix} "), '&')
                };
                for (index, button) in buttons.iter().enumerate() {
                    if index > 0 {
                        root = root.add_text(" ");
                    }
                    root = root.add_child(chat_button_component(button));
                }
                self.sender.send_message(root);
            }
        }
    }

    /// Sends the pagination footer for `current_page` of `total_pages` pages.
    pub(crate) fn send_pagination(&self, base_cmd: &str, current_page: usize, total_pages: usize) {
        let plan =
            format::pagination_plan(self.sender.is_player(), base_cmd, current_page, total_pages);
        self.send_button_row(&plan);
    }

    /// Sends an error line with clickable example suggestions and a help chip for in-game
    /// players, or the error plus plain `Try:` / `See:` lines for console.
    pub(crate) fn send_error_with_hint(&self, error: &str, topic: &str, examples: &[(&str, &str)]) {
        let normalized_error = if error.starts_with(format::PREFIX) {
            error.to_owned()
        } else if error.starts_with("&c") {
            format!("{}{error}", format::PREFIX)
        } else {
            format!("{}{error}", format::ERROR)
        };
        let plan = format::error_hint_plan(
            self.sender.is_player(),
            &normalized_error,
            crate::COMMAND_NAMES[0],
            topic,
            examples,
        );
        match plan {
            format::ErrorHintPlan::ConsolePlain { error, hints } => {
                self.send(error);
                for hint in &hints {
                    // `Try:`/`See:` hints embed literal example commands that may carry `&`
                    // codes (e.g. a quoted `"&a[VIP] "` prefix), so render them verbatim.
                    self.sender.send_message(TextComponent::text(hint));
                }
            }
            format::ErrorHintPlan::Interactive {
                error,
                examples,
                help,
            } => {
                self.send(error);
                for example in &examples {
                    self.send_button_row(&format::ButtonRowPlan::Interactive {
                        prefix: "  &7Try:&r".to_owned(),
                        buttons: vec![example.clone()],
                    });
                }
                self.send_button_row(&format::ButtonRowPlan::Interactive {
                    prefix: String::new(),
                    buttons: vec![help],
                });
            }
        }
    }

    /// Sends one listing line: a plain legacy prefix, one clickable button, and a plain suffix.
    pub(crate) fn send_link_line(&self, prefix: &str, button: &format::ChatButton, suffix: &str) {
        let head = if prefix.is_empty() {
            TextComponent::text("")
        } else {
            TextComponent::from_legacy_string_with_code(prefix, '&')
        };
        let mut root = head.add_child(chat_button_component(button));
        if !suffix.is_empty() {
            root = root.add_child(TextComponent::from_legacy_string_with_code(suffix, '&'));
        }
        self.sender.send_message(root);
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
            let msg = if self.runtime.is_standalone() {
                "StonyPerms writes are disabled on this server (standalone.write_enabled=false)."
            } else {
                "StonyPerms writes are disabled on this server (api.write_enabled=false or missing write token). Run /spg (Gate) or /spv (Velocity) on your proxy, or enable bridge.write_enabled."
            };
            self.send(format_args!("{}{msg}", format::ERROR));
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
            let write = self.runtime.check_aliased(
                uuid,
                crate::WRITE_PERMISSION,
                crate::CANONICAL_WRITE_PERMISSION,
                &contexts,
            );
            let admin = self.runtime.check_aliased(
                uuid,
                crate::ADMIN_PERMISSION,
                crate::CANONICAL_ADMIN_PERMISSION,
                &contexts,
            );
            let required = self.runtime.config().bridge.require_write_node;
            if !write_allowed(write, admin, required) {
                self.send(format_args!(
                    "{}You do not have permission (requires {} or {}).",
                    format::ERROR,
                    crate::WRITE_PERMISSION,
                    crate::CANONICAL_WRITE_PERMISSION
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
            let admin = self.runtime.check_aliased(
                uuid,
                crate::ADMIN_PERMISSION,
                crate::CANONICAL_ADMIN_PERMISSION,
                &contexts,
            );
            if !admin_allowed(admin) {
                self.send(format_args!(
                    "{}You do not have permission (requires {} or {}).",
                    format::ERROR,
                    crate::ADMIN_PERMISSION,
                    crate::CANONICAL_ADMIN_PERMISSION
                ));
                return false;
            }
        }
        true
    }

    /// Returns false after telling an unprivileged player that read/diagnostic access is required.
    ///
    /// Console and operators pass as break-glass. Non-operator players must hold either
    /// admin node spelling (`stonyperms.admin` / `stonyperms-pumpkin:admin`, likewise for
    /// write) so unprivileged players cannot read/stop/clear/paste the global verbose
    /// stream or enumerate server permissions.
    pub(crate) fn allow_read(&self) -> bool {
        let name = self.sender.get_name();
        if let Some(player) = self.online_player(&name) {
            if crate::runtime::is_operator(&player) {
                return true;
            }
            let contexts = self.runtime.contexts_for(&player);
            let uuid = crate::runtime::uuid_of(&player);
            let write = self.runtime.check_aliased(
                uuid,
                crate::WRITE_PERMISSION,
                crate::CANONICAL_WRITE_PERMISSION,
                &contexts,
            );
            let admin = self.runtime.check_aliased(
                uuid,
                crate::ADMIN_PERMISSION,
                crate::CANONICAL_ADMIN_PERMISSION,
                &contexts,
            );
            if !read_allowed(write, admin) {
                self.send(format_args!(
                    "{}You do not have permission (requires {} or {}).",
                    format::ERROR,
                    crate::CANONICAL_WRITE_PERMISSION,
                    crate::CANONICAL_ADMIN_PERMISSION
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

/// Renders one [`format::ChatButton`] as a legacy-styled, clickable text component.
///
/// Active buttons render yellow and bold, disabled buttons dark gray, and clickable buttons
/// aqua; the click event runs or suggests the button's command and the hover shows its tooltip.
pub(crate) fn chat_button_component(button: &format::ChatButton) -> TextComponent {
    let mut component = if button.active {
        TextComponent::text(&button.label)
            .color_named(NamedColor::Yellow)
            .bold(true)
    } else if button.command.is_none() {
        TextComponent::text(&button.label).color_named(NamedColor::DarkGray)
    } else {
        TextComponent::text(&button.label).color_named(NamedColor::Aqua)
    };
    if let Some(command) = &button.command {
        component = if button.run_on_click {
            component.click_run_command(command)
        } else {
            component.click_suggest_command(command)
        };
    }
    if !button.hover.is_empty() {
        component = component.hover_show_text(TextComponent::from_legacy_string_with_code(
            &button.hover,
            '&',
        ));
    }
    component
}

/// Decides whether a non-operator player has admin access from the resolved admin node.
fn admin_allowed(admin: Tri) -> bool {
    admin == Tri::True
}

/// Decides whether a non-operator player has read/diagnostic access.
///
/// Operators and console are handled before this check; non-operator players must hold either
/// admin spelling (`stonyperms.admin` / `stonyperms-pumpkin:admin`, likewise for write).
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
    /// Declared, stored, and runtime-observed permission nodes.
    Permissions,
    /// Token-aware suggestions for a greedy tail, computed per position.
    Greedy(GreedyKind),
}

/// Which token-aware greedy suggester answers a node.
#[derive(Clone, Copy)]
enum GreedyKind {
    /// `bulkupdate <scope> <action> ... [where ...] [--confirm]`
    BulkUpdate,
    /// `verbose <record|stop|paste|show|clear>`
    Verbose,
    /// `log <recent|search|userhistory|grouphistory|trackhistory|notify> ...`
    Log,
    /// `search <query> [page]`
    Search,
    /// `tree [root] [player]`
    Tree,
    /// `export [name]`
    Export,
    /// `import [luckperms] <name> [--replace]`
    Import,
}

impl GreedyKind {
    /// Candidate values for the token currently being typed.
    ///
    /// `players` carries the online player names, used where a target name completes
    /// (`log userhistory`, `tree <root> <player>`).
    fn candidates(self, input: &str, players: &[String]) -> Vec<String> {
        match self {
            Self::BulkUpdate => suggest_bulkupdate(input),
            Self::Verbose => suggest_verbose(input),
            Self::Log => suggest_log(input, players),
            Self::Search => suggest_search(input),
            Self::Tree => suggest_tree(input, players),
            Self::Export => suggest_export(input),
            Self::Import => suggest_import(input),
        }
    }
}

/// Words of `input` after the first word equal to any of `literals` (case-insensitive).
///
/// The host passes the whole command line (including the command name) as `input`, so the
/// literal is normally the second word; scanning from the start also tolerates an arguments-only
/// request.
fn words_after_literal<'a>(input: &'a str, literals: &[&str]) -> Option<Vec<&'a str>> {
    let words: Vec<&str> = input.split_whitespace().collect();
    for (index, word) in words.iter().enumerate() {
        if literals
            .iter()
            .any(|literal| word.eq_ignore_ascii_case(literal))
        {
            return Some(words[index + 1..].to_vec());
        }
    }
    None
}

/// Splits a greedy tail into the completed tokens, dropping the in-progress last token.
///
/// The last word is in progress unless the input ends with whitespace (the cursor sits after a
/// separator, so the token being completed is empty).
fn completed_tokens<'a>(input: &str, tail: &'a [&'a str]) -> &'a [&'a str] {
    let in_progress = !input.is_empty() && !input.ends_with(char::is_whitespace);
    if in_progress && !tail.is_empty() {
        &tail[..tail.len() - 1]
    } else {
        tail
    }
}

/// Byte span `(start, length)` of the final token a greedy suggester should replace.
///
/// The span is derived strictly from `input`'s trailing token — the text after the last
/// whitespace character — and never from the host-reported `remaining`: the host fills that
/// with the *entire* greedy tail typed since the greedy node (e.g. `"all delete where p"`),
/// which would otherwise make completion replace (and filter on) every token since the node.
/// When `input` ends with whitespace the token being completed is empty, so the span is
/// zero-width at the end. Multi-byte whitespace (e.g. `U+00A0`, `U+3000`) is skipped by its
/// full UTF-8 width, so `start` always lands on a character boundary.
fn greedy_token_span(input: &str) -> (usize, usize) {
    if input.is_empty() || input.ends_with(char::is_whitespace) {
        return (input.len(), 0);
    }
    match input.rfind(char::is_whitespace) {
        Some(index) => {
            let width = input[index..]
                .chars()
                .next()
                .map_or(1, |character| character.len_utf8());
            let token_start = index + width;
            (token_start, input.len() - token_start)
        }
        None => (0, input.len()),
    }
}

/// Full suggestion answer for a greedy tail: replacement `(start, length)` plus the candidates
/// filtered by the typed prefix.
///
/// `_remaining` is the greedy tail as the host reports it, but the host fills it with the
/// *entire* tail typed since the greedy node (e.g. `"all delete where p"`), not just the word
/// under the cursor, so it is deliberately not trusted. Both the replacement span and the
/// filter prefix come from `input`'s trailing token instead, which keeps completion correct
/// once the tail spans more than one token.
fn greedy_answer(
    kind: GreedyKind,
    input: &str,
    _remaining: &str,
    players: &[String],
) -> (usize, usize, Vec<String>) {
    let mut values = kind.candidates(input, players);
    let (start, length) = greedy_token_span(input);
    let typed = input[start..start + length].to_ascii_lowercase();
    values.retain(|value| value.to_ascii_lowercase().starts_with(&typed));
    (start, length, values)
}

/// Token-aware suggestions for the `bulkupdate` greedy tail.
fn suggest_bulkupdate(input: &str) -> Vec<String> {
    const SCOPES: [&str; 4] = ["all", "users", "groups", "confirm"];
    const ACTIONS: [&str; 2] = ["update", "delete"];
    const UPDATE_FIELDS: [&str; 3] = ["permission", "server", "world"];
    const CONSTRAINT_FIELDS: [&str; 4] = ["permission", "value", "server", "world"];
    const OPERATORS: [&str; 4] = ["==", "!=", "~~", "!~"];
    const REGION_OPENERS: [&str; 2] = ["where", "--confirm"];
    const AND_CONFIRM: [&str; 2] = ["and", "--confirm"];

    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
    let Some(tail) = words_after_literal(input, &["bulkupdate"]) else {
        return Vec::new();
    };
    if tail
        .iter()
        .any(|token| token.eq_ignore_ascii_case("--confirm"))
    {
        return Vec::new();
    }
    let completed = completed_tokens(input, &tail);
    let Some(scope) = completed.first() else {
        return owned(&SCOPES);
    };
    if scope.eq_ignore_ascii_case("confirm") {
        return Vec::new();
    }
    if !matches!(
        scope.to_ascii_lowercase().as_str(),
        "all" | "users" | "groups"
    ) {
        return Vec::new();
    }
    let Some(action) = completed.get(1) else {
        return owned(&ACTIONS);
    };
    let action = action.to_ascii_lowercase();
    let mut index = 2;
    if action == "update" {
        let Some(field) = completed.get(2) else {
            return owned(&UPDATE_FIELDS);
        };
        if !matches!(
            field.to_ascii_lowercase().as_str(),
            "permission" | "server" | "world"
        ) {
            return Vec::new();
        }
        if completed.get(3).is_none() {
            return Vec::new();
        }
        index = 4;
    } else if action != "delete" {
        return Vec::new();
    }

    // Constraint region: an optional `where`, then `<field> <operator> <pattern>` triples
    // separated by an optional `and`.
    let mut region_start = index;
    let mut after_where = false;
    if completed
        .get(region_start)
        .is_some_and(|token| token.eq_ignore_ascii_case("where"))
    {
        region_start += 1;
        after_where = true;
    }
    let region = &completed[region_start..];
    let mut pos = 0;
    let mut triples = 0;
    while pos + 3 <= region.len() {
        pos += 3;
        triples += 1;
        if region
            .get(pos)
            .is_some_and(|token| token.eq_ignore_ascii_case("and"))
        {
            pos += 1;
        }
    }
    let partial = &region[pos..];
    let trailing_and = pos >= region.len()
        && region
            .last()
            .is_some_and(|token| token.eq_ignore_ascii_case("and"));
    if partial.is_empty() {
        if trailing_and || (triples == 0 && after_where) {
            owned(&CONSTRAINT_FIELDS)
        } else if triples == 0 && region.is_empty() {
            owned(&REGION_OPENERS)
        } else {
            owned(&AND_CONFIRM)
        }
    } else if partial.len() == 1 {
        owned(&OPERATORS)
    } else {
        Vec::new()
    }
}

/// Token-aware suggestions for the `verbose`/`v` greedy tail.
fn suggest_verbose(input: &str) -> Vec<String> {
    const ACTIONS: [&str; 7] = ["record", "stop", "paste", "show", "clear", "on", "off"];
    let Some(tail) = words_after_literal(input, &["verbose", "v"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    if completed.is_empty() {
        return ACTIONS.iter().map(|item| (*item).to_owned()).collect();
    }
    Vec::new()
}

/// Token-aware suggestions for the `log`/`logs`/`history` greedy tail.
fn suggest_log(input: &str, players: &[String]) -> Vec<String> {
    const SUBCOMMANDS: [&str; 6] = [
        "recent",
        "search",
        "userhistory",
        "grouphistory",
        "trackhistory",
        "notify",
    ];
    let Some(tail) = words_after_literal(input, &["log", "logs", "history"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    match completed {
        [] => SUBCOMMANDS.iter().map(|item| (*item).to_owned()).collect(),
        [first] if first.eq_ignore_ascii_case("userhistory") => players.to_vec(),
        [first] if first.eq_ignore_ascii_case("recent") => {
            vec!["10".to_owned(), "20".to_owned(), "50".to_owned()]
        }
        [first] if first.eq_ignore_ascii_case("notify") => {
            vec!["on".to_owned(), "off".to_owned()]
        }
        _ => Vec::new(),
    }
}

/// Token-aware suggestions for the `search` greedy tail: page numbers once a query exists.
fn suggest_search(input: &str) -> Vec<String> {
    let Some(tail) = words_after_literal(input, &["search"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    if completed.is_empty() {
        return Vec::new();
    }
    vec![
        "1".to_owned(),
        "2".to_owned(),
        "3".to_owned(),
        "4".to_owned(),
        "5".to_owned(),
    ]
}

/// Token-aware suggestions for the `tree` greedy tail: the root, then online players.
fn suggest_tree(input: &str, players: &[String]) -> Vec<String> {
    let Some(tail) = words_after_literal(input, &["tree"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    match completed.len() {
        0 => vec![".".to_owned()],
        1 => players.to_vec(),
        _ => Vec::new(),
    }
}

/// Token-aware suggestions for the `export` greedy tail.
fn suggest_export(input: &str) -> Vec<String> {
    let Some(tail) = words_after_literal(input, &["export"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    if completed.is_empty() {
        return vec!["backup.json".to_owned(), "backup.json.gz".to_owned()];
    }
    Vec::new()
}

/// Token-aware suggestions for the `import` greedy tail.
fn suggest_import(input: &str) -> Vec<String> {
    let Some(tail) = words_after_literal(input, &["import"]) else {
        return Vec::new();
    };
    let completed = completed_tokens(input, &tail);
    if completed.is_empty() {
        return vec!["luckperms".to_owned()];
    }
    if completed
        .iter()
        .any(|token| token.eq_ignore_ascii_case("--replace"))
    {
        return Vec::new();
    }
    match completed {
        [first] if first.eq_ignore_ascii_case("luckperms") => Vec::new(),
        _ => vec!["--replace".to_owned()],
    }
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

/// A greedy argument with a custom suggester.
fn greedy_from(name: &'static str, suggestions: Suggestions) -> Spec {
    Spec {
        name,
        kind: Kind::Greedy,
        suggestions,
        children: Vec::new(),
    }
}

/// A greedy argument with a token-aware suggester.
fn greedy_with(name: &'static str, kind: GreedyKind) -> Spec {
    greedy_from(name, Suggestions::Greedy(kind))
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

/// `name <group> [contexts...]` for the removal verbs, which take no duration.
fn parent_remove_verb(name: &'static str) -> Spec {
    lit_with(name, vec![word("group").with_child(greedy("rest"))])
}

/// Player-name suggestions, shared by every `<player>`/`<target>` argument.
const PLAYERS: Suggestions = Suggestions::OnlinePlayers;
/// Duration suggestions, mirroring the bridge's tab completion.
const DURATIONS: Suggestions = Suggestions::Fixed(&["30d", "7d", "24h", "1h", "permanent"]);
/// `clear` scopes.
const SCOPES: Suggestions = Suggestions::Fixed(&["all", "permissions", "parents", "meta"]);
/// Help topics and pages offered by `/stonyperms help <topic>` and `/stonyperms ? <topic>`.
pub(crate) const HELP_TOPICS: &[&str] = &[
    "1",
    "2",
    "3",
    "4",
    "general",
    "user",
    "group",
    "track",
    "meta",
    "bulkupdate",
    "editor",
    "log",
    "contexts",
];

fn permission_actions() -> Vec<Spec> {
    // Use greedy tails for `<node>` so Brigadier accepts colons (`minecraft:command.*`,
    // `pumpkin:command.*`, `stonyperms-pumpkin:*`) without requiring quotes.
    vec![
        lit_with("info", vec![word("page")]),
        lit_with("check", vec![greedy_from("node", Suggestions::Permissions)]),
        lit_with("set", vec![greedy_from("node", Suggestions::Permissions)]),
        lit_with(
            "settemp",
            vec![greedy_from("node", Suggestions::Permissions)],
        ),
        lit_with("unset", vec![greedy_from("node", Suggestions::Permissions)]),
        lit_with(
            "unsettemp",
            vec![greedy_from("node", Suggestions::Permissions)],
        ),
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
        parent_remove_verb("remove"),
        parent_remove_verb("removetemp"),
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
        parent_remove_verb("remove"),
        parent_remove_verb("removetemp"),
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
            lit_with("permissions", permission_actions()),
            lit_with("perms", permission_actions()),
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
                lit_with("permissions", permission_actions()),
                lit_with("perms", permission_actions()),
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
        lit_with(
            "help",
            vec![word_from("topic", Suggestions::Fixed(HELP_TOPICS))],
        ),
        lit_with(
            "?",
            vec![word_from("topic", Suggestions::Fixed(HELP_TOPICS))],
        ),
        lit_with("refresh", vec![word_from("player", PLAYERS)]),
        lit_with(
            "check",
            vec![
                word_from("player", PLAYERS)
                    .with_child(greedy_from("permission", Suggestions::Permissions)),
            ],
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
        lit_with(
            "bulkupdate",
            vec![greedy_with("args", GreedyKind::BulkUpdate)],
        ),
        lit_with("verbose", vec![greedy_with("args", GreedyKind::Verbose)]),
        lit_with("v", vec![greedy_with("args", GreedyKind::Verbose)]),
        lit_with("export", vec![greedy_with("name", GreedyKind::Export)]),
        lit_with("import", vec![greedy_with("name", GreedyKind::Import)]),
        lit_with("search", vec![greedy_with("query", GreedyKind::Search)]),
        lit_with("applyedits", vec![greedy("code")]),
        lit_with("applyedit", vec![greedy("code")]),
        lit_with("tree", vec![greedy_with("root", GreedyKind::Tree)]),
        lit_with("log", vec![greedy_with("filters", GreedyKind::Log)]),
        lit_with("logs", vec![greedy_with("filters", GreedyKind::Log)]),
        lit_with("history", vec![greedy_with("filters", GreedyKind::Log)]),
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
        suggestions => node.suggest(Suggester {
            runtime: runtime.clone(),
            suggestions,
        }),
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
    runtime: Arc<Runtime>,
    suggestions: Suggestions,
}

impl CommandSuggestionHandler for Suggester {
    async fn suggest(
        &self,
        _sender: CommandSender,
        server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        // Greedy tails compute their own replacement span for the final token, because the
        // host-provided `start` points at the beginning of the whole greedy argument.
        if let Suggestions::Greedy(kind) = self.suggestions {
            let players: Vec<String> = server
                .get_all_players()
                .iter()
                .map(pumpkin_plugin_api::Player::get_name)
                .collect();
            let (start, length, values) =
                greedy_answer(kind, &request.input, &request.remaining, &players);
            return CommandSuggestions {
                start: u32::try_from(start).unwrap_or(0),
                length: u32::try_from(length).unwrap_or(0),
                values: values
                    .into_iter()
                    .map(|value| CommandSuggestion {
                        value,
                        tooltip: None,
                    })
                    .collect(),
            };
        }
        let mut values: Vec<String> = match self.suggestions {
            Suggestions::None => Vec::new(),
            Suggestions::Fixed(items) => items.iter().map(|item| (*item).to_owned()).collect(),
            Suggestions::OnlinePlayers => server
                .get_all_players()
                .iter()
                .map(pumpkin_plugin_api::Player::get_name)
                .collect(),
            Suggestions::Permissions => {
                let all = self.runtime.known_permissions();
                let (start, length, values) =
                    permission_answer(&all, &request.input, &request.remaining);
                return CommandSuggestions {
                    start: u32::try_from(start).unwrap_or(0),
                    length: u32::try_from(length).unwrap_or(0),
                    values: values
                        .into_iter()
                        .map(|value| CommandSuggestion {
                            value,
                            tooltip: None,
                        })
                        .collect(),
                };
            }
            Suggestions::Greedy(_) => Vec::new(),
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

/// Suggestion answer for a greedy `<node>`/`<permission>` tail.
///
/// Only the first token is completed as a permission node; once whitespace follows the node,
/// suggestions stop so trailing `[true|false] [duration] [contexts...]` arguments are never
/// overwritten.
fn permission_answer(all: &[String], input: &str, remaining: &str) -> (usize, usize, Vec<String>) {
    if remaining.trim_start().contains(char::is_whitespace) {
        return (input.len(), 0, Vec::new());
    }
    let (start, length) = greedy_token_span(input);
    let typed = &input[start..start + length];
    (start, length, suggest_permissions_from(all, typed))
}

/// Filters and ranks permission suggestions (prefix matches first, then substring).
pub(crate) fn suggest_permissions_from(all: &[String], typed: &str) -> Vec<String> {
    const LIMIT: usize = 50;
    let q = typed.trim().to_ascii_lowercase();
    if q.is_empty() {
        return all.iter().take(LIMIT).cloned().collect();
    }
    let mut prefix = Vec::new();
    let mut contains = Vec::new();
    for perm in all {
        let lower = perm.to_ascii_lowercase();
        if lower.starts_with(&q) {
            prefix.push(perm.clone());
        } else if lower.contains(&q) {
            contains.push(perm.clone());
        }
    }
    prefix.extend(contains);
    prefix.truncate(LIMIT);
    prefix
}

async fn route(context: &Ctx<'_>, path: &[&'static str], args: &ConsumedArgs) {
    match path {
        [] | ["help"] | ["?"] => admin::help(context, ""),
        ["help", "topic"] | ["?", "topic"] => {
            admin::help(context, &args::word(args, "topic"));
        }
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
        // Bare write commands answer with their own usage plus examples instead of falling
        // through to the general help wall.
        ["bulkupdate"] => admin::bulk_update(context, "").await,
        ["bulkupdate", "args"] => admin::bulk_update(context, &args::greedy(args, "args")).await,
        ["search"] => admin::search(context, "").await,
        ["search", "query"] => admin::search(context, &args::greedy(args, "query")).await,
        ["applyedits"] | ["applyedit"] => admin::apply_edits(context, "").await,
        ["applyedits", "code"] | ["applyedit", "code"] => {
            admin::apply_edits(context, &args::greedy(args, "code")).await;
        }
        ["tree"] => admin::tree(context, "").await,
        ["tree", "root"] => admin::tree(context, &args::greedy(args, "root")).await,
        ["user", ..] | ["u", ..] => user::route(context, &path[1..], args).await,
        ["group", ..] | ["g", ..] => group::route(context, &path[1..], args).await,
        ["track", ..] | ["t", ..] => track::route(context, &path[1..], args).await,
        _ => admin::help(context, ""),
    }
}

/// Returns the primary name and aliases for this mode.
///
/// Game servers answer both `/stonyperms` and `/sp` in standalone and bridge modes;
/// proxies use `/spg` (Gate) and `/spv` (Velocity) so proxy commands never shadow backends.
fn command_names(_standalone: bool) -> Vec<String> {
    crate::COMMAND_NAMES
        .iter()
        .map(|name| (*name).to_owned())
        .collect()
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
    fn both_modes_claim_stonyperms_and_sp_aliases() {
        assert_eq!(command_names(true), vec!["stonyperms", "sp"]);
        assert_eq!(command_names(false), vec!["stonyperms", "sp"]);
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

    #[test]
    fn help_node_accepts_a_topic_argument() {
        let tree = spec_tree();
        for root in ["help", "?"] {
            let spec = tree
                .iter()
                .find(|spec| spec.name == root)
                .unwrap_or_else(|| unreachable!("missing {root} spec"));
            let topic = spec
                .children
                .iter()
                .find(|child| child.name == "topic")
                .unwrap_or_else(|| unreachable!("{root} must accept a topic argument"));
            assert!(matches!(topic.kind, Kind::Word), "{root} topic is a word");
            let offers_topics = match topic.suggestions {
                Suggestions::Fixed(items) => items == HELP_TOPICS,
                _ => false,
            };
            assert!(
                offers_topics,
                "{root} must offer HELP_TOPICS as topic suggestions"
            );
        }
    }

    #[test]
    fn greedy_bulkupdate_suggests_by_position() {
        // Scope position offers every scope plus the confirm verb.
        let (start, length, values) =
            greedy_answer(GreedyKind::BulkUpdate, "sp bulkupdate ", "", &[]);
        assert_eq!((start, length), (14, 0));
        assert_eq!(values, vec!["all", "users", "groups", "confirm"]);

        // Action position.
        let (_, _, values) = greedy_answer(GreedyKind::BulkUpdate, "sp bulkupdate users ", "", &[]);
        assert_eq!(values, vec!["update", "delete"]);

        // Update field position.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate users update ",
            "",
            &[],
        );
        assert_eq!(values, vec!["permission", "server", "world"]);

        // The typed prefix filters the candidates, and the span covers exactly the last token.
        let (start, length, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate users update s",
            "s",
            &[],
        );
        assert_eq!((start, length), (27, 1));
        assert_eq!(values, vec!["server"]);

        // After the value: `where` or `--confirm`.
        let (_, _, values) =
            greedy_answer(GreedyKind::BulkUpdate, "sp bulkupdate all delete ", "", &[]);
        assert_eq!(values, vec!["where", "--confirm"]);

        // After `where`: constraint fields.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete where ",
            "",
            &[],
        );
        assert_eq!(values, vec!["permission", "value", "server", "world"]);

        // After a constraint field: operators.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete where permission ",
            "",
            &[],
        );
        assert_eq!(values, vec!["==", "!=", "~~", "!~"]);

        // After a complete constraint: `and` or `--confirm`.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete where permission == foo ",
            "",
            &[],
        );
        assert_eq!(values, vec!["and", "--confirm"]);

        // After `and`: the next constraint's fields.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete where permission == foo and ",
            "",
            &[],
        );
        assert_eq!(values, vec!["permission", "value", "server", "world"]);

        // Quoted constraints without `where` behave the same.
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete permission ",
            "",
            &[],
        );
        assert_eq!(values, vec!["==", "!=", "~~", "!~"]);

        // A confirm code is free text, and `--confirm` ends the command.
        let (_, _, values) =
            greedy_answer(GreedyKind::BulkUpdate, "sp bulkupdate confirm ", "", &[]);
        assert!(values.is_empty());
        let (_, _, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "sp bulkupdate all delete --confirm ",
            "",
            &[],
        );
        assert!(values.is_empty());
    }

    #[test]
    fn greedy_verbose_log_import_export_suggest_by_position() {
        let actions = vec!["record", "stop", "paste", "show", "clear", "on", "off"];
        let (_, _, values) = greedy_answer(GreedyKind::Verbose, "sp verbose ", "", &[]);
        assert_eq!(values, actions);
        let (_, _, values) = greedy_answer(GreedyKind::Verbose, "sp v ", "", &[]);
        assert_eq!(values, actions);
        let (_, _, values) = greedy_answer(GreedyKind::Verbose, "sp verbose record ", "", &[]);
        assert!(values.is_empty(), "recording takes no further token");

        let (_, _, values) = greedy_answer(GreedyKind::Log, "sp log ", "", &[]);
        assert_eq!(
            values,
            vec![
                "recent",
                "search",
                "userhistory",
                "grouphistory",
                "trackhistory",
                "notify"
            ]
        );
        let players = vec!["Notch".to_owned()];
        let (_, _, values) = greedy_answer(GreedyKind::Log, "sp log userhistory ", "", &players);
        assert_eq!(values, vec!["Notch"]);
        let (_, _, values) = greedy_answer(GreedyKind::Log, "sp history recent ", "", &[]);
        assert_eq!(values, vec!["10", "20", "50"]);
        let (_, _, values) = greedy_answer(GreedyKind::Log, "sp logs notify ", "", &[]);
        assert_eq!(values, vec!["on", "off"]);

        let (_, _, values) = greedy_answer(GreedyKind::Export, "sp export ", "", &[]);
        assert_eq!(values, vec!["backup.json", "backup.json.gz"]);
        let (_, _, values) = greedy_answer(GreedyKind::Export, "sp export backup.json ", "", &[]);
        assert!(values.is_empty());

        let (_, _, values) = greedy_answer(GreedyKind::Import, "sp import ", "", &[]);
        assert_eq!(values, vec!["luckperms"]);
        let (_, _, values) = greedy_answer(GreedyKind::Import, "sp import luckperms ", "", &[]);
        assert!(values.is_empty(), "the file name is free text");
        let (_, _, values) = greedy_answer(GreedyKind::Import, "sp import backup.json ", "", &[]);
        assert_eq!(values, vec!["--replace"]);
        let (_, _, values) = greedy_answer(
            GreedyKind::Import,
            "sp import backup.json --replace ",
            "",
            &[],
        );
        assert!(values.is_empty());
    }

    #[test]
    fn greedy_search_and_tree_suggest_by_position() {
        let (_, _, values) = greedy_answer(GreedyKind::Search, "sp search ", "", &[]);
        assert!(values.is_empty(), "the query is free text");
        let (_, _, values) = greedy_answer(GreedyKind::Search, "sp search vip ", "", &[]);
        assert_eq!(values, vec!["1", "2", "3", "4", "5"]);
        let (start, length, values) =
            greedy_answer(GreedyKind::Search, "sp search vip 2", "2", &[]);
        assert_eq!((start, length), (14, 1));
        assert_eq!(values, vec!["2"]);

        let (_, _, values) = greedy_answer(GreedyKind::Tree, "sp tree ", "", &[]);
        assert_eq!(values, vec!["."]);
        let players = vec!["Notch".to_owned()];
        let (_, _, values) = greedy_answer(GreedyKind::Tree, "sp tree . ", "", &players);
        assert_eq!(values, vec!["Notch"]);
    }

    #[test]
    fn greedy_token_span_reports_exact_replacement_offsets() {
        assert_eq!(greedy_token_span("sp bulkupdate users"), (14, 5));
        assert_eq!(greedy_token_span("sp bulkupdate "), (14, 0));
        assert_eq!(greedy_token_span(""), (0, 0));
        assert_eq!(
            greedy_token_span("sp bulkupdate all delete where permission == foo and server"),
            (53, 6)
        );
        // A trailing separator means the token being completed is empty at the end.
        assert_eq!(greedy_token_span("sp import luckperms "), (20, 0));
        // Multi-byte whitespace is skipped by its full UTF-8 width, so `start` lands on the
        // next character boundary instead of splitting a character.
        assert_eq!(greedy_token_span("sp bulkupdate\u{00A0}users"), (15, 5));
        assert_eq!(greedy_token_span("sp export\u{3000}name"), (12, 4));
    }

    #[test]
    fn greedy_answer_ignores_multi_token_remaining_and_completes_trailing_word() {
        // The host reports the *entire* greedy tail in `remaining`, so the span and the filter
        // must come from `input`'s trailing token alone — a multi-token `remaining` must not
        // wipe out the suggestions or replace earlier tokens.

        // Multi-token tail with a partial final word: "p" completes to "permission".
        let (start, length, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "/stonyperms bulkupdate all delete where p",
            "all delete where p",
            &[],
        );
        assert_eq!((start, length), (40, 1));
        assert_eq!(values, vec!["permission"]);

        // Trailing whitespace: the token being completed is empty, so every constraint field
        // is offered and nothing is replaced.
        let (start, length, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "/stonyperms bulkupdate all delete where ",
            "all delete where ",
            &[],
        );
        assert_eq!((start, length), (40, 0));
        assert_eq!(values, vec!["permission", "value", "server", "world"]);

        // Multi-byte whitespace (U+00A0, two bytes) before the final token: the span start must
        // land on the next character boundary, never mid-character.
        let (start, length, values) = greedy_answer(
            GreedyKind::BulkUpdate,
            "/stonyperms bulkupdate all delete where\u{00A0}p",
            "all delete where\u{00A0}p",
            &[],
        );
        assert_eq!((start, length), (41, 1));
        assert_eq!(values, vec!["permission"]);
    }

    #[test]
    fn suggest_permissions_returns_only_declared_and_observed_nodes() {
        let cfg = stonyperms_core::Config {
            mode: stonyperms_core::config::Mode::Bridge,
            ..stonyperms_core::Config::default()
        };
        let rt = Runtime::bridge(cfg, std::path::PathBuf::from("/tmp/sp-obs-test"));
        let initial = rt.known_permissions();
        assert!(initial.contains(&"stonyperms-pumpkin:admin".to_owned()));
        assert!(!initial.iter().any(|p| p.starts_with("gate.")));
        assert!(!initial.iter().any(|p| p.starts_with("minecraft:")));
        assert!(!initial.iter().any(|p| p.starts_with("minecraft.")));

        rt.record_observed_permission("minecraft:command.gamemode");
        rt.record_observed_permission("myplugin:fly");
        rt.record_observed_permission("   ");
        rt.record_observed_permission(&"x".repeat(257));
        assert_eq!(
            rt.observed_permissions(),
            vec!["minecraft:command.gamemode", "myplugin:fly"]
        );

        let all = rt.known_permissions();
        assert_eq!(
            suggest_permissions_from(&all, "gamemode"),
            vec!["minecraft:command.gamemode"]
        );
        assert_eq!(
            suggest_permissions_from(&all, "myplugin"),
            vec!["myplugin:fly"]
        );

        let (start, length, values) = permission_answer(
            &all,
            "/sp group default permission set minecraft:command.ga",
            "minecraft:command.ga",
        );
        assert_eq!((start, length), (33, 20));
        assert_eq!(values, vec!["minecraft:command.gamemode"]);

        let (start, length, values) = permission_answer(
            &all,
            "/sp group default permission set minecraft:command.gamemode ",
            "minecraft:command.gamemode ",
        );
        assert_eq!((start, length), (60, 0));
        assert!(values.is_empty());

        let (start, length, values) = permission_answer(
            &all,
            "/sp check ProbePlayer stonyperms-pumpkin:",
            "stonyperms-pumpkin:",
        );
        assert_eq!((start, length), (22, 19));
        assert!(values.contains(&"stonyperms-pumpkin:admin".to_owned()));
        assert!(values.contains(&"stonyperms-pumpkin:write".to_owned()));
    }
}
