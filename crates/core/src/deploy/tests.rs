//! Tests of build → package → install: the variant rules, artifact pairing
//! (incl. single-variant builds, plan rev 10), slug checks, the
//! bind-confirmation diff, and the install flow over a fake engine that
//! plans with the library's pure planner and an injected built package.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use apvm_sites::ops::model::{PlanFacts, SiteInput};
use apvm_sites::ops::plan::plan;
use apvm_sites::remote::SshOptions;
use apvm_sites::wp::{CommandOutput, PluginList, parse};
use apvm_sites::{Code, Inventory, PluginHint, SessionOptions, VariantHint};
use zip::write::SimpleFileOptions;

use super::*;
use crate::build::plugins::{BuildArtifact, BuildVariant, Builder};
use crate::build::progress::BuildStep;
use crate::build::{ArtifactOrigin, BuildContext, BuildResult};
use crate::git::{RefSource, ResolvedRef};
use crate::projects::{Project, ProjectRegistry};
use crate::{Config, NullReporter};

// ── fixtures ────────────────────────────────────────────────────────────

/// apvm's own plugin hints.
fn known_hints() -> PluginHints {
    ProjectRegistry::with_known_projects()
        .plugin_hints()
        .expect("valid hints")
}

/// Hints of a project `solo` with one variant `only` (slug `solo`).
fn solo_hints() -> PluginHints {
    PluginHints::new(vec![ProjectHints {
        name: "solo".into(),
        plugins: vec![PluginHint {
            slug: "solo".into(),
            variants: vec![VariantHint {
                name: "only".into(),
                marker: None,
            }],
        }],
        family: None,
    }])
    .expect("valid hints")
}

/// `items` as owned strings.
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

/// [`select`] over `hints`' declarations of `project`.
fn select_in(hints: &PluginHints, project: &str, requested: &[&str]) -> Result<Selection> {
    let declared = hints.project(project).map(declarations).unwrap_or_default();
    select(project, &declared, &strings(requested))
}

/// The deploy error inside `result`, or a panic.
fn deploy_error<T: std::fmt::Debug>(result: Result<T>) -> DeployError {
    match result {
        Err(Error::Deploy(error)) => error,
        other => panic!("expected a deploy error, got {other:?}"),
    }
}

/// A build source.
fn source(project: &str, slug: &str, variant: Option<&str>) -> PackageSource {
    build_source(project, slug, variant).expect("a slug")
}

/// Write `name` into `dir`: a plugin zip with main file `folder/main.php`.
fn write_zip(dir: &Path, name: &str, folder: &str) -> PathBuf {
    let path = dir.join(name);
    let file = std::fs::File::create(&path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);
    zip.start_file(format!("{folder}/main.php"), SimpleFileOptions::default())
        .expect("start file");
    zip.write_all(b"<?php\n/**\n * Plugin Name: Demo\n * Version: 1.0.0\n */\n")
        .expect("write file");
    zip.finish().expect("finish zip");
    path
}

/// A delivered artifact of `variant` at `path`.
fn artifact(variant: Option<&str>, path: &Path) -> ProducedArtifact {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    ProducedArtifact::new(variant.map(str::to_string), path.to_path_buf(), name, 1)
        .with_origin(ArtifactOrigin::Built)
}

/// A build output with no artifact.
fn output() -> BuildOutput {
    BuildOutput {
        result: BuildResult::new(
            Vec::new(),
            PathBuf::from("/build"),
            "1.0.0".into(),
            Vec::new(),
        ),
        resolved_ref: ResolvedRef {
            input: "branch:develop".into(),
            source: RefSource::Branch("develop".into()),
            git_ref: "develop".into(),
            commit_sha: None,
        },
        commit: "0123456789abcdef".into(),
        commit_short: "0123456".into(),
        branch: "develop".into(),
        version_override: None,
    }
}

/// `plugin list` of `(file, status, version)` rows.
fn list(rows: &[(&str, &str, &str)]) -> PluginList {
    let json: Vec<String> = rows
        .iter()
        .map(|(file, status, version)| {
            let name = file.split('/').next().unwrap_or(file);
            format!(
                r#"{{"name":"{name}","status":"{status}","version":"{version}","file":"{file}","title":"T"}}"#
            )
        })
        .collect();
    let stdout = format!("[{}]", json.join(","));
    parse::plugin_list(&CommandOutput::new(0, stdout.as_bytes(), b""))
        .expect("a list")
        .value
}

