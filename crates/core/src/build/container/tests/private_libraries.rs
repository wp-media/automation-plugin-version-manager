//! Builds of a plugin with private libraries, which come from a stand-in for
//! github.com: the real git, sent to repositories of this machine.

use serde_json::{Value, json};

use super::*;
use crate::git::testutil::{commit_change, files_containing, git_stdout, set_pull_head};

/// Fake.
pub(crate) const TOKEN: &str = "fake-token-of-apvm";

/// The libraries of the stand-in.
pub(crate) const LIBRARIES: &[PrivateLibrary] = &[
    PrivateLibrary {
        package: "inpsyde/lib",
        repo: "apvm-stand-in/lib",
    },
    PrivateLibrary {
        package: "inpsyde/lib-more",
        repo: "apvm-stand-in/lib-more",
    },
];

/// A `composer.lock` with `packages`.
fn lock(packages: &[Value]) -> String {
    json!({
        // Of no composer.json: Composer only warns
        "content-hash": "0123456789abcdef0123456789abcdef",
        "packages": packages,
        "packages-dev": [],
        "aliases": [],
        "minimum-stability": "stable",
        "stability-flags": {"inpsyde/lib": 20},
        "prefer-stable": false,
        "prefer-lowest": false,
        "platform": {},
        "platform-dev": {},
    })
    .to_string()
}

/// What is told while they are fetched.
const STEP: &str = "Fetching the private libraries";

/// The names of the branches and tags in a copy.
const LIST: &str = "for lib in /work/private/*.git; do git --git-dir=\"$lib\" for-each-ref \
                    --format='%(refname)' >>/work/refs; done";

/// A github.com with [`LIBRARIES`], for the `git` that is first on the `PATH`.
pub(crate) struct GitHubStandIn {
    /// Its repositories, `<owner>/<name>.git`.
    repos: PathBuf,
    /// The `git`.
    git: PathBuf,
}

