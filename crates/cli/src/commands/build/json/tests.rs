//! Tests of `apvm build --json`: documents of constructed builds, notices,
//! failures, and runs over a scratch repository. `tests/cli_json/build.rs`
//! has the real builds.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::build::plugins::{BackWPupBuilder, ImagifyBuilder};
use apvm_core::container::{Kind, Presence};
use apvm_core::projects::Project;
use apvm_core::{Advisor, Config};

use super::super::{BuildContainerArgs, OriginArgs};
use super::*;
use crate::commands::build::container::Recommend;
use crate::commands::container::ContainerSettings;
use crate::commands::inventory::Recorder;
use crate::commands::json::finish;
use crate::commands::remote::tests::block_on;

/// The commit of the builds here.
const SHA: &str = "3fb4102e5967d1a088916fc8f70e8034765b8455";

/// `apvm build imagify develop`.
fn args() -> BuildArgs {
    BuildArgs {
        source: SourceArgs {
            plugin: "imagify".into(),
            git_ref: "develop".into(),
            version: None,
            variants: None,
            no_cache: false,
            license: None,
            no_license: false,
        },
        output: PathBuf::from("."),
        warm_cache: false,
        timeout: 3600,
        step_timeout: 1800,
        origin: OriginArgs::default(),
        container: BuildContainerArgs::default(),
    }
}

/// A file of `variant` that came from `origin`.
fn artifact(variant: Option<&str>, origin: ArtifactOrigin) -> ProducedArtifact {
    let name = format!("{}.zip", variant.unwrap_or("x"));
    // Not `join`: on Windows it writes `\\`.
    let path = PathBuf::from(format!("/out/{name}"));
    ProducedArtifact::new(variant.map(Into::into), path, name, 7).with_origin(origin)
}

/// `source`, typed as `input`, resolved to [`SHA`].
fn resolved(input: &str, source: RefSource) -> ResolvedRef {
    ResolvedRef {
        input: input.into(),
        source,
        git_ref: "develop".into(),
        commit_sha: Some(SHA.into()),
        fork: None,
    }
}

/// A build of the branch `develop`, with one file built.
fn output() -> BuildOutput {
    BuildOutput {
        result: BuildResult::new(
            vec![artifact(None, ArtifactOrigin::Built)],
            PathBuf::from("/tmp/workspace"),
            "3.20.0".into(),
            Vec::new(),
        ),
        resolved_ref: resolved("develop", RefSource::Branch("develop".into())),
        commit: SHA.into(),
        commit_short: "3fb4102".into(),
        branch: "develop".into(),
        version_override: None,
        local: None,
        from_repo: None,
        license: None,
        container: None,
    }
}

/// The document of `output`, delivered to `/out` by `args`, or cached in
/// `/cache`.
fn document_of(args: &BuildArgs, output: &BuildOutput) -> Value {
    let document = document(args, Path::new("/out"), Path::new("/cache"), output);
    serde_json::to_value(document).expect("serializes")
}

#[test]
fn a_plain_build_has_every_field() {
    assert_eq!(
        document_of(&args(), &output()),
        json!({
            "operation": "build",
            "plugin": "imagify",
            "reference": {"input": "develop", "kind": "branch", "value": "develop",
                          "description": "branch 'develop'", "fork": null},
            "commit": SHA,
            "commit_short": "3fb4102",
            "branch": "develop",
            "version": "3.20.0",
            "version_override": null,
            "variants": [],
            "output_dir": "/out",
            "artifacts": [{"variant": null, "filename": "x.zip", "path": "/out/x.zip",
                           "size": 7, "origin": "built"}],
            "local": null,
            "from_repo": null,
            "license": null,
            "container": null,
        })
    );
}

#[test]
fn a_licensed_build_names_its_license() {
    let mut output = output();
    output.license = Some("reseller".into());
    assert_eq!(document_of(&args(), &output)["license"], "reseller");
}

#[test]
fn a_build_in_a_container_tells_what_is_known_of_it() {
    use apvm_core::container::{Kind, Php};
    let mut output = output();
    for (php, engine, shown) in [
        (
            Some(Php::V7_4),
            Some(Kind::Podman),
            json!({"php": "7.4", "engine": "podman"}),
        ),
        // From the cache
        (None, None, json!({"php": null, "engine": null})),
    ] {
        output.container = Some(ContainerOrigin { php, engine });
        assert_eq!(document_of(&args(), &output)["container"], shown);
    }
}

