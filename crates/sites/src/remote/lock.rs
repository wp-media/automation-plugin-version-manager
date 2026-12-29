//! The site lock's typed name, commands and output (plan §6.13).
//!
//! - [`LockName`]: `apvm-lock-<first 16 hex of SHA-256(install key)>`, the
//!   lock directory's name in the site's `remote_tmp_dir`. The key is the
//!   physical path of the site's plugins directory (the probe's walk), so
//!   two inventory sites that are one WordPress install through other
//!   spellings or links share one lock (rev 8 audit). Hexadecimal only: no
//!   name trick reaches a command.
//! - [`LockCommand`]: the lock's four actions, each one guarded script
//!   ([`LOCK`], behind the temporary directory's check,
//!   [`tmp_guard_walk!`]) run as the site's identity: take the lock, remove
//!   it or refresh its age when its holder's token is the given one, read
//!   it; and remove a damaged lock, one without a valid token, when it is
//!   the one [`Sighting`] identifies.
//! - [`LockHolder`]: what a lock says about its holder, read from the
//!   script's output ([`parse`]).
//! - [`Sighting`]: what tells one damaged lock from another.
//!
//! Everything the scripts do happens relative to the checked temporary
//! directory (`./<name>`), never through a path built from data.

use std::fmt;

use sha2::{Digest, Sha256};

use super::identity::Identity;
use super::quote::Word;
use super::statement::Statement;
use super::tmp_guard::{self, tmp_guard_walk};
use crate::allowlist;
use crate::error::{Error, Result};
use crate::problem::{Problem, printable, quoted};

/// What every lock directory's name starts with.
const LOCK_PREFIX: &str = "apvm-lock-";
/// Hexadecimal digits of the install key's SHA-256 in a lock's name.
const KEY_HEX_DIGITS: usize = 16;
/// Hexadecimal digits of a holder's token.
const TOKEN_HEX_DIGITS: usize = 32;
/// The most characters of a holder's field a [`LockHolder`] keeps.
const FIELD_CHARS: usize = 120;

/// The lock script's exit status when another holder has the lock (it
/// prints that lock).
pub(crate) const LOCK_BUSY: i32 = 66;
/// The lock script's exit status when there is no lock.
pub(crate) const LOCK_ABSENT: i32 = 67;
/// The lock script's exit status when the lock to remove was replaced by
/// another holder's (it prints the new one).
pub(crate) const LOCK_CHANGED: i32 = 68;