/// A single site `id` with `rows` installed, every `Requires Plugins` read.
fn site(id: &str, rows: &[(&str, &str, &str)]) -> SiteInput {
    let facts = PlanFacts {
        multisite: false,
        disallow_file_mods: false,
        php_version: "8.4.26".into(),
        wp_version: "6.9".into(),
        wp_user_missing: false,
    };
    let mut input = SiteInput::new(id, facts, list(rows));
    for row in input.plugins.rows().to_vec() {
        input
            .requires
            .insert(Slug::new(row.name()).expect("slug"), Vec::new());
    }
    input
}

/// What the fakes were asked, in order.
type Calls = Arc<Mutex<Vec<&'static str>>>;

/// Record `call`.
fn record(calls: &Calls, call: &'static str) {
    calls.lock().expect("calls").push(call);
}

/// The calls so far.
fn asked(calls: &Calls) -> Vec<&'static str> {
    calls.lock().expect("calls").clone()
}

/// An [`Engine`] that plans with the pure planner over `sites` and keeps
/// the plan it applies.
struct FakeEngine {
    /// The sites' inputs.
    sites: Vec<SiteInput>,
    /// The hints it plans with.
    hints: PluginHints,
    /// What was asked.
    calls: Calls,
    /// The plan `apply` got.
    applied: Mutex<Option<BatchPlan<Bound>>>,
}

impl FakeEngine {
    /// An engine over `sites`, with apvm's hints.
    fn new(sites: Vec<SiteInput>, calls: &Calls) -> Self {
        Self {
            sites,
            hints: known_hints(),
            calls: Arc::clone(calls),
            applied: Mutex::new(None),
        }
    }
}

impl Engine for FakeEngine {
    async fn plan(
        &self,
        request: OperationRequest,
        options: PlanOptions,
        _targets: &Targets,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        record(&self.calls, "plan");
        plan(request, options, &self.hints, &self.sites)
    }

    async fn apply(&self, plan: BatchPlan<Bound>, _reporter: &dyn SiteReporter) -> Report {
        record(&self.calls, "apply");
        let sites = plan
            .sites()
            .iter()
            .map(|site| SiteReport::new(site.site.clone()))
            .collect();
        *self.applied.lock().expect("applied") = Some(plan);
        Report::new(OperationKind::Install, sites)
    }
}

/// A [`Packager`] that hands out a prepared result once.
struct FakePackager {
    /// The result.
    result: Mutex<Option<Result<BuiltPackages>>>,
    /// What was asked.
    calls: Calls,
}

impl FakePackager {
    /// Hands out zips whose folders are `folders`, in a private directory.
    fn with(folders: &[&str], calls: &Calls) -> Self {
        let dir = private_dir().expect("dir");
        let packages = folders
            .iter()
            .map(|folder| {
                let path = write_zip(dir.path(), &format!("{folder}.zip"), folder);
                PluginPackage::inspect(path, &known_hints()).expect("a package")
            })
            .collect();
        let built = BuiltPackages {
            packages,
            output: output(),
            dir,
        };
        Self::returning(Ok(built), calls)
    }

    /// Hands out `result`.
    fn returning(result: Result<BuiltPackages>, calls: &Calls) -> Self {
        Self {
            result: Mutex::new(Some(result)),
            calls: Arc::clone(calls),
        }
    }
}

impl Packager for FakePackager {
    async fn make(&self) -> Result<BuiltPackages> {
        record(&self.calls, "make");
        let taken = self.result.lock().expect("result").take();
        taken.unwrap_or_else(|| Err(Error::Build("made twice".into())))
    }
}

/// An install of WP Rocket on `shop`.
fn rocket_request() -> InstallBuildRequest {
    InstallBuildRequest::new(
        BuildPackageRequest::new("wp-rocket", "branch:develop"),
        Targets::new().with_sites(["shop"]),
    )
}

/// WP Rocket's declared build source.
fn rocket_sources() -> Vec<PackageSource> {
    select_in(&known_hints(), "wp-rocket", &[])
        .expect("selection")
        .sources
}

/// [`install`] of WP Rocket over `engine` and `packager`.
async fn install_rocket(
    engine: &FakeEngine,
    packager: &FakePackager,
    sources: Vec<PackageSource>,
) -> Result<Report> {
    let request = rocket_request();
    install(
        engine,
        packager,
        sources,
        &request,
        &apvm_sites::NullReporter,
    )
    .await
}

