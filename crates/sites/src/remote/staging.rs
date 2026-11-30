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
//!   as the site's identity: the stale sweep, `mktemp -d`, `wc -c`, the
//!   SHA-256 tool; [`remove_body`] is cleanup's `rm -rf`. Their outputs are
//!   read by the parsers here.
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
/// `mktemp`'s template name: the prefix and one `X` per random character.
const MKTEMP_NAME: &str = "apvm.XXXXXXXXXX";
/// The stale sweep's `find -name` glob, as a quoted shell word: the prefix,
/// then exactly [`STAGING_RANDOM_CHARS`] ASCII letters or digits (`LC_ALL=C`
/// keeps the ranges ASCII).
const STALE_NAME_GLOB: &str = "'apvm.[A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]\
                               [A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]'";
/// `find -mmin` for "older than 24 hours" (plan §6.6: left by killed runs).
const STALE_AGE_MINUTES: &str = "+1440";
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
    /// The tool `found` names: the last component of what `command -v`
    /// printed for one of the probe's checksum tools
    /// ([`HostFacts::checksum`](crate::wp::probe::HostFacts::checksum)).
    ///
    /// # Arguments
    ///
    /// * `found` - A path such as `/usr/bin/sha256sum`, or a bare name
    ///
    /// # Returns
    ///
    /// The tool, or `None` for any other program.
    pub fn from_found(found: &str) -> Option<Self> {
        match found.rsplit('/').next() {
            Some("sha256sum") => Some(Self::Sha256sum),
            Some("shasum") => Some(Self::Shasum),
            Some("openssl") => Some(Self::Openssl),
            _ => None,
        }
    }

    /// The program and the words before the file.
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

/// One command around an upload, run as the site's identity (plan §6.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StagingCommand<'a> {
    /// Remove this identity's staging directories older than 24 hours in
    /// `tmp`: `find <tmp>/ -mindepth 1 -maxdepth 1 -type d -name
    /// 'apvm.<10 × [A-Za-z0-9]>' -uid <uid> -mmin +1440 -exec rm -rf --
    /// '{}' +`. The trailing `/` makes `find` enter a `tmp` that is a
    /// symbolic link (`/tmp -> /private/tmp`); `-type d` never matches a
    /// link, and `find` does not follow any below the start.
    Sweep {
        /// The site's `remote_tmp_dir` (an upload value, so canonical).
        tmp: &'a str,
        /// The identity's uid.
        uid: u32,
    },
    /// `mktemp -d <tmp>/apvm.XXXXXXXXXX`: a new `0700` directory owned by
    /// the identity.
    MakeDir {
        /// The site's `remote_tmp_dir`.
        tmp: &'a str,
    },
    /// `wc -c -- <zip>`: the uploaded file's size.
    Size(&'a StagedZip),
    /// The uploaded file's SHA-256 with `tool`.
    Digest(ChecksumTool, &'a StagedZip),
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
            Self::Sweep { tmp, uid } => ("find", sweep_args(tmp, uid)?),
            Self::MakeDir { tmp } => {
                let template = format!("{}/{MKTEMP_NAME}", tmp_word(tmp)?);
                ("mktemp", vec![Word::lit("-d"), Word::checked(&template)])
            }
            Self::Size(zip) => ("wc", path_args(&["-c", "--"], zip.path())),
            Self::Digest(tool, zip) => {
                let (program, flags) = tool.argv();
                (program, path_args(flags, zip.path()))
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

/// The sweep's `find` arguments ([`StagingCommand::Sweep`]).
///
/// # Arguments
///
/// * `tmp` - The site's `remote_tmp_dir`
/// * `uid` - The identity's uid
fn sweep_args(tmp: &str, uid: u32) -> Result<Vec<Word>> {
    let start = format!("{}/", tmp_word(tmp)?);
    let mut words = vec![Word::checked(&start)];
    for word in ["-mindepth", "1", "-maxdepth", "1", "-type", "d", "-name"] {
        words.push(Word::lit(word));
    }
    words.push(Word::lit(STALE_NAME_GLOB));
    // A plain number: `-uid +N` would mean "greater than N".
    words.extend([Word::lit("-uid"), Word::checked(&uid.to_string())]);
    for word in [
        "-mmin",
        STALE_AGE_MINUTES,
        "-exec",
        "rm",
        "-rf",
        "--",
        "'{}'",
        "+",
    ] {
        words.push(Word::lit(word));
    }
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
    fn checksum_tools_are_chosen_by_name() {
        for (found, tool) in [
            ("/usr/bin/sha256sum", Some(ChecksumTool::Sha256sum)),
            ("sha256sum", Some(ChecksumTool::Sha256sum)),
            ("/usr/bin/shasum", Some(ChecksumTool::Shasum)),
            ("/usr/local/ssl/bin/openssl", Some(ChecksumTool::Openssl)),
            ("/usr/bin/sha256sum.real", None),
            ("/usr/bin/md5sum", None),
            ("/opt/sha256sum/bin", None),
            ("", None),
            ("/", None),
        ] {
            assert_eq!(ChecksumTool::from_found(found), tool, "{found:?}");
        }
        assert_eq!(ChecksumTool::Openssl.name(), "openssl");
    }

    #[test]
    fn staging_command_goldens() {
        let dir = dir();
        let zip = dir.package(1).unwrap();
        let sudo = Identity::sudo("ftpuser", Some("www-data")).unwrap();
        let cases = [
            (
                StagingCommand::Sweep {
                    tmp: "/var/tmp/x+y",
                    uid: 33,
                },
                "find '/var/tmp/x+y/' -mindepth 1 -maxdepth 1 -type d -name \
                 'apvm.[A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]\
                 [A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9][A-Za-z0-9]' -uid '33' \
                 -mmin +1440 -exec rm -rf -- '{}' +",
            ),
            (
                StagingCommand::MakeDir { tmp: "/tmp" },
                "mktemp -d '/tmp/apvm.XXXXXXXXXX'",
            ),
            (
                StagingCommand::Size(&zip),
                "wc -c -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'",
            ),
            (
                StagingCommand::Digest(ChecksumTool::Sha256sum, &zip),
                "sha256sum -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'",
            ),
            (
                StagingCommand::Digest(ChecksumTool::Shasum, &zip),
                "shasum -a 256 -- '/tmp/apvm.Ab3dE6gH9k/package-1.zip'",
            ),
            (
                StagingCommand::Digest(ChecksumTool::Openssl, &zip),
                "openssl dgst -sha256 -r '/tmp/apvm.Ab3dE6gH9k/package-1.zip'",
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
    fn the_stale_glob_is_the_exact_name_shape() {
        // Ten bracket expressions, each one ASCII letter or digit.
        let glob = STALE_NAME_GLOB.trim_matches('\'');
        let random = glob.strip_prefix(STAGING_PREFIX).unwrap();
        assert_eq!(random, "[A-Za-z0-9]".repeat(STAGING_RANDOM_CHARS));
        assert_eq!(
            MKTEMP_NAME.len(),
            STAGING_PREFIX.len() + STAGING_RANDOM_CHARS
        );
        assert!(is_staging_name(&MKTEMP_NAME.replace('X', "a")));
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
                StagingCommand::MakeDir { tmp },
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
            &[StagingCommand::MakeDir { tmp: "/tmp" }],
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
            StagingCommand::MakeDir { tmp: "/tmp" },
            &[StagingCommand::MakeDir { tmp: "/tmp/a b" }],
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
