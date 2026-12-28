//! Where a build runs and what is told of it. Whole builds with a fake engine:
//! `tests/cli_container_build.rs`.

use std::cell::{Cell, RefCell};

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::ResolvedRef;
use apvm_core::container::shown::Shown;
use apvm_core::container::{Error as Failure, Kind, Php, Presence};
use apvm_core::projects::ProjectRegistry;

use super::*;
use crate::commands::build::BuildFailure;
use crate::commands::inventory::Note;
use crate::commands::remote::tests::block_on;

/// `--container`.
const CONTAINER: BuildContainerArgs = BuildContainerArgs {
    container: true,
    no_container: false,
};

/// `--no-container`.
const NO_CONTAINER: BuildContainerArgs = BuildContainerArgs {
    container: false,
    no_container: true,
};

/// Neither.
const NOTHING: BuildContainerArgs = BuildContainerArgs {
    container: false,
    no_container: false,
};

/// The settings of a config file with these keys.
fn settings(keys: &[(ConfigKey, &str)]) -> ContainerSettings {
    let mut file = ConfigFile::default();
    for (key, value) in keys {
        file.set(*key, (*value).to_string());
    }
    ContainerSettings::of(&file)
}

/// `container` set to `value`.
fn default_is(value: &str) -> ContainerSettings {
    settings(&[(ConfigKey::Container, value)])
}

#[test]
fn an_option_comes_before_the_config_file_and_that_before_the_system() {
    let (unset, on, off) = (settings(&[]), default_is("true"), default_is("false"));
    let any = Some(ContainerRequest::new());
    // The option, the file, inside a container: the container, whether it is
    // told that there is none, whether it was looked for one around apvm
    for (args, settings, is_inside, request, is_nested, is_looked) in [
        (NOTHING, &unset, false, None, false, false),
        (NOTHING, &unset, true, None, false, false),
        (NOTHING, &off, true, None, false, false),
        (NOTHING, &on, false, any.clone(), false, true),
        (NOTHING, &on, true, None, true, true),
        (CONTAINER, &unset, false, any.clone(), false, false),
        (CONTAINER, &off, false, any.clone(), false, false),
        // Asked for there: the core refuses it
        (CONTAINER, &unset, true, any.clone(), false, false),
        (CONTAINER, &on, true, any, false, false),
        (NO_CONTAINER, &unset, false, None, false, false),
        (NO_CONTAINER, &on, false, None, false, false),
        (NO_CONTAINER, &on, true, None, false, false),
    ] {
        let looked = Cell::new(false);
        let placed = args.place(settings, || {
            looked.set(true);
            is_inside
        });
        let case = format!("{args:?}, {settings:?}, {is_inside}");
        let expected = Placed { request, is_nested };
        assert_eq!(placed, expected, "{case}");
        assert_eq!(looked.get(), is_looked, "{case}");
    }
}

#[test]
fn the_engine_of_the_config_file_is_the_only_one_for_a_container_and_no_matter_else() {
    let podman = (ConfigKey::ContainerEngine, "podman");
    let wanted = Some(ContainerRequest::new().engine(Some(Kind::Podman)));
    let place = |args: BuildContainerArgs, keys: &[(ConfigKey, &str)]| {
        let placed = args.place(&settings(keys), || false);
        placed.request
    };
    assert_eq!(place(CONTAINER, &[podman]), wanted);
    let on = (ConfigKey::Container, "true");
    assert_eq!(place(NOTHING, &[on, podman]), wanted);
    assert_eq!(place(NOTHING, &[podman]), None);

    let none = (ConfigKey::ContainerEngine, "nerdctl");
    let unknown = Some(ContainerRequest::new().unknown_engine());
    assert_eq!(place(CONTAINER, &[none]), unknown);
    assert_eq!(place(NOTHING, &[on, none]), unknown);
    assert_eq!(place(NOTHING, &[none]), None);
    assert_eq!(place(NO_CONTAINER, &[on, none]), None);
}

/// The engine that is recommended as ready, `podman` unless the user chose one,
/// if a container is recommended at all.
fn recommended(args: BuildContainerArgs, keys: &[(ConfigKey, &str)], inside: bool) -> Option<Kind> {
    let settings = settings(keys);
    let known = ProjectRegistry::with_known_projects();
    let project = known.get("wp-rocket").expect("known");
    let placed = args.place(&settings, || inside);
    let recommend: Recommend =
        |_, wanted| Advisor::knowing(Presence::Usable(wanted.unwrap_or(Kind::Podman)));
    let advisor = args.advisor(&placed, project, &settings, || inside, recommend);
    match block_on(advisor.presence()) {
        Some(Presence::Usable(engine)) => Some(engine),
        None => None,
        other => panic!("not recommended here: {other:?}"),
    }
}

