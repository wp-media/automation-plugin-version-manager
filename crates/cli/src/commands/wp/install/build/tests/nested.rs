//! `apvm wp install` where apvm runs in a container itself and containers are
//! the default. No test starts the program in a container, so this is the
//! sample of the notice `container_not_nested`: a whole run with `--json`, but
//! for the sites and for the look at this machine.

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::Config;
use apvm_core::git::RefSource;
use serde_json::json;

use super::*;
use crate::commands::build::json::tests::git;
use crate::commands::inventory::print_json_failure;
use crate::commands::wp::install::tests::parse;

/// The notice.
fn notice() -> Value {
    json!({"kind": "container_not_nested",
           "message": "apvm runs in a container itself, so it builds here"})
}

/// A context in a container, `container` being `true` in the config file. Its
/// instance has its cache in `dir`.
fn inside(dir: &Path, verbose: bool) -> BuildContext {
    let cache = dir.join("cache");
    BuildContext {
        containers: Box::new(|| {
            let mut file = ConfigFile::default();
            file.set(ConfigKey::Container, "true".into());
            Ok(ContainerSettings::of(&file))
        }),
        is_inside: || true,
        connect: Box::new(move || {
            let apvm = Apvm::new(Config::new(cache.clone()));
            Box::pin(async { Ok(apvm?) })
        }),
        verbose,
        ..context()
    }
}

/// A repository in `dir` that is approved, but not WP Rocket's: it is refused
/// once its reference is resolved, before any tool is needed.
fn other_repository(dir: &Path) -> String {
    let repo = dir.join("repo");
    std::fs::create_dir(&repo).expect("repo");
    git(&repo, &["init", "-q", "-b", "develop"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "one"]);
    repo.to_str().expect("UTF-8 temp path").to_string()
}

/// The document and the run log of `install -s shop wp-rocket develop <more>
/// --json` in a container.
fn run(verbose: bool, more: &[&str]) -> (Value, String) {
    let dir = TempDir::new().expect("dir");
    let repo = other_repository(dir.path());
    let args = ["-s", "shop", "wp-rocket", "develop", "--json", "-y"];
    let origin = ["--repo", &repo, "--trust-fork"];
    let args = parse(&[&args[..], &origin, more].concat()).expect("parses");
    let fixture = Fixture::new();
    let context = fixture.context();
    let registry = ProjectRegistry::with_known_projects();
    let prepared = args.prepared(&context, &registry, Some(inside(dir.path(), verbose)));
    let (job, notes, packager) = block_on(prepared).expect("prepared");
    let sites = FakeSites {
        plan: plan_of(job.request.clone(), &[site("shop", &[])]),
        calls: Calls::default(),
        dropped: Rc::default(),
    };
    let mut console = Recorder::new();
    console.run(None, |console| {
        let engine = |_| BuildEngine::new(sites, packager);
        let ran = run_with(job, &notes, &context, console, &NullReporter, engine);
        let ran = block_on(ran);
        print_json_failure(&ran, true, console);
    });
    let mut logs = std::fs::read_dir(&fixture.logs).expect("logs");
    let log = logs.next().expect("a log").expect("its entry").path();
    let log = std::fs::read_to_string(log).expect("the log");
    (console.document(), log)
}

#[test]
fn the_document_says_once_that_it_builds_there_and_not_before_there_is_a_build() {
    for verbose in [false, true] {
        let (document, log) = run(verbose, &[]);
        let message = document["error"]["message"].as_str().expect("an error");
        assert!(
            message.contains("is not a wp-rocket repository"),
            "{message}"
        );
        let notices = document["notices"].as_array().expect("notices");
        let told = notices.iter().filter(|it| **it == notice()).count();
        assert_eq!(told, 1, "{document}");
        assert!(!log.contains(" container "), "{log}");
    }
    let (planned, log) = run(false, &["--dry-run"]);
    assert_eq!(planned["source"]["container"], "no");
    assert_eq!(planned.get("notices"), None, "{planned}");
    assert!(!log.contains(" container "), "{log}");
}

/// What the packager of a run in a container shows of `event`, events and lines
/// apart, and what it keeps.
fn told(show_reference: bool, event: &BuildEvent) -> (usize, Vec<String>, Vec<&'static str>) {
    let source = source("wp-rocket", "develop", None);
    let placed = Placed {
        request: None,
        is_nested: true,
    };
    let packager = ApvmPackager::new(context(), &source, &OriginArgs::default(), false);
    let packager = packager.placed(at(placed));
    let (events, lines) = (Cell::new(0), RefCell::new(Vec::new()));
    packager.events(show_reference).tell(
        event,
        &|_, _| events.set(events.get() + 1),
        &|advice| panic!("not about the system: {advice:?}"),
        &|line| lines.borrow_mut().push(line.to_string()),
    );
    let kept = packager.record(None).notices;
    let kept = kept.iter().map(|note| note.kind).collect();
    (events.get(), lines.into_inner(), kept)
}

#[test]
fn an_attempt_tells_of_the_container_with_the_reference_and_only_the_first_one() {
    let line = "Note: apvm runs in a container itself, so it builds here";
    let expected = (
        1,
        vec![line.to_string()],
        vec!["reference", "container_not_nested"],
    );
    assert_eq!(told(true, &resolved()), expected);
    assert_eq!(told(false, &resolved()), (0, vec![], vec![]));
    let mut release = resolved();
    if let BuildEvent::ReferenceResolved { resolved } = &mut release {
        resolved.source = RefSource::Release("v1".into());
    }
    assert_eq!(told(true, &release), (1, vec![], vec!["reference"]));
}