/// An instance over a throwaway cache directory.
fn apvm(dir: &Path) -> Apvm {
    Apvm::new(Config::new(dir.join("cache"))).expect("apvm")
}

/// A builder of `variants`, each (or `None`) installing to `slug`.
struct Declaring {
    /// The variant ids.
    variants: Vec<&'static str>,
    /// The slug declared (`None`: none).
    slug: Option<&'static str>,
}

impl Builder for Declaring {
    fn setup_commands(&self) -> Vec<BuildStep> {
        Vec::new()
    }

    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        Vec::new()
    }

    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(Vec::new())
    }

    fn variants(&self) -> Vec<BuildVariant> {
        self.variants
            .iter()
            .map(|id| BuildVariant {
                id,
                name: id,
                description: id,
            })
            .collect()
    }

    fn plugin_slug(&self, _variant: Option<&str>) -> Option<&'static str> {
        self.slug
    }
}

/// A project `name` built by `builder`.
fn project(name: &str, builder: Declaring) -> Project {
    Project {
        name: name.into(),
        repo_url: format!("https://github.com/org/{name}.git"),
        owner: "org".into(),
        repo: name.into(),
        default_branch: "develop".into(),
        is_private: false,
        has_releases: false,
        builder: Box::new(builder),
    }
}

// ── variant rules (plan §6.9) ──────────────────────────────────────────

#[test]
fn a_multi_variant_project_needs_explicit_variants() {
    let error = deploy_error(select_in(&known_hints(), "backwpup", &[]));
    assert_eq!(
        error,
        DeployError::VariantsRequired {
            project: "backwpup".into(),
            available: strings(&["free", "pro-de", "pro-en"]),
        }
    );
    assert_eq!(error.code(), "invalid_input");
    assert!(error.is_input());
    assert!(
        error.to_string().contains("free, pro-de, pro-en"),
        "{error}"
    );
}

#[test]
fn free_and_pro_install_side_by_side_from_one_build() {
    let selection = select_in(&known_hints(), "backwpup", &["pro-en", "free"]).expect("ok");
    assert_eq!(
        selection.sources,
        [
            source("backwpup", "backwpup-pro", Some("pro-en")),
            source("backwpup", "backwpup", Some("free")),
        ]
    );
    assert_eq!(selection.build_variants, strings(&["pro-en", "free"]));
    assert_eq!(selection.sole_variant, None);
}

#[test]
fn two_variants_of_one_slug_are_a_variant_conflict() {
    let requested = ["free", "pro-de", "pro-en"];
    let error = deploy_error(select_in(&known_hints(), "backwpup", &requested));
    assert_eq!(
        error,
        DeployError::VariantConflict {
            slug: "backwpup-pro".into(),
            variants: strings(&["pro-de", "pro-en"]),
        }
    );
    assert_eq!(error.code(), "variant_conflict");
    assert!(error.is_input());
}

#[test]
fn unknown_and_repeated_variants_are_refused() {
    let unknown = deploy_error(select_in(&known_hints(), "backwpup", &["free", "pro"]));
    assert_eq!(
        unknown,
        DeployError::UnknownVariant {
            project: "backwpup".into(),
            variant: "pro".into(),
            available: strings(&["free", "pro-de", "pro-en"]),
        }
    );
    let twice = deploy_error(select_in(&known_hints(), "backwpup", &["free", "free"]));
    assert_eq!(
        twice,
        DeployError::DuplicateVariant {
            variant: "free".into()
        }
    );
    // A control character in a user value is escaped in the message.
    let shown = deploy_error(select_in(&known_hints(), "backwpup", &["a\u{1b}b"]));
    assert!(!shown.to_string().contains('\u{1b}'), "{shown}");
}

#[test]
fn a_project_without_variants_takes_none() {
    let selection = select_in(&known_hints(), "wp-rocket", &[]).expect("ok");
    assert_eq!(selection.sources, [source("wp-rocket", "wp-rocket", None)]);
    assert!(selection.build_variants.is_empty());
    assert_eq!(selection.sole_variant, None);

    let error = deploy_error(select_in(&known_hints(), "wp-rocket", &["free"]));
    assert!(error.to_string().contains("it has no variants"), "{error}");
}

