//! Install execution (plan §6.7, §6.6): the packages of a site's install
//! steps are staged once, before the site's first step, so nothing of an
//! item runs (a reinstall's deactivation and uninstall included) unless its
//! package is on the server and verified; the executor then runs `wp
//! plugin install <staged zip> [--force]` as an ordinary verified step.
//!
//! Lifecycle per site run ([`with_staging`], the one scope helper that
//! owns the directory):
//!
//! ```text
//! no install step ──────────────────────────────► steps (no staging)
//! staging unusable (StagingSite) / lock lost / create fails
//!     ──► every package unstaged ──► steps (their items blocked)
//! created ──► upload each package (space, send, verify; the lock kept
//!     before each call; a failure of the package, its zip or its staging
//!     unstages it, a transport failure or a lost lock the rest too)
//!     ──► steps ──► in flight? leave (24 h sweep) : remove
//! ```
//!
//! Each kind of staging call is reported under its own label
//! ([`CREATE`], [`SPACE`], [`UPLOAD`], [`VERIFY`], [`REMOVE`]).
//!
//! Every path after a successful create reaches [`Staging::remove`] or
//! [`Staging::leave`]; only a panic drops it (the sweep removes it).
//! Pure decisions: [`sources_to_stage`], [`install_timeout`],
//! [`Uploads::unstaged_of`], [`stops_the_rest`].

use std::collections::BTreeMap;
use std::time::Duration;

use crate::error::{Code, Error};
use crate::ops::apply::{Executed, Heartbeat, lock_lost};
use crate::ops::events::Recorder;
use crate::ops::model::{Action, SitePlan};
use crate::ops::plan::PlannedSource;
use crate::ops::report::SiteError;
use crate::ops::staging::{StagedPackage, Staging, StagingSite, StagingWarning};
use crate::package::PluginPackage;
use crate::progress::{SiteEvent, SiteReporter};

#[cfg(test)]
pub(crate) mod tests;

/// The shortest time an install may run (plan §6.1 item 7).
pub(crate) const INSTALL_TIMEOUT: Duration = Duration::from_secs(900);

/// The label of the staging directory's creation (with the sweep).
pub(crate) const CREATE: &str = "staging create";
/// The label of a package's free-space check.
pub(crate) const SPACE: &str = "staging space";
/// The label of a package's upload.
pub(crate) const UPLOAD: &str = "staging upload";
/// The label of an uploaded package's size and checksum check.
pub(crate) const VERIFY: &str = "staging verify";
/// The label of the staging directory's removal.
pub(crate) const REMOVE: &str = "staging remove";

/// How long an install may run: the site's command timeout when it is
/// longer than [`INSTALL_TIMEOUT`], else that (plan P1.3's open question,
/// decided in P8.2: a site's `command_timeout_secs` can only lengthen it, as
/// unzipping and copying a plugin takes longer than an ordinary command).
///
/// # Arguments
///
/// * `command` - The site's command timeout
pub(crate) fn install_timeout(command: Duration) -> Duration {
    command.max(INSTALL_TIMEOUT)
}

/// The sources a site's plan installs for the items still acting, each
/// once, in step order.
///
/// # Arguments
///
/// * `plan` - The site's plan (only acting items have steps)
/// * `acting` - Whether an item (by index) may still run (one blocked
///   before staging, such as by `DISALLOW_FILE_MODS`, stages nothing)
pub(crate) fn sources_to_stage(plan: &SitePlan, acting: impl Fn(usize) -> bool) -> Vec<usize> {
    let mut sources = Vec::new();
    for step in plan.steps.iter().filter(|step| acting(step.item)) {
        if let Action::Install { source, .. } = step.action
            && !sources.contains(&source)
        {
            sources.push(source);
        }
    }
    sources
}

/// Why a package is not on the server: the stable code and a message for
/// the items that need it (`blocked`: none of their steps ran).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Unstaged {
    /// The stable code (`staging_failed`, `upload_corrupted`,
    /// `insufficient_space`, `site_locked`, `ssh_*`, …).
    pub(crate) code: Code,
    /// Why, in words.
    pub(crate) message: String,
}

impl Unstaged {
    /// A package that could not be staged because of `error`.
    ///
    /// # Arguments
    ///
    /// * `error` - Why
    fn of(error: &SiteError) -> Self {
        Self {
            code: error.code,
            message: format!("the package could not be staged: {}", error.message),
        }
    }
}

