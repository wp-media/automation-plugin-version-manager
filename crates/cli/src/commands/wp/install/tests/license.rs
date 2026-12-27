//! `apvm wp install <PLUGIN> <GIT_REF> --license <NAME>`: clap's rule (needs
//! `<PLUGIN>`), its help, and all that is refused before the inventory, a
//! site or apvm's instance is touched (`--dry-run` and `--json` included):
//! an unknown name, a key typed anywhere, a plugin that takes no license, a
//! temporary directory in the cache.

use std::cell::Cell;
use std::rc::Rc;
use std::slice;

use apvm_core::LicenseStore;
use clap::CommandFactory;

use super::*;

/// The key of the license stored here.
const KEY: &str = "fakekey1";

/// A folder with the license `reseller` stored, and an inventory that can't be
/// read: reaching the run would fail on it.
struct Scene {
    dir: TempDir,
    hints: apvm_sites::PluginHints,
}

impl Scene {
    /// The folder, with its files.
    fn new() -> Self {
        let dir = TempDir::new().expect("dir");
        std::fs::write(dir.path().join("inventory.json"), "not json").expect("inventory");
        let license = License::new("reseller", "qa@example.test", KEY).expect("valid");
        let store = LicenseStore::new(dir.path().join("licenses.json"));
        store.add(license, false).expect("stored");
        let hints = hints();
        Self { dir, hints }
    }

    /// What the build needs, with the cache at `cache`.
    fn build(&self, made: &Rc<Cell<bool>>, cache: &Path) -> BuildContext {
        let cache = cache.to_path_buf();
        BuildContext {
            licenses: self.dir.path().join("licenses.json"),
            cache_dir: Box::new(move || Ok(cache.clone())),
            ..context_recording(made)
        }
    }

    /// The refusal of `apvm wp install <args>` with the cache at `cache`,
    /// before anything is reached.
    #[track_caller]
    fn refused(&self, args: &[&str], cache: &Path) -> Failure {
        let inventory = self.dir.path().join("inventory.json");
        let (logs, control) = (self.dir.path().join("logs"), self.dir.path().join("ssh"));
        let context = Context {
            inventory: &inventory,
            log_dir: &logs,
            hints: &self.hints,
        };
        let made = Rc::new(Cell::new(false));
        let install = parse(args).expect("parses");
        let build = Some(self.build(&made, cache));
        let failure = block_on(install.execute(&context, &control, build)).expect_err("refused");
        assert!(!made.get(), "{args:?}: apvm's instance was made");
        assert!(!logs.exists(), "{args:?}: a run log was started");
        assert!(!control.exists(), "{args:?}: a connection was prepared");
        assert_eq!(failure.code(), "invalid_input", "{args:?}: {failure}");
        assert_eq!(failure.exit_code(), 1, "{args:?}");
        let told = format!("{failure} {failure:?}").to_lowercase();
        assert!(!told.contains(KEY), "{args:?}: {told}");
        failure
    }
}

/// A build with the license.
const LICENSED: &[&str] = &[
    "-s",
    "shop",
    "wp-rocket",
    "develop",
    "--license",
    "reseller",
];

#[test]
fn the_license_needs_a_build() {
    let args = parse(LICENSED).expect("parses");
    let name = args.build.and_then(|source| source.license);
    assert_eq!(name.as_deref(), Some("reseller"));
    for args in [
        &["-s", "shop", "--zip", "a.zip", "--license", "x"][..],
        &["-s", "shop", "--license", "x"],
    ] {
        let error = parse(args).expect_err("refused");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument, "{args:?}");
        assert!(error.to_string().contains("<PLUGIN>"), "{args:?}: {error}");
    }
}

#[test]
fn the_help_in_install_is_about_sites() {
    let help = Cli::command().render_long_help().to_string();
    let at = help.find("--license <NAME>").expect("listed");
    let text = &help[at..];
    let entry = &text[..text.find("\n\n  -").unwrap_or(text.len())];
    for part in [
        "With <PLUGIN>",
        "before any site is reached",
        "After Ctrl-C or a kill it can stay on either",
        "Over the same version WP Rocket does not check the key",
        "--if-installed reinstall",
    ] {
        assert!(entry.contains(part), "{entry}");
    }
    assert!(!entry.contains("do not share"), "{entry}");
}

