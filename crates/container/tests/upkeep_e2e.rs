//! Telling and removing what apvm keeps, with a real engine, beside images,
//! containers, tags and a volume of the user's. Ignored: it runs in CI and in
//! the lab, never with the engine of a development machine, as it removes
//! apvm's images:
//!
//! ```text
//! APVM_E2E_CONTAINER=docker cargo test -p apvm-container --test upkeep_e2e -- --ignored --nocapture
//! ```
//!
//! apvm's images are stand-ins: two downloads of one image from Docker Hub in all.

use std::collections::BTreeSet;

use apvm_container::upkeep::{Cleaned, Purpose, Status, Thing, clean, status};
use apvm_container::{Engine, Kind, Php};

/// One test at a time: they look at all that the engine has.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The tag the user gives an image that is also one of apvm's pinned ones.
const USERS_TAG: &str = "localhost/users-php:1";

/// The user's image built `FROM` one of apvm's.
const USERS_IMAGE: &str = "localhost/users-tools:1";

/// Runs an engine command that must succeed.
///
/// # Returns
///
/// Its stdout.
async fn run(engine: &Engine, args: &[&str]) -> String {
    let output = apvm_process::output(engine.command().args(args)).await;
    let output = output.expect("the engine's program");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {said}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// The name of an image of apvm's.
fn name(tag: &str) -> String {
    format!("localhost/apvm-build:{tag}")
}

/// Makes an image of a container that changed one file.
///
/// # Arguments
///
/// * `from` - The image to start from
/// * `to` - The new image's name
/// * `label` - Whether it gets apvm's label itself
async fn image(engine: &Engine, from: &str, to: &str, label: bool) {
    let container = run(
        engine,
        &["run", "-d", from, "sh", "-c", "date >/made; echo $$"],
    )
    .await;
    run(engine, &["wait", &container]).await;
    let mut commit = vec!["commit"];
    if label {
        commit.extend(["--change", "LABEL dev.apvm.image=0123"]);
    }
    commit.extend([container.as_str(), to]);
    run(engine, &commit).await;
    run(engine, &["rm", "-v", &container]).await;
}

/// A base and an image with PHP on it, as another version of apvm made them.
async fn pair(engine: &Engine, from: &str, hash: &str) {
    let base = name(&format!("{hash}-base"));
    image(engine, from, &base, true).await;
    image(engine, &base, &name(&format!("{hash}-php7.4")), true).await;
}

/// All images, containers and volumes, each with its id.
async fn all(engine: &Engine) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    let format = "{{.Repository}}:{{.Tag}} {{.ID}}";
    for list in [
        &["image", "ls", "-a", "--format", format][..],
        &["ps", "-a", "--format", "{{.Names}} {{.ID}} {{.State}}"],
        &["volume", "ls", "-q"],
    ] {
        all.extend(run(engine, list).await.lines().map(str::to_string));
    }
    all
}

/// [`all`] without images that have no name. Docker keeps one of apvm's like
/// that while an image of the user's stands on it: that takes no space of its
/// own, only `-a` shows it, and it goes with the user's.
async fn all_named(engine: &Engine) -> BTreeSet<String> {
    let mut all = all(engine).await;
    all.retain(|line| !line.starts_with("<none>"));
    all
}

/// The names of the images in a status.
fn names(status: &Status) -> BTreeSet<&str> {
    status
        .images
        .iter()
        .map(|image| image.name.as_str())
        .collect()
}

/// What stayed, as `name reason`.
fn kept(cleaned: &Cleaned) -> BTreeSet<String> {
    let kept = cleaned.kept.iter();
    kept.map(|kept| format!("{} {}", kept.name, kept.why.name()))
        .collect()
}

/// What went, or would go.
fn went(cleaned: &Cleaned) -> BTreeSet<String> {
    let went = cleaned.images.iter();
    went.map(|image| image.name.clone()).collect()
}

/// The engine to test with; `None` without `APVM_E2E_CONTAINER`.
async fn engine() -> Option<Engine> {
    let wanted = std::env::var("APVM_E2E_CONTAINER").ok()?;
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == wanted);
    let kind = kind.expect("APVM_E2E_CONTAINER is docker or podman");
    Some(Engine::find(Some(kind), &[]).await.expect("an engine"))
}

