//! Samples of `build`, over a throwaway repository of Imagify whose packaging
//! script and tools are stand-ins, and what its documents never lose.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant, SystemTime};

use apvm_container::test_support::FakeEngine;
use apvm_process::test_support::stops_soon;
use serde_json::Value;

use crate::common::key::{self, KEY};
use crate::common::rocket;
use crate::common::{assert_exit, git, stderr, stdout};
use crate::lab::{json, zip_of};
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The commands of this file.
pub const ROWS: &[Row] = &[runs(
    "build",
    &[
        sample(
            repository,
            &[
                "imagify",
                "develop",
                "<SCRATCH>/out",
                "--repo",
                "<SCRATCH>/repo",
                "--trust-fork",
                "--ver",
                "2.0.0",
                "--variants",
                "any",
            ],
        ),
        Sample {
            case: "uncommitted",
            ..sample(
                with_licensed_zip,
                &[
                    "imagify",
                    "HEAD",
                    "<SCRATCH>/out",
                    "--repo",
                    "<SCRATCH>/repo",
                    "--uncommitted",
                    "--trust-fork",
                ],
            )
        },
        Sample {
            case: "warm-cache",
            ..sample(
                repository,
                &[
                    "imagify",
                    "branch:develop",
                    "<SCRATCH>/out",
                    "--warm-cache",
                    "--ver",
                    "1.2.3",
                ],
            )
        },
        Sample {
            case: "warm-cache-off",
            ..sample(
                uncached,
                &[
                    "imagify",
                    "branch:develop",
                    "--warm-cache",
                    "--ver",
                    "1.2.3",
                ],
            )
        },
        Sample {
            case: "from-cache",
            ..sample(warmed, FROM_CACHE)
        },
        Sample {
            case: "php-differs",
            ..sample(for_older_php, FROM_CACHE)
        },
        Sample {
            case: "container-advice",
            ..sample(for_older_php_with_docker, FROM_CACHE)
        },
        Sample {
            case: "container",
            ..sample(in_container, IN_CONTAINER)
        },
        Sample {
            case: "container-without-limits",
            ..sample(in_podman_without_limits, IN_CONTAINER)
        },
        Sample {
            case: "container-from-cache",
            ..sample(cached_in_container, IN_CONTAINER)
        },
        Sample {
            case: "container-unavailable",
            exit: 1,
            ..sample(stopped_engine, IN_CONTAINER)
        },
        Sample {
            case: "container-failed",
            exit: 1,
            ..sample(without_image, IN_CONTAINER)
        },
        Sample {
            case: "container-cut-off",
            exit: 1,
            ..sample(behind_a_relay, IN_CONTAINER)
        },
        Sample {
            case: "container-mounts-twice",
            exit: 1,
            ..sample(in_podman_with_mounts, IN_CONTAINER)
        },
        Sample {
            case: "container-private-libraries",
            ..sample(
                foreign_backwpup,
                &[
                    "backwpup",
                    "develop",
                    "<SCRATCH>/out",
                    "--repo",
                    "<SCRATCH>/repo",
                    "--trust-fork",
                    "--ver",
                    "1.2.3",
                    "--variants",
                    "pro-en",
                    "--container",
                ],
            )
        },
        Sample {
            case: "failed",
            exit: 1,
            ..sample(
                broken,
                &[
                    "imagify",
                    "HEAD",
                    "--repo",
                    "<SCRATCH>/repo",
                    "--trust-fork",
                    "--ver",
                    "2.0.0",
                ],
            )
        },
        Sample {
            case: "unusable-output",
            exit: 1,
            ..sample(
                repository,
                &[
                    "imagify",
                    "branch:develop",
                    "<SCRATCH>/repo/imagify.php",
                    "--ver",
                    "1.2.3",
                ],
            )
        },
        Sample {
            case: "not-approved",
            exit: 1,
            ..sample(
                repository,
                &["imagify", "develop", "--repo", "<SCRATCH>/repo"],
            )
        },
        Sample {
            case: "refused-version",
            exit: 1,
            ..sample(repository, &["imagify", "develop", "--ver", "2 0"])
        },
        Sample {
            case: "license",
            ..sample(
                licensed,
                &[
                    "wp-rocket",
                    "branch:develop",
                    "<SCRATCH>/out",
                    "--ver",
                    "3.23.5",
                    "--license",
                    "reseller",
                ],
            )
        },
        Sample {
            case: "default-license-not-used",
            ..sample(
                with_default_license,
                &[
                    "wp-rocket",
                    "branch:develop",
                    "<SCRATCH>/out",
                    "--ver",
                    "3.23.5",
                ],
            )
        },
        Sample {
            // The key typed as the name: it is not repeated.
            case: "license-unknown",
            exit: 1,
            ..sample(licensed, &["wp-rocket", "branch:develop", "--license", KEY])
        },
        Sample {
            // The key typed for the version: it is not repeated.
            case: "license-key-typed",
            exit: 1,
            ..sample(
                licensed,
                &[
                    "wp-rocket",
                    "branch:develop",
                    "--ver",
                    KEY,
                    "--license",
                    "reseller",
                ],
            )
        },
    ],
)];