impl GitHubStandIn {
    /// Set it up. Each library has the branches `main`, its default, and `next`,
    /// the tag `1.0` and pull request 7.
    pub(crate) fn new(tools: &StandIns) -> Self {
        let repos = tools.dir().join("github");
        for library in LIBRARIES {
            let repo = repos.join(format!("{}.git", library.repo));
            std::fs::create_dir_all(&repo).unwrap();
            git(&repo, &["init", "--quiet", "--initial-branch=main"], DATE);
            let composer = format!("{{\"name\":\"{}\"}}\n", library.package);
            std::fs::write(repo.join("composer.json"), composer).unwrap();
            git(&repo, &["add", "composer.json"], DATE);
            commit_change(&repo, "one", DATE);
            git(&repo, &["tag", "1.0"], DATE);
            commit_change(&repo, "two", DATE);
            git(&repo, &["checkout", "--quiet", "-b", "next"], DATE);
            commit_change(&repo, "not published", DATE);
            git(&repo, &["checkout", "--quiet", "main"], DATE);
            set_pull_head(&repo, 7, "of others");
        }
        let script = format!(
            r#"case "$*" in *https://github.com/apvm-stand-in/*)
	echo "$*" >>"$0.asked"
	if env | grep -qF '{}'; then echo held >>"$0.held"; fi
	if [ -e "$0.hangs" ]; then echo $$ >>"$0.pids"; exec sleep 60; fi
	# What a user may have configured
	set -- -c core.logAllRefUpdates=always -c fetch.prune=true -c fetch.pruneTags=true \
		-c fetch.writeCommitGraph=true -c fetch.unpackLimit=1000 -c safe.bareRepository=explicit "$@" ;;
esac
PATH=${{PATH#*:}}
export PATH
exec git -c "url.file://{}/apvm-stand-in/.insteadOf=https://github.com/apvm-stand-in/" "$@""#,
            crate::git::credential(TOKEN),
            repos.display()
        );
        tools.put("git", &script);
        let git = tools.dir().join("git");
        Self { repos, git }
    }

    /// Its file with this ending beside the `git`.
    fn file(&self, ending: &str) -> PathBuf {
        self.git.with_extension(ending)
    }

    /// What git was asked about its repositories, each `<command> <repository>`.
    pub(crate) fn asked(&self) -> Vec<String> {
        let short = |line: String| {
            let words: Vec<&str> = line.split(' ').collect();
            let command = words.iter().find(|w| ["ls-remote", "fetch"].contains(w));
            let repo = words
                .last()
                .unwrap()
                .trim_start_matches("https://github.com/");
            format!("{} {repo}", command.unwrap_or(&"?"))
        };
        lines(&self.file("asked")).into_iter().map(short).collect()
    }

    /// The library's entry in a `composer.lock`, as Composer writes it with a
    /// token.
    ///
    /// # Arguments
    ///
    /// * `library` - One of [`LIBRARIES`]
    /// * `version` - `dev-main` or `1.0`
    fn locked(&self, library: &PrivateLibrary, version: &str) -> Value {
        let PrivateLibrary { package, repo } = library;
        let copy = self.repos.join(format!("{repo}.git"));
        let name = version.trim_start_matches("dev-");
        let commit = git_stdout(&copy, &["rev-parse", name]);
        let zip = format!("https://api.github.com/repos/{repo}/zipball/{commit}");
        json!({
            "name": package,
            "version": version,
            "source": {"type": "git", "url": format!("git@github.com:{repo}.git"), "reference": commit},
            "dist": {"type": "zip", "url": zip, "reference": commit, "shasum": ""},
            "type": "library",
        })
    }

    /// All questions for both libraries.
    pub(crate) const ALL: [&str; 4] = [
        "ls-remote apvm-stand-in/lib.git",
        "fetch apvm-stand-in/lib.git",
        "ls-remote apvm-stand-in/lib-more.git",
        "fetch apvm-stand-in/lib-more.git",
    ];
}

/// Runs the test `name` with a [`Setup`] and a github.com.
fn test(name: &str, check: impl AsyncFnOnce(Setup, GitHubStandIn) + Send + 'static) {
    in_child(module_path!(), name, |tools| {
        let github = GitHubStandIn::new(&tools);
        check_with(&tools, async |setup: Setup| check(setup, github).await);
    });
}

/// A plugin that needs [`LIBRARIES`] and runs `steps`.
fn needing(steps: impl Into<Vec<&'static str>>) -> Scripted {
    Scripted {
        libraries: LIBRARIES,
        ..Scripted::new(steps)
    }
}

impl Setup {
    /// The build of `builder` with a token.
    fn with_token<'a>(&'a self, builder: &'a dyn Builder) -> CheckedOut<'a> {
        CheckedOut {
            token: Some(TOKEN),
            ..self.spec(builder)
        }
    }

    /// What a step wrote into `name` in `/work`.
    fn written(&self, name: &str) -> String {
        std::fs::read_to_string(self.work(name)).unwrap()
    }

    /// The names in the build's workspace.
    fn workspace_names(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.workspace.path()).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// The events about the fetching, and those around it.
fn told_until_steps(setup: &Setup) -> Vec<String> {
    let told = setup.told().into_iter();
    told.take_while(|event| !event.starts_with("Build: "))
        .collect()
}

/// The refs that [`LIST`] finds, each library's.
fn refs(names: &[&str]) -> String {
    let one: String = names.iter().map(|name| format!("refs/{name}\n")).collect();
    one.repeat(LIBRARIES.len())
}

#[test]
fn trusted_code_gets_every_branch_and_tag_after_the_engine_is_found() {
    let name = "trusted_code_gets_every_branch_and_tag_after_the_engine_is_found";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        let builder = needing([LIST, PACK]);
        setup.build(&setup.with_token(&builder), &[]).await.unwrap();

        assert_eq!(github.asked(), GitHubStandIn::ALL);
        assert_eq!(
            told_until_steps(&setup),
            [
                "PrepareContainer: Preparing the container (docker, PHP 7.4)",
                &format!("> {STEP} (apvm-stand-in/lib, apvm-stand-in/lib-more)"),
                &format!("< {STEP}"),
                "PrepareContainer done",
            ]
        );
        let all = refs(&["heads/main", "heads/next", "tags/1.0"]);
        assert_eq!(setup.written("refs"), all);
        assert_eq!(setup.delivered(), ["p-1.2.zip"]);
        // The copies are gone, and the plugin's folder has none
        let names = setup.workspace_names();
        assert!(
            !names.iter().any(|name| name.starts_with("private-")),
            "{names:?}"
        );
        let status = git_stdout(&setup.work("repo"), &["status", "--porcelain"]);
        assert_eq!(status, "");
    });
}

#[test]
fn nothing_the_user_configured_leaves_a_file_in_the_copies() {
    let name = "nothing_the_user_configured_leaves_a_file_in_the_copies";
    test(name, async |setup: Setup, _: GitHubStandIn| {
        let list = "cd /work && find private home -type f | \
                    sed 's/pack-[0-9a-f]*/pack/' >names";
        let builder = needing([list, PACK]);
        setup.build(&setup.with_token(&builder), &[]).await.unwrap();
        let written = setup.written("names");
        let mut names: Vec<_> = written.lines().collect();
        names.sort_unstable();
        let of = |lib: &str| {
            let names = [
                "HEAD",
                "config",
                "objects/pack/pack.idx",
                "objects/pack/pack.pack",
            ];
            let names = names.into_iter().chain(["packed-refs"]);
            names
                .map(|name| format!("private/{lib}.git/{name}"))
                .collect::<Vec<_>>()
        };
        let mut expected = vec!["home/.gitconfig".into()];
        expected.extend(of("lib-more"));
        expected.extend(of("lib"));
        assert_eq!(names, expected);
    });
}

#[test]
fn other_code_is_warned_about_once_and_gets_fewer_branches() {
    let name = "other_code_is_warned_about_once_and_gets_fewer_branches";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        // Also when the image has to be made
        std::fs::remove_file(setup.state.join("complete")).unwrap();
        let builder = needing([LIST, PACK]);
        let mut spec = setup.with_token(&builder);
        spec.strip_credentials = true;
        setup.build(&spec, &[]).await.unwrap();

        assert_eq!(github.asked(), GitHubStandIn::ALL);
        let warning = "warning: This code gets the 2 private libraries p needs, with their \
                       history, and could send them out.";
        let told = told_until_steps(&setup);
        assert_eq!(told[1], warning);
        assert_eq!(
            told[2],
            format!("> {STEP} (apvm-stand-in/lib, apvm-stand-in/lib-more)")
        );
        assert_eq!(told[3], format!("< {STEP}"));
        assert!(told[4].starts_with("image: "), "{told:?}");
        assert_eq!(told.iter().filter(|event| *event == warning).count(), 1);
        assert_eq!(setup.written("refs"), refs(&["heads/main", "tags/1.0"]));
    });
}

