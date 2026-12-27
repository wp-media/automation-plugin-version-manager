//! Command events (plan §6.4 Events): every remote command apvm sends to a
//! site while planning or applying is reported as a
//! [`SiteEvent::Command`]: the probe's scripts, the reads (`plugin list`,
//! `REGULAR_PLUGINS`, `Requires Plugins`, the multisite snippets), the
//! mutations (installs included) and the boot check, a command whose transport failed included (its exit says how).
//! [`SiteCommands`] runs them through a [`Session`] and reports each.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use crate::error::{Error, Result};
use crate::inventory::ResolvedSite;
use crate::ops::runner::{Retries, retrying};
use crate::package::PluginPackage;
use crate::progress::{CommandEvent, SiteEvent, SiteReporter};
use crate::remote::call::{call, framed_stdout};
use crate::remote::steps::{StepOutput, Steps, StepsError, split};
use crate::remote::{BoxFuture, Execution, Exit, Nonce, Request, Script, StagedZip, Transport};
use crate::session::{CommandRun, Read, Session, SitePlugins, SiteTarget, TargetOp};
use crate::wp::{InstallMode, PluginHeaders, Slug, SubsiteActivations, WpCommand, parse, probe};

/// The label of the probe's scripts (several per probe, plan §6.2).
pub(crate) const PROBE: &str = "probe";

/// The label of the site lock's scripts (plan §6.13).
pub(crate) const SITE_LOCK: &str = "site lock";

/// The label of the boot check (plan §6.4 `Boots`).
pub(crate) const BOOT_CHECK: &str = "wp option get siteurl";

/// The label of `op` on `slug`, for events and messages
/// (`wp plugin activate akismet`, `wp plugin uninstall akismet
/// --skip-delete`).
///
/// # Arguments
///
/// * `op` - The operation
/// * `slug` - The plugin
pub(crate) fn target_label(op: TargetOp, slug: &Slug) -> String {
    let (command, suffix) = match op {
        TargetOp::RequiresPlugins => ("plugin get", ""),
        TargetOp::Activate(_) => ("plugin activate", ""),
        TargetOp::Deactivate(..) => ("plugin deactivate", ""),
        TargetOp::Uninstall => ("plugin uninstall", ""),
        TargetOp::Reset => ("plugin uninstall", " --skip-delete"),
        TargetOp::Delete => ("plugin delete", ""),
    };
    format!("wp {command} {slug}{suffix}")
}

/// The label of an install of `zip` (`wp plugin install
/// /tmp/apvm.Ab3dE6gH9k/package-1.zip --force`); the staged path is a
/// typed staging value.
///
/// # Arguments
///
/// * `zip` - The staged package
/// * `mode` - Fresh or replace
pub(crate) fn install_label(zip: &StagedZip, mode: InstallMode) -> String {
    let force = match mode {
        InstallMode::Fresh => "",
        InstallMode::Replace => " --force",
    };
    format!("wp plugin install {}{force}", zip.path())
}

/// The label of `op` on `slug` on another site of the network
/// (`wp --url=http://example.com/sub1/ plugin deactivate akismet`).
///
/// # Arguments
///
/// * `op` - The operation
/// * `slug` - The plugin
/// * `url` - The other site's URL
pub(crate) fn subsite_label(op: TargetOp, slug: &Slug, url: &str) -> String {
    let label = target_label(op, slug);
    let command = label.strip_prefix("wp ").unwrap_or(&label);
    format!("wp --url={url} {command}")
}

/// The label of `PLUGIN_HEADERS`.
pub(crate) const PLUGIN_HEADERS: &str = "wp eval PLUGIN_HEADERS";

/// The label of `SUBSITE_ACTIVATIONS`.
pub(crate) const SUBSITE_ACTIVATIONS: &str = "wp eval SUBSITE_ACTIVATIONS";

/// The label of a plugin read.
///
/// # Arguments
///
/// * `read` - Which read
pub(crate) fn read_label(read: Read) -> &'static str {
    match read {
        Read::List => "wp plugin list",
        Read::Regular => "wp eval REGULAR_PLUGINS",
    }
}

/// Runs commands on one site and reports each as a
/// [`SiteEvent::Command`].
pub(crate) struct SiteCommands<'r> {
    /// Receives the events.
    reporter: &'r dyn SiteReporter,
    /// The site id.
    site: String,
}

impl<'r> SiteCommands<'r> {
    /// Commands on `site`, reported to `reporter`.
    ///
    /// # Arguments
    ///
    /// * `reporter` - Receives the events
    /// * `site` - The site id
    pub(crate) fn new(reporter: &'r dyn SiteReporter, site: impl Into<String>) -> Self {
        Self {
            reporter,
            site: site.into(),
        }
    }