#[test]
fn a_container_is_recommended_only_to_who_can_use_one_and_did_not_decline() {
    const ON: (ConfigKey, &str) = (ConfigKey::Container, "true");
    const OFF: (ConfigKey, &str) = (ConfigKey::Container, "false");
    const DOCKER: (ConfigKey, &str) = (ConfigKey::ContainerEngine, "docker");
    const UNKNOWN: (ConfigKey, &str) = (ConfigKey::ContainerEngine, "nerdctl");
    for (args, keys, engine) in [
        (NOTHING, &[][..], Some(Kind::Podman)),
        (NOTHING, &[OFF], Some(Kind::Podman)),
        (NOTHING, &[DOCKER], Some(Kind::Docker)),
        // It would be refused
        (NOTHING, &[UNKNOWN], None),
        (NO_CONTAINER, &[], None),
        (NO_CONTAINER, &[ON], None),
        // It is used
        (CONTAINER, &[], None),
        (NOTHING, &[ON], None),
    ] {
        assert_eq!(recommended(args, keys, false), engine, "{args:?} {keys:?}");
        assert_eq!(recommended(args, keys, true), None, "{args:?} {keys:?}");
    }
}

/// The event of a reference that is `source`.
fn resolved(source: RefSource) -> BuildEvent {
    BuildEvent::ReferenceResolved {
        resolved: ResolvedRef {
            input: "5.6.8".into(),
            source,
            git_ref: "v5.6.8".into(),
            commit_sha: None,
            fork: None,
        },
    }
}

/// What [`tell`] shows of `event`, and what it keeps.
fn told(event: &BuildEvent, is_nested: bool) -> (Vec<String>, Vec<Note>) {
    let shown = RefCell::new(Vec::new());
    let kept = BuildNotes::default();
    tell(event, is_nested, Some(&kept), &|line| {
        shown.borrow_mut().push(line.to_string());
    });
    (shown.into_inner(), kept.take(true))
}

#[test]
fn a_default_that_is_not_followed_is_told_once_it_is_known_to_be_a_build() {
    // A version that turned out to be a tag, and a branch
    for source in [
        RefSource::Tag("v5.6.8".into()),
        RefSource::Branch("develop".into()),
        RefSource::PullRequest(5),
    ] {
        let event = resolved(source);
        let note = Note {
            kind: "container_not_nested",
            message: "apvm runs in a container itself, so it builds here".into(),
        };
        let line = "Note: apvm runs in a container itself, so it builds here".to_string();
        assert_eq!(told(&event, true), (vec![line], vec![note]));
        assert_eq!(
            told(&event, false),
            (vec![], vec![]),
            "no container is the default"
        );
    }
    // Only downloaded
    let release = resolved(RefSource::Release("v5.6.8".into()));
    assert_eq!(told(&release, true), (vec![], vec![]));
    let warning = BuildEvent::Warning("w".into());
    assert_eq!(told(&warning, true), (vec![], vec![]));
}

#[test]
fn the_cost_of_the_image_is_told_with_the_engine_that_keeps_it() {
    let event = BuildEvent::ContainerImage(Cost {
        engine: Kind::Podman,
        download: 90_000_000,
        peak: 363_000_000,
        kept: 205_000_000,
    });
    let text = "Making the build image, once: about 90 MB to download, 370 MB of disk while it is \
                made, 210 MB kept by podman (apvm container clean removes it)";
    let note = Note {
        kind: "container_image",
        message: text.into(),
    };
    assert_eq!(told(&event, false), (vec![text.to_string()], vec![note]));
}

#[test]
fn only_trusted_code_is_sent_to_a_build_on_this_system() {
    let failure = |error, untrusted| {
        let error = Box::new(error);
        BuildFailure::Core(Error::Container { error, untrusted }).to_string()
    };
    let stopped = Failure::NotRunning {
        engine: Kind::Docker,
        detail: Shown::text("Cannot connect"),
    };
    let advice = "\nOr use --no-container: it builds on this machine, with your permissions";
    let text = failure(stopped.clone(), false);
    assert_eq!(text, format!("{stopped}{advice}"));
    assert_eq!(failure(stopped.clone(), true), stopped.to_string());
    for error in [
        Failure::InsideContainer,
        Failure::NoEngine { wanted: None },
        Failure::NotSupported {
            plugin: Shown::line("backwpup"),
        },
        Failure::HostMounts {
            engine: Kind::Podman,
            paths: vec![Shown::line("/home/a")],
        },
    ] {
        assert!(!failure(error, true).contains("--no-container"));
    }
    // How to choose another engine helps with any code
    let unknown = failure(Failure::UnknownEngine, true);
    assert!(unknown.ends_with("apvm config unset container-engine"));
    // A step that failed is no problem of the container's
    assert_eq!(system_advice(&Error::Build("npm ci".into())), None);
}

#[test]
fn the_summary_tells_what_is_known_of_the_container() {
    let origin = |php, engine| ContainerOrigin { php, engine };
    let built = origin(Some(Php::V7_4), Some(Kind::Docker));
    assert_eq!(
        summary_line(Some(&built)),
        "  Container: PHP 7.4 (docker)\n"
    );
    assert_eq!(
        summary_line(Some(&origin(None, None))),
        "  Container: yes\n"
    );
    assert_eq!(summary_line(None), "");
}
