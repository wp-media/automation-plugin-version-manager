//! Builds in a container, as a Node.js caller asks for them and is told of
//! them: an instance's defaults ([`ContainerDefaults`]), the types that only
//! they have, and `installBuild()`'s and `build()`'s shared rule for where a
//! build runs ([`ContainerDefaults::request`]).
//!
//! The core does the rest. Nothing here advises a container, nor do any
//! result, event or error: when to use one is said in the documentation only.

use apvm_core::container::image::Cost;
use apvm_core::container::{Kind, inside_container};
use apvm_core::{ContainerOrigin, ContainerRequest, Placement};
use napi::bindgen_prelude::{Either, FromNapiValue, Null, Unknown};
use napi::{Env, sys};
use napi_derive::napi;

use crate::cache_input::{Field, check_keys, read_bool, read_plain};
use crate::config::ApvmConfig;
use crate::error::invalid_arg;

/// What an instance does when a call does not say where to build: the
/// `container` and `containerEngine` of its config. apvm's own config file is
/// never read here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ContainerDefaults {
    /// Whether builds run in a container.
    is_default: bool,
    /// The only engine to use, also for a call that asks for a container
    /// itself; `None`: the first that can be used.
    engine: Option<Kind>,
}

impl ContainerDefaults {
    /// Read them.
    ///
    /// # Arguments
    ///
    /// * `config` - The factory's config
    ///
    /// # Errors
    ///
    /// A message (an `InvalidArg` rejection) for an engine apvm does not work
    /// with. Its name is the caller's own, so it is not repeated.
    pub(crate) fn of(config: Option<&ApvmConfig>) -> Result<Self, String> {
        let Some(config) = config else {
            return Ok(Self::default());
        };
        let named = |name: &String| {
            let mut kinds = Kind::ALL.into_iter();
            kinds.find(|kind| kind.name() == name).ok_or(WRONG_ENGINE)
        };
        Ok(Self {
            is_default: config.container.unwrap_or(false),
            engine: config.container_engine.as_ref().map(named).transpose()?,
        })
    }

    /// The only engine to use, also to tell or remove what is in it; `None`:
    /// the first that can be used.
    pub(crate) const fn engine(self) -> Option<Kind> {
        self.engine
    }

    /// What to ask the core for, by the rule all front ends share
    /// ([`Placement::choose`]).
    ///
    /// # Arguments
    ///
    /// * `asked` - The call's `container` option, if given
    ///
    /// # Returns
    ///
    /// `None`: a build on this system. That is also what the default means
    /// where apvm runs in a container itself; a call that asks for one there
    /// is refused by the core.
    pub(crate) fn request(self, asked: Option<bool>) -> Option<ContainerRequest> {
        self.request_where(asked, inside_container)
    }

    /// [`Self::request`], given how to tell whether apvm runs in a container.
    /// Asked only when that decides something: it reads files.
    fn request_where(
        self,
        asked: Option<bool>,
        is_inside: impl FnOnce() -> bool,
    ) -> Option<ContainerRequest> {
        let is_inside = asked.is_none() && self.is_default && is_inside();
        match Placement::choose(asked, self.is_default, is_inside) {
            Placement::Container => Some(ContainerRequest::new().engine(self.engine)),
            Placement::System | Placement::SystemInsideContainer => None,
        }
    }
}

/// Why a `containerEngine` is refused.
const WRONG_ENGINE: &str = "`containerEngine` must be 'docker' or 'podman'";

/// Why a call that builds refuses `containerEngine`: it would otherwise use
/// another engine than the one it names.
pub(crate) const ENGINE_OF_INSTANCE: &str = "`containerEngine` is an option of the instance, not \
     of one build: give it to `Apvm.create()` or `Apvm.createWithTokenResolution()`";

/// The options that `buildFromPr()`, `buildFromBranch()`, `buildFromTag()` and
/// `buildFromCommit()` take after their positional arguments. `build()` has
/// them all.
///
/// Anything but a plain object, and any other key, throws `InvalidArg`: a
/// build must not run on this system because `container` was misspelled.
///
/// # TypeScript
///
/// ```typescript
/// await apvm.buildFromBranch(
///   'wp-rocket', 'develop', '/tmp/output',
///   undefined, undefined, undefined,
///   { container: true },
/// );
/// ```
// Read by hand below: napi would take `true` or a list, and ignore other keys.
#[napi(object, object_from_js = false)]
#[derive(Debug, Default)]
pub struct BuildFromOptions {
    /// Run the build commands in a throwaway container, as `BuildOptions`'
    /// `container`. `null` is absent.
    pub container: Option<Either<bool, Null>>,
}

impl FromNapiValue for BuildFromOptions {
    /// The options, or an `InvalidArg` error with [`Self::read`]'s message.
    ///
    /// # Safety
    ///
    /// `env` and `value` are live, on `env`'s JS thread.
    unsafe fn from_napi_value(env: sys::napi_env, value: sys::napi_value) -> napi::Result<Self> {
        // SAFETY: the caller's promise, passed on.
        let options = unsafe { Unknown::from_napi_value(env, value) }?;
        Self::read(options).map_err(|message| invalid_arg(&Env::from_raw(env), &message))
    }
}

