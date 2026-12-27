//! Argument parsing for the `/stonyperms` tree.
//!
//! Duration grammar and `key=value` context rules live in `stonyperms-core` so Paper, Fabric, and
//! Pumpkin accept exactly the same input. This module only bridges those helpers to the Pumpkin
//! command argument types.

use std::collections::BTreeMap;

use pumpkin_plugin_api::command::{Arg, ConsumedArgs};

/// Reads a single-word argument declared by the matched route.
///
/// Only call this for a name that appears in the route: the host resource has no "was it given"
/// answer, so an undeclared key has no defined value.
pub(crate) fn word(args: &ConsumedArgs, key: &str) -> String {
    match args.get_value(key) {
        Arg::Simple(value) | Arg::Msg(value) => value,
        _ => String::new(),
    }
}

/// Reads a greedy argument declared by the matched route.
pub(crate) fn greedy(args: &ConsumedArgs, key: &str) -> String {
    word(args, key)
}

/// Splits a greedy tail into positional tokens and its trailing contexts, honouring quotes.
pub(crate) fn split_contexts(rest: &str) -> (Vec<String>, BTreeMap<String, String>) {
    let tokens = stonyperms_core::command_args::normalize_quoted_args(rest);
    stonyperms_core::command_args::split_trailing_contexts(&tokens)
}

/// Parses an `i32`, returning the message shown to the sender on failure.
pub(crate) fn parse_i32(value: &str) -> Result<i32, String> {
    value
        .trim()
        .parse::<i32>()
        .map_err(|_| format!("'{}' is not an integer", value.trim()))
}

/// Parses a positive `usize`, used by the paging arguments.
pub(crate) fn parse_page(value: &str) -> usize {
    value
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|page| *page > 0)
        .unwrap_or(1)
}

/// Parses a bridge duration such as `30d`, `12h`, `30d12h`, or `permanent`.
///
/// Returns seconds, with `0` meaning permanent, matching the Gate write API. The empty string is
/// accepted as "no duration supplied" so an optional argument can be read without an extra branch.
pub(crate) fn parse_duration_seconds(value: &str) -> Result<i64, String> {
    let raw = value.trim();
    if raw.is_empty() {
        return Ok(0);
    }
    stonyperms_core::duration::parse_duration_seconds(raw)
        .map(|seconds| i64::try_from(seconds).unwrap_or(i64::MAX))
        .map_err(|error| error.to_string())
}

/// Renders seconds as the compact form used in messages, e.g. `30d`, `1h 30m`, `permanent`.
pub(crate) fn format_duration(seconds: i64) -> String {
    if seconds <= 0 {
        return "permanent".to_owned();
    }
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let secs = seconds % 60;
    if days > 0 {
        return if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        };
    }
    if hours > 0 {
        return if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        };
    }
    if minutes > 0 {
        return if secs > 0 {
            format!("{minutes}m {secs}s")
        } else {
            format!("{minutes}m")
        };
    }
    format!("{secs}s")
}

/// Current Unix time in seconds.
pub(crate) fn now_epoch_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_compound_durations() {
        assert_eq!(parse_duration_seconds("30d"), Ok(2_592_000));
        assert_eq!(parse_duration_seconds("12h"), Ok(43_200));
        assert_eq!(parse_duration_seconds("30d12h"), Ok(2_635_200));
        assert_eq!(parse_duration_seconds("permanent"), Ok(0));
        assert_eq!(parse_duration_seconds("1mo"), Ok(2_592_000));
        assert_eq!(parse_duration_seconds("2y"), Ok(63_072_000));
    }

    #[test]
    fn treats_an_absent_duration_as_permanent() {
        assert_eq!(parse_duration_seconds(""), Ok(0));
        assert_eq!(parse_duration_seconds("   "), Ok(0));
    }

    #[test]
    fn rejects_bare_numbers_and_unknown_units() {
        assert!(parse_duration_seconds("30").is_err());
        assert!(parse_duration_seconds("30f").is_err());
        assert!(parse_duration_seconds("d").is_err());
    }

    #[test]
    fn rejects_durations_above_the_api_limit() {
        assert!(parse_duration_seconds("999y").is_err());
        assert!(parse_duration_seconds("315360000s").is_ok());
    }

    #[test]
    fn formats_durations_compactly() {
        assert_eq!(format_duration(0), "permanent");
        assert_eq!(format_duration(2_592_000), "30d");
        assert_eq!(format_duration(5_400), "1h 30m");
        assert_eq!(format_duration(90), "1m 30s");
        assert_eq!(format_duration(45), "45s");
    }

    #[test]
    fn separates_trailing_contexts() {
        let (positional, contexts) = split_contexts("30d accumulate server=lobby world=hub");
        assert_eq!(positional, vec!["30d", "accumulate"]);
        assert_eq!(contexts.get("server").map(String::as_str), Some("lobby"));
        assert_eq!(contexts.get("world").map(String::as_str), Some("hub"));
    }

    #[test]
    fn ignores_a_context_token_that_is_not_trailing() {
        let (positional, contexts) = split_contexts("server=lobby extra");
        assert_eq!(positional, vec!["server=lobby", "extra"]);
        assert!(contexts.is_empty());
    }

    #[test]
    fn preserves_quoted_tokens_before_trailing_contexts() {
        let (positional, contexts) = split_contexts(r#""&6[VIP Member] " server=lobby world=hub"#);
        assert_eq!(positional, vec!["&6[VIP Member] "]);
        assert_eq!(contexts.get("server").map(String::as_str), Some("lobby"));
        assert_eq!(contexts.get("world").map(String::as_str), Some("hub"));
    }

    #[test]
    fn pages_fall_back_to_one() {
        assert_eq!(parse_page("3"), 3);
        assert_eq!(parse_page("0"), 1);
        assert_eq!(parse_page("x"), 1);
    }
}