/// A build that needs nothing but [`warmed`]'s cache.
const FROM_CACHE: &[&str] = &[
    "imagify",
    "branch:develop",
    "<SCRATCH>/out",
    "--ver",
    "1.2.3",
];

/// The same in a container.
const IN_CONTAINER: &[&str] = &[
    "imagify",
    "branch:develop",
    "<SCRATCH>/out",
    "--ver",
    "1.2.3",
    "--container",
];

/// The packaging script of [`repository`]: it writes the zip it is asked for.
const SCRIPT: &str = "echo packing $1\n\
    mkdir -p generatedpackages && printf 'not a zip' > \"generatedpackages/$1\"\n";

/// `<SCRATCH>/repo`: a repository with the branch `develop` of an Imagify
/// 1.2.3, always the same commit. It is GitHub's to git, so a build of
/// `branch:develop` with a version asks nobody else.
fn repository() -> Option<Scene> {
    packaged_by(SCRIPT)
}

/// [`repository`], with a new file and a zip that holds a license key, going
/// by its name.
fn with_licensed_zip() -> Option<Scene> {
    let scene = repository()?;
    let repo = scene.sandbox().scratch().join("repo");
    fs::write(repo.join("new.php"), "<?php\n").expect("file");
    let zip = "wp-rocket-3.23.5-licensed-reseller.zip";
    fs::write(repo.join(zip), "not a zip").expect("zip");
    Some(scene)
}

/// The stand-in for WP Rocket ([`rocket`]) with the license `reseller`
/// stored. Its zip is always the same, whatever `zip` this machine has.
fn licensed() -> Option<Scene> {
    let scene = Scene::bare()?;
    add_licensed(&scene);
    Some(scene)
}

/// [`licensed`], with its license the default.
fn with_default_license() -> Option<Scene> {
    let scene = licensed()?;
    key::set_default(scene.sandbox());
    Some(scene)
}

/// Put [`licensed`]'s repository, tools and license into `scene`. Its zip is
/// a plugin of version 1.0.
pub fn add_licensed(scene: &Scene) {
    let sandbox = scene.sandbox();
    rocket::add_repository(sandbox);
    rocket::add_tool(sandbox, "rsync", "exit 0");
    let files = [
        (
            "wp-rocket.php",
            "<?php\n/*\nPlugin Name: WP Rocket\nVersion: 1.0\n*/\n",
        ),
        ("licence-data.php", rocket::EMPTY_LICENSE),
    ];
    // Called as `zip -r <file> …`.
    let script = format!("printf '{}' > \"$2\"", octal(&zip_of("wp-rocket", &files)));
    rocket::add_tool(sandbox, "zip", &script);
    key::store(sandbox);
}

/// [`repository`], whose script fails.
fn broken() -> Option<Scene> {
    packaged_by("echo 'cannot pack:\n  no space' >&2\nexit 3\n")
}

/// [`repository`] of a plugin that supports PHP 7.4 or later, on a system
/// that builds with PHP 8.3 ([`use_other_php`]).
fn for_older_php() -> Option<Scene> {
    let scene = repository()?;
    use_other_php(&scene);
    Some(scene)
}

/// [`for_older_php`], with a Docker that is ready.
fn for_older_php_with_docker() -> Option<Scene> {
    let scene = for_older_php()?;
    FakeEngine::install(&scene.sandbox().scratch().join("bin"), "docker").builds();
    Some(scene)
}

/// Make the plugin of `scene`'s repository support PHP 7.4 or later, and its
/// `composer` run with PHP 8.3. It says so in `<SCRATCH>/asked` too.
pub fn use_other_php(scene: &Scene) {
    let scratch = scene.sandbox().scratch();
    needs_php(scene, "7.4");
    let composer = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\n\
         echo 'PHP version 8.3.38 (/usr/bin/php8.3)' >&2\n",
        scratch.join("asked").display()
    );
    fs::write(scratch.join("bin/composer"), composer).expect("composer");
}

