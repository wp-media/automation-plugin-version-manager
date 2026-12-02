//! `list`: which plugins each site has, with variants (plan §5.3 `wp list`,
//! §6.9, P5.2). Read-only: no lock, no confirmation, retried on connection
//! failures ([`Retries::READS`]).
//!
//! Per site, in one [`Session`]:
//!
//! 1. the probe (identity, WP-CLI, WordPress);
//! 2. `wp plugin list` (plugins skipped), parsed strictly: a list that
//!    cannot be read with certainty fails the site, never shows as empty;
//! 3. the rows the [`ListFilter`] selects (slugs by WP-CLI's own lookup,
//!    an apvm project's slugs, a status), in WP-CLI's order;
//! 4. the markers of the shown plugins whose variants need them, in one
//!    script as the site's identity (plan §6.9 "Detection on a site"). A
//!    check that cannot tell (an unreadable or irregular file, a refused
//!    `sudo`) makes the variant unknown with a warning, never a guess
//!    (plan §9).
//!
//! Each step is a [`SiteEvent::SiteStep`]; each remote command a
//! [`SiteEvent::Command`]; each finding a [`SiteEvent::SiteWarning`]. A
//! site that cannot be listed is that site's error: the others are listed
//! all the same (plan §9 item 8).

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::model::SiteVariant;
use super::runner::{Retries, Runner, SiteRun};
use super::variants::{
    MarkerAnswer, has_markers, marker_answer, marker_statements, site_variant, unknown_label,
};
use crate::error::{Error, Result};
use crate::hints::{PluginHint, PluginHints};
use crate::inventory::{ResolvedServer, ResolvedSite};
use crate::problem::{Problem, quoted_clipped};
use crate::progress::{CommandEvent, SiteEvent, SiteReporter};
use crate::remote::call::call;
use crate::remote::steps::{StepOutput, Steps, split};
use crate::remote::{Exit, Nonce, Script, Statement, Transport};
use crate::session::Session;
use crate::wp::parse::{self, Notices, excerpt};
use crate::wp::probe::ProbeFailure;
use crate::wp::{Lookup, PluginList, PluginRow, PluginStatus, Slug, WpCommand};

#[cfg(test)]
pub(crate) mod tests;

/// The probe step name of the marker checks, in messages.
const MARKER_STEP: &str = "variant markers";

/// Which plugins a list shows on each site. Empty: every plugin WP-CLI
/// lists (must-use plugins and drop-ins included).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// Only plugins WP-CLI takes for one of these (none: every plugin), in
    /// the order given, without repeats.
    slugs: Vec<Slug>,
    /// Only plugins with this status.
    status: Option<PluginStatus>,
}

impl ListFilter {
    /// A filter that keeps every plugin.
    pub fn new() -> Self {
        Self::default()
    }

    /// The same filter, keeping only plugins WP-CLI takes for one of
    /// `slugs` (added to those already kept; repeats ignored).
    ///
    /// # Arguments
    ///
    /// * `slugs` - The plugins
    pub fn with_slugs(mut self, slugs: impl IntoIterator<Item = Slug>) -> Self {
        for slug in slugs {
            if !self.slugs.contains(&slug) {
                self.slugs.push(slug);
            }
        }
        self
    }

