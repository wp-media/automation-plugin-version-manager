//! The staging directory's typed paths and commands (plan §6.6).
//!
//! - [`StagingDir`]: `<remote_tmp_dir>/apvm.XXXXXXXXXX`, a direct child of
//!   the site's temporary directory with `mktemp`'s name shape, the only
//!   directory cleanup ever removes. A run gets one only from what `mktemp
//!   -d` printed ([`StagingDir::from_mktemp`]).
//! - [`StagedZip`]: `<staging dir>/package-<n>.zip`, the only destination an
//!   [`UploadScript`](super::UploadScript) writes to, and what `wp plugin
//!   install` reads. Fixed names keep user file names out of remote
//!   commands; every part is an upload value (`[A-Za-z0-9._/+-]`).
//! - [`StagingCommand`]: the stdin-script statements around an upload, run
//!   as the site's identity: the stale sweep and `mktemp -d` (each behind
//!   the [`GUARD`] check of the temporary directory), `wc -c`, the SHA-256
//!   tool by the absolute path the probe found ([`ChecksumProgram`]);
//!   [`remove_body`] is cleanup's `rm -rf`. Their outputs are read by the
//!   parsers here.
//!
//! The stale sweep finds old staging directories by the literal directory
//! it starts in (the site's `remote_tmp_dir`, which may hold `.` and `+`)
//! and an exact name glob, never by a pattern built from the directory
//! (rev 8 audit).

use super::identity::Identity;
use super::quote::Word;
use super::statement::{Body, Statement};
use super::steps::Steps;
use crate::allowlist;
use crate::error::{Error, Result};
use crate::problem::Problem;

