//! Licensed builds ([`BuildRequest::license`]): the plugin is built, or taken
//! from the cache, without its license, into a private folder ([`Stage`]).
//! Only the copy that goes to the output directory gets the license's file.
//!
//! So nothing before [`Stage::deliver`] can leak the key: the code that
//! builds and caches never receives it. And an unlicensed zip never reaches
//! the output directory: it gets a complete licensed one, or nothing.

use std::io;
use std::path::{Path, PathBuf};

use apvm_sites::ops::staging;
use apvm_sites::{PluginHints, PluginPackage};
use tempfile::TempDir;

use super::build::{BuildOutput, BuildRequest};
use crate::build::ProducedArtifact;
use crate::build::fs::{create_output_dir, private_temp_dir, real_path};
use crate::build::progress::{BuildEvent, BuildStep, ProgressReporter};
use crate::error::{Error, Result};
use crate::license::embed::embed;
use crate::license::names::licensed_name;
use crate::license::{License, LicenseFile};

#[cfg(test)]
mod tests;

/// How the name of a [`Stage`]'s folder starts.
pub(super) const PREFIX: &str = "apvm-license-";

/// Refuse a warm: it delivers nothing that could carry a license. A
/// [`WarmRequest`](super::WarmRequest) can't ask for one; kept total.
///
/// # Errors
///
/// [`Error::Cache`] when `warm_cache` is set.
pub(super) fn refuse_warm(warm_cache: bool) -> Result<()> {
    if warm_cache {
        return Err(Error::Cache(
            "a license goes only into a delivered zip, and warming the cache delivers none".into(),
        ));
    }
    Ok(())
}

/// Whether `dir` is the cache directory or in it, where no licensed zip may
/// go: it could lie in the folder of a cached build, where
/// `ArtifactStore::repair` would take it for the build and later builds would
/// get it, key included.
///
/// Compared are the real paths ([`real_path`]), whether the folders exist or
/// not, and whether the cache is on or not: it can be turned on later.
///
/// # Arguments
///
/// * `dir` - Where a licensed zip is to go
/// * `cache_dir` - The cache directory of the configuration
fn is_in_cache(dir: &Path, cache_dir: &Path) -> bool {
    real_path(dir).starts_with(real_path(cache_dir))
}

/// `path` as shown in a message: control characters escaped.
fn shown(path: &Path) -> String {
    apvm_sites::printable(&path.to_string_lossy())
}

/// Refuse to deliver a licensed zip into the cache ([`is_in_cache`]).
///
/// # Arguments
///
/// * `output_dir` - Where the zip is to go
/// * `cache_dir` - The cache directory of the configuration
///
/// # Errors
///
/// [`Error::Cache`], naming both, when `output_dir` is `cache_dir` or in it.
fn refuse_in_cache(output_dir: &Path, cache_dir: &Path) -> Result<()> {
    if !is_in_cache(output_dir, cache_dir) {
        return Ok(());
    }
    Err(Error::Cache(format!(
        "a zip with a license must not get into the cache: the output directory '{}' is in the \
         cache directory '{}'; choose another output directory",
        shown(output_dir),
        shown(cache_dir)
    )))
}

/// The variable that says where the system's temporary directory is.
/// Windows asks `TMP` before `TEMP`.
const TEMP_DIR_VAR: &str = if cfg!(windows) { "TMP" } else { "TMPDIR" };

/// Refuse a licensed install whose private package folder, in the system's
/// temporary directory, would lie in the cache ([`is_in_cache`]). The build
/// refuses it too, but only once the sites were planned, and an install has
/// no output directory to change.
///
/// # Arguments
///
/// * `temp_dir` - The system's temporary directory
/// * `cache_dir` - The cache directory of the configuration
///
/// # Errors
///
/// [`Error::Config`], naming both and the variables that move them.
pub(crate) fn refuse_install_in_cache(temp_dir: &Path, cache_dir: &Path) -> Result<()> {
    if !is_in_cache(temp_dir, cache_dir) {
        return Ok(());
    }
    Err(Error::Config(format!(
        "a zip with a license must not get into the cache: an install keeps it in the temporary \
         directory '{}', which is in the cache directory '{}'; set APVM_CACHE_DIR or \
         {TEMP_DIR_VAR} to a directory elsewhere",
        shown(temp_dir),
        shown(cache_dir)
    )))
}

/// Where a licensed build puts its zip before the license is in it: a folder
/// only its owner can enter (Unix), removed when this is dropped. It never
/// holds a key.
pub(super) struct Stage {
    /// The folder; held for its removal.
    _dir: TempDir,
    /// The output directory the caller asked for.
    output_dir: PathBuf,
    /// The cache directory, where no licensed zip may go.
    cache_dir: PathBuf,
}

