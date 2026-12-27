//! Text of others (an engine, a container, a repository) that is safe to
//! print.

use std::fmt;

/// The most characters a [`Shown`] has.
const MOST: usize = 2_000;

/// Text that cannot drive a terminal: control and invisible formatting
/// characters in it are written as `\u{…}`.
///
/// The errors of this crate hold every text that is not apvm's own as this
/// type, so none can reach a terminal as it came.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shown(String);

impl Shown {
    /// A message of any number of lines, without the blank space around it.
    /// Of a long one the last 2 000 characters, where a failure tells its
    /// reason.
    ///
    /// # Arguments
    ///
    /// * `raw` - The text as it came
    #[must_use]
    pub fn text(raw: &str) -> Self {
        let raw = raw.trim().replace("\r\n", "\n");
        Self(escape(end_of(&raw, stays_in_text), stays_in_text))
    }

    /// A name or value within a sentence: as [`Self::text`], but a newline or
    /// a tab is escaped too, so it cannot pass for a line of apvm's.
    ///
    /// # Arguments
    ///
    /// * `raw` - The text as it came
    #[must_use]
    pub fn line(raw: &str) -> Self {
        Self(escape(end_of(raw.trim(), is_visible), is_visible))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Shown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `raw` of any length, escaped as [`Shown::text`] does, for output that is
/// shown whole.
///
/// # Arguments
///
/// * `raw` - The text as it came
#[must_use]
pub fn escaped(raw: &str) -> String {
    escape(&raw.replace("\r\n", "\n"), stays_in_text)
}

/// `raw` with every character that does not stay as `\u{…}`.
///
/// # Arguments
///
/// * `raw` - The text
/// * `stays` - Whether a character stays as it is
fn escape(raw: &str, stays: impl Fn(char) -> bool) -> String {
    let mut shown = String::with_capacity(raw.len());
    for c in raw.chars() {
        if stays(c) {
            shown.push(c);
        } else {
            shown.extend(c.escape_unicode());
        }
    }
    shown
}

/// The end of `raw` that has at most [`MOST`] characters once escaped, so
/// that no escape is cut in two.
///
/// # Arguments
///
/// * `raw` - The text
/// * `stays` - Whether a character stays as it is
fn end_of(raw: &str, stays: impl Fn(char) -> bool) -> &str {
    let mut length = 0;
    let cut = raw.char_indices().rev().find(|&(_, c)| {
        length += if stays(c) {
            1
        } else {
            c.escape_unicode().count()
        };
        length > MOST
    });
    cut.map_or(raw, |(at, c)| &raw[at + c.len_utf8()..])
}

/// Whether `c` stays in a text of several lines.
fn stays_in_text(c: char) -> bool {
    matches!(c, '\n' | '\t') || is_visible(c)
}

/// Whether `c` neither controls a terminal nor hides or reorders text: not a
/// control character, and in none of Unicode's categories Cf, Zl and Zp (16.0;
/// std cannot tell them). The same rule as `apvm-sites`' allowlist, which this
/// crate cannot use.
fn is_visible(c: char) -> bool {
    let formats = matches!(
        u32::from(c),
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    );
    !c.is_control() && !formats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_keeps_its_lines_and_nothing_that_drives_a_terminal() {
        for (raw, shown) in [
            ("a\n\tb é ✓", "a\n\tb é ✓"),
            // Windows' line ends count as newlines, a lone return does not
            ("a\r\nb\rc", "a\nb\\u{d}c"),
            // Copy to the clipboard, clear the screen, C1's CSI
            ("\u{1b}]52;c;eA==\u{7}", "\\u{1b}]52;c;eA==\\u{7}"),
            ("x\u{1b}[2Jy\u{9b}2J", "x\\u{1b}[2Jy\\u{9b}2J"),
            (
                "a\u{202e}b\u{2028}c\u{feff}d",
                "a\\u{202e}b\\u{2028}c\\u{feff}d",
            ),
            ("a\0\u{7f}b", "a\\u{0}\\u{7f}b"),
        ] {
            assert_eq!(Shown::text(raw).as_str(), shown);
            assert_eq!(escaped(raw), shown);
        }
        assert_eq!(Shown::text("\n a \r\n\n").to_string(), "a");
        // For output that is shown whole, nothing is taken away
        assert_eq!(escaped("\n a \r\n"), "\n a \n");
    }

    #[test]
    fn a_line_stays_one_line() {
        let shown = Shown::line(" /x\ny\tz\r\n\u{1b}[2J ");
        assert_eq!(shown.as_str(), "/x\\u{a}y\\u{9}z\\u{d}\\u{a}\\u{1b}[2J");
    }

    #[test]
    fn of_a_long_text_the_end_stays() {
        let exact = "é".repeat(MOST);
        assert_eq!(Shown::text(&exact).as_str(), exact);
        assert_eq!(Shown::text(&format!("ab{exact}")).as_str(), exact);
        assert_eq!(escaped(&format!("ab{exact}")).chars().count(), MOST + 2);
    }

    #[test]
    fn a_cut_never_splits_an_escape() {
        // `\u{1b}` has 6 characters: only 5 are left for the first one
        let raw = format!("\u{1b}{}", "a".repeat(MOST - 5));
        for shown in [Shown::text(&raw), Shown::line(&raw)] {
            assert_eq!(shown.as_str(), "a".repeat(MOST - 5));
        }
        let fits = format!("\u{1b}{}", "a".repeat(MOST - 6));
        assert_eq!(Shown::text(&fits).as_str().chars().count(), MOST);
    }
}
