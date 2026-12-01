//! Staging: the upload step of an install (plan §6.6).
//!
//! Every package is uploaded into a private directory on the site before
//! WordPress sees it:
//!
//! ```text
//! Created ──► Uploading(package-n) ──► Verified(package-n) ──► … ──► Removed
//!    │ space check fails ⇒ insufficient_space        │ size or SHA-256 differs ⇒ upload_corrupted
//!    └──────────────────────── any failure / success ─┴──► Removed (always; failure = warning)
//! ```
//!
//! - [`Staging::create`] (one round trip, as the site's identity) removes
//!   this identity's staging directories older than 24 hours left by
//!   killed runs (by the literal temporary directory and an exact name
//!   glob), then creates `<remote_tmp_dir>/apvm.XXXXXXXXXX` with `mktemp
//!   -d`: owned by the identity, mode `0700`, readable by WP-CLI running as
//!   the same identity and by nobody else. Both run only once a check of
//!   the temporary directory passed: every directory on its path owned by
//!   root or the identity and, unless sticky, writable by neither its
//!   group nor others (else another account could swap the staging
//!   directory after `mktemp`: [`StagingFailure::UnsafeTmpDir`]).
//! - [`Staging::upload`] checks the space (`df -Pk`: the temporary
//!   directory must hold the zip, the content directory twice its
//!   uncompressed size), streams the zip into `package-<n>.zip` with
//!   [`UploadScript::tee`] (upload mode: the only command the login shell
//!   parses holds typed staging values only), then compares the remote size
//!   (`wc -c`) and SHA-256 with the local zip's. The checksum tool runs by
//!   the absolute path the probe found ([`ChecksumProgram`]); one that then
//!   fails is `staging_failed`. Only when the probe found no tool at all is
//!   the size alone compared, with a warning.
//! - [`Staging::remove`] removes the directory (`rm -rf` as the identity):
//!   only a [`StagingDir`] this run's `mktemp` printed. A failure is a
//!   warning. A dropped (or cancelled) [`Staging`], or a `create` that
//!   fails after `mktemp` ran (its output cut or unreadable, the connection
//!   lost), leaves its directory for the 24-hour sweep: callers remove it
//!   on every path after `create` (the executor, P8.2).
//!
//! `mktemp`, `df`, `wc` and the checksum run in stdin scripts; only the
//! upload itself is an [`UploadScript`]. Messages never hold a package's
//! headers or file names: only the typed staging paths.
//!
//! [`inspect`] reads a local zip ([`PluginPackage::inspect`]) on tokio's
//! blocking pool, so an async caller never blocks its runtime on it.

use std::path::PathBuf;
use std::time::Duration;

use crate::allowlist;
use crate::error::{Error, Result};
use crate::hints::PluginHints;
use crate::inventory::ResolvedSite;
use crate::package::PluginPackage;
use crate::problem::{Problem, printable, quoted};
use crate::remote::call::{call, call_steps, finished, last_line};
use crate::remote::inspect::{self, Inspect, free_kib};
use crate::remote::staging::{self as commands, StagingCommand, parse_digest, parse_size};
use crate::remote::steps::{StepOutput, Steps};
use crate::remote::{
    ChecksumProgram, ChecksumTool, Exit, Identity, Nonce, Payload, Request, Script, StagedZip,
    StagingDir, Transport, UploadScript,
};
use crate::wp::probe::{self, SiteProbe};

/// How long one upload may run (plan §6.1 item 7: an install's 900 s).
pub const UPLOAD_TIMEOUT: Duration = Duration::from_secs(900);

/// How many characters of a command's output a message keeps.
const EXCERPT_CHARS: usize = 120;

/// What staging needs to know about a probed site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagingSite {
    /// Who runs every staging command (the probe's identity).
    identity: Identity,
    /// The identity's uid (the stale sweep's owner).
    uid: u32,
    /// The site's `remote_tmp_dir`.
    tmp_dir: String,
    /// `realpath(WP_CONTENT_DIR)`, when the probe resolved a usable one.
    content_dir: Option<String>,
    /// The SHA-256 tool the probe found, by its absolute path.
    checksum: Option<ChecksumProgram>,
    /// Each staging command's timeout.
    timeout: Duration,
    /// The upload's timeout.
    upload_timeout: Duration,
}