    /// The same filter, keeping only the plugins of apvm project `project`
    /// (every slug it installs, plan §4.3 `--project`).
    ///
    /// # Arguments
    ///
    /// * `hints` - What apvm knows about its projects
    /// * `project` - The project's name (`backwpup`)
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] at `project` naming the known projects, when
    /// `hints` has no such project.
    pub fn with_project(self, hints: &PluginHints, project: &str) -> Result<Self> {
        let Some(found) = hints.project(project) else {
            return Err(unknown_project(hints, project));
        };
        let slugs: Vec<Slug> = found.slugs().map(Slug::new).collect::<Result<_>>()?;
        Ok(self.with_slugs(slugs))
    }

    /// The same filter, keeping only plugins whose status is `status`
    /// (exactly: `active` does not keep `active-network`).
    ///
    /// # Arguments
    ///
    /// * `status` - The status
    pub fn with_status(mut self, status: PluginStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// The slugs kept (empty: every plugin).
    pub fn slugs(&self) -> &[Slug] {
        &self.slugs
    }

    /// The status kept, if any.
    pub fn status(&self) -> Option<&PluginStatus> {
        self.status.as_ref()
    }

    /// The rows of `list` this filter keeps, in WP-CLI's order, and what is
    /// worth a warning: rows whose file name is not UTF-8 that a slug may
    /// name (WP-CLI cannot print their names).
    ///
    /// A slug keeps every row WP-CLI's fetcher may take for it
    /// ([`PluginList::find`]): the plugin, several when it is ambiguous, or
    /// the must-use plugin or drop-in that may hide it.
    ///
    /// # Arguments
    ///
    /// * `list` - The site's plugins
    fn select<'l>(&self, list: &'l PluginList) -> (Vec<&'l PluginRow>, Vec<ListWarning>) {
        let mut warnings = Vec::new();
        let rows: Vec<&PluginRow> = if self.slugs.is_empty() {
            list.rows().iter().collect()
        } else {
            let mut named: Vec<&PluginRow> = Vec::new();
            for slug in &self.slugs {
                let found = match list.find(slug) {
                    Lookup::Found(row) => vec![row],
                    Lookup::Ambiguous(rows) => rows,
                    Lookup::Shadowed { by } => vec![by],
                    Lookup::Unreadable { count } => {
                        warnings.push(ListWarning::UnreadableMatches {
                            slug: slug.clone(),
                            count,
                        });
                        Vec::new()
                    }
                    _ => Vec::new(),
                };
                named.extend(found);
            }
            list.rows()
                .iter()
                .filter(|row| named.iter().any(|kept| std::ptr::eq(*kept, *row)))
                .collect()
        };
        let rows = rows
            .into_iter()
            .filter(|row| {
                self.status
                    .as_ref()
                    .is_none_or(|status| row.status() == status)
            })
            .collect();
        (rows, warnings)
    }
}

/// [`Error::InvalidInput`] for a project `hints` does not know.
///
/// # Arguments
///
/// * `hints` - What apvm knows about its projects
/// * `project` - The name given
pub(crate) fn unknown_project(hints: &PluginHints, project: &str) -> Error {
    let known: Vec<&str> = hints.projects().iter().map(|p| p.name.as_str()).collect();
    let known = if known.is_empty() {
        "none".to_string()
    } else {
        known.join(", ")
    };
    Error::InvalidInput {
        subject: "plugin selection".into(),
        problems: vec![Problem::new(
            "project",
            format!(
                "unknown apvm project {} (known: {known})",
                quoted_clipped(project)
            ),
        )],
    }
}

/// One site's plugins, as listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteListing {
    /// The plugins the filter kept, in WP-CLI's order.
    pub plugins: Vec<ListedPlugin>,
    /// How many plugins WP-CLI listed without a name or file (a file name
    /// that is not valid UTF-8): they exist, but are not shown.
    pub unnamed: usize,
    /// What is worth telling about the site's list.
    pub warnings: Vec<ListWarning>,
}

/// A plugin on a site. `name`, `file` and `title` are the site's own text:
/// escape them before showing them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPlugin {
    /// WP-CLI's name (`akismet`, `hello`, `advanced-cache.php`).
    pub name: String,
    /// Its status.
    pub status: PluginStatus,
    /// The `Version` header, if any.
    pub version: Option<String>,
    /// The main file (`akismet/akismet.php`).
    pub file: String,
    /// The `Plugin Name` header, if any.
    pub title: Option<String>,
    /// The variant, for a plugin of an apvm project with variants.
    pub variant: Option<ListedVariant>,
}

