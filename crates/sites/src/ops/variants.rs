//! Variants and plugin families in a plan (plan §6.9, D19). Free and pro
//! are independent plugins: nothing is blocked because of a sibling. The
//! planner only:
//!
//! 1. refuses what is impossible: two variants of one slug
//!    ([`source_check`]);
//! 2. refuses activating siblings that conflict when active together in one
//!    request without `--keep-siblings` ([`sibling_conflicts`]), and
//!    otherwise switches an active sibling off first (the planner's switch
//!    steps use [`conflicting_siblings`]);
//! 3. states what the family's own guards will do ([`shared_data_note`],
//!    [`variant_replaced`]).
//!
//! It also tells which variant an installed plugin is (plan §6.9
//! "Detection on a site", P5.2): [`marker_statements`] are the `grep -F -q`
//! checks of a plugin's markers, run as the site's identity;
//! [`site_variant`] reads their answers as the package inspection reads a
//! zip's ([`detect_variant`]), and [`unknown_label`] is how an undetermined
//! one is shown (`pro-?`).
//!
//! The knowledge comes from [`PluginHints`]; nothing here names a plugin.
//! Pure: no I/O.

use std::collections::{BTreeMap, BTreeSet};

use super::model::{PackageSource, PlanNote, PlanWarning, SiteVariant, VariantConflict};
use crate::hints::{FamilyTraits, PluginHint, PluginHints, ProjectHints};
use crate::package::VariantDetection;
use crate::package::rules::detect_variant;
use crate::problem::{printable, quoted_path};
use crate::remote::{Identity, Statement, Word};
use crate::wp::Slug;

/// A family: an apvm project with several slugs and declared traits.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Family<'h> {
    /// The project.
    pub(crate) project: &'h ProjectHints,
    /// How its slugs behave together.
    pub(crate) traits: FamilyTraits,
}

impl Family<'_> {
    /// The family's name (its project's).
    pub(crate) fn name(&self) -> &str {
        &self.project.name
    }

    /// The family's slugs other than `slug`, in hint order.
    ///
    /// # Arguments
    ///
    /// * `slug` - A member
    pub(crate) fn siblings_of(&self, slug: &Slug) -> Vec<Slug> {
        self.project
            .slugs()
            .filter(|other| *other != slug.as_str())
            .filter_map(|other| Slug::new(other).ok())
            .collect()
    }
}

/// The family `slug` belongs to, if its project declares one.
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
/// * `slug` - The plugin
pub(crate) fn family<'h>(hints: &'h PluginHints, slug: &Slug) -> Option<Family<'h>> {
    let project = hints.project_for_slug(slug.as_str())?;
    let traits = project.family?;
    Some(Family { project, traits })
}

/// The siblings an activation of `slug` would conflict with when active
/// (none unless its family declares `conflicts_when_active`).
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
/// * `slug` - The plugin activated
pub(crate) fn conflicting_siblings(hints: &PluginHints, slug: &Slug) -> Vec<Slug> {
    family(hints, slug)
        .filter(|family| family.traits.conflicts_when_active)
        .map(|family| family.siblings_of(slug))
        .unwrap_or_default()
}

/// The siblings whose data `slug`'s uninstall routine also removes (none
/// unless its family declares `shared_data`).
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
/// * `slug` - The plugin uninstalled or reset
pub(crate) fn data_siblings(hints: &PluginHints, slug: &Slug) -> Vec<Slug> {
    family(hints, slug)
        .filter(|family| family.traits.shared_data)
        .map(|family| family.siblings_of(slug))
        .unwrap_or_default()
}

/// An item of a plan that wants a plugin active: it activates it, or the
/// plugin is already active and stays so.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Activating<'a> {
    /// The item's index.
    pub(crate) item: usize,
    /// The plugin activated.
    pub(crate) slug: &'a Slug,
    /// Whether the user asked for it (`activate`, `--activate`) and it is
    /// not active yet, rather than it restoring an earlier activation or
    /// staying active.
    pub(crate) requested: bool,
}