impl BuildFromOptions {
    /// Read them strictly, as the cache's options ([`crate::cache_input`]).
    ///
    /// # Arguments
    ///
    /// * `options` - The argument
    ///
    /// # Errors
    ///
    /// A message for what is not a plain object, has another key
    /// ([`check_build_from_keys`]) or a `container` that is no boolean.
    fn read(options: Unknown<'_>) -> Result<Self, String> {
        let Some((object, keys)) = read_plain(Some(options), BUILD_FROM)? else {
            return Ok(Self::default());
        };
        check_build_from_keys(&keys)?;
        let container = match read_bool(&object, "container", BUILD_FROM)? {
            Field::Value(container) => Some(Either::A(container)),
            Field::Absent | Field::Empty => None,
        };
        Ok(Self { container })
    }
}

/// [`BuildFromOptions`], for messages.
const BUILD_FROM: &str = "buildFrom…() options";

/// Refuse any key of [`BuildFromOptions`] but `container`, and say where the
/// others belong (pure).
///
/// # Arguments
///
/// * `keys` - The keys given
///
/// # Errors
///
/// A message naming the first other key.
fn check_build_from_keys(keys: &[String]) -> Result<(), String> {
    if keys.iter().any(|key| key == "containerEngine") {
        return Err(ENGINE_OF_INSTANCE.to_string());
    }
    check_keys(keys, &["container"], BUILD_FROM).map_err(|unknown| {
        format!("{unknown}; only `build()` takes more, such as `signal` and `timeoutMs`")
    })
}

/// The container that a build's artifacts were made in (`JsBuildOutput`'s
/// `container`).
///
/// The cache only knows that there was one: both are `null` when every
/// artifact came from it. Else they are about the artifacts whose `origin` is
/// `"built"`.
///
/// # TypeScript
///
/// ```typescript
/// if (output.container) {
///   console.log(`Built in a container, PHP ${output.container.php ?? 'not recorded'}`);
/// }
/// ```
#[napi(object, use_nullable = true)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsContainerOrigin {
    /// The PHP in it, such as `"7.4"`: the lowest the plugin supports.
    pub php: Option<String>,
    /// The engine that ran it.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub engine: Option<String>,
}

impl From<ContainerOrigin> for JsContainerOrigin {
    fn from(origin: ContainerOrigin) -> Self {
        Self {
            php: origin.php.map(|php| php.to_string()),
            engine: origin.engine.map(|engine| engine.name().to_string()),
        }
    }
}

/// What it costs to make the image of a container build, in **bytes**: about,
/// and rather too much than too little. Only what is missing is counted.
#[napi(object)]
#[derive(Debug, Clone, PartialEq)]
pub struct JsImageCost {
    /// The engine that makes and keeps it.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub engine: String,
    /// What is downloaded.
    pub download: f64,
    /// The most disk it takes while it is made, with what is kept.
    pub peak: f64,
    /// What the engine keeps on its disk, for later builds.
    pub kept: f64,
}

impl From<&Cost> for JsImageCost {
    fn from(cost: &Cost) -> Self {
        // Some hundred million bytes: exact in a JavaScript number.
        Self {
            engine: cost.engine.name().to_string(),
            download: cost.download as f64,
            peak: cost.peak as f64,
            kept: cost.kept as f64,
        }
    }
}

/// The `Error` a call rejects with when its build cannot run in a container,
/// or does not end well there, and `cleanContainers()` when there is no engine
/// to clean (`ContainerUnavailable`). A build command that fails is none: it rejects
/// with `GenericFailure`, as in a build on the system.
///
/// `message` says what to do, where that is known.
///
/// # TypeScript
///
/// ```typescript
/// try {
///   await apvm.build({ project: 'wp-rocket', gitRef: 'pr:456', outputDir: '/tmp/output', container: true });
/// } catch (err) {
///   if (err.code !== 'ContainerUnavailable') throw err;
///   const { reason, engine } = err as JsContainerError;
///   console.error(`No container (${reason}, ${engine ?? 'no engine'}): ${err.message}`);
/// }
/// ```
#[napi(object, use_nullable = true)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; `core_error_code` and `core_error_props` make it"
)]
pub struct JsContainerError {
    /// `ContainerUnavailable`: there is no engine to build with here.
    /// `ContainerFailed`: anything else.
    #[napi(ts_type = "'ContainerUnavailable' | 'ContainerFailed'")]
    pub code: String,
    /// What went wrong. A later version may add reasons: treat one you do not
    /// know by its `code`.
    ///
    /// With `ContainerUnavailable`:
    /// - `insideContainer`: apvm runs in a container itself
    /// - `noEngine`: neither Docker nor Podman is installed, or not the chosen one
    /// - `notRunning`: it is installed, but fails or does not answer
    /// - `noPermission`: this user may not use Docker
    /// - `notDocker`: `docker` works with another engine than Docker
    /// - `tooOld`: a Podman before 4.0
    ///
    /// With `ContainerFailed`:
    /// - `image`: the image could not be made (download limit, network, …)
    /// - `start`: the container did not start
    /// - `hostMounts`: the engine's own settings give every container something
    ///   of this machine, and the code is not trusted, approved or not
    /// - `diskFull`: the engine's disk is too full
    /// - `died`: the container ended, or a step in it was killed
    /// - `cutOff`: the connection to the engine ended before a step did
    /// - `phpUnknown`: the plugin needs a newer PHP than this version has
    /// - `badResult`: the build left no usable zip
    /// - `notSupported`: the plugin has no container build
    #[napi(
        ts_type = "'insideContainer' | 'noEngine' | 'notRunning' | 'noPermission' | 'notDocker' | 'tooOld' | 'image' | 'start' | 'hostMounts' | 'diskFull' | 'died' | 'cutOff' | 'phpUnknown' | 'badResult' | 'notSupported'"
    )]
    pub reason: String,
    /// The engine it is about; `null` when none was asked yet.
    #[napi(ts_type = "'docker' | 'podman'")]
    pub engine: Option<String>,
}

