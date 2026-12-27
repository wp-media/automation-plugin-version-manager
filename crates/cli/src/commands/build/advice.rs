//! What the user is told about building on this system, in `apvm build` and
//! `apvm wp install`: one place for the sentences ([`notes`]), whether they go
//! to the terminal, a `--json` document or a run log. The core only says what
//! it found ([`SystemBuild`]). It never stops a build.

use apvm_core::build::progress::BuildEvent;
use apvm_core::{PhpDiffers, SystemBuild};

use super::json::BuildNotes;
use crate::commands::inventory::Note;

/// Kind of the warning that the system's PHP is not the plugin's lowest one.
const PHP_DIFFERS: &str = "php_differs";

/// Tell what `event` says about this system, if anything: shown like a
/// warning of the build, and kept with its own kind.
///
/// # Arguments
///
/// * `plugin` - The plugin being built
/// * `event` - The build's event
/// * `told` - Keeps it for the document or the run log; `None`: nobody needs it
/// * `show` - Shows a [`BuildEvent::Warning`]
pub fn tell(
    plugin: &str,
    event: &BuildEvent,
    told: Option<&BuildNotes>,
    show: &dyn Fn(&BuildEvent),
) {
    let BuildEvent::SystemBuild(system) = event else {
        return;
    };
    for note in notes(plugin, system) {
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
    let messages = told.messages(PHP_DIFFERS).into_iter();
    messages.map(|text| format!("advice: {text}")).collect()
}

/// The sentences about building `plugin` on this system, in the order they are
/// told.
///
/// # Arguments
///
/// * `plugin` - The plugin being built
/// * `system` - What the core found
fn notes(plugin: &str, system: &SystemBuild) -> Vec<Note> {
    let php = system.php.map(|php| Note {
        kind: PHP_DIFFERS,
        message: php_differs(plugin, php),
    });
    php.into_iter().collect()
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

    /// What [`tell`] shows of `event`, and what it keeps.
    fn told(event: &BuildEvent) -> (Vec<String>, BuildNotes) {
        let shown = RefCell::new(Vec::new());
        let kept = BuildNotes::default();
        tell("wp-rocket", event, Some(&kept), &|shown_event| {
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
