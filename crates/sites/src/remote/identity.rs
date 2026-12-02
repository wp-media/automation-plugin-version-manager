//! Who runs a remote command: the identity prefixes, the closed set of
//! commands that run as root (plan §6.1 item 4, §6.2, §6.8), the identity
//! table that picks a site's prefix ([`plan_identity`]), and the
//! classification of sudo's refusals ([`SudoRefusal`]).
//!
//! No shell parses data under `sudo` or `runuser`: the prefixes are
//! followed by a fixed program (`env` for WP-CLI, `tee` for uploads, `stat`
//! for root). The one shell is the probe's directory walk
//! (`env -u BASH_ENV -u ENV -u CDPATH sh -c '<constant>' sh <params…>`,
//! [`inspect`](super::inspect)): constant code, data only as positional
//! parameters, like a constant `wp eval` snippet. It runs as root only when
//! the site's `allow_root` makes root the identity (whose sudo rule is
//! then `(root) NOPASSWD: ALL` anyway), never through [`RootCommand`].

mod decision;
pub(crate) mod sudo;

use super::invalid;
use super::quote::Word;
use super::statement::Statement;
use crate::allowlist;
use crate::error::Result;

pub use decision::{
    Account, Candidate, Creation, DirOwnership, IdentityFacts, IdentityPlan, IdentityRefusal,
    LoginAccount, NamedRole, Reference, RootRole, SwitchTools, plan_identity,
};
pub use sudo::{SudoRefusal, SudoRefusalKind};

/// A Unix user or group name that may appear in a remote command:
/// `[A-Za-z0-9._-]`, no leading `-`, at most 64 characters, not made only
/// of digits (tools read those as ids, so `0` would mean root), and not
/// `.` or `..` (plan §7). Names read from a server (`stat %U %G`) must pass
/// this before they reach a command, since names like `a b` or `x'y` exist.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AccountName(String);

