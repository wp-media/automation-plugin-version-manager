//! Leaves nothing behind that is not needed: the pinned images, images that
//! lost their name, images of other versions of apvm.
//!
//! All of it is best effort: a build never fails for it, and what is left
//! goes the next time. No image is ever removed by force, so none that a
//! container uses; and none that is the user's: only what has apvm's label,
//! or is one of the pinned images and has no tag.
//!
//! One exception: an image somebody built `FROM` one of apvm's inherits the
//! label, as it does everything else that both engines tell. When such a one
//! has lost its name and no container uses it, it goes too.

use std::time::Duration;

use tokio::time::timeout;

use super::NAMES;
use super::calls::answer;
use super::recipe::{self, BASE_TAG, LABEL, REPOSITORY};
use crate::Engine;
use crate::shown::Shown;

/// How long all of a clean-up may take: an engine that hangs holds up no
/// build.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);

/// How old an image of another version of apvm is when it is removed. Both
/// versions may be in use (the CLI and an npm package): each then makes its
/// images once a day at most.
const OLD: Duration = Duration::from_secs(24 * 60 * 60);

/// How old an image without a name is when it is removed. One that is just
/// being committed has none for a moment, and would be gone when it gets it.
pub(crate) const YOUNG: Duration = Duration::from_secs(10 * 60);

/// The tags of an image, one per line.
const TAGS: &str = "{{range .RepoTags}}{{println .}}{{end}}";

impl Engine {
    /// Removes the images that other versions of apvm made more than 24 hours
    /// ago, but for those in use, and what is left of two that made the same
    /// image at once. To be called after a build, so that an update keeps the
    /// space of the old images only until then.
    ///
    /// Never fails, and takes at most a minute: what cannot be removed stays.
    pub async fn remove_old_images(&self) {
        let work = async {
            remove_nameless(self).await;
            remove_older(self, OLD).await;
        };
        let _ = timeout(LIMIT, work).await;
    }
}

/// Removes all that apvm does not need any more, when the disk is too full
/// for an image.
///
/// # Arguments
///
/// * `engine` - The engine
pub(super) async fn make_room(engine: &Engine) {
    tidy(engine, &[]).await;
    engine.remove_old_images().await;
}

/// Cleans up after images were made, or could not be.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `commits` - The ids of the images this apvm made just now, the first one
///   first. One whose name another apvm took is not needed. The last one
///   goes first, as it stands on the one before
pub(crate) async fn tidy(engine: &Engine, commits: &[String]) {
    let work = async {
        for id in commits.iter().rev().filter(|id| !id.is_empty()) {
            remove_untagged(engine, id).await;
        }
        remove_nameless(engine).await;
        for source in recipe::sources() {
            remove_untagged(engine, &source).await;
        }
    };
    let _ = timeout(LIMIT, work).await;
}

/// Removes apvm's images that have no name: two apvm made the same one at
/// once, the later one took the name, and the other one ended before that.
/// Only when they are 10 minutes old.
///
/// Never `image prune`: in Docker 29 it makes every download fail that is in
/// progress, the user's own and that of another apvm.
///
/// # Arguments
///
/// * `engine` - The engine
async fn remove_nameless(engine: &Engine) {
    match nameless(engine, Some(YOUNG)).await {
        Ok(ids) => {
            for id in &ids {
                let _ = remove(engine, &["image", "rm", id]).await;
            }
        }
        Err(said) => tracing::debug!("images without a name cannot be listed: {said}"),
    }
}

/// The ids of apvm's images that have no name.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `age` - Only those at least that old
///
/// # Errors
///
/// What the engine said instead.
pub(crate) async fn nameless(engine: &Engine, age: Option<Duration>) -> Result<Vec<String>, Shown> {
    let start = ["image", "ls", "-q", "--no-trunc"];
    list(engine, &start, age, &["--filter", "dangling=true"]).await
}

/// The names of apvm's images, and of all that somebody built `FROM` one:
/// [`tag_of`] tells them apart.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `age` - Only those at least that old
///
/// # Errors
///
/// What the engine said instead.
pub(crate) async fn named(engine: &Engine, age: Option<Duration>) -> Result<Vec<String>, Shown> {
    list(engine, &["image", "ls"], age, &["--format", NAMES]).await
}

/// The lines of a list of images with apvm's label.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `start` - The command
/// * `age` - Only those at least that old, by the engine's clock
/// * `end` - More options
///
/// # Errors
///
/// What the engine said instead.
async fn list(
    engine: &Engine,
    start: &[&str],
    age: Option<Duration>,
    end: &[&str],
) -> Result<Vec<String>, Shown> {
    let label = format!("label={LABEL}");
    let until = age.map(|age| format!("until={}s", age.as_secs()));
    let mut args = [start, &["--filter", &label]].concat();
    if let Some(until) = &until {
        args.extend(["--filter", until]);
    }
    args.extend(end);
    let lines = answer(engine, &args).await?;
    let lines = lines.lines().map(str::trim).filter(|line| !line.is_empty());
    Ok(lines.map(str::to_string).collect())
}

/// Removes an image, unless it has a tag. A pinned one with a tag is the
/// user's: in Docker removing it by its digest would take the tag along.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `image` - Its name with its digest, or its id
pub(super) async fn remove_untagged(engine: &Engine, image: &str) {
    if is_untagged(engine, image).await {
        let _ = remove(engine, &["image", "rm", image]).await;
    }
}

