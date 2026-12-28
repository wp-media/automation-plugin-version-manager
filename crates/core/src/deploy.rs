//! Build → package → install, as one core API (plan §8.1, §4.4, §6.7, §6.9).
//!
//! | Step | API |
//! |---|---|
//! | What a build installs | [`Apvm::declared_packages`]: one build source per variant, with the slug its builder declares; the variant rules (§6.9) |
//! | Build | [`Apvm::build_package`]: one build into a private temporary directory (locked while held; abandoned ones of earlier runs swept first); each zip inspected, its slug checked against the declaration |
//! | Bind | [`BuiltPackages::bind`] |
//! | Re-confirm after bind | [`ConfirmedReasons::added`]: what `bind` asks that the confirmed plan did not ([`BindConfirmation`]); [`BuiltPackages::bind_gated`] refuses it unless allowed (front ends that do not ask) |
//! | All of it, no prompts | [`Apvm::install_build`]: plan → build → bind → apply |
//!
//! A front end that confirms (the CLI) runs the steps itself:
//!
//! ```text
//! declared_packages → SiteManager::plan → confirm → build_package → bind
//!   → ConfirmedReasons::added non-empty? → confirm again → SiteManager::apply
//! ```
//!
//! When no site of the plan runs a step ([`runs_steps`]: all skipped or
//! blocked, none reached), it skips the build and the confirmations: the
//! report is [`unapplied`] ([`Report::of_plan`], with the events of a run
//! over no site), as [`Apvm::install_build`] does.
//!
//! Sites logic (planning, binding, applying) stays in `apvm-sites`; this
//! module only turns builder declarations and build artifacts into its
//! inputs.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;

use apvm_sites::ops::model::{
    Action, Activation, Cause, IfInstalled, OperationRequest, PackageSource, PlanOptions,
    PlanWarning, SitePlan,
};
use apvm_sites::ops::plan::{BatchPlan, Bound, Unbound};
use apvm_sites::ops::report::Report;
use apvm_sites::ops::staging;
use apvm_sites::ops::words::log_quoted;
use apvm_sites::wp::Slug;
use apvm_sites::{
    PluginHints, PluginPackage, ProjectHints, SiteEvent, SiteManager, SiteReporter, Targets,
};

use self::private_dir::PrivateDir;
use crate::Apvm;
use crate::build::ProducedArtifact;
use crate::build::progress::ProgressReporter;
use crate::commands::container::{container_possible, may_be_release};
use crate::commands::licensed::refuse_install_in_cache;
use crate::commands::{
    BuildLimits, BuildOutput, BuildRequest, ContainerRequest, ContainerUse, ForkApproval,
    LocalSource, is_release_ref, may_download_release,
};
use crate::error::{Error, Result, limit_text};
use crate::git::GitHubRepo;
use crate::license::License;
use crate::projects::ProjectRegistry;

mod private_dir;
#[cfg(test)]
mod tests;

/// Why a build cannot be installed as asked (plan §6.9 variant rules, §4.4
/// Binding).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeployError {
    /// The project's builder declares no WordPress plugin slug.
    #[error("project '{project}' builds no WordPress plugin apvm can install")]
    NotInstallable {
        /// The project.
        project: String,
    },
    /// The project has several variants and none was given: no silent
    /// choice (its default build may hold two plugins).
    #[error("project '{project}' has variants: give the ones to install (of {})", available.join(", "))]
    VariantsRequired {
        /// The project.
        project: String,
        /// Its variants.
        available: Vec<String>,
    },
    /// A variant the project does not have.
    #[error(
        "project '{project}' has no variant '{}' ({})",
        apvm_sites::printable_clipped(variant),
        choices(available)
    )]
    UnknownVariant {
        /// The project.
        project: String,
        /// The variant given.
        variant: String,
        /// The project's variants (empty: it has none).
        available: Vec<String>,
    },
    /// A variant given twice.
    #[error("variant '{}' is given twice", apvm_sites::printable_clipped(variant))]
    DuplicateVariant {
        /// The variant.
        variant: String,
    },
    /// Variants that install to one slug (`variant_conflict`): a site can
    /// hold only one of them.
    #[error("variants {} all install to '{slug}': a site holds only one of them", variants.join(", "))]
    VariantConflict {
        /// The shared slug.
        slug: String,
        /// The variants, as given.
        variants: Vec<String>,
    },
    /// The build delivered no zip for a declared source.
    #[error("the build delivered no package for {what}")]
    MissingPackage {
        /// The source (`variant 'free' of 'backwpup'`).
        what: String,
    },
    /// The build delivered several zips for one declared source.
    #[error("the build delivered {count} packages for {what}, expected one")]
    AmbiguousPackage {
        /// The source.
        what: String,
        /// How many.
        count: usize,
    },
    /// A built zip installs to another slug than its builder declares.
    #[error(
        "the package built for {what} installs to '{}', not the declared '{declared}'",
        printable(found)
    )]
    SlugMismatch {
        /// The source.
        what: String,
        /// The declared slug.
        declared: String,
        /// The zip's folder.
        found: String,
    },
    /// Binding the built packages added confirmation reasons the confirmed
    /// plan did not show, and the request did not allow them
    /// ([`InstallBuildRequest::allow_bind_confirmations`]; each front end
    /// names its own way to allow them).
    #[error(
        "the built packages change the plan: {}; nothing was changed",
        reasons_text(reasons)
    )]
    ConfirmationRequired {
        /// The new reasons.
        reasons: Vec<BindConfirmation>,
    },
}

impl DeployError {
    /// The stable code (plan §4.5): `invalid_input` for the variant rules
    /// a caller fixes, `variant_conflict`, `package_invalid` for a build
    /// that does not match its declaration, `confirmation_required`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotInstallable { .. }
            | Self::VariantsRequired { .. }
            | Self::UnknownVariant { .. }
            | Self::DuplicateVariant { .. } => "invalid_input",
            Self::VariantConflict { .. } => "variant_conflict",
            Self::MissingPackage { .. }
            | Self::AmbiguousPackage { .. }
            | Self::SlugMismatch { .. } => "package_invalid",
            Self::ConfirmationRequired { .. } => "confirmation_required",
        }
    }
}

/// The code of a build that failed (plan §4.5, P8.6).
pub const BUILD_FAILED: &str = "build_failed";

/// The code of a build stopped at one of its time limits
/// ([`crate::BuildLimits`]).
pub const BUILD_TIMED_OUT: &str = "build_timed_out";

/// The code of a build refused because its code is not approved
/// (build-sources S4): a fork PR, an untrusted local repository or another
/// owner's GitHub repository without the caller's approval, or one whose
/// commit moved since it was approved.
pub const NOT_APPROVED: &str = "not_approved";

