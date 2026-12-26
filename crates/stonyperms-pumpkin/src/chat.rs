//! Chat line and player-list display-name formatting.
//!
//! Both shapes come from `config.chat.format`, which the config documents as
//! `{prefix}{name}{suffix}` (the display-name shape). A chat format that omits `{message}`
//! therefore gets the player's text appended instead of silently dropping it.

use stonyperms_core::Config;

/// Placeholder replaced by the resolved prefix.
const PREFIX: &str = "{prefix}";
/// Placeholder replaced by the player name.
const NAME: &str = "{name}";
/// Placeholder replaced by the resolved suffix.
const SUFFIX: &str = "{suffix}";
/// Placeholder replaced by the chat message.
const MESSAGE: &str = "{message}";

/// Splits a chat template around `{message}` into `(before, after)` trusted segments with
/// `{prefix}`, `{name}`, and `{suffix}` substituted (leaving `&` legacy color codes ready for
/// `TextComponent::from_legacy_string_with_code`). Untrusted player text is kept separate so
/// players can never inject formatting codes or placeholder tokens.
#[must_use]
pub(crate) fn split_chat_parts(
    config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
) -> (String, String) {
    let format = config.chat.format.as_str();
    let template = if format.contains(MESSAGE) {
        format.to_owned()
    } else if format.ends_with(char::is_whitespace) {
        format!("{format}{MESSAGE}")
    } else {
        format!("{format} {MESSAGE}")
    };
    let (raw_before, raw_after) = template.split_once(MESSAGE).unwrap_or((&template, ""));
    let subst = |s: &str| {
        s.replace(PREFIX, prefix)
            .replace(SUFFIX, suffix)
            .replace(NAME, name)
    };
    (subst(raw_before), subst(raw_after))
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
    let format = config.chat.format.as_str();
    let template = if format.contains(MESSAGE) {
        format.to_owned()
    } else if format.ends_with(char::is_whitespace) {
        format!("{format}{MESSAGE}")
    } else {
        format!("{format} {MESSAGE}")
    };
    let mut out = String::with_capacity(
        template.len() + prefix.len() + name.len() + suffix.len() + message.len(),
    );
    let mut first = true;
    for chunk in template.split(MESSAGE) {
        if !first {
            out.push_str(message);
        }
        first = false;
        let rendered = chunk
            .replace(PREFIX, prefix)
            .replace(SUFFIX, suffix)
            .replace(NAME, name);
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
    let format = config.chat.format.as_str();
    if format.contains(MESSAGE) {
        return apply(format, prefix, name, suffix, message);
    }
    // The default format is the display-name shape, so append the message rather than dropping it,
    // keeping a separating space unless the format already ends with whitespace.
    if format.ends_with(char::is_whitespace) {
        apply(&format!("{format}{MESSAGE}"), prefix, name, suffix, message)
    } else {
        apply(
            &format!("{format} {MESSAGE}"),
            prefix,
            name,
            suffix,
            message,
        )
    }
}

/// Renders the player-list display name, dropping the message placeholder.
#[must_use]
pub(crate) fn format_display_name(
    config: &Config,
    prefix: &str,
    name: &str,
    suffix: &str,
) -> String {
    apply(&config.chat.format, prefix, name, suffix, "")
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

/// Substitutes the placeholders; `message` goes last so player text is never re-substituted.
fn apply(format: &str, prefix: &str, name: &str, suffix: &str, message: &str) -> String {
    format
        .replace(PREFIX, prefix)
        .replace(SUFFIX, suffix)
        .replace(NAME, name)
        .replace(MESSAGE, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config::with_defaults()
    }

    #[test]
    fn appends_message_when_format_omits_it() {
        let config = config();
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
    fn display_name_drops_the_message() {
        let mut config = config();
        config.chat.format = "{prefix}{name}{suffix}".to_owned();
        assert_eq!(
            format_display_name(&config, "&a[VIP] ", "Notch", " &7*"),
            "&a[VIP] Notch &7*"
        );
    }

    #[test]
    fn player_text_is_not_treated_as_a_placeholder() {
        let config = config();
        assert_eq!(
            format_line(&config, "", "Notch", "", "{prefix}{name}"),
            "Notch {prefix}{name}"
        );
    }

    #[test]
    fn player_text_cannot_inject_legacy_color_codes() {
        let config = config();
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
}
