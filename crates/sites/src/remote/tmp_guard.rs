//! The check of a site's temporary directory (plan §6.6 "Safe tmp dir",
//! P8.1 audit), shared by every script that creates or removes entries
//! there: staging ([`super::staging`]) and the site lock ([`super::lock`]).
//!
//! [`tmp_guard_walk!`] is the constant `sh` text of the check; a script is
//! a prologue that names its positional parameters, the walk, then its own
//! actions, all one single-quoted word (`concat!`), run as the identity by
//! [`words`]: `env -u BASH_ENV -u ENV -u CDPATH sh -c '<script>' sh <uid>
//! <tmp> <action> [<more>…]`. Data reach it only as positional parameters
//! (§10); the walk overwrites them (`set --`), so a prologue copies every
//! parameter it needs into a variable first.
//!
//! What the walk does: it first refuses to run as another uid than the
//! identity's (`$1` against `id -u`: exit 71). Root and the identity are
//! one trust domain: anything running as the identity can already write
//! the staging directory, the lock and the plugin files, so only other
//! accounts are kept out. One `sh` process enters the site's
//! `remote_tmp_dir` one component at a time from `/` (`cd -P`, the same
//! queue as the probe's walk, [`super::inspect`]), and refuses (exit
//! [`GUARD_REFUSED`]) any directory it enters that is owned by neither
//! root nor the identity, or that its group or others may write without
//! the sticky bit; a symbolic link must be owned by root or the identity
//! (its directory passed the same check), and its target's components are
//! checked the same way. Modes and owners are read with `ls -ldn` (POSIX;
//! GNU, busybox and BSD agree on the first and third fields). A component
//! that lands elsewhere than its name says: exit 72; more than 40 links:
//! 75; one that cannot be entered: 70; `id`, `ls` or `readlink` failing:
//! 74. Mode bits only: POSIX/NFSv4 or macOS (`chmod +a`) ACLs that let
//! others write are not seen (§10).
//!
//! After the walk the script's actions run with the temporary directory
//! as the working directory (`$p`: its physical path), the variables `u`
//! (the uid), `t` (`remote_tmp_dir` as given) and `a` (the action), and
//! the functions `own LS_LINE` (owned by root or the uid), `loose
//! LS_LINE` (group- or other-writable, not sticky), `mine PATH` (a
//! directory owned by exactly the uid, never through a link) and `here`
//! (the check of `.`).

use super::quote::Word;

/// The constant `sh` text of the temporary directory's check (the
/// module's description); ends with the working directory in it.
macro_rules! tmp_guard_walk {
    () => {
        r#"i=$(id -u) || exit 74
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
"#
    };
}
pub(crate) use tmp_guard_walk;

/// The walk's exit status when it refused the temporary directory.
pub(crate) const GUARD_REFUSED: i32 = 73;

/// `env`'s arguments for a guarded `script`: the variables that would make
/// `sh` read code or change `cd` removed, then `sh -c '<script>' sh <uid>
/// <tmp> <action> <more>…`.
///
/// # Arguments
///
/// * `script` - The script, one single-quoted constant word
/// * `uid` - The identity's uid
/// * `tmp` - The site's `remote_tmp_dir`, already checked by the caller
///   ([`crate::allowlist::remote_tmp_dir`])
/// * `action` - The script's action
/// * `more` - Its further parameters, quoted
pub(crate) fn words(
    script: &'static str,
    uid: u32,
    tmp: &str,
    action: &'static str,
    more: Vec<Word>,
) -> Vec<Word> {
    let mut words: Vec<Word> = ["-u", "BASH_ENV", "-u", "ENV", "-u", "CDPATH", "sh", "-c"]
        .iter()
        .map(|word| Word::lit(word))
        .collect();
    words.extend([Word::lit(script), Word::lit("sh")]);
    words.extend([
        Word::checked(&uid.to_string()),
        Word::checked(tmp),
        Word::lit(action),
    ]);
    words.extend(more);
    words
}
