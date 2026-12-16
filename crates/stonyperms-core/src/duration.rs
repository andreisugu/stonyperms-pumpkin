//! Bridge-compatible duration parsing for `/spb` commands.
//!
//! The grammar mirrors `dev.stonyperms.bridge.core.DurationParser` so an
//! operator sees the same accepted syntax on Paper, Fabric, and Pumpkin:
//! `s`, `m`, `h`, `d`, `w`, `mo` (30 days), `y` (365 days), compound tokens
//! such as `30d12h`, and the `permanent` keyword. Parsed values are capped at
//! the `315360000` second (10 year) limit enforced by Gate.

use std::fmt;

/// Maximum duration accepted by Gate, in seconds (10 years).
pub const MAX_DURATION_SECONDS: u64 = 315_360_000;

/// Why a duration string was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DurationErrorKind {
    /// The input was empty or whitespace only.
    Empty,
    /// The input used characters or units outside the bridge grammar.
    Malformed,
    /// The input began with a negative sign.
    Negative,
    /// A component used a zero quantity, e.g. `0d`.
    Zero,
    /// The total exceeded [`MAX_DURATION_SECONDS`].
    TooLarge,
}

/// A per-call duration parse failure that keeps the offending input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationError {
    input: String,
    kind: DurationErrorKind,
}

impl DurationError {
    /// Returns the input exactly as it was supplied.
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Returns the failure category.
    #[must_use]
    pub const fn kind(&self) -> DurationErrorKind {
        self.kind
    }

    fn new(input: &str, kind: DurationErrorKind) -> Self {
        Self {
            input: input.to_owned(),
            kind,
        }
    }
}

impl fmt::Display for DurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let detail = match self.kind {
            DurationErrorKind::Empty => "duration is empty",
            DurationErrorKind::Malformed => {
                return write!(
                    formatter,
                    "invalid duration '{}': expected e.g. 30d, 1h30m, or 'permanent'",
                    self.input
                );
            }
            DurationErrorKind::Negative => "duration must not be negative",
            DurationErrorKind::Zero => "duration components must be positive",
            DurationErrorKind::TooLarge => {
                return write!(
                    formatter,
                    "duration '{}' exceeds the {MAX_DURATION_SECONDS}s (10 year) maximum",
                    self.input
                );
            }
        };
        write!(formatter, "{detail}: '{}'", self.input)
    }
}

impl std::error::Error for DurationError {}

/// Parses a bridge-compatible duration into seconds.
///
/// `permanent`, `perm`, and `0` mean "no expiry" and return `0`. Whitespace
/// between tokens is ignored, so `30d 12h` and `30d12h` are identical.
///
/// # Errors
///
/// Returns a [`DurationError`] for empty input, negative values, zero
/// components, unknown units, or a total above [`MAX_DURATION_SECONDS`].
pub fn parse_duration_seconds(raw: &str) -> Result<u64, DurationError> {
    let input = raw.trim();
    if input.is_empty() {
        return Err(DurationError::new(raw, DurationErrorKind::Empty));
    }
    if input.starts_with('-') {
        return Err(DurationError::new(raw, DurationErrorKind::Negative));
    }
    let compact: String = input
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if matches!(compact.as_str(), "permanent" | "perm" | "0") {
        return Ok(0);
    }

    let bytes = compact.as_bytes();
    let mut index = 0;
    let mut components = 0;
    let mut total = 0u64;
    while index < bytes.len() {
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == start {
            return Err(DurationError::new(raw, DurationErrorKind::Malformed));
        }
        let amount = compact[start..index]
            .parse::<u64>()
            .map_err(|_| DurationError::new(raw, DurationErrorKind::TooLarge))?;
        if amount == 0 {
            return Err(DurationError::new(raw, DurationErrorKind::Zero));
        }
        let (multiplier, width) = match bytes.get(index) {
            Some(b's') => (1u64, 1),
            Some(b'm') if bytes.get(index + 1) == Some(&b'o') => (2_592_000u64, 2),
            Some(b'm') => (60u64, 1),
            Some(b'h') => (3_600u64, 1),
            Some(b'd') => (86_400u64, 1),
            Some(b'w') => (604_800u64, 1),
            Some(b'y') => (31_536_000u64, 1),
            _ => return Err(DurationError::new(raw, DurationErrorKind::Malformed)),
        };
        index += width;
        total = amount
            .checked_mul(multiplier)
            .and_then(|value| total.checked_add(value))
            .ok_or_else(|| DurationError::new(raw, DurationErrorKind::TooLarge))?;
        components += 1;
    }
    if components == 0 {
        return Err(DurationError::new(raw, DurationErrorKind::Malformed));
    }
    if total > MAX_DURATION_SECONDS {
        return Err(DurationError::new(raw, DurationErrorKind::TooLarge));
    }
    Ok(total)
}

