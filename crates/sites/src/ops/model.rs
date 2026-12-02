//! The planner's vocabulary (plan §6.3, §6.7, §6.9, §8.1): what a caller
//! asks for ([`OperationRequest`]), what a site reports ([`SiteInput`]), and
//! the plan that comes back ([`SitePlan`]: one [`PlanItem`] per plugin, one
//! ordered list of [`Step`]s).
//!
//! Output types are `#[non_exhaustive]`: only the planner builds them, and
//! later phases add fields and variants.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use crate::error::Code;
use crate::package::PluginPackage;
use crate::problem::quoted;
use crate::wp::probe::{ResolvedWpUser, SiteProbe};
use crate::wp::{
    ActivationScope, DeactivateMode, InstallMode, PluginHeaders, PluginList, PluginStatus,
    SiteFacts, Slug, SubsiteActivations,
};

/// Which plugins of each site an operation acts on (plan §4.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSelection {
    /// These slugs (`<SLUG>…`), in the order given; repeats are ignored.
    Slugs(Vec<Slug>),
    /// Every installed plugin of this apvm project (`--project backwpup` →
    /// `backwpup` and/or `backwpup-pro`).
    Project(String),
    /// Every regular plugin installed on each site, except these (`--all
    /// [--exclude …]`); never must-use plugins or drop-ins.
    All {
        /// The slugs left out.
        exclude: Vec<Slug>,
    },
}

/// How plugins are activated (`--network`, `--keep-siblings`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Activation {
    /// Network-activate (multisite only; an input error on a single site).
    pub network: bool,
    /// Keep an active sibling active instead of switching it off (plan
    /// §6.9), and allow activating siblings together.
    pub keep_siblings: bool,
}

/// What an install does when the plugin is already installed (plan §6.7,
/// `--if-installed`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IfInstalled {
    /// Blocked (`already_installed`): nothing is destroyed silently.
    #[default]
    Fail,
    /// Skipped on purpose.
    Skip,
    /// `install --force`: files replaced, data and active state kept
    /// (`--force`).
    Replace,
    /// Uninstall (data and files), then a fresh install; reactivated when it
    /// was active.
    Reinstall,
}

/// A plugin to install (plan §6.7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageSource {
    /// A zip, inspected locally (`--zip FILE`); boxed, as packages are
    /// large next to a build's declaration.
    Zip(Box<PluginPackage>),
    /// An apvm build, made after the confirmation (plan D18): planned with
    /// the slug its builder declares, bound to the built package later
    /// ([`BatchPlan::bind`](super::plan::BatchPlan::bind)).
    Build {
        /// The apvm project (`backwpup`).
        project: String,
        /// The slug the variant installs to (`backwpup-pro`).
        slug: Slug,
        /// The variant (`pro-en`); `None` for a project without variants.
        variant: Option<String>,
    },
}

impl PackageSource {
    /// A zip source.
    ///
    /// # Arguments
    ///
    /// * `package` - The inspected zip
    pub fn zip(package: PluginPackage) -> Self {
        Self::Zip(Box::new(package))
    }

    /// The slug this source installs to.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidInput`](crate::Error::InvalidInput) when a zip's
    /// folder is not a [`Slug`] (inspection allows a few names WP-CLI
    /// commands cannot take).
    pub fn slug(&self) -> crate::Result<Slug> {
        match self {
            Self::Zip(package) => Slug::new(package.slug()),
            Self::Build { slug, .. } => Ok(slug.clone()),
        }
    }

    /// The variant this source is: a zip's detected variant, or a build's
    /// declared one. `None` when not applicable or undetermined.
    pub fn variant(&self) -> Option<&str> {
        match self {
            Self::Zip(package) => match package.variant() {
                crate::VariantDetection::Detected(name) => Some(name),
                _ => None,
            },
            Self::Build { variant, .. } => variant.as_deref(),
        }
    }
}

/// What to do on the selected sites (plan §8.1).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OperationRequest {
    /// `apvm wp install`.
    Install {
        /// The packages, in order.
        sources: Vec<PackageSource>,
        /// What happens to installed plugins.
        policy: IfInstalled,
        /// Activate after installing (`--activate`).
        activate: Option<Activation>,
        /// Check that WordPress boots after each activation.
        health_check: bool,
    },
    /// `apvm wp activate`.
    Activate {
        /// The plugins.
        plugins: PluginSelection,
        /// How.
        activation: Activation,
        /// Check that WordPress boots after each activation.
        health_check: bool,
    },
    /// `apvm wp deactivate`.
    Deactivate {
        /// The plugins.
        plugins: PluginSelection,
        /// Deactivate without loading the plugin (`--no-load`).
        no_load: bool,
    },
    /// `apvm wp uninstall`: data and files.
    Uninstall {
        /// The plugins.
        plugins: PluginSelection,
    },
    /// `apvm wp reset`: data only.
    Reset {
        /// The plugins.
        plugins: PluginSelection,
        /// Activate again afterwards (`--activate`).
        reactivate: bool,
        /// With `reactivate`: keep an active sibling active instead of
        /// switching it off, and allow activating siblings together
        /// (`--keep-siblings`, plan §6.9).
        keep_siblings: bool,
    },
    /// `apvm wp delete`: files only.
    Delete {
        /// The plugins.
        plugins: PluginSelection,
    },
    /// `apvm wp ownership`.
    Ownership {
        /// The plugins.
        plugins: PluginSelection,
        /// Repair, not only check (`--fix`).
        fix: bool,
    },
}

