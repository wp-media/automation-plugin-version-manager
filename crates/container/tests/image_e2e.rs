//! Making the images with a real engine. Ignored: it runs in CI and in the
//! lab, never with the engine of a development machine, as it removes apvm's
//! images first:
//!
//! ```text
//! APVM_E2E_CONTAINER=docker cargo test -p apvm-container --test image_e2e -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! - `APVM_E2E_CONTAINER`: `docker` or `podman`; without it nothing runs.
//! - `APVM_E2E_SECRET`: a text that the engine gives every container by its
//!   settings, such as a proxy's password. It must not get into an image.
//! - `APVM_E2E_PHP`: only for [`one_maker`], which other tests start.
//!
//! Docker Hub counts downloads: a run makes about 25.

use std::collections::BTreeSet;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use apvm_container::{Engine, Kind, Php};

/// The user's image: the same as apvm's pinned one as long as the tag is not
/// moved, and never to be touched.
const USERS: &str = "docker.io/library/alpine:3.23";

/// The engine to test with, if any is named.
async fn engine() -> Option<Engine> {
    let name = std::env::var("APVM_E2E_CONTAINER").ok()?;
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == name);
    let kind = kind.expect("APVM_E2E_CONTAINER is docker or podman");
    Some(Engine::find(Some(kind), &[]).await.expect("an engine"))
}

/// Runs an engine command to its end.
///
/// # Returns
///
/// Its stdout, or its stderr if it failed.
async fn run(engine: &Engine, args: &[&str]) -> Result<String, String> {
    let output = apvm_process::output(engine.command().args(args)).await;
    let output = output.expect("the engine's program");
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(text(&output.stderr))
    }
}

/// The lines an engine command prints.
async fn lines(engine: &Engine, args: &[&str]) -> BTreeSet<String> {
    let printed = run(engine, args).await.expect("a list");
    printed.lines().map(str::to_string).collect()
}

/// All images, those without a name too.
async fn images(engine: &Engine) -> BTreeSet<String> {
    let format = "{{.Repository}}:{{.Tag}} {{.ID}}";
    lines(engine, &["image", "ls", "-a", "--format", format]).await
}

/// apvm's containers in any state.
async fn containers(engine: &Engine) -> BTreeSet<String> {
    let ours = "label=dev.apvm.container=1";
    let format = "{{.Names}} {{.Status}}";
    lines(engine, &["ps", "-a", "--filter", ours, "--format", format]).await
}

/// Removes apvm's images, those with PHP first.
async fn remove_images(engine: &Engine) {
    let ours = ["image", "ls", "--filter", "label=dev.apvm.image"];
    let names = [&ours[..], &["--format", "{{.Repository}}:{{.Tag}}"]].concat();
    let mut names = Vec::from_iter(lines(engine, &names).await);
    names.sort_by_key(|name| name.ends_with("-base"));
    for name in names.iter().filter(|name| !name.contains("<none>")) {
        run(engine, &["image", "rm", name]).await.expect("removed");
    }
    // Not `image prune`, which breaks downloads in progress
    let nameless = [&ours[..], &["-q", "--filter", "dangling=true"]].concat();
    for id in lines(engine, &nameless).await {
        run(engine, &["image", "rm", &id]).await.expect("removed");
    }
}

/// The user's image, and none of apvm's.
///
/// # Returns
///
/// All images then.
async fn start_over(engine: &Engine) -> BTreeSet<String> {
    remove_images(engine).await;
    if run(engine, &["image", "inspect", USERS]).await.is_err() {
        run(engine, &["pull", "-q", USERS]).await.expect("alpine");
    }
    images(engine).await
}

/// Starts a program of its own that makes an image: this test program with
/// [`one_maker`] only.
fn maker(php: Php) -> Child {
    let program = std::env::current_exe().expect("this program");
    Command::new(program)
        .args(["--ignored", "--exact", "one_maker", "--nocapture"])
        .env("APVM_E2E_PHP", php.to_string())
        .stdout(Stdio::null())
        .spawn()
        .expect("a maker")
}

/// Not a test of its own: makes one image, for the others.
#[tokio::test]
#[ignore = "started by other tests"]
async fn one_maker() {
    let Ok(wanted) = std::env::var("APVM_E2E_PHP") else {
        return;
    };
    let Some(engine) = engine().await else { return };
    let php = Php::ALL.into_iter().find(|php| php.to_string() == wanted);
    let php = php.expect("APVM_E2E_PHP is a version of PHP");
    match engine.missing(php).await.expect("an answer") {
        Some(cost) => println!("{cost}\n{cost:?}"),
        None => println!("there"),
    }
    let started = Instant::now();
    let image = engine.image(php).await.expect("an image");
    println!("{image} after {:?}", started.elapsed());
}

