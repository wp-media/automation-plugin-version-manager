//! What `status` and `clean` tell.

use crate::shown::Shown;
use crate::{Error, Kind, Php, Result};

/// The engine that was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Used {
    /// Which one it is.
    pub kind: Kind,
    /// As [`Engine::context`](crate::Engine::context).
    pub context: Option<Shown>,
    /// As [`Engine::address`](crate::Engine::address).
    pub address: Option<Shown>,
    /// As [`Engine::is_elsewhere`](crate::Engine::is_elsewhere).
    pub is_elsewhere: bool,
    /// The other engine, if it is installed too. What apvm may have in there
    /// is neither told nor removed.
    pub other: Option<Kind>,
    /// Why that one cannot be used, if it was asked: only Docker is, when Podman
    /// is used and the user chose neither.
    pub other_problem: Option<Error>,
}

/// What [`status`](super::status) found.
#[derive(Debug)]
pub struct Status {
    /// The engine; else why none can be used here.
    pub engine: Result<Used>,
    /// apvm's images in it, a base before those on it.
    pub images: Vec<Image>,
    /// How many containers are left over.
    pub leftover_containers: usize,
    /// How many volumes lost their container.
    pub leftover_volumes: usize,
}

/// What an image is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The ground of those with PHP.
    Base,
    /// Builds run in it. `None`: a PHP that this apvm does not know.
    Php(Option<Php>),
    /// It lost its name to one that another apvm made at the same time.
    Nameless,
    /// A download that images are made of, left by an apvm that was stopped.
    Download,
}

impl Purpose {
    /// Its name for programs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Php(_) => "php",
            Self::Nameless => "nameless",
            Self::Download => "download",
        }
    }
}

/// An image that apvm has in an engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Its name, with its tag or digest; a nameless one's id.
    pub name: String,
    /// What it is for.
    pub purpose: Purpose,
    /// The disk it takes besides the image it stands on, if that is one of
    /// apvm's too: so all of them add up.
    pub bytes: u64,
    /// When it was made, RFC 3339; `None` if the engine does not tell.
    pub created: Option<String>,
    /// Whether this apvm uses it, and not another version.
    pub current: bool,
    /// Whether an image of the user's has all of it too: a tag of their own,
    /// or one built on it. Then removing it frees nothing.
    pub shared: bool,
}

impl Status {
    /// The size of all images.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        size(&self.images)
    }
}

/// The size of images together. What an engine tells is not trusted to add up:
/// it stops at the highest number.
fn size<'a>(images: impl IntoIterator<Item = &'a Image>) -> u64 {
    let sizes = images.into_iter().map(|image| image.bytes);
    sizes.fold(0, u64::saturating_add)
}

/// apvm's images in an engine, by name: what
/// [`engine_with_images`](super::engine_with_images) found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    /// The engine.
    pub engine: Kind,
    /// Their names, a base after those on it: the order in which the engine's
    /// `image rm` can remove them.
    pub images: Vec<String>,
}

/// What [`clean`](super::clean) did, or would do.
#[derive(Debug)]
pub struct Cleaned {
    /// The engine.
    pub engine: Used,
    /// The images that went.
    pub images: Vec<Image>,
    /// The names of the containers that went.
    pub containers: Vec<String>,
    /// The names of the volumes that went, as they had lost their container.
    pub volumes: Vec<String>,
    /// What stays of apvm's, and why.
    pub kept: Vec<Kept>,
}

impl Cleaned {
    /// The space that this frees: the images that went, without those that an
    /// image of the user's has too.
    #[must_use]
    pub fn bytes_freed(&self) -> u64 {
        size(self.images.iter().filter(|image| !image.shared))
    }
}

/// What apvm has in an engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Thing {
    /// An image.
    Image,
    /// A container.
    Container,
    /// A volume that lost its container.
    Volume,
}

impl Thing {
    /// Its name for programs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Container => "container",
            Self::Volume => "volume",
        }
    }
}

/// Something of apvm's that [`clean`](super::clean) left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// What it is.
    pub kind: Thing,
    /// Its name.
    pub name: String,
    /// Why it stays.
    pub why: Why,
}

/// Why something stays. Not `non_exhaustive`: the front ends list every reason,
/// and must not miss a new one.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Why {
    /// A container that runs.
    #[error("it is running: an apvm works in it")]
    Running,
    /// A container that did not start yet.
    #[error(
        "it is not running yet: an apvm may just be starting it (it goes once it is an hour old)"
    )]
    Starting,
    /// An image with a container, the user's own ones too.
    #[error("a container uses it")]
    InUse,
    /// A base with an image on it that stays.
    #[error("an image that stays is built on it")]
    Needed,
    /// An apvm is making an image, which may need this one.
    #[error("an apvm is making an image and may need it")]
    Making,
    /// An image so young that an apvm may still be making the next one of it.
    #[error("it is less than 10 minutes old: an apvm may just be making an image with it")]
    Young,
    /// The engine did not remove it.
    #[error("the engine did not remove it{}", said.as_ref().map(|said| format!(": {said}")).unwrap_or_default())]
    Refused {
        /// What it said, if anything.
        said: Option<Shown>,
    },
}

impl Why {
    /// The reason for programs.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Starting => "starting",
            Self::InUse => "in_use",
            Self::Needed => "needed",
            Self::Making => "making",
            Self::Young => "young",
            Self::Refused { .. } => "refused",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image of this size.
    fn image(bytes: u64, shared: bool) -> Image {
        Image {
            name: "sha256:0f".into(),
            purpose: Purpose::Nameless,
            bytes,
            created: None,
            current: false,
            shared,
        }
    }

    /// The sums of a status and of a clean-up with these images.
    fn sums(images: &[Image]) -> (u64, u64) {
        let status = Status {
            engine: Err(crate::Error::InsideContainer),
            images: images.to_vec(),
            leftover_containers: 0,
            leftover_volumes: 0,
        };
        let cleaned = Cleaned {
            engine: Used {
                kind: Kind::Docker,
                context: Some(Shown::line("prod")),
                address: None,
                is_elsewhere: false,
                other: None,
                other_problem: None,
            },
            images: images.to_vec(),
            containers: Vec::new(),
            volumes: Vec::new(),
            kept: Vec::new(),
        };
        (status.bytes(), cleaned.bytes_freed())
    }

    #[test]
    fn all_images_have_a_size_and_only_those_not_shared_free_it() {
        assert_eq!(sums(&[]), (0, 0));
        assert_eq!(sums(&[image(5, false), image(7, true)]), (12, 5));
    }

    #[test]
    fn sizes_that_are_too_much_stop_at_the_highest_number() {
        let images = [image(u64::MAX, false), image(1, false), image(1, true)];
        assert_eq!(sums(&images), (u64::MAX, u64::MAX));
    }
}
