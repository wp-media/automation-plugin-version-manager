//! A build whose commands run in a container ([`InContainer`]).
//!
//! ```text
//! here          PHP ─▶ sources ─┐                                ┌─▶ zips checked
//! the engine                    └▶ image ─▶ container ─▶ steps ──┘
//! ```
//!
//! The checkout, the token, licenses, the cache and the delivery stay on this
//! machine. Into the container go the packed sources and the builder's commands,
//! out of it come the zips. What runs there may be hostile, so all that comes
//! back is a claim: messages are escaped, zips are checked before anybody uses
//! them. Podman's own settings may put something of this machine beside it: then
//! code of others does not get in ([`InContainer::copy_in`]).
//!
//! What can fail without an engine comes first, and so do the sources: the
//! container ends when they do not come within 10 minutes, and making an image
//! can take longer. A plugin's private libraries ([`libraries`]) are fetched
//! once an engine is there, and packed with the sources: then these come after
//! the engine, still before the image.
//!
//! Dropped at any moment, it leaves nothing: the container ends with its
//! [`Container`], everything else is in the build's workspace.

mod libraries;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;

use apvm_container::image::Image;
use apvm_container::run::{Container, Ended, Limits, Unlimited};
use apvm_container::shown::{Shown, output};
use apvm_container::{Engine, Error as Failure, Kind, Php};
use apvm_sites::ops::staging;
use apvm_sites::package::{MAX_PACKAGE_BYTES, PackageWarning};
use apvm_sites::{PluginHints, PluginPackage};

use self::libraries::Archive;
use super::context::BuildContext;
use super::fs::naming;
use super::php::{PhpVersion, lowest_php};
use super::plugins::{Builder, ContainerArtifact};
use super::progress::{BuildEvent, BuildPhase, BuildStep};
use super::result::ProducedArtifact;
use super::runner::{BuildRunner, Captured, OUTPUT_LIMIT, command_failed};
use super::sources::pack;
use crate::commands::container::ContainerOrigin;
use crate::commands::deadline::{step, within};
use crate::commands::trust::CREDENTIAL_ENV_VARS;
use crate::error::{Error, Result};

/// The PHP for a plugin that does not say which one it needs: the oldest, so
/// that the zip works on the most sites.
const PHP_IF_UNKNOWN: Php = Php::V7_4;

/// The folder in the container that the sources are unpacked in
/// ([`Container::put`]).
const WORK: &str = "/work";

/// A build in a container: what is built, and how.
pub(crate) struct InContainer<'a> {
    /// The checkout, the reporter, the step limit and what no error may show.
    pub(crate) runner: &'a BuildRunner<'a>,
    /// The plugin's builder.
    pub(crate) builder: &'a dyn Builder,
    /// The plugin's name, for messages.
    pub(crate) plugin: &'a str,
    /// The version to build.
    pub(crate) version: &'a str,
    /// The variants to build (empty: a single-output builder's one output).
    pub(crate) variants: &'a [&'a str],
    /// The engine the user chose; `None`: the first that can be used.
    pub(crate) wanted: Option<Kind>,
    /// The time limit of the whole build, which the container outlives by a
    /// minute at most, whatever happens to apvm.
    pub(crate) limit: Option<Duration>,
    /// Whether the code is not trusted, approved or not. It then gets into no
    /// container that has something of this machine, and [`Error::Container`]
    /// sends nobody to a build on the system.
    pub(crate) untrusted: bool,
    /// apvm's GitHub token, for the plugin's private libraries only. It never
    /// gets into the container.
    pub(crate) token: Option<&'a str>,
}