/// The lock script (plan §6.13), run as the identity: the temporary
/// directory's check ([`tmp_guard_walk!`]), then the action `$3` on
/// `./<name>` (`$4`) in that directory. A lock is *stale* when its
/// directory's mtime is more than 30 minutes old (`find -prune -mmin
/// +30`): it is set when the holder is written and by each `refresh`.
///
/// - `lock` (`$5` token, `$6` user@host, `$7` pid, `$8` operation):
///   `mkdir -m 700` (atomic); on success the `holder` file gets `token=`,
///   `by=`, `pid=`, `operation=` and `started=` (the server's UTC time,
///   RFC 3339) lines, exit 0 (a holder that cannot be written: exit 1;
///   a lock proven this run's by its token is removed as `remove` does
///   (moved aside, checked again), anything else only `rmdir`ed, since it
///   may be another run's by then; one still there is left to expire,
///   with an `apvm: left <path>; it expires after 30 minutes` line). A failed `mkdir` whose name is free again
///   (the holder released it meanwhile) is tried again, up to 3 times in
///   all. When the entry is this identity's directory (`mine`: `ls -ldn`,
///   never through a link) and stale, it is broken: moved into a private
///   `apvm-lock-brk.*` directory (`mktemp -d`) and removed only if the
///   moved lock still has the token read before **and** is still stale
///   (an mtime survives a rename; checked on APFS, GNU coreutils 9.7 and
///   busybox), so a lock another run took in between, even one without a
///   holder yet, is put back. Then its description is printed after a
///   `broken` line and `mkdir` is tried once more. A lock that is still
///   held: its description (none when it vanished meanwhile), exit
///   [`LOCK_BUSY`].
/// - `remove` (`$5` token; or empty, then `$6` a [`Sighting`]): no entry →
///   [`LOCK_ABSENT`]; not this identity's directory → its description,
///   [`LOCK_BUSY`]; else moved aside and removed as above when the token
///   matches, whatever its age (exit 0), else put back and described
///   ([`LOCK_CHANGED`]). With a sighting the lock must be the `same`, both
///   before it is moved and once it is: another one is described
///   ([`LOCK_CHANGED`]), one in doubt left with a message (exit 1).
/// - `refresh` (`$5` token): the holder's heartbeat. This identity's
///   directory with that token gets a new mtime (`touch -c`), then is
///   checked again (owner and token: the lock may have been broken or
///   taken between the check and the touch, and `touch -c` on a missing
///   name succeeds), exit 0 only then; else [`LOCK_ABSENT`],
///   [`LOCK_BUSY`] (not this identity's directory) or [`LOCK_CHANGED`]
///   (another token), described as for `remove`.
/// - `read`: the description, or [`LOCK_ABSENT`]; after that of a damaged
///   lock (this identity's directory, `bad`: no token of 32 hexadecimal
///   digits), `seen` and its [`Sighting`] (on a line of its own: a holder cut
///   short ends without one). Not when `look` fails: a holder that cannot be
///   read may have a valid token.
///
/// `same` tells the damaged lock that was seen: still without a valid token,
/// with the inodes and the holder's size that were seen (else status 2: it
/// changed), and `settled`: its directory and its holder both last modified
/// over a minute ago (`-mmin +1`; two where `find` counts whole minutes, as
/// busybox's and bfs do). A run writes its token right after its `mkdir`, so a
/// lock older than that is not one being taken. One that is newer, dated in
/// the future or not readable is in doubt: status 1, with a message. Not told
/// apart is a damaged lock that took the place of the one seen over a minute
/// ago with its inodes and size: no run can keep that one either, as
/// `refresh` needs the token.
///
/// Limit: where moving a directory changes its mtime (f2fs, FreeBSD's UFS), a
/// moved lock is never old enough, so it is put back: there a stale lock is
/// only removed by its token, and a damaged one only by hand.
///
/// A put-back never replaces what took the name meanwhile: `mv -n -T`,
/// kept only when the moved lock is gone from the private directory
/// (`-n` skips an existing target with exit 0 on GNU and busybox, where
/// a plain `-T` replaces an empty directory). Where `mv` has no `-T`
/// (BSD, older busybox) a plain `mv -n` runs once the name is still free;
/// a directory made at the name in between then receives the lock as
/// `<name>/l`, which is reported. Either way a lock that could not go
/// back stays where it is, with an `apvm: left a lock in …` message
/// (exit 1).
///
/// A description: `lock <owner uid>`, then `other` when the entry is not
/// a directory, `stale` when it is this identity's and stale, and, for
/// this identity's directory, the holder file's first 8 lines, each after
/// `| ` (so no holder line can pass for a marker). Failures: exit 1 with
/// an `apvm: ` message; the check's own statuses (70–75,
/// [`GUARD_REFUSED`](super::tmp_guard::GUARD_REFUSED)).
const LOCK: &str = concat!(
    "'u=$1 t=$2 a=$3 K=$4 T=$5 B=$6 P=$7 O=$8\n",
    tmp_guard_walk!(),
    r#"L=./$K
there() {
  [ -e "$L" ] || [ -h "$L" ]
}
tok() {
  [ -f "$1/holder" ] && ! [ -h "$1/holder" ] || return 0
  sed -n "s/^token=//p" "$1/holder" | head -n 1
}
old() {
  [ -n "$(find "$1" -prune -mmin +30)" ]
}
bad() {
  k=$(tok "$1")
  [ "${#k}" -eq 32 ] || return 0
  case $k in
    *[!0123456789abcdef]*) return 0 ;;
  esac
  return 1
}
node() {
  [ -e "$1" ] || [ -h "$1" ] || { printf "%s" "- -"; return 0; }
  m=$(ls -ldin -- "$1") || return 1
  set -- $m
  printf "%s %s" "$1" "$6"
}
look() {
  ! [ -f "$1/holder" ] || head -n 1 "$1/holder" >/dev/null || return 1
  d=$(node "$1") && h=$(node "$1/holder") && printf "%s %s" "${d%% *}" "$h"
}
settled() {
  for f in "$1" "$1/holder"; do
    [ -e "$f" ] || [ -h "$f" ] || continue
    [ -n "$(find "$f" -prune -mmin +1)" ] || return 1
  done
}
same() {
  bad "$1" || return 2
  if n=$(look "$1"); then
    [ "$n" = "$N" ] || return 2
    settled "$1" && return 0
  fi
  printf "apvm: it has no valid token, and is very recent or cannot be checked: another run may be taking it; try again later; if it stays like this, remove it by hand\n" >&2
  return 1
}
show() {
  m=$(ls -ldn -- "$L") || return 1
  set -- $m
  printf "lock %s\n" "$3"
  case $1 in
    d*) ;;
    *) printf "other\n"; return 0 ;;
  esac
  [ "$3" = "$u" ] || return 0
  ! old "$L" || printf "stale\n"
  if [ -f "$L/holder" ] && ! [ -h "$L/holder" ]; then
    head -n 8 "$L/holder" | sed "s/^/| /"
  fi
}
hold() {
  if { printf "token=%s\nby=%s\npid=%s\noperation=%s\nstarted=" "$T" "$B" "$P" "$O" && date -u +%Y-%m-%dT%H:%M:%SZ; } >"$L/holder"; then
    exit 0
  fi
  printf "apvm: cannot write the holder of %s/%s\n" "$p" "$K" >&2
  if mine "$L" && [ "$(tok "$L")" = "$T" ]; then
    take "$T" && exit 1
  elif there; then
    rmdir -- "$L" 2>/dev/null && exit 1
  fi
  ! there || printf "apvm: left %s/%s; it expires after 30 minutes\n" "$p" "$K" >&2
  exit 1
}
make() {
  e=$(mkdir -m 700 -- "$L" 2>&1) && hold
  there
}
take() {
  w=$(mktemp -d "./apvm-lock-brk.XXXXXXXXXX") || return 1
  if ! mv -- "$L" "$w/l" 2>/dev/null; then
    rmdir -- "$w"
    return 2
  fi
  r=2
  if mine "$w/l" && [ "$(tok "$w/l")" = "$1" ] && { [ -z "$2" ] || old "$w/l"; }; then
    r=0
    [ -z "$3" ] || same "$w/l" || r=$?
  fi
  if [ "$r" -eq 0 ]; then
    rm -rf -- "$w" && return 0
    printf "apvm: cannot remove %s/%s\n" "$p" "${w#./}" >&2
    return 1
  fi
  back || return 1
  rmdir -- "$w"
  return "$r"
}
back() {
  mv -n -T -- "$w/l" "$L" 2>/dev/null || { ! there && mv -n -- "$w/l" "$L" 2>/dev/null; }
  if [ -e "$L/l" ] || [ -h "$L/l" ]; then
    rmdir -- "$w" 2>/dev/null
    printf "apvm: left a lock in %s/%s/l\n" "$p" "$K" >&2
    return 1
  fi
  [ -e "$w/l" ] || [ -h "$w/l" ] || return 0
  printf "apvm: left a lock in %s/%s\n" "$p" "${w#./}" >&2
  return 1
}
case $a in
  lock)
    make || make || make || { printf "apvm: %s\n" "$e" >&2; exit 1; }
    if mine "$L" && old "$L"; then
      o=$(tok "$L")
      d=$(show) || exit 74
      take "$o" stale
      case $? in
        0) printf "broken\n%s\n" "$d" ;;
        1) exit 1 ;;
      esac
      if mkdir -m 700 -- "$L" 2>/dev/null; then
        hold
      fi
    fi
    show
    exit 66 ;;
  remove)
    there || exit 67
    if ! mine "$L"; then
      show || exit 74
      exit 66
    fi
    if [ -n "$T" ]; then
      take "$T"
    else
      N=$B
      same "$L" && take "$(tok "$L")" "" seen
    fi
    case $? in
      0) exit 0 ;;
      1) exit 1 ;;
    esac
    there || exit 67
    show || exit 74
    exit 68 ;;
  refresh)
    there || exit 67
    if ! mine "$L"; then
      show || exit 74
      exit 66
    fi
    if [ "$(tok "$L")" != "$T" ]; then
      show || exit 74
      exit 68
    fi
    if ! touch -c -- "$L"; then
      printf "apvm: cannot refresh %s/%s\n" "$p" "$K" >&2
      exit 1
    fi
    there || exit 67
    if ! mine "$L"; then
      show || exit 74
      exit 66
    fi
    [ "$(tok "$L")" = "$T" ] && exit 0
    show || exit 74
    exit 68 ;;
  read)
    there || exit 67
    show || exit 74
    if mine "$L" && bad "$L" && N=$(look "$L"); then
      printf "\nseen %s\n" "$N"
    fi
    exit 0 ;;