impl StagingSite {
    /// Staging for `site`, as `probe` found it: its identity and uid, its
    /// `remote_tmp_dir`, the content directory and the checksum tool; the
    /// site's command timeout, and [`UPLOAD_TIMEOUT`].
    ///
    /// # Arguments
    ///
    /// * `probe` - The site's probe
    /// * `site` - The site, resolved (the one probed)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when `probe` is another site's, or the
    /// site's `remote_tmp_dir` breaks the temporary directory rule;
    /// [`Error::Staging`] (`staging_failed`,
    /// [`StagingFailure::ChecksumUnusable`]) when the probe found a
    /// checksum tool apvm cannot run by an absolute path.
    pub fn new(probe: &SiteProbe, site: &ResolvedSite) -> Result<Self> {
        if probe.site_id != site.id {
            let reason = format!(
                "probes site {}, not {}",
                quoted(&probe.site_id),
                quoted(&site.id)
            );
            return Err(invalid("probe", reason));
        }
        let tmp_dir = site.remote_tmp_dir.value.clone();
        allowlist::remote_tmp_dir(&tmp_dir).map_err(|reason| invalid("remote_tmp_dir", reason))?;
        let content_dir = probe
            .facts
            .content_dir_realpath
            .clone()
            .filter(|dir| allowlist::remote_path(dir).is_ok());
        let checksum = probe
            .host
            .checksum
            .as_deref()
            .map(checksum_program)
            .transpose()?;
        Ok(Self {
            identity: probe.identity.identity.clone(),
            uid: probe.identity.uid,
            tmp_dir,
            content_dir,
            checksum,
            timeout: probe::site_timeout(site),
            upload_timeout: UPLOAD_TIMEOUT,
        })
    }

    /// The same site with other timeouts.
    ///
    /// # Arguments
    ///
    /// * `command` - Each staging command's timeout
    /// * `upload` - The upload's timeout
    #[must_use = "the builder returns the changed value"]
    pub fn with_timeouts(mut self, command: Duration, upload: Duration) -> Self {
        self.timeout = command;
        self.upload_timeout = upload;
        self
    }

    /// Who runs every staging command.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The site's `remote_tmp_dir`.
    pub fn tmp_dir(&self) -> &str {
        &self.tmp_dir
    }

    /// The content directory whose space is checked, when known.
    pub fn content_dir(&self) -> Option<&str> {
        self.content_dir.as_deref()
    }

    /// The SHA-256 tool, when the server has one.
    pub fn checksum(&self) -> Option<&ChecksumProgram> {
        self.checksum.as_ref()
    }
}

/// The checksum tool the probe `found`, by its absolute path.
///
/// # Arguments
///
/// * `found` - What the probe's `command -v` printed (escaped)
///
/// # Errors
///
/// [`StagingFailure::ChecksumUnusable`] unless it is an absolute path of a
/// checksum tool ([`ChecksumProgram::from_found`]).
fn checksum_program(found: &str) -> Result<ChecksumProgram> {
    ChecksumProgram::from_found(found).ok_or_else(|| {
        fail(StagingFailure::ChecksumUnusable {
            found: found.to_string(),
        })
    })
}

/// How an upload was verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verification {
    /// The remote size and SHA-256 equal the local zip's.
    Sha256,
    /// Only the size was compared: the server has no usable checksum tool.
    SizeOnly,
}

/// A package uploaded and verified, ready for `wp plugin install`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct StagedPackage {
    /// Where it is on the server.
    pub zip: StagedZip,
    /// How it was verified.
    pub verification: Verification,
}

