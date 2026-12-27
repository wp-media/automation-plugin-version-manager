//! Licensed builds ([`BuildRequest::license`]): the plugin is built, or taken
//! from the cache, without its license, into a private folder ([`Stage`]).
//! Only the copy that goes to the output directory gets the license's file.
//!
//! So nothing before [`Stage::deliver`] can leak the key: the code that
//! builds and caches never receives it. And an unlicensed zip never reaches
//! the output directory: it gets a complete licensed one, or nothing.

use std::io;
use std::path::PathBuf;

use apvm_sites::ops::staging;
use apvm_sites::{PluginHints, PluginPackage};
use tempfile::TempDir;

use super::build::{BuildOutput, BuildRequest};
use crate::build::ProducedArtifact;
use crate::build::fs::{create_output_dir, private_temp_dir};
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

/// Where a licensed build puts its zip before the license is in it: a folder
/// only its owner can enter (Unix), removed when this is dropped. It never
/// holds a key.
pub(super) struct Stage {
    /// The folder; held for its removal.
    _dir: TempDir,
    /// The output directory the caller asked for.
    output_dir: PathBuf,
}

impl Stage {
    /// Create the folder and make it `request`'s output directory, keeping
    /// the caller's for [`Self::deliver`].
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the folder cannot be created; `request` is
    /// unchanged then.
    pub(super) fn replacing_output_of(request: &mut BuildRequest) -> Result<Self> {
        let dir = private_temp_dir(PREFIX)?;
        let output_dir = std::mem::replace(&mut request.output_dir, dir.path().to_path_buf());
        Ok(Self {
            _dir: dir,
            output_dir,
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
    /// [`Error::Build`], naming the output directory or the zip in it; no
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
