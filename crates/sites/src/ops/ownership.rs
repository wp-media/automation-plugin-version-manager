//! Ownership, group and group access of a plugin's files (plan §6.8): the
//! check, the repair ladder and what is reported.
//!
//! - **Expected** ([`Expected`]): the plugins directory's owner `U`, group
//!   `G` and mode `P` (the probe's reference, decided by ids from the
//!   directory's `stat`, never from WordPress): every entry `U:G`;
//!   directories with the group bits `P` grants (and setgid when `P` has
//!   it); files with its group read/write bits. Bits are only added;
//!   "other" bits are never touched; `o+w` entries are reported.
//! - **Check**: one script as the identity, one listing per kind
//!   (`script::LIST`), the first 20 offenders of each; `find`'s own
//!   status is kept, so an unreadable subtree is an offender, never clean.
//! - **Ladder** (`next_rung`, a pure state machine): from the findings,
//!   the first rung that applies and has not run, each followed by a
//!   re-check, until clean or none applies:
//!
//! | Rung | When | Command |
//! |---|---|---|
//! | [`Rung::Group`] | every entry is `U`'s, some in another group; the identity is `U` and not known to be outside `G` | `chgrp -R -h -- +G T` (identity) |
//! | [`Rung::Root`] | foreign owners; `mirror-root`; root reachable | root `chown -R -P -h --from=+F:+FG -- +U:+G T` per pair, after its preconditions (`root_plan`) |
//! | [`Rung::Modes`] | every entry is `U`'s, bits missing; the identity is `U` | `find T -type d\|f -exec chmod g+… {} +` (identity) |
//!
//! Still mismatched: `ownership_unfixable`, with the entries and the
//! commands an administrator can run (`admin_commands`).
//! - **Policies** (`Allowed::of`): `mirror` repairs without root,
//!   `mirror-root` adds the root rung, `check` only reports, `off` skips.
//!
//! Everything here but `run` is pure.

pub(crate) mod run;
pub(crate) mod script;
#[cfg(test)]
mod tests;

use crate::inventory::OwnershipPolicy;
use crate::problem::printable;
use crate::remote::steps::StepOutput;
use crate::remote::{
    Creation, Identity, OwnerIds, PluginEntry, Reference, RootAccess, RootCommand, Statement,
};
use crate::wp::PluginRow;
use crate::wp::probe::SiteProbe;

/// The most foreign owner/group pairs the root rung repairs (one root
/// `chown` each); more are left to an administrator.
pub(crate) const MAX_ROOT_PAIRS: usize = 16;

/// The ownership a plugin's files must have (plan §6.8 `R = (U, G, P)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Expected {
    /// `U:G`, by id.
    pub owner: OwnerIds,
    /// The group bits (`0o070`) and setgid (`0o2000`) every directory must
    /// have: those of the plugins directory.
    pub dir_bits: u32,
    /// The group read/write bits (`0o060`) every file must have: those of
    /// the plugins directory.
    pub file_bits: u32,
}

impl Expected {
    /// The expected ownership from the probe's reference.
    ///
    /// # Arguments
    ///
    /// * `reference` - The plugins directory's owner, group and mode
    pub fn of(reference: &Reference) -> Self {
        let mode = reference.mode.bits();
        Self {
            owner: OwnerIds {
                uid: reference.owner.id,
                gid: reference.group.id,
            },
            dir_bits: mode & 0o2070,
            file_bits: mode & 0o060,
        }
    }
}

/// One listing of the check: how many entries it found, the first ones,
/// and whether `find` failed (an unreadable subtree).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Listing {
    /// How many entries were found.
    pub count: u64,
    /// The first ones (at most 20), escaped.
    pub entries: Vec<String>,
    /// Why the listing cannot be trusted (`find` failed, or its output
    /// could not be read), if so: an offender, never clean.
    pub error: Option<String>,
}

impl Listing {
    /// Whether it found nothing, and could tell.
    pub fn is_clean(&self) -> bool {
        self.error.is_none() && self.count == 0
    }
}

/// What a check found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Findings {
    /// Entries not owned by the expected user.
    pub owner: Listing,
    /// Entries of the expected user in another group.
    pub group: Listing,
    /// Directories missing group bits (full checks only).
    pub dirs: Option<Listing>,
    /// Files missing group bits (full checks only).
    pub files: Option<Listing>,
    /// Entries others may write (full checks only; reported, never a
    /// mismatch).
    pub open: Option<Listing>,
}

impl Findings {
    /// Whether nothing mismatches (`o+w` entries do not count).
    pub fn is_clean(&self) -> bool {
        self.owner.is_clean()
            && self.group.is_clean()
            && self.dirs.as_ref().is_none_or(Listing::is_clean)
            && self.files.as_ref().is_none_or(Listing::is_clean)
    }