esac
exit 64"#,
    "'"
);

/// The name of a site's lock directory in its `remote_tmp_dir`:
/// `apvm-lock-` and the first 16 hexadecimal digits of the SHA-256 of the
/// install's key (plan §6.13).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockName(String);

impl LockName {
    /// The lock of the WordPress install whose key is `key`.
    ///
    /// # Arguments
    ///
    /// * `key` - The install's key: the physical path of its plugins
    ///   directory, as the probe's walk found it
    pub fn of(key: &str) -> Self {
        Self(format!("{LOCK_PREFIX}{}", sha256_hex(key, KEY_HEX_DIGITS)))
    }

    /// The directory's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LockName {
    /// The directory's name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The random token that tells one holder's lock from another's: 32
/// lowercase hexadecimal digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LockToken(String);

impl LockToken {
    /// A fresh token: the SHA-256 of a fresh random [`Nonce`](super::Nonce),
    /// cut to 32 digits (128 bits).
    pub(crate) fn random() -> Self {
        let nonce = super::Nonce::random();
        Self(sha256_hex(nonce.as_str(), TOKEN_HEX_DIGITS))
    }

    /// The token `text` names, when it has the token shape.
    ///
    /// # Arguments
    ///
    /// * `text` - What a holder file says
    fn parse(text: &str) -> Option<Self> {
        let shaped = text.len() == TOKEN_HEX_DIGITS
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        shaped.then(|| Self(text.to_string()))
    }

