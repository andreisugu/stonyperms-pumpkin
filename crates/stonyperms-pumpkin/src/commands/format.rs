//! Colour codes and shared message formatting.
//!
//! The Pumpkin adapter keeps the legacy `&`-code convention this crate already used, while the
//! message text, ordering, and paging follow the Paper/Fabric bridge.

/// Canonical brand prefix matching Gate and Java single-line messages.
pub(crate) const PREFIX: &str = "&6[SP]&r ";
/// Success prefix and colour.
pub(crate) const OK: &str = "&6[SP]&r &a";
/// Advisory prefix and colour.
pub(crate) const WARNING: &str = "&6[SP]&r &e";
/// Failure prefix and colour.
pub(crate) const ERROR: &str = "&6[SP]&r &c";
/// Horizontal card divider matching Gate and Java.
pub(crate) const SEPARATOR: &str = "&8----------------------------------------&r";

/// Strips legacy `&x` / `§x` formatting codes for plain console output and visible width checks.
pub(crate) fn strip_legacy_codes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if (ch == '&' || ch == '§')
            && let Some(&next) = chars.peek()
        {
            let lower = next.to_ascii_lowercase();
            if lower.is_ascii_hexdigit() || matches!(lower, 'k'..='o' | 'r') {
                let _ = chars.next();
                continue;
            }
        }
        out.push(ch);
    }
    out
}

/// Centered header bar matching Gate and Java's ~48-char Minecraft chat width.
pub(crate) fn header(title: &str) -> String {
    let visible = strip_legacy_codes(title).chars().count();
    let pad = 48usize
        .saturating_sub(visible.saturating_add(2))
        .div_euclid(2)
        .clamp(3, 8);
    let bars = "=".repeat(pad);
    format!("&b{bars} &e&l{title} &b{bars}&r")
}

/// Subsection header matching Gate and Java's card chrome.
pub(crate) fn sub_header(title: &str) -> String {
    format!("&3> &b&l{title}:&r")
}

/// Colored boolean value matching Gate and Java's palette.
pub(crate) const fn format_bool(value: bool) -> &'static str {
    if value { "&atrue&r" } else { "&cfalse&r" }
}

/// Formats a core/API error for operator chat output.
///
/// Standalone mode reuses [`stonyperms_core::Error::Api`] internally so mutations share the same
/// error taxonomy as the HTTP hub. Showing `"api error 404 (group_not_found): ..."` to a
/// standalone server operator leaks bridge jargon, so standalone mode strips the HTTP wrapper and
/// shows just the message when non-empty.
pub(crate) fn friendly_error(error: &stonyperms_core::Error, standalone: bool) -> String {
    if standalone
        && let stonyperms_core::Error::Api { message, .. } = error
        && !message.trim().is_empty()
    {
        return message.clone();
    }
    error.to_string()
}

/// Formats the standalone storage source shown by `/stonyperms status`.
///
/// Inside Pumpkin's WASI sandbox `data_folder` is `"data"` and the default `storage_dir` is also
/// `"data"`, so displaying the raw joined path prints a confusing `"data/data"`. When
/// `storage_source` lives inside `data_folder`, show the plugin-folder-relative path paired with
/// the backend type (e.g. `"json (data)"` or `"sqlite (data/stonyperms.db)"`).
pub(crate) fn standalone_storage_source(
    storage_type: &str,
    data_folder: &std::path::Path,
    storage_source: &std::path::Path,
) -> String {
    let kind = storage_type.trim();
    let display_path = storage_source
        .strip_prefix(data_folder)
        .ok()
        .filter(|rel| !rel.as_os_str().is_empty())
        .unwrap_or(storage_source);
    if kind.is_empty() {
        display_path.display().to_string()
    } else {
        format!("{kind} ({})", display_path.display())
    }
}

/// Rows per page in the `info` listings, matching the bridge's `INFO_PER_PAGE`.
pub(crate) const PER_PAGE: usize = 15;

