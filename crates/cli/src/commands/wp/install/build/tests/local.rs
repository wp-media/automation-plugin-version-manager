//! `apvm wp install <PLUGIN> <GIT_REF> --repo <DIR> [--uncommitted]`: the
//! request, `Source` line and run log of a local build, and its approval
//! (an untrusted clone asks as a fork PR does; a ref that is not HEAD
//! with `--uncommitted` is the user's mistake, never asked about).

use std::path::PathBuf;

use super::*;

/// The clone's root in these tests.
const ROOT: &str = "/src/imagify";

/// imagify at `develop` from [`ROOT`], with `uncommitted`.
fn local_request(uncommitted: bool) -> BuildPackageRequest {
    build_request(&source("imagify", "develop", None))
        .local(Some(LocalSource::new(ROOT).uncommitted(uncommitted)))
}

#[test]
fn a_local_source_line_names_the_clone_and_is_never_cached() {
    assert_eq!(
        source_text(&local_request(false)),
        "Source   imagify · develop (local: /src/imagify; built after confirmation; not cached)\n\n"
    );
    assert_eq!(
        source_text(&local_request(true)),
        "Source   imagify · develop (local: /src/imagify, + uncommitted changes; built after \
         confirmation; not cached)\n\n"
    );
    // `--no-cache` is redundant: the line does not change.
    let mut redundant = local_request(false);
    redundant.no_cache = true;
    assert_eq!(source_text(&redundant), source_text(&local_request(false)));
}

#[test]
fn the_clones_path_is_escaped_in_the_source_line() {
    let request = build_request(&source("imagify", "HEAD", None))
        .local(Some(LocalSource::new("/src/a\n\u{1b}[2J\u{202e}")));
    let text = source_text(&request);
    assert!(
        text.contains("(local: /src/a\\u{a}\\u{1b}[2J\\u{202e}; built"),
        "{text:?}"
    );
    assert!(
        !text
            .trim_end_matches('\n')
            .contains(['\n', '\u{1b}', '\u{202e}'])
    );
}

#[test]
fn the_packager_builds_logs_and_shows_the_one_clone_it_was_given() {
    let context = BuildContext {
        connect: Box::new(|| Box::pin(async { Err(Failure::Usage("no apvm in tests".into())) })),
        verbose: false,
    };
    let source = source("imagify", "HEAD", None);
    let local = LocalSource::new(ROOT).uncommitted(true);
    let packager = ApvmPackager::new(context, &source, &OriginArgs::default(), false)
        .local(Some(local.clone()));
    let request = packager.request();
    assert_eq!(request.local.as_ref(), Some(&local));
    assert_eq!(request.fork_approval, ForkApproval::Deny);
    assert!(
        request
            .log_line()
            .ends_with(" local '/src/imagify' +uncommitted"),
        "{}",
        request.log_line()
    );
    // `None` keeps a registry build.
    let context = BuildContext {
        connect: Box::new(|| Box::pin(async { Err(Failure::Usage("no apvm in tests".into())) })),
        verbose: false,
    };
    let packager = ApvmPackager::new(context, &source, &OriginArgs::default(), false).local(None);
    assert_eq!(packager.request().local, None);
}

/// The core's refusal of the clone at [`ROOT`], whose `origin` is
/// another owner's, at [`SHA`].
fn clone_refused() -> apvm_core::Error {
    apvm_core::Error::LocalRepoNotTrusted {
        path: PathBuf::from(ROOT),
        origin: Some("https://github.com/someone/imagify-plugin.git".into()),
        reason: Box::new(apvm_core::git::UntrustedReason::ForeignOrigin {
            url: "https://github.com/someone/imagify-plugin.git".into(),
        }),
        commit: SHA.into(),
    }
}

#[test]
fn an_untrusted_clone_asks_and_a_yes_builds_that_commit_and_logs_it() {
    let ran = approve_with(false, Some(true), || Err(clone_refused()), || Ok("built"));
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
    assert!(question.contains(ROOT), "{question}");
    assert!(
        question.ends_with("Commit: c45bc8f\nBuild it? [y/N] "),
        "{question}"
    );
    assert_eq!(ran.notes, ["build approved: commit c45bc8f"]);
}

#[test]
fn an_untrusted_clone_is_refused_when_declined_or_unaskable_and_built_under_trust_fork() {
    let ran = approve_with(false, Some(false), || Err(clone_refused()), || Ok("built"));
    assert_eq!(
        not_approved(ran.result),
        "Local repository '/src/imagify' was not approved; nothing was built"
    );
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    // No terminal: refused, naming --trust-fork.
    let ran = approve_with(false, None, || Err(clone_refused()), || Ok("built"));
    let message = not_approved(ran.result);
    assert!(message.contains("--trust-fork"), "{message}");
    assert!(message.contains(ROOT), "{message}");
    assert!(ran.notes.is_empty());
    // --trust-fork: built under Any, never asked.
    let ran = approve_with(true, None, || Err(clone_refused()), || Ok("built"));
    assert_eq!(ran.result.expect("trusted"), "built");
    assert_eq!(ran.attempts, [(ForkApproval::Any, true)]);
    assert!(ran.questions.is_empty());
}

#[test]
fn uncommitted_on_a_ref_that_is_not_head_is_invalid_input_never_asked() {
    let not_head = || {
        Err(apvm_core::Error::LocalRepo {
            path: PathBuf::from(ROOT),
            reason: "is not at HEAD: --uncommitted needs <GIT_REF> to be HEAD's commit".into(),
        })
    };
    let ran = approve_with(false, Some(true), not_head, || Ok("never"));
    let failure = ran.result.expect_err("refused");
    assert_eq!(failure.code(), "invalid_input");
    assert_eq!(failure.exit_code(), 1);
    assert!(ran.questions.is_empty());
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
}

#[test]
fn the_reference_line_names_the_clone_in_spinner_and_verbose_modes() {
    assert_eq!(
        reference_suffix(&local_request(false)),
        " (local: /src/imagify)"
    );
    assert_eq!(
        reference_suffix(&local_request(true)),
        " (local: /src/imagify, + uncommitted changes)"
    );
    // A registry build adds nothing.
    let registry = build_request(&source("imagify", "develop", None));
    assert_eq!(reference_suffix(&registry), "");
    // The spinner's line, as `attempt` prints it.
    let suffix = reference_suffix(&local_request(true));
    assert_eq!(
        spinner_reference("branch 'develop' @ c45bc8f", &suffix),
        "  Reference: branch 'develop' @ c45bc8f (local: /src/imagify, + uncommitted changes)"
    );
    // The path is escaped.
    let hostile = build_request(&source("imagify", "HEAD", None))
        .local(Some(LocalSource::new("/src/a\n\u{1b}[2J")));
    assert_eq!(
        reference_suffix(&hostile),
        " (local: /src/a\\u{a}\\u{1b}[2J)"
    );
}
