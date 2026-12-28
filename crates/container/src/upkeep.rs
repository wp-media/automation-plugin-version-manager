//! What apvm keeps in an engine: told ([`status`]) and removed ([`clean`]).
//!
//! ```text
//! contents ─▶ plan: what goes, and why the rest stays ─▶ remove ─▶ contents
//!    └ status            └ a dry run ends here                       └ what went
//! ```
//!
//! What is apvm's is decided where a build cleans up after itself, never here:
//! containers in [`crate::run`], images in [`crate::image`]. Nothing is
//! removed by force that is in use, and nothing else is even listed.
//!
//! An engine that hangs is given up: every question has a time limit.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::timeout;

use crate::engine::PODMAN_CONNECTION;
use crate::error::{Error, Result};
use crate::image::calls::answer;
use crate::image::tidy;
use crate::run::{Listed, State};
use crate::shown::Shown;
use crate::{Engine, Kind, held, inside_container};

mod images;
mod report;

use images::{Found, images};
pub use report::{Cleaned, Image, Kept, Purpose, Status, Stored, Thing, Used, Why};

/// How long an engine may take to tell all that apvm has in it.
const ASK_LIMIT: Duration = Duration::from_secs(30);

/// The engine apvm builds with here, and what apvm has in it. Changes nothing
/// and never fails: what is wrong is in [`Status::engine`]. Inside a container
/// no engine is asked.
///
/// Takes a second or less; at most a minute with engines that hang.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
pub async fn status(wanted: Option<Kind>, credentials: &[&str]) -> Status {
    let found = async {
        let engine = located(wanted, credentials).await?;
        let contents = Contents::of(&engine).await?;
        Ok((Used::of(&engine), contents))
    };
    match found.await {
        Ok((used, contents)) => Status {
            engine: Ok(used),
            leftover_containers: contents.leftovers().count(),
            leftover_volumes: contents.volumes.len(),
            images: contents.images.into_iter().map(|it| it.image).collect(),
        },
        Err(error) => Status {
            engine: Err(error),
            images: Vec::new(),
            leftover_containers: 0,
            leftover_volumes: 0,
        },
    }
}

/// apvm's images in the engine it builds with here: [`status`] in a single
/// question, for who only wants to tell that they are there. Without an answer,
/// and without images, `None`; how long to wait is for the caller to say.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
pub async fn engine_with_images(wanted: Option<Kind>, credentials: &[&str]) -> Option<Stored> {
    let engine = usable(inside_container(), wanted, credentials).await;
    stored(&engine.ok()?).await
}

/// [`engine_with_images`] for an engine that answers.
async fn stored(engine: &Engine) -> Option<Stored> {
    let mut images = tidy::named(engine, None).await.ok()?;
    images.retain(|name| tidy::tag_of(name).is_some());
    images.sort_by_key(|name| tidy::is_base(name));
    (!images.is_empty()).then(|| Stored {
        engine: engine.kind(),
        images,
    })
}

/// Removes all that apvm has in the engine it builds with: every image, also
/// of other versions of apvm, and what is left of containers. The next build
/// in a container makes its image again.
///
/// What an apvm is working with stays, and so does an image that any
/// container uses. One thing cannot be seen: a build that has just found its
/// image and did not start its container yet. It fails, and works when it is
/// run again.
///
/// Takes seconds; at most about 5 minutes with an engine that hangs.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
/// * `dry_run` - Remove nothing, only tell
///
/// # Errors
///
/// - [`Error::InsideContainer`], and those of [`Engine::find`]
/// - [`Error::NotRunning`] when the engine stops answering; it says so when
///   something may have gone by then
pub async fn clean(wanted: Option<Kind>, credentials: &[&str], dry_run: bool) -> Result<Cleaned> {
    let engine = located(wanted, credentials).await?;
    clean_with(&engine, dry_run).await
}

/// The engine, if apvm may use one here, with the address of a remote Podman:
/// for who tells the user which engine it is.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
///
/// # Errors
///
/// Those of [`clean`].
async fn located(wanted: Option<Kind>, credentials: &[&str]) -> Result<Engine> {
    let mut engine = usable(inside_container(), wanted, credentials).await?;
    let connection = std::env::var(PODMAN_CONNECTION).ok();
    engine.locate(connection.as_deref()).await;
    Ok(engine)
}

/// The engine, if apvm may use one here.
///
/// # Arguments
///
/// * `inside` - Whether apvm runs in a container
/// * `wanted`, `credentials` - As for [`Engine::find`]
///
/// # Errors
///
/// Those of [`clean`].
async fn usable(inside: bool, wanted: Option<Kind>, credentials: &[&str]) -> Result<Engine> {
    if inside {
        return Err(Error::InsideContainer);
    }
    Engine::find(wanted, credentials).await
}

