//! `apvm wp install`: install plugin zips and apvm builds on many sites
//! (plan §5.3, §6.6, §6.7, §6.9, §6.10, P8.3, P8.6).
//!
//! ```text
//! apvm wp install TARGETS SOURCES [--if-installed fail|skip|replace|reinstall | --force]
//!                 [--activate [--network] [--keep-siblings]] [--no-health-check]
//!                 [--allow-file-mods] RUN
//! SOURCES (at least one): [<PLUGIN> <GIT_REF> [--variants <V>[,<V>]] [-v|--ver <VERSION>] [--no-cache]
//!                          [--repo <DIR> [--uncommitted] | --from-repo <OWNER/REPO>] [--trust-fork]
//!                          [--license <NAME> | --no-license]
//!                          [--container | --no-container]
//!                          [--build-timeout <SECS>] [--build-step-timeout <SECS>]]
//!                         [--zip <FILE>]…
//! ```
//!
//! A build (`<PLUGIN> <GIT_REF>`, the source arguments of `apvm build`)
//! is declared first (the variant rules, plan §6.9: a plugin with several
//! variants needs `--variants`), shown as `Source  …`, planned with the
//! slugs its builder declares, and built only once the plan is confirmed
//! and some site runs a step ([`build`]: never with `--dry-run`; only
//! then is apvm's instance made; a fork PR, an untrusted `--repo` clone or
//! another owner's `--from-repo` repository asks `[y/N]` then, on a
//! terminal, unless `--trust-fork`). `--repo` builds from a local clone
//! (as `apvm build --repo`, never cached): it is opened first, so a path
//! that is no repository is refused (`invalid_input`) before anything
//! else. `--from-repo` builds from another GitHub repository (never
//! cached); a release reference is refused before any site
//! (`invalid_input`). A zip of a slug the build installs too is refused
//! before any site. `--license` puts a stored license into the built zip: it
//! is looked up first of all, as what else was typed may be its key
//! ([`InstallArgs::license`]); its name is shown and logged, never its key.
//! The default license is never used, as a site's own could be lost; that one
//! is set is warned about, unless `--no-license` is given.
//!
//! Each zip is inspected locally first (plan §6.10: one plugin folder, its
//! headers, its variant; a refused zip stops the command, nothing
//! reached) and listed with its slug, variant and version (text; with
//! `--json` its warnings join the document's `warnings`, and the plan and
//! result end with the packages, the build's source and the build:
//! [`json`]); the run log
//! records each package (file, slug, variant, version, size, SHA-256). Per site, under
//! its lock, every package is uploaded to a private staging directory and
//! verified (SHA-256, or size with a warning) before the site's first
//! step, then installed with `wp plugin install <staged> [--force]`
//! (never `--activate`), verified (main file and version), owned like the
//! plugins directory, activated with `--activate` (in `Requires Plugins`
//! order, an active sibling switched off first unless `--keep-siblings`)
//! and boot-checked. `--if-installed` (default `fail`) decides what
//! happens where the plugin is installed; `--force` is `replace`. A
//! package whose `Requires PHP` / `Requires at least` the site does not
//! meet is blocked (`requirements_unmet`); a site that sets
//! `DISALLOW_FILE_MODS` is blocked unless `--allow-file-mods`. `replace`,
//! `reinstall` and a switch ask first. The flow is [`super::lifecycle`]'s.

use std::path::{Path, PathBuf};

use apvm_core::projects::ProjectRegistry;
use apvm_core::{Advisor, BuildLimits, License, LicenseStore, LocalSource};
use apvm_sites::ops::model::{Activation, IfInstalled, OperationRequest, PackageSource};
use apvm_sites::ops::{staging, words};
use apvm_sites::{PluginPackage, printable};
use clap::{Args, ValueEnum};

use self::build::{ApvmPackager, BuildContext, BuildEngine, Place};
use self::json::InContainer;
use super::args::{FileModArgs, RunArgs, TargetArgs};
use super::lifecycle::{self, Job, RunNotes, RunWarning};
use super::list::Context;
use crate::commands::build::advice::on_refusal;
use crate::commands::build::container::BuildContainerArgs;
use crate::commands::build::default_license::NOT_USED;
use crate::commands::build::{OriginArgs, SourceArgs, build_limits, limit_parser, local};
use crate::commands::container::ContainerSettings;
use crate::commands::inventory::{Console, Failure, FlagMap, Terminal, table};
use crate::commands::license::Typed;

pub mod build;
pub mod json;

/// Where the library places refused package sources (`sources[i]`), as
/// `wp install`'s flags ([`name_flags`](crate::commands::inventory::name_flags)).
/// The zips come first, so `sources[i]` is the `i`-th `--zip`; a build's
/// sources follow, declared by its builder (the planner never refuses
/// them by location).
pub const INSTALL_FLAGS: &FlagMap = &[("sources", "--zip")];

