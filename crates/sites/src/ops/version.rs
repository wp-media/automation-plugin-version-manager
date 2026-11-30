//! PHP's `version_compare()` and the two WordPress checks built on it, so the
//! planner's requirement warnings (plan §6.7) agree with WordPress exactly:
//!
//! - `is_php_version_compatible($required)`: `empty($required) ||
//!   version_compare(PHP_VERSION, $required, '>=')`;
//! - `is_wp_version_compatible($required)`: the same against `$wp_version`
//!   cut at its first `-` (`6.9-RC1` counts as `6.9`), where a trimmed
//!   `$required` with more than one `.` and ending in `.0` loses that `.0`.
//!
//! Sources: `ext/standard/versioning.c` of php-src tag `php-8.4.28`
//! (`php_canonicalize_version`, `compare_special_version_forms`,
//! `php_version_compare`) and `wp-includes/functions.php` of WordPress
//! 7.1.3. PHP works on C strings: bytes cut at the first NUL, `isdigit` and
//! `isalnum` true for ASCII only (Linux, `C.UTF-8`), `strtol` saturating at
//! `i64::MAX` (64-bit `long`). Older PHP releases keep a trailing separator
//! as an empty part (`1.0.` < `1.0`), and the unreleased PHP-8.4 branch
//! compares numbers of any length: both differ only on such edge cases.

use std::cmp::Ordering;

/// PHP's special forms in its own order: a part matches the first form it
/// starts with (`strncmp` over the form's length).
const SPECIAL_FORMS: [(&[u8], i8); 10] = [
    (b"dev", 0),
    (b"alpha", 1),
    (b"a", 1),
    (b"beta", 2),
    (b"b", 2),
    (b"RC", 3),
    (b"rc", 3),
    (b"#", 4),
    (b"pl", 5),
    (b"p", 5),
];

/// The order of a part that matches no special form (PHP's `found = -1`).
const UNKNOWN_FORM: i8 = -1;

/// What PHP compares a number with when the other part is not one.
const NUMBER: &[u8] = b"#N#";

/// Whether a site running PHP `site` is too old for a plugin's `Requires
/// PHP` (`! is_php_version_compatible($required)`).
///
/// # Arguments
///
/// * `site` - `PHP_VERSION`
/// * `required` - The header value
pub(crate) fn php_below(site: &str, required: &str) -> bool {
    !php_empty(required) && compare(site, required) == Ordering::Less
}

/// Whether a site running WordPress `site` is too old for a plugin's
/// `Requires at least` (`! is_wp_version_compatible($required)`).
///
/// # Arguments
///
/// * `site` - `$wp_version`
/// * `required` - The header value
pub(crate) fn wp_below(site: &str, required: &str) -> bool {
    // `list( $version ) = explode( '-', $wp_version )`.
    let version = site.split('-').next().unwrap_or_default();
    let trimmed = php_trim(required);
    let required = match trimmed.strip_suffix(".0") {
        Some(cut) if trimmed.matches('.').count() > 1 => cut,
        _ => required,
    };
    !php_empty(required) && compare(version, required) == Ordering::Less
}

/// PHP's `empty()` of a string: `""` or `"0"`.
///
/// # Arguments
///
/// * `value` - The string
fn php_empty(value: &str) -> bool {
    value.is_empty() || value == "0"
}

/// PHP's `trim()` with its default characters (` \t\n\r\0\x0B`).
///
/// # Arguments
///
/// * `value` - The string
fn php_trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// PHP's `version_compare($a, $b)`.
///
/// # Arguments
///
/// * `a` - The first version, such as `8.4.26`
/// * `b` - The second version, such as `7.4`
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    compare_bytes(c_string(a.as_bytes()), c_string(b.as_bytes()))
}

/// What C sees of `bytes`: everything before the first NUL.
///
/// # Arguments
///
/// * `bytes` - A PHP string's bytes
fn c_string(bytes: &[u8]) -> &[u8] {
    bytes.split(|b| *b == 0).next().unwrap_or_default()
}