/// Which operation a plan carries out (for logs, locks and messages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OperationKind {
    /// `install`.
    Install,
    /// `activate`.
    Activate,
    /// `deactivate`.
    Deactivate,
    /// `uninstall`.
    Uninstall,
    /// `reset`.
    Reset,
    /// `delete`.
    Delete,
    /// `ownership`.
    Ownership,
}

impl OperationKind {
    /// The verb, as the CLI spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Activate => "activate",
            Self::Deactivate => "deactivate",
            Self::Uninstall => "uninstall",
            Self::Reset => "reset",
            Self::Delete => "delete",
            Self::Ownership => "ownership",
        }
    }
}

impl OperationRequest {
    /// Which operation this is.
    pub fn kind(&self) -> OperationKind {
        match self {
            Self::Install { .. } => OperationKind::Install,
            Self::Activate { .. } => OperationKind::Activate,
            Self::Deactivate { .. } => OperationKind::Deactivate,
            Self::Uninstall { .. } => OperationKind::Uninstall,
            Self::Reset { .. } => OperationKind::Reset,
            Self::Delete { .. } => OperationKind::Delete,
            Self::Ownership { .. } => OperationKind::Ownership,
        }
    }
}

/// Run options that change what the planner allows (plan §5.1 RUN).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanOptions {
    /// Change plugin files on sites that set `DISALLOW_FILE_MODS`
    /// (`--allow-file-mods`, plan §6.7).
    pub allow_file_mods: bool,
}

/// The site facts the planner needs (from the probe's
/// [`SiteFacts`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanFacts {
    /// A multisite: the network rules of plan §6.11 apply (network-only
    /// activations, other sites' activations before a removal or a
    /// network-wide switch).
    pub multisite: bool,
    /// `DISALLOW_FILE_MODS` is set (plan §6.7).
    pub disallow_file_mods: bool,
    /// `PHP_VERSION`, for `Requires PHP`.
    pub php_version: String,
    /// WordPress's version, for `Requires at least`.
    pub wp_version: String,
    /// No WordPress user may act on plugins and the site does not opt out
    /// (`wp_user_missing`, plan §6.16): lifecycle items are blocked.
    pub wp_user_missing: bool,
}

impl PlanFacts {
    /// The planner's facts from a whole probe: its site facts, and whether
    /// lifecycle commands lack a WordPress user (none resolved, and the
    /// site's `wp_user` is not `false`). The only constructor from a probe:
    /// the site facts alone cannot tell `wp_user_missing`, so there is no
    /// `From<&SiteFacts>` that would assume a user.
    ///
    /// # Arguments
    ///
    /// * `probe` - The site's probe
    pub fn of(probe: &SiteProbe) -> Self {
        let facts: &SiteFacts = &probe.facts;
        Self {
            multisite: facts.multisite,
            disallow_file_mods: facts.disallow_file_mods,
            php_version: facts.php_version.clone(),
            wp_version: facts.wp_version.clone(),
            wp_user_missing: probe.wp_user.is_none() && !probe.wp_user_off(),
        }
    }
}

/// The WordPress user a site's plugin changes act as (plan §6.16), as its
/// preflight probe found it; shown with the plan, never reused: `apply`
/// probes again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlanUser {
    /// This user (`--user=<ID>`).
    User(ResolvedWpUser),
    /// None, on purpose: the site's `wp_user` is `false`.
    Off,
    /// None is eligible (`wp_user_missing`): lifecycle items are blocked.
    Missing,
}

impl PlanUser {
    /// The user `probe` resolved, or why there is none.
    ///
    /// # Arguments
    ///
    /// * `probe` - The site's probe
    pub fn of(probe: &SiteProbe) -> Self {
        match &probe.wp_user {
            Some(user) => Self::User(user.clone()),
            None if probe.wp_user_off() => Self::Off,
            None => Self::Missing,
        }
    }
}

/// A variant detected on a site by its markers (plan §6.9).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SiteVariant {
    /// Exactly one marker matched: this variant.
    Known(String),
    /// The slug has variants, but no single marker matched (shown `pro-?`).
    Unknown,
}

impl std::fmt::Display for SiteVariant {
    /// The variant name, or `?` when unknown (escaped: it comes from hints).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(name) => f.write_str(&quoted(name)),
            Self::Unknown => f.write_str("unknown variant"),
        }
    }
}

