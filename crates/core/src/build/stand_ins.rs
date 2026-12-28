//! Stand-ins for the tools of a build, first on the `PATH` of a test, so that
//! no test depends on the tools of the machine it runs on.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::runner::env_tests::{CHILD_ENV, rerun};

/// Tells the child of [`in_child`] where its stand-ins are.
const DIR: &str = "APVM_TEST_STAND_INS";

/// The directory that comes first on the `PATH`.
pub(crate) struct StandIns(PathBuf);

impl StandIns {
    /// That directory.
    pub(crate) fn dir(&self) -> &Path {
        &self.0
    }

    /// Make `tool` run `script` from now on. Its first line is written to a
    /// record of the runs ([`Self::runs`]).
    pub(crate) fn put(&self, tool: &str, script: &str) {
        let file = self.0.join(tool);
        let text = format!("#!/bin/sh\necho \"$PWD: $*\" >> \"$0.runs\"\n{script}\n");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Make `composer` say, as the real one does on stderr, that it runs with
    /// PHP `version`.
    pub(crate) fn composer_with_php(&self, version: &str) {
        let script = format!(
            "echo 'Composer version 2.11.3 2026-11-24 10:14:18'\n\
             echo 'PHP version {version} (/usr/bin/php)' >&2"
        );
        self.put("composer", &script);
    }

    /// The runs of `tool` since the last call, each `<directory>: <arguments>`.
    pub(crate) fn runs(&self, tool: &str) -> Vec<String> {
        let record = self.0.join(format!("{tool}.runs"));
        let runs = std::fs::read_to_string(&record).unwrap_or_default();
        let _ = std::fs::remove_file(record);
        runs.lines().map(str::to_string).collect()
    }
}

/// Run `check` in a process of its own whose `PATH` starts with a directory of
/// [`StandIns`]: the test runs itself again, and only there it checks.
///
/// # Arguments
///
/// * `module` - The test's `module_path!()`
/// * `name` - The test
/// * `check` - The test's checks
pub(crate) fn in_child(module: &str, name: &str, check: impl FnOnce(StandIns)) {
    in_child_with(module, name, &[], check);
}

/// [`in_child`] with more variables in the environment.
///
/// # Arguments
///
/// * `env` - The names, each with its value
pub(crate) fn in_child_with(
    module: &str,
    name: &str,
    env: &[(&'static str, &str)],
    check: impl FnOnce(StandIns),
) {
    if std::env::var_os(CHILD_ENV).is_some() {
        let dir = std::env::var_os(DIR).expect("the directory of the stand-ins");
        return check(StandIns(dir.into()));
    }
    let dir = TempDir::new().unwrap();
    let machine = std::env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(dir.path().to_path_buf()).chain(std::env::split_paths(&machine));
    let path = std::env::join_paths(dirs).unwrap();
    let more = env.iter().map(|(name, value)| (*name, value.into()));
    let env = [("PATH", path), (DIR, dir.path().into())];
    rerun(module, name, env.into_iter().chain(more));
}