/// Why staging failed (plan §6.6), with its stable code
/// ([`StagingFailure::code`]). Paths are typed staging values; command
/// output is escaped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StagingFailure {
    /// The temporary directory's check refused it before `mktemp`: a
    /// directory on its path is owned by another account than root or the
    /// identity, or its group or others may write it without the sticky
    /// bit, so another account could swap the staging directory.
    #[error(
        "refusing to stage in {}{}; it must be owned by root or the site's identity, \
         and writable by other accounts only when sticky (as /tmp is)",
        quoted(dir),
        detail(line)
    )]
    UnsafeTmpDir {
        /// The site's `remote_tmp_dir`.
        dir: String,
        /// What the check printed, escaped.
        line: Option<String>,
    },
    /// The probe found a checksum tool that is not an absolute path of
    /// `sha256sum`, `shasum` or `openssl` (such as a bare name a shell
    /// printed): apvm does not guess which program the identity would run.
    #[error(
        "the server's checksum tool {} is not an absolute path apvm can run",
        quoted(found)
    )]
    ChecksumUnusable {
        /// What the probe found, escaped.
        found: String,
    },
    /// `mktemp -d` failed (a missing or unwritable temporary directory).
    #[error(
        "cannot create a staging directory in {}: exit status {status}{}",
        quoted(dir),
        detail(line)
    )]
    CreateFailed {
        /// The site's `remote_tmp_dir`.
        dir: String,
        /// `mktemp`'s exit status.
        status: i32,
        /// Its last stderr line, escaped.
        line: Option<String>,
    },
    /// `mktemp -d` printed something other than a staging directory in
    /// the site's `remote_tmp_dir`.
    #[error(
        "'mktemp -d' printed {}, not a staging directory in {}",
        quoted(printed),
        quoted(dir)
    )]
    UnexpectedDir {
        /// The site's `remote_tmp_dir`.
        dir: String,
        /// The start of what it printed (at most 120 characters).
        printed: String,
    },
    /// A directory has too little free space for the package; nothing was
    /// uploaded.
    #[error(
        "{} has {free_kib} KiB free, and the package needs {needed_kib} KiB there",
        quoted(dir)
    )]
    InsufficientSpace {
        /// The directory (`remote_tmp_dir` or the content directory).
        dir: String,
        /// The KiB the package needs there.
        needed_kib: u64,
        /// The KiB `df -Pk` reports available.
        free_kib: u64,
    },
    /// The upload's `tee` failed.
    #[error("cannot write {}: exit status {status}{}", quoted(path), detail(line))]
    UploadFailed {
        /// The staged zip's path.
        path: String,
        /// The script's exit status.
        status: i32,
        /// Its last stderr line, escaped.
        line: Option<String>,
    },
    /// The uploaded file's size differs from the local zip's.
    #[error(
        "{} has {found} bytes on the server, the local zip {expected}",
        quoted(path)
    )]
    SizeMismatch {
        /// The staged zip's path.
        path: String,
        /// The local zip's size.
        expected: u64,
        /// The remote size.
        found: u64,
    },
    /// The uploaded file's SHA-256 differs from the local zip's.
    #[error(
        "{} has SHA-256 {found} on the server, the local zip {expected}",
        quoted(path)
    )]
    DigestMismatch {
        /// The staged zip's path.
        path: String,
        /// The local zip's SHA-256.
        expected: String,
        /// The remote SHA-256.
        found: String,
    },
    /// Reading the uploaded file's size or digest failed.
    #[error(
        "'{command}' of {} failed: exit status {status}{}",
        quoted(path),
        detail(line)
    )]
    VerifyFailed {
        /// The command (`wc -c`, `sha256sum`, …).
        command: &'static str,
        /// The staged zip's path.
        path: String,
        /// Its exit status.
        status: i32,
        /// Its last stderr line, escaped.
        line: Option<String>,
    },
    /// A staging script printed what apvm cannot read with certainty.
    #[error("cannot read the output of staging step '{step}': {reason}")]
    Unreadable {
        /// The step (`create`, `space`, `verify`).
        step: &'static str,
        /// Why, escaped.
        reason: String,
    },
}

impl StagingFailure {
    /// The stable code: `insufficient_space`, `upload_corrupted` (a size or
    /// digest that differs), else `staging_failed`.
    pub fn code(&self) -> crate::Code {
        match self {
            Self::InsufficientSpace { .. } => crate::Code::InsufficientSpace,
            Self::SizeMismatch { .. } | Self::DigestMismatch { .. } => crate::Code::UploadCorrupted,
            _ => crate::Code::StagingFailed,
        }
    }
}

/// Findings that do not stop staging.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StagingWarning {
    /// The stale sweep failed; old staging directories may remain.
    #[error(
        "cannot remove old staging directories in {}{}",
        quoted(dir),
        detail(line)
    )]
    SweepFailed {
        /// The site's `remote_tmp_dir`.
        dir: String,
        /// The sweep's last stderr line, escaped, without the `apvm: `
        /// prefix of the guard's own messages (a `find`, `mv` or `rm`
        /// line otherwise).
        line: Option<String>,
    },
    /// The stale sweep did not run: the identity owns the temporary
    /// directory and others may write it (sticky), so it could rename
    /// their entries; old staging directories may remain.
    #[error(
        "old staging directories in {} were not removed: others may write it, \
         and the site's identity owns it",
        quoted(dir)
    )]
    SweepSkipped {
        /// The site's `remote_tmp_dir`.
        dir: String,
    },
    /// A directory's free space could not be read, so it was not checked.
    #[error("the free space of {} is unknown; it was not checked", where_(dir))]
    SpaceUnknown {
        /// The directory; `None`: the content directory, unresolved.
        dir: Option<String>,
    },
    /// The probe found no checksum tool: uploads are checked by size only.
    #[error("the server has no sha256sum, shasum or openssl: uploads are checked by size only")]
    NoChecksumTool,
    /// The staging directory could not be removed; the next run's sweep
    /// removes it after 24 hours.
    #[error(
        "cannot remove the staging directory {}{}",
        quoted(dir),
        detail(reason)
    )]
    CleanupFailed {
        /// The staging directory.
        dir: String,
        /// Why, escaped.
        reason: Option<String>,
    },
    /// The staging directory was not removed: a command may still be
    /// running on the site, so nothing more was sent to it (plan §6.4
    /// Always-run); the next run's sweep removes it after 24 hours.
    #[error(
        "the staging directory {} was left in place: {command} may still be running on \
         the site, so nothing more was sent to it; a later run removes it after 24 hours",
        quoted(dir)
    )]
    LeftInFlight {
        /// The staging directory.
        dir: String,
        /// The command that may still be running, quoted and escaped.
        command: String,
    },
}