/// An apvm error's stable code (plan §4.5), as front ends report a failed
/// build-and-install (the CLI's `--json` and run log, napi's run log): the
/// deploy refusal's own ([`DeployError::code`]) and the library's
/// ([`apvm_sites::Error::code`]); `invalid_input` for what the user can fix
/// in the arguments or the config (an unknown project, repository, release
/// or git reference, a private repository without a token, a release
/// without the assets, an unusable local repository, a missing or unusable
/// other GitHub repository, an unusable license); [`NOT_APPROVED`] for
/// code the caller did not approve ([`BuildPackageRequest::fork_approval`]
/// approves it); [`BUILD_TIMED_OUT`] for a build stopped at a time limit;
/// `container_unavailable` when there is no engine to build in a container
/// with, `container_failed` when that went wrong
/// ([`apvm_container::Error::code`]);
/// [`BUILD_FAILED`] for every other failure of the build
/// (git, GitHub, the build's own commands, the cache, I/O, a locked license
/// file).
///
/// # Arguments
///
/// * `error` - The error
pub fn error_code(error: &Error) -> &'static str {
    match error {
        Error::Deploy(error) => error.code(),
        Error::Sites(error) => error.code().as_str(),
        Error::ProjectNotFound(_)
        | Error::RepositoryNotFound(_)
        | Error::PrivateRepoNoToken { .. }
        | Error::Config(_)
        | Error::RefNotFound(_)
        | Error::ReleaseNotFound { .. }
        | Error::NoMatchingReleaseAssets { .. }
        | Error::ReleasesNotAvailable { .. }
        | Error::LocalRepo { .. }
        | Error::SourceRepoNotFound { .. }
        | Error::InvalidSourceRepo(_) => apvm_sites::Code::InvalidInput.as_str(),
        Error::License(error) => error.code().unwrap_or(BUILD_FAILED),
        // Scripts tell "approve it" from a broken build (S4).
        Error::ForkNotApproved { .. }
        | Error::ForkApprovalStale { .. }
        | Error::LocalRepoNotTrusted { .. }
        | Error::LocalApprovalStale { .. }
        | Error::SourceRepoNotTrusted { .. }
        | Error::SourceRepoApprovalStale { .. } => NOT_APPROVED,
        Error::BuildTimedOut { .. } => BUILD_TIMED_OUT,
        Error::Container { error, .. } => error.code(),
        _ => BUILD_FAILED,
    }
}

/// A user-given value as shown in messages (control characters escaped).
fn printable(text: &str) -> String {
    apvm_sites::printable(text)
}

/// `one of a, b`, or `it has no variants`.
///
/// # Arguments
///
/// * `available` - The variants
fn choices(available: &[String]) -> String {
    if available.is_empty() {
        "it has no variants".into()
    } else {
        format!("one of {}", available.join(", "))
    }
}

/// The reasons, `; `-separated.
///
/// # Arguments
///
/// * `reasons` - The reasons
fn reasons_text(reasons: &[BindConfirmation]) -> String {
    let texts: Vec<String> = reasons.iter().map(ToString::to_string).collect();
    texts.join("; ")
}

/// A confirmation reason that only binding can reveal (plan P8.3/P8.6:
/// a front end that confirmed before `bind` asks again).
///
/// Binding changes no step but a network-only package's activation on a
/// multisite (sites' `refresh_sources`): a restore widened to the network,
/// and the switches of conflicting siblings on other sites a network
/// activation needs. Removals, replacements and other switches are all
/// known before.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum BindConfirmation {
    /// A plugin active on one site of a multisite is re-activated
    /// network-wide ([`PlanWarning::NetworkOnlyRestore`]).
    NetworkRestore {
        /// The site.
        site: String,
        /// The plugin.
        slug: Slug,
    },
    /// A sibling is switched off beyond the site (network-wide, or on
    /// other sites of its network): the CLI's `network_switch`.
    NetworkSwitch {
        /// The site.
        site: String,
        /// The sibling.
        sibling: Slug,
    },
}

impl BindConfirmation {
    /// The reason's `--json` / `err.code` name (as the CLI's confirmation
    /// reasons).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NetworkRestore { .. } => "network_restore",
            Self::NetworkSwitch { .. } => "network_switch",
        }
    }
}

impl fmt::Display for BindConfirmation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NetworkRestore { site, slug } => write!(
                f,
                "site '{}' re-activates '{slug}' network-wide",
                printable(site)
            ),
            Self::NetworkSwitch { site, sibling } => write!(
                f,
                "site '{}' switches '{sibling}' off beyond itself (network-wide, or on other \
                 sites of the network)",
                printable(site)
            ),
        }
    }
}

/// The bind-sensitive confirmation reasons a plan showed when it was
/// confirmed, to compare with the bound plan's ([`Self::added`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmedReasons(BTreeSet<BindConfirmation>);

impl ConfirmedReasons {
    /// The reasons `plan` shows (take it before `bind`, which consumes it).
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan as confirmed
    pub fn of<S>(plan: &BatchPlan<S>) -> Self {
        Self(site_reasons(plan.sites()))
    }

    /// The reasons `bound` shows that the confirmed plan did not: ask
    /// again when not empty.
    ///
    /// # Arguments
    ///
    /// * `bound` - The plan after `bind`
    pub fn added(&self, bound: &BatchPlan<Bound>) -> Vec<BindConfirmation> {
        added(&self.0, site_reasons(bound.sites()))
    }
}

/// The bind-sensitive reasons among `sites`' plan warnings and steps.
///
/// # Arguments
///
/// * `sites` - A plan's sites
fn site_reasons(sites: &[SitePlan]) -> BTreeSet<BindConfirmation> {
    let mut found = reasons(
        sites
            .iter()
            .map(|site| (site.site.as_str(), site.warnings.as_slice())),
    );
    found.extend(sites.iter().flat_map(network_switches));
    found
}

/// The bind-sensitive reasons among sites' warnings.
///
/// # Arguments
///
/// * `sites` - Each site's id and warnings
fn reasons<'a>(
    sites: impl Iterator<Item = (&'a str, &'a [PlanWarning])>,
) -> BTreeSet<BindConfirmation> {
    let mut found = BTreeSet::new();
    for (site, warnings) in sites {
        for warning in warnings {
            if let PlanWarning::NetworkOnlyRestore { slug } = warning {
                found.insert(BindConfirmation::NetworkRestore {
                    site: site.to_string(),
                    slug: slug.clone(),
                });
            }
        }
    }
    found
}

/// The switches of `site`'s plan that reach beyond the site
/// ([`BindConfirmation::NetworkSwitch`]): a network-wide one, or one on
/// another site of the network.
///
/// # Arguments
///
/// * `site` - A site's plan
fn network_switches(site: &SitePlan) -> impl Iterator<Item = BindConfirmation> + '_ {
    site.steps.iter().filter_map(|step| match &step.action {
        Action::Deactivate {
            slug,
            cause: Cause::Switch,
            scope: apvm_sites::wp::ActivationScope::Network,
            ..
        }
        | Action::DeactivateSubsite {
            slug,
            cause: Cause::Switch,
            ..
        } => Some(BindConfirmation::NetworkSwitch {
            site: site.site.clone(),
            sibling: slug.clone(),
        }),
        _ => None,
    })
}

/// The reasons in `after` and not in `before`, in order.
///
/// # Arguments
///
/// * `before` - The confirmed reasons
/// * `after` - The bound plan's
fn added(
    before: &BTreeSet<BindConfirmation>,
    after: BTreeSet<BindConfirmation>,
) -> Vec<BindConfirmation> {
    after
        .into_iter()
        .filter(|reason| !before.contains(reason))
        .collect()
}

/// `Ok` when nothing was added or the request allows it. Generic over
/// every [`BindConfirmation`] binding can add.
///
/// # Arguments
///
/// * `added` - What binding added ([`ConfirmedReasons::added`])
/// * `allowed` - Whether the request allows new reasons
///
/// # Errors
///
/// [`DeployError::ConfirmationRequired`] naming every added reason
/// otherwise.
fn check_added(added: Vec<BindConfirmation>, allowed: bool) -> Result<()> {
    if added.is_empty() || allowed {
        return Ok(());
    }
    Err(DeployError::ConfirmationRequired { reasons: added }.into())
}

