//! Samples of `wp`.

use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// A site with an active and an inactive plugin.
fn site() -> Option<Scene> {
    Scene::site("akismet active\nhello inactive\n")
}

/// [`site`], and the zip of a third plugin.
fn with_zip() -> Option<Scene> {
    let scene = site()?;
    if let Scene::Lab(lab) = &scene {
        lab.plugin_zip("alpha", "");
    }
    Some(scene)
}

/// Installing that zip.
const INSTALL: &[&str] = &["-s", "lab", "--zip", "<LAB>/zips/alpha.zip"];

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs("wp list", &[sample(site, &["-s", "lab"])]),
    runs("wp status", &[sample(site, &["-s", "lab", "akismet"])]),
    runs("wp is-installed", &[sample(site, &["-s", "lab", "hello"])]),
    runs("wp is-active", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp install",
        &[
            sample(with_zip, INSTALL),
            Sample {
                case: "dry-run",
                ..sample(
                    with_zip,
                    &["-s", "lab", "--zip", "<LAB>/zips/alpha.zip", "--dry-run"],
                )
            },
        ],
    ),
    runs("wp activate", &[sample(site, &["-s", "lab", "hello"])]),
    runs("wp deactivate", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp uninstall",
        &[sample(site, &["-s", "lab", "akismet", "-y"])],
    ),
    runs("wp reset", &[sample(site, &["-s", "lab", "akismet", "-y"])]),
    runs("wp delete", &[sample(site, &["-s", "lab", "hello", "-y"])]),
    runs("wp ownership", &[sample(site, &["-s", "lab", "akismet"])]),
    runs(
        "wp run",
        &[sample(site, &["-s", "lab", "--", "plugin", "list"])],
    ),
];
