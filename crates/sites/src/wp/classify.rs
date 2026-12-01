//! What a `wp run` command may do (plan §6.12): [`classify`] reads its
//! arguments the way WP-CLI 2.12 does and says read-only, may-write or
//! refused. Pure: no I/O.
//!
//! - **Arguments:** each passes [`WpCli::arg`](crate::remote::WpCli::arg)'s
//!   rule: no NUL, no WP-CLI global parameter in any form or position but
//!   the allowed overrides (`--url=…`, `--user=…`, `--skip-plugins[=…]`,
//!   `--skip-themes[=…]`, `--debug[=…]`, `--quiet`; so never `--exec` or
//!   `--require`), no leading `@alias`.
//! - **Command path:** WP-CLI's positional arguments in order (every
//!   argument that is not `--<name>`, `--no-<name>` or `--<name>=<value>`;
//!   options never take the next argument as their value), a leading `sql`
//!   read as `db` and `blog` as `site` (WP-CLI's own top-level aliases). A
//!   command path matches when the positionals start with it.
//! - **Refused commands:** interactive ones (`shell`, `db cli` and its
//!   alias `db connect`, also as `sql …`), editors (`post edit`, `config edit`, any
//!   `--edit`: they run `$EDITOR`, or `vi` once apvm unsets it, with no
//!   terminal), `server` (runs until stopped), WP-CLI itself (`cli update`,
//!   `package …`), and the two-phase violators (`plugin uninstall …
//!   --deactivate`, `plugin deactivate … --uninstall`: `apvm wp
//!   uninstall` does that safely).
//! - **Read-only:** [`READ_ONLY`] paths (depth 1 to 3), and
//!   `search-replace … --dry-run` when its last `dry-run` option is the
//!   bare flag (WP-CLI keeps the last; `--dry-run=0` is false) and no
//!   `--export` or `--log` is given (they write files even then, §3.5).
//! - **May-write:** everything else, `eval` included.
//!
//! The classifier guards against mistakes; it is not a sandbox (plan
//! §6.12 Nature): a may-write command runs arbitrary code as the site's
//! identity once confirmed.

use crate::allowlist::{self, WpCliOption};
use crate::problem::quoted;

/// The read-only command paths (plan §6.12): WP-CLI leaf commands that
/// only read. Any further positional is the command's own argument.
/// `search-replace` is read-only only as a dry run ([`classify`]).
pub const READ_ONLY: [&[&str]; 44] = [
    &["help"],
    &["plugin", "list"],
    &["plugin", "get"],
    &["plugin", "status"],
    &["plugin", "is-installed"],
    &["plugin", "is-active"],
    &["plugin", "path"],
    &["theme", "list"],
    &["theme", "get"],
    &["theme", "status"],
    &["option", "get"],
    &["option", "list"],
    &["option", "pluck"],
    &["core", "version"],
    &["core", "is-installed"],
    &["core", "check-update"],
    &["core", "verify-checksums"],
    &["config", "get"],
    &["config", "list"],
    &["config", "has"],
    &["user", "list"],
    &["user", "get"],
    &["post", "list"],
    &["post", "get"],
    &["post", "meta", "get"],
    &["post", "meta", "list"],
    &["term", "list"],
    &["term", "get"],
    &["comment", "list"],
    &["comment", "get"],
    &["comment", "count"],
    &["site", "list"],
    &["cron", "event", "list"],
    &["cron", "schedule", "list"],
    &["db", "size"],
    &["db", "tables"],
    &["transient", "get"],
    &["rewrite", "list"],
    &["role", "list"],
    &["language", "core", "list"],
    &["language", "plugin", "list"],
    &["language", "theme", "list"],
    &["cli", "version"],
    &["cli", "info"],
];

/// What a `wp run` command may do.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WpClassification {
    /// Only reads: runs without a confirmation (the site lock is still
    /// taken: it loads plugins, which may write).
    ReadOnly,
    /// May change the site: needs a confirmation (CLI) or `allowWrites`
    /// (Node).
    MayWrite,
    /// Never run.
    Refused(Refusal),
}