    /// Whether bits are missing (or could not be checked).
    fn bits_differ(&self) -> bool {
        let (dirs, files) = self.bits_kinds();
        dirs || files
    }

    /// Whether directories and whether files miss bits (or could not be
    /// checked).
    pub(crate) fn bits_kinds(&self) -> (bool, bool) {
        let differs = |listing: &Option<Listing>| listing.as_ref().is_some_and(|l| !l.is_clean());
        (differs(&self.dirs), differs(&self.files))
    }
}

/// A rung of the repair ladder (plan §6.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Rung {
    /// 1: `chgrp` as the identity.
    Group,
    /// 2: the guarded root `chown` (`mirror-root` only).
    Root,
    /// 3: `chmod g+…` as the identity.
    Modes,
}

impl Rung {
    /// The rung, in words.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Group => "chgrp",
            Self::Root => "root chown",
            Self::Modes => "chmod",
        }
    }
}

/// A repair command that was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Repair {
    /// Its rung.
    pub rung: Rung,
    /// What ran, as sent.
    pub command: String,
    /// Its exit status (`None`: it did not end with one).
    pub exit_code: Option<i32>,
    /// Why it failed, when it did (`exit N: <first stderr line>`).
    pub error: Option<String>,
}

/// The ownership step's result for one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OwnershipReport {
    /// The plugin's folder or file.
    pub entry: String,
    /// What it must have.
    pub expected: Expected,
    /// The last check's findings.
    pub findings: Findings,
    /// The repairs sent, in order.
    pub repairs: Vec<Repair>,
    /// Why the root rung did not run, when it applied.
    pub root_refused: Option<String>,
    /// Owner/group pairs the root rung left alone (root's, the login
    /// user's), in words.
    pub root_skipped: Vec<String>,
    /// What an administrator can run as root to fix what is left (empty
    /// when clean).
    pub commands: Vec<String>,
}

/// What a policy lets an ownership step do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Allowed {
    /// Run rungs 1 and 3.
    pub(crate) repair: bool,
    /// Run rung 2 as well.
    pub(crate) root: bool,
}

impl Allowed {
    /// What `policy` allows a step that may (`repair`) or may not repair;
    /// `None`: nothing runs (`off`).
    ///
    /// # Arguments
    ///
    /// * `policy` - The site's `ownership`
    /// * `repair` - Whether the step repairs (`--fix`, or inside an install
    ///   or removal)
    pub(crate) fn of(policy: OwnershipPolicy, repair: bool) -> Option<Self> {
        match policy {
            OwnershipPolicy::Off => None,
            OwnershipPolicy::Check => Some(Self {
                repair: false,
                root: false,
            }),
            OwnershipPolicy::Mirror => Some(Self {
                repair,
                root: false,
            }),
            OwnershipPolicy::MirrorRoot => Some(Self {
                repair,
                root: repair,
            }),
        }
    }
}

/// What the ladder knows about the site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LadderFacts {
    /// The identity can change the files the expected owner owns: it is
    /// that user (or root).
    pub(crate) identity_owns: bool,
    /// Whether the identity may set the expected group (`None`: not known;
    /// `chgrp` is tried and the re-check tells).
    pub(crate) group_member: Option<bool>,
    /// How root is reached for the root rung, if at all.
    pub(crate) root: Option<RootAccess>,
}

impl LadderFacts {
    /// The facts of a probed site.
    ///
    /// # Arguments
    ///
    /// * `probe` - The site's probe
    pub(crate) fn of(probe: &SiteProbe) -> Self {
        let reference = &probe.identity.reference;
        let login = &probe.host.login;
        let gid = reference.group.id;
        let group_member = match &probe.identity.identity {
            _ if probe.identity.creation == Creation::AtCreation => Some(true),
            Identity::Login => Some(login.group.id == gid || login.groups.contains(&gid)),
            Identity::Sudo {
                group: Some(name), ..
            }
            | Identity::Runuser { group: name, .. } => {
                (reference.group.name.as_ref() == Some(name)).then_some(true)
            }
            _ => None,
        };
        let root = if login.user.id == 0 {
            Some(RootAccess::RootLogin)
        } else {
            probe.host.sudo.as_ref().map(|_| RootAccess::Sudo)
        };
        Self {
            identity_owns: probe.identity.uid == reference.owner.id || probe.identity.uid == 0,
            group_member,
            root,
        }
    }
}