/// What staging left for each source: staged and verified, or why not.
#[derive(Debug, Default)]
pub(crate) struct Uploads {
    /// Staged and verified, by source.
    staged: BTreeMap<usize, StagedPackage>,
    /// Not staged, by source.
    unstaged: BTreeMap<usize, Unstaged>,
}

impl Uploads {
    /// The staged package of `source`, if it was staged.
    ///
    /// # Arguments
    ///
    /// * `source` - An [`Action::Install`]'s `source`
    pub(crate) fn staged(&self, source: usize) -> Option<&StagedPackage> {
        self.staged.get(&source)
    }

    /// Why the first of `sources` that is not staged is not.
    ///
    /// # Arguments
    ///
    /// * `sources` - An item's install sources
    pub(crate) fn unstaged_of(
        &self,
        sources: impl IntoIterator<Item = usize>,
    ) -> Option<&Unstaged> {
        sources
            .into_iter()
            .find_map(|source| self.unstaged.get(&source))
    }

    /// Mark every source of `sources` not decided yet as `why`.
    ///
    /// # Arguments
    ///
    /// * `sources` - The sources
    /// * `why` - Why they are not staged
    fn unstage_rest(&mut self, sources: &[usize], why: &Unstaged) {
        for source in sources {
            if !self.staged.contains_key(source) {
                self.unstaged.entry(*source).or_insert_with(|| why.clone());
            }
        }
    }
}

/// Whether `error`, from staging one package, means no further package
/// can be staged: a transport failure (the server is likely unreachable).
/// A failure of the package itself (its local zip unreadable,
/// [`Error::UploadSource`]; a value refused, [`Error::InvalidInput`]) or of
/// its staging (space, checksum, the upload command: [`Error::Staging`])
/// stops only that package.
///
/// # Arguments
///
/// * `error` - Why the package was not staged
pub(crate) fn stops_the_rest(error: &Error) -> bool {
    !matches!(
        error,
        Error::Staging(_) | Error::UploadSource { .. } | Error::InvalidInput { .. }
    )
}

/// Why one package's staging stopped.
enum Halt {
    /// The package was not staged: [`stops_the_rest`] says whether the
    /// others may still be.
    Failed(Error),
    /// The lock is no longer this run's: nothing more is staged.
    LockLost(Unstaged),
}

/// What staging one site run needs.
pub(crate) struct Stage<'a> {
    /// The site's server, each call reported under its kind's label.
    pub(crate) recorder: &'a Recorder<'a>,
    /// The site's staging settings, or why it has none.
    pub(crate) site: Result<StagingSite, SiteError>,
    /// The batch's sources.
    pub(crate) sources: &'a [PlannedSource],
    /// The sources to stage ([`sources_to_stage`]).
    pub(crate) wanted: Vec<usize>,
    /// Keeps the site lock (`None`: no lock).
    pub(crate) heartbeat: Option<&'a dyn Heartbeat>,
    /// Receives the progress steps.
    pub(crate) reporter: &'a dyn SiteReporter,
    /// The site id.
    pub(crate) site_id: &'a str,
}

impl<'a> Stage<'a> {
    /// Create the staging directory and upload every wanted package,
    /// keeping the lock before each call that may take a call's time.
    ///
    /// # Returns
    ///
    /// The directory, when it was created (the caller must remove or
    /// leave it), and what happened to each package.
    async fn open(self) -> (Option<Staging<'a>>, Uploads) {
        let mut uploads = Uploads::default();
        if self.wanted.is_empty() {
            return (None, uploads);
        }
        let site = match self.site.clone() {
            Ok(site) => site,
            Err(error) => {
                uploads.unstage_rest(&self.wanted, &Unstaged::of(&error));
                return (None, uploads);
            }
        };
        if let Err(why) = self.keep().await {
            uploads.unstage_rest(&self.wanted, &why);
            return (None, uploads);
        }
        self.progress(format!("staging {} package(s)", self.wanted.len()));
        self.recorder.relabel(CREATE);
        let mut staging = match Staging::create(self.recorder, site).await {
            Ok(staging) => staging,
            Err(error) => {
                uploads.unstage_rest(&self.wanted, &Unstaged::of(&SiteError::from(&error)));
                return (None, uploads);
            }
        };
        for &source in &self.wanted {
            if let Err(why) = self.upload(&mut staging, source, &mut uploads).await {
                uploads.unstage_rest(&self.wanted, &why);
                break;
            }
        }
        (Some(staging), uploads)
    }