/// [`clean`] with an engine that answers.
///
/// # Errors
///
/// [`Error::NotRunning`].
async fn clean_with(engine: &Engine, dry_run: bool) -> Result<Cleaned> {
    let before = Contents::of(engine).await?;
    let plan = before.plan(engine).await?;
    let used = Used::of(engine);
    if dry_run {
        return Ok(Cleaned::new(used, before, plan, None));
    }
    let refused = before.remove(engine, &plan).await;
    let after = Contents::of(engine).await;
    let after = after.map_err(|error| before.half_removed(&plan, error))?;
    let plan = after.corrected(&before.images, plan, &refused.images);
    Ok(Cleaned::new(
        used,
        before,
        plan,
        Some((after, refused.volumes)),
    ))
}

impl Used {
    /// The view of `engine`.
    fn of(engine: &Engine) -> Self {
        let command = engine.command();
        let program = Path::new(command.as_std().get_program());
        let other = other(engine.kind(), program, |name| which::which(name).ok());
        Self {
            kind: engine.kind(),
            context: engine.context().cloned(),
            address: engine.address().cloned(),
            other,
            other_problem: other.and_then(|_| engine.passed_over().cloned()),
        }
    }
}

/// The engine that is installed besides the one used. A `docker` that is
/// Podman under another name is not another one.
///
/// # Arguments
///
/// * `used` - The engine used
/// * `program` - Its program
/// * `installed` - Finds a program on `PATH`
fn other(used: Kind, program: &Path, installed: impl Fn(&str) -> Option<PathBuf>) -> Option<Kind> {
    let is_other =
        |kind: &Kind| *kind != used && installed(kind.name()).is_some_and(|found| found != program);
    Kind::ALL.into_iter().find(is_other)
}

/// All that apvm has in an engine.
#[derive(Debug)]
struct Contents {
    /// The images, a base before those on it.
    images: Vec<Found>,
    /// The containers.
    containers: Vec<Listed>,
    /// The names of the volumes that lost their container.
    volumes: Vec<String>,
}

/// What an engine did not remove, by name, and its words.
#[derive(Debug)]
struct Refused {
    /// Images.
    images: Vec<(String, Shown)>,
    /// Volumes.
    volumes: Vec<(String, Shown)>,
}

/// What becomes of each image: why it stays, or `None` if it goes.
type Plan = Vec<Option<Why>>;

impl Contents {
    /// Asks an engine.
    ///
    /// # Errors
    ///
    /// [`Error::NotRunning`] when it does not tell, or not within 30 s.
    async fn of(engine: &Engine) -> Result<Self> {
        let asked = async {
            Ok(Self {
                containers: engine.containers().await?,
                volumes: engine.lost_volumes().await,
                images: images(engine).await?,
            })
        };
        within(engine, asked).await
    }

    /// Decides what goes. Asks the engine who uses what, and changes nothing.
    ///
    /// # Errors
    ///
    /// As [`Self::of`].
    async fn plan(&self, engine: &Engine) -> Result<Plan> {
        let asked = async {
            let age = Some(tidy::YOUNG);
            let mut old = tidy::named(engine, age).await?;
            old.extend(tidy::nameless(engine, age).await?.ours);
            let ids: Vec<&str> = self.images.iter().map(|found| found.id.as_str()).collect();
            // Mostly none is, and one question is enough
            let is_any_used = self.is_used(engine, &ids).await?;
            let mut plan = Plan::new();
            for (found, id) in self.images.iter().zip(ids) {
                let is_used = is_any_used && self.is_used(engine, &[id]).await?;
                plan.push(self.why(&found.image, is_used, !old.contains(&found.image.name)));
            }
            // Last, as it depends on what becomes of the images on it
            for (at, found) in self.images.iter().enumerate() {
                // Docker counts a container of an image on it as its own,
                // Podman does not
                let is_free = matches!(plan[at], None | Some(Why::InUse));
                if found.image.purpose == Purpose::Base && is_free {
                    let why = self.why_base(&found.image.name, &plan, &old);
                    plan[at] = why.or(plan[at].take());
                }
            }
            Ok(plan)
        };
        within(engine, asked).await
    }

    /// The containers that are left over.
    fn leftovers(&self) -> impl Iterator<Item = &Listed> {
        let containers = self.containers.iter();
        containers.filter(|it| it.state == State::LeftOver)
    }