/// `: <line>` when there is one.
///
/// # Arguments
///
/// * `line` - An escaped line
fn detail(line: &Option<String>) -> String {
    line.as_ref()
        .map(|line| format!(": {line}"))
        .unwrap_or_default()
}

/// A directory for a [`StagingWarning::SpaceUnknown`] message.
///
/// # Arguments
///
/// * `dir` - The directory, if known
fn where_(dir: &Option<String>) -> String {
    dir.as_deref()
        .map_or_else(|| "the content directory".to_string(), quoted)
}

/// An [`Error::InvalidInput`] about staging.
///
/// # Arguments
///
/// * `location` - The refused value
/// * `reason` - Why
fn invalid(location: &str, reason: impl Into<String>) -> Error {
    Error::InvalidInput {
        subject: "staging".into(),
        problems: vec![Problem::new(location, reason)],
    }
}

/// A [`StagingFailure`] as an error.
///
/// # Arguments
///
/// * `failure` - The failure
fn fail(failure: StagingFailure) -> Error {
    Error::Staging(Box::new(failure))
}

/// One site run's staging directory on the server, created by this run.
/// Remove it with [`Staging::remove`] on every path.
#[derive(Debug)]
#[must_use = "a staging directory must be removed with Staging::remove"]
pub struct Staging<'t> {
    /// Where the site's server is (no `Debug`: shown as the site).
    transport: TransportRef<'t>,
    /// The site.
    site: StagingSite,
    /// The directory `mktemp -d` printed.
    dir: StagingDir,
    /// The last package number used.
    packages: u32,
    /// Findings so far, each once.
    warnings: Vec<StagingWarning>,
}

/// A transport reference with a `Debug` that prints nothing of it.
#[derive(Clone, Copy)]
struct TransportRef<'t>(&'t dyn Transport);

impl std::fmt::Debug for TransportRef<'_> {
    /// `Transport` (transports have no `Debug`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Transport")
    }
}

impl<'t> Staging<'t> {
    /// Sweep this identity's stale staging directories and create this
    /// run's (one round trip).
    ///
    /// # Arguments
    ///
    /// * `transport` - Where the site's server is
    /// * `site` - The site
    ///
    /// # Errors
    ///
    /// [`Error::Staging`] (`staging_failed`) when the temporary directory
    /// is unsafe ([`StagingFailure::UnsafeTmpDir`]), or `mktemp` failed or
    /// printed something else; a transport failure (`ssh_*`, `timeout`).
    /// A failure after `mktemp` ran leaves its directory to the sweep.
    pub async fn create(transport: &'t dyn Transport, site: StagingSite) -> Result<Self> {
        let tmp = site.tmp_dir.as_str();
        let steps = commands::steps(
            &site.identity,
            StagingCommand::Sweep { tmp, uid: site.uid },
            &[StagingCommand::MakeDir { tmp, uid: site.uid }],
        )?;
        let outputs = run_steps(transport, steps, site.timeout, "create").await?;
        let (dir, sweep) = read_created(tmp, &outputs)?;
        Ok(Self {
            transport: TransportRef(transport),
            dir,
            packages: 0,
            warnings: sweep.into_iter().collect(),
            site,
        })
    }

    /// The staging directory.
    pub fn dir(&self) -> &StagingDir {
        &self.dir
    }

    /// The findings so far.
    pub fn warnings(&self) -> &[StagingWarning] {
        &self.warnings
    }

    /// Check the space, upload `package` as the next `package-<n>.zip`,
    /// and verify it.
    ///
    /// # Arguments
    ///
    /// * `package` - The inspected local zip (its size, uncompressed size
    ///   and SHA-256 are what the server must show)
    ///
    /// # Errors
    ///
    /// [`Error::Staging`]: `insufficient_space` (nothing was uploaded),
    /// `upload_corrupted`, `staging_failed`; a transport failure; an upload
    /// file that cannot be read ([`Error::InvalidInput`],
    /// [`Error::UploadSource`]) or that changed since its inspection
    /// ([`Error::PackageInvalid`], `package_invalid`).
    pub async fn upload(&mut self, package: &PluginPackage) -> Result<StagedPackage> {
        let zip = self.prepare(package).await?;
        self.send(package, &zip).await?;
        self.verify(package, zip).await
    }

