//! The lifecycle methods' arguments (plan §11, P7.5): `activate`,
//! `deactivate`, `uninstall`, `reset`, `deletePlugins` and `ownership`
//! read their options strictly into the library's
//! [`OperationRequest`] — the same requests the CLI's `apvm wp …`
//! commands build, so both plan and apply the same way.
//!
//! No method asks for a confirmation: a call is the intent (plan §11 "No
//! prompts"), and `dryRun: true` returns the plan instead of applying it.
//! `lockWaitSecs` is the CLI's `--lock-wait`: how long a site's apply
//! waits for a busy site lock before `site_locked`.

use std::time::Duration;

use apvm_sites::ops::model::{Activation, OperationRequest, PlanOptions, PluginSelection};
use napi::bindgen_prelude::Unknown;
use napi_derive::napi;

use crate::sites_input::{Fields, present};
use crate::sites_query::read_selection;

/// The longest `lockWaitSecs` (a day), as the CLI's `--lock-wait`.
pub const MAX_LOCK_WAIT_SECS: u32 = 86_400;

/// A lifecycle method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// `activate()`.
    Activate,
    /// `deactivate()`.
    Deactivate,
    /// `uninstall()`.
    Uninstall,
    /// `reset()`.
    Reset,
    /// `deletePlugins()`.
    Delete,
    /// `ownership()`.
    Ownership,
}

impl Verb {
    /// The method, for messages (`deletePlugins()`).
    pub const fn method(self) -> &'static str {
        match self {
            Self::Activate => "activate()",
            Self::Deactivate => "deactivate()",
            Self::Uninstall => "uninstall()",
            Self::Reset => "reset()",
            Self::Delete => "deletePlugins()",
            Self::Ownership => "ownership()",
        }
    }

    /// The keys its options may have.
    const fn keys(self) -> &'static [&'static str] {
        match self {
            Self::Activate => &[
                "network",
                "keepSiblings",
                "healthCheck",
                "dryRun",
                "lockWaitSecs",
            ],
            Self::Deactivate => &["noLoad", "dryRun", "lockWaitSecs"],
            Self::Uninstall | Self::Delete => &["allowFileMods", "dryRun", "lockWaitSecs"],
            Self::Reset => &[
                "activate",
                "keepSiblings",
                "allowFileMods",
                "dryRun",
                "lockWaitSecs",
            ],
            Self::Ownership => &["fix", "dryRun", "lockWaitSecs"],
        }
    }
}

/// `activate()`'s options.
///
/// # TypeScript
///
/// ```typescript
/// await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, { keepSiblings: true });
/// ```
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_lifecycle`"
)]
pub struct JsActivateOptions {
    /// Network-activate (multisite only; on a single site every item is
    /// `invalid_input`). Default `false`.
    pub network: Option<bool>,
    /// Keep an active sibling (BackWPup free next to pro) active instead
    /// of switching it off first, and allow activating siblings together.
    /// Default `false`: the sibling is switched off.
    pub keep_siblings: Option<bool>,
    /// Check that WordPress still boots after each activation. Default
    /// `true`.
    pub health_check: Option<bool>,
    /// Return the plan; change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// `deactivate()`'s options.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_lifecycle`"
)]
pub struct JsDeactivateOptions {
    /// Deactivate without loading the plugin (for one that crashes
    /// WordPress; its deactivation hook does not run). Default `false`.
    pub no_load: Option<bool>,
    /// Return the plan; change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// `uninstall()`'s and `deletePlugins()`'s options.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_lifecycle`"
)]
pub struct JsRemoveOptions {
    /// Change plugin files on sites that set `DISALLOW_FILE_MODS` (else
    /// their items are blocked, `file_mods_disallowed`). Default `false`.
    pub allow_file_mods: Option<bool>,
    /// Return the plan; change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// `reset()`'s options.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_lifecycle`"
)]
pub struct JsResetOptions {
    /// Activate each plugin again afterwards (then check that WordPress
    /// boots). Default `false`.
    pub activate: Option<bool>,
    /// With `activate`: keep an active sibling active instead of switching
    /// it off, and allow activating siblings together. Default `false`.
    pub keep_siblings: Option<bool>,
    /// Reset plugins on sites that set `DISALLOW_FILE_MODS` (a reset
    /// deletes the plugin's translation files). Default `false`.
    pub allow_file_mods: Option<bool>,
    /// Return the plan; change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// `ownership()`'s options.
#[napi(object)]
#[derive(Debug, Default)]
#[allow(
    dead_code,
    reason = "declares the TypeScript type; values are read by `sites_lifecycle`"
)]
pub struct JsOwnershipOptions {
    /// Repair as the site's identity (`chgrp`, `chmod g+…`), never as
    /// root; a foreign owner gets the commands an administrator can run.
    /// Default `false`: check only.
    pub fix: Option<bool>,
    /// Return the plan; change nothing. Default `false`.
    pub dry_run: Option<bool>,
    /// How long each site's apply waits for a busy site lock before
    /// `site_locked`, 0–86400 s (`0`: one try). Default 60.
    pub lock_wait_secs: Option<u32>,
}

