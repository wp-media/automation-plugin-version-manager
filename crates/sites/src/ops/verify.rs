//! The executor's predicates (plan §6.4): what a site's plugin list says
//! about one plugin ([`Observed`]), the state a step must leave
//! (`expect_after`) and the state it must find (its precondition,
//! `expect_before`: the read that verified the previous step is the
//! next step's precondition, so a mismatch is `state_drifted`).
//!
//! Pure: no I/O. The ownership check (`Verify::Owned`) and the boot check
//! (`Verify::Boots`) are not plugin-list predicates; the executor runs
//! them itself. A deactivation on another site of a multisite network is
//! verified by `SUBSITE_ACTIVATIONS` instead ([`Observed::Subsite`],
//! plan §6.11).

use std::num::NonZeroU64;

use crate::ops::model::{Action, Undetermined, Verify};
use crate::package::PluginPackage;
use crate::problem::quoted;
use crate::wp::{ActivationScope, InstallMode, Lookup, PluginStatus};

/// One plugin as a site's list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Observed {
    /// Not installed.
    Absent,
    /// Exactly one row matches.
    Installed {
        /// Its status.
        status: PluginStatus,
        /// Its `Version` header.
        version: Option<String>,
        /// Its main file (raw text from the site: escape it before showing it).
        file: String,
    },
    /// The list cannot tell (never read as absent, plan §9).
    Undetermined(Undetermined),
    /// Whether another site of a multisite network activated the plugin on
    /// its own (`SUBSITE_ACTIVATIONS`).
    Subsite {
        /// The site's blog ID.
        id: NonZeroU64,
        /// Whether its own activations name the plugin.
        active: bool,
    },
}

impl Observed {
    /// Whether site `id` of `network` activated the plugin whose main file
    /// is `file` on its own (a site the read does not list has not).
    ///
    /// # Arguments
    ///
    /// * `network` - The `SUBSITE_ACTIVATIONS` read
    /// * `id` - The site's blog ID
    /// * `file` - The plugin's main file
    pub(crate) fn on_subsite(
        network: &crate::wp::SubsiteActivations,
        id: NonZeroU64,
        file: &str,
    ) -> Self {
        let active = network.site(id).is_some_and(|site| site.is_active(file));
        Self::Subsite { id, active }
    }

    /// What a lookup in a site's list says.
    ///
    /// # Arguments
    ///
    /// * `lookup` - The plugin's lookup ([`PluginList::find`](crate::wp::PluginList::find),
    ///   or [`find_regular`](crate::wp::PluginList::find_regular) on a
    ///   `REGULAR_PLUGINS` read)
    pub(crate) fn of(lookup: &Lookup<'_>) -> Self {
        match lookup {
            Lookup::Absent => Self::Absent,
            Lookup::Found(row) => Self::Installed {
                status: row.status().clone(),
                version: row.version().map(str::to_string),
                file: row.file().to_string(),
            },
            Lookup::Ambiguous(_) => Self::Undetermined(Undetermined::Ambiguous),
            Lookup::Shadowed { .. } => Self::Undetermined(Undetermined::Shadowed),
            Lookup::Unreadable { .. } => Self::Undetermined(Undetermined::Unreadable),
        }
    }
}

impl std::fmt::Display for Observed {
    /// What was seen, in words (site text escaped).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absent => f.write_str("not installed"),
            Self::Installed {
                status,
                version,
                file,
            } => {
                write!(f, "{status} ({}", quoted(file))?;
                match version {
                    Some(version) => write!(f, ", version {})", quoted(version)),
                    None => f.write_str(", no version)"),
                }
            }
            Self::Undetermined(why) => write!(f, "undetermined: {why}"),
            Self::Subsite { id, active: true } => write!(f, "active on site {id}"),
            Self::Subsite { id, active: false } => write!(f, "not active on site {id}"),
        }
    }
}

