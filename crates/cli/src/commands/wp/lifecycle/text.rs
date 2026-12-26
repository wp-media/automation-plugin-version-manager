//! The text plan and result of a lifecycle run (plan §5.6), and the
//! OPcache note (plan §6.4, D24). Pure: the flow prints what these return.
//!
//! ```text
//! Sites
//!   shop  WordPress user admin (#1, picked)
//!
//! Plan
//!   SITE  PLUGIN        NOW                   ACTIONS
//!   shop  backwpup-pro  5.7.7 · inactive      switch off backwpup → activate → boot check
//!   note: shop backwpup-pro: backwpup is switched off first (…)
//! ✗ blog: ssh_timeout: …
//!   diagnose: apvm site test blog
//!
//! Results
//!   ✓ shop  backwpup-pro  done  backwpup switched off · activated · boots
//! 1 done; 1 of 2 sites failed. Log: …
//! ```
//!
//! A dry run ends with [`dry_run_footer`] instead of results.

use std::collections::BTreeMap;
use std::path::Path;

use apvm_sites::ops::model::{Action, Disposition, PlanItem, PlanWarning, SitePlan};
use apvm_sites::ops::plan::{BatchPlan, PlannedSource};
use apvm_sites::ops::report::{ItemReport, Outcome, Report, SiteError, SiteFailure, SiteReport};
use apvm_sites::wp::InstallMode;
use apvm_sites::wp::Slug;
use apvm_sites::{Code, printable};

use super::confirm::Confirmation;
use super::record::PlanRecord;
use super::words::{self, SiteUser};
use crate::commands::build::approval::limit_option;
use crate::commands::inventory::{Failure, HINT, count, table};
use crate::commands::wp::list::{code_diagnosis, diagnose_line};
use crate::commands::wp::ownership;

/// The note printed once after a run that changed plugin files (plan
/// §6.4, D24): WP-CLI cannot clear PHP-FPM's OPcache, and apvm never
/// resets caches.
pub const OPCACHE_NOTE: &str = "Note: if PHP-FPM on these servers runs OPcache without timestamp \
    checks (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin code.\n";

/// A piece of advice as a notice of a `--json` document: its kind and
/// message.
pub type Advice = (&'static str, String);

/// Each planned site's WordPress user, by site id.
pub type Users = BTreeMap<String, SiteUser>;

// ─────────────────────────────────────────────────────────────────────────────
// Plan
// ─────────────────────────────────────────────────────────────────────────────

/// What the plan renderers read of a plan (so tests can add preflight
/// failures, which only [`SiteManager::plan`](apvm_sites::SiteManager::plan)
/// records).
#[derive(Debug, Clone, Copy)]
pub struct PlanParts<'a> {
    /// The planned sites.
    pub sites: &'a [SitePlan],
    /// The batch's warnings.
    pub warnings: &'a [PlanWarning],
    /// The sites that failed their preflight.
    pub failed: &'a [SiteFailure],
    /// The install's package sources (what install steps bring).
    pub sources: &'a [PlannedSource],
}

impl<'a> PlanParts<'a> {
    /// The parts of `plan`.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan
    pub fn of<S>(plan: &'a BatchPlan<S>) -> Self {
        Self {
            sites: plan.sites(),
            warnings: plan.warnings(),
            failed: plan.failed(),
            sources: plan.sources(),
        }
    }
}

/// The plan in text: each planned site's WordPress user (plan §6.16), one
/// row per item (`SITE PLUGIN NOW ACTIONS`), its notes, the warnings, then
/// each site that failed its preflight with where to look next.
///
/// # Arguments
///
/// * `plan` - The plan
/// * `users` - Each planned site's WordPress user
/// * `log` - The run log, if one is written
pub fn plan_text(plan: PlanParts<'_>, users: &Users, log: Option<&Path>) -> String {
    let mut text = String::new();
    if !plan.sites.is_empty() {
        text.push_str("Sites\n");
        text.push_str(&sites_table(plan.sites, users));
        text.push_str("\nPlan\n");
        text.push_str(&items_table(plan.sites, plan.sources));
        for site in plan.sites {
            text.push_str(&site_notes(site));
        }
    }
    for warning in plan.warnings {
        text.push_str(&format!("  warn: {}\n", words::warning(warning).1));
    }
    for failure in plan.failed {
        text.push_str(&site_failure(&failure.site, &failure.error, log));
    }
    if plan.sites.is_empty() && plan.failed.is_empty() {
        text.push_str("No site to plan.\n");
    }
    text
}

