//! What apvm keeps, with a fake engine that has a store.

use apvm_process::test_support::{during, jump, must_end, runtime};
use tempfile::TempDir;

use super::images::time;
use super::*;
use crate::Php;
use crate::image::recipe;
use crate::test_support::FakeEngine;

/// The age of an image that is not young.
const OLD: u32 = 3_600;

/// A fake engine in a folder of its own.
struct Setup {
    /// The folder; removed at the end.
    folder: TempDir,
    /// The fake.
    fake: FakeEngine,
    /// The engine.
    engine: Engine,
}

impl Setup {
    /// A Docker with images and containers ([`FakeEngine::store`]).
    fn new(images: &[String], containers: &[&str]) -> Self {
        Self::of(Kind::Docker, images, containers)
    }

    /// An engine of a kind with images and containers.
    fn of(kind: Kind, images: &[String], containers: &[&str]) -> Self {
        let folder = tempfile::tempdir().expect("a temporary directory");
        let fake = FakeEngine::install(folder.path(), kind.name());
        let images: Vec<&str> = images.iter().map(String::as_str).collect();
        fake.store(&images, containers);
        Self {
            engine: Engine::new(folder.path().join(kind.name()), kind, Vec::new()),
            folder,
            fake,
        }
    }

    /// The names of what went and what stayed, in a dry run and then for
    /// real; both must say the same.
    async fn cleaned(&self) -> (Vec<String>, Vec<(String, &'static str)>) {
        let before = (self.fake.images(), self.fake.containers());
        let dry = clean_with(&self.engine, true).await.expect("a plan");
        let removing = |call: &Vec<String>| call.iter().take(2).any(|word| word == "rm");
        assert!(!self.fake.calls().iter().any(removing), "a dry run removes");
        assert_eq!((self.fake.images(), self.fake.containers()), before);

        let done = clean_with(&self.engine, false).await.expect("a result");
        assert_eq!(done.images, dry.images);
        assert_eq!(
            (&done.containers, &done.volumes),
            (&dry.containers, &dry.volumes)
        );
        let kept = |cleaned: &Cleaned| -> Vec<(String, &'static str)> {
            let kept = cleaned.kept.iter();
            kept.map(|kept| (kept.name.clone(), kept.why.name()))
                .collect()
        };
        assert_eq!(kept(&done), kept(&dry));
        let went = done.images.iter().map(|image| image.name.clone());
        (went.collect(), kept(&done))
    }
}

/// Runs a test that must not hang.
fn test<F: Future<Output = ()>>(run: impl FnOnce() -> F + Send + 'static) {
    must_end(|| runtime().block_on(run()));
}

/// The name of an image of apvm's.
fn name(tag: &str) -> String {
    format!("localhost/apvm-build:{tag}")
}

/// The name of an image of this apvm's recipe.
fn ours(end: &str) -> String {
    name(&format!("{}-{end}", recipe::hash()))
}

/// A row of the store.
///
/// # Arguments
///
/// * `name` - Its name
/// * `age` - In seconds
/// * `id` - Its id without `sha256:`
/// * `size` - All of it
/// * `layers` - Separated by commas
fn image(name: &str, age: u32, id: &str, size: u64, layers: &str) -> String {
    format!("{name}|yes|{age}|sha256:{id}|{size}|{layers}|{name}")
}

/// A base and an image with PHP 7.4 on it. Their ids are the first three digits
/// of the hash with `b` and `7`.
fn pair(hash: &str, age: u32) -> [String; 2] {
    let short = &hash[..3];
    let layers = format!("{hash}1,{hash}2");
    let base = image(
        &name(&format!("{hash}-base")),
        age,
        &format!("{short}b"),
        170,
        &layers,
    );
    let php = image(
        &name(&format!("{hash}-php7.4")),
        age,
        &format!("{short}7"),
        205,
        &format!("{layers},{hash}3"),
    );
    [base, php]
}

/// Images that are none of apvm's: the user's Alpine and PHP by tag, the same
/// as the pinned ones, one built `FROM` apvm's, and any other.
fn users() -> Vec<String> {
    let [alpine, php] = [0, 1].map(|at| recipe::sources().nth(at).expect("a source"));
    vec![
        format!("{alpine}|no|9|sha256:a1|8|a1|{alpine},alpine:3.23"),
        format!("{php}|no|9|sha256:a2|100|a1,a2|php:7.4-cli-alpine"),
        "mine:latest|yes|9999999|sha256:a3|300|m1|mine:latest".to_string(),
        "nginx:1|no|9999999|sha256:a4|50|n1|nginx:1".to_string(),
    ]
}

/// The name of the pinned PHP `n`, from 0.
fn pinned_php(n: usize) -> String {
    recipe::sources().nth(n + 1).expect("a source")
}

#[test]
fn an_engine_without_anything_of_apvms_has_nothing() {
    test(|| async {
        let setup = Setup::new(
            &users(),
            &["0a0a0a0a0a0a|web|no|running|1 day ago|sha256:a4"],
        );
        let contents = Contents::of(&setup.engine).await.expect("an answer");
        assert!(contents.images.is_empty() && contents.containers.is_empty());
        assert_eq!(setup.cleaned().await, (vec![], vec![]));
        assert_eq!(setup.fake.images().len(), 4);
        assert_eq!(setup.fake.containers(), ["web"]);
    });
}

#[test]
fn every_image_is_told_once_and_the_sizes_add_up() {
    test(|| async {
        let hash = recipe::hash();
        let download = pinned_php(4);
        let mut images = vec![
            image(&name("01d01d01d01d-php9.1"), OLD, "09", 90, "z1"),
            image("<none>", OLD, "0f", 206, &format!("{hash}1,{hash}2,x3")),
            format!("{download}|no|5|sha256:0d|99|d1|"),
        ];
        images.extend(pair(&hash, OLD));
        images.extend(users());
        let setup = Setup::new(&images, &[]);
        let contents = Contents::of(&setup.engine).await.expect("an answer");
        let told: Vec<_> = contents
            .images
            .iter()
            .map(|found| {
                let image = &found.image;
                assert_eq!(image.created.as_deref(), Some("2026-12-27T10:20:30.5Z"));
                (
                    image.name.clone(),
                    image.purpose,
                    image.bytes,
                    image.current,
                )
            })
            .collect();
        assert_eq!(
            told,
            [
                (ours("base"), Purpose::Base, 170, true),
                (ours("php7.4"), Purpose::Php(Some(Php::V7_4)), 35, true),
                (name("01d01d01d01d-php9.1"), Purpose::Php(None), 90, false),
                ("sha256:0f".to_string(), Purpose::Nameless, 36, false),
                (download, Purpose::Download, 99, true),
            ]
        );
    });
}

#[test]
fn all_images_and_leftovers_go_and_nothing_of_the_users() {
    test(|| async {
        let download = pinned_php(0);
        let hash = recipe::hash();
        // This apvm's just made, two of other versions
        let mut images = [
            pair("aaaaaaaaaaaa", OLD),
            pair(&hash, 5),
            pair("cccccccccccc", 9_999_999),
        ]
        .concat();
        images.push(image("<none>", OLD, "0f", 206, "q"));
        images.push(format!("{download}|no|5|sha256:0d|99|d1|"));
        let theirs: Vec<String> = users()
            .into_iter()
            .filter(|row| !row.starts_with(&download))
            .collect();
        images.extend(theirs.clone());
        let setup = Setup::new(
            &images,
            &[
                "0a0a0a0a0a0a|web|no|running|1 day ago|sha256:a4",
                "0b0b0b0b0b0b|old|no|exited|1 day ago|sha256:a1",
                "0c0c0c0c0c0c|apvm-build-1-000000aa|yes|exited|2 minutes ago|sha256:aaa7",
                "0d0d0d0d0d0d|apvm-build-2-000000bb|yes|created|3 hours ago|sha256:ccc7",
            ],
        );
        let volume = "0a1b".repeat(16);
        setup.fake.lose_volume(&volume);
        let done = clean_with(&setup.engine, true).await.expect("a plan");
        let containers = ["apvm-build-1-000000aa", "apvm-build-2-000000bb"];
        assert_eq!(done.containers, containers);
        assert_eq!(done.volumes, [volume]);
        let (went, kept) = setup.cleaned().await;
        assert!(!setup.fake.has_volume());
        assert_eq!(went.len(), 8, "{went:?}");
        assert_eq!(kept, []);
        let left: Vec<String> = theirs
            .iter()
            .map(|row| row.split('|').next().unwrap().to_string())
            .collect();
        assert_eq!(setup.fake.images(), left);
        assert_eq!(setup.fake.containers(), ["web", "old"]);

        // A base only after those on it, containers with their volumes, and
        // never by force
        let calls = setup.fake.calls();
        let calls: Vec<String> = calls.iter().map(|call| call.join(" ")).collect();
        assert!(calls.contains(&"rm -f -v 0c0c0c0c0c0c 0d0d0d0d0d0d".to_string()));
        let at = |call: &str| calls.iter().position(|it| it == call).expect("removed");
        for hash in ["aaaaaaaaaaaa", "cccccccccccc", &hash] {
            let image = |end: &str| at(&format!("image rm {}", name(&format!("{hash}-{end}"))));
            assert!(image("php7.4") < image("base"));
        }
        assert!(!calls.iter().any(|call| call.contains("prune")));
        let forced = calls.iter().any(|call| call.starts_with("image rm -f"));
        assert!(!forced, "{calls:?}");
    });
}

#[test]
fn an_image_in_use_stays_with_its_base() {
    test(|| async {
        // By a build that runs, and by a container of the user's
        let images = [
            pair("aaaaaaaaaaaa", OLD),
            pair("bbbbbbbbbbbb", OLD),
            pair("cccccccccccc", OLD),
        ]
        .concat();
        let setup = Setup::new(
            &images,
            &[
                "0a0a0a0a0a0a|apvm-build-1-000000aa|yes|running|1 minute ago|sha256:aaa7",
                "0b0b0b0b0b0b|mine|no|exited|1 day ago|sha256:bbb7",
            ],
        );
        let (went, kept) = setup.cleaned().await;
        assert_eq!(
            went,
            [name("cccccccccccc-base"), name("cccccccccccc-php7.4")]
        );
        let expected = [
            ("apvm-build-1-000000aa".to_string(), "running"),
            (name("aaaaaaaaaaaa-base"), "needed"),
            (name("aaaaaaaaaaaa-php7.4"), "in_use"),
            (name("bbbbbbbbbbbb-base"), "needed"),
            (name("bbbbbbbbbbbb-php7.4"), "in_use"),
        ];
        assert_eq!(kept, expected);
        assert_eq!(setup.fake.containers(), ["apvm-build-1-000000aa", "mine"]);
    });
}

/// Docker tells a container of an image as one of the base below it too.
#[test]
fn a_base_is_needed_by_the_image_on_it_in_both_engines() {
    test(|| async {
        let mine = "0b0b0b0b0b0b|mine|no|exited|1 day ago|sha256:aaa7";
        let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[mine]);
        // The containers, any image's users, those of the first one
        setup.fake.answer("ps.3", "echo 0b0b0b0b0b0b");
        let done = clean_with(&setup.engine, true).await.expect("a plan");
        let why: Vec<_> = done.kept.iter().map(|kept| &kept.why).collect();
        assert_eq!(why, [&Why::Needed, &Why::InUse]);
        // One of the base itself, without another image
        let [base, _] = pair("aaaaaaaaaaaa", OLD);
        let mine = "0b0b0b0b0b0b|mine|no|exited|1 day ago|sha256:aaab";
        let (went, kept) = Setup::new(&[base], &[mine]).cleaned().await;
        assert_eq!(went, Vec::<String>::new());
        assert_eq!(kept, [(name("aaaaaaaaaaaa-base"), "in_use")]);
    });
}