/// A lifecycle call, read: what to plan, how, and whether to apply it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    /// The library's request.
    pub request: OperationRequest,
    /// What the planner allows (`allowFileMods`).
    pub options: PlanOptions,
    /// Return the plan instead of applying it.
    pub dry_run: bool,
    /// How long a site's apply waits for a busy lock (`None`: the
    /// manager's, 60 s).
    pub lock_wait: Option<Duration>,
}

/// The options as read: each flag given or not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Flags {
    /// `network`.
    network: bool,
    /// `keepSiblings`.
    keep_siblings: bool,
    /// `healthCheck` (`None`: not given, so on).
    health_check: Option<bool>,
    /// `noLoad`.
    no_load: bool,
    /// `activate` (`reset()`).
    activate: bool,
    /// `allowFileMods`.
    allow_file_mods: bool,
    /// `fix`.
    fix: bool,
    /// `dryRun`.
    dry_run: bool,
    /// `lockWaitSecs` (`None`: not given).
    lock_wait: Option<Duration>,
}

/// Read a lifecycle call's plugins and options.
///
/// # Arguments
///
/// * `verb` - The method
/// * `plugins` - The plugin selection argument
/// * `options` - The options argument (absent, `undefined`, `null`: none)
///
/// # Errors
///
/// A message for a missing or bad selection, a non-record, an unknown key
/// (another method's included), a wrong type, `lockWaitSecs` not a whole
/// number from 0 to [`MAX_LOCK_WAIT_SECS`], or `keepSiblings` without
/// `activate` on `reset()`.
pub fn read_operation(
    verb: Verb,
    plugins: Option<Unknown<'_>>,
    options: Option<Unknown<'_>>,
) -> Result<Operation, String> {
    let selection = read_selection(plugins, verb.method())?;
    operation(verb, selection, read_flags(verb, options)?)
}

/// Read `verb`'s options (only its own keys).
///
/// # Errors
///
/// A message for a non-record, an unknown key, a non-boolean flag or a
/// bad `lockWaitSecs`.
fn read_flags(verb: Verb, options: Option<Unknown<'_>>) -> Result<Flags, String> {
    let Some(value) = present(options)? else {
        return Ok(Flags::default());
    };
    let fields = Fields::read(value, verb.method(), "options.", verb.keys())?;
    let flag = |key: &str| fields.bool(key).map(|value| value.unwrap_or(false));
    Ok(Flags {
        network: flag("network")?,
        keep_siblings: flag("keepSiblings")?,
        health_check: fields.bool("healthCheck")?,
        no_load: flag("noLoad")?,
        activate: flag("activate")?,
        allow_file_mods: flag("allowFileMods")?,
        fix: flag("fix")?,
        dry_run: flag("dryRun")?,
        lock_wait: fields
            .integer("lockWaitSecs", MAX_LOCK_WAIT_SECS)?
            .map(|secs| Duration::from_secs(u64::from(secs))),
    })
}

/// The operation `verb` makes of `plugins` and `flags` (pure; each verb
/// reads only its own keys, so the others are `false`).
///
/// # Errors
///
/// `reset()` with `keepSiblings` but not `activate` (as the CLI's
/// `--keep-siblings` requires `--activate`).
fn operation(verb: Verb, plugins: PluginSelection, flags: Flags) -> Result<Operation, String> {
    let request = match verb {
        Verb::Activate => OperationRequest::Activate {
            plugins,
            activation: Activation {
                network: flags.network,
                keep_siblings: flags.keep_siblings,
            },
            health_check: flags.health_check.unwrap_or(true),
        },
        Verb::Deactivate => OperationRequest::Deactivate {
            plugins,
            no_load: flags.no_load,
        },
        Verb::Uninstall => OperationRequest::Uninstall { plugins },
        Verb::Reset if flags.keep_siblings && !flags.activate => {
            return Err(format!(
                "{}: `options.keepSiblings` needs `activate: true`",
                verb.method()
            ));
        }
        Verb::Reset => OperationRequest::Reset {
            plugins,
            reactivate: flags.activate,
            keep_siblings: flags.keep_siblings,
        },
        Verb::Delete => OperationRequest::Delete { plugins },
        Verb::Ownership => OperationRequest::Ownership {
            plugins,
            fix: flags.fix,
        },
    };
    Ok(Operation {
        request,
        options: PlanOptions {
            allow_file_mods: flags.allow_file_mods,
        },
        dry_run: flags.dry_run,
        lock_wait: flags.lock_wait,
    })
}

