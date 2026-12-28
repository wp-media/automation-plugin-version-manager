//! `apvm wp install <PLUGIN> <GIT_REF> --from-repo <OWNER/REPO>`: the
//! request, `Source` line, `Reference:` suffix and run log of a build from
//! another GitHub repository, its early release refusal, and its approval
//! (another owner's repository asks as a fork PR does; a stale approval is
//! refused, never asked again).

use apvm_core::git::GitHubRepo;

use super::*;

/// The other repository in these tests, as typed.
const TYPED: &str = "Someone/imagify-plugin";

/// `--from-repo` [`TYPED`], with `--trust-fork` when `trust`.
fn origin(trust: bool) -> OriginArgs {
    OriginArgs {
        trust_fork: trust,
        from_repo: Some(GitHubRepo::parse(TYPED).expect("valid")),
        ..OriginArgs::default()
    }
}

/// imagify at `git_ref` from [`TYPED`].
fn repo_request(git_ref: &str) -> BuildPackageRequest {
    approved_request(&source("imagify", git_ref, None), &origin(false))
}

#[test]
fn the_request_carries_the_repository_and_logs_it() {
    let request = repo_request("pr:12");
    assert_eq!(request.from_repo, origin(false).from_repo);
    assert_eq!(request.fork_approval, ForkApproval::Deny);
    assert!(
        request
            .log_line()
            .ends_with(" repo 'Someone/imagify-plugin'"),
        "{}",
        request.log_line()
    );
    let trusted = approved_request(&source("imagify", "pr:12", None), &origin(true));
    assert_eq!(trusted.fork_approval, ForkApproval::Any);
    // Without it, a registry build.
    let plain = approved_request(&source("imagify", "pr:12", None), &OriginArgs::default());
    assert_eq!(plain.from_repo, None);
}

#[test]
fn its_source_line_names_the_repository_and_is_never_cached() {
    assert_eq!(
        source_text(&repo_request("develop")),
        "Source   imagify · develop (repo: Someone/imagify-plugin; built after confirmation; \
         not cached)\n\n"
    );
    // `--no-cache` is redundant: the line does not change.
    let mut redundant = repo_request("develop");
    redundant.no_cache = true;
    assert_eq!(
        source_text(&redundant),
        source_text(&repo_request("develop"))
    );
}

#[test]
fn its_reference_line_ends_with_the_typed_repository() {
    assert_eq!(
        reference_suffix(&repo_request("develop")),
        " (repo: Someone/imagify-plugin)"
    );
    let plain = build_request(&source("imagify", "develop", None));
    assert_eq!(reference_suffix(&plain), "");
}

#[test]
fn a_release_is_refused_as_invalid_input_and_other_references_pass() {
    for git_ref in ["release:v2.2.7", "release:latest-stable", "Release:latest"] {
        let failure = refuse_release_from_repo(&repo_request(git_ref)).expect_err(git_ref);
        assert_eq!(failure.code(), "invalid_input", "{git_ref}");
        assert_eq!(failure.exit_code(), 1, "{git_ref}");
        assert!(
            failure.to_string().contains("(Someone/imagify-plugin)"),
            "{git_ref}: {failure}"
        );
    }
    for git_ref in ["pr:12", "12", "develop", "tag:latest", "2.2.7"] {
        assert!(
            refuse_release_from_repo(&repo_request(git_ref)).is_ok(),
            "{git_ref}"
        );
    }
    // A registry build may download a release.
    let registry = build_request(&source("imagify", "release:latest", None));
    assert!(refuse_release_from_repo(&registry).is_ok());
}

/// The core's refusal of `pr:12` of the repository (canonical name) at
/// `commit`.
fn repo_refused(commit: Option<&str>) -> apvm_core::Error {
    apvm_core::Error::SourceRepoNotTrusted {
        repo: "someone/imagify-plugin".into(),
        reference: "pr:12".into(),
        commit: commit.map(str::to_string),
        in_container: false,
    }
}

#[test]
fn another_owners_repository_asks_and_a_yes_builds_that_commit_and_logs_it() {
    let ran = approve_with(
        false,
        Some(true),
        || Err(repo_refused(Some(SHA))),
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
        question.starts_with(
            "⚠  This build uses code from someone/imagify-plugin, not from \
             wp-media/imagify-plugin.\n"
        ),
        "{question}"
    );
    assert!(
        question.ends_with("Commit: c45bc8f\nBuild it? [y/N] "),
        "{question}"
    );
    assert_eq!(ran.notes, ["build approved: commit c45bc8f"]);
}

#[test]
fn another_owners_repository_is_refused_when_declined_or_unaskable_and_built_under_trust_fork() {
    let ran = approve_with(
        false,
        Some(false),
        || Err(repo_refused(Some(SHA))),
        || Ok("built"),
    );
    let message = not_approved(ran.result);
    assert!(message.contains("--trust-fork"), "{message}");
    assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    // No terminal (or `-y` alone): refused, naming --trust-fork.
    let ran = approve_with(false, None, || Err(repo_refused(Some(SHA))), || Ok("built"));
    let message = not_approved(ran.result);
    assert!(message.contains("--trust-fork"), "{message}");
    assert!(message.contains("someone/imagify-plugin"), "{message}");
    assert!(ran.notes.is_empty());
    // --trust-fork: built under Any, never asked.
    let ran = approve_with(true, None, || Err(repo_refused(Some(SHA))), || Ok("built"));
    assert_eq!(ran.result.expect("trusted"), "built");
    assert_eq!(ran.attempts, [(ForkApproval::Any, true)]);
    assert!(ran.questions.is_empty());
}

#[test]
fn an_unknown_commit_or_a_stale_approval_is_not_approved_and_never_asked() {
    let ran = approve_with(
        false,
        Some(true),
        || Err(repo_refused(None)),
        || Ok("built"),
    );
    let message = not_approved(ran.result);
    assert!(message.contains("has no known commit"), "{message}");
    assert!(ran.questions.is_empty());
    let stale = || {
        Err(apvm_core::Error::SourceRepoApprovalStale {
            repo: "someone/imagify-plugin".into(),
            approved: SHA.into(),
            current: None,
        })
    };
    let ran = approve_with(false, Some(true), stale, || Ok("built"));
    let message = not_approved(ran.result);
    assert!(
        message.contains("changed since you approved it"),
        "{message}"
    );
    assert!(ran.questions.is_empty());
}

#[test]
fn a_repository_that_is_not_found_or_invalid_is_invalid_input_never_asked() {
    let errors: [fn() -> apvm_core::Result<&'static str>; 2] = [
        || Err(apvm_core::Error::SourceRepoNotFound { repo: TYPED.into() }),
        || Err(apvm_core::Error::InvalidSourceRepo("not imagify".into())),
    ];
    for under_deny in errors {
        let ran = approve_with(false, Some(true), under_deny, || Ok("never"));
        let failure = ran.result.expect_err("refused");
        assert_eq!(failure.code(), "invalid_input");
        assert!(ran.questions.is_empty());
        assert_eq!(ran.attempts, [(ForkApproval::Deny, true)]);
    }
}