impl Stage {
    /// Create the folder and make it `request`'s output directory, keeping
    /// the caller's for [`Self::deliver`].
    ///
    /// # Arguments
    ///
    /// * `request` - The build to come; unchanged on an error
    /// * `cache_dir` - The cache directory of the configuration
    ///
    /// # Errors
    ///
    /// [`Error::Cache`] when the caller's directory is in the cache;
    /// [`Error::Io`] when the folder cannot be created.
    pub(super) fn replacing_output_of(
        request: &mut BuildRequest,
        cache_dir: &Path,
    ) -> Result<Self> {
        refuse_in_cache(&request.output_dir, cache_dir)?;
        let dir = private_temp_dir(PREFIX)?;
        let output_dir = std::mem::replace(&mut request.output_dir, dir.path().to_path_buf());
        Ok(Self {
            _dir: dir,
            output_dir,
            cache_dir: cache_dir.to_path_buf(),
        })
    }

    /// Inspect the zip that was built into the stage, as
    /// [`embed`] needs it. The last thing a licensed build waits for.
    ///
    /// # Arguments
    ///
    /// * `output` - The finished build
    /// * `hints` - The registry's plugin hints
    ///
    /// # Errors
    ///
    /// [`Error::Build`] unless there is exactly one zip: with several, a
    /// failure could leave some of them delivered. [`Error::Sites`] for one
    /// that is no plugin package, naming the file but not the stage.
    pub(super) async fn inspect(
        &self,
        output: &BuildOutput,
        hints: PluginHints,
    ) -> Result<PluginPackage> {
        let built = only_artifact(output)?;
        let inspected = staging::inspect(built.path.clone(), hints).await;
        Ok(inspected.map_err(|error| naming_file(error, &built.filename))?)
    }

    /// Write the licensed copy of the built zip to the output directory, tell
    /// it, and make `output` describe it. Not async, so that nothing can be
    /// awaited once it is delivered.
    ///
    /// # Arguments
    ///
    /// * `output` - The finished build; unchanged on an error
    /// * `package` - Its zip, as [`Self::inspect`] returned it
    /// * `license` - The license, for its name
    /// * `file` - The license's file, which holds the key
    /// * `reporter` - Gets the step and then [`BuildEvent::BuildSucceeded`]
    ///
    /// # Errors
    ///
    /// [`Error::Build`], naming the output directory or the zip in it, or
    /// [`Error::Cache`] when that directory has become one of the cache; no
    /// new file is left there.
    pub(super) fn deliver(
        self,
        output: &mut BuildOutput,
        package: &PluginPackage,
        license: &License,
        file: &LicenseFile,
        reporter: &dyn ProgressReporter,
    ) -> Result<()> {
        let built = only_artifact(output)?;
        let filename = licensed_name(&built.filename, license.name());
        let path = self.output_dir.join(&filename);
        create_output_dir(&self.output_dir)
            .map_err(|error: io::Error| Error::Build(error.to_string()))?;
        // Again: a build takes minutes, and now the directory exists.
        refuse_in_cache(&self.output_dir, &self.cache_dir)?;
        let size = embed(package.path(), package.slug(), file, &path)?;

        let licensed =
            ProducedArtifact::new(built.variant_id.clone(), path.clone(), filename, size)
                // Still where the plugin came from: the cache, or a build.
                .with_origin(built.origin);
        output.result.artifacts = vec![licensed];
        output.result.build_dir = self.output_dir;
        output.license = Some(license.name().to_string());

        let label = format!("Added license '{}'", license.name());
        reporter.report(&BuildEvent::StepCompleted {
            step: BuildStep::new(label, file.name),
        });
        reporter.report(&BuildEvent::BuildSucceeded {
            artifacts: vec![path],
        });
        Ok(())
    }
}

/// The one artifact of `output`.
///
/// # Errors
///
/// [`Error::Build`] when there is none or more than one.
fn only_artifact(output: &BuildOutput) -> Result<&ProducedArtifact> {
    let artifacts = &output.result.artifacts;
    let [artifact] = &artifacts[..] else {
        return Err(Error::Build(format!(
            "a license goes into exactly one zip, but the build made {}",
            artifacts.len()
        )));
    };
    Ok(artifact)
}

/// `error` of an inspection, naming the zip by its `filename` alone: its
/// folder is temporary and gone when the error is read.
fn naming_file(error: apvm_sites::Error, filename: &str) -> apvm_sites::Error {
    match error {
        apvm_sites::Error::PackageInvalid { defect, .. } => apvm_sites::Error::PackageInvalid {
            path: filename.to_string(),
            defect,
        },
        other => other,
    }
}

/// Passes on what a build reports, but not that it succeeded: its zip is
/// still in the [`Stage`], without the license. [`Stage::deliver`] reports
/// the success.
pub(super) struct HoldSuccess<'a>(pub(super) &'a dyn ProgressReporter);

impl ProgressReporter for HoldSuccess<'_> {
    fn report(&self, event: &BuildEvent) {
        if !matches!(event, BuildEvent::BuildSucceeded { .. }) {
            self.0.report(event);
        }
    }
}