/// `--if-installed`: what happens where the plugin is already installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Policy {
    /// Blocked (already_installed): nothing is replaced silently
    Fail,
    /// Skipped on purpose
    Skip,
    /// Files replaced, data and active state kept (asks first)
    Replace,
    /// Uninstalled (data and files), then installed fresh; re-activated
    /// when it was active (asks first)
    Reinstall,
}

impl From<Policy> for IfInstalled {
    /// The library's policy.
    fn from(policy: Policy) -> Self {
        match policy {
            Policy::Fail => Self::Fail,
            Policy::Skip => Self::Skip,
            Policy::Replace => Self::Replace,
            Policy::Reinstall => Self::Reinstall,
        }
    }
}

/// Arguments for `apvm wp install`.
#[derive(Args, Debug)]
// The build's arguments are optional here (clap still requires a flattened
// `Option`'s required arguments): <PLUGIN> needs <GIT_REF>, and the build's
// options need <PLUGIN>.
#[command(
    mut_arg("plugin", |arg| arg.required(false).requires("git_ref").value_parser(plugin_name)),
    mut_arg("git_ref", |arg| arg.required(false).requires("plugin")),
    mut_arg("pkg_version", |arg| arg.requires("plugin").value_name("VERSION")),
    mut_arg("variants", |arg| arg.requires("plugin").help(VARIANTS_HELP).long_help(None)),
    mut_arg("no_cache", |arg| arg.requires("plugin")),
    mut_arg("license", |arg| arg.requires("plugin").help(LICENSE_HELP).long_help(LICENSE_LONG_HELP)),
    mut_arg("no_license", |arg| arg.requires("plugin").help(NO_LICENSE_HELP)),
    mut_arg("trust_fork", |arg| arg.requires("plugin").help(TRUST_FORK_HELP).long_help(TRUST_FORK_LONG_HELP)),
    mut_arg("repo", |arg| arg.requires("plugin").help(REPO_HELP).long_help(REPO_LONG_HELP)),
    mut_arg("container", |arg| arg.requires("plugin").help(CONTAINER_HELP).long_help(CONTAINER_LONG_HELP)),
    mut_arg("no_container", |arg| arg.requires("plugin").help(NO_CONTAINER_HELP)),
    mut_arg("from_repo", |arg| arg.requires("plugin").help(FROM_REPO_HELP).long_help(FROM_REPO_LONG_HELP)),
)]
pub struct InstallArgs {
    /// The sites
    #[command(flatten)]
    targets: TargetArgs,
    /// An apvm build to install: `<PLUGIN> <GIT_REF>` (as `apvm build`),
    /// built once the plan is confirmed (or needs no confirmation) and some
    /// site acts; never with `--dry-run`
    #[command(flatten)]
    build: Option<SourceArgs>,
    /// The build's `--trust-fork`, `--repo`, `--uncommitted`,
    /// `--from-repo` (need `<PLUGIN>`)
    #[command(flatten)]
    origin: OriginArgs,
    /// Where the build's commands run: `--container`, `--no-container` (need
    /// `<PLUGIN>`)
    #[command(flatten)]
    container: BuildContainerArgs,
    /// `--build-timeout`: the longest the build may take in all, in seconds
    /// (needs `<PLUGIN>`)
    #[arg(
        long,
        help = BUILD_TIMEOUT_HELP,
        long_help = BUILD_TIMEOUT_LONG_HELP,
        value_name = "SECS",
        requires = "plugin",
        value_parser = limit_parser,
        default_value_t = BuildLimits::DEFAULT_BUILD.as_secs()
    )]
    build_timeout: u64,
    /// `--build-step-timeout`: the longest one step of the build may take, in
    /// seconds (needs `<PLUGIN>`)
    #[arg(
        long,
        help = BUILD_STEP_TIMEOUT_HELP,
        long_help = BUILD_STEP_TIMEOUT_LONG_HELP,
        value_name = "SECS",
        requires = "plugin",
        value_parser = limit_parser,
        default_value_t = BuildLimits::DEFAULT_STEP.as_secs()
    )]
    build_step_timeout: u64,
    /// A plugin zip to install (repeatable); inspected locally before any
    /// site is reached
    #[arg(long = "zip", value_name = "FILE", required_unless_present = "plugin")]
    zips: Vec<PathBuf>,
    /// Where the plugin is already installed: fail (default), skip,
    /// replace (files; data and active state kept) or reinstall (data and
    /// files)
    #[arg(long, value_name = "POLICY", value_enum, conflicts_with = "force")]
    if_installed: Option<Policy>,
    /// Replace an installed plugin's files (= --if-installed replace)
    #[arg(long)]
    force: bool,
    /// Activate each plugin after installing it (then check that WordPress
    /// boots); an active sibling is switched off first unless
    /// --keep-siblings
    #[arg(long)]
    activate: bool,
    /// With --activate: network-activate (multisite only)
    #[arg(long, requires = "activate")]
    network: bool,
    /// With --activate: keep an active sibling (BackWPup free next to pro)
    /// active instead of switching it off, and allow activating siblings
    /// together
    #[arg(long, requires = "activate")]
    keep_siblings: bool,
    /// Skip the check that WordPress still boots after each activation
    #[arg(long)]
    no_health_check: bool,
    /// `--allow-file-mods`
    #[command(flatten)]
    file_mods: FileModArgs,
    /// How the run goes
    #[command(flatten)]
    run: RunArgs,
}

