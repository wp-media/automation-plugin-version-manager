//! The remote statements of the ownership step (plan §6.8, §10) and the
//! readers of their output. Every statement is a fixed program with typed
//! words; the one shell is [`LIST`], constant code that takes its data as
//! positional parameters (like the probe's walk and the marker check).
//! Every statement runs as the site's identity; nothing here runs as root.

use super::{Expected, Listing};
use crate::problem::printable;
use crate::remote::steps::StepOutput;
use crate::remote::{Identity, PluginEntry, Statement, Word};

/// How many offenders a listing shows (plan §6.8: the first 20).
pub(crate) const SHOWN: usize = 20;

/// One listing of the check, as the identity: `find <entry> <tests>
/// -print`, its first [`SHOWN`] lines, then their count (`sed -n -e 1,20p
/// -e '$='`: sed reads to the end, so `find` never meets a closed pipe and
/// its own status is kept). Exit: `find`'s status (an unreadable subtree
/// is non-zero: an offender, never clean), 64 for an unknown kind,
/// [`NO_UID`] when `find` runs but has no `-uid`/`-gid` (busybox; both
/// tried on `/dev/null` first, for the owner and group kinds only: a
/// missing or broken `find` is 70, never "unsupported"), 70 when the
/// status could not be captured or `sed` failed. Parameters: the kind
/// (`owner`, `group`, `dirs`, `files`, `open`), the entry's absolute path,
/// the expected uid and gid (`-uid`/`-gid` are numeric; `-user 1001`
/// would match a user *named* 1001 first), the required bits as 4 octal
/// digits. The text is constant (no `'`); data reach it only as positional
/// parameters (§10).
pub(crate) const LIST: &str = r#"'k=$1 t=$2 u=$3 g=$4 m=$5
case $k in
owner | group) find /dev/null >/dev/null 2>&1 || exit 70; find /dev/null -uid 0 -gid 0 >/dev/null 2>&1 || exit 65 ;;
esac
case $k in
owner) set -- ! -uid "$u" ;;
group) set -- -uid "$u" ! -gid "$g" ;;
dirs) set -- -type d ! -perm "-$m" ;;
files) set -- -type f ! -perm "-$m" ;;
open) set -- -perm -0002 ! -type l ;;
*) exit 64 ;;
esac
exec 4>&1
s=$({ { find "$t" "$@" -print 3>&- 4>&-; printf %s "$?" >&3; } | sed -n -e 1,20p -e "\$=" >&4 4>&-; } 3>&1) || exit 70
case $s in
"" | *[!0-9]*) exit 70 ;;
esac
exit "$s"'"#;

/// [`LIST`]'s exit status when the server's `find` has no `-uid`/`-gid`.
pub(crate) const NO_UID: i32 = 65;

/// What one listing of the check finds (plan §6.8 Check).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ListKind {
    /// Entries not owned by the expected user.
    Owner,
    /// Entries owned by the expected user, in another group.
    Group,
    /// Directories without the group bits (and setgid) the plugins
    /// directory has.
    Dirs,
    /// Files without the group read/write bits the plugins directory has.
    Files,
    /// Entries others may write (`o+w`; reported, never changed).
    Open,
}

impl ListKind {
    /// The kind as [`LIST`] takes it.
    fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Group => "group",
            Self::Dirs => "dirs",
            Self::Files => "files",
            Self::Open => "open",
        }
    }
}

/// The listings of a check: owner and group, plus the bits and `o+w`
/// for a full one.
///
/// # Arguments
///
/// * `full` - Whether group bits and `o+w` are checked too
pub(crate) fn list_kinds(full: bool) -> Vec<ListKind> {
    let mut kinds = vec![ListKind::Owner, ListKind::Group];
    if full {
        kinds.extend([ListKind::Dirs, ListKind::Files, ListKind::Open]);
    }
    kinds
}

/// `env -u BASH_ENV -u ENV -u CDPATH sh -c '<LIST>' sh <kind> <entry>
/// <uid> <gid> <bits>`, as `identity`.
///
/// # Arguments
///
/// * `identity` - Who runs it
/// * `entry` - The plugin's folder or file
/// * `expected` - The expected owner and bits
/// * `kind` - Which listing
pub(crate) fn list(
    identity: &Identity,
    entry: &PluginEntry,
    expected: &Expected,
    kind: ListKind,
) -> Statement {
    let bits = match kind {
        ListKind::Dirs => expected.dir_bits,
        ListKind::Files => expected.file_bits,
        _ => 0,
    };
    let mut words: Vec<Word> = ["-u", "BASH_ENV", "-u", "ENV", "-u", "CDPATH", "sh", "-c"]
        .map(Word::lit)
        .to_vec();
    words.extend([
        Word::lit(LIST),
        Word::lit("sh"),
        Word::lit(kind.as_str()),
        Word::checked(entry.path()),
        Word::number("", u64::from(expected.owner.uid)),
        Word::number("", u64::from(expected.owner.gid)),
        Word::checked(&format!("{bits:04o}")),
    ]);
    Statement::as_identity(identity, "env", words)
}