/// Make the plugin of `scene`'s repository support PHP `lowest` or later.
pub fn needs_php(scene: &Scene, lowest: &str) {
    let repo = scene.sandbox().scratch().join("repo");
    let plugin = repo.join("imagify.php");
    let source = fs::read_to_string(&plugin).expect("plugin");
    let header = format!(" * Requires PHP: {lowest}\n */\n");
    fs::write(plugin, source.replacen(" */\n", &header, 1)).expect("plugin");
    let message = format!("PHP {lowest}");
    git(&repo, &["commit", "-q", "-a", "-m", &message]);
}

/// The warning of a build in [`for_older_php`].
pub const OTHER_PHP: &str = "This system builds with PHP 8.3, and imagify supports PHP 7.4 or \
    later: Composer may pick libraries that need the newer PHP, and then the plugin fails on \
    sites with an older one.";

/// [`repository`], once the cache has a build of it.
fn warmed() -> Option<Scene> {
    let scene = repository()?;
    let args = ["build", FROM_CACHE[0], FROM_CACHE[1], "--warm-cache"];
    let args = [&args[..], &["--ver", "1.2.3"]].concat();
    assert_exit(&scene.run("build", &args, Stderr::Open), 0);
    Some(scene)
}

/// [`repository`], whose script makes a zip that can be used, and a Docker
/// without images that builds.
fn in_container() -> Option<Scene> {
    let main = "<?php\n/*\nPlugin Name: Imagify\nVersion: 1.2.3\n*/\n";
    let scene = packaged_by(&script_of(&zip_of("imagify", &[("imagify.php", main)])))?;
    needs_php(&scene, "7.4");
    FakeEngine::install(&scene.sandbox().scratch().join("bin"), "docker").builds();
    Some(scene)
}

/// [`in_container`], with a Podman without control groups instead, as in a
/// Podman machine on WSL 2.
fn in_podman_without_limits() -> Option<Scene> {
    let scene = in_container()?;
    let bin = scene.sandbox().scratch().join("bin");
    fs::remove_file(bin.join("docker")).expect("the other engine");
    let podman = FakeEngine::install(&bin, "podman");
    podman.builds();
    let refuses =
        "case \"$*\" in *--pids-limit*) limit=pids ;; *--memory*) limit=memory ;; *) limit= ;; esac
        [ -z \"$limit\" ] || fail \"crun: controller \\`$limit\\` is not available\" 126
        case \"$*\" in *keeper*) hold ready ;; *) hold up ;; esac";
    podman.answer("run", refuses);
    Some(scene)
}

/// [`in_container`], with a Docker that has downloaded too much to make the
/// image.
fn without_image() -> Option<Scene> {
    let scene = in_container()?;
    let limit = "echo 'toomanyrequests: You have reached your pull rate limit' >&2; exit 1";
    let pull = scene.sandbox().scratch().join("bin/docker.d/answers/pull");
    fs::write(pull, limit).expect("an answer");
    Some(scene)
}

/// [`in_container`], with something in between that ends the connection to the
/// Docker while the first step runs: its program then ends with 0.
fn behind_a_relay() -> Option<Scene> {
    let scene = in_container()?;
    let answers = scene.sandbox().scratch().join("bin/docker.d/answers");
    let exec = fs::read_to_string(answers.join("exec")).expect("its answer");
    let cut = "case \"$*\" in *\" CI=1 \"*) exit 0 ;; esac\n";
    fs::write(answers.join("exec"), [cut, &exec].concat()).expect("an answer");
    Some(scene)
}

/// [`in_container`], with a Podman instead whose settings mount something where
/// apvm does.
fn in_podman_with_mounts() -> Option<Scene> {
    let scene = in_podman_without_limits()?;
    let run = scene.sandbox().scratch().join("bin/podman.d/answers/run");
    let refuses = "case \"$*\" in *keeper*)
            echo 'Error: /dev/shm: duplicate mount destination' >&2; exit 125 ;;
        *) hold up ;; esac";
    fs::write(run, refuses).expect("an answer");
    Some(scene)
}

/// [`in_container`], once the cache has a build of it. The Docker is gone.
fn cached_in_container() -> Option<Scene> {
    let scene = in_container()?;
    let args = [&["build"], IN_CONTAINER, &["--warm-cache"]].concat();
    assert_exit(&scene.run("build", &args, Stderr::Open), 0);
    let docker = scene.sandbox().scratch().join("bin/docker");
    fs::remove_file(docker).expect("the engine");
    Some(scene)
}

/// A repository of BackWPup that is not the plugin's own, a Docker that builds,
/// and stand-ins for the build's tools and for the private libraries on GitHub.
fn foreign_backwpup() -> Option<Scene> {
    let scene = Scene::bare()?;
    add_foreign_backwpup(&scene, "1.2.3");
    Some(scene)
}