/// What one site reports, read before planning (plan §4.4 Preflight).
///
/// Every field holds what was actually read: a read that fails (the
/// list, `REGULAR_PLUGINS`, a `Requires Plugins` read) is never filled
/// with an empty or guessed value; the site failed its preflight and is
/// left out of the batch's inputs ([`PendingReads`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteInput {
    /// The site's id.
    pub site: String,
    /// What the probe learned.
    pub facts: PlanFacts,
    /// `plugin list`.
    pub plugins: PluginList,
    /// `REGULAR_PLUGINS`, read when a plan asks for it
    /// ([`PendingReads::regular`]); without it a plugin a must-use plugin or
    /// drop-in may hide is undetermined ([`Undetermined::Shadowed`]).
    pub regular: Option<PluginList>,
    /// The variant of each installed slug that has variants (marker
    /// detection, P5.2), read for those an install asks for
    /// ([`PendingReads::variants`]): a slug here was read (a variant that
    /// cannot be told is [`SiteVariant::Unknown`]); a slug missing here has
    /// no variant shown.
    pub variants: BTreeMap<Slug, SiteVariant>,
    /// `Requires Plugins` of installed plugins (by the slug apvm names them
    /// with), read for those a plan asks for ([`PendingReads::requires`]):
    /// a slug here was read (an empty list requires nothing); a slug
    /// missing here was not read, so the plan asks for it.
    pub requires: BTreeMap<Slug, Vec<Slug>>,
    /// `PLUGIN_HEADERS`, read when a multisite plan activates an installed
    /// plugin that may be network-only ([`PendingReads::headers`]).
    pub headers: Option<PluginHeaders>,
    /// `SUBSITE_ACTIVATIONS`, read when a multisite plan removes a plugin
    /// or switches a sibling beyond this site ([`PendingReads::subsites`]):
    /// the other sites that activated it on their own are deactivated
    /// first (plan §6.9, §6.11).
    pub subsites: Option<SubsiteActivations>,
    /// The owner pre-check of each plugin a plan removes after an owner and
    /// group check ([`PendingReads::owners`], plan §6.5 pass 0): a slug
    /// here was checked; a [`OwnerPrecheck::Foreign`] one is blocked before
    /// any step runs.
    pub owners: BTreeMap<Slug, OwnerPrecheck>,
}

/// What the read-only owner pre-check before a removal found (plan §6.5
/// pass 0, §6.8): the owner listing of the plugin's folder, run at plan
/// time, so a removal that cannot succeed is blocked before its
/// deactivation (an active plugin is never switched off for a removal
/// that would then fail `ownership_unfixable`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnerPrecheck {
    /// Nothing known blocks the removal: every entry has the expected
    /// owner, the server's `find` cannot check owners (busybox; the removal
    /// is safe without it), or the site's `ownership` is `off`. The check
    /// before the removal still runs (and repairs a group).
    Clear,
    /// Entries of another owner, or a listing that failed (fails closed):
    /// the `ownership_unfixable` message, with the entries and the gated
    /// command an administrator can run.
    Foreign(String),
}

impl SiteInput {
    /// A site's input with no regular read, variants or dependencies.
    ///
    /// # Arguments
    ///
    /// * `site` - The site's id
    /// * `facts` - The probe's facts
    /// * `plugins` - `plugin list`
    pub fn new(site: impl Into<String>, facts: PlanFacts, plugins: PluginList) -> Self {
        Self {
            site: site.into(),
            facts,
            plugins,
            regular: None,
            variants: BTreeMap::new(),
            requires: BTreeMap::new(),
            headers: None,
            subsites: None,
            owners: BTreeMap::new(),
        }
    }
}

/// An installed plugin, as the plan saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Installed {
    /// Its status (regular, must-use or drop-in).
    pub status: PluginStatus,
    /// Its `Version` header.
    pub version: Option<String>,
    /// Its main file (raw text from the site: escape it before showing it).
    pub file: String,
    /// Its variant, when the slug has variants.
    pub variant: Option<SiteVariant>,
}

/// What a site has for a plugin when the plan was made (the "NOW" column).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Now {
    /// Not installed.
    Absent,
    /// Installed.
    Installed(Installed),
    /// The site's report cannot tell ([`BlockReason::Undetermined`]).
    Undetermined,
}

impl Now {
    /// The observed status, when installed.
    pub fn status(&self) -> Option<&PluginStatus> {
        match self {
            Self::Installed(installed) => Some(&installed.status),
            _ => None,
        }
    }
}

/// Why a plugin's state cannot be determined (never read as "absent", plan
/// §9).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Undetermined {
    /// A status this build does not know (raw text).
    UnknownStatus(String),
    /// Several plugins match the slug ([`Lookup::Ambiguous`](crate::wp::Lookup::Ambiguous)).
    Ambiguous,
    /// On a multisite, the `PLUGIN_HEADERS` read does not list the plugin's
    /// file, so whether it is network-only (activated with `--network`)
    /// cannot be told.
    NetworkOnlyUnknown,
    /// It is active on another site of the network, whose URL apvm cannot
    /// pass to WP-CLI as `--url` to deactivate it there first.
    SubsiteUnreachable {
        /// The site's blog ID.
        id: NonZeroU64,
    },
    /// A sibling that conflicts when active is active on another site of
    /// the network, which a network activation would reach, and apvm
    /// cannot pass that site's URL to WP-CLI as `--url` to switch it off
    /// there.
    SiblingSubsiteUnreachable {
        /// The sibling.
        sibling: Slug,
        /// The site's blog ID.
        id: NonZeroU64,
    },
    /// A must-use plugin or drop-in may hide it, and no `REGULAR_PLUGINS`
    /// read resolved it ([`SiteInput::regular`]).
    Shadowed,
    /// A plugin whose file name is not valid UTF-8 may match it.
    Unreadable,
    /// It is listed, but apvm cannot name it in a command.
    Unnameable,
    /// It would be activated next to a sibling that conflicts when active,
    /// and whether that sibling is active (to switch it off) cannot be
    /// told.
    Sibling {
        /// The sibling.
        sibling: Slug,
        /// Why its state cannot be told.
        why: Box<Undetermined>,
    },
}

