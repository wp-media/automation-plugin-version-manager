//! `apvm wp install <PLUGIN> <GIT_REF> --repo <DIR> [--uncommitted]`:
//! clap's rules, and the clone opened once before anything else (a path
//! that is no repository refused as `invalid_input` before the inventory,
//! a site or apvm's instance is touched, `--dry-run` included; the root
//! found goes to both the build and the run log).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc;

use clap::CommandFactory;

use super::*;

#[test]
fn repo_and_uncommitted_parse_with_a_build_and_keep_the_path_as_typed() {
    let args = parse(&[
        "-s",
        "shop",
        "imagify",
        "HEAD",
        "--repo",
        "../src/imagify",
        "--uncommitted",
        "--trust-fork",
        "--no-cache",
    ])
    .expect("parses");
    assert_eq!(args.origin.repo, Some(PathBuf::from("../src/imagify")));
    assert!(args.origin.uncommitted && args.origin.trust_fork);
    assert!(
        args.build.as_ref().expect("a build").no_cache,
        "redundant, accepted"
    );
    let args = parse(&["-s", "shop", "imagify", "HEAD"]).expect("parses");
    assert_eq!(args.origin.repo, None);
    assert!(!args.origin.uncommitted);
}

#[test]
fn clap_ties_repo_to_a_build_and_uncommitted_to_repo() {
    for args in [
        &["-s", "shop", "--zip", "a.zip", "--repo", "."][..],
        &["-s", "shop", "--repo", "."],
    ] {
        let error = parse(args).expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{args:?}");
        assert!(error.to_string().contains("<PLUGIN>"), "{args:?}: {error}");
    }
    let error = parse(&["-s", "shop", "imagify", "HEAD", "--uncommitted"]).expect_err("refused");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    assert!(error.to_string().contains("--repo"), "{error}");
}

#[test]
fn repos_help_in_install_says_it_is_opened_before_any_site_and_never_cached() {
    let help = Cli::command().render_long_help().to_string();
    let at = help.find("--repo <DIR>").expect("listed");
    let text = &help[at..];
    assert!(text.contains("With <PLUGIN>"), "{text}");
    assert!(text.contains("never cached"), "{text}");
    assert!(text.contains("before any site is reached"), "{text}");
    let entry = &text[..text.find("\n\n  ").unwrap_or(text.len())];
    assert!(!entry.contains("--warm-cache"), "{entry}");
}

#[test]
fn a_path_that_is_no_repository_is_refused_before_anything_is_reached() {
    let dir = TempDir::new().expect("dir");
    // An unreadable inventory: reaching the run would fail on it instead.
    let inventory = dir.path().join("inventory.json");
    std::fs::write(&inventory, "not json").expect("inventory");
    let logs = dir.path().join("logs");
    let hints = hints();
    let context = Context {
        inventory: &inventory,
        log_dir: &logs,
        hints: &hints,
    };
    let missing = dir.path().join("missing");
    let missing = missing.to_str().expect("UTF-8 temp path");
    for extra in [&[][..], &["--dry-run"], &["--json"]] {
        let mut argv = vec!["-s", "shop", "imagify", "HEAD", "--repo", missing];
        argv.extend_from_slice(extra);
        let args = parse(&argv).expect("parses");
        let made = Rc::new(Cell::new(false));
        let control = dir.path().join("control");
        let result = block_on(args.execute(&context, &control, Some(context_recording(&made))));
        let failure = result.expect_err("refused");
        assert!(
            matches!(failure, Failure::Core(apvm_core::Error::LocalRepo { .. })),
            "{extra:?}: {failure:?}"
        );
        assert_eq!(failure.code(), "invalid_input", "{extra:?}");
        assert_eq!(failure.exit_code(), 1, "{extra:?}");
        assert!(!made.get(), "{extra:?}: apvm's instance was made");
        assert!(!logs.exists(), "{extra:?}: a run log was started");
        assert!(!control.exists(), "{extra:?}: a connection was prepared");
    }
}

/// Run `git` with `args` in `dir`, whatever repository this process was given.
fn git(dir: &Path, args: &[&str]) {
    let status = apvm_core::git::command()
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?}");
}

#[test]
fn the_root_found_once_goes_to_the_build_and_the_run_log() {
    let repo = TempDir::new().expect("repo");
    git(repo.path(), &["init", "-q"]);
    let sub = repo.path().join("inc");
    std::fs::create_dir(&sub).expect("subdirectory");
    let sub = sub.to_str().expect("UTF-8 temp path");
    let args = parse(&[
        "-s",
        "shop",
        "wp-rocket",
        "HEAD",
        "--repo",
        sub,
        "--uncommitted",
        "--dry-run",
    ])
    .expect("parses");
    let dir = TempDir::new().expect("dir");
    let (inventory, logs, hints) = (dir.path().join("i.json"), dir.path().join("l"), hints());
    let context = Context {
        inventory: &inventory,
        log_dir: &logs,
        hints: &hints,
    };
    let made = Rc::new(Cell::new(false));
    let registry = ProjectRegistry::with_known_projects();
    let prepared = block_on(args.prepared(&context, &registry, Some(context_recording(&made))));
    let (_job, notes, packager) = prepared.expect("prepared");
    assert!(!made.get(), "opening the clone makes no apvm instance");
    let request = packager.expect("a build").request().clone();
    let local = request.local.clone().expect("a local build");
    assert!(local.repo_dir.is_absolute(), "{}", local.repo_dir.display());
    assert_eq!(
        local.repo_dir.canonicalize().expect("root"),
        repo.path().canonicalize().expect("repo"),
        "the subdirectory's repository root"
    );
    assert!(local.uncommitted);
    // The run log records what is built: the same request, the same root.
    assert_eq!(notes.log, [request.log_line()]);
    assert!(notes.log[0].ends_with(" +uncommitted"), "{}", notes.log[0]);
}