impl AccountName {
    /// Check and wrap a user or group name.
    ///
    /// # Arguments
    ///
    /// * `name` - The name
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`](crate::Error::InvalidInput) naming the rule
    /// it breaks.
    pub fn new(name: &str) -> Result<Self> {
        allowlist::user(name).map_err(|reason| invalid("account name", "name", reason))?;
        Ok(Self(name.to_string()))
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Who a command runs as on the server (plan §6.2). Deciding which one a
/// site needs (by owner and group ids, never by name) is the probe's job;
/// this type only renders the chosen prefix.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Identity {
    /// The SSH login user itself: no prefix.
    Login,
    /// `sudo -n -u <user> [-g <group>] --`: another user, with that primary
    /// group when given. `-n` never prompts for a password.
    Sudo {
        /// The target user.
        user: AccountName,
        /// The primary group, when the site's group differs from the
        /// user's own (sudo allows any group the user belongs to).
        group: Option<AccountName>,
    },
    /// `runuser -u <user> -g <group> --`: for a root login without sudo.
    Runuser {
        /// The target user.
        user: AccountName,
        /// The primary group.
        group: AccountName,
    },
}

impl Identity {
    /// `sudo -n -u <user> [-g <group>] --`.
    ///
    /// # Arguments
    ///
    /// * `user` - The target user
    /// * `group` - The primary group, if any
    ///
    /// # Errors
    ///
    /// `invalid_input` when a name breaks the [`AccountName`] rule.
    pub fn sudo(user: &str, group: Option<&str>) -> Result<Self> {
        Ok(Self::Sudo {
            user: AccountName::new(user)?,
            group: group.map(AccountName::new).transpose()?,
        })
    }

    /// `runuser -u <user> -g <group> --`.
    ///
    /// # Arguments
    ///
    /// * `user` - The target user
    /// * `group` - The primary group
    ///
    /// # Errors
    ///
    /// `invalid_input` when a name breaks the [`AccountName`] rule.
    pub fn runuser(user: &str, group: &str) -> Result<Self> {
        Ok(Self::Runuser {
            user: AccountName::new(user)?,
            group: AccountName::new(group)?,
        })
    }

    /// How it switches users, as front ends name it: `login`, `sudo` or
    /// `runuser`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Sudo { .. } => "sudo",
            Self::Runuser { .. } => "runuser",
        }
    }

    /// The prefix words, ending with `--` (none for [`Identity::Login`]).
    pub(crate) fn prefix(&self) -> Vec<Word> {
        match self {
            Self::Login => Vec::new(),
            Self::Sudo { user, group } => switch_words(&["sudo", "-n"], user, group.as_ref()),
            Self::Runuser { user, group } => switch_words(&["runuser"], user, Some(group)),
        }
    }
}

impl std::fmt::Display for Identity {
    /// As shown to people: `the login user`, or the prefix without the
    /// flags that never change (`sudo -u www-data -g www-data`).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Login => f.write_str("the login user"),
            Self::Sudo { user, group } => {
                write!(f, "sudo -u {}", user.as_str())?;
                group
                    .as_ref()
                    .map_or(Ok(()), |group| write!(f, " -g {}", group.as_str()))
            }
            Self::Runuser { user, group } => {
                write!(f, "runuser -u {} -g {}", user.as_str(), group.as_str())
            }
        }
    }
}

/// `<program…> -u <user> [-g <group>] --`.
///
/// # Arguments
///
/// * `program` - The literal program and its fixed options
/// * `user` - The target user
/// * `group` - The primary group, if any
fn switch_words(
    program: &[&'static str],
    user: &AccountName,
    group: Option<&AccountName>,
) -> Vec<Word> {
    let mut words: Vec<Word> = program.iter().map(|text| Word::lit(text)).collect();
    words.extend([Word::lit("-u"), Word::checked(user.as_str())]);
    if let Some(group) = group {
        words.extend([Word::lit("-g"), Word::checked(group.as_str())]);
    }
    words.push(Word::lit("--"));
    words
}

/// How a [`RootCommand`] gets root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RootAccess {
    /// `sudo -n -u root --`: the login user's password-less sudo rule for
    /// that one program (plan §6.2 documents the sudoers lines). `-u root`
    /// is explicit because a sudoers `runas_default` changes who a bare
    /// `sudo` runs as.
    Sudo,
    /// The SSH login is root already: no prefix.
    RootLogin,
}

impl RootAccess {
    /// The prefix words (none for [`RootAccess::RootLogin`]).
    pub(crate) fn prefix(self) -> Vec<Word> {
        match self {
            Self::Sudo => ["sudo", "-n", "-u", "root", "--"].map(Word::lit).to_vec(),
            Self::RootLogin => Vec::new(),
        }
    }
}

/// A numeric owner: user id and group id. Commands only ever get numeric
/// ids, written `+<id>` so that GNU tools never read them as names: a name
/// cannot resolve to another account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OwnerIds {
    /// The user id.
    pub uid: u32,
    /// The group id.
    pub gid: u32,
}

/// An entry directly inside a plugins directory: a plugin folder
/// (`<plugins_dir>/<slug>`) or a single-file plugin (`hello.php`). It is
/// never the plugins directory itself, a deeper path, or `/`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PluginEntry {
    /// `<plugins_dir>/<name>`.
    path: String,
}

impl PluginEntry {
    /// Check and join a plugins directory and an entry name.
    ///
    /// # Arguments
    ///
    /// * `plugins_dir` - The plugins directory: absolute and canonical (the
    ///   site path rule, plan §7)
    /// * `name` - The entry: a plugin slug or file name,
    ///   `^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$`
    ///
    /// # Errors
    ///
    /// `invalid_input` naming the value and the rule it breaks.
    pub fn new(plugins_dir: &str, name: &str) -> Result<Self> {
        let subject = "plugin entry";
        allowlist::remote_path(plugins_dir)
            .map_err(|reason| invalid(subject, "plugins_dir", reason))?;
        allowlist::slug(name).map_err(|reason| invalid(subject, "name", reason))?;
        let path = format!("{plugins_dir}/{name}");
        allowlist::remote_path(&path).map_err(|reason| invalid(subject, "path", reason))?;
        Ok(Self { path })
    }

    /// The entry's absolute path.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// A command that runs as root: a closed set (plan §6.1 item 4, §10). The
/// only privileged need is reading a directory the login user cannot
/// reach. Root never changes anything: no `chown` (an ownership repair as
/// root is racy against the site's own code, §6.8), no deletion, no shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootCommand(RootKind);

/// The `stat` format of [`RootCommand::stat_ownership`]: one field per
/// line, names last. The newlines are literal (GNU `-c` and busybox `-c`
/// both keep them; neither has `-L` here, so a symbolic link is described,
/// never followed).
const OWNERSHIP_FORMAT: &str = "'%u\n%g\n%a\n%F\n%U\n%G'";

/// The commands [`RootCommand`] can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RootKind {
    /// `stat -c '<OWNERSHIP_FORMAT>' -- <dir>`.
    StatOwnership(String),
}

impl RootCommand {
    /// `stat -c '%u⏎%g⏎%a⏎%F⏎%U⏎%G' -- <dir>` (⏎ = a newline): owner and
    /// group of a directory the login user cannot reach (the probe's
    /// fallback, §6.2). GNU and busybox `stat` print exactly six lines:
    ///
    /// 1. the owner's uid and 2. the group's gid, in decimal;
    /// 3. the mode in octal, without a leading zero (`2775`, `755`;
    ///    [`FileMode::from_octal`](super::FileMode::from_octal) reads it);
    /// 4. the file type: the caller must require `directory` (a symbolic
    ///    link prints `symbolic link` and is described, never followed);
    /// 5. the owner's and 6. the group's name, or `UNKNOWN` when the id has
    ///    none. Names may hold spaces; they come last so they cannot shift
    ///    the other fields. Identity decisions use the ids; a name is only
    ///    used after it passes [`AccountName::new`], and `UNKNOWN` means "no
    ///    name".
    ///
    /// Anything else (more or fewer lines, a non-numeric id) must be
    /// treated as a failed probe.
    ///
    /// # Arguments
    ///
    /// * `dir` - An absolute, canonical directory (the site path rule)
    ///
    /// # Errors
    ///
    /// `invalid_input` when `dir` breaks the rule.
    pub fn stat_ownership(dir: &str) -> Result<Self> {
        allowlist::remote_path(dir).map_err(|reason| invalid("root command", "dir", reason))?;
        Ok(Self(RootKind::StatOwnership(dir.to_string())))
    }

    /// The command as a statement run as root through `access`.
    ///
    /// # Arguments
    ///
    /// * `access` - How root is reached
    pub(crate) fn statement(&self, access: RootAccess) -> Statement {
        match &self.0 {
            RootKind::StatOwnership(dir) => stat(access, OWNERSHIP_FORMAT, dir),
        }
    }
}

/// `stat -c <format> -- <path>`, as root.
///
/// # Arguments
///
/// * `access` - How root is reached
/// * `format` - The literal format word (quoted when it needs it)
/// * `path` - A checked absolute path
fn stat(access: RootAccess, format: &'static str, path: &str) -> Statement {
    let args = vec![
        Word::lit("-c"),
        Word::lit(format),
        Word::lit("--"),
        Word::checked(path),
    ];
    Statement::as_root(access, "stat", args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;
    use crate::remote::quote::join;

    /// The rendered prefix of `identity`.
    ///
    /// # Arguments
    ///
    /// * `identity` - The identity
    fn prefix(identity: &Identity) -> String {
        join(&identity.prefix())
    }

    /// The shell text of `command` run without a prefix (a root login).
    ///
    /// # Arguments
    ///
    /// * `command` - The root command
    fn render(command: &RootCommand) -> String {
        command.statement(RootAccess::RootLogin).render()
    }

    #[test]
    fn identities_are_named_and_shown_without_their_fixed_flags() {
        let sudo = Identity::sudo("www-data", Some("www-data")).unwrap();
        assert_eq!(sudo.to_string(), "sudo -u www-data -g www-data");
        assert_eq!(sudo.as_str(), "sudo");
        let plain = Identity::sudo("ftpuser", None).unwrap();
        assert_eq!(plain.to_string(), "sudo -u ftpuser");
        assert_eq!(plain.as_str(), "sudo");
        let runuser = Identity::runuser("ftpuser", "www-data").unwrap();
        assert_eq!(runuser.to_string(), "runuser -u ftpuser -g www-data");
        assert_eq!(runuser.as_str(), "runuser");
        assert_eq!(Identity::Login.to_string(), "the login user");
        assert_eq!(Identity::Login.as_str(), "login");
    }

    #[test]
    fn identity_prefixes() {
        let cases = [
            (Identity::Login, ""),
            (
                Identity::sudo("www-data", Some("www-data")).unwrap(),
                "sudo -n -u 'www-data' -g 'www-data' --",
            ),
            (
                Identity::sudo("ftpuser", None).unwrap(),
                "sudo -n -u 'ftpuser' --",
            ),
            (
                Identity::runuser("ftpuser", "www-data").unwrap(),
                "runuser -u 'ftpuser' -g 'www-data' --",
            ),
        ];
        for (identity, expected) in cases {
            assert_eq!(prefix(&identity), expected, "{identity:?}");
        }
    }

    #[test]
    fn identities_refuse_names_outside_the_user_rule() {
        let bad = [
            "", "-u", "a b", "x'y", "a\\b", "#0", "0", "1000", ".", "..", "a:b", "a$b", "é", "a\nb",
        ];
        for name in bad {
            for result in [
                Identity::sudo(name, None),
                Identity::sudo("www-data", Some(name)),
                Identity::runuser(name, "www-data"),
                Identity::runuser("ftpuser", name),
            ] {
                let error = result.unwrap_err();
                assert_eq!(error.code(), Code::InvalidInput, "{name:?}");
                assert!(
                    error
                        .to_string()
                        .starts_with("invalid account name: name: "),
                    "{error}"
                );
            }
        }
        let longest = "u".repeat(64);
        assert!(AccountName::new(&longest).is_ok());
        assert!(AccountName::new(&"u".repeat(65)).is_err());
        // Root is a valid name; whether a site may run as root is decided by
        // id, with `allow_root` (plan §6.2).
        assert_eq!(AccountName::new("root").unwrap().as_str(), "root");
    }

    #[test]
    fn root_access_prefixes() {
        assert_eq!(join(&RootAccess::Sudo.prefix()), "sudo -n -u root --");
        assert_eq!(join(&RootAccess::RootLogin.prefix()), "");
    }

    #[test]
    fn root_command_goldens() {
        let dir = "/home/ftp user/it's $HOME/*/wp-content/plugins";
        assert_eq!(
            render(&RootCommand::stat_ownership(dir).unwrap()),
            "stat -c '%u\n%g\n%a\n%F\n%U\n%G' -- \
             '/home/ftp user/it'\\''s $HOME/*/wp-content/plugins'"
        );
    }

    #[test]
    fn root_paths_must_be_absolute_and_canonical() {
        for dir in [
            "",
            "relative",
            "/",
            "/var/www/",
            "/var/../etc",
            "/a\nb",
            "/a\\b",
        ] {
            let error = RootCommand::stat_ownership(dir).unwrap_err();
            assert!(
                error.to_string().starts_with("invalid root command: dir: "),
                "{error}"
            );
        }
    }

    #[test]
    fn plugin_entries_are_direct_children_of_a_canonical_dir() {
        let entry = PluginEntry::new("/srv/a'b c/plugins", "akismet").unwrap();
        assert_eq!(entry.path(), "/srv/a'b c/plugins/akismet");
        let cases = [
            ("plugins", "akismet", "plugins_dir: "),
            ("/", "akismet", "plugins_dir: "),
            ("/srv/plugins/", "akismet", "plugins_dir: "),
            ("/srv/plugins", "", "name: "),
            ("/srv/plugins", "..", "name: "),
            ("/srv/plugins", ".hidden", "name: "),
            ("/srv/plugins", "a/b", "name: "),
            ("/srv/plugins", "-rf", "name: "),
            ("/srv/plugins", "a b", "name: "),
        ];
        for (dir, name, location) in cases {
            let error = PluginEntry::new(dir, name).unwrap_err();
            assert!(
                error
                    .to_string()
                    .starts_with(&format!("invalid plugin entry: {location}")),
                "{dir:?} {name:?}: {error}"
            );
        }
        // The joined path must still fit the path length limit.
        let dir = format!("/{}", "d".repeat(4000));
        let error = PluginEntry::new(&dir, &"n".repeat(100)).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("invalid plugin entry: path: must be at most"),
            "{error}"
        );
    }
}
