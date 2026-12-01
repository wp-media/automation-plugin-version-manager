//! `apvm wp install <PLUGIN> <GIT_REF>`: the build request and how it is
//! shown and logged; the declaration's variant rules; and the flow over
//! [`BuildEngine`] with a fake build: built only once confirmed and only
//! when a site runs a step (never with `--dry-run`), kept until the apply
//! ends, asked again when binding adds a reason; a failed or interrupted
//! build changes nothing, removes what it made and says so in the run log.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use apvm_sites::inventory::io;
use apvm_sites::ops::model::{IfInstalled, SiteInput};
use apvm_sites::ops::report::{ItemReport, Outcome, SiteReport};
use apvm_sites::wp::Slug;
use apvm_sites::{Inventory, NullReporter, PluginHints, PluginPackage, Server, Site};
use serde_json::Value;
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::remote::tests::block_on;
use crate::commands::wp::args::{RunArgs, default_jobs};
use crate::commands::wp::install::INSTALL_FLAGS;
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
    }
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
    let mut args = source("backwpup", "123", Some(&["free", "pro-en"]));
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
fn a_pr_number_reads_as_a_pr_and_anything_else_as_typed() {
    for typed in ["123", "#123", " #123 ", "pr:123", "PR:123"] {
        let request = build_request(&source("imagify", typed, None));
        assert_eq!(shown_ref(&request.git_ref), "PR #123", "{typed}");
    }
    for typed in [
        "pr:",
        "pr:12a",
        "#",
        "#12a",
        "12a",
        "tag:123",
        "release:1",
        "develop",
        "a1b2c3d",
    ] {
        let request = build_request(&source("imagify", typed, None));
        assert_eq!(shown_ref(&request.git_ref), request.git_ref, "{typed}");
    }
}

