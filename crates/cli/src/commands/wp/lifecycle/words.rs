//! The words plans and results are shown with (plan §5.6, §6.9): the
//! library's ([`apvm_sites::ops::words`], shared with the Node reports),
//! plus the WordPress user as `apvm site test` shows it ([`SiteUser`]).

use apvm_sites::ops::model::PlanUser;
pub use apvm_sites::ops::words::*;
use apvm_sites::printable;

use crate::commands::remote::check::WpUserSummary;
use crate::commands::remote::render::resolved_wp_user_text;

/// The WordPress user a site's changes act as (plan §6.16), as shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteUser {
    /// This user.
    User(WpUserSummary),
    /// None, on purpose (`wp_user: false`).
    Off,
    /// None is eligible (`wp_user_missing`).
    Missing,
}

impl SiteUser {
    /// The user the plan's probe found; `None` for a kind this build does
    /// not know.
    ///
    /// # Arguments
    ///
    /// * `user` - The plan's user
    pub fn of(user: &PlanUser) -> Option<Self> {
        match user {
            PlanUser::User(user) => Some(Self::User(WpUserSummary::of(user))),
            PlanUser::Off => Some(Self::Off),
            PlanUser::Missing => Some(Self::Missing),
            _ => None,
        }
    }

    /// `admin (#1, picked)`, `ops (#7, wp_user)`, `none (wp_user: false)`
    /// or `none (wp_user_missing)` (escaped).
    pub fn text(&self) -> String {
        match self {
            Self::User(user) => printable(&resolved_wp_user_text(user)),
            Self::Off => "none (wp_user: false)".into(),
            Self::Missing => "none (wp_user_missing)".into(),
        }
    }

    /// The `--json` value: the user, or `null` without one.
    pub fn summary(&self) -> Option<&WpUserSummary> {
        match self {
            Self::User(user) => Some(user),
            Self::Off | Self::Missing => None,
        }
    }
}

#[cfg(test)]
mod tests;
