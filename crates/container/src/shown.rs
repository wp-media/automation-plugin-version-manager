//! Text of others (an engine, a container, a repository) that is safe to
//! print.

use std::fmt;

/// The most characters a [`Shown`] has.
const MOST: usize = 2_000;

/// What starts an address, after its kind.
const SCHEME: &str = "://";

/// Stands for the user and the password of an address.
const REDACTED: &str = "[REDACTED]";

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

/// What a program printed, of any length: escaped as [`Shown::text`] does, but
/// made for reading it whole.
///
/// - Progress that later text overwrote after a `\r` is left out.
/// - Only what is a user in a well-formed address is hidden: programs name
///   many packages and files with an `@`, and hardly a malformed address.
///
/// # Arguments
///
/// * `raw` - The output as it came
#[must_use]
pub fn output(raw: &str) -> String {
    let left = without_overwritten(&raw.replace("\r\n", "\n"));
    escape(&without_real_users(&left), stays_in_text)
}

/// `raw` without what later text of the same line overwrote after a `\r`.
///
/// As on a terminal of any width, with one difference: a text that is
/// overwritten only in part, a long error by a short word, stays whole, on a
/// line of its own. So nothing is hidden that a terminal would show.
///
/// # Arguments
///
/// * `raw` - The text, with `\n` for a newline
fn without_overwritten(raw: &str) -> String {
    let mut left = String::with_capacity(raw.len());
    for line in raw.split_inclusive('\n') {
        let (text, end) = match line.strip_suffix('\n') {
            Some(text) => (text, "\n"),
            None => (line, ""),
        };
        if text.contains('\r') {
            left.push_str(&still_seen(text).join("\n"));
        } else {
            left.push_str(text);
        }
        left.push_str(end);
    }
    left
}

/// The texts of a line with `\r` between them that are not overwritten as a
/// whole, the first one first. Each is longer than all after it.
///
/// # Arguments
///
/// * `line` - The line
fn still_seen(line: &str) -> Vec<&str> {
    let mut overwritten = 0;
    let mut seen: Vec<&str> = Vec::new();
    for text in line.rsplit('\r') {
        if most_columns(text.trim_end()) > overwritten {
            seen.push(text);
        }
        overwritten = overwritten.max(least_columns(text));
    }
    seen.reverse();
    seen
}

/// The most columns a text takes on a terminal: East Asian characters take
/// two, others one or none.
fn most_columns(text: &str) -> usize {
    let columns = |c| if is_narrow(c) { 1 } else { 2 };
    text.chars().map(columns).sum()
}

/// The columns a text overwrites for sure: those before the first character
/// that may take none, or, as in an escape sequence, does something else.
fn least_columns(text: &str) -> usize {
    text.chars().take_while(|&c| is_narrow(c)).count()
}

/// Whether `c` takes exactly one column: ASCII, and the blocks that progress
/// bars are made of (arrows, lines, blocks, symbols, braille).
fn is_narrow(c: char) -> bool {
    matches!(c, ' '..='~' | '\u{2190}'..='\u{22FF}' | '\u{2500}'..='\u{25FC}' | '\u{2800}'..='\u{28FF}')
}

/// `raw` with the user and the password of every well-formed address hidden:
/// a user ends before the first `/`, `?` or `#`, so
/// `https://h/@scope%2fname` has none.
///
/// # Arguments
///
/// * `raw` - The text
fn without_real_users(raw: &str) -> String {
    // What no address can hold as it is. A `'` it can
    let ends = |c: char| c.is_whitespace() || matches!(c, '"' | '`' | '<' | '>');
    let mut clean = String::with_capacity(raw.len());
    for word in raw.split_inclusive(ends) {
        let mut rest = word;
        let mut has_scheme = false;
        while let Some(scheme) = scheme_in(rest) {
            hide_real_user(&rest[..scheme.start], has_scheme, &mut clean);
            clean.push_str(&rest[scheme.clone()]);
            rest = &rest[scheme.end..];
            has_scheme = true;
        }
        hide_real_user(rest, has_scheme, &mut clean);
    }
    clean
}

/// Where the first `://` of a word is, also as PHP writes it in JSON.
///
/// Both forms in one pass that ends at the first one: a word may be megabytes
/// of them, and a search for each form reads to its end every time.
fn scheme_in(word: &str) -> Option<std::ops::Range<usize>> {
    word.match_indices(':').find_map(|(at, _)| {
        let found = [SCHEME, r":\/\/"]
            .into_iter()
            .find(|scheme| word[at..].starts_with(scheme))?;
        Some(at..at + found.len())
    })
}

