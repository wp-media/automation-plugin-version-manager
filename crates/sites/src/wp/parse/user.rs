//! The `wp_user` fact of [`SITE_FACTS`](crate::wp::snippets::SITE_FACTS)
//! (plan §6.16): the current WordPress user and the one apvm would pick,
//! read strictly.

use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer};

use super::{Object, OutputDefect, invalid_field, nullable, observed_text};

/// Most characters in a `user_login` (WordPress's column is
/// `varchar(60)`).
const LOGIN_MAX_CHARS: usize = 60;

/// A WordPress user the snippet reported.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WpUserRef {
    /// Its ID.
    pub id: NonZeroU64,
    /// Its login: at most 60 characters, no control or invisible
    /// formatting character. `None` when PHP could not encode it (not
    /// valid UTF-8) or it breaks that rule (WordPress sanitizes logins, but
    /// the database can hold anything): show it as `#<id>`. The ID is what
    /// apvm passes, so the login is only ever displayed.
    pub login: Option<String>,
}

impl WpUserRef {
    /// The user for messages: its login, else `#<id>`. The login is shown
    /// as read (it passed the free-text rule); quote it where it is data.
    pub fn label(&self) -> String {
        self.login
            .clone()
            .unwrap_or_else(|| format!("#{}", self.id))
    }
}

/// What step W reported about WordPress users (plan §6.16).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct WpUserFacts {
    /// The user WP-CLI ran as (`--user`); `None` without one.
    pub current: Option<WpUserRef>,
    /// Whether `current` may act on plugins: on a single site, its
    /// `allcaps` grant `activate_plugins`, `install_plugins` and
    /// `delete_plugins`; on multisite, it is a super admin. Always `false`
    /// without a current user.
    pub current_eligible: bool,
    /// The user apvm picks when the site sets no `wp_user`; `None` when no
    /// user is eligible.
    pub pick: Option<WpUserRef>,
}

/// The `wp_user` object as printed: exactly its five keys, each present.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWpUser {
    /// `get_current_user_id()`: 0 without a user.
    current: u64,
    /// The current user's login, or `null`.
    #[serde(deserialize_with = "nullable")]
    current_login: Option<String>,
    /// Whether the current user is eligible.
    current_eligible: bool,
    /// The pick's ID, or `null`.
    #[serde(deserialize_with = "nullable_id")]
    pick: Option<u64>,
    /// The pick's login, or `null`.
    #[serde(deserialize_with = "nullable")]
    pick_login: Option<String>,
}

/// Read the `wp_user` value as a JSON object only (serde's derived structs
/// would also read an array by position).
///
/// # Arguments
///
/// * `deserializer` - The value's deserializer
pub(super) fn object<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<RawWpUser, D::Error> {
    Object::<RawWpUser>::deserialize(deserializer).map(|Object(raw)| raw)
}

/// An ID field that must be present but may be `null`.
///
/// # Arguments
///
/// * `deserializer` - The field's deserializer
fn nullable_id<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    Option::<u64>::deserialize(deserializer)
}

/// Check the raw object: a `null` ID has no login, the pick is never 0,
/// and without a current user (0) there is no current login and nothing
/// eligible. A login that breaks the login rule is dropped, not refused.
///
/// # Arguments
///
/// * `raw` - The decoded object
pub(super) fn wp_user_from_raw(raw: RawWpUser) -> std::result::Result<WpUserFacts, OutputDefect> {
    let current = user_ref(
        "wp_user.current",
        Some(raw.current),
        raw.current_login,
        true,
    )?;
    if current.is_none() && raw.current_eligible {
        return Err(invalid_field(
            "wp_user.current_eligible",
            "is true without a current user",
        ));
    }
    let pick = user_ref("wp_user.pick", raw.pick, raw.pick_login, false)?;
    Ok(WpUserFacts {
        current,
        current_eligible: raw.current_eligible,
        pick,
    })
}

/// One user from its ID and login; a login that breaks [`login_rule`]
/// becomes `None` (shown as `#<id>`), so one odd row in the database
/// never fails the whole probe.
///
/// # Arguments
///
/// * `field` - The ID's key, for messages
/// * `id` - The ID; `None` (`null`) means no user
/// * `login` - Its login
/// * `zero_is_none` - Whether ID 0 means no user (`current`) rather than
///   an error (`pick`)
fn user_ref(
    field: &'static str,
    id: Option<u64>,
    login: Option<String>,
    zero_is_none: bool,
) -> std::result::Result<Option<WpUserRef>, OutputDefect> {
    let id = match id.map(NonZeroU64::new) {
        Some(Some(id)) => id,
        Some(None) if !zero_is_none => return Err(invalid_field(field, "is 0")),
        _ if login.is_some() => return Err(invalid_field(field, "has a login but no user")),
        _ => return Ok(None),
    };
    let login = login.filter(|login| login_rule(login).is_ok());
    Ok(Some(WpUserRef { id, login }))
}

/// The rule for a login read from WordPress: not blank, at most 60
/// characters, no control or invisible formatting character.
///
/// # Arguments
///
/// * `value` - The login
fn login_rule(value: &str) -> crate::allowlist::Rule {
    observed_text(value, LOGIN_MAX_CHARS)
}
