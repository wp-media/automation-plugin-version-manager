//! Leaves nothing behind that is not needed: the pinned images, images that
//! lost their name, images of other versions of apvm.
//!
//! All of it is best effort: a build never fails for it, and what is left
//! goes the next time. No image is ever removed by force, so none that a
//! container uses; and none that is the user's: only what has apvm's label,
//! or is one of the pinned images and has no tag.
//!
//! The label alone does not tell: what somebody makes of apvm's images has it
//! too. So one with a name counts only with a name of apvm's ([`tag_of`]), and
//! one without only if it is no copy of a container ([`Nameless`]).
//!
//! Two exceptions, as nothing tells them apart: an image without a name that
//! somebody built `FROM` one of apvm's, and a pinned one that somebody pulled
//! by its digest and gave no tag. Both go when no container uses them.

use std::collections::HashMap;
use std::time::Duration;

use tokio::time::timeout;

use super::NAMES;
use super::calls::answer;
use super::recipe::{self, BASE_TAG, LABEL, REPOSITORY};
use crate::shown::Shown;
use crate::{Engine, held};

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

/// Whose an image without a name is: its id, and in brackets the value of the
/// containers' label ([`held::LABEL`]). A making empties that in apvm's own
/// images; a copy of a container has it as it was.
const WHOSE: &str = r#"{{.ID}} [{{index .Config.Labels "dev.apvm.container"}}]"#;

/// The tags of an image, one per line.
const TAGS: &str = "{{range .RepoTags}}{{println .}}{{end}}";

impl Engine {
    /// Removes the images that other versions of apvm made more than 24 hours
    /// ago, but for those in use, and what is left of two that made the same
    /// image at once. To be called once the image of a build is there, so that
    /// an update keeps the space of the old ones only until then.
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
        Ok(found) => {
            for id in &found.ours {
                let _ = remove(engine, &["image", "rm", id]).await;
            }
        }
        Err(said) => tracing::debug!("images without a name cannot be listed: {said}"),
    }
}

/// The ids of the images without a name that have apvm's label.
#[derive(Debug, Default)]
pub(crate) struct Nameless {
    /// apvm's.
    pub(crate) ours: Vec<String>,
    /// The user's: copies of apvm's containers (`docker commit`). They have
    /// the containers' label, which apvm takes off its own images.
    pub(crate) copies: Vec<String>,
}

impl Nameless {
    /// Tells apvm's from the user's.
    ///
    /// # Arguments
    ///
    /// * `ids` - The ids of all
    /// * `told` - The answer to [`WHOSE`]. One that it does not tell about is
    ///   in neither list: what is not known is not removed
    fn of(ids: Vec<String>, told: &str) -> Self {
        // Podman's `inspect` leaves out the algorithm that its `ls` tells
        let plain = |id: &str| id.trim_start_matches("sha256:").to_string();
        let whose = |line: &str| {
            let (id, value) = line.trim().split_once(' ')?;
            Some((plain(id), value == "[]"))
        };
        let whose: HashMap<String, bool> = told.lines().filter_map(whose).collect();
        let mut nameless = Self::default();
        for id in ids {
            match whose.get(&plain(&id)) {
                Some(true) => nameless.ours.push(id),
                Some(false) => nameless.copies.push(id),
                None => {}
            }
        }
        nameless
    }
}