    /// The first of [`Staging::upload`]'s three calls, for a caller that
    /// must act between them (the executor keeps the site lock): check the
    /// space for `package` and claim its `package-<n>.zip`. Then
    /// [`Staging::send`] and [`Staging::verify`].
    ///
    /// # Arguments
    ///
    /// * `package` - The inspected local zip
    ///
    /// # Errors
    ///
    /// `insufficient_space` (nothing claimed), a staging or transport
    /// failure, [`Error::InvalidInput`] (no package number left).
    pub(crate) async fn prepare(&mut self, package: &PluginPackage) -> Result<StagedZip> {
        let index = self
            .packages
            .checked_add(1)
            .ok_or_else(|| invalid("package", "too many packages for one staging directory"))?;
        let zip = self.dir.package(index)?;
        self.check_space(package).await?;
        // A failed upload's number is not reused.
        self.packages = index;
        Ok(zip)
    }

    /// Leave the staging directory to the 24 h sweep, sending nothing:
    /// `command` may still be running on the site (plan §6.4 Always-run).
    ///
    /// # Arguments
    ///
    /// * `command` - The command still running, quoted
    ///
    /// # Returns
    ///
    /// Every finding of this staging, with a
    /// [`StagingWarning::LeftInFlight`] last.
    pub fn leave(self, command: impl Into<String>) -> Vec<StagingWarning> {
        let mut warnings = self.warnings;
        warnings.push(StagingWarning::LeftInFlight {
            dir: self.dir.path().to_string(),
            command: command.into(),
        });
        warnings
    }

    /// Remove the staging directory (`rm -rf` as the identity).
    ///
    /// # Returns
    ///
    /// Every finding of this staging, with a
    /// [`StagingWarning::CleanupFailed`] last when the removal failed.
    pub async fn remove(self) -> Vec<StagingWarning> {
        let mut warnings = self.warnings;
        let body = commands::remove_body(&self.site.identity, &self.dir);
        let script = Script::framed(Nonce::random(), &body);
        let reason = match call(self.transport.0, script, self.site.timeout).await {
            Ok(execution) => match execution.exit() {
                Exit::Status(0) => return warnings,
                exit => {
                    Some(last_line(execution.stderr().bytes()).unwrap_or_else(|| exit.to_string()))
                }
            },
            Err(error) => Some(printable(&error.to_string())),
        };
        warnings.push(StagingWarning::CleanupFailed {
            dir: self.dir.path().to_string(),
            reason,
        });
        warnings
    }

    /// Fail with `insufficient_space` when a directory is too full for
    /// `package`; keep warnings for space that could not be read.
    ///
    /// # Arguments
    ///
    /// * `package` - The zip
    async fn check_space(&mut self, package: &PluginPackage) -> Result<()> {
        let tmp = self.site.tmp_dir.as_str();
        let content = self.site.content_dir.as_deref();
        let mut checks = vec![Inspect::FreeSpace(tmp)];
        checks.extend(content.map(Inspect::FreeSpace));
        let steps = inspect::steps(&self.site.identity, &checks)?;
        let outputs = run_steps(self.transport.0, steps, self.site.timeout, "space").await?;
        let space = Space {
            tmp: (tmp, outputs.first().and_then(free_kib)),
            content: content.map(|dir| (dir, outputs.get(1).and_then(free_kib))),
        };
        let warnings = space
            .check(package.size(), package.uncompressed_size())
            .map_err(fail)?;
        self.note(warnings);
        Ok(())
    }

    /// Stream `package` into `zip` as the identity ([`Staging::upload`]'s
    /// second call).
    ///
    /// # Arguments
    ///
    /// * `package` - The local zip
    /// * `zip` - Where it goes ([`Staging::prepare`])
    ///
    /// # Errors
    ///
    /// `staging_failed` (the upload command failed), a transport failure,
    /// a local zip that cannot be read ([`Error::InvalidInput`],
    /// [`Error::UploadSource`]) or that changed since its inspection
    /// ([`Error::PackageInvalid`], `package_invalid`: what was streamed is
    /// hashed, [`Payload::Inspected`]).
    pub(crate) async fn send(&self, package: &PluginPackage, zip: &StagedZip) -> Result<()> {
        let script = UploadScript::tee(Nonce::random(), &self.site.identity, zip);
        // Hashed as it streams: a zip changed since its inspection fails
        // here, so it is never verified by size alone and installed.
        let payload = Payload::Inspected {
            path: PathBuf::from(package.path()),
            sha256: package.sha256().to_string(),
        };
        let request = Request::upload(script, payload, self.site.upload_timeout);
        let execution = self.transport.0.execute(&request).await?;
        let execution = finished(execution, self.site.upload_timeout)?;
        match execution.exit() {
            Exit::Status(0) => Ok(()),
            exit => Err(fail(StagingFailure::UploadFailed {
                path: zip.path().to_string(),
                status: status_of(exit),
                line: last_line(execution.stderr().bytes()),
            })),
        }
    }

