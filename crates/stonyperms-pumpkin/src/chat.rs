//! Chat line and player-list display-name formatting.
//!
//! Both shapes come from `config.chat.format`. A chat format that omits `{message}` gets the
//! player's text appended instead of silently dropping it.

use stonyperms_core::Config;

/// Placeholder replaced by the resolved prefix.
const PREFIX: &str = "{prefix}";
/// Placeholder replaced by the player name.
const NAME: &str = "{name}";
/// Placeholder replaced by the resolved suffix.
const SUFFIX: &str = "{suffix}";
/// Placeholder replaced by the resolved prefix, name, and suffix together.
const DISPLAY_NAME: &str = "{displayname}";
/// Placeholder replaced by the chat message.
const MESSAGE: &str = "{message}";

/// Returns the configured template, appending `{message}` when the format omits it.
fn chat_template(config: &Config) -> String {
    let format = config.chat.format.as_str();
    if format.contains(MESSAGE) {
        format.to_owned()
    } else if format.ends_with(char::is_whitespace) {
        format!("{format}{MESSAGE}")
    } else {
        format!("{format} {MESSAGE}")
    }
}

/// Single-pass placeholder substitution so a value containing a placeholder token is never
/// expanded recursively.
fn substitute(template: &str, prefix: &str, name: &str, suffix: &str) -> String {
    let display = format!("{prefix}{name}{suffix}");
    let mut out = String::with_capacity(template.len() + display.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let tail = &rest[open..];
        let replacement = if tail.starts_with(PREFIX) {
            Some((PREFIX.len(), prefix))
        } else if tail.starts_with(SUFFIX) {
            Some((SUFFIX.len(), suffix))
        } else if tail.starts_with(NAME) {
            Some((NAME.len(), name))
        } else if tail.starts_with(DISPLAY_NAME) {
            Some((DISPLAY_NAME.len(), display.as_str()))
        } else {
            None
        };
        if let Some((len, value)) = replacement {
            out.push_str(value);
            rest = &tail[len..];
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Splits a chat template around `{message}` into `(before, after)` trusted segments with
/// `{prefix}`, `{name}`, `{suffix}`, and `{displayname}` substituted in one pass (leaving `&`
/// legacy color codes ready for `TextComponent::from_legacy_string_with_code`). Untrusted player
/// text is kept separate so players can never inject formatting codes or placeholder tokens.
#[must_use]
pub(crate) fn split_chat_parts(
    config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
) -> (String, String) {
    let template = chat_template(config);
    let (raw_before, raw_after) = template.split_once(MESSAGE).unwrap_or((&template, ""));
    (
        substitute(raw_before, prefix, name, suffix),
        substitute(raw_after, prefix, name, suffix),
    )
}

/// Renders a chat line with legacy `&` codes translated ONLY in trusted format/prefix/suffix
/// segments — untrusted player chat text is inserted verbatim so players cannot inject color or
/// formatting codes (`§`) into global chat.
#[cfg(test)]
#[must_use]
pub(crate) fn format_chat_line(
    config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
    message: &str,
) -> String {
    let template = chat_template(config);
    let mut out = String::with_capacity(
        template.len() + prefix.len() + name.len() + suffix.len() + message.len(),
    );
    let mut first = true;
    for chunk in template.split(MESSAGE) {
        if !first {
            out.push_str(message);
        }
        first = false;
        let rendered = substitute(chunk, prefix, name, suffix);
        out.push_str(&section_codes(&rendered));
    }
    out
}

/// Renders a chat line with the resolved prefix and suffix without translating color codes.
#[cfg(test)]
#[must_use]
pub(crate) fn format_line(
    config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
    message: &str,
) -> String {
    let template = chat_template(config);
    let mut out = String::with_capacity(
        template.len() + prefix.len() + name.len() + suffix.len() + message.len(),
    );
    let mut first = true;
    for chunk in template.split(MESSAGE) {
        if !first {
            out.push_str(message);
        }
        first = false;
        out.push_str(&substitute(chunk, prefix, name, suffix));
    }
    out
}

/// Renders the player-list display name as prefix, name, suffix (matching Java's
/// `DisplayFormat.formatDisplayName` and avoiding the chat separator tail in the tab list).
#[must_use]
pub(crate) fn format_display_name(
    _config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
) -> String {
    format!("{prefix}{name}{suffix}")
}

/// Converts `&`-style legacy codes to section signs for raw chat strings.
#[cfg(test)]
#[must_use]
pub(crate) fn section_codes(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&'
            && let Some(next) = chars.peek().copied()
            && matches!(
                next.to_ascii_lowercase(),
                '0'..='9' | 'a'..='f' | 'k'..='o' | 'r'
            )
        {
            out.push('\u{00a7}');
            out.push(next);
            chars.next();
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::with_defaults()
    }

    #[test]
    fn appends_message_when_format_omits_it() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix}".to_owned();
        assert_eq!(
            format_line(&config, "&a[VIP] ", "Notch", "", "hello"),
            "&a[VIP] Notch hello"
        );
    }

    #[test]
    fn does_not_double_the_separator_when_the_format_ends_in_a_space() {
        let mut config = config();
        config.chat.format = "{name} ".to_owned();
        assert_eq!(format_line(&config, "", "Notch", "", "hi"), "Notch hi");
    }

    #[test]
    fn honours_explicit_message_placeholder() {
        let mut config = config();
        config.chat.format = "{prefix}<{name}> {message}{suffix}".to_owned();
        assert_eq!(
            format_line(&config, "&a[VIP] ", "Notch", " &7*", "hi"),
            "&a[VIP] <Notch> hi &7*"
        );
    }

    #[test]
    fn display_name_drops_the_message_and_separator() {
        let mut config = config();
        assert_eq!(
            format_display_name(&config, "&a[VIP] ", "Notch", " &7*"),
            "&a[VIP] Notch &7*"
        );
        config.chat.format = "{prefix}{name}{suffix}".to_owned();
        assert_eq!(
            format_display_name(&config, "&a[VIP] ", "Notch", " &7*"),
            "&a[VIP] Notch &7*"
        );
    }

    #[test]
    fn player_text_is_not_treated_as_a_placeholder() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix} {message}".to_owned();
        assert_eq!(
            format_line(&config, "", "Notch", "", "{prefix}{name}"),
            "Notch {prefix}{name}"
        );
    }

    #[test]
    fn player_text_cannot_inject_legacy_color_codes() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix} {message}".to_owned();
        assert_eq!(
            format_chat_line(&config, "&6&l[VIP] ", "Notch", "", "&4RED &kOBF"),
            "\u{00a7}6\u{00a7}l[VIP] Notch &4RED &kOBF"
        );
    }

    #[test]
    fn split_chat_parts_preserves_trusted_format_and_isolates_message() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix}&r&7: &f{message}".to_owned();
        let (before, after) = split_chat_parts(&config, "&6[VIP] ", "Notch", " &7*");
        assert_eq!(before, "&6[VIP] Notch &7*&r&7: &f");
        assert_eq!(after, "");
    }

    #[test]
    fn placeholders_in_prefix_or_name_are_not_expanded_or_split() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix}{message}".to_owned();
        let (before, after) =
            split_chat_parts(&config, "{message}{suffix} ", "{name}{prefix}", "!");
        assert_eq!(before, "{message}{suffix} {name}{prefix}!");
        assert_eq!(after, "");
        assert_eq!(
            format_line(&config, "{message}", "Notch", "", "hi"),
            "{message}Notchhi"
        );
    }

    #[test]
    fn displayname_placeholder_expands_once() {
        let mut config = config();
        config.chat.format = "{displayname}: {message}".to_owned();
        assert_eq!(
            format_line(&config, "[VIP] ", "Notch", "", "hi"),
            "[VIP] Notch: hi"
        );
    }
}
