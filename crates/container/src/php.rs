//! The PHP versions a build container can have.

use std::fmt;

/// A PHP version, as major and minor, that a build container can have. The
/// order is by version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Php {
    /// PHP 7.4
    V7_4,
    /// PHP 8.0
    V8_0,
    /// PHP 8.1
    V8_1,
    /// PHP 8.2
    V8_2,
    /// PHP 8.3
    V8_3,
    /// PHP 8.4
    V8_4,
    /// PHP 8.5
    V8_5,
}

impl Php {
    /// Every version, lowest first.
    pub const ALL: [Self; 7] = [
        Self::V7_4,
        Self::V8_0,
        Self::V8_1,
        Self::V8_2,
        Self::V8_3,
        Self::V8_4,
        Self::V8_5,
    ];

    /// The lowest version that is not lower than the given one, for a plugin
    /// that needs `major.minor` or later.
    ///
    /// # Arguments
    ///
    /// * `major` - The major version the plugin needs, such as 7 of `7.4`
    /// * `minor` - The minor version the plugin needs, such as 4 of `7.4`
    ///
    /// # Returns
    ///
    /// `None` if every version here is lower.
    ///
    /// ```
    /// use apvm_container::Php;
    ///
    /// assert_eq!(Php::at_least(7, 2), Some(Php::V7_4));
    /// assert_eq!(Php::at_least(8, 1), Some(Php::V8_1));
    /// assert_eq!(Php::at_least(9, 0), None);
    /// ```
    #[must_use]
    pub fn at_least(major: u32, minor: u32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|php| php.number() >= (major, minor))
    }

    /// The digest of the official image its PHP is taken from,
    /// `docker.io/library/php:<version>-cli-alpine`: `sha256:` and 64
    /// hexadecimal digits. It names the index of all platforms, so one digest
    /// serves amd64 and arm64.
    ///
    /// Pinned, so that every machine builds with the same PHP; read from
    /// Docker Hub on 2026-12-27.
    #[must_use]
    pub const fn digest(self) -> &'static str {
        match self {
            Self::V7_4 => "sha256:0d67d81f60f4a400f1b68e3a41e910c98c5e08f49e515f6855561a0f24d37852",
            Self::V8_0 => "sha256:d3cd7dd3d043b0de163d36e9e8837f8a76770b970ad4df4e737a215793e9070b",
            Self::V8_1 => "sha256:7949370448b0b4d9787776dc5968e0fd8d48763292344b5fbf21539441228a98",
            Self::V8_2 => "sha256:f3a0714a115a032a080de9d1d7d09c4d9e414c25a8b9bdb49c6028a8d0474eb5",
            Self::V8_3 => "sha256:b81219eb5ea552160b50778b391694647dd49b75436365358052e1cbb01359a6",
            Self::V8_4 => "sha256:c9d55046ede7de592a7af08e95bad3d634c9872042ecc4dfc6c86309dc7a3f0e",
            Self::V8_5 => "sha256:1b48ad5ea01c402dc18f76243b8ff161212da7f344c4ebedef710a7d07961a13",
        }
    }

    /// The version as `(major, minor)`.
    #[must_use]
    pub const fn number(self) -> (u32, u32) {
        match self {
            Self::V7_4 => (7, 4),
            Self::V8_0 => (8, 0),
            Self::V8_1 => (8, 1),
            Self::V8_2 => (8, 2),
            Self::V8_3 => (8, 3),
            Self::V8_4 => (8, 4),
            Self::V8_5 => (8, 5),
        }
    }
}

/// `7.4`: as in a plugin's header and in the image's tag.
impl fmt::Display for Php {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor) = self.number();
        write!(f, "{major}.{minor}")
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// The next higher version. A new variant does not compile until it has a
    /// place here.
    fn next(php: Php) -> Option<Php> {
        match php {
            Php::V7_4 => Some(Php::V8_0),
            Php::V8_0 => Some(Php::V8_1),
            Php::V8_1 => Some(Php::V8_2),
            Php::V8_2 => Some(Php::V8_3),
            Php::V8_3 => Some(Php::V8_4),
            Php::V8_4 => Some(Php::V8_5),
            Php::V8_5 => None,
        }
    }

    #[test]
    fn no_version_is_missing_from_all() {
        let every: Vec<Php> = std::iter::successors(Some(Php::V7_4), |php| next(*php)).collect();
        assert_eq!(every, Php::ALL);
    }

    #[test]
    fn every_version_is_shown_as_major_and_minor_lowest_first() {
        let shown: Vec<String> = Php::ALL.iter().map(Php::to_string).collect();
        assert_eq!(shown, ["7.4", "8.0", "8.1", "8.2", "8.3", "8.4", "8.5"]);
        assert!(Php::ALL.is_sorted());
    }

    #[test]
    fn a_need_is_met_by_the_lowest_version_that_is_not_lower() {
        for ((major, minor), expected) in [
            ((5, 6), Some(Php::V7_4)),
            ((7, 0), Some(Php::V7_4)),
            ((7, 2), Some(Php::V7_4)),
            ((7, 4), Some(Php::V7_4)),
            // Never released, but higher than 7.4
            ((7, 5), Some(Php::V8_0)),
            ((8, 0), Some(Php::V8_0)),
            ((8, 5), Some(Php::V8_5)),
            ((8, 6), None),
            // Major first: 9.0 is not met by 8.5
            ((9, 0), None),
            ((u32::MAX, u32::MAX), None),
        ] {
            assert_eq!(Php::at_least(major, minor), expected, "{major}.{minor}");
        }
    }

    #[test]
    fn every_version_meets_its_own_need() {
        for php in Php::ALL {
            let (major, minor) = php.number();
            assert_eq!(Php::at_least(major, minor), Some(php));
        }
    }

    #[test]
    fn every_digest_is_a_sha256_of_its_own() {
        for php in Php::ALL {
            let hex = php.digest().strip_prefix("sha256:").unwrap_or_default();
            assert_eq!(hex.len(), 64, "{php}");
            assert!(
                hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{php}"
            );
        }
        let digests: HashSet<_> = Php::ALL.iter().map(|php| php.digest()).collect();
        assert_eq!(digests.len(), Php::ALL.len());
    }
}