/// The variant of a listed plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedVariant {
    /// What the markers say.
    pub detected: SiteVariant,
    /// How it is shown: the variant's name (`pro-en`), or the family's
    /// undetermined label (`pro-?`, ending in `?`, which no name does).
    pub label: String,
}

/// Something about a site's list worth telling; it does not fail the site.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ListWarning {
    /// WP-CLI printed PHP notices (or other lines) around the list; they
    /// were skipped (plan §9 item 2).
    #[error(
        "WP-CLI printed {total} other line(s) around the plugin list{}",
        first_line(lines)
    )]
    PhpNotices {
        /// How many lines were skipped.
        total: usize,
        /// Excerpts of the first ones, escaped.
        lines: Vec<String>,
    },
    /// Plugins WP-CLI listed without a name (a file name that is not valid
    /// UTF-8): they exist but are not shown, and apvm cannot manage them.
    #[error("{count} plugin(s) have a file name that is not valid UTF-8 and are not shown")]
    UnnamedPlugins {
        /// How many.
        count: usize,
    },
    /// Plugins whose file name is not valid UTF-8 may be the one a slug
    /// names: what is shown for it may be incomplete.
    #[error("{count} plugin(s) with a file name that is not valid UTF-8 may be '{slug}'")]
    UnreadableMatches {
        /// The slug asked for.
        slug: Slug,
        /// How many such plugins.
        count: usize,
    },
    /// The markers of several variants matched, so the variant is unknown.
    #[error("the markers of several variants of '{slug}' match: {}", variants.join(", "))]
    AmbiguousVariant {
        /// The plugin.
        slug: Slug,
        /// The variants whose markers matched.
        variants: Vec<String>,
    },
    /// A marker check of the plugin could not tell whether its needle is
    /// there (an unreadable or irregular file, a refused `sudo`), so its
    /// variant is unknown rather than guessed (plan §9).
    #[error("cannot read the variant markers of '{slug}' ({reason}); its variant is unknown")]
    UnreadableMarkers {
        /// The plugin.
        slug: Slug,
        /// The first failed check's exit status and first stderr line
        /// (`exit 1: sudo: a password is required`), escaped and cut.
        reason: String,
    },
}

/// Whether `error` is the marker checks' `probe_failed` (their script's
/// output could not be split), not the probe's: `apvm site test` runs the
/// probe only, so it cannot diagnose this one; the run log can.
///
/// # Arguments
///
/// * `error` - A site's failure
pub fn is_marker_failure(error: &Error) -> bool {
    matches!(error, Error::Probe(failure)
        if matches!(**failure, ProbeFailure::Unreadable { step: MARKER_STEP, .. }))
}

/// `: <first line>` of skipped lines, or nothing.
///
/// # Arguments
///
/// * `lines` - Their excerpts
fn first_line(lines: &[String]) -> String {
    lines
        .first()
        .map(|line| format!(" (first: {line})"))
        .unwrap_or_default()
}

/// List `sites`, at most `jobs` at once, each through the transport
/// `transports` gives for its server; reads are retried on connection
/// failures ([`Retries::READS`]).
///
/// # Arguments
///
/// * `sites` - The sites, resolved
/// * `jobs` - Sites listed at once
/// * `transports` - The transport to a server (shared by its sites)
/// * `hints` - What apvm knows about its plugins (variants)
/// * `filter` - Which plugins to show
/// * `reporter` - Receives the events
///
/// # Returns
///
/// One [`SiteRun`] per site, in the order of `sites`: its listing, or why
/// it could not be listed.
pub async fn list<'s, P>(
    sites: &'s [ResolvedSite],
    jobs: NonZeroUsize,
    transports: P,
    hints: &PluginHints,
    filter: &ListFilter,
    reporter: &dyn SiteReporter,
) -> Vec<SiteRun<'s, SiteListing>>
where
    P: Fn(&ResolvedServer) -> Arc<dyn Transport>,
{
    let runner = Runner::new(jobs).with_retries(Retries::READS);
    let transports = &transports;
    runner
        .run(sites, reporter, |site| async move {
            let transport = transports(&site.server);
            list_site(transport.as_ref(), site, hints, filter, reporter).await
        })
        .await
}