#[test]
fn a_warm_delivers_to_no_directory() {
    let warm = BuildArgs {
        warm_cache: true,
        ..args()
    };
    let document = document_of(&warm, &output());
    assert_eq!(document["operation"], "warm_cache");
    assert_eq!(document["output_dir"], Value::Null);
}

#[test]
fn a_warm_has_the_path_of_a_file_only_when_the_cache_has_it() {
    let warm = BuildArgs {
        warm_cache: true,
        ..args()
    };
    let dir = TempDir::new().expect("temp dir");
    let cache = dir.path().join("cache");
    std::fs::create_dir(&cache).expect("cache");
    let cached = cache.join("x.zip");
    let elsewhere = dir.path().join("x.zip");
    for file in [&cached, &elsewhere] {
        std::fs::write(file, "x").expect("file");
    }
    for (path, shown) in [
        (&cached, json!(cached.display().to_string())),
        (&elsewhere, Value::Null),
        // The workspace of a build whose temporary directory is the cache.
        (&cache.join("removed/x.zip"), Value::Null),
    ] {
        let mut output = output();
        output.result.artifacts[0].path = path.clone();
        let document = document(&warm, Path::new(""), &cache, &output);
        let document = serde_json::to_value(document).expect("serializes");
        assert_eq!(document["artifacts"][0]["path"], shown, "{path:?}");
        assert_eq!(document["artifacts"][0]["filename"], "x.zip");
    }
}

#[test]
fn each_file_has_its_variant_and_its_origin() {
    let mut output = output();
    output.result.artifacts = vec![
        artifact(Some("free"), ArtifactOrigin::Cache),
        artifact(Some("pro-en"), ArtifactOrigin::Built),
        artifact(Some("pro-de"), ArtifactOrigin::Downloaded),
    ];
    output.result.variants_built = vec!["free".into(), "pro-en".into(), "pro-de".into()];
    let document = document_of(&args(), &output);
    let of = |field: &str| -> Vec<Value> {
        let files = document["artifacts"].as_array().expect("files");
        files.iter().map(|file| file[field].clone()).collect()
    };
    assert_eq!(of("variant"), ["free", "pro-en", "pro-de"]);
    assert_eq!(of("origin"), ["cache", "built", "downloaded"]);
    assert_eq!(document["variants"], json!(["free", "pro-en", "pro-de"]));
}

#[test]
fn each_kind_of_reference_has_its_value_as_text() {
    let text = |text: &str| text.to_string();
    for (input, source, kind, value, description) in [
        (
            "123",
            RefSource::PullRequest(123),
            "pull_request",
            "123",
            "PR #123 (branch: develop)",
        ),
        (
            "tag:latest",
            RefSource::Tag(text("v2")),
            "tag",
            "v2",
            "tag 'v2'",
        ),
        (
            "3fb4102",
            RefSource::Commit(text(SHA)),
            "commit",
            SHA,
            "commit 3fb4102",
        ),
    ] {
        let mut output = output();
        output.resolved_ref = resolved(input, source);
        let document = document_of(&args(), &output);
        assert_eq!(
            document["reference"],
            json!({"input": input, "kind": kind, "value": value, "description": description,
                   "fork": null})
        );
        assert_eq!(document["commit"], SHA, "{kind}");
    }
}

#[test]
fn a_release_has_no_commit() {
    let mut output = output();
    output.resolved_ref = resolved("release:v2.0", RefSource::Release("v2.0".into()));
    output.resolved_ref.commit_sha = None;
    // What the core has there for a release.
    output.commit = "release-v2.0".into();
    output.commit_short = "v2.0".into();
    output.branch = "release/v2.0".into();
    let document = document_of(&args(), &output);
    assert_eq!(document["reference"]["kind"], "release");
    assert_eq!(document["reference"]["value"], "v2.0");
    assert_eq!(document["commit"], Value::Null);
    assert_eq!(document["commit_short"], Value::Null);
    assert_eq!(document["branch"], "release/v2.0");
}