/// Leaves nothing of apvm's, whatever tests ran before: `clean` rightly keeps
/// what an apvm may just be making, and on Podman two makers at once can leave
/// an image without a name.
async fn start_over(engine: &Engine) {
    let kind = Some(engine.kind());
    let mut kept = clean(kind, &[], false).await.expect("a clean-up").kept;
    // Containers first, then the images, a base after those on it
    kept.sort_by_key(|kept| (kept.kind != Thing::Container, kept.name.ends_with("-base")));
    for kept in kept {
        let remove: &[&str] = match kept.kind {
            Thing::Container => &["rm", "-f", "-v"],
            Thing::Image => &["image", "rm"],
            Thing::Volume => &["volume", "rm"],
        };
        run(engine, &[remove, &[kept.name.as_str()]].concat()).await;
    }
    let rest = clean(kind, &[], true).await.expect("a plan");
    assert!(rest.images.is_empty() && rest.kept.is_empty(), "{rest:?}");
}

#[tokio::test]
#[ignore = "needs a real engine"]
async fn only_what_is_apvms_and_free_goes() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let kind = Some(engine.kind());
    start_over(&engine).await;
    let empty = all(&engine).await;

    // A download that a killed making left: seen until the user gives it a tag
    let php = format!("docker.io/library/php@{}", Php::V7_4.digest());
    run(&engine, &["pull", "-q", &php]).await;
    let found = status(kind, &[]).await;
    println!("{found:#?}");
    assert_eq!(names(&found), BTreeSet::from([php.as_str()]));
    assert_eq!(found.images[0].purpose, Purpose::Download);
    assert!(found.images[0].created.is_some());
    let size = found.images[0].bytes;
    let dry = clean(kind, &[], true).await.expect("a plan");
    assert_eq!(went(&dry), BTreeSet::from([php.clone()]));
    run(&engine, &["tag", &php, USERS_TAG]).await;
    assert_eq!(names(&status(kind, &[]).await), BTreeSet::new());

    // The user's: a container that runs, one that ended, a volume, and an
    // image on one of apvm's
    pair(&engine, &php, "aaaaaaaaaaaa").await;
    image(&engine, &name("aaaaaaaaaaaa-php7.4"), USERS_IMAGE, false).await;
    run(&engine, &["volume", "create", "users-data"]).await;
    let web = ["run", "-d", "--name", "users-web", "-v", "users-data:/data"];
    let sleep = ["sh", "-c", "sleep 600"];
    run(&engine, &[&web[..], &[USERS_TAG], &sleep].concat()).await;
    run(&engine, &["run", "--name", "users-old", USERS_TAG, "true"]).await;
    let apvms: BTreeSet<_> = [name("aaaaaaaaaaaa-base"), name("aaaaaaaaaaaa-php7.4")].into();
    let is_users = |line: &String| !apvms.iter().any(|name| line.starts_with(name.as_str()));
    let users: BTreeSet<String> = all_named(&engine)
        .await
        .into_iter()
        .filter(is_users)
        .collect();

    // In use by an apvm that runs, and by a container of the user's that
    // ended; one that is left over; a base that may just get its PHP
    for hash in ["bbbbbbbbbbbb", "cccccccccccc", "dddddddddddd"] {
        pair(&engine, &php, hash).await;
    }
    image(&engine, &php, &name("eeeeeeeeeeee-base"), true).await;
    let ours = ["--label", "dev.apvm.container=1", "--name"];
    let build = [&["run", "-d"][..], &ours, &["apvm-build-1-00000001"]].concat();
    run(
        &engine,
        &[&build[..], &[&name("bbbbbbbbbbbb-php7.4")], &sleep].concat(),
    )
    .await;
    let left = [
        &["run"][..],
        &ours,
        &["apvm-build-2-00000002", "-v", "/work"],
    ]
    .concat();
    run(
        &engine,
        &[&left[..], &[&name("dddddddddddd-php7.4"), "true"]].concat(),
    )
    .await;
    run(
        &engine,
        &[
            "run",
            "--name",
            "users-php",
            &name("cccccccccccc-php7.4"),
            "true",
        ],
    )
    .await;

    // What a Docker that was stopped leaves; one that is just being made; Podman
    // has none
    let now = std::time::UNIX_EPOCH.elapsed().expect("a clock").as_secs();
    let new = format!("dev.apvm.volume={now}");
    let [old, young] = ["0a1b", "0c1d"].map(|digits| digits.repeat(16));
    for (label, name) in [("dev.apvm.volume=5", &old), (new.as_str(), &young)] {
        run(&engine, &["volume", "create", "--label", label, name]).await;
    }
    let lost = usize::from(kind == Some(Kind::Docker));

    let found = status(kind, &[]).await;
    println!("{found:#?}");
    assert_eq!(found.images.len(), 9);
    assert_eq!(found.leftover_volumes, lost);
    assert_eq!(found.leftover_containers, 1);
    // Without the ground they stand on: a file and what the engine adds
    let on_top = found
        .images
        .iter()
        .filter(|it| matches!(it.purpose, Purpose::Php(_)));
    for image in on_top {
        assert!(image.bytes < size / 10, "{image:?}");
    }

    let before = all(&engine).await;
    let dry = clean(kind, &[], true).await.expect("a plan");
    assert_eq!(all(&engine).await, before);
    let done = clean(kind, &[], false).await.expect("a result");
    println!("{done:#?}");
    assert_eq!((went(&done), kept(&done)), (went(&dry), kept(&dry)));
    let volumes: Vec<&str> = [old.as_str()].into_iter().take(lost).collect();
    for cleaned in [&dry, &done] {
        assert_eq!(cleaned.containers, ["apvm-build-2-00000002"]);
        assert_eq!(cleaned.volumes, volumes);
        // The user's image stands on both
        let shared = cleaned.images.iter().filter(|image| image.shared);
        let shared: BTreeSet<String> = shared.map(|image| image.name.clone()).collect();
        assert_eq!(shared, apvms);
    }
    if lost == 0 {
        run(&engine, &["volume", "rm", &old]).await;
    }
    run(&engine, &["volume", "rm", &young]).await;
    let expected = ["aaaaaaaaaaaa", "dddddddddddd"]
        .into_iter()
        .flat_map(|hash| ["base", "php7.4"].map(|end| name(&format!("{hash}-{end}"))));
    assert_eq!(went(&done), expected.collect());
    let expected = [
        "apvm-build-1-00000001 running".to_string(),
        name("bbbbbbbbbbbb-base needed"),
        name("bbbbbbbbbbbb-php7.4 in_use"),
        name("cccccccccccc-base needed"),
        name("cccccccccccc-php7.4 in_use"),
        name("eeeeeeeeeeee-base young"),
    ];
    assert_eq!(kept(&done), expected.into());
    let after = all(&engine).await;
    let missing: Vec<_> = users.difference(&after).collect();
    assert!(missing.is_empty(), "{missing:?}");
    run(&engine, &["run", "--rm", USERS_IMAGE, "cat", "/made"]).await;

    // Once nobody uses them they go too, and the user's are all that is left
    run(
        &engine,
        &["rm", "-f", "-v", "apvm-build-1-00000001", "users-php"],
    )
    .await;
    let done = clean(kind, &[], false).await.expect("a result");
    assert_eq!(
        kept(&done),
        BTreeSet::from([name("eeeeeeeeeeee-base young")])
    );
    run(&engine, &["image", "rm", &name("eeeeeeeeeeee-base")]).await;
    assert_eq!(all_named(&engine).await, users);

    run(&engine, &["rm", "-f", "users-web", "users-old"]).await;
    run(&engine, &["volume", "rm", "users-data"]).await;
    run(&engine, &["image", "rm", USERS_IMAGE]).await;
    run(&engine, &["image", "rm", USERS_TAG]).await;
    clean(kind, &[], false).await.expect("the download goes");
    assert_eq!(all(&engine).await, empty);
}