    /// Whether a container uses one of some images, but for those that are left
    /// over.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `ids` - The images' ids
    ///
    /// # Errors
    ///
    /// What the engine said instead.
    async fn is_used(&self, engine: &Engine, ids: &[&str]) -> std::result::Result<bool, Shown> {
        if ids.is_empty() {
            // Without a filter all containers would be listed
            return Ok(false);
        }
        let images: Vec<String> = ids.iter().map(|id| format!("ancestor={id}")).collect();
        let filters = images.iter().flat_map(|image| ["--filter", image]);
        let list: Vec<&str> = ["ps", "-a", "-q"].into_iter().chain(filters).collect();
        let users = answer(engine, &list).await?;
        let mut users = users.lines().map(str::trim).filter(|id| !id.is_empty());
        Ok(users.any(|user| !self.leftovers().any(|left| left.id == user)))
    }

    /// Why an image stays, whatever becomes of the others.
    ///
    /// # Arguments
    ///
    /// * `image` - The image
    /// * `is_used` - Whether a container uses it
    /// * `is_young` - Whether it is younger than [`tidy::YOUNG`]
    fn why(&self, image: &Image, is_used: bool, is_young: bool) -> Option<Why> {
        if is_used {
            return Some(Why::InUse);
        }
        match image.purpose {
            // It goes at any age, as after every making: who still needs it
            // downloads it again
            Purpose::Download => None,
            // Without a making it is whole: somebody may just have tried it
            Purpose::Php(_) => (is_young && self.is_making()).then_some(Why::Making),
            Purpose::Base => self.is_making().then_some(Why::Making),
            Purpose::Nameless => is_young.then_some(Why::Young),
        }
    }

    /// Why a base stays that has no reason of its own to.
    ///
    /// # Arguments
    ///
    /// * `base` - Its name
    /// * `plan` - What becomes of the images on it
    /// * `old` - The images that are not young
    fn why_base(&self, base: &str, plan: &Plan, old: &[String]) -> Option<Why> {
        let images = self.images.iter().map(|found| found.image.name.as_str());
        let mut on_it = images.zip(plan).filter(|(name, _)| tidy::is_on(name, base));
        let Some(first) = on_it.next() else {
            // The next image is made on it once its PHP is downloaded, which
            // no container shows
            let is_old = old.iter().any(|name| name == base);
            return (!is_old).then_some(Why::Young);
        };
        let mut all = std::iter::once(first).chain(on_it);
        all.any(|(_, why)| why.is_some()).then_some(Why::Needed)
    }

    /// Whether an apvm is making an image.
    fn is_making(&self) -> bool {
        let is_making = |it: &Listed| {
            it.state != State::LeftOver && held::purpose_of(&it.name) == Some(held::IMAGE)
        };
        self.containers.iter().any(is_making)
    }

    /// Removes what the plan says, with the clean-ups of the builds.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `plan` - What goes
    ///
    /// # Returns
    ///
    /// What the engine did not remove, and why, as far as it said so.
    async fn remove(&self, engine: &Engine, plan: &Plan) -> Refused {
        // First, so that none of them holds an image. A stage that hangs
        // shows in what is left
        let volumes = timeout(tidy::LIMIT, engine.remove_leftovers()).await;
        tidy::tidy(engine, &[]).await;
        let going = self
            .images
            .iter()
            .zip(plan)
            .filter(|(_, why)| why.is_none());
        let names: Vec<&str> = going
            .map(|(found, _)| found.image.name.as_str())
            .filter(|name| tidy::tag_of(name).is_some())
            .collect();
        let images = timeout(tidy::LIMIT, tidy::remove_named(engine, &names)).await;
        Refused {
            images: images.unwrap_or_default(),
            volumes: volumes.unwrap_or_default(),
        }
    }

    /// The plan as it turned out. `self` is what is there now.
    ///
    /// # Arguments
    ///
    /// * `before` - The images that were there
    /// * `plan` - What was to become of them
    /// * `refused` - Those the engine did not remove, and why
    fn corrected(&self, before: &[Found], plan: Plan, refused: &[(String, Shown)]) -> Plan {
        let there = || self.images.iter().map(|now| now.image.name.as_str());
        let refusal = |name: &str| {
            let said = refused.iter().find(|(refused, _)| refused == name);
            let said = said.map(|(_, said)| said.clone());
            // Nobody asked for a base below an image that stays
            let is_base = tidy::tag_of(name).is_some() && tidy::is_base(name);
            if said.is_none() && is_base && there().any(|other| tidy::is_on(other, name)) {
                return Why::Needed;
            }
            Why::Refused { said }
        };
        let becomes = |(found, why): (&Found, Option<Why>)| {
            let name = found.image.name.as_str();
            let is_there = there().any(|now| now == name);
            is_there.then(|| why.unwrap_or_else(|| refusal(name)))
        };
        before.iter().zip(plan).map(becomes).collect()
    }