/// The images without a name that have apvm's label.
///
/// Not by a filter for the containers' label with its value: see [`list`].
///
/// # Arguments
///
/// * `engine` - The engine
/// * `age` - Only those at least that old
///
/// # Errors
///
/// What the engine said instead, also when an image went meanwhile.
pub(crate) async fn nameless(engine: &Engine, age: Option<Duration>) -> Result<Nameless, Shown> {
    let start = ["image", "ls", "-q", "--no-trunc"];
    let all = list(engine, &start, age, &["--filter", "dangling=true"]).await?;
    if all.is_empty() {
        return Ok(Nameless::default());
    }
    let ids = all.iter().map(String::as_str);
    let ask = ["image", "inspect", "--format", WHOSE];
    let ask: Vec<&str> = ask.into_iter().chain(ids).collect();
    let told = answer(engine, &ask).await?;
    Ok(Nameless::of(all, &told))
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
/// A filter for images must have no second `=`, and no key may come twice: a
/// remote Podman before 5.0 asks for the labels `a` and `b` instead of `a=b`,
/// and only for the last filter of a key, without an error. (`ps` and `volume
/// ls` are not like that.)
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
async fn is_untagged(engine: &Engine, image: &str) -> bool {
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
    names.lines().any(is_tag)
}

/// Whether a line of [`TAGS`] is a tag: see [`has_tag`].
pub(crate) fn is_tag(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && !name.contains("@sha256:")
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

/// The tag in a name that apvm gives its images, of any version of apvm:
/// `<12 hexadecimal digits>-base` or `…-php<version>`.
///
/// # Arguments
///
/// * `name` - The name
///
/// # Returns
///
/// `None` for another name: that image is the user's, whatever its label.
pub(crate) fn tag_of(name: &str) -> Option<&str> {
    let tag = name.strip_prefix(REPOSITORY)?.strip_prefix(':')?;
    let (recipe, _) = tag.split_once('-')?;
    let part = &tag[recipe.len()..];
    let is_version = |version: &str| {
        let mut numbers = version.split('.');
        numbers.all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let is_part = part == BASE_TAG || part.strip_prefix("-php").is_some_and(is_version);
    let is_ours = is_part && recipe.len() == 12 && recipe.bytes().all(held::is_hex);
    is_ours.then_some(tag)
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
    fn only_a_nameless_image_that_is_surely_apvms_is_apvms() {
        // Docker's ids and Podman's
        let ids = ["sha256:aa", "sha256:bb", "sha256:cc", "sha256:dd", "ee"];
        let told = "a wrapper's line\nsha256:aa []\r\nbb [1]\ncc []\nee [<no value>]\n";
        let found = Nameless::of(ids.map(String::from).into(), told);
        assert_eq!(found.ours, ["sha256:aa", "sha256:cc"]);
        assert_eq!(found.copies, ["sha256:bb", "ee"]);
    }

    #[test]
    fn a_copy_is_told_by_the_label_of_the_containers() {
        let (label, _) = held::LABEL.split_once('=').expect("a value");
        assert!(WHOSE.contains(&format!("\"{label}\"")));
    }

    #[test]
    fn only_images_of_other_recipes_are_others() {
        let names = [
            "localhost/apvm-build:aaaaaaaaaaaa-base",
            "localhost/apvm-build:bbbbbbbbbbbb-base",
            "localhost/apvm-build:aaaaaaaaaaaa-php7.4",
            "localhost/apvm-build:bbbbbbbbbbbb-php8.4",
            "localhost/apvm-build:<none>",
            "localhost/apvm-builder:bbbbbbbbbbbb-base",
            "mine:bbbbbbbbbbbb-base",
            "<none>:<none>",
        ]
        .map(String::from);
        assert_eq!(
            others(&names, "aaaaaaaaaaaa"),
            [
                "localhost/apvm-build:bbbbbbbbbbbb-base",
                "localhost/apvm-build:bbbbbbbbbbbb-php8.4"
            ]
        );
    }

    #[test]
    fn only_a_name_apvm_gives_has_a_tag() {
        for tag in [
            "0123456789ab-base",
            "0123456789ab-php7.4",
            "0123456789ab-php10",
        ] {
            assert_eq!(tag_of(&format!("{REPOSITORY}:{tag}")), Some(tag));
        }
        for tag in [
            "",
            "latest",
            "<none>",
            "mine-php7.4",
            "0123456789ab",
            "0123456789ab-",
            "0123456789ab-php",
            "0123456789ab-php7.",
            "0123456789ab-php7.4-mine",
            "0123456789ab-base2",
            "0123456789AB-base",
            "0123456789abc-base",
        ] {
            assert_eq!(tag_of(&format!("{REPOSITORY}:{tag}")), None, "{tag}");
        }
        assert_eq!(tag_of("mine/apvm-build:0123456789ab-base"), None);
    }

    #[test]
    fn a_base_is_told_from_the_images_on_it() {
        let name = |tag: &str| format!("{REPOSITORY}:{tag}");
        let base = name("aaaaaaaaaaaa-base");
        assert!(is_base(&base) && !is_base(&name("aaaaaaaaaaaa-php7.4")));
        for (other, on) in [
            ("aaaaaaaaaaaa-php7.4", true),
            ("aaaaaaaaaaaa-base", false),
            ("aaaaaaaaaaab-php7.4", false),
            ("bbbbbbbbbbbb-php7.4", false),
        ] {
            assert_eq!(is_on(&name(other), &base), on, "{other}");
        }
    }
}