impl InContainer<'_> {
    /// Build.
    ///
    /// # Returns
    ///
    /// The zips, checked, in a folder of their own in the build's workspace, and
    /// what they were built with.
    ///
    /// # Errors
    ///
    /// - [`Error::Container`] when there is no container build of the plugin or
    ///   for its PHP, no usable engine, code of others beside something of this
    ///   machine, or it ends without usable zips
    /// - [`Error::Build`] when `composer.lock` does not name the archives of the
    ///   private libraries, when one of these, or the commit of it that the
    ///   plugin wants, cannot be fetched, or when a command fails, with its
    ///   messages
    /// - [`Error::BuildTimedOut`] when a step reaches its limit
    /// - what packing the sources can end with ([`pack`])
    pub(crate) async fn run(&self) -> Result<(Vec<ProducedArtifact>, ContainerOrigin)> {
        self.builder.validate_variants(self.variants)?;
        let context = context_in_container(self.runner.context.repo_dir());
        let expected = self.expected(&context)?;
        let php = self.php()?;
        let archives = self.archives()?;
        let has_libraries = !self.builder.private_libraries().is_empty();
        let packed = match has_libraries {
            true => None,
            false => Some(self.sources(None).await?),
        };

        let engine = Engine::find(self.wanted, &CREDENTIAL_ENV_VARS).await;
        let engine = engine.map_err(|e| self.refused(e))?;
        self.start_phase(BuildPhase::PrepareContainer, preparing(&engine, php));
        let sources = match packed {
            Some(sources) => sources,
            None => self.sources_with_libraries(&archives).await?,
        };
        let mut container = self.container(&engine, php).await?;
        let built = self
            .build_in(&mut container, sources, &context, &expected)
            .await;
        // Also after a failure, so that it is gone when that is told
        container.finish().await;
        let zips = built?;

        let check = self.check(engine.kind(), &zips);
        self.limited(step::CHECK_ZIPS, check).await?;
        self.end_phase(BuildPhase::CollectArtifacts);
        self.runner.succeeded(&zips);
        let origin = ContainerOrigin {
            php: Some(php),
            engine: Some(engine.kind()),
        };
        Ok((zips, origin))
    }

    /// The zips the plugin's container build is to leave.
    ///
    /// # Arguments
    ///
    /// * `context` - The paths in the container
    ///
    /// # Errors
    ///
    /// [`Failure::NotSupported`] when the plugin has no such build, or one that
    /// cannot work here: it names no zip, or wants a subdirectory.
    fn expected(&self, context: &BuildContext) -> Result<Vec<ContainerArtifact>> {
        let builder = self.builder;
        let zips = builder.container_artifacts(context, self.version, self.variants);
        if has_container_build(builder) && !zips.is_empty() {
            return Ok(zips);
        }
        Err(self.refused(Failure::NotSupported {
            plugin: Shown::line(self.plugin),
        }))
    }

    /// The lowest PHP the checked-out plugin supports, among those there are
    /// images for. Warns when the plugin does not tell.
    ///
    /// # Errors
    ///
    /// [`Failure::PhpUnknown`] when it needs a newer one than all of them.
    fn php(&self) -> Result<Php> {
        let lowest = lowest_php(self.builder, self.runner.context.repo_dir());
        if lowest.is_none() {
            let text = unknown_php_text(self.plugin, self.builder.main_file());
            self.runner.reporter.report(&BuildEvent::Warning(text));
        }
        php_for(self.plugin, lowest).map_err(|e| self.refused(e))
    }

    /// The archives of the plugin's private libraries that its `composer.lock`
    /// names ([`libraries::named_by`]). A plugin without any needs no such file.
    fn archives(&self) -> Result<Vec<Archive<'static>>> {
        let libraries = self.builder.private_libraries();
        if libraries.is_empty() {
            return Ok(Vec::new());
        }
        libraries::named_by(libraries, self.plugin, self.runner.context.repo_dir())
    }

    /// The checkout as a tar ([`pack`]).
    ///
    /// # Arguments
    ///
    /// * `extra` - A folder whose content goes beside it
    async fn sources(&self, extra: Option<&Path>) -> Result<File> {
        let context = &self.runner.context;
        let packed = pack(context.repo_dir(), extra, context.workspace_dir());
        within(self.runner.step_limit, Some(step::PACK), packed).await
    }

    /// The checkout and the plugin's private libraries as a tar. Fetches them,
    /// after a warning if the code that gets them is not trusted. They are gone
    /// from the disk, but for the tar, when this ends.
    ///
    /// # Arguments
    ///
    /// * `archives` - The archives of them that Composer is to install
    async fn sources_with_libraries(&self, archives: &[Archive<'_>]) -> Result<File> {
        let libraries = self.builder.private_libraries();
        let reporter = self.runner.reporter;
        if self.untrusted {
            let text = gets_libraries_text(self.plugin, libraries.len());
            reporter.report(&BuildEvent::Warning(text));
        }
        let repos: Vec<_> = libraries.iter().map(|library| library.repo).collect();
        let step = BuildStep::new(step::FETCH_LIBRARIES, repos.join(", "));
        reporter.report(&BuildEvent::StepStarted { step: step.clone() });
        let context = &self.runner.context;
        let fetched = libraries::prepare(
            libraries,
            archives,
            self.plugin,
            self.untrusted,
            self.token,
            context.workspace_dir(),
        );
        let limit = self.runner.step_limit;
        let fetched = within(limit, Some(step::FETCH_LIBRARIES), fetched).await?;
        reporter.report(&BuildEvent::StepCompleted { step });
        self.sources(Some(fetched.path())).await
    }

    /// The container to build in, started.
    ///
    /// The clean-up of old images comes before it: after the build it could
    /// take the rest of the build's time, and with it a finished zip.
    ///
    /// Somebody may remove the image just before the start (`apvm container
    /// clean`, another clean-up). Then it is made once more, never twice.
    ///
    /// Warns when it has no limit of what the build uses up.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `php` - The PHP of its image
    async fn container(&self, engine: &Engine, php: Php) -> Result<Container> {
        let limits = Limits::of(self.limit);
        let image = self.image(engine, php).await?;
        engine.remove_old_images().await;
        let started = match engine.start(image.name(), limits).await {
            Err(error) if error.is_missing_image() => {
                let image = self.image(engine, php).await?;
                engine.start(image.name(), limits).await
            }
            started => started,
        };
        let container = started.map_err(|e| self.refused(e))?;
        let unlimited = container.unlimited();
        if !unlimited.is_none() {
            let text = unlimited_text(engine.kind(), unlimited, self.untrusted);
            self.runner.reporter.report(&BuildEvent::Warning(text));
        }
        Ok(container)
    }

    /// The image to build in. One that is missing is made, after its cost was
    /// reported.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine
    /// * `php` - The PHP of the image
    async fn image(&self, engine: &Engine, php: Php) -> Result<Image> {
        let missing = engine.missing(php).await.map_err(|e| self.refused(e))?;
        let making = self.limited(step::MAKE_IMAGE, engine.image(php));
        let Some(cost) = missing else {
            // Only gives its name
            return making.await;
        };
        let reporter = self.runner.reporter;
        reporter.report(&BuildEvent::ContainerImage(cost));
        let step = BuildStep::new(step::MAKE_IMAGE, format!("{}, PHP {php}", engine.kind()));
        reporter.report(&BuildEvent::StepStarted { step: step.clone() });
        let image = making.await?;
        reporter.report(&BuildEvent::StepCompleted { step });
        Ok(image)
    }

    /// Everything that happens while the container runs.
    ///
    /// # Arguments
    ///
    /// * `container` - The container
    /// * `sources` - The tar of the checkout
    /// * `context` - The paths in the container
    /// * `expected` - The zips the commands leave
    ///
    /// # Returns
    ///
    /// The zips on this machine, not checked yet.
    async fn build_in(
        &self,
        container: &mut Container,
        sources: File,
        context: &BuildContext,
        expected: &[ContainerArtifact],
    ) -> Result<Vec<ProducedArtifact>> {
        self.copy_in(container, sources).await?;
        self.end_phase(BuildPhase::PrepareContainer);

        self.start_phase(BuildPhase::Build, "Running build commands".into());
        let dir = context.repo_dir().display().to_string();
        let commands = self
            .builder
            .container_commands(context, self.version, self.variants);
        for step in commands {
            let reporter = self.runner.reporter;
            reporter.report(&BuildEvent::StepStarted { step: step.clone() });
            self.run_step(container, &dir, &step).await?;
            reporter.report(&BuildEvent::StepCompleted { step });
        }
        self.end_phase(BuildPhase::Build);

        self.start_phase(
            BuildPhase::CollectArtifacts,
            "Collecting build artifacts".into(),
        );
        let fetched = self.fetch(container, expected);
        within(self.runner.step_limit, Some(step::COPY_OUT), fetched).await
    }

    /// Let the sources into the container: the one way they get there, so that
    /// none of others get in beside something of this machine. No approval
    /// changes that, as it was given to code that cannot read any of it.
    ///
    /// # Arguments
    ///
    /// * `container` - The container, still without any code
    /// * `sources` - The tar of the checkout
    ///
    /// # Errors
    ///
    /// [`Failure::HostMounts`] for code that is not trusted when the engine's
    /// settings added something ([`Container::added_mounts`]);
    /// [`Failure::Start`] when it cannot be copied in.
    async fn copy_in(&self, container: &mut Container, sources: File) -> Result<()> {
        let added = container.added_mounts();
        if self.untrusted && !added.is_empty() {
            return Err(self.refused(Failure::HostMounts {
                engine: container.engine(),
                paths: added.to_vec(),
            }));
        }
        self.limited(step::COPY_IN, container.put(sources)).await
    }

    /// Run a command of the builder in the container, within the step limit.
    ///
    /// # Arguments
    ///
    /// * `container` - The container; after [`Error::BuildTimedOut`] the
    ///   command still runs in it, so it must not be used any more
    /// * `dir` - The folder in the container it runs in
    /// * `step` - The command and its name
    ///
    /// # Errors
    ///
    /// [`Error::Container`] when the container's end, its memory limit or the
    /// connection to the engine is to blame, else [`Error::Build`] with the
    /// command's messages, escaped.
    async fn run_step(&self, container: &mut Container, dir: &str, step: &BuildStep) -> Result<()> {
        tracing::debug!("Running in the container: {}", step.command);
        let exec = container.exec(dir, &step.command, OUTPUT_LIMIT);
        let exec = async { Ok(exec.await?) };
        let ran = within(self.runner.step_limit, Some(&step.label), exec).await?;
        let ended = ran.ended;
        if ended == Ended::Done {
            return Ok(());
        }
        if let Some(error) = container.failure(&step.label, ended).await {
            return Err(self.refused(error));
        }
        let ran = Captured::from(ran);
        // First the credentials: escaped, they would not be found
        let said = output(&self.runner.stderr_of(&ran));
        Err(command_failed(&step.command, &ran.output, &said))
    }

    /// Copy the zips out of the container, into a new folder of the workspace.
    ///
    /// # Arguments
    ///
    /// * `container` - The container
    /// * `expected` - Where they are
    ///
    /// # Errors
    ///
    /// [`Error::Container`] when one is not there or too large; [`Error::Io`]
    /// when it cannot be written.
    async fn fetch(
        &self,
        container: &mut Container,
        expected: &[ContainerArtifact],
    ) -> Result<Vec<ProducedArtifact>> {
        let folder = new_folder(self.runner.context.workspace_dir())?;
        let mut zips = Vec::with_capacity(expected.len());
        for ContainerArtifact {
            variant_id,
            dir,
            glob,
        } in expected
        {
            let name = container.find(dir, glob).await;
            let name = name.map_err(|e| self.refused(e))?;
            let path = folder.join(&name);
            let file = File::create_new(&path)
                .map_err(|error| naming("Failed to create", &path, &error))?;
            let from = format!("{dir}/{name}");
            let size = container.get(&from, file, MAX_PACKAGE_BYTES).await;
            let size = size.map_err(|e| self.refused(e))?;
            zips.push(ProducedArtifact::new(variant_id.clone(), path, name, size));
        }
        Ok(zips)
    }

    /// Check the zips as the inspection before an install does: the scripts
    /// may have put anything into them.
    ///
    /// # Arguments
    ///
    /// * `engine` - The engine, for the error
    /// * `zips` - The zips on this machine
    ///
    /// # Errors
    ///
    /// [`Failure::BadResult`], naming the first bad one and what is wrong.
    async fn check(&self, engine: Kind, zips: &[ProducedArtifact]) -> apvm_container::Result<()> {
        for zip in zips {
            let slug = self.builder.plugin_slug(zip.variant_id.as_deref());
            let inspected = staging::inspect(zip.path.clone(), PluginHints::default()).await;
            let wrong = match inspected {
                Ok(package) => defect(&package, slug),
                Err(apvm_sites::Error::PackageInvalid { defect, .. }) => Some(defect.to_string()),
                Err(other) => Some(format!("cannot be checked: {other}")),
            };
            if let Some(wrong) = wrong {
                return Err(Failure::BadResult {
                    engine,
                    why: Shown::line(&format!("{} {wrong}", zip.filename)),
                });
            }
        }
        Ok(())
    }

    /// Run a step of apvm's own within the step limit.
    ///
    /// # Arguments
    ///
    /// * `step` - Its name, for the error
    /// * `work` - The step
    async fn limited<T>(
        &self,
        step: &str,
        work: impl Future<Output = apvm_container::Result<T>>,
    ) -> Result<T> {
        let work = async { work.await.map_err(|e| self.refused(e)) };
        within(self.runner.step_limit, Some(step), work).await
    }

    /// `error` as one of this build.
    fn refused(&self, error: Failure) -> Error {
        Error::Container {
            error: Box::new(error),
            untrusted: self.untrusted,
        }
    }

    /// Report that a phase starts.
    fn start_phase(&self, phase: BuildPhase, message: String) {
        let event = BuildEvent::PhaseStarted { phase, message };
        self.runner.reporter.report(&event);
    }

    /// Report that a phase is complete.
    fn end_phase(&self, phase: BuildPhase) {
        let event = BuildEvent::PhaseCompleted { phase };
        self.runner.reporter.report(&event);
    }
}