/// What a staging directory's name starts with.
const STAGING_PREFIX: &str = "apvm.";
/// The random characters `mktemp` puts after [`STAGING_PREFIX`].
const STAGING_RANDOM_CHARS: usize = 10;
/// The check run, as the identity, before the stale sweep and before
/// `mktemp` (P8.1 audit): a staging directory is only private while no
/// other account can rename it or an entry on its path. It first refuses
/// to run as another uid than the identity's (`$1` against `id -u`: exit
/// 71). Root and the identity are one trust domain: anything running as
/// the identity can already write the staging directory and the plugin
/// files, so only other accounts are kept out. One `sh` process
/// enters the site's `remote_tmp_dir` one component at a time from `/`
/// (`cd -P`, the same queue as the probe's walk, [`super::inspect`]), and
/// refuses (exit 73) any directory it enters that is owned by neither root
/// nor the identity, or that its group or others may write without the
/// sticky bit; a symbolic link must be owned by root or the identity (its
/// directory passed the same check), and its target's components are
/// checked the same way. Modes and owners are read with `ls -ldn` (POSIX;
/// GNU, busybox and BSD agree on the first and third fields). A component
/// that lands elsewhere than its name says: exit 72; more than 40 links:
/// 75; one that cannot be entered: 70; `id`, `ls` or `readlink` failing:
/// 74. Mode bits only: POSIX/NFSv4 or macOS (`chmod +a`) ACLs that let
/// others write are not seen (§10).
///
/// Then it runs the action (`$3`): `exec mktemp -d <tmp>/apvm.XXXXXXXXXX`
/// (a new `0700` directory owned by the identity), or the stale sweep.
///
/// The sweep runs only where no other account's entry can be renamed by
/// the identity: `tmp` owned by root (such as a sticky `/tmp`, where
/// `rename` fails unless the identity owns the entry), or writable by
/// neither group nor others (only root and the identity can put entries
/// there). In a `tmp` the identity owns that others may write (sticky),
/// the identity could rename their entries, so the sweep is skipped (exit
/// [`SWEEP_SKIPPED`], a warning). Then:
///
/// - `find <tmp>/ -mindepth 1 -maxdepth 1 -type d -name '<prefix + 10 ×
///   [A-Za-z0-9]>' -mmin +1440` (the trailing `/` makes `find` enter a
///   `tmp` that is a symbolic link; `-type d` never matches a link; the
///   names have no whitespace, so the list splits safely), and crashed
///   sweeps' quarantines, `apvm-q.<10 × [A-Za-z0-9]>`, as old.
/// - Each match `ls -ldn` shows as a directory owned by exactly the uid
///   (busybox `find` has no `-uid`, and `-user N` reads a user *named* N
///   first) is `mv`ed into this sweep's quarantine (`mktemp -d
///   <tmp>/apvm-q.XXXXXXXXXX`, outside the staging glob), checked again
///   there, where no other account can change it, and only then `rm -rf`ed
///   (P8.1 re-audit: a check, then `rm -rf` of the name, could remove what
///   another account put there in between). Anything else goes back with
///   `mv -T` (never into a directory or through a link at the name; BSD
///   `mv` has no `-T`, so it stays) or stays, with a message.
/// - An old quarantine is drained from inside: entered with `cd -P`, only
///   if `pwd -P` is `<tmp>/<its name>` (a link swapped in for it, as
///   another account can in a sticky `/tmp` once an overlapping sweep
///   removed it, is never followed) and `.` is still the identity's
///   directory; its children (`find . -mindepth 1 -maxdepth 1`) go through
///   the same steps as `./<name>` (never moved whole, so quarantines never
///   nest); then the sweep returns to `<tmp>` (checked again, or exit 1)
///   and `rmdir`s it; so is this sweep's. A quarantine is never removed
///   whole: one that is not empty, or not drained, stays, with a message.
///
/// An entry or old quarantine that vanished (such as one an overlapping
/// sweep removed) is skipped silently; another account's is left alone.
/// Any failure: exit 1 (a warning). Parameters:
/// the identity's uid, `remote_tmp_dir`, the action. The text is constant
/// (no `'`); data reach it only as positional parameters (§10).
const GUARD: &str = r#"'u=$1 t=$2 a=$3
i=$(id -u) || exit 74
[ "$i" = "$u" ] || { printf "apvm: running as uid %s, not %s\n" "$i" "$u" >&2; exit 71; }
set -f
n=0
own() {
  set -- $1
  case $3 in
    0 | "$u") return 0 ;;
  esac
  return 1
}
loose() {
  case $1 in
    ?????????[tT]*) return 1 ;;
    ?????w* | ????????w*) return 0 ;;
  esac
  return 1
}
mine() {
  [ -e "$1" ] || [ -h "$1" ] || return 1
  m=$(ls -ldn -- "$1") || return 1
  set -- $m
  case $1 in
    d*) ;;
    *) return 1 ;;
  esac
  [ "$3" = "$u" ]
}
gone() {
  ! [ -e "$1" ] && ! [ -h "$1" ]
}
shared() {
  case $1 in
    ?????w* | ????????w*) return 0 ;;
  esac
  return 1
}
reap() {
  mine "$1" || return 0
  k=$((k + 1))
  if ! mv -- "$1" "$q/$k" 2>/dev/null; then
    ! mine "$1" || { printf "apvm: cannot move %s%s\n" "$v" "${1#./}" >&2; r=1; }
    return 0
  fi
  if mine "$q/$k"; then
    rm -rf -- "$q/$k" || r=1
  elif [ -e "$1" ] || [ -h "$1" ] || ! mv -T -- "$q/$k" "$1" 2>/dev/null; then
    printf "apvm: left %s%s in %s\n" "$v" "${1#./}" "$q" >&2
    r=1
  fi
}
drain() {
  if ! cd -P -- "$1" 2>/dev/null; then
    gone "$1" || { printf "apvm: cannot list %s\n" "$1" >&2; r=1; }
    return 1
  fi
  b=0
  e=$(pwd -P) || e=
  if [ "$e" = "$p/${1##*/}" ] && mine .; then
    if c=$(find . -mindepth 1 -maxdepth 1 2>/dev/null); then
      v=$1/
      for d in $c; do
        reap "$d"
      done
      v=
    else
      printf "apvm: cannot list %s\n" "$1" >&2
      r=1
      b=1
    fi
  fi
  cd -P -- "$p" 2>/dev/null && [ "$(pwd -P)" = "$p" ] || { printf "apvm: cannot return to %s\n" "$p" >&2; exit 1; }
  return "$b"
}
here() {
  l=$(ls -ldn .) || exit 74
  own "$l" || { printf "apvm: %s is owned by another account\n" "${p:-/}" >&2; exit 73; }
  ! loose "$l" || { printf "apvm: others can write %s, which is not sticky\n" "${p:-/}" >&2; exit 73; }
}
cd -P / || exit 70
p=
here
s=$IFS; IFS=/; set -- $t; IFS=$s
while [ "$#" -gt 0 ]; do
  c=$1
  shift
  case $c in
    "" | .) continue ;;
    ..)
      cd -P .. || exit 70
      p=$(pwd -P) || exit 70
      [ "$p" = / ] && p=
      here
      continue ;;
  esac
  if [ -h "./$c" ]; then
    l=$(ls -ldn -- "./$c") || exit 74
    own "$l" || { printf "apvm: the link %s/%s is owned by another account\n" "$p" "$c" >&2; exit 73; }
    n=$((n + 1))
    [ "$n" -le 40 ] || { printf "apvm: too many links at %s/%s\n" "$p" "$c" >&2; exit 75; }
    x=$(readlink -- "./$c" && echo /) || exit 74
    x=${x%/}
    x=${x%?}
    case $x in
      /*) cd -P / || exit 70; p= ;;
    esac
    s=$IFS; IFS=/; set -- $x "$@"; IFS=$s
  else
    cd -P -- "./$c" || exit 70
    q=$(pwd -P) || exit 70
    [ "$q" = "$p/$c" ] || { printf "apvm: moved %s\n" "$c" >&2; exit 72; }
    p=$q
    here
  fi
done
case $a in
  mktemp) exec mktemp -d "$t/apvm.XXXXXXXXXX" ;;
  sweep)
    m=$(ls -ldn .) || exit 74
    set -- $m
    if [ "$3" != 0 ] && shared "$1"; then
      printf "apvm: others may write %s, which the identity owns\n" "${p:-/}" >&2
      exit 65
    fi
    r=0
    k=0
    v=
    l=$(find "$t/" -mindepth 1 -maxdepth 1 -type d -name "apvm.[A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]" -mmin +1440) || r=1
    o=$(find "$t/" -mindepth 1 -maxdepth 1 -type d -name "apvm-q.[A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]" -mmin +1440) || r=1
    [ -n "$l$o" ] || exit "$r"
    q=$(mktemp -d "$t/apvm-q.XXXXXXXXXX") || exit 1
    for d in $l; do
      reap "$d"
    done
    for z in $o; do
      mine "$z" || continue
      drain "$z" || continue
      rmdir -- "$z" 2>/dev/null || gone "$z" || { printf "apvm: left %s\n" "$z" >&2; r=1; }
    done
    rmdir -- "$q" 2>/dev/null || { printf "apvm: left %s\n" "$q" >&2; r=1; }
    exit "$r" ;;
esac
exit 64'"#;
/// The [`GUARD`]'s exit status when it refused the temporary directory.
pub(crate) const GUARD_REFUSED: i32 = 73;
/// The [`GUARD`]'s exit status when it skipped the sweep: the identity
/// owns the temporary directory and others may write it.
pub(crate) const SWEEP_SKIPPED: i32 = 65;
/// Hexadecimal digits of a SHA-256 digest.
const SHA256_HEX_DIGITS: usize = 64;

/// The staging directory of one site run (plan §6.6):
/// `<remote_tmp_dir>/apvm.XXXXXXXXXX`, a direct child of the site's
/// temporary directory, matching `^<remote_tmp_dir>/apvm\.[A-Za-z0-9]{10}$`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StagingDir {
    /// The site's `remote_tmp_dir`.
    tmp: String,
    /// `<tmp>/<name>`.
    path: String,
}

impl StagingDir {
    /// The staging directory `name` in `remote_tmp_dir`.
    ///
    /// # Arguments
    ///
    /// * `remote_tmp_dir` - The site's `remote_tmp_dir`: absolute,
    ///   canonical, not `/`, `[A-Za-z0-9._/+-]` only
    /// * `name` - `apvm.` and 10 ASCII letters or digits
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] (`invalid staging directory`) naming the
    /// part that breaks its rule: `remote_tmp_dir`, `name` or `path`.
    pub fn new(remote_tmp_dir: &str, name: &str) -> Result<Self> {
        Self::checked(remote_tmp_dir, name).map_err(|problem| invalid("staging directory", problem))
    }

    /// The directory `mktemp -d <remote_tmp_dir>/apvm.XXXXXXXXXX` printed:
    /// `printed` must start with the literal `<remote_tmp_dir>/`, and the
    /// rest must be a staging name.
    ///
    /// # Arguments
    ///
    /// * `remote_tmp_dir` - The template's directory
    /// * `printed` - `mktemp`'s output line, without its newline
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when `printed` is not such a directory.
    pub(crate) fn from_mktemp(remote_tmp_dir: &str, printed: &str) -> Result<Self> {
        let name = printed
            .strip_prefix(remote_tmp_dir)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or_else(|| {
                invalid(
                    "staging directory",
                    Problem::new("path", format!("must be in '{remote_tmp_dir}'")),
                )
            })?;
        Self::new(remote_tmp_dir, name)
    }

    /// Check the parts and join them.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The site's `remote_tmp_dir`
    /// * `name` - The directory's name
    fn checked(tmp: &str, name: &str) -> std::result::Result<Self, Problem> {
        allowlist::remote_tmp_dir(tmp).map_err(|reason| Problem::new("remote_tmp_dir", reason))?;
        if !is_staging_name(name) {
            return Err(Problem::new(
                "name",
                format!("must be '{STAGING_PREFIX}' and {STAGING_RANDOM_CHARS} letters or digits"),
            ));
        }
        let path = format!("{tmp}/{name}");
        allowlist::remote_tmp_dir(&path).map_err(|reason| Problem::new("path", reason))?;
        Ok(Self {
            tmp: tmp.to_string(),
            path,
        })
    }

    /// The directory's absolute path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The site's `remote_tmp_dir` it is in.
    pub fn remote_tmp_dir(&self) -> &str {
        &self.tmp
    }

    /// The `index`-th package of this directory.
    ///
    /// # Arguments
    ///
    /// * `index` - The package number, from 1
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] (`invalid staged package`) when `index` is 0
    /// or the path would break the temporary directory rule (length).
    pub fn package(&self, index: u32) -> Result<StagedZip> {
        self.zip(index)
            .map_err(|problem| invalid(STAGED_SUBJECT, problem))
    }

    /// The `index`-th package, or the problem.
    ///
    /// # Arguments
    ///
    /// * `index` - The package number, from 1
    fn zip(&self, index: u32) -> std::result::Result<StagedZip, Problem> {
        if index == 0 {
            return Err(Problem::new("index", "must be at least 1"));
        }
        let path = format!("{}/package-{index}.zip", self.path);
        allowlist::remote_tmp_dir(&path).map_err(|reason| Problem::new("path", reason))?;
        Ok(StagedZip {
            dir: self.path.clone(),
            path,
            index,
        })
    }
}

/// What [`StagedZip`] errors call the value.
const STAGED_SUBJECT: &str = "staged package";

/// A plugin zip uploaded to a site's staging directory (plan §6.6):
/// `<remote_tmp_dir>/apvm.XXXXXXXXXX/package-<n>.zip`, built from those
/// parts ([`StagingDir::package`]), so the directory is always a
/// [`StagingDir`]: the only shape §6.6 lets cleanup remove. The fixed shape
/// keeps user file names out of remote commands, and the absolute path
/// ending in `.zip` makes WP-CLI install that file, never a wordpress.org
/// plugin of that name. It is the only destination of
/// [`UploadScript::tee`](super::UploadScript::tee): every part is an upload
/// value (`[A-Za-z0-9._/+-]`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StagedZip {
    /// `<remote_tmp_dir>/<name>`.
    dir: String,
    /// `<dir>/package-<index>.zip`.
    path: String,
    /// The package number, from 1.
    index: u32,
}

impl StagedZip {
    /// The `index`-th package of the staging directory `name` in
    /// `remote_tmp_dir`.
    ///
    /// # Arguments
    ///
    /// * `remote_tmp_dir` - The site's `remote_tmp_dir` (default `/tmp`):
    ///   absolute, canonical, `[A-Za-z0-9._/+-]` only
    /// * `name` - The directory's name `mktemp -d
    ///   <remote_tmp_dir>/apvm.XXXXXXXXXX` created: `apvm.` and 10 letters
    ///   or digits
    /// * `index` - The package number, from 1
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] naming the part that breaks its rule
    /// (`remote_tmp_dir`, `name`, `index`, or the joined `path`).
    pub fn new(remote_tmp_dir: &str, name: &str, index: u32) -> Result<Self> {
        StagingDir::checked(remote_tmp_dir, name)
            .and_then(|dir| dir.zip(index))
            .map_err(|problem| invalid(STAGED_SUBJECT, problem))
    }

    /// The zip's absolute path.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The staging directory, `<remote_tmp_dir>/apvm.XXXXXXXXXX`.
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// The package number, from 1.
    pub fn index(&self) -> u32 {
        self.index
    }
}

/// An [`Error::InvalidInput`] for `subject` with one problem.
///
/// # Arguments
///
/// * `subject` - What was being built
/// * `problem` - What was wrong
fn invalid(subject: &str, problem: Problem) -> Error {
    Error::InvalidInput {
        subject: subject.to_string(),
        problems: vec![problem],
    }
}

/// Whether `name` is a staging directory name: `apvm.` and 10 ASCII letters
/// or digits (`mktemp`'s `X`s).
///
/// # Arguments
///
/// * `name` - The directory's last component
fn is_staging_name(name: &str) -> bool {
    name.strip_prefix(STAGING_PREFIX).is_some_and(|random| {
        random.len() == STAGING_RANDOM_CHARS && random.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// The SHA-256 tool a server has (plan §6.6), in the probe's order of
/// preference. Each prints the digest first (`openssl` with `-r`, in
/// coreutils format).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChecksumTool {
    /// `sha256sum -- <file>` (GNU coreutils, busybox).
    Sha256sum,
    /// `shasum -a 256 -- <file>` (Perl; macOS).
    Shasum,
    /// `openssl dgst -sha256 -r <file>` (no `--`: older OpenSSL releases
    /// may not take it; the path is absolute, so never an option).
    Openssl,
}

impl ChecksumTool {
    /// The tool a program file is named after.
    ///
    /// # Arguments
    ///
    /// * `name` - The last component of the program's path
    ///
    /// # Returns
    ///
    /// The tool, or `None` for any other name.
    fn named(name: &str) -> Option<Self> {
        match name {
            "sha256sum" => Some(Self::Sha256sum),
            "shasum" => Some(Self::Shasum),
            "openssl" => Some(Self::Openssl),
            _ => None,
        }
    }

    /// The tool's name and the words before the file.
    fn argv(self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Sha256sum => ("sha256sum", &["--"]),
            Self::Shasum => ("shasum", &["-a", "256", "--"]),
            Self::Openssl => ("openssl", &["dgst", "-sha256", "-r"]),
        }
    }

    /// The tool's name, for messages.
    pub fn name(self) -> &'static str {
        self.argv().0
    }
}

/// A [`ChecksumTool`] at the absolute path the probe found (`command -v`
/// as the login user, [`HostFacts::checksum`](crate::wp::probe::HostFacts::checksum)).
/// It runs by that path (`env <path> …`), so the identity's `PATH` (a
/// sudoers `secure_path`) cannot pick another program or none: a tool that
/// then fails to run is a failed verification, never a silent size-only
/// check.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ChecksumProgram {
    /// Which tool.
    tool: ChecksumTool,
    /// Its absolute, canonical path of `[A-Za-z0-9._/+-]`.
    path: String,
}

impl ChecksumProgram {
    /// The program `found` names.
    ///
    /// # Arguments
    ///
    /// * `found` - What `command -v` printed, such as `/usr/bin/sha256sum`
    ///
    /// # Returns
    ///
    /// The program, or `None` unless `found` is an absolute canonical path
    /// of `[A-Za-z0-9._/+-]` (no `=`, no leading `-`: it follows `env`)
    /// whose last component is a tool's name.
    pub fn from_found(found: &str) -> Option<Self> {
        if !found.starts_with('/') || allowlist::wp_cli_program(found).is_err() {
            return None;
        }
        let tool = ChecksumTool::named(found.rsplit('/').next()?)?;
        Some(Self {
            tool,
            path: found.to_string(),
        })
    }

    /// Which tool it is.
    pub fn tool(&self) -> ChecksumTool {
        self.tool
    }

    /// Its absolute path.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// One command around an upload, run as the site's identity (plan §6.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StagingCommand<'a> {
    /// Remove this identity's staging directories older than 24 hours in
    /// `tmp`, once [`GUARD`] accepted `tmp`.
    Sweep {
        /// The site's `remote_tmp_dir` (an upload value, so canonical).
        tmp: &'a str,
        /// The identity's uid.
        uid: u32,
    },
    /// `mktemp -d <tmp>/apvm.XXXXXXXXXX`, once [`GUARD`] accepted `tmp`.
    MakeDir {
        /// The site's `remote_tmp_dir`.
        tmp: &'a str,
        /// The identity's uid.
        uid: u32,
    },
    /// `wc -c -- <zip>`: the uploaded file's size.
    Size(&'a StagedZip),
    /// The uploaded file's SHA-256: `env <program path> <flags> <zip>`.
    Digest(&'a ChecksumProgram, &'a StagedZip),
}

impl StagingCommand<'_> {
    /// The command as a statement run as `identity`.
    ///
    /// # Arguments
    ///
    /// * `identity` - Who runs it
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`] when `tmp` breaks the temporary directory
    /// rule (typed paths never do).
    fn statement(&self, identity: &Identity) -> Result<Statement> {
        let (program, args) = self.argv()?;
        Ok(Statement::as_identity(identity, program, args))
    }

    /// The program and its words.
    fn argv(&self) -> Result<(&'static str, Vec<Word>)> {
        Ok(match *self {
            Self::Sweep { tmp, uid } => ("env", guard_args(tmp, uid, "sweep")?),
            Self::MakeDir { tmp, uid } => ("env", guard_args(tmp, uid, "mktemp")?),
            Self::Size(zip) => ("wc", path_args(&["-c", "--"], zip.path())),
            Self::Digest(program, zip) => {
                let mut words = vec![Word::checked(program.path())];
                words.extend(path_args(program.tool.argv().1, zip.path()));
                ("env", words)
            }
        })
    }
}

/// `flags` as literal words, then `path` quoted.
///
/// # Arguments
///
/// * `flags` - Literal words
/// * `path` - A typed staging path
fn path_args(flags: &[&'static str], path: &str) -> Vec<Word> {
    let mut words: Vec<Word> = flags.iter().map(|flag| Word::lit(flag)).collect();
    words.push(Word::checked(path));
    words
}

/// `env`'s arguments for [`GUARD`]: the variables that would make `sh`
/// read code or change `cd` removed, then `sh -c '<GUARD>' sh <uid> <tmp>
/// <action>`.
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
/// * `uid` - The identity's uid
/// * `action` - `sweep` or `mktemp`
fn guard_args(tmp: &str, uid: u32, action: &'static str) -> Result<Vec<Word>> {
    let tmp = tmp_word(tmp)?;
    let mut words: Vec<Word> = ["-u", "BASH_ENV", "-u", "ENV", "-u", "CDPATH", "sh", "-c"]
        .iter()
        .map(|word| Word::lit(word))
        .collect();
    words.extend([Word::lit(GUARD), Word::lit("sh")]);
    words.extend([
        Word::checked(&uid.to_string()),
        Word::checked(tmp),
        Word::lit(action),
    ]);
    Ok(words)
}

/// `tmp`, checked by the temporary directory rule.
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
fn tmp_word(tmp: &str) -> Result<&str> {
    allowlist::remote_tmp_dir(tmp)
        .map_err(|reason| invalid("staging command", Problem::new("remote_tmp_dir", reason)))?;
    Ok(tmp)
}

/// `commands` as independent steps run as `identity`, each with its own
/// status and output.
///
/// # Arguments
///
/// * `identity` - Who runs them
/// * `first` - The first command
/// * `rest` - The commands after it
///
/// # Errors
///
/// [`Error::InvalidInput`] for a refused value.
pub(crate) fn steps(
    identity: &Identity,
    first: StagingCommand<'_>,
    rest: &[StagingCommand<'_>],
) -> Result<Steps> {
    let rest = rest
        .iter()
        .map(|command| command.statement(identity))
        .collect::<Result<Vec<_>>>()?;
    Ok(Steps::new(first.statement(identity)?, rest))
}

/// `rm -rf -- <dir>` as `identity`, as a one-statement body (a stdin
/// script of its own: cleanup runs on every path).
///
/// # Arguments
///
/// * `identity` - Who runs it
/// * `dir` - The staging directory
pub(crate) fn remove_body(identity: &Identity, dir: &StagingDir) -> Body {
    let statement = Statement::as_identity(identity, "rm", path_args(&["-rf", "--"], dir.path()));
    Body::new(statement, [])
}

/// The size `wc -c` printed: its first word, a decimal number (GNU prints
/// `N <file>`, BSD pads it with spaces first).
///
/// # Arguments
///
/// * `stdout` - Its output
///
/// # Returns
///
/// The size, or `None` when the output is not one such line.
pub(crate) fn parse_size(stdout: &[u8]) -> Option<u64> {
    let first = single_line(stdout)?.split_whitespace().next()?;
    if !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    first.parse().ok()
}

/// The SHA-256 digest a [`ChecksumTool`] printed: its first word, 64
/// hexadecimal digits, lowercased.
///
/// # Arguments
///
/// * `stdout` - Its output
///
/// # Returns
///
/// The digest, or `None` when the output is not one such line.
pub(crate) fn parse_digest(stdout: &[u8]) -> Option<String> {
    let first = single_line(stdout)?.split_whitespace().next()?;
    let hex = first.len() == SHA256_HEX_DIGITS && first.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| first.to_ascii_lowercase())
}

/// `stdout` as one line of UTF-8 text, without its final newline.
///
/// # Arguments
///
/// * `stdout` - A command's output
fn single_line(stdout: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(stdout).ok()?;
    let line = text.strip_suffix('\n').unwrap_or(text);
    (!line.contains('\n')).then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;

    /// A staging directory name as `mktemp -d` prints it.
    const NAME: &str = "apvm.Ab3dE6gH9k";

    /// The staging directory [`NAME`] in `/tmp`.
    fn dir() -> StagingDir {
        StagingDir::new("/tmp", NAME).unwrap()
    }

    /// `command`'s shell text, as `identity`.
    ///
    /// # Arguments
    ///
    /// * `command` - The command
    /// * `identity` - Who runs it
    fn render(command: StagingCommand<'_>, identity: &Identity) -> String {
        command.statement(identity).unwrap().render()
    }

    #[test]
    fn staging_dirs_are_direct_children_of_the_tmp_dir() {
        let dir = StagingDir::new("/var/tmp/x+y.z", NAME).unwrap();
        assert_eq!(dir.path(), "/var/tmp/x+y.z/apvm.Ab3dE6gH9k");
        assert_eq!(dir.remote_tmp_dir(), "/var/tmp/x+y.z");
        let zip = dir.package(2).unwrap();
        assert_eq!(zip.path(), "/var/tmp/x+y.z/apvm.Ab3dE6gH9k/package-2.zip");
        assert_eq!(zip.dir(), dir.path());
        assert_eq!(zip, StagedZip::new("/var/tmp/x+y.z", NAME, 2).unwrap());
        let error = StagingDir::new("/tmp", "apvm.short").unwrap_err();
        assert_eq!(error.code(), Code::InvalidInput);
        assert_eq!(
            error.to_string(),
            "invalid staging directory: name: must be 'apvm.' and 10 letters or digits"
        );
        let error = StagingDir::new("/tmp/a b", NAME).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("invalid staging directory: remote_tmp_dir: "),
            "{error}"
        );
        assert_eq!(
            dir.package(0).unwrap_err().to_string(),
            "invalid staged package: index: must be at least 1"
        );
        // The directory fits the length limit, its package does not.
        let deep = StagingDir::new(&format!("/{}", "a".repeat(4069)), NAME).unwrap();
        let error = deep.package(1).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("invalid staged package: path: "),
            "{error}"
        );
    }

    #[test]
    fn mktemp_output_must_be_a_staging_dir_in_the_literal_tmp_dir() {
        let made = StagingDir::from_mktemp("/var/tmp/a.b+c", "/var/tmp/a.b+c/apvm.0123456789");
        assert_eq!(made.unwrap().path(), "/var/tmp/a.b+c/apvm.0123456789");
        for printed in [
            "",
            "/var/tmp/a.b+c",
            "/var/tmp/a.b+c/",
            // A regex built from the directory would accept these: `.`
            // and `+` are literal here.
            "/var/tmp/aXb+c/apvm.0123456789",
            "/var/tmp/a.bbc/apvm.0123456789",
            "/var/tmp/a.b+c/apvm.012345678",
            "/var/tmp/a.b+c/apvm.0123456789/x",
            "/var/tmp/a.b+c/sub/apvm.0123456789",
            "/var/tmp/a.b+c/../apvm.0123456789",
            "/var/tmp/a.b+c/apvm.0123456789\n",
            "/var/tmp/a.b+c/apvm.012345678-",
            "/var/tmp/a.b+capvm.0123456789",
            " /var/tmp/a.b+c/apvm.0123456789",
        ] {
            let error = StagingDir::from_mktemp("/var/tmp/a.b+c", printed).unwrap_err();
            assert_eq!(error.code(), Code::InvalidInput, "{printed:?}");
        }
    }

    #[test]
    fn checksum_programs_are_absolute_paths_named_after_a_tool() {
        for (found, tool) in [
            ("/usr/bin/sha256sum", Some(ChecksumTool::Sha256sum)),
            ("/usr/bin/shasum", Some(ChecksumTool::Shasum)),
            ("/usr/local/ssl/bin/openssl", Some(ChecksumTool::Openssl)),
            // A bare name would run whatever the identity's PATH finds.
            ("sha256sum", None),
            ("./sha256sum", None),
            ("/usr/bin/../bin/sha256sum", None),
            ("/usr/bin/sha256sum.real", None),
            ("/usr/bin/md5sum", None),
            ("/opt/sha256sum/bin", None),
            ("/a=b/sha256sum", None),
            ("/my dir/sha256sum", None),
            ("", None),
            ("/", None),
        ] {
            let program = ChecksumProgram::from_found(found);
            assert_eq!(
                program.as_ref().map(ChecksumProgram::tool),
                tool,
                "{found:?}"
            );
            if let Some(program) = program {
                assert_eq!(program.path(), found);
            }
        }
        assert_eq!(ChecksumTool::Openssl.name(), "openssl");
    }

    /// The [`GUARD`] invocation for `tmp`, `uid` and `action`, as rendered.
    ///
    /// # Arguments
    ///
    /// * `uid` - The identity's uid
    /// * `tmp` - The temporary directory, as quoted
    /// * `action` - `sweep` or `mktemp`
    fn guarded(uid: u32, tmp: &str, action: &str) -> String {
        format!("env -u BASH_ENV -u ENV -u CDPATH sh -c {GUARD} sh '{uid}' '{tmp}' {action}")
    }

    #[test]
    fn staging_command_goldens() {
        let dir = dir();
        let zip = dir.package(1).unwrap();
        let sudo = Identity::sudo("ftpuser", Some("www-data")).unwrap();
        let program = |found: &str| ChecksumProgram::from_found(found).unwrap();
        let (sha256sum, shasum, openssl) = (
            program("/usr/bin/sha256sum"),
            program("/usr/bin/shasum"),
            program("/usr/local/bin/openssl"),
        );
        let cases = [
            (
                StagingCommand::Sweep {
                    tmp: "/var/tmp/x+y",
                    uid: 33,
                },
                guarded(33, "/var/tmp/x+y", "sweep"),
            ),
            (
                StagingCommand::MakeDir {
                    tmp: "/tmp",
                    uid: 0,
                },
                guarded(0, "/tmp", "mktemp"),
            ),
            (
                StagingCommand::Size(&zip),
                "wc -c -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'".into(),
            ),
            (
                StagingCommand::Digest(&sha256sum, &zip),
                "env '/usr/bin/sha256sum' -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'".into(),
            ),
            (
                StagingCommand::Digest(&shasum, &zip),
                "env '/usr/bin/shasum' -a 256 -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'".into(),
            ),
            (
                StagingCommand::Digest(&openssl, &zip),
                "env '/usr/local/bin/openssl' dgst -sha256 -r \
                 '/tmp/apvm.Ab3dE6gH9k/package-1.zip'"
                    .into(),
            ),
        ];
        for (command, expected) in cases {
            assert_eq!(render(command, &Identity::Login), expected);
            let prefixed = format!("sudo -n -u 'ftpuser' -g 'www-data' -- {expected}");
            assert_eq!(render(command, &sudo), prefixed);
        }
        assert_eq!(
            remove_body(&sudo, &dir).render(),
            "sudo -n -u 'ftpuser' -g 'www-data' -- rm -rf -- '/tmp/apvm.Ab3dE6gH9k' </dev/null"
        );
    }

    #[test]
    fn the_guard_is_one_constant_word_with_the_exact_name_shapes() {
        // One single-quoted word: no `'` inside.
        assert!(GUARD.starts_with('\'') && GUARD.ends_with('\''));
        assert_eq!(GUARD.matches('\'').count(), 2);
        // mktemp's template and the sweep's glob: the prefix and ten
        // random characters, each one ASCII letter or digit.
        let template = format!(
            "\"$t/{STAGING_PREFIX}{}\"",
            "X".repeat(STAGING_RANDOM_CHARS)
        );
        assert!(GUARD.contains(&format!("exec mktemp -d {template} ;;")));
        let glob = format!(
            "{STAGING_PREFIX}{}",
            "[A-Za-z0-9]".repeat(STAGING_RANDOM_CHARS)
        );
        assert!(GUARD.contains(&format!(
            "l=$(find \"$t/\" -mindepth 1 -maxdepth 1 -type d -name \"{glob}\" -mmin +1440)"
        )));
        // Only directories whose owner is exactly the uid (numeric `ls -n`,
        // never a name lookup) are removed, once moved into the sweep's
        // own quarantine; the one `rm -rf` is of the checked, moved entry.
        assert!(GUARD.contains("[ \"$3\" = \"$u\" ]\n}"));
        // The quarantine is outside the staging glob, and never removed
        // whole: only `rmdir`.
        let quarantine = format!("apvm-q.{}", "X".repeat(STAGING_RANDOM_CHARS));
        assert!(!is_staging_name(&quarantine));
        assert!(GUARD.contains(&format!("q=$(mktemp -d \"$t/{quarantine}\") || exit 1")));
        assert!(GUARD.contains(&format!(
            "-name \"apvm-q.{}\" -mmin +1440)",
            "[A-Za-z0-9]".repeat(STAGING_RANDOM_CHARS)
        )));
        assert!(GUARD.contains("if ! mv -- \"$1\" \"$q/$k\" 2>/dev/null; then"));
        assert!(GUARD.contains("if mine \"$q/$k\"; then\n    rm -rf -- \"$q/$k\" || r=1"));
        assert!(GUARD.contains("! mv -T -- \"$q/$k\" \"$1\" 2>/dev/null; then"));
        assert_eq!(GUARD.matches("rm -rf").count(), 1);
        assert!(GUARD.contains("rmdir -- \"$q\" 2>/dev/null ||"));
        assert!(GUARD.contains("rmdir -- \"$z\" 2>/dev/null ||"));
        assert!(is_staging_name(&format!(
            "{STAGING_PREFIX}{}",
            "a".repeat(STAGING_RANDOM_CHARS)
        )));
    }

    #[test]
    fn unsafe_tmp_dirs_are_refused_by_every_command() {
        for tmp in [
            "",
            "tmp",
            "/",
            "/tmp/",
            "/tmp/../x",
            "/tmp/a b",
            "/tmp/it's",
            "/tmp/$x",
        ] {
            for command in [
                StagingCommand::Sweep { tmp, uid: 0 },
                StagingCommand::MakeDir { tmp, uid: 0 },
            ] {
                let error = command.statement(&Identity::Login).unwrap_err();
                assert!(
                    error
                        .to_string()
                        .starts_with("invalid staging command: remote_tmp_dir: "),
                    "{tmp:?}: {error}"
                );
            }
        }
    }

    #[test]
    fn steps_keep_every_command() {
        let steps = steps(
            &Identity::Login,
            StagingCommand::Sweep {
                tmp: "/tmp",
                uid: 1,
            },
            &[StagingCommand::MakeDir {
                tmp: "/tmp",
                uid: 1,
            }],
        )
        .unwrap();
        assert_eq!(steps.len(), 2);
        let bad = steps_of_bad_tmp();
        assert_eq!(bad.unwrap_err().code(), Code::InvalidInput);
    }

    /// Steps whose second command has an unsafe directory.
    fn steps_of_bad_tmp() -> Result<Steps> {
        steps(
            &Identity::Login,
            StagingCommand::MakeDir {
                tmp: "/tmp",
                uid: 1,
            },
            &[StagingCommand::MakeDir {
                tmp: "/tmp/a b",
                uid: 1,
            }],
        )
    }

    #[test]
    fn sizes_are_one_decimal_first_word() {
        assert_eq!(
            parse_size(b"20000000 /tmp/x/package-1.zip\n"),
            Some(20_000_000)
        );
        assert_eq!(parse_size(b"       3 /tmp/t1\n"), Some(3));
        assert_eq!(parse_size(b"0 /x"), Some(0));
        for bad in [
            &b""[..],
            b"\n",
            b"x 3\n",
            b"-3 /x\n",
            b"+3 /x\n",
            b"3 /x\n4 /y\n",
            b"99999999999999999999999 /x\n",
            b"\xff /x\n",
        ] {
            assert_eq!(parse_size(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn digests_are_64_hex_digits_lowercased() {
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let outputs = [
            format!("{hex}  /tmp/t1\n"),
            format!("{hex} */tmp/t1\n"),
            format!("{} *x\n", hex.to_uppercase()),
            hex.to_string(),
        ];
        for output in outputs {
            assert_eq!(parse_digest(output.as_bytes()).as_deref(), Some(hex));
        }
        for bad in [
            String::new(),
            format!("{}  /x\n", &hex[1..]),
            format!("{hex}0  /x\n"),
            format!("{}g  /x\n", &hex[1..]),
            format!("SHA2-256(/x)= {hex}\n"),
            format!("{hex}  /x\n{hex}  /y\n"),
        ] {
            assert_eq!(parse_digest(bad.as_bytes()), None, "{bad:?}");
        }
    }
}