/// List one site through `transport` (the module's steps).
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site, resolved
/// * `hints` - What apvm knows about its plugins
/// * `filter` - Which plugins to show
/// * `reporter` - Receives the steps, commands and warnings
///
/// # Errors
///
/// The probe's errors; a transport failure; [`Error::WpOutput`] when the
/// list cannot be read with certainty; [`Error::Probe`]
/// ([`ProbeFailure::Unreadable`], `probe_failed`) when the marker script's
/// output cannot be split into its checks (a check that ran but could not
/// tell is a [`ListWarning::UnreadableMarkers`] instead).
pub async fn list_site(
    transport: &dyn Transport,
    site: &ResolvedSite,
    hints: &PluginHints,
    filter: &ListFilter,
    reporter: &dyn SiteReporter,
) -> Result<SiteListing> {
    let read = read_site(transport, site, reporter).await?;
    let (rows, mut warnings) = filter.select(&read.list);
    let plugins = read
        .describe(hints, &read.list, &rows, &mut warnings, reporter)
        .await?;
    // Rows without a name matter when every plugin is shown; a slug's own
    // unreadable matches are already its warning.
    let unnamed = if filter.slugs().is_empty() {
        read.list.unnamed()
    } else {
        0
    };
    warnings.splice(0..0, list_warnings(&read.notices, unnamed));
    report_warnings(reporter, site, &warnings);
    Ok(SiteListing {
        plugins,
        unnamed: read.list.unnamed(),
        warnings,
    })
}

/// A site probed and its plugins read: the first two steps of a read
/// (shared by `list` and `status`).
pub(crate) struct SiteRead<'t> {
    /// The site, resolved.
    pub(crate) site: &'t ResolvedSite,
    /// The probed site.
    pub(crate) session: Session<'t>,
    /// `plugin list`.
    pub(crate) list: PluginList,
    /// The lines skipped around the list.
    pub(crate) notices: Notices,
}

/// Probe `site` and read its plugins (steps `probing`, `reading
/// plugins`).
///
/// # Arguments
///
/// * `transport` - Where the site's server is
/// * `site` - The site, resolved
/// * `reporter` - Receives the steps and the command
///
/// # Errors
///
/// The probe's errors; a transport failure; [`Error::WpOutput`] when the
/// list cannot be read with certainty.
pub(crate) async fn read_site<'t>(
    transport: &'t dyn Transport,
    site: &'t ResolvedSite,
    reporter: &dyn SiteReporter,
) -> Result<SiteRead<'t>> {
    site_step(reporter, site, "probing");
    let session = Session::open(transport, site).await?;
    site_step(reporter, site, "reading plugins");
    let (list, notices) = read_plugins(&session, reporter).await?;
    Ok(SiteRead {
        site,
        session,
        list,
        notices,
    })
}

impl SiteRead<'_> {
    /// `rows` of `list` as shown, with their variants: the markers of
    /// those that need them are read in one script (step `checking
    /// variants`).
    ///
    /// # Arguments
    ///
    /// * `hints` - What apvm knows about its plugins
    /// * `list` - The list `rows` come from (this read's, or a
    ///   `REGULAR_PLUGINS` read of the same site)
    /// * `rows` - The rows to show
    /// * `warnings` - Receives ambiguous and unreadable variants
    /// * `reporter` - Receives the step and the command
    ///
    /// # Errors
    ///
    /// A transport failure; [`Error::Probe`] (`probe_failed`) when the
    /// marker script's output cannot be split into its checks.
    pub(crate) async fn describe(
        &self,
        hints: &PluginHints,
        list: &PluginList,
        rows: &[&PluginRow],
        warnings: &mut Vec<ListWarning>,
        reporter: &dyn SiteReporter,
    ) -> Result<Vec<ListedPlugin>> {
        let marked = marked_rows(list, rows, hints);
        let matched = if marked.is_empty() {
            Vec::new()
        } else {
            site_step(reporter, self.site, "checking variants");
            read_markers(&self.session, &marked, reporter).await?
        };
        Ok(listed(list, rows, hints, &matched, warnings))
    }
}