/// Whether a plugin has a container build that can work here: one that wants a
/// subdirectory cannot.
///
/// # Arguments
///
/// * `builder` - The plugin's builder
pub(crate) fn has_container_build(builder: &dyn Builder) -> bool {
    builder.supports_container() && builder.build_subdirectory().is_none()
}

/// The paths of a checkout in the container: `/work/<its name>`, and `/work`
/// around it. Never a path of this machine.
///
/// # Arguments
///
/// * `checkout` - The checkout on this machine
fn context_in_container(checkout: &Path) -> BuildContext {
    let name = checkout.file_name().unwrap_or_default().to_string_lossy();
    BuildContext::new(format!("{WORK}/{name}").into(), WORK.into())
}

/// The PHP to build with.
///
/// # Arguments
///
/// * `plugin` - The plugin's name, for the error
/// * `lowest` - The lowest one it supports; `None` if it does not tell
///
/// # Errors
///
/// [`Failure::PhpUnknown`].
fn php_for(plugin: &str, lowest: Option<PhpVersion>) -> apvm_container::Result<Php> {
    let Some(PhpVersion { major, minor }) = lowest else {
        return Ok(PHP_IF_UNKNOWN);
    };
    Php::at_least(major, minor).ok_or_else(|| Failure::PhpUnknown {
        plugin: Shown::line(plugin),
        needs: (major, minor),
    })
}

