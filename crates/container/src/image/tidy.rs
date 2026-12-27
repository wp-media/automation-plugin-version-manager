//! Leaves nothing behind that is not needed: the pinned images, images that
//! lost their name, images of other versions of apvm.
//!
//! All of it is best effort: a build never fails for it, and what is left
//! goes the next time. No image is ever removed by force, so none that a
//! container uses; and none that is the user's: only what has apvm's label,
//! or is one of the pinned images and has no tag.

use std::time::Duration;

use tokio::time::timeout;

use super::NAMES;
use super::calls::answer;
use super::recipe::{self, BASE_TAG, LABEL, REPOSITORY};
use crate::Engine;

/// How long all of a clean-up may take: an engine that hangs holds up no
/// build.
const LIMIT: Duration = Duration::from_secs(60);

/// How old an image of another version of apvm is when it is removed. Both
/// versions may be in use (the CLI and an npm package): each then makes its
/// images once a day at most.
const OLD: Duration = Duration::from_secs(24 * 60 * 60);

/// The tags of an image, one per line.
const TAGS: &str = "{{range .RepoTags}}{{println .}}{{end}}";

impl Engine {
    /// Removes the images that other versions of apvm made more than 24 hours
    /// ago, but for those in use. To be called after a build, so that an
    /// update keeps the space of the old images only until then.
    ///
    /// Never fails, and takes at most a minute: what cannot be removed stays.
    pub async fn remove_old_images(&self) {
        let _ = timeout(LIMIT, remove_older(self, OLD)).await;
    }
}

/// Cleans up after images were made, or could not be.
///
/// # Arguments
///
/// * `engine` - The engine
pub(super) async fn tidy(engine: &Engine) {
    let work = async {
        remove_nameless(engine).await;
        for source in recipe::sources() {
            remove_source(engine, &source).await;
        }
    };
    let _ = timeout(LIMIT, work).await;
}

/// Removes apvm's images that have no name: two apvm made the same one at
/// once, and the later one took the name.
///
/// Never `image prune`: in Docker 29 it makes every download fail that is in
/// progress, the user's own and that of another apvm.
///
/// # Arguments
///
/// * `engine` - The engine
async fn remove_nameless(engine: &Engine) {
    let label = format!("label={LABEL}");
    let list = ["image", "ls", "-q", "--no-trunc", "--filter", &label];
    let list = [&list[..], &["--filter", "dangling=true"]].concat();
    match answer(engine, &list).await {
        Ok(ids) => {
            for id in ids.lines().map(str::trim).filter(|id| !id.is_empty()) {
                remove(engine, &["image", "rm", id]).await;
            }
        }
        Err(said) => tracing::debug!("images without a name cannot be listed: {said}"),
    }
}

/// Removes a pinned image, unless it has a tag: then it is the user's. In
/// Docker removing it by its digest would take the tag along.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `source` - Its name with its digest
pub(super) async fn remove_source(engine: &Engine, source: &str) {
    // It fails for an image that is not there
    if let Ok(tags) = answer(engine, &["image", "inspect", "--format", TAGS, source]).await
        && !has_tag(&tags)
    {
        remove(engine, &["image", "rm", source]).await;
    }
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
    let label = format!("label={LABEL}");
    let until = format!("until={}s", age.as_secs());
    let list = [
        "image", "ls", "--filter", &label, "--filter", &until, "--format", NAMES,
    ];
    let names = match answer(engine, &list).await {
        Ok(names) => names,
        Err(said) => return tracing::debug!("old images cannot be listed: {said}"),
    };
    let (bases, php) = others(&names, &recipe::hash());
    let mut used = Vec::new();
    for name in php {
        if !remove(engine, &["image", "rm", name]).await {
            used.push(name);
        }
    }
    for base in bases {
        let recipe = base.strip_suffix(BASE_TAG).unwrap_or(base);
        // While one of its images stays, removing the base frees nothing
        if !used.iter().any(|name| name.starts_with(recipe)) {
            remove(engine, &["image", "rm", base]).await;
        }
    }
}

/// The images of other versions of apvm: the bases, and those with PHP.
///
/// # Arguments
///
/// * `names` - The names of all of apvm's images, one per line
/// * `hash` - The recipe of this apvm
fn others<'a>(names: &'a str, hash: &str) -> (Vec<&'a str>, Vec<&'a str>) {
    let ours = format!("{hash}-");
    let is_other = |name: &&str| {
        let tag = name
            .strip_prefix(REPOSITORY)
            .and_then(|t| t.strip_prefix(':'));
        tag.is_some_and(|tag| tag != "<none>" && !tag.starts_with(&ours))
    };
    let names = names.lines().map(str::trim).filter(is_other);
    names.partition(|name| name.ends_with(BASE_TAG))
}

/// Runs a command that removes something.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `args` - The command's arguments
///
/// # Returns
///
/// Whether it succeeded.
async fn remove(engine: &Engine, args: &[&str]) -> bool {
    let removed = answer(engine, args).await;
    if let Err(said) = &removed {
        tracing::debug!("{} {} failed: {said}", engine.kind(), args.join(" "));
    }
    removed.is_ok()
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
        let names = "localhost/apvm-build:aaa-base\n\
                     localhost/apvm-build:bbb-base\n\
                     localhost/apvm-build:aaa-php7.4\n\
                     localhost/apvm-build:bbb-php8.4\r\n\
                     localhost/apvm-build:bbb-php7.4\n\
                     localhost/apvm-build:<none>\n\
                     localhost/apvm-builder:bbb-base\n\
                     mine:bbb-base\n\
                     <none>:<none>\n";
        let (bases, php) = others(names, "aaa");
        assert_eq!(bases, ["localhost/apvm-build:bbb-base"]);
        assert_eq!(
            php,
            [
                "localhost/apvm-build:bbb-php8.4",
                "localhost/apvm-build:bbb-php7.4"
            ]
        );
    }
}