    /// Upload source `source` into `staging`, recording the outcome.
    ///
    /// # Arguments
    ///
    /// * `staging` - The site's staging directory
    /// * `source` - The source
    /// * `uploads` - Receives its outcome
    ///
    /// # Errors
    ///
    /// Why no further package can be staged: the lock is lost, or the
    /// transport failed ([`stops_the_rest`]).
    async fn upload(
        &self,
        staging: &mut Staging<'_>,
        source: usize,
        uploads: &mut Uploads,
    ) -> std::result::Result<(), Unstaged> {
        let Some(package) = self.sources.get(source).and_then(PlannedSource::package) else {
            let error = SiteError::new(Code::InvalidInput, "the source has no package");
            uploads.unstaged.insert(source, Unstaged::of(&error));
            return Ok(());
        };
        self.progress(format!("uploading {}", describe(package)));
        match self.put(staging, package).await {
            Ok(staged) => {
                uploads.staged.insert(source, staged);
                Ok(())
            }
            Err(Halt::LockLost(why)) => Err(why),
            Err(Halt::Failed(error)) => {
                let why = Unstaged::of(&SiteError::from(&error));
                if stops_the_rest(&error) {
                    return Err(why);
                }
                uploads.unstaged.insert(source, why);
                Ok(())
            }
        }
    }

    /// Check the space for `package`, send it and verify it, keeping the
    /// lock before each of the three calls (each may take a call's time:
    /// the upload up to its own timeout).
    ///
    /// # Arguments
    ///
    /// * `staging` - The site's staging directory
    /// * `package` - The package
    async fn put(
        &self,
        staging: &mut Staging<'_>,
        package: &PluginPackage,
    ) -> std::result::Result<StagedPackage, Halt> {
        self.keep().await.map_err(Halt::LockLost)?;
        self.recorder.relabel(SPACE);
        let zip = staging.prepare(package).await.map_err(Halt::Failed)?;
        self.keep().await.map_err(Halt::LockLost)?;
        self.recorder.relabel(UPLOAD);
        staging.send(package, &zip).await.map_err(Halt::Failed)?;
        self.keep().await.map_err(Halt::LockLost)?;
        self.recorder.relabel_hashing(VERIFY, package);
        staging.verify(package, zip).await.map_err(Halt::Failed)
    }

    /// Keep the site lock, if there is one.
    ///
    /// # Errors
    ///
    /// The packages are not staged: the lock is not (or cannot be
    /// confirmed as) this run's (`site_locked`).
    async fn keep(&self) -> std::result::Result<(), Unstaged> {
        let Some(heartbeat) = self.heartbeat else {
            return Ok(());
        };
        heartbeat.beat().await.map_err(|reason| {
            let ending = lock_lost(&reason, false);
            Unstaged {
                code: ending.code,
                message: ending.message,
            }
        })
    }

    /// Report a progress step.
    ///
    /// # Arguments
    ///
    /// * `step` - What happens now
    fn progress(&self, step: String) {
        self.reporter.report(&SiteEvent::SiteStep {
            site: self.site_id.to_string(),
            step,
        });
    }
}

/// A package for progress (`'demo' 1.0.0`).
///
/// # Arguments
///
/// * `package` - The package
fn describe(package: &PluginPackage) -> String {
    let slug = crate::problem::quoted(package.slug());
    match &package.headers().version {
        Some(version) => format!("{slug} {}", crate::problem::quoted(version)),
        None => slug,
    }
}

/// Stage `stage`'s packages, run `body` with what was staged, then remove
/// the staging directory, or leave it when `body` left a command running
/// on the site ([`Executed::in_flight`], plan §6.4 Always-run: nothing more
/// is sent; the 24 h sweep removes it). The removal runs on every path
/// `body` returns by.
///
/// # Arguments
///
/// * `stage` - What to stage
/// * `body` - The site's steps
///
/// # Returns
///
/// What `body` returned, and every staging finding (a failed removal and
/// a directory left included).
pub(crate) async fn with_staging<'a, F, Fut>(
    stage: Stage<'a>,
    body: F,
) -> (Executed, Vec<StagingWarning>)
where
    F: FnOnce(Uploads) -> Fut,
    Fut: Future<Output = Executed>,
{
    let recorder = stage.recorder;
    let (staging, uploads) = stage.open().await;
    let executed = body(uploads).await;
    let warnings = match (staging, &executed.in_flight) {
        (None, _) => Vec::new(),
        (Some(staging), Some(command)) => staging.leave(command.clone()),
        (Some(staging), None) => {
            recorder.relabel(REMOVE);
            staging.remove().await
        }
    };
    (executed, warnings)
}
