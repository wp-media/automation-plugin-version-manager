//! A build of the stand-in for WP Rocket ([`rocket`]) that tells where it ran:
//! on this system, or in the container of a fake engine
//! ([`FakeEngine::builds`]).

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use apvm_container::test_support::FakeEngine;
use apvm_process::test_support::running;

use super::{Sandbox, git, rocket};

/// The longest wait for something to happen, on a busy machine.
const PATIENCE: Duration = Duration::from_secs(60);

/// What is told before the image is made.
pub const COST: &str = "Making the build image, once: about 90 MB to download, 370 MB of disk \
    while it is made, 210 MB kept by docker (apvm container clean removes it)\n";

/// The way out that only a build of trusted code is told.
pub const WAY_OUT: &str = "Or use --no-container: it builds on this machine, with your permissions";

/// Make the repository of a plugin for PHP 7.4, and tools whose build is always
/// `zip` and which record where they run ([`steps`]). A file `stall` in
/// `<scratch>` makes them wait, a file `fail` makes them fail ([`mark`]).
///
/// # Returns
///
/// The repository.
pub fn add_build(sandbox: &Sandbox, zip: &[u8]) -> PathBuf {
    let repo = rocket::add_repository(sandbox);
    let main = repo.join("wp-rocket.php");
    let source = fs::read_to_string(&main).expect("the plugin");
    let source = source.replacen(" */\n", " * Requires PHP: 7.4\n */\n", 1);
    fs::write(main, source).expect("the plugin");
    git(&repo, &["commit", "-q", "-a", "-m", "PHP 7.4"]);

    let scratch = sandbox.scratch().to_path_buf();
    fs::write(scratch.join("made.zip"), zip).expect("a zip");
    let scratch = scratch.display();
    // `rsync -av <from>/ <to>/ …`, `zip -r <file> …`
    rocket::add_tool(sandbox, "rsync", "cp -R \"$2.\" \"$3\"");
    let copy = format!("cp '{scratch}/made.zip' \"$2\"");
    rocket::add_tool(sandbox, "zip", &copy);
    // Waits for half a minute at most, whatever becomes of its test
    let composer = format!(
        "case \"$*\" in *--version*) echo 'PHP version 7.4.33 (php)'; exit 0 ;; esac\n\
         echo \"$HOME|$(ls | tr '\\n' ' ')|${{GITHUB_TOKEN:-none}}\" >>'{scratch}/steps'\n\
         i=0; while [ -e '{scratch}/stall' ] && [ $i -lt 600 ]; do\n\
         sleep 0.05; i=$((i + 1)); done\n\
         if [ -e '{scratch}/fail' ]; then echo 'no such package' >&2; exit 2; fi"
    );
    rocket::add_tool(sandbox, "composer", &composer);
    repo
}

/// Install an engine that builds.
pub fn add_engine(sandbox: &Sandbox, name: &str) -> FakeEngine {
    let engine = FakeEngine::install(&sandbox.scratch().join("bin"), name);
    engine.builds();
    engine
}

/// The `PATH` with the tools and engines above first.
pub fn path(sandbox: &Sandbox) -> String {
    let tools = sandbox.scratch().join("bin");
    format!("{}:{}", tools.display(), sandbox.path())
}

/// Make the mark `name` for the stand-in of Composer.
pub fn mark(sandbox: &Sandbox, name: &str) -> PathBuf {
    let mark = sandbox.scratch().join(name);
    fs::write(&mark, "").expect("a mark");
    mark
}

/// The runs of Composer so far: whether each was in a container, and the
/// files beside it.
pub fn steps(sandbox: &Sandbox) -> Vec<(bool, String)> {
    let steps = fs::read_to_string(sandbox.scratch().join("steps"));
    let step = |line: &str| {
        let mut cells = line.split('|');
        let home = cells.next().expect("a home");
        let files = cells.next().expect("files").to_string();
        assert_eq!(cells.next(), Some("none"), "a token got in: {line}");
        (home.ends_with("/work/home"), files)
    };
    steps.unwrap_or_default().lines().map(step).collect()
}

/// Whether each step so far ran in a container.
pub fn places(sandbox: &Sandbox) -> Vec<bool> {
    let steps = steps(sandbox).into_iter();
    steps.map(|(inside, _)| inside).collect()
}

/// Wait until `happened`.
#[track_caller]
pub fn until(what: &str, happened: impl Fn() -> bool) {
    let start = Instant::now();
    while !happened() {
        assert!(start.elapsed() < PATIENCE, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether an engine has started containers, and none is left.
pub fn is_idle(engine: &FakeEngine) -> bool {
    let containers = engine.containers_processes();
    !containers.is_empty() && !containers.iter().any(|pid| running(pid))
}

/// How often an engine was called.
pub fn calls(engine: &FakeEngine) -> usize {
    engine.calls().len()
}