/// Put what [`foreign_backwpup`] has into `scene`. The build is always the
/// variant `pro-en` of `version`.
pub fn add_foreign_backwpup(scene: &Scene, version: &str) {
    scene.without_gh();
    let sandbox = scene.sandbox();
    let scratch = sandbox.scratch();
    let main = format!(
        "<?php\n/*\nPlugin Name: BackWPup Pro\nVersion: {version}\nRequires PHP: 7.4\n*/\n"
    );
    let main = main.as_str();
    let repo = scratch.join("repo");
    commit_all(
        &repo,
        &[
            ("backwpup.php", main),
            ("composer.json", "{}\n"),
            ("composer.lock", "{\"packages\":[]}\n"),
        ],
        "BackWPup",
    );

    let mut config = String::new();
    for library in ["archiver", "restore-shared", "shared"] {
        let name = format!("backwpup-{library}");
        let copy = scratch.join(&name);
        commit_all(&copy, &[("composer.json", "{}\n")], library);
        config += &format!(
            "[url \"file://{}\"]\n\tinsteadOf = https://github.com/wp-media/{name}.git\n",
            copy.display()
        );
    }
    fs::write(sandbox.home().join(".gitconfig"), config).expect("git's config");
    let token = ["config", "set", "token", &format!("ghp_{}", "x".repeat(36))];
    assert_exit(&scene.run("config", &token, Stderr::Open), 0);

    let edition = "<?php const WC_API_URL = 'https://backwpup.com/';\n";
    let files = [
        // The fake WP-CLI expects this name of a plugin's main file
        ("backwpup-pro.php", main),
        ("inc/Pro/License/License.php", edition),
    ];
    let zip = octal(&zip_of("backwpup-pro", &files));
    let gulp = format!(
        "case \"$*\" in *'gulp pro '*) printf '{zip}' >backwpup-pro-en-{version}-abcd1234.zip ;; esac"
    );
    for (tool, script) in [("composer", "exit 0"), ("npm", "exit 0"), ("npx", &gulp)] {
        rocket::add_tool(sandbox, tool, script);
    }
    FakeEngine::install(&scratch.join("bin"), "docker").builds();
}

/// Make a repository at `repo` whose branch `develop` has one commit with
/// `files`.
fn commit_all(repo: &Path, files: &[(&str, &str)], message: &str) {
    fs::create_dir_all(repo).expect("repository");
    for (name, content) in files {
        fs::write(repo.join(name), content).expect("a file");
    }
    git(repo, &["init", "-q", "-b", "develop"]);
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", message]);
}

/// [`repository`], with a Docker that does not run.
fn stopped_engine() -> Option<Scene> {
    let scene = repository()?;
    needs_php(&scene, "7.4");
    let docker = FakeEngine::install(&scene.sandbox().scratch().join("bin"), "docker");
    docker.answer("ps", "echo 'Cannot connect to the daemon' >&2; exit 1");
    Some(scene)
}

/// [`repository`], with the cache off.
fn uncached() -> Option<Scene> {
    let scene = repository()?;
    let args = ["config", "set", "cache", "false"];
    assert_exit(&scene.run("config", &args, Stderr::Open), 0);
    Some(scene)
}

/// [`repository`], with `script` to package it.
fn packaged_by(script: &str) -> Option<Scene> {
    let scene = Scene::bare()?;
    add_repository(&scene, script);
    Some(scene)
}

/// A packaging script that writes the file `zip`. The bytes are in the
/// script, as a test machine may have no tool to make a zip.
pub fn script_of(zip: &[u8]) -> String {
    let bytes = octal(zip);
    format!("mkdir -p generatedpackages && printf '{bytes}' > \"generatedpackages/$1\"\n")
}

/// `bytes` as `printf` of a shell takes them.
fn octal(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("\\{byte:03o}")).collect()
}

/// Make [`repository`] and the tools of its build in `scene`, with `script`
/// to package it.
pub fn add_repository(scene: &Scene, script: &str) {
    scene.without_gh();
    let tools = scene.sandbox().scratch().join("bin");
    for tool in ["composer", "npm", "curl", "rsync", "zip"] {
        let tool = tools.join(tool);
        fs::write(&tool, "#!/bin/sh\nexit 1\n").expect("tool");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("executable");
    }

    let repo = scene.sandbox().scratch().join("repo");
    fs::create_dir_all(repo.join("bin")).expect("repository");
    let header = "<?php\n/**\n * Plugin Name: Imagify\n * Version: 1.2.3\n */\n\
                  define( 'IMAGIFY_VERSION', '1.2.3' );\n";
    fs::write(repo.join("imagify.php"), header).expect("plugin");
    fs::write(repo.join("bin/build-zip.sh"), script).expect("script");
    git(&repo, &["init", "-q", "-b", "develop"]);
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "Imagify"]);

    let github = "https://github.com/wp-media/imagify-plugin.git";
    let config = format!(
        "[url \"file://{}\"]\n\tinsteadOf = {github}\n",
        repo.display()
    );
    fs::write(scene.sandbox().home().join(".gitconfig"), config).expect("git's config");
}