impl std::fmt::Display for Undetermined {
    /// Why, in words.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownStatus(status) => write!(f, "unknown status {}", quoted(status)),
            Self::Ambiguous => f.write_str("several plugins match the slug"),
            Self::NetworkOnlyUnknown => {
                f.write_str("whether it is network-only cannot be read from its headers")
            }
            Self::SubsiteUnreachable { id } => write!(
                f,
                "it is active on site {id} of the network, whose URL apvm cannot pass to WP-CLI"
            ),
            Self::SiblingSubsiteUnreachable { sibling, id } => write!(
                f,
                "sibling {} is active on site {id} of the network, whose URL apvm cannot pass \
                 to WP-CLI to switch it off there",
                quoted(sibling.as_str())
            ),
            Self::Shadowed => f.write_str("a must-use plugin or drop-in may hide it"),
            Self::Unreadable => {
                f.write_str("a plugin whose file name is not valid UTF-8 may match the slug")
            }
            Self::Unnameable => f.write_str("apvm cannot name it in a WP-CLI command"),
            Self::Sibling { sibling, why } => write!(
                f,
                "cannot tell whether sibling {} is active to switch it off ({why})",
                quoted(sibling.as_str())
            ),
        }
    }
}

/// Which variants or siblings conflict (`variant_conflict`, plan §6.9).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum VariantConflict {
    /// Several sources install this one slug (`--variants pro-de,pro-en`,
    /// or two different zips of one plugin).
    SameSlug {
        /// The sources' variants (`?` when not applicable or unknown), in
        /// source order.
        variants: Vec<String>,
        /// The sources as named when a variant does not tell them apart: a
        /// zip's file (quoted, escaped) and version (`'a.zip' 1.0`), a
        /// build's project and variant (`backwpup pro-de`), in source
        /// order.
        packages: Vec<String>,
    },
    /// Siblings that conflict when active would be activated together,
    /// without `--keep-siblings`.
    Siblings {
        /// The siblings, in request order.
        slugs: Vec<Slug>,
    },
}

/// Why an item is not attempted (`blocked`, plan §4.5).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BlockReason {
    /// Not installed, and the operation needs it (activate, reset).
    NotInstalled,
    /// Installed, and `--if-installed fail` refuses to touch it.
    AlreadyInstalled,
    /// A must-use plugin or drop-in (plan §4.3).
    Unmanaged(PluginStatus),
    /// The site's report cannot tell.
    Undetermined(Undetermined),
    /// Variants or siblings conflict.
    VariantConflict(VariantConflict),
    /// The site sets `DISALLOW_FILE_MODS`, and the item changes files.
    FileModsDisallowed,
    /// `--network` on a site that is not a multisite.
    NetworkOnSingleSite,
    /// The item runs WP-CLI lifecycle commands, and no WordPress user may
    /// act on plugins (plan §6.16).
    WpUserMissing,
    /// The plugins it activates require each other in a cycle (or require
    /// a plugin in one).
    DependencyCycle {
        /// Every plugin left without an activation order, in item order.
        members: Vec<Slug>,
    },
    /// The owner pre-check found entries of another owner (plan §6.5 pass
    /// 0, [`OwnerPrecheck::Foreign`]): the removal cannot succeed, so
    /// nothing of the item runs. The message names the entries and the
    /// gated command an administrator can run.
    OwnershipUnfixable(String),
    /// The package's `Requires PHP` / `Requires at least` is above the
    /// site's (plan §6.7): WordPress refuses to install it, and a
    /// reinstall would remove the plugin and its data first.
    RequirementsUnmet(Vec<Requirement>),
}

/// A package requirement the site does not meet (WordPress's own checks,
/// plan §6.7).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Requirement {
    /// `Requires PHP` is above the site's PHP.
    Php {
        /// The package's `Requires PHP`, quoted and escaped.
        required: String,
        /// The site's PHP, quoted and escaped.
        site: String,
    },
    /// `Requires at least` is above the site's WordPress.
    WordPress {
        /// The package's `Requires at least`, quoted and escaped.
        required: String,
        /// The site's WordPress, quoted and escaped.
        site: String,
    },
}

impl std::fmt::Display for Requirement {
    /// `PHP '9.0' (the site runs '8.4.26')`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (what, required, site) = match self {
            Self::Php { required, site } => ("PHP", required, site),
            Self::WordPress { required, site } => ("WordPress", required, site),
        };
        write!(f, "{what} {required} (the site runs {site})")
    }
}

