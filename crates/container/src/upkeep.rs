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

use crate::error::{Error, Result};
use crate::image::calls::answer;
use crate::image::{recipe, tidy};
use crate::shown::Shown;
use crate::{Engine, Kind, Php, held, inside_container};

/// How long an engine may take to tell all that apvm has in it.
const ASK_LIMIT: Duration = Duration::from_secs(30);

/// How the name of a container starts in which an image is made.
const MAKING: &str = "apvm-image-";

/// The facts about an image, one per line, each after its name. Podman knows
/// its id as `ID` only, Docker by both names.
const FACTS: &str = "{{println \"id\" .ID}}{{println \"size\" .Size}}\
                     {{println \"created\" (json .Created)}}\
                     {{range .RootFS.Layers}}{{println \"layer\" .}}{{end}}";

/// The engine that was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Used {
    /// Which one it is.
    pub kind: Kind,
    /// As [`Engine::context`].
    pub context: Option<Shown>,
    /// As [`Engine::address`].
    pub address: Option<Shown>,
    /// The other engine, if it is installed too. What apvm may have in there
    /// is neither told nor removed.
    pub other: Option<Kind>,
}

/// What [`status`] found.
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
}

/// What [`clean`] did, or would do.
#[derive(Debug)]
pub struct Cleaned {
    /// The engine.
    pub engine: Used,
    /// The images that went.
    pub images: Vec<Image>,
    /// How many containers went.
    pub containers: usize,
    /// How many volumes went that had lost their container.
    pub volumes: usize,
    /// What stays of apvm's, and why.
    pub kept: Vec<Kept>,
}

/// Something of apvm's that [`clean`] left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    /// The name of the image or the container.
    pub name: String,
    /// Whether it is a container.
    pub is_container: bool,
    /// Why it stays.
    pub why: Why,
}

/// Why something stays.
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

/// The engine apvm builds with here, and what apvm has in it. Changes nothing
/// and never fails: what is wrong is in [`Status::engine`]. Inside a container
/// no engine is asked.
///
/// Takes a second or less; at most 50 s with engines that hang.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
pub async fn status(wanted: Option<Kind>, credentials: &[&str]) -> Status {
    let found = async {
        let engine = usable(inside_container(), wanted, credentials).await?;
        let contents = Contents::of(&engine).await?;
        Ok((Used::of(&engine), contents))
    };
    match found.await {
        Ok((used, contents)) => Status {
            engine: Ok(used),
            images: contents.images.into_iter().map(|it| it.image).collect(),
            leftover_containers: contents.leftovers.len(),
            leftover_volumes: contents.volumes.len(),
        },
        Err(error) => Status {
            engine: Err(error),
            images: Vec::new(),
            leftover_containers: 0,
            leftover_volumes: 0,
        },
    }
}

/// The engine apvm builds with here, if it has images of apvm's: [`status`] in
/// a single question, for who only wants to tell that they are there. Without
/// an answer `None`; how long to wait is for the caller to say.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
pub async fn engine_with_images(wanted: Option<Kind>, credentials: &[&str]) -> Option<Kind> {
    let engine = usable(inside_container(), wanted, credentials).await;
    has_images(&engine.ok()?).await
}