/// The paths of the container in git's configuration, as they are in the
/// folder that stands for it.
const HERE: &str = "sed 's#/wor[k]/#/work/#' /work/home/.gitconfig >/work/here";

/// Clones by an address that only the container's configuration can answer.
const CLONE: &str = "export GIT_CONFIG_GLOBAL=/work/here && \
                     git clone -q git@github.com:apvm-stand-in/lib.git /work/next -b next && \
                     git clone -q ssh://git@github.com/apvm-stand-in/lib-more.git /work/tag -b 1.0";

#[test]
fn a_step_finds_them_at_their_usual_address() {
    let name = "a_step_finds_them_at_their_usual_address";
    test(name, async |setup: Setup, _: GitHubStandIn| {
        let builder = needing([HERE, CLONE, PACK]);
        setup.build(&setup.with_token(&builder), &[]).await.unwrap();
        assert_eq!(setup.written("next/f"), "not published");
        assert_eq!(setup.written("tag/f"), "one");
    });
}

/// Composer's cache, and what an archive in it has.
const CACHED: &str = "cd /work/composer/cache/files && find . -type f >/work/cached && \
                      unzip -p inpsyde/lib-more/*.zip library/f >/work/content";

#[test]
fn the_archive_the_lock_file_names_is_in_composers_cache() {
    let name = "the_archive_the_lock_file_names_is_in_composers_cache";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        setup.write(
            "composer.lock",
            lock(&[github.locked(&LIBRARIES[1], "1.0")]),
        );
        let builder = needing([CACHED, PACK]);
        setup.build(&setup.with_token(&builder), &[]).await.unwrap();
        let cached = setup.written("cached");
        assert_eq!(cached.lines().count(), 1, "{cached}");
        assert!(cached.starts_with("./inpsyde/lib-more/"), "{cached}");
        assert_eq!(setup.written("content"), "one");
    });
}