/// `  <site>  WordPress user <user>` per planned site (`?` without one).
///
/// # Arguments
///
/// * `sites` - The planned sites
/// * `users` - Their users
fn sites_table(sites: &[SitePlan], users: &Users) -> String {
    let rows: Vec<Vec<String>> = sites
        .iter()
        .map(|site| {
            let user = users
                .get(&site.site)
                .map_or_else(|| "?".into(), SiteUser::text);
            vec![site.site.clone(), format!("WordPress user {user}")]
        })
        .collect();
    table("  ", &rows)
}

/// The `SITE PLUGIN NOW ACTIONS` table (`—` for a site without items).
///
/// # Arguments
///
/// * `sites` - The planned sites
/// * `sources` - The install's package sources
fn items_table(sites: &[SitePlan], sources: &[PlannedSource]) -> String {
    let mut rows = vec![vec![
        "SITE".to_string(),
        "PLUGIN".into(),
        "NOW".into(),
        "ACTIONS".into(),
    ]];
    for site in sites {
        if site.items.is_empty() {
            rows.push(vec![
                site.site.clone(),
                "—".into(),
                "".into(),
                "nothing selected".into(),
            ]);
        }
        for (index, item) in site.items.iter().enumerate() {
            rows.push(vec![
                site.site.clone(),
                item.slug.to_string(),
                words::now_text(&item.now),
                actions_text(site, index, item, sources),
            ]);
        }
    }
    table("  ", &rows)
}

/// An item's ACTIONS cell: its steps (`deactivate → uninstall`, `install
/// 1.2.0 → activate`, `replace files 1.0 → 2.0 (data kept, stays
/// active)`), or why it does not act.
///
/// # Arguments
///
/// * `site` - Its site's plan
/// * `index` - Its index
/// * `item` - The item
/// * `sources` - The install's package sources
fn actions_text(
    site: &SitePlan,
    index: usize,
    item: &PlanItem,
    sources: &[PlannedSource],
) -> String {
    if let Some(text) = words::disposition_text(&item.disposition) {
        return text;
    }
    let steps: Vec<String> = site
        .steps_of(index)
        .map(
            |step| match install_words(&step.action, item, sources, false) {
                Some((text, InstallMode::Replace)) if stays_active(site, index, item) => {
                    format!("{text} (data kept, stays active)")
                }
                Some((text, InstallMode::Replace)) => format!("{text} (data kept)"),
                Some((text, _)) => text,
                None => words::step_text(&step.action, &item.slug),
            },
        )
        .collect();
    if steps.is_empty() {
        "nothing to do".into()
    } else {
        steps.join(" → ")
    }
}

/// An install step's words with what it replaces and brings
/// ([`words::install_text`]), and its mode; `None` for any other step.
///
/// # Arguments
///
/// * `action` - The step's action
/// * `item` - Its item (what is installed now)
/// * `sources` - The install's package sources
/// * `done` - Past tense (results) instead of imperative (plans)
fn install_words(
    action: &Action,
    item: &PlanItem,
    sources: &[PlannedSource],
    done: bool,
) -> Option<(String, InstallMode)> {
    let Action::Install { source, mode, .. } = action else {
        return None;
    };
    let to = sources.get(*source).and_then(words::incoming_text);
    let from = words::installed_ident(&item.now);
    let text = words::install_text(*mode, from.as_deref(), to.as_deref(), done);
    Some((text, *mode))
}

/// Whether item `index`, active before the plan, stays active through its
/// steps: none of them activates or deactivates it (a `--force` keeps the
/// active state).
///
/// # Arguments
///
/// * `site` - Its site's plan
/// * `index` - Its index
/// * `item` - The item
fn stays_active(site: &SitePlan, index: usize, item: &PlanItem) -> bool {
    let toggles = |action: &Action| {
        matches!(action, Action::Activate { .. } | Action::Deactivate { .. })
            && action.slug() == &item.slug
    };
    item.now.status().is_some_and(|status| status.is_active())
        && !site.steps_of(index).any(|step| toggles(&step.action))
}