/// `docker commit` of a container of apvm's that runs: the copy, and what the
/// user starts of it, have apvm's labels.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn what_the_user_copies_from_a_container_of_apvms_stays() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let kind = Some(engine.kind());
    start_over(&engine).await;
    let empty = all(&engine).await;
    let php = format!("docker.io/library/php@{}", Php::V7_4.digest());
    run(&engine, &["pull", "-q", &php]).await;
    pair(&engine, &php, "aaaaaaaaaaaa").await;
    let apvms = name("aaaaaaaaaaaa-php7.4");
    let build = "apvm-build-1-00000001";
    let label = ["--label", "dev.apvm.container=1"];
    let start = ["run", "-d", "--name", build];
    let sleep = [&apvms, "sh", "-c", "sleep 600"];
    run(&engine, &[&start[..], &label, &sleep].concat()).await;
    // One with a name, and one without
    run(&engine, &["commit", build, "users-copy:1"]).await;
    let nameless = run(&engine, &["commit", "-c", "LABEL its=users", build]).await;
    run(&engine, &["rm", "-f", "-v", build]).await;
    let write = "echo precious >/data/notes";
    let theirs = ["run", "--name", "users-debugging", "-v", "/data"];
    let theirs = [&theirs[..], &["users-copy:1", "sh", "-c", write]].concat();
    run(&engine, &theirs).await;
    let labels = "{{index .Config.Labels \"dev.apvm.container\"}}";
    let inspect = ["inspect", "--format", labels, "users-debugging"];
    assert_eq!(run(&engine, &inspect).await, "1", "the danger is real");

    let done = clean(kind, &[], false).await.expect("a result");
    println!("{done:#?}");
    // The copy without a name is not taken for one of apvm's, which would only
    // stay while it is young
    let mut kept = done.kept.iter();
    assert!(!kept.any(|kept| kept.name.starts_with("sha256:")));
    assert!(done.containers.is_empty() && done.volumes.is_empty());
    assert!(
        done.images
            .iter()
            .all(|image| { image.shared || matches!(image.purpose, Purpose::Download) })
    );
    let notes = ["cp", "users-debugging:/data/notes", "-"];
    assert!(run(&engine, &notes).await.contains("precious"));
    let inspect = ["image", "inspect", "--format", "{{.ID}}", &nameless];
    run(&engine, &inspect).await;

    run(&engine, &["rm", "-f", "-v", "users-debugging"]).await;
    run(&engine, &["image", "rm", "users-copy:1"]).await;
    run(&engine, &["image", "rm", &nameless]).await;
    clean(kind, &[], false).await.expect("the rest goes");
    assert_eq!(all(&engine).await, empty);
}