/// Whether an image is there and has no tag. A pinned one without a tag is
/// there for apvm only.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `image` - Its name with its digest, or its id
pub(crate) async fn is_untagged(engine: &Engine, image: &str) -> bool {
    // It fails for an image that is not there
    let tags = answer(engine, &["image", "inspect", "--format", TAGS, image]).await;
    tags.is_ok_and(|tags| !has_tag(&tags))
}

/// Whether one of an image's names is a tag.
///
/// # Arguments
///
/// * `names` - The answer to [`TAGS`]. Docker 29 lists an image that was
///   loaded by its digest there too, as `name@sha256:…`
fn has_tag(names: &str) -> bool {
    let mut names = names.lines().map(str::trim);
    names.any(|name| !name.is_empty() && !name.contains("@sha256:"))
}

/// [`Engine::remove_old_images`] for any age.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `age` - How old an image must be
async fn remove_older(engine: &Engine, age: Duration) {
    let names = match named(engine, Some(age)).await {
        Ok(names) => names,
        Err(said) => return tracing::debug!("old images cannot be listed: {said}"),
    };
    remove_named(engine, &others(&names, &recipe::hash())).await;
}

/// Removes images of apvm's by their names, those with PHP first. A base
/// stays with an image on it: removing it would free nothing.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `names` - Their names. When a base is one of them, so are all images on
///   it
///
/// # Returns
///
/// Those the engine did not remove, as one that a container uses, and why.
pub(crate) async fn remove_named(engine: &Engine, names: &[&str]) -> Vec<(String, Shown)> {
    let (bases, php): (Vec<&str>, Vec<&str>) = names.iter().partition(|name| is_base(name));
    let mut refused = Vec::new();
    for name in php {
        if let Err(said) = remove(engine, &["image", "rm", name]).await {
            refused.push((name.to_string(), said));
        }
    }
    for base in bases {
        if !refused.iter().any(|(name, _)| is_on(name, base))
            && let Err(said) = remove(engine, &["image", "rm", base]).await
        {
            refused.push((base.to_string(), said));
        }
    }
    refused
}

/// The images of other versions of apvm.
///
/// # Arguments
///
/// * `names` - The names of all of apvm's images
/// * `hash` - The recipe of this apvm
fn others<'a>(names: &'a [String], hash: &str) -> Vec<&'a str> {
    let ours = format!("{hash}-");
    let is_other = |name: &&str| tag_of(name).is_some_and(|tag| !tag.starts_with(&ours));
    names.iter().map(String::as_str).filter(is_other).collect()
}

/// The tag in a name that apvm gives its images; `None` for another name.
///
/// # Arguments
///
/// * `name` - The name
pub(crate) fn tag_of(name: &str) -> Option<&str> {
    let tag = name.strip_prefix(REPOSITORY)?.strip_prefix(':')?;
    (tag != "<none>").then_some(tag)
}

/// Whether a name of apvm's is that of a base.
///
/// # Arguments
///
/// * `name` - The name
pub(crate) fn is_base(name: &str) -> bool {
    name.ends_with(BASE_TAG)
}

/// Whether an image stands on a base, by their names.
///
/// # Arguments
///
/// * `name` - The image's name
/// * `base` - The base's name
pub(crate) fn is_on(name: &str, base: &str) -> bool {
    let recipe = base.strip_suffix(BASE_TAG).unwrap_or(base);
    let rest = name.strip_prefix(recipe);
    name != base && rest.is_some_and(|rest| rest.starts_with('-'))
}

/// Runs a command that removes something.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `args` - The command's arguments
///
/// # Errors
///
/// What the engine said when it did not.
async fn remove(engine: &Engine, args: &[&str]) -> Result<(), Shown> {
    let removed = answer(engine, args).await.map(drop);
    if let Err(said) = &removed {
        tracing::debug!("{} {} failed: {said}", engine.kind(), args.join(" "));
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_no_tag() {
        for (names, tagged) in [
            ("", false),
            ("\n", false),
            ("docker.io/library/alpine@sha256:469c\n", false),
            ("alpine:3.23\n", true),
            ("alpine@sha256:469c\r\nalpine:3.23\r\n", true),
            ("registry.example.test:5000/php:7.4\n", true),
        ] {
            assert_eq!(has_tag(names), tagged, "{names:?}");
        }
    }

    #[test]
    fn only_images_of_other_recipes_are_others() {
        let names = [
            "localhost/apvm-build:aaa-base",
            "localhost/apvm-build:bbb-base",
            "localhost/apvm-build:aaa-php7.4",
            "localhost/apvm-build:bbb-php8.4",
            "localhost/apvm-build:<none>",
            "localhost/apvm-builder:bbb-base",
            "mine:bbb-base",
            "<none>:<none>",
        ]
        .map(String::from);
        assert_eq!(
            others(&names, "aaa"),
            [
                "localhost/apvm-build:bbb-base",
                "localhost/apvm-build:bbb-php8.4"
            ]
        );
    }

    #[test]
    fn a_base_is_told_from_the_images_on_it() {
        let name = |tag: &str| format!("{REPOSITORY}:{tag}");
        let base = name("aaa-base");
        assert!(is_base(&base) && !is_base(&name("aaa-php7.4")));
        for (other, on) in [
            ("aaa-php7.4", true),
            ("aaa-base", false),
            ("aaab-php7.4", false),
            ("bbb-php7.4", false),
        ] {
            assert_eq!(is_on(&name(other), &base), on, "{other}");
        }
    }
}