impl BlockReason {
    /// The stable code (plan §4.5).
    pub fn code(&self) -> Code {
        match self {
            Self::NotInstalled => Code::NotInstalled,
            Self::AlreadyInstalled => Code::AlreadyInstalled,
            Self::Unmanaged(_) => Code::UnmanagedPlugin,
            Self::Undetermined(_) => Code::Undetermined,
            Self::VariantConflict(_) => Code::VariantConflict,
            Self::FileModsDisallowed => Code::FileModsDisallowed,
            Self::NetworkOnSingleSite => Code::InvalidInput,
            Self::WpUserMissing => Code::WpUserMissing,
            Self::DependencyCycle { .. } => Code::DependencyCycle,
            Self::OwnershipUnfixable(_) => Code::OwnershipUnfixable,
            Self::RequirementsUnmet(_) => Code::RequirementsUnmet,
        }
    }
}

impl std::fmt::Display for BlockReason {
    /// The reason, in words (no front-end remedy).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInstalled => f.write_str("not installed"),
            Self::AlreadyInstalled => f.write_str("already installed"),
            Self::Unmanaged(status) => write!(f, "a {status} plugin, which apvm never changes"),
            Self::Undetermined(why) => write!(f, "undetermined: {why}"),
            Self::VariantConflict(VariantConflict::SameSlug { variants, packages }) => {
                if variants.iter().any(|variant| variant == "?") {
                    write!(
                        f,
                        "several sources install this slug: {}",
                        packages.join(", ")
                    )
                } else {
                    let variants = variants.join(", ");
                    write!(f, "several sources install this slug (variants {variants})")
                }
            }
            Self::VariantConflict(VariantConflict::Siblings { slugs }) => write!(
                f,
                "siblings that conflict when active would be activated together: {}",
                join(slugs)
            ),
            Self::FileModsDisallowed => f.write_str("the site sets DISALLOW_FILE_MODS"),
            Self::NetworkOnSingleSite => f.write_str("network activation needs a multisite"),
            Self::WpUserMissing => f.write_str("no WordPress user may act on plugins"),
            Self::DependencyCycle { members } => {
                write!(
                    f,
                    "no activation order: dependency cycle among {}",
                    join(members)
                )
            }
            Self::OwnershipUnfixable(message) => f.write_str(message),
            Self::RequirementsUnmet(requirements) => {
                let each: Vec<String> = requirements.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "the package requires {}, so WordPress would refuse it",
                    each.join(" and ")
                )
            }
        }
    }
}

/// Why an item is skipped on purpose (`skipped`, plan §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// Not installed: nothing to deactivate, uninstall, delete or check.
    NotInstalled,
    /// Installed, and `--if-installed skip`.
    AlreadyInstalled,
    /// `apvm wp ownership` on a site whose `ownership` policy is `off`
    /// (plan §6.8: skip everything): nothing is checked, and no lock is
    /// taken.
    OwnershipOff,
}

/// What the plan does with an item.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Disposition {
    /// Its steps run ([`SitePlan::steps_of`]).
    Act,
    /// Already in the requested state (`no-op`).
    NoOp,
    /// Skipped on purpose.
    Skipped(SkipReason),
    /// Not attempted.
    Blocked(BlockReason),
}

/// What the plan tells the user about an item (plan §6.9: apvm states what
/// a family's own guards will do).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlanNote {
    /// This active sibling is deactivated first (a switch; needs
    /// confirmation, `network_switch` when it reaches beyond this site).
    /// Not undone: if the switch is done and the activation or its boot
    /// check then fails, the sibling stays off and the plugin is not
    /// active (plan §6.9).
    Switch {
        /// The sibling.
        sibling: Slug,
        /// Where it is switched off.
        reach: SiblingReach,
    },
    /// This sibling stays active next to the plugin (`--keep-siblings`, or
    /// a restored activation): only one edition runs per request.
    SiblingStaysActive {
        /// The sibling.
        sibling: Slug,
        /// Where it stays active next to the plugin.
        reach: SiblingReach,
    },
    /// This sibling stays active, so the family's uninstall guard keeps the
    /// data both use.
    SharedDataKept {
        /// The sibling.
        sibling: Slug,
    },
    /// This sibling is installed but not active (or deactivated in this
    /// batch), so the data it shares is removed.
    SharedDataRemoved {
        /// The sibling.
        sibling: Slug,
    },
    /// Whether this sibling is active cannot be told, so whether the data
    /// it shares is kept or removed cannot either.
    SharedDataUnknown {
        /// The sibling.
        sibling: Slug,
        /// Why its state cannot be told.
        why: Undetermined,
    },
    /// The install replaces one variant with another ("pro-de 5.7.6 →
    /// pro-en 5.7.7").
    VariantReplaced {
        /// The variant on the site.
        from: SiteVariant,
        /// Its version.
        from_version: Option<String>,
        /// The variant installed.
        to: String,
        /// The package's version (a build's once bound).
        to_version: Option<String>,
    },
    /// A reinstall, or a removal that activates the plugin again (`reset
    /// --activate`), on a multisite deactivates the plugin on these sites
    /// of the network, which had activated it on their own (plan §6.11),
    /// and does not activate it there again.
    SubsiteActivationsNotRestored {
        /// Their blog IDs, ascending.
        sites: Vec<NonZeroU64>,
    },
}