/// Adds a part of a word to `clean`, without the user it may start with.
///
/// # Arguments
///
/// * `part` - The part: an address after its `://`, or what stands before one
/// * `has_scheme` - Whether a `://` stands before it
/// * `clean` - The text so far
fn hide_real_user(part: &str, has_scheme: bool, clean: &mut String) {
    let end = part.find(['/', '?', '#', '\\']).unwrap_or(part.len());
    match real_user_in(&part[..end], has_scheme) {
        Some(user) => {
            clean.push_str(&part[..user.start]);
            clean.push_str(REDACTED);
            clean.push_str(&part[user.end..]);
        }
        None => clean.push_str(part),
    }
}

/// Where the part of an address before its path has a user.
///
/// # Arguments
///
/// * `start` - That part: `user:password@host:port`
/// * `has_scheme` - Whether a `://` stands before it. Without one it is only
///   an address if it has a password: `name@1.2` is a package. So is
///   `npm:name@1.2`, npm's way to give one another name
fn real_user_in(start: &str, has_scheme: bool) -> Option<std::ops::Range<usize>> {
    let from = start.len() - start.trim_start_matches('\'').len();
    let at = last_at(start).filter(|&at| at > from)?;
    let user = &start[from..at];
    let is_package = user.starts_with("npm:") || user.contains("@npm:");
    let has_password = || {
        user.split_once(':')
            .is_some_and(|(_, word)| !word.is_empty())
    };
    (has_scheme || (has_password() && !is_package)).then_some(from..at)
}