/// The variants of the installed plugins `slugs` on the session's site,
/// told as `wp list` tells them (plan §6.9): their markers read in one
/// script as the site's identity. A slug `list` does not resolve, or whose
/// hint declares no variants, is left out; a variant that cannot be told
/// is [`SiteVariant::Unknown`] (never a guess), with a warning when a check
/// failed or several markers matched.
///
/// # Arguments
///
/// * `session` - The site's session
/// * `hints` - What apvm knows about its plugins
/// * `list` - The site's plugins (`plugin list`, or `REGULAR_PLUGINS`)
/// * `slugs` - The installed plugins
/// * `reporter` - Receives the marker command
///
/// # Errors
///
/// A transport failure; [`Error::Probe`] (`probe_failed`) when the marker
/// script's output cannot be split into its checks.
pub(crate) async fn plugin_variants(
    session: &Session<'_>,
    hints: &PluginHints,
    list: &PluginList,
    slugs: &[Slug],
    reporter: &dyn SiteReporter,
) -> Result<(BTreeMap<Slug, SiteVariant>, Vec<ListWarning>)> {
    let named: Vec<(&Slug, &PluginRow)> = slugs
        .iter()
        .filter_map(|slug| Some((slug, list.resolve(slug)?.row())))
        .collect();
    let rows: Vec<&PluginRow> = named.iter().map(|(_, row)| *row).collect();
    let marked = marked_rows(list, &rows, hints);
    let readings = if marked.is_empty() {
        Vec::new()
    } else {
        read_markers(session, &marked, reporter).await?
    };
    let mut warnings = Vec::new();
    let shown = listed(list, &rows, hints, &readings, &mut warnings);
    let variants = named
        .iter()
        .zip(shown)
        .filter_map(|((slug, _), plugin)| Some(((*slug).clone(), plugin.variant?.detected)))
        .collect();
    Ok((variants, warnings))
}

/// Report that `site` moved to `step`.
///
/// # Arguments
///
/// * `reporter` - Receives the event
/// * `site` - The site
/// * `step` - What it does now
fn site_step(reporter: &dyn SiteReporter, site: &ResolvedSite, step: &str) {
    reporter.report(&SiteEvent::SiteStep {
        site: site.id.clone(),
        step: step.to_string(),
    });
}

/// Report each of `warnings` as a [`SiteEvent::SiteWarning`] of `site`.
///
/// # Arguments
///
/// * `reporter` - Receives the events
/// * `site` - The site
/// * `warnings` - What to tell
pub(crate) fn report_warnings<W: std::fmt::Display>(
    reporter: &dyn SiteReporter,
    site: &ResolvedSite,
    warnings: &[W],
) {
    for warning in warnings {
        reporter.report(&SiteEvent::SiteWarning {
            site: site.id.clone(),
            message: warning.to_string(),
        });
    }
}

/// `wp plugin list` on the session's site, reported as a command.
///
/// # Arguments
///
/// * `session` - The site's session
/// * `reporter` - Receives the command
///
/// # Errors
///
/// The session's errors; [`Error::WpOutput`] for an unreadable list.
async fn read_plugins(
    session: &Session<'_>,
    reporter: &dyn SiteReporter,
) -> Result<(PluginList, Notices)> {
    let run = session.run(&WpCommand::plugin_list()).await?;
    let output = run.output();
    let event = CommandEvent::new(
        format!("wp {}", run.kind().label()),
        Exit::Status(run.exit_code()),
        output.stdout(),
        output.stderr(),
        run.elapsed(),
    )
    .with_stdout_truncated(output.stdout_truncated());
    reporter.report(&SiteEvent::Command {
        site: session.site_id().to_string(),
        command: event,
    });
    let parsed = parse::plugin_list(&output)?;
    Ok((parsed.value, parsed.notices))
}