#[test]
fn the_token_reaches_only_the_two_gits_and_nothing_of_this_machine_the_container() {
    let name = "the_token_reaches_only_the_two_gits_and_nothing_of_this_machine_the_container";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        let builder = needing([NO_TOKEN, PACK]);
        setup.build(&setup.with_token(&builder), &[]).await.unwrap();

        let credential = crate::git::credential(TOKEN);
        // Control: that is how it got to them
        let held = lines(&github.file("held")).len();
        assert_eq!(held, GitHubStandIn::ALL.len());
        let runs = std::fs::read_to_string(github.file("runs")).unwrap();
        let asked = std::fs::read_to_string(github.file("asked")).unwrap();
        for secret in [TOKEN, &credential] {
            assert!(!runs.contains(secret) && !asked.contains(secret));
            assert!(!setup.told().concat().contains(secret));
            for (n, call) in setup.docker.calls().iter().enumerate() {
                assert!(!call.concat().contains(secret), "{call:?}");
                assert!(!setup.docker.env(n + 1).contains(secret), "call {n}");
            }
            let found = files_containing(&setup.state.join("work"), secret);
            assert!(found.is_empty(), "{found:?}");
            let found = files_containing(setup.workspace.path(), secret);
            assert!(found.is_empty(), "{found:?}");
        }
        let workspace = setup.workspace.path().display().to_string();
        let origin = github.repos.display().to_string();
        for folder in ["private", "home"] {
            for of_this_machine in [&workspace, &origin] {
                let found = files_containing(&setup.work(folder), of_this_machine);
                assert!(found.is_empty(), "{found:?}");
            }
        }
    });
}

/// Check that a build of `spec` fails, told as `text`, before an image or a
/// container is asked for, and leaves none of the libraries.
async fn assert_stops(setup: &Setup, spec: &CheckedOut<'_>, text: &str) {
    let error = setup.build(spec, &[]).await.unwrap_err().to_string();
    assert!(error.starts_with(text), "{error}");
    assert!(!error.contains(TOKEN), "{error}");
    assert_eq!(setup.calls(), ["--version", "context", "ps", "version"]);
    assert_eq!(setup.workspace_names(), ["repo"]);
    assert_eq!(setup.delivered(), [""; 0]);
}

#[test]
fn without_a_token_the_repository_is_named_and_nothing_is_fetched() {
    let name = "without_a_token_the_repository_is_named_and_nothing_is_fetched";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        let builder = needing([PACK]);
        let text = "Build error: p needs the private repository apvm-stand-in/lib, which apvm's \
                    GitHub token cannot read: use a token that can";
        assert_stops(&setup, &setup.spec(&builder), text).await;
        assert_eq!(github.asked(), [""; 0]);
    });
}

#[test]
fn one_that_cannot_be_fetched_is_named_and_ends_the_build() {
    let name = "one_that_cannot_be_fetched_is_named_and_ends_the_build";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        std::fs::remove_dir_all(github.repos.join("apvm-stand-in/lib-more.git")).unwrap();
        let builder = needing([PACK]);
        let text = "Build error: p needs the private repository apvm-stand-in/lib-more, which \
                    could not be fetched: ";
        assert_stops(&setup, &setup.with_token(&builder), text).await;
        assert_eq!(github.asked(), GitHubStandIn::ALL[..3]);
    });
}