/// [`engine_with_images`] for an engine that answers.
async fn has_images(engine: &Engine) -> Option<Kind> {
    let names = tidy::named(engine, None).await.ok()?;
    let is_ours = |name: &String| tidy::tag_of(name).is_some_and(is_plain);
    names.iter().any(is_ours).then_some(engine.kind())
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
/// Takes seconds; at most about 4 minutes with an engine that hangs.
///
/// # Arguments
///
/// * `wanted`, `credentials` - As for [`Engine::find`]
/// * `dry_run` - Remove nothing, only tell
///
/// # Errors
///
/// - [`Error::InsideContainer`], and those of [`Engine::find`]
/// - [`Error::NotRunning`] when the engine stops answering; something may
///   have gone by then
pub async fn clean(wanted: Option<Kind>, credentials: &[&str], dry_run: bool) -> Result<Cleaned> {
    let engine = usable(inside_container(), wanted, credentials).await?;
    clean_with(&engine, dry_run).await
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
    let after = Contents::of(engine).await?;
    let plan = after.corrected(&before.images, plan, &refused);
    Ok(Cleaned::new(used, before, plan, Some(after)))
}

impl Used {
    /// The view of `engine`.
    fn of(engine: &Engine) -> Self {
        let command = engine.command();
        let program = Path::new(command.as_std().get_program());
        Self {
            kind: engine.kind(),
            context: engine.context().cloned(),
            address: engine.address().cloned(),
            other: other(engine.kind(), program, |name| which::which(name).ok()),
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
    /// The ids of the containers that are left over.
    leftovers: Vec<String>,
    /// The names of the volumes that lost their container.
    volumes: Vec<String>,
    /// The other containers.
    busy: Vec<Busy>,
}

/// An image, with what only this module needs.
#[derive(Debug)]
struct Found {
    /// What is told of it.
    image: Image,
    /// Its id.
    id: String,
    /// Its layers, the lowest first.
    layers: Vec<String>,
}

/// A container that is not left over.
#[derive(Debug)]
struct Busy {
    /// Its name.
    name: String,
    /// Whether it did not start yet.
    is_starting: bool,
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
            let leftovers = engine.leftovers().await;
            let volumes = engine.lost_volumes().await;
            Ok(Self {
                volumes,
                busy: busy(engine, &leftovers).await?,
                images: images(engine).await?,
                leftovers,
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
            old.extend(tidy::nameless(engine, age).await?);
            let mut plan = Plan::new();
            for found in &self.images {
                let is_used = self.is_used(engine, &found.id).await?;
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

    /// Whether a container uses an image, but for those that are left over.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `id` - The image's id
    ///
    /// # Errors
    ///
    /// What the engine said instead.
    async fn is_used(&self, engine: &Engine, id: &str) -> std::result::Result<bool, Shown> {
        let image = format!("ancestor={id}");
        let users = answer(engine, &["ps", "-a", "-q", "--filter", &image]).await?;
        let mut users = users.lines().map(str::trim).filter(|id| !id.is_empty());
        Ok(users.any(|user| !self.leftovers.iter().any(|left| left == user)))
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
        self.busy.iter().any(|busy| busy.name.starts_with(MAKING))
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
    /// The images the engine did not remove, and why.
    async fn remove(&self, engine: &Engine, plan: &Plan) -> Vec<(String, Shown)> {
        // First, so that none of them holds an image. A stage that hangs
        // shows in what is left
        let _ = timeout(tidy::LIMIT, engine.remove_leftovers()).await;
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
        let refused = timeout(tidy::LIMIT, tidy::remove_named(engine, &names)).await;
        refused.unwrap_or_default()
    }

    /// The plan as it turned out. `self` is what is there now.
    ///
    /// # Arguments
    ///
    /// * `before` - The images that were there
    /// * `plan` - What was to become of them
    /// * `refused` - Those the engine did not remove, and why
    fn corrected(&self, before: &[Found], plan: Plan, refused: &[(String, Shown)]) -> Plan {
        let becomes = |(found, why): (&Found, Option<Why>)| {
            let name = &found.image.name;
            let is_there = self.images.iter().any(|now| now.image.name == *name);
            let said = refused.iter().find(|(refused, _)| refused == name);
            let said = said.map(|(_, said)| said.clone());
            is_there.then(|| why.unwrap_or(Why::Refused { said }))
        };
        before.iter().zip(plan).map(becomes).collect()
    }

    /// The containers that stay.
    fn containers(self) -> impl Iterator<Item = Kept> {
        self.busy.into_iter().map(|busy| Kept {
            name: busy.name,
            is_container: true,
            why: if busy.is_starting {
                Why::Starting
            } else {
                Why::Running
            },
        })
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
    /// * `after` - What is there now; `None` for a dry run
    fn new(engine: Used, mut before: Contents, plan: Plan, after: Option<Contents>) -> Self {
        let mut images = Vec::new();
        let mut stay = Vec::new();
        for (found, why) in std::mem::take(&mut before.images).into_iter().zip(plan) {
            match why {
                None => images.push(found.image),
                Some(why) => stay.push(Kept {
                    name: found.image.name,
                    is_container: false,
                    why,
                }),
            }
        }
        let left = std::mem::take(&mut before.leftovers);
        let is_there = |id: &String| after.as_ref().is_some_and(|now| now.leftovers.contains(id));
        let (still, gone): (Vec<String>, Vec<String>) = left.into_iter().partition(is_there);
        let still = still.into_iter().map(|id| Kept {
            name: id,
            is_container: true,
            why: Why::Refused { said: None },
        });
        let containers = gone.len();
        let mut volumes = std::mem::take(&mut before.volumes);
        if let Some(after) = &after {
            volumes.retain(|name| !after.volumes.contains(name));
        }
        let kept = still
            .chain(after.unwrap_or(before).containers())
            .chain(stay)
            .collect();
        Self {
            engine,
            images,
            containers,
            volumes: volumes.len(),
            kept,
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

/// apvm's containers that are not left over.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `leftovers` - The ids of those that are
///
/// # Errors
///
/// What the engine said instead.
async fn busy(engine: &Engine, leftovers: &[String]) -> std::result::Result<Vec<Busy>, Shown> {
    let ours = format!("label={}", held::LABEL);
    let format = "{{.ID}} {{.State}} {{.Names}}";
    let list = ["ps", "-a", "--filter", &ours, "--format", format];
    let lines = answer(engine, &list).await?;
    let busy = |line: &str| {
        let words: Vec<&str> = line.split_whitespace().collect();
        // A wrapper around the engine may print other lines
        let [id, state, name] = words[..] else {
            return None;
        };
        let is_ours = name.starts_with("apvm-") && !leftovers.iter().any(|left| left == id);
        is_ours.then(|| Busy {
            name: Shown::line(name).to_string(),
            is_starting: matches!(state, "created" | "initialized"),
        })
    };
    Ok(lines.lines().filter_map(busy).collect())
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
async fn images(engine: &Engine) -> std::result::Result<Vec<Found>, Shown> {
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
fn time(told: &str) -> Option<String> {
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
fn is_plain(tag: &str) -> bool {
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

#[cfg(all(test, unix))]
mod tests;