#[test]
fn a_fork_a_rewritten_version_and_another_source_are_told() {
    let mut output = output();
    output.resolved_ref = ResolvedRef {
        git_ref: "me:fix".into(),
        fork: Some(ForkInfo {
            head_repo: None,
            head_label: Some("me:fix".into()),
            trusted_owner: true,
        }),
        ..resolved("pr:7", RefSource::PullRequest(7))
    };
    output.version_override = Some(VersionOverride {
        file: "imagify.php".into(),
        from: "1.0".into(),
        to: "2.0".into(),
        sites: vec!["Version: header".into()],
    });
    output.local = Some(LocalOrigin {
        repo_dir: "/src/imagify".into(),
        uncommitted: true,
    });
    output.from_repo = Some("me/imagify-plugin".into());
    let document = document_of(&args(), &output);
    assert_eq!(
        document["reference"],
        json!({"input": "pr:7", "kind": "pull_request", "value": "7",
               "description": "PR #7 (fork: me:fix)",
               "fork": {"head_repo": null, "head_label": "me:fix", "trusted_owner": true}})
    );
    assert_eq!(
        document["version_override"],
        json!({"file": "imagify.php", "from": "1.0", "to": "2.0", "sites": ["Version: header"]})
    );
    assert_eq!(
        document["local"],
        json!({"repo_dir": "/src/imagify", "uncommitted": true})
    );
    assert_eq!(document["from_repo"], "me/imagify-plugin");
}

#[test]
fn names_and_paths_are_raw_and_the_description_is_escaped() {
    let mut output = output();
    let name = "a\u{1b}[31m\u{202e}b";
    output.resolved_ref = resolved(name, RefSource::Branch(name.into()));
    output.branch = name.into();
    output.result.artifacts[0].filename = name.into();
    output.result.artifacts[0].path = PathBuf::from(format!("/out/{name}"));
    let document = document_of(&args(), &output);
    assert_eq!(document["reference"]["input"], name);
    assert_eq!(document["reference"]["value"], name);
    assert_eq!(document["branch"], name);
    assert_eq!(document["artifacts"][0]["filename"], name);
    assert_eq!(document["artifacts"][0]["path"], format!("/out/{name}"));
    assert_eq!(
        document["reference"]["description"],
        "branch 'a\\u{1b}[31m\\u{202e}b'"
    );
}

#[cfg(unix)]
#[test]
fn a_path_that_is_not_utf_8_is_still_a_document() {
    use std::os::unix::ffi::OsStrExt;
    let bad = Path::new(std::ffi::OsStr::from_bytes(b"/o\xffut"));
    let mut output = output();
    output.result.artifacts[0].path = bad.join("x.zip");
    output.local = Some(LocalOrigin {
        repo_dir: bad.into(),
        uncommitted: false,
    });
    let document = document(&args(), bad, Path::new("/cache"), &output);
    let document = serde_json::to_value(document).expect("serializes");
    assert_eq!(document["output_dir"], "/o\u{fffd}ut");
    assert_eq!(document["artifacts"][0]["path"], "/o\u{fffd}ut/x.zip");
    assert_eq!(document["local"]["repo_dir"], "/o\u{fffd}ut");
}

#[test]
fn temporary_files_have_no_path() {
    let built = Built::new("imagify", &output(), |_| false);
    let built = serde_json::to_value(built).expect("serializes");
    assert_eq!(
        built["artifacts"],
        json!([{"variant": null, "filename": "x.zip", "path": null, "size": 7,
                "origin": "built"}])
    );
}

/// The event of a warning.
fn warning(text: &str) -> BuildEvent {
    BuildEvent::Warning(text.into())
}

/// The event of the branch `develop` resolved.
fn reference() -> BuildEvent {
    BuildEvent::ReferenceResolved {
        resolved: resolved("develop", RefSource::Branch("develop".into())),
    }
}

/// A notice.
fn note(kind: &'static str, message: &str) -> Note {
    Note {
        kind,
        message: message.into(),
    }
}