#[test]
fn an_unusable_license_is_refused_before_anything_is_reached() {
    let scene = Scene::new();
    let cache = scene.dir.path().join("cache");
    let temp = std::env::temp_dir();
    for (args, cache, message) in [
        (
            &["-s", "shop", "wp-rocket", "develop", "--license", KEY][..],
            &cache,
            "no license has that name (stored: reseller)",
        ),
        (
            &["-s", "shop", "imagify", "develop", "--license", "reseller"],
            &cache,
            "'imagify' takes no license: only wp-rocket does",
        ),
        (
            &["-s", "shop", "nope", "develop", "--license", "reseller"],
            &cache,
            "Project not found: nope",
        ),
        // Before the repository, which there is not.
        (
            &[
                "-s",
                "shop",
                "imagify",
                "HEAD",
                "--repo",
                "/no/where",
                "--license",
                "reseller",
            ],
            &cache,
            "'imagify' takes no license: only wp-rocket does",
        ),
        (LICENSED, &temp, "cache"),
    ] {
        for more in [&[][..], &["--dry-run"], &["--json"]] {
            let failure = scene.refused(&[args, more].concat(), cache).to_string();
            assert!(failure.contains(message), "{args:?}: {failure}");
        }
    }
}

#[test]
fn a_key_typed_anywhere_is_refused_before_anything_is_reached() {
    let scene = Scene::new();
    let cache = scene.dir.path().join("cache");
    let rocket = ["-s", "shop", "wp-rocket", "develop"];
    for (argument, args) in [
        ("<PLUGIN>", vec!["-s", "shop", KEY, "develop"]),
        ("<GIT_REF>", vec!["-s", "shop", "wp-rocket", "pr:FAKEKEY1"]),
        ("--site", vec!["-s", KEY, "wp-rocket", "develop"]),
        ("--group", vec!["-g", "qa,fakekey1", "wp-rocket", "develop"]),
        ("--server", vec!["--server", KEY, "wp-rocket", "develop"]),
        ("--ver", [&rocket[..], &["--ver", KEY]].concat()),
        ("--variants", [&rocket[..], &["--variants", KEY]].concat()),
        (
            "--zip",
            [&rocket[..], &["--zip", "a/fakekey1.zip"]].concat(),
        ),
        ("--repo", [&rocket[..], &["--repo", "a/fakekey1"]].concat()),
        (
            "--from-repo",
            [&rocket[..], &["--from-repo", "fakekey1/x"]].concat(),
        ),
    ] {
        for more in [&[][..], &["--dry-run"], &["--json"]] {
            let args = [&args[..], &["--license", "reseller"], more].concat();
            let failure = scene.refused(&args, &cache).to_string();
            let expected = format!("{argument} contains a stored license key");
            assert!(failure.starts_with(&expected), "{args:?}: {failure}");
        }
    }
}

#[test]
fn the_license_goes_to_the_build_and_the_run_log() {
    let scene = Scene::new();
    let args = parse(LICENSED).expect("parses");
    let (inventory, logs) = (scene.dir.path().join("i"), scene.dir.path().join("l"));
    let context = Context {
        inventory: &inventory,
        log_dir: &logs,
        hints: &scene.hints,
    };
    let made = Rc::new(Cell::new(false));
    let build = scene.build(&made, &scene.dir.path().join("cache"));
    let registry = ProjectRegistry::with_known_projects();
    let prepared = block_on(args.prepared(&context, &registry, Some(build)));
    let (_job, notes, packager) = prepared.expect("prepared");
    assert!(!made.get(), "planning makes no apvm instance");
    let request = packager.expect("a build").request().clone();
    let license = request.license.as_ref().expect("a license");
    assert_eq!((license.name(), license.expose_key()), ("reseller", KEY));
    assert_eq!(notes.log, [request.log_line()]);
    assert!(
        notes.log[0].contains(" license 'reseller'"),
        "{:?}",
        notes.log
    );
}

