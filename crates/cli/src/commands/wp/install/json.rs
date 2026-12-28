//! What only the `--json` documents of `apvm wp install` hold: the
//! `packages` it installs, the `source` of its build (what was asked for)
//! and the `build` itself, once it finished.
//!
//! Slugs, versions and paths are raw, as JSON escapes them.

use std::path::Path;

use apvm_core::projects::ProjectRegistry;
use apvm_core::{BuildOutput, BuildPackageRequest, ContainerRequest, ContainerUse};
use apvm_sites::ops::model::{OperationRequest, PackageSource};
use apvm_sites::{Error, PluginPackage, VariantDetection};
use serde::Serialize;

use super::build::local_origin;
use crate::commands::build::json::{Built, Local};
use crate::commands::inventory::{Failure, Note};

/// What an engine that builds tells of its build, for the run's document.
/// Empty for a run without one.
#[derive(Debug, Default)]
pub struct BuildRecord {
    /// What was asked for.
    pub source: Option<Source>,
    /// What the build told that no field holds, also when it failed.
    pub notices: Vec<Note>,
    /// What it made, once it finished: also when the run then went no
    /// further (declined, refused).
    pub finished: Option<Finished>,
}

/// A build that finished.
#[derive(Debug)]
pub struct Finished {
    /// The build. Its artifacts have no path: they are temporary.
    pub build: Built,
    /// Its zips, one per declared source, in that order.
    zips: Vec<BuiltZip>,
}

/// What [`Package`] shows of a zip that was built.
#[derive(Debug)]
struct BuiltZip {
    /// Its `Version` header, if any.
    version: Option<String>,
    /// Its file name.
    file: Option<String>,
}

impl Finished {
    /// The record of a build of `plugin`.
    ///
    /// # Arguments
    ///
    /// * `plugin` - The plugin
    /// * `output` - What the build reported
    /// * `packages` - Its zips, one per declared source, in that order
    pub fn new(plugin: &str, output: &BuildOutput, packages: &[PluginPackage]) -> Self {
        let zips = packages.iter().map(|package| BuiltZip {
            version: package.headers().version.clone(),
            file: file_name(package.path()),
        });
        Self {
            build: Built::new(plugin, output, |_| false),
            zips: zips.collect(),
        }
    }
}

/// The name of the file at `path`, always as text.
///
/// # Arguments
///
/// * `path` - A built zip, whose directory is temporary
fn file_name(path: &Path) -> Option<String> {
    let name = path.file_name()?;
    Some(name.to_string_lossy().into_owned())
}

/// `failure` of a build, naming a zip it made that is no plugin package by
/// its name only: its directory was temporary, and is already removed.
///
/// # Arguments
///
/// * `failure` - Why there are no packages
pub fn without_directory(failure: Failure) -> Failure {
    match failure {
        Failure::Sites(Error::PackageInvalid { path, defect }) => {
            let path = file_name(Path::new(&path)).unwrap_or(path);
            Failure::Sites(Error::PackageInvalid { path, defect })
        }
        other => other,
    }
}

/// The fields of an install's plan and result, after those of any
/// lifecycle command.
#[derive(Debug, Serialize)]
pub struct InstallFields<'a> {
    /// The plugins installed, in the order given (a build's last).
    packages: Vec<Package>,
    /// The build asked for; `null` with `--zip` only.
    source: Option<&'a Source>,
    /// The build; `null` until it finished.
    build: Option<&'a Built>,
}

impl<'a> InstallFields<'a> {
    /// The fields of `request`; `None` when it is not an install.
    ///
    /// # Arguments
    ///
    /// * `request` - What the run does
    /// * `record` - Its build
    pub fn of(request: &OperationRequest, record: &'a BuildRecord) -> Option<Self> {
        let OperationRequest::Install { sources, .. } = request else {
            return None;
        };
        let finished = record.finished.as_ref();
        Some(Self {
            packages: packages(sources, finished.map_or(&[], |finished| &finished.zips)),
            source: record.source.as_ref(),
            build: finished.map(|finished| &finished.build),
        })
    }
}

/// A plugin to install.
#[derive(Debug, Serialize)]
struct Package {
    /// The slug.
    plugin: String,
    /// The variant's name; `null` when unknown or without variants.
    variant: Option<String>,
    /// Whether the variant is known; `null` without variants.
    variant_known: Option<bool>,
    /// The `Version` header; `null` without one, and until built.
    version: Option<String>,
    /// The `--zip` path as given, or a built zip's name; `null` until built.
    file: Option<String>,
    /// Where it comes from.
    source: Origin,
}

/// Where a package comes from.
#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    /// `--zip`.
    Zip,
    /// The build.
    Build,
}