/// `php_version_compare()`: empty versions first, then the prepared forms
/// part by part; when one ends first, the other's rest decides: greater
/// when it starts with a digit, else compared with `#N#` (so an empty rest,
/// left by a trailing separator, is lower).
///
/// # Arguments
///
/// * `v1` - The first version (no NUL)
/// * `v2` - The second version (no NUL)
fn compare_bytes(v1: &[u8], v2: &[u8]) -> Ordering {
    match (v1.is_empty(), v2.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {}
    }
    let (p1, p2) = (prepare(v1), prepare(v2));
    let (mut side1, mut side2) = (Parts::new(&p1), Parts::new(&p2));
    while side1.continues() && side2.continues() {
        let order = compare_parts(side1.take(), side2.take());
        if order != Ordering::Equal {
            return order;
        }
    }
    if !side1.done {
        if starts_with_digit(side1.rest) {
            return Ordering::Greater;
        }
        return compare_bytes(side1.rest, NUMBER);
    }
    if !side2.done {
        if starts_with_digit(side2.rest) {
            return Ordering::Less;
        }
        return compare_bytes(NUMBER, side2.rest);
    }
    Ordering::Equal
}

/// A version as PHP compares it: as given when it starts with `#`, else
/// canonical.
///
/// # Arguments
///
/// * `version` - A non-empty version
fn prepare(version: &[u8]) -> Vec<u8> {
    if version.first() == Some(&b'#') {
        version.to_vec()
    } else {
        canonicalize(version)
    }
}

/// `php_canonicalize_version()`: the first byte is copied as is; then `-`,
/// `_` and `+` become `.`; a `.` goes between a digit and a non-digit
/// (neither being `.`), the byte itself kept whatever it is; any other byte
/// that is not an ASCII letter or digit becomes `.`; never two `.` in a row
/// are added, and a trailing `.` is dropped.
///
/// # Arguments
///
/// * `version` - A version
fn canonicalize(version: &[u8]) -> Vec<u8> {
    let Some((&first, rest)) = version.split_first() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(version.len() * 2);
    out.push(first);
    let mut previous = first;
    for &byte in rest {
        let boundary = (non_digit(previous) && byte.is_ascii_digit())
            || (previous.is_ascii_digit() && non_digit(byte));
        if matches!(byte, b'-' | b'_' | b'+') {
            separate(&mut out);
        } else if boundary {
            separate(&mut out);
            out.push(byte);
        } else if !byte.is_ascii_alphanumeric() {
            separate(&mut out);
        } else {
            out.push(byte);
        }
        previous = byte;
    }
    // A trailing separator leaves no empty last part (php-src #21689).
    if out.last() == Some(&b'.') {
        out.pop();
    }
    out
}

/// Add a `.` unless the canonical form already ends with one.
///
/// # Arguments
///
/// * `out` - The canonical form so far
fn separate(out: &mut Vec<u8>) {
    if out.last() != Some(&b'.') {
        out.push(b'.');
    }
}

/// PHP's `isndig`: neither a digit nor `.`.
///
/// # Arguments
///
/// * `byte` - A byte
fn non_digit(byte: u8) -> bool {
    !byte.is_ascii_digit() && byte != b'.'
}

/// Whether `part` starts with a digit (PHP's `isdigit(*p)`).
///
/// # Arguments
///
/// * `part` - Bytes
fn starts_with_digit(part: &[u8]) -> bool {
    part.first().is_some_and(u8::is_ascii_digit)
}

/// One side of PHP's part-by-part walk (`p` and `n` in its loop).
struct Parts<'v> {
    /// What is left, from the current part on (`p`).
    rest: &'v [u8],
    /// The part taken last had no `.` after it (`n == NULL`).
    done: bool,
}

impl<'v> Parts<'v> {
    /// A walk over `version`.
    ///
    /// # Arguments
    ///
    /// * `version` - A prepared version
    fn new(version: &'v [u8]) -> Self {
        Self {
            rest: version,
            done: false,
        }
    }

