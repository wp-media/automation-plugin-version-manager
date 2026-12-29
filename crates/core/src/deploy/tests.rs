//! Tests of build → package → install: the variant rules, artifact pairing
//! (incl. single-variant builds, plan rev 10), slug checks, turning a
//! finished build into packages, the bind gate (re-confirm after bind), and
//! the install flow: over a fake engine that plans with the library's pure
//! planner, and over the real `SiteManager` with apvm-sites' fake site
//! (`test-support`), each with an injected built package (a real build
//! needs the network: P8.6's gated E2E covers it).

use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use apvm_sites::ops::model::{Action, OperationKind, PlanFacts, SiteInput};
use apvm_sites::ops::plan::plan;
use apvm_sites::ops::report::{Outcome, SiteReport};
use apvm_sites::remote::SshOptions;
use apvm_sites::test_support::{self, FakeSite};
use apvm_sites::wp::{CommandOutput, PluginList, parse};
use apvm_sites::{Code, Inventory, PluginHint, SessionOptions, VariantDetection, VariantHint};
use zip::write::SimpleFileOptions;

use super::*;
use crate::build::plugins::{BuildArtifact, BuildVariant, Builder, VersionRequirement};
use crate::build::progress::BuildStep;
use crate::build::{ArtifactOrigin, BuildContext, BuildResult};
use crate::git::{RefSource, ResolvedRef};
use crate::license::LicenseError;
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

/// Write `name` into `dir`: a plugin zip with main file
/// `folder/folder.php` (as the fake site lists plugins), version `1.0.0`,
/// and `extra` `(path in folder, content)` files.
fn write_plugin(dir: &Path, name: &str, folder: &str, extra: &[(&str, &str)]) -> PathBuf {
    let path = dir.join(name);
    let file = std::fs::File::create(&path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);
    let main = "<?php\n/**\n * Plugin Name: Demo\n * Version: 1.0.0\n */\n";
    let files = std::iter::once((format!("{folder}.php"), main)).chain(
        extra
            .iter()
            .map(|(name, text)| ((*name).to_string(), *text)),
    );
    for (name, text) in files {
        zip.start_file(format!("{folder}/{name}"), SimpleFileOptions::default())
            .expect("start file");
        zip.write_all(text.as_bytes()).expect("write file");
    }
    zip.finish().expect("finish zip");
    path
}

/// [`write_plugin`] without extra files.
fn write_zip(dir: &Path, name: &str, folder: &str) -> PathBuf {
    write_plugin(dir, name, folder, &[])
}

/// BackWPup pro's marker file, as the English edition (`pro-en`) has it.
const PRO_EN_MARKER: (&str, &str) = (
    "inc/Pro/License/License.php",
    "<?php $url = 'https://backwpup.com/';\n",
);

/// A delivered artifact of `variant` at `path`.
fn artifact(variant: Option<&str>, path: &Path) -> ProducedArtifact {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    ProducedArtifact::new(variant.map(str::to_string), path.to_path_buf(), name, 1)
        .with_origin(ArtifactOrigin::Built)
}

