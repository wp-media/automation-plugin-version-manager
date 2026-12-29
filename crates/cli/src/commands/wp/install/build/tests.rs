//! `apvm wp install <PLUGIN> <GIT_REF>`: the build request and how it is
//! shown and logged; the declaration's variant rules; and the flow over
//! [`BuildEngine`] with a fake build: built only once confirmed and only
//! when a site runs a step (never with `--dry-run`), kept until the apply
//! ends, asked again when binding adds a reason; a failed build changes
//! nothing, removes what it made and says so in the run log.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use apvm_sites::inventory::io;
use apvm_sites::ops::model::{IfInstalled, SiteInput};
use apvm_sites::ops::report::{ItemReport, Outcome, SiteReport};
use apvm_sites::wp::Slug;
use apvm_sites::{Inventory, NullReporter, PluginHints, PluginPackage, Server, Site};
use serde_json::Value;
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::{HINT, Recorder};
use crate::commands::remote::tests::block_on;
use crate::commands::wp::args::{RunArgs, default_jobs};
use crate::commands::wp::install::INSTALL_FLAGS;
use crate::commands::wp::install::json::tests::build_of;
use crate::commands::wp::install::tests::{main_php, zip_file};
use crate::commands::wp::lifecycle::fixtures::{hints, plan_of, site, uninstall};
use crate::commands::wp::lifecycle::{Job, RunNotes, run_with};
use crate::commands::wp::list::Context;

/// `<PLUGIN> <GIT_REF>` with `variants`.
fn source(plugin: &str, git_ref: &str, variants: Option<&[&str]>) -> SourceArgs {
    SourceArgs {
        plugin: plugin.into(),
        git_ref: git_ref.into(),
        version: None,
        variants: variants.map(|names| names.iter().map(|name| name.to_string()).collect()),
        no_cache: false,
        license: None,
        no_license: false,
    }
}

/// What a build needs besides its arguments; its apvm instance can't be made.
fn context() -> BuildContext {
    BuildContext {
        licenses: PathBuf::from("no licenses"),
        cache_dir: Box::new(|| Err(Failure::Usage("no config in tests".into()))),
        containers: Box::new(|| Ok(ContainerSettings::default())),
        is_inside: || false,
        recommend: |_, _| Advisor::warn_only(),
        connect: Box::new(|| Box::pin(async { Err(Failure::Usage("no apvm in tests".into())) })),
        verbose: false,
    }
}

/// The place `placed`, with nothing to recommend and a config file that could
/// be read.
fn at(placed: Placed) -> Place {
    Place {
        placed,
        advisor: Advisor::warn_only(),
        unreadable: None,
        is_unknown: false,
    }
}

/// The `Source` line of `request`, whose place is known.
fn source_text(request: &BuildPackageRequest) -> String {
    super::source_text(request, InContainer::of(request))
}

#[test]
fn the_request_normalizes_the_reference_and_never_defaults_variants() {
    let request = build_request(&source("backwpup", " #123 ", None));
    assert_eq!(request.project, "backwpup");
    assert_eq!(request.git_ref, "123");
    assert!(request.variants.is_empty(), "no silent choice (§6.9)");
    assert_eq!(request.version, None);
    assert!(!request.no_cache);
    let mut args = source("backwpup", "release:latest", Some(&["free", "pro-en"]));
    args.version = Some("5.7.7".into());
    args.no_cache = true;
    let request = build_request(&args);
    assert_eq!(request.git_ref, "release:latest");
    assert_eq!(request.variants, ["free", "pro-en"]);
    assert_eq!(request.version.as_deref(), Some("5.7.7"));
    assert!(request.no_cache);
}

#[test]
fn the_source_line_names_plugin_variants_reference_version_and_cache_use() {
    let plain = build_request(&source("imagify", "develop", None));
    assert_eq!(
        source_text(&plain),
        "Source   imagify · develop (built after confirmation; cache used when possible)\n\n"
    );
    let mut args = source("backwpup", "pr:123", Some(&["free", "pro-en"]));
    args.version = Some("9.99.99".into());
    args.no_cache = true;
    assert_eq!(
        source_text(&build_request(&args)),
        "Source   backwpup free,pro-en · PR #123 · version 9.99.99 (built after confirmation; \
         cache bypassed)\n\n"
    );
    assert_eq!(
        build_header(&build_request(&args)),
        "Building backwpup free,pro-en · PR #123 · version 9.99.99"
    );
}

#[test]
fn only_pr_n_reads_as_a_pr_a_bare_number_as_pr_or_branch_and_else_as_typed() {
    for typed in ["pr:123", "PR:123", " pr:123 "] {
        let request = build_request(&source("imagify", typed, None));
        assert_eq!(shown_ref(&request.git_ref), "PR #123", "{typed}");
    }
    // A bare number (`#` is stripped) falls back to a branch of that name.
    for typed in ["123", "#123", " #123 "] {
        let request = build_request(&source("imagify", typed, None));
        assert_eq!(
            shown_ref(&request.git_ref),
            "PR #123 or branch 123",
            "{typed}"
        );
    }
    for typed in [
        "pr:",
        "pr:12a",
        "#",
        "#12a",
        "12a",
        "tag:123",
        "branch:123",
        "release:1",
        "develop",
        "a1b2c3d",
    ] {
        let request = build_request(&source("imagify", typed, None));
        assert_eq!(shown_ref(&request.git_ref), request.git_ref, "{typed}");
    }
    // Typed parts of any length are cut (and escaped).
    let max = apvm_core::git::MAX_SHOWN_REF_CHARS;
    let digits = "9".repeat(5_000);
    let cut = format!("{}…", "9".repeat(max));
    assert_eq!(shown_ref(&format!("pr:{digits}")), format!("PR #{cut}"));
    assert_eq!(shown_ref(&digits), format!("PR #{cut} or branch {cut}"));
    let flood = "b".repeat(5_000);
    assert_eq!(shown_ref(&flood), format!("{}…", "b".repeat(max)));
    assert_eq!(shown_ref("dev\u{1b}x"), "dev\\u{1b}x");
}

#[test]
fn typed_control_characters_are_escaped_in_the_source_line_and_the_log() {
    let mut args = source("backwpup", "dev\nForged: line\u{1b}[2J", Some(&["fr\nee"]));
    args.version = Some("1\r2".into());
    let request = build_request(&args);
    for text in [
        source_text(&request),
        request.log_line(),
        build_header(&request),
    ] {
        let body = text.trim_end_matches('\n');
        assert!(!body.contains(['\n', '\r', '\u{1b}']), "{text:?}");
    }
}