impl WpClassification {
    /// The stable name: `read-only`, `may-write` or `refused`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::MayWrite => "may-write",
            Self::Refused(_) => "refused",
        }
    }

    /// Whether the command needs a confirmation before it runs.
    pub fn needs_confirmation(&self) -> bool {
        matches!(self, Self::MayWrite)
    }
}

/// Why `wp run` refuses a command.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// No argument at all.
    #[error("no WP-CLI command was given")]
    Empty,
    /// An argument breaks [`WpCli::arg`](crate::remote::WpCli::arg)'s rule
    /// (NUL, a refused global parameter, a leading `@alias`).
    #[error("argument {index} {} {reason}", quoted(.arg))]
    Argument {
        /// Its index in the arguments.
        index: usize,
        /// The argument.
        arg: String,
        /// Why, as the rule says.
        reason: String,
    },
    /// An argument longer than one remote argument may be (Linux's
    /// per-argument limit): the remote `exec` would fail.
    #[error("argument {index} is {bytes} bytes; at most {max} fit in one argument of a remote command", max = allowlist::WP_CLI_ARG_MAX_BYTES)]
    ArgumentTooLong {
        /// Its index in the arguments.
        index: usize,
        /// Its length in bytes.
        bytes: usize,
    },
    /// The arguments together are longer than one remote command may
    /// carry.
    #[error("the arguments are {bytes} bytes together; at most {max} fit in one remote command", max = allowlist::WP_CLI_ARGS_MAX_BYTES)]
    TooLong {
        /// Their total length in bytes.
        bytes: usize,
    },
    /// The command waits for a terminal apvm never gives.
    #[error("'wp {command}' is interactive: apvm runs WP-CLI without a terminal")]
    Interactive {
        /// The command path.
        command: String,
    },
    /// The command or option opens an editor (`$EDITOR`, else `vi`).
    #[error("{what} opens an editor: apvm runs WP-CLI without a terminal")]
    Editor {
        /// The command (`'wp post edit'`) or option (`'--edit'`), quoted.
        what: String,
    },
    /// `wp server` runs until it is stopped.
    #[error("'wp server' runs until it is stopped")]
    LongRunning,
    /// The command changes WP-CLI itself, not the site.
    #[error("'wp {command}' changes WP-CLI itself, not the site")]
    WpCliItself {
        /// The command path.
        command: String,
    },
    /// The command would skip apvm's two-phase removal.
    #[error(
        "'wp {command} … {flag}' skips the two-phase removal (deactivate, then uninstall); \
         use 'apvm wp uninstall'"
    )]
    TwoPhase {
        /// The command path.
        command: &'static str,
        /// The option.
        flag: &'static str,
    },
}

impl Refusal {
    /// The argument's index, when one argument is refused.
    pub fn index(&self) -> Option<usize> {
        match self {
            Self::Argument { index, .. } | Self::ArgumentTooLong { index, .. } => Some(*index),
            _ => None,
        }
    }
}

/// How WP-CLI reads the arguments: its positionals and its options.
struct Parsed<'a> {
    /// The positional arguments, in order.
    positionals: Vec<&'a str>,
    /// The options, in order.
    options: Vec<WpCliOption<'a>>,
}

impl<'a> Parsed<'a> {
    /// Split `args` as WP-CLI's `extract_assoc` does, a leading top-level
    /// alias renamed ([`top_level_alias`]).
    ///
    /// # Arguments
    ///
    /// * `args` - The arguments
    fn of<S: AsRef<str>>(args: &'a [S]) -> Self {
        let mut positionals = Vec::new();
        let mut options = Vec::new();
        for arg in args {
            let arg = arg.as_ref();
            match allowlist::wp_cli_option(arg) {
                Some(option) => options.push(option),
                None => positionals.push(arg),
            }
        }
        if let Some(first) = positionals.first_mut() {
            *first = top_level_alias(first);
        }
        Self {
            positionals,
            options,
        }
    }