/// The items a request without `--keep-siblings` cannot activate together
/// (plan §6.9 "Activate free and pro in one command"): two or more members
/// of a family that conflicts when active, at least one of them requested.
/// Siblings that were active together before (restored, or staying active)
/// are no conflict.
///
/// # Arguments
///
/// * `hints` - What apvm knows about its plugins
/// * `activating` - The items that want a plugin active, in item order
///
/// # Returns
///
/// For each conflicting item, the conflict (its family members among the
/// activated plugins, in item order).
pub(crate) fn sibling_conflicts(
    hints: &PluginHints,
    activating: &[Activating<'_>],
) -> BTreeMap<usize, VariantConflict> {
    let mut by_family: BTreeMap<&str, Vec<&Activating<'_>>> = BTreeMap::new();
    for entry in activating {
        if let Some(family) = family(hints, entry.slug).filter(|f| f.traits.conflicts_when_active) {
            by_family
                .entry(family.project.name.as_str())
                .or_default()
                .push(entry);
        }
    }
    let mut out = BTreeMap::new();
    for members in by_family.into_values() {
        if members.len() < 2 || !members.iter().any(|m| m.requested) {
            continue;
        }
        let slugs: Vec<Slug> = members.iter().map(|m| m.slug.clone()).collect();
        for member in members {
            let conflict = VariantConflict::Siblings {
                slugs: slugs.clone(),
            };
            out.insert(member.item, conflict);
        }
    }
    out
}

/// The sources an install keeps, and the conflicts among them.
#[derive(Debug, Default)]
pub(crate) struct SourceCheck {
    /// The sources kept, in order (an exact repeat of an earlier one is
    /// dropped).
    pub(crate) kept: Vec<PackageSource>,
    /// Their slugs, by index.
    pub(crate) slugs: Vec<Slug>,
    /// One per kept source that was repeated, with its count.
    pub(crate) warnings: Vec<PlanWarning>,
    /// Kept sources that install a slug another kept source installs too.
    pub(crate) conflicts: BTreeMap<usize, VariantConflict>,
}

/// Check an install's sources: an exact repeat (the same zip by SHA-256, or
/// the same build) is dropped with a warning; different sources of one slug
/// (`--variants pro-de,pro-en`, two zips of one plugin) all conflict
/// (`variant_conflict`), since only one can end up in the slug's folder.
///
/// # Arguments
///
/// * `sources` - The sources, in order
/// * `slugs` - Each source's slug
pub(crate) fn source_check(sources: Vec<PackageSource>, slugs: Vec<Slug>) -> SourceCheck {
    let mut check = SourceCheck::default();
    // Copies given of each kept source, by its index.
    let mut copies: Vec<usize> = Vec::new();
    for (source, slug) in sources.into_iter().zip(slugs) {
        if let Some(index) = check
            .kept
            .iter()
            .position(|kept| same_source(kept, &source))
        {
            if let Some(count) = copies.get_mut(index) {
                *count += 1;
            }
            continue;
        }
        check.kept.push(source);
        check.slugs.push(slug);
        copies.push(1);
    }
    check.warnings = (check.slugs.iter().zip(copies))
        .filter(|(_, copies)| *copies > 1)
        .map(|(slug, copies)| PlanWarning::DuplicateSource {
            slug: slug.clone(),
            copies,
        })
        .collect();
    let mut by_slug: BTreeMap<&Slug, Vec<usize>> = BTreeMap::new();
    for (index, slug) in check.slugs.iter().enumerate() {
        by_slug.entry(slug).or_default().push(index);
    }
    for members in by_slug.into_values().filter(|m| m.len() > 1) {
        let sources: Vec<&PackageSource> = (members.iter())
            .filter_map(|index| check.kept.get(*index))
            .collect();
        let variants: Vec<String> = (sources.iter())
            .map(|source| source.variant().unwrap_or("?").to_string())
            .collect();
        let packages: Vec<String> = sources.iter().map(|source| described(source)).collect();
        for index in members {
            let conflict = VariantConflict::SameSlug {
                variants: variants.clone(),
                packages: packages.clone(),
            };
            check.conflicts.insert(index, conflict);
        }
    }
    check
}

/// A source as a conflict names it: a zip's file (quoted, escaped), then
/// its variant when detected and its version (`?` without one); a build's
/// project and variant.
///
/// # Arguments
///
/// * `source` - The source
fn described(source: &PackageSource) -> String {
    match source {
        PackageSource::Zip(package) => {
            let file = quoted_path(&package.path().display().to_string());
            let version = package
                .headers()
                .version
                .as_deref()
                .map_or("?".into(), printable);
            match source.variant() {
                Some(variant) => format!("{file} {} {version}", printable(variant)),
                None => format!("{file} {version}"),
            }
        }
        PackageSource::Build {
            project, variant, ..
        } => match variant {
            Some(variant) => format!("{} {}", printable(project), printable(variant)),
            None => printable(project),
        },
    }
}

/// Whether two sources are the same package: zips with one SHA-256, or the
/// same build.
///
/// # Arguments
///
/// * `a` - A source
/// * `b` - Another source
fn same_source(a: &PackageSource, b: &PackageSource) -> bool {
    match (a, b) {
        (PackageSource::Zip(x), PackageSource::Zip(y)) => x.sha256() == y.sha256(),
        (
            PackageSource::Build {
                project: p1,
                slug: s1,
                variant: v1,
            },
            PackageSource::Build {
                project: p2,
                slug: s2,
                variant: v2,
            },
        ) => p1 == p2 && s1 == s2 && v1 == v2,
        _ => false,
    }
}

/// The note for a sibling that shares data with a plugin being uninstalled
/// or reset: its uninstall guard keeps the data while the sibling stays
/// active; otherwise the shared data goes.
///
/// # Arguments
///
/// * `sibling` - The installed sibling
/// * `stays_active` - Whether it is active and not deactivated in this
///   batch
pub(crate) fn shared_data_note(sibling: Slug, stays_active: bool) -> PlanNote {
    if stays_active {
        PlanNote::SharedDataKept { sibling }
    } else {
        PlanNote::SharedDataRemoved { sibling }
    }
}

/// The note for an install that puts one variant where another is (plan
/// §6.9 "replace pro-de 5.7.6 → pro-en 5.7.7"): when the site's variant is
/// known to differ from the package's, or is unknown.
///
/// # Arguments
///
/// * `site` - The variant detected on the site, if the slug has variants
/// * `site_version` - The installed version
/// * `package` - The package's variant, if known
/// * `package_version` - The package's version, if known
pub(crate) fn variant_replaced(
    site: Option<&SiteVariant>,
    site_version: Option<&str>,
    package: Option<&str>,
    package_version: Option<&str>,
) -> Option<PlanNote> {
    let (site, package) = (site?, package?);
    if matches!(site, SiteVariant::Known(name) if name == package) {
        return None;
    }
    Some(PlanNote::VariantReplaced {
        from: site.clone(),
        from_version: site_version.map(str::to_string),
        to: package.to_string(),
        to_version: package_version.map(str::to_string),
    })
}

/// A marker check's status when the needle is in the file.
pub(crate) const MARKER_FOUND: i32 = 0;
/// A marker check's status when the file holds no needle (grep's 1,
/// remapped: `sudo -n` also exits 1 when it refuses).
pub(crate) const MARKER_ABSENT: i32 = 3;

/// The marker check (plan §6.9): a constant `sh` script whose data are
/// positional parameters (`$1` the needle, `$2` the file), like the
/// probe's walk. It answers [`MARKER_FOUND`], [`MARKER_ABSENT`], or 2
/// with a message:
///
/// - A path that exists but is not a regular file (a FIFO, a device, a
///   link to `/dev/zero`) is refused before `grep` opens it, so it can
///   never block the site until its timeout (audit F1). GNU grep's
///   `-D skip` would do this too, but busybox grep has no `-D`. A swap
///   between the test and `grep` needs the site's own files to change
///   mid-check; it costs at most that site's timeout.
/// - grep's "no match" (1) becomes [`MARKER_ABSENT`], so a refused `sudo`
///   (1), a missing `sh` or `grep` (126, 127) or an unreadable file (2)
///   is never read as "absent" (audit F2). A missing file is 2 as well:
///   hints keep a slug's markers in one file, so its absence means the
///   plugin is not a layout apvm knows, and the variant is unknown.
const MARKER_CHECK: &str = r#"'if [ -e "$2" ] && [ ! -f "$2" ]; then
  echo "not a regular file" >&2
  exit 2
fi
grep -F -q -- "$1" "$2"
case $? in
  0) exit 0 ;;
  1) exit 3 ;;
  *) exit 2 ;;