/// A shown plugin whose variant needs its markers read.
#[derive(Debug, Clone, Copy)]
struct Marked<'a> {
    /// Its index in the shown rows.
    row: usize,
    /// Its slug (its folder).
    slug: &'a str,
    /// Its hint.
    hint: &'a PluginHint,
}

/// The shown rows whose variant needs their markers read: folder plugins
/// apvm can name by a slug whose hint has markers, in that folder.
///
/// # Arguments
///
/// * `list` - The site's plugins
/// * `rows` - The rows shown
/// * `hints` - What apvm knows about its plugins
fn marked_rows<'a>(
    list: &PluginList,
    rows: &[&PluginRow],
    hints: &'a PluginHints,
) -> Vec<Marked<'a>> {
    rows.iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let (hint, slug) = variant_hint(list, row, hints)?;
            let in_folder = row.file().split_once('/').map(|(dir, _)| dir) == Some(slug);
            (in_folder && has_markers(hint)).then_some(Marked {
                row: index,
                slug: hint.slug.as_str(),
                hint,
            })
        })
        .collect()
}

/// The hint of `row`'s plugin when apvm can name it by a slug and its
/// project declares variants, with that slug.
///
/// # Arguments
///
/// * `list` - The site's plugins
/// * `row` - A row of `list`
/// * `hints` - What apvm knows about its plugins
fn variant_hint<'h>(
    list: &PluginList,
    row: &PluginRow,
    hints: &'h PluginHints,
) -> Option<(&'h PluginHint, &'h str)> {
    let slug = list.slug_of(row)?;
    let hint = hints.plugin(slug.as_str())?;
    (!hint.variants.is_empty()).then_some((hint, hint.slug.as_str()))
}

/// Read the markers of `marked` in one script as the site's identity.
///
/// # Arguments
///
/// * `session` - The site's session (its identity, plugins directory,
///   server and command timeout)
/// * `marked` - The plugins whose markers to read
/// * `reporter` - Receives the command
///
/// # Returns
///
/// For each of `marked`, in order, what its checks said.
///
/// # Errors
///
/// A transport failure; [`Error::Probe`] (`probe_failed`) when the
/// script's output cannot be split into its checks.
async fn read_markers(
    session: &Session<'_>,
    marked: &[Marked<'_>],
    reporter: &dyn SiteReporter,
) -> Result<Vec<MarkerReading>> {
    let probe = session.probe();
    let mut owners = Vec::new();
    let mut statements: Vec<Statement> = Vec::new();
    for (position, plugin) in marked.iter().enumerate() {
        let slug = Slug::new(plugin.slug)?;
        for (variant, statement) in marker_statements(
            &probe.identity.identity,
            &probe.plugins_dir.path,
            &slug,
            plugin.hint,
        ) {
            owners.push((position, variant));
            statements.push(statement);
        }
    }
    let mut statements = statements.into_iter();
    let Some(first) = statements.next() else {
        return Ok(vec![MarkerReading::default(); marked.len()]);
    };
    let steps = Steps::new(first, statements);
    let count = steps.len();
    let nonce = Nonce::random();
    let execution = call(
        session.transport(),
        Script::steps(nonce.clone(), &steps),
        session.timeout(),
    )
    .await?;
    reporter.report(&SiteEvent::Command {
        site: session.site_id().to_string(),
        command: marker_event(&execution, count),
    });
    let outputs = split(&execution, &nonce, count).map_err(|error| {
        Error::Probe(Box::new(ProbeFailure::Unreadable {
            step: MARKER_STEP,
            reason: error.to_string(),
        }))
    })?;
    let mut readings = vec![MarkerReading::default(); marked.len()];
    for ((position, variant), output) in owners.into_iter().zip(outputs) {
        if let Some(reading) = readings.get_mut(position) {
            reading.record(variant, &output);
        }
    }
    Ok(readings)
}

/// What a marked plugin's checks said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MarkerReading {
    /// Indexes (in its hint's variants) of the markers found.
    found: BTreeSet<usize>,
    /// Why the first check that could not tell failed
    /// ([`check_failure`]); the variant is then unknown.
    unreadable: Option<String>,
}

