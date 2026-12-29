//! What the user is told about building on this system, in `apvm build` and
//! `apvm wp install`: one place for the sentences, whether they go to the
//! terminal, a question, a `--json` document or a run log. The core only says
//! what it found ([`SystemBuild`]). None of it stops a build.
//!
//! A container is recommended once per build at most, for the first of these
//! reasons: code of others ([`safer`]), another PHP than the plugin's lowest
//! one, Windows ([`recommendation`]). A build that is refused gets it with the
//! refusal ([`on_refusal`]). Whether it may be recommended at all, and which
//! engine there is, the [`Advisor`] knows.

use apvm_core::build::progress::BuildEvent;
use apvm_core::container::{Kind, Presence};
use apvm_core::projects::{Project, ProjectRegistry};
use apvm_core::{Advisor, Error, PhpDiffers, SystemBuild};

use super::json::BuildNotes;
use crate::commands::inventory::Note;

/// Kind of the warning that the system's PHP is not the plugin's lowest one.
const PHP_DIFFERS: &str = "php_differs";

/// Kind of the advice to build in a container.
pub const CONTAINER_ADVICE: &str = "container_advice";

/// What a container changes for code of others, and what it does not.
const WHY_SAFER: &str = "The scripts then run in a container and cannot read your files, keys or \
     token. They still reach the internet and your network, and the zip still holds this code.";

/// Tell what `event` says about this system, if anything: shown like a
/// warning of the build, and kept with its own kind.
///
/// # Arguments
///
/// * `plugin` - The plugin being built
/// * `event` - The build's event
/// * `is_advised` - Whether a container was recommended before, in the question
///   that was answered: not again then
/// * `told` - Keeps it for the document or the run log; `None`: nobody needs it
/// * `show` - Shows a [`BuildEvent::Warning`]. Best effort: a failed write must
///   not stop the build
pub fn tell(
    plugin: &str,
    event: &BuildEvent,
    is_advised: bool,
    told: Option<&BuildNotes>,
    show: &dyn Fn(&BuildEvent),
) {
    let BuildEvent::SystemBuild(system) = event else {
        return;
    };
    for note in notes(plugin, system, is_advised) {
        if let Some(told) = told {
            told.add(note.kind, &note.message);
        }
        show(&BuildEvent::Warning(note.message));
    }
}

/// The run log's lines for what was told: `advice: <sentence>`.
///
/// # Arguments
///
/// * `told` - What the build told
pub fn log_lines(told: &BuildNotes) -> Vec<String> {
    let messages = told.messages(&[PHP_DIFFERS, CONTAINER_ADVICE]).into_iter();
    messages.map(|text| format!("advice: {text}")).collect()
}

/// The advice for a build that was refused, after its message or in the
/// question about it. Looks for an engine if there is one to give.
///
/// # Arguments
///
/// * `error` - Why it was refused
/// * `advisor` - Whether a container may be recommended, and its engine
/// * `is_it` - Tells the plugin's project
///
/// # Returns
///
/// `None` for any error but the refusal of code of others and of a platform
/// that cannot build the plugin, and for a build in a container.
pub async fn on_refusal(
    error: &Error,
    advisor: &Advisor,
    is_it: impl Fn(&Project) -> bool,
) -> Option<String> {
    let is_untrusted = match error {
        Error::ForkNotApproved {
            in_container: false,
            ..
        }
        | Error::LocalRepoNotTrusted {
            in_container: false,
            ..
        }
        | Error::SourceRepoNotTrusted {
            in_container: false,
            ..
        } => true,
        Error::PlatformUnsupported { .. } => false,
        _ => return None,
    };
    let presence = advisor.presence().await?;
    Some(if is_untrusted {
        safer(presence, is_it)
    } else {
        the_way_out(presence)
    })
}