#[cfg(test)]
mod tests {
    use apvm_sites::ops::model::OperationKind;
    use apvm_sites::wp::Slug;

    use super::*;

    /// The selection `akismet`.
    fn akismet() -> PluginSelection {
        PluginSelection::Slugs(vec![Slug::new("akismet").unwrap()])
    }

    #[test]
    fn defaults_apply_with_a_health_check_and_never_allow_file_mods() {
        let run = operation(Verb::Activate, akismet(), Flags::default()).unwrap();
        assert_eq!(
            run,
            Operation {
                request: OperationRequest::Activate {
                    plugins: akismet(),
                    activation: Activation {
                        network: false,
                        keep_siblings: false,
                    },
                    health_check: true,
                },
                options: PlanOptions::default(),
                dry_run: false,
                lock_wait: None,
            }
        );
    }

    #[test]
    fn each_flag_reaches_its_request() {
        let flags = Flags {
            network: true,
            keep_siblings: true,
            health_check: Some(false),
            dry_run: true,
            lock_wait: Some(Duration::ZERO),
            ..Flags::default()
        };
        let run = operation(Verb::Activate, akismet(), flags).unwrap();
        assert!(run.dry_run);
        assert_eq!(run.lock_wait, Some(Duration::ZERO), "0: one try");
        assert_eq!(
            run.request,
            OperationRequest::Activate {
                plugins: akismet(),
                activation: Activation {
                    network: true,
                    keep_siblings: true,
                },
                health_check: false,
            }
        );
        let no_load = Flags {
            no_load: true,
            ..Flags::default()
        };
        assert_eq!(
            operation(Verb::Deactivate, akismet(), no_load)
                .unwrap()
                .request,
            OperationRequest::Deactivate {
                plugins: akismet(),
                no_load: true,
            }
        );
        let reset = Flags {
            activate: true,
            keep_siblings: true,
            allow_file_mods: true,
            ..Flags::default()
        };
        let run = operation(Verb::Reset, akismet(), reset).unwrap();
        assert_eq!(
            run.request,
            OperationRequest::Reset {
                plugins: akismet(),
                reactivate: true,
                keep_siblings: true,
            }
        );
        assert!(run.options.allow_file_mods);
        let fix = Flags {
            fix: true,
            ..Flags::default()
        };
        assert_eq!(
            operation(Verb::Ownership, akismet(), fix).unwrap().request,
            OperationRequest::Ownership {
                plugins: akismet(),
                fix: true,
            }
        );
    }

    #[test]
    fn every_verb_makes_its_operation_kind() {
        let kinds = [
            (Verb::Activate, OperationKind::Activate),
            (Verb::Deactivate, OperationKind::Deactivate),
            (Verb::Uninstall, OperationKind::Uninstall),
            (Verb::Reset, OperationKind::Reset),
            (Verb::Delete, OperationKind::Delete),
            (Verb::Ownership, OperationKind::Ownership),
        ];
        for (verb, kind) in kinds {
            let run = operation(verb, akismet(), Flags::default()).unwrap();
            assert_eq!(run.request.kind(), kind, "{verb:?}");
        }
    }

    #[test]
    fn reset_keeps_siblings_only_when_it_activates() {
        let flags = Flags {
            keep_siblings: true,
            ..Flags::default()
        };
        assert_eq!(
            operation(Verb::Reset, akismet(), flags),
            Err("reset(): `options.keepSiblings` needs `activate: true`".to_string())
        );
    }

    #[test]
    fn each_method_accepts_only_its_own_options() {
        assert_eq!(Verb::Delete.method(), "deletePlugins()");
        assert!(Verb::Activate.keys().contains(&"healthCheck"));
        assert!(!Verb::Activate.keys().contains(&"allowFileMods"));
        assert!(!Verb::Deactivate.keys().contains(&"network"));
        assert!(Verb::Reset.keys().contains(&"allowFileMods"));
        assert!(!Verb::Ownership.keys().contains(&"allowFileMods"));
        for verb in [
            Verb::Activate,
            Verb::Deactivate,
            Verb::Uninstall,
            Verb::Reset,
            Verb::Delete,
            Verb::Ownership,
        ] {
            assert!(verb.keys().contains(&"dryRun"), "{verb:?}");
            assert!(verb.keys().contains(&"lockWaitSecs"), "{verb:?}");
        }
    }
}
