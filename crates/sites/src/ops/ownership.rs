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
//!   A `find` without `-uid` (busybox) is told apart
//!   ([`Listing::unsupported`]): a check before a removal whose owner
//!   listing cannot run (and whose group listing found nothing) is then
//!   skipped with a warning; any other fails closed, with no
//!   administrator commands (installing GNU findutils is suggested).
//! - **Ladder** (`next_rung`, a pure state machine): from the findings,
//!   the first rung that applies and has not run, each followed by a
//!   re-check, until clean or none applies. Both rungs run as the
//!   identity; **apvm never runs anything as root here**:
//!
//! | Rung | When | Command |
//! |---|---|---|
//! | [`Rung::Group`] | every entry is `U`'s, some in another group; the identity is `U` and not known to be outside `G` | `chgrp -R -h -- +G T` |
//! | [`Rung::Modes`] | every entry is `U`'s, bits missing; the identity is `U` | `find T -type d\|f -exec chmod g+… {} +` |
//!
//! Still mismatched (a foreign owner always is): `ownership_unfixable`,
//! with the entries and the commands an administrator can review and run
//! as root (`admin_commands`). Why apvm does not run them itself: `chown
//! -R` (and `chgrp -R`, `find -exec chmod`) checks and changes entries by
//! name, one after the other, so the site's own code, which can rename
//! inside a group-writable `plugins/` or the plugin, can swap paths
//! between the two and have root change files outside the plugin (plan
//! §3.5, §10). Only an administrator can rule that out, by stopping every
//! process of another account that can write there (PHP-FPM or the web
//! server, cron/WP-Cron, FTP/SFTP sessions) while they run. A root
//! identity (`allow_root`) never repairs either: it reports the commands.
//! - **Policies** (`Allowed::of`): `mirror` repairs as the identity,
//!   `check` only reports, `off` skips; `mirror-root` (deprecated) acts as
//!   `mirror`, and its reports say so.
//!
//! Everything here but `run` is pure.

pub(crate) mod run;
pub(crate) mod script;
#[cfg(test)]
mod tests;

use crate::inventory::OwnershipPolicy;
use crate::ops::model::OwnerPrecheck;
use crate::problem::printable;
use crate::remote::{Creation, Identity, OwnerIds, PluginEntry, Reference, Statement};
use crate::wp::PluginRow;
use crate::wp::probe::SiteProbe;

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
        Self::new(
            OwnerIds {
                uid: reference.owner.id,
                gid: reference.group.id,
            },
            reference.mode.bits(),
        )
    }

    /// The expected ownership `owner`, with the group bits (and setgid)
    /// of the plugins directory's `mode`.
    ///
    /// # Arguments
    ///
    /// * `owner` - `U:G`, by id
    /// * `mode` - The plugins directory's mode (`0o2775`)
    pub fn new(owner: OwnerIds, mode: u32) -> Self {
        Self {
            owner,
            dir_bits: mode & 0o2070,
            file_bits: mode & 0o060,
        }
    }
}

impl Expected {
    /// What every directory needs, as `chmod`'s symbolic mode (`g+rwxs`),
    /// or `None` when nothing.
    pub fn dir_mode(&self) -> Option<&'static str> {
        script::group_mode(self.dir_bits)
    }

    /// What every file needs, as `chmod`'s symbolic mode (`g+rw`), or
    /// `None` when nothing.
    pub fn file_mode(&self) -> Option<&'static str> {
        script::group_mode(self.file_bits)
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
    /// The server's `find` has no `-uid`/`-gid` (busybox): the listing
    /// could not run at all (`error` says so too).
    pub unsupported: bool,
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

    /// Whether the owner or group listing could not run: the server's
    /// `find` has no `-uid`/`-gid`.
    pub fn unsupported(&self) -> bool {
        self.owner.unsupported || self.group.unsupported
    }

    /// Whether the owner listing could not run (no `-uid`) and the group
    /// listing found nothing or could not run either: nothing was found
    /// that the server's `find` can tell (the check before a removal is
    /// then skipped).
    pub fn owner_unsupported(&self) -> bool {
        self.owner.unsupported && (self.group.is_clean() || self.group.unsupported)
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
    /// 2: `chmod g+…` as the identity.
    Modes,
}