/// The arguments of a trusted build of [`repository`], then `more`.
fn trusted<'a>(more: &[&'a str]) -> Vec<&'a str> {
    let args = [
        "build",
        "imagify",
        "develop",
        "<SCRATCH>/out",
        "--repo",
        "<SCRATCH>/repo",
        "--trust-fork",
    ];
    [&args[..], more].concat()
}

/// The messages of the notices of `kind` in `document`.
pub fn told(document: &Value, kind: &str) -> Vec<String> {
    let notices = document["notices"].as_array().cloned().unwrap_or_default();
    let of_kind = notices.iter().filter(|notice| notice["kind"] == kind);
    of_kind
        .map(|notice| notice["message"].as_str().expect("text").to_string())
        .collect()
}

#[test]
fn stderr_has_what_the_text_output_prints_before_its_summary() {
    for more in [&["--ver", "2.0.0"][..], &["--verbose"]] {
        let run = |more: &[&str]| {
            let scene = repository().expect("scene");
            let out = scene.run("build", &trusted(more), Stderr::Open);
            assert_exit(&out, 0);
            (scene.named(&stdout(&out)), scene.named(&stderr(&out)))
        };
        let (text, text_errors) = run(more);
        let (document, errors) = run(&[more, &["--json"]].concat());
        assert!(document.starts_with("{\n  \"schema\": 1,"), "{document}");
        let (before, _) = text.split_once("\n\nBuild complete").expect("a summary");
        assert!(before.contains("  Output: <SCRATCH>/out"), "{before}");
        for line in before.lines().chain(text_errors.lines()) {
            assert!(errors.lines().any(|it| it == line), "{line:?}:\n{errors}");
        }
        assert!(!errors.contains("Build complete"), "{errors}");
    }
}

#[test]
fn another_php_is_told_once_per_build_and_never_when_nothing_is_built() {
    let (cached, warm) = ([&["build"], FROM_CACHE].concat(), warm(&[]));
    let clone = trusted(&["--ver", "1.2.3"]);
    for (args, mark) in [
        (&cached, "⚠ "),
        (&warm, "⚠ "),
        (&clone, "⚠ "),
        (&[&clone[..], &["--verbose"]].concat(), "  ⚠ "),
    ] {
        let scene = for_older_php().expect("scene");
        let told = |more: &[&str]| {
            let out = scene.run("build", &[&args[..], more].concat(), Stderr::Open);
            assert_exit(&out, 0);
            let errors = stderr(&out);
            let warned = format!("{mark}{OTHER_PHP}");
            assert!(!stdout(&out).contains(OTHER_PHP), "{}", stdout(&out));
            assert_eq!(
                errors.matches(OTHER_PHP).count(),
                errors.lines().filter(|line| *line == warned).count(),
                "{errors}"
            );
            errors.matches(OTHER_PHP).count()
        };
        assert_eq!(told(&[]), 1, "{args:?}");
        // Now cached, but for a local repository.
        let again = usize::from(args.contains(&"--repo"));
        assert_eq!(told(&[]), again, "{args:?}");
        let asked = scene.sandbox().scratch().join("asked");
        let asked = fs::read_to_string(asked).expect("composer was asked");
        assert_eq!(asked.lines().count(), 1 + again, "{asked}");
    }
}

/// The arguments of a warm of [`repository`], then `more`.
fn warm<'a>(more: &[&'a str]) -> Vec<&'a str> {
    let args = ["build", FROM_CACHE[0], FROM_CACHE[1], "--warm-cache"];
    [&args[..], &["--ver", "1.2.3"], more].concat()
}

/// [`repository`], with a cache database that is none.
fn damaged() -> Option<Scene> {
    let scene = repository()?;
    let cache = scene.sandbox().cache_env_dir();
    fs::create_dir_all(&cache).expect("cache");
    fs::write(cache.join("apvm.db"), "not a database").expect("database");
    Some(scene)
}

/// [`warmed`], with a file where the cache keeps Imagify's builds: they are
/// gone and none can be stored.
fn blocked() -> Option<Scene> {
    let scene = warmed()?;
    let builds = scene.sandbox().cache_env_dir().join("imagify");
    fs::remove_dir_all(&builds).expect("cached builds");
    fs::write(&builds, "").expect("file");
    Some(scene)
}