#[test]
fn typed_control_characters_are_escaped_in_the_source_line_and_the_log() {
    let mut args = source("backwpup", "dev\nForged: line\u{1b}[2J", Some(&["fr\nee"]));
    args.version = Some("1\r2".into());
    let request = build_request(&args);
    for text in [
        source_text(&request),
        log_line(&request),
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
        log_line(&request),
        "build: project imagify ref 'develop' variants - version - no-cache no"
    );
    let mut args = source("backwpup", "my branch", Some(&["pro-en"]));
    args.version = Some("5.7.7".into());
    args.no_cache = true;
    assert_eq!(
        log_line(&build_request(&args)),
        "build: project backwpup ref 'my branch' variants pro-en version '5.7.7' no-cache yes"
    );
    // Typed text cannot pass for another field: the version is quoted
    // too, and a quote inside is written as a shell reads it.
    let mut args = source("imagify", "it's", None);
    args.version = Some("1 no-cache yes".into());
    assert_eq!(
        log_line(&build_request(&args)),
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
    /// The build holds its temporary directory and never ends (stopped by
    /// [`Started`]).
    Hangs,
}

/// An [`Interrupt`] that fires once the build has started (so the build's
/// future holds what it made when it is dropped), or never; notes its
/// release.
struct Started {
    /// Whether it fires at all.
    fires: bool,
    /// Set by the build when it starts.
    started: Rc<Cell<bool>>,
    /// Set by [`Interrupt::release`].
    released: Rc<Cell<bool>>,
}

impl Interrupt for Started {
    async fn wait(&mut self) {
        if !self.fires {
            return std::future::pending().await;
        }
        let started = Rc::clone(&self.started);
        // Pending until the build (polled next, `biased`) has started.
        std::future::poll_fn(move |cx| {
            if started.get() {
                return std::task::Poll::Ready(());
            }
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        })
        .await;
    }

    fn release(&mut self) {
        self.released.set(true);
    }
}

/// A [`Packager`] that makes [`Build`] and records it.
struct FakePackager {
    /// How it ends.
    build: Build,
    /// What was asked.
    calls: Calls,
    /// Set once the built packages are dropped.
    dropped: Rc<Cell<bool>>,
    /// Set when the build starts.
    started: Rc<Cell<bool>>,
}

impl Packager for FakePackager {
    type Built = (Build, Holder);

    async fn make(&self) -> Result<Self::Built, Failure> {
        self.calls.borrow_mut().push("build");
        let holder = Holder(Rc::clone(&self.dropped));
        self.started.set(true);
        match self.build {
            Build::Fails => Err(apvm_core::Error::Build("npm install failed".into()).into()),
            Build::Hangs => std::future::pending().await,
            _ => Ok((self.build.clone(), holder)),
        }
    }

    fn bind(built: &Self::Built, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
        match &built.0 {
            Build::Packages(packages) => Ok(plan.bind(packages.clone())?),
            Build::Rebound(bound) => Ok((**bound).clone()),
            Build::Fails | Build::Hangs => Err(Failure::Usage(
                "an unfinished build has nothing to bind".into(),
            )),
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

    async fn bind(&self, plan: BatchPlan<Unbound>) -> Result<BatchPlan<Bound>, Failure> {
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
    /// Whether the interrupt was released.
    released: bool,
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
    run_interrupted(request, sites, build, run, answer, false)
}

/// [`run_install`], Ctrl-C coming once the build starts when `interrupt`.
fn run_interrupted(
    request: OperationRequest,
    sites: &[SiteInput],
    build: Option<Build>,
    run: RunArgs,
    answer: Option<bool>,
    interrupt: bool,
) -> Ran {
    let fixture = Fixture::new();
    let calls = Calls::default();
    let dropped = Rc::new(Cell::new(false));
    let started = Rc::new(Cell::new(false));
    let released = Rc::new(Cell::new(false));
    let interrupt = Started {
        fires: interrupt,
        started: Rc::clone(&started),
        released: Rc::clone(&released),
    };
    let engine = FakeSites {
        plan: plan_of(request.clone(), sites),
        calls: Rc::clone(&calls),
        dropped: Rc::clone(&dropped),
    };
    let packager = build.map(|build| FakePackager {
        build,
        calls: Rc::clone(&calls),
        dropped: Rc::clone(&dropped),
        started: Rc::clone(&started),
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
    let result = console.run(answer, |console| {
        block_on(run_with(
            job,
            &notes,
            &context,
            console,
            &NullReporter,
            |_| BuildEngine::new(engine, packager, interrupt),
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
        released: released.get(),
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
    assert!(ran.dropped && ran.released);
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
fn ctrl_c_during_the_build_drops_it_and_ends_with_exit_130() {
    let ran = run_interrupted(
        install(vec![imagify()], IfInstalled::Fail),
        &[site("shop", &[])],
        Some(Build::Hangs),
        run_args(false, true, false),
        None,
        true,
    );
    let failure = ran.result.expect_err("interrupted");
    assert_eq!(failure.code(), "interrupted");
    assert_eq!(failure.exit_code(), 130);
    // The build's future was dropped: what it made is gone; nothing bound
    // or applied.
    assert!(ran.dropped, "the build's temporary directory is removed");
    assert!(ran.released);
    assert_eq!(ran.calls, ["plan", "build"]);
    let log = ran.log.expect("a run log");
    assert!(
        log.lines()
            .last()
            .is_some_and(|line| line.contains("failed: interrupted: interrupted (Ctrl-C)")),
        "{log}"
    );
    assert!(ran.console.err.contains("Log: "), "{}", ran.console.err);
}

#[test]
fn a_build_that_ends_first_is_kept_and_the_interrupt_released() {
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
    assert!(ran.released, "a later Ctrl-C is no longer the build's");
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
/// it binds to uninstalling `akismet`, standing in for the
/// `network_restore` a built network-only package adds on a multisite,
/// which the planner's multisite gate (`MULTISITE_MUTATIONS`, closed until
/// P10.2) keeps unreachable. With `run`, the terminal answering `answer`.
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
