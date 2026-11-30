//! PHP's `version_compare()`, which WordPress uses to check a plugin's
//! `Requires PHP` and `Requires at least` headers
//! (`is_php_version_compatible`, `is_wp_version_compatible`: compatible when
//! `version_compare(<site's>, <required>, '>=')`). Ported from PHP 8.4's
//! `ext/standard/versioning.c`, so the planner's requirement warnings
//! (plan §6.7) agree with WordPress on `6.9-beta1` < `6.9` < `6.9.1`.

use std::cmp::Ordering;

/// The special forms PHP orders non-numeric parts by; a part matches the
/// first form it starts with. Any other text is below them all.
const SPECIAL_FORMS: [(&str, i8); 10] = [
    ("dev", 0),
    ("alpha", 1),
    ("a", 1),
    ("beta", 2),
    ("b", 2),
    ("RC", 3),
    ("rc", 3),
    ("#", 4),
    ("pl", 5),
    ("p", 5),
];

/// The order PHP gives a part that matches no special form.
const UNKNOWN_FORM: i8 = -6;

/// The order of a number compared with a non-numeric part (PHP compares
/// the number as the special form `#N#`, which matches `#`).
const NUMBER_FORM: i8 = 4;

/// PHP's `version_compare($a, $b)`.
///
/// # Arguments
///
/// * `a` - The first version, such as `8.4.26`
/// * `b` - The second version, such as `7.4`
///
/// # Returns
///
/// How `a` compares with `b`. Two empty versions are equal; an empty one is
/// lower than any other.
pub(crate) fn compare(a: &str, b: &str) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        (false, false) => {}
    }
    compare_parts(&parts(a), &parts(b))
}

/// Whether a site running `site` is too old for `required`, as WordPress
/// decides it (`! version_compare( $site, $required, '>=' )`). An empty
/// requirement is always met.
///
/// # Arguments
///
/// * `site` - The site's version (PHP or WordPress)
/// * `required` - The plugin's header value
pub(crate) fn is_below(site: &str, required: &str) -> bool {
    !required.is_empty() && compare(site, required) == Ordering::Less
}

/// The parts of `version` after PHP's canonicalization: `-`, `_` and `+`
/// and any other character that is neither a letter nor a digit separate
/// parts, as does every change between digits and non-digits; empty parts
/// are dropped (`strtok`).
///
/// # Arguments
///
/// * `version` - A non-empty version
fn parts(version: &str) -> Vec<&str> {
    let mut out = Vec::new();
    // Where the current part starts, and whether it is digits.
    let mut start: Option<(usize, bool)> = None;
    for (at, c) in version.char_indices() {
        let digit = c.is_ascii_digit();
        let ends_part = !c.is_ascii_alphanumeric() || start.is_some_and(|(_, d)| d != digit);
        if ends_part {
            out.extend(start.take().and_then(|(begin, _)| version.get(begin..at)));
        }
        if c.is_ascii_alphanumeric() && start.is_none() {
            start = Some((at, digit));
        }
    }
    out.extend(start.and_then(|(begin, _)| version.get(begin..)));
    out
}

/// Compare canonical parts pairwise, then the longer tail (PHP: a numeric
/// first extra part makes its version greater; a non-numeric one is
/// compared with `#N#`, so `1.0-beta` < `1.0` < `1.0.0` < `1.0-pl`).
///
/// # Arguments
///
/// * `a` - The first version's parts
/// * `b` - The second version's parts
fn compare_parts(a: &[&str], b: &[&str]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let order = compare_part(x, y);
        if order != Ordering::Equal {
            return order;
        }
    }
    let common = a.len().min(b.len());
    match (a.get(common), b.get(common)) {
        (Some(extra), None) => tail_order(extra),
        (None, Some(extra)) => tail_order(extra).reverse(),
        _ => Ordering::Equal,
    }
}

/// How a version with the extra part `extra` compares with one that ends
/// before it.
///
/// # Arguments
///
/// * `extra` - The first part the other version lacks
fn tail_order(extra: &str) -> Ordering {
    if is_number(extra) {
        return Ordering::Greater;
    }
    form_order(extra).cmp(&NUMBER_FORM)
}

