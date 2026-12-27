//! Text of others (an engine, a container, a repository) that is safe to
//! print.

use std::fmt;

/// The most characters a [`Shown`] has.
const MOST: usize = 2_000;

/// Text that cannot drive a terminal: control and invisible formatting
/// characters in it are written as `\u{…}`. What stands before the `@` of an
/// address, a user and maybe a password, is `[REDACTED]`: engines repeat
/// `DOCKER_HOST` and `CONTAINER_HOST` in their messages.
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
        let raw = without_users(raw.trim()).replace("\r\n", "\n");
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
        let raw = without_users(raw.trim());
        Self(escape(end_of(&raw, is_visible), is_visible))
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
    escape(&without_users(raw).replace("\r\n", "\n"), stays_in_text)
}

/// `raw` with the user and the password of every address hidden.
///
/// Rather too much than too little, as an address in an error is often a
/// malformed one: all up to the last `@` of the word, or of the quoted text,
/// as a password can hold a space.
///
/// # Arguments
///
/// * `raw` - The text
fn without_users(raw: &str) -> String {
    let mut clean = String::with_capacity(raw.len());
    // Every second piece is quoted, if the quotes are in order
    for (n, piece) in raw.split_inclusive(['"', '`']).enumerate() {
        if n % 2 == 1 && piece.contains("://") && !piece.contains('\n') {
            hide_user(piece, &mut clean);
        } else {
            let ends = |c: char| c.is_whitespace() || matches!(c, '\'' | '<' | '>');
            for word in piece.split_inclusive(ends) {
                hide_user(word, &mut clean);
            }
        }
    }
    clean
}

/// Adds a word to `clean`, without its user.
///
/// # Arguments
///
/// * `word` - The word
/// * `clean` - The text so far
fn hide_user(word: &str, clean: &mut String) {
    match user_in(word) {
        Some(user) => {
            clean.push_str(&word[..user.start]);
            clean.push_str("[REDACTED]");
            clean.push_str(&word[user.end..]);
        }
        None => clean.push_str(word),
    }
}

/// Where a word has a user, with or without a password: from `://`, or if it
/// has none from its start, to the last `@` that starts no image's digest.
/// `git@github.com:o/r` has no password and stays.
///
/// # Arguments
///
/// * `word` - The word
fn user_in(word: &str) -> Option<std::ops::Range<usize>> {
    const SCHEME: &str = "://";
    let is_user = |&(at, _): &(usize, &str)| !word[at..].starts_with("@sha256:");
    let (end, _) = word.rmatch_indices('@').find(is_user)?;
    let scheme = word[..end].find(SCHEME).map(|at| at + SCHEME.len());
    let start = scheme.or_else(|| word[..end].contains(':').then_some(0))?;
    Some(start..end)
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
    fn an_address_loses_its_user_and_password() {
        for (raw, shown) in [
            // Podman 5.4 and Docker 29
            (
                "Error: failed to connect: dial tcp: refused: ssh://qa:s3cret@example.test:22/run/p.sock",
                "Error: failed to connect: dial tcp: refused: ssh://[REDACTED]@example.test:22/run/p.sock",
            ),
            (
                "unable to parse docker host `qa:s3cret@example.test`",
                "unable to parse docker host `[REDACTED]@example.test`",
            ),
            // Malformed: a password with what ends one, twice in one message
            (
                "a \"tcp://qa:s3/c@r?et@h\", 'https://t0ken@h/x' b",
                "a \"tcp://[REDACTED]@h\", 'https://[REDACTED]@h/x' b",
            ),
            (
                "Failed: parse \"ssh://user:s3 cret@h\": net/url: invalid userinfo",
                "Failed: parse \"ssh://[REDACTED]@h\": net/url: invalid userinfo",
            ),
            // No user
            (
                "https://h/v2/library/alpine@sha256:4b7c alpine:3.23@sha256:4b7c",
                "https://h/v2/library/alpine@sha256:4b7c alpine:3.23@sha256:4b7c",
            ),
            (
                "git@github.com:o/r qa@example.test: @ http://h/",
                "git@github.com:o/r qa@example.test: @ http://h/",
            ),
        ] {
            assert_eq!(Shown::text(raw).as_str(), shown);
            assert_eq!(Shown::line(raw).as_str(), shown);
            assert_eq!(escaped(raw), shown);
        }
        // Not even a part of it when the text is cut there
        let long = format!("ssh://qa:{}@h{}", "s".repeat(3_000), "a".repeat(1_990));
        let shown = Shown::text(&long);
        assert!(shown.as_str().starts_with("EDACTED]@haa"), "{shown}");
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