/// Bind `plan` with `bind`, then refuse the confirmation reasons binding
/// added unless `allowed` (plan P8.3/P8.6/P8.7: re-confirm after bind).
///
/// # Arguments
///
/// * `plan` - The plan as confirmed
/// * `bind` - Binds it ([`BuiltPackages::bind`])
/// * `reasons_of` - A plan's bind-sensitive reasons ([`site_reasons`];
///   tests pass their own to pin when it is read)
/// * `allowed` - Whether new reasons are allowed
///
/// # Errors
///
/// `bind`'s; [`DeployError::ConfirmationRequired`] for new reasons not
/// allowed.
fn bind_gated(
    plan: BatchPlan<Unbound>,
    bind: impl FnOnce(BatchPlan<Unbound>) -> Result<BatchPlan<Bound>>,
    reasons_of: impl Fn(&[SitePlan]) -> BTreeSet<BindConfirmation>,
    allowed: bool,
) -> Result<BatchPlan<Bound>> {
    let confirmed = reasons_of(plan.sites());
    let bound = bind(plan)?;
    check_added(added(&confirmed, reasons_of(bound.sites())), allowed)?;
    Ok(bound)
}

/// What to build for an install (plan §6.7 build sources).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BuildPackageRequest {
    /// The apvm project (`backwpup`).
    pub project: String,
    /// The git reference (`pr:123`, `branch:develop`, `release:latest`, …).
    pub git_ref: String,
    /// The variants to install: required for a project with several,
    /// optional for one with a single variant, empty for one without.
    pub variants: Vec<String>,
    /// The version to build (`None`: the builder's own rule).
    pub version: Option<String>,
    /// Skip the artifact cache for this build.
    pub no_cache: bool,
    /// The approval of code that does not come from the registry
    /// repository's owner (a fork PR whose head repository another owner
    /// holds, an untrusted [`Self::local`] repository); default
    /// [`ForkApproval::Deny`], which refuses it ([`NOT_APPROVED`]).
    pub fork_approval: ForkApproval,
    /// Build from this local repository instead of cloning the registry
    /// repository (as [`BuildRequest::local`]: same trust check, gated by
    /// [`Self::fork_approval`], never cached). The repository is opened
    /// when the build starts. Default `None`.
    pub local: Option<LocalSource>,
    /// Build from this github.com repository instead of the registry
    /// repository (as [`BuildRequest::from_repo`]: no `release:`, pinned
    /// checkouts, never cached; another owner's repository is gated by
    /// [`Self::fork_approval`]). Default `None`.
    pub from_repo: Option<GitHubRepo>,
    /// How long the build may take (as [`BuildRequest::limits`]; see
    /// [`BuildLimits`]). Covers the build only, not the plan or the apply;
    /// zero is refused. Default: 1 h, and 30 min for each step.
    pub limits: BuildLimits,
    /// Put this license into the built package (as
    /// [`BuildRequest::license`]; the cache never gets it). A project that
    /// takes none is refused
    /// ([`LicenseError::NotSupported`](crate::LicenseError::NotSupported)).
    /// Default `None`.
    pub license: Option<License>,
    /// Tell when the system's PHP is not the lowest one the plugin supports
    /// (as [`BuildRequest::check_php`]). Not in [`Self::log_line`]: it changes
    /// nothing that is built. Default `false`.
    pub check_php: bool,
    /// Build in a container (as [`BuildRequest::container`]). Default `None`.
    /// A front end that runs the steps itself calls [`Self::check_possible`]
    /// before it contacts any site.
    pub container: Option<ContainerRequest>,
}

impl BuildPackageRequest {
    /// A request for `project` at `git_ref`: no variant, no version pin,
    /// cache on, no approval, from the registry repository, with the
    /// default time limits and no license.
    ///
    /// # Arguments
    ///
    /// * `project` - The apvm project
    /// * `git_ref` - The git reference
    pub fn new(project: impl Into<String>, git_ref: impl Into<String>) -> Self {
        Self {
            project: project.into(),
            git_ref: git_ref.into(),
            variants: Vec::new(),
            version: None,
            no_cache: false,
            fork_approval: ForkApproval::Deny,
            local: None,
            from_repo: None,
            limits: BuildLimits::default(),
            license: None,
            check_php: false,
            container: None,
        }
    }

    /// Set the variants.
    #[must_use]
    pub fn variants(mut self, variants: Vec<String>) -> Self {
        self.variants = variants;
        self
    }

    /// Pin the version (`None` clears it).
    #[must_use]
    pub fn version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    /// Skip the artifact cache.
    #[must_use]
    pub fn no_cache(mut self, no_cache: bool) -> Self {
        self.no_cache = no_cache;
        self
    }

    /// Approve code that does not come from the registry repository's
    /// owner (see [`ForkApproval`]); `Deny` (the default) refuses it.
    #[must_use]
    pub fn fork_approval(mut self, approval: ForkApproval) -> Self {
        self.fork_approval = approval;
        self
    }

    /// Build from a local repository (see [`LocalSource`]; same trust
    /// check, never cached); `None` (the default) clones the registry
    /// repository.
    #[must_use]
    pub fn local(mut self, local: Option<LocalSource>) -> Self {
        self.local = local;
        self
    }

    /// Build from another github.com repository (see
    /// [`BuildRequest::from_repo`]); `None` (the default) clones the
    /// registry repository.
    #[must_use]
    pub fn from_repo(mut self, repo: Option<GitHubRepo>) -> Self {
        self.from_repo = repo;
        self
    }