#[test]
fn notes_are_kept_in_order_and_once_whatever_the_attempts() {
    let told = [
        note("variants_ignored", "x"),
        note("build", "no cache"),
        note("reference", "branch 'develop' @ 3fb4102 (local: /src)"),
        note("build", "late"),
    ];
    for (finished, expected) in [
        (false, told.to_vec()),
        // A finished build has the reference in a field.
        (true, [&told[..2], &told[3..]].concat()),
    ] {
        let notes = BuildNotes::default();
        notes.add("variants_ignored", "x");
        // The attempt that was refused, then the approved one.
        let events = [warning("no cache"), reference(), warning("no cache")];
        for event in events.iter().chain([&warning("late")]) {
            notes.clone().keep(event, " (local: /src)");
        }
        assert_eq!(notes.take(finished), expected);
        assert_eq!(notes.take(finished), [], "taken once");
    }
}

#[test]
fn a_panic_loses_no_note() {
    let notes = BuildNotes::default();
    notes.keep(&warning("before"), "");
    let held = notes.clone();
    let panicked = std::thread::spawn(move || {
        let _list = held.list();
        panic!("while the notes are held");
    });
    assert!(panicked.join().is_err());
    assert!(notes.0.is_poisoned());
    notes.keep(&warning("after"), "");
    let expected = [note("build", "before"), note("build", "after")];
    assert_eq!(notes.take(false), expected);
}

/// [`failed`] of `error`, for `source` of BackWPup: the failure, the hints
/// and what is on stderr.
fn failed_with(source: &SourceArgs, error: Error) -> (Failure, Vec<String>, String) {
    let mut recorder = Recorder::new();
    let failure = recorder.run(None, |console| {
        failed(source, Some(&BackWPupBuilder), error.into(), console)
    });
    let hints = recorder.notices.into_iter().map(|note| {
        assert_eq!(note.kind, HINT);
        note.message
    });
    (failure, hints.collect(), recorder.err)
}