/// `<PLUGIN>` in `wp install`: a name, not a zip file (whose path a user
/// may type without `--zip`).
///
/// # Arguments
///
/// * `value` - What was typed
///
/// # Errors
///
/// A value ending in `.zip`, with the hint to use `--zip`.
fn plugin_name(value: &str) -> Result<String, String> {
    if value.to_ascii_lowercase().ends_with(".zip") {
        return Err("a plugin zip file: did you mean --zip <FILE>?".into());
    }
    Ok(value.to_string())
}

/// `--license`'s help in `wp install` (`apvm build`'s is about the zip it
/// delivers).
const LICENSE_HELP: &str = "With <PLUGIN>: put this stored WP Rocket license into the zip \
     installed (see `apvm license`)";

/// `--license`'s long help in `wp install`.
const LICENSE_LONG_HELP: &str = "With <PLUGIN>: put this stored WP Rocket license into the zip \
     installed (see `apvm license`)\n\n\
     Only for wp-rocket. The license is looked up before any site is reached; the zip is built \
     once the plan is confirmed. The build is cached without the license, and the zip with the \
     key is removed from this machine and from the server's temporary folder at the end of the \
     run. After Ctrl-C or a kill it can stay on either, private to its owner, until an install \
     a day later removes it (on Windows, delete it here yourself).\n\n\
     On the site, WP_ROCKET_KEY and WP_ROCKET_EMAIL in wp-config.php win over it. Over the same \
     version WP Rocket does not check the key: a site without a license stays unlicensed until \
     WP Rocket's settings are saved. A site that already has a license may keep it. To avoid \
     both, install with --if-installed reinstall, which deletes WP Rocket's data.\n\n\
     A default license (see `apvm license default`) is never used here.";

/// `--no-license`'s help in `wp install` (`apvm build`'s is about the zip it
/// delivers).
const NO_LICENSE_HELP: &str = "With <PLUGIN>: say nothing about the default license (see `apvm \
     license default`), which installs never use";

/// `--trust-fork`'s help in `wp install` (`apvm build`'s does not say
/// that `-y` never approves; "local clone" is `--repo`'s, "another
/// owner's repository" `--from-repo`'s).
const TRUST_FORK_HELP: &str = "With <PLUGIN>: build a fork PR or repository of another owner or \
     an untrusted local clone without asking (scripts, CI); -y does not approve it";

/// `--trust-fork`'s long help in `wp install`.
const TRUST_FORK_LONG_HELP: &str = "With <PLUGIN>: build code that doesn't come from the \
     plugin's registry owner (a fork PR of another owner, a local clone of another origin, \
     another owner's GitHub repository) without asking (scripts, CI)\n\n\
     Without it, such a build asks [y/N] once the plan is confirmed and before any site is \
     changed, showing where the code comes from and its commit; a yes approves that commit \
     only, for this run. Unless stdin and stderr are terminals nothing is asked and the \
     install fails (not_approved); -y answers the plan's question, never this one. Building \
     runs that code's own npm/composer scripts: on this system with your permissions, only \
     without well-known credential variables (GITHUB_TOKEN, SSH_AUTH_SOCK, …); with \
     --container away from your files, keys and token, but not from your network.";

/// `--container`'s help in `wp install` (`apvm build`'s doesn't say that a
/// site gets the zip, nor when the build runs).
const CONTAINER_HELP: &str = "With <PLUGIN>: run the plugin's build commands in a throwaway \
     container (Docker or Podman)";

/// `--container`'s long help in `wp install`.
const CONTAINER_LONG_HELP: &str = "With <PLUGIN>: run the plugin's build commands in a \
     throwaway container (Docker or Podman)\n\n\
     As `apvm build --container` (see its help): with the lowest PHP the plugin supports; its \
     npm/composer scripts cannot read your files, keys or token, but they reach the internet, \
     your network and services on this machine. The sites get the zip they made: untrusted code \
     still asks first (see --trust-fork).\n\n\
     Docker or Podman is asked once the plan is confirmed; without one nothing is built and no \
     site is changed. A cached build needs neither, and a release is only downloaded. Not \
     where apvm runs in a container itself: refused before any site is reached.\n\n\
     Make it the default with `apvm config set container true`, for `apvm build` too \
     (recommended on Windows).";