    /// Limit how long the build may take (see [`BuildLimits`]): the build
    /// only, not the plan or the apply. Zero is refused.
    #[must_use]
    pub fn limits(mut self, limits: BuildLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Put `license` into the built package (see [`Self::license`]);
    /// `None` (the default) installs it as built.
    #[must_use]
    pub fn license(mut self, license: Option<License>) -> Self {
        self.license = license;
        self
    }

    /// Tell when the system's PHP is not the plugin's lowest one. See
    /// [`check_php`](Self::check_php).
    #[must_use]
    pub fn check_php(mut self, check_php: bool) -> Self {
        self.check_php = check_php;
        self
    }

    /// Build in a container (`None`, the default: on this system). See
    /// [`container`](Self::container).
    #[must_use]
    pub fn container(mut self, container: Option<ContainerRequest>) -> Self {
        self.container = container;
        self
    }

    /// Check what an install with a [`license`](Self::license) needs. A
    /// front end that runs the steps itself calls this before it contacts
    /// any site; the build refuses the same, but only after the plan. Does
    /// nothing without a license.
    ///
    /// # Arguments
    ///
    /// * `registry` - The registered projects
    /// * `cache_dir` - The cache directory of the configuration
    ///   ([`Apvm::cache_dir`])
    ///
    /// # Errors
    ///
    /// All `invalid_input` ([`error_code`]): [`Error::ProjectNotFound`];
    /// [`Error::License`] for a project that takes no license;
    /// [`Error::Config`] when the system's temporary directory, where the
    /// packages are built, is in the cache directory.
    pub fn check_license(&self, registry: &ProjectRegistry, cache_dir: &Path) -> Result<()> {
        let Some(license) = &self.license else {
            return Ok(());
        };
        registry.license_file(&self.project, license)?;
        refuse_install_in_cache(&std::env::temp_dir(), cache_dir)
    }

    /// Check that the project can be built where this request wants it: on this
    /// platform, or in a [`container`](Self::container). A front end that runs
    /// the steps itself calls this before it contacts any site. Does nothing
    /// for what may be the download of a release ([`may_download_release`]),
    /// which needs neither: a version without one is refused by the build,
    /// after the plan but before any site is changed.
    ///
    /// # Arguments
    ///
    /// * `registry` - The registered projects
    ///
    /// # Errors
    ///
    /// [`Error::ProjectNotFound`]; without a container
    /// [`Error::PlatformUnsupported`]; with one [`Error::Container`] when apvm
    /// runs in a container itself, or the project has no container build.
    pub fn check_possible(&self, registry: &ProjectRegistry) -> Result<()> {
        let project = registry.get(&self.project)?;
        let (local, other) = (self.local.as_ref(), self.from_repo.as_ref());
        if may_download_release(project, &self.git_ref, local, other) {
            return Ok(());
        }
        if self.container.is_none() {
            return project.builder.ensure_platform_supported();
        }
        container_possible(project)
    }

    /// Whether the build runs in a [`container`](Self::container), for what is
    /// said of it before its reference is resolved. Asks nobody.
    ///
    /// # Arguments
    ///
    /// * `registry` - The registered projects; any version of a project that is
    ///   not among them may be a release
    pub fn container_use(&self, registry: &ProjectRegistry) -> ContainerUse {
        if self.container.is_none() {
            return ContainerUse::No;
        }
        let (local, other) = (self.local.as_ref(), self.from_repo.as_ref());
        let project = registry.get(&self.project);
        let has_releases = project.map_or(true, |project| project.has_releases);
        if !may_be_release(has_releases, &self.git_ref, local, other) {
            ContainerUse::Yes
        } else if is_release_ref(&self.git_ref) {
            ContainerUse::No
        } else {
            ContainerUse::UnlessRelease
        }
    }

    /// The run log's line for this build: `build: project <p> ref '<ref>'
    /// variants <v,…|-> version '<v>'|- no-cache <yes|no>`, then
    /// ` approval any` or ` approval commit <sha7>` when approved (a value
    /// that is no full SHA quoted, cut at 64 characters; with `Deny` the
    /// line is unchanged, S15), then ` local '<dir>'[ +uncommitted]` for a
    /// local build (the directory as given, cut at 256 characters: front
    /// ends pass its absolute root), then ` repo '<owner/repo>'` for a
    /// build from another repository (as typed), then
    /// ` build-timeout <T>` and ` build-step-timeout <T>`, each only when
    /// it differs from its default (`2 h`, `1500 ms`; `none` for no
    /// limit), then ` license '<name>'` for a licensed build: the name
    /// only, never the email or the key, then ` container yes` for a build in a
    /// container, or ` container unless-release` for a version that may be a
    /// release, which is only downloaded ([`Self::container_use`], by apvm's own
    /// projects). Typed text is escaped, and the
    /// reference, version, directory, repository and license name are
    /// quoted ([`log_quoted`]): they may hold spaces or words such as
    /// ` no-cache yes`, which must not pass for another field.
    pub fn log_line(&self) -> String {
        let variants = if self.variants.is_empty() {
            "-".to_string()
        } else {
            printable(&self.variants.join(","))
        };
        let version = self.version.as_deref().map_or("-".into(), log_quoted);
        let no_cache = if self.no_cache { "yes" } else { "no" };
        let approval = approval_log(&self.fork_approval).unwrap_or_default();
        let local = self.local.as_ref().map(local_log).unwrap_or_default();
        let repo = self
            .from_repo
            .as_ref()
            .map(|repo| format!(" repo {}", log_quoted(&repo.full_name())))
            .unwrap_or_default();
        let limits = limits_log(&self.limits);
        let license = self
            .license
            .as_ref()
            .map(|license| format!(" license {}", log_quoted(license.name())))
            .unwrap_or_default();
        let container = match self.container_use(&ProjectRegistry::with_known_projects()) {
            ContainerUse::No => "",
            ContainerUse::Yes => " container yes",
            ContainerUse::UnlessRelease => " container unless-release",
        };
        format!(
            "build: project {} ref {} variants {variants} version {version} no-cache {no_cache}{approval}{local}{repo}{limits}{license}{container}",
            printable(&self.project),
            log_quoted(&self.git_ref),
        )
    }
}

/// The most characters of a non-SHA approval the run log keeps: the
/// longest SHA (SHA-256's 64 hex digits), so a value cut here was never
/// one.
const APPROVAL_LOG_MAX: usize = 64;

/// The run log's approval suffix (S15): `None` for `Deny`, ` approval any`,
/// or ` approval commit <c>` where `<c>` is a full SHA's first 7 digits
/// (lowercase), or any other value (a caller's typo; the build refuses it
/// as stale) quoted ([`log_quoted`]) and cut at [`APPROVAL_LOG_MAX`]
/// characters (`…`).
///
/// # Arguments
///
/// * `approval` - The request's approval
fn approval_log(approval: &ForkApproval) -> Option<String> {
    match approval {
        ForkApproval::Deny => None,
        ForkApproval::Any => Some(" approval any".into()),
        ForkApproval::Commit(commit) => Some(format!(" approval commit {}", logged_commit(commit))),
    }
}

/// An approved commit as the run log shows it (see [`approval_log`]): a
/// full SHA's first 7 digits in lowercase (as git prints SHAs).
///
/// # Arguments
///
/// * `commit` - The approved commit, as the caller gave it
fn logged_commit(commit: &str) -> String {
    if crate::git::is_full_sha(commit) {
        return commit.get(..7).unwrap_or(commit).to_ascii_lowercase();
    }
    let (kept, cut) = apvm_sites::clipped_to(commit, APPROVAL_LOG_MAX);
    log_quoted(&format!("{kept}{cut}"))
}

/// The most characters of a local directory the run log keeps: room for
/// any real path while bounding the line a caller's value can produce.
const LOCAL_DIR_LOG_MAX: usize = 256;

/// The run log's local-source suffix: ` local '<dir>'`, then
/// ` +uncommitted` when uncommitted changes are included. The directory is
/// lossily decoded when it is not UTF-8, cut at [`LOCAL_DIR_LOG_MAX`]
/// characters (`…`), and [`log_quoted`].
///
/// # Arguments
///
/// * `local` - The request's local source
fn local_log(local: &LocalSource) -> String {
    let path = local.repo_dir.to_string_lossy();
    let (kept, cut) = apvm_sites::clipped_to(&path, LOCAL_DIR_LOG_MAX);
    let dir = log_quoted(&format!("{kept}{cut}"));
    let uncommitted = if local.uncommitted {
        " +uncommitted"
    } else {
        ""
    };
    format!(" local {dir}{uncommitted}")
}

/// The run log's time limit suffixes: ` build-timeout <T>`, then
/// ` build-step-timeout <T>`, each only when it differs from its default.
/// `<T>` is as in the error of a build stopped at it ([`limit_text`]);
/// `none` is no limit.
///
/// # Arguments
///
/// * `limits` - The request's limits
fn limits_log(limits: &BuildLimits) -> String {
    let default = BuildLimits::default();
    [
        ("build-timeout", limits.build, default.build),
        ("build-step-timeout", limits.step, default.step),
    ]
    .into_iter()
    .filter(|(_, limit, default)| limit != default)
    .map(|(name, limit, _)| format!(" {name} {}", limit.map_or("none".into(), limit_text)))
    .collect()
}

/// What [`Apvm::install_build`] does.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct InstallBuildRequest {
    /// What to build.
    pub build: BuildPackageRequest,
    /// The sites.
    pub targets: Targets,
    /// What happens to installed plugins.
    pub policy: IfInstalled,
    /// Activate after installing.
    pub activate: Option<Activation>,
    /// Check that WordPress boots after each activation.
    pub health_check: bool,
    /// Run options (`allow_file_mods`).
    pub options: PlanOptions,
    /// Apply even when binding adds a confirmation reason
    /// ([`BindConfirmation`]; the `-y` equivalent); otherwise such a run
    /// stops with [`DeployError::ConfirmationRequired`] before any change.
    /// The plan's own reasons need no flag: they follow from the request,
    /// which the caller owns; only binding adds reasons it never implied.
    pub allow_bind_confirmations: bool,
}