/// A build output delivering `artifacts`.
fn output_with(artifacts: Vec<ProducedArtifact>) -> BuildOutput {
    BuildOutput {
        result: BuildResult::new(
            artifacts,
            PathBuf::from("/build"),
            "1.0.0".into(),
            Vec::new(),
        ),
        resolved_ref: ResolvedRef {
            input: "branch:develop".into(),
            source: RefSource::Branch("develop".into()),
            git_ref: "develop".into(),
            commit_sha: None,
            fork: None,
        },
        commit: "0123456789abcdef".into(),
        commit_short: "0123456".into(),
        branch: "develop".into(),
        version_override: None,
        local: None,
        from_repo: None,
        license: None,
        container: None,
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

    /// The plan `apply` got.
    fn applied(&self) -> BatchPlan<Bound> {
        let applied = self.applied.lock().expect("applied").take();
        applied.expect("a plan was applied")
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
        // The apply uploads the zips: they must still be on disk.
        let mut index = 0;
        while let Some(package) = plan.package(index) {
            let path = package.path();
            assert!(path.is_file(), "{} is gone", path.display());
            index += 1;
        }
        let sites = plan
            .sites()
            .iter()
            .map(|site| SiteReport::new(site.site.clone()))
            .collect();
        *self.applied.lock().expect("applied") = Some(plan);
        Report::new(OperationKind::Install, sites)
    }
}

/// A [`Packager`] that hands out a prepared result once; with a fake site,
/// it first queues the apply's probe there (the apply runs right after).
struct FakePackager {
    /// The result.
    result: Mutex<Option<Result<BuiltPackages>>>,
    /// What was asked.
    calls: Calls,
    /// The fake site whose apply probe it queues.
    site: Option<FakeSite>,
}

impl FakePackager {
    /// Hands out zips whose folders are `folders`, in a private directory.
    fn with(folders: &[&str], calls: &Calls) -> Self {
        Self::returning(Ok(built(folders)), calls)
    }

    /// Hands out `result`.
    fn returning(result: Result<BuiltPackages>, calls: &Calls) -> Self {
        Self {
            result: Mutex::new(Some(result)),
            calls: Arc::clone(calls),
            site: None,
        }
    }

    /// The same packager, queueing `site`'s apply probe when it makes.
    fn probing(mut self, site: &FakeSite) -> Self {
        self.site = Some(site.clone());
        self
    }
}

impl Packager for FakePackager {
    async fn make(&self) -> Result<BuiltPackages> {
        record(&self.calls, "make");
        if let Some(site) = &self.site {
            site.queue_probes(1);
        }
        let taken = self.result.lock().expect("result").take();
        taken.unwrap_or_else(|| Err(Error::Build("made twice".into())))
    }
}

/// Built packages of zips whose folders are `folders`, in a private
/// directory.
fn built(folders: &[&str]) -> BuiltPackages {
    let dir = private_dir().expect("dir");
    let packages = folders
        .iter()
        .map(|folder| {
            let path = write_zip(dir.path(), &format!("{folder}.zip"), folder);
            PluginPackage::inspect(path, &known_hints()).expect("a package")
        })
        .collect();
    BuiltPackages {
        packages,
        output: output_with(Vec::new()),
        dir,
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
async fn install_rocket<E: Engine>(
    engine: &E,
    packager: &FakePackager,
    request: &InstallBuildRequest,
) -> Result<InstallBuildOutcome> {
    let reporter = &apvm_sites::NullReporter;
    install(engine, packager, rocket_sources(), request, reporter).await
}

/// The plan of `request` with `sources` on `engine`.
async fn plan_on(
    engine: &FakeEngine,
    request: &InstallBuildRequest,
    sources: Vec<PackageSource>,
) -> BatchPlan<Unbound> {
    let operation = request.operation(sources);
    let reporter = &apvm_sites::NullReporter;
    let options = PlanOptions::default();
    let targets = Targets::new();
    let plan = engine.plan(operation, options, &targets, reporter);
    plan.await.expect("plan")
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
    // A typed variant of any length is shown cut.
    let cut = format!("{}…", "z".repeat(apvm_sites::MAX_PRINTED_CHARS));
    let huge = "z".repeat(5_000);
    let unknown = deploy_error(select_in(&known_hints(), "backwpup", &[huge.as_str()]));
    let text = unknown.to_string();
    assert!(
        text.contains(&format!("has no variant '{cut}' (")),
        "{text}"
    );
    let twice = DeployError::DuplicateVariant { variant: huge };
    assert_eq!(twice.to_string(), format!("variant '{cut}' is given twice"));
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

#[tokio::test]
async fn the_registry_declares_as_the_instance_does() {
    let dir = tempfile::tempdir().expect("dir");
    let apvm = apvm(dir.path());
    let registry = crate::projects::ProjectRegistry::with_known_projects();
    for (project, variants) in [
        ("backwpup", strings(&["free", "pro-en"])),
        ("imagify", Vec::new()),
        ("wp-rocket", Vec::new()),
    ] {
        assert_eq!(
            registry
                .declared_packages(project, &variants)
                .expect("sources"),
            apvm.declared_packages(project, &variants).expect("sources"),
            "{project}"
        );
    }
    // The variant rules and an unknown project refuse alike.
    assert_eq!(
        deploy_error(registry.declared_packages("backwpup", &[])),
        deploy_error(apvm.declared_packages("backwpup", &[]))
    );
    assert!(matches!(
        registry.declared_packages("nope", &[]),
        Err(Error::ProjectNotFound(_))
    ));
}

// ── artifacts → packages ────────────────────────────────────────────────

#[test]
fn the_build_gets_variants_only_for_a_multi_variant_project() {
    let dir = Path::new("/private/out");
    let request = BuildPackageRequest::new("backwpup", "pr:7")
        .variants(strings(&["free", "pro-en"]))
        .version(Some("5.0.0".into()))
        .no_cache(true);
    let selection = select_in(&known_hints(), "backwpup", &["free", "pro-en"]).expect("ok");
    let build = build_request(&request, &selection, dir);
    assert_eq!(
        (build.project.as_str(), build.git_ref.as_str()),
        ("backwpup", "pr:7")
    );
    assert_eq!(build.variants, ["free", "pro-en"]);
    assert_eq!(build.version.as_deref(), Some("5.0.0"));
    assert!(build.no_cache);
    assert_eq!(build.output_dir, dir);

    let solo = BuildPackageRequest::new("solo", "pr:7").variants(strings(&["only"]));
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    assert!(build_request(&solo, &selection, dir).variants.is_empty());
}

#[test]
fn the_build_carries_the_request_approval() {
    let dir = Path::new("/private/out");
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    let plain = BuildPackageRequest::new("solo", "pr:7");
    assert_eq!(plain.fork_approval, ForkApproval::Deny);
    assert_eq!(
        build_request(&plain, &selection, dir).fork_approval,
        ForkApproval::Deny
    );
    let sha = "c".repeat(40);
    for approval in [ForkApproval::Any, ForkApproval::Commit(sha)] {
        let request = BuildPackageRequest::new("solo", "pr:7").fork_approval(approval.clone());
        assert_eq!(
            build_request(&request, &selection, dir).fork_approval,
            approval
        );
    }
}

#[test]
fn the_build_carries_the_advisor_which_is_not_logged() {
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    let plain = BuildPackageRequest::new("solo", "pr:7");
    for given in [None, Some(crate::Advisor::warn_only())] {
        let request = plain.clone().advise(given.clone());
        let build = build_request(&request, &selection, Path::new("/private/out"));
        assert_eq!(build.advisor, given);
        assert_eq!(request.log_line(), plain.log_line());
    }
    assert_eq!(plain.advisor, None);
}

#[test]
fn the_build_carries_the_request_for_a_container() {
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    let plain = BuildPackageRequest::new("solo", "pr:7");
    assert_eq!(plain.container, None);
    let podman = ContainerRequest::new().engine(Some(apvm_container::Kind::Podman));
    for container in [None, Some(podman)] {
        let request = plain.clone().container(container.clone());
        let build = build_request(&request, &selection, Path::new("/private/out"));
        assert_eq!(build.container, container);
    }
}

#[test]
fn the_build_carries_the_request_local_source() {
    let dir = Path::new("/private/out");
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    let plain = BuildPackageRequest::new("solo", "pr:7");
    assert_eq!(plain.local, None);
    assert_eq!(build_request(&plain, &selection, dir).local, None);
    for uncommitted in [false, true] {
        let local = LocalSource::new("/src/solo").uncommitted(uncommitted);
        let request = BuildPackageRequest::new("solo", "HEAD").local(Some(local.clone()));
        assert_eq!(request.local.as_ref(), Some(&local));
        assert_eq!(build_request(&request, &selection, dir).local, Some(local));
    }
    // `None` clears a source set before.
    let cleared = BuildPackageRequest::new("solo", "HEAD")
        .local(Some(LocalSource::new("/src/solo")))
        .local(None);
    assert_eq!(build_request(&cleared, &selection, dir).local, None);
}

#[test]
fn the_build_carries_the_request_other_repository() {
    let dir = Path::new("/private/out");
    let selection = select_in(&solo_hints(), "solo", &["only"]).expect("ok");
    let plain = BuildPackageRequest::new("solo", "pr:7");
    assert_eq!(plain.from_repo, None);
    assert_eq!(build_request(&plain, &selection, dir).from_repo, None);
    let repo = GitHubRepo::parse("o/r").unwrap();
    let request = BuildPackageRequest::new("solo", "pr:7").from_repo(Some(repo.clone()));
    assert_eq!(request.from_repo.as_ref(), Some(&repo));
    assert_eq!(
        build_request(&request, &selection, dir).from_repo,
        Some(repo)
    );
}

/// The key and the email of [`reseller`].
const LICENSE_SECRETS: [&str; 2] = ["fakekey1", "qa@example.test"];

/// A license named `reseller`.
fn reseller() -> License {
    let [key, email] = LICENSE_SECRETS;
    License::new("reseller", email, key).expect("a license")
}

/// Check that `text` has neither the key nor the email of [`reseller`].
fn assert_no_secret(text: &str) {
    for secret in LICENSE_SECRETS {
        assert!(!text.contains(secret), "{text}");
    }
}

#[test]
fn the_build_carries_the_request_license_also_once_approved() {
    let dir = Path::new("/private/out");
    let selection = select_in(&known_hints(), "wp-rocket", &[]).expect("ok");
    let plain = BuildPackageRequest::new("wp-rocket", "pr:7");
    assert_eq!(plain.license, None);
    assert_eq!(build_request(&plain, &selection, dir).license, None);

    let asked = plain.license(Some(reseller()));
    let approved = asked.clone().fork_approval(ForkApproval::Any);
    for request in [&asked, &approved] {
        let built = build_request(request, &selection, dir);
        assert_eq!(built.license, Some(reseller()));
    }
    // `None` clears one set before.
    let cleared = approved.license(None);
    assert_eq!(build_request(&cleared, &selection, dir).license, None);
}

#[test]
fn neither_requests_nor_their_log_line_show_a_key_or_an_email() {
    let build = BuildPackageRequest::new("wp-rocket", "pr:7").license(Some(reseller()));
    let install = InstallBuildRequest::new(build.clone(), Targets::new());
    for text in [
        build.log_line(),
        format!("{build:?}"),
        format!("{install:#?}"),
    ] {
        assert!(text.contains("reseller"), "control: {text}");
        assert_no_secret(&text);
    }
}

#[test]
fn the_log_line_names_a_license_only_when_set() {
    let base = "build: project wp-rocket ref 'pr:7' variants - version - no-cache no";
    let plain = BuildPackageRequest::new("wp-rocket", "pr:7");
    assert_eq!(plain.log_line(), base);
    let licensed = plain.license(Some(reseller()));
    assert_eq!(licensed.log_line(), format!("{base} license 'reseller'"));
    // After every other suffix, the limits included.
    let full = licensed
        .fork_approval(ForkApproval::Any)
        .local(Some(LocalSource::new("/r")))
        .from_repo(Some(GitHubRepo::parse("o/r").unwrap()))
        .limits(limits(minutes(120), None));
    assert_eq!(
        full.log_line(),
        format!(
            "{base} approval any local '/r' repo 'o/r' build-timeout 2 h \
             build-step-timeout none license 'reseller'"
        )
    );
}

#[test]
fn a_build_uses_the_container_asked_for_unless_it_is_a_release() {
    use ContainerUse::{No, UnlessRelease, Yes};
    let registry = ProjectRegistry::with_known_projects();
    let clone = || Some(LocalSource::new("/r"));
    let other = || Some(GitHubRepo::parse("o/r").unwrap());
    for (project, git_ref, local, repo, expected) in [
        ("backwpup", "pr:7", None, None, Yes),
        ("backwpup", "tag:v5.6.8", None, None, Yes),
        ("backwpup", "release:v5.6.8", None, None, No),
        ("backwpup", " Release:latest", None, None, No),
        ("backwpup", "5.6.8", None, None, UnlessRelease),
        ("backwpup", " v5.6.8 ", None, None, UnlessRelease),
        // A clone and another repository have none
        ("backwpup", "5.6.8", clone(), None, Yes),
        ("backwpup", "5.6.8", None, other(), Yes),
        // apvm downloads none of theirs
        ("wp-rocket", "3.24.5", None, None, Yes),
        ("imagify", "2.2.7", None, None, Yes),
        ("imagify", "release:v2.2.7", None, None, No),
        ("of-somebody", "1.2.3", None, None, UnlessRelease),
    ] {
        let system = BuildPackageRequest::new(project, git_ref)
            .local(local)
            .from_repo(repo);
        assert_eq!(system.container_use(&registry), No, "{project} {git_ref}");
        let request = system.clone().container(Some(ContainerRequest::new()));
        let found = request.container_use(&registry);
        assert_eq!(found, expected, "{project} {git_ref}");
        let logged = match expected {
            No => "",
            Yes => " container yes",
            UnlessRelease => " container unless-release",
        };
        assert_eq!(
            request.log_line(),
            format!("{}{logged}", system.log_line()),
            "{project} {git_ref}"
        );
    }
    // After every other suffix
    let full = BuildPackageRequest::new("wp-rocket", "pr:7")
        .license(Some(reseller()))
        .container(Some(ContainerRequest::new()));
    let line = full.log_line();
    assert!(
        line.ends_with(" license 'reseller' container yes"),
        "{line}"
    );
}

#[test]
fn the_log_line_names_another_repository_only_when_set() {
    let base = "build: project imagify ref 'pr:7' variants - version - no-cache no";
    let request = |repo: Option<&str>| {
        BuildPackageRequest::new("imagify", "pr:7")
            .from_repo(repo.map(|r| GitHubRepo::parse(r).unwrap()))
    };
    assert_eq!(request(None).log_line(), base);
    assert_eq!(
        request(Some("Some-One/imagify.ghsa_1")).log_line(),
        format!("{base} repo 'Some-One/imagify.ghsa_1'")
    );
    // After the approval, as typed (a trailing `.git` dropped).
    let approved = request(Some("o/r.git")).fork_approval(ForkApproval::Any);
    assert_eq!(
        approved.log_line(),
        format!("{base} approval any repo 'o/r'")
    );
}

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

/// A finished BackWPup build of free, pro-de and pro-en in a private
/// directory, packaged for `requested`.
async fn backwpup_build(requested: &[&str]) -> Result<BuiltPackages> {
    let dir = private_dir().expect("dir");
    let pro_de = (PRO_EN_MARKER.0, "<?php $url = 'https://backwpup.de/';\n");
    let artifacts = vec![
        artifact(Some("free"), &write_zip(dir.path(), "free.zip", "backwpup")),
        artifact(
            Some("pro-de"),
            &write_plugin(dir.path(), "pro-de.zip", "backwpup-pro", &[pro_de]),
        ),
        artifact(
            Some("pro-en"),
            &write_plugin(dir.path(), "pro-en.zip", "backwpup-pro", &[PRO_EN_MARKER]),
        ),
    ];
    let hints = known_hints();
    let selection = select_in(&hints, "backwpup", requested)?;
    package_build(&selection, &hints, output_with(artifacts), dir).await
}

#[tokio::test]
async fn a_finished_multi_variant_build_packages_each_declared_variant() {
    let built = backwpup_build(&["pro-en", "free"]).await.expect("built");
    let packages = built.packages();
    let slugs: Vec<&str> = packages.iter().map(PluginPackage::slug).collect();
    assert_eq!(slugs, ["backwpup-pro", "backwpup"]);
    let variants: Vec<&VariantDetection> = packages.iter().map(PluginPackage::variant).collect();
    assert_eq!(
        variants,
        [
            &VariantDetection::Detected("pro-en".into()),
            &VariantDetection::Detected("free".into()),
        ]
    );
    // The zips live in the build's private directory until it is dropped.
    assert!(packages.iter().all(|p| p.path().starts_with(built.dir())));
    let dir = built.dir().to_path_buf();
    assert_eq!(built.into_output().commit_short, "0123456");
    assert!(!dir.exists(), "the directory goes with the packages");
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

#[test]
fn errors_have_the_stable_code_of_their_cause() {
    // Deploy and library refusals keep their own.
    let conflict = Error::Deploy(DeployError::VariantConflict {
        slug: "backwpup-pro".into(),
        variants: vec!["pro-de".into(), "pro-en".into()],
    });
    assert_eq!(error_code(&conflict), "variant_conflict");
    let confirm = Error::Deploy(DeployError::ConfirmationRequired {
        reasons: Vec::new(),
    });
    assert_eq!(error_code(&confirm), "confirmation_required");
    let changed = Error::Sites(apvm_sites::Error::InventoryChanged {
        path: PathBuf::from("inventory.json"),
    });
    assert_eq!(error_code(&changed), "inventory_changed");
    // What the user fixes in the arguments or the config.
    let fixable = [
        Error::ProjectNotFound("nope".into()),
        Error::RefNotFound("Branch 'x' not found".into()),
        Error::Config("invalid JSON".into()),
        Error::ReleaseNotFound {
            tag: "v9".into(),
            repo: "o/r".into(),
        },
        crate::LicenseError::InvalidKey.into(),
        crate::LicenseError::NameHoldsKey.into(),
    ];
    for error in &fixable {
        assert_eq!(error_code(error), "invalid_input", "{error:?}");
    }
    // Every other failure of the build.
    let failed = [
        Error::Git("clone failed".into()),
        Error::Build("composer failed".into()),
        Error::Io(std::io::Error::other("disk")),
        crate::LicenseError::Locked {
            path: PathBuf::from("licenses.json"),
            waited: std::time::Duration::from_secs(10),
        }
        .into(),
    ];
    for error in &failed {
        assert_eq!(error_code(error), BUILD_FAILED, "{error:?}");
    }
    assert_eq!(BUILD_FAILED, "build_failed");
    // Stopped at a limit, of the build or of one step.
    for step in [None, Some("npm ci".to_string())] {
        let limit = std::time::Duration::from_secs(60);
        let stopped = Error::BuildTimedOut { limit, step };
        assert_eq!(error_code(&stopped), BUILD_TIMED_OUT, "{stopped:?}");
    }
    assert_eq!(BUILD_TIMED_OUT, "build_timed_out");
    // A fork PR the caller did not approve (S4).
    let refused = [
        Error::ForkNotApproved {
            pr: 7,
            head_repo: None,
            head_label: None,
            commit: None,
            in_container: false,
        },
        Error::ForkApprovalStale {
            pr: 7,
            approved: "a".repeat(40),
            current: None,
        },
    ];
    for error in &refused {
        assert_eq!(error_code(error), NOT_APPROVED, "{error:?}");
    }
    assert_eq!(NOT_APPROVED, "not_approved");
}

#[test]
fn unapproved_local_code_is_not_approved_and_an_unusable_repo_is_invalid_input() {
    let untrusted = Error::LocalRepoNotTrusted {
        path: PathBuf::from("/src/wp-rocket"),
        origin: None,
        reason: Box::new(crate::git::UntrustedReason::NoOrigin),
        commit: "b".repeat(40),
        in_container: false,
    };
    assert_eq!(error_code(&untrusted), NOT_APPROVED);
    let moved = Error::LocalApprovalStale {
        path: PathBuf::from("/src/wp-rocket"),
        approved: "a".repeat(40),
        current: "b".repeat(40),
    };
    assert_eq!(error_code(&moved), NOT_APPROVED);
    let unusable = Error::LocalRepo {
        path: PathBuf::from("/nope"),
        reason: "is not a directory".into(),
    };
    assert_eq!(error_code(&unusable), "invalid_input");
}

#[test]
fn source_repo_refusals_are_not_approved_and_bad_repos_invalid_input() {
    // Build-sources S4/S8/S10: another repository needing an approval, or
    // one the caller named wrong.
    let refused = [
        Error::SourceRepoNotTrusted {
            repo: "o/r".into(),
            reference: "pr:1".into(),
            commit: Some("b".repeat(40)),
            in_container: false,
        },
        Error::SourceRepoNotTrusted {
            repo: "o/r".into(),
            reference: "develop".into(),
            commit: None,
            in_container: false,
        },
        Error::SourceRepoApprovalStale {
            repo: "o/r".into(),
            approved: "a".repeat(40),
            current: None,
        },
    ];
    for error in &refused {
        assert_eq!(error_code(error), NOT_APPROVED, "{error:?}");
    }
    let fixable = [
        Error::SourceRepoNotFound { repo: "o/r".into() },
        Error::InvalidSourceRepo("drop it".into()),
    ];
    for error in &fixable {
        assert_eq!(error_code(error), "invalid_input", "{error:?}");
    }
}

#[test]
fn a_container_build_that_fails_has_the_code_of_its_reason() {
    use apvm_container::{Error as Failure, Kind};
    let killed = Failure::Died {
        engine: Kind::Podman,
        step: apvm_container::shown::Shown::line("npm ci"),
        killed: true,
        limited: true,
    };
    let absent = Failure::NoEngine { wanted: None };
    for (error, code) in [
        (Failure::InsideContainer, "container_unavailable"),
        (absent, "container_unavailable"),
        (killed, "container_failed"),
    ] {
        let text = error.to_string();
        let error = Error::Container {
            error: Box::new(error),
            untrusted: true,
        };
        assert_eq!(error_code(&error), code);
        assert_eq!(error.to_string(), text, "nothing is added");
    }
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
    let text = error.to_string();
    assert!(
        text.contains("site 'shop' re-activates 'a' network-wide"),
        "{text}"
    );
    assert_eq!(restore("shop", "a").kind(), "network_restore");
}

#[test]
fn switches_beyond_a_site_are_network_switch_reasons() {
    // A multisite where BackWPup free is network-active: activating pro
    // on the site switches free off network-wide.
    let mut input = site(
        "net",
        &[
            ("backwpup/backwpup.php", "active-network", "5.0"),
            ("backwpup-pro/backwpup.php", "inactive", "5.0"),
        ],
    );
    input.facts.multisite = true;
    let output = |json: &'static str| CommandOutput::new(0, json.as_bytes(), b"");
    let network = r#"{"current":1,"sites":[{"id":1,"url":"http://n.test/","active_hex":[]}]}"#;
    input.subsites = Some(
        parse::subsite_activations(&output(network))
            .expect("read")
            .value,
    );
    let request = OperationRequest::Activate {
        plugins: apvm_sites::ops::model::PluginSelection::Slugs(vec![
            Slug::new("backwpup-pro").expect("slug"),
        ]),
        activation: Activation {
            network: false,
            keep_siblings: false,
        },
        health_check: false,
    };
    let plan = apvm_sites::ops::plan::plan(
        request,
        PlanOptions::default(),
        &known_hints(),
        std::slice::from_ref(&input),
    )
    .expect("plan");
    let switch = BindConfirmation::NetworkSwitch {
        site: "net".into(),
        sibling: Slug::new("backwpup").expect("slug"),
    };
    assert_eq!(
        site_reasons(plan.sites()).into_iter().collect::<Vec<_>>(),
        std::slice::from_ref(&switch)
    );
    assert_eq!(switch.kind(), "network_switch");
    assert_eq!(
        switch.to_string(),
        "site 'net' switches 'backwpup' off beyond itself (network-wide, or on other sites \
         of the network)"
    );
    // The same switch on a single site is not one.
    input.facts.multisite = false;
    input.plugins = list(&[
        ("backwpup/backwpup.php", "active", "5.0"),
        ("backwpup-pro/backwpup.php", "inactive", "5.0"),
    ]);
    let request = OperationRequest::Activate {
        plugins: apvm_sites::ops::model::PluginSelection::Slugs(vec![
            Slug::new("backwpup-pro").expect("slug"),
        ]),
        activation: Activation::default(),
        health_check: false,
    };
    let plan =
        apvm_sites::ops::plan::plan(request, PlanOptions::default(), &known_hints(), &[input])
            .expect("plan");
    assert!(site_reasons(plan.sites()).is_empty());
}

#[test]
fn a_build_bound_network_only_adds_its_network_switch() {
    // BackWPup free is active on its own on site 2 of the network; pro
    // (pro-en) is installed from a build with `--activate`. Unbound, it is
    // a site activation: no switch beyond the site. The bound package is
    // network-only: its activation switches free off on site 2 too.
    let mut input = site("net", &[("backwpup/backwpup.php", "inactive", "5.0")]);
    input.facts.multisite = true;
    let network = r#"{"current":1,"sites":[{"id":1,"url":"http://n.test/","active_hex":[]},{"id":2,"url":"http://n.test/two/","active_hex":["6261636b777075702f6261636b777075702e706870"]}]}"#;
    input.subsites = Some(
        parse::subsite_activations(&CommandOutput::new(0, network.as_bytes(), b""))
            .expect("read")
            .value,
    );
    let request = OperationRequest::Install {
        sources: select_in(&known_hints(), "backwpup", &["pro-en"])
            .expect("selection")
            .sources,
        policy: IfInstalled::Fail,
        activate: Some(Activation::default()),
        health_check: false,
    };
    let unbound = plan(request, PlanOptions::default(), &known_hints(), &[input]).expect("plan");
    assert!(
        unbound.is_complete(),
        "{:?}",
        unbound.sites()[0].pending_reads
    );
    let confirmed = ConfirmedReasons::of(&unbound);
    assert_eq!(confirmed, ConfirmedReasons::default());
    let dir = private_dir().expect("dir");
    let path = dir.path().join("backwpup-pro.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).expect("create zip"));
    let main =
        "<?php\n/**\n * Plugin Name: BackWPup Pro\n * Version: 5.1.0\n * Network: true\n */\n";
    for (name, text) in [("backwpup.php", main), PRO_EN_MARKER] {
        zip.start_file(format!("backwpup-pro/{name}"), SimpleFileOptions::default())
            .expect("start file");
        zip.write_all(text.as_bytes()).expect("write file");
    }
    zip.finish().expect("finish zip");
    let package = PluginPackage::inspect(path, &known_hints()).expect("a package");
    let bound = unbound.bind(vec![package]).expect("bound");
    assert_eq!(
        confirmed.added(&bound),
        [BindConfirmation::NetworkSwitch {
            site: "net".into(),
            sibling: Slug::new("backwpup").expect("slug"),
        }]
    );
    // The bind gate refuses it unless the request allows it.
    let error = deploy_error(check_added(confirmed.added(&bound), false));
    assert_eq!(error.code(), "confirmation_required");
    assert!(check_added(confirmed.added(&bound), true).is_ok());
}

/// [`bind_gated`] of a real WP Rocket plan whose reasons are `before`
/// while it is unbound and `after` once `bind` ran: by when it is asked,
/// not by how often, so a gate reading both from the bound plan fails.
async fn gate(
    before: &[BindConfirmation],
    after: &[BindConfirmation],
    allowed: bool,
) -> Result<BatchPlan<Bound>> {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let plan = plan_on(&engine, &rocket_request(), rocket_sources()).await;
    let packages = built(&["wp-rocket"]);
    let asks = Cell::new(0);
    let is_bound = Cell::new(false);
    let reasons_of = |_: &[SitePlan]| {
        asks.set(asks.get() + 1);
        let reasons = if is_bound.get() { after } else { before };
        reasons.iter().cloned().collect()
    };
    let bind = |plan| {
        is_bound.set(true);
        packages.bind(plan)
    };
    let bound = bind_gated(plan, bind, reasons_of, allowed);
    assert_eq!(asks.get(), 2, "reasons are read before and after bind");
    bound
}

#[tokio::test]
async fn the_bind_gate_refuses_reasons_only_binding_added() {
    let new = [restore("shop", "wp-rocket")];
    let error = deploy_error(gate(&[], &new, false).await);
    assert_eq!(
        error,
        DeployError::ConfirmationRequired {
            reasons: new.to_vec()
        }
    );
    // Allowed, or already shown when the plan was confirmed: bound.
    let bound = gate(&[], &new, true).await.expect("allowed");
    assert_eq!(bound.package(0).map(PluginPackage::slug), Some("wp-rocket"));
    assert!(gate(&new, &new, false).await.is_ok());
    assert!(gate(&[], &[], false).await.is_ok());
}

#[tokio::test]
async fn a_bind_refusal_comes_before_the_gate() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let plan = plan_on(&engine, &rocket_request(), rocket_sources()).await;
    let wrong = built(&["imagify"]);
    let result = bind_gated(plan, |plan| wrong.bind(plan), site_reasons, false);
    match result {
        Err(Error::Sites(error)) => assert_eq!(error.code(), Code::InvalidInput),
        other => panic!("expected bind's refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_plain_install_binds_without_a_new_reason() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let unbound = plan_on(&engine, &rocket_request(), rocket_sources()).await;
    let confirmed = ConfirmedReasons::of(&unbound);
    assert_eq!(confirmed, ConfirmedReasons::default());
    let packages = built(&["wp-rocket"]);
    assert_eq!(packages.output().commit_short, "0123456");
    assert!(packages.dir().is_dir());
    let bound = packages.bind(unbound).expect("bound");
    assert!(confirmed.added(&bound).is_empty());
}

// ── the install flow over a fake engine ─────────────────────────────────

#[tokio::test]
async fn installs_the_injected_build_on_the_planned_sites() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let outcome = install_rocket(&engine, &packager, &rocket_request())
        .await
        .expect("outcome");
    assert_eq!(asked(&calls), ["plan", "make", "apply"]);
    assert_eq!(outcome.report.sites.len(), 1);
    let build = outcome.build.expect("what was built");
    assert_eq!(build.commit_short, "0123456");
    let applied = engine.applied();
    assert_eq!(applied.package(0).expect("bound").slug(), "wp-rocket");
    assert!(applied.mutates());
}

#[tokio::test]
async fn free_and_pro_from_one_build_bind_side_by_side() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packages = backwpup_build(&["free", "pro-en"]).await.expect("built");
    let packager = FakePackager::returning(Ok(packages), &calls);
    let build = BuildPackageRequest::new("backwpup", "pr:7").variants(strings(&["free", "pro-en"]));
    let request = InstallBuildRequest::new(build, Targets::new().with_sites(["shop"]));
    let sources = select_in(&known_hints(), "backwpup", &["free", "pro-en"])
        .expect("selection")
        .sources;
    let reporter = &apvm_sites::NullReporter;
    let outcome = install(&engine, &packager, sources, &request, reporter)
        .await
        .expect("outcome");
    assert!(outcome.build.is_some());
    let applied = engine.applied();
    let bound: Vec<&str> = (0..2)
        .filter_map(|index| applied.package(index).map(PluginPackage::slug))
        .collect();
    assert_eq!(bound, ["backwpup", "backwpup-pro"]);
    let steps = &applied.sites()[0].steps;
    let installs = steps
        .iter()
        .filter(|step| matches!(step.action, Action::Install { .. }));
    assert_eq!(installs.count(), 2);
}

#[tokio::test]
async fn a_plan_that_reaches_no_site_builds_nothing() {
    let calls = Calls::default();
    let engine = FakeEngine::new(Vec::new(), &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let outcome = install_rocket(&engine, &packager, &rocket_request())
        .await
        .expect("outcome");
    assert_eq!(asked(&calls), ["plan"]);
    assert_eq!(outcome.report.kind, OperationKind::Install);
    assert!(outcome.report.sites.is_empty());
    assert!(outcome.build.is_none());
}

#[tokio::test]
async fn a_plan_whose_items_all_skip_or_block_builds_nothing() {
    // WP Rocket is installed on both sites: skipped under `skip`, blocked
    // (`already_installed`) under the default `fail`. No step anywhere.
    let installed = [("wp-rocket/wp-rocket.php", "active", "3.0")];
    for (policy, expected) in [
        (IfInstalled::Skip, Outcome::Skipped),
        (IfInstalled::Fail, Outcome::Blocked),
    ] {
        let calls = Calls::default();
        let sites = vec![site("shop", &installed), site("blog", &installed)];
        let engine = FakeEngine::new(sites, &calls);
        let packager = FakePackager::with(&["wp-rocket"], &calls);
        let request = rocket_request().policy(policy);
        let outcome = install_rocket(&engine, &packager, &request)
            .await
            .expect("outcome");
        assert_eq!(asked(&calls), ["plan"], "{policy:?}");
        assert!(outcome.build.is_none());
        // The plan's own report: what an apply would give, never applied.
        let plan = plan_on(&engine, &request, rocket_sources()).await;
        assert_eq!(outcome.report, Report::of_plan(&plan));
        let outcomes: Vec<Outcome> = outcome
            .report
            .sites
            .iter()
            .map(|site| site.items[0].outcome)
            .collect();
        assert_eq!(outcomes, [expected, expected], "{policy:?}");
    }
}

#[tokio::test]
async fn a_refused_plan_builds_nothing() {
    let calls = Calls::default();
    let engine = FakeEngine::new(vec![site("shop", &[])], &calls);
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let sources = vec![source("nope", "nope", None)];
    let reporter = &apvm_sites::NullReporter;
    match install(&engine, &packager, sources, &rocket_request(), reporter).await {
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
    match install_rocket(&engine, &packager, &rocket_request()).await {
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
    let result = install_rocket(&engine, &packager, &rocket_request()).await;
    assert!(matches!(result, Err(Error::Build(_))), "{result:?}");
    assert_eq!(asked(&calls), ["plan", "make"]);
}

// ── the install flow over the real SiteManager ──────────────────────────

/// The real manager of one fake site `shop` holding `plugins`, its plan's
/// probe queued.
fn real_manager(plugins: &[(&str, &str)]) -> (SiteManager, FakeSite) {
    let site = FakeSite::new(plugins);
    site.queue_probes(1);
    let manager = test_support::manager(&[("shop", &site)], known_hints()).expect("manager");
    (manager, site)
}

/// [`real_manager`] over the main site of a multisite network.
fn real_multisite_manager(plugins: &[(&str, &str)]) -> (SiteManager, FakeSite) {
    let site = FakeSite::multisite(plugins);
    site.queue_probes(1);
    let manager = test_support::manager(&[("shop", &site)], known_hints()).expect("manager");
    (manager, site)
}

/// Built packages of one network-only (`Network: true`) zip of `folder`,
/// in a private directory.
fn network_only_built(folder: &str) -> BuiltPackages {
    let dir = private_dir().expect("dir");
    let path = dir.path().join(format!("{folder}.zip"));
    let file = std::fs::File::create(&path).expect("create zip");
    let mut zip = zip::ZipWriter::new(file);
    let main = "<?php\n/**\n * Plugin Name: Demo\n * Version: 1.0.0\n * Network: true\n */\n";
    zip.start_file(
        format!("{folder}/{folder}.php"),
        SimpleFileOptions::default(),
    )
    .expect("start file");
    zip.write_all(main.as_bytes()).expect("write file");
    zip.finish().expect("finish zip");
    let package = PluginPackage::inspect(path, &known_hints()).expect("a package");
    assert!(package.headers().network, "network-only");
    BuiltPackages {
        packages: vec![package],
        output: output_with(Vec::new()),
        dir,
    }
}

/// The position of `op` in `ops`.
fn position(ops: &[String], op: &str) -> usize {
    let found = ops.iter().position(|seen| seen == op);
    found.unwrap_or_else(|| panic!("{op} not in {ops:?}"))
}

#[tokio::test]
async fn a_fresh_install_runs_through_the_real_manager() {
    let (manager, site) = real_manager(&[]);
    let calls = Calls::default();
    let packager = FakePackager::with(&["wp-rocket"], &calls).probing(&site);
    let outcome = install_rocket(&manager, &packager, &rocket_request())
        .await
        .expect("outcome");
    assert!(outcome.report.ok(), "{:?}", outcome.report);
    assert_eq!(outcome.report.sites[0].items[0].outcome, Outcome::Done);
    assert!(outcome.build.is_some());
    assert_eq!(site.status("wp-rocket"), "inactive");
    let ops = site.ops();
    // Staged, installed from the uploaded zip, then cleaned up.
    let upload = position(&ops, "stage upload 1");
    assert!(upload < position(&ops, "install wp-rocket"), "{ops:?}");
}

/// A reporter keeping every event.
fn recorder(events: &Mutex<Vec<SiteEvent>>) -> impl SiteReporter + '_ {
    apvm_sites::ClosureReporter::new(move |event: &SiteEvent| {
        events.lock().expect("events").push(event.clone());
    })
}

#[tokio::test]
async fn a_skipped_install_reports_the_events_of_its_apply() {
    // WP Rocket is installed and the policy skips it: no step, no build.
    let (manager, site) = real_manager(&[("wp-rocket", "active")]);
    let calls = Calls::default();
    let packager = FakePackager::with(&["wp-rocket"], &calls);
    let request = rocket_request().policy(IfInstalled::Skip);
    let installed = Mutex::new(Vec::new());
    let sources = rocket_sources();
    let outcome = install(
        &manager,
        &packager,
        sources,
        &request,
        &recorder(&installed),
    )
    .await
    .expect("outcome");
    assert!(outcome.build.is_none());
    assert!(asked(&calls).is_empty(), "nothing built");
    // The same plan, planned and applied by the manager itself.
    site.queue_probes(1);
    let planned = Mutex::new(Vec::new());
    let operation = request.operation(rocket_sources());
    let plan = manager
        .plan(
            operation,
            request.options,
            &request.targets,
            &recorder(&planned),
        )
        .await
        .expect("plan");
    let applied = Mutex::new(Vec::new());
    let bound = built(&["wp-rocket"]).bind(plan).expect("bound");
    let report = manager.apply(bound, &recorder(&applied)).await;
    assert_eq!(outcome.report, report);
    let applied = applied.into_inner().expect("events");
    assert_eq!(
        applied,
        [
            SiteEvent::RunStarted { sites: Vec::new() },
            SiteEvent::RunFinished { done: 0, failed: 0 },
        ]
    );
    let installed = installed.into_inner().expect("events");
    let planned = planned.into_inner().expect("events").len();
    assert_eq!(installed.len(), planned + applied.len(), "{installed:?}");
    assert_eq!(installed[planned..], applied[..]);
}

#[tokio::test]
async fn a_reinstall_runs_through_the_real_manager_after_its_owner_check() {
    let (manager, site) = real_manager(&[("wp-rocket", "inactive")]);
    let calls = Calls::default();
    let packager = FakePackager::with(&["wp-rocket"], &calls).probing(&site);
    let request = rocket_request().policy(IfInstalled::Reinstall);
    let outcome = install_rocket(&manager, &packager, &request)
        .await
        .expect("outcome");
    assert!(outcome.report.ok(), "{:?}", outcome.report);
    assert_eq!(outcome.report.sites[0].items[0].outcome, Outcome::Done);
    assert_eq!(site.status("wp-rocket"), "inactive");
    let ops = site.ops();
    // The plan's pending owner pre-check (P7.3) comes before anything is
    // staged; the uninstall before the fresh install.
    let check = position(&ops, "own check");
    let uninstall = position(&ops, "uninstall wp-rocket");
    assert!(check < position(&ops, "stage create"), "{ops:?}");
    assert!(uninstall < position(&ops, "install wp-rocket"), "{ops:?}");
}

#[tokio::test]
async fn an_install_whose_build_times_out_changes_no_site() {
    // A reinstall: applied, it would remove the active plugin first.
    let request = rocket_request().policy(IfInstalled::Reinstall);
    let installed = [("wp-rocket", "active")];
    let (manager, planned) = real_manager(&installed);
    let operation = request.operation(rocket_sources());
    let reporter = &apvm_sites::NullReporter;
    let plan = manager.plan(operation, request.options, &request.targets, reporter);
    assert!(runs_steps(&plan.await.expect("plan")), "control");

    for step in [None, Some("npm ci".to_string())] {
        let (manager, site) = real_manager(&installed);
        let calls = Calls::default();
        let limit = std::time::Duration::from_secs(60);
        let stopped = Err(Error::BuildTimedOut { limit, step });
        let packager = FakePackager::returning(stopped, &calls);

        let result = install_rocket(&manager, &packager, &request).await;

        let error = result.map(|outcome| outcome.report).expect_err("stopped");
        assert_eq!(error_code(&error), "build_timed_out");
        assert_eq!(asked(&calls), ["make"]);
        assert_eq!(site.status("wp-rocket"), "active");
        assert_eq!(site.ops(), planned.ops(), "nothing ran after the plan");
    }
}

#[tokio::test]
async fn a_network_only_build_bound_on_a_multisite_is_refused_unless_allowed() {
    // WP Rocket is active on the main site alone; the reinstall restores
    // the activation, and only the built package says it is network-only:
    // binding adds `network_restore` after the plan was confirmed (P8.5).
    let request = rocket_request().policy(IfInstalled::Reinstall);
    let (manager, site) = real_multisite_manager(&[("wp-rocket", "active")]);
    let calls = Calls::default();
    let packager = FakePackager::returning(Ok(network_only_built("wp-rocket")), &calls);
    let error = deploy_error(install_rocket(&manager, &packager, &request).await);
    assert_eq!(error.code(), "confirmation_required");
    let DeployError::ConfirmationRequired { reasons } = error else {
        panic!("expected confirmation_required, got {error:?}");
    };
    assert_eq!(reasons, [restore("shop", "wp-rocket")]);
    // Refused before the apply: nothing staged or changed.
    assert_eq!(asked(&calls), ["make"]);
    assert_eq!(site.status("wp-rocket"), "active");
    let ops = site.ops();
    assert!(
        !ops.iter()
            .any(|op| op.starts_with("stage") || op.starts_with("uninstall")),
        "{ops:?}"
    );
    // Allowed: applied, the activation restored network-wide.
    let (manager, site) = real_multisite_manager(&[("wp-rocket", "active")]);
    let packager =
        FakePackager::returning(Ok(network_only_built("wp-rocket")), &calls).probing(&site);
    let request = request.allow_bind_confirmations(true);
    let outcome = install_rocket(&manager, &packager, &request)
        .await
        .expect("outcome");
    assert!(outcome.report.ok(), "{:?}", outcome.report);
    assert_eq!(outcome.report.sites[0].items[0].outcome, Outcome::Done);
    assert_eq!(site.status("wp-rocket"), "active-network");
    let ops = site.ops();
    assert!(
        position(&ops, "uninstall wp-rocket") < position(&ops, "install wp-rocket"),
        "{ops:?}"
    );
}

/// The real manager's plan of a WP Rocket reinstall on a multisite whose
/// main site alone has it active.
async fn multisite_reinstall_plan() -> (BatchPlan<Unbound>, FakeSite) {
    let (manager, site) = real_multisite_manager(&[("wp-rocket", "active")]);
    let request = rocket_request().policy(IfInstalled::Reinstall);
    let plan = manager
        .plan(
            request.operation(rocket_sources()),
            request.options,
            &request.targets,
            &apvm_sites::NullReporter,
        )
        .await
        .expect("plan");
    (plan, site)
}

#[tokio::test]
async fn bind_gated_refuses_what_a_network_only_build_adds_unless_allowed() {
    // The public gate napi's installBuild uses (P8.7), on the real planner's
    // multisite plan: only the bound package says it is network-only.
    let restores = |plan: &BatchPlan<Bound>| {
        plan.sites()[0]
            .warnings
            .contains(&restore_warning("wp-rocket"))
    };
    let (plan, site) = multisite_reinstall_plan().await;
    assert!(
        !plan.sites()[0]
            .warnings
            .contains(&restore_warning("wp-rocket")),
        "{:?}",
        plan.sites()[0]
    );
    let network_only = network_only_built("wp-rocket");
    let error = deploy_error(network_only.bind_gated(plan, false));
    let DeployError::ConfirmationRequired { reasons } = error else {
        panic!("expected confirmation_required, got {error:?}");
    };
    assert_eq!(reasons, [restore("shop", "wp-rocket")]);
    assert_eq!(site.status("wp-rocket"), "active");
    // Allowed: bound, the restore widened to the network in the plan.
    let (plan, _site) = multisite_reinstall_plan().await;
    let bound = network_only.bind_gated(plan, true).expect("bound");
    assert!(restores(&bound), "{:?}", bound.sites()[0]);
    // A package that is not network-only adds nothing: bound when not allowed.
    let (plan, _site) = multisite_reinstall_plan().await;
    let bound = built(&["wp-rocket"])
        .bind_gated(plan, false)
        .expect("bound");
    assert!(!restores(&bound), "{:?}", bound.sites()[0]);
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

#[tokio::test]
async fn install_build_refuses_a_zero_limit_before_any_site() {
    let dir = tempfile::tempdir().expect("dir");
    let apvm = apvm(dir.path());
    let manager = SiteManager::new(
        Inventory::new(),
        apvm.plugin_hints().expect("hints"),
        SessionOptions::new(SshOptions::new()),
    );
    let zero = Some(Duration::ZERO);
    let default = BuildLimits::default();
    let cases = [
        ("build", limits(zero, default.step)),
        ("step", limits(default.build, zero)),
    ];
    for (what, limits) in cases {
        // Its site is unknown: `Error::Sites` would mean the planner ran.
        let mut request = rocket_request();
        request.build = request.build.limits(limits);
        let error = apvm
            .install_build(&manager, request, &NullReporter, &apvm_sites::NullReporter)
            .await
            .expect_err("a zero limit is refused");
        assert!(matches!(error, Error::Config(_)), "{error:?}");
        assert!(
            error.to_string().contains(&format!("limit of a {what}")),
            "{error}"
        );
        assert_eq!(error_code(&error), "invalid_input");
    }
}

#[tokio::test]
async fn install_build_refuses_a_license_the_project_does_not_take_before_any_site() {
    let dir = tempfile::tempdir().expect("dir");
    let apvm = apvm(dir.path());
    let manager = SiteManager::new(
        Inventory::new(),
        apvm.plugin_hints().expect("hints"),
        SessionOptions::new(SshOptions::new()),
    );
    // Its site is unknown: `Error::Sites` means that the planner ran.
    let install = async |project: &str| {
        let build = BuildPackageRequest::new(project, "branch:develop").license(Some(reseller()));
        let request = InstallBuildRequest::new(build, Targets::new().with_sites(["shop"]));
        apvm.install_build(&manager, request, &NullReporter, &apvm_sites::NullReporter)
            .await
            .expect_err("no such site")
    };
    // `backwpup` needs variants too, but giving them would not help.
    for project in ["imagify", "backwpup"] {
        let error = install(project).await;
        assert!(
            matches!(
                &error,
                Error::License(LicenseError::NotSupported { project: named }) if named == project
            ),
            "{error:?}"
        );
        assert_eq!(error_code(&error), "invalid_input");
        assert_no_secret(&format!("{error} {error:?}"));
    }
    let error = install("nope").await;
    assert!(matches!(error, Error::ProjectNotFound(_)), "{error:?}");
    let error = install("wp-rocket").await;
    assert!(matches!(error, Error::Sites(_)), "control: {error:?}");
}

#[test]
fn a_license_is_checked_and_without_one_nothing_is() {
    let registry = ProjectRegistry::with_known_projects();
    let temp = std::env::temp_dir();
    let elsewhere = temp.join("apvm-cache-that-does-not-exist");
    let request = |project: &str| BuildPackageRequest::new(project, "develop");
    let licensed = |project: &str| request(project).license(Some(reseller()));

    // Each would be refused with a license.
    for project in ["wp-rocket", "imagify", "nope"] {
        let checked = request(project).check_license(&registry, &temp);
        assert!(checked.is_ok(), "{project}: {checked:?}");
    }
    let fine = licensed("wp-rocket").check_license(&registry, &elsewhere);
    assert!(fine.is_ok(), "{fine:?}");
    let refused = |project: &str, cache: &Path| {
        let error = licensed(project).check_license(&registry, cache);
        let error = error.expect_err(project);
        assert_eq!(error_code(&error), "invalid_input", "{error:?}");
        assert_no_secret(&format!("{error} {error:?}"));
        error
    };
    let error = refused("imagify", &elsewhere);
    assert!(matches!(error, Error::License(_)), "{error:?}");
    let error = refused("nope", &elsewhere);
    assert!(matches!(error, Error::ProjectNotFound(_)), "{error:?}");
    let error = refused("wp-rocket", &temp);
    assert!(matches!(error, Error::Config(_)), "{error:?}");
}

#[tokio::test]
async fn a_licensed_package_in_the_cache_is_refused_before_any_site_or_build() {
    let dir = tempfile::tempdir().expect("dir");
    let mut apvm = apvm(dir.path());
    // Set afterwards: a cache in the shared directory must not be made.
    apvm.config.cache_dir = std::env::temp_dir();
    let manager = SiteManager::new(
        Inventory::new(),
        apvm.plugin_hints().expect("hints"),
        SessionOptions::new(SshOptions::new()),
    );
    let build = rocket_request().build.license(Some(reseller()));
    let request = InstallBuildRequest::new(build.clone(), Targets::new().with_sites(["shop"]));
    // Its site is unknown: `Error::Sites` would mean that the planner ran.
    let installed = apvm
        .install_build(&manager, request, &NullReporter, &apvm_sites::NullReporter)
        .await
        .expect_err("in the cache");
    let built = apvm.build_package(build, &NullReporter).await;
    for error in [installed, built.expect_err("in the cache")] {
        assert!(matches!(error, Error::Config(_)), "{error:?}");
        assert!(error.to_string().contains("APVM_CACHE_DIR"), "{error}");
    }
}

/// A plugin with releases and no container build. All that apvm knows have one.
fn without_container_build() -> Project {
    let builder = Declaring {
        variants: Vec::new(),
        slug: Some("plain"),
    };
    Project {
        has_releases: true,
        ..project("plain", builder)
    }
}

#[tokio::test]
async fn install_build_refuses_a_plugin_without_a_container_build_before_any_site() {
    let dir = tempfile::tempdir().expect("dir");
    let mut apvm = apvm(dir.path());
    apvm.registry.register(without_container_build());
    let manager = SiteManager::new(
        Inventory::new(),
        apvm.plugin_hints().expect("hints"),
        SessionOptions::new(SshOptions::new()),
    );
    // Its site is unknown: `Error::Sites` means that the planner ran.
    let install = async |git_ref: &str, container: Option<ContainerRequest>| {
        let build = BuildPackageRequest::new("plain", git_ref).container(container);
        let request = InstallBuildRequest::new(build, Targets::new().with_sites(["shop"]));
        apvm.install_build(&manager, request, &NullReporter, &apvm_sites::NullReporter)
            .await
            .expect_err("no such site")
    };
    let error = install("develop", Some(ContainerRequest::new())).await;
    assert!(matches!(error, Error::Container { .. }), "{error:?}");
    let error = install("release:latest", Some(ContainerRequest::new())).await;
    assert!(matches!(error, Error::Sites(_)), "a download: {error:?}");
    let error = install("develop", None).await;
    assert!(matches!(error, Error::Sites(_)), "control: {error:?}");
}

#[test]
fn only_what_is_surely_built_is_checked_for_a_container() {
    let mut registry = ProjectRegistry::with_known_projects();
    registry.register(without_container_build());
    let request = |project: &str, git_ref: &str| {
        BuildPackageRequest::new(project, git_ref).container(Some(ContainerRequest::new()))
    };
    for git_ref in ["release:latest", "5.6.8", "v5.6.8"] {
        let checked = request("plain", git_ref).check_possible(&registry);
        assert!(checked.is_ok(), "{git_ref}: {checked:?}");
    }
    let local = request("plain", "5.6.8").local(Some(LocalSource::new("/src")));
    let other = GitHubRepo::parse("jay/plain").expect("a name");
    let other = request("plain", "5.6.8").from_repo(Some(other));
    for build in [request("plain", "tag:v5.6.8"), local, other] {
        let refused = build.check_possible(&registry).expect_err("a build");
        assert!(matches!(refused, Error::Container { .. }), "{refused:?}");
        let on_system = build.container(None).check_possible(&registry);
        assert!(on_system.is_ok(), "{on_system:?}");
    }
    let unknown = request("nope", "5.6.8").check_possible(&registry);
    assert!(matches!(unknown, Err(Error::ProjectNotFound(_))));
}

/// Cannot be built on this platform, as Imagify on Windows.
struct Elsewhere;

impl Builder for Elsewhere {
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Embedded
    }
    fn ensure_platform_supported(&self) -> Result<()> {
        Err(Error::PlatformUnsupported {
            project: "elsewhere".into(),
            platform: "here".into(),
            reason: "Build it elsewhere.".into(),
        })
    }
    fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
        Vec::new()
    }
    fn supports_container(&self) -> bool {
        true
    }
    fn setup_commands(&self) -> Vec<BuildStep> {
        Vec::new()
    }
    fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn a_build_this_platform_cannot_do_is_refused_before_any_site() {
    let dir = tempfile::tempdir().expect("dir");
    let mut apvm = apvm(dir.path());
    let unused = Declaring {
        variants: Vec::new(),
        slug: None,
    };
    apvm.registry.register(Project {
        has_releases: true,
        builder: Box::new(Elsewhere),
        ..project("elsewhere", unused)
    });
    let manager = SiteManager::new(
        Inventory::new(),
        apvm.plugin_hints().expect("hints"),
        SessionOptions::new(SshOptions::new()),
    );
    let build = |git_ref: &str| BuildPackageRequest::new("elsewhere", git_ref);
    for git_ref in ["develop", "tag:v1.0.0", "pr:7"] {
        let refused = build(git_ref).check_possible(&apvm.registry);
        let refused = refused.expect_err(git_ref);
        assert!(
            matches!(refused, Error::PlatformUnsupported { .. }),
            "{refused:?}"
        );
        // Its site is unknown: `Error::Sites` would mean that the planner ran
        let request = InstallBuildRequest::new(build(git_ref), Targets::new().with_sites(["shop"]));
        let error = apvm
            .install_build(&manager, request, &NullReporter, &apvm_sites::NullReporter)
            .await
            .expect_err(git_ref);
        assert!(
            matches!(error, Error::PlatformUnsupported { .. }),
            "{error:?}"
        );
        // A container needs nothing of the platform
        let inside = build(git_ref).container(Some(ContainerRequest::new()));
        if !crate::container::inside_container() {
            assert!(inside.check_possible(&apvm.registry).is_ok());
        }
    }
    for git_ref in ["release:v1.0.0", "1.0.0", "v1.0.0"] {
        let download = build(git_ref).check_possible(&apvm.registry);
        assert!(download.is_ok(), "{git_ref}: {download:?}");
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

#[test]
fn an_installs_build_has_the_default_limits_also_once_approved() {
    let asked = BuildPackageRequest::new("wp-rocket", "pr:7");
    let approved = asked.clone().fork_approval(ForkApproval::Any);
    let selection = select_in(&known_hints(), "wp-rocket", &[]).expect("selection");
    for request in [asked, approved] {
        let built = build_request(&request, &selection, Path::new("/out"));
        assert_eq!(built.limits, crate::BuildLimits::default());
    }
}

/// Both time limits, as given.
fn limits(build: Option<Duration>, step: Option<Duration>) -> BuildLimits {
    BuildLimits { build, step }
}

/// `minutes` as a limit.
fn minutes(minutes: u64) -> Option<Duration> {
    Some(Duration::from_secs(minutes * 60))
}

#[test]
fn the_build_carries_the_request_limits_also_once_approved() {
    let given = limits(minutes(120), minutes(90));
    let asked = BuildPackageRequest::new("wp-rocket", "pr:7").limits(given);
    let approved = asked.clone().fork_approval(ForkApproval::Any);
    let selection = select_in(&known_hints(), "wp-rocket", &[]).expect("selection");
    for request in [asked, approved] {
        let built = build_request(&request, &selection, Path::new("/out"));
        assert_eq!(built.limits, given);
    }
}

#[test]
fn the_log_line_names_only_limits_other_than_the_default() {
    let base = "build: project imagify ref 'pr:7' variants - version - no-cache no";
    let request = BuildPackageRequest::new("imagify", "pr:7");
    let default = BuildLimits::default();
    let millis = Some(Duration::from_millis(1500));
    let cases = [
        (default, ""),
        // The defaults, typed out.
        (limits(minutes(60), minutes(30)), ""),
        (limits(minutes(120), default.step), " build-timeout 2 h"),
        (
            limits(default.build, minutes(90)),
            " build-step-timeout 90 min",
        ),
        (
            limits(minutes(120), millis),
            " build-timeout 2 h build-step-timeout 1500 ms",
        ),
        // The other limit's default is not its own.
        (
            limits(minutes(30), minutes(60)),
            " build-timeout 30 min build-step-timeout 1 h",
        ),
        (
            limits(None, None),
            " build-timeout none build-step-timeout none",
        ),
    ];
    assert_eq!(request.log_line(), base);
    for (limits, suffix) in cases {
        assert_eq!(
            request.clone().limits(limits).log_line(),
            format!("{base}{suffix}")
        );
    }
    // After every other suffix.
    let full = request
        .fork_approval(ForkApproval::Any)
        .local(Some(LocalSource::new("/r").uncommitted(true)))
        .from_repo(Some(GitHubRepo::parse("o/r").unwrap()))
        .limits(limits(minutes(120), None));
    assert_eq!(
        full.log_line(),
        format!(
            "{base} approval any local '/r' +uncommitted repo 'o/r' build-timeout 2 h \
             build-step-timeout none"
        )
    );
}

#[test]
fn the_log_line_records_every_build_input_quoted_and_escaped() {
    let plain = BuildPackageRequest::new("imagify", "develop");
    assert_eq!(
        plain.log_line(),
        "build: project imagify ref 'develop' variants - version - no-cache no"
    );
    let full = BuildPackageRequest::new("backwpup", "my branch")
        .variants(vec!["pro-en".into(), "free".into()])
        .version(Some("5.7.7".into()))
        .no_cache(true);
    assert_eq!(
        full.log_line(),
        "build: project backwpup ref 'my branch' variants pro-en,free version '5.7.7' no-cache yes"
    );
    // Typed text cannot pass for another field or forge a line.
    let forged = BuildPackageRequest::new("imagify", "it's\nnext: line")
        .version(Some("1 no-cache yes".into()));
    let line = forged.log_line();
    assert!(!line.contains('\n'), "{line:?}");
    assert!(
        line.contains("version '1 no-cache yes' no-cache no"),
        "{line}"
    );
    assert!(line.contains("ref 'it'\\''s"), "{line}");
}

#[test]
fn the_log_line_names_an_approval_only_when_given() {
    let base = "build: project imagify ref 'pr:7' variants - version - no-cache no";
    let request = |approval| BuildPackageRequest::new("imagify", "pr:7").fork_approval(approval);
    assert_eq!(request(ForkApproval::Deny).log_line(), base);
    assert_eq!(
        request(ForkApproval::Any).log_line(),
        format!("{base} approval any")
    );
    // A full SHA (SHA-1 or SHA-256, either case) as its first 7 digits,
    // lowercase.
    let shas = [
        ("c45bc8f".repeat(5) + "c45bc", "c45bc8f"),
        ("ABCDEF1".repeat(9) + "A", "abcdef1"),
        ("C45bC8F".repeat(5) + "c45bc", "c45bc8f"),
    ];
    for (sha, short) in shas {
        assert_eq!(
            request(ForkApproval::Commit(sha)).log_line(),
            format!("{base} approval commit {short}")
        );
    }
}

#[test]
fn the_log_line_names_a_local_source_only_when_set() {
    let base = "build: project imagify ref 'HEAD' variants - version - no-cache no";
    let request = |local| BuildPackageRequest::new("imagify", "HEAD").local(local);
    assert_eq!(request(None).log_line(), base);
    assert_eq!(
        request(Some(LocalSource::new("/src/imagify"))).log_line(),
        format!("{base} local '/src/imagify'")
    );
    assert_eq!(
        request(Some(LocalSource::new("/src/imagify").uncommitted(true))).log_line(),
        format!("{base} local '/src/imagify' +uncommitted")
    );
    // After the approval, both present.
    let both = BuildPackageRequest::new("imagify", "HEAD")
        .fork_approval(ForkApproval::Any)
        .local(Some(LocalSource::new("/r")));
    assert_eq!(both.log_line(), format!("{base} approval any local '/r'"));
}

#[test]
fn a_logged_local_directory_is_quoted_and_escaped() {
    let line = |dir: &str| {
        BuildPackageRequest::new("imagify", "HEAD")
            .local(Some(LocalSource::new(dir)))
            .log_line()
    };
    // A quote cannot end the field; a newline cannot forge a line.
    let forged = line("/src/it's\nnext: line +uncommitted");
    assert!(!forged.contains('\n'), "{forged:?}");
    assert!(
        forged.ends_with(" local '/src/it'\\''s\\u{a}next: line +uncommitted'"),
        "{forged}"
    );
    // Non-ASCII text stays readable.
    assert!(line("/src/café/плагин").ends_with(" local '/src/café/плагин'"));
}

#[test]
fn a_logged_local_directory_is_cut_at_256_characters() {
    let line = |dir: &str, uncommitted: bool| {
        BuildPackageRequest::new("imagify", "HEAD")
            .local(Some(LocalSource::new(dir).uncommitted(uncommitted)))
            .log_line()
    };
    // Exactly the limit stays whole; one more is cut and marked, counted
    // in characters (never inside one), the flag kept after the quote.
    let whole = "é".repeat(256);
    assert!(line(&whole, false).ends_with(&format!(" local '{whole}'")));
    let long = "é".repeat(257);
    assert!(
        line(&long, true).ends_with(&format!(" local '{whole}…' +uncommitted")),
        "{}",
        line(&long, true)
    );
}

#[cfg(unix)]
#[test]
fn a_logged_local_directory_that_is_no_utf8_is_decoded_lossily() {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::ffi::OsStr::from_bytes(b"/src/\xffx");
    let line = BuildPackageRequest::new("imagify", "HEAD")
        .local(Some(LocalSource::new(dir)))
        .log_line();
    assert!(line.ends_with(" local '/src/\u{fffd}x'"), "{line}");
}

#[test]
fn a_logged_approval_that_is_no_sha_is_quoted_escaped_and_cut() {
    let line = |commit: &str| {
        BuildPackageRequest::new("imagify", "pr:7")
            .fork_approval(ForkApproval::Commit(commit.into()))
            .log_line()
    };
    // A prefix stays whole, quoted like the line's other typed text.
    assert!(line("c45bc8f").ends_with(" approval commit 'c45bc8f'"));
    let forged = line("x' approval any\nnext: line");
    assert!(!forged.contains('\n'), "{forged:?}");
    assert!(
        forged.ends_with(" approval commit 'x'\\'' approval any\\u{a}next: line'"),
        "{forged}"
    );
    // Cut at 64 characters (the longest SHA), marked.
    let long = "a".repeat(65);
    assert!(line(&long).ends_with(&format!(" approval commit '{}…'", "a".repeat(64))));
    assert!(line(&"g".repeat(64)).ends_with(&format!("'{}'", "g".repeat(64))));
}