impl MarkerReading {
    /// Record the output of the check of variant `variant`.
    ///
    /// # Arguments
    ///
    /// * `variant` - The variant's index in its hint
    /// * `output` - Its check's output
    fn record(&mut self, variant: usize, output: &StepOutput) {
        match marker_answer(output.status) {
            MarkerAnswer::Found => {
                self.found.insert(variant);
            }
            MarkerAnswer::Absent => {}
            MarkerAnswer::Unreadable => {
                self.unreadable.get_or_insert_with(|| check_failure(output));
            }
        }
    }
}

/// `exit <status>`, then `: ` and the first non-blank line of a failed
/// check's stderr when there is one, escaped and cut ([`excerpt`]).
///
/// # Arguments
///
/// * `output` - The check's output
fn check_failure(output: &StepOutput) -> String {
    let line = output
        .stderr
        .split(|byte| *byte == b'\n')
        .map(<[u8]>::trim_ascii)
        .find(|line| !line.is_empty());
    match line {
        Some(line) => format!("exit {}: {}", output.status, excerpt(line)),
        None => format!("exit {}", output.status),
    }
}

/// The run log's event of the marker checks: their script's exit and
/// output (statuses are in the marker lines).
///
/// # Arguments
///
/// * `execution` - The call
/// * `count` - How many checks it ran
fn marker_event(execution: &crate::remote::Execution, count: usize) -> CommandEvent {
    CommandEvent::new(
        format!("grep -F -q (variant markers, {count} check(s))"),
        execution.exit(),
        execution.stdout().bytes(),
        execution.stderr().bytes(),
        execution.elapsed(),
    )
    .with_stdout_truncated(execution.stdout().is_truncated())
}

/// The shown plugins, with their variants.
///
/// # Arguments
///
/// * `list` - The site's plugins
/// * `rows` - The rows shown
/// * `hints` - What apvm knows about its plugins
/// * `readings` - The marker checks' answers, by marked row
///   ([`marked_rows`] order)
/// * `warnings` - Receives ambiguous and unreadable variants
fn listed(
    list: &PluginList,
    rows: &[&PluginRow],
    hints: &PluginHints,
    readings: &[MarkerReading],
    warnings: &mut Vec<ListWarning>,
) -> Vec<ListedPlugin> {
    let marked = marked_rows(list, rows, hints);
    rows.iter()
        .enumerate()
        .map(|(index, row)| {
            let found = marked
                .iter()
                .position(|plugin| plugin.row == index)
                .and_then(|position| readings.get(position));
            ListedPlugin {
                name: row.name().to_string(),
                status: row.status().clone(),
                version: row.version().map(str::to_string),
                file: row.file().to_string(),
                title: row.title().map(str::to_string),
                variant: variant_of(list, row, hints, found, warnings),
            }
        })
        .collect()
}

