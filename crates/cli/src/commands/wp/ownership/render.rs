//! How an ownership report reads (plan §6.8): the lines under an item's
//! result row or after a status table, and its `--json` object. Shared by
//! `apvm wp ownership`, the other lifecycle verbs (whose installs and
//! removals check ownership too) and `apvm wp status --ownership`. Pure.
//!
//! ```text
//!       found: 2 entries not owned by uid 33: …/akismet, …/akismet/akismet.php
//!       not repaired: check only (no --fix, or the site's ownership policy is check)
//!       warn: 1 entries are writable by others (o+w): …/akismet/akismet.php
//!       run as root: l=$(find '…/akismet' ! -type d -links +1 -print) && test -z "$l" && chown -R -P -h -- +33:+33 '…/akismet'
//!       precaution: apvm never runs this as root; review it, then run it as root only while no process of another account can write there: …
//! ```
//!
//! `--json`: `{entry, expected: {uid, gid, dir_bits, file_bits}, findings:
//! {owner, group, dirs, files, open}, repairs: [{rung, command,
//! exit_code, error}], repair_allowed, mirror_root, commands, precaution}`,
//! each listing `{count, entries, error, unsupported}` (`dirs`, `files`,
//! `open`: `null` for an owner/group check), the bits in octal (`"2070"`),
//! `precaution` `null` without commands.

use apvm_sites::ops::ownership::{Listing, OwnershipReport, Repair};
use apvm_sites::ops::report::ItemWarning;
use apvm_sites::printable;
use serde::Serialize;

use crate::commands::inventory::HINT;
use crate::commands::site::{MIRROR_ROOT_DEPRECATED, MIRROR_ROOT_WARNING};

/// What a report without repairs allowed says.
const CHECK_ONLY: &str = "check only (no --fix, or the site's ownership policy is check)";

/// What a server whose `find` cannot check needs.
const BUSYBOX: &str = "this server's find has no -uid/-gid (busybox?): install GNU findutils \
    and coreutils so apvm can check ownership";

/// The precaution line under an administrator's commands (the library's
/// words, shared with the Node reports).
pub use apvm_sites::ops::words::ownership_precaution as precaution;

/// `N entries are writable by others (o+w): …` when the check found any
/// (escaped); `None` otherwise. Reported, never a mismatch (plan §6.8).
///
/// # Arguments
///
/// * `report` - The ownership report
pub fn open_to_others(report: &OwnershipReport) -> Option<String> {
    let open = report
        .findings
        .open
        .as_ref()
        .filter(|open| open.count > 0)?;
    let warning = ItemWarning::OpenToOthers {
        count: open.count,
        entries: open.entries.clone(),
    };
    Some(printable(&warning.to_string()))
}

/// What a clean check says on its row: `ownership matches (uid 33, gid
/// 33, directories g+rwxs, files g+rw)`.
///
/// # Arguments
///
/// * `report` - The ownership report
pub fn matched(report: &OwnershipReport) -> String {
    let expected = report.expected;
    format!(
        "ownership matches (uid {}, gid {}, directories {}, files {})",
        expected.owner.uid,
        expected.owner.gid,
        expected.dir_mode().unwrap_or("as they are"),
        expected.file_mode().unwrap_or("as they are")
    )
}

