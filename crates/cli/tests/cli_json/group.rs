//! Samples of `group`.

use crate::common::assert_exit;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// [`Scene::inventory`] and one more site, `docs`, in no group.
fn inventory_and_site() -> Option<Scene> {
    let scene = Scene::inventory()?;
    let add = [
        "site",
        "add",
        "docs",
        "--server",
        "qa",
        "--path",
        "/srv/docs",
        "--no-test",
    ];
    assert_exit(&scene.sandbox().run(&add), 0);
    Some(scene)
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "group add",
        &[sample(
            Scene::inventory,
            // In the order named, not the inventory's; the repeat counts once.
            &["new", "blog,shop", "blog", "--notes", "both"],
        )],
    ),
    runs(
        "group edit",
        &[
            sample(
                inventory_and_site,
                &["all", "--add", "docs", "--remove", "shop", "--notes", "two"],
            ),
            Sample {
                case: "unchanged",
                ..sample(Scene::inventory, &["all", "--add", "blog"])
            },
        ],
    ),
    runs("group list", &[sample(Scene::inventory, &[])]),
    runs("group show", &[sample(Scene::inventory, &["all"])]),
    runs("group remove", &[sample(Scene::inventory, &["all", "-y"])]),
];