#[test]
fn nothing_an_apvm_is_just_making_goes() {
    test(|| async {
        let download = pinned_php(1);
        let mut images = [pair("aaaaaaaaaaaa", OLD), pair("bbbbbbbbbbbb", 5)].concat();
        images.push(image("<none>", 599, "0f", 206, "q"));
        images.push(format!("{download}|no|5|sha256:0d|99|d1|"));
        let making = "0a0a0a0a0a0a|apvm-image-1-000000aa|yes|running|4 seconds ago|sha256:0d";
        let (went, kept) = Setup::new(&images, &[making]).cleaned().await;
        // An old image with PHP is no part of a making; its base may be
        assert_eq!(went, [name("aaaaaaaaaaaa-php7.4")]);
        let expected = [
            ("apvm-image-1-000000aa".to_string(), "running"),
            (name("aaaaaaaaaaaa-base"), "making"),
            (name("bbbbbbbbbbbb-base"), "making"),
            (name("bbbbbbbbbbbb-php7.4"), "making"),
            ("sha256:0f".to_string(), "young"),
            (download, "in_use"),
        ];
        assert_eq!(kept, expected);
    });
}

#[test]
fn a_young_base_alone_stays_as_its_php_may_be_on_its_way() {
    test(|| async {
        let [young, _] = pair("aaaaaaaaaaaa", 599);
        let [old, _] = pair("bbbbbbbbbbbb", 600);
        let (went, kept) = Setup::new(&[young, old], &[]).cleaned().await;
        assert_eq!(went, [name("bbbbbbbbbbbb-base")]);
        assert_eq!(kept, [(name("aaaaaaaaaaaa-base"), "young")]);
    });
}