/// A site's item notes (`note: <site> <plugin>: …`) and warnings
/// (`warn: <site>: …`).
///
/// # Arguments
///
/// * `site` - The site's plan
fn site_notes(site: &SitePlan) -> String {
    let mut text = String::new();
    for item in &site.items {
        for note in &item.notes {
            let (_, note) = words::note(note, &item.slug);
            text.push_str(&format!("  note: {} {}: {note}\n", site.site, item.slug));
        }
    }
    for warning in &site.warnings {
        let (_, warning) = words::warning(warning);
        text.push_str(&format!("  warn: {}: {warning}\n", site.site));
    }
    text
}

/// `✗ <site>: <code>: <message>` and where to look next.
///
/// # Arguments
///
/// * `site` - The site id
/// * `error` - Why it failed
/// * `log` - The run log, if one is written
fn site_failure(site: &str, error: &SiteError, log: Option<&Path>) -> String {
    let mut text = format!("✗ {site}: {}: {}\n", error.code, printable(&error.message));
    if let Some(diagnosis) = code_diagnosis(site, error.code, true, log) {
        text.push_str(&format!("  {}\n", diagnose_line(&diagnosis)));
    }
    text
}

/// A failed site's `diagnose: …` line as a notice, as [`site_failure`]
/// shows it.
///
/// # Arguments
///
/// * `site` - The site id
/// * `error` - Why it failed
/// * `log` - The run log, if one was written
fn diagnose_hint(site: &str, error: &SiteError, log: Option<&Path>) -> Option<Advice> {
    let diagnosis = code_diagnosis(site, error.code, true, log)?;
    Some((HINT, diagnose_line(&diagnosis)))
}