#[test]
fn the_log_line_records_every_build_input() {
    let request = build_request(&source("imagify", "develop", None));
    assert_eq!(
        request.log_line(),
        "build: project imagify ref 'develop' variants - version - no-cache no"
    );
    let mut args = source("backwpup", "my branch", Some(&["pro-en"]));
    args.version = Some("5.7.7".into());
    args.no_cache = true;
    assert_eq!(
        build_request(&args).log_line(),
        "build: project backwpup ref 'my branch' variants pro-en version '5.7.7' no-cache yes"
    );
    // Typed text cannot pass for another field: the version is quoted
    // too, and a quote inside is written as a shell reads it.
    let mut args = source("imagify", "it's", None);
    args.version = Some("1 no-cache yes".into());
    assert_eq!(
        build_request(&args).log_line(),
        "build: project imagify ref 'it'\\''s' variants - version '1 no-cache yes' no-cache no"
    );
}

#[test]
fn declaring_applies_the_variant_rules_before_any_site() {
    // apvm's registry alone: no config, cache or GitHub client.
    let apvm = ProjectRegistry::with_known_projects();
    // Several variants, none given: refused, naming them.
    let failure = declared(&apvm, &source("backwpup", "1", None)).expect_err("refused");
    assert_eq!(failure.code(), "invalid_input");
    let text = failure.to_string();
    assert!(text.contains("free") && text.contains("pro-en"), "{text}");
    // Two variants of one slug.
    let pros = source("backwpup", "1", Some(&["pro-de", "pro-en"]));
    let failure = declared(&apvm, &pros).expect_err("refused");
    assert_eq!(failure.code(), "variant_conflict");
    // An unknown project.
    let failure = declared(&apvm, &source("nope", "1", None)).expect_err("refused");
    assert_eq!(failure.code(), "invalid_input");
    // Free and pro: side by side, in the given order.
    let both = source("backwpup", "1", Some(&["free", "pro-en"]));
    let sources = declared(&apvm, &both).expect("declared");
    let slugs: Vec<String> = sources
        .iter()
        .map(|source| source.slug().expect("slug").as_str().to_string())
        .collect();
    assert_eq!(slugs, ["backwpup", "backwpup-pro"]);
    // A single-plugin project needs no variant.
    let imagify = declared(&apvm, &source("imagify", "develop", None)).expect("declared");
    assert_eq!(imagify.len(), 1);
}

#[test]
fn a_version_the_build_would_refuse_is_invalid_input_before_any_site() {
    let apvm = ProjectRegistry::with_known_projects();
    let with_version = |version: &str| {
        let mut args = source("imagify", "develop", None);
        args.version = Some(version.into());
        args
    };
    let long = "9".repeat(65);
    for bad in ["5.1.0\"; touch x; \"", "1 0", "", long.as_str()] {
        let failure = declared(&apvm, &with_version(bad)).expect_err(bad);
        assert_eq!(failure.code(), "invalid_input", "{bad}");
        assert_eq!(failure.exit_code(), 1, "{bad}");
        let text = failure.to_string();
        assert!(text.starts_with("--ver '"), "{text}");
        assert!(text.ends_with(apvm_core::SAFE_VERSION_CHARS), "{text}");
    }
    let failure = declared(&apvm, &with_version("1+APVM-x")).expect_err("reserved");
    assert_eq!(failure.code(), "invalid_input");
    assert_eq!(
        failure.to_string(),
        "--ver '1+APVM-x' is reserved: '+apvm-' marks what apvm itself keeps in its cache"
    );
    // Typed control characters are escaped.
    let text = declared(&apvm, &with_version("1\n\u{1b}[31m"))
        .expect_err("refused")
        .to_string();
    assert!(!text.contains('\n') && !text.contains('\u{1b}'), "{text:?}");
    // A huge value is echoed cut to the first characters, `…` marking the cut.
    let huge = "9".repeat(100_000);
    let text = declared(&apvm, &with_version(&huge))
        .expect_err("refused")
        .to_string();
    let shown = format!(
        "--ver '{}…' must use ",
        "9".repeat(apvm_sites::MAX_PRINTED_CHARS)
    );
    assert!(text.starts_with(&shown), "{text}");
    assert!(text.len() < 300, "{text}");
    // What the build accepts passes.
    for good in ["5.1.0", "v5.1.0-beta.1+build_2"] {
        assert!(declared(&apvm, &with_version(good)).is_ok(), "{good}");
    }
}

/// What the fakes were asked, in order.
type Calls = Rc<RefCell<Vec<&'static str>>>;

/// Sets its flag when dropped: the built packages' temporary directory
/// removed, in the real build.
struct Holder(Rc<Cell<bool>>);

impl Drop for Holder {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

/// How the fake build ends.
#[derive(Clone)]
enum Build {
    /// Bound for real to these packages.
    Packages(Vec<PluginPackage>),
    /// Bound to this plan, whatever was planned (a binding that changes
    /// the plan, as a built package's headers can).
    Rebound(Box<BatchPlan<Bound>>),
    /// The build fails.
    Fails,
    /// The config file is refused, quoting `ghp_SECRET`.
    BadConfig,
    /// The build is stopped at this limit, of this step or of the whole
    /// build (`None`).
    TimesOut(Duration, Option<&'static str>),
    /// Built, but the plan refuses these packages.
    Refused(Vec<PluginPackage>),
}

/// A [`Packager`] that makes [`Build`] and records it.
struct FakePackager {
    /// How it ends.
    build: Build,
    /// What was asked.
    calls: Calls,
    /// Set once the built packages are dropped.
    dropped: Rc<Cell<bool>>,
    /// What the build told.
    told: BuildNotes,
}

impl Packager for FakePackager {
    type Built = (Build, Holder);

    async fn make(&self, _note: Note<'_>) -> Result<Self::Built, Failure> {
        self.calls.borrow_mut().push("build");
        self.told.keep(&resolved(), "");
        self.told.keep(&BuildEvent::Warning("careful".into()), "");
        let holder = Holder(Rc::clone(&self.dropped));
        match self.build {
            Build::Fails => Err(apvm_core::Error::Build("npm install failed".into()).into()),
            Build::BadConfig => Err(Failure::unusable_config(apvm_core::Error::Config(
                "invalid type: string \"ghp_SECRET\"".into(),
            ))),
            Build::TimesOut(limit, step) => {
                let step = step.map(str::to_string);
                Err(apvm_core::Error::BuildTimedOut { limit, step }.into())
            }
            _ => Ok((self.build.clone(), holder)),
        }
    }

    fn bind(built: &Self::Built, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        match &built.0 {
            Build::Packages(packages) => Ok(plan.bind(packages.clone())?),
            Build::Rebound(bound) => Ok((**bound).clone()),
            Build::Refused(_) => Err(Failure::Usage("another plugin".into())),
            Build::Fails | Build::BadConfig | Build::TimesOut(..) => Err(Failure::Usage(
                "an unfinished build has nothing to bind".into(),
            )),
        }
    }

