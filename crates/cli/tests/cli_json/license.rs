//! Samples of `license`. `tests/cli_license.rs` has what a terminal is
//! needed for.

use std::fs;
use std::path::Path;

use crate::common::key::{KEY, default_file, set_default};
use crate::common::{APVM, assert_exit};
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
        "license edit",
        &[
            sample(
                new_key_piped,
                &[
                    "reseller",
                    "--name",
                    "shop",
                    "--email",
                    "new@example.test",
                    "--key-stdin",
                ],
            ),
            Sample {
                case: "unchanged",
                ..sample(stored, &["reseller", "--email", "qa@example.test"])
            },
            Sample {
                // The name of another license.
                case: "refused",
                exit: 1,
                ..sample(stored, &["reseller", "--name", "agency"])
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
            Sample {
                case: "default",
                ..sample(with_default, &[])
            },
            Sample {
                case: "default-unusable",
                ..sample(default_broken, &[])
            },
        ],
    ),
    runs(
        "license show",
        &[
            sample(stored, &["reseller"]),
            Sample {
                // A key typed as the name: it is not repeated.
                case: "unknown",
                exit: 1,
                ..sample(stored, &[KEY])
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
                ..sample(stored, &[KEY, "-y"])
            },
        ],
    ),
    runs(
        "license default",
        &[
            sample(stored, &["reseller"]),
            Sample {
                case: "shown",
                ..sample(with_default, &[])
            },
            Sample {
                case: "none",
                ..sample(stored, &[])
            },
            Sample {
                case: "unset",
                ..sample(with_default, &["--unset"])
            },
            Sample {
                // A key typed as the name: it is not repeated.
                case: "unknown",
                exit: 1,
                ..sample(stored, &[KEY])
            },
        ],
    ),
];

/// Nothing stored; the key comes from a pipe.
fn key_piped() -> Option<Scene> {
    let scene = Scene::bare()?;
    scene.pipes(&format!("{KEY}\n"));
    Some(scene)
}

/// [`stored`], but another key comes from the pipe.
fn new_key_piped() -> Option<Scene> {
    let scene = stored()?;
    scene.pipes("fakekey2\n");
    Some(scene)
}

/// [`key_piped`], with `agency` and `reseller` stored.
fn stored() -> Option<Scene> {
    let scene = key_piped()?;
    let agency = ["agency", "--email", "agency@example.test", "--key-stdin"];
    for license in [&agency[..], RESELLER] {
        let args = [&["license", "add"], license].concat();
        let sandbox = scene.sandbox();
        assert_exit(&sandbox.run_binary(Path::new(APVM), &args, KEY), 0);
    }
    Some(scene)
}

/// [`stored`], with `reseller` the default.
fn with_default() -> Option<Scene> {
    let scene = stored()?;
    set_default(scene.sandbox());
    Some(scene)
}

/// [`with_default`], but the default's file is not valid any more.
fn default_broken() -> Option<Scene> {
    let scene = with_default()?;
    fs::write(default_file(scene.sandbox()), "broken").expect("written");
    Some(scene)
}
