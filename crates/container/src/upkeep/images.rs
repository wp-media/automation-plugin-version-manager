//! apvm's images in an engine, and the facts about them.

use super::report::{Image, Purpose};
use crate::image::calls::answer;
use crate::image::{recipe, tidy};
use crate::shown::Shown;
use crate::{Engine, Php};

/// The facts about an image, one per line, each after its name. Podman knows
/// its id as `ID` only, Docker by both names.
const FACTS: &str = "{{println \"id\" .ID}}{{println \"size\" .Size}}\
                     {{println \"created\" (json .Created)}}\
                     {{range .RootFS.Layers}}{{println \"layer\" .}}{{end}}";

/// An image, with what only this module needs.
#[derive(Debug)]
pub(super) struct Found {
    /// What is told of it.
    pub(super) image: Image,
    /// Its id.
    pub(super) id: String,
    /// Its layers, the lowest first.
    pub(super) layers: Vec<String>,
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
pub(super) async fn images(engine: &Engine) -> std::result::Result<Vec<Found>, Shown> {
    let mut names = tidy::named(engine, None).await?;
    names.retain(|name| tidy::tag_of(name).is_some_and(is_plain));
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

    let mut found = Vec::new();
    for name in names.into_iter().chain(nameless) {
        match facts(engine, &name).await {
            Ok(facts) => found.push(facts),
            // Another apvm may just have removed it; else the engine is ill
            Err(said) if is_listed(engine, &name).await? => return Err(said),
            Err(_) => {}
        }
    }
    for source in recipe::sources() {
        if tidy::is_untagged(engine, &source).await
            && let Ok(facts) = facts(engine, &source).await
        {
            found.push(facts);
        }
    }
    add_up(&mut found);
    Ok(found)
}

/// Whether one of apvm's images is there.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `name` - Its name or id
///
/// # Errors
///
/// What the engine said instead.
async fn is_listed(engine: &Engine, name: &str) -> std::result::Result<bool, Shown> {
    let mut there = tidy::named(engine, None).await?;
    there.extend(tidy::nameless(engine, None).await?);
    Ok(there.iter().any(|there| there == name))
}

/// Asks for the facts about an image.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `name` - Its name or id
///
/// # Errors
///
/// What the engine said instead.
async fn facts(engine: &Engine, name: &str) -> std::result::Result<Found, Shown> {
    let told = answer(engine, &["image", "inspect", "--format", FACTS, name]).await?;
    Ok(found(name, &told))
}

/// An image from the facts about it. Its size is still that of all of it.
///
/// # Arguments
///
/// * `name` - Its name or id
/// * `told` - The answer to [`FACTS`]
fn found(name: &str, told: &str) -> Found {
    let all = |fact: &'static str| {
        let lines = told.lines().filter_map(move |line| {
            let (found, value) = line.trim().split_once(' ')?;
            (found == fact).then_some(value.trim())
        });
        lines.filter(|value| !value.is_empty())
    };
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
            bytes: all("size").find_map(|size| size.parse().ok()).unwrap_or(0),
            created: all("created").find_map(time),
            current,
        },
        id: all("id").next().unwrap_or(name).to_string(),
        layers: all("layer").map(str::to_string).collect(),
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

/// Whether a tag has only the characters a tag may have.
///
/// # Arguments
///
/// * `tag` - The tag
pub(super) fn is_plain(tag: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    !tag.is_empty() && tag.bytes().all(plain)
}

/// Takes from each size that of the image it stands on.
///
/// # Arguments
///
/// * `images` - The images, each with the size of all of it
fn add_up(images: &mut [Found]) {
    let below = |image: &Found| {
        let stands_on = |other: &&Found| {
            other.layers.len() < image.layers.len()
                && !other.layers.is_empty()
                && image.layers.starts_with(&other.layers)
        };
        let below = images.iter().filter(stands_on);
        let highest = below.max_by_key(|other| other.layers.len());
        highest.map_or(0, |other| other.image.bytes)
    };
    let below: Vec<u64> = images.iter().map(below).collect();
    for (found, below) in images.iter_mut().zip(below) {
        found.image.bytes = found.image.bytes.saturating_sub(below);
    }
}
