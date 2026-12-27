//! The text of a time, as apvm writes it.
//!
//! Reports show times as RFC 3339 with no fraction for a whole second, else
//! with 3, 6 or 9 digits. Scripts rely on it, so a [`Timestamp`] that a user
//! or a script reads is always written by [`rfc3339`] or
//! [`rfc3339_with_offset`], never by its `Display`, `to_string()` or serde:
//! those cut trailing zeros (`.12Z` instead of `.120Z`).

use jiff::Timestamp;
use jiff::fmt::temporal::DateTimePrinter;
use jiff::tz::Offset;

/// `at` in UTC as RFC 3339 ending in `Z`: `2026-10-09T10:22:31.120Z`.
///
/// # Arguments
///
/// * `at` - The time
///
/// # Returns
///
/// The text, with 0, 3, 6 or 9 digits of a second: as few as hold `at`.
#[must_use]
pub fn rfc3339(at: Timestamp) -> String {
    printer(at).timestamp_to_string(&at)
}

/// `at` in UTC as RFC 3339 ending in `+00:00`:
/// `2026-10-09T10:22:31.120+00:00`.
///
/// # Arguments
///
/// * `at` - The time
///
/// # Returns
///
/// The text, with the digits of [`rfc3339`].
#[must_use]
pub fn rfc3339_with_offset(at: Timestamp) -> String {
    printer(at).timestamp_with_offset_to_string(&at, Offset::UTC)
}

/// The printer that writes `at` with [`fraction_digits`] digits.
///
/// # Arguments
///
/// * `at` - The time to write
///
/// # Returns
///
/// The printer, for `at` only.
fn printer(at: Timestamp) -> DateTimePrinter {
    DateTimePrinter::new().precision(Some(fraction_digits(at)))
}

/// How many digits the fraction of a second of `at` is written with.
///
/// # Arguments
///
/// * `at` - The time to write
///
/// # Returns
///
/// 0 for a whole second, else 3, 6 or 9: as few as lose nothing.
fn fraction_digits(at: Timestamp) -> u8 {
    // Negative before 1970, which does not change what divides it.
    match at.subsec_nanosecond() {
        0 => 0,
        nanos if nanos % 1_000_000 == 0 => 3,
        nanos if nanos % 1_000 == 0 => 6,
        _ => 9,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assert both texts of `at`; `text` is without the offset.
    fn assert_texts(at: Timestamp, text: &str) {
        assert_eq!(rfc3339(at), format!("{text}Z"));
        assert_eq!(rfc3339_with_offset(at), format!("{text}+00:00"));
    }

    #[test]
    fn a_stored_time_has_no_fraction_or_three_digits() {
        // The times the CLI and the Node bindings pin in their reports.
        for (ms, text) in [
            (0, "1970-01-01T00:00:00"),
            (-1, "1969-12-31T23:59:59.999"),
            (951_782_400_000, "2000-02-29T00:00:00"),
            (1_791_541_351_000, "2026-10-09T10:22:31"),
            (1_791_541_351_100, "2026-10-09T10:22:31.100"),
            (1_791_541_351_120, "2026-10-09T10:22:31.120"),
            (1_791_541_351_123, "2026-10-09T10:22:31.123"),
            (253_402_207_200_999, "9999-12-30T22:00:00.999"),
            (-62_167_219_200_000, "0000-01-01T00:00:00"),
        ] {
            assert_texts(Timestamp::from_millisecond(ms).unwrap(), text);
        }
    }

    #[test]
    fn a_finer_time_has_six_or_nine_digits() {
        for (ns, text) in [
            (1_000, "1970-01-01T00:00:00.000001"),
            (120_000_000, "1970-01-01T00:00:00.120"),
            (123_450_000, "1970-01-01T00:00:00.123450"),
            (100, "1970-01-01T00:00:00.000000100"),
            (123_456_789, "1970-01-01T00:00:00.123456789"),
            // Before 1970, where the fraction is negative.
            (-1_000, "1969-12-31T23:59:59.999999"),
            (-1, "1969-12-31T23:59:59.999999999"),
            (-1_500_000_000, "1969-12-31T23:59:58.500"),
        ] {
            assert_texts(Timestamp::from_nanosecond(ns).unwrap(), text);
        }
    }

    #[test]
    fn the_first_and_the_last_time_have_a_text() {
        assert_texts(Timestamp::MIN, "-009999-01-02T01:59:59");
        assert_texts(Timestamp::MAX, "9999-12-30T22:00:00.999999999");
    }
}