/// A state a plugin must be in, before or after a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Expect {
    /// Not installed.
    Absent,
    /// Installed and inactive.
    Inactive,
    /// Active in this scope.
    Active(ActivationScope),
    /// Active in any scope (before a boot check).
    AnyActive,
    /// Inactive, or active on this site alone: what a network activation
    /// may start from (`--network` over a site activation widens it).
    BelowNetwork,
    /// Installed as a regular plugin, in any status.
    AnyRegular,
    /// Activated on its own by this site of the network.
    ActiveOnSubsite(NonZeroU64),
    /// Not activated on its own by this site of the network.
    InactiveOnSubsite(NonZeroU64),
    /// Installed from a package: its main file and version, active in this
    /// scope or inactive (`None`).
    Package {
        /// Active in this scope, or inactive.
        scope: Option<ActivationScope>,
        /// The package's main file (`slug/main.php`).
        file: String,
        /// The package's `Version` header.
        version: Option<String>,
    },
}

impl Expect {
    /// Whether `observed` is this state. An undetermined plugin is never
    /// any state.
    ///
    /// # Arguments
    ///
    /// * `observed` - What the list shows
    pub(crate) fn holds(&self, observed: &Observed) -> bool {
        if let Observed::Subsite { id, active } = observed {
            return match self {
                Self::ActiveOnSubsite(want) => want == id && *active,
                Self::InactiveOnSubsite(want) => want == id && !*active,
                _ => false,
            };
        }
        let Observed::Installed {
            status,
            version,
            file,
        } = observed
        else {
            return matches!((self, observed), (Self::Absent, Observed::Absent));
        };
        match self {
            Self::Absent => false,
            Self::Inactive => *status == PluginStatus::Inactive,
            Self::Active(scope) => ActivationScope::of(status) == Some(*scope),
            Self::AnyActive => ActivationScope::of(status).is_some(),
            Self::BelowNetwork => {
                *status == PluginStatus::Inactive
                    || ActivationScope::of(status) == Some(ActivationScope::Site)
            }
            Self::AnyRegular => status.is_regular(),
            Self::ActiveOnSubsite(_) | Self::InactiveOnSubsite(_) => false,
            Self::Package {
                scope,
                file: want_file,
                version: want_version,
            } => {
                let status_ok = match scope {
                    Some(scope) => ActivationScope::of(status) == Some(*scope),
                    None => *status == PluginStatus::Inactive,
                };
                status_ok && file == want_file && version == want_version
            }
        }
    }
}

impl std::fmt::Display for Expect {
    /// The state, as messages say it (a package's main file and version
    /// quoted, as [`Observed`] shows the site's, so a mismatch reads side
    /// by side).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (status, package) = match self {
            Self::Absent => ("not installed", None),
            Self::Inactive => ("inactive", None),
            Self::Active(ActivationScope::Site) | Self::AnyActive => ("active", None),
            Self::Active(ActivationScope::Network) => ("network-active", None),
            Self::AnyRegular => ("installed", None),
            Self::BelowNetwork => ("inactive or active", None),
            Self::ActiveOnSubsite(id) => return write!(f, "active on site {id}"),
            Self::InactiveOnSubsite(id) => return write!(f, "not active on site {id}"),
            Self::Package {
                scope,
                file,
                version,
            } => {
                let status = if scope.is_some() {
                    "active"
                } else {
                    "inactive"
                };
                (status, Some((file, version)))
            }
        };
        f.write_str(status)?;
        let Some((file, version)) = package else {
            return Ok(());
        };
        write!(f, " ({}", quoted(file))?;
        match version {
            Some(version) => write!(f, ", version {})", quoted(version)),
            None => f.write_str(", no version)"),
        }
    }
}