#[test]
fn a_single_variant_project_maps_through_its_only_variant() {
    for requested in [&[][..], &["only"][..]] {
        let selection = select_in(&solo_hints(), "solo", requested).expect("ok");
        assert_eq!(selection.sources, [source("solo", "solo", Some("only"))]);
        // The builder ignores variants: none are passed to the build.
        assert!(selection.build_variants.is_empty());
        assert_eq!(selection.sole_variant.as_deref(), Some("only"));
    }
    let error = deploy_error(select_in(&solo_hints(), "solo", &["other"]));
    assert!(matches!(error, DeployError::UnknownVariant { .. }));
}

#[test]
fn a_project_declaring_no_plugin_is_not_installable() {
    let error = deploy_error(select("bare", &[], &[]));
    assert_eq!(
        error,
        DeployError::NotInstallable {
            project: "bare".into()
        }
    );
}

#[tokio::test]
async fn declared_packages_follow_the_registered_builders() {
    let dir = tempfile::tempdir().expect("dir");
    let mut apvm = apvm(dir.path());
    let sources = apvm
        .declared_packages("backwpup", &strings(&["free"]))
        .expect("sources");
    assert_eq!(sources, [source("backwpup", "backwpup", Some("free"))]);
    assert!(matches!(
        apvm.declared_packages("nope", &[]),
        Err(Error::ProjectNotFound(_))
    ));

    let single = Declaring {
        variants: vec!["only"],
        slug: Some("single"),
    };
    apvm.register_project(project("single", single));
    let bare = Declaring {
        variants: Vec::new(),
        slug: None,
    };
    apvm.register_project(project("bare", bare));
    let sources = apvm.declared_packages("single", &[]).expect("sources");
    assert_eq!(sources, [source("single", "single", Some("only"))]);
    let error = deploy_error(apvm.declared_packages("bare", &[]));
    assert!(matches!(error, DeployError::NotInstallable { .. }));
}

// ── artifacts → packages ────────────────────────────────────────────────

#[test]
fn artifacts_pair_with_their_sources_in_source_order() {
    let sources = [
        source("backwpup", "backwpup-pro", Some("pro-en")),
        source("backwpup", "backwpup", Some("free")),
    ];
    let artifacts = [
        artifact(Some("free"), Path::new("/o/free.zip")),
        artifact(Some("pro-de"), Path::new("/o/pro-de.zip")),
        artifact(Some("pro-en"), Path::new("/o/pro-en.zip")),
    ];
    let paired = pair(&sources, &artifacts, None).expect("paired");
    let paths: Vec<&Path> = paired.iter().map(|a| a.path.as_path()).collect();
    // `pro-de` was not asked for: left out.
    assert_eq!(
        paths,
        [Path::new("/o/pro-en.zip"), Path::new("/o/free.zip")]
    );
}

#[test]
fn a_single_variant_build_without_a_variant_maps_to_it() {
    // Plan rev 10: such a builder records no variant in its builds.
    let sources = [source("solo", "solo", Some("only"))];
    let artifacts = [artifact(None, Path::new("/o/solo.zip"))];
    let paired = pair(&sources, &artifacts, Some("only")).expect("paired");
    assert_eq!(paired[0].path, Path::new("/o/solo.zip"));
    // Without the sole variant, it matches nothing.
    let error = deploy_error(pair(&sources, &artifacts, None));
    assert!(matches!(error, DeployError::MissingPackage { .. }));
}

#[test]
fn a_missing_or_doubled_artifact_is_package_invalid() {
    let sources = [source("backwpup", "backwpup", Some("free"))];
    let other = [artifact(Some("pro-en"), Path::new("/o/a.zip"))];
    let missing = deploy_error(pair(&sources, &other, None));
    assert_eq!(
        missing,
        DeployError::MissingPackage {
            what: "variant 'free' of 'backwpup'".into()
        }
    );
    assert_eq!(missing.code(), "package_invalid");
    assert!(!missing.is_input());
    let twice = [
        artifact(Some("free"), Path::new("/o/a.zip")),
        artifact(Some("free"), Path::new("/o/b.zip")),
    ];
    let error = deploy_error(pair(&sources, &twice, None));
    assert!(matches!(
        error,
        DeployError::AmbiguousPackage { count: 2, .. }
    ));
}