esac'"#;

/// The marker checks of `slug`, a folder plugin in `plugins_dir`: for each
/// of its hint's variants with a marker, the variant's index and
/// `env -u BASH_ENV -u ENV -u CDPATH sh -c '<MARKER_CHECK>' sh '<needle>'
/// '<plugins_dir>/<slug>/<marker path>'`, run as `identity` (plan §6.9;
/// the variables that would make `sh` read code are removed, as for the
/// walk). Read the status with [`marker_answer`]: only [`MARKER_FOUND`]
/// and [`MARKER_ABSENT`] are answers; anything else (an unreadable file, a
/// refused `sudo`) means the variant cannot be told.
///
/// # Arguments
///
/// * `identity` - Who reads the plugin's files (the site's identity)
/// * `plugins_dir` - The plugins directory's physical path (the probe's)
/// * `slug` - The plugin's folder
/// * `hint` - Its hint
pub(crate) fn marker_statements(
    identity: &Identity,
    plugins_dir: &str,
    slug: &Slug,
    hint: &PluginHint,
) -> Vec<(usize, Statement)> {
    let dir = plugins_dir.trim_end_matches('/');
    hint.variants
        .iter()
        .enumerate()
        .filter_map(|(index, variant)| {
            let marker = variant.marker.as_ref()?;
            let file = format!("{dir}/{slug}/{}", marker.path);
            let mut args: Vec<Word> = ["-u", "BASH_ENV", "-u", "ENV", "-u", "CDPATH", "sh", "-c"]
                .into_iter()
                .map(Word::lit)
                .collect();
            args.extend([
                Word::lit(MARKER_CHECK),
                Word::lit("sh"),
                Word::checked(&marker.needle),
                Word::checked(&file),
            ]);
            Some((index, Statement::as_identity(identity, "env", args)))
        })
        .collect()
}