/// The warning for a plugin that does not say which PHP it needs.
///
/// # Arguments
///
/// * `plugin` - The plugin's name
/// * `main_file` - Its main file, if its builder names one
fn unknown_php_text(plugin: &str, main_file: Option<&str>) -> String {
    let file = main_file.unwrap_or("its main file");
    format!(
        "{plugin} does not say which PHP it needs (no usable 'Requires PHP' in {file}): building \
         with PHP {PHP_IF_UNKNOWN}, the oldest a container can have"
    )
}

/// The warning before code that is not trusted gets the plugin's private
/// libraries.
///
/// # Arguments
///
/// * `plugin` - The plugin's name
/// * `count` - How many there are
fn gets_libraries_text(plugin: &str, count: usize) -> String {
    format!(
        "This code gets the {count} private libraries {plugin} needs, with their history, and \
         could send them out."
    )
}

/// The warning when the engine cannot limit what a build uses up.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `unlimited` - What has no limit
/// * `untrusted` - Whether the code is not trusted
fn unlimited_text(engine: Kind, unlimited: Unlimited, untrusted: bool) -> String {
    let who = if untrusted {
        "This code could use up all of that machine's, by mistake or on purpose"
    } else {
        "A build step that runs wild can use up all of that machine's"
    };
    format!(
        "{engine} cannot limit {unlimited} of a build where it runs its containers (it has no \
         control groups for that). {who}."
    )
}