/// A resolved page of `total` rows.
pub(crate) struct Page {
    /// Page actually shown, clamped to the last page.
    pub(crate) number: usize,
    /// Total number of pages, at least one.
    pub(crate) total: usize,
    /// Inclusive start offset into the rows.
    pub(crate) start: usize,
    /// Exclusive end offset into the rows.
    pub(crate) end: usize,
}

/// Clamps a requested page into `1..=pages(total)` and returns its slice bounds.
pub(crate) fn page(requested: usize, total: usize) -> Page {
    let pages = total.div_ceil(PER_PAGE).max(1);
    let number = requested.clamp(1, pages);
    let start = (number - 1) * PER_PAGE;
    Page {
        number,
        total: pages,
        start,
        end: total.min(start + PER_PAGE),
    }
}

/// Formats the `(expires in ...)`/`(expired)` suffix used next to nodes and parents.
pub(crate) fn expiry_suffix(expiry: i64, now: i64) -> String {
    if expiry <= 0 {
        return String::new();
    }
    let remaining = expiry - now;
    if remaining > 0 {
        format!(" (expires in {})", super::args::format_duration(remaining))
    } else {
        " (expired)".to_owned()
    }
}

/// One clickable button in a horizontal row (topic strip, pagination footer, or action chip).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatButton {
    /// Visible label, e.g. `[user]` or `[◀ Prev]`.
    pub(crate) label: String,
    /// Command to run or suggest; `None` renders the button disabled.
    pub(crate) command: Option<String>,
    /// Hover tooltip text (legacy `&` codes).
    pub(crate) hover: String,
    /// True to run the command on click, false to suggest it into chat.
    pub(crate) run_on_click: bool,
    /// True when the button marks the current page or topic (rendered highlighted).
    pub(crate) active: bool,
}

impl ChatButton {
    /// A button that runs `command` on click.
    pub(crate) fn run(label: &str, command: &str, hover: &str) -> Self {
        Self {
            label: label.to_owned(),
            command: Some(command.to_owned()),
            hover: hover.to_owned(),
            run_on_click: true,
            active: false,
        }
    }

    /// A button that suggests `command` into chat on click.
    pub(crate) fn suggest(label: &str, command: &str, hover: &str) -> Self {
        Self {
            label: label.to_owned(),
            command: Some(command.to_owned()),
            hover: hover.to_owned(),
            run_on_click: false,
            active: false,
        }
    }

    /// A disabled button; `active` marks the current page or topic.
    pub(crate) fn disabled(label: &str, active: bool) -> Self {
        Self {
            label: label.to_owned(),
            command: None,
            hover: String::new(),
            run_on_click: false,
            active,
        }
    }
}

/// How one help/example command line should be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CommandLinePlan {
    /// Console: clean plain text `  <display> - <description>` (or just `  <display>`).
    ConsolePlain(String),
    /// Player: clickable command line with a hover tooltip.
    Interactive {
        /// Syntax shown to the sender, e.g. `/stonyperms search <query>`.
        display_syntax: String,
        /// Command inserted or run on click (a full payload starting with `/`).
        command: String,
        /// Short description appended after an en dash.
        description: String,
        /// True to run the command on click, false to suggest it into chat.
        run_on_click: bool,
    },
}

/// Plans one command help/example line for the sender's audience.
///
/// Console receives bracket-free plain text; players receive the clickable display syntax.
pub(crate) fn command_line_plan(
    is_player: bool,
    display_syntax: &str,
    command: &str,
    description: &str,
    run_on_click: bool,
) -> CommandLinePlan {
    if !is_player {
        let line = if description.trim().is_empty() {
            format!("  {display_syntax}")
        } else {
            format!("  {display_syntax} - {description}")
        };
        return CommandLinePlan::ConsolePlain(line);
    }
    CommandLinePlan::Interactive {
        display_syntax: display_syntax.to_owned(),
        command: command.to_owned(),
        description: description.to_owned(),
        run_on_click,
    }
}

/// How a horizontal button row should be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ButtonRowPlan {
    /// Console: one clean plain line with no bracket spam.
    ConsolePlain(String),
    /// Player: an optional prefix followed by spaced clickable buttons.
    Interactive {
        /// Legacy-formatted prefix, e.g. `Topics:` (may be empty).
        prefix: String,
        /// Buttons rendered left to right, separated by spaces.
        buttons: Vec<ChatButton>,
    },
}