#[test]
fn nothing_is_fetched_for_a_build_that_is_refused() {
    let name = "nothing_is_fetched_for_a_build_that_is_refused";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        let mut unsupported = needing([PACK]);
        unsupported.supported = false;
        let error = setup.build(&setup.with_token(&unsupported), &[]).await;
        assert_eq!(failure(error.unwrap_err()).reason(), "notSupported");

        let builder = needing([PACK]);
        let mut spec = setup.with_token(&builder);
        spec.strip_credentials = true;
        setup.write("p.php", main_file("Requires PHP: 8.6"));
        let error = setup.build(&spec, &[]).await.unwrap_err();
        assert_eq!(failure(error).reason(), "phpUnknown");

        setup.write("p.php", main_file("Requires PHP: 7.4"));
        setup.docker.forbid();
        let error = setup.build(&spec, &[]).await.unwrap_err();
        assert_eq!(failure(error).reason(), "notRunning");

        assert_eq!(setup.told(), [""; 0]);
        assert_eq!(github.asked(), [""; 0]);
    });
}

#[test]
fn a_lock_file_that_cannot_work_ends_the_build_before_an_engine_is_asked() {
    let name = "a_lock_file_that_cannot_work_ends_the_build_before_an_engine_is_asked";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        let mut cloned = github.locked(&LIBRARIES[0], "dev-main");
        cloned.as_object_mut().unwrap().remove("dist");
        let builder = needing([PACK]);
        let spec = setup.with_token(&builder);
        for (content, text) in [
            (
                Some(lock(&[cloned])),
                "does not name GitHub's archive of inpsyde/lib ",
            ),
            (None, "but there is none: "),
        ] {
            match content {
                Some(content) => setup.write("composer.lock", content),
                None => {
                    let file = setup.workspace.repo_path().join("composer.lock");
                    std::fs::remove_file(file).unwrap();
                }
            }
            let error = setup.build(&spec, &[]).await.unwrap_err();
            assert_eq!(error_code(&error), "build_failed");
            assert!(error.to_string().contains(text), "{error}");
        }
        assert_eq!(setup.calls(), [""; 0]);
        assert_eq!(setup.told(), [""; 0]);
        assert_eq!(github.asked(), [""; 0]);
    });
}

#[test]
fn a_plugin_without_any_fetches_nothing() {
    let name = "a_plugin_without_any_fetches_nothing";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        // Nor does it need that file
        std::fs::remove_file(setup.workspace.repo_path().join("composer.lock")).unwrap();
        let builder = Scripted::new(["ls -A /work >/work/names", PACK]);
        let mut spec = setup.with_token(&builder);
        spec.strip_credentials = true;
        setup.build(&spec, &[]).await.unwrap();
        assert_eq!(github.asked(), [""; 0]);
        assert_eq!(setup.written("names"), "home\nnames\nrepo\ntmp\n");
        assert_eq!(told_until_steps(&setup).len(), 2);
    });
}

#[test]
fn a_fetch_that_hangs_is_stopped_at_the_step_limit() {
    let name = "a_fetch_that_hangs_is_stopped_at_the_step_limit";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        std::fs::write(github.file("hangs"), "").unwrap();
        let pids = github.file("pids");
        let builder = needing([PACK]);
        let mut spec = setup.with_token(&builder);
        spec.step_limit = Some(HOUR);
        let hour_passes = async {
            lines_written(&pids, 1).await;
            jump(HOUR);
        };
        let error = during(setup.build(&spec, &[]), hour_passes).await;
        assert_eq!(
            error.unwrap_err().to_string(),
            "The build was stopped: step 'Fetching the private libraries' did not finish within 1 h"
        );
        assert_all_gone(recorded_pids(&pids), "git").await;
        assert_eq!(setup.workspace_names(), ["repo"]);
    });
}

#[test]
fn a_build_dropped_while_it_fetches_leaves_neither_git_nor_files() {
    let name = "a_build_dropped_while_it_fetches_leaves_neither_git_nor_files";
    test(name, async |setup: Setup, github: GitHubStandIn| {
        std::fs::write(github.file("hangs"), "").unwrap();
        let pids = github.file("pids");
        let builder = needing([PACK]);
        let spec = setup.with_token(&builder);
        tokio::select! {
            ended = setup.build(&spec, &[]) => panic!("it ended: {ended:?}"),
            () = lines_written(&pids, 1) => {}
        }
        assert_all_gone(recorded_pids(&pids), "git").await;
        assert_eq!(setup.workspace_names(), ["repo"]);
    });
}