#[tokio::test]
async fn a_built_zip_must_install_to_the_declared_slug() {
    let dir = tempfile::tempdir().expect("dir");
    let hints = known_hints();
    let sources = [source("wp-rocket", "wp-rocket", None)];
    let good = [artifact(
        None,
        &write_zip(dir.path(), "good.zip", "wp-rocket"),
    )];
    let packages = packages_of(&sources, &good, None, &hints)
        .await
        .expect("packages");
    assert_eq!(packages[0].slug(), "wp-rocket");

    let wrong = [artifact(
        None,
        &write_zip(dir.path(), "wrong.zip", "imagify"),
    )];
    let error = deploy_error(packages_of(&sources, &wrong, None, &hints).await);
    assert_eq!(
        error,
        DeployError::SlugMismatch {
            what: "'wp-rocket'".into(),
            declared: "wp-rocket".into(),
            found: "imagify".into(),
        }
    );
    assert_eq!(error.code(), "package_invalid");
}

#[tokio::test]
async fn a_zip_that_is_no_plugin_is_a_sites_package_error() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("junk.zip");
    std::fs::write(&path, b"not a zip").expect("write");
    let sources = [source("wp-rocket", "wp-rocket", None)];
    let artifacts = [artifact(None, &path)];
    match packages_of(&sources, &artifacts, None, &known_hints()).await {
        Err(Error::Sites(error)) => assert_eq!(error.code(), Code::PackageInvalid),
        other => panic!("expected package_invalid, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn the_build_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = private_dir().expect("dir");
    let mode = std::fs::metadata(dir.path())
        .expect("stat")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o700);
}

// ── re-confirm after bind (P8.3/P8.6) ───────────────────────────────────

/// A network restore of `slug` on `site`.
fn restore(site: &str, slug: &str) -> BindConfirmation {
    BindConfirmation::NetworkRestore {
        site: site.into(),
        slug: Slug::new(slug).expect("slug"),
    }
}

/// A [`PlanWarning::NetworkOnlyRestore`] of `slug`.
fn restore_warning(slug: &str) -> PlanWarning {
    PlanWarning::NetworkOnlyRestore {
        slug: Slug::new(slug).expect("slug"),
    }
}

#[test]
fn only_reasons_binding_added_need_a_new_confirmation() {
    let before_shop = [restore_warning("a")];
    let before = reasons([("shop", &before_shop[..])].into_iter());
    let after_shop = [restore_warning("a"), PlanWarning::NothingSelected];
    let after_blog = [restore_warning("a"), restore_warning("b")];
    let after = reasons([("shop", &after_shop[..]), ("blog", &after_blog[..])].into_iter());
    assert_eq!(
        added(&before, after),
        [restore("blog", "a"), restore("blog", "b")]
    );
    let same = reasons([("shop", &after_shop[..])].into_iter());
    assert!(added(&before, same).is_empty());
}

#[test]
fn a_new_reason_stops_the_run_unless_allowed() {
    assert!(check_added(Vec::new(), false).is_ok());
    assert!(check_added(vec![restore("shop", "a")], true).is_ok());
    let error = deploy_error(check_added(vec![restore("shop", "a")], false));
    assert_eq!(error.code(), "confirmation_required");
    assert!(!error.is_input());
    let text = error.to_string();
    assert!(
        text.contains("site 'shop' re-activates 'a' network-wide"),
        "{text}"
    );
    assert_eq!(restore("shop", "a").kind(), "network_restore");
}

// ── the install flow ────────────────────────────────────────────────────

#[tokio::test]
async fn installs_the_injected_build_on_the_planned_sites() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let report = install_rocket(&engine, &packager, rocket_sources())
        .await
        .expect("report");
    assert_eq!(asked(&calls), ["plan", "make", "apply"]);
    assert_eq!(report.sites.len(), 1);
    let applied = engine.applied.lock().expect("applied").take();
    let applied = applied.expect("applied");
    assert_eq!(applied.package(0).expect("bound").slug(), "wp-rocket");
    assert!(applied.mutates());
}

#[tokio::test]
async fn a_plain_install_binds_without_a_new_reason() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let operation = rocket_request().operation(rocket_sources());
    let unbound = engine
        .plan(
            operation,
            PlanOptions::default(),
            &Targets::new(),
            &apvm_sites::NullReporter,
        )
        .await
        .expect("plan");
    let confirmed = ConfirmedReasons::of(&unbound);
    assert_eq!(confirmed, ConfirmedReasons::default());
    let built = FakePackager::with(&["wp-rocket"], &calls)
        .make()
        .await
        .expect("built");
    assert_eq!(built.output().commit_short, "0123456");
    assert!(built.dir().is_dir());
    let bound = built.bind(unbound).expect("bound");
    assert!(confirmed.added(&bound).is_empty());
}

