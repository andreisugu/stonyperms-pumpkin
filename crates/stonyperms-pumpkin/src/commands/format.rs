//! Colour codes and shared message formatting.
//!
//! The Pumpkin adapter keeps the legacy `&`-code convention this crate already used, while the
//! message text, ordering, and paging follow the Paper/Fabric bridge.

/// Header and title colour.
pub(crate) const ACCENT: &str = "&6";
/// Label and detail colour.
pub(crate) const LABEL: &str = "&7";
/// Success colour.
pub(crate) const OK: &str = "&a";
/// Advisory colour.
pub(crate) const WARNING: &str = "&e";
/// Failure colour.
pub(crate) const ERROR: &str = "&c";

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
}