/// Installs what `composer.lock` names, from the archives in Composer's cache: a
/// Composer that names its files there differently fails here.
const INSTALL: &str = "export COMPOSER_HOME=/work/composer; \
    composer install --no-interaction --no-progress || exit 1; \
    grep -qx two vendor/inpsyde/lib/f && grep -qx one vendor/inpsyde/lib-more/f || exit 2; \
    test \"$(grep -c '\"installation-source\": \"dist\"' vendor/composer/installed.json)\" = 2 || exit 3; \
    ! ls -d vendor/inpsyde/*/.git || exit 4";

/// Finds a branch that is not the default one in the copy: as in BackWPup's build,
/// Composer asks git about the repositories. There is no archive of it to install.
const OTHER_BRANCH: &str = "export COMPOSER_HOME=/work/composer; \
    composer config --global use-github-api false && \
    composer require --no-install --no-interaction --no-progress inpsyde/lib:dev-next && \
    grep -q '\"version\": \"dev-next\"' composer.lock";

/// Fails if apvm's token is anywhere a step can read.
const NO_TOKEN: &str = "! env | grep -qE 'fake-token|eC1hY2Nlc3MtdG9rZW46' && ! grep -rlE 'fake-token|eC1hY2Nlc3MtdG9rZW46' \
                        /work";

/// Composer itself, in a real engine: see `build::container::real_tests`.
#[test]
#[ignore = "needs APVM_E2E_CONTAINER, an engine and the internet"]
fn composer_finds_them_in_a_real_container() {
    let Ok(engine) = std::env::var("APVM_E2E_CONTAINER") else {
        return;
    };
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == engine);
    let kind = kind.expect("APVM_E2E_CONTAINER is docker or podman");
    in_child(
        module_path!(),
        "composer_finds_them_in_a_real_container",
        |tools| {
            let github = GitHubStandIn::new(&tools);
            let setup = Setup::new(&tools);
            // Out of the way of the real one
            std::fs::remove_file(tools.dir().join("docker")).unwrap();
            let repository = |library: &PrivateLibrary| {
                let url = format!("https://github.com/{}.git", library.repo);
                json!({"type": "vcs", "url": url})
            };
            let repositories: Vec<_> = LIBRARIES.iter().map(repository).collect();
            let composer = json!({
                "name": "apvm-stand-in/p",
                "repositories": repositories,
                "require": {"inpsyde/lib": "dev-main", "inpsyde/lib-more": "1.0"},
            });
            setup.write("composer.json", composer.to_string());
            let locked = [("dev-main", 0), ("1.0", 1)];
            let locked = locked.map(|(version, n)| github.locked(&LIBRARIES[n], version));
            setup.write("composer.lock", lock(&locked));
            let runtime = runtime();
            for untrusted in [false, true] {
                let builder = needing([INSTALL, NO_TOKEN, OTHER_BRANCH, PACK]);
                let mut spec = setup.with_token(&builder);
                spec.strip_credentials = untrusted;
                spec.place = Place::Container {
                    plugin: "p",
                    wanted: Some(kind),
                    limit: Some(HOUR),
                };
                let built = runtime.block_on(setup.build(&spec, &[]));
                println!("{:#?}", setup.told());
                match (untrusted, built) {
                    (false, built) => drop(built.unwrap()),
                    // Not there for code of others, and only that
                    (true, Err(error)) => {
                        let error = error.to_string();
                        println!("{error}");
                        let told = setup.told();
                        assert_eq!(told.last().unwrap(), &format!("> {0} ({0})", OTHER_BRANCH));
                        assert!(error.contains("dev-next"), "{error}");
                    }
                    (true, Ok(_)) => panic!("it got the branch"),
                }
            }
        },
    );
}