/// An image without a name that somebody made of one of apvm's has all of its
/// labels. Only the history tells them apart.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn what_the_user_builds_on_an_image_of_apvms_stays_without_a_name() {
    let _turn = TURN.lock().await;
    let Some(engine) = engine().await else { return };
    let kind = Some(engine.kind());
    start_over(&engine).await;
    let empty = all(&engine).await;
    let php = format!("docker.io/library/php@{}", Php::V7_4.digest());
    run(&engine, &["pull", "-q", &php]).await;
    let committed = async |from: &str, labels: &[&str]| {
        let container = run(&engine, &["run", "-d", from, "true"]).await;
        run(&engine, &["wait", &container]).await;
        let changes = labels.iter().flat_map(|label| ["--change", label]);
        let commit: Vec<&str> = ["commit"].into_iter().chain(changes).collect();
        let id = run(&engine, &[&commit[..], &[&container]].concat()).await;
        run(&engine, &["rm", "-v", &container]).await;
        id.lines().last().unwrap_or_default().to_string()
    };
    // As a making leaves one whose name another apvm took
    let history = run(&engine, &["image", "history", "-q", &php]).await;
    let steps = format!("LABEL dev.apvm.history={}", history.lines().count() + 1);
    let labels = [
        "LABEL dev.apvm.image=0123",
        "LABEL dev.apvm.container=",
        &steps,
    ];
    let ours = committed(&php, &labels).await;
    // One with others on it is not even listed
    let ground = committed(&php, &labels).await;
    let users = committed(&ground, &[]).await;
    let users_label = committed(&ground, &["LABEL its=users"]).await;

    let found = status(kind, &[]).await;
    println!("{found:#?}");
    let nameless = found.images.iter();
    let nameless: Vec<&str> = nameless
        .filter(|image| image.purpose == Purpose::Nameless)
        .map(|image| image.name.trim_start_matches("sha256:"))
        .collect();
    assert_eq!(nameless, [ours.trim_start_matches("sha256:")]);

    for id in [&users, &users_label, &ours] {
        run(&engine, &["image", "rm", id]).await;
    }
    // Docker removes it with the last one on it, Podman does not
    let rest = apvm_process::output(engine.command().args(["image", "rm", &ground])).await;
    rest.expect("the engine's program");
    clean(kind, &[], false).await.expect("the download goes");
    assert_eq!(all(&engine).await, empty);
}