    fn record(&self, built: Option<&Self::Built>) -> BuildRecord {
        let finished = built.map(|(build, _)| {
            let packages = match build {
                Build::Packages(packages) | Build::Refused(packages) => &packages[..],
                _ => &[],
            };
            let zip = packages.first().map_or(Path::new("x.zip"), |it| it.path());
            Finished::new("imagify", &build_of(zip), packages)
        });
        BuildRecord {
            source: Some(Source::new(
                &build_request(&source("imagify", "develop", None)),
                InContainer::No,
            )),
            notices: self.told.take(built.is_some()),
            finished,
        }
    }
}

/// The sites' [`Engine`]: a canned plan; `apply` notes whether the built
/// packages are still kept.
struct FakeSites {
    /// The plan `plan` returns.
    plan: BatchPlan<Unbound>,
    /// What was asked.
    calls: Calls,
    /// Set once the built packages are dropped.
    dropped: Rc<Cell<bool>>,
}

impl Engine for FakeSites {
    async fn plan(
        &self,
        _request: OperationRequest,
        _options: PlanOptions,
        _targets: &Targets,
        _reporter: &dyn SiteReporter,
    ) -> apvm_sites::Result<BatchPlan<Unbound>> {
        self.calls.borrow_mut().push("plan");
        Ok(self.plan.clone())
    }

    async fn bind(
        &self,
        plan: BatchPlan<Unbound>,
        _note: Note<'_>,
    ) -> Result<BatchPlan<Bound>, Failure> {
        self.calls.borrow_mut().push("bind");
        Ok(plan.bind(Vec::new())?)
    }

    async fn apply(&self, plan: BatchPlan<Bound>, _reporter: &dyn SiteReporter) -> Report {
        let kept = !self.dropped.get();
        let call = if kept {
            "apply (kept)"
        } else {
            "apply (dropped)"
        };
        self.calls.borrow_mut().push(call);
        let mut site = SiteReport::new("shop");
        site.items = (plan.sites().iter())
            .flat_map(|site| &site.items)
            .map(|item| ItemReport::new(item.slug.clone(), Outcome::Done))
            .collect();
        Report::new(plan.kind(), vec![site])
    }
}

/// An inventory with site `shop`, a log directory, the hints.
struct Fixture {
    /// Keeps the directory alive.
    _dir: TempDir,
    /// The inventory file.
    inventory: PathBuf,
    /// The run-log directory.
    logs: PathBuf,
    /// The hints.
    hints: PluginHints,
}

impl Fixture {
    /// The fixture.
    fn new() -> Self {
        let dir = TempDir::new().expect("dir");
        let inventory = dir.path().join("inventory.json");
        let mut sites = Inventory::new();
        sites
            .add_server(Server::new("srv", "203.0.113.1"))
            .expect("server");
        sites
            .add_site(Site::new("shop", "srv", "/var/www/shop"))
            .expect("site");
        io::save(&inventory, &sites).expect("save");
        let logs = dir.path().join("logs");
        Self {
            _dir: dir,
            inventory,
            logs,
            hints: hints(),
        }
    }

    /// The command's context.
    fn context(&self) -> Context<'_> {
        Context {
            inventory: &self.inventory,
            log_dir: &self.logs,
            hints: &self.hints,
        }
    }
}

/// `--dry-run`, `-y`, `--json` as given.
fn run_args(dry_run: bool, yes: bool, json: bool) -> RunArgs {
    RunArgs {
        dry_run,
        yes,
        json,
        jobs: default_jobs(),
        lock_wait: apvm_sites::ops::lock::DEFAULT_LOCK_WAIT,
    }
}

/// Imagify's build source.
fn imagify() -> PackageSource {
    PackageSource::Build {
        project: "imagify".into(),
        slug: Slug::new("imagify").expect("slug"),
        variant: None,
    }
}

/// `install` of `sources` with `policy`, no activation.
fn install(sources: Vec<PackageSource>, policy: IfInstalled) -> OperationRequest {
    OperationRequest::Install {
        sources,
        policy,
        activate: None,
        health_check: true,
    }
}

/// An inspected imagify zip of `version`, in `dir`.
fn imagify_zip(dir: &Path, version: &str) -> PluginPackage {
    let path = zip_file(
        dir,
        "imagify.zip",
        &[("imagify/imagify.php", &main_php("Imagify", version))],
    );
    block_on(apvm_sites::ops::staging::inspect(path, hints())).expect("inspected")
}

/// What a run printed and returned.
struct Ran {
    /// Its result.
    result: Result<(), Failure>,
    /// The recorded console.
    console: Recorder,
    /// What the fakes were asked, in order.
    calls: Vec<&'static str>,
    /// Whether the built packages were dropped by the end.
    dropped: bool,
    /// The run log's text, if one was written.
    log: Option<String>,
}

/// Run `request` (planned on `sites`) with `build` (`None`: no build
/// source), `run`, the terminal answering `answer` (`None`: no terminal).
fn run_install(
    request: OperationRequest,
    sites: &[SiteInput],
    build: Option<Build>,
    run: RunArgs,
    answer: Option<bool>,
) -> Ran {
    run_install_answering(request, sites, build, run, &[answer])
}

/// [`run_install`], the terminal giving `answers` in order (the last one
/// to every later question).
fn run_install_answering(
    request: OperationRequest,
    sites: &[SiteInput],
    build: Option<Build>,
    run: RunArgs,
    answers: &[Option<bool>],
) -> Ran {
    let fixture = Fixture::new();
    let calls = Calls::default();
    let dropped = Rc::new(Cell::new(false));
    let engine = FakeSites {
        plan: plan_of(request.clone(), sites),
        calls: Rc::clone(&calls),
        dropped: Rc::clone(&dropped),
    };
    let packager = build.map(|build| FakePackager {
        build,
        calls: Rc::clone(&calls),
        dropped: Rc::clone(&dropped),
        told: BuildNotes::default(),
    });
    let job = Job {
        request,
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["shop"]),
        run,
        flags: INSTALL_FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let notes = RunNotes::default();
    let mut next = answers.iter().copied();
    let mut last = None;
    let answer = move |_: &str| {
        last = next.next().unwrap_or(last);
        Ok(last)
    };
    let result = console.run_asking(answer, |console| {
        block_on(run_with(
            job,
            &notes,
            &context,
            console,
            &NullReporter,
            |_| BuildEngine::new(engine, packager),
        ))
    });
    let calls = calls.borrow().clone();
    let log = std::fs::read_dir(&fixture.logs)
        .ok()
        .and_then(|mut entries| {
            let path = entries.next()?.ok()?.path();
            std::fs::read_to_string(path).ok()
        });
    Ran {
        result,
        console,
        calls,
        dropped: dropped.get(),
        log,
    }
}

#[test]
fn a_build_is_made_after_the_plan_bound_for_real_and_kept_until_the_apply_ends() {
    let dir = TempDir::new().expect("dir");
    let package = imagify_zip(dir.path(), "2.2.7");
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &[])],
        Some(Build::Packages(vec![package])),
        run_args(false, false, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    // A fresh install asks nothing: plan → build → apply, the zips kept
    // during the apply and removed after it.
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
    assert!(ran.dropped);
    assert!(ran.console.asked.is_empty());
    assert!(ran.console.out.contains("1 done"), "{}", ran.console.out);
}

