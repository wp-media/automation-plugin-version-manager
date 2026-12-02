//! The WordPress user of a site (plan §6.16): which user lifecycle
//! commands act as, from the site's `wp_user` and step W's report. Pure.
//!
//! | `wp_user` | Step W | Result |
//! |---|---|---|
//! | unset | without `--user` | the snippet's pick ([`WpUserSource::Picked`]), or none with [`ProbeWarning::WpUserMissing`] |
//! | a name | with `--user=<name>` | that user ([`WpUserSource::Configured`]) when eligible, else `wp_user_invalid` |
//! | `false` | without `--user` | none, on purpose |

use std::num::NonZeroU64;

use super::failure::{ProbeFailure, ProbeWarning};
use crate::inventory::WpUser;
use crate::problem::quoted;
use crate::wp::parse::{CommandOutput, WpUserFacts, WpUserRef};

/// The start of WP-CLI 2.12.0's error for an unknown `--user`
/// (`Fetchers\Base::get_check`, verified: `wpuser.unknown`).
const INVALID_USER: &[u8] = b"Error: Invalid user ID, email or login: ";

/// How the probe found the WordPress user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WpUserSource {
    /// The site sets no `wp_user`: the snippet picked it.
    Picked,
    /// The site's `wp_user` names it.
    Configured,
}

impl WpUserSource {
    /// `picked` or `configured` (plan §6.16, `--json`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Picked => "picked",
            Self::Configured => "configured",
        }
    }
}

/// The WordPress user lifecycle commands act as (`--user=<id>`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedWpUser {
    /// Its ID (passed as `--user=<id>`: unambiguous, plan §3.6).
    pub id: NonZeroU64,
    /// Its login; `None` when PHP could not encode it (shown as `#<id>`).
    pub login: Option<String>,
    /// How it was found.
    pub source: WpUserSource,
}

impl ResolvedWpUser {
    /// User `id` (`login`), found as `source` (front ends' mappings and
    /// tests; the probe resolves the real one).
    ///
    /// # Arguments
    ///
    /// * `id` - Its ID
    /// * `login` - Its login, if WordPress gave a usable one
    /// * `source` - How it was found
    pub fn new(id: NonZeroU64, login: Option<String>, source: WpUserSource) -> Self {
        Self { id, login, source }
    }
}

/// Why the site's `wp_user` cannot be used (`wp_user_invalid`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WpUserRefusal {
    /// WordPress has no such user (WP-CLI refused `--user`).
    Unknown {
        /// WP-CLI's `Error:` line, escaped.
        message: Option<String>,
    },
    /// Single site: the user's capabilities (`allcaps`) lack
    /// `activate_plugins`, `install_plugins` or `delete_plugins`.
    NotAdministrator {
        /// The user WordPress found.
        found: WpUserRef,
    },
    /// Multisite: the user is not a super admin.
    NotSuperAdmin {
        /// The user WordPress found.
        found: WpUserRef,
    },
}

impl std::fmt::Display for WpUserRefusal {
    /// Why, for humans (after the user's name).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown { message } => {
                f.write_str("is not a WordPress user of the site")?;
                match message {
                    Some(message) => write!(f, ": '{message}'"),
                    None => Ok(()),
                }
            }
            Self::NotAdministrator { found } => write!(
                f,
                "(WordPress user {}) cannot act on plugins: its capabilities lack \
                 activate_plugins, install_plugins or delete_plugins",
                user_text(found)
            ),
            Self::NotSuperAdmin { found } => write!(
                f,
                "(WordPress user {}) is not a super admin, which a multisite network needs to \
                 act on plugins",
                user_text(found)
            ),
        }
    }
}

/// A user in messages: `#<id> '<login>'`, or `#<id>`.
///
/// # Arguments
///
/// * `user` - The user
fn user_text(user: &WpUserRef) -> String {
    match &user.login {
        Some(login) => format!("#{} {}", user.id, quoted(login)),
        None => format!("#{}", user.id),
    }
}

