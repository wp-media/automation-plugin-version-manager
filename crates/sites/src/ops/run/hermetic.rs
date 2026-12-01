//! `wp run` end to end through the real SSH transport, real shells,
//! `fake-sudo` and `fake-wp` (plan §12, Unix only; the probe's [`Lab`]),
//! with the real site lock script in the lab's own temporary directory:
//! arguments arrive verbatim, the user is passed, the exit code passes
//! through, and the lock is gone afterwards.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::{NOT_RUN, RunReport, WpRun};
use crate::ops::apply::tests::hints;
use crate::progress::NullReporter;
use crate::remote::LockName;
use crate::wp::probe::hermetic::{Lab, whoami};
use crate::{SessionOptions, SiteManager, Targets};

/// A lab whose sudo allows the user, and its site's `remote_tmp_dir`
/// (`tmp` next to the WordPress root, `0700`).
fn lab() -> Option<(Lab, PathBuf)> {
    let lab = Lab::new()?;
    lab.sudo_policy(&[&format!("allow {}:*", whoami())]);
    let tmp = lab.root.parent().unwrap().join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).unwrap();
    Some((lab, tmp))
}

/// `wp run` of `args` on the lab's site, writes allowed.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `tmp` - The site's `remote_tmp_dir`
/// * `args` - The arguments
async fn run(lab: &Lab, tmp: &std::path::Path, args: &[&str]) -> RunReport {
    let tmp = tmp.to_str().unwrap().to_string();
    let manager = SiteManager::new(
        lab.inventory(|site| site.remote_tmp_dir = Some(tmp)),
        hints(),
        SessionOptions::new(lab.ssh_options()),
    );
    let request = WpRun::new(args).unwrap().allow_writes(true);
    manager
        .run_wp(&Targets::all(), request, &NullReporter)
        .await
        .unwrap()
}

/// fake-wp's last call: its `arg:` values (multi-line ones joined back)
/// and its `user:` line.
///
/// # Arguments
///
/// * `lab` - The lab
fn last_call(lab: &Lab) -> String {
    let log = lab.wp_log();
    let calls: Vec<&str> = log.split("end\n").filter(|c| !c.is_empty()).collect();
    calls.last().copied().unwrap_or_default().to_string()
}

/// Whether the lab site's lock directory exists.
///
/// # Arguments
///
/// * `lab` - The lab
/// * `tmp` - The site's `remote_tmp_dir`
fn locked(lab: &Lab, tmp: &std::path::Path) -> bool {
    let plugins = lab.root.join("wp-content/plugins");
    tmp.join(LockName::of(plugins.to_str().unwrap()).as_str())
        .exists()
}

#[tokio::test]
async fn a_read_only_command_runs_as_the_user_under_a_released_lock() {
    let Some((lab, tmp)) = lab() else { return };
    let report = run(&lab, &tmp, &["option", "get", "siteurl"]).await;
    let site = &report.sites[0];
    let output = site.result.as_ref().unwrap();
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, b"http://lab.test\n");
    assert_eq!(report.exit_code(), 0);
    assert_eq!(
        last_call(&lab),
        "arg: option\narg: get\narg: siteurl\nuser: 1\nallow-root: 0\n\
         env: WP_CLI_CONFIG_PATH=/dev/null WP_CLI_REQUIRE=unset\n"
    );
    assert!(!locked(&lab, &tmp));
}

#[tokio::test]
async fn arguments_arrive_verbatim_and_run_nothing_on_the_way() {
    let Some((lab, tmp)) = lab() else { return };
    let marker = lab.root.parent().unwrap().join("pwned");
    let substitution = format!("$(touch {})", marker.display());
    let backticks = format!("`touch {}`", marker.display());
    let tricky = [
        "it's",
        "say \"hi\"",
        "back\\slash \\n \\\\",
        "new\nline",
        substitution.as_str(),
        backticks.as_str(),
        "* ; | & > x ~ #",
        "--user=admin",
    ];
    let mut args = vec!["option", "get"];
    args.extend(tricky);
    let report = run(&lab, &tmp, &args).await;
    assert_eq!(report.exit_code(), 0, "{report:?}");
    let expected: String = args.iter().map(|arg| format!("arg: {arg}\n")).collect();
    // The arguments' `--user=admin` replaces the probed user.
    assert_eq!(
        last_call(&lab),
        format!(
            "{expected}user: admin\nallow-root: 0\n\
             env: WP_CLI_CONFIG_PATH=/dev/null WP_CLI_REQUIRE=unset\n"
        )
    );
    assert!(!marker.exists());
    assert!(!locked(&lab, &tmp));
}

#[tokio::test]
async fn wp_clis_exit_code_passes_through() {
    let Some((lab, tmp)) = lab() else { return };
    // fake-wp: "'nope' is not a registered wp command." (exit 1).
    let report = run(&lab, &tmp, &["nope"]).await;
    let output = report.sites[0].result.as_ref().unwrap();
    assert_eq!(output.exit_code, 1);
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("'nope' is not a registered wp command"),
        "{output:?}"
    );
    assert_eq!(report.exit_code(), 1);
    assert_ne!(report.exit_code(), NOT_RUN);
    assert!(!locked(&lab, &tmp));
}