    /// The token's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The most digits of a number in a [`Sighting`] (a 64-bit one has 20).
const NUMBER_DIGITS: usize = 20;

/// What tells one damaged lock, whose holder has no valid token, from
/// another: numbers only, none of the text of its holder, so nothing the
/// server's files say reaches a script. The directory's inode, then the
/// holder's inode and size (`- -` without one), separated by spaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sighting(String);

impl Sighting {
    /// The sighting `text` names (`<inode> <inode> <size>`), when it has
    /// exactly that shape.
    ///
    /// # Arguments
    ///
    /// * `text` - What the script printed after `seen `
    fn parse(text: &str) -> Option<Self> {
        let number = |text: &str| {
            (1..=NUMBER_DIGITS).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
        };
        let [directory, holder, size] = text.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        let shaped =
            number(directory) && ((holder, size) == ("-", "-") || (number(holder) && number(size)));
        shaped.then(|| Self(text.to_string()))
    }
}

/// The first `digits` lowercase hexadecimal digits of `text`'s SHA-256
/// (at most 64).
///
/// # Arguments
///
/// * `text` - What is hashed
/// * `digits` - How many digits
fn sha256_hex(text: &str, digits: usize) -> String {
    let hex: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    hex.chars().take(digits).collect()
}

/// Who takes a lock, written into its holder file: the local `user@host`,
/// the process id and the operation (plan §6.13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderInfo {
    /// `user@host`, of `[A-Za-z0-9._@+-]` (anything else became `_`).
    by: String,
    /// The local process id.
    pid: u32,
    /// The operation, such as `activate`.
    operation: &'static str,
}

impl HolderInfo {
    /// A holder `by` (cleaned: [`HolderInfo::by`]), process `pid`, doing
    /// `operation`.
    ///
    /// # Arguments
    ///
    /// * `by` - `user@host`
    /// * `pid` - The process id
    /// * `operation` - What it does, such as `activate`
    pub fn new(by: &str, pid: u32, operation: &'static str) -> Self {
        Self {
            by: clean(by),
            pid,
            operation,
        }
    }

