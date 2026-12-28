//! What the tests with a real engine share. They remove images and containers
//! of apvm's, whoever made them, so they want a machine that may lose them.

use std::process::Command;

use apvm_container::{Engine, Kind};

/// The engine to test with: `APVM_E2E_CONTAINER`, `docker` or `podman`.
///
/// # Returns
///
/// `None` without the variable: nothing runs then.
///
/// # Panics
///
/// If the variable has another value, or this is no throwaway machine: neither
/// one of GitHub Actions nor one that `APVM_E2E_THROWAWAY=1` says is one, the
/// same rule as in `tests/e2e/container/lib.sh`.
pub fn wanted() -> Option<Kind> {
    let name = std::env::var("APVM_E2E_CONTAINER").ok()?;
    let is = |variable, value| std::env::var(variable).is_ok_and(|has| has == value);
    assert!(
        is("GITHUB_ACTIONS", "true") || is("APVM_E2E_THROWAWAY", "1"),
        "not a throwaway machine: this removes apvm's images and containers"
    );
    let kind = Kind::ALL.into_iter().find(|kind| kind.name() == name);
    Some(kind.expect("APVM_E2E_CONTAINER is docker or podman"))
}

/// The usable engine that [`wanted`] names, if any.
///
/// # Panics
///
/// As [`wanted`], or if that engine cannot be used.
#[allow(dead_code, reason = "engine_e2e has one of its own")]
pub async fn engine() -> Option<Engine> {
    Some(Engine::find(Some(wanted()?), &[]).await.expect("an engine"))
}

/// This program, to run one of its ignored tests in a process of its own.
///
/// # Arguments
///
/// * `name` - The test
///
/// # Panics
///
/// If there is no such test: the harness would run none and call that a
/// success.
#[allow(dead_code, reason = "upkeep_e2e starts no other test")]
pub fn this_test(name: &str) -> Command {
    let mut copy = Command::new(std::env::current_exe().expect("this program"));
    copy.args([name, "--exact", "--ignored"]);
    let mut list = Command::new(copy.get_program());
    let list = list
        .args(copy.get_args())
        .args(["--list", "--format=terse"]);
    let listed = list.output().expect("a list of tests").stdout;
    let listed = String::from_utf8_lossy(&listed);
    assert_eq!(listed.trim(), format!("{name}: test"), "no such test");
    copy.arg("--nocapture");
    copy
}
