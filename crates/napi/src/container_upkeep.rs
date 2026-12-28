//! `apvm.containerStatus()` and `apvm.cleanContainers()`: what apvm keeps in
//! Docker or Podman for builds in a container, at parity with
//! `apvm container status` and `apvm container clean`.
//!
//! Views of the core's results, with the fields of the CLI's `--json`
//! documents in camel case and its words for kinds and reasons. What is apvm's,
//! and what may go, is decided in [`apvm_core::container::upkeep`] only.

use apvm_core::container::upkeep::{Cleaned, Image, Kept, Purpose, Status, Used};
use apvm_core::container::{Error, Kind};
use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use crate::cache_input::{read_bool, read_object, required};
use crate::sites::Rejection;

/// Options for `Apvm.cleanContainers()`. Without any, it removes everything it
/// may.
///
/// Read strictly, since that is the default: an unknown key, a wrong type, or
/// a `dryRun` set to `undefined` / `null` rejects with `code: 'InvalidArg'`.
///
/// # TypeScript
///
/// ```typescript
/// const preview = await apvm.cleanContainers({ dryRun: true }); // removes nothing
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `read_dry_run`"
)]
pub struct CleanContainersOptions {
    /// Report what would be removed without removing anything. Default `false`.
    pub dry_run: Option<bool>,
}

/// What `containerStatus()` found.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsContainerStatus {
    /// Whether apvm itself runs in a container: then no engine is asked.
    pub inside: bool,
    /// The engine; with a `problem`, the one it is about, if any.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub engine: Option<String>,
    /// Docker's context, unless it is `default`.
    pub context: Option<String>,
    /// Where the engine listens, if known, without a user or password. It may
    /// be another machine's.
    pub address: Option<String>,
    /// Whether the engine is, or may be, on another machine, which then gets
    /// the sources; also when its `address` is not known. A Podman machine of
    /// this computer is none. `null` without an engine.
    pub remote: Option<bool>,
    /// The other engine, if it is installed too. It is not looked into.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub other_engine: Option<String>,
    /// Why that one cannot be used (`notRunning`, `noPermission`, `notDocker` or
    /// `tooOld`); `null` if it was not asked. Only Docker is, when Podman is used
    /// and the instance has no `containerEngine`.
    pub other_problem: Option<JsContainerProblem>,
    /// Why no engine can be used; `null` if one can.
    pub problem: Option<JsContainerProblem>,
    /// apvm's images, a base before those on it.
    pub images: Vec<JsContainerImage>,
    /// How many of apvm's containers are left over.
    pub leftover_containers: f64,
    /// How many of apvm's volumes lost their container.
    pub leftover_volumes: f64,
    /// The size of all `images`, in bytes.
    pub bytes: f64,
}

/// Why an engine cannot be used, or none.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsContainerProblem {
    /// As the `reason` of `JsContainerError`. A later version may add some.
    #[napi(
        ts_type = "'insideContainer' | 'noEngine' | 'notRunning' | 'noPermission' | 'notDocker' | 'tooOld'"
    )]
    pub reason: String,
    /// The reason in words, with what to do where that is known.
    pub message: String,
}

/// An image that apvm has in an engine.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsContainerImage {
    /// Its full name with its tag; with its digest for a `download`; the id of
    /// a `nameless` one.
    pub tag: String,
    /// What it is for:
    /// - `base`: the ground of those with PHP
    /// - `php`: builds run in it
    /// - `nameless`: it lost its name to one made at the same time
    /// - `download`: images are made of it; an interrupted making left it
    #[napi(ts_type = "'base' | 'php' | 'nameless' | 'download'")]
    pub kind: String,
    /// The PHP of a `php` one, such as `"7.4"`; `null` if this version of apvm
    /// does not know it.
    pub php: Option<String>,
    /// Its size in bytes, without the image it stands on: so they add up.
    pub bytes: f64,
    /// When it was made (RFC 3339), if known.
    pub created: Option<String>,
    /// Whether this version of apvm uses it.
    pub current: bool,
    /// Whether an image of your own has all of it too (a tag of yours, or one
    /// built on it): removing it frees nothing.
    pub shared: bool,
}

