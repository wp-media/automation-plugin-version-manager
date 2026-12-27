//! Samples of `license`. `tests/cli_license.rs` has what a terminal is
//! needed for.

use std::path::Path;

use crate::common::{APVM, assert_exit};
use crate::private::LICENSE_KEY;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// The arguments that store `reseller`.
const RESELLER: &[&str] = &["reseller", "--email", "qa@example.test", "--key-stdin"];

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "license add",
        &[
            sample(key_piped, RESELLER),
            Sample {
                case: "replaced",
                ..sample(
                    stored,
                    &[
                        "reseller",
                        "--email",
                        "new@example.test",
                        "--key-stdin",
                        "--replace",
                    ],
                )
            },
            Sample {
                case: "refused",
                exit: 1,
                ..sample(stored, RESELLER)
            },
        ],
    ),
    runs(
        "license list",
        &[
            sample(stored, &[]),
            Sample {
                case: "empty",
                ..sample(Scene::bare, &[])
            },
        ],
    ),
    runs(
        "license remove",
        &[
            sample(stored, &["reseller", "-y"]),
            Sample {
                case: "not-confirmed",
                exit: 1,
                ..sample(stored, &["reseller"])
            },
            Sample {
                // A key typed as the name: it is not repeated.
                case: "unknown",
                exit: 1,
                ..sample(stored, &[LICENSE_KEY, "-y"])
            },
        ],
    ),
];

/// Nothing stored; the key comes from a pipe.
fn key_piped() -> Option<Scene> {
    let scene = Scene::bare()?;
    scene.pipes(&format!("{LICENSE_KEY}\n"));
    Some(scene)
}

/// [`key_piped`], with `agency` and `reseller` stored.
fn stored() -> Option<Scene> {
    let scene = key_piped()?;
    let agency = ["agency", "--email", "agency@example.test", "--key-stdin"];
    for license in [&agency[..], RESELLER] {
        let args = [&["license", "add"], license].concat();
        let sandbox = scene.sandbox();
        assert_exit(&sandbox.run_binary(Path::new(APVM), &args, LICENSE_KEY), 0);
    }
    Some(scene)
}
