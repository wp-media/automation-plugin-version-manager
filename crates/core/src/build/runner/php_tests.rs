//! Which PHP a build runs with ([`BuildRunner::used_php`]), told by stand-ins
//! for `composer` and `php`.

use std::time::Duration;

use tempfile::TempDir;

use super::BuildRunner;
use crate::build::stand_ins::{StandIns, in_child};
use crate::build::{BuildContext, PhpVersion};
use crate::process::test_support::{self, during, jump, lines_written, must_end};

/// A workspace, and the clone in it.
fn workspace() -> (TempDir, BuildContext) {
    let dir = TempDir::new().unwrap();
    let clone = dir.path().join("clone");
    std::fs::create_dir(&clone).unwrap();
    let context = BuildContext::new(clone, dir.path().to_path_buf());
    (dir, context)
}

/// What a runner finds, as `major.minor`.
fn found() -> Option<String> {
    let (_dir, context) = workspace();
    let runner = BuildRunner::new(context);
    let php = test_support::runtime().block_on(runner.used_php());
    php.as_ref().map(PhpVersion::to_string)
}

#[test]
fn the_php_is_composers_own_else_the_one_on_path() {
    let name = "the_php_is_composers_own_else_the_one_on_path";
    in_child(module_path!(), name, |tools| {
        let old_composer = "echo 'Composer version 2.2.24 2024-06-10 22:51:52'";
        let php = "echo 'PHP 8.3.38 (cli) (built: Dec 15 2026 21:15:15) (NTS)'";
        tools.put("php", php);

        // A script whose first line names a fixed PHP.
        tools.composer_with_php("7.4.33");
        assert_eq!(found().as_deref(), Some("7.4"));
        assert!(tools.runs("php").is_empty(), "nobody else is asked");

        // It printed it on stdout for a while.
        tools.put("composer", "echo 'PHP version 8.0.30 (/usr/bin/php)'");
        assert_eq!(found().as_deref(), Some("8.0"));

        tools.put("composer", old_composer);
        assert_eq!(found().as_deref(), Some("8.3"));

        // No answer is no error: not from `php`, nor from a Composer that is
        // broken or missing (127), whatever `php` would say.
        for script in ["echo 'no version'", "exit 127"] {
            tools.put("php", script);
            assert_eq!(found(), None, "php: {script}");
        }
        tools.put("php", php);
        for script in ["echo 'PHP version 8.3.38'; exit 255", "exit 127"] {
            tools.put("composer", script);
            assert_eq!(found(), None, "composer: {script}");
        }
    });
}

#[test]
fn composer_is_asked_as_a_step_runs_but_outside_the_clone() {
    let name = "composer_is_asked_as_a_step_runs_but_outside_the_clone";
    in_child(module_path!(), name, |tools| {
        let script = "[ -n \"${HOME+set}\" ] && echo 'PHP version 8.3' || echo 'PHP version 7.4'";
        tools.put("composer", script);
        let (dir, context) = workspace();
        let runner = BuildRunner::new(context).without_env(["HOME"]);
        let php = test_support::runtime().block_on(runner.used_php());
        let php = php.map(|php| php.to_string());
        assert_eq!(php.as_deref(), Some("7.4"), "HOME is removed");
        let runs = tools.runs("composer");
        assert_eq!(runs.len(), 1, "{runs:?}");
        let (cwd, args) = runs[0].split_once(": ").unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        assert_eq!(std::path::Path::new(cwd).canonicalize().unwrap(), workspace);
        assert_eq!(args, "--version --no-ansi --no-plugins");
    });
}

/// Ask a `composer` that never answers, letting `passes` pass once it runs, and
/// check that it is given up then, not 5 s later.
fn ask_a_hanging_composer(tools: &StandIns, step_limit: Option<Duration>, passes: Duration) {
    // Asked next, it would answer: the limit is for both.
    tools.put("php", "echo 'PHP 8.3.38 (cli)'");
    tools.put(
        "composer",
        "echo $$ >> pids; sleep 60 & echo $! >> pids; wait",
    );
    must_end(move || {
        test_support::runtime().block_on(async {
            let (dir, context) = workspace();
            let pids = dir.path().join("pids");
            let runner = BuildRunner::new(context).step_limit(step_limit);
            let time_passes = async {
                lines_written(&pids, 2).await;
                jump(passes);
            };
            let start = tokio::time::Instant::now();
            assert_eq!(during(runner.used_php(), time_passes).await, None);
            let waited = start.elapsed();
            assert!(waited < passes + Duration::from_secs(5), "{waited:?}");
            if test_support::tree_visible() {
                let pids = test_support::recorded_pids(&pids);
                assert_eq!(pids.len(), 2, "composer and its own process");
                test_support::assert_all_gone(pids, "a process of composer").await;
            }
        });
    });
}

#[test]
fn a_composer_that_hangs_is_given_up_after_ten_seconds() {
    let name = "a_composer_that_hangs_is_given_up_after_ten_seconds";
    in_child(module_path!(), name, |tools| {
        ask_a_hanging_composer(&tools, None, Duration::from_secs(10));
        let hour = Some(Duration::from_secs(3600));
        ask_a_hanging_composer(&tools, hour, Duration::from_secs(10));
    });
}

#[test]
fn a_shorter_step_limit_counts_for_the_question_too() {
    let name = "a_shorter_step_limit_counts_for_the_question_too";
    in_child(module_path!(), name, |tools| {
        let limit = Duration::from_secs(5);
        ask_a_hanging_composer(&tools, Some(limit), limit);
    });
}