impl InstallBuildRequest {
    /// Install `build` on `targets`: `--if-installed fail`, no activation,
    /// health check on, default run options, no new confirmation allowed.
    ///
    /// # Arguments
    ///
    /// * `build` - What to build
    /// * `targets` - The sites
    pub fn new(build: BuildPackageRequest, targets: Targets) -> Self {
        Self {
            build,
            targets,
            policy: IfInstalled::default(),
            activate: None,
            health_check: true,
            options: PlanOptions::default(),
            allow_bind_confirmations: false,
        }
    }

    /// Set the `--if-installed` policy.
    #[must_use]
    pub fn policy(mut self, policy: IfInstalled) -> Self {
        self.policy = policy;
        self
    }

    /// Activate after installing (`None`: do not).
    #[must_use]
    pub fn activate(mut self, activate: Option<Activation>) -> Self {
        self.activate = activate;
        self
    }

    /// Turn the boot check after activations on or off.
    #[must_use]
    pub fn health_check(mut self, health_check: bool) -> Self {
        self.health_check = health_check;
        self
    }

    /// Set the run options.
    #[must_use]
    pub fn options(mut self, options: PlanOptions) -> Self {
        self.options = options;
        self
    }

    /// Allow confirmation reasons that binding adds.
    #[must_use]
    pub fn allow_bind_confirmations(mut self, allow: bool) -> Self {
        self.allow_bind_confirmations = allow;
        self
    }

    /// The sites' request for `sources`.
    ///
    /// # Arguments
    ///
    /// * `sources` - The declared build sources
    fn operation(&self, sources: Vec<PackageSource>) -> OperationRequest {
        OperationRequest::Install {
            sources,
            policy: self.policy,
            activate: self.activate,
            health_check: self.health_check,
        }
    }
}

/// The packages of one build, in declaration order, inspected and checked,
/// with the private directory that holds their zips: keep it until the
/// plan they are bound to is applied (dropping it removes the files).
#[derive(Debug)]
pub struct BuiltPackages {
    /// One per declared source.
    packages: Vec<PluginPackage>,
    /// The build's output (artifacts, resolved reference, commit).
    output: BuildOutput,
    /// Holds the zips (locked while held).
    dir: PrivateDir,
}

impl BuiltPackages {
    /// The packages, one per declared source, in declaration order.
    pub fn packages(&self) -> &[PluginPackage] {
        &self.packages
    }

    /// What the build reported (reference, commit, artifact origins).
    pub fn output(&self) -> &BuildOutput {
        &self.output
    }

    /// The private directory that holds the zips.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// The build's output, the directory (and the zips) removed.
    pub fn into_output(self) -> BuildOutput {
        self.output
    }

    /// Bind the packages to `plan`'s build sources
    /// ([`BatchPlan::bind`]: slug and variant checked again).
    ///
    /// # Arguments
    ///
    /// * `plan` - The confirmed plan
    ///
    /// # Errors
    ///
    /// [`Error::Sites`] with `bind`'s refusal.
    pub fn bind(&self, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>> {
        Ok(plan.bind(self.packages.clone())?)
    }

    /// [`Self::bind`], then refuse the confirmation reasons binding added
    /// (a network-only package on a multisite: [`BindConfirmation`]) unless
    /// `allowed`: the re-confirm gate of a front end that does not ask
    /// (napi's `installBuild`, P8.7; [`Apvm::install_build`]). A front end
    /// that asks again compares [`ConfirmedReasons`] itself.
    ///
    /// # Arguments
    ///
    /// * `plan` - The confirmed plan
    /// * `allowed` - Whether new reasons are allowed (the CLI's `-y`)
    ///
    /// # Errors
    ///
    /// [`Error::Sites`] with `bind`'s refusal;
    /// [`DeployError::ConfirmationRequired`] naming every reason binding
    /// added, when not `allowed`. Nothing on a site changed in either case.
    pub fn bind_gated(&self, plan: BatchPlan<Unbound>, allowed: bool) -> Result<BatchPlan<Bound>> {
        bind_gated(plan, |plan| self.bind(plan), site_reasons, allowed)
    }
}

/// What a project's variants install to (from its builder's hints).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Selection {
    /// One build source per chosen variant, as given.
    sources: Vec<PackageSource>,
    /// The project's only variant, when it has exactly one: its builds
    /// record no variant (`variants_built = []`), so their artifacts map
    /// to it (plan rev 10).
    sole_variant: Option<String>,
    /// The variants the build gets (empty unless the project has several:
    /// a builder with fewer ignores them).
    build_variants: Vec<String>,
}

/// Every `(variant, slug)` `project` declares, in hint order (`None` as the
/// variant of a project without variants).
///
/// # Arguments
///
/// * `project` - The project's hints
fn declarations(project: &ProjectHints) -> Vec<(Option<&str>, &str)> {
    let mut found = Vec::new();
    for plugin in &project.plugins {
        if plugin.variants.is_empty() {
            found.push((None, plugin.slug.as_str()));
        }
        for variant in &plugin.variants {
            found.push((Some(variant.name.as_str()), plugin.slug.as_str()));
        }
    }
    found
}

/// Choose the build sources of `requested` among `declared` (plan §6.9).
///
/// # Arguments
///
/// * `project` - The project's name
/// * `declared` - Its [`declarations`] (empty: it declares no plugin)
/// * `requested` - The variants given
///
/// # Errors
///
/// [`Error::Deploy`] for the variant rules; [`Error::Sites`] for a slug
/// that is not a valid slug.
fn select(
    project: &str,
    declared: &[(Option<&str>, &str)],
    requested: &[String],
) -> Result<Selection> {
    if declared.is_empty() {
        return Err(not_installable(project));
    }
    let available: Vec<&str> = declared.iter().filter_map(|(v, _)| *v).collect();
    check_requested(project, &available, requested)?;
    let chosen = choose(project, declared, &available, requested)?;
    check_conflicts(&chosen)?;
    let sources = chosen
        .iter()
        .map(|(variant, slug)| build_source(project, slug, *variant))
        .collect::<Result<Vec<_>>>()?;
    Ok(Selection {
        sources,
        sole_variant: match available.as_slice() {
            [only] => Some((*only).to_string()),
            _ => None,
        },
        build_variants: if available.len() > 1 {
            requested.to_vec()
        } else {
            Vec::new()
        },
    })
}