/// What `cleanContainers()` did or, with `dryRun`, would do.
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsContainerCleanReport {
    /// Whether nothing was removed, and the rest is what would be.
    pub dry_run: bool,
    /// The engine.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub engine: String,
    /// As in `JsContainerStatus`.
    pub context: Option<String>,
    /// As in `JsContainerStatus`.
    pub address: Option<String>,
    /// As in `JsContainerStatus`.
    pub remote: bool,
    /// The other engine, if it is installed too. Nothing is removed from it.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub other_engine: Option<String>,
    /// As in `JsContainerStatus`.
    pub other_problem: Option<JsContainerProblem>,
    /// The images that went.
    pub images_removed: Vec<JsContainerImage>,
    /// The names of the leftover containers that went.
    pub containers_removed: Vec<String>,
    /// The names of the leftover volumes that went.
    pub volumes_removed: Vec<String>,
    /// The space that frees, in bytes: the images that went, without `shared`
    /// ones.
    pub bytes_freed: f64,
    /// What stays of apvm's, and why.
    pub kept: Vec<JsContainerKept>,
}

/// Something of apvm's that `cleanContainers()` left alone.
#[napi(object)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsContainerKept {
    /// What it is.
    #[napi(ts_type = "'image' | 'container' | 'volume'")]
    pub kind: String,
    /// Its name.
    pub name: String,
    /// Why it stays. A later version may add reasons.
    /// - `running`: a container that an apvm works in
    /// - `starting`: a container that an apvm may just be starting
    /// - `in_use`: a container uses the image, perhaps one of your own
    /// - `needed`: an image that stays is built on it
    /// - `making`: an apvm is making an image and may need it
    /// - `young`: under 10 minutes old, an apvm may be making an image with it
    /// - `refused`: the engine did not remove it
    #[napi(
        ts_type = "'running' | 'starting' | 'in_use' | 'needed' | 'making' | 'young' | 'refused'"
    )]
    pub reason: String,
    /// The reason in words, for `refused` with those of the engine, if known.
    pub message: String,
}

/// Read `cleanContainers()`'s options.
///
/// # Arguments
///
/// * `options` - The argument; absent = no options
///
/// # Returns
///
/// Whether to remove nothing.
///
/// # Errors
///
/// A message for what is not a plain object, an unknown key, or a `dryRun`
/// that is no boolean.
pub(crate) fn read_dry_run(options: Option<Unknown<'_>>) -> Result<bool, String> {
    const WHAT: &str = "cleanContainers() options";
    let Some(object) = read_object(options, WHAT, &["dryRun"])? else {
        return Ok(false);
    };
    let dry_run = required(read_bool(&object, "dryRun", WHAT)?, "dryRun", WHAT)?;
    Ok(dry_run.unwrap_or(false))
}

/// The work of `containerStatus()`.
///
/// # Arguments
///
/// * `engine` - The only engine to use, if the instance has one
///
/// # Errors
///
/// None: what is wrong with the engine is in the status.
pub(crate) async fn status(engine: Option<Kind>) -> Result<JsContainerStatus, Rejection> {
    Ok((&apvm_core::container_status(engine).await).into())
}

/// The work of `cleanContainers()`.
///
/// # Arguments
///
/// * `engine` - As for [`status`]
/// * `dry_run` - Remove nothing, only tell
///
/// # Errors
///
/// [`refused`].
pub(crate) async fn clean(
    engine: Option<Kind>,
    dry_run: bool,
) -> Result<JsContainerCleanReport, Rejection> {
    let cleaned = apvm_core::clean_containers(engine, dry_run).await;
    cleaned
        .map(|cleaned| JsContainerCleanReport::new(&cleaned, dry_run))
        .map_err(refused)
}