    /// Probe `site` (each probe script reported as [`PROBE`]) and open a
    /// session with it, as [`Session::open`] does.
    ///
    /// # Arguments
    ///
    /// * `transport` - Where the site's server is
    /// * `site` - The site
    ///
    /// # Errors
    ///
    /// The probe's errors.
    pub(crate) async fn open<'t>(
        &self,
        transport: &'t dyn Transport,
        site: &ResolvedSite,
    ) -> Result<Session<'t>> {
        let recorder = self.recording(transport, PROBE);
        let probed = probe::probe(&recorder, site).await?;
        Ok(Session::new(transport, probed, probe::site_timeout(site)))
    }

    /// `work` (a read), tried again as `retries` says, each retry reported
    /// ([`retrying`]).
    ///
    /// # Arguments
    ///
    /// * `retries` - When it is tried again ([`Retries::READS`])
    /// * `work` - One attempt
    ///
    /// # Errors
    ///
    /// The last attempt's.
    pub(crate) async fn retrying<T, W, F>(&self, retries: Retries, work: W) -> Result<T>
    where
        W: FnMut() -> F,
        F: Future<Output = Result<T>>,
    {
        retrying(retries, self.reporter, &self.site, work).await.1
    }

    /// Read the site's plugins.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `read` - Which read
    ///
    /// # Errors
    ///
    /// [`Session::read_plugins`]'s errors, and the parser's.
    pub(crate) async fn read(&self, session: &Session<'_>, read: Read) -> Result<SitePlugins> {
        let label = read_label(read);
        let (run, plugins) = self.reported(label, session.read_plugins(read).await)?;
        self.ran(label, &run);
        plugins
    }

    /// Run `op` on `target`.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `target` - The plugin, resolved in one of the session's lists
    /// * `op` - What to run
    ///
    /// # Errors
    ///
    /// [`Session::run_on`]'s errors.
    pub(crate) async fn run_on(
        &self,
        session: &Session<'_>,
        target: &SiteTarget<'_>,
        op: TargetOp,
    ) -> Result<CommandRun> {
        let label = target_label(op, target.slug());
        let run = self.reported(&label, session.run_on(target, op).await)?;
        self.ran(&label, &run);
        Ok(run)
    }

    /// Install the staged zip `zip` (`wp plugin install <zip> [--force]`,
    /// plan §6.7), reported by [`install_label`].
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `zip` - The staged package
    /// * `mode` - Fresh or replace
    /// * `timeout` - How long it may run (an install's, plan §6.1 item 7)
    ///
    /// # Errors
    ///
    /// [`Session::run`]'s errors.
    pub(crate) async fn install(
        &self,
        session: &Session<'_>,
        zip: &StagedZip,
        mode: InstallMode,
        timeout: Duration,
    ) -> Result<CommandRun> {
        let label = install_label(zip, mode);
        let command = WpCommand::install(zip, mode);
        let result = session.run_with_timeout(&command, timeout).await;
        let run = self.reported(&label, result)?;
        self.ran(&label, &run);
        Ok(run)
    }

    /// Run `op` on `target` on another site of the network
    /// ([`Session::run_on_subsite`]).
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `target` - The plugin, resolved in one of the session's lists
    /// * `url` - The other site's URL
    /// * `op` - What to run
    ///
    /// # Errors
    ///
    /// [`Session::run_on_subsite`]'s errors.
    pub(crate) async fn run_on_subsite(
        &self,
        session: &Session<'_>,
        target: &SiteTarget<'_>,
        url: &str,
        op: TargetOp,
    ) -> Result<CommandRun> {
        let label = subsite_label(op, target.slug(), url);
        let run = self.reported(&label, session.run_on_subsite(target, url, op).await)?;
        self.ran(&label, &run);
        Ok(run)
    }

    /// `PLUGIN_HEADERS` ([`WpCommand::plugin_headers`]), parsed.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    ///
    /// # Errors
    ///
    /// [`Session::run`]'s errors, and the parser's.
    pub(crate) async fn plugin_headers(&self, session: &Session<'_>) -> Result<PluginHeaders> {
        let command = WpCommand::plugin_headers();
        let run = self.reported(PLUGIN_HEADERS, session.run(&command).await)?;
        self.ran(PLUGIN_HEADERS, &run);
        parse::plugin_headers(&run.output()).map(|parsed| parsed.value)
    }

    /// `SUBSITE_ACTIVATIONS` ([`WpCommand::subsite_activations`]), parsed:
    /// on the site's own URL, or on another site of the network
    /// ([`Session::run_at`]; its [`SubsiteActivations::current`] says
    /// which site that URL loaded).
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    /// * `url` - Another site's URL to run it on, if any
    ///
    /// # Errors
    ///
    /// [`Session::run`]'s errors, and the parser's.
    pub(crate) async fn subsite_activations(
        &self,
        session: &Session<'_>,
        url: Option<&str>,
    ) -> Result<SubsiteActivations> {
        let command = WpCommand::subsite_activations();
        let (label, run) = match url {
            Some(url) => (
                format!("wp --url={url} eval SUBSITE_ACTIVATIONS"),
                session.run_at(&command, url).await,
            ),
            None => (SUBSITE_ACTIVATIONS.to_string(), session.run(&command).await),
        };
        let run = self.reported(&label, run)?;
        self.ran(&label, &run);
        parse::subsite_activations(&run.output()).map(|parsed| parsed.value)
    }

    /// Run the boot check.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session
    ///
    /// # Errors
    ///
    /// [`Session::run`]'s errors.
    pub(crate) async fn boot_check(&self, session: &Session<'_>) -> Result<CommandRun> {
        let run = self.reported(BOOT_CHECK, session.run(&WpCommand::boot_check()).await)?;
        self.ran(BOOT_CHECK, &run);
        Ok(run)
    }

    /// Run `steps` as one script on the session's server (the ownership
    /// step's checks and repairs, plan §6.8), reported as `label` whatever
    /// its exit.
    ///
    /// # Arguments
    ///
    /// * `session` - The site's session (its transport and timeout)
    /// * `label` - What runs, for the event
    /// * `steps` - The statements
    ///
    /// # Returns
    ///
    /// Each statement's output, or why the output cannot be split.
    ///
    /// # Errors
    ///
    /// The call's transport-level errors ([`call`]).
    pub(crate) async fn steps(
        &self,
        session: &Session<'_>,
        label: &str,
        steps: Steps,
    ) -> Result<std::result::Result<Vec<StepOutput>, StepsError>> {
        let nonce = Nonce::random();
        let count = steps.len();
        let script = Script::steps(nonce.clone(), &steps);
        let result = call(session.transport(), script, session.timeout()).await;
        let execution = self.reported(label, result)?;
        self.executed(label, &execution);
        Ok(split(&execution, &nonce, count))
    }

    /// Run `script` through `transport` ([`call`]) and report it as
    /// `label` whatever its exit, with stdout after the script's frame (a
    /// `wp run` command, plan §6.12).
    ///
    /// # Arguments
    ///
    /// * `transport` - Where it runs
    /// * `label` - What runs, for the event
    /// * `script` - The script
    /// * `timeout` - How long it may run
    ///
    /// # Errors
    ///
    /// [`call`]'s errors (the call did not run the script to its end).
    pub(crate) async fn framed(
        &self,
        transport: &dyn Transport,
        label: &str,
        script: Script,
        timeout: Duration,
    ) -> Result<Execution> {
        let nonce = script.nonce().clone();
        let execution = self.reported(label, call(transport, script, timeout).await)?;
        let event = CommandEvent::new(
            label,
            execution.exit(),
            framed_stdout(&execution, &nonce),
            execution.stderr().bytes(),
            execution.elapsed(),
        )
        .with_stdout_truncated(execution.stdout().is_truncated());
        self.emit(event);
        Ok(execution)
    }

    /// `result`, its error reported first when the call had started.
    ///
    /// # Arguments
    ///
    /// * `label` - What ran
    /// * `result` - The call's result
    fn reported<T>(&self, label: &str, result: Result<T>) -> Result<T> {
        if let Err(error) = &result {
            self.failed(label, error);
        }
        result
    }

    /// Report a command that ran to its end.
    ///
    /// # Arguments
    ///
    /// * `label` - What ran
    /// * `run` - The run
    fn ran(&self, label: &str, run: &CommandRun) {
        let output = run.output();
        let event = CommandEvent::new(
            label,
            Exit::Status(run.exit_code()),
            output.stdout(),
            output.stderr(),
            run.elapsed(),
        )
        .with_stdout_truncated(output.stdout_truncated());
        self.emit(event);
    }

    /// Report a command whose call started but did not end with a status
    /// (an ssh failure, a timeout, a kill, a script the server did not
    /// run): its exit, and the failure as its stderr (the transport's own
    /// output is in the error). Nothing is reported for an error of a call
    /// that never started ([`Error::exit`] is `None`).
    ///
    /// # Arguments
    ///
    /// * `label` - What ran
    /// * `error` - Why it failed
    fn failed(&self, label: &str, error: &Error) {
        if let Some(exit) = error.exit() {
            let message = error.to_string();
            let event = CommandEvent::new(label, exit, b"", message.as_bytes(), Duration::ZERO);
            self.emit(event);
        }
    }

    /// `transport`, each call through it reported as `label` (scripts that
    /// are not WP-CLI commands: the site lock's).
    ///
    /// # Arguments
    ///
    /// * `transport` - The real transport
    /// * `label` - What each call is reported as
    pub(crate) fn recording<'a>(
        &'a self,
        transport: &'a dyn Transport,
        label: &'static str,
    ) -> Recorder<'a> {
        Recorder {
            inner: transport,
            commands: self,
            label: Mutex::new(Label {
                text: label,
                hides_output: false,
            }),
        }
    }

    /// Report a raw call (a probe script), whatever its exit.
    ///
    /// # Arguments
    ///
    /// * `label` - What ran
    /// * `execution` - The call's result
    fn executed(&self, label: &str, execution: &Execution) {
        let label = Label {
            text: label,
            hides_output: false,
        };
        self.executed_as(label, execution);
    }

    /// [`executed`](Self::executed), hiding the output if `label` says so.
    ///
    /// # Arguments
    ///
    /// * `label` - What ran
    /// * `execution` - The call's result
    fn executed_as(&self, label: Label<'_>, execution: &Execution) {
        let event = CommandEvent::new(
            label.text,
            execution.exit(),
            label.told(execution.stdout().bytes()),
            label.told(execution.stderr().bytes()),
            execution.elapsed(),
        )
        .with_stdout_truncated(execution.stdout().is_truncated());
        self.emit(event);
    }

    /// Send `command`'s event.
    ///
    /// # Arguments
    ///
    /// * `command` - The event's command
    fn emit(&self, command: CommandEvent) {
        self.reporter.report(&SiteEvent::Command {
            site: self.site.clone(),
            command,
        });
    }
}