    /// Whether PHP's loop goes on on this side (`*p && n`).
    fn continues(&self) -> bool {
        !self.rest.is_empty() && !self.done
    }

    /// Take the current part (up to the next `.`) and move past the `.`.
    fn take(&mut self) -> &'v [u8] {
        match self.rest.iter().position(|b| *b == b'.') {
            Some(dot) => {
                let part = self.rest.get(..dot).unwrap_or_default();
                self.rest = self.rest.get(dot + 1..).unwrap_or_default();
                part
            }
            None => {
                self.done = true;
                self.rest
            }
        }
    }
}

/// Compare two parts: numbers by value, names by special form, a number
/// against a name as `#N#` (the form `#`).
///
/// # Arguments
///
/// * `x` - A part of the first version
/// * `y` - A part of the second version
fn compare_parts(x: &[u8], y: &[u8]) -> Ordering {
    match (starts_with_digit(x), starts_with_digit(y)) {
        (true, true) => strtol(x).cmp(&strtol(y)),
        (false, false) => form_order(x).cmp(&form_order(y)),
        (true, false) => form_order(NUMBER).cmp(&form_order(y)),
        (false, true) => form_order(x).cmp(&form_order(NUMBER)),
    }
}

/// `strtol(part, NULL, 10)` of a part starting with a digit: its leading
/// digits, saturating at `i64::MAX`.
///
/// # Arguments
///
/// * `part` - A part starting with a digit
fn strtol(part: &[u8]) -> i64 {
    part.iter()
        .take_while(|b| b.is_ascii_digit())
        .fold(0i64, |value, digit| {
            value
                .saturating_mul(10)
                .saturating_add(i64::from(digit - b'0'))
        })
}