/// [`DeployError::NotInstallable`] for `project`.
fn not_installable(project: &str) -> Error {
    DeployError::NotInstallable {
        project: project.to_string(),
    }
    .into()
}

/// Every requested variant is one of `available`, and given once.
///
/// # Arguments
///
/// * `project` - The project
/// * `available` - Its variants
/// * `requested` - The variants given
///
/// # Errors
///
/// [`DeployError::UnknownVariant`] or [`DeployError::DuplicateVariant`].
fn check_requested(project: &str, available: &[&str], requested: &[String]) -> Result<()> {
    for (index, variant) in requested.iter().enumerate() {
        if !available.contains(&variant.as_str()) {
            return Err(DeployError::UnknownVariant {
                project: project.to_string(),
                variant: variant.clone(),
                available: owned(available),
            }
            .into());
        }
        if requested[..index].contains(variant) {
            return Err(DeployError::DuplicateVariant {
                variant: variant.clone(),
            }
            .into());
        }
    }
    Ok(())
}

/// The `(variant, slug)` pairs to install: the requested variants in
/// order; with none requested, the project's only entry.
///
/// # Arguments
///
/// * `project` - The project
/// * `declared` - Its declarations
/// * `available` - Its variants
/// * `requested` - The variants given (already checked)
///
/// # Errors
///
/// [`DeployError::VariantsRequired`] when none is given and the project
/// has several variants.
fn choose<'a>(
    project: &str,
    declared: &[(Option<&'a str>, &'a str)],
    available: &[&str],
    requested: &[String],
) -> Result<Vec<(Option<&'a str>, &'a str)>> {
    if requested.is_empty() {
        return match declared {
            [only] => Ok(vec![*only]),
            _ => Err(DeployError::VariantsRequired {
                project: project.to_string(),
                available: owned(available),
            }
            .into()),
        };
    }
    Ok(requested
        .iter()
        .filter_map(|variant| {
            declared
                .iter()
                .find(|(v, _)| *v == Some(variant.as_str()))
                .copied()
        })
        .collect())
}

/// No two chosen variants install to one slug.
///
/// # Arguments
///
/// * `chosen` - The `(variant, slug)` pairs
///
/// # Errors
///
/// [`DeployError::VariantConflict`] naming the first shared slug and every
/// variant of it.
fn check_conflicts(chosen: &[(Option<&str>, &str)]) -> Result<()> {
    for (index, (_, slug)) in chosen.iter().enumerate() {
        if chosen[..index].iter().any(|(_, s)| s == slug) {
            let variants = chosen
                .iter()
                .filter(|(_, s)| s == slug)
                .filter_map(|(v, _)| v.map(str::to_string))
                .collect();
            return Err(DeployError::VariantConflict {
                slug: (*slug).to_string(),
                variants,
            }
            .into());
        }
    }
    Ok(())
}

/// A build source.
///
/// # Arguments
///
/// * `project` - The project
/// * `slug` - The declared slug
/// * `variant` - The variant, if any
///
/// # Errors
///
/// [`Error::Sites`] when `slug` is not a slug.
fn build_source(project: &str, slug: &str, variant: Option<&str>) -> Result<PackageSource> {
    Ok(PackageSource::Build {
        project: project.to_string(),
        slug: Slug::new(slug)?,
        variant: variant.map(str::to_string),
    })
}

/// `items` as owned strings.
fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// A source's variant and declared slug (`None` for a zip).
///
/// # Arguments
///
/// * `source` - The source
fn declared_of(source: &PackageSource) -> Option<(Option<&str>, &Slug)> {
    match source {
        PackageSource::Build { slug, variant, .. } => Some((variant.as_deref(), slug)),
        _ => None,
    }
}

/// A source as named in messages: `variant 'free' of 'backwpup'`, or
/// `'wp-rocket'`.
///
/// # Arguments
///
/// * `source` - The source
fn describe(source: &PackageSource) -> String {
    match source {
        PackageSource::Build {
            project,
            variant: Some(variant),
            ..
        } => format!("variant '{variant}' of '{project}'"),
        PackageSource::Build { project, .. } => format!("'{project}'"),
        _ => "a zip".into(),
    }
}

/// The variant an artifact is: its own, else the project's only variant
/// (single-variant builds record none, plan rev 10).
///
/// # Arguments
///
/// * `artifact` - The artifact
/// * `sole` - The project's only variant, if it has exactly one
fn artifact_variant<'a>(artifact: &'a ProducedArtifact, sole: Option<&'a str>) -> Option<&'a str> {
    artifact.variant_id.as_deref().or(sole)
}

/// The artifact of each source, in source order; artifacts no source
/// declares are left out.
///
/// # Arguments
///
/// * `sources` - The declared build sources
/// * `artifacts` - What the build delivered
/// * `sole` - The project's only variant, if it has exactly one
///
/// # Errors
///
/// [`DeployError::MissingPackage`] / [`DeployError::AmbiguousPackage`] for a
/// source with no / several artifacts.
fn pair<'a>(
    sources: &[PackageSource],
    artifacts: &'a [ProducedArtifact],
    sole: Option<&str>,
) -> Result<Vec<&'a ProducedArtifact>> {
    let mut paired = Vec::with_capacity(sources.len());
    for source in sources {
        let variant = declared_of(source).and_then(|(variant, _)| variant);
        let found: Vec<&ProducedArtifact> = artifacts
            .iter()
            .filter(|artifact| artifact_variant(artifact, sole) == variant)
            .collect();
        match found.as_slice() {
            [one] => paired.push(*one),
            [] => {
                return Err(DeployError::MissingPackage {
                    what: describe(source),
                }
                .into());
            }
            many => {
                return Err(DeployError::AmbiguousPackage {
                    what: describe(source),
                    count: many.len(),
                }
                .into());
            }
        }
    }
    Ok(paired)
}

/// `package` installs to the slug `source` declares.
///
/// # Arguments
///
/// * `source` - The declared source
/// * `package` - Its inspected zip
///
/// # Errors
///
/// [`DeployError::SlugMismatch`] otherwise.
fn check_slug(source: &PackageSource, package: &PluginPackage) -> Result<()> {
    let Some((_, declared)) = declared_of(source) else {
        return Ok(());
    };
    if declared.as_str() == package.slug() {
        return Ok(());
    }
    Err(DeployError::SlugMismatch {
        what: describe(source),
        declared: declared.to_string(),
        found: package.slug().to_string(),
    }
    .into())
}

/// Inspect each source's artifact (tokio's blocking pool) and check its
/// slug.
///
/// # Arguments
///
/// * `sources` - The declared build sources
/// * `artifacts` - What the build delivered
/// * `sole` - The project's only variant, if it has exactly one
/// * `hints` - Plugin hints, for variant markers
///
/// # Errors
///
/// [`pair`]'s and [`check_slug`]'s; [`Error::Sites`] for a zip that is not
/// a valid plugin package (`package_invalid`).
async fn packages_of(
    sources: &[PackageSource],
    artifacts: &[ProducedArtifact],
    sole: Option<&str>,
    hints: &PluginHints,
) -> Result<Vec<PluginPackage>> {
    let paired = pair(sources, artifacts, sole)?;
    let mut packages = Vec::with_capacity(paired.len());
    for (source, artifact) in sources.iter().zip(paired) {
        let package = staging::inspect(artifact.path.clone(), hints.clone()).await?;
        check_slug(source, &package)?;
        packages.push(package);
    }
    Ok(packages)
}