#[test]
fn a_container_that_is_just_starting_stays() {
    test(|| async {
        let starting = "0a0a0a0a0a0a|apvm-build-1-000000aa|yes|created|4 seconds ago|sha256:aaa7";
        let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[starting]);
        let (went, kept) = setup.cleaned().await;
        assert_eq!(went, Vec::<String>::new());
        assert_eq!(kept[0], ("apvm-build-1-000000aa".to_string(), "starting"));
        assert_eq!(kept.len(), 3);
    });
}

#[test]
fn what_the_engine_does_not_remove_is_told_with_its_words() {
    test(|| async {
        let mut images = pair("aaaaaaaaaaaa", OLD).to_vec();
        images.push(image("<none>", OLD, "0f", 206, "q"));
        let left = "0c0c0c0c0c0c|apvm-build-1-000000aa|yes|exited|2 minutes ago|sha256:zz";
        let setup = Setup::new(&images, &[left]);
        setup
            .fake
            .answer("image-rm", "echo 'no \u{1b}[2J way' >&2; exit 1");
        setup.fake.answer("rm", "exit 1");
        setup
            .fake
            .answer("volume", "[ \"$2\" = ls ] && printf '%064d 5\n' 1");
        let done = clean_with(&setup.engine, false).await.expect("a result");
        assert!(done.images.is_empty());
        assert!(done.containers.is_empty() && done.volumes.is_empty());
        let kept: Vec<_> = done
            .kept
            .iter()
            .map(|kept| (kept.name.as_str(), kept.kind.name(), kept.why.to_string()))
            .collect();
        let plain = "the engine did not remove it".to_string();
        assert_eq!(
            kept,
            [
                ("apvm-build-1-000000aa", "container", plain.clone()),
                // It failed without a word about it
                (&format!("{:064}", 1), "volume", plain.clone()),
                // Nobody asked the engine for it
                (
                    &name("aaaaaaaaaaaa-base"),
                    "image",
                    "an image that stays is built on it".to_string()
                ),
                (
                    &name("aaaaaaaaaaaa-php7.4"),
                    "image",
                    format!("{plain}: no \\u{{1b}}[2J way")
                ),
                ("sha256:0f", "image", plain),
            ]
        );
    });
}