#[test]
fn a_limit_has_its_code_and_says_how_to_raise_it() {
    let hour = 3600;
    for (secs, step, option) in [
        (hour, None, Some("--timeout")),
        (60, Some("npm ci"), Some("--step-timeout")),
        // Nothing longer is accepted.
        (24 * hour, None, None),
    ] {
        let stopped = || Error::BuildTimedOut {
            limit: Duration::from_secs(secs),
            step: step.map(Into::into),
        };
        let (failure, hints, err) = failed_with(&args().source, stopped());
        assert_eq!(failure.code(), "build_timed_out");
        assert_eq!(failure.to_string(), stopped().to_string());
        let advice = option.map(|option| format!("advice: raise the limit with {option} <SECS>"));
        assert_eq!(
            err,
            advice.iter().map(|a| format!("{a}\n")).collect::<String>()
        );
        assert_eq!(hints, advice.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn a_refused_argument_is_told_from_a_broken_build() {
    let source = |version: Option<&str>, variants: Option<&[&str]>| SourceArgs {
        version: version.map(Into::into),
        variants: variants.map(|ids| ids.iter().map(ToString::to_string).collect()),
        ..args().source
    };
    let refusal = |variants: &[&str]| {
        let refused = BackWPupBuilder.validate_variants(variants);
        refused.expect_err("an unknown variant")
    };
    let broken = || Error::Build("Missing required commands: zip".into());
    for (source, error, code) in [
        (
            source(None, Some(&["free", "no"])),
            refusal(&["free", "no"]),
            "invalid_input",
        ),
        (source(Some("a b"), None), broken(), "invalid_input"),
        (
            source(None, Some(&["free", "no"])),
            broken(),
            "build_failed",
        ),
        (
            source(Some("1.0"), Some(&["free"])),
            broken(),
            "build_failed",
        ),
        (source(None, None), broken(), "build_failed"),
        (source(None, None), Error::Git("x".into()), "build_failed"),
        (
            source(None, None),
            Error::RefNotFound("x".into()),
            "invalid_input",
        ),
    ] {
        let message = error.to_string();
        let (failure, hints, err) = failed_with(&source, error);
        assert_eq!(failure.code(), code, "{source:?}: {message}");
        // The sentence of the text output.
        assert_eq!(failure.to_string(), message);
        assert_eq!((hints, err), (Vec::new(), String::new()));
    }
}

#[test]
fn a_plugin_without_variants_refuses_none() {
    let source = SourceArgs {
        variants: Some(vec!["any".into()]),
        ..args().source
    };
    let error = Error::Build("x".into());
    assert!(!is_refused_argument(&source, &ImagifyBuilder, &error));
}

/// Run `git <args>` in `dir`, whatever repository and settings this process
/// was given.
pub(crate) fn git(dir: &Path, args: &[&str]) {
    let settings = [
        "user.name=T",
        "user.email=t@example.test",
        "commit.gpgsign=false",
    ];
    let status = apvm_core::git::command()
        .current_dir(dir)
        .args(settings.iter().flat_map(|setting| ["-c", setting]))
        .args(args)
        .status();
    assert!(status.expect("git runs").success(), "git {args:?}");
}

/// `apvm build wp-rocket develop <dir>/out --variants x --repo <dir>/repo`,
/// and an instance to run it. The repository has no `origin`, so its code is
/// asked about, and is not WP Rocket's, so the core refuses an approved build
/// after the clone: no tool is needed. (Imagify would be refused before the
/// question on Windows.)
fn untrusted(dir: &Path) -> (BuildArgs, Apvm) {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "develop"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let mut args = args();
    args.source.plugin = "wp-rocket".into();
    args.source.variants = Some(vec!["x".into()]);
    args.output = dir.join("out");
    args.origin.repo = Some(repo);
    let apvm = Apvm::new(Config::new(dir.join("cache"))).expect("apvm");
    (args, apvm)
}

/// What `apvm build --json` gives for an [`untrusted`] repository, with or
/// without `--verbose` and its question answered `answer`: what it printed
/// and what was asked.
async fn run_untrusted(answer: Option<bool>, verbose: bool) -> (Recorder, Vec<String>) {
    let silent = |_: &Project, _| Advisor::warn_only();
    run_untrusted_with(
        answer,
        verbose,
        &ContainerSettings::default(),
        || false,
        silent,
    )
    .await
}

/// [`run_untrusted`] with these `containers` settings, `is_inside` telling
/// whether apvm runs in a container and `recommend` what it advises.
async fn run_untrusted_with(
    answer: Option<bool>,
    verbose: bool,
    containers: &ContainerSettings,
    is_inside: fn() -> bool,
    recommend: Recommend,
) -> (Recorder, Vec<String>) {
    let dir = TempDir::new().expect("temp dir");
    let (args, apvm) = untrusted(dir.path());
    let mut questions = Vec::new();
    let mut ask = |question: &str| {
        questions.push(question.to_string());
        Ok(answer)
    };
    let (mut out, mut err) = (String::new(), String::new());
    let mut to_out = |text: &str| out.push_str(text);
    let mut to_err = |text: &str| err.push_str(text);
    let mut console = Console {
        out: &mut to_out,
        err: &mut to_err,
        // The trust question is never the console's.
        ask: &mut |_| panic!("asked on the console"),
        notices: Vec::new(),
    };
    let licenses = dir.path().join("no-licenses.json");
    let setup = BuildSetup {
        licenses: &licenses,
        containers,
        is_inside,
        recommend,
    };
    let answered = reply(&args, &apvm, setup, verbose, false, &mut ask, &mut console).await;
    finish(answered, &mut console).expect_err("nothing is built");
    let notices = console.notices;
    let recorder = Recorder {
        out,
        err,
        asked: Vec::new(),
        notices,
    };
    assert!(!args.output.exists(), "nothing is delivered");
    (recorder, questions)
}

#[tokio::test]
async fn code_that_is_not_approved_is_an_error_with_its_reference() {
    for (answer, message) in [
        (Some(false), "was not approved"),
        (None, "re-run with --trust-fork to build it"),
    ] {
        let (ran, questions) = run_untrusted(answer, false).await;
        let document = ran.document();
        assert_eq!(document["error"]["code"], "not_approved", "{answer:?}");
        let told = document["error"]["message"].as_str().expect("a message");
        assert!(told.contains(message), "{told}");
        assert_eq!(ran.notice_kinds(), ["variants_ignored", "reference"]);
        assert_eq!(questions.len(), 1);
    }
}

/// Recommends a container of a Docker that is ready.
fn ready(_: &Project, _: Option<Kind>) -> Advisor {
    Advisor::knowing(Presence::Usable(Kind::Docker))
}

/// The advice to code of others in the document, whoever could be asked, and
/// once although an approved build runs twice.
#[tokio::test]
async fn code_of_others_is_advised_to_use_a_container_and_the_error_stays_as_it_was() {
    let none = ContainerSettings::default();
    let advice = json!({"kind": "container_advice", "message": SAFER});
    for verbose in [false, true] {
        for answer in [None, Some(false), Some(true)] {
            let (ran, questions) =
                run_untrusted_with(answer, verbose, &none, || false, ready).await;
            let (plain, unadvised) = run_untrusted(answer, verbose).await;
            let (document, before) = (ran.document(), plain.document());
            let case = format!("{answer:?} {verbose}: {document}");
            assert_eq!(document["error"]["code"], before["error"]["code"], "{case}");
            let message = document["error"]["message"].as_str().expect("text");
            assert!(!message.contains("--container"), "{case}");
            assert_eq!(
                ran.notice_kinds(),
                ["variants_ignored", "reference", "container_advice"]
            );
            assert_eq!(document["notices"][2], advice, "{case}");
            // Asked as without it, but for the advice, whose sentences have a
            // line each
            assert_eq!((questions.len(), unadvised.len()), (1, 1));
            let lines = format!(
                "trust this code.\n   {}\n   Commit: ",
                SAFER.replace(". ", ".\n   ")
            );
            assert!(questions[0].contains(&lines), "{case}");
            assert_eq!(
                unadvised[0].lines().count() + 3,
                questions[0].lines().count()
            );
        }
    }
}

/// What [`ready`] advises about code of others.
const SAFER: &str = "Safer: add --container. The scripts then run in a container and cannot read \
    your files, keys or token. They still reach the internet and your network, and the zip still \
    holds this code.";

/// A builder that refuses this platform, as Imagify does Windows, where alone
/// the program itself can give this sample of `container_advice`.
struct Elsewhere;

impl Builder for Elsewhere {
    fn ensure_platform_supported(&self) -> apvm_core::Result<()> {
        Err(Error::PlatformUnsupported {
            project: "elsewhere".into(),
            platform: "here".into(),
            reason: "Build it in a container.".into(),
        })
    }
    fn setup_commands(&self) -> Vec<apvm_core::BuildStep> {
        Vec::new()
    }
    fn build_commands(
        &self,
        _: &apvm_core::BuildContext,
        _: &str,
        _: &[&str],
    ) -> Vec<apvm_core::BuildStep> {
        Vec::new()
    }
    fn artifacts(
        &self,
        _: &apvm_core::BuildContext,
        _: &str,
        _: &[&str],
    ) -> apvm_core::Result<Vec<apvm_core::build::plugins::BuildArtifact>> {
        Ok(Vec::new())
    }
}

#[test]
fn a_platform_that_cannot_build_the_plugin_is_told_how_to_get_a_container() {
    let dir = TempDir::new().expect("temp dir");
    let config = Config::new(dir.path().join("cache"));
    let mut apvm = block_on(async { Apvm::new(config) }).expect("apvm");
    apvm.register_project(Project {
        name: "elsewhere".into(),
        repo_url: "https://example.test/o/elsewhere.git".into(),
        owner: "o".into(),
        repo: "elsewhere".into(),
        default_branch: "develop".into(),
        is_private: false,
        has_releases: false,
        builder: Box::new(Elsewhere),
    });
    let licenses = dir.path().join("no-licenses.json");
    let refusal = "Building 'elsewhere' is not supported on here.\nBuild it in a container.";
    for (no_container, recommend, advice) in [
        (
            false,
            ready as Recommend,
            Some("Add --container (docker is ready)."),
        ),
        (
            false,
            |_, _| Advisor::knowing(Presence::Absent { wanted: None }),
            Some("Install Docker, or Podman 4.0 or later, and add --container."),
        ),
        (true, ready, None),
    ] {
        let mut args = args();
        args.source.plugin = "elsewhere".into();
        args.output = dir.path().join("out");
        args.container.no_container = no_container;
        let setup = BuildSetup {
            licenses: &licenses,
            containers: &ContainerSettings::default(),
            is_inside: || false,
            recommend,
        };
        let mut recorder = Recorder::new();
        let failure = recorder.run(None, |console| {
            let mut ask = |_: &str| -> std::io::Result<Option<bool>> { panic!("asked") };
            let answered = reply(&args, &apvm, setup, false, false, &mut ask, console);
            finish(block_on(answered), console).expect_err("refused")
        });
        let expected = advice.map_or(refusal.to_string(), |it| format!("{refusal}\n{it}"));
        assert_eq!(failure.to_string(), expected, "after the error on stderr");
        let told = recorder
            .notices
            .iter()
            .map(|it| (it.kind, it.message.as_str()));
        let expected = advice.map(|advice| ("container_advice", advice));
        assert_eq!(told.collect::<Vec<_>>(), Vec::from_iter(expected));
        let document = recorder.document();
        assert_eq!(document["error"]["code"], "build_failed");
        assert_eq!(document["error"]["message"], refusal);
    }
}

/// The `container_not_nested` sample of `apvm build`: a run of the program
/// cannot give one, as no test starts it in a container.
#[tokio::test]
async fn a_build_beside_apvm_in_a_container_is_told_once_in_the_document() {
    let mut file = ConfigFile::default();
    file.set(ConfigKey::Container, "true".into());
    let containers = ContainerSettings::of(&file);
    let note = json!({"kind": "container_not_nested",
                      "message": "apvm runs in a container itself, so it builds here"});
    for verbose in [false, true] {
        let (ran, _) = run_untrusted_with(Some(true), verbose, &containers, || true, ready).await;
        let document = ran.document();
        let notices = document["notices"].as_array().expect("notices");
        let told = notices.iter().filter(|notice| **notice == note).count();
        assert_eq!(told, 1, "{document}");
    }
    let none = ContainerSettings::default();
    let (ran, _) = run_untrusted_with(Some(true), false, &none, || true, ready).await;
    assert_eq!(ran.notice_kinds(), ["variants_ignored", "reference"]);
}

#[tokio::test]
async fn an_approved_build_that_fails_tells_its_notices_once() {
    for verbose in [false, true] {
        let (ran, questions) = run_untrusted(Some(true), verbose).await;
        let document = ran.document();
        assert_eq!(document["error"]["code"], "invalid_input", "{document}");
        let refused = document["error"]["message"].as_str().expect("a message");
        assert!(
            refused.contains("is not a wp-rocket repository"),
            "{refused}"
        );
        assert_eq!(ran.notice_kinds(), ["variants_ignored", "reference"]);
        let reference = document["notices"][1]["message"].as_str().expect("text");
        assert!(
            reference.starts_with("branch 'develop' @ ") && reference.contains(" (local: "),
            "{reference}"
        );
        assert_eq!(questions.len(), 1);
    }
}

/// Set (to `1`) only in the child process that
/// [`the_text_output_has_the_reference_once`] re-runs itself in.
const CHILD_ENV: &str = "APVM_TEST_BUILD_TEXT_CHILD";

/// An approved build runs twice, and only the first attempt prints the
/// reference: on stdout, or on stderr with `--verbose`. The text goes to the
/// process's own streams, so the test re-runs itself to read them.
#[tokio::test]
async fn the_text_output_has_the_reference_once() {
    if let Some(verbose) = std::env::var_os(CHILD_ENV) {
        let dir = TempDir::new().expect("temp dir");
        let (args, apvm) = untrusted(dir.path());
        let view = View {
            verbose: verbose == "verbose",
            notes: None,
            all_terminals: false,
        };
        let licenses = dir.path().join("no-licenses.json");
        let mut yes = |_: &str| Ok(Some(true));
        let setup = BuildSetup {
            licenses: &licenses,
            containers: &ContainerSettings::default(),
            is_inside: || false,
            recommend: |_, _| Advisor::warn_only(),
        };
        let ran = args.run(&apvm, setup, &view, &mut yes).await;
        assert!(matches!(ran, Err(BuildFailure::Core(_))), "refused");
        return;
    }
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let name = format!("{module}::the_text_output_has_the_reference_once");
    for mode in ["spinner", "verbose"] {
        let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, mode)
            .output()
            .expect("the test binary runs");
        let text = String::from_utf8_lossy(&out.stdout);
        let errors = String::from_utf8_lossy(&out.stderr);
        // "1 passed": a filter that matches nothing succeeds too.
        let passed = out.status.success() && text.contains("1 passed");
        assert!(passed, "{mode}: {text}\n{errors}");
        let shown = if mode == "verbose" { errors } else { text };
        let told = shown.matches("Reference: branch 'develop' @ ").count();
        assert_eq!(told, 1, "{mode}: {shown}");
    }
}