/// The rejection of a clean-up without an engine to clean: as a build's, but
/// where that tells how to get an engine or to build without one, which is no
/// help here.
///
/// # Arguments
///
/// * `error` - Why there is none
fn refused(error: Error) -> Rejection {
    let nothing = match &error {
        Error::InsideContainer => Some(
            "nothing was removed: apvm runs inside a container, where it uses no engine. \
             Call this on the machine that has one"
                .to_string(),
        ),
        Error::NoEngine { wanted: None } => Some(
            "nothing was removed: neither Docker nor Podman is installed (looked for 'docker' \
             and 'podman' on PATH)"
                .to_string(),
        ),
        Error::NoEngine {
            wanted: Some(engine),
        } => Some(format!(
            "nothing was removed: the chosen container engine {engine} is not installed \
             ('{engine}' is not on PATH)"
        )),
        _ => None,
    };
    let mut rejection = Rejection::core(&apvm_core::Error::Container {
        error: Box::new(error),
        untrusted: false,
    });
    if let (Some(nothing), Rejection::Coded { message, .. }) = (nothing, &mut rejection) {
        *message = nothing;
    }
    rejection
}

/// An engine's name.
fn name(engine: Kind) -> String {
    engine.name().to_string()
}

/// Bytes or a count as a JavaScript number: exact up to 2⁵³.
fn number(value: u64) -> f64 {
    value as f64
}

impl From<&Status> for JsContainerStatus {
    /// The view of `status`.
    fn from(status: &Status) -> Self {
        let Status {
            engine,
            images,
            leftover_containers,
            leftover_volumes,
        } = status;
        let used = engine.as_ref().ok();
        let problem = engine.as_ref().err();
        let kind = match engine {
            Ok(used) => Some(used.kind),
            Err(error) => error.engine(),
        };
        Self {
            inside: matches!(problem, Some(Error::InsideContainer)),
            engine: kind.map(name),
            context: used.and_then(|used| used.context.as_ref().map(ToString::to_string)),
            address: used.and_then(|used| used.address.as_ref().map(ToString::to_string)),
            remote: used.map(|used| used.is_elsewhere),
            other_engine: used.and_then(|used| used.other).map(name),
            other_problem: used
                .and_then(|used| used.other_problem.as_ref())
                .map(JsContainerProblem::from),
            problem: problem.map(JsContainerProblem::from),
            images: images.iter().map(JsContainerImage::from).collect(),
            leftover_containers: *leftover_containers as f64,
            leftover_volumes: *leftover_volumes as f64,
            bytes: number(status.bytes()),
        }
    }
}

impl From<&Error> for JsContainerProblem {
    /// The view of `error`.
    fn from(error: &Error) -> Self {
        Self {
            reason: error.reason().to_string(),
            message: error.to_string(),
        }
    }
}

impl From<&Image> for JsContainerImage {
    /// The view of `image`.
    fn from(image: &Image) -> Self {
        let Image {
            name,
            purpose,
            bytes,
            created,
            current,
            shared,
        } = image;
        Self {
            tag: name.clone(),
            kind: purpose.name().to_string(),
            php: match purpose {
                Purpose::Php(php) => php.map(|php| php.to_string()),
                _ => None,
            },
            bytes: number(*bytes),
            created: created.clone(),
            current: *current,
            shared: *shared,
        }
    }
}