#[test]
fn an_image_that_goes_meanwhile_is_no_failure_and_an_ill_engine_is() {
    test(|| async {
        let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[]);
        // Another apvm removes it between the list and the question
        let gone = "grep -v aaa7 \"$state/images\" >\"$state/left\"; mv \"$state/left\" \"$state/images\"; exit 1";
        setup.fake.answer("image-inspect.1", gone);
        let contents = Contents::of(&setup.engine).await.expect("an answer");
        assert_eq!(contents.images.len(), 1);

        for ill in ["image-inspect", "image-ls", "ps"] {
            let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[]);
            setup.fake.answer(ill, "echo gone >&2; exit 1");
            let error = clean_with(&setup.engine, false).await.expect_err(ill);
            let detail = Shown::text("gone");
            let engine = Kind::Docker;
            assert_eq!(error, Error::NotRunning { engine, detail }, "{ill}");
            assert_eq!(setup.fake.images().len(), 2);
        }
    });
}

#[test]
fn an_engine_that_hangs_is_given_up() {
    test(|| async {
        let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[]);
        setup.fake.answer("image-inspect", "exec sleep 60");
        let asked = during(Contents::of(&setup.engine), async {
            setup.fake.called(5).await;
            jump(ASK_LIMIT);
        });
        let error = asked.await.expect_err("no answer").to_string();
        assert!(error.contains("no answer within 30 s"), "{error}");
    });
}