#[test]
fn a_warm_says_cached_only_when_the_cache_has_the_files() {
    let cached = ["Cache warmed: ", "Artifacts (now cached):"];
    let not_cached = ["Cache not warmed: ", "Artifacts (not cached):"];
    for (scene, texts, summary) in [
        (repository as fn() -> _, cached, "1 built (now cached)"),
        (warmed, cached, "already fully cached"),
        (uncached, not_cached, "1 built (not cached)"),
        (damaged, not_cached, "1 built (not cached)"),
        (blocked, not_cached, "1 built (not cached)"),
    ] {
        let is_cached = texts == cached;
        // Each run has its own scene: the first one changes the cache.
        let new_scene = || scene().expect("scene");
        let out = new_scene().run("build", &warm(&[]), Stderr::Open);
        assert_exit(&out, 0);
        let text = stdout(&out);
        for part in texts {
            assert!(text.contains(part), "no {part:?}:\n{text}");
        }
        let last = text.lines().last();
        assert_eq!(last, Some(&*format!("  Summary: {summary}")), "{text}");
        assert_eq!(text.contains("now cached"), is_cached, "{text}");
        // Why, next to it: a warning.
        assert_eq!(stderr(&out).contains('⚠'), !is_cached, "{}", stderr(&out));

        let out = new_scene().run("build", &warm(&["--json"]), Stderr::Open);
        assert_exit(&out, 0);
        let document = json(&out);
        let path = &document["artifacts"][0]["path"];
        assert_eq!(path.is_string(), is_cached, "{document}");
        assert_eq!(told(&document, "build").is_empty(), is_cached, "{document}");
    }
}

#[test]
fn an_unusable_output_directory_is_named_once_with_the_reason() {
    let zip = "imagify-1.2.3.zip";
    // A new scene, whose cache has the build when `is_cached`, with a file,
    // and a directory where the zip goes: failures that root has too.
    let new_scene = |is_cached: bool| {
        let scene = if is_cached { warmed() } else { repository() };
        let scene = scene.expect("scene");
        let scratch = scene.sandbox().scratch().to_path_buf();
        fs::write(scratch.join("file"), "").expect("file");
        fs::create_dir_all(scratch.join("out").join(zip).join("x")).expect("directory");
        scene
    };
    let created = "Failed to create output directory";
    for (output, message) in [
        (
            "file",
            format!("{created} '<SCRATCH>/file': File exists (os error 17)"),
        ),
        (
            "file/a\n\u{1b}[31m",
            format!(
                "{created} '<SCRATCH>/file/a\\u{{a}}\\u{{1b}}[31m': Not a directory (os error 20)"
            ),
        ),
        (
            "out",
            format!("Failed to write artifact '<SCRATCH>/out/{zip}': Is a directory (os error 21)"),
        ),
    ] {
        let message = format!("IO error: {message}");
        let output = format!("<SCRATCH>/{output}");
        let github = ["build", FROM_CACHE[0], FROM_CACHE[1], &output];
        let github = [&github[..], &["--ver", "1.2.3"]].concat();
        let repo = ["--repo", "<SCRATCH>/repo", "--trust-fork"];
        let local = [&["build", "imagify", "HEAD", &output][..], &repo[..]].concat();
        for (args, is_cached) in [(&github, false), (&github, true), (&local, false)] {
            let scene = new_scene(is_cached);
            let out = scene.run("build", args, Stderr::Open);
            assert_exit(&out, 1);
            let errors = scene.named(&stderr(&out));
            let last = errors.lines().last();
            assert_eq!(last, Some(&*format!("Error: {message}")), "{errors}");

            let scene = new_scene(is_cached);
            let args = [&args[..], &["--json"]].concat();
            let out = scene.run("build", &args, Stderr::Open);
            assert_exit(&out, 1);
            let document = json(&out);
            assert_eq!(document["error"]["code"], "build_failed");
            let told = document["error"]["message"].as_str().expect("a message");
            assert_eq!(scene.named(told), message);
        }
    }
}

#[test]
fn a_build_stopped_at_a_limit_says_how_to_raise_it() {
    let scene = packaged_by("sleep 30\n").expect("scene");
    let args = trusted(&["--step-timeout", "2", "--json"]);
    let out = scene.run("build", &args, Stderr::Open);
    assert_exit(&out, 1);
    let document = json(&out);
    assert_eq!(document["error"]["code"], "build_timed_out");
    let advice = "advice: raise the limit with --step-timeout <SECS>";
    assert_eq!(told(&document, "hint"), [advice]);
    let errors = stderr(&out);
    let last: Vec<&str> = errors.lines().rev().take(2).collect();
    assert!(
        last[0].starts_with("Error: The build was stopped: step '"),
        "{errors}"
    );
    assert_eq!(last[1], advice, "{errors}");
}