impl JsContainerCleanReport {
    /// The view of `cleaned`.
    ///
    /// # Arguments
    ///
    /// * `cleaned` - What went, or would go
    /// * `dry_run` - Whether nothing was removed
    fn new(cleaned: &Cleaned, dry_run: bool) -> Self {
        let Cleaned {
            engine,
            images,
            containers,
            volumes,
            kept,
        } = cleaned;
        let Used {
            kind,
            context,
            address,
            is_elsewhere,
            other,
            other_problem,
        } = engine;
        Self {
            dry_run,
            engine: name(*kind),
            context: context.as_ref().map(ToString::to_string),
            address: address.as_ref().map(ToString::to_string),
            remote: *is_elsewhere,
            other_engine: other.map(name),
            other_problem: other_problem.as_ref().map(JsContainerProblem::from),
            images_removed: images.iter().map(JsContainerImage::from).collect(),
            containers_removed: containers.clone(),
            volumes_removed: volumes.clone(),
            bytes_freed: number(cleaned.bytes_freed()),
            kept: kept.iter().map(JsContainerKept::from).collect(),
        }
    }
}

impl From<&Kept> for JsContainerKept {
    /// The view of `kept`.
    fn from(kept: &Kept) -> Self {
        let Kept { kind, name, why } = kept;
        Self {
            kind: kind.name().to_string(),
            name: name.clone(),
            reason: why.name().to_string(),
            message: why.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use apvm_core::container::Php;
    use apvm_core::container::shown::Shown;
    use apvm_core::container::upkeep::{Thing, Why};

    use super::*;
    use crate::error::ErrorProp;

    /// This file, for what it declares for TypeScript.
    const SOURCE: &str = include_str!("container_upkeep.rs");

    /// Whether a field here is declared to be one of `words`, and no other.
    fn declares(words: &[&str]) -> bool {
        let words: Vec<_> = words.iter().map(|word| format!("'{word}'")).collect();
        SOURCE.contains(&format!("ts_type = \"{}\"", words.join(" | ")))
    }

    /// An image of 100 bytes that this apvm uses.
    fn image(purpose: Purpose) -> Image {
        Image {
            name: "localhost/apvm-build:x".to_string(),
            purpose,
            bytes: 100,
            created: None,
            current: true,
            shared: false,
        }
    }

    /// A remote Docker, with Podman beside it.
    fn used() -> Used {
        Used {
            kind: Kind::Docker,
            context: Some(Shown::line("prod")),
            address: Some(Shown::line("ssh://[REDACTED]@build.example.test")),
            is_elsewhere: true,
            other: Some(Kind::Podman),
            other_problem: None,
        }
    }

    /// Podman, as Docker beside it has stopped.
    fn used_instead() -> (Used, JsContainerProblem) {
        let error = Error::NotRunning {
            engine: Kind::Docker,
            detail: Shown::text("stopped"),
        };
        let problem = JsContainerProblem {
            reason: "notRunning".to_string(),
            message: error.to_string(),
        };
        let used = Used {
            kind: Kind::Podman,
            context: None,
            address: None,
            is_elsewhere: false,
            other: Some(Kind::Docker),
            other_problem: Some(error),
        };
        (used, problem)
    }

    /// The status with what is wrong, and nothing else.
    fn without_engine(error: Error) -> JsContainerStatus {
        JsContainerStatus::from(&Status {
            engine: Err(error),
            images: Vec::new(),
            leftover_containers: 0,
            leftover_volumes: 0,
        })
    }

    #[test]
    fn a_status_tells_the_engine_and_adds_up_all_images() {
        let shared = Image {
            created: Some("2026-12-27T10:20:30Z".to_string()),
            current: false,
            shared: true,
            ..image(Purpose::Php(Some(Php::V7_4)))
        };
        let status = JsContainerStatus::from(&Status {
            engine: Ok(used()),
            images: vec![image(Purpose::Base), shared],
            leftover_containers: 2,
            leftover_volumes: 1,
        });
        let base = JsContainerImage {
            tag: "localhost/apvm-build:x".to_string(),
            kind: "base".to_string(),
            php: None,
            bytes: 100.0,
            created: None,
            current: true,
            shared: false,
        };
        let php = JsContainerImage {
            kind: "php".to_string(),
            php: Some("7.4".to_string()),
            created: Some("2026-12-27T10:20:30Z".to_string()),
            current: false,
            shared: true,
            ..base.clone()
        };
        let expected = JsContainerStatus {
            inside: false,
            engine: Some("docker".to_string()),
            context: Some("prod".to_string()),
            address: Some("ssh://[REDACTED]@build.example.test".to_string()),
            remote: Some(true),
            other_engine: Some("podman".to_string()),
            other_problem: None,
            problem: None,
            images: vec![base, php],
            leftover_containers: 2.0,
            leftover_volumes: 1.0,
            bytes: 200.0,
        };
        assert_eq!(status, expected);
    }

    #[test]
    fn why_the_other_engine_was_not_taken_is_told_by_both() {
        let (used, problem) = used_instead();
        let status = JsContainerStatus::from(&Status {
            engine: Ok(used.clone()),
            images: Vec::new(),
            leftover_containers: 0,
            leftover_volumes: 0,
        });
        assert_eq!(status.other_engine.as_deref(), Some("docker"));
        assert_eq!(status.remote, Some(false));
        assert_eq!(status.other_problem.as_ref(), Some(&problem));
        assert_eq!(status.problem, None);
        let cleaned = Cleaned {
            engine: used,
            images: Vec::new(),
            containers: Vec::new(),
            volumes: Vec::new(),
            kept: Vec::new(),
        };
        let report = JsContainerCleanReport::new(&cleaned, true);
        assert_eq!(report.other_problem, Some(problem));
    }

    #[test]
    fn a_status_without_an_engine_says_why_and_which() {
        let mut reasons = Vec::new();
        let errors = crate::error::tests::container_errors();
        let is_unavailable = |error: &Error| error.code() == "container_unavailable";
        for (error, engine) in errors
            .into_iter()
            .filter(|(error, _)| is_unavailable(error))
        {
            let status = without_engine(error.clone());
            assert_eq!(status.engine.as_deref(), engine);
            assert_eq!(status.remote, None);
            assert_eq!(status.inside, error == Error::InsideContainer);
            let problem = status.problem.expect("a problem");
            assert_eq!(problem.reason, error.reason());
            assert_eq!(problem.message, error.to_string());
            reasons.push(error.reason());
        }
        reasons.dedup();
        assert!(declares(&reasons), "{reasons:?}");
    }

    /// The purpose after `purpose`, `None` after the last. Fails to compile for
    /// one it does not know: so [`every`] of them has a word for TypeScript.
    fn next_purpose(purpose: Option<Purpose>) -> Option<Purpose> {
        Some(match purpose {
            None => Purpose::Base,
            Some(Purpose::Base) => Purpose::Php(None),
            Some(Purpose::Php(_)) => Purpose::Nameless,
            Some(Purpose::Nameless) => Purpose::Download,
            Some(Purpose::Download) => return None,
        })
    }

    /// As [`next_purpose`], for the reasons to stay.
    fn next_why(why: Option<Why>) -> Option<Why> {
        Some(match why {
            None => Why::Running,
            Some(Why::Running) => Why::Starting,
            Some(Why::Starting) => Why::InUse,
            Some(Why::InUse) => Why::Needed,
            Some(Why::Needed) => Why::Making,
            Some(Why::Making) => Why::Young,
            Some(Why::Young) => Why::Refused {
                said: Some(Shown::text("image is in use")),
            },
            Some(Why::Refused { .. }) => return None,
        })
    }

    /// As [`next_purpose`], for what can stay.
    fn next_thing(thing: Option<Thing>) -> Option<Thing> {
        Some(match thing {
            None => Thing::Image,
            Some(Thing::Image) => Thing::Container,
            Some(Thing::Container) => Thing::Volume,
            Some(Thing::Volume) => return None,
        })
    }

    /// All that `next` leads to from `None`.
    fn every<T: Clone>(next: fn(Option<T>) -> Option<T>) -> Vec<T> {
        std::iter::successors(next(None), |it| next(Some(it.clone()))).collect()
    }

    #[test]
    fn a_php_this_apvm_does_not_know_is_null() {
        let mut kinds = Vec::new();
        for purpose in every(next_purpose) {
            let view = JsContainerImage::from(&image(purpose));
            assert_eq!(view.php, None);
            assert_eq!(view.kind, purpose.name());
            kinds.push(purpose.name());
        }
        assert!(declares(&kinds), "{kinds:?}");
    }

    #[test]
    fn a_report_counts_no_shared_image_as_freed() {
        let shared = Image {
            shared: true,
            ..image(Purpose::Php(None))
        };
        for dry_run in [true, false] {
            let cleaned = Cleaned {
                engine: used(),
                images: vec![shared.clone(), image(Purpose::Base)],
                containers: vec!["apvm-build-1".to_string()],
                volumes: vec!["0a1b".to_string()],
                kept: Vec::new(),
            };
            let report = JsContainerCleanReport::new(&cleaned, dry_run);
            let expected = JsContainerCleanReport {
                dry_run,
                engine: "docker".to_string(),
                context: Some("prod".to_string()),
                address: Some("ssh://[REDACTED]@build.example.test".to_string()),
                remote: true,
                other_engine: Some("podman".to_string()),
                other_problem: None,
                images_removed: cleaned.images.iter().map(JsContainerImage::from).collect(),
                containers_removed: vec!["apvm-build-1".to_string()],
                volumes_removed: vec!["0a1b".to_string()],
                bytes_freed: 100.0,
                kept: Vec::new(),
            };
            assert_eq!(report, expected);
        }
    }

    #[test]
    fn every_reason_to_stay_is_told_in_a_word_and_in_words() {
        let mut kinds = Vec::new();
        for kind in every(next_thing) {
            let mut reasons = Vec::new();
            for why in every(next_why) {
                let view = JsContainerKept::from(&Kept {
                    kind,
                    name: "it".to_string(),
                    why: why.clone(),
                });
                let expected = JsContainerKept {
                    kind: kind.name().to_string(),
                    name: "it".to_string(),
                    reason: why.name().to_string(),
                    message: why.to_string(),
                };
                assert_eq!(view, expected);
                reasons.push(why.name());
            }
            assert!(declares(&reasons), "{reasons:?}");
            kinds.push(kind.name());
        }
        assert!(declares(&kinds), "{kinds:?}");
    }

    #[test]
    fn a_refused_clean_up_gives_no_advice_for_builds() {
        let detail = Shown::text("said");
        let silent = Error::NotRunning {
            engine: Kind::Docker,
            detail,
        };
        let silent_text = silent.to_string();
        let chosen = Error::NoEngine {
            wanted: Some(Kind::Podman),
        };
        for (error, engine, text) in [
            (Error::InsideContainer, None, "where it uses no engine"),
            (
                Error::NoEngine { wanted: None },
                None,
                "neither Docker nor Podman is installed",
            ),
            (chosen, Some("podman"), "engine podman is not installed"),
            // The engine's own trouble is the same for all calls
            (silent, Some("docker"), silent_text.as_str()),
        ] {
            let reason = ErrorProp::Text(error.reason().to_string());
            let is_silent = matches!(error, Error::NotRunning { .. });
            let Rejection::Coded {
                code,
                message,
                props,
            } = refused(error)
            else {
                panic!("a rejection with a code");
            };
            assert_eq!(code, "ContainerUnavailable");
            assert!(message.contains(text), "{message}");
            assert_eq!(!is_silent, message.starts_with("nothing was removed: "));
            assert!(!message.contains("build here") && !message.contains("nstall one"));
            let engine = ErrorProp::text_or_null(engine);
            assert_eq!(props, vec![("reason", reason), ("engine", engine)]);
        }
    }
}