/// Rung 1 (plan §6.8): `chgrp -R -h -- +<gid> <entry>`, as `identity`
/// (`-h`: links themselves; `-R` never follows them by default).
///
/// # Arguments
///
/// * `identity` - Who runs it (it owns the files)
/// * `entry` - The plugin's folder or file
/// * `gid` - The expected group
pub(crate) fn chgrp(identity: &Identity, entry: &PluginEntry, gid: u32) -> Statement {
    let mut words = ["-R", "-h", "--"].map(Word::lit).to_vec();
    words.extend([
        Word::number("+", u64::from(gid)),
        Word::checked(entry.path()),
    ]);
    Statement::as_identity(identity, "chgrp", words)
}

/// The symbolic modes `chmod g+<bits>` takes, by `r w x s` bits
/// (8, 4, 2, 1); index 0 adds nothing.
const GROUP_MODES: [&str; 16] = [
    "", "g+s", "g+x", "g+xs", "g+w", "g+ws", "g+wx", "g+wxs", "g+r", "g+rs", "g+rx", "g+rxs",
    "g+rw", "g+rws", "g+rwx", "g+rwxs",
];

/// `chmod`'s symbolic mode for group bits `bits` (`0o040`, `0o020`,
/// `0o010`, setgid `0o2000`), or `None` when it adds nothing.
///
/// # Arguments
///
/// * `bits` - The group and setgid bits to add
pub(crate) fn group_mode(bits: u32) -> Option<&'static str> {
    let index = usize::from(bits & 0o040 != 0) << 3
        | usize::from(bits & 0o020 != 0) << 2
        | usize::from(bits & 0o010 != 0) << 1
        | usize::from(bits & 0o2000 != 0);
    GROUP_MODES
        .get(index)
        .copied()
        .filter(|mode| !mode.is_empty())
}

/// Rung 2 (plan §6.8): `find <entry> -type d -exec chmod g+<bits>[s] {} +`
/// for directories (`dirs`) and the same with `-type f` for files
/// (`files`), as `identity` (`-type` excludes links; bits are only added).
/// A kind not asked for, or with nothing to add, gets no statement.
///
/// # Arguments
///
/// * `identity` - Who runs them (it owns the files)
/// * `entry` - The plugin's folder or file
/// * `expected` - The bits to add
/// * `kinds` - Whether directories and files need them
pub(crate) fn chmods(
    identity: &Identity,
    entry: &PluginEntry,
    expected: &Expected,
    kinds: (bool, bool),
) -> Vec<Statement> {
    [
        ("d", expected.dir_bits, kinds.0),
        ("f", expected.file_bits, kinds.1),
    ]
    .into_iter()
    .filter(|(_, _, wanted)| *wanted)
    .filter_map(|(kind, bits, _)| {
        let mode = group_mode(bits)?;
        let words = vec![
            Word::checked(entry.path()),
            Word::lit("-type"),
            Word::lit(kind),
            Word::lit("-exec"),
            Word::lit("chmod"),
            Word::lit(mode),
            Word::lit("{}"),
            Word::lit("+"),
        ];
        Some(Statement::as_identity(identity, "find", words))
    })
    .collect()
}

/// What [`LIST`] printed: up to [`SHOWN`] entries, then their count;
/// non-zero status or output that does not have that shape is an error
/// (an offender, never clean); [`NO_UID`] is marked unsupported.
///
/// # Arguments
///
/// * `output` - The listing's output
pub(crate) fn listing(output: &StepOutput) -> Listing {
    let parsed = parse_list(&output.stdout);
    let unsupported = output.status == NO_UID;
    let error = if unsupported {
        Some(format!(
            "exit {NO_UID}: this server's find has no -uid/-gid (busybox find?)"
        ))
    } else if output.status != 0 {
        Some(failure(output))
    } else if parsed.is_none() {
        Some("its output could not be read".to_string())
    } else {
        None
    };
    let (count, entries) = parsed.unwrap_or_default();
    Listing {
        count,
        entries,
        error,
        unsupported,
    }
}

/// The count and the shown entries (escaped) of [`LIST`]'s stdout, or
/// `None` when it is not that shape: nothing, or `min(count, SHOWN)`
/// lines then the count.
///
/// # Arguments
///
/// * `stdout` - The bytes
fn parse_list(stdout: &[u8]) -> Option<(u64, Vec<String>)> {
    if stdout.is_empty() {
        return Some((0, Vec::new()));
    }
    let text = String::from_utf8_lossy(stdout.strip_suffix(b"\n")?);
    let mut lines: Vec<&str> = text.split('\n').collect();
    let last = lines.pop()?;
    if last.is_empty() || !last.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let count: u64 = last.parse().ok()?;
    let shown = usize::try_from(count).map_or(SHOWN, |count| count.min(SHOWN));
    (lines.len() == shown && count > 0).then(|| (count, lines.into_iter().map(printable).collect()))
}

/// `exit <status>`, then `: ` and the first non-blank stderr line, escaped
/// and cut to 240 characters.
///
/// # Arguments
///
/// * `output` - A statement's output
pub(crate) fn failure(output: &StepOutput) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    match text.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => format!(
            "exit {}: {}",
            output.status,
            printable(&line.chars().take(240).collect::<String>())
        ),
        None => format!("exit {}", output.status),
    }
}
