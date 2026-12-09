//! `apvm wp install <PLUGIN> <GIT_REF> --from-repo <OWNER/REPO>`: clap's
//! rules (needs `<PLUGIN>`, conflicts with `--repo`, strict `OWNER/REPO`),
//! its help, and a release reference refused as `invalid_input` before
//! the inventory, a site or apvm's instance is touched (`--dry-run` and
//! `--json` included).

use std::cell::Cell;
use std::rc::Rc;

use clap::CommandFactory;

use super::*;
use crate::commands::wp::install::build::BuildContext;

#[test]
fn from_repo_parses_with_a_build_and_keeps_the_name_as_typed() {
    let args = parse(&[
        "-s",
        "shop",
        "imagify",
        "pr:12",
        "--from-repo",
        "Someone/imagify-plugin.git",
        "--trust-fork",
    ])
    .expect("parses");
    let repo = args.origin.from_repo.as_ref().expect("a repository");
    assert_eq!(repo.full_name(), "Someone/imagify-plugin");
    assert!(args.origin.trust_fork);
    let args = parse(&["-s", "shop", "imagify", "pr:12"]).expect("parses");
    assert_eq!(args.origin.from_repo, None);
}

#[test]
fn clap_ties_from_repo_to_a_build_and_refuses_it_with_repo() {
    for args in [
        &["-s", "shop", "--zip", "a.zip", "--from-repo", "o/r"][..],
        &["-s", "shop", "--from-repo", "o/r"],
    ] {
        let error = parse(args).expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{args:?}");
        assert!(error.to_string().contains("<PLUGIN>"), "{args:?}: {error}");
    }
    let error = parse(&[
        "-s",
        "shop",
        "imagify",
        "HEAD",
        "--from-repo",
        "o/r",
        "--repo",
        ".",
    ])
    .expect_err("refused");
    assert_eq!(error.kind(), ErrorKind::ArgumentConflict, "{error}");
}

#[test]
fn clap_refuses_anything_but_owner_slash_repo() {
    for value in [
        "https://github.com/o/r",
        "git@github.com:o/r",
        "o",
        "o/r/x",
        "-o/r",
        "o/..",
        "",
        "o/r\n",
    ] {
        // `=`: a value starting with `-` is the value, not another flag.
        let flag = format!("--from-repo={value}");
        let error = parse(&["-s", "shop", "imagify", "HEAD", &flag]).expect_err(value);
        assert_eq!(
            error.kind(),
            ErrorKind::ValueValidation,
            "{value:?}: {error}"
        );
        assert!(
            error.to_string().contains("Invalid repository"),
            "{value:?}: {error}"
        );
    }
}

#[test]
fn from_repos_help_in_install_names_plugin_and_the_release_refusal() {
    let help = Cli::command().render_long_help().to_string();
    let at = help.find("--from-repo <OWNER/REPO>").expect("listed");
    let text = &help[at..];
    let entry = &text[..text.find("\n\n  -").unwrap_or(text.len())];
    assert!(entry.contains("With <PLUGIN>"), "{entry}");
    assert!(entry.contains("never cached"), "{entry}");
    assert!(entry.contains("before any site is reached"), "{entry}");
    assert!(!entry.contains("--warm-cache"), "{entry}");
}

/// A build context whose instance is never made: `made` records a try.
fn context_recording(made: &Rc<Cell<bool>>) -> BuildContext {
    let made = Rc::clone(made);
    BuildContext {
        connect: Box::new(move || {
            made.set(true);
            Box::pin(async { Err(Failure::Usage("no apvm in tests".into())) })
        }),
        verbose: false,
    }
}

#[test]
fn a_release_is_refused_before_anything_is_reached() {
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
    for git_ref in ["release:v2.2.7", "release:latest"] {
        for extra in [&[][..], &["--dry-run"], &["--json"]] {
            let mut argv = vec!["-s", "shop", "imagify", git_ref, "--from-repo", "o/r"];
            argv.extend_from_slice(extra);
            let args = parse(&argv).expect("parses");
            let made = Rc::new(Cell::new(false));
            let control = dir.path().join("control");
            let result = block_on(args.execute(&context, &control, Some(context_recording(&made))));
            let failure = result.expect_err("refused");
            assert!(
                matches!(failure, Failure::Usage(_)),
                "{extra:?}: {failure:?}"
            );
            assert_eq!(failure.code(), "invalid_input", "{extra:?}");
            assert_eq!(failure.exit_code(), 1, "{extra:?}");
            assert!(failure.to_string().contains("is a release"), "{failure}");
            assert!(!made.get(), "{extra:?}: apvm's instance was made");
            assert!(!logs.exists(), "{extra:?}: a run log was started");
            assert!(!control.exists(), "{extra:?}: a connection was prepared");
        }
    }
}

#[test]
fn the_repository_goes_to_the_build_and_the_run_log() {
    let args = parse(&[
        "-s",
        "shop",
        "imagify",
        "pr:12",
        "--from-repo",
        "Someone/imagify-plugin",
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
    assert!(!made.get(), "planning makes no apvm instance");
    let request = packager.expect("a build").request().clone();
    assert_eq!(
        request.from_repo.as_ref().map(|repo| repo.full_name()),
        Some("Someone/imagify-plugin".to_string())
    );
    assert_eq!(request.local, None);
    assert_eq!(notes.log, [request.log_line()]);
    assert!(
        notes.log[0].ends_with(" repo 'Someone/imagify-plugin'"),
        "{}",
        notes.log[0]
    );
}