    /// `user@host`: at most 120 characters of `[A-Za-z0-9._@+-]`, any other
    /// character as `_`, `unknown` when empty.
    pub fn by(&self) -> &str {
        &self.by
    }

    /// The process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The operation.
    pub fn operation(&self) -> &'static str {
        self.operation
    }
}

/// Whether [`HolderInfo::by`] can have `c`: one of `[A-Za-z0-9._@+-]`.
///
/// # Arguments
///
/// * `c` - A character
fn is_field_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '@' | '+' | '-')
}

/// Whether `by`, read from a server, is one apvm can have written
/// ([`HolderInfo::by`]): then it holds no quote, space or escape with which
/// it could pass for the text around it.
///
/// # Arguments
///
/// * `by` - What a holder file says
pub(crate) fn is_written_by(by: &str) -> bool {
    (1..=FIELD_CHARS).contains(&by.len()) && by.chars().all(is_field_char)
}

/// `text` as a holder field: characters outside `[A-Za-z0-9._@+-]` as `_`,
/// at most [`FIELD_CHARS`] characters, `unknown` when empty.
///
/// # Arguments
///
/// * `text` - A local value
fn clean(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .take(FIELD_CHARS)
        .map(|c| if is_field_char(c) { c } else { '_' })
        .collect();
    if cleaned.is_empty() {
        "unknown".into()
    } else {
        cleaned
    }
}

/// What a lock on a site says (plan §6.13): who owns the entry and, for
/// the identity's own lock directory, its holder file. Fields read from
/// the holder are escaped for display and at most 120 characters.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LockHolder {
    /// The lock's path on the server.
    pub path: String,
    /// The numeric owner of the entry at the lock's name.
    pub owner: u32,
    /// Whether that entry is a directory (else something else, such as a
    /// link or a file, holds the name: never removed by apvm).
    pub directory: bool,
    /// Whether it is the identity's own lock directory (the script's
    /// `mine`: a directory owned by the identity's uid), the only kind
    /// apvm removes; `false` when the identity is not known.
    pub mine: bool,
    /// Whether it is the identity's lock and stale: not taken or
    /// refreshed for 30 minutes (unknown, so `false`, for another
    /// account's).
    pub stale: bool,
    /// The holder's `user@host`.
    pub by: Option<String>,
    /// The holder's process id.
    pub pid: Option<u32>,
    /// The holder's operation.
    pub operation: Option<String>,
    /// When the lock was taken (the server's clock, RFC 3339).
    pub started: Option<String>,
    /// The holder's token, when its file has a valid one.
    pub(crate) token: Option<LockToken>,
    /// What tells this lock from another when it was read and is damaged:
    /// the script found no valid token in it.
    pub(crate) seen: Option<Sighting>,
}

impl LockHolder {
    /// An entry owned by `owner` with no holder read yet.
    ///
    /// # Arguments
    ///
    /// * `owner` - Its numeric owner
    fn owned_by(owner: u32) -> Self {
        Self {
            path: String::new(),
            owner,
            directory: true,
            mine: false,
            stale: false,
            by: None,
            pid: None,
            operation: None,
            started: None,
            token: None,
            seen: None,
        }
    }