/// The user lifecycle commands act as, and the warning when none is
/// found (plan §6.16).
///
/// # Arguments
///
/// * `setting` - The site's `wp_user` (`None`: unset)
/// * `facts` - Step W's report
/// * `multisite` - Whether WordPress is a network (for the refusal's
///   reason)
///
/// # Errors
///
/// [`ProbeFailure::WpUserInvalid`] when the configured user is not
/// eligible; [`ProbeFailure::Unreadable`] when WP-CLI ran with `--user`
/// but reported no current user (it refuses an unknown one).
pub(crate) fn resolve(
    setting: Option<&WpUser>,
    facts: &WpUserFacts,
    multisite: bool,
) -> Result<(Option<ResolvedWpUser>, Option<ProbeWarning>), ProbeFailure> {
    match setting {
        Some(WpUser::None) => Ok((None, None)),
        None => Ok(match &facts.pick {
            Some(pick) => (Some(resolved(pick, WpUserSource::Picked)), None),
            None => (None, Some(ProbeWarning::WpUserMissing)),
        }),
        Some(WpUser::Named(name)) => {
            configured(name, facts, multisite).map(|user| (Some(user), None))
        }
    }
}

/// The configured user, when WordPress found it eligible.
///
/// # Arguments
///
/// * `name` - The site's `wp_user`
/// * `facts` - Step W's report (run with `--user=<name>`)
/// * `multisite` - Whether WordPress is a network
fn configured(
    name: &str,
    facts: &WpUserFacts,
    multisite: bool,
) -> Result<ResolvedWpUser, ProbeFailure> {
    let Some(current) = &facts.current else {
        return Err(ProbeFailure::Unreadable {
            step: "W",
            reason: format!(
                "WP-CLI ran with --user={} but reported no current user",
                quoted(name)
            ),
        });
    };
    if facts.current_eligible {
        return Ok(resolved(current, WpUserSource::Configured));
    }
    let found = current.clone();
    let reason = if multisite {
        WpUserRefusal::NotSuperAdmin { found }
    } else {
        WpUserRefusal::NotAdministrator { found }
    };
    Err(ProbeFailure::WpUserInvalid {
        user: name.to_string(),
        reason,
    })
}

/// A resolved user from what the snippet reported.
///
/// # Arguments
///
/// * `user` - The user
/// * `source` - How it was found
fn resolved(user: &WpUserRef, source: WpUserSource) -> ResolvedWpUser {
    ResolvedWpUser::new(user.id, user.login.clone(), source)
}

