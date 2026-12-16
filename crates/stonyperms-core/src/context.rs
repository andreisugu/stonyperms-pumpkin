//! Context normalization and parsing helpers.

use std::collections::BTreeMap;

use crate::{Error, Result};

/// Maximum context entries accepted by the Gate API.
pub const MAX_CONTEXTS: usize = 16;
/// Maximum context key length accepted by the Gate API.
pub const MAX_CONTEXT_KEY_LEN: usize = 32;
/// Maximum context value byte length accepted by the Gate API.
pub const MAX_CONTEXT_VALUE_LEN: usize = 128;

/// Validates a context map against the Gate API constraints.
pub fn validate_contexts(contexts: &BTreeMap<String, String>) -> Result<()> {
    if contexts.len() > MAX_CONTEXTS {
        return Err(Error::Config(format!(
            "at most {MAX_CONTEXTS} contexts are allowed"
        )));
    }
    for (key, value) in contexts {
        if key.is_empty() || key.len() > MAX_CONTEXT_KEY_LEN {
            return Err(Error::Config(format!(
                "context key '{key}' must be 1..{MAX_CONTEXT_KEY_LEN} characters"
            )));
        }
        if !key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-')
        {
            return Err(Error::Config(format!(
                "context key '{key}' contains invalid characters"
            )));
        }
        if value.len() > MAX_CONTEXT_VALUE_LEN {
            return Err(Error::Config(format!(
                "context value for '{key}' exceeds {MAX_CONTEXT_VALUE_LEN} bytes"
            )));
        }
        if value.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
            return Err(Error::Config(format!(
                "context value for '{key}' contains control characters"
            )));
        }
    }
    Ok(())
}

/// Normalizes a context map by trimming keys and values and lowercasing keys.
#[must_use]
pub fn normalize(contexts: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, String> {
    contexts
        .into_iter()
        .filter_map(|(key, value)| {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().to_owned();
            if key.is_empty() || value.is_empty() {
                None
            } else {
                Some((key, value))
            }
        })
        .collect()
}

/// Parses trailing `key=value` context tokens from a command argument list.
///
/// Returns the contexts and the number of leading arguments consumed.
#[must_use]
pub fn parse_trailing(args: &[String]) -> (BTreeMap<String, String>, usize) {
    let mut contexts = BTreeMap::new();
    let mut consumed = 0;
    for argument in args.iter().rev() {
        let Some((key, value)) = argument.split_once('=') else {
            break;
        };
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() {
            break;
        }
        contexts.insert(key, value.trim().to_owned());
        consumed += 1;
    }
    (contexts, consumed)
}

/// Stable context key used for cache entries: sorted `key=value` pairs joined by `&`.
#[must_use]
pub fn cache_key(contexts: &BTreeMap<String, String>) -> String {
    contexts
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// Encodes contexts as URL query parameters without an external URL dependency.
#[must_use]
pub fn query_string(contexts: &BTreeMap<String, String>) -> String {
    let mut parts = Vec::with_capacity(contexts.len());
    for (key, value) in contexts {
        parts.push(format!("{}={}", percent_encode(key), percent_encode(value)));
    }
    parts.join("&")
}

fn percent_encode(value: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trailing_contexts() {
        let args = ["user", "add", "vip", "30d", "server=lobby", "world=hub"]
            .map(str::to_owned);
        let (contexts, consumed) = parse_trailing(&args);
        assert_eq!(consumed, 2);
        assert_eq!(contexts.get("server").map(String::as_str), Some("lobby"));
        assert_eq!(contexts.get("world").map(String::as_str), Some("hub"));
    }

    #[test]
    fn cache_key_is_stable() {
        let mut contexts = BTreeMap::new();
        contexts.insert("b".to_owned(), "2".to_owned());
        contexts.insert("a".to_owned(), "1".to_owned());
        assert_eq!(cache_key(&contexts), "a=1&b=2");
    }
}