/// `--no-container`'s help in `wp install`.
const NO_CONTAINER_HELP: &str = "With <PLUGIN>: build on this system, though `container` is \
     true in config";

/// `--repo`'s help in `wp install` (`apvm build`'s names `--warm-cache`,
/// which `wp install` does not take).
const REPO_HELP: &str = "With <PLUGIN>: build from this local clone instead of GitHub (never \
     cached)";

/// `--repo`'s long help in `wp install`.
const REPO_LONG_HELP: &str = "With <PLUGIN>: build from this local clone instead of GitHub \
     (never cached)\n\n\
     <GIT_REF> is resolved in the clone (HEAD, a branch, a tag, a SHA, origin/x); the clone \
     is only read. Any directory inside it works (relative to the current directory): the \
     repository's root is used and shown. It is opened before any site is reached: a path \
     that is no repository is refused (invalid_input). A clone that may not hold the \
     registry repository's code asks first once the plan is confirmed (see --trust-fork). \
     --no-cache is accepted but changes nothing.";

/// `--from-repo`'s help in `wp install` (`apvm build`'s names
/// `--warm-cache`, which `wp install` does not take).
const FROM_REPO_HELP: &str = "With <PLUGIN>: build from another GitHub repository, OWNER/REPO \
     (never cached)";

/// `--from-repo`'s long help in `wp install`.
const FROM_REPO_LONG_HELP: &str = "With <PLUGIN>: build from another GitHub repository, \
     OWNER/REPO (never cached)\n\n\
     <GIT_REF> (a PR, branch, tag or commit) is resolved in that repository and built at the \
     commit it resolves to; a release (release:…) is refused before any site is reached \
     (invalid_input). A repository of the registry repository's owner is trusted; another \
     owner's asks first once the plan is confirmed (see --trust-fork). A private one needs a \
     token that can read it. Conflicts with --repo.";

/// `--build-timeout`'s help (a constant, as rustdoc takes a bare `<PLUGIN>`
/// in a doc comment for an HTML tag).
const BUILD_TIMEOUT_HELP: &str = "With <PLUGIN>: stop the build when it takes longer than this \
     in all, in seconds (at most 86400: 24 h)";

/// `--build-timeout`'s long help.
const BUILD_TIMEOUT_LONG_HELP: &str = "With <PLUGIN>: stop the build when it takes longer than \
     this in all, in seconds (at most 86400: 24 h)\n\n\
     Limits the build only, not the work on the sites; starts anew once you approve untrusted \
     code. Waiting for another build of the same artifacts counts: at most a quarter of this \
     time, or --build-step-timeout if shorter (15 min by default). Opening the --repo clone \
     comes before the build and is stopped when it alone takes this long.";

/// `--build-step-timeout`'s help.
const BUILD_STEP_TIMEOUT_HELP: &str = "With <PLUGIN>: stop the build when one of its steps takes \
     longer than this, in seconds (at most 86400: 24 h)";

/// `--build-step-timeout`'s long help.
const BUILD_STEP_TIMEOUT_LONG_HELP: &str = "With <PLUGIN>: stop the build when one of its steps \
     takes longer than this, in seconds (at most 86400: 24 h)\n\n\
     The steps of `apvm build --step-timeout`, opening the --repo clone included. \
     --build-timeout still ends the whole build: raise both for a step that needs longer than \
     that.";

/// `--variants`' help in `wp install` (`apvm build`'s defaults to the
/// builder's variants; an install never chooses silently, plan §6.9).
const VARIANTS_HELP: &str = "With <PLUGIN>: comma-separated variants to install, required for a \
     plugin with several (e.g. --variants free,pro-en)";

impl InstallArgs {
    /// Whether the command installs an apvm build (`<PLUGIN> <GIT_REF>`),
    /// so it needs an apvm instance ([`BuildContext`]).
    pub fn builds(&self) -> bool {
        self.build.is_some()
    }