/// What one marker check answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MarkerAnswer {
    /// The needle is in the file.
    Found,
    /// The file holds no needle.
    Absent,
    /// The check could not tell (an unreadable or irregular file, a
    /// refused `sudo`, a missing program): the variant must not be named.
    Unreadable,
}

/// The answer of a marker check that exited `status` ([`MARKER_CHECK`]).
///
/// # Arguments
///
/// * `status` - The check's exit status
pub(crate) fn marker_answer(status: i32) -> MarkerAnswer {
    match status {
        MARKER_FOUND => MarkerAnswer::Found,
        MARKER_ABSENT => MarkerAnswer::Absent,
        _ => MarkerAnswer::Unreadable,
    }
}

/// The variant an installed plugin is, from the variants whose marker was
/// found (the package inspection's rule, [`detect_variant`]): none when
/// its hint declares no variants; a single unmarked variant by its slug;
/// otherwise the one variant whose marker matched, or
/// [`SiteVariant::Unknown`] when none or several did.
///
/// # Arguments
///
/// * `hint` - The plugin's hint
/// * `matched` - Indexes (in `hint.variants`) of the markers found
///
/// # Returns
///
/// The variant, and the names of the variants whose markers all matched
/// when there were several (worth a warning).
pub(crate) fn site_variant(
    hint: &PluginHint,
    matched: &BTreeSet<usize>,
) -> (Option<SiteVariant>, Option<Vec<String>>) {
    let (detection, warning) = detect_variant(Some(hint), matched);
    let ambiguous = warning.and_then(|warning| match warning {
        crate::package::PackageWarning::AmbiguousVariant { variants } => Some(variants),
        _ => None,
    });
    let variant = match detection {
        VariantDetection::Detected(name) => Some(SiteVariant::Known(name)),
        VariantDetection::Undetermined => Some(SiteVariant::Unknown),
        _ => None,
    };
    (variant, ambiguous)
}