    /// The holder's token, when known.
    pub fn token(&self) -> Option<&LockToken> {
        self.token.as_ref()
    }

    /// Keep one holder file line (`key=value`); unknown keys and repeats
    /// are ignored.
    ///
    /// # Arguments
    ///
    /// * `line` - The line, without its `| ` marker
    fn read_line(&mut self, line: &str) {
        let Some((key, value)) = line.split_once('=') else {
            return;
        };
        let text = || {
            Some(printable(
                &value.chars().take(FIELD_CHARS).collect::<String>(),
            ))
        };
        match key {
            "token" if self.token.is_none() => self.token = LockToken::parse(value),
            "by" if self.by.is_none() => self.by = text(),
            "pid" if self.pid.is_none() => self.pid = value.parse().ok(),
            "operation" if self.operation.is_none() => self.operation = text(),
            "started" if self.started.is_none() => self.started = text(),
            _ => {}
        }
    }
}

impl fmt::Display for LockHolder {
    /// `held by 'u@h' (pid 42, activate) since 2026-…Z, older than 30
    /// minutes`; another account's or a non-directory entry by its owner.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.directory {
            return write!(f, "not a directory (owned by uid {})", self.owner);
        }
        let by = self.by.as_deref().map_or_else(|| "?".into(), quoted);
        write!(f, "held by {by} (uid {}", self.owner)?;
        if let Some(pid) = self.pid {
            write!(f, ", pid {pid}")?;
        }
        if let Some(operation) = &self.operation {
            write!(f, ", {}", quoted(operation))?;
        }
        f.write_str(")")?;
        if let Some(started) = &self.started {
            write!(f, " since {}", quoted(started))?;
        }
        if self.stale {
            f.write_str(", older than 30 minutes")?;
        }
        Ok(())
    }
}

/// What a lock script printed: the stale lock it removed, if any, then the
/// lock there now, if it printed one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LockOutput {
    /// The stale lock removed (after a `broken` line).
    pub(crate) broken: Option<LockHolder>,
    /// The lock described last (another holder's).
    pub(crate) current: Option<LockHolder>,
}

impl LockOutput {
    /// The descriptions, each marked [`LockHolder::mine`] when it is a
    /// directory owned by `uid` (as the script's `mine` decides).
    ///
    /// # Arguments
    ///
    /// * `uid` - The identity's uid
    pub(crate) fn identified(mut self, uid: u32) -> Self {
        for holder in [&mut self.broken, &mut self.current].into_iter().flatten() {
            holder.mine = holder.directory && holder.owner == uid;
        }
        self
    }

    /// The descriptions, each of the lock at `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - [`LockHolder::path`]
    pub(crate) fn at(mut self, path: &str) -> Self {
        for holder in [&mut self.broken, &mut self.current].into_iter().flatten() {
            holder.path = path.to_string();
        }
        self
    }
}

/// Read a lock script's stdout (the [`LOCK`] description grammar).
///
/// # Arguments
///
/// * `stdout` - What the script printed
///
/// # Returns
///
/// The descriptions, or `None` when a line breaks the grammar (an unknown
/// line, a holder line outside a description, a bad uid, two
/// `broken` markers).
pub(crate) fn parse(stdout: &[u8]) -> Option<LockOutput> {
    // A damaged holder can hold any bytes; its lines are marked, so what is
    // not UTF-8 elsewhere still breaks the grammar.
    let text = String::from_utf8_lossy(stdout);
    let mut output = LockOutput::default();
    let mut broken_next = false;
    let mut current: Option<(LockHolder, bool)> = None;
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if let Some(owner) = line.strip_prefix("lock ") {
            close(&mut output, current.take());
            current = Some((LockHolder::owned_by(owner.parse().ok()?), broken_next));
            broken_next = false;
            continue;
        }
        if line == "broken" {
            close(&mut output, current.take());
            if broken_next || output.broken.is_some() {
                return None;
            }
            broken_next = true;
            continue;
        }
        let (holder, _) = current.as_mut()?;
        match line {
            "other" => holder.directory = false,
            "stale" => holder.stale = true,
            _ => match line.strip_prefix("seen ") {
                Some(sighting) => holder.seen = Sighting::parse(sighting),
                None => holder.read_line(line.strip_prefix("| ")?),
            },
        }
    }
    if broken_next {
        return None;
    }
    close(&mut output, current);
    Some(output)
}