/// The order of a name: the first special form it starts with.
///
/// # Arguments
///
/// * `part` - A part
fn form_order(part: &[u8]) -> i8 {
    SPECIAL_FORMS
        .iter()
        .find(|(form, _)| part.starts_with(form))
        .map_or(UNKNOWN_FORM, |(_, order)| *order)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `-1`, `0` or `1`, as PHP returns `version_compare()`.
    fn php(order: Ordering) -> i8 {
        order as i8
    }

    #[test]
    fn canonical_forms_follow_php() {
        let cases: [(&[u8], &[u8]); 14] = [
            (b"8.4.26", b"8.4.26"),
            (b"6.9-beta1", b"6.9.beta.1"),
            (b"1.0rc2", b"1.0.rc.2"),
            (b"1..2__3++4", b"1.2.3.4"),
            // The first byte is copied as is.
            (b"-1-", b"-.1"),
            (b"1.0.", b"1.0"),
            (b".", b""),
            (b".1", b".1"),
            // A byte after a digit is kept; elsewhere it separates.
            (b"1#", b"1.#"),
            (b"1.0#", b"1.0.#"),
            (b"a#b", b"a.b"),
            ("1é".as_bytes(), b"1.\xc3"),
            ("é2".as_bytes(), b"\xc3.2"),
            (b"1 2", b"1. .2"),
        ];
        for (version, canonical) in cases {
            assert_eq!(canonicalize(version), canonical, "{version:?}");
        }
        assert!(canonicalize(b"").is_empty());
    }

    #[test]
    fn php_strings_end_at_the_first_nul() {
        assert_eq!(compare("1.0\0junk", "1.0"), Ordering::Equal);
        assert_eq!(compare("\u{0}1", ""), Ordering::Equal);
    }

    #[test]
    fn numbers_saturate_like_strtol() {
        assert_eq!(strtol(b"99999999999999999999999"), i64::MAX);
        assert_eq!(strtol(b"9223372036854775807"), i64::MAX);
        assert_eq!(strtol(b"042"), 42);
    }

    #[test]
    fn versions_compare_as_php_does() {
        // Every answer was printed by `version_compare()` of PHP 8.4.26 on
        // Linux (the same versioning.c as 8.4.28); 261 024 generated pairs,
        // random bytes included, were cross-checked the same way.
        let cases: [(&str, &str, i8); 42] = [
            ("8.4.26", "7.4", 1),
            ("7.4", "7.4", 0),
            ("7.4", "8.0", -1),
            ("8.10", "8.9", 1),
            ("1.0", "1.0.0", -1),
            ("1.0.0", "1.0.0.0", -1),
            ("1.0-beta", "1.0", -1),
            ("1.0", "1.0-pl1", -1),
            ("1.0-dev", "1.0-alpha", -1),
            ("1.0-alpha", "1.0-a", 0),
            ("1.0-beta", "1.0-RC1", -1),
            ("1.0RC1", "1.0rc1", 0),
            ("1.0-foo", "1.0-dev", -1),
            ("1.0x", "1.0", -1),
            ("6.9-beta1", "6.9", -1),
            ("6.9-beta1", "6.9-beta2", -1),
            ("1-1", "1.1", 0),
            ("", "", 0),
            ("", "1", -1),
            ("1", "", 1),
            ("99999999999999999999999", "1", 1),
            // strtol saturates: both are i64::MAX.
            ("99999999999999999999", "99999999999999999998", 0),
            // Trailing separators are dropped.
            ("1.0.", "1.0", 0),
            ("1.0.", "1.0.", 0),
            ("1..0", "1.0", 0),
            ("1.0-", "1.0", 0),
            // A byte after a digit is its own part, compared as `#`.
            ("1.0#", "1.0.0", 0),
            ("1#", "1.0", 0),
            // A version starting with `#` is not canonicalized.
            ("#1", "1", 0),
            ("#", "1", 0),
            // The first byte is copied as is: an empty first part.
            (".1", "1", -1),
            (".", ".", -1),
            ("-1", "1", -1),
            ("a#b", "a", -1),
            // Non-ASCII bytes separate parts.
            ("1é", "1", -1),
            ("é2", "2", -1),
            ("1 2", "1.2", -1),
            ("8.4.26-1+ubuntu24.04.1", "8.4", 1),
            ("7.4.3-1+ubuntu", "7.4.3", 1),
            ("1.0a", "1.0.a", 0),
            ("1.0pl", "1.0p", 0),
            // C strings end at the first NUL.
            ("1.0\0x", "1.0", 0),
        ];
        for (a, b, expected) in cases {
            assert_eq!(php(compare(a, b)), expected, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn wordpress_checks_its_own_version_as_wordpress_does() {
        // `! is_wp_version_compatible()`, as WordPress 7.1.3's code printed
        // it on PHP 8.4.26.
        let cases = [
            ("6.9", "6.9", false),
            // The site's suffix is cut at the first `-`.
            ("6.9-RC1", "6.9", false),
            ("6.9-beta1-60000", "6.9.1", true),
            // A trimmed requirement with two dots or more loses a `.0`.
            ("6.9", "6.9.0", false),
            ("6.9", " 6.9.0 ", false),
            ("6.9", "6.9.0.0", true),
            ("6.9.1", "6.9.1.0", false),
            ("6.8", "6.9.0", true),
            ("6.9", "7", true),
            // `empty()`.
            ("6.9", "0", false),
            ("6.9", "", false),
        ];
        for (site, required, below) in cases {
            assert_eq!(wp_below(site, required), below, "{site:?} vs {required:?}");
        }
    }

    #[test]
    fn php_checks_its_version_as_wordpress_does() {
        // `! is_php_version_compatible()`, printed on PHP 8.4.26.
        let cases = [
            ("8.4.26", "7.4", false),
            ("7.4.33", "8.0", true),
            // No suffix cut for PHP: 8.0.0-dev is above 8.0.
            ("8.0.0-dev", "8.0", false),
            ("7.4", "7.4.0", true),
            ("8.4.26", "0", false),
            ("8.4.26", "", false),
        ];
        for (site, required, below) in cases {
            assert_eq!(php_below(site, required), below, "{site:?} vs {required:?}");
        }
    }
}