/// The next rung to run (plan §6.8 ladder): the first of rungs 1, 2, 3
/// that applies to `findings` and has not run; `None` when clean or none
/// does.
///
/// # Arguments
///
/// * `findings` - The last check
/// * `allowed` - What the policy allows
/// * `ran` - The rungs already run (each runs at most once)
/// * `facts` - The identity and root access
pub(crate) fn next_rung(
    findings: &Findings,
    allowed: Allowed,
    ran: &[Rung],
    facts: LadderFacts,
) -> Option<Rung> {
    if !allowed.repair || findings.is_clean() {
        return None;
    }
    let owned = findings.owner.is_clean() && facts.identity_owns;
    let group = owned && !findings.group.is_clean() && facts.group_member != Some(false);
    let root = allowed.root && findings.owner.count > 0 && facts.root.is_some();
    let modes = owned && findings.bits_differ();
    [
        (Rung::Group, group),
        (Rung::Root, root),
        (Rung::Modes, modes),
    ]
    .into_iter()
    .find(|(rung, applies)| *applies && !ran.contains(rung))
    .map(|(rung, _)| rung)
}

/// The root rung's commands, decided from its preconditions' outputs
/// ([`script::root_preconditions`]'s order) right before they run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RootPlan {
    /// One guarded `chown` per foreign pair.
    pub(crate) commands: Vec<RootCommand>,
    /// Pairs left alone (root's, the login user's), in words.
    pub(crate) skipped: Vec<String>,
}

/// Decide the root rung (plan §6.8 root rung): the entry must be a real
/// folder (`directory`) or, for a single-file plugin, a regular file (a
/// symbolic link is refused); no multi-linked file; `protected_hardlinks`
/// 1; then one `chown --from` per foreign pair, never from root, the login
/// user or the expected owner (those are reported).
///
/// # Arguments
///
/// * `outputs` - The preconditions' outputs, in order
/// * `entry` - The plugin's folder or file
/// * `single_file` - Whether it is a single-file plugin
/// * `to` - The expected owner
/// * `login_uid` - The SSH login user's id
///
/// # Errors
///
/// Why the rung must not run (nothing runs as root).
pub(crate) fn root_plan(
    outputs: &[StepOutput],
    entry: &PluginEntry,
    single_file: bool,
    to: OwnerIds,
    login_uid: u32,
) -> Result<RootPlan, String> {
    let [stat, links, protected, owners] = outputs else {
        return Err("its checks did not all run".into());
    };
    check_type(stat, single_file)?;
    check_links(links)?;
    check_protected(protected)?;
    if !owners.success() {
        return Err(format!(
            "the foreign owners could not be listed ({})",
            script::failure(owners)
        ));
    }
    let pairs = script::pairs(&owners.stdout)?;
    if pairs.is_empty() {
        return Err("no foreign owner was found any more".into());
    }
    if pairs.len() > MAX_ROOT_PAIRS {
        return Err(format!(
            "{} foreign owner/group pairs, more than {MAX_ROOT_PAIRS}",
            pairs.len()
        ));
    }
    let mut plan = RootPlan {
        commands: Vec::new(),
        skipped: Vec::new(),
    };
    for from in pairs {
        match RootCommand::chown(entry.clone(), from, to, login_uid) {
            Ok(command) => plan.commands.push(command),
            Err(error) => plan
                .skipped
                .push(format!("+{}:+{} ({error})", from.uid, from.gid)),
        }
    }
    if plan.commands.is_empty() {
        return Err(format!(
            "every foreign owner is one root never hands over: {}",
            plan.skipped.join(", ")
        ));
    }
    Ok(plan)
}

/// Root's `stat -c %F`: a folder plugin must be a `directory`, a
/// single-file plugin a regular file.
///
/// # Arguments
///
/// * `stat` - Its output
/// * `single_file` - Whether the plugin is a single file
fn check_type(stat: &StepOutput, single_file: bool) -> Result<(), String> {
    if !stat.success() {
        return Err(format!(
            "root's stat of the plugin failed ({})",
            script::failure(stat)
        ));
    }
    let found = stat.line().unwrap_or_default();
    let fits = if single_file {
        matches!(found, "regular file" | "regular empty file")
    } else {
        found == "directory"
    };
    if fits {
        return Ok(());
    }
    let wanted = if single_file {
        "a regular file"
    } else {
        "a directory"
    };
    Err(format!(
        "root's stat shows a {}, not {wanted}",
        printable(found)
    ))
}

/// The multi-linked files listing must be empty.
///
/// # Arguments
///
/// * `links` - Its output
fn check_links(links: &StepOutput) -> Result<(), String> {
    if !links.success() {
        return Err(format!(
            "multi-linked files could not be listed ({})",
            script::failure(links)
        ));
    }
    let text = String::from_utf8_lossy(&links.stdout);
    let found: Vec<String> = text.lines().take(5).map(printable).collect();
    if found.is_empty() {
        return Ok(());
    }
    Err(format!(
        "the plugin has multi-linked files, which chown would change everywhere: {}",
        found.join(", ")
    ))
}