/// Returns true when [`parse_duration_seconds`] would accept the input.
///
/// Command handlers use this to tell an optional duration argument apart from
/// a group or track name.
#[must_use]
pub fn looks_like_duration(raw: &str) -> bool {
    parse_duration_seconds(raw).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(raw: &str) -> Option<u64> {
        parse_duration_seconds(raw).ok()
    }

    fn kind(raw: &str) -> Option<DurationErrorKind> {
        parse_duration_seconds(raw).err().map(|error| error.kind())
    }

    #[test]
    fn parses_permanent_keywords() {
        assert_eq!(seconds("permanent"), Some(0));
        assert_eq!(seconds("PERMANENT"), Some(0));
        assert_eq!(seconds(" perm "), Some(0));
        assert_eq!(seconds("0"), Some(0));
    }

    #[test]
    fn parses_every_unit() {
        assert_eq!(seconds("30s"), Some(30));
        assert_eq!(seconds("5m"), Some(300));
        assert_eq!(seconds("2h"), Some(7_200));
        assert_eq!(seconds("30d"), Some(2_592_000));
        assert_eq!(seconds("1w"), Some(604_800));
        assert_eq!(seconds("1mo"), Some(2_592_000));
        assert_eq!(seconds("1y"), Some(31_536_000));
        assert_eq!(seconds("1MO"), Some(2_592_000));
    }

    #[test]
    fn parses_compound_tokens_and_whitespace() {
        assert_eq!(seconds("30d12h"), Some(2_592_000 + 43_200));
        assert_eq!(seconds("30d 12h"), Some(2_592_000 + 43_200));
        assert_eq!(seconds("  1h30m  "), Some(5_400));
        assert_eq!(seconds("1y1mo1w1d1h1m1s"), {
            Some(31_536_000 + 2_592_000 + 604_800 + 86_400 + 3_600 + 60 + 1)
        });
    }

    #[test]
    fn caps_at_ten_years() {
        assert_eq!(seconds("10y"), Some(MAX_DURATION_SECONDS));
        assert_eq!(seconds("315360000s"), Some(MAX_DURATION_SECONDS));
        assert_eq!(kind("10y1s"), Some(DurationErrorKind::TooLarge));
        assert_eq!(
            kind("99999999999999999999999d"),
            Some(DurationErrorKind::TooLarge)
        );
    }

    #[test]
    fn rejects_invalid_shapes() {
        assert_eq!(kind(""), Some(DurationErrorKind::Empty));
        assert_eq!(kind("   "), Some(DurationErrorKind::Empty));
        assert_eq!(kind("-5d"), Some(DurationErrorKind::Negative));
        assert_eq!(kind("0d"), Some(DurationErrorKind::Zero));
        assert_eq!(kind("1h0m"), Some(DurationErrorKind::Zero));
        assert_eq!(kind("30"), Some(DurationErrorKind::Malformed));
        assert_eq!(kind("30x"), Some(DurationErrorKind::Malformed));
        assert_eq!(kind("d30"), Some(DurationErrorKind::Malformed));
        assert_eq!(kind("30d12"), Some(DurationErrorKind::Malformed));
        assert_eq!(kind("1.5h"), Some(DurationErrorKind::Malformed));
        assert_eq!(kind("ten days"), Some(DurationErrorKind::Malformed));
    }

    #[test]
    fn exposes_input_and_display() {
        let error = parse_duration_seconds("30x").err();
        assert_eq!(error.as_ref().map(DurationError::input), Some("30x"));
        let rendered = error.map(|error| error.to_string()).unwrap_or_default();
        assert!(rendered.contains("30x"), "{rendered}");
        assert!(rendered.contains("invalid duration"), "{rendered}");
    }

    #[test]
    fn looks_like_duration_matches_parser() {
        assert!(looks_like_duration("30d"));
        assert!(looks_like_duration("permanent"));
        assert!(!looks_like_duration("vip"));
        assert!(!looks_like_duration("0d"));
    }
}