impl Rung {
    /// The rung, in words.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Group => "chgrp",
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

impl Repair {
    /// A repair of `rung` that sent `command`.
    ///
    /// # Arguments
    ///
    /// * `rung` - Its rung
    /// * `command` - What ran, as sent
    /// * `exit_code` - Its exit status (`None`: it did not end with one)
    /// * `error` - Why it failed, when it did
    pub fn new(
        rung: Rung,
        command: impl Into<String>,
        exit_code: Option<i32>,
        error: Option<String>,
    ) -> Self {
        Self {
            rung,
            command: command.into(),
            exit_code,
            error,
        }
    }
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
    /// What an administrator can review and run as root to fix what is
    /// left (empty when clean or when the server's `find` cannot check),
    /// in order, each safe to copy as is; safe to run only while no
    /// process of another account can write the plugins directory, its
    /// parents or the plugin (plan §6.8).
    pub commands: Vec<String>,
    /// Whether the site's policy and the request allowed repairs (`false`:
    /// check only).
    pub repair_allowed: bool,
    /// Whether the site asked for the deprecated `mirror-root`, which acts
    /// as `mirror`.
    pub mirror_root: bool,
}

impl OwnershipReport {
    /// The report of `entry`, expected to have `expected`, before any
    /// check: nothing found, nothing repaired, no command, repairs not
    /// allowed.
    ///
    /// # Arguments
    ///
    /// * `entry` - The plugin's folder or file
    /// * `expected` - What it must have
    pub fn new(entry: impl Into<String>, expected: Expected) -> Self {
        Self {
            entry: entry.into(),
            expected,
            findings: Findings::default(),
            repairs: Vec::new(),
            commands: Vec::new(),
            repair_allowed: false,
            mirror_root: false,
        }
    }

    /// What mismatches, one phrase per listing that is not clean
    /// (`2 entries not owned by uid 33: a, b`, with `(the check failed:
    /// …)` when its `find` failed), in the order owner, group,
    /// directories, files; `o+w` entries are not a mismatch.
    pub fn mismatches(&self) -> Vec<String> {
        let findings = &self.findings;
        let owner = self.expected.owner;
        let dirs = self.expected.dir_mode().unwrap_or("nothing");
        let files = self.expected.file_mode().unwrap_or("nothing");
        let listings = [
            (
                Some(&findings.owner),
                format!("entries not owned by uid {}", owner.uid),
            ),
            (
                Some(&findings.group),
                format!("entries not in gid {}", owner.gid),
            ),
            (
                findings.dirs.as_ref(),
                format!("directories without {dirs}"),
            ),
            (findings.files.as_ref(), format!("files without {files}")),
        ];
        listings
            .into_iter()
            .filter_map(|(listing, what)| mismatch_text(listing?, what))
            .collect()
    }

    /// `the ownership of '<entry>' does not match: <mismatches>` (the
    /// entry escaped).
    pub fn summary(&self) -> String {
        format!(
            "the ownership of '{}' does not match: {}",
            printable(&self.entry),
            self.mismatches().join("; ")
        )
    }
}

/// One listing's phrase, `None` when it is clean.
///
/// # Arguments
///
/// * `listing` - The listing
/// * `what` - What it lists (`entries not owned by uid 33`)
fn mismatch_text(listing: &Listing, what: String) -> Option<String> {
    if listing.is_clean() {
        return None;
    }
    let mut text = match listing.count {
        0 => what,
        count => format!("{count} {what}: {}", listing.entries.join(", ")),
    };
    if let Some(error) = &listing.error {
        text.push_str(&format!(" (the check failed: {error})"));
    }
    Some(text)
}

/// What a policy lets an ownership step do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Allowed {
    /// Run the rungs (both as the identity).
    pub(crate) repair: bool,
    /// The site asked for `mirror-root`, which now acts as `mirror`: the
    /// report says so.
    pub(crate) root_asked: bool,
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
        let (repair, root_asked) = match policy {
            OwnershipPolicy::Off => return None,
            OwnershipPolicy::Check => (false, false),
            OwnershipPolicy::Mirror => (repair, false),
            OwnershipPolicy::MirrorRoot => (repair, true),
        };
        Some(Self { repair, root_asked })
    }
}

/// What the ladder knows about the site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LadderFacts {
    /// The identity can change the files the expected owner owns: it is
    /// that user, and not root (a root identity, `allow_root`, never
    /// repairs: it reports the commands instead).
    pub(crate) identity_owns: bool,
    /// Whether the identity may set the expected group (`None`: not known;
    /// `chgrp` is tried and the re-check tells).
    pub(crate) group_member: Option<bool>,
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
        Self {
            identity_owns: probe.identity.uid != 0 && probe.identity.uid == reference.owner.id,
            group_member,
        }
    }
}

/// The next rung to run (plan §6.8 ladder): the first of rungs 1, 2 that
/// applies to `findings` and has not run; `None` when clean or none does
/// (a foreign owner: no rung applies, apvm never runs root).
///
/// # Arguments
///
/// * `findings` - The last check
/// * `allowed` - What the policy allows
/// * `ran` - The rungs already run (each runs at most once)
/// * `facts` - The identity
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
    let modes = owned && findings.bits_differ();
    [(Rung::Group, group), (Rung::Modes, modes)]
        .into_iter()
        .find(|(rung, applies)| *applies && !ran.contains(rung))
        .map(|(rung, _)| rung)
}

/// The plugin's entry under `plugins_dir`: its folder, or its file for a
/// single-file plugin.
///
/// # Arguments
///
/// * `plugins_dir` - The probe's plugins directory (its physical path)
/// * `row` - The plugin's row
///
/// # Errors
///
/// `invalid_input` when the folder or file breaks the entry rule.
pub(crate) fn entry_of(plugins_dir: &str, row: &PluginRow) -> crate::Result<PluginEntry> {
    let name = match row.file().split_once('/') {
        Some((folder, _)) if !row.is_single_file() => folder,
        _ => row.file(),
    };
    PluginEntry::new(plugins_dir, name)
}