/// Where a conflicting sibling is active, as a family note names it (plan
/// §6.9, §6.11): on a single site, always this site alone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SiblingReach {
    /// Network-active: on every site of the network.
    pub network: bool,
    /// Active on this site (its own `active_plugins`).
    pub here: bool,
    /// Other sites of the network that activated it on their own and that
    /// the plugin's network activation reaches, by blog ID, ascending.
    pub sites: Vec<NonZeroU64>,
    /// `switch` of a network-active sibling for a site activation: the
    /// other sites that also activated it on their own, by blog ID,
    /// ascending. A network deactivation leaves their own activation on,
    /// so the sibling stays active there.
    pub kept: Vec<NonZeroU64>,
}

impl SiblingReach {
    /// The reach of a sibling active in `scope` as the current site's
    /// `plugin list` shows it (no other site known yet).
    ///
    /// # Arguments
    ///
    /// * `scope` - Where it is active
    pub fn of(scope: ActivationScope) -> Self {
        Self {
            network: scope == ActivationScope::Network,
            here: scope == ActivationScope::Site,
            sites: Vec::new(),
            kept: Vec::new(),
        }
    }

    /// Whether it is this site alone (the single-site case).
    pub fn is_here_only(&self) -> bool {
        self.here && !self.network && self.sites.is_empty()
    }

    /// Whether it reaches beyond this site (network-wide, or other sites).
    pub fn beyond_here(&self) -> bool {
        self.network || !self.sites.is_empty()
    }
}

/// Something about a site's plan worth telling the user; it blocks nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PlanWarning {
    /// `--all`: a regular plugin apvm cannot name in a command (escaped
    /// file).
    Unmanageable {
        /// Its main file, quoted and escaped.
        file: String,
    },
    /// `--all`: plugins whose name WP-CLI could not print.
    UnreadableRows {
        /// How many.
        count: usize,
    },
    /// `--all`: a plugin of a status this build does not know.
    UnknownStatus {
        /// Its main file, quoted and escaped.
        file: String,
        /// The status, raw.
        status: String,
    },
    /// `--project`/`--all` selected nothing on this site.
    NothingSelected,
    /// An `--exclude` slug that `--all` did not select on this site.
    ExcludedNotSelected {
        /// The slug.
        slug: Slug,
    },
    /// A plugin the plan activates requires one that is neither active nor
    /// activated in this batch (WordPress may refuse the activation).
    MissingDependency {
        /// The plugin.
        plugin: Slug,
        /// The dependency (WordPress's dependency slug).
        dependency: Slug,
    },
    /// Plugins the plan deactivates require each other in a cycle; they
    /// are deactivated in item order.
    DeactivationCycle {
        /// The plugins, in item order.
        members: Vec<Slug>,
    },
    /// The same package was given more than once; it is installed once
    /// (one warning per package, however many copies).
    DuplicateSource {
        /// The slug.
        slug: Slug,
        /// How many times it was given (2 or more).
        copies: usize,
    },
    /// A `--no-load` deactivation skips by WP-CLI's plugin name, which
    /// other plugins share ([`PluginList::sharing_wp_cli_name`]): they are
    /// not loaded during it either (plan P4.1).
    NoLoadSkipsOthers {
        /// The plugin deactivated.
        slug: Slug,
        /// The name `--skip-plugins` gets.
        name: Slug,
        /// The other plugins' main files, quoted and escaped.
        files: Vec<String>,
    },
    /// On a multisite, a restored site activation of a network-only
    /// plugin is a network activation (`--network`): WordPress activates
    /// such a plugin network-wide only (plan §3.5, §6.11), so a plugin
    /// that was active on this site alone becomes active on every site.
    NetworkOnlyRestore {
        /// The plugin.
        slug: Slug,
    },
    /// Batch level: sites of one server whose probes found the same
    /// plugins directory (its physical path), so one WordPress install
    /// under several names (plan §4.2, P6.4), with one site lock path (one
    /// `remote_tmp_dir`). They share the lock, so they are changed one
    /// after the other; the operation runs once per site. (With different
    /// lock paths they are not planned: a preflight failure each.)
    SameInstall {
        /// The site ids, at least two, in target order.
        sites: Vec<String>,
        /// The plugins directory's physical path.
        plugins_dir: String,
    },
}

/// Why a deactivation or activation step is there.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cause {
    /// The plugin is the item's target (or pass 1 of its removal).
    Requested,
    /// An active sibling is switched off for the item's activation: in pass
    /// 1 when the activation is the item's first step, else right before
    /// it (plan §6.3), so a failed install or removal leaves the sibling
    /// active and its shared data kept. A failed activation or boot check
    /// after a done switch leaves the sibling off: there is no rollback
    /// (plan §6.9).
    Switch,
    /// Pass 1 of a reinstall.
    Reinstall,
    /// It was active before a reinstall or reset, so it is activated again
    /// (no switch: it was active next to its siblings before). A reset of
    /// an inactive plugin with `--activate` is `Requested`.
    Restore,
}

/// Which ownership check a step runs (plan §6.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnCheck {
    /// Owner and group only: before a removal (a foreign-owned tree cannot
    /// be deleted by the identity).
    OwnerGroup,
    /// Owner, group and group bits: after an install, and `apvm wp
    /// ownership`.
    Full,
}