/// The message of the phase that prepares the container.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `php` - The PHP
fn preparing(engine: &Engine, php: Php) -> String {
    let context = engine.context().map(Shown::as_str);
    let address = engine.address().map(Shown::as_str);
    let place = place(engine.kind(), context, address, engine.is_elsewhere());
    format!("Preparing the container ({place}, PHP {php})")
}

/// Where the container runs, as far as it is known. The sources go there, so
/// another machine must not go unsaid.
///
/// # Arguments
///
/// * `kind` - The engine
/// * `context` - Its context, unless that is the default one
/// * `address` - Where it listens, without a user
/// * `is_elsewhere` - Whether that is, or may be, another machine
fn place(kind: Kind, context: Option<&str>, address: Option<&str>, is_elsewhere: bool) -> String {
    match (context, address) {
        (Some(context), _) => format!("{kind}, context {context}"),
        _ if !is_elsewhere => kind.to_string(),
        (None, Some(address)) => format!("{kind} at {address}"),
        (None, None) => format!("{kind}, remote, address unknown"),
    }
}

/// A new folder in the workspace, which goes with it. A builder's zips keep
/// their names, so they need one where nothing else is.
///
/// # Arguments
///
/// * `workspace` - The build's workspace
///
/// # Errors
///
/// [`Error::Io`], naming the workspace.
fn new_folder(workspace: &Path) -> Result<PathBuf> {
    let folder = tempfile::Builder::new()
        .prefix("zips-")
        .tempdir_in(workspace)
        .map_err(|error| naming("Failed to create a folder in", workspace, &error))?;
    Ok(folder.keep())
}

/// What is wrong with a zip that a site would take. No build of a plugin makes
/// such a one, but a script can.
///
/// # Arguments
///
/// * `package` - The inspected zip
/// * `slug` - The folder it is to unpack to, if its builder tells
///
/// # Returns
///
/// The end of a sentence that starts with its name; `None` if nothing is.
fn defect(package: &PluginPackage, slug: Option<&str>) -> Option<String> {
    let links = package.warnings().iter().find_map(|warning| match warning {
        PackageWarning::Symlinks { entries } => entries.first(),
        _ => None,
    });
    if let Some(link) = links {
        return Some(format!("holds a symbolic link: {link}"));
    }
    let wanted = slug.filter(|slug| *slug != package.slug())?;
    Some(format!(
        "unpacks to '{}', not to '{wanted}'",
        package.slug()
    ))
}

#[cfg(all(test, unix))]
mod real_tests;
#[cfg(all(test, unix))]
pub(crate) mod tests;