/// When an administrator's commands are safe to run as root (plan §6.8):
/// they act by name, so a rename by another account at the wrong moment
/// redirects them outside the plugin.
pub const PRECAUTION: &str = "only while no process of another account can write \
     there: stop PHP-FPM or the web server, cron/WP-Cron, and FTP/SFTP sessions of the site's \
     users";

/// What an administrator can review and run as root to fix what
/// `findings` show (empty when clean, or when the server's `find` cannot
/// check: then nothing is known to fix), in order, each one command safe
/// to copy as is. Rendered from the same typed statements (quoted,
/// numeric ids), without a prefix:
///
/// - a foreign owner (or an owner listing that failed): one gated command,
///   `l=$(find T ! -type d -links +1 -print) && test -z "$l" && chown -R
///   -P -h -- +U:+G T`: the `chown` runs only when `find` succeeded and
///   found no multi-linked file (`chown` would change it everywhere it is
///   linked); it sets the group too, so no `chgrp` follows;
/// - else a group mismatch: `chgrp -R -h -- +G T`;
/// - then `find T -type d|f -exec chmod g+… {} +` for the kinds missing
///   bits.
///
/// Safe only under [`PRECAUTION`]; apvm never runs them, and
/// [`unfixable_message`] states it.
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
    if findings.unsupported() {
        return Vec::new();
    }
    let mut commands = Vec::new();
    if !findings.owner.is_clean() {
        commands.push(format!(
            "l=$({}) && test -z \"$l\" && {}",
            admin_links(entry).render(),
            admin_chown(expected, entry).render()
        ));
    } else if !findings.group.is_clean() {
        commands.push(script::chgrp(&Identity::Login, entry, expected.owner.gid).render());
    }
    commands.extend(
        script::chmods(&Identity::Login, entry, expected, findings.bits_kinds())
            .iter()
            .map(Statement::render),
    );
    commands
}

/// `find <entry> ! -type d -links +1 -print`: the multi-linked files that
/// gate an administrator's `chown -R` (it would change their other links
/// too).
///
/// # Arguments
///
/// * `entry` - The plugin's folder or file
fn admin_links(entry: &PluginEntry) -> Statement {
    use crate::remote::Word;
    let mut words = vec![Word::checked(entry.path())];
    words.extend(["!", "-type", "d", "-links", "+1", "-print"].map(Word::lit));
    Statement::as_identity(&Identity::Login, "find", words)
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
/// listing found, whether repairs were allowed, the commands an
/// administrator can run with the precaution they need, and, for a
/// `mirror-root` site, that it acts as `mirror`.
///
/// # Arguments
///
/// * `report` - The step's report
/// * `allowed` - What the policy allowed
pub(crate) fn unfixable_message(report: &OwnershipReport, allowed: Allowed) -> String {
    let findings = &report.findings;
    let mut message = report.summary();
    if !allowed.repair {
        message
            .push_str("; not repaired (the site's ownership policy or the request is check-only)");
    }
    if findings.unsupported() {
        message.push_str(
            "; this server's find has no -uid/-gid (busybox?): install GNU findutils and \
             coreutils so apvm can check ownership",
        );
    }
    if !report.commands.is_empty() {
        message.push_str(&format!(
            "; apvm never runs this as root; it acts by name inside the plugins directory, \
             so an administrator can review it and run it as root {PRECAUTION}: {}",
            report.commands.join(" && ")
        ));
    }
    if allowed.root_asked {
        message.push_str(
            "; the site's ownership 'mirror-root' is deprecated and acts as 'mirror': apvm \
             never runs chown as root",
        );
    }
    message
}

/// What the owner pre-check's listing means for a removal (plan §6.5 pass
/// 0): clear when every entry has the expected owner or the server's
/// `find` cannot tell (busybox: the removal is safe without the check);
/// else (another owner, or a listing that failed: fails closed) the
/// `ownership_unfixable` message with the entries and the gated command an
/// administrator can run ([`admin_commands`], [`unfixable_message`]), said
/// to be found before anything ran.
///
/// # Arguments
///
/// * `owner` - The owner listing of the plugin's folder or file
/// * `expected` - The expected ownership
/// * `entry` - The plugin's folder or file
/// * `allowed` - What the site's policy allows
pub(crate) fn precheck(
    owner: Listing,
    expected: Expected,
    entry: &PluginEntry,
    allowed: Allowed,
) -> OwnerPrecheck {
    if owner.is_clean() || owner.unsupported {
        return OwnerPrecheck::Clear;
    }
    let findings = Findings {
        owner,
        ..Findings::default()
    };
    let mut report = OwnershipReport::new(entry.path(), expected);
    report.commands = admin_commands(&findings, &expected, entry);
    report.findings = findings;
    report.repair_allowed = allowed.repair;
    report.mirror_root = allowed.root_asked;
    OwnerPrecheck::Foreign(format!(
        "{}; found before any step ran, so nothing was changed",
        unfixable_message(&report, allowed)
    ))
}