/// What an event has in place of an output it hides ([`Label::hides_output`]).
pub(crate) const HIDDEN_OUTPUT: &str =
    "(not shown: it may have the hash of a package that holds a license key)";

/// What a [`Recorder`]'s calls are reported as.
#[derive(Debug, Clone, Copy)]
struct Label<'a> {
    /// What ran.
    text: &'a str,
    /// Whether [`HIDDEN_OUTPUT`] is reported instead of the stdout and the
    /// stderr.
    hides_output: bool,
}

impl Label<'_> {
    /// What is reported of `output`: itself, or [`HIDDEN_OUTPUT`]. An empty
    /// one is always reported as such.
    ///
    /// # Arguments
    ///
    /// * `output` - The call's stdout or stderr
    fn told<'o>(&self, output: &'o [u8]) -> &'o [u8] {
        if self.hides_output && !output.is_empty() {
            HIDDEN_OUTPUT.as_bytes()
        } else {
            output
        }
    }
}

/// A transport that reports each call it passes on under its current
/// label (the probe's scripts, the site lock's; staging relabels it before
/// each kind of call).
pub(crate) struct Recorder<'a> {
    /// The real transport.
    inner: &'a dyn Transport,
    /// Where the calls are reported.
    commands: &'a SiteCommands<'a>,
    /// What the next calls are reported as.
    label: Mutex<Label<'static>>,
}