/// A new private, locked temporary directory for one build's zips, in
/// the system's temporary directory ([`private_dir::create_in`]: abandoned
/// ones beside it swept first). Blocking.
///
/// # Errors
///
/// [`Error::Io`] when it cannot be created or locked.
fn private_dir() -> Result<PrivateDir> {
    private_dir::create_in(&std::env::temp_dir())
}

/// [`private_dir`] on tokio's blocking pool: the sweep lists the
/// temporary directory and may remove trees, which must not stall the
/// async thread (the CLI runs on a current-thread runtime).
///
/// # Errors
///
/// [`private_dir`]'s; [`Error::Io`] when the blocking task fails.
async fn private_dir_off_thread() -> Result<PrivateDir> {
    tokio::task::spawn_blocking(private_dir)
        .await
        .map_err(|error| Error::Io(std::io::Error::other(format!("private directory: {error}"))))?
}

/// Whether any site of `plan` runs a step (otherwise an apply only reports
/// the plan: [`Report::of_plan`], see [`unapplied`]). A front end running
/// the steps itself skips the build and the confirmations when not.
///
/// # Arguments
///
/// * `plan` - The plan
pub fn runs_steps<S>(plan: &BatchPlan<S>) -> bool {
    plan.sites().iter().any(|site| !site.steps.is_empty())
}

/// The report of a plan whose sites run no step ([`Report::of_plan`]),
/// with the events [`SiteManager::apply`] sends for it (a run over no
/// site), so progress consumers see the same sequence either way.
///
/// # Arguments
///
/// * `plan` - The plan (see [`runs_steps`])
/// * `reporter` - Receives the events
pub fn unapplied<S>(plan: &BatchPlan<S>, reporter: &dyn SiteReporter) -> Report {
    reporter.report(&SiteEvent::RunStarted { sites: Vec::new() });
    reporter.report(&SiteEvent::RunFinished { done: 0, failed: 0 });
    Report::of_plan(plan)
}

/// The build request of `request` into `dir`: the variants only for a
/// project with several (a builder with fewer ignores them); the
/// approval, the local source, the other repository, the time limits, the
/// license, the question for the PHP and the container passed on as given.
///
/// # Arguments
///
/// * `request` - What to build
/// * `selection` - Its checked selection
/// * `dir` - Where the artifacts go
fn build_request(request: &BuildPackageRequest, selection: &Selection, dir: &Path) -> BuildRequest {
    BuildRequest::new(&request.project, &request.git_ref, dir)
        .version(request.version.clone())
        .variants(selection.build_variants.clone())
        .no_cache(request.no_cache)
        .fork_approval(request.fork_approval.clone())
        .local(request.local.clone())
        .from_repo(request.from_repo.clone())
        .limits(request.limits)
        .license(request.license.clone())
        .check_php(request.check_php)
        .container(request.container.clone())
}

/// Turn a finished build in `dir` into its declared packages (plan §4.4
/// Binding): each declared source's artifact inspected, its slug checked.
///
/// # Arguments
///
/// * `selection` - The declared sources
/// * `hints` - Plugin hints, for variant markers
/// * `output` - The build's output (its artifacts are in `dir`)
/// * `dir` - The private directory holding them
///
/// # Errors
///
/// [`packages_of`]'s.
async fn package_build(
    selection: &Selection,
    hints: &PluginHints,
    output: BuildOutput,
    dir: PrivateDir,
) -> Result<BuiltPackages> {
    let packages = packages_of(
        &selection.sources,
        &output.result.artifacts,
        selection.sole_variant.as_deref(),
        hints,
    )
    .await?;
    let packages = if output.license.is_some() {
        // The key could be guessed from the hash: no event or log has it.
        let secret = packages.into_iter().map(PluginPackage::holding_secret);
        secret.collect()
    } else {
        packages
    };
    Ok(BuiltPackages {
        packages,
        output,
        dir,
    })
}

/// What [`Apvm::install_build`] produced.
#[derive(Debug)]
#[non_exhaustive]
pub struct InstallBuildOutcome {
    /// The apply's report (per-item outcomes and codes), or the plan's
    /// when no site runs a step ([`Report::of_plan`]).
    pub report: Report,
    /// What was built (reference, commit, artifact origins); `None` when
    /// nothing was built because no site runs a step.
    pub build: Option<BuildOutput>,
}

/// What [`install`] needs from the sites ([`SiteManager`]; a fake in tests).
trait Engine {
    /// [`SiteManager::plan`].
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>>;

    /// [`SiteManager::apply`].
    async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report;
}

impl Engine for SiteManager {
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        targets: &Targets,
        reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        SiteManager::plan(self, request, options, targets, reporter).await
    }

    async fn apply(&self, plan: BatchPlan<Bound>, reporter: &dyn SiteReporter) -> Report {
        SiteManager::apply(self, plan, reporter).await
    }
}

/// What makes the packages for [`install`] (an [`Apvm`] build; an injected
/// package in tests).
trait Packager {
    /// Build the packages.
    async fn make(&self) -> Result<BuiltPackages>;
}

/// An [`Apvm`] build of one checked request.
struct ApvmPackager<'a> {
    /// The instance.
    apvm: &'a Apvm,
    /// What to build.
    request: &'a BuildPackageRequest,
    /// Its checked selection.
    selection: &'a Selection,
    /// The hints the selection came from.
    hints: &'a PluginHints,
    /// Receives the build's events.
    reporter: &'a dyn ProgressReporter,
}

impl Packager for ApvmPackager<'_> {
    async fn make(&self) -> Result<BuiltPackages> {
        self.apvm
            .build_selected(self.request, self.selection, self.hints, self.reporter)
            .await
    }
}

/// Plan → build → bind → apply (plan §4.4), no prompts: the call is the
/// intent, but a confirmation reason binding adds stops the run unless the
/// request allows it. Nothing is built when no site runs a step.
///
/// # Arguments
///
/// * `engine` - The sites
/// * `packager` - Makes the packages
/// * `sources` - The declared build sources
/// * `request` - The request
/// * `reporter` - Receives the sites' events
///
/// # Errors
///
/// The planner's refusal ([`Error::Sites`]); the build's errors; `bind`'s
/// refusal; [`DeployError::ConfirmationRequired`]. Nothing on a site
/// changed in any of these cases.
async fn install<E: Engine, P: Packager>(
    engine: &E,
    packager: &P,
    sources: Vec<PackageSource>,
    request: &InstallBuildRequest,
    reporter: &dyn SiteReporter,
) -> Result<InstallBuildOutcome> {
    let operation = request.operation(sources);
    let plan = engine
        .plan(operation, request.options, &request.targets, reporter)
        .await?;
    if !runs_steps(&plan) {
        return Ok(InstallBuildOutcome {
            report: unapplied(&plan, reporter),
            build: None,
        });
    }
    let built = packager.make().await?;
    let bound = built.bind_gated(plan, request.allow_bind_confirmations)?;
    let report = engine.apply(bound, reporter).await;
    // The zips are uploaded during the apply: the directory goes only now.
    Ok(InstallBuildOutcome {
        report,
        build: Some(built.into_output()),
    })
}