/// The advice in [`plan_text`] that the dry run's `--json` document has no
/// field for: where to look next for each failed site.
///
/// # Arguments
///
/// * `plan` - The plan
/// * `log` - The run log, if one was written
pub fn plan_advice(plan: PlanParts<'_>, log: Option<&Path>) -> Vec<Advice> {
    let failed = plan.failed.iter();
    failed
        .filter_map(|failure| diagnose_hint(&failure.site, &failure.error, log))
        .collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// Result
// ─────────────────────────────────────────────────────────────────────────────

/// The result in text: one row per item (`<mark> SITE PLUGIN OUTCOME
/// DETAIL`) with what a failed or stopped item already changed
/// (`steps_done`), where it stopped and what else to know below it; then
/// each failed site with where to look next; then the summary.
///
/// # Arguments
///
/// * `report` - What happened
/// * `steps` - The applied plan (`steps_done` in words)
/// * `log` - The run log, if one was written
pub fn result_text(report: &Report, steps: &PlanRecord, log: Option<&Path>) -> String {
    let mut rows = Vec::new();
    let mut details = Vec::new();
    for site in &report.sites {
        for item in &site.items {
            rows.push(item_row(&site.site, item, steps));
            details.push(item_details(&site.site, item, steps));
        }
    }
    let mut text = String::new();
    if !rows.is_empty() {
        text.push_str("Results\n");
        let lines = table("  ", &rows);
        for (line, detail) in lines.lines().zip(&details) {
            text.push_str(line);
            text.push('\n');
            text.push_str(detail);
        }
    }
    for site in &report.sites {
        // The site's own warnings (the site lock: a stale lock removed, a
        // lock left after an in-flight command, a release that failed).
        for warning in &site.warnings {
            let (_, warning) = words::site_warning(warning);
            text.push_str(&format!("  warn: {}: {warning}\n", site.site));
        }
        if let Some(error) = &site.error {
            text.push_str(&site_failure(&site.site, error, log));
        }
    }
    text.push_str(&result_summary(report, log));
    text
}

/// The advice in [`result_text`] that the `--json` document has no field
/// for, in the text's order: how to recover a site that no longer boots,
/// what an ownership report advises ([`ownership::render::advice`]), then
/// where to look next for each failed site.
///
/// # Arguments
///
/// * `report` - What happened
/// * `log` - The run log, if one was written
pub fn result_advice(report: &Report, log: Option<&Path>) -> Vec<Advice> {
    let items = report.sites.iter().flat_map(|site| {
        let of_item = |item| item_advice(&site.site, item);
        site.items.iter().flat_map(of_item)
    });
    let failed = report
        .sites
        .iter()
        .filter_map(|site| diagnose_hint(&site.site, site.error.as_ref()?, log));
    items.chain(failed).collect()
}

/// What to do about a run that failed before its report, for stderr and as
/// notices of the `--json` document: when an install's build reached a time
/// limit, how to give it longer, as an install has no option for it. Empty
/// for any other failure (its message says it).
///
/// # Arguments
///
/// * `failure` - Why the run failed
pub fn failure_advice(failure: &Failure) -> Vec<Advice> {
    let Failure::Core(error) = failure else {
        return Vec::new();
    };
    let Some(option) = limit_option(error) else {
        return Vec::new();
    };
    let build = "apvm build <PLUGIN> <GIT_REF>";
    vec![
        (
            HINT,
            format!(
                "advice: an install cannot raise a build's time limits; put the build in the \
                 cache first, with the same --variants and --ver, then install again: \
                 {build} --warm-cache {option} <SECS>"
            ),
        ),
        (
            HINT,
            format!(
                "advice: if the cache cannot serve it (--no-cache, --repo, --from-repo, another \
                 owner's fork, cache turned off), build it and install the zip: \
                 {build} {option} <SECS>, then apvm wp install --zip <FILE>"
            ),
        ),
    ]
}

/// What to do about a run that ended before its job was made, for stderr and
/// as a notice of the `--json` document. Only opening an install's `--repo`
/// clone can reach a time limit there, and more time does not help a disk or
/// mount that does not answer. Empty for any other failure (its message says
/// it).
///
/// # Arguments
///
/// * `failure` - Why there is no job
pub fn unopened_advice(failure: &Failure) -> Vec<Advice> {
    let Failure::Core(apvm_core::Error::BuildTimedOut { .. }) = failure else {
        return Vec::new();
    };
    let advice = "advice: the --repo directory did not answer in time; check its disk or \
                  network mount";
    vec![(HINT, advice.into())]
}

/// An item's part of [`result_advice`], as [`item_details`] shows it.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
fn item_advice(site: &str, item: &ItemReport) -> Vec<Advice> {
    let recover =
        needs_recovery(item).then(|| (HINT, format!("{RECOVER}: {}", recovery(site, &item.slug))));
    let ownership = item
        .ownership
        .iter()
        .flat_map(|report| ownership::render::advice(report, item.message.as_deref()));
    recover.into_iter().chain(ownership).collect()
}

/// An item's row: mark, site, plugin, outcome, detail.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The applied plan
fn item_row(site: &str, item: &ItemReport, steps: &PlanRecord) -> Vec<String> {
    vec![
        format!("{} {site}", mark(item.outcome)),
        item.slug.to_string(),
        item.outcome.to_string(),
        item_detail(site, item, steps),
    ]
}

/// `✓` done/no-op, `–` skipped, `?` unknown, `✗` blocked/failed.
///
/// # Arguments
///
/// * `outcome` - The item's outcome
fn mark(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Done | Outcome::NoOp => "✓",
        Outcome::Skipped => "–",
        Outcome::Unknown => "?",
        _ => "✗",
    }
}

/// A done item's verified steps in words (`deactivated · uninstalled`), or
/// for a clean ownership check without steps that its ownership matches;
/// anything else's message (`<code>: <message>` when not a success, the
/// ownership summary for `ownership_unfixable`).
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The applied plan
fn item_detail(site: &str, item: &ItemReport, steps: &PlanRecord) -> String {
    let message = item.message.as_deref().map(printable);
    if item.outcome.is_success() {
        if item.outcome == Outcome::Done && !item.steps_done.is_empty() {
            return done_steps(site, item, steps);
        }
        return match (message, &item.ownership) {
            (Some(message), _) => message,
            // A check that found nothing to repair has no step to show.
            (None, Some(report)) if report.findings.is_clean() => {
                ownership::render::matched(report)
            }
            (None, _) => String::new(),
        };
    }
    // The ownership lines under the row carry the rest (entries, commands,
    // precaution): the row only says what mismatches.
    let message = match (&item.ownership, item.code) {
        (Some(report), Some(Code::OwnershipUnfixable)) => Some(report.summary()),
        _ => message,
    };
    match (item.code, message) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code.to_string(),
        (None, message) => message.unwrap_or_default(),
    }
}

