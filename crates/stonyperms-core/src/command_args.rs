//! Command argument normalization and parsing helpers for `/stonyperms`.
//!
//! Pumpkin hands command handlers the raw input after the command name.
//! [`normalize_quoted_args`] splits that input the way the Paper/Fabric bridge
//! does, [`join_args`] rebuilds a single string for logging and forwarding, and
//! [`split_trailing_contexts`] peels `key=value` context tokens off the end of
//! an argument list.

use std::collections::BTreeMap;

use crate::context;

/// Splits a raw command input into arguments, honouring quotes and escapes.
///
/// Single and double quotes group words and preserve inner spaces; the quotes
/// themselves are removed. A backslash escapes the next character everywhere
/// except inside single quotes, where it is literal. Quotes may open in the
/// middle of a word (`say"two words"` yields one argument). An unterminated
/// quote keeps the remainder of the input as the final argument.
#[must_use]
pub fn normalize_quoted_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars();

    while let Some(ch) = chars.next() {
        match quote {
            Some(active) => {
                if ch == active {
                    quote = None;
                } else if ch == '\\' && active == '"' {
                    in_token = true;
                    push_escape(&mut current, chars.next());
                } else {
                    in_token = true;
                    current.push(ch);
                }
            }
            None => {
                if ch.is_whitespace() {
                    if in_token {
                        args.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                } else if ch == '"' || ch == '\'' {
                    quote = Some(ch);
                    in_token = true;
                } else if ch == '\\' {
                    in_token = true;
                    push_escape(&mut current, chars.next());
                } else {
                    in_token = true;
                    current.push(ch);
                }
            }
        }
    }
    if in_token {
        args.push(current);
    }
    args
}

fn push_escape(current: &mut String, escaped: Option<char>) {
    current.push(escaped.unwrap_or('\\'));
}

/// Joins arguments with single spaces, re-quoting any that need it.
///
/// `normalize_quoted_args(&join_args(&args)) == args` holds for every list, so
/// round-tripping an argument list through log output or a delegated command
/// does not lose word boundaries.
#[must_use]
pub fn join_args(args: &[String]) -> String {
    args.iter()
        .map(|argument| quote_arg(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_arg(argument: &str) -> String {
    let needs_quotes = argument.is_empty()
        || argument
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '"' || ch == '\'' || ch == '\\');
    if !needs_quotes {
        return argument.to_owned();
    }
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for ch in argument.chars() {
        if ch == '"' || ch == '\\' {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

/// Splits trailing `key=value` context tokens off an argument list.
///
/// Returns the remaining leading arguments and the parsed contexts. Tokens that
/// are not valid Gate contexts stay in the argument list so command handlers can
/// report them instead of sending a request Gate would reject.
#[must_use]
pub fn split_trailing_contexts(args: &[String]) -> (Vec<String>, BTreeMap<String, String>) {
    let (contexts, consumed) = context::parse_trailing(args);
    let split = args.len().saturating_sub(consumed);
    (args[..split].to_vec(), contexts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(input: &str) -> Vec<String> {
        normalize_quoted_args(input)
    }

    fn owned(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn splits_plain_whitespace() {
        assert_eq!(
            args("user add Notch vip"),
            owned(&["user", "add", "Notch", "vip"])
        );
        assert_eq!(args("  spaced \t out \n "), owned(&["spaced", "out"]));
        assert!(args("").is_empty());
        assert!(args("   ").is_empty());
    }

    #[test]
    fn preserves_inner_spaces_from_quotes() {
        assert_eq!(
            args("meta set Notch \"VIP Member\" gold"),
            owned(&["meta", "set", "Notch", "VIP Member", "gold"])
        );
        assert_eq!(
            args("meta set Notch 'VIP Member' gold"),
            owned(&["meta", "set", "Notch", "VIP Member", "gold"])
        );
        assert_eq!(args(r#"say "  padded  "#), owned(&["say", "  padded  "]));
    }

    #[test]
    fn honours_backslash_escapes() {
        assert_eq!(args(r#"say hello\ world"#), owned(&["say", "hello world"]));
        assert_eq!(args(r#"say "a\"b""#), owned(&["say", "a\"b"]));
        assert_eq!(args(r#"say "a\\b""#), owned(&["say", "a\\b"]));
        assert_eq!(args(r"say 'a\'b'"), owned(&["say", "a\\b"]));
        assert_eq!(args("say trailing\\"), owned(&["say", "trailing\\"]));
    }

    #[test]
    fn joins_quotes_mid_word_and_empty_arguments() {
        assert_eq!(args(r#"say"two words""#), owned(&["saytwo words"]));
        assert_eq!(args(r#"a "" b"#), owned(&["a", "", "b"]));
        assert_eq!(
            args(r#"prefix "unterminated"#),
            owned(&["prefix", "unterminated"])
        );
    }

    #[test]
    fn join_args_round_trips() {
        let original = owned(&[
            "user",
            "add",
            "VIP Member",
            "",
            "a\"b",
            "c\\d",
            "plain",
            "'x'",
        ]);
        let joined = join_args(&original);
        assert_eq!(normalize_quoted_args(&joined), original);
        assert_eq!(join_args(&[]), "");
        assert_eq!(join_args(&owned(&["plain", "args"])), "plain args");
    }

    #[test]
    fn splits_trailing_contexts() {
        let input = owned(&["user", "add", "vip", "30d", "server=lobby", "world=hub"]);
        let (remaining, contexts) = split_trailing_contexts(&input);
        assert_eq!(remaining, owned(&["user", "add", "vip", "30d"]));
        assert_eq!(contexts.get("server").map(String::as_str), Some("lobby"));
        assert_eq!(contexts.get("world").map(String::as_str), Some("hub"));
    }

    #[test]
    fn leaves_invalid_context_tokens_as_arguments() {
        let input = owned(&["check", "Notch", "foo.bar=baz"]);
        let (remaining, contexts) = split_trailing_contexts(&input);
        assert_eq!(remaining, input);
        assert!(contexts.is_empty());

        let input = owned(&["check", "Notch", "server=lobby", "not-a-context"]);
        let (remaining, contexts) = split_trailing_contexts(&input);
        assert_eq!(remaining, input);
        assert!(contexts.is_empty());
    }

    #[test]
    fn keeps_the_last_duplicate_context_value() {
        let input = owned(&["check", "Notch", "server=lobby", "server=hub"]);
        let (remaining, contexts) = split_trailing_contexts(&input);
        assert!(remaining == owned(&["check", "Notch"]));
        assert_eq!(contexts.get("server").map(String::as_str), Some("hub"));
    }

    #[test]
    fn accepts_contexts_after_quoted_arguments() {
        let parsed = args(r#"meta set Notch "VIP Member" server=lobby"#);
        let (remaining, contexts) = split_trailing_contexts(&parsed);
        assert_eq!(remaining, owned(&["meta", "set", "Notch", "VIP Member"]));
        assert_eq!(contexts.get("server").map(String::as_str), Some("lobby"));
    }
}