    /// Whether the positionals start with `path`.
    ///
    /// # Arguments
    ///
    /// * `path` - A command path
    fn is(&self, path: &[&str]) -> bool {
        self.positionals.starts_with(path)
    }

    /// Whether an option sets `name` to true or a value (`--<name>` or
    /// `--<name>=…`; `--no-<name>` does not).
    ///
    /// # Arguments
    ///
    /// * `name` - The option's name
    fn sets(&self, name: &str) -> bool {
        self.options.iter().any(|option| match option {
            WpCliOption::Flag(n) | WpCliOption::Value(n) => *n == name,
            WpCliOption::Negated(_) => false,
        })
    }

    /// The last option named `name`, as WP-CLI keeps it.
    ///
    /// # Arguments
    ///
    /// * `name` - The option's name
    fn last(&self, name: &str) -> Option<WpCliOption<'a>> {
        self.options.iter().rev().copied().find(|option| {
            let (WpCliOption::Flag(n) | WpCliOption::Value(n) | WpCliOption::Negated(n)) = option;
            *n == name
        })
    }
}

/// The command a leading positional names after WP-CLI 2.12's
/// `Runner::back_compat_conversions` top-level aliases: `sql` is `db`,
/// `blog` is `site`. Its other rewrites lead to no refused command and to
/// nothing read-only that the original spelling hides, so they stay as
/// written (may-write, the safe side).
///
/// # Arguments
///
/// * `word` - The first positional
fn top_level_alias(word: &str) -> &str {
    match word {
        "sql" => "db",
        "blog" => "site",
        other => other,
    }
}

/// Classify a `wp run` command (the module's rules).
///
/// # Arguments
///
/// * `args` - WP-CLI's arguments, after apvm's own (`option get siteurl`)
///
/// # Returns
///
/// Read-only, may-write, or refused with the first reason found
/// (arguments first, then the command).
pub fn classify<S: AsRef<str>>(args: &[S]) -> WpClassification {
    if args.is_empty() {
        return WpClassification::Refused(Refusal::Empty);
    }
    if let Some(refusal) = refused_argument(args) {
        return WpClassification::Refused(refusal);
    }
    let parsed = Parsed::of(args);
    if let Some(refusal) = refused_command(&parsed) {
        return WpClassification::Refused(refusal);
    }
    if read_only(&parsed) {
        WpClassification::ReadOnly
    } else {
        WpClassification::MayWrite
    }
}

/// Whether `args` choose the WordPress user themselves (`--user=…`): then
/// apvm adds none (plan §6.16, never both).
///
/// # Arguments
///
/// * `args` - WP-CLI's arguments
pub fn sets_user<S: AsRef<str>>(args: &[S]) -> bool {
    args.iter()
        .any(|arg| allowlist::wp_cli_option(arg.as_ref()) == Some(WpCliOption::Value("user")))
}

/// Whether `args` run PHP given by the operator (`eval`, `eval-file`):
/// may-write, and front ends say so when they confirm (plan §6.12: the
/// classifier is a guard, not a sandbox).
///
/// # Arguments
///
/// * `args` - WP-CLI's arguments
pub fn runs_php<S: AsRef<str>>(args: &[S]) -> bool {
    let parsed = Parsed::of(args);
    parsed.is(&["eval"]) || parsed.is(&["eval-file"])
}

/// The first argument [`allowlist::wp_cli_arg`] refuses, if any.
///
/// # Arguments
///
/// * `args` - The arguments
fn refused_argument<S: AsRef<str>>(args: &[S]) -> Option<Refusal> {
    // Lengths first, so a refusal never quotes a huge argument.
    if let Some(refusal) = too_long(args) {
        return Some(refusal);
    }
    args.iter().enumerate().find_map(|(index, arg)| {
        let arg = arg.as_ref();
        allowlist::wp_cli_arg(arg, index == 0)
            .err()
            .map(|reason| Refusal::Argument {
                index,
                arg: arg.to_string(),
                reason,
            })
    })
}