/// The view of `sources`.
///
/// # Arguments
///
/// * `sources` - What the install was asked for, in order
/// * `built` - The zips built, one per build source, in order (empty until
///   built)
fn packages(sources: &[PackageSource], built: &[BuiltZip]) -> Vec<Package> {
    let mut built = built.iter();
    let package = |source: &PackageSource| match source {
        PackageSource::Zip(package) => zip_package(package),
        PackageSource::Build { slug, variant, .. } => {
            let zip = built.next();
            Package {
                plugin: slug.as_str().to_string(),
                // Declared, and checked in the zip before anything is
                // installed.
                variant: variant.clone(),
                variant_known: variant.is_some().then_some(true),
                version: zip.and_then(|zip| zip.version.clone()),
                file: zip.and_then(|zip| zip.file.clone()),
                source: Origin::Build,
            }
        }
    };
    sources.iter().map(package).collect()
}

/// The view of a `--zip`.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn zip_package(package: &PluginPackage) -> Package {
    let (variant, variant_known) = match package.variant() {
        VariantDetection::Detected(name) => (Some(name.clone()), Some(true)),
        VariantDetection::Undetermined => (None, Some(false)),
        _ => (None, None),
    };
    Package {
        plugin: package.slug().to_string(),
        variant,
        variant_known,
        version: package.headers().version.clone(),
        file: Some(package.path().display().to_string()),
        source: Origin::Zip,
    }
}

/// The build asked for, as the text output's `Source` line has it.
#[derive(Debug, Serialize)]
pub struct Source {
    /// The plugin.
    plugin: String,
    /// The variants given.
    variants: Vec<String>,
    /// The git reference as typed, trimmed and without the `#` of `#123`.
    input: String,
    /// `--ver`.
    version: Option<String>,
    /// Whether the cache may serve it.
    cache: CacheUse,
    /// The local repository to build; `null` without `--repo`.
    local: Option<Local>,
    /// The other GitHub repository to build, `owner/repo`; `null` without
    /// `--from-repo`.
    from_repo: Option<String>,
    /// The name of the license to put into the zip; `null` without
    /// `--license`.
    license: Option<String>,
    /// Whether it is built in a container.
    container: InContainer,
}

impl Source {
    /// The view of `request`.
    ///
    /// # Arguments
    ///
    /// * `request` - The build
    /// * `container` - Whether it is in a container
    pub fn new(request: &BuildPackageRequest, container: InContainer) -> Self {
        Self {
            plugin: request.project.clone(),
            variants: request.variants.clone(),
            input: request.git_ref.clone(),
            version: request.version.clone(),
            cache: CacheUse::of(request),
            local: local_origin(request).as_ref().map(Local::from),
            from_repo: request.from_repo.as_ref().map(|repo| repo.full_name()),
            license: (request.license.as_ref()).map(|license| license.name().to_string()),
            container,
        }
    }
}

/// Whether the cache may serve a build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheUse {
    /// When it holds the build.
    WhenPossible,
    /// Not this time (`--no-cache`).
    Bypassed,
    /// A local clone's build or another repository's is never cached.
    Never,
}

impl CacheUse {
    /// How `request` uses the cache.
    ///
    /// # Arguments
    ///
    /// * `request` - The build
    pub fn of(request: &BuildPackageRequest) -> Self {
        if request.local.is_some() || request.from_repo.is_some() {
            Self::Never
        } else if request.no_cache {
            Self::Bypassed
        } else {
            Self::WhenPossible
        }
    }

    /// The same in words, for the text output.
    pub fn text(self) -> &'static str {
        match self {
            Self::WhenPossible => "cache used when possible",
            Self::Bypassed => "cache bypassed",
            Self::Never => "not cached",
        }
    }
}

/// Whether a build runs in a container, as far as that is known before its
/// reference is resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InContainer {
    /// It does.
    Yes,
    /// It does, unless the version given is a release, which is downloaded.
    UnlessRelease,
    /// It runs on this system, or a release is downloaded.
    No,
    /// Nobody knows: neither option was typed, and the config file, which may
    /// make containers the default, cannot be read. The build is then refused.
    Unknown,
}

impl InContainer {
    /// Where `request` is built, by what apvm knows of its plugins.
    ///
    /// # Arguments
    ///
    /// * `request` - The build
    pub fn of(request: &BuildPackageRequest) -> Self {
        match request.container_use(&ProjectRegistry::with_known_projects()) {
            ContainerUse::Yes => Self::Yes,
            ContainerUse::UnlessRelease => Self::UnlessRelease,
            ContainerUse::No => Self::No,
        }
    }

    /// The same for a `request` without a container, when it is not known
    /// whether it should have one: only a release is sure to need none.
    ///
    /// # Arguments
    ///
    /// * `request` - The build
    pub fn undecided(request: &BuildPackageRequest) -> Self {
        let in_one = request.clone().container(Some(ContainerRequest::new()));
        match Self::of(&in_one) {
            Self::No => Self::No,
            Self::Yes | Self::UnlessRelease | Self::Unknown => Self::Unknown,
        }
    }

    /// How the text output's `Source` line ends for it.
    pub fn text(self) -> &'static str {
        match self {
            Self::Yes => "; in a container",
            Self::UnlessRelease => "; in a container unless it is a release",
            Self::No => "",
            Self::Unknown => "; not known whether in a container",
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
