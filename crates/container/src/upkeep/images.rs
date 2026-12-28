//! apvm's images in an engine, and the facts about them.

use super::report::{Image, Purpose};
use crate::image::calls;
use crate::image::{recipe, tidy};
use crate::shown::Shown;
use crate::{Engine, Php};

/// The facts about an image, one per line, each after its name; `id` starts
/// the next image. Podman knows its id as `ID` only, Docker by both names.
const FACTS: &str = "{{println \"id\" .ID}}{{println \"size\" .Size}}\
                     {{println \"created\" (json .Created)}}\
                     {{range .RepoDigests}}{{println \"digest\" .}}{{end}}\
                     {{range .RepoTags}}{{println \"tag\" .}}{{end}}\
                     {{range .RootFS.Layers}}{{println \"layer\" .}}{{end}}";

/// An image, with what only this module needs.
#[derive(Debug)]
pub(super) struct Found {
    /// What is told of it.
    pub(super) image: Image,
    /// Its id.
    pub(super) id: String,
    /// Its layers, the lowest first.
    layers: Vec<String>,
}

impl Found {
    /// Whether this image has all that `other` has: then removing `other`
    /// frees nothing.
    fn stands_on(&self, other: &Self) -> bool {
        !other.layers.is_empty() && self.layers.starts_with(&other.layers)
    }
}

/// apvm's images in an engine, a base before those on it, with their sizes
/// adding up.
///
/// # Arguments
///
/// * `engine` - The engine
///
/// # Errors
///
/// What the engine said instead.
pub(super) async fn images(engine: &Engine) -> Result<Vec<Found>, Shown> {
    let mut found = match labelled(engine).await {
        Ok(found) => found,
        // Another apvm may just have removed one of the list; else the engine
        // is ill, and says so again
        Err(_) => labelled(engine).await?,
    };
    found.extend(downloads(engine).await);
    add_up(&mut found);
    Ok(found)
}

/// The images with apvm's label that are apvm's.
///
/// # Arguments
///
/// * `engine` - The engine
///
/// # Errors
///
/// What the engine said instead, also when an image went meanwhile.
async fn labelled(engine: &Engine) -> Result<Vec<Found>, Shown> {
    let named = tidy::named(engine, None).await?;
    let is_ours = |name: &String| tidy::tag_of(name).is_some();
    let (mut names, mut users): (Vec<_>, Vec<_>) = named.into_iter().partition(is_ours);
    names.sort_by_key(|name| {
        // This apvm's first, then by recipe, and in it the base first
        let recipe = name.rsplit_once('-').map(|(recipe, _)| recipe.to_string());
        (
            !is_current(name),
            recipe,
            !tidy::is_base(name),
            name.clone(),
        )
    });
    names.dedup();
    let nameless = tidy::nameless(engine, None).await?;
    names.extend(nameless.ours);
    // One without a tag cannot be asked for by such a name
    users.retain(|name| !name.contains("<none>"));
    users.extend(nameless.copies);

    let mut found = facts_of(engine, &names, &users).await?;
    let users = found.split_off(names.len());
    for ours in &mut found {
        ours.image.shared = users.iter().any(|users| users.stands_on(ours));
    }
    Ok(found)
}

/// Asks for the facts about apvm's images and the user's, all at once: each
/// question may take seconds.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `ours`, `users` - Their names or ids
///
/// # Returns
///
/// The images in that order.
///
/// # Errors
///
/// What the engine said instead.
async fn facts_of(engine: &Engine, ours: &[String], users: &[String]) -> Result<Vec<Found>, Shown> {
    if ours.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<&str> = ours.iter().chain(users).map(String::as_str).collect();
    let (told, failed) = facts(engine, &names).await;
    failed?;
    let told = each(&told);
    if told.len() != names.len() {
        return Err(Shown::text("it did not tell about each image"));
    }
    let images = names.iter().zip(told);
    Ok(images.map(|(name, told)| found(name, told)).collect())
}

/// The pinned images that are there for apvm only, as they have no tag: left
/// by a making that was stopped. None if the engine does not tell.
///
/// # Arguments
///
/// * `engine` - The engine
async fn downloads(engine: &Engine) -> Vec<Found> {
    let sources: Vec<String> = recipe::sources().collect();
    let names: Vec<&str> = sources.iter().map(String::as_str).collect();
    // It fails for those that are not there, which is the usual case
    let (told, _) = facts(engine, &names).await;
    let download = |told: &str| {
        if all(told, "tag").any(tidy::is_tag) {
            return None;
        }
        let is_it = |source: &&String| {
            let digest = source.split_once('@').map(|(_, digest)| digest);
            digest.is_some_and(|digest| all(told, "digest").any(|it| it.ends_with(digest)))
        };
        sources.iter().find(is_it).map(|source| found(source, told))
    };
    each(&told).into_iter().filter_map(download).collect()
}