/// Run `test` on a paused clock, with the only blocking thread taken: opening
/// a clone starts with a read of its directory on such a thread, so it cannot
/// end while `test` runs, as on a network mount that does not answer. A real
/// `git` could: one that has answered before the clock is moved wins over the
/// limit, as it should.
///
/// The thread is taken for a minute of real time at most, so an install that
/// no limit ends fails the test instead of hanging it.
fn while_no_clone_opens(test: impl Future<Output = ()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .max_blocking_threads(1)
        .build()
        .expect("runtime");
    // Dropped before the runtime, which waits for the thread.
    let (_release, released) = mpsc::channel::<()>();
    runtime.block_on(async {
        tokio::task::spawn_blocking(move || released.recv_timeout(Duration::from_secs(60)));
        test.await;
    });
}

#[test]
fn a_clone_not_opened_in_time_ends_the_install_before_anything_is_reached() {
    while_no_clone_opens(async {
        let repo = TempDir::new().expect("repo");
        let dir = TempDir::new().expect("dir");
        let (inventory, logs, hints) = (dir.path().join("i.json"), dir.path().join("l"), hints());
        let context = Context {
            inventory: &inventory,
            log_dir: &logs,
            hints: &hints,
        };
        let path = repo.path().to_str().expect("UTF-8 temp path");
        let args = parse(&["-s", "shop", "imagify", "HEAD", "--repo", path]).expect("parses");
        let made = Rc::new(Cell::new(false));
        let control = dir.path().join("control");
        let mut install =
            std::pin::pin!(args.execute(&context, &control, Some(context_recording(&made))));

        let first = std::future::poll_fn(|cx| std::task::Poll::Ready(install.as_mut().poll(cx)));
        assert!(first.await.is_pending(), "it is opening the clone");
        tokio::time::advance(BuildLimits::DEFAULT_STEP).await;
        let failure = install.await.expect_err("too late");

        assert_eq!(failure.code(), "build_timed_out");
        assert_eq!(failure.exit_code(), 1);
        assert_eq!(
            failure.to_string(),
            "The build was stopped: step 'resolve the reference' did not finish within 30 min"
        );
        assert!(!made.get(), "apvm's instance was made");
        assert!(!logs.exists(), "a run log was started");
        assert!(!control.exists(), "a connection was prepared");
    });
}

/// The limits given bound opening the clone too, each on its own, and also
/// for a dry run.
#[test]
fn a_clone_not_opened_within_the_limits_given_ends_the_install() {
    while_no_clone_opens(async {
        let repo = TempDir::new().expect("repo");
        let dir = TempDir::new().expect("dir");
        let (inventory, logs, hints) = (dir.path().join("i.json"), dir.path().join("l"), hints());
        let context = Context {
            inventory: &inventory,
            log_dir: &logs,
            hints: &hints,
        };
        let path = repo.path().to_str().expect("UTF-8 temp path");
        for (options, stopped) in [
            (
                &["--build-step-timeout", "60"][..],
                "step 'resolve the reference' did not finish within 1 min",
            ),
            (&["--build-timeout", "60"], "it did not finish within 1 min"),
            (
                &["--build-timeout", "60", "--dry-run"],
                "it did not finish within 1 min",
            ),
        ] {
            let build = ["-s", "shop", "imagify", "HEAD", "--repo", path];
            let args = parse(&[&build[..], options].concat()).expect("parses");
            let made = Rc::new(Cell::new(false));
            let control = dir.path().join("control");
            let mut install =
                std::pin::pin!(args.execute(&context, &control, Some(context_recording(&made))));

            let first =
                std::future::poll_fn(|cx| std::task::Poll::Ready(install.as_mut().poll(cx)));
            assert!(first.await.is_pending(), "{options:?}: opening the clone");
            tokio::time::advance(Duration::from_secs(60)).await;
            let failure = install.await.expect_err("too late");

            assert_eq!(failure.code(), "build_timed_out", "{options:?}");
            assert_eq!(
                failure.to_string(),
                format!("The build was stopped: {stopped}"),
                "{options:?}"
            );
            assert!(!made.get(), "{options:?}: apvm's instance was made");
            assert!(!logs.exists(), "{options:?}: a run log was started");
            assert!(!control.exists(), "{options:?}: a connection was prepared");
        }
    });
}

#[test]
fn the_time_limits_go_to_the_build_and_the_run_log() {
    let dir = TempDir::new().expect("dir");
    let (inventory, logs, hints) = (dir.path().join("i.json"), dir.path().join("l"), hints());
    let context = Context {
        inventory: &inventory,
        log_dir: &logs,
        hints: &hints,
    };
    let registry = ProjectRegistry::with_known_projects();
    for (options, expected, logged) in [
        (&[][..], BuildLimits::default(), ""),
        (
            &["--build-timeout", "7200", "--build-step-timeout", "5400"],
            limits(7200, 5400),
            " build-timeout 2 h build-step-timeout 90 min",
        ),
    ] {
        let args = parse(&[&["-s", "shop", "wp-rocket", "develop"], options].concat());
        let args = args.expect("parses");
        let build = Some(context_recording(&Rc::default()));
        let prepared = block_on(args.prepared(&context, &registry, build));
        let (_job, notes, packager) = prepared.expect("prepared");
        let request = packager.expect("a build").request().clone();
        assert_eq!(request.limits, expected);
        let without = request.limits(BuildLimits::default()).log_line();
        assert_eq!(notes.log, [format!("{without}{logged}")]);
    }
}