/// `fs.protected_hardlinks` must be `1`.
///
/// # Arguments
///
/// * `protected` - `cat`'s output
fn check_protected(protected: &StepOutput) -> Result<(), String> {
    match protected.line() {
        Some("1") if protected.success() => Ok(()),
        Some(value) if protected.success() => Err(format!(
            "fs.protected_hardlinks is {}, not 1",
            printable(value)
        )),
        _ => Err(format!(
            "fs.protected_hardlinks could not be read ({})",
            script::failure(protected)
        )),
    }
}

/// The plugin's entry under `plugins_dir`: its folder, or its file for a
/// single-file plugin.
///
/// # Arguments
///
/// * `plugins_dir` - The probe's plugins directory (its physical path)
/// * `row` - The plugin's row
///
/// # Returns
///
/// The entry, and whether it is a single file.
///
/// # Errors
///
/// `invalid_input` when the folder or file breaks the entry rule.
pub(crate) fn entry_of(plugins_dir: &str, row: &PluginRow) -> crate::Result<(PluginEntry, bool)> {
    let single = row.is_single_file();
    let name = match row.file().split_once('/') {
        Some((folder, _)) if !single => folder,
        _ => row.file(),
    };
    Ok((PluginEntry::new(plugins_dir, name)?, single))
}

/// What an administrator can run as root to fix what `findings` show,
/// one command per mismatched kind (empty when clean). Rendered from the
/// same typed statements (quoted, numeric ids), without a prefix.
///
/// # Arguments
///
/// * `findings` - The last check
/// * `expected` - The expected ownership
/// * `entry` - The plugin's folder or file
pub(crate) fn admin_commands(
    findings: &Findings,
    expected: &Expected,
    entry: &PluginEntry,
) -> Vec<String> {
    let mut commands = Vec::new();
    if !findings.owner.is_clean() {
        commands.push(admin_chown(expected, entry).render());
    }
    if !findings.group.is_clean() {
        commands.push(script::chgrp(&Identity::Login, entry, expected.owner.gid).render());
    }
    commands.extend(
        script::chmods(&Identity::Login, entry, expected, findings.bits_kinds())
            .iter()
            .map(Statement::render),
    );
    commands
}

/// `chown -R -P -h -- +U:+G <entry>` for an administrator (every entry,
/// whoever owns it: their decision).
///
/// # Arguments
///
/// * `expected` - The expected ownership
/// * `entry` - The plugin's folder or file
fn admin_chown(expected: &Expected, entry: &PluginEntry) -> Statement {
    use crate::remote::Word;
    let mut words = ["-R", "-P", "-h", "--"].map(Word::lit).to_vec();
    words.extend([
        Word::ids("", expected.owner.uid, expected.owner.gid),
        Word::checked(entry.path()),
    ]);
    Statement::as_identity(&Identity::Login, "chown", words)
}

/// Why an item's ownership is still mismatched, in words: what each
/// listing found, why the root rung did not run, and the commands an
/// administrator can run.
///
/// # Arguments
///
/// * `report` - The step's report
/// * `repair` - Whether repairs were allowed
pub(crate) fn unfixable_message(report: &OwnershipReport, repair: bool) -> String {
    let findings = &report.findings;
    let expected = report.expected;
    let mut parts = Vec::new();
    let mut describe = |listing: &Listing, what: String| {
        if listing.is_clean() {
            return;
        }
        let mut text = match listing.count {
            0 => what,
            count => format!("{count} {what}: {}", listing.entries.join(", ")),
        };
        if let Some(error) = &listing.error {
            text.push_str(&format!(" (the check failed: {error})"));
        }
        parts.push(text);
    };
    let owner = expected.owner;
    describe(
        &findings.owner,
        format!("entries not owned by uid {}", owner.uid),
    );
    describe(&findings.group, format!("entries not in gid {}", owner.gid));
    let dirs = script::group_mode(expected.dir_bits).unwrap_or("nothing");
    let files = script::group_mode(expected.file_bits).unwrap_or("nothing");
    if let Some(listing) = &findings.dirs {
        describe(listing, format!("directories without {dirs}"));
    }
    if let Some(listing) = &findings.files {
        describe(listing, format!("files without {files}"));
    }
    let mut message = format!(
        "the ownership of '{}' does not match: {}",
        printable(&report.entry),
        parts.join("; ")
    );
    if !repair {
        message
            .push_str("; not repaired (the site's ownership policy or the request is check-only)");
    }
    if let Some(refused) = &report.root_refused {
        message.push_str(&format!("; the root repair did not run: {refused}"));
    }
    if !report.root_skipped.is_empty() {
        message.push_str(&format!(
            "; left to an administrator: {}",
            report.root_skipped.join(", ")
        ));
    }
    if !report.commands.is_empty() {
        message.push_str(&format!(
            "; an administrator can run, as root: {}",
            report.commands.join(" ; ")
        ));
    }
    message
}