    /// The error of an engine that stopped answering after a removal.
    ///
    /// # Arguments
    ///
    /// * `plan` - What was to become of the images. `self` is what was there
    /// * `error` - Its error
    ///
    /// # Returns
    ///
    /// The error, with a line about what may have gone if anything was to.
    fn half_removed(&self, plan: &Plan, error: Error) -> Error {
        let is_nothing = !plan.iter().any(Option::is_none)
            && self.leftovers().next().is_none()
            && self.volumes.is_empty();
        match error {
            Error::NotRunning { engine, detail } if !is_nothing => Error::NotRunning {
                engine,
                detail: Shown::text(&format!(
                    "{detail}\nSome of apvm's images, containers or volumes may be gone already"
                )),
            },
            error => error,
        }
    }
}

impl Cleaned {
    /// The result of a clean-up.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `before` - What was there
    /// * `plan` - What became of its images, or would
    /// * `after` - What is there now, and the volumes that the engine did not
    ///   remove, with its words; `None` for a dry run
    fn new(
        engine: Used,
        before: Contents,
        plan: Plan,
        after: Option<(Contents, Vec<(String, Shown)>)>,
    ) -> Self {
        let mut images = Vec::new();
        let mut stay = Vec::new();
        for (found, why) in before.images.into_iter().zip(plan) {
            match why {
                None => images.push(found.image),
                Some(why) => stay.push(Kept {
                    kind: Thing::Image,
                    name: found.image.name,
                    why,
                }),
            }
        }
        let is_left = |it: &Listed| it.state == State::LeftOver;
        let (mut gone, mut staying): (Vec<_>, Vec<_>) =
            before.containers.into_iter().partition(is_left);
        let mut volumes = before.volumes;
        let mut volumes_kept = Vec::new();
        let mut kept = Vec::new();
        if let Some((after, refused)) = after {
            let is_there = |it: &Listed| after.containers.iter().any(|now| now.id == it.id);
            let still;
            (still, gone) = gone.into_iter().partition(is_there);
            kept.extend(still.into_iter().map(Kept::from));
            (volumes_kept, volumes) = split_volumes(volumes, &after.volumes, &refused);
            staying = after.containers;
            // One that ended just now was not to go
            staying.retain(|it| !is_left(it));
        }
        kept.extend(staying.into_iter().map(Kept::from));
        kept.extend(volumes_kept);
        kept.extend(stay);
        Self {
            engine,
            images,
            containers: gone.into_iter().map(|it| it.name).collect(),
            volumes,
            kept,
        }
    }
}

/// Splits the volumes that were to go into those that stayed and the names of
/// those that went.
///
/// # Arguments
///
/// * `volumes` - Their names
/// * `lost` - Those that have no container now. One that got a container
///   meanwhile is none of them
/// * `refused` - Those the engine did not remove, and why
fn split_volumes(
    volumes: Vec<String>,
    lost: &[String],
    refused: &[(String, Shown)],
) -> (Vec<Kept>, Vec<String>) {
    let (mut stayed, mut went) = (Vec::new(), Vec::new());
    for name in volumes {
        let said = refused.iter().find(|(refused, _)| *refused == name);
        if said.is_none() && !lost.contains(&name) {
            went.push(name);
            continue;
        }
        let said = said.map(|(_, said)| said.clone());
        stayed.push(Kept {
            kind: Thing::Volume,
            name,
            why: Why::Refused { said },
        });
    }
    (stayed, went)
}

impl From<Listed> for Kept {
    /// A container that stays, and why.
    fn from(container: Listed) -> Self {
        Self {
            kind: Thing::Container,
            name: container.name,
            why: match container.state {
                State::LeftOver => Why::Refused { said: None },
                State::Starting => Why::Starting,
                State::Running => Why::Running,
            },
        }
    }
}

/// `asked` within [`ASK_LIMIT`].
///
/// # Arguments
///
/// * `engine` - The engine
/// * `asked` - Questions to it
///
/// # Errors
///
/// [`Error::NotRunning`], with what the engine said.
async fn within<T>(
    engine: &Engine,
    asked: impl Future<Output = std::result::Result<T, Shown>>,
) -> Result<T> {
    let silent = || {
        let seconds = ASK_LIMIT.as_secs();
        Err(Shown::text(&format!("no answer within {seconds} s")))
    };
    let answer = timeout(ASK_LIMIT, asked).await;
    answer
        .unwrap_or_else(|_| silent())
        .map_err(|detail| Error::NotRunning {
            engine: engine.kind(),
            detail,
        })
}

#[cfg(all(test, unix))]
mod tests;