/// The labelled lines of `report`, in order: each repair sent; what still
/// mismatches (`found`), why it was not repaired, its `o+w` entries
/// (`warn`; a clean check's are the item's `open_to_others` warning
/// instead), the busybox advice; each administrator command (`run as
/// root`) then the precaution; the `mirror-root` note. Text from the site
/// is escaped. Empty for a clean check without repairs.
///
/// # Arguments
///
/// * `report` - The ownership report
pub fn lines(report: &OwnershipReport) -> Vec<(&'static str, String)> {
    let mut lines: Vec<(&'static str, String)> = report.repairs.iter().map(repair_line).collect();
    if !report.findings.is_clean() {
        lines.extend(report.mismatches().into_iter().map(|text| ("found", text)));
        if !report.repair_allowed {
            lines.push(("not repaired", CHECK_ONLY.into()));
        }
        lines.extend(open_to_others(report).map(|text| ("warn", text)));
    }
    if report.findings.unsupported() {
        lines.push(("advice", BUSYBOX.into()));
    }
    lines.extend(
        report
            .commands
            .iter()
            .map(|command| ("run as root", printable(command))),
    );
    if !report.commands.is_empty() {
        lines.push(("precaution", precaution(report.commands.len())));
    }
    if report.mirror_root {
        lines.push(("note", MIRROR_ROOT_WARNING.into()));
    }
    lines
}

/// The advice of [`lines`] that the item's `--json` object only implies
/// (`unsupported`, `mirror_root`), as notices: installing GNU findutils,
/// unless the item's message says so already, and the `mirror-root`
/// deprecation.
///
/// # Arguments
///
/// * `report` - The ownership report
/// * `message` - The item's message, if any
pub fn advice(report: &OwnershipReport, message: Option<&str>) -> Vec<(&'static str, String)> {
    let said = message.is_some_and(|message| message.contains(BUSYBOX));
    let mut advice = Vec::new();
    if report.findings.unsupported() && !said {
        advice.push((HINT, format!("advice: {BUSYBOX}")));
    }
    if report.mirror_root {
        advice.push((MIRROR_ROOT_DEPRECATED, MIRROR_ROOT_WARNING.into()));
    }
    advice
}

/// `repaired: <command>`, or `repair failed: <command>: <why>`.
///
/// # Arguments
///
/// * `repair` - A repair that was sent
fn repair_line(repair: &Repair) -> (&'static str, String) {
    let command = printable(&repair.command);
    match &repair.error {
        None => ("repaired", command),
        Some(error) => ("repair failed", format!("{command}: {}", printable(error))),
    }
}

/// The `--json` object of an ownership report.
#[derive(Debug, Serialize)]
pub struct OwnershipJson<'a> {
    /// The plugin's folder or file.
    entry: &'a str,
    /// What it must have.
    expected: ExpectedJson,
    /// The last check's listings.
    findings: FindingsJson<'a>,
    /// The repairs sent, in order.
    repairs: Vec<RepairJson<'a>>,
    /// Whether repairs were allowed (`false`: check only).
    repair_allowed: bool,
    /// Whether the site asked for the deprecated `mirror-root`.
    mirror_root: bool,
    /// What an administrator can review and run as root.
    commands: &'a [String],
    /// When those commands are safe; `null` without commands.
    precaution: Option<String>,
}

/// The expected ownership.
#[derive(Debug, Serialize)]
struct ExpectedJson {
    /// The owner's uid.
    uid: u32,
    /// The group's gid.
    gid: u32,
    /// The group bits (and setgid) every directory needs, octal.
    dir_bits: String,
    /// The group bits every file needs, octal.
    file_bits: String,
}

/// A check's listings.
#[derive(Debug, Serialize)]
struct FindingsJson<'a> {
    /// Entries of another owner.
    owner: ListingJson<'a>,
    /// The owner's entries in another group.
    group: ListingJson<'a>,
    /// Directories missing bits (`null`: not checked).
    dirs: Option<ListingJson<'a>>,
    /// Files missing bits (`null`: not checked).
    files: Option<ListingJson<'a>>,
    /// Entries others may write (`null`: not checked).
    open: Option<ListingJson<'a>>,
}

/// One listing.
#[derive(Debug, Serialize)]
struct ListingJson<'a> {
    /// How many entries were found.
    count: u64,
    /// The first ones (at most 20).
    entries: &'a [String],
    /// Why it cannot be trusted, if so.
    error: Option<&'a str>,
    /// The server's `find` cannot run it (busybox).
    unsupported: bool,
}

/// A repair that was sent.
#[derive(Debug, Serialize)]
struct RepairJson<'a> {
    /// `chgrp` or `chmod`.
    rung: &'static str,
    /// What ran.
    command: &'a str,
    /// Its exit status (`null`: none).
    exit_code: Option<i32>,
    /// Why it failed, if it did.
    error: Option<&'a str>,
}

/// The `--json` object of `report`.
///
/// # Arguments
///
/// * `report` - The ownership report
pub fn json(report: &OwnershipReport) -> OwnershipJson<'_> {
    let findings = &report.findings;
    let expected = report.expected;
    OwnershipJson {
        entry: &report.entry,
        expected: ExpectedJson {
            uid: expected.owner.uid,
            gid: expected.owner.gid,
            dir_bits: format!("{:04o}", expected.dir_bits),
            file_bits: format!("{:04o}", expected.file_bits),
        },
        findings: FindingsJson {
            owner: listing_json(&findings.owner),
            group: listing_json(&findings.group),
            dirs: findings.dirs.as_ref().map(listing_json),
            files: findings.files.as_ref().map(listing_json),
            open: findings.open.as_ref().map(listing_json),
        },
        repairs: report
            .repairs
            .iter()
            .map(|repair| RepairJson {
                rung: repair.rung.as_str(),
                command: &repair.command,
                exit_code: repair.exit_code,
                error: repair.error.as_deref(),
            })
            .collect(),
        repair_allowed: report.repair_allowed,
        mirror_root: report.mirror_root,
        commands: &report.commands,
        precaution: (!report.commands.is_empty()).then(|| precaution(report.commands.len())),
    }
}

/// One listing's `--json` object.
///
/// # Arguments
///
/// * `listing` - The listing
fn listing_json(listing: &Listing) -> ListingJson<'_> {
    ListingJson {
        count: listing.count,
        entries: &listing.entries,
        error: listing.error.as_deref(),
        unsupported: listing.unsupported,
    }
}

#[cfg(test)]
pub(crate) mod tests;