/// Compare two canonical parts: numbers by value, other parts by their
/// special form, a number against text as the form `#`.
///
/// # Arguments
///
/// * `x` - A part of the first version
/// * `y` - A part of the second version
fn compare_part(x: &str, y: &str) -> Ordering {
    match (is_number(x), is_number(y)) {
        (true, true) => number(x).cmp(&number(y)),
        (false, false) => form_order(x).cmp(&form_order(y)),
        (true, false) => NUMBER_FORM.cmp(&form_order(y)),
        (false, true) => form_order(x).cmp(&NUMBER_FORM),
    }
}

/// Whether `part` is a number (canonical parts are all digits or none).
///
/// # Arguments
///
/// * `part` - A canonical part
fn is_number(part: &str) -> bool {
    part.bytes().next().is_some_and(|b| b.is_ascii_digit())
}

/// The value of a numeric part, saturating like PHP's `strtol`.
///
/// # Arguments
///
/// * `part` - A part of ASCII digits
fn number(part: &str) -> u64 {
    part.bytes().fold(0u64, |value, digit| {
        value
            .saturating_mul(10)
            .saturating_add(u64::from(digit - b'0'))
    })
}

/// The order of a non-numeric part: the first special form it starts with.
///
/// # Arguments
///
/// * `part` - A non-numeric part
fn form_order(part: &str) -> i8 {
    SPECIAL_FORMS
        .iter()
        .find(|(form, _)| part.starts_with(form))
        .map_or(UNKNOWN_FORM, |(_, order)| *order)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_parts_split_at_separators_and_digit_changes() {
        assert_eq!(parts("8.4.26"), ["8", "4", "26"]);
        assert_eq!(parts("6.9-beta1"), ["6", "9", "beta", "1"]);
        assert_eq!(parts("1.0rc2"), ["1", "0", "rc", "2"]);
        assert_eq!(parts("1..2__3++4"), ["1", "2", "3", "4"]);
        assert_eq!(parts("7.4.3-1+ubuntu"), ["7", "4", "3", "1", "ubuntu"]);
        assert_eq!(parts("-1-"), ["1"]);
        assert_eq!(parts("é2"), ["2"]);
    }

    #[test]
    fn versions_compare_as_php_does() {
        // Expected values from PHP 8.4's version_compare().
        let cases = [
            ("8.4.26", "7.4", Ordering::Greater),
            ("7.4", "7.4", Ordering::Equal),
            ("7.4", "8.0", Ordering::Less),
            ("8.10", "8.9", Ordering::Greater),
            ("1.0", "1.0.0", Ordering::Less),
            ("1.0-beta", "1.0", Ordering::Less),
            ("1.0", "1.0-pl1", Ordering::Less),
            ("1.0-dev", "1.0-alpha", Ordering::Less),
            ("1.0-alpha", "1.0-a", Ordering::Equal),
            ("1.0-beta", "1.0-RC1", Ordering::Less),
            ("1.0RC1", "1.0rc1", Ordering::Equal),
            ("1.0-foo", "1.0-dev", Ordering::Less),
            ("6.9-beta1", "6.9", Ordering::Less),
            ("6.9-beta1", "6.9-beta2", Ordering::Less),
            ("1-1", "1.1", Ordering::Equal),
            ("", "", Ordering::Equal),
            ("", "1", Ordering::Less),
            ("1", "", Ordering::Greater),
            ("99999999999999999999999", "1", Ordering::Greater),
        ];
        for (a, b, expected) in cases {
            assert_eq!(compare(a, b), expected, "{a} vs {b}");
            assert_eq!(compare(b, a), expected.reverse(), "{b} vs {a}");
        }
    }

    #[test]
    fn a_requirement_is_met_by_an_equal_or_newer_version() {
        assert!(is_below("7.4.33", "8.0"));
        assert!(is_below("6.9-RC1", "6.9"));
        assert!(!is_below("8.4.26", "7.4"));
        assert!(!is_below("6.5", "6.5"));
        assert!(!is_below("6.5", ""), "an empty header requires nothing");
    }
}