/// The sentences about building `plugin` on this system, in the order they are
/// told.
///
/// # Arguments
///
/// * `plugin` - The plugin being built
/// * `system` - What the core found
/// * `is_advised` - As for [`tell`]
fn notes(plugin: &str, system: &SystemBuild, is_advised: bool) -> Vec<Note> {
    let php = system.php.map(|php| Note {
        kind: PHP_DIFFERS,
        message: php_differs(plugin, php),
    });
    let advice = (!is_advised).then(|| recommendation(plugin, system));
    let advice = advice.flatten().map(|message| Note {
        kind: CONTAINER_ADVICE,
        message,
    });
    php.into_iter().chain(advice).collect()
}

/// Why a container is the better place for this build: the first reason that
/// there is.
///
/// # Arguments
///
/// * `plugin`, `system` - As for [`notes`]
///
/// # Returns
///
/// `None` without a reason, or when it may not be recommended: the core names
/// no engine then.
fn recommendation(plugin: &str, system: &SystemBuild) -> Option<String> {
    let presence = system.presence?;
    let add = add_container(presence);
    Some(if system.untrusted {
        safer(presence, |project| project.name == plugin)
    } else if let Some(php) = system.php.and_then(|php| php.container) {
        format!("To build with PHP {php}, {add}.")
    } else if system.windows_way {
        format!(
            "On Windows apvm packages {plugin} in another way than on macOS and Linux, so building \
             in a container is recommended: {add}."
        )
    } else {
        // An engine without any other reason: this is Windows
        format!("On Windows, building in a container is recommended: {add}.")
    })
}

/// The advice for code of others. Who follows it for a plugin with private
/// libraries gives them to that code, so it says that too.
///
/// # Arguments
///
/// * `presence` - The engine there is
/// * `is_it` - Tells the plugin's project
fn safer(presence: Presence, is_it: impl Fn(&Project) -> bool) -> String {
    let add = match presence {
        Presence::Usable(_) => "add --container".to_string(),
        _ => add_container(presence),
    };
    let libraries = private_libraries(is_it).map_or_else(String::new, |libraries| {
        format!(" They also get {libraries}.")
    });
    format!("Safer: {add}. {WHY_SAFER}{libraries}")
}

/// What code of others gets in a container besides itself, as the end of a
/// sentence: `the 3 private libraries backwpup needs, …`.
///
/// # Arguments
///
/// * `is_it` - Tells the plugin's project
///
/// # Returns
///
/// `None` for a plugin without private libraries, or one apvm does not know.
pub fn private_libraries(is_it: impl Fn(&Project) -> bool) -> Option<String> {
    let known = ProjectRegistry::with_known_projects();
    let project = known.list().find(|project| is_it(project))?;
    let count = project.builder.private_libraries().len();
    (count > 0).then(|| {
        format!(
            "the {count} private libraries {} needs, with their history, and could send them out",
            project.name
        )
    })
}

/// The advice for a plugin that this platform cannot build: how to follow the
/// error's own.
///
/// # Arguments
///
/// * `presence` - The engine there is
fn the_way_out(presence: Presence) -> String {
    let add = add_container(presence);
    let (first, rest) = add.split_at(1);
    format!("{}{rest}.", first.to_uppercase())
}

/// How to get a build in a container, as part of a sentence that whoever
/// follows it gets one with. It names the engine, and never repeats what that
/// said. Of a silent one it is not known whether it is stopped or only slow.
///
/// # Arguments
///
/// * `presence` - The engine there is
fn add_container(presence: Presence) -> String {
    match presence {
        Presence::Usable(engine) => format!("add --container ({engine} is ready)"),
        Presence::Silent(engine) => format!(
            "add --container ({engine} is installed, but gave no usable answer in time: check \
             that it runs)"
        ),
        Presence::Absent { wanted } => {
            let install = match wanted {
                None => "Docker, or Podman 4.0 or later",
                Some(Kind::Docker) => "docker",
                Some(Kind::Podman) => "podman 4.0 or later",
            };
            format!(
                "install {install},{} and add --container",
                or_no_engine(wanted)
            )
        }
        Presence::Foreign { wanted } => {
            let install = match wanted {
                None => "install Podman 4.0 or later, or ",
                Some(_) => "",
            };
            format!(
                "{install}let docker work with Docker (DOCKER_HOST, docker context),{} and add \
                 --container",
                or_no_engine(wanted)
            )
        }
    }
}

