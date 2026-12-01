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

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use apvm_sites::ops::model::{Action, Disposition, PlanItem, PlanWarning, SitePlan};
use apvm_sites::ops::plan::BatchPlan;
use apvm_sites::ops::report::{ItemReport, Outcome, Report, SiteError, SiteFailure, SiteReport};
use apvm_sites::{Code, printable};

use super::words::{self, SiteUser};
use crate::commands::inventory::{count, table};
use crate::commands::wp::list::code_diagnosis;

/// The note printed once after a run that changed plugin files (plan
/// §6.4, D24): WP-CLI cannot clear PHP-FPM's OPcache, and apvm never
/// resets caches.
pub const OPCACHE_NOTE: &str = "Note: if PHP-FPM on these servers runs OPcache without timestamp \
    checks (opcache.validate_timestamps=0), reload PHP-FPM to serve the new plugin code.\n";

/// Each planned site's WordPress user, by site id.
pub type Users = BTreeMap<String, SiteUser>;

/// Each planned site's step actions, by site id then step index: what a
/// result's `steps_done` did, in words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StepActions(HashMap<String, Vec<Action>>);

impl StepActions {
    /// The step actions of every site of `plan`.
    ///
    /// # Arguments
    ///
    /// * `plan` - The plan about to be applied
    pub fn of<S>(plan: &BatchPlan<S>) -> Self {
        Self(
            plan.sites()
                .iter()
                .map(|site| {
                    let actions = site.steps.iter().map(|step| step.action.clone());
                    (site.site.clone(), actions.collect())
                })
                .collect(),
        )
    }

    /// Step `step` of `site`'s plan.
    ///
    /// # Arguments
    ///
    /// * `site` - The site id
    /// * `step` - The step's index
    fn get(&self, site: &str, step: usize) -> Option<&Action> {
        self.0.get(site).and_then(|actions| actions.get(step))
    }
}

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
        text.push_str(&items_table(plan.sites));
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
fn items_table(sites: &[SitePlan]) -> String {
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
                actions_text(site, index, item),
            ]);
        }
    }
    table("  ", &rows)
}

/// An item's ACTIONS cell: its steps (`deactivate → uninstall`), or why
/// it does not act.
///
/// # Arguments
///
/// * `site` - Its site's plan
/// * `index` - Its index
/// * `item` - The item
fn actions_text(site: &SitePlan, index: usize, item: &PlanItem) -> String {
    if let Some(text) = words::disposition_text(&item.disposition) {
        return text;
    }
    let steps: Vec<String> = site
        .steps_of(index)
        .map(|step| words::step_text(&step.action, &item.slug))
        .collect();
    if steps.is_empty() {
        "nothing to do".into()
    } else {
        steps.join(" → ")
    }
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
            let (_, note) = words::note(note);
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
        text.push_str(&format!("  diagnose: {diagnosis}\n"));
    }
    text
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
/// * `steps` - The applied plan's step actions (`steps_done` in words)
/// * `log` - The run log, if one was written
pub fn result_text(report: &Report, steps: &StepActions, log: Option<&Path>) -> String {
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
        // P6.4 adds the site's own warnings (a stale lock removed, a lock
        // or staging left after an in-flight command): print them here.
        if let Some(error) = &site.error {
            text.push_str(&site_failure(&site.site, error, log));
        }
    }
    text.push_str(&result_summary(report, log));
    text
}

/// An item's row: mark, site, plugin, outcome, detail.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The plan's step actions
fn item_row(site: &str, item: &ItemReport, steps: &StepActions) -> Vec<String> {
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

/// A done item's verified steps in words (`deactivated · uninstalled`);
/// anything else's message (`<code>: <message>` when not a success).
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The plan's step actions
fn item_detail(site: &str, item: &ItemReport, steps: &StepActions) -> String {
    let message = item.message.as_deref().map(printable);
    if item.outcome.is_success() {
        if item.outcome == Outcome::Done && !item.steps_done.is_empty() {
            return done_steps(site, item, steps);
        }
        return message.unwrap_or_default();
    }
    match (item.code, message) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code.to_string(),
        (None, message) => message.unwrap_or_default(),
    }
}

/// An item's verified steps in words, `·`-separated; a step the plan does
/// not describe shows its command.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The plan's step actions
fn done_steps(site: &str, item: &ItemReport, steps: &StepActions) -> String {
    item.steps_done
        .iter()
        .map(|done| match steps.get(site, done.step) {
            Some(action) => words::done_text(action, &item.slug),
            None => printable(&done.command),
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The lines under an item's row: for an item that is not a success, what
/// it already changed and where it stopped; any sibling switched off and
/// not turned back on; its warnings.
///
/// # Arguments
///
/// * `site` - The site id
/// * `item` - The item's result
/// * `steps` - The plan's step actions
fn item_details(site: &str, item: &ItemReport, steps: &StepActions) -> String {
    // P6.3 adds the item's ownership result (`ItemReport::ownership`);
    // P7.4 shows it here.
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
    if !item.switched_off.is_empty() {
        let slugs: Vec<&str> = item.switched_off.iter().map(|slug| slug.as_str()).collect();
        line("switched off, not turned back on", slugs.join(", "));
    }
    for warning in &item.warnings {
        line("warn", printable(&warning.to_string()));
    }
    text
}

/// `2 done, 1 failed; 1 of 3 sites failed. Log: <path>` (outcomes that
/// occur, in a fixed order).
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
    let mut text = if tallies.is_empty() {
        "Nothing to do".to_string()
    } else {
        tallies.join(", ")
    };
    let failed = report
        .sites
        .iter()
        .filter(|site| site.error.is_some())
        .count();
    if failed > 0 {
        text.push_str(&format!(
            "; {failed} of {} failed",
            count(report.sites.len(), "site")
        ));
    }
    text.push('.');
    if let Some(log) = log {
        text.push_str(&format!(" Log: {}", printable(&log.display().to_string())));
    }
    text.push('\n');
    text
}

/// The OPcache note (plan §6.4, D24): once per run, only after a run that
/// changed plugin files, never with `--json` (its `files_changed` says it).
///
/// # Arguments
///
/// * `report` - What happened
/// * `json` - `--json`
pub fn opcache_note(report: &Report, json: bool) -> Option<&'static str> {
    (!json && report.files_changed()).then_some(OPCACHE_NOTE)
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