    /// Run `apvm wp install` on the real terminal: inspect the zips and
    /// declare the build, list them (text only), then plan, confirm, build
    /// (only when some site runs a step) and apply.
    ///
    /// # Arguments
    ///
    /// * `context` - The inventory, log directory and hints
    /// * `control_dir` - Where shared SSH connections' sockets go
    /// * `build` - The apvm instance and `--verbose`, when [`Self::builds`]
    ///
    /// # Errors
    ///
    /// An unusable `--license`, or a value that holds a stored key beside it
    /// (`invalid_input`), a container that is not possible here or
    /// for the plugin (`container_unavailable`, `container_failed`), a `--repo`
    /// that is no usable repository (`invalid_input`), a refused zip
    /// (`package_invalid`) or build declaration (the variant
    /// rules), exit 1, nothing reached; a failed build (`build_failed`,
    /// nothing changed) or a refused one (`not_approved`: code not
    /// approved, such as a fork PR; nothing changed); or the run's
    /// [`Failure`].
    pub async fn execute(
        &self,
        context: &Context<'_>,
        control_dir: &Path,
        build: Option<BuildContext>,
    ) -> Result<(), Failure> {
        let registry = ProjectRegistry::with_known_projects();
        let job = self.prepared(context, &registry, build).await;
        let job = job.map(|(job, notes, packager)| {
            let wrap = move |sites| BuildEngine::new(sites, packager);
            (job, notes, wrap)
        });
        lifecycle::execute_or_refuse_with(job, self.run.json, context, control_dir).await
    }

    /// Everything the run needs before any site is reached: the license
    /// ([`Self::license`]; first, as all errors after it may repeat what was
    /// typed), where the build runs ([`Self::placed`]), `--repo` opened (once:
    /// its root goes to the build and to the run log), the packager, then the
    /// job and its notes ([`Self::prepare`]).
    ///
    /// # Arguments
    ///
    /// * `context` - The plugin hints
    /// * `registry` - apvm's projects (the build's declaration)
    /// * `build` - What the caller made for [`Self::builds`]
    ///
    /// # Errors
    ///
    /// [`Self::license`]'s, [`Self::local_source`]'s, [`Self::packager`]'s,
    /// [`Self::prepare`]'s.
    async fn prepared(
        &self,
        context: &Context<'_>,
        registry: &ProjectRegistry,
        build: Option<BuildContext>,
    ) -> Result<(Job<'static>, RunNotes, Option<ApvmPackager>), Failure> {
        let license = self.license(registry, build.as_ref())?;
        let default_unused = self.leaves_default_out(registry, build.as_ref());
        let place = self.placed(registry, build.as_ref());
        let local = self.local_source().await?;
        let build = self.packager(build, local, license, place)?;
        let shown = (build.as_ref()).map(|(source, packager)| (*source, packager));
        let mut terminal = Terminal::new();
        let console = &mut terminal.console();
        let prepared = self.prepare(context, registry, shown, default_unused, console);
        let (job, notes) = prepared.await?;
        Ok((job, notes, build.map(|(_, packager)| packager)))
    }

    /// The license to put into the build (`--license`), once it is known that
    /// nothing typed holds a stored key and that the build can take it
    /// ([`check_license`](apvm_core::BuildPackageRequest::check_license)).
    ///
    /// # Arguments
    ///
    /// * `registry` - apvm's projects
    /// * `build` - The license file and the cache directory
    ///
    /// # Returns
    ///
    /// `None` without `--license`: neither file is read then.
    ///
    /// # Errors
    ///
    /// Those of [`SourceArgs::stored_license`] (nothing typed is repeated)
    /// and of the check; the config file's.
    fn license(
        &self,
        registry: &ProjectRegistry,
        build: Option<&BuildContext>,
    ) -> Result<Option<License>, Failure> {
        let (Some(source), Some(build)) = (&self.build, build) else {
            return Ok(None);
        };
        let license = source.stored_license(&build.licenses, &self.typed(registry))?;
        let Some(license) = license else {
            return Ok(None);
        };
        let request = build::build_request(source).license(Some(license.clone()));
        request.check_license(registry, &(build.cache_dir)()?)?;
        Ok(Some(license))
    }

    /// Where the build runs ([`BuildContainerArgs::place`]), fixed before the
    /// plan, which shows it. Asks no engine.
    ///
    /// # Arguments
    ///
    /// * `registry` - apvm's projects
    /// * `build` - Reads the config file's settings, and tells whether apvm is
    ///   in a container
    ///
    /// # Returns
    ///
    /// The place, and why the config file could not be read: a plan needs none,
    /// so that only stops the build ([`ApvmPackager::placed`]), and is warned
    /// about before the plan ([`ApvmPackager::config_warning`]). `None` without
    /// a build: the file is not read then.
    fn placed(&self, registry: &ProjectRegistry, build: Option<&BuildContext>) -> Option<Place> {
        let (source, build) = (self.build.as_ref()?, build?);
        let (settings, unreadable) = match (build.containers)() {
            Ok(settings) => (settings, None),
            Err(failure) => (ContainerSettings::default(), Some(failure)),
        };
        let placed = self.container.place(&settings, build.is_inside);
        // An unknown plugin is refused later
        let advisor = registry.get(&source.plugin).map(|project| {
            let (is_inside, recommend) = (build.is_inside, build.recommend);
            (self.container).advisor(&placed, project, &settings, is_inside, recommend)
        });
        Some(Place {
            advisor: advisor.unwrap_or_else(|_| Advisor::warn_only()),
            placed,
            is_unknown: unreadable.is_some() && self.container.asked().is_none(),
            unreadable,
        })
    }