#[test]
fn a_dry_run_never_builds() {
    for yes in [false, true] {
        let ran = run_install(
            install(vec![imagify()], IfInstalled::Fail),
            &[site("shop", &[])],
            Some(Build::Fails),
            run_args(true, yes, false),
            Some(true),
        );
        assert!(ran.result.is_ok(), "{:?}", ran.result);
        assert_eq!(ran.calls, ["plan"]);
        assert!(ran.console.out.contains("Dry run"), "{}", ran.console.out);
    }
}

#[test]
fn nothing_is_built_or_applied_when_no_site_runs_a_step() {
    let installed = [("imagify/imagify.php", "active", "2.2.6")];
    // `skip` where installed: skipped, exit 0.
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Skip),
        &[site("shop", &installed)],
        Some(Build::Fails),
        run_args(false, false, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan"]);
    assert!(ran.console.out.contains("skipped"), "{}", ran.console.out);
    // `fail` where installed: blocked (already_installed), exit 1, still
    // nothing built; the --json result is the plan's.
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &installed)],
        Some(Build::Fails),
        run_args(false, true, true),
        None,
    );
    let failure = ran.result.expect_err("blocked");
    assert_eq!(failure.code(), "already_installed");
    assert_eq!(failure.exit_code(), 1);
    assert_eq!(ran.calls, ["plan"]);
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["operation"], "install");
    let item = &document["sites"][0]["items"][0];
    assert_eq!(item["outcome"], "blocked", "{document}");
    assert_eq!(item["code"], "already_installed", "{document}");
}

#[test]
fn a_failed_build_changes_nothing_and_says_so() {
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &[])],
        Some(Build::Fails),
        run_args(false, true, false),
        None,
    );
    let failure = ran.result.expect_err("failed");
    assert_eq!(failure.code(), "build_failed");
    assert_eq!(failure.exit_code(), 1);
    assert!(
        failure.to_string().contains("npm install failed"),
        "{failure}"
    );
    assert_eq!(ran.calls, ["plan", "build"]);
    assert!(ran.dropped);
    let json: Value = serde_json::from_str(&failure.to_json().expect("JSON")).expect("JSON");
    assert_eq!(json["error"]["code"], "build_failed", "{json}");
    // The run log ends with the failure, and the user is told where it is.
    let log = ran.log.expect("a run log");
    let last = log.lines().last().expect("a line");
    assert!(
        last.ends_with("failed: build_failed: Build error: npm install failed"),
        "{log}"
    );
    assert!(ran.console.err.contains("Log: "), "{}", ran.console.err);
}

#[test]
fn the_run_log_does_not_quote_a_bad_config_file() {
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &[])],
        Some(Build::BadConfig),
        run_args(false, true, false),
        None,
    );
    let failure = ran.result.expect_err("refused");
    // What stderr shows: the test would prove nothing otherwise.
    assert!(failure.to_string().contains("ghp_SECRET"), "{failure}");
    let log = ran.log.expect("a run log");
    assert!(!log.contains("SECRET"), "{log}");
    let last = log.lines().last().expect("a line");
    assert!(
        last.contains("failed: invalid_input: apvm's config file cannot be read or is not valid"),
        "{log}"
    );
}

#[test]
fn a_build_stopped_at_a_limit_changes_nothing_and_says_how_to_give_it_longer() {
    let day = Duration::from_secs(86_400);
    for (limit, step, option, reason) in [
        (
            BuildLimits::DEFAULT_STEP,
            Some("npm ci"),
            Some("--build-step-timeout"),
            "step 'npm ci' did not finish within 30 min",
        ),
        (
            BuildLimits::DEFAULT_BUILD,
            None,
            Some("--build-timeout"),
            "it did not finish within 1 h",
        ),
        // Nothing longer is accepted, so nothing is advised.
        (day, None, None, "it did not finish within 24 h"),
    ] {
        let ran = run_install(
            install(vec![imagify()], IfInstalled::Fail),
            &[site("shop", &[])],
            Some(Build::TimesOut(limit, step)),
            run_args(false, true, true),
            None,
        );
        let failure = ran.result.expect_err("stopped");
        assert_eq!(failure.code(), "build_timed_out");
        // The error names no option: the advice does.
        assert_eq!(
            failure.to_string(),
            format!("The build was stopped: {reason}")
        );
        assert_eq!(ran.calls, ["plan", "build"], "nothing applied");
        let log = ran.log.expect("a run log");
        let last = log.lines().last().expect("a line");
        assert!(last.contains("failed: build_timed_out: "), "{log}");

        let errors = ran.console.err.lines();
        let advice: Vec<&str> = errors.filter(|line| line.starts_with("advice: ")).collect();
        let expected = option.map(|it| format!("advice: raise the limit with {it} <SECS>"));
        assert_eq!(advice, Vec::from_iter(expected), "{}", ran.console.err);
        // The `--json` document has the same as hints.
        let notices = ran.console.notices.iter();
        let hints = notices.filter(|note| note.kind == HINT);
        let hints: Vec<&str> = hints.map(|note| note.message.as_str()).collect();
        assert_eq!(hints, advice);
    }
}

#[test]
fn a_successful_build_logs_no_failure() {
    let dir = TempDir::new().expect("dir");
    let package = imagify_zip(dir.path(), "2.2.7");
    let ran = run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &[])],
        Some(Build::Packages(vec![package])),
        run_args(false, true, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    let log = ran.log.expect("a run log");
    assert!(!log.contains("failed:"), "{log}");
}

#[test]
fn zips_alone_bind_without_building() {
    let dir = TempDir::new().expect("dir");
    let zip = PackageSource::zip(imagify_zip(dir.path(), "2.2.7"));
    let ran = run_install(
        install(vec![zip], IfInstalled::Fail),
        &[site("shop", &[])],
        None,
        run_args(false, false, false),
        None,
    );
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "bind", "apply (kept)"]);
}

/// Run a fresh build install (asks nothing) whose binding adds a reason:
/// it binds to uninstalling `akismet`, so the first question is the one
/// asked after the build (the planner adds `network_restore` only to a
/// reinstall, which asks first: [`run_network_restore`]). With `run`, the
/// terminal answering `answer`.
fn run_rebound(run: RunArgs, answer: Option<bool>) -> Ran {
    let rows = [("akismet/akismet.php", "active", "5.3")];
    let bound = plan_of(uninstall(&["akismet"]), &[site("shop", &rows)])
        .bind(Vec::new())
        .expect("bound");
    run_install(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &rows)],
        Some(Build::Rebound(Box::new(bound))),
        run,
        answer,
    )
}

