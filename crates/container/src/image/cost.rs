//! What it costs to make an image: told before the first byte is loaded.

use std::fmt;

use super::recipe::Part;
use crate::{Kind, Php};

/// 10⁶ bytes.
const MB: u64 = 1_000_000;

/// The step of the shown numbers.
const STEP: u64 = 10;

/// What making the missing images costs, in bytes, and which engine keeps them.
/// Shown, it is the middle of a sentence, rounded up to 10 MB: `about 90 MB to
/// download, 370 MB of disk while it is made, 210 MB kept`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    /// The engine that makes and keeps them.
    pub engine: Kind,
    /// What is downloaded.
    pub download: u64,
    /// The most disk it takes while it is made, with what is kept.
    pub peak: u64,
    /// What stays on the disk.
    pub kept: u64,
}

impl Cost {
    /// A row of the table.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `download`, `peak`, `kept` - In MB
    const fn mb(engine: Kind, download: u64, peak: u64, kept: u64) -> Self {
        Self {
            engine,
            download: download * MB,
            peak: peak * MB,
            kept: kept * MB,
        }
    }

    /// The cost of one image: the table. Measured with `du` for every PHP on
    /// amd64 and arm64 with Docker 29, which keeps each layer twice,
    /// compressed and unpacked; the larger numbers, and more than 1 MB of room, as
    /// packages grow. The peak has the PHP on its way in it, a file of this machine.
    /// Podman needs less disk, and has no table of its own.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `part` - The image
    const fn of(engine: Kind, part: Part) -> Self {
        let (download, peak, kept) = match part {
            Part::Base => (56, 190, 168),
            Part::Php(Php::V7_4) => (34, 195, 37),
            Part::Php(Php::V8_0) => (39, 205, 40),
            Part::Php(Php::V8_1) => (43, 235, 50),
            Part::Php(Php::V8_2) => (44, 240, 50),
            Part::Php(Php::V8_3) => (45, 250, 52),
            Part::Php(Php::V8_4) => (49, 265, 55),
            Part::Php(Php::V8_5) => (52, 315, 65),
        };
        Self::mb(engine, download, peak, kept)
    }

    /// The cost of several images, made one after the other.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `parts` - The images in that order
    ///
    /// # Returns
    ///
    /// `None` for no image.
    pub(super) fn of_all(engine: Kind, parts: &[Part]) -> Option<Self> {
        parts
            .iter()
            .map(|&part| Self::of(engine, part))
            .reduce(|before, next| Self {
                engine,
                download: before.download + next.download,
                // What was made before stays while the next one is made
                peak: before.peak.max(before.kept + next.peak),
                kept: before.kept + next.kept,
            })
    }
}

impl fmt::Display for Cost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mb = |bytes: u64| bytes.div_ceil(STEP * MB) * STEP;
        write!(
            f,
            "about {} MB to download, {} MB of disk while it is made, {} MB kept",
            mb(self.download),
            mb(self.peak),
            mb(self.kept)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCKER: Kind = Kind::Docker;
    const PHP: Part = Part::Php(Php::V7_4);

    #[test]
    fn only_what_is_missing_is_counted() {
        assert_eq!(Cost::of_all(DOCKER, &[]), None);
        assert_eq!(
            Cost::of_all(DOCKER, &[PHP]),
            Some(Cost::mb(DOCKER, 34, 195, 37))
        );
        assert_eq!(
            Cost::of_all(DOCKER, &[Part::Base, PHP]),
            Some(Cost::mb(DOCKER, 56 + 34, 168 + 195, 168 + 37))
        );
    }

    #[test]
    fn the_peak_may_be_that_of_the_first_image() {
        // As the base's is, should a PHP ever take little
        let (big, small) = (Part::Php(Php::V8_5), Part::Php(Php::V7_4));
        let cost = Cost::of_all(DOCKER, &[big, small]).expect("a cost");
        assert_eq!(cost.peak, 315 * MB);
    }

    #[test]
    fn the_cost_is_told_rounded_up() {
        let both = Cost::of_all(DOCKER, &[Part::Base, PHP]).expect("a cost");
        assert_eq!(
            both.to_string(),
            "about 90 MB to download, 370 MB of disk while it is made, 210 MB kept"
        );
        for (bytes, shown) in [(1, 10), (10 * MB, 10), (10 * MB + 1, 20)] {
            let cost = Cost {
                engine: DOCKER,
                download: bytes,
                peak: bytes,
                kept: bytes,
            };
            let told = format!(
                "about {shown} MB to download, {shown} MB of disk while it is made, {shown} MB kept"
            );
            assert_eq!(cost.to_string(), told);
        }
    }

    #[test]
    fn every_image_takes_more_while_it_is_made_than_after_it() {
        for part in [Part::Base].into_iter().chain(Php::ALL.map(Part::Php)) {
            let Cost {
                download,
                peak,
                kept,
                ..
            } = Cost::of(DOCKER, part);
            assert!(0 < download && download < kept && kept < peak, "{part:?}");
        }
    }
}