impl Apvm {
    /// The build sources an install of `project`'s `variants` plans with
    /// (plan §6.9): each variant with the slug its builder declares.
    ///
    /// # Arguments
    ///
    /// * `project` - The apvm project
    /// * `variants` - The variants: required when the project has several,
    ///   optional when it has one, none when it has none
    ///
    /// # Returns
    ///
    /// One source per variant, in the given order (one source when none is
    /// needed).
    ///
    /// # Errors
    ///
    /// [`Error::ProjectNotFound`]; [`Error::Deploy`] for the variant rules
    /// (none given for a multi-variant project, unknown, twice, two
    /// installing to one slug: `variant_conflict`) or a project without a
    /// plugin; [`Error::Sites`] / [`Error::Project`] for invalid builder
    /// declarations.
    pub fn declared_packages(
        &self,
        project: &str,
        variants: &[String],
    ) -> Result<Vec<PackageSource>> {
        self.registry.declared_packages(project, variants)
    }

    /// [`Self::declared_packages`], with what the build needs.
    ///
    /// # Arguments
    ///
    /// * `project` - The apvm project
    /// * `variants` - The variants given
    /// * `hints` - This instance's [`plugin_hints`](Self::plugin_hints)
    ///
    /// # Errors
    ///
    /// As [`Self::declared_packages`].
    fn selection(
        &self,
        project: &str,
        variants: &[String],
        hints: &PluginHints,
    ) -> Result<Selection> {
        selection_in(&self.registry, project, variants, hints)
    }
}

impl ProjectRegistry {
    /// [`Apvm::declared_packages`] over this registry, without an instance
    /// (no config, cache or GitHub client): a caller can check the variant
    /// rules before it pays for one.
    ///
    /// # Arguments
    ///
    /// * `project` - The apvm project
    /// * `variants` - The variants given
    ///
    /// # Errors
    ///
    /// As [`Apvm::declared_packages`].
    pub fn declared_packages(
        &self,
        project: &str,
        variants: &[String],
    ) -> Result<Vec<PackageSource>> {
        let hints = self.plugin_hints()?;
        Ok(selection_in(self, project, variants, &hints)?.sources)
    }
}

/// The [`Selection`] of `project`'s `variants` in `registry`.
///
/// # Arguments
///
/// * `registry` - The registered projects
/// * `project` - The apvm project
/// * `variants` - The variants given
/// * `hints` - `registry`'s plugin hints
///
/// # Errors
///
/// As [`Apvm::declared_packages`].
fn selection_in(
    registry: &ProjectRegistry,
    project: &str,
    variants: &[String],
    hints: &PluginHints,
) -> Result<Selection> {
    registry.get(project)?;
    let declared = hints.project(project).map(declarations).unwrap_or_default();
    select(project, &declared, variants)
}

impl Apvm {
    /// Build `request` once into a private temporary directory (cache
    /// aware, as [`Apvm::build`]) and inspect each declared package (plan
    /// §4.4 Binding): its slug must be the declared one.
    ///
    /// # Arguments
    ///
    /// * `request` - What to build
    /// * `reporter` - Receives the build's events
    ///
    /// # Returns
    ///
    /// The packages, in declaration order, with the directory holding
    /// them: keep it until the plan they are bound to is applied.
    ///
    /// # Errors
    ///
    /// [`BuildPackageRequest::check_license`]'s;
    /// [`Self::declared_packages`]'s; [`Apvm::build`]'s;
    /// [`DeployError::MissingPackage`], [`DeployError::AmbiguousPackage`],
    /// [`DeployError::SlugMismatch`]; [`Error::Sites`] for a zip that is not
    /// a valid plugin package; [`Error::Io`] when the directory cannot be
    /// created.
    ///
    /// # Panics
    ///
    /// On a Tokio runtime without time enabled (`enable_all` enables it).
    pub async fn build_package(
        &self,
        request: BuildPackageRequest,
        reporter: &dyn ProgressReporter,
    ) -> Result<BuiltPackages> {
        request.check_license(&self.registry, self.cache_dir())?;
        let hints = self.plugin_hints()?;
        let selection = self.selection(&request.project, &request.variants, &hints)?;
        self.build_selected(&request, &selection, &hints, reporter)
            .await
    }

    /// [`Self::build_package`] of an already checked selection.
    ///
    /// # Arguments
    ///
    /// * `request` - What to build
    /// * `selection` - Its checked selection
    /// * `hints` - The hints the selection came from
    /// * `reporter` - Receives the build's events
    ///
    /// # Errors
    ///
    /// As [`Self::build_package`], but the variant rules.
    async fn build_selected(
        &self,
        request: &BuildPackageRequest,
        selection: &Selection,
        hints: &PluginHints,
        reporter: &dyn ProgressReporter,
    ) -> Result<BuiltPackages> {
        let dir = private_dir_off_thread().await?;
        let output = self
            .build(build_request(request, selection, dir.path()), reporter)
            .await?;
        package_build(selection, hints, output, dir).await
    }

    /// Plan, build, bind and apply an install of a build on `sites` (plan
    /// §8.1), without prompts. The call is the intent: it owns the reasons
    /// the request itself implies (a replace, a reinstall, a switch; a
    /// caller that wants to show them plans first with the steps). Only a
    /// reason no request can imply, one that binding reveals (a
    /// network-wide restore), stops the run with
    /// [`DeployError::ConfirmationRequired`] unless
    /// [`InstallBuildRequest::allow_bind_confirmations`]. Nothing is
    /// built when no site runs a step (all items skipped or blocked, or no
    /// site reached): the report is then [`Report::of_plan`], and
    /// `site_reporter` gets the events of an apply over no site.
    ///
    /// # Arguments
    ///
    /// * `sites` - The sites' manager (with this instance's
    ///   [`plugin_hints`](Self::plugin_hints))
    /// * `request` - What to build and how to install it
    /// * `build_reporter` - Receives the build's events
    /// * `site_reporter` - Receives the sites' events
    ///
    /// # Returns
    ///
    /// The report, and what was built (`None` when nothing was).
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a time limit of zero
    /// ([`BuildPackageRequest::limits`]),
    /// [`BuildPackageRequest::check_license`]'s,
    /// [`BuildPackageRequest::check_possible`]'s and the variant rules, all before any site is
    /// contacted; the planner's refusal; the build's errors; `bind`'s refusal;
    /// [`DeployError::ConfirmationRequired`]. No site changed in any case.
    ///
    /// # Panics
    ///
    /// On a Tokio runtime without time enabled (`enable_all` enables it).
    pub async fn install_build(
        &self,
        sites: &SiteManager,
        request: InstallBuildRequest,
        build_reporter: &dyn ProgressReporter,
        site_reporter: &dyn SiteReporter,
    ) -> Result<InstallBuildOutcome> {
        // The build checks all of it too, but only after every site was planned.
        let build = &request.build;
        build.limits.check()?;
        build.check_license(&self.registry, self.cache_dir())?;
        build.check_possible(&self.registry)?;
        let hints = self.plugin_hints()?;
        let selection = self.selection(&build.project, &build.variants, &hints)?;
        let packager = ApvmPackager {
            apvm: self,
            request: build,
            selection: &selection,
            hints: &hints,
            reporter: build_reporter,
        };
        let sources = selection.sources.clone();
        install(sites, &packager, sources, &request, site_reporter).await
    }
}
