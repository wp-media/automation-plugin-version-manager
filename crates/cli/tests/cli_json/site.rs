//! Samples of `site`.

use crate::common::assert_exit;
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::Scene;

/// A site that is ready, with one plugin.
fn ready() -> Option<Scene> {
    Scene::site("akismet active\n")
}

/// Make the empty groups `first` and `second` in `scene`, in this order.
fn with_groups(scene: Option<Scene>) -> Option<Scene> {
    let scene = scene?;
    for group in ["first", "second"] {
        assert_exit(&scene.sandbox().run(&["group", "add", group]), 0);
    }
    Some(scene)
}

/// [`ready`] with [`with_groups`].
fn ready_and_groups() -> Option<Scene> {
    with_groups(ready())
}

/// [`Scene::inventory`] with [`with_groups`].
fn inventory_and_groups() -> Option<Scene> {
    with_groups(Scene::inventory())
}

/// A site with a lock that a change left behind.
pub fn locked() -> Option<Scene> {
    let scene = ready()?;
    if let Scene::Lab(lab) = &scene {
        std::fs::create_dir(lab.lock_dir()).expect("lock");
        let holder = "token=0123456789abcdef0123456789abcdef\nby=qa@laptop\npid=42\n\
                      operation=activate\nstarted=2026-11-30T10:00:00Z\n";
        std::fs::write(lab.lock_dir().join("holder"), holder).expect("holder");
    }
    Some(scene)
}

/// A site with a file at the name of its lock.
fn not_a_lock() -> Option<Scene> {
    let scene = ready()?;
    if let Scene::Lab(lab) = &scene {
        std::fs::write(lab.lock_dir(), "").expect("a file");
    }
    Some(scene)
}

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "site add",
        &[
            // A deprecated policy, for a notice; the groups in another order
            // than the inventory's.
            sample(
                ready_and_groups,
                &[
                    "new",
                    "--server",
                    "lab",
                    "--path",
                    "<LAB>/site",
                    "--ownership",
                    "mirror-root",
                    "--group",
                    "second,first",
                ],
            ),
            Sample {
                case: "no-test",
                ..sample(
                    Scene::inventory,
                    &["new", "--server", "qa", "--path", "/srv/new", "--no-test"],
                )
            },
            // Nobody to ask whether to save it anyway: it joins no group.
            Sample {
                case: "failed",
                exit: 1,
                ..sample(
                    ready_and_groups,
                    &[
                        "new",
                        "--server",
                        "lab",
                        "--path",
                        "<LAB>/bin",
                        "--group",
                        "first",
                    ],
                )
            },
        ],
    ),
    runs(
        "site edit",
        &[
            sample(
                inventory_and_groups,
                &[
                    "shop",
                    "--timeout",
                    "90",
                    "--unset",
                    "url",
                    "--group",
                    "second,first",
                ],
            ),
            Sample {
                case: "unchanged",
                ..sample(
                    Scene::inventory,
                    &["shop", "--path", "/srv/shop", "--group", "all"],
                )
            },
        ],
    ),
    runs("site list", &[sample(Scene::inventory, &[])]),
    runs("site show", &[sample(Scene::inventory, &["shop"])]),
    runs("site remove", &[sample(Scene::inventory, &["shop", "-y"])]),
    runs("site test", &[sample(ready, &["lab"])]),
    runs(
        "site unlock",
        &[
            sample(locked, &["lab", "-y"]),
            Sample {
                case: "no-lock",
                ..sample(ready, &["lab"])
            },
            Sample {
                case: "not-ours",
                exit: 1,
                ..sample(not_a_lock, &["lab", "-y"])
            },
            // Nobody to ask, and no -y.
            Sample {
                case: "not-confirmed",
                exit: 1,
                ..sample(locked, &["lab"])
            },
        ],
    ),
];