impl Recorder<'_> {
    /// Report the next calls as `label`.
    ///
    /// # Arguments
    ///
    /// * `label` - What they are reported as
    pub(crate) fn relabel(&self, label: &'static str) {
        self.set(label, false);
    }

    /// [`relabel`](Self::relabel), for calls whose output has the hash of
    /// `package`: not reported when the package holds a secret
    /// ([`PluginPackage::holds_secret`]).
    ///
    /// # Arguments
    ///
    /// * `label` - What they are reported as
    /// * `package` - The package they read
    pub(crate) fn relabel_hashing(&self, label: &'static str, package: &PluginPackage) {
        self.set(label, package.holds_secret());
    }

    /// Set the label of the next calls.
    ///
    /// # Arguments
    ///
    /// * `text` - What they are reported as
    /// * `hides_output` - Whether their output is not reported
    fn set(&self, text: &'static str, hides_output: bool) {
        *self.label.lock().unwrap_or_else(PoisonError::into_inner) = Label { text, hides_output };
    }

    /// What the next calls are reported as.
    fn label(&self) -> Label<'static> {
        *self.label.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Transport for Recorder<'_> {
    fn execute<'b>(&'b self, request: &'b Request) -> BoxFuture<'b, Result<Execution>> {
        Box::pin(async move {
            let label = self.label();
            let execution = self.inner.execute(request).await?;
            self.commands.executed_as(label, &execution);
            Ok(execution)
        })
    }
}

#[cfg(test)]
mod tests;