    /// Whether a default license is set that the build could take, and nothing
    /// says that it is known to be left out: no `--license`, no `--no-license`.
    /// The license files are not read.
    ///
    /// # Arguments
    ///
    /// * `registry` - apvm's projects
    /// * `build` - The license file
    fn leaves_default_out(&self, registry: &ProjectRegistry, build: Option<&BuildContext>) -> bool {
        let (Some(source), Some(build)) = (&self.build, build) else {
            return false;
        };
        source.license.is_none()
            && !source.no_license
            && registry.takes_license(&source.plugin)
            && LicenseStore::new(&build.licenses).has_default()
    }

    /// All that was typed and is shown, logged or repeated in an error, but
    /// for what [`SourceArgs::typed`] leaves out.
    ///
    /// # Arguments
    ///
    /// * `registry` - The plugins apvm knows
    pub fn typed(&self, registry: &ProjectRegistry) -> Vec<Typed> {
        // Every field is named, so that a new one is not forgotten.
        let Self {
            targets,
            build,
            origin,
            container: _,
            build_timeout: _,
            build_step_timeout: _,
            zips,
            if_installed: _,
            force: _,
            activate: _,
            network: _,
            keep_siblings: _,
            no_health_check: _,
            file_mods: _,
            run: _,
        } = self;
        let build = build.as_ref().map(|source| source.typed(registry));
        let zips = zips.iter().map(|zip| ("--zip", zip.into())).collect();
        [
            build.unwrap_or_default(),
            targets.typed(),
            origin.typed(),
            zips,
        ]
        .concat()
    }

    /// The build's local clone (`--repo`, its absolute root; a relative
    /// path resolves against the current directory), opened read-only;
    /// `None` without `--repo` (clap ties `--repo` to `<PLUGIN>`).
    ///
    /// # Errors
    ///
    /// [`Failure::Core`]: [`apvm_core::Error::LocalRepo`]
    /// (`invalid_input`) for a path that is no usable repository;
    /// [`apvm_core::Error::Git`] when `git` can't be run;
    /// [`apvm_core::Error::BuildTimedOut`] (`build_timed_out`) when it takes
    /// longer than either of [`Self::limits`].
    async fn local_source(&self) -> Result<Option<LocalSource>, Failure> {
        let origin = local::open_origin(&self.origin, self.limits()).await?;
        Ok(origin.as_ref().map(local::source))
    }

    /// How long the build may take, and opening its `--repo` clone before
    /// it: `--build-timeout` in all, `--build-step-timeout` for each step.
    fn limits(&self) -> BuildLimits {
        build_limits(self.build_timeout, self.build_step_timeout)
    }

    /// The build's arguments and its packager (`None` without a build),
    /// which makes apvm's instance only when the build starts: one value,
    /// so a build always has the request it is shown and logged with.
    ///
    /// # Arguments
    ///
    /// * `build` - What the caller made for [`Self::builds`]
    /// * `local` - The opened `--repo` ([`Self::local_source`])
    /// * `license` - The license ([`Self::license`])
    /// * `place` - Where it runs ([`Self::placed`])
    ///
    /// # Errors
    ///
    /// An internal error when a build has no context (not expected).
    fn packager(
        &self,
        build: Option<BuildContext>,
        local: Option<LocalSource>,
        license: Option<License>,
        place: Option<Place>,
    ) -> Result<Option<(&SourceArgs, ApvmPackager)>, Failure> {
        let Some(source) = &self.build else {
            return Ok(None);
        };
        let (Some(build), Some(place)) = (build, place) else {
            return Err(Failure::Sites(apvm_sites::Error::Internal {
                context: "installing a build",
                reason: "no apvm instance was given".into(),
            }));
        };
        let packager = ApvmPackager::new(build, source, &self.origin, self.run.json);
        let packager = packager.local(local).limits(self.limits());
        let packager = packager.license(license).placed(place);
        Ok(Some((source, packager)))
    }