/// `row`'s variant: none unless its plugin has variants; for a marked
/// plugin, what its markers say (unknown when they were not read: a
/// single-file plugin, or one outside its slug's folder; unknown with a
/// warning when a check could not tell); for one unmarked variant, that
/// one. A row apvm cannot name by a slug is [`unnamed_variant`]'s.
///
/// # Arguments
///
/// * `list` - The site's plugins
/// * `row` - The row
/// * `hints` - What apvm knows about its plugins
/// * `reading` - Its marker checks' answers, when they were read
/// * `warnings` - Receives an ambiguous or unreadable variant
fn variant_of(
    list: &PluginList,
    row: &PluginRow,
    hints: &PluginHints,
    reading: Option<&MarkerReading>,
    warnings: &mut Vec<ListWarning>,
) -> Option<ListedVariant> {
    if list.slug_of(row).is_none() {
        return unnamed_variant(row, hints);
    }
    let (hint, slug) = variant_hint(list, row, hints)?;
    let detected = match reading {
        Some(reading) => read_variant(hint, slug, reading, warnings)?,
        None if has_markers(hint) => SiteVariant::Unknown,
        None => site_variant(hint, &BTreeSet::new()).0?,
    };
    Some(labelled(hint, detected))
}

/// The variant `reading` tells for `hint`'s plugin `slug`: unknown, with
/// a warning, when a check could not tell or several markers matched.
///
/// # Arguments
///
/// * `hint` - The plugin's hint
/// * `slug` - Its slug
/// * `reading` - Its marker checks' answers
/// * `warnings` - Receives an ambiguous or unreadable variant
fn read_variant(
    hint: &PluginHint,
    slug: &str,
    reading: &MarkerReading,
    warnings: &mut Vec<ListWarning>,
) -> Option<SiteVariant> {
    let slug = Slug::new(slug).ok();
    if let Some(reason) = &reading.unreadable {
        if let Some(slug) = slug {
            let reason = reason.clone();
            warnings.push(ListWarning::UnreadableMarkers { slug, reason });
        }
        return Some(SiteVariant::Unknown);
    }
    let (variant, ambiguous) = site_variant(hint, &reading.found);
    if let (Some(variants), Some(slug)) = (ambiguous, slug) {
        warnings.push(ListWarning::AmbiguousVariant { slug, variants });
    }
    variant
}

/// The variant of a regular row apvm cannot name by a slug (another
/// headered file in the folder: `backwpup-pro/extra.php` next to
/// `backwpup-pro/backwpup.php`) whose folder, or `<name>.php`, is a slug
/// with variants: unknown when that slug has markers (they are only read
/// for a plugin apvm can single out), else the slug's one variant, as for
/// a named row. Never a guess from the folder alone (audit F4).
///
/// # Arguments
///
/// * `row` - The row
/// * `hints` - What apvm knows about its plugins
fn unnamed_variant(row: &PluginRow, hints: &PluginHints) -> Option<ListedVariant> {
    if !row.status().is_regular() {
        return None;
    }
    let hint = hints.plugin(row.fetch_name())?;
    let detected = if has_markers(hint) {
        SiteVariant::Unknown
    } else {
        site_variant(hint, &BTreeSet::new()).0?
    };
    Some(labelled(hint, detected))
}

/// `detected` with its label: the variant's name, or `hint`'s unknown
/// label ([`unknown_label`]).
///
/// # Arguments
///
/// * `hint` - The plugin's hint
/// * `detected` - The variant
fn labelled(hint: &PluginHint, detected: SiteVariant) -> ListedVariant {
    let label = match &detected {
        SiteVariant::Known(name) => name.clone(),
        SiteVariant::Unknown => unknown_label(hint),
    };
    ListedVariant { detected, label }
}

/// The warnings about the list itself: skipped lines around it, and rows
/// without a name.
///
/// # Arguments
///
/// * `notices` - The lines skipped around the list
/// * `unnamed` - How many rows had no name
pub(crate) fn list_warnings(notices: &Notices, unnamed: usize) -> Vec<ListWarning> {
    let mut warnings = Vec::new();
    if !notices.is_empty() {
        warnings.push(ListWarning::PhpNotices {
            total: notices.total(),
            lines: notices.lines().to_vec(),
        });
    }
    if unnamed > 0 {
        warnings.push(ListWarning::UnnamedPlugins { count: unnamed });
    }
    warnings
}