/// Each question has 30 s too, but there are many.
#[test]
fn all_questions_together_have_a_limit() {
    test(|| async {
        let setup = Setup::new(&pair("aaaaaaaaaaaa", OLD), &[]);
        let slow = "until [ -e \"$state/go\" ]; do sleep 0.01; done; exit 1";
        setup.fake.answer("image-inspect.1", slow);
        // The images are listed once more, as one may be gone
        setup.fake.answer("image-ls.3", "sleep 5");
        let go = setup.folder.path().join("docker.d/go");
        let asked = during(Contents::of(&setup.engine), async {
            setup.fake.called(5).await;
            jump(Duration::from_secs(20));
            std::fs::write(go, "").expect("a mark");
            setup.fake.called(6).await;
            jump(Duration::from_secs(20));
        });
        let error = asked.await.expect_err("no answer in all").to_string();
        assert!(error.contains("no answer within 30 s"), "{error}");
    });
}

#[test]
fn one_question_tells_the_images_in_the_order_they_can_go() {
    test(|| async {
        let mut images = users();
        let without = Setup::new(&images, &[]);
        assert_eq!(stored(&without.engine).await, None);
        images.extend(pair("aaaaaaaaaaaa", 5));
        let with = Setup::new(&images, &[]);
        let expected = Stored {
            engine: Kind::Docker,
            images: vec![name("aaaaaaaaaaaa-php7.4"), name("aaaaaaaaaaaa-base")],
        };
        assert_eq!(stored(&with.engine).await, Some(expected));
        assert_eq!(with.fake.calls().len(), 1);
        with.fake.answer("image-ls", "exit 1");
        assert_eq!(stored(&with.engine).await, None);
    });
}

/// `docker commit` of a container of apvm's copies its label into the image,
/// and so into every container of that.
#[test]
fn a_users_container_with_apvms_label_stays_with_its_image() {
    test(|| async {
        let mut images = pair("aaaaaaaaaaaa", OLD).to_vec();
        let layers = "aaaaaaaaaaaa1,aaaaaaaaaaaa2,aaaaaaaaaaaa3,mine";
        images.push(format!("debug:1|copy|{OLD}|sha256:de|300|{layers}|debug:1"));
        images.push(format!("<none>|copy|{OLD}|sha256:df|300|{layers}|"));
        let theirs = [
            "0a0a0a0a0a0a|my-debugging|yes|exited|1 day ago|sha256:de",
            // Almost as apvm names them
            "0b0b0b0b0b0b|apvm-build-1-aa|yes|exited|1 day ago|sha256:de",
            "0c0c0c0c0c0c|apvm-test-1-000000aa|yes|created|1 day ago|sha256:de",
            "0d0d0d0d0d0d|apvm-image-x-000000aa|yes|running|1 day ago|sha256:de",
        ];
        let setup = Setup::new(&images, &theirs);
        let (went, kept) = setup.cleaned().await;
        assert_eq!(went.len(), 2);
        assert_eq!(kept, []);
        assert_eq!(setup.fake.containers().len(), theirs.len());
        assert_eq!(setup.fake.images(), ["debug:1", "sha256:df"]);
        assert!(!setup.fake.calls().iter().any(|call| call[0] == "rm"));
    });
}

/// An ordinary build cleans up with the same rule. Docker's older store lists an
/// image without a tag among those without a name.
#[test]
fn what_the_user_made_or_pulled_without_a_tag_stays_after_a_build_too() {
    for kind in Kind::ALL {
        test(move || async move {
            let layers = "aaaaaaaaaaaa1,aaaaaaaaaaaa2,aaaaaaaaaaaa3,mine";
            let nameless =
                |label: &str, id: &str| format!("<none>|{label}|{OLD}|sha256:{id}|300|{layers}|");
            let images = [
                nameless("built", "b1"),
                nameless("pulled", "b2"),
                nameless("copy", "b3"),
                nameless("yes", "0f"),
            ];
            let users = ["sha256:b1", "sha256:b2", "sha256:b3"];
            let setup = Setup::of(kind, &images, &[]);
            tidy::tidy(&setup.engine, &[]).await;
            assert_eq!(setup.fake.images(), users);

            let setup = Setup::of(kind, &images, &[]);
            let (went, kept) = setup.cleaned().await;
            assert_eq!((went, kept), (vec!["sha256:0f".to_string()], vec![]));
            assert_eq!(setup.fake.images(), users);
        });
    }
}