/// The state step `action` must find (plan §6.4 drift): the read that
/// verified the previous step, or the apply's first read, must show it. A
/// network activation also starts from a site activation (`--network`
/// widens it, P10.2).
///
/// # Arguments
///
/// * `action` - The step's action
/// * `verify` - The step's predicate (for `install --force`: the scope it
///   keeps)
pub(crate) fn expect_before(action: &Action, verify: Verify) -> Expect {
    match action {
        Action::Deactivate { scope, .. } => Expect::Active(*scope),
        Action::Activate {
            scope: ActivationScope::Network,
            ..
        } => Expect::BelowNetwork,
        Action::Activate { .. }
        | Action::Uninstall { .. }
        | Action::Reset { .. }
        | Action::Delete { .. } => Expect::Inactive,
        // Its subsite precondition is `subsite_before`'s, from another read.
        Action::Own { .. } | Action::DeactivateSubsite { .. } => Expect::AnyRegular,
        Action::HealthCheck { .. } => Expect::AnyActive,
        Action::Install {
            mode: InstallMode::Fresh,
            ..
        } => Expect::Absent,
        Action::Install {
            mode: InstallMode::Replace,
            ..
        } => match verify {
            Verify::Installed(Some(scope)) => Expect::Active(scope),
            _ => Expect::Inactive,
        },
    }
}

/// The state a deactivation on another site of the network must find
/// there (`SUBSITE_ACTIVATIONS`), besides [`expect_before`]'s.
///
/// # Arguments
///
/// * `action` - The step's action
///
/// # Returns
///
/// `None` for every other action.
pub(crate) fn subsite_before(action: &Action) -> Option<Expect> {
    match action {
        Action::DeactivateSubsite { subsite, .. } => Some(Expect::ActiveOnSubsite(subsite.id)),
        _ => None,
    }
}