/// Whether telling `hint`'s variant apart needs its markers read on the
/// site (some variant has one).
///
/// # Arguments
///
/// * `hint` - The plugin's hint
pub(crate) fn has_markers(hint: &PluginHint) -> bool {
    hint.variants.iter().any(|variant| variant.marker.is_some())
}

/// How an undetermined variant of `hint`'s slug is shown: the variant
/// names' common prefix up to its last `-`, then `?` (`pro-de`, `pro-en`
/// → `pro-?`; names without such a prefix → `?`). A variant name is an id,
/// which never holds `?`, so a label ending in `?` is never a name.
///
/// # Arguments
///
/// * `hint` - The plugin's hint
pub(crate) fn unknown_label(hint: &PluginHint) -> String {
    let mut names = hint.variants.iter().map(|variant| variant.name.as_str());
    let first = names.next().unwrap_or_default();
    let common = names.fold(first, |prefix, name| {
        let shared: usize = prefix
            .chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        &prefix[..shared]
    });
    let stem = common.rfind('-').map_or("", |end| &common[..=end]);
    format!("{stem}?")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hints::{PluginHint, VariantHint, VariantMarker};

    /// A slug.
    fn slug(text: &str) -> Slug {
        Slug::new(text).unwrap()
    }

    /// A project with `slugs` and `family` traits.
    fn project(name: &str, slugs: &[&str], family: Option<FamilyTraits>) -> ProjectHints {
        ProjectHints {
            name: name.into(),
            plugins: slugs
                .iter()
                .map(|s| PluginHint {
                    slug: (*s).into(),
                    variants: Vec::new(),
                })
                .collect(),
            family,
        }
    }

    /// Hints with a conflicting, data-sharing family `bwu` (`free`, `pro`), a
    /// calm family `calm` (`c1`, `c2`) and a single `solo`.
    fn hints() -> PluginHints {
        let both = FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        };
        let calm = FamilyTraits {
            conflicts_when_active: false,
            shared_data: false,
        };
        PluginHints::new(vec![
            project("bwu", &["free", "pro"], Some(both)),
            project("calm", &["c1", "c2"], Some(calm)),
            project("solo", &["solo"], None),
        ])
        .unwrap()
    }

    /// A build source.
    fn build(project: &str, slug_text: &str, variant: Option<&str>) -> PackageSource {
        PackageSource::Build {
            project: project.into(),
            slug: slug(slug_text),
            variant: variant.map(str::to_string),
        }
    }

    #[test]
    fn families_come_from_hints_only() {
        let hints = hints();
        assert_eq!(family(&hints, &slug("pro")).unwrap().name(), "bwu");
        assert!(family(&hints, &slug("solo")).is_none(), "no family traits");
        assert!(family(&hints, &slug("akismet")).is_none(), "unknown slug");
        assert_eq!(conflicting_siblings(&hints, &slug("pro")), [slug("free")]);
        assert_eq!(conflicting_siblings(&hints, &slug("free")), [slug("pro")]);
        assert!(conflicting_siblings(&hints, &slug("c1")).is_empty());
        assert_eq!(data_siblings(&hints, &slug("free")), [slug("pro")]);
        assert!(data_siblings(&hints, &slug("c2")).is_empty());
        assert!(data_siblings(&hints, &slug("solo")).is_empty());
    }

    #[test]
    fn variant_markers_do_not_make_a_family() {
        // One slug with two variants is not a family of siblings.
        let marked = |name: &str, needle: &str| VariantHint {
            name: name.into(),
            marker: Some(VariantMarker {
                path: "inc/License.php".into(),
                needle: needle.into(),
            }),
        };
        let hints = PluginHints::new(vec![ProjectHints {
            name: "one".into(),
            plugins: vec![PluginHint {
                slug: "one".into(),
                variants: vec![marked("de", "x.de"), marked("en", "x.com")],
            }],
            family: None,
        }])
        .unwrap();
        assert!(conflicting_siblings(&hints, &slug("one")).is_empty());
    }

    #[test]
    fn conflicting_siblings_cannot_be_activated_together() {
        let hints = hints();
        let (free, pro, c1, c2, solo) = (
            slug("free"),
            slug("pro"),
            slug("c1"),
            slug("c2"),
            slug("solo"),
        );
        let entry = |item, slug, requested| Activating {
            item,
            slug,
            requested,
        };
        let conflicts = sibling_conflicts(
            &hints,
            &[
                entry(0, &solo, true),
                entry(1, &pro, true),
                entry(2, &c1, true),
                entry(4, &free, false),
                entry(5, &c2, true),
            ],
        );
        let expected = VariantConflict::Siblings {
            slugs: vec![pro.clone(), free.clone()],
        };
        assert_eq!(
            conflicts,
            BTreeMap::from([(1, expected.clone()), (4, expected)]),
            "a requested activation next to a restored sibling conflicts"
        );
        assert!(sibling_conflicts(&hints, &[entry(0, &pro, true)]).is_empty());
        assert!(
            sibling_conflicts(&hints, &[entry(0, &c1, true), entry(1, &c2, true)]).is_empty(),
            "a family that does not conflict when active"
        );
        assert!(
            sibling_conflicts(&hints, &[entry(0, &pro, false), entry(1, &free, false)]).is_empty(),
            "restoring siblings that were active together"
        );
    }

    #[test]
    fn two_sources_of_one_slug_conflict_and_exact_repeats_are_dropped() {
        let sources = vec![
            build("bwu", "pro", Some("pro-de")),
            build("bwu", "free", Some("free")),
            build("bwu", "pro", Some("pro-en")),
            build("bwu", "free", Some("free")),
            build("bwu", "free", Some("free")),
            build("bwu", "pro", Some("pro-en")),
        ];
        let slugs = sources.iter().map(|s| s.slug().unwrap()).collect();
        let check = source_check(sources, slugs);
        assert_eq!(check.kept.len(), 3);
        assert_eq!(check.slugs, [slug("pro"), slug("free"), slug("pro")]);
        // One warning per repeated package, with its count, in kept order.
        assert_eq!(
            check.warnings,
            [
                PlanWarning::DuplicateSource {
                    slug: slug("free"),
                    copies: 3
                },
                PlanWarning::DuplicateSource {
                    slug: slug("pro"),
                    copies: 2
                }
            ]
        );
        let conflict = VariantConflict::SameSlug {
            variants: vec!["pro-de".into(), "pro-en".into()],
            packages: vec!["bwu pro-de".into(), "bwu pro-en".into()],
        };
        assert_eq!(
            check.conflicts,
            BTreeMap::from([(0, conflict.clone()), (2, conflict)])
        );
    }

    #[test]
    fn sources_of_different_slugs_do_not_conflict() {
        let sources = vec![
            build("bwu", "free", Some("free")),
            build("bwu", "pro", None),
        ];
        let slugs = sources.iter().map(|s| s.slug().unwrap()).collect();
        let check = source_check(sources, slugs);
        assert_eq!(check.kept.len(), 2);
        assert!(check.conflicts.is_empty());
        assert!(check.warnings.is_empty());
    }

    #[test]
    fn shared_data_notes_follow_the_sibling_state() {
        assert_eq!(
            shared_data_note(slug("free"), true),
            PlanNote::SharedDataKept {
                sibling: slug("free")
            }
        );
        assert_eq!(
            shared_data_note(slug("free"), false),
            PlanNote::SharedDataRemoved {
                sibling: slug("free")
            }
        );
    }

    #[test]
    fn a_replaced_variant_is_noted_only_when_it_changes() {
        let de = SiteVariant::Known("pro-de".into());
        assert_eq!(
            variant_replaced(Some(&de), Some("5.7.6"), Some("pro-en"), Some("5.7.7")),
            Some(PlanNote::VariantReplaced {
                from: de.clone(),
                from_version: Some("5.7.6".into()),
                to: "pro-en".into(),
                to_version: Some("5.7.7".into()),
            })
        );
        assert_eq!(
            variant_replaced(Some(&de), None, Some("pro-de"), None),
            None
        );
        assert!(
            variant_replaced(Some(&SiteVariant::Unknown), None, Some("pro-de"), None).is_some()
        );
        assert_eq!(variant_replaced(None, None, Some("pro-de"), None), None);
        assert_eq!(variant_replaced(Some(&de), None, None, None), None);
    }

    /// The pro slug's hint: pro-de and pro-en, told apart by `License.php`.
    fn pro() -> PluginHint {
        let marked = |name: &str, needle: &str| VariantHint {
            name: name.into(),
            marker: Some(VariantMarker {
                path: "inc/License.php".into(),
                needle: needle.into(),
            }),
        };
        PluginHint {
            slug: "pro".into(),
            variants: vec![marked("pro-de", "x.de/"), marked("pro-en", "it's\\x")],
        }
    }

    /// A hint of `names`, without markers.
    fn unmarked(names: &[&str]) -> PluginHint {
        PluginHint {
            slug: "p".into(),
            variants: names
                .iter()
                .map(|name| VariantHint {
                    name: (*name).into(),
                    marker: None,
                })
                .collect(),
        }
    }

    #[test]
    fn markers_are_fixed_string_greps_as_the_identity() {
        let identity = Identity::sudo("www-data", Some("web")).unwrap();
        let statements = marker_statements(&identity, "/srv/a b/plugins/", &slug("pro"), &pro());
        let rendered: Vec<(usize, String)> = statements
            .iter()
            .map(|(index, statement)| (*index, statement.render()))
            .collect();
        let check = |needle: &str| {
            format!(
                "sudo -n -u 'www-data' -g 'web' -- env -u BASH_ENV -u ENV -u CDPATH sh -c \
                 {MARKER_CHECK} sh {needle} '/srv/a b/plugins/pro/inc/License.php'"
            )
        };
        assert_eq!(
            rendered,
            [(0, check("'x.de/'")), (1, check(r"'it'\''s\x'"))]
        );
        // The script: a fixed-string, option-safe grep that never opens a
        // path that is not a regular file, and a "no match" no refused
        // sudo can fake.
        for part in [
            r#"[ -e "$2" ] && [ ! -f "$2" ]"#,
            r#"grep -F -q -- "$1" "$2""#,
            "0) exit 0 ;;",
            "1) exit 3 ;;",
            "*) exit 2 ;;",
        ] {
            assert!(MARKER_CHECK.contains(part), "{part}");
        }
        assert!(!MARKER_CHECK[1..MARKER_CHECK.len() - 1].contains('\''));
        assert!(
            marker_statements(&Identity::Login, "/p", &slug("p"), &unmarked(&["free"])).is_empty()
        );
        assert!(has_markers(&pro()));
        assert!(!has_markers(&unmarked(&["free"])));
    }

    #[test]
    fn only_found_and_absent_are_marker_answers() {
        assert_eq!(marker_answer(MARKER_FOUND), MarkerAnswer::Found);
        assert_eq!(marker_answer(MARKER_ABSENT), MarkerAnswer::Absent);
        // grep's own "no match", a refused sudo, an unreadable file, a
        // missing program: never an answer.
        for status in [1, 2, 126, 127, 255] {
            assert_eq!(marker_answer(status), MarkerAnswer::Unreadable, "{status}");
        }
    }

    /// Run [`MARKER_CHECK`] through this machine's `sh` and `grep` for
    /// `needle` in `file`, failing when it takes over 10 s (a check that
    /// blocks on a FIFO). The check runs in its own process group, killed
    /// whole on timeout, and holds none of the test's own descriptors, so
    /// a blocked `grep` can never outlive the test and hang the run.
    ///
    /// # Returns
    ///
    /// Its exit status and stderr.
    #[cfg(unix)]
    fn run_check(needle: &str, file: &std::path::Path) -> (i32, String) {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};
        let script = MARKER_CHECK.trim_matches('\'');
        let mut child = Command::new("sh")
            .args(["-c", script, "sh", needle])
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() > deadline {
                // The group's id is the child's pid (`process_group(0)`).
                let group = format!("-{}", child.id());
                let killed = Command::new("kill").args(["-KILL", "--", &group]).status();
                child.wait().unwrap();
                panic!(
                    "the check blocked on {} (group killed: {killed:?})",
                    file.display()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut stderr = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut stderr).unwrap();
        (status.code().unwrap(), stderr)
    }

    #[cfg(unix)]
    #[test]
    fn the_check_answers_at_once_for_fifos_devices_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        std::fs::write(path("License.php"), "<?php $u = 'https://x.de/';\n").unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(path("fifo"))
            .status()
            .unwrap();
        assert!(made.success());
        std::os::unix::fs::symlink("/dev/zero", path("zero")).unwrap();
        std::os::unix::fs::symlink(path("nowhere"), path("dangling")).unwrap();
        std::fs::create_dir(path("dir")).unwrap();
        assert_eq!(
            run_check("https://x.de/", &path("License.php")).0,
            MARKER_FOUND
        );
        assert_eq!(run_check("-x.com", &path("License.php")).0, MARKER_ABSENT);
        for irregular in ["fifo", "zero", "dir"] {
            assert_eq!(
                run_check("x", &path(irregular)),
                (2, "not a regular file\n".to_string()),
                "{irregular}"
            );
        }
        for missing in ["missing", "dangling"] {
            let (status, stderr) = run_check("x", &path(missing));
            assert_eq!(status, 2, "{missing}: {stderr}");
            assert!(!stderr.is_empty(), "{missing}: grep says why");
        }
    }

    #[test]
    fn a_site_variant_is_read_as_a_zips() {
        let set = |items: &[usize]| items.iter().copied().collect::<BTreeSet<usize>>();
        let known = |name: &str| Some(SiteVariant::Known(name.into()));
        assert_eq!(site_variant(&pro(), &set(&[1])), (known("pro-en"), None));
        assert_eq!(site_variant(&pro(), &set(&[0])), (known("pro-de"), None));
        assert_eq!(
            site_variant(&pro(), &set(&[])),
            (Some(SiteVariant::Unknown), None)
        );
        assert_eq!(
            site_variant(&pro(), &set(&[0, 1])),
            (
                Some(SiteVariant::Unknown),
                Some(vec!["pro-de".to_string(), "pro-en".to_string()])
            )
        );
        assert_eq!(
            site_variant(&unmarked(&["free"]), &set(&[])),
            (known("free"), None)
        );
        assert_eq!(site_variant(&unmarked(&[]), &set(&[])), (None, None));
    }

    #[test]
    fn unknown_variants_are_labelled_by_their_common_stem() {
        assert_eq!(unknown_label(&pro()), "pro-?");
        assert_eq!(unknown_label(&unmarked(&["de", "en"])), "?");
        assert_eq!(
            unknown_label(&unmarked(&["pro-x-de", "pro-x-en"])),
            "pro-x-?"
        );
        assert_eq!(unknown_label(&unmarked(&["pro-de", "pro-dx"])), "pro-?");
        assert_eq!(unknown_label(&unmarked(&["only"])), "?");
        assert_eq!(unknown_label(&unmarked(&["a-b"])), "a-?");
        assert_eq!(unknown_label(&unmarked(&[])), "?");
    }
}