/// The places where an image has a text: what it says about itself, its
/// history, its files, and all that `save` writes, which has more than the
/// engine shows (Docker's older store: how its container was started).
///
/// # Arguments
///
/// * `text` - The text
async fn places_with(engine: &Engine, image: &str, text: &str) -> Vec<&'static str> {
    let inspect = run(engine, &["image", "inspect", image]).await;
    let history = ["history", "--no-trunc", "--format", "{{.CreatedBy}}", image];
    let history = run(engine, &history).await;
    // Not what the engine mounts when it starts a container
    let script = "find / -xdev -type f -exec grep -hF \"$0\" {} +; true";
    let bare = ["run", "--rm", "--network", "none", image, "sh", "-c"];
    let files = run(engine, &[&bare[..], &[script, text]].concat()).await;
    let script = "\"$0\" save \"$1\" | grep -aoF \"$2\" | head -1";
    let saved = Command::new("sh")
        .args(["-c", script, engine.kind().name(), image, text])
        .output()
        .expect("a shell");
    assert!(saved.stderr.is_empty(), "{saved:?}");
    let saved = Ok(String::from_utf8_lossy(&saved.stdout).into_owned());
    [
        ("inspect", inspect),
        ("history", history),
        ("files", files),
        ("save", saved),
    ]
    .into_iter()
    .filter(|(_, said)| said.as_ref().expect("an answer").contains(text))
    .map(|(place, _)| place)
    .collect()
}

/// Three makings, one after the other: 7.4 with the base, 8.4 on that base,
/// and none.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn images_are_made_once_and_nothing_else_stays() {
    let Some(engine) = engine().await else { return };
    let before = start_over(&engine).await;
    let cache = ["system", "df", "--format", "{{.Type}} {{.Size}}"];
    let cache_before = run(&engine, &cache).await.expect("its use");
    let volumes = run(&engine, &["volume", "ls", "-q"]).await;

    let both = engine.missing(Php::V7_4).await.expect("an answer");
    let both = both.expect("the image is missing");
    assert_eq!(
        both.to_string(),
        "about 90 MB to download, 370 MB of disk while it is made, 210 MB kept"
    );
    let first = engine.image(Php::V7_4).await.expect("PHP 7.4");
    assert_eq!(engine.missing(Php::V7_4).await, Ok(None));
    let only_php = engine.missing(Php::V8_4).await.expect("an answer");
    let only_php = only_php.expect("the image is missing");
    assert!(only_php.download < both.download && only_php.kept < both.kept);
    let second = engine.image(Php::V8_4).await.expect("PHP 8.4");

    // The base, the two, and what the user had
    let after = images(&engine).await;
    let new: Vec<_> = after.difference(&before).collect();
    assert_eq!(new.len(), 3, "{new:?}");
    assert!(
        new.into_iter()
            .all(|name| name.starts_with("localhost/apvm-build:"))
    );
    assert_eq!(before.difference(&after).count(), 0, "{before:?} {after:?}");
    assert_eq!(containers(&engine).await, BTreeSet::new());
    assert_eq!(run(&engine, &["volume", "ls", "-q"]).await, volumes);
    let cached = |df: &str| {
        let line = df.lines().find(|line| line.starts_with("Build Cache"));
        line.map(str::to_string)
    };
    let cache_after = run(&engine, &cache).await.expect("its use");
    assert_eq!(cached(&cache_after), cached(&cache_before));

    // Again: nothing is made
    let again = engine.image(Php::V7_4).await.expect("PHP 7.4");
    assert_eq!(again, first);
    assert_eq!(images(&engine).await, after);
    engine.remove_old_images().await;
    assert_eq!(images(&engine).await, after);

    works(&engine, first.name(), "7.4").await;
    works(&engine, second.name(), "8.4").await;
    // What tells them from an image that somebody built on one of them
    let base = first.name().replace("-php7.4", "-base");
    for image in [first.name(), second.name(), &base] {
        let label = r#"{{index .Config.Labels "dev.apvm.history"}}"#;
        let label = run(&engine, &["image", "inspect", "--format", label, image]).await;
        let history = run(&engine, &["image", "history", "-q", image]).await;
        let steps = history.expect("its history").lines().count().to_string();
        assert_eq!(label.expect("its label").trim(), steps, "{image}");
    }
    // The second one's lowest layers are the base's
    let layers = async |image: &str| {
        let format = "{{range .RootFS.Layers}}{{println .}}{{end}}";
        let layers = run(&engine, &["image", "inspect", "--format", format, image]).await;
        layers.expect("its layers")
    };
    let base = first.name().replace("php7.4", "base");
    let base = layers(&base).await;
    for image in [&first, &second] {
        assert!(layers(image.name()).await.starts_with(&base));
    }
}