/// A remote one before 5.0 takes a filter for a label with its value for one that
/// no image meets: it would tell of no copy, and the user's would be removed.
#[test]
fn a_remote_podman_removes_what_is_apvms_and_no_copy() {
    test(|| async {
        let mut images = pair("aaaaaaaaaaaa", OLD).to_vec();
        images.push(image("<none>", OLD, "0f", 206, "q"));
        images.push(format!("debug:1|copy|{OLD}|sha256:de|300|m|debug:1"));
        images.push(format!("<none>|copy|{OLD}|sha256:df|300|m|"));
        let setup = Setup::of(Kind::Podman, &images, &[]);
        setup.fake.work_remotely();
        let (went, kept) = setup.cleaned().await;
        assert_eq!(went.len(), 3, "{went:?}");
        assert_eq!(kept, []);
        assert_eq!(setup.fake.images(), ["debug:1", "sha256:df"]);
    });
}

#[test]
fn an_image_of_the_users_with_a_name_in_apvms_repository_stays() {
    test(|| async {
        let odd = ["mine", "mine-php7.4", "aaaaaaaaaaaa-php7.4-mine"].map(name);
        let rows = odd
            .clone()
            .map(|name| image(&name, 9_999_999, &name, 9, "q"));
        let setup = Setup::new(&rows, &[]);
        assert_eq!(setup.cleaned().await, (vec![], vec![]));
        setup.engine.remove_old_images().await;
        assert_eq!(setup.fake.images(), odd);
    });
}