/// An item's verified steps in words, `·`-separated (`installed 1.2.0 ·
/// activated · boots`; a replacement that kept the plugin active adds
/// `active`: `replaced 1.0 → 2.0 · active`); a step the plan does not
/// describe shows its command.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The applied plan
fn done_steps(site: &str, item: &ItemReport, steps: &PlanRecord) -> String {
    let planned = steps.item(site, &item.slug);
    let mut parts = Vec::new();
    for done in &item.steps_done {
        let Some(action) = steps.action(site, done.step) else {
            parts.push(printable(&done.command));
            continue;
        };
        let install = planned.and_then(|(plan, index, planned_item)| {
            let (text, mode) = install_words(action, planned_item, steps.sources(), true)?;
            let active = mode == InstallMode::Replace && stays_active(plan, index, planned_item);
            Some((text, active))
        });
        match install {
            Some((text, active)) => {
                parts.push(text);
                if active {
                    parts.push("active".into());
                }
            }
            None => parts.push(words::done_text(action, &item.slug)),
        }
    }
    parts.join(" · ")
}

/// The label of a [`recovery`].
const RECOVER: &str = "recover";

/// Whether `item` left a site that no longer boots, which [`recovery`]
/// repairs.
///
/// # Arguments
///
/// * `item` - The item's result
fn needs_recovery(item: &ItemReport) -> bool {
    !item.outcome.is_success() && item.code == Some(Code::HealthCheckFailed)
}

/// How to recover a site an activation broke (plan §6.14): deactivate the
/// plugin without loading it. Site ids and slugs are allowlisted, so the
/// command can be pasted as is.
///
/// # Arguments
///
/// * `site` - The site id
/// * `slug` - The plugin that broke it
pub fn recovery(site: &str, slug: &Slug) -> String {
    format!(
        "apvm wp deactivate {slug} -s {} --no-load (the plugin is not loaded, so its \
         deactivation hook does not run)",
        printable(site)
    )
}

/// The lines under an item's row: for an item that is not a success, what
/// it already changed, where it stopped and, after a failed boot check,
/// how to recover the site; its ownership report (repairs, what still
/// mismatches, an administrator's commands and their precaution,
/// [`ownership::render::lines`]); any sibling switched off and not turned
/// back on; its warnings.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The applied plan
fn item_details(site: &str, item: &ItemReport, steps: &PlanRecord) -> String {
    let mut text = String::new();
    let mut line = |label: &str, body: String| text.push_str(&format!("      {label}: {body}\n"));
    if !item.outcome.is_success() {
        if !item.steps_done.is_empty() {
            line("done before it stopped", done_steps(site, item, steps));
        }
        if let Some(failure) = &item.failure {
            let exit = failure
                .exit_code
                .map(|code| format!(" (exit {code})"))
                .unwrap_or_default();
            let stderr = failure
                .stderr
                .as_deref()
                .map(|stderr| format!(": {}", printable(stderr)))
                .unwrap_or_default();
            line(
                "stopped at",
                format!("{}{exit}{stderr}", printable(&failure.command)),
            );
            if let Some(observed) = &failure.observed {
                line("site shows", printable(&observed.to_string()));
            }
        }
    }
    if needs_recovery(item) {
        line(RECOVER, recovery(site, &item.slug));
    }
    for (label, body) in item.ownership.iter().flat_map(ownership::render::lines) {
        line(label, body);
    }
    if !item.switched_off.is_empty() {
        let slugs: Vec<&str> = item.switched_off.iter().map(|slug| slug.as_str()).collect();
        line("switched off, not turned back on", slugs.join(", "));
    }
    for warning in &item.warnings {
        line("warn", words::item_warning(warning).1);
    }
    text
}

/// `2 done, 1 failed; 1 of 3 sites failed. Log: <path>` (outcomes that
/// occur, in a fixed order); `Nothing to do.` only when there is no item
/// and no site failed.
///
/// # Arguments
///
/// * `report` - What happened
/// * `log` - The run log, if one was written
fn result_summary(report: &Report, log: Option<&Path>) -> String {
    const ORDER: [Outcome; 6] = [
        Outcome::Done,
        Outcome::NoOp,
        Outcome::Skipped,
        Outcome::Blocked,
        Outcome::Failed,
        Outcome::Unknown,
    ];
    let items = || report.sites.iter().flat_map(|site| &site.items);
    let tallies: Vec<String> = ORDER
        .iter()
        .filter_map(|outcome| {
            let n = items().filter(|item| item.outcome == *outcome).count();
            (n > 0).then(|| format!("{n} {outcome}"))
        })
        .collect();
    let failed = report
        .sites
        .iter()
        .filter(|site| site.error.is_some())
        .count();
    let mut parts = Vec::new();
    if !tallies.is_empty() {
        parts.push(tallies.join(", "));
    }
    if failed > 0 {
        parts.push(format!(
            "{failed} of {} failed",
            count(report.sites.len(), "site")
        ));
    }
    if parts.is_empty() {
        parts.push("Nothing to do".into());
    }
    let mut text = parts.join("; ");
    text.push('.');
    if let Some(log) = log {
        text.push_str(&format!(" Log: {}", printable(&log.display().to_string())));
    }
    text.push('\n');
    text
}