#[test]
fn a_reason_the_build_adds_is_asked_again_refused_without_a_terminal_applied_with_yes() {
    const QUESTION: &str = "Apply 1 change on 1 site (removes plugin data and files)? [y/N]";
    const CHANGED: &str =
        "The plan changed once its packages were ready (removes plugin data and files):";
    // Terminal, confirmed: the changed plan is shown, asked, applied.
    let ran = run_rebound(run_args(false, false, false), Some(true));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
    assert_eq!(ran.console.asked, [QUESTION]);
    assert!(ran.console.out.contains(CHANGED), "{}", ran.console.out);
    assert!(ran.dropped);
    // Declined: built, not applied, the build removed.
    let ran = run_rebound(run_args(false, false, false), Some(false));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build"]);
    assert!(ran.console.out.ends_with("Aborted. Nothing changed.\n"));
    assert!(ran.dropped);
    // No terminal: confirmation_required, nothing applied.
    let ran = run_rebound(run_args(false, false, false), None);
    let failure = ran.result.expect_err("refused");
    assert_eq!(failure.code(), "confirmation_required");
    assert_eq!(ran.calls, ["plan", "build"]);
    // -y: applied without asking.
    let ran = run_rebound(run_args(false, true, false), None);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.console.asked.is_empty());
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
}

/// `imagify/imagify.php`, as `SUBSITE_ACTIVATIONS` prints a file.
const IMAGIFY_HEX: &str = "696d61676966792f696d61676966792e706870";

/// The main site of a multisite network with Imagify active on it alone
/// (its own activation), every read answered.
fn multisite_with_imagify() -> SiteInput {
    let mut input = site("shop", &[("imagify/imagify.php", "active", "2.2.6")]);
    input.facts.multisite = true;
    let read = format!(
        r#"{{"current":1,"sites":[{{"id":1,"url":"http://shop.test/","active_hex":["{IMAGIFY_HEX}"]}}]}}"#
    );
    let output = apvm_sites::wp::CommandOutput::new(0, read.as_bytes(), b"");
    let parsed = apvm_sites::wp::parse::subsite_activations(&output).expect("network read");
    input.subsites = Some(parsed.value);
    input
}

/// An inspected network-only (`Network: true`) Imagify zip, in `dir`.
fn network_only_imagify(dir: &Path) -> PluginPackage {
    let main = "<?php\n/**\n * Plugin Name: Imagify\n * Version: 2.2.7\n * Network: true\n */\n";
    let path = zip_file(dir, "imagify.zip", &[("imagify/imagify.php", main)]);
    block_on(apvm_sites::ops::staging::inspect(path, hints())).expect("inspected")
}

/// Reinstall Imagify from a build that turns out network-only, on a
/// multisite where it is active on the main site alone: binding adds
/// `network_restore` (P10.1) to the reinstall's own reason. With `run`,
/// the terminal giving `answers`.
fn run_network_restore(run: RunArgs, answers: &[Option<bool>]) -> Ran {
    let dir = TempDir::new().expect("dir");
    let package = network_only_imagify(dir.path());
    run_install_answering(
        install(vec![imagify()], IfInstalled::Reinstall),
        &[multisite_with_imagify()],
        Some(Build::Packages(vec![package])),
        run,
        answers,
    )
}