    /// Compare the uploaded file with `package` (one round trip,
    /// [`Staging::upload`]'s last call).
    ///
    /// # Arguments
    ///
    /// * `package` - The local zip
    /// * `zip` - The uploaded file ([`Staging::send`])
    ///
    /// # Errors
    ///
    /// `upload_corrupted`, `staging_failed`, a transport failure.
    pub(crate) async fn verify(
        &mut self,
        package: &PluginPackage,
        zip: StagedZip,
    ) -> Result<StagedPackage> {
        let verification = self.check(package, &zip).await?;
        Ok(StagedPackage { zip, verification })
    }

    /// Read the uploaded file's size (and SHA-256) and compare them.
    ///
    /// # Arguments
    ///
    /// * `package` - The local zip
    /// * `zip` - The uploaded file
    async fn check(&mut self, package: &PluginPackage, zip: &StagedZip) -> Result<Verification> {
        let program = self.site.checksum.as_ref();
        let tool = program.map(ChecksumProgram::tool);
        let digest = program.map(|program| StagingCommand::Digest(program, zip));
        let rest: Vec<StagingCommand<'_>> = digest.into_iter().collect();
        let steps = commands::steps(&self.site.identity, StagingCommand::Size(zip), &rest)?;
        let outputs = run_steps(self.transport.0, steps, self.site.timeout, "verify").await?;
        let expected = Expected {
            path: zip.path(),
            size: package.size(),
            sha256: package.sha256(),
        };
        let (verification, warning) = expected.read(tool, &outputs).map_err(fail)?;
        self.note(warning);
        Ok(verification)
    }

    /// Keep `warnings`, each once.
    ///
    /// # Arguments
    ///
    /// * `warnings` - New findings
    fn note(&mut self, warnings: impl IntoIterator<Item = StagingWarning>) {
        for warning in warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
    }
}

/// Inspect the zip at `path` ([`PluginPackage::inspect`]) on tokio's
/// blocking pool (it reads and decompresses the whole file).
///
/// # Arguments
///
/// * `path` - The local zip
/// * `hints` - Plugin hints, for variant markers
///
/// # Errors
///
/// [`PluginPackage::inspect`]'s errors; [`Error::Internal`]
/// (`internal_error`) if the inspection task panicked or was cancelled.
pub async fn inspect(path: PathBuf, hints: PluginHints) -> Result<PluginPackage> {
    tokio::task::spawn_blocking(move || PluginPackage::inspect(&path, &hints))
        .await
        .map_err(|error| Error::Internal {
            context: "the package inspection did not finish",
            reason: error.to_string(),
        })?
}

/// Inspect every zip at `paths`, in order ([`inspect`]), stopping at the
/// first refused one, so a front end refuses the whole call before any
/// site is reached.
///
/// # Arguments
///
/// * `paths` - The local zips, in the order given
/// * `hints` - Plugin hints, for variant markers
///
/// # Errors
///
/// The first zip's error ([`inspect`]): `package_invalid` naming the file
/// and the rule it breaks, or `internal_error`.
pub async fn inspect_all(paths: &[PathBuf], hints: &PluginHints) -> Result<Vec<PluginPackage>> {
    let mut packages = Vec::with_capacity(paths.len());
    for path in paths {
        packages.push(inspect(path.clone(), hints.clone()).await?);
    }
    Ok(packages)
}

/// Run `steps` and split their outputs; an output that cannot be split
/// is [`StagingFailure::Unreadable`] of `step`.
///
/// # Arguments
///
/// * `transport` - Where they run
/// * `steps` - The statements
/// * `timeout` - How long the call may run
/// * `step` - The staging step, for messages
async fn run_steps(
    transport: &dyn Transport,
    steps: Steps,
    timeout: Duration,
    step: &'static str,
) -> Result<Vec<StepOutput>> {
    call_steps(transport, steps, timeout)
        .await?
        .map_err(|error| {
            fail(StagingFailure::Unreadable {
                step,
                reason: error.to_string(),
            })
        })
}