/// [`GUARD`] through a real `sh` on this machine ([`LocalShell`]), as the
/// user running the tests: which temporary directories it accepts, and the
/// sweep and `mktemp` it runs after.
///
/// [`LocalShell`]: super::local::LocalShell
#[cfg(all(test, unix))]
mod guard_tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::remote::call::call_steps;
    use crate::remote::local::LocalShell;
    use crate::remote::steps::StepOutput;
    use crate::remote::tests::{safe_tempdir, text};

    /// The uid of the user running the tests.
    fn my_uid() -> u32 {
        let out = std::process::Command::new("id").arg("-u").output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Run `command` through `sh` and return its output.
    ///
    /// # Arguments
    ///
    /// * `command` - A guarded command
    async fn run(command: StagingCommand<'_>) -> StepOutput {
        let steps = steps(&Identity::Login, command, &[]).unwrap();
        let shell = LocalShell::new("sh");
        let mut outputs = call_steps(&shell, steps, Duration::from_secs(30))
            .await
            .unwrap()
            .unwrap();
        outputs.remove(0)
    }

    /// `mktemp` in `tmp` behind the guard, as `uid`.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    /// * `uid` - The identity's uid
    async fn make(tmp: &Path, uid: u32) -> StepOutput {
        run(StagingCommand::MakeDir {
            tmp: text(tmp),
            uid,
        })
        .await
    }

    /// Set `path`'s mode.
    ///
    /// # Arguments
    ///
    /// * `path` - A file
    /// * `mode` - Its new mode
    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The names in `dir`, sorted.
    ///
    /// # Arguments
    ///
    /// * `dir` - A directory
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    /// Assert that `output` is the guard refusing with `phrase`.
    ///
    /// # Arguments
    ///
    /// * `output` - The step's output
    /// * `phrase` - What its message must say
    fn assert_refused(output: &StepOutput, phrase: &str) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status, GUARD_REFUSED, "{stderr}");
        assert!(output.stdout.is_empty(), "{:?}", output.stdout);
        assert!(output.stderr_has(phrase), "{stderr}");
    }

    #[tokio::test]
    async fn mktemp_runs_only_in_a_directory_no_other_account_can_change() {
        let root = safe_tempdir();
        let tmp = root.path().join("x.y+z");
        std::fs::create_dir(&tmp).unwrap();
        let uid = my_uid();
        // Private, and sticky even when everyone may write: accepted.
        for mode in [0o700, 0o755, 0o1777, 0o1770] {
            chmod(&tmp, mode);
            let made = make(&tmp, uid).await;
            assert!(made.success(), "{mode:o}: {:?}", made);
            let dir = StagingDir::from_mktemp(text(&tmp), made.line().unwrap()).unwrap();
            let meta = std::fs::metadata(dir.path()).unwrap();
            assert_eq!(meta.permissions().mode() & 0o7777, 0o700);
            std::fs::remove_dir(dir.path()).unwrap();
        }
        // Writable by its group or others without the sticky bit: refused,
        // and nothing is created.
        for mode in [0o777, 0o775, 0o757, 0o770] {
            chmod(&tmp, mode);
            let refused = make(&tmp, uid).await;
            assert_refused(&refused, "which is not sticky");
            assert!(names(&tmp).is_empty(), "{mode:o}");
        }
        chmod(&tmp, 0o700);
        // Run as another uid than the identity's: refused before any
        // check (directories owned by another account: the E2E test).
        let other = make(&tmp, uid.wrapping_add(1)).await;
        assert_eq!(other.status, 71, "{other:?}");
        assert!(other.stderr_has("apvm: running as uid "), "{other:?}");
        assert!(names(&tmp).is_empty());
        // A directory that does not exist is not a refusal.
        let missing = make(&root.path().join("missing"), uid).await;
        assert_eq!(missing.status, 70, "{missing:?}");
    }

    #[tokio::test]
    async fn links_are_followed_and_their_targets_checked() {
        let root = safe_tempdir();
        let safe = root.path().join("safe");
        let open = root.path().join("open");
        std::fs::create_dir(&safe).unwrap();
        std::fs::create_dir(&open).unwrap();
        chmod(&open, 0o777);
        let uid = my_uid();
        // A link to a safe directory: mktemp prints the path through it.
        let to_safe = root.path().join("to-safe");
        symlink(&safe, &to_safe).unwrap();
        let made = make(&to_safe, uid).await;
        assert!(made.success(), "{made:?}");
        let printed = made.line().unwrap();
        assert!(printed.starts_with(&format!("{}/apvm.", text(&to_safe))));
        assert_eq!(names(&safe).len(), 1);
        // A relative link into an unsafe directory is refused there.
        let to_open = root.path().join("to-open");
        symlink("open", &to_open).unwrap();
        assert_refused(&make(&to_open, uid).await, "which is not sticky");
        // `..` in a target moves to the physical parent, checked again:
        // `safe/l -> ../open` reaches the unsafe `open`, and
        // `safe/sub/l -> ../../safe` comes back to `safe`.
        symlink("../open", safe.join("l")).unwrap();
        assert_refused(&make(&safe.join("l"), uid).await, "which is not sticky");
        std::fs::create_dir(safe.join("sub")).unwrap();
        symlink("../../safe", safe.join("sub/l")).unwrap();
        let back = make(&safe.join("sub/l"), uid).await;
        assert!(back.success(), "{back:?}");
        assert_eq!(names(&safe).len(), 4, "made in safe: {:?}", names(&safe));
        // A link loop ends.
        symlink("loop-b", root.path().join("loop-a")).unwrap();
        symlink("loop-a", root.path().join("loop-b")).unwrap();
        let looped = make(&root.path().join("loop-a"), uid).await;
        assert_eq!(looped.status, 75, "{looped:?}");
        chmod(&open, 0o700);
    }

    #[tokio::test]
    async fn the_sweep_runs_only_behind_the_guard() {
        let root = safe_tempdir();
        let tmp = root.path().join("t");
        std::fs::create_dir(&tmp).unwrap();
        let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
        for name in ["apvm.OLDOLDOLD1", "apvm.NEWNEWNEW1", "apvm.OLDOLD-LD1"] {
            std::fs::create_dir(tmp.join(name)).unwrap();
        }
        for name in ["apvm.OLDOLDOLD1", "apvm.OLDOLD-LD1"] {
            let dir = std::fs::File::open(tmp.join(name)).unwrap();
            dir.set_modified(two_days_ago).unwrap();
        }
        let uid = my_uid();
        chmod(&tmp, 0o777);
        let sweep = StagingCommand::Sweep {
            tmp: text(&tmp),
            uid,
        };
        assert_refused(&run(sweep).await, "which is not sticky");
        assert_eq!(names(&tmp).len(), 3, "nothing is swept in an unsafe dir");
        // The identity's own dir that others may write, even sticky: it
        // could rename their entries there, so nothing is swept.
        for mode in [0o1777, 0o1770] {
            chmod(&tmp, mode);
            let skipped = run(sweep).await;
            assert_eq!(skipped.status, SWEEP_SKIPPED, "{mode:o}: {skipped:?}");
            assert!(skipped.stderr_has("which the identity owns"), "{skipped:?}");
            assert_eq!(names(&tmp).len(), 3, "{mode:o}");
        }
        chmod(&tmp, 0o755);
        let swept = run(sweep).await;
        assert!(swept.success(), "{swept:?}");
        // Only the old directory of the exact name shape goes, and the
        // quarantine is gone (a root-owned sticky dir and other accounts'
        // dirs: the E2E test).
        assert_eq!(names(&tmp), ["apvm.NEWNEWNEW1", "apvm.OLDOLD-LD1"]);
    }

    /// The sweep run directly by `sh`, with `shims` (shell functions that
    /// stand in for `ls`, `mv` or `find`) defined before [`GUARD`]'s text.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    /// * `shims` - Shell text defining the functions
    fn sweep_with(tmp: &Path, shims: &str) -> std::process::Output {
        let body = GUARD.trim_matches('\'');
        std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{shims}\n{body}"))
            .args(["sh", &my_uid().to_string(), text(tmp), "sweep"])
            .output()
            .unwrap()
    }

    /// A temporary directory holding old staging dirs `names`.
    ///
    /// # Arguments
    ///
    /// * `names` - Staging names
    fn with_old(names: &[&str]) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = safe_tempdir();
        let tmp = root.path().join("t");
        std::fs::create_dir(&tmp).unwrap();
        let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
        for name in names {
            std::fs::create_dir(tmp.join(name)).unwrap();
            let dir = std::fs::File::open(tmp.join(name)).unwrap();
            dir.set_modified(two_days_ago).unwrap();
        }
        (root, tmp)
    }

    /// An `ls` that reports `-ldn` lines of paths matching `pattern` as
    /// owned by uid 99999 with the identity's uid in the group column, so
    /// a comparison of the wrong field would take them for the identity's.
    ///
    /// # Arguments
    ///
    /// * `pattern` - A `case` pattern for `$*`
    fn foreign_ls(pattern: &str) -> String {
        format!(
            "ls() {{ case \"$*\" in {pattern}) command ls \"$@\" | \
             awk -v u=\"$u\" '{{ $3 = 99999; $4 = u; print }}' ;; \
             *) command ls \"$@\" ;; esac; }}"
        )
    }

    /// Whether this machine's `mv` has `-T` (GNU, busybox; not BSD).
    fn mv_has_t() -> bool {
        let root = safe_tempdir();
        let (from, to) = (root.path().join("a"), root.path().join("b"));
        std::fs::create_dir(&from).unwrap();
        std::process::Command::new("mv")
            .arg("-T")
            .args([&from, &to])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    }

    /// Whether `perl` runs here (it stands in for `mv -T` where `mv` has
    /// no `-T`).
    fn has_perl() -> bool {
        std::process::Command::new("perl")
            .args(["-e", "1"])
            .status()
            .is_ok_and(|status| status.success())
    }

    /// A `mv` that runs `then` (shell text) right after it moved a path
    /// holding `marker` into a quarantine, or, with `before_back`, right
    /// before it moves one back out.
    ///
    /// # Arguments
    ///
    /// * `marker` - Part of the staging dir's name
    /// * `then` - What to do
    /// * `before_back` - Act before the move back instead of after the
    ///   move in
    fn racing_mv(marker: &str, then: &str, before_back: bool) -> String {
        if before_back {
            format!(
                "mv() {{ case \"$*\" in *apvm-q.*{marker}*) {then} ;; esac; command mv \"$@\"; }}"
            )
        } else {
            format!(
                "mv() {{ command mv \"$@\" || return; \
                 case \"$*\" in *{marker}*apvm-q.*) {then} ;; esac; }}"
            )
        }
    }

    /// The quarantines (`apvm-q.*`) in `tmp`.
    ///
    /// # Arguments
    ///
    /// * `tmp` - The temporary directory
    fn quarantines(tmp: &Path) -> Vec<String> {
        names(tmp)
            .into_iter()
            .filter(|name| name.starts_with("apvm-q."))
            .collect()
    }

    /// Set `path`'s modification time to two days ago.
    ///
    /// # Arguments
    ///
    /// * `path` - A directory
    fn age(path: &Path) {
        let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
        std::fs::File::open(path)
            .unwrap()
            .set_modified(two_days_ago)
            .unwrap();
    }

    #[test]
    fn the_sweep_removes_only_what_it_checked_after_moving_it() {
        // Another account's before the move: never moved.
        let (_root, tmp) = with_old(&["apvm.FOREIGN001", "apvm.OURSOURS01"]);
        let out = sweep_with(&tmp, &foreign_ls("*FOREIGN*"));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(names(&tmp), ["apvm.FOREIGN001"]);
        // Another account's once moved: back under its name with `mv -T`
        // (BSD `mv` has no `-T`: it stays in the quarantine, with a message).
        let (_root, tmp) = with_old(&["apvm.SWAPPED001"]);
        let out = sweep_with(&tmp, &foreign_ls("*/apvm-q.*/[0-9]*"));
        if mv_has_t() {
            assert!(out.status.success(), "{out:?}");
            assert_eq!(names(&tmp), ["apvm.SWAPPED001"]);
        } else {
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            assert_eq!(quarantines(&tmp).len(), 1);
        }
    }

    #[test]
    fn a_name_taken_again_keeps_the_moved_entry_in_the_quarantine() {
        // Taken by a directory right after the move in.
        let (_root, tmp) = with_old(&["apvm.SWAPPED001"]);
        let name = text(&tmp).to_string() + "/apvm.SWAPPED001";
        let shims = format!(
            "{}\n{}",
            foreign_ls("*/apvm-q.*/[0-9]*"),
            racing_mv("SWAPPED", &format!("mkdir -p '{name}/theirs'"), false)
        );
        let out = sweep_with(&tmp, &shims);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: left {name} in ")),
            "{stderr}"
        );
        assert_eq!(names(Path::new(&name)), ["theirs"]);
        let kept = quarantines(&tmp);
        assert_eq!(kept.len(), 1, "the quarantine stays, never removed whole");
        assert_eq!(names(&tmp.join(&kept[0])), ["1"]);
        // Taken by a link right before the move back: `mv -T` never moves
        // into the link's target (BSD `mv` refuses `-T` itself).
        let (root, tmp) = with_old(&["apvm.SWAPPED001"]);
        let victim = root.path().join("victim");
        std::fs::create_dir(&victim).unwrap();
        std::fs::write(victim.join("keep"), "x").unwrap();
        let name = text(&tmp).to_string() + "/apvm.SWAPPED001";
        let link = format!("ln -s '{}' '{name}'", text(&victim));
        let shims = format!(
            "{}\n{}",
            foreign_ls("*/apvm-q.*/[0-9]*"),
            racing_mv("", &link, true)
        );
        let out = sweep_with(&tmp, &shims);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("apvm: left "), "{stderr}");
        assert_eq!(names(&victim), ["keep"], "the link's target is untouched");
        let meta = std::fs::symlink_metadata(&name).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(quarantines(&tmp).len(), 1);
    }

    #[test]
    fn old_quarantines_are_emptied_entry_by_entry_never_removed_whole() {
        let (_root, tmp) = with_old(&[]);
        let old = tmp.join("apvm-q.OLDQUARAN1");
        for child in ["1", "2"] {
            std::fs::create_dir_all(old.join(child).join("x")).unwrap();
        }
        age(&old);
        // A child another account owns stays, and so does its quarantine
        // (children are named relative to the entered quarantine).
        let out = sweep_with(&tmp, &foreign_ls("*' ./2'"));
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: left {}", text(&old))),
            "{stderr}"
        );
        assert_eq!(names(&old), ["2"]);
        assert_eq!(quarantines(&tmp), ["apvm-q.OLDQUARAN1"], "no new one left");
        // Once its children are the identity's, it goes; never nested.
        age(&old);
        let out = sweep_with(&tmp, "");
        assert!(out.status.success(), "{out:?}");
        assert!(names(&tmp).is_empty(), "{:?}", names(&tmp));
    }

    #[test]
    fn a_quarantine_that_cannot_be_removed_is_a_failure() {
        let (_root, tmp) = with_old(&["apvm.OURSOURS01"]);
        let out = sweep_with(&tmp, "rmdir() { return 1; }");
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("apvm: left "), "{stderr}");
        assert_eq!(quarantines(&tmp).len(), 1);
        assert!(!names(&tmp).contains(&"apvm.OURSOURS01".to_string()));
    }

    #[test]
    fn raced_and_vanished_entries_are_no_failure() {
        // `find` lists a directory that is gone by the time it is read.
        let (_root, tmp) = with_old(&["apvm.OURSOURS01"]);
        let gone = "find() { command find \"$@\"; printf \"%s\\n\" \"$t/apvm.GONEGONE01\"; }";
        let out = sweep_with(&tmp, gone);
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert!(names(&tmp).is_empty());
        // Another account takes the name between the check and the move:
        // the move fails, the name is no longer the identity's, so it is
        // left alone without a warning.
        let (root, tmp) = with_old(&["apvm.RACERACE01"]);
        let marker = text(root.path()).to_string() + "/raced";
        let shims = format!(
            "mv() {{ case \"$*\" in *RACERACE*) : >'{marker}'; return 1 ;; esac; command mv \"$@\"; }}\n\
             ls() {{ if [ -e '{marker}' ]; then command ls \"$@\" | \
             awk '{{ $3 = 99999; print }}'; else command ls \"$@\"; fi; }}"
        );
        let out = sweep_with(&tmp, &shims);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(names(&tmp), ["apvm.RACERACE01"]);
        // A move that fails while the directory is still the identity's is
        // a failure (a warning for the caller), the quarantine removed.
        let (_root, tmp) = with_old(&["apvm.STUCKSTU01"]);
        let stuck = "mv() { case \"$*\" in *STUCK*) return 1 ;; esac; command mv \"$@\"; }";
        let out = sweep_with(&tmp, stuck);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("apvm: cannot move "));
        assert_eq!(names(&tmp), ["apvm.STUCKSTU01"]);
    }

    #[test]
    fn old_quarantines_another_sweep_removed_are_no_failure() {
        // Each shim stands for an overlapping sweep in the same `tmp` that
        // removes the old quarantine `apvm-q.OLDQUARAN1` at one point of
        // this one: before it is entered (`cd` fails), or after its
        // children are listed from inside it (`rmdir` fails). Neither is
        // reported as left. Each leaves `fired` next to `tmp` to prove it ran.
        let removed_before = "cd() { case \"$*\" in *apvm-q.OLDQ*) command rmdir \"$3\" && \
             : >\"${t%/*}/fired\" ;; esac; command cd \"$@\"; }";
        let removed_after = "find() { command find \"$@\" || return; \
             case \"$1\" in .) command rmdir \"$(pwd -P)\" && : >\"${t%/*}/fired\" ;; esac; }";
        for shim in [removed_before, removed_after] {
            let (root, tmp) = with_old(&[]);
            let old = tmp.join("apvm-q.OLDQUARAN1");
            std::fs::create_dir(&old).unwrap();
            age(&old);
            let out = sweep_with(&tmp, shim);
            assert!(out.status.success(), "{shim}: {out:?}");
            assert!(out.stderr.is_empty(), "{shim}: {out:?}");
            assert!(names(&tmp).is_empty(), "{shim}: {:?}", names(&tmp));
            assert!(root.path().join("fired").exists(), "{shim}: never ran");
        }
        // One that is still there when `find` fails stays a failure.
        let (_root, tmp) = with_old(&[]);
        let old = tmp.join("apvm-q.OLDQUARAN1");
        std::fs::create_dir(&old).unwrap();
        age(&old);
        let broken = "find() { case \"$1\" in .) return 1 ;; esac; command find \"$@\"; }";
        let out = sweep_with(&tmp, broken);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: cannot list {}", text(&old))),
            "{stderr}"
        );
        assert_eq!(quarantines(&tmp), ["apvm-q.OLDQUARAN1"]);
    }

    #[test]
    fn an_old_quarantine_swapped_for_a_link_is_never_followed() {
        // Right after the ownership check, another account puts a link to a
        // directory of identity-owned entries (`wp-content/plugins`) in
        // place of the old quarantine, as it can in a sticky `/tmp` once an
        // overlapping sweep removed it. The shim makes that swap
        // deterministic: it runs in `ls` right after the check's listing.
        let (root, tmp) = with_old(&[]);
        let old = tmp.join("apvm-q.OLDQUARAN1");
        std::fs::create_dir(&old).unwrap();
        age(&old);
        let victim = root.path().join("victim");
        std::fs::create_dir_all(victim.join("precious")).unwrap();
        let swap = format!(
            "ls() {{ command ls \"$@\" || return; case \"$*\" in *apvm-q.OLDQUARAN1) \
             [ -h '{old}' ] || {{ command rmdir '{old}' && command ln -s '{victim}' '{old}'; }} ;; \
             esac; }}",
            old = text(&old),
            victim = text(&victim),
        );
        let out = sweep_with(&tmp, &swap);
        assert_eq!(
            names(&victim),
            ["precious"],
            "the link's target is untouched"
        );
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: left {}", text(&old))),
            "{stderr}"
        );
        let meta = std::fs::symlink_metadata(&old).unwrap();
        assert!(meta.file_type().is_symlink(), "the link stays");
        assert_eq!(quarantines(&tmp), ["apvm-q.OLDQUARAN1"], "no new one left");
        // Swapped for another account's directory instead: entered, but
        // its owner is checked again from inside, so its entries stay.
        let (_root, tmp) = with_old(&[]);
        let old = tmp.join("apvm-q.OLDQUARAN1");
        std::fs::create_dir_all(old.join("1")).unwrap();
        age(&old);
        let foreign_inside = "ls() { case \"$*:$(pwd -P)\" in *' .:'*/apvm-q.OLDQUARAN1) \
             command ls \"$@\" | awk '{ $3 = 99999; print }' ;; *) command ls \"$@\" ;; esac; }";
        let out = sweep_with(&tmp, foreign_inside);
        assert_eq!(names(&old), ["1"], "its entries stay");
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: left {}", text(&old))),
            "{stderr}"
        );
        assert_eq!(quarantines(&tmp), ["apvm-q.OLDQUARAN1"], "no new one left");
    }

    #[test]
    fn a_name_taken_again_by_an_empty_dir_is_never_replaced() {
        // Another account's entry was moved in, then the name is taken by
        // an empty directory, which `rename(2)` (GNU or busybox `mv -T`)
        // would silently replace. Where `mv` has no `-T` (BSD), `mv -T` is
        // emulated as the bare `rename(2)` GNU makes (with `perl`), so the
        // test proves the existence check before the move back on every
        // platform. With neither, a missing `perl` would look like a refused
        // move back and prove nothing, so the test fails instead.
        let (_root, tmp) = with_old(&["apvm.SWAPPED001"]);
        let name = text(&tmp).to_string() + "/apvm.SWAPPED001";
        let rename = if mv_has_t() {
            "command mv \"$@\""
        } else {
            assert!(
                has_perl(),
                "neither `mv -T` nor `perl` here: cannot emulate `rename(2)`"
            );
            "shift 2; perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' -- \"$@\""
        };
        let shims = format!(
            "{}\nmv() {{ if [ \"$1\" = -T ]; then {rename}; return; fi; command mv \"$@\" || return; \
             case \"$*\" in *SWAPPED*apvm-q.*) mkdir '{name}' ;; esac; }}",
            foreign_ls("*/apvm-q.*/[0-9]*"),
        );
        let out = sweep_with(&tmp, &shims);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&format!("apvm: left {name} in ")),
            "{stderr}"
        );
        assert!(names(Path::new(&name)).is_empty(), "the new dir is kept");
        let kept = quarantines(&tmp);
        assert_eq!(kept.len(), 1);
        assert_eq!(names(&tmp.join(&kept[0])), ["1"], "the moved entry stays");
    }
}