    /// Inspect the zips and declare the build (both refused before any
    /// site is reached, as is a zip of a slug the build installs), show
    /// them (text only), and make the job and its run notes. `--ver` that
    /// the builder ignores, a default license that is not used and a config
    /// file that will stop the build are warned
    /// about here and join the notes (the run has a console of its own, so a
    /// notice told on this one is lost).
    ///
    /// # Arguments
    ///
    /// * `context` - The plugin hints
    /// * `registry` - apvm's projects (the build's declaration)
    /// * `build` - The build's arguments and its packager (whose request is
    ///   shown as `Source` and logged), when the command has a build
    /// * `default_unused` - [`Self::leaves_default_out`]
    /// * `console` - Where the packages, the source and warnings go
    ///
    /// # Errors
    ///
    /// The first refused zip; a release reference with `--from-repo`
    /// (`invalid_input`); the build's declaration refused; a plugin that
    /// cannot be built on this platform (`build_failed`) or in the container
    /// asked for; a zip and the
    /// build of one slug (`variant_conflict`).
    async fn prepare(
        &self,
        context: &Context<'_>,
        registry: &ProjectRegistry,
        build: Option<(&SourceArgs, &ApvmPackager)>,
        default_unused: bool,
        console: &mut Console<'_>,
    ) -> Result<(Job<'static>, RunNotes), Failure> {
        let packages = staging::inspect_all(&self.zips, context.hints).await?;
        let build = match build {
            Some((source, packager)) => {
                let request = packager.request();
                build::refuse_release_from_repo(request)?;
                let declared = build::declared(registry, source)?;
                // What rules out one place says nothing of the other
                if packager.in_container() != InContainer::Unknown
                    && let Err(error) = request.check_possible(registry)
                {
                    return Err(refused(error, packager.advisor(), &request.project).await);
                }
                Some((source, packager, declared))
            }
            None => None,
        };
        if let Some((source, _, declared)) = &build {
            refuse_zip_of_built_slug(&packages, source, declared)?;
        }
        if !packages.is_empty() {
            show_packages(&packages, self.run.json, console);
        }
        let mut notes = run_notes(&packages);
        let mut builds = Vec::new();
        if let Some((source, packager, declared)) = build {
            let version = ignored_version(registry, source);
            for warning in version
                .into_iter()
                .chain(default_unused.then(unused_default))
            {
                console.warn(&warning.message);
                notes.warnings.push(warning);
            }
            if let Some((line, warning)) = packager.config_warning() {
                console.warn(&line);
                notes.warnings.push(warning);
            }
            if !self.run.json {
                let in_container = packager.in_container();
                console.print(&build::source_text(packager.request(), in_container));
            }
            notes.log.push(packager.log_line());
            builds = declared;
        }
        Ok((self.job(packages, builds), notes))
    }

    /// The `--if-installed` policy (`--force` is `replace`; default
    /// `fail`).
    fn policy(&self) -> IfInstalled {
        match (self.force, self.if_installed) {
            (true, _) => IfInstalled::Replace,
            (false, Some(policy)) => policy.into(),
            (false, None) => IfInstalled::Fail,
        }
    }

    /// The activation `--activate` asks for, if it does.
    fn activation(&self) -> Option<Activation> {
        self.activate.then_some(Activation {
            network: self.network,
            keep_siblings: self.keep_siblings,
        })
    }

    /// The job these arguments make with the inspected `packages` and the
    /// build's declared sources (after the zips, see [`INSTALL_FLAGS`]).
    ///
    /// # Arguments
    ///
    /// * `packages` - The zips, inspected, in the order given
    /// * `builds` - The build's sources ([`build::declared`]), if any
    fn job(&self, packages: Vec<PluginPackage>, builds: Vec<PackageSource>) -> Job<'static> {
        let zips = packages.into_iter().map(PackageSource::zip);
        Job {
            request: OperationRequest::Install {
                sources: zips.chain(builds).collect(),
                policy: self.policy(),
                activate: self.activation(),
                health_check: !self.no_health_check,
            },
            options: self.file_mods.options(),
            targets: self.targets.targets(),
            run: self.run,
            flags: INSTALL_FLAGS,
        }
    }
}

/// The refusal of a build that is not possible here, with the advice to use a
/// container if that can be followed.
///
/// # Arguments
///
/// * `error` - Why it is not possible
/// * `advisor` - Whether a container may be recommended, and its engine
/// * `plugin` - The plugin's name
async fn refused(error: apvm_core::Error, advisor: &Advisor, plugin: &str) -> Failure {
    let advice = on_refusal(&error, advisor, |project| project.name == plugin).await;
    let failure = Failure::from(error);
    match advice {
        Some(advice) => failure.advised(advice),
        None => failure,
    }
}