/// [`repository`], whose packaging script waits for `<SCRATCH>/go` once it
/// has made `<SCRATCH>/packing` (for half a minute at most).
fn held_up() -> Option<Scene> {
    let scene = repository()?;
    let scratch = scene.sandbox().scratch().display().to_string();
    let script = format!(
        ": > '{scratch}/packing'\n\
         i=0; while [ ! -e '{scratch}/go' ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i + 1)); done\n\
         {SCRIPT}"
    );
    let repo = scene.sandbox().scratch().join("repo");
    fs::write(repo.join("bin/build-zip.sh"), script).expect("script");
    git(&repo, &["commit", "-q", "-a", "-m", "Hold up"]);
    Some(scene)
}

/// Wait until `happened`, or fail after 20 s.
fn until(what: &str, happened: impl Fn() -> bool) {
    let start = Instant::now();
    while !happened() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// When somebody last took a build lock of `scene`'s cache.
fn last_locked(scene: &Scene) -> Option<SystemTime> {
    let locks = fs::read_dir(scene.sandbox().cache_env_dir().join(".apvm-locks")).ok()?;
    let times = locks.flatten().filter_map(|lock| lock.metadata().ok());
    times.filter_map(|lock| lock.modified().ok()).max()
}

/// Run [`FROM_CACHE`] with `more` while another process makes that build, and
/// once again when both are done.
///
/// # Returns
///
/// The run that waited, and the one that found everything cached.
fn beside_another_build(scene: &Scene, more: &[&str]) -> (Output, Output) {
    let args = [&["build"][..], FROM_CACHE, more].concat();
    let run = || scene.run("build", &args, Stderr::Open);
    let scratch = scene.sandbox().scratch();
    let waited = std::thread::scope(|scope| {
        let other = scope.spawn(|| scene.run("build", &warm(&[]), Stderr::Open));
        until("the other build packs", || scratch.join("packing").exists());
        let waits = scope.spawn(run);
        // Each question whether to wait takes a lock for a moment. Whoever
        // asks twice was told to wait.
        for question in ["the first question", "the second question"] {
            let before = last_locked(scene);
            until(question, || last_locked(scene) > before);
        }
        fs::write(scratch.join("go"), "").expect("go");
        assert_exit(&other.join().expect("the other build"), 0);
        waits.join().expect("the build that waits")
    });
    (waited, run())
}

#[test]
fn a_build_that_waits_for_another_shows_it_only_with_verbose() {
    for more in [
        &[][..],
        &["--json"],
        &["--verbose"],
        &["--verbose", "--json"],
    ] {
        let scene = held_up().expect("scene");
        let (waited, cached) = beside_another_build(&scene, more);
        assert_exit(&waited, 0);
        assert_eq!(stdout(&waited), stdout(&cached), "{more:?}");
        if more.contains(&"--json") {
            let document = json(&waited);
            assert_eq!(document["artifacts"][0]["origin"], "cache", "{document}");
            assert!(document.get("notices").is_none(), "{document}");
        }
        let (waited, cached) = (stderr(&waited), stderr(&cached));
        if !more.contains(&"--verbose") {
            assert_eq!(waited, cached, "{more:?}");
            continue;
        }
        // One line for the wait, and one for the second look in the cache.
        let mut lines: Vec<_> = waited.lines().collect();
        let wait = "[Waiting for another build] Waiting for another build of imagify v1.2.3 @ ";
        let at = lines.iter().position(|line| line.starts_with(wait));
        let at = at.unwrap_or_else(|| panic!("no wait: {waited}"));
        assert!(lines[at - 1].starts_with("[Checking cache] "), "{waited}");
        assert_eq!(lines[at + 1], lines[at - 1], "{waited}");
        lines.drain(at..=at + 1);
        assert_eq!(lines, cached.lines().collect::<Vec<_>>());
    }
}

/// [`repository`], with a `git` that never answers (it gives up after half a
/// minute, so that a test without a limit fails). It records its process and
/// the one it starts in `<SCRATCH>/pids`.
fn unanswered() -> Option<Scene> {
    let scene = repository()?;
    let scratch = scene.sandbox().scratch();
    let pids = scratch.join("pids");
    let pids = pids.display();
    let script =
        format!("#!/bin/sh\necho $$ >> '{pids}'\nsleep 30 &\necho $! >> '{pids}'\nwait\nexit 1\n");
    let git = scratch.join("bin/git");
    fs::write(&git, script).expect("git");
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).expect("executable");
    Some(scene)
}