/// The nine canonical help topics with their compact topic-strip labels, in display order.
pub(crate) const TOPIC_STRIP: [(&str, &str); 9] = [
    ("general", "general"),
    ("user", "user"),
    ("group", "group"),
    ("track", "track"),
    ("meta", "meta"),
    ("bulkupdate", "bulk"),
    ("editor", "editor"),
    ("log", "log"),
    ("contexts", "ctx"),
];

/// Builds the pagination footer buttons: `[◀ Prev]`, a window of page buttons, and `[Next ▶]`.
///
/// All pages are offered while `total_pages <= 7`; beyond that the row windows around the
/// current page as `1 … page-1 [page] page+1 … total`. `base_cmd` is the command prefix
/// without a leading slash (e.g. `stonyperms help`); page buttons run `/<base_cmd> <page>`.
pub(crate) fn pagination_buttons(
    base_cmd: &str,
    current_page: usize,
    total_pages: usize,
) -> Vec<ChatButton> {
    let total = total_pages.max(1);
    let current = current_page.clamp(1, total);
    let mut buttons = Vec::new();
    if current > 1 {
        buttons.push(ChatButton::run(
            "[◀ Prev]",
            &format!("/{base_cmd} {}", current - 1),
            &format!("Go to page {}", current - 1),
        ));
    } else {
        buttons.push(ChatButton::disabled("[◀ Prev]", false));
    }
    let page_button = |page: usize| {
        if page == current {
            ChatButton::disabled(&format!("[{page}]"), true)
        } else {
            ChatButton::run(
                &format!("[{page}]"),
                &format!("/{base_cmd} {page}"),
                &format!("Go to page {page}"),
            )
        }
    };
    if total <= 7 {
        for page in 1..=total {
            buttons.push(page_button(page));
        }
    } else {
        buttons.push(page_button(1));
        let low = (current - 1).max(2);
        let high = (current + 1).min(total - 1);
        if low > 2 {
            buttons.push(ChatButton::disabled("…", false));
        }
        for page in low..=high {
            buttons.push(page_button(page));
        }
        if high < total - 1 {
            buttons.push(ChatButton::disabled("…", false));
        }
        buttons.push(page_button(total));
    }
    if current < total {
        buttons.push(ChatButton::run(
            "[Next ▶]",
            &format!("/{base_cmd} {}", current + 1),
            &format!("Go to page {}", current + 1),
        ));
    } else {
        buttons.push(ChatButton::disabled("[Next ▶]", false));
    }
    buttons
}

/// Plans the pagination footer for the sender's audience.
///
/// Players receive the clickable button row; console receives one plain `Page X/Y` hint line.
pub(crate) fn pagination_plan(
    is_player: bool,
    base_cmd: &str,
    current_page: usize,
    total_pages: usize,
) -> ButtonRowPlan {
    let total = total_pages.max(1);
    let current = current_page.clamp(1, total);
    if !is_player {
        let mut line = format!("Page {current}/{total}");
        if current < total {
            line.push_str(&format!(" - run /{base_cmd} {} for more.", current + 1));
        }
        return ButtonRowPlan::ConsolePlain(line);
    }
    ButtonRowPlan::Interactive {
        prefix: String::new(),
        buttons: pagination_buttons(base_cmd, current, total),
    }
}

/// Plans the help topic strip: clickable `[topic]` chips for players (current topic highlighted
/// and not clickable), one plain comma-separated line for console.
///
/// `base_cmd` is the command prefix without a leading slash (e.g. `stonyperms`).
pub(crate) fn topic_strip_plan(is_player: bool, base_cmd: &str, current: &str) -> ButtonRowPlan {
    if !is_player {
        let names = TOPIC_STRIP
            .iter()
            .map(|(topic, _)| *topic)
            .collect::<Vec<_>>()
            .join(", ");
        return ButtonRowPlan::ConsolePlain(format!("Topics: {names}"));
    }
    let buttons = TOPIC_STRIP
        .iter()
        .map(|(topic, label)| {
            if *topic == current {
                ChatButton::disabled(&format!("[{label}]"), true)
            } else {
                ChatButton::run(
                    &format!("[{label}]"),
                    &format!("/{base_cmd} help {topic}"),
                    &format!("Show the {topic} help topic"),
                )
            }
        })
        .collect();
    ButtonRowPlan::Interactive {
        prefix: "&7Topics:&r".to_owned(),
        buttons,
    }
}