/// `wp_user_invalid` when step W failed because WP-CLI refused the
/// configured `--user` (its `Error: Invalid user ID, email or login:`
/// line, at the start of a stderr line).
///
/// # Arguments
///
/// * `setting` - The site's `wp_user`
/// * `output` - Step W's output
pub(crate) fn unknown_user(
    setting: Option<&WpUser>,
    output: &CommandOutput<'_>,
) -> Option<ProbeFailure> {
    let Some(WpUser::Named(name)) = setting else {
        return None;
    };
    if output.exit_code() == 0 {
        return None;
    }
    let refused = output
        .stderr()
        .split(|&byte| byte == b'\n')
        .any(|line| line.starts_with(INVALID_USER));
    refused.then(|| ProbeFailure::WpUserInvalid {
        user: name.clone(),
        reason: WpUserRefusal::Unknown {
            message: output.message(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Code;

    /// A user with `id` and `login`.
    fn user(id: u64, login: Option<&str>) -> WpUserRef {
        WpUserRef {
            id: NonZeroU64::new(id).unwrap(),
            login: login.map(str::to_string),
        }
    }

    /// Step W's report.
    fn facts(current: Option<WpUserRef>, eligible: bool, pick: Option<WpUserRef>) -> WpUserFacts {
        WpUserFacts {
            current,
            current_eligible: eligible,
            pick,
        }
    }

    /// `wp_user` naming `name`.
    fn named(name: &str) -> WpUser {
        WpUser::Named(name.into())
    }

    #[test]
    fn unset_takes_the_pick_or_warns() {
        let picked = facts(None, false, Some(user(1, Some("admin"))));
        let (user_found, warning) = resolve(None, &picked, false).unwrap();
        assert_eq!(
            user_found,
            Some(ResolvedWpUser {
                id: NonZeroU64::new(1).unwrap(),
                login: Some("admin".into()),
                source: WpUserSource::Picked,
            })
        );
        assert_eq!(warning, None);
        // No eligible user: a warning, not a failure (reads work).
        let (user_found, warning) = resolve(None, &facts(None, false, None), true).unwrap();
        assert_eq!(user_found, None);
        assert_eq!(warning, Some(ProbeWarning::WpUserMissing));
        assert_eq!(
            warning.unwrap().code(),
            Some(Code::WpUserMissing),
            "the warning carries the code"
        );
    }

    #[test]
    fn false_means_no_user_on_purpose() {
        let picked = facts(None, false, Some(user(1, Some("admin"))));
        assert_eq!(
            resolve(Some(&WpUser::None), &picked, false),
            Ok((None, None))
        );
        assert_eq!(
            resolve(Some(&WpUser::None), &facts(None, false, None), false),
            Ok((None, None))
        );
    }

    #[test]
    fn a_configured_eligible_user_wins_over_the_pick() {
        let report = facts(Some(user(7, None)), true, Some(user(1, Some("admin"))));
        let (found, warning) = resolve(Some(&named("7")), &report, false).unwrap();
        let found = found.unwrap();
        assert_eq!(
            (found.id.get(), found.login, found.source),
            (7, None, WpUserSource::Configured)
        );
        assert_eq!(found.source.as_str(), "configured");
        assert_eq!(WpUserSource::Picked.as_str(), "picked");
        assert_eq!(warning, None);
    }

    #[test]
    fn a_configured_user_that_is_not_eligible_is_invalid() {
        let report = facts(
            Some(user(2, Some("sub"))),
            false,
            Some(user(1, Some("admin"))),
        );
        let failure = resolve(Some(&named("sub")), &report, false).unwrap_err();
        assert_eq!(failure.code(), Code::WpUserInvalid);
        assert_eq!(
            failure.to_string(),
            "the site's wp_user 'sub' (WordPress user #2 'sub') cannot act on plugins: its \
             capabilities lack activate_plugins, install_plugins or delete_plugins"
        );
        let failure = resolve(Some(&named("x'y")), &report, true).unwrap_err();
        assert_eq!(failure.code(), Code::WpUserInvalid);
        assert_eq!(
            failure.to_string(),
            "the site's wp_user 'x\\'y' (WordPress user #2 'sub') is not a super admin, which a \
             multisite network needs to act on plugins"
        );
        // An unencodable login is shown by ID.
        let report = facts(Some(user(9, None)), false, None);
        let failure = resolve(Some(&named("9")), &report, false).unwrap_err();
        assert!(
            failure.to_string().contains("(WordPress user #9) cannot"),
            "{failure}"
        );
    }

    #[test]
    fn a_configured_user_without_a_current_user_is_unreadable() {
        let failure = resolve(Some(&named("admin")), &facts(None, false, None), false).unwrap_err();
        assert_eq!(failure.code(), Code::ProbeFailed);
        assert_eq!(
            failure.to_string(),
            "probe step W printed output apvm cannot read: WP-CLI ran with --user='admin' but \
             reported no current user"
        );
    }

    #[test]
    fn wp_cli_refusing_the_configured_user_is_invalid() {
        let stderr = b"Error: Invalid user ID, email or login: 'ghost'\n";
        let output = CommandOutput::new(1, b"", stderr);
        let failure = unknown_user(Some(&named("ghost")), &output).unwrap();
        assert_eq!(failure.code(), Code::WpUserInvalid);
        assert_eq!(
            failure.to_string(),
            "the site's wp_user 'ghost' is not a WordPress user of the site: 'Error: Invalid \
             user ID, email or login: \\'ghost\\''"
        );
        // Not configured, `false`, exit 0, or the phrase elsewhere: not this.
        assert_eq!(unknown_user(None, &output), None);
        assert_eq!(unknown_user(Some(&WpUser::None), &output), None);
        let ok = CommandOutput::new(0, b"{}", stderr);
        assert_eq!(unknown_user(Some(&named("ghost")), &ok), None);
        let inside =
            CommandOutput::new(1, b"", b"PHP: Error: Invalid user ID, email or login: x\n");
        assert_eq!(unknown_user(Some(&named("x")), &inside), None);
        let other = CommandOutput::new(1, b"", b"Error: Something else.\n");
        assert_eq!(unknown_user(Some(&named("x")), &other), None);
    }
}