/// Refuse a zip whose slug the build installs too (one source per slug
/// and site): before any site, naming the zip and the build, instead of
/// the planner's per-site `variant_conflict` after connecting.
///
/// # Arguments
///
/// * `packages` - The inspected zips
/// * `source` - The build arguments
/// * `declared` - The build's declared sources
///
/// # Errors
///
/// `variant_conflict` for the first such zip.
fn refuse_zip_of_built_slug(
    packages: &[PluginPackage],
    source: &SourceArgs,
    declared: &[PackageSource],
) -> Result<(), Failure> {
    let built = declared.iter().filter_map(|source| source.slug().ok());
    let built: Vec<_> = built.collect();
    let Some((package, slug)) = packages.iter().find_map(|package| {
        (built.iter())
            .find(|slug| slug.as_str() == package.slug())
            .map(|slug| (package, slug))
    }) else {
        return Ok(());
    };
    Err(Failure::SourceConflict(format!(
        "--zip {} and the build {} {} both install plugin {}: give one of them",
        words::log_quoted(&package.path().display().to_string()),
        printable(&source.plugin),
        words::log_quoted(&source.git_ref),
        printable(slug.as_str()),
    )))
}

/// The `version_ignored` warning, worded as `apvm build`'s, when `--ver`
/// is given for a plugin whose builder takes its version from the source
/// only.
///
/// # Arguments
///
/// * `registry` - apvm's projects
/// * `source` - The build arguments
fn ignored_version(registry: &ProjectRegistry, source: &SourceArgs) -> Option<RunWarning> {
    let project = registry.get(&source.plugin).ok()?;
    source
        .version_ignored(project.builder.as_ref())
        .then(|| RunWarning {
            kind: "version_ignored",
            file: None,
            message: format!(
                "--ver ignored for '{}' (version is embedded in source)",
                printable(&source.plugin)
            ),
        })
}

/// The warning that a default license is set, but not used.
fn unused_default() -> RunWarning {
    RunWarning {
        kind: NOT_USED,
        file: None,
        message: "the default license is not used for installs: pass --license <NAME> to put one \
                  on the sites, or --no-license"
            .into(),
    }
}

/// Show the inspected packages: as text ([`packages_text`]) on the output,
/// or with `--json` only their warnings, on the diagnostics (stdout holds
/// only the JSON document, whose `warnings` carry them too:
/// [`run_notes`]).
///
/// # Arguments
///
/// * `packages` - The inspected zips
/// * `json` - `--json`
/// * `console` - Where they go
fn show_packages(packages: &[PluginPackage], json: bool, console: &mut Console<'_>) {
    if !json {
        console.print(&packages_text(packages));
        return;
    }
    for warning in package_warnings(packages) {
        console.warn(&warning.line());
    }
}

/// What the packages add to the run: their warnings for `--json`
/// (`package_symlinks`, `package_several_plugin_files`,
/// `package_ambiguous_variant`, with the file) and one run log line per
/// package (`package <n>: --zip <record>`, [`words::package_record`]).
///
/// # Arguments
///
/// * `packages` - The inspected zips, in the order given
fn run_notes(packages: &[PluginPackage]) -> RunNotes {
    let log = packages
        .iter()
        .enumerate()
        .map(|(index, package)| {
            format!(
                "package {}: --zip {}",
                index + 1,
                words::package_record(package)
            )
        })
        .collect();
    let warnings = package_warnings(packages);
    RunNotes { warnings, log }
}

/// The packages in text: `Packages`, a `PLUGIN VARIANT VERSION FILE`
/// table with one row per zip, then each package warning (`warn: <file>:
/// …`), then a blank line. Everything read from a zip is escaped.
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn packages_text(packages: &[PluginPackage]) -> String {
    let header = ["PLUGIN", "VARIANT", "VERSION", "FILE"].map(String::from);
    let rows: Vec<Vec<String>> = std::iter::once(header.to_vec())
        .chain(packages.iter().map(|package| {
            vec![
                printable(package.slug()),
                words::package_variant_text(package),
                words::package_version_text(package),
                file_text(package),
            ]
        }))
        .collect();
    let mut text = format!("Packages\n{}", table("  ", &rows));
    for warning in package_warnings(packages) {
        text.push_str(&format!("  warn: {}\n", warning.line()));
    }
    text.push('\n');
    text
}

/// The zip's path as given, escaped: for a terminal.
///
/// # Arguments
///
/// * `package` - The inspected zip
fn file_text(package: &PluginPackage) -> String {
    printable(&package.path().display().to_string())
}

/// Every package warning, in package order. The library quotes and escapes
/// the entry names in its words.
///
/// # Arguments
///
/// * `packages` - The inspected zips
fn package_warnings(packages: &[PluginPackage]) -> Vec<RunWarning> {
    packages
        .iter()
        .flat_map(|package| {
            let file = package.path().display().to_string();
            package.warnings().iter().map(move |warning| RunWarning {
                kind: words::package_warning_kind(warning),
                file: Some(file.clone()),
                message: printable(&warning.to_string()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
