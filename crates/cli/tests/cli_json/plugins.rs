//! Samples of `list` and `info`.

use crate::lab;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs("list", &[sample(Scene::bare, &[])]),
    runs(
        "info",
        &[
            sample(Scene::bare, &["backwpup"]),
            Sample {
                case: "no-variants",
                ..sample(Scene::bare, &["imagify"])
            },
            Sample {
                case: "unknown",
                exit: 1,
                ..sample(Scene::bare, &["no-such-plugin"])
            },
        ],
    ),
];

#[test]
fn info_knows_every_listed_plugin() {
    let scene = Scene::bare().expect("no tool needed");
    let list = lab::json(&scene.run("list", &["list", "--json"], Stderr::Open));
    let plugins = list["plugins"].as_array().expect("plugins");
    assert!(!plugins.is_empty());
    for listed in plugins {
        let name = listed["name"].as_str().expect("name");
        let info = lab::json(&scene.run("info", &["info", name, "--json"], Stderr::Open));
        for field in ["name", "owner", "repo", "private"] {
            assert_eq!(info["plugin"][field], listed[field], "{name}: {field}");
        }
    }
}
