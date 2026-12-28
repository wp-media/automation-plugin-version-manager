//! The `--json` answers of `apvm container`.
//!
//! The documents are views of the core's results, so `apvm-container` knows
//! nothing of JSON. Without an engine `status` tells the `problem` and exits
//! 0; `clean` fails.

use serde::Serialize;

use apvm_core::container::Error;
use apvm_core::container::upkeep::{Cleaned, Image, Kept, Purpose, Status, Used};

use super::settings::with_advice;
use crate::commands::inventory::Failure;
use crate::commands::json::Reply;

/// A document: all of it under `container`.
#[derive(Serialize)]
struct Document<T> {
    /// What the command found or did.
    container: T,
}

/// The engine; without one everything is `null`, but for the name of one that
/// cannot be used.
#[derive(Default, Serialize)]
struct EngineView {
    /// `docker` or `podman`.
    engine: Option<&'static str>,
    /// Docker's context, unless it is `default`.
    context: Option<String>,
    /// Where it listens, if known, without a user.
    address: Option<String>,
    /// Whether it is, or may be, on another machine, also when the address is
    /// not known.
    remote: Option<bool>,
    /// The other engine, if it is installed too: it is not looked at.
    other_engine: Option<&'static str>,
    /// Why that one cannot be used; `null` if it was not asked.
    other_problem: Option<ProblemView>,
}

/// What `status` found.
#[derive(Serialize)]
struct StatusView<'a> {
    /// Whether apvm itself runs in a container: then no engine is asked.
    inside: bool,
    /// The engine.
    #[serde(flatten)]
    engine: EngineView,
    /// Why no engine can be used; `null` if one can.
    problem: Option<ProblemView>,
    /// apvm's images.
    images: Vec<ImageView<'a>>,
    /// How many of apvm's containers are left over.
    leftover_containers: usize,
    /// How many of apvm's volumes lost their container.
    leftover_volumes: usize,
    /// The size of the images.
    bytes: u64,
}

/// Why an engine cannot be used, or none.
#[derive(Serialize)]
struct ProblemView {
    /// Stable kind (`notRunning`).
    reason: &'static str,
    /// The text.
    message: String,
}

impl ProblemView {
    /// The view of `error`.
    ///
    /// # Arguments
    ///
    /// * `error` - Why
    /// * `message` - The text about it
    fn new(error: &Error, message: String) -> Self {
        Self {
            reason: error.reason(),
            message,
        }
    }
}

/// An image.
#[derive(Serialize)]
struct ImageView<'a> {
    /// Its name, with its tag or digest; the id of a `nameless` one.
    tag: &'a str,
    /// `base`, `php`, `nameless` or `download`.
    kind: &'static str,
    /// The PHP of a `php` one, if this apvm knows it.
    php: Option<String>,
    /// Its size without that of the image it stands on.
    bytes: u64,
    /// When it was made, if known.
    created: Option<&'a str>,
    /// Whether this version of apvm uses it.
    current: bool,
    /// Whether an image of the user's has all of it too: removing it frees
    /// nothing.
    shared: bool,
}

/// What `clean` did, or would do.
#[derive(Serialize)]
struct CleanedView<'a> {
    /// Whether nothing was removed, and the rest is what would be.
    dry_run: bool,
    /// The engine.
    #[serde(flatten)]
    engine: EngineView,
    /// The images that went.
    images_removed: Vec<ImageView<'a>>,
    /// The names of the leftover containers that went.
    containers_removed: &'a [String],
    /// The names of the leftover volumes that went.
    volumes_removed: &'a [String],
    /// The space that frees: the images that went, without `shared` ones.
    bytes_freed: u64,
    /// What stays of apvm's.
    kept: Vec<KeptView<'a>>,
}

/// Something that stays.
#[derive(Serialize)]
struct KeptView<'a> {
    /// `image`, `container` or `volume`.
    kind: &'static str,
    /// Its name.
    name: &'a str,
    /// Stable reason (`in_use`).
    reason: &'static str,
    /// The reason in words.
    message: String,
}

impl From<&Used> for EngineView {
    /// The view of `used`.
    fn from(used: &Used) -> Self {
        let Used {
            kind,
            context,
            address,
            is_elsewhere,
            other,
            other_problem,
        } = used;
        Self {
            engine: Some(kind.name()),
            context: context.as_ref().map(ToString::to_string),
            address: address.as_ref().map(ToString::to_string),
            remote: Some(*is_elsewhere),
            other_engine: other.map(|other| other.name()),
            // Without the advice for one that is needed: another one works
            other_problem: other_problem
                .as_ref()
                .map(|error| ProblemView::new(error, error.to_string())),
        }
    }
}

impl<'a> From<&'a Image> for ImageView<'a> {
    /// The view of `image`.
    fn from(image: &'a Image) -> Self {
        let Image {
            name,
            purpose,
            bytes,
            created,
            current,
            shared,
        } = image;
        Self {
            tag: name,
            kind: purpose.name(),
            php: match purpose {
                Purpose::Php(php) => php.map(|php| php.to_string()),
                _ => None,
            },
            bytes: *bytes,
            created: created.as_deref(),
            current: *current,
            shared: *shared,
        }
    }
}

impl<'a> From<&'a Kept> for KeptView<'a> {
    /// The view of `kept`.
    fn from(kept: &'a Kept) -> Self {
        let Kept { kind, name, why } = kept;
        Self {
            kind: kind.name(),
            name,
            reason: why.name(),
            message: why.to_string(),
        }
    }
}

/// The document of `status`.
///
/// # Arguments
///
/// * `status` - What was found
///
/// # Errors
///
/// Those of [`Reply::document`].
pub fn status(status: &Status) -> Result<Reply, Failure> {
    let Status {
        engine,
        images,
        leftover_containers,
        leftover_volumes,
    } = status;
    let problem = engine.as_ref().err();
    let container = StatusView {
        inside: matches!(problem, Some(Error::InsideContainer)),
        engine: match engine {
            Ok(used) => used.into(),
            Err(error) => EngineView {
                engine: error.engine().map(|engine| engine.name()),
                ..EngineView::default()
            },
        },
        problem: problem.map(|error| ProblemView::new(error, with_advice(error))),
        images: images.iter().map(ImageView::from).collect(),
        leftover_containers: *leftover_containers,
        leftover_volumes: *leftover_volumes,
        bytes: status.bytes(),
    };
    Reply::document(&Document { container }, Ok(()))
}

/// The document of `clean`. What stays does not fail it.
///
/// # Arguments
///
/// * `cleaned` - What went, or would go
/// * `dry_run` - Whether nothing was removed
///
/// # Errors
///
/// Those of [`Reply::document`].
pub fn cleaned(cleaned: &Cleaned, dry_run: bool) -> Result<Reply, Failure> {
    let Cleaned {
        engine,
        images,
        containers,
        volumes,
        kept,
    } = cleaned;
    let container = CleanedView {
        dry_run,
        engine: engine.into(),
        images_removed: images.iter().map(ImageView::from).collect(),
        containers_removed: containers,
        volumes_removed: volumes,
        bytes_freed: cleaned.bytes_freed(),
        kept: kept.iter().map(KeptView::from).collect(),
    };
    Reply::document(&Document { container }, Ok(()))
}