#[test]
fn a_volume_that_the_engine_refuses_to_remove_is_told_with_its_words() {
    test(|| async {
        let [busy, gone, free] = ["0a1b", "2c3d", "4e5f"].map(|part| part.repeat(16));
        // One that got a container meanwhile is not listed any more, and is
        // there all the same
        for listed in [&[][..], &[&busy]] {
            let setup = Setup::new(&[], &[]);
            let list = |names: &[&String]| -> String {
                let rows = names.iter().map(|name| format!("echo '{name} 5'; "));
                rows.collect()
            };
            // The words are Docker's
            let script = format!(
                "if [ \"$2\" = rm ]; then : >\"$state/asked\"
                    echo 'get {gone}: no such volume' >&2
                    echo 'remove {busy}: volume is in \u{1b}use' >&2
                    exit 1
                 elif [ -e \"$state/asked\" ]; then {after} :
                 else {all} fi",
                after = list(listed),
                all = list(&[&busy, &gone, &free]),
            );
            setup.fake.answer("volume", &script);
            let done = clean_with(&setup.engine, false).await.expect("a result");
            assert_eq!(done.volumes, [gone.clone(), free.clone()]);
            let said = Some(Shown::text(&format!(
                "remove {busy}: volume is in \u{1b}use"
            )));
            let kept = Kept {
                kind: Thing::Volume,
                name: busy.clone(),
                why: Why::Refused { said },
            };
            assert_eq!(done.kept, [kept]);
        }
    });
}

#[test]
fn a_volume_with_a_name_of_its_own_stays() {
    test(|| async {
        let setup = Setup::new(&[], &[]);
        setup.fake.lose_volume("copy0a1b");
        let done = clean_with(&setup.engine, false).await.expect("a result");
        assert!(done.volumes.is_empty() && setup.fake.has_volume());
    });
}

#[test]
fn an_image_that_the_user_has_too_is_told_to_free_nothing() {
    test(|| async {
        let shared = async |users: &str| {
            let mut images = [pair("aaaaaaaaaaaa", OLD), pair("bbbbbbbbbbbb", OLD)].concat();
            images.push(users.to_string());
            let setup = Setup::new(&images, &[]);
            let done = clean_with(&setup.engine, false).await.expect("a result");
            assert_eq!(done.images.len(), 4);
            assert_eq!(setup.fake.images().len(), 1, "the user's stays");
            let shared = done.images.into_iter().filter(|image| image.shared);
            shared.map(|image| image.name).collect::<Vec<_>>()
        };
        let [base, php] = ["aaaaaaaaaaaa-base", "aaaaaaaaaaaa-php7.4"].map(name);
        let layers = "aaaaaaaaaaaa1,aaaaaaaaaaaa2";
        // A tag of their own for the image with PHP, one built on it, one on the
        // base, and a copy of a container without a name
        let tag = format!("me/tools:1|yes|{OLD}|sha256:aaa7|205|{layers},aaaaaaaaaaaa3|");
        assert_eq!(shared(&tag).await, [base.clone(), php.clone()]);
        let on_php = format!("mine:1|yes|{OLD}|sha256:f1|300|{layers},aaaaaaaaaaaa3,m|");
        assert_eq!(shared(&on_php).await, [base.clone(), php.clone()]);
        let on_base = format!("mine:1|yes|{OLD}|sha256:f1|300|{layers},m|");
        assert_eq!(shared(&on_base).await, std::slice::from_ref(&base));
        let copy = format!("<none>|copy|{OLD}|sha256:f1|300|{layers},m|");
        assert_eq!(shared(&copy).await, [base]);
        // One that shares only the ground below
        let other = format!("mine:1|yes|{OLD}|sha256:f1|300|aaaaaaaaaaaa1,m|");
        assert_eq!(shared(&other).await, Vec::<String>::new());
    });
}

#[test]
fn an_engine_that_stops_after_a_removal_is_told_with_what_may_be_gone() {
    test(|| async {
        let gone = "gone\nSome of apvm's images, containers or volumes may be gone already";
        // With nothing to remove nothing can be gone
        for (images, told) in [(&pair("aaaaaaaaaaaa", OLD)[..], gone), (&[], "gone")] {
            let setup = Setup::new(images, &[]);
            // The containers; any image's users
            let asked = 2 - usize::from(images.is_empty());
            // The clean-up of the containers asks for them too
            let last = format!("ps.{}", asked + 2);
            setup.fake.answer(&last, "echo gone >&2; exit 1");
            let error = clean_with(&setup.engine, false).await.expect_err(told);
            let detail = Shown::text(told);
            let engine = Kind::Docker;
            assert_eq!(error, Error::NotRunning { engine, detail });
        }
    });
}

/// A remote engine may take seconds for each, and all have 30 s.
#[test]
fn few_questions_are_enough() {
    test(|| async {
        let images: Vec<String> = ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc"]
            .iter()
            .flat_map(|hash| pair(hash, OLD))
            .collect();
        let setup = Setup::new(&images, &[]);
        let contents = Contents::of(&setup.engine).await.expect("an answer");
        assert_eq!(setup.fake.calls().len(), 6);
        contents.plan(&setup.engine).await.expect("a plan");
        assert_eq!(setup.fake.calls().len(), 9);
    });
}

#[test]
fn inside_a_container_no_engine_is_asked() {
    test(|| async {
        let error = usable(true, None, &[]).await.expect_err("refused");
        assert_eq!(error, Error::InsideContainer);
    });
}

#[test]
fn the_other_engine_is_told_unless_it_is_the_same_program() {
    let both = |name: &str| Some(PathBuf::from("/bin").join(name));
    let docker = Path::new("/bin/docker");
    let podman = Path::new("/bin/podman");
    assert_eq!(other(Kind::Docker, docker, both), Some(Kind::Podman));
    assert_eq!(other(Kind::Podman, podman, both), Some(Kind::Docker));
    assert_eq!(other(Kind::Docker, docker, |_| None), None);
    // `podman-docker`: Podman was found by the name `docker`
    assert_eq!(other(Kind::Podman, docker, both), None);
}

#[test]
fn only_a_time_is_a_time() {
    for good in [
        "\"2026-12-27T10:20:30Z\"",
        "\"2026-12-27T10:20:30.123456789+01:00\"",
    ] {
        assert_eq!(time(good).as_deref(), Some(good.trim_matches('"')));
    }
    for bad in [
        "",
        "null",
        "\"yesterday, at ten o'clock\"",
        "\"2026-12-27T10:20:30Z\u{1b}\"",
        "2026-12-27 10:20:30 +0000 UTC",
    ] {
        assert_eq!(time(bad), None, "{bad}");
    }
}

#[test]
fn a_name_that_cannot_be_apvms_is_not_taken() {
    test(|| async {
        let odd = image(&name("a b;c-php7.4"), OLD, "0f", 1, "q");
        let setup = Setup::new(
            &[odd],
            &["0a0a0a0a0a0a|web|yes|running|1 day ago|sha256:0f"],
        );
        let contents = Contents::of(&setup.engine).await.expect("an answer");
        assert!(contents.images.is_empty() && contents.containers.is_empty());
    });
}