#[tokio::test]
async fn a_plan_that_reaches_no_site_builds_nothing() {
    let calls = Calls::default();
    let engine = FakeEngine::new(Vec::new(), &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let report = install_rocket(&engine, &packager, rocket_sources())
        .await
        .expect("report");
    assert_eq!(asked(&calls), ["plan"]);
    assert_eq!(report.kind, OperationKind::Install);
    assert!(report.sites.is_empty());
}

#[tokio::test]
async fn a_refused_plan_builds_nothing() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let sources = vec![source("nope", "nope", None)];
    match install_rocket(&engine, &packager, sources).await {
        Err(Error::Sites(error)) => assert_eq!(error.code(), Code::InvalidInput),
        other => panic!("expected the planner's refusal, got {other:?}"),
    }
    assert_eq!(asked(&calls), ["plan"]);
}

#[tokio::test]
async fn a_package_bind_refuses_is_never_applied() {
    // A zip of another slug than declared: `bind` refuses it.
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::with(&["imagify"], &calls);
    match install_rocket(&engine, &packager, rocket_sources()).await {
        Err(Error::Sites(error)) => assert_eq!(error.code(), Code::InvalidInput),
        other => panic!("expected bind's refusal, got {other:?}"),
    }
    assert_eq!(asked(&calls), ["plan", "make"]);
}

#[tokio::test]
async fn a_failed_build_is_never_applied() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::returning(Err(Error::Build("step failed".into())), &calls);
    let result = install_rocket(&engine, &packager, rocket_sources()).await;
    assert!(matches!(result, Err(Error::Build(_))), "{result:?}");
    assert_eq!(asked(&calls), ["plan", "make"]);
}

#[tokio::test]
async fn install_build_checks_variants_and_targets_before_any_build() {
    let dir = tempfile::tempdir().expect("dir");
    let apvm = apvm(dir.path());
    let hints = apvm.plugin_hints().expect("hints");
    let manager = SiteManager::new(
        Inventory::new(),
        hints,
        SessionOptions::new(SshOptions::new()),
    );
    // The variant rules come first: no site is contacted.
    let request = InstallBuildRequest::new(
        BuildPackageRequest::new("backwpup", "branch:develop"),
        Targets::new().with_sites(["shop"]),
    );
    let sites = &apvm_sites::NullReporter;
    let result = apvm
        .install_build(&manager, request, &NullReporter, sites)
        .await;
    assert!(
        matches!(
            result,
            Err(Error::Deploy(DeployError::VariantsRequired { .. }))
        ),
        "{result:?}"
    );

    // An unknown site: the real manager refuses before connecting.
    let future = apvm.install_build(&manager, rocket_request(), &NullReporter, sites);
    assert_send(&future);
    match future.await {
        Err(Error::Sites(error)) => assert_eq!(error.code(), Code::InvalidInput),
        other => panic!("expected an unknown-site refusal, got {other:?}"),
    }
}

/// Compile-time check: napi runs `install_build` on its runtime.
fn assert_send<T: Send>(_: &T) {}

#[test]
fn requests_default_to_the_safe_choices() {
    let plain = rocket_request();
    assert_eq!(plain.policy, IfInstalled::Fail);
    assert!(plain.activate.is_none() && plain.health_check);
    assert!(!plain.options.allow_file_mods && !plain.allow_bind_confirmations);

    let request = rocket_request()
        .policy(IfInstalled::Replace)
        .activate(Some(Activation::default()))
        .health_check(false)
        .options(PlanOptions {
            allow_file_mods: true,
        })
        .allow_bind_confirmations(true);
    assert_eq!(request.policy, IfInstalled::Replace);
    assert!(request.activate.is_some() && !request.health_check);
    assert!(request.options.allow_file_mods && request.allow_bind_confirmations);

    let build = BuildPackageRequest::new("backwpup", "pr:1")
        .variants(strings(&["free"]))
        .version(Some("5.0.0".into()))
        .no_cache(true);
    assert_eq!(build.variants, ["free"]);
    assert_eq!(build.version.as_deref(), Some("5.0.0"));
    assert!(build.no_cache);
}