/// The last `@` that starts no image's digest.
fn last_at(text: &str) -> Option<usize> {
    let is_user = |&(at, _): &(usize, &str)| !text[at..].starts_with("@sha256:");
    let (at, _) = text.rmatch_indices('@').find(is_user)?;
    Some(at)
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
            clean.push_str(REDACTED);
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
    let end = last_at(word)?;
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
            if !raw.contains("\rc") {
                assert_eq!(output(raw), shown);
            }
        }
        assert_eq!(Shown::text("\n a \r\n\n").to_string(), "a");
        // For output that is shown whole, no blank space is taken away
        assert_eq!(output("\n a \r\n"), "\n a \n");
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
        }
        // Not even a part of it when the text is cut there
        let long = format!("ssh://qa:{}@h{}", "s".repeat(3_000), "a".repeat(1_990));
        let shown = Shown::text(&long);
        assert!(shown.as_str().starts_with("EDACTED]@haa"), "{shown}");
    }

    #[test]
    fn a_program_can_name_packages_and_files_with_an_at() {
        for said in [
            "npm error 404 Not Found - GET https://registry.npmjs.org/@acme-nope%2fx - Not found",
            "npm error 404  '@acme-nope/x@1.0.0' is not in this registry.",
            "at file:///work/repo/node_modules/@wordpress/x.js:12:5",
            "see https://h?q=a@b, https://h#a@b and https://h/a:b@c",
            "in webpack://@wordpress/x/index.js and node:internal/x@1",
            "npm error notarget no match for cjs@npm:string-width@^9, npm:react@17 or npm:@a/b@1",
            r#"{"url":"https://h","name":"x@1.2"}"#,
            "alpine:3.23@sha256:4b7c git@github.com:o/r @ qa@example.test: a:@b",
        ] {
            assert_eq!(output(said), said);
        }
    }

    #[test]
    fn the_password_of_a_real_address_is_hidden_in_output_too() {
        for (raw, shown) in [
            (
                "unable to access 'https://qa:s3cret@h.test/o/r.git/': 403",
                "unable to access 'https://[REDACTED]@h.test/o/r.git/': 403",
            ),
            ("https://t0ken@h/@a/b", "https://[REDACTED]@h/@a/b"),
            ("https://qa:s3@c'r%2Fet@h:1?x", "https://[REDACTED]@h:1?x"),
            ("https://qa:s3cret@h", "https://[REDACTED]@h"),
            // JSON made by PHP
            (
                r#"{"url":"https:\/\/qa:s3cret@h\/@a\/b"}"#,
                r#"{"url":"https:\/\/[REDACTED]@h\/@a\/b"}"#,
            ),
            (
                "<ssh://qa:a@h>\"ssh://b@h\"",
                "<ssh://[REDACTED]@h>\"ssh://[REDACTED]@h\"",
            ),
            // Each of several in one word
            (
                "http://qa:s3@p/?to=https://qa:s3@h/,a:b@c",
                "http://[REDACTED]@p/?to=https://[REDACTED]@h/,a:b@c",
            ),
            // A proxy may be written without a scheme
            (
                "proxy 'qa:s3cret@proxy.test:3128'",
                "proxy '[REDACTED]@proxy.test:3128'",
            ),
            ("qa@x.test:s3cret@proxy.test/", "[REDACTED]@proxy.test/"),
        ] {
            assert_eq!(output(raw), shown);
        }
    }

    #[test]
    fn progress_that_was_overwritten_is_left_out() {
        for (raw, left) in [
            // curl
            ("a\n\r  0  0 0\r 50  9 1\r100 18 1\nb\n", "a\n100 18 1\nb\n"),
            // A line that ends with one keeps its text
            ("50%\r100%\r\nb\r", "100%\nb"),
            ("100%\r\r\nb", "100%\nb"),
            // Cleared with spaces
            ("50% of it\r         \rdone", "done"),
            (
                "\u{280b} [\u{2588}\u{2591}]\r\u{2819} [\u{2588}\u{2588}]",
                "\u{2819} [\u{2588}\u{2588}]",
            ),
            ("\r\r\n", "\n"),
        ] {
            assert_eq!(output(raw), left, "{raw:?}");
        }
    }

    #[test]
    fn what_a_terminal_still_shows_in_part_stays_whole() {
        for (raw, left) in [
            (
                "error: no such package\rok\n",
                "error: no such package\nok\n",
            ),
            ("error: a\r100%\r9%\r8%", "error: a\n100%\n8%"),
            // None of these moves over the error
            ("error\r\u{1b}[0m\u{1b}[0m", "error\n\\u{1b}[0m\\u{1b}[0m"),
            ("error\ra\tbcdef", "error\na\tbcdef"),
            (
                "error\r\u{301}\u{301}\u{301}\u{301}\u{301}",
                "error\n\u{301}\u{301}\u{301}\u{301}\u{301}",
            ),
            // Two columns each
            ("\u{8a71}\u{8a71}\rabc", "\u{8a71}\u{8a71}\nabc"),
            ("\u{8a71}\u{8a71}\rabcd", "abcd"),
        ] {
            assert_eq!(output(raw), left, "{raw:?}");
        }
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
        assert_eq!(output(&format!("ab{exact}")).chars().count(), MOST + 2);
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

    /// Each form of the start of an address, wherever the other one is.
    #[test]
    fn the_first_start_of_an_address_is_found() {
        for (word, start) in [
            ("a:/b://c", Some(4..7)),
            (r"a:\/\/b://c", Some(1..6)),
            (r"a://b:\/\/c", Some(1..4)),
            (":::://", Some(3..6)),
            (r":\/:\/\/", Some(3..8)),
            (r"\u{e9}:\//", None),
            (":/", None),
            ("", None),
        ] {
            assert_eq!(scheme_in(word), start, "{word}");
        }
    }

    /// Whatever a script prints: escaping it does not give control back, so no
    /// time limit and no Ctrl-C would stop it. A second or two in a debug build;
    /// a search that starts anew at every address takes many minutes.
    #[cfg(unix)]
    #[test]
    fn megabytes_of_anything_are_escaped_soon() {
        /// Half of what is kept of a step's output.
        const MUCH: usize = 2 * 1024 * 1024;
        for unit in [
            "://",
            r":\/\/",
            ":",
            "/",
            "\\",
            "@",
            "://a:b@",
            "a:b@",
            "@sha256:",
            "@npm:",
            "'",
            "\"",
            "\"://",
            "`",
            " ",
            "\t",
            "\r",
            "a\r",
            "\r\n",
            "\u{8a71}\r",
            "\u{8a71}",
            "\u{1b}",
            "\u{e0001}",
            "\u{fffd}",
            "x",
        ] {
            apvm_process::test_support::must_end(move || {
                let raw = unit.repeat(MUCH / unit.len());
                // The longest escape: one byte becomes six
                assert!(output(&raw).len() <= 6 * raw.len(), "{unit:?}");
                assert!(Shown::text(&raw).as_str().chars().count() <= MOST);
                assert!(Shown::line(&raw).as_str().chars().count() <= MOST);
            });
        }
    }
}