/// The first argument too long for one remote argument, else the
/// arguments when too long together for one remote command.
///
/// # Arguments
///
/// * `args` - The arguments
fn too_long<S: AsRef<str>>(args: &[S]) -> Option<Refusal> {
    let lengths = args.iter().map(|arg| arg.as_ref().len());
    if let Some((index, bytes)) = lengths
        .clone()
        .enumerate()
        .find(|(_, bytes)| allowlist::wp_cli_arg_len(*bytes).is_err())
    {
        return Some(Refusal::ArgumentTooLong { index, bytes });
    }
    let bytes = lengths.sum();
    allowlist::wp_cli_args_len(bytes)
        .err()
        .map(|_| Refusal::TooLong { bytes })
}

/// Why the command is refused, if it is (the module's list).
///
/// # Arguments
///
/// * `parsed` - The arguments, split
fn refused_command(parsed: &Parsed<'_>) -> Option<Refusal> {
    let interactive: [&[&str]; 3] = [&["shell"], &["db", "cli"], &["db", "connect"]];
    if let Some(path) = interactive.iter().find(|path| parsed.is(path)) {
        return Some(Refusal::Interactive {
            command: path.join(" "),
        });
    }
    if let Some(what) = editor(parsed) {
        return Some(Refusal::Editor { what });
    }
    if parsed.is(&["server"]) {
        return Some(Refusal::LongRunning);
    }
    let wp_cli: [&[&str]; 2] = [&["cli", "update"], &["package"]];
    if let Some(path) = wp_cli.iter().find(|path| parsed.is(path)) {
        return Some(Refusal::WpCliItself {
            command: path.join(" "),
        });
    }
    two_phase(parsed)
}

/// The editor a command opens, quoted, if any: `post edit`, `config
/// edit`, or an `--edit` option (bare or with a value).
///
/// # Arguments
///
/// * `parsed` - The arguments, split
fn editor(parsed: &Parsed<'_>) -> Option<String> {
    let commands: [&[&str]; 2] = [&["post", "edit"], &["config", "edit"]];
    if let Some(path) = commands.iter().find(|path| parsed.is(path)) {
        return Some(quoted(&format!("wp {}", path.join(" "))));
    }
    parsed.sets("edit").then(|| quoted("--edit"))
}

/// The two-phase violation, if any: `plugin uninstall … --deactivate` or
/// `plugin deactivate … --uninstall` (bare or with a value: WP-CLI reads
/// either as true unless it is falsy, so both are refused).
///
/// # Arguments
///
/// * `parsed` - The arguments, split
fn two_phase(parsed: &Parsed<'_>) -> Option<Refusal> {
    let violators = [
        ("plugin uninstall", "--deactivate"),
        ("plugin deactivate", "--uninstall"),
    ];
    violators.into_iter().find_map(|(command, flag)| {
        let path: Vec<&str> = command.split(' ').collect();
        let name = flag.trim_start_matches('-');
        (parsed.is(&path) && parsed.sets(name)).then_some(Refusal::TwoPhase { command, flag })
    })
}

/// Whether a command apvm does not refuse only reads.
///
/// # Arguments
///
/// * `parsed` - The arguments, split
fn read_only(parsed: &Parsed<'_>) -> bool {
    if parsed.is(&["search-replace"]) {
        return dry_run_only(parsed);
    }
    READ_ONLY.iter().any(|path| parsed.is(path))
}

/// Whether a `search-replace` only reads: its last `dry-run` option is
/// the bare `--dry-run` (a value such as `0` or `false` may turn it off),
/// and neither `--export` nor `--log` is given (they write files even in
/// a dry run).
///
/// # Arguments
///
/// * `parsed` - The arguments, split
fn dry_run_only(parsed: &Parsed<'_>) -> bool {
    parsed.last("dry-run") == Some(WpCliOption::Flag("dry-run"))
        && !parsed.sets("export")
        && !parsed.sets("log")
}

#[cfg(test)]
mod tests;