/// The state a step must leave, when a read can show it.
///
/// # Arguments
///
/// * `verify` - The step's predicate
/// * `package` - The package an install step installs
///
/// # Returns
///
/// `None` for `Owned` and `Boots` (not plugin-list predicates) and for an
/// install predicate without its package (never guessed).
pub(crate) fn expect_after(verify: Verify, package: Option<&PluginPackage>) -> Option<Expect> {
    match verify {
        Verify::Inactive => Some(Expect::Inactive),
        Verify::Absent => Some(Expect::Absent),
        Verify::Active(scope) => Some(Expect::Active(scope)),
        Verify::InactiveOnSubsite(id) => Some(Expect::InactiveOnSubsite(id)),
        Verify::Installed(scope) => package.map(|package| Expect::Package {
            scope,
            file: package.main_file().to_string(),
            version: package.headers().version.clone(),
        }),
        Verify::Owned | Verify::Boots => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::model::Cause;
    use crate::wp::{CommandOutput, DeactivateMode, Slug, parse};

    /// A slug.
    fn slug(text: &str) -> Slug {
        Slug::new(text).unwrap()
    }

    /// What a list holding `a/a.php` with `status` (version `1.0`) shows
    /// for `a`; `None` for an empty list.
    fn seen(status: Option<&str>) -> Observed {
        let json = status.map_or_else(
            || "[]".to_string(),
            |status| {
                format!(
                    r#"[{{"name":"a","status":"{status}","version":"1.0","file":"a/a.php","title":"A"}}]"#
                )
            },
        );
        let list = parse::plugin_list(&CommandOutput::new(0, json.as_bytes(), b""))
            .unwrap()
            .value;
        Observed::of(&list.find(&slug("a")))
    }

    #[test]
    fn lookups_become_observations_and_never_read_as_absent() {
        assert_eq!(seen(None), Observed::Absent);
        assert_eq!(
            seen(Some("active")),
            Observed::Installed {
                status: PluginStatus::Active,
                version: Some("1.0".into()),
                file: "a/a.php".into(),
            }
        );
        // A must-use `a.php` may hide a regular `a`.
        let json = r#"[{"name":"a","status":"must-use","version":"","file":"a.php","title":"A"}]"#;
        let list = parse::plugin_list(&CommandOutput::new(0, json.as_bytes(), b""))
            .unwrap()
            .value;
        assert_eq!(
            Observed::of(&list.find(&slug("a"))),
            Observed::Undetermined(Undetermined::Shadowed)
        );
        assert_eq!(
            Observed::of(&Lookup::Unreadable { count: 1 }),
            Observed::Undetermined(Undetermined::Unreadable)
        );
        assert_eq!(
            Observed::of(&Lookup::Ambiguous(Vec::new())),
            Observed::Undetermined(Undetermined::Ambiguous)
        );
    }

    #[test]
    fn observations_are_described_with_site_text_escaped() {
        assert_eq!(Observed::Absent.to_string(), "not installed");
        let installed = Observed::Installed {
            status: PluginStatus::Inactive,
            version: Some("1\u{1b}".into()),
            file: "a/a.php".into(),
        };
        assert_eq!(
            installed.to_string(),
            "inactive ('a/a.php', version '1\\u{1b}')"
        );
        let unversioned = Observed::Installed {
            status: PluginStatus::Active,
            version: None,
            file: "a/a.php".into(),
        };
        assert_eq!(unversioned.to_string(), "active ('a/a.php', no version)");
        assert_eq!(
            Observed::Undetermined(Undetermined::Ambiguous).to_string(),
            "undetermined: several plugins match the slug"
        );
    }

    #[test]
    fn expected_states_are_described_like_observations() {
        let package = |scope, version: Option<&str>| Expect::Package {
            scope,
            file: "a/a.php".into(),
            version: version.map(str::to_string),
        };
        let table = [
            (Expect::Absent, "not installed"),
            (Expect::Inactive, "inactive"),
            (Expect::Active(ActivationScope::Site), "active"),
            (Expect::Active(ActivationScope::Network), "network-active"),
            (Expect::AnyActive, "active"),
            (Expect::AnyRegular, "installed"),
            (
                package(None, Some("2.0")),
                "inactive ('a/a.php', version '2.0')",
            ),
            (
                package(Some(ActivationScope::Site), None),
                "active ('a/a.php', no version)",
            ),
            (
                package(None, Some("2\u{1b}")),
                "inactive ('a/a.php', version '2\\u{1b}')",
            ),
        ];
        for (expect, text) in table {
            assert_eq!(expect.to_string(), text, "{expect:?}");
        }
    }

    #[test]
    fn each_state_holds_exactly_for_its_statuses() {
        let package = |scope| Expect::Package {
            scope,
            file: "a/a.php".into(),
            version: Some("1.0".into()),
        };
        let site = Some(ActivationScope::Site);
        let network = Some(ActivationScope::Network);
        // (state, [absent, inactive, active, active-network, must-use, undetermined])
        let table: [(Expect, [bool; 6]); 9] = [
            (Expect::Absent, [true, false, false, false, false, false]),
            (Expect::Inactive, [false, true, false, false, false, false]),
            (
                Expect::Active(ActivationScope::Site),
                [false, false, true, false, false, false],
            ),
            (
                Expect::Active(ActivationScope::Network),
                [false, false, false, true, false, false],
            ),
            (Expect::AnyActive, [false, false, true, true, false, false]),
            (Expect::AnyRegular, [false, true, true, true, false, false]),
            (package(None), [false, true, false, false, false, false]),
            (package(site), [false, false, true, false, false, false]),
            (package(network), [false, false, false, true, false, false]),
        ];
        let observed = [
            seen(None),
            seen(Some("inactive")),
            seen(Some("active")),
            seen(Some("active-network")),
            // A must-use row as a list never shows it for a slug (it
            // shadows): the state alone must not match.
            Observed::Installed {
                status: PluginStatus::MustUse,
                version: Some("1.0".into()),
                file: "a/a.php".into(),
            },
            Observed::Undetermined(Undetermined::Ambiguous),
        ];
        for (expect, row) in table {
            for (observed, want) in observed.iter().zip(row) {
                assert_eq!(expect.holds(observed), want, "{expect:?} on {observed:?}");
            }
        }
    }

    #[test]
    fn an_installed_package_must_match_its_file_and_version() {
        let inactive = seen(Some("inactive"));
        let expect = |file: &str, version: Option<&str>| Expect::Package {
            scope: None,
            file: file.into(),
            version: version.map(str::to_string),
        };
        assert!(expect("a/a.php", Some("1.0")).holds(&inactive));
        assert!(!expect("a/other.php", Some("1.0")).holds(&inactive));
        assert!(!expect("a/a.php", Some("1.1")).holds(&inactive));
        assert!(!expect("a/a.php", None).holds(&inactive));
    }

    #[test]
    fn each_action_has_its_precondition() {
        let a = slug("a");
        let site = ActivationScope::Site;
        let cases = [
            (
                Action::Deactivate {
                    slug: a.clone(),
                    scope: ActivationScope::Network,
                    mode: DeactivateMode::Load,
                    cause: Cause::Requested,
                },
                Verify::Inactive,
                Expect::Active(ActivationScope::Network),
            ),
            (
                Action::Activate {
                    slug: a.clone(),
                    scope: site,
                    cause: Cause::Requested,
                },
                Verify::Active(site),
                Expect::Inactive,
            ),
            (
                Action::Uninstall { slug: a.clone() },
                Verify::Absent,
                Expect::Inactive,
            ),
            (
                Action::Reset { slug: a.clone() },
                Verify::Inactive,
                Expect::Inactive,
            ),
            (
                Action::Delete { slug: a.clone() },
                Verify::Absent,
                Expect::Inactive,
            ),
            (
                Action::Own {
                    slug: a.clone(),
                    check: crate::ops::model::OwnCheck::OwnerGroup,
                    repair: true,
                },
                Verify::Owned,
                Expect::AnyRegular,
            ),
            (
                Action::HealthCheck { slug: a.clone() },
                Verify::Boots,
                Expect::AnyActive,
            ),
            (
                Action::Install {
                    slug: a.clone(),
                    source: 0,
                    mode: InstallMode::Fresh,
                },
                Verify::Installed(None),
                Expect::Absent,
            ),
            (
                Action::Install {
                    slug: a.clone(),
                    source: 0,
                    mode: InstallMode::Replace,
                },
                Verify::Installed(Some(site)),
                Expect::Active(site),
            ),
            (
                Action::Install {
                    slug: a,
                    source: 0,
                    mode: InstallMode::Replace,
                },
                Verify::Installed(None),
                Expect::Inactive,
            ),
        ];
        for (action, verify, want) in cases {
            assert_eq!(expect_before(&action, verify), want, "{action:?}");
        }
    }

    #[test]
    fn list_predicates_map_and_others_are_not_list_predicates() {
        let site = ActivationScope::Site;
        assert_eq!(expect_after(Verify::Inactive, None), Some(Expect::Inactive));
        assert_eq!(expect_after(Verify::Absent, None), Some(Expect::Absent));
        assert_eq!(
            expect_after(Verify::Active(site), None),
            Some(Expect::Active(site))
        );
        assert_eq!(expect_after(Verify::Owned, None), None);
        assert_eq!(expect_after(Verify::Boots, None), None);
        // An install predicate needs its package: never guessed.
        assert_eq!(expect_after(Verify::Installed(None), None), None);
    }

    #[test]
    fn an_install_predicate_takes_the_packages_main_file_and_version() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.zip");
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        writer
            .start_file("a/a.php", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer
            .write_all(b"<?php\n/*\n * Plugin Name: A\n * Version: 2.0\n */\n")
            .unwrap();
        std::fs::write(&path, writer.finish().unwrap().into_inner()).unwrap();
        let hints = crate::PluginHints::new(Vec::new()).unwrap();
        let package = PluginPackage::inspect(&path, &hints).unwrap();
        let site = Some(ActivationScope::Site);
        assert_eq!(
            expect_after(Verify::Installed(site), Some(&package)),
            Some(Expect::Package {
                scope: site,
                file: "a/a.php".into(),
                version: Some("2.0".into()),
            })
        );
    }
}