/// The line that ends a text dry run: `Dry run: nothing changed (applying
/// asks: <reasons>).`, without the parenthesis when applying would not
/// ask.
///
/// # Arguments
///
/// * `confirmation` - Why applying would ask first, if it would
pub fn dry_run_footer(confirmation: Option<&Confirmation>) -> String {
    match confirmation {
        Some(confirmation) => format!(
            "Dry run: nothing changed (applying asks: {}).\n",
            confirmation.reasons_text()
        ),
        None => "Dry run: nothing changed.\n".into(),
    }
}

/// The OPcache note (plan §6.4, D24): once per run, only after a run that
/// changed plugin files. With `--json` it is a [`HINT`].
///
/// # Arguments
///
/// * `report` - What happened
pub fn opcache_note(report: &Report) -> Option<&'static str> {
    report.files_changed().then_some(OPCACHE_NOTE)
}

/// What is not done: `None` when every item succeeded and no site failed,
/// else `(message, code)` for the run's failure (the first such item's or
/// site's code).
///
/// # Arguments
///
/// * `report` - What happened
pub fn not_done(report: &Report) -> Option<(String, Code)> {
    if report.ok() {
        return None;
    }
    let items: Vec<&ItemReport> = report.sites.iter().flat_map(|site| &site.items).collect();
    let bad: Vec<&&ItemReport> = items
        .iter()
        .filter(|item| !item.outcome.is_success())
        .collect();
    let failed: Vec<&SiteReport> = report
        .sites
        .iter()
        .filter(|site| site.error.is_some())
        .collect();
    let code = bad
        .iter()
        .find_map(|item| item.code)
        .or_else(|| {
            failed
                .iter()
                .find_map(|site| site.error.as_ref().map(|e| e.code))
        })
        .unwrap_or(Code::OutcomeUnknown);
    let mut parts = Vec::new();
    if !bad.is_empty() {
        parts.push(format!(
            "{} of {} not done",
            bad.len(),
            count(items.len(), "item")
        ));
    }
    if !failed.is_empty() {
        parts.push(format!(
            "{} of {} failed",
            failed.len(),
            count(report.sites.len(), "site")
        ));
    }
    Some((parts.join("; "), code))
}

/// What a dry run could not plan: `None` when no item is blocked and no
/// site failed its preflight, else `(message, code)` (the first blocked
/// item's or failed site's code).
///
/// # Arguments
///
/// * `plan` - The plan
pub fn not_plannable(plan: PlanParts<'_>) -> Option<(String, Code)> {
    let items: Vec<&PlanItem> = plan.sites.iter().flat_map(|site| &site.items).collect();
    let blocked: Vec<Code> = items
        .iter()
        .filter_map(|item| match &item.disposition {
            Disposition::Blocked(reason) => Some(reason.code()),
            _ => None,
        })
        .collect();
    let failed = plan.failed;
    if blocked.is_empty() && failed.is_empty() {
        return None;
    }
    let code = blocked
        .first()
        .copied()
        .or_else(|| failed.first().map(|failure| failure.error.code))
        .unwrap_or(Code::Undetermined);
    let mut parts = Vec::new();
    if !blocked.is_empty() {
        parts.push(format!(
            "{} of {} blocked",
            blocked.len(),
            count(items.len(), "item")
        ));
    }
    if !failed.is_empty() {
        let sites = plan.sites.len() + failed.len();
        parts.push(format!(
            "{} of {} failed",
            failed.len(),
            count(sites, "site")
        ));
    }
    Some((parts.join("; "), code))
}

#[cfg(test)]
mod tests;