#[cfg(test)]
mod tests {
    use apvm_core::container::Php;

    use super::*;

    /// The defaults of a config with these fields.
    fn defaults(
        container: Option<bool>,
        engine: Option<&str>,
    ) -> Result<ContainerDefaults, String> {
        ContainerDefaults::of(Some(&ApvmConfig {
            container,
            container_engine: engine.map(str::to_string),
            ..ApvmConfig::default()
        }))
    }

    #[test]
    fn an_instance_builds_on_the_system_unless_told() {
        let nothing = ContainerDefaults::default();
        assert_eq!(ContainerDefaults::of(None), Ok(nothing));
        assert_eq!(defaults(None, None), Ok(nothing));
        assert_eq!(defaults(Some(false), None), Ok(nothing));
        assert_eq!(nothing.request_where(None, || unreachable!()), None);
    }

    #[test]
    fn the_call_decides_then_the_instance_but_inside_a_container() {
        let podman = Some(ContainerRequest::new().engine(Some(Kind::Podman)));
        for (asked, default, inside, is_container) in [
            (None, false, false, false),
            (None, false, true, false),
            (None, true, false, true),
            (None, true, true, false),
            (Some(false), true, false, false),
            (Some(false), true, true, false),
            (Some(true), false, false, true),
            // Refused by the core, never built on the system instead
            (Some(true), false, true, true),
            (Some(true), true, true, true),
        ] {
            let defaults = defaults(Some(default), Some("podman")).unwrap();
            let request = defaults.request_where(asked, || inside);
            let expected = podman.clone().filter(|_| is_container);
            assert_eq!(request, expected, "{asked:?}, {default}, {inside}");
        }
    }

    #[test]
    fn only_the_default_looks_for_a_container_around_apvm() {
        for (asked, default) in [(Some(true), true), (Some(false), true), (None, false)] {
            let defaults = defaults(Some(default), None).unwrap();
            defaults.request_where(asked, || panic!("asked for {asked:?}, {default}"));
        }
    }

    #[test]
    fn an_engine_is_named_exactly() {
        for kind in Kind::ALL {
            let engine = defaults(None, Some(kind.name())).unwrap().engine;
            assert_eq!(engine, Some(kind));
        }
        for wrong in ["", "Docker", " podman", "nerdctl"] {
            assert_eq!(defaults(None, Some(wrong)), Err(WRONG_ENGINE.to_string()));
            // Also when nothing asks for a container yet
            assert!(defaults(Some(false), Some(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_positional_build_takes_container_and_says_where_the_rest_belongs() {
        let check = |keys: &[&str]| {
            let keys: Vec<_> = keys.iter().map(ToString::to_string).collect();
            check_build_from_keys(&keys)
        };
        assert_eq!(check(&[]), Ok(()));
        assert_eq!(check(&["container"]), Ok(()));
        for wrong in ["contaner", "signal", "Container", ""] {
            assert_eq!(
                check(&["container", wrong]),
                Err(format!(
                    "buildFrom…() options: unknown option `{wrong}` (expected container); only \
                     `build()` takes more, such as `signal` and `timeoutMs`"
                ))
            );
        }
        let engine = check(&["contaner", "containerEngine"]);
        assert_eq!(engine, Err(ENGINE_OF_INSTANCE.to_string()));
    }

    #[test]
    fn an_origin_names_what_is_known() {
        let built = ContainerOrigin {
            php: Some(Php::V8_1),
            engine: Some(Kind::Podman),
        };
        let expected = JsContainerOrigin {
            php: Some("8.1".to_string()),
            engine: Some("podman".to_string()),
        };
        assert_eq!(JsContainerOrigin::from(built), expected);
        let cached = JsContainerOrigin::from(ContainerOrigin::default());
        assert_eq!((cached.php, cached.engine), (None, None));
    }
}