/// How an error-plus-hints message should be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ErrorHintPlan {
    /// Console: the error line followed by plain `  Try: ...` / `  See: ...` hints.
    ConsolePlain {
        /// Primary error line (already legacy-coloured).
        error: String,
        /// Plain hint lines, e.g. `  Try: /stonyperms ...`.
        hints: Vec<String>,
    },
    /// Player: error line, clickable example suggestions, and a help chip.
    Interactive {
        /// Primary error line (already legacy-coloured).
        error: String,
        /// Clickable example buttons (suggest on click).
        examples: Vec<ChatButton>,
        /// `[Help: <topic>]` or `[Help Index]` chip (runs on click).
        help: ChatButton,
    },
}

/// Plans an error message with usage hints for the sender's audience.
///
/// `base_cmd` is the command prefix without a leading slash (e.g. `stonyperms`); `topic` is the
/// help topic the `[Help]` chip opens (empty opens the help index). Each example is a
/// `(command, description)` pair where the command is a full click payload starting with `/`.
pub(crate) fn error_hint_plan(
    is_player: bool,
    error: &str,
    base_cmd: &str,
    topic: &str,
    examples: &[(&str, &str)],
) -> ErrorHintPlan {
    if !is_player {
        let mut hints: Vec<String> = examples
            .iter()
            .map(|(command, _)| format!("  Try: {command}"))
            .collect();
        let see = if topic.trim().is_empty() {
            format!("  See: /{base_cmd} help")
        } else {
            format!("  See: /{base_cmd} help {topic}")
        };
        hints.push(see);
        return ErrorHintPlan::ConsolePlain {
            error: error.to_owned(),
            hints,
        };
    }
    let buttons = examples
        .iter()
        .map(|(command, description)| ChatButton::suggest(command, command, description))
        .collect();
    let help = if topic.trim().is_empty() {
        ChatButton::run(
            "[Help Index]",
            &format!("/{base_cmd} help"),
            "Open the StonyPerms help index",
        )
    } else {
        ChatButton::run(
            &format!("[Help: {topic}]"),
            &format!("/{base_cmd} help {topic}"),
            &format!("Open the {topic} help topic"),
        )
    };
    ErrorHintPlan::Interactive {
        error: error.to_owned(),
        examples: buttons,
        help,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_clamp_to_the_last_page() {
        let page = page(9, 20);
        assert_eq!(page.number, 2);
        assert_eq!(page.total, 2);
        assert_eq!((page.start, page.end), (15, 20));
    }

    #[test]
    fn an_empty_listing_still_has_one_page() {
        let page = page(1, 0);
        assert_eq!(page.number, 1);
        assert_eq!(page.total, 1);
        assert_eq!((page.start, page.end), (0, 0));
    }

    #[test]
    fn expiry_suffixes_describe_the_remaining_time() {
        assert_eq!(expiry_suffix(0, 100), "");
        assert_eq!(expiry_suffix(50, 100), " (expired)");
        assert_eq!(expiry_suffix(100, 50), " (expires in 50s)");
        assert!(expiry_suffix(86_400, 0).contains("1d"));
    }

    #[test]
    fn command_line_plan_renders_clickable_for_players_and_plain_for_console() {
        let console = command_line_plan(
            false,
            "/stonyperms search <query>",
            "/stonyperms search ",
            "Find nodes",
            false,
        );
        assert_eq!(
            console,
            CommandLinePlan::ConsolePlain("  /stonyperms search <query> - Find nodes".to_owned())
        );
        let bare = command_line_plan(false, "/stonyperms info", "/stonyperms info", "", true);
        assert_eq!(
            bare,
            CommandLinePlan::ConsolePlain("  /stonyperms info".to_owned())
        );

        let player = command_line_plan(
            true,
            "/stonyperms search <query>",
            "/stonyperms search ",
            "Find nodes",
            false,
        );
        assert_eq!(
            player,
            CommandLinePlan::Interactive {
                display_syntax: "/stonyperms search <query>".to_owned(),
                command: "/stonyperms search ".to_owned(),
                description: "Find nodes".to_owned(),
                run_on_click: false,
            }
        );
        let runner = command_line_plan(true, "/stonyperms info", "/stonyperms info", "Stats", true);
        assert!(matches!(
            runner,
            CommandLinePlan::Interactive {
                run_on_click: true,
                ..
            }
        ));
    }

    #[test]
    fn pagination_plan_covers_single_four_and_ten_page_rows() {
        // Single page: both ends disabled, the only page active.
        let buttons = pagination_buttons("stonyperms help", 1, 1);
        assert_eq!(buttons.len(), 3);
        assert_eq!(buttons[0], ChatButton::disabled("[◀ Prev]", false));
        assert_eq!(buttons[1], ChatButton::disabled("[1]", true));
        assert_eq!(buttons[2], ChatButton::disabled("[Next ▶]", false));

        // Four pages: every page is offered directly.
        let buttons = pagination_buttons("stonyperms help", 2, 4);
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["[◀ Prev]", "[1]", "[2]", "[3]", "[4]", "[Next ▶]"]
        );
        assert!(buttons[2].active, "the current page is highlighted");
        assert_eq!(buttons[1].command.as_deref(), Some("/stonyperms help 1"));
        assert_eq!(buttons[3].command.as_deref(), Some("/stonyperms help 3"));
        assert_eq!(buttons[5].command.as_deref(), Some("/stonyperms help 3"));

        // Ten pages: the row windows around the current page.
        let buttons = pagination_buttons("stonyperms help", 5, 10);
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "[◀ Prev]",
                "[1]",
                "…",
                "[4]",
                "[5]",
                "[6]",
                "…",
                "[10]",
                "[Next ▶]"
            ]
        );
        assert!(buttons[4].active);
        assert_eq!(buttons[1].command.as_deref(), Some("/stonyperms help 1"));
        assert_eq!(buttons[7].command.as_deref(), Some("/stonyperms help 10"));
        assert_eq!(buttons[2], ChatButton::disabled("…", false));

        // Ten pages near the ends clamp the window.
        let buttons = pagination_buttons("stonyperms help", 1, 10);
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["[◀ Prev]", "[1]", "[2]", "…", "[10]", "[Next ▶]"]
        );
        let buttons = pagination_buttons("stonyperms help", 10, 10);
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["[◀ Prev]", "[1]", "…", "[9]", "[10]", "[Next ▶]"]
        );

        // Plans: players get the interactive row, console gets one plain line.
        let plan = pagination_plan(false, "stonyperms help", 1, 4);
        assert_eq!(
            plan,
            ButtonRowPlan::ConsolePlain("Page 1/4 - run /stonyperms help 2 for more.".to_owned())
        );
        let last = pagination_plan(false, "stonyperms help", 4, 4);
        assert_eq!(last, ButtonRowPlan::ConsolePlain("Page 4/4".to_owned()));
        let interactive = pagination_plan(true, "stonyperms help", 4, 4);
        assert!(matches!(interactive, ButtonRowPlan::Interactive { .. }));
    }

    #[test]
    fn topic_strip_plan_highlights_the_current_topic_for_players() {
        let console = topic_strip_plan(false, "stonyperms", "user");
        assert_eq!(
            console,
            ButtonRowPlan::ConsolePlain(
                "Topics: general, user, group, track, meta, bulkupdate, editor, log, contexts"
                    .to_owned()
            )
        );

        let plan = topic_strip_plan(true, "stonyperms", "user");
        let ButtonRowPlan::Interactive { prefix, buttons } = plan else {
            unreachable!("players receive an interactive topic strip");
        };
        assert_eq!(prefix, "&7Topics:&r");
        assert_eq!(buttons.len(), 9);
        let labels: Vec<&str> = buttons.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "[general]",
                "[user]",
                "[group]",
                "[track]",
                "[meta]",
                "[bulk]",
                "[editor]",
                "[log]",
                "[ctx]"
            ]
        );
        assert!(buttons[1].active, "the current topic is highlighted");
        assert!(
            buttons[1].command.is_none(),
            "the current topic is not clickable"
        );
        assert_eq!(
            buttons[0].command.as_deref(),
            Some("/stonyperms help general")
        );
        assert_eq!(
            buttons[5].command.as_deref(),
            Some("/stonyperms help bulkupdate")
        );
    }

    #[test]
    fn error_hint_plan_offers_chips_for_players_and_plain_lines_for_console() {
        let examples = [
            ("/stonyperms verbose record", "Start recording"),
            ("/stonyperms verbose paste", "Build a viewer link"),
        ];
        let console = error_hint_plan(false, "&cBad action", "stonyperms", "general", &examples);
        assert_eq!(
            console,
            ErrorHintPlan::ConsolePlain {
                error: "&cBad action".to_owned(),
                hints: vec![
                    "  Try: /stonyperms verbose record".to_owned(),
                    "  Try: /stonyperms verbose paste".to_owned(),
                    "  See: /stonyperms help general".to_owned(),
                ],
            }
        );

        let interactive = error_hint_plan(true, "&cBad action", "stonyperms", "general", &examples);
        match interactive {
            ErrorHintPlan::Interactive {
                error,
                examples,
                help,
            } => {
                assert_eq!(error, "&cBad action");
                assert_eq!(examples.len(), 2);
                assert_eq!(examples[0].label, "/stonyperms verbose record");
                assert!(!examples[0].run_on_click, "examples suggest into chat");
                assert_eq!(
                    examples[0].command.as_deref(),
                    Some("/stonyperms verbose record")
                );
                assert_eq!(help.label, "[Help: general]");
                assert!(help.run_on_click);
                assert_eq!(help.command.as_deref(), Some("/stonyperms help general"));
            }
            ErrorHintPlan::ConsolePlain { .. } => {
                unreachable!("expected interactive hints for players");
            }
        }

        // An empty topic opens the help index instead.
        let index = error_hint_plan(true, "&cUnknown topic", "stonyperms", "", &[]);
        match index {
            ErrorHintPlan::Interactive { examples, help, .. } => {
                assert!(examples.is_empty());
                assert_eq!(help.label, "[Help Index]");
                assert_eq!(help.command.as_deref(), Some("/stonyperms help"));
            }
            ErrorHintPlan::ConsolePlain { hints, .. } => {
                assert_eq!(hints, vec!["  See: /stonyperms help".to_owned()]);
            }
        }
    }

    #[test]
    fn friendly_error_strips_api_wrapper_in_standalone_mode_only() {
        let err = stonyperms_core::Error::api(404, "group_not_found", "group 'ghost' not found");
        assert_eq!(friendly_error(&err, true), "group 'ghost' not found");
        assert_eq!(
            friendly_error(&err, false),
            "api error 404 (group_not_found): group 'ghost' not found"
        );

        let empty_msg = stonyperms_core::Error::api(500, "internal", "   ");
        assert_eq!(
            friendly_error(&empty_msg, true),
            "api error 500 (internal):    "
        );

        let storage_err = stonyperms_core::Error::Storage("disk full".to_owned());
        assert_eq!(
            friendly_error(&storage_err, true),
            "storage failure: disk full"
        );
    }

    #[test]
    fn standalone_storage_source_avoids_duplicate_data_prefix() {
        use std::path::Path;
        assert_eq!(
            standalone_storage_source("json", Path::new("data"), Path::new("data/data")),
            "json (data)"
        );
        assert_eq!(
            standalone_storage_source(
                "sqlite",
                Path::new("data"),
                Path::new("data/data/stonyperms.db")
            ),
            "sqlite (data/stonyperms.db)"
        );
        assert_eq!(
            standalone_storage_source("json", Path::new("data"), Path::new("/var/lib/stonyperms")),
            "json (/var/lib/stonyperms)"
        );
    }
}