/// The numeric status of an [`Exit`] that is not 0 (a status, else -1).
///
/// # Arguments
///
/// * `exit` - How the script ended
fn status_of(exit: Exit) -> i32 {
    match exit {
        Exit::Status(status) => status,
        _ => -1,
    }
}

/// Read the create step's outputs: the sweep's (a warning when it failed)
/// and `mktemp`'s directory (each behind the temporary directory's check).
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
/// * `outputs` - The sweep's and `mktemp`'s outputs
///
/// # Errors
///
/// [`Error::Staging`] when the check refused `tmp`, or `mktemp` failed or
/// printed anything but one staging directory in `tmp`.
fn read_created(tmp: &str, outputs: &[StepOutput]) -> Result<(StagingDir, Option<StagingWarning>)> {
    let [sweep, made] = outputs else {
        let reason = format!("{} outputs instead of 2", outputs.len());
        return Err(fail(StagingFailure::Unreadable {
            step: "create",
            reason,
        }));
    };
    let warning = sweep_warning(tmp, sweep);
    if made.status == commands::GUARD_REFUSED {
        return Err(fail(StagingFailure::UnsafeTmpDir {
            dir: tmp.to_string(),
            line: guard_line(&made.stderr),
        }));
    }
    if !made.success() {
        return Err(fail(StagingFailure::CreateFailed {
            dir: tmp.to_string(),
            status: made.status,
            line: last_line(&made.stderr),
        }));
    }
    let printed = made.line().unwrap_or_default();
    let dir = StagingDir::from_mktemp(tmp, printed).map_err(|_| {
        fail(StagingFailure::UnexpectedDir {
            dir: tmp.to_string(),
            printed: excerpt(&made.stdout),
        })
    })?;
    Ok((dir, warning))
}

/// What the stale sweep's output says: nothing when it succeeded,
/// [`StagingWarning::SweepSkipped`] when the identity owns the temporary
/// directory and others may write it, else [`StagingWarning::SweepFailed`].
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
/// * `sweep` - The sweep's output
fn sweep_warning(tmp: &str, sweep: &StepOutput) -> Option<StagingWarning> {
    let dir = tmp.to_string();
    match sweep.status {
        0 => None,
        commands::SWEEP_SKIPPED => Some(StagingWarning::SweepSkipped { dir }),
        _ => Some(StagingWarning::SweepFailed {
            dir,
            line: guard_line(&sweep.stderr),
        }),
    }
}

/// The last non-blank stderr line of a step behind the guard ([`commands`]),
/// escaped, without the `apvm: ` prefix the guard's own messages carry
/// (the warning or error already says it is apvm's); other lines, such as
/// `find`'s, as they are.
///
/// # Arguments
///
/// * `stderr` - The step's stderr
fn guard_line(stderr: &[u8]) -> Option<String> {
    last_line(stderr).map(|line| match line.strip_prefix("apvm: ") {
        Some(rest) => rest.to_string(),
        None => line,
    })
}

/// The free space measured before an upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Space<'a> {
    /// `remote_tmp_dir` and its free KiB, if read.
    tmp: (&'a str, Option<u64>),
    /// The content directory and its free KiB, if read; `None` when the
    /// content directory is unknown.
    content: Option<(&'a str, Option<u64>)>,
}

impl Space<'_> {
    /// Whether a zip of `size` bytes, `uncompressed` once extracted, fits
    /// (plan §6.6): the temporary directory holds the zip, the content
    /// directory twice the uncompressed size (WordPress extracts, then
    /// copies when it cannot move).
    ///
    /// # Arguments
    ///
    /// * `size` - The zip's size in bytes
    /// * `uncompressed` - Its entries' total size in bytes
    ///
    /// # Returns
    ///
    /// Warnings for space that could not be read.
    ///
    /// # Errors
    ///
    /// [`StagingFailure::InsufficientSpace`] for the first directory that
    /// is too full.
    fn check(
        &self,
        size: u64,
        uncompressed: u64,
    ) -> std::result::Result<Vec<StagingWarning>, StagingFailure> {
        let mut warnings = Vec::new();
        let content_need = uncompressed.saturating_mul(2);
        let content = match self.content {
            Some((dir, free)) => Some((dir, free, content_need)),
            None => {
                warnings.push(StagingWarning::SpaceUnknown { dir: None });
                None
            }
        };
        let (tmp, tmp_free) = self.tmp;
        for (dir, free, need) in std::iter::once((tmp, tmp_free, size)).chain(content) {
            let needed_kib = need.div_ceil(1024);
            match free {
                None => warnings.push(StagingWarning::SpaceUnknown {
                    dir: Some(dir.to_string()),
                }),
                Some(free_kib) if free_kib < needed_kib => {
                    return Err(StagingFailure::InsufficientSpace {
                        dir: dir.to_string(),
                        needed_kib,
                        free_kib,
                    });
                }
                Some(_) => {}
            }
        }
        Ok(warnings)
    }
}