/// Checks that an image can do what builds need, as the user of the builds.
async fn works(engine: &Engine, image: &str, php: &str) {
    let script = "php -r 'echo PHP_MAJOR_VERSION, \".\", PHP_MINOR_VERSION, \"\\n\";' \
                  && node --version && composer --version 2>/dev/null | head -1 \
                  && for tool in bash curl git npm patch rsync tar unzip zip; do command -v $tool >/dev/null || echo no $tool; done \
                  && echo \"proxies:$http_proxy$HTTPS_PROXY\"";
    let user = ["run", "--rm", "--network", "none", "--user", "1000:1000"];
    let command = [&user[..], &[image, "sh", "-c", script]].concat();
    let printed = run(engine, &command).await.expect("it works");
    println!("{image}: {}", printed.replace('\n', " | "));
    assert!(printed.starts_with(&format!("{php}\nv24.")), "{printed}");
    assert!(!printed.contains("\nno "), "{printed}");

    // A step can write where it must, and nowhere else
    let script = "find / -xdev ! -type l -exec sh -c 'for f; do [ -w \"$f\" ] && echo \"$f\"; done' _ {} +; true";
    let writable = [&user[..], &[image, "sh", "-c", script]].concat();
    let writable = run(engine, &writable).await.expect("a list");
    let writable: BTreeSet<&str> = writable
        .lines()
        .filter(|path| !path.starts_with("/dev/"))
        .collect();
    assert_eq!(writable, BTreeSet::from(["/tmp", "/var/tmp", "/work"]));

    // What the engine gives a container is in its environment, but not in
    // the image
    if let Ok(secret) = std::env::var("APVM_E2E_SECRET") {
        let env = run(engine, &["run", "--rm", image, "env"]).await;
        assert!(env.expect("it").contains(&secret), "nothing was tested");
        let places = places_with(engine, image, &secret).await;
        assert_eq!(places, Vec::<&str>::new());
        // `save` does find what is there
        let own = places_with(engine, image, "dev.apvm.image").await;
        assert!(own.contains(&"save"), "{own:?}");
    }
}

/// Two programs that begin at the same moment.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn two_makers_at_once_leave_one_image() {
    let Some(engine) = engine().await else { return };
    let before = start_over(&engine).await;
    let makers = [Php::V7_4, Php::V7_4, Php::V8_4].map(maker);
    for mut maker in makers {
        assert!(maker.wait().expect("its end").success());
    }
    let after = images(&engine).await;
    let new: Vec<_> = after.difference(&before).collect();
    // One that lost its name goes 10 minutes later, not at once
    let (nameless, named): (Vec<_>, Vec<_>) = new
        .into_iter()
        .partition(|name| name.starts_with("<none>:<none>"));
    println!("{} without a name", nameless.len());
    assert_eq!(named.len(), 3, "{named:?}");
    assert_eq!(before.difference(&after).count(), 0);
    assert_eq!(containers(&engine).await, BTreeSet::new());
    assert_eq!(engine.missing(Php::V7_4).await, Ok(None));
    assert_eq!(engine.missing(Php::V8_4).await, Ok(None));
}

/// A maker killed (`kill -9`) at many moments, then one that ends.
#[tokio::test]
#[ignore = "needs a real engine"]
async fn a_killed_maker_leaves_no_container_and_the_next_one_cleans_up() {
    let Some(engine) = engine().await else { return };
    let before = start_over(&engine).await;
    for tenths in [2, 5, 8, 12, 20, 35, 50, 65, 80, 95, 110] {
        let mut maker = maker(Php::V7_4);
        tokio::time::sleep(Duration::from_millis(tenths * 100)).await;
        maker.kill().expect("killed");
        maker.wait().expect("its end");
        let killed = Instant::now();
        while !containers(&engine).await.is_empty() {
            let left = containers(&engine).await;
            assert!(killed.elapsed() < Duration::from_secs(15), "{left:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let left = images(&engine).await;
        let left: Vec<_> = left.difference(&before).collect();
        println!(
            "killed after {tenths}00 ms, gone after {:?}: {left:?}",
            killed.elapsed()
        );
    }
    engine.image(Php::V7_4).await.expect("PHP 7.4");
    let after = images(&engine).await;
    let new: Vec<_> = after.difference(&before).collect();
    assert_eq!(new.len(), 2, "{new:?}");
    assert_eq!(before.difference(&after).count(), 0);
}