#[test]
fn a_network_only_build_asks_again_after_bind_on_a_multisite() {
    const FIRST: &str = "Apply 1 change on 1 site (removes plugin data and files)? [y/N]";
    const CHANGED: &str = "The plan changed once its packages were ready";
    // Terminal, yes twice: the bound plan restores network-wide, so it is
    // shown and asked again, then applied.
    let ran = run_network_restore(run_args(false, false, false), &[Some(true)]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
    assert_eq!(ran.console.asked.len(), 2, "{:?}", ran.console.asked);
    assert_eq!(ran.console.asked[0], FIRST);
    assert!(
        ran.console.asked[1].contains("re-activates a plugin network-wide"),
        "{:?}",
        ran.console.asked
    );
    let out = &ran.console.out;
    assert!(out.contains(CHANGED), "{out}");
    assert!(
        out.contains("re-activate (network)"),
        "the changed plan shows it: {out}"
    );
    // Yes, then no: built, never applied, the build removed.
    let ran = run_network_restore(run_args(false, false, false), &[Some(true), Some(false)]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build"]);
    assert!(ran.console.out.ends_with("Aborted. Nothing changed.\n"));
    assert!(ran.dropped);
    // No terminal: refused at the first question, nothing built.
    let ran = run_network_restore(run_args(false, false, false), &[None]);
    assert_eq!(
        ran.result.expect_err("refused").code(),
        "confirmation_required"
    );
    assert_eq!(ran.calls, ["plan"]);
    // -y: applied without asking.
    let ran = run_network_restore(run_args(false, true, false), &[None]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.console.asked.is_empty());
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
}

/// `backwpup/backwpup.php`, as `SUBSITE_ACTIVATIONS` prints a file.
const FREE_HEX: &str = "6261636b777075702f6261636b777075702e706870";

/// Install BackWPup pro (pro-en) from a build with `--activate` on the
/// main site of a network where free is installed (inactive here) and
/// active on its own on site 2. The build turns out network-only, so its
/// activation switches free off on site 2: binding adds `network_switch`.
/// With `run`, the terminal giving `answers`.
fn run_network_switch(run: RunArgs, answers: &[Option<bool>]) -> Ran {
    let mut input = site("shop", &[("backwpup/backwpup.php", "inactive", "5.7.6")]);
    input.facts.multisite = true;
    let read = format!(
        r#"{{"current":1,"sites":[{{"id":1,"url":"http://shop.test/","active_hex":[]}},{{"id":2,"url":"http://shop.test/two/","active_hex":["{FREE_HEX}"]}}]}}"#
    );
    let output = apvm_sites::wp::CommandOutput::new(0, read.as_bytes(), b"");
    let parsed = apvm_sites::wp::parse::subsite_activations(&output).expect("network read");
    input.subsites = Some(parsed.value);
    let dir = TempDir::new().expect("dir");
    let main =
        "<?php\n/**\n * Plugin Name: BackWPup Pro\n * Version: 5.7.7\n * Network: true\n */\n";
    let marker = "<?php $url = 'https://backwpup.com/';\n";
    let path = zip_file(
        dir.path(),
        "backwpup-pro.zip",
        &[
            ("backwpup-pro/backwpup.php", main),
            ("backwpup-pro/inc/Pro/License/License.php", marker),
        ],
    );
    let package = block_on(apvm_sites::ops::staging::inspect(path, hints())).expect("inspected");
    let source = PackageSource::Build {
        project: "backwpup".into(),
        slug: Slug::new("backwpup-pro").expect("slug"),
        variant: Some("pro-en".into()),
    };
    let request = OperationRequest::Install {
        sources: vec![source],
        policy: IfInstalled::Fail,
        activate: Some(apvm_sites::ops::model::Activation::default()),
        health_check: true,
    };
    run_install_answering(
        request,
        &[input],
        Some(Build::Packages(vec![package])),
        run,
        answers,
    )
}

#[test]
fn a_network_only_build_that_switches_beyond_the_site_asks_again() {
    const CHANGED: &str = "The plan changed once its packages were ready";
    // Terminal, yes: nothing asked first (a fresh install, no switch
    // here); the bound plan switches free off on site 2, so it is shown
    // and asked, then applied.
    let ran = run_network_switch(run_args(false, false, false), &[Some(true)]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
    assert_eq!(ran.console.asked.len(), 1, "{:?}", ran.console.asked);
    assert!(
        ran.console.asked[0].contains("switches a sibling off beyond this site"),
        "{:?}",
        ran.console.asked
    );
    assert!(ran.console.out.contains(CHANGED), "{}", ran.console.out);
    // Declined: built, never applied, the build removed.
    let ran = run_network_switch(run_args(false, false, false), &[Some(false)]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build"]);
    assert!(ran.dropped);
    // No terminal: refused after the build, nothing applied.
    let ran = run_network_switch(run_args(false, false, false), &[None]);
    assert_eq!(
        ran.result.expect_err("refused").code(),
        "confirmation_required"
    );
    assert_eq!(ran.calls, ["plan", "build"]);
    // -y: applied without asking.
    let ran = run_network_switch(run_args(false, true, false), &[None]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert!(ran.console.asked.is_empty());
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
}

// ─────────────────────────────────────────────────────────────────────────
// Fork approval (`--trust-fork` and the prompt, build-sources P1.2)
// ─────────────────────────────────────────────────────────────────────────

/// The fork PR's head commit in these tests.
const SHA: &str = "c45bc8f0123456789abcdef0123456789abcdef0";

/// The registry repository in these tests.
const REGISTRY: &str = "wp-media/imagify-plugin";

/// The terms of a build of [`REGISTRY`]'s plugin that recommend nothing.
fn terms(trust: bool) -> Terms<'static> {
    const SILENT: &Advisor = &Advisor::warn_only();
    Terms {
        trust,
        registry: REGISTRY,
        advisor: SILENT,
        told: None,
    }
}

/// The core's refusal of fork PR #9172 at `commit`.
fn fork_refused(commit: Option<&str>) -> apvm_core::Error {
    apvm_core::Error::ForkNotApproved {
        pr: 9172,
        head_repo: Some("someone/imagify-plugin".into()),
        head_label: Some("someone:fix".into()),
        commit: commit.map(str::to_string),
        in_container: false,
    }
}

/// What [`approve_with`] saw.
struct Approved {
    /// Its result (the build's output on success).
    result: Result<&'static str, Failure>,
    /// Each attempt's approval and first-attempt flag.
    attempts: Vec<(ForkApproval, bool)>,
    /// Every question asked.
    questions: Vec<String>,
    /// The run log lines noted.
    notes: Vec<String>,
}

/// Run [`build_approved`] (`--trust-fork` = `trust`) over a fake core
/// gate: `under_deny` answers a [`ForkApproval::Deny`] attempt,
/// `under_approval` any other; `answer` answers each question (`None`:
/// nobody can be asked).
fn approve_with(
    trust: bool,
    answer: Option<bool>,
    under_deny: fn() -> apvm_core::Result<&'static str>,
    under_approval: fn() -> apvm_core::Result<&'static str>,
) -> Approved {
    let attempts = RefCell::new(Vec::new());
    let questions = RefCell::new(Vec::new());
    let notes = RefCell::new(Vec::new());
    let mut ask = |question: &str| {
        questions.borrow_mut().push(question.to_string());
        Ok(answer)
    };
    let note = |line: &str| notes.borrow_mut().push(line.to_string());
    let result = block_on(build_approved(
        terms(trust),
        &mut ask,
        &note,
        |approval, first| {
            attempts.borrow_mut().push((approval.clone(), first));
            // A regression that retries forever fails here instead of hanging.
            assert!(attempts.borrow().len() <= 2, "more than one retry");
            async move {
                match approval {
                    ForkApproval::Deny => under_deny(),
                    _ => under_approval(),
                }
            }
        },
    ));
    Approved {
        result,
        attempts: attempts.into_inner(),
        questions: questions.into_inner(),
        notes: notes.into_inner(),
    }
}

/// The message of a `not_approved` refusal, else a test failure.
fn not_approved(result: Result<&'static str, Failure>) -> String {
    match result {
        Err(failure @ Failure::NotApproved(_)) => {
            assert_eq!(failure.code(), "not_approved");
            assert_eq!(failure.exit_code(), 1);
            failure.to_string()
        }
        other => panic!("expected not_approved, got {other:?}"),
    }
}

#[test]
fn a_yes_retries_bound_to_the_commit_shown_and_logs_the_approval() {
    let ran = approve_with(
        false,
        Some(true),
        || Err(fork_refused(Some(SHA))),
        || Ok("built"),
    );
    assert_eq!(ran.result.expect("approved"), "built");
    assert_eq!(
        ran.attempts,
        [
            (ForkApproval::Deny, true),
            (ForkApproval::Commit(SHA.into()), false)
        ]
    );
    assert_eq!(ran.questions.len(), 1);
    let question = &ran.questions[0];
    assert!(
        question.contains("PR #9172 comes from a fork"),
        "{question}"
    );
    assert!(question.contains(REGISTRY), "{question}");
    assert!(
        question.ends_with("Commit: c45bc8f\nBuild it? [y/N] "),
        "{question}"
    );
    assert_eq!(ran.notes, ["build approved: commit c45bc8f"]);
}

#[test]
fn a_no_or_nobody_to_ask_builds_nothing_more_and_is_not_approved() {
    // No (an empty answer and end of input read as no: `prompt` tests).
    let ran = approve_with(
        false,
        Some(false),
        || Err(fork_refused(Some(SHA))),
        || Ok("built"),
    );
    assert_eq!(
        not_approved(ran.result),
        "PR #9172 is from a fork and was not approved; nothing was built"
    );
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    assert_eq!(ran.questions.len(), 1);
    assert!(ran.notes.is_empty());
    // No terminal (or stderr not one): refused, naming --trust-fork.
    let ran = approve_with(false, None, || Err(fork_refused(Some(SHA))), || Ok("built"));
    let message = not_approved(ran.result);
    assert!(message.contains("--trust-fork"), "{message}");
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    assert!(ran.notes.is_empty());
}

#[test]
fn an_answer_read_from_the_terminal_only_approves_on_y_or_yes() {
    for (typed, approved) in [
        ("y\n", true),
        ("yes\n", true),
        ("n\n", false),
        ("\n", false),
        ("", false),
    ] {
        let notes = RefCell::new(Vec::new());
        let mut ask = |question: &str| {
            crate::prompt::ask_ending_line(question, &mut typed.as_bytes(), &mut std::io::sink())
                .map(Some)
        };
        let note = |line: &str| notes.borrow_mut().push(line.to_string());
        let result = block_on(build_approved(
            terms(false),
            &mut ask,
            &note,
            |approval, _| async move {
                match approval {
                    ForkApproval::Deny => Err(fork_refused(Some(SHA))),
                    _ => Ok("built"),
                }
            },
        ));
        assert_eq!(result.is_ok(), approved, "{typed:?}: {result:?}");
        assert_eq!(notes.into_inner().len(), usize::from(approved), "{typed:?}");
    }
}

#[test]
fn trust_fork_builds_under_any_without_asking_or_logging_an_approval() {
    let ran = approve_with(
        true,
        Some(false),
        || Err(fork_refused(Some(SHA))),
        || Ok("built"),
    );
    assert_eq!(ran.result.expect("trusted"), "built");
    assert_eq!(ran.attempts, [(ForkApproval::Any, true)]);
    assert!(ran.questions.is_empty());
    assert!(
        ran.notes.is_empty(),
        "the request's line already says `approval any`"
    );
}

#[test]
fn a_pr_that_moved_after_the_yes_is_not_approved_and_never_asked_again() {
    let stale = || {
        Err(apvm_core::Error::ForkApprovalStale {
            pr: 9172,
            approved: SHA.into(),
            current: Some("def5678".repeat(5) + "abcde"),
        })
    };
    let ran = approve_with(false, Some(true), || Err(fork_refused(Some(SHA))), stale);
    assert_eq!(
        not_approved(ran.result),
        "PR #9172 changed since you approved it (c45bc8f → def5678); run the command again"
    );
    assert_eq!(ran.attempts.len(), 2);
    assert_eq!(ran.questions.len(), 1, "asked once at most");
    // The approval was given (and logged) before the core refused it.
    assert_eq!(ran.notes, ["build approved: commit c45bc8f"]);
}

#[test]
fn an_unknown_head_commit_is_refused_unasked() {
    let ran = approve_with(
        false,
        Some(true),
        || Err(fork_refused(None)),
        || Ok("built"),
    );
    let message = not_approved(ran.result);
    assert!(message.contains("--trust-fork"), "{message}");
    assert!(ran.questions.is_empty());
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
}

#[test]
fn trusted_code_and_other_failures_are_never_asked_about() {
    // A same-repo PR, a branch, a release: the core builds under Deny.
    let ran = approve_with(false, Some(true), || Ok("built"), || Ok("never"));
    assert_eq!(ran.result.expect("built"), "built");
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    assert!(ran.questions.is_empty() && ran.notes.is_empty());
    // Another error keeps its own code.
    let failed = || Err(apvm_core::Error::Build("npm install failed".into()));
    let ran = approve_with(false, Some(true), failed, || Ok("never"));
    let failure = ran.result.expect_err("failed");
    assert_eq!(failure.code(), "build_failed");
    assert!(ran.questions.is_empty());
}

/// A [`Packager`] that builds through [`build_approved`] (as
/// [`ApvmPackager`] does) over a fake core gate refusing fork PR #9172
/// under [`ForkApproval::Deny`]; the build's question is answered
/// `answer`.
struct ApprovingPackager {
    /// `--trust-fork`.
    trust: bool,
    /// The answer to the build's question (`None`: no terminal).
    answer: Option<bool>,
    /// What an approved build makes.
    packages: Vec<PluginPackage>,
    /// The fakes' calls (`build` per attempt, `ask` per question).
    calls: Calls,
    /// Where the run log is.
    logs: PathBuf,
    /// What it held when the last attempt started.
    logged: Rc<RefCell<String>>,
}

impl Packager for ApprovingPackager {
    type Built = Vec<PluginPackage>;

    async fn make(&self, note: Note<'_>) -> Result<Self::Built, Failure> {
        let mut ask = |_: &str| {
            self.calls.borrow_mut().push("ask");
            Ok(self.answer)
        };
        build_approved(terms(self.trust), &mut ask, note, |approval, _| {
            self.calls.borrow_mut().push("build");
            self.logged.replace(log_in(&self.logs).unwrap_or_default());
            let packages = self.packages.clone();
            async move {
                match approval {
                    ForkApproval::Deny => Err(fork_refused(Some(SHA))),
                    _ => Ok(packages),
                }
            }
        })
        .await
    }

    fn bind(built: &Self::Built, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        Ok(plan.bind(built.clone())?)
    }
}

/// Install imagify's fork PR build on a fresh `shop` with `run`
/// (`--trust-fork` = `trust`, the build's question answered `answer`).
fn run_fork_install(trust: bool, answer: Option<bool>, run: RunArgs) -> Ran {
    run_fork_install_logged(trust, answer, run).0
}

/// The one run log in `dir`, if there is one.
fn log_in(dir: &Path) -> Option<String> {
    let path = std::fs::read_dir(dir).ok()?.next()?.ok()?.path();
    std::fs::read_to_string(path).ok()
}

/// [`run_fork_install`], and what the run log held when the build's last
/// attempt started: all that a run interrupted from then on leaves.
fn run_fork_install_logged(trust: bool, answer: Option<bool>, run: RunArgs) -> (Ran, String) {
    let logged = Rc::default();
    let fixture = Fixture::new();
    let dir = TempDir::new().expect("dir");
    let calls = Calls::default();
    let dropped = Rc::new(Cell::new(false));
    let request = install(vec![imagify()], IfInstalled::Fail);
    let engine = FakeSites {
        plan: plan_of(request.clone(), &[site("shop", &[])]),
        calls: Rc::clone(&calls),
        dropped: Rc::clone(&dropped),
    };
    let packager = ApprovingPackager {
        trust,
        answer,
        packages: vec![imagify_zip(dir.path(), "2.2.7")],
        calls: Rc::clone(&calls),
        logs: fixture.logs.clone(),
        logged: Rc::clone(&logged),
    };
    let job = Job {
        request,
        options: PlanOptions::default(),
        targets: Targets::new().with_sites(["shop"]),
        run,
        flags: INSTALL_FLAGS,
    };
    let mut console = Recorder::new();
    let context = fixture.context();
    let notes = RunNotes {
        log: vec!["build: project imagify ref 'pr:9172'".into()],
        ..RunNotes::default()
    };
    // The plan's own question (none for a fresh install) answers yes.
    let result = console.run(Some(true), |console| {
        block_on(run_with(
            job,
            &notes,
            &context,
            console,
            &NullReporter,
            |_| BuildEngine::new(engine, Some(packager)),
        ))
    });
    let calls = calls.borrow().clone();
    let ran = Ran {
        result,
        console,
        calls,
        dropped: dropped.get(),
        log: log_in(&fixture.logs),
    };
    (ran, logged.take())
}

#[test]
fn a_fork_pr_approved_at_the_prompt_is_installed_and_the_approval_logged() {
    let (ran, logged) = run_fork_install_logged(false, Some(true), run_args(false, false, false));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    // Asked once, between two attempts, all before the apply.
    assert_eq!(ran.calls, ["plan", "build", "ask", "build", "apply (kept)"]);
    let log = ran.log.expect("a run log");
    let request = log.find("build: project imagify").expect("request line");
    let approved = log
        .find("build approved: commit c45bc8f")
        .expect("approval line");
    assert!(request < approved, "{log}");
    // On disk before the approved code runs, and only once.
    assert!(
        logged.ends_with("build approved: commit c45bc8f\n"),
        "{logged}"
    );
    assert_eq!(log.matches("build approved").count(), 1, "{log}");
    assert!(!log.contains("failed:"), "{log}");
}

#[test]
fn a_declined_or_unaskable_fork_pr_changes_nothing_even_with_yes() {
    // -y answers the plan's question, never the build's.
    for (answer, yes) in [(Some(false), false), (None, false), (None, true)] {
        let ran = run_fork_install(false, answer, run_args(false, yes, false));
        let failure = ran.result.expect_err("refused");
        assert_eq!(failure.code(), "not_approved", "{answer:?} {yes}");
        assert_eq!(failure.exit_code(), 1);
        assert!(
            !ran.calls.iter().any(|call| call.starts_with("apply")),
            "{:?}",
            ran.calls
        );
        let log = ran.log.expect("a run log");
        let last = log.lines().last().expect("a line");
        assert!(last.contains("failed: not_approved: PR #9172"), "{log}");
        assert!(!log.contains("build approved"), "{log}");
        if answer.is_none() {
            assert!(failure.to_string().contains("--trust-fork"), "{failure}");
        }
    }
}

#[test]
fn trust_fork_installs_without_asking() {
    let ran = run_fork_install(true, Some(false), run_args(false, false, false));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan", "build", "apply (kept)"]);
    assert!(!ran.log.expect("a run log").contains("build approved"));
}

#[test]
fn with_json_stdout_holds_only_the_document_whatever_the_answer() {
    // Approved: the result document.
    let ran = run_fork_install(false, Some(true), run_args(false, true, true));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    let document: Value = serde_json::from_str(&ran.console.out).expect("one JSON document");
    assert_eq!(document["operation"], "install");
    // Refused: nothing on stdout; the error document is the caller's
    // (`print_json_failure`), with the stable code.
    let ran = run_fork_install(false, None, run_args(false, true, true));
    assert!(ran.console.out.is_empty(), "{}", ran.console.out);
    let failure = ran.result.expect_err("refused");
    let json: Value = serde_json::from_str(&failure.to_json().expect("JSON")).expect("JSON");
    assert_eq!(json["error"]["code"], "not_approved", "{json}");
}

#[test]
fn a_dry_run_never_asks_about_a_fork() {
    let ran = run_fork_install(false, Some(true), run_args(true, false, false));
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    assert_eq!(ran.calls, ["plan"]);
}

#[test]
fn the_logged_request_starts_with_any_only_under_trust_fork() {
    let source = source("imagify", "pr:9172", None);
    let plain = approved_request(&source, &OriginArgs::default());
    assert_eq!(plain.fork_approval, ForkApproval::Deny);
    assert_eq!(plain.log_line(), build_request(&source).log_line());
    let trusted = approved_request(
        &source,
        &OriginArgs {
            trust_fork: true,
            ..OriginArgs::default()
        },
    );
    assert_eq!(trusted.fork_approval, ForkApproval::Any);
    assert!(
        trusted.log_line().ends_with(" no-cache no approval any"),
        "{}",
        trusted.log_line()
    );
}

/// The event of the resolved reference of PR #9172.
fn resolved() -> BuildEvent {
    BuildEvent::ReferenceResolved {
        resolved: apvm_core::ResolvedRef {
            input: "pr:9172".into(),
            source: apvm_core::RefSource::PullRequest(9172),
            git_ref: "someone:fix".into(),
            commit_sha: Some(SHA.into()),
            fork: None,
        },
    }
}

#[test]
fn a_retry_shows_every_event_but_the_reference_again() {
    let reference = resolved();
    let warning = BuildEvent::Warning("w".into());
    assert!(shows_event(true, &reference), "the first attempt prints it");
    assert!(!shows_event(false, &reference), "a retry does not");
    assert!(shows_event(true, &warning) && shows_event(false, &warning));
}

#[test]
fn shown_text_goes_to_stdout_or_with_json_to_stderr() {
    for json in [false, true] {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        write_shown(json, "  Reference: PR #1 @ c45bc8f", &mut out, &mut err);
        let (written, untouched) = if json { (err, out) } else { (out, err) };
        assert_eq!(written, b"  Reference: PR #1 @ c45bc8f\n", "json {json}");
        assert!(untouched.is_empty(), "json {json}");
    }
}

#[test]
fn a_closed_stream_loses_the_line_without_failing() {
    /// A writer whose every write fails.
    struct Closed;
    impl std::io::Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("closed"))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut err = Vec::new();
    write_shown(false, "line", &mut Closed, &mut err);
    assert!(err.is_empty());
}

#[test]
fn the_packager_trusts_only_what_its_request_starts_with() {
    let source = source("imagify", "pr:9172", None);
    let trusted = ApvmPackager::new(
        context(),
        &source,
        &OriginArgs {
            trust_fork: true,
            ..OriginArgs::default()
        },
        false,
    );
    assert_eq!(trusted.request.fork_approval, ForkApproval::Any);
    let asking = ApvmPackager::new(context(), &source, &OriginArgs::default(), true);
    assert_eq!(asking.request.fork_approval, ForkApproval::Deny);
    // Nothing is built (nor asked) when the instance can't be made.
    let note = |line: &str| panic!("noted: {line}");
    let failure = block_on(asking.make(&note)).expect_err("no instance");
    assert_eq!(failure.code(), "invalid_input");
}

mod document;
mod nested;

#[test]
fn where_it_is_built_ends_the_source_line_and_says_whether_a_note_is_due() {
    let source = source("wp-rocket", "develop", None);
    let packager = || ApvmPackager::new(context(), &source, &OriginArgs::default(), false);
    let plain = packager();
    assert!(!plain.is_nested && plain.request().container.is_none());
    let is_nested = Placed {
        request: None,
        is_nested: true,
    };
    let nested = packager().placed(at(is_nested));
    assert!(nested.is_nested);
    // It runs here, whatever the default is
    assert_eq!(nested.request(), plain.request());

    let container = Placed {
        request: Some(apvm_core::ContainerRequest::new()),
        is_nested: false,
    };
    let license = License::new("reseller", "qa@example.test", "fakekey1").expect("valid");
    let request = packager().placed(at(container)).license(Some(license));
    let shown = "cache used when possible; license reseller; in a container)\n\n";
    let text = source_text(request.request());
    assert!(text.ends_with(shown), "{text}");
}

#[test]
fn a_license_is_shown_and_logged_by_its_name_only() {
    let license = License::new("reseller", "qa@example.test", "fakekey1").expect("valid");
    let source = source("wp-rocket", "develop", None);
    let packager = ApvmPackager::new(context(), &source, &OriginArgs::default(), false);
    let plain = packager.request().clone();
    assert_eq!(plain.license, None);
    let request = packager.license(Some(license)).request().clone();
    let shown = "Source   wp-rocket · develop (built after confirmation; cache used when \
                 possible; license reseller)\n\n";
    assert_eq!(source_text(&request), shown);
    assert_eq!(source_text(&plain), shown.replace("; license reseller", ""));
    let logged = format!("{} license 'reseller'", plain.log_line());
    assert_eq!(request.log_line(), logged);
    // After where the code comes from.
    let elsewhere = request.from_repo(Some(
        apvm_core::git::GitHubRepo::parse("o/r").expect("valid"),
    ));
    let shown = "(repo: o/r; built after confirmation; not cached; license reseller)";
    assert!(source_text(&elsewhere).contains(shown));
}

mod from_repo;
mod local;