#[test]
fn without_the_option_neither_the_licenses_nor_the_config_are_read() {
    let args = parse(&["-s", "fakekey1", "wp-rocket", "develop"]).expect("parses");
    let registry = ProjectRegistry::with_known_projects();
    let scene = Scene::new();
    // Its license file is broken, and its config can't be read.
    let broken = scene.dir.path().join("inventory.json");
    let build = BuildContext {
        licenses: broken,
        ..context_recording(&Rc::new(Cell::new(false)))
    };
    let license = args.license(&registry, Some(&build)).expect("not read");
    assert_eq!(license, None);
}

/// What `install -s shop <args>` warns of when prepared with the licenses at
/// `licenses`: the notes' warnings.
fn warnings_with(scene: &Scene, licenses: PathBuf, args: &[&str]) -> Vec<RunWarning> {
    let args = parse(&[&["-s", "shop"], args].concat()).expect("parses");
    let unused = scene.dir.path().join("unused");
    let context = Context {
        inventory: &unused,
        log_dir: &unused,
        hints: &scene.hints,
    };
    let build = args.builds().then(|| BuildContext {
        licenses,
        ..context_recording(&Rc::new(Cell::new(false)))
    });
    let registry = ProjectRegistry::with_known_projects();
    let prepared = block_on(args.prepared(&context, &registry, build));
    let (_, notes, packager) = prepared.expect("prepared");
    let license = packager.and_then(|it| it.request().license.clone());
    assert_eq!(license, None, "the default is used");
    notes.warnings
}

#[test]
fn a_default_license_is_not_used_which_is_warned_about() {
    let scene = Scene::new();
    let licenses = scene.dir.path().join("licenses.json");
    let rocket = &["wp-rocket", "develop"][..];
    let warnings = |args: &[&str]| warnings_with(&scene, licenses.clone(), args);
    assert_eq!(warnings(rocket), [], "none is set");

    let store = LicenseStore::new(&licenses);
    assert!(store.set_default("reseller").expect("set"));
    let warning = RunWarning {
        kind: "default_license_not_used",
        file: None,
        message: "the default license is not used for installs: pass --license <NAME> to put one \
                  on the sites, or --no-license"
            .into(),
    };
    for more in [&[][..], &["--dry-run"], &["--json"], &["--trust-fork"]] {
        let args = [rocket, more].concat();
        assert_eq!(warnings(&args), slice::from_ref(&warning), "{args:?}");
    }
    let zip = alpha(scene.dir.path());
    let zip = zip.to_str().expect("UTF-8");
    for args in [
        &["wp-rocket", "develop", "--no-license"][..],
        &["backwpup", "develop", "--variants", "free"],
        &["--zip", zip],
    ] {
        assert_eq!(warnings(args), [], "{args:?}");
    }
    // Neither file is read: broken ones stop nothing.
    let default = scene.dir.path().join("licenses.json.default");
    for file in [&licenses, &default] {
        std::fs::write(file, "broken").expect("file");
    }
    assert_eq!(warnings(rocket), [warning]);
}

#[test]
fn a_license_named_leaves_nothing_to_warn_about() {
    let scene = Scene::new();
    let made = Rc::new(Cell::new(false));
    let build = scene.build(&made, &scene.dir.path().join("cache"));
    LicenseStore::new(&build.licenses)
        .set_default("reseller")
        .expect("set");
    let registry = ProjectRegistry::with_known_projects();
    let warned = |args: &[&str]| {
        let args = parse(args).expect("parses");
        args.leaves_default_out(&registry, Some(&build))
    };
    assert!(warned(&LICENSED[..4]));
    assert!(!warned(LICENSED));
}

#[test]
fn no_license_needs_a_build_and_excludes_a_license() {
    let args = parse(&[&LICENSED[..4], &["--no-license"]].concat()).expect("parses");
    assert!(args.build.is_some_and(|source| source.no_license));
    let error = parse(&["-s", "shop", "--zip", "a.zip", "--no-license"]).expect_err("refused");
    assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
    let error = parse(&[LICENSED, &["--no-license"]].concat()).expect_err("refused");
    assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
}