/// File a finished description: the broken lock, or the current one.
///
/// # Arguments
///
/// * `output` - Where it goes
/// * `done` - The description and whether a `broken` line came before it
fn close(output: &mut LockOutput, done: Option<(LockHolder, bool)>) {
    match done {
        Some((holder, true)) => output.broken = Some(holder),
        Some((holder, false)) => output.current = Some(holder),
        None => {}
    }
}

/// One action of the site lock, run as the site's identity behind the
/// temporary directory's check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockCommand<'a> {
    /// Take the lock (breaking a stale one of this identity).
    Acquire {
        /// The token this holder writes.
        token: &'a LockToken,
        /// Who takes it.
        holder: &'a HolderInfo,
    },
    /// Remove the lock when its token is `token`.
    Remove {
        /// The expected token.
        token: &'a LockToken,
    },
    /// Remove the damaged lock that was seen, when it is still that one.
    RemoveDamaged {
        /// Which one.
        seen: &'a Sighting,
    },
    /// Refresh the lock's age when its token is still `token` (the
    /// holder's heartbeat).
    Refresh {
        /// This holder's token.
        token: &'a LockToken,
    },
    /// Describe the lock.
    Read,
}

impl LockCommand<'_> {
    /// The command as a statement run as `identity` on lock `name` in
    /// `tmp`.
    ///
    /// # Arguments
    ///
    /// * `identity` - Who runs it
    /// * `uid` - The identity's uid
    /// * `tmp` - The site's `remote_tmp_dir`
    /// * `name` - The lock
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when `tmp` breaks the temporary directory
    /// rule, or the lock's path would (its length).
    pub(crate) fn statement(
        &self,
        identity: &Identity,
        uid: u32,
        tmp: &str,
        name: &LockName,
    ) -> Result<Statement> {
        lock_path(tmp, name)?;
        let mut more = vec![Word::checked(name.as_str())];
        let action = match *self {
            Self::Acquire { token, holder } => {
                more.extend([
                    Word::checked(token.as_str()),
                    Word::checked(holder.by()),
                    Word::checked(&holder.pid().to_string()),
                    Word::checked(holder.operation()),
                ]);
                "lock"
            }
            Self::Remove { token } => {
                more.push(Word::checked(token.as_str()));
                "remove"
            }
            Self::RemoveDamaged { seen } => {
                more.extend(["", &seen.0].map(Word::checked));
                "remove"
            }
            Self::Refresh { token } => {
                more.push(Word::checked(token.as_str()));
                "refresh"
            }
            Self::Read => "read",
        };
        let words = tmp_guard::words(LOCK, uid, tmp, action, more);
        Ok(Statement::as_identity(identity, "env", words))
    }
}

/// `<tmp>/<name>`, checked by the temporary directory rule (which also
/// checks `tmp`).
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
/// * `name` - The lock
///
/// # Errors
///
/// [`Error::InvalidInput`] naming `remote_tmp_dir` or `path`.
pub(crate) fn lock_path(tmp: &str, name: &LockName) -> Result<String> {
    allowlist::remote_tmp_dir(tmp).map_err(|reason| invalid("remote_tmp_dir", reason))?;
    let path = format!("{tmp}/{name}");
    allowlist::remote_tmp_dir(&path).map_err(|reason| invalid("path", reason))?;
    Ok(path)
}

/// An [`Error::InvalidInput`] about the site lock.
///
/// # Arguments
///
/// * `location` - The refused value
/// * `reason` - Why
fn invalid(location: &str, reason: impl Into<String>) -> Error {
    Error::InvalidInput {
        subject: "site lock".into(),
        problems: vec![Problem::new(location, reason)],
    }
}

#[cfg(test)]
mod tests;