/// One remote action of a plan (plan §6.4: one step = one remote command
/// and one predicate).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Action {
    /// `wp --url=<subsite> plugin deactivate <slug>`, for another site of
    /// the network that activated the plugin on its own (plan §6.11): pass
    /// 1 of a removal on a multisite, or a switch of a conflicting sibling
    /// before a network activation (plan §6.9).
    DeactivateSubsite {
        /// The plugin.
        slug: Slug,
        /// Where it is active.
        subsite: SubsiteRef,
        /// Why ([`Cause::Requested`], [`Cause::Reinstall`], or
        /// [`Cause::Switch`]).
        cause: Cause,
    },
    /// `wp plugin deactivate <slug> [--network] [--skip-plugins=…]`.
    Deactivate {
        /// The plugin.
        slug: Slug,
        /// Where it is active.
        scope: ActivationScope,
        /// Load it or not (`--no-load`).
        mode: DeactivateMode,
        /// Why.
        cause: Cause,
    },
    /// Ownership check (+ repair, as the site's `ownership` policy allows;
    /// plan §6.8, [`ownership`](crate::ops::ownership)).
    Own {
        /// The plugin.
        slug: Slug,
        /// Which check.
        check: OwnCheck,
        /// Repair what the check finds.
        repair: bool,
    },
    /// `wp plugin uninstall <slug>`: data and files.
    Uninstall {
        /// The plugin.
        slug: Slug,
    },
    /// `wp plugin uninstall <slug> --skip-delete`: data only.
    Reset {
        /// The plugin.
        slug: Slug,
    },
    /// `wp plugin delete <slug>`: files only.
    Delete {
        /// The plugin.
        slug: Slug,
    },
    /// `wp plugin install <staged zip> [--force]` (staged before the first
    /// step, plan §6.6).
    Install {
        /// The plugin the package installs.
        slug: Slug,
        /// The package ([`BatchPlan::sources`](super::plan::BatchPlan::sources)).
        source: usize,
        /// Fresh or `--force`.
        mode: InstallMode,
    },
    /// `wp plugin activate <slug> [--network]`.
    Activate {
        /// The plugin.
        slug: Slug,
        /// Where.
        scope: ActivationScope,
        /// Why.
        cause: Cause,
    },
    /// `wp option get siteurl` with plugins loaded (plan D13), after
    /// activating `slug`.
    HealthCheck {
        /// The plugin just activated.
        slug: Slug,
    },
}

impl Action {
    /// The plugin the step concerns.
    pub fn slug(&self) -> &Slug {
        match self {
            Self::Deactivate { slug, .. }
            | Self::DeactivateSubsite { slug, .. }
            | Self::Own { slug, .. }
            | Self::Uninstall { slug }
            | Self::Reset { slug }
            | Self::Delete { slug }
            | Self::Install { slug, .. }
            | Self::Activate { slug, .. }
            | Self::HealthCheck { slug } => slug,
        }
    }

    /// Whether it changes plugin files (blocked by `DISALLOW_FILE_MODS`;
    /// `reset` deletes the plugin's translations, plan rev 15).
    pub fn changes_files(&self) -> bool {
        matches!(
            self,
            Self::Install { .. }
                | Self::Uninstall { .. }
                | Self::Reset { .. }
                | Self::Delete { .. }
        )
    }

    /// Whether it runs a WP-CLI command that acts as the WordPress user
    /// (`--user=<ID>`, plan §6.16): every lifecycle command; never the
    /// ownership step or the boot check.
    pub fn needs_wp_user(&self) -> bool {
        matches!(
            self,
            Self::Deactivate { .. }
                | Self::DeactivateSubsite { .. }
                | Self::Uninstall { .. }
                | Self::Reset { .. }
                | Self::Delete { .. }
                | Self::Install { .. }
                | Self::Activate { .. }
        )
    }

    /// Whether it changes the site: every action but a check without repair
    /// and the health check.
    pub fn mutates(&self) -> bool {
        !matches!(
            self,
            Self::Own { repair: false, .. } | Self::HealthCheck { .. }
        )
    }
}

/// Another site of a multisite network, as a step targets it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SubsiteRef {
    /// Its blog ID.
    pub id: NonZeroU64,
    /// Its URL, passed as `--url` (checked by the read that listed it).
    pub url: String,
}

/// The state a step must leave, checked by re-reading (plan §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Verify {
    /// Installed and inactive.
    Inactive,
    /// Not installed.
    Absent,
    /// Active in this scope.
    Active(ActivationScope),
    /// Not among the own activations of this site of the network
    /// (`SUBSITE_ACTIVATIONS`, plan §6.11).
    InactiveOnSubsite(NonZeroU64),
    /// Installed with the package's main file and version; active in this
    /// scope (`--force` over an active plugin) or inactive (`None`).
    Installed(Option<ActivationScope>),
    /// No ownership offenders (after the policy's repairs).
    Owned,
    /// WordPress boots with plugins loaded.
    Boots,
}

/// The order of a site's steps (plan §6.3): all pass-1 deactivations, then
/// pass-2 removals, installs, activations; `ownership` checks last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// Pass 1: deactivations, switches included, dependents first.
    Deactivate,
    /// Pass 2: ownership check and uninstall / reset / delete.
    Remove,
    /// Installs and their ownership checks.
    Install,
    /// Activations in `Requires Plugins` order, each with its health check;
    /// a switch runs right before its activation when that is not its
    /// item's first step.
    Activate,
    /// `apvm wp ownership`.
    Ownership,
}