/// Run a build of [`unanswered`] with a limit of 3 s set by `option`, and
/// check that it ends as `stopped` says, with nothing of `git` left.
fn check_unanswered(option: &str, stopped: &str, is_json: bool) {
    let scene = unanswered().expect("scene");
    let error = format!("Error: The build was stopped: {stopped}");
    let raise = format!("{option} <SECS>");
    let json_flag: &[&str] = if is_json { &["--json"] } else { &[] };
    let args = trusted(&[&[option, "3"], json_flag].concat());

    let out = scene.run("build", &args, Stderr::Open);

    assert_exit(&out, 1);
    if is_json {
        let document = json(&out);
        let advice = format!("advice: raise the limit with {raise}");
        assert_eq!(document["error"]["code"], "build_timed_out");
        assert_eq!(told(&document, "hint"), [&*advice]);
        assert_eq!(stderr(&out), format!("{advice}\n{error}\n"));
    } else {
        assert_eq!(stdout(&out), "", "nothing was started");
        assert_eq!(stderr(&out), format!("{error} (raise it with {raise})\n"));
    }
    let pids = fs::read_to_string(scene.sandbox().scratch().join("pids")).expect("pids");
    let pids: Vec<&str> = pids.lines().collect();
    assert_eq!(pids.len(), 2, "one git, and the process it started");
    assert!(pids.iter().all(|pid| stops_soon(pid)), "{pids:?} go on");
}

#[test]
fn a_clone_that_cannot_be_opened_in_time_ends_the_build_and_its_processes() {
    let step = "step 'resolve the reference' did not finish within 3 s";
    let build = "it did not finish within 3 s";
    // Each waits for its limit: at the same time.
    std::thread::scope(|scope| {
        for (option, stopped) in [("--step-timeout", step), ("--timeout", build)] {
            for is_json in [false, true] {
                scope.spawn(move || check_unanswered(option, stopped, is_json));
            }
        }
    });
}

/// Prints every token it can find on stderr and fails: those of the
/// environment, alone and as git sends them, and apvm's own configuration.
const LEAKS: &str = "sent() { printf 'x-access-token:%s' \"$1\" | base64 | tr -d '\\n'; }\n\
    echo \"A=$GITHUB_TOKEN B=$GH_TOKEN C=$(sent \"$GITHUB_TOKEN\")\" >&2\n\
    cat \"$HOME/.apvm/config.json\" >&2\n\
    exit 1\n";

#[test]
fn a_token_a_script_prints_is_shown_and_logged_nowhere() {
    let Some(scene) = Scene::site("imagify active") else {
        return;
    };
    add_repository(&scene, LEAKS);
    let sandbox = scene.sandbox();
    // Trusted as the plugin's own repository: its scripts get the tokens.
    let repo = sandbox.scratch().join("repo");
    let origin = "https://github.com/wp-media/imagify-plugin";
    git(&repo, &["remote", "add", "origin", origin]);
    let own = "ghp_FAKEOWNFAKEOWN12";
    assert_exit(&sandbox.run(&["config", "set", "token", own]), 0);

    let tokens = ["ghp_FAKEFAKEFAKEFAKE1234", "gho_FAKEOTHERFAKE5678"];
    // What the base64 of `x-access-token:<token>` starts with.
    let sent = "eC1hY2Nlc3MtdG9rZW46";
    let repo = repo.to_str().expect("UTF-8");
    let path = sandbox.path_after(&sandbox.scratch().join("bin"));
    let source = ["imagify", "HEAD", "--repo", repo];
    let install = [&["wp", "install", "-s", "lab", "-y"], &source[..]].concat();
    let mut shown = Vec::new();
    for command in [
        [&["build"], &source[..]].concat(),
        [&["build", "--json"], &source[..]].concat(),
        [&["build", "--verbose"], &source[..]].concat(),
        install,
    ] {
        let out = sandbox.run_with_env(
            &command,
            &[
                ("GITHUB_TOKEN", tokens[0].as_ref()),
                ("GH_TOKEN", tokens[1].as_ref()),
                ("PATH", path.as_ref()),
            ],
        );
        assert_exit(&out, 1);
        shown.push(format!("{command:?}: {}{}", stdout(&out), stderr(&out)));
    }
    let logs = sandbox.home().join(".apvm/logs");
    let files = scene.files().into_iter();
    let logged = files.filter(|(file, _)| file.starts_with(&logs));
    let logged: Vec<u8> = logged
        .flat_map(|(_, text)| text.unwrap_or_default())
        .collect();
    shown.push(String::from_utf8(logged).expect("a UTF-8 log"));

    for text in shown {
        assert!(
            text.contains("A=[REDACTED] B=[REDACTED] C=[REDACTED]"),
            "{text}"
        );
        assert!(text.contains("github_token"), "{text}");
        for secret in [own, tokens[0], tokens[1], sent] {
            assert!(!text.contains(secret), "{secret} is in {text}");
        }
    }
}