/// The other way out for who chose an engine: another one may be usable. Part of
/// a sentence, after a comma.
///
/// # Arguments
///
/// * `wanted` - The chosen engine; `None`: nothing to say
fn or_no_engine(wanted: Option<Kind>) -> &'static str {
    match wanted {
        Some(_) => " or choose no engine (apvm config unset container-engine),",
        None => "",
    }
}

/// What another PHP than the plugin's lowest one can do to the zip. Only what
/// it *may* do: that depends on the libraries Composer finds. When the plugin
/// pins the PHP they are picked for, that one is named, not the system's.
///
/// # Arguments
///
/// * `plugin` - The plugin being built
/// * `php` - The versions
fn php_differs(plugin: &str, php: PhpDiffers) -> String {
    let PhpDiffers {
        used,
        lowest,
        pinned,
        ..
    } = php;
    if used < lowest {
        format!(
            "This system builds with PHP {used}, but {plugin} needs PHP {lowest} or later at this \
             commit: the build may fail, or the zip may lack what it needs."
        )
    } else if let Some(pinned) = pinned {
        format!(
            "{plugin} supports PHP {lowest} or later, but its composer.json makes Composer pick \
             libraries for PHP {pinned}: the plugin may fail on sites with an older one."
        )
    } else {
        format!(
            "This system builds with PHP {used}, and {plugin} supports PHP {lowest} or later: \
             Composer may pick libraries that need the newer PHP, and then the plugin fails on \
             sites with an older one."
        )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use apvm_core::PhpVersion;
    use apvm_core::container::Kind;

    use super::*;

    const NEWER: &str = "This system builds with PHP 8.3, and wp-rocket supports PHP 7.4 or \
                         later: Composer may pick libraries that need the newer PHP, and then the \
                         plugin fails on sites with an older one.";
    const OLDER: &str = "This system builds with PHP 7.4, but wp-rocket needs PHP 8.0 or later at \
                         this commit: the build may fail, or the zip may lack what it needs.";

    const PINNED: &str = "wp-rocket supports PHP 7.4 or later, but its composer.json makes \
                          Composer pick libraries for PHP 8.2: the plugin may fail on sites with \
                          an older one.";

    /// The event of a build with PHP `used` of a plugin that supports `lowest`.
    fn event(used: (u32, u32), lowest: (u32, u32)) -> BuildEvent {
        event_pinned(used, lowest, None)
    }

    /// [`event`] of a plugin whose `composer.json` names `pinned`.
    fn event_pinned(
        used: (u32, u32),
        lowest: (u32, u32),
        pinned: Option<(u32, u32)>,
    ) -> BuildEvent {
        let php = |(major, minor)| PhpVersion { major, minor };
        let mut system = SystemBuild::default();
        system.php = PhpDiffers::between(php(used), php(lowest), pinned.map(php));
        BuildEvent::SystemBuild(system)
    }

    /// What there may be of an engine, with how each is added to a sentence. A
    /// chosen one is named, with the way out of that choice.
    const ENGINES: [(Presence, &str); 7] = [
        (
            Presence::Usable(Kind::Docker),
            "add --container (docker is ready).",
        ),
        (
            Presence::Silent(Kind::Podman),
            "add --container (podman is installed, but gave no usable answer in time: check that \
             it runs).",
        ),
        (
            Presence::Absent { wanted: None },
            "install Docker, or Podman 4.0 or later, and add --container.",
        ),
        (
            Presence::Absent {
                wanted: Some(Kind::Docker),
            },
            "install docker, or choose no engine (apvm config unset container-engine), and add \
             --container.",
        ),
        (
            Presence::Absent {
                wanted: Some(Kind::Podman),
            },
            "install podman 4.0 or later, or choose no engine (apvm config unset \
             container-engine), and add --container.",
        ),
        (
            Presence::Foreign { wanted: None },
            "install Podman 4.0 or later, or let docker work with Docker (DOCKER_HOST, docker \
             context), and add --container.",
        ),
        (
            Presence::Foreign {
                wanted: Some(Kind::Docker),
            },
            "let docker work with Docker (DOCKER_HOST, docker context), or choose no engine \
             (apvm config unset container-engine), and add --container.",
        ),
    ];

    /// The messages of `kind` that [`notes`] has for `system`.
    fn messages(system: &SystemBuild, is_advised: bool, kind: &str) -> Vec<String> {
        let notes = notes("wp-rocket", system, is_advised).into_iter();
        let of_kind = notes.filter(|note| note.kind == kind);
        of_kind.map(|note| note.message).collect()
    }

    /// Every combination of what the core can find. The expected advice is
    /// written out, not taken from the code.
    #[test]
    fn one_advice_at_most_and_for_the_first_reason() {
        let php = |(major, minor)| PhpVersion { major, minor };
        // Used, lowest and pinned PHP, and the one of T3 if it is one
        let phps = [
            (None, None),
            (Some(((8, 3), (7, 4), None)), Some("7.4")),
            (Some(((7, 4), (8, 0), None)), Some("8.0")),
            (Some(((8, 3), (7, 2), None)), Some("7.4")),
            // T1b: the pin holds in a container too
            (Some(((8, 3), (7, 4), Some((8, 2)))), None),
            // A container has the system's PHP, or none for the plugin
            (Some(((7, 4), (7, 2), None)), None),
            (Some(((8, 3), (8, 9), None)), None),
        ];
        for windows_way in [false, true] {
            for untrusted in [false, true] {
                for (versions, in_container) in phps {
                    let mut system = SystemBuild::default();
                    system.windows_way = windows_way;
                    system.untrusted = untrusted;
                    system.php = versions.and_then(|(used, lowest, pinned)| {
                        PhpDiffers::between(php(used), php(lowest), pinned.map(php))
                    });
                    assert_eq!(system.php.is_some(), versions.is_some());
                    let warned = usize::from(versions.is_some());
                    let case = format!("{windows_way} {untrusted} {versions:?}");

                    // It may not be recommended: only the warning
                    for is_advised in [false, true] {
                        let kinds = [PHP_DIFFERS, CONTAINER_ADVICE];
                        let told = kinds.map(|kind| messages(&system, is_advised, kind).len());
                        assert_eq!(told, [warned, 0], "{case}");
                    }
                    for (presence, add) in ENGINES {
                        system.presence = Some(presence);
                        // The engine that is ready is not named to code of others
                        let bare = add.replace(" (docker is ready)", "");
                        let expected = if untrusted {
                            format!(
                                "Safer: {bare} The scripts then run in a container and cannot \
                                 read your files, keys or token. They still reach the internet \
                                 and your network, and the zip still holds this code."
                            )
                        } else if let Some(php) = in_container {
                            format!("To build with PHP {php}, {add}")
                        } else if windows_way {
                            format!(
                                "On Windows apvm packages wp-rocket in another way than on macOS \
                                 and Linux, so building in a container is recommended: {add}"
                            )
                        } else {
                            // The core names an engine without a reason only there
                            format!("On Windows, building in a container is recommended: {add}")
                        };
                        let case = format!("{case} {presence:?}");
                        let told = messages(&system, false, CONTAINER_ADVICE);
                        assert_eq!(told, [expected], "{case}");
                        // Not again after the question that had it
                        let told = messages(&system, true, CONTAINER_ADVICE);
                        assert!(told.is_empty(), "{case}");
                        for is_advised in [false, true] {
                            let told = messages(&system, is_advised, PHP_DIFFERS).len();
                            assert_eq!(told, warned, "{case}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn advice_for_code_of_others_tells_of_the_private_libraries_it_would_get() {
        let mut system = SystemBuild::default();
        system.untrusted = true;
        system.presence = Some(Presence::Usable(Kind::Docker));
        let line = " They also get the 3 private libraries backwpup needs, with their history, \
                    and could send them out.";
        for (plugin, end) in [
            ("backwpup", line),
            ("wp-rocket", ""),
            ("imagify", ""),
            ("nobody-knows-it", ""),
        ] {
            let told = recommendation(plugin, &system);
            let expected = format!("Safer: add --container. {WHY_SAFER}{end}");
            assert_eq!(told, Some(expected));
        }
        // Its own code does not have to be told
        system.untrusted = false;
        system.windows_way = true;
        let told = recommendation("backwpup", &system).expect("advice");
        assert!(!told.contains("libraries"), "{told}");
    }

    /// Not only for the one with a way of its own there, which has another text.
    #[test]
    fn on_windows_a_container_is_recommended_for_every_plugin() {
        let mut system = SystemBuild::default();
        system.presence = Some(Presence::Usable(Kind::Docker));
        let expected = "On Windows, building in a container is recommended: add --container \
                        (docker is ready).";
        for plugin in ["backwpup", "nobody-knows-it"] {
            let note = Note {
                kind: "container_advice",
                message: expected.into(),
            };
            assert_eq!(notes(plugin, &system, false), [note]);
        }
        // Declined, or not possible
        system.presence = None;
        assert_eq!(notes("backwpup", &system, false), []);
    }

    #[test]
    fn the_advice_follows_its_warning_wherever_it_is_told() {
        let BuildEvent::SystemBuild(mut system) = event((8, 3), (7, 4)) else {
            panic!("an event about the system");
        };
        system.presence = Some(Presence::Usable(Kind::Docker));
        let advice = "To build with PHP 7.4, add --container (docker is ready).";
        let (shown, kept) = told(&BuildEvent::SystemBuild(system));
        assert_eq!(shown, [NEWER, advice]);
        let logged = [NEWER, advice].map(|text| format!("advice: {text}"));
        assert_eq!(log_lines(&kept), logged);
        let kinds: Vec<_> = kept.take(true).iter().map(|note| note.kind).collect();
        assert_eq!(kinds, ["php_differs", "container_advice"]);
    }

    /// What [`tell`] shows of `event`, and what it keeps.
    fn told(event: &BuildEvent) -> (Vec<String>, BuildNotes) {
        let shown = RefCell::new(Vec::new());
        let kept = BuildNotes::default();
        tell("wp-rocket", event, false, Some(&kept), &|shown_event| {
            let BuildEvent::Warning(text) = shown_event else {
                panic!("not a warning: {shown_event:?}");
            };
            shown.borrow_mut().push(text.clone());
        });
        (shown.into_inner(), kept)
    }

    #[test]
    fn another_php_is_shown_logged_and_kept_with_its_kind() {
        for (event, text) in [
            (event((8, 3), (7, 4)), NEWER),
            (event((7, 4), (8, 0)), OLDER),
            (event_pinned((7, 4), (8, 0), Some((8, 0))), OLDER),
            (event_pinned((8, 3), (7, 4), Some((8, 2))), PINNED),
            (event_pinned((8, 1), (7, 4), Some((8, 2))), PINNED),
        ] {
            let (shown, kept) = told(&event);
            assert_eq!(shown, [text]);
            assert_eq!(log_lines(&kept), [format!("advice: {text}")]);
            let note = Note {
                kind: "php_differs",
                message: text.into(),
            };
            assert_eq!(kept.take(true), [note]);
        }
    }

    #[test]
    fn nothing_is_told_of_the_same_php_or_by_another_event() {
        for event in [
            event((7, 4), (7, 4)),
            event_pinned((8, 3), (7, 4), Some((7, 4))),
            BuildEvent::Warning("w".into()),
            BuildEvent::BuildSucceeded { artifacts: vec![] },
        ] {
            let (shown, kept) = told(&event);
            assert!(shown.is_empty(), "{shown:?}");
            assert!(log_lines(&kept).is_empty());
            assert_eq!(kept.take(true), []);
        }
    }

    #[test]
    fn a_warning_of_the_build_is_no_advice_in_the_log() {
        let kept = BuildNotes::default();
        kept.keep(&BuildEvent::Warning("no cache".into()), "");
        assert!(log_lines(&kept).is_empty());
    }
}