/// What the uploaded file must show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Expected<'a> {
    /// The staged zip's path.
    path: &'a str,
    /// The local zip's size.
    size: u64,
    /// The local zip's SHA-256 (lowercase hexadecimal).
    sha256: &'a str,
}

impl Expected<'_> {
    /// Read the verify step's outputs: `wc -c`'s, then the checksum
    /// tool's when there is one.
    ///
    /// # Arguments
    ///
    /// * `tool` - The checksum tool that ran, if any
    /// * `outputs` - The outputs
    ///
    /// # Returns
    ///
    /// How the file was verified, and a warning when only by size.
    ///
    /// # Errors
    ///
    /// A size or digest that differs (`upload_corrupted`), a command that
    /// failed or printed what apvm cannot read (`staging_failed`).
    fn read(
        &self,
        tool: Option<ChecksumTool>,
        outputs: &[StepOutput],
    ) -> std::result::Result<(Verification, Option<StagingWarning>), StagingFailure> {
        let size = outputs.first().ok_or_else(|| self.unreadable("no size"))?;
        self.check_size(size)?;
        let Some(tool) = tool else {
            return Ok((Verification::SizeOnly, Some(StagingWarning::NoChecksumTool)));
        };
        let digest = outputs.get(1).ok_or_else(|| self.unreadable("no digest"))?;
        self.check_digest(tool, digest)?;
        Ok((Verification::Sha256, None))
    }

    /// Compare `wc -c`'s answer with the local size.
    ///
    /// # Arguments
    ///
    /// * `step` - `wc -c`'s output
    fn check_size(&self, step: &StepOutput) -> std::result::Result<(), StagingFailure> {
        self.succeeded("wc -c", step)?;
        let found =
            parse_size(&step.stdout).ok_or_else(|| self.unreadable_output("wc -c", step))?;
        if found != self.size {
            return Err(StagingFailure::SizeMismatch {
                path: self.path.to_string(),
                expected: self.size,
                found,
            });
        }
        Ok(())
    }

    /// Compare the checksum tool's answer with the local SHA-256.
    ///
    /// # Arguments
    ///
    /// * `tool` - The tool that ran
    /// * `step` - Its output
    fn check_digest(
        &self,
        tool: ChecksumTool,
        step: &StepOutput,
    ) -> std::result::Result<(), StagingFailure> {
        self.succeeded(tool.name(), step)?;
        let found =
            parse_digest(&step.stdout).ok_or_else(|| self.unreadable_output(tool.name(), step))?;
        if found != self.sha256 {
            return Err(StagingFailure::DigestMismatch {
                path: self.path.to_string(),
                expected: self.sha256.to_string(),
                found,
            });
        }
        Ok(())
    }

    /// [`StagingFailure::VerifyFailed`] unless `step` exited 0.
    ///
    /// # Arguments
    ///
    /// * `command` - What ran
    /// * `step` - Its output
    fn succeeded(
        &self,
        command: &'static str,
        step: &StepOutput,
    ) -> std::result::Result<(), StagingFailure> {
        if step.success() {
            return Ok(());
        }
        Err(StagingFailure::VerifyFailed {
            command,
            path: self.path.to_string(),
            status: step.status,
            line: last_line(&step.stderr),
        })
    }

    /// The verify step's [`StagingFailure::Unreadable`].
    ///
    /// # Arguments
    ///
    /// * `reason` - Why
    fn unreadable(&self, reason: &str) -> StagingFailure {
        StagingFailure::Unreadable {
            step: "verify",
            reason: reason.to_string(),
        }
    }

    /// [`Expected::unreadable`] for what `command` printed.
    ///
    /// # Arguments
    ///
    /// * `command` - What ran
    /// * `step` - Its output
    fn unreadable_output(&self, command: &str, step: &StepOutput) -> StagingFailure {
        let printed = excerpt(&step.stdout);
        self.unreadable(&format!("'{command}' printed {}", quoted(&printed)))
    }
}

/// The first [`EXCERPT_CHARS`] characters of a command's `output`, as text
/// (invalid UTF-8 replaced; quote it before printing).
///
/// # Arguments
///
/// * `output` - What the command printed
fn excerpt(output: &[u8]) -> String {
    String::from_utf8_lossy(output)
        .chars()
        .take(EXCERPT_CHARS)
        .collect()
}

#[cfg(test)]
mod tests;