/// One step of a site's plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Step {
    /// The item it belongs to ([`SitePlan::items`]); a failed step stops
    /// its item.
    pub item: usize,
    /// Its phase.
    pub phase: Phase,
    /// What runs.
    pub action: Action,
    /// What must hold after it.
    pub verify: Verify,
    /// Earlier steps (indexes into [`SitePlan::steps`]) whose failure
    /// blocks this one although they belong to another item: the pass-1
    /// deactivations of family members in this batch, before a pass-2 step
    /// of an item that runs an uninstall routine (uninstall, reset,
    /// reinstall; plan §6.3: the confirmed plan assumed them inactive). A
    /// `delete` runs no routine, so it has none.
    pub guards: Vec<usize>,
}

impl Step {
    /// A step without guards.
    ///
    /// # Arguments
    ///
    /// * `item` - Its item
    /// * `phase` - Its phase
    /// * `action` - What runs
    /// * `verify` - What must hold after it
    pub(crate) fn new(item: usize, phase: Phase, action: Action, verify: Verify) -> Self {
        Self {
            item,
            phase,
            action,
            verify,
            guards: Vec::new(),
        }
    }
}

/// One plugin of a site's plan.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlanItem {
    /// The plugin.
    pub slug: Slug,
    /// The package it installs (install only).
    pub source: Option<usize>,
    /// What the site has now.
    pub now: Now,
    /// What happens.
    pub disposition: Disposition,
    /// What the user should know.
    pub notes: Vec<PlanNote>,
}

/// One site's plan: its items and their steps in execution order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SitePlan {
    /// The site's id.
    pub site: String,
    /// One per plugin, in selection (or source) order.
    pub items: Vec<PlanItem>,
    /// Every step, in execution order.
    pub steps: Vec<Step>,
    /// What the user should know about the site.
    pub warnings: Vec<PlanWarning>,
    /// What the planner still needs to read from the site.
    pub pending_reads: PendingReads,
}

/// What a plan still needs from a site before it can be trusted (plan §9:
/// never guessed). The caller reads these, adds them to the
/// [`SiteInput`], and plans again until every site's set is empty
/// ([`BatchPlan::is_complete`](super::plan::BatchPlan::is_complete); each
/// pass only adds reads, so this ends); `bind` refuses an incomplete plan.
///
/// A site whose read fails is marked failed (a preflight failure, plan
/// §4.4) and dropped from the inputs, then the rest are planned again:
/// never fill `[]` or a guessed list for it. Each site is planned on its
/// own input, so dropping one leaves the others' plans unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PendingReads {
    /// Installed plugins the plan activates, or deactivates in pass 1, whose
    /// `Requires Plugins` is not in [`SiteInput::requires`] (`plugin get
    /// <slug> --fields=name,requires_plugins`), in slug order.
    pub requires: Vec<Slug>,
    /// `REGULAR_PLUGINS` ([`SiteInput::regular`]): a plugin, the sibling an
    /// activation may switch off, or the sibling whose shared data a
    /// removal may take, may be hidden by a must-use plugin or drop-in.
    pub regular: bool,
    /// `PLUGIN_HEADERS` ([`SiteInput::headers`]): a multisite plan
    /// activates an installed plugin that may be network-only.
    pub headers: bool,
    /// `SUBSITE_ACTIVATIONS` ([`SiteInput::subsites`]): a multisite plan
    /// removes a plugin other sites of the network may have activated, or
    /// activates a family member whose conflicting siblings other sites
    /// may have activated (a network activation, or a build that may be
    /// network-only), or switches a network-active sibling off.
    pub subsites: bool,
    /// Acting plugins whose removal checks owner and group first
    /// (uninstall, delete, reinstall) and whose owner pre-check is not in
    /// [`SiteInput::owners`] ([`OwnerPrecheck`]), in item order.
    pub owners: Vec<Slug>,
    /// Installed plugins an install replaces whose hint declares variants
    /// and whose variant is not in [`SiteInput::variants`] (their markers,
    /// plan §6.9: the plan names the variant replaced), in item order.
    pub variants: Vec<Slug>,
}

impl PendingReads {
    /// Whether nothing is left to read.
    pub fn is_empty(&self) -> bool {
        self.requires.is_empty()
            && !self.regular
            && !self.headers
            && !self.subsites
            && self.owners.is_empty()
            && self.variants.is_empty()
    }
}

impl SitePlan {
    /// The steps of item `item`, in execution order.
    ///
    /// # Arguments
    ///
    /// * `item` - An index into [`SitePlan::items`]
    pub fn steps_of(&self, item: usize) -> impl Iterator<Item = &Step> {
        self.steps.iter().filter(move |step| step.item == item)
    }

    /// Whether any step changes the site (a plan without one needs no
    /// confirmation, lock or apply).
    pub fn mutates(&self) -> bool {
        self.steps.iter().any(|step| step.action.mutates())
    }
}

/// `slugs`, comma-separated.
///
/// # Arguments
///
/// * `slugs` - The slugs
fn join(slugs: &[Slug]) -> String {
    slugs
        .iter()
        .map(Slug::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}