/// Asks for [`FACTS`].
///
/// # Arguments
///
/// * `engine` - The engine
/// * `names` - The names or ids of the images
///
/// # Returns
///
/// As [`calls::facts`].
async fn facts(engine: &Engine, names: &[&str]) -> (String, Result<(), Shown>) {
    let question = ["image", "inspect", "--format", FACTS];
    calls::facts(engine, &[&question[..], names].concat()).await
}

/// The answer to [`FACTS`] in pieces, one for each image.
///
/// # Arguments
///
/// * `told` - The answer
fn each(told: &str) -> Vec<&str> {
    const START: &str = "id ";
    let starts = told
        .match_indices(START)
        .map(|(at, _)| at)
        .filter(|&at| at == 0 || told[..at].ends_with('\n'));
    let starts: Vec<usize> = starts.collect();
    let ends = starts.iter().skip(1).copied().chain([told.len()]);
    let pieces = starts.iter().zip(ends);
    pieces.map(|(&start, end)| &told[start..end]).collect()
}

/// The values of a fact.
///
/// # Arguments
///
/// * `told` - The answer to [`FACTS`] for one image
/// * `fact` - The fact's name
fn all<'a>(told: &'a str, fact: &'static str) -> impl Iterator<Item = &'a str> {
    let lines = told.lines().filter_map(move |line| {
        let (found, value) = line.trim().split_once(' ')?;
        (found == fact).then_some(value.trim())
    });
    lines.filter(|value| !value.is_empty())
}

/// An image from the facts about it. Its size is still that of all of it.
///
/// # Arguments
///
/// * `name` - Its name or id
/// * `told` - The answer to [`FACTS`]
fn found(name: &str, told: &str) -> Found {
    let purpose = purpose(name);
    let current = match purpose {
        Purpose::Base | Purpose::Php(_) => is_current(name),
        Purpose::Nameless => false,
        Purpose::Download => true,
    };
    Found {
        image: Image {
            name: name.to_string(),
            purpose,
            bytes: all(told, "size")
                .find_map(|size| size.parse().ok())
                .unwrap_or(0),
            created: all(told, "created").find_map(time),
            current,
            shared: false,
        },
        id: all(told, "id").next().unwrap_or(name).to_string(),
        layers: all(told, "layer").map(str::to_string).collect(),
    }
}

/// Whether a name is that of an image of this apvm's recipe.
///
/// # Arguments
///
/// * `name` - The name
fn is_current(name: &str) -> bool {
    let ours = format!("{}-", recipe::hash());
    tidy::tag_of(name).is_some_and(|tag| tag.starts_with(&ours))
}

/// What an image is for, by its name.
///
/// # Arguments
///
/// * `name` - Its name or id
fn purpose(name: &str) -> Purpose {
    match tidy::tag_of(name) {
        Some(_) if tidy::is_base(name) => Purpose::Base,
        Some(tag) => {
            let version = tag.rsplit_once("-php").map_or("", |(_, version)| version);
            Purpose::Php(Php::ALL.into_iter().find(|php| php.to_string() == version))
        }
        None if name.contains("@sha256:") => Purpose::Download,
        None => Purpose::Nameless,
    }
}

/// A time as the engine writes it in JSON, if it is one of RFC 3339.
///
/// # Arguments
///
/// * `told` - What it wrote
pub(super) fn time(told: &str) -> Option<String> {
    let time = told.trim_matches('"');
    let is_time = time.is_ascii()
        && time.len() >= "2026-01-01T00:00:00Z".len()
        && time.as_bytes()[10] == b'T'
        && time[..4].bytes().all(|b| b.is_ascii_digit())
        && time
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-:.+TZ".contains(&b));
    is_time.then(|| time.to_string())
}

/// Takes from each size that of the image it stands on.
///
/// # Arguments
///
/// * `images` - The images, each with the size of all of it
fn add_up(images: &mut [Found]) {
    let below = |image: &Found| {
        let stands_on =
            |other: &&Found| other.layers.len() < image.layers.len() && image.stands_on(other);
        let below = images.iter().filter(stands_on);
        let highest = below.max_by_key(|other| other.layers.len());
        highest.map_or(0, |other| other.image.bytes)
    };
    let below: Vec<u64> = images.iter().map(below).collect();
    for (found, below) in images.iter_mut().zip(below) {
        found.image.bytes = found.image.bytes.saturating_sub(below);
    }
}
