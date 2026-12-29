//! `--container` and `--no-container` of `wp install`: what clap refuses, the
//! config file, and what the build, its `Source` line and the run log get.
//! Whole installs: `tests/cli_container_install.rs`.

use apvm_config::{ConfigFile, ConfigKey};
use apvm_core::ContainerRequest;
use apvm_core::container::Kind;
use clap::CommandFactory;

use super::*;
use crate::commands::wp::install::build::Packager;

/// A build context whose config file has `keys`.
fn context_with(keys: &'static [(ConfigKey, &'static str)]) -> BuildContext {
    let settings = move || {
        let mut file = ConfigFile::default();
        for (key, value) in keys {
            file.set(*key, (*value).to_string());
        }
        Ok(ContainerSettings::of(&file))
    };
    BuildContext {
        containers: Box::new(settings),
        ..context_recording(&Rc::default())
    }
}

/// `install -s shop <args>` prepared with `build`: the packager, and the notes.
fn prepared(args: &[&str], build: BuildContext) -> Result<(ApvmPackager, RunNotes), Failure> {
    let args = parse(&[&["-s", "shop"], args].concat()).expect("parses");
    let hints = hints();
    let context = Context {
        inventory: Path::new("unused"),
        log_dir: Path::new("unused"),
        hints: &hints,
    };
    let registry = ProjectRegistry::with_known_projects();
    let (_, notes, packager) = block_on(args.prepared(&context, &registry, Some(build)))?;
    Ok((packager.expect("a build"), notes))
}

#[test]
fn both_options_need_a_build_and_exclude_each_other() {
    let zip = ["-s", "shop", "--zip", "a.zip"];
    let build = ["-s", "shop", "wp-rocket", "develop"];
    for option in ["--container", "--no-container"] {
        let error = parse(&[&zip[..], &[option]].concat()).expect_err("no build");
        assert_eq!(error.kind(), ErrorKind::MissingRequiredArgument);
        assert!(error.to_string().contains("<PLUGIN>"), "{option}: {error}");
        assert!(parse(&[&build[..], &[option]].concat()).is_ok(), "{option}");
        // Beside a zip too, as the build's other options
        let both = [&build[..], &["--zip", "a.zip", option]].concat();
        assert!(parse(&both).is_ok(), "{option}");
    }
    let both = [&build[..], &["--container", "--no-container"]].concat();
    let error = parse(&both).expect_err("both");
    assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
}

#[test]
fn the_help_in_install_names_plugin_and_what_becomes_of_the_sites() {
    let help = Cli::command().render_long_help().to_string();
    let entry = |option: &str| {
        let at = help.find(&format!("      {option}\n")).expect("listed");
        let text = &help[at..];
        text[..text.find("\n\n      --").unwrap_or(text.len())].to_string()
    };
    let container = entry("--container");
    for part in ["With <PLUGIN>", "no site is changed", "only downloaded"] {
        let text = container.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains(part), "{part}: {container}");
    }
    assert!(entry("--no-container").contains("With <PLUGIN>"));
}

#[test]
fn the_option_then_the_config_file_say_where_it_is_built_and_it_is_logged() {
    const ON: (ConfigKey, &str) = (ConfigKey::Container, "true");
    const PODMAN: (ConfigKey, &str) = (ConfigKey::ContainerEngine, "podman");
    let any = Some(ContainerRequest::new());
    let podman = Some(ContainerRequest::new().engine(Some(Kind::Podman)));
    for (option, keys, request) in [
        (&[][..], &[][..], None),
        (&[], &[PODMAN], None),
        (&["--container"], &[], any),
        (&["--container"], &[PODMAN], podman),
        (&["--no-container"], &[ON], None),
    ] {
        let args = [&["wp-rocket", "develop"], option].concat();
        let (packager, notes) = prepared(&args, context_with(keys)).expect("prepared");
        let build = packager.request();
        assert_eq!(build.container, request, "{option:?}, {keys:?}");
        assert_eq!(notes.log, [build.log_line()]);
        assert!(notes.warnings.is_empty());
        let log = notes.log.concat();
        assert_eq!(log.ends_with(" container yes"), request.is_some(), "{log}");
        let source = build::source_text(build, packager.in_container());
        let told = source.ends_with("; in a container)\n\n");
        assert_eq!(told, request.is_some(), "{source}");
    }
}

#[test]
fn inside_a_container_only_the_option_asks_for_another_one() {
    for (option, is_asked) in [
        (&[][..], false),
        (&["--no-container"], false),
        (&["--container"], true),
    ] {
        let inside = BuildContext {
            is_inside: || true,
            ..context_with(&[(ConfigKey::Container, "true")])
        };
        let args = [&["wp-rocket", "develop"], option].concat();
        let (packager, notes) = prepared(&args, inside).expect("prepared");
        assert_eq!(packager.request().container.is_some(), is_asked);
        let log = notes.log.concat();
        assert_eq!(log.contains("container"), is_asked, "{option:?}: {log}");
    }
}

#[test]
fn an_unreadable_config_file_is_warned_about_and_nothing_is_said_that_only_it_tells() {
    let unreadable = || BuildContext {
        containers: Box::new(|| {
            let quoted = "invalid type: string \"ghp_SECRET\"";
            let error = apvm_core::Error::Config(quoted.into());
            Err(Failure::unusable_config(error))
        }),
        ..context_recording(&Rc::default())
    };
    let unknown = " container unknown";
    for (args, in_container, logged) in [
        // Not on Windows: a container may be wanted, which could build it
        (&["imagify", "develop"][..], InContainer::Unknown, unknown),
        (
            &["backwpup", "5.6.8", "--variants", "free"],
            InContainer::Unknown,
            unknown,
        ),
        (
            &["wp-rocket", "develop", "--container"],
            InContainer::Yes,
            " container yes",
        ),
        // Only downloaded, whatever the file says
        (
            &["backwpup", "release:v5.6.8", "--variants", "free"],
            InContainer::No,
            "no-cache no",
        ),
        // Known without the file, which the build needs all the same
        (
            &["wp-rocket", "develop", "--no-container"],
            InContainer::No,
            "no-cache no",
        ),
    ] {
        let (packager, notes) = prepared(args, unreadable()).expect("a plan");
        assert_eq!(packager.in_container(), in_container, "{args:?}");
        let log = notes.log.concat();
        assert!(log.ends_with(logged), "{args:?}: {log}");
        let source = packager.record(None).source.expect("a source");
        let source = serde_json::to_value(source).expect("serializes");
        let named = serde_json::to_value(in_container).expect("serializes");
        assert_eq!(source["container"], named, "{args:?}");
        // The document gets no secret; stderr says why
        let warning = &notes.warnings[..];
        let (line, kept) = packager.config_warning().expect("a warning");
        assert_eq!(warning, [kept], "{args:?}");
        assert_eq!(warning[0].kind, "config_unreadable");
        let message = &warning[0].message;
        let start = "the build will be refused until the config file is repaired, with \
                     --no-container too: ";
        assert!(message.starts_with(start) && line.starts_with(start));
        assert!(!message.contains("SECRET"), "{message}");
        assert!(line.contains("ghp_SECRET"), "{line}");
        // Nor does it change its mind once the build was refused for it
        block_on(packager.make(&|_| ())).expect_err("refused");
        assert_eq!(packager.in_container(), in_container, "{args:?}");
    }
}

#[test]
fn an_unreadable_config_file_stops_the_build_that_would_follow_it_but_no_plan() {
    // Readable again once the build starts
    let unreadable = |made: &Rc<Cell<bool>>| BuildContext {
        containers: Box::new(|| Err(Failure::Usage("no config in tests".into()))),
        ..context_recording(made)
    };
    let dir = Path::new("unused");
    let hints = hints();
    let context = Context {
        inventory: dir,
        log_dir: dir,
        hints: &hints,
    };
    let registry = ProjectRegistry::with_known_projects();
    for option in [&[][..], &["--container"], &["--no-container"]] {
        let args = parse(&[&["-s", "shop", "wp-rocket", "develop"], option].concat());
        let args = args.expect("parses");
        let made = Rc::new(Cell::new(false));
        let prepared = block_on(args.prepared(&context, &registry, Some(unreadable(&made))));
        let (_, _, packager) = prepared.expect("a plan needs no config");
        let failure = block_on(packager.expect("a build").make(&|_| ())).expect_err("no instance");
        let stopped = failure.to_string() == "no config in tests";
        assert!(stopped, "{option:?}: {failure}");
        assert!(!made.get(), "{option:?}");
    }
    // Nor is it read for zips alone
    let zip = parse(&["-s", "shop", "--zip", "a.zip"]).expect("parses");
    let not_read = || BuildContext {
        containers: Box::new(|| panic!("the config file is read")),
        ..context_recording(&Rc::default())
    };
    assert!(zip.placed(&registry, Some(&not_read())).is_none());
}

#[test]
fn a_container_is_recommended_for_a_known_plugin_unless_declined() {
    use apvm_core::container::Presence;
    let absent = Presence::Absent { wanted: None };
    for (args, inside, presence) in [
        (&["imagify", "develop"][..], false, Some(absent)),
        (&["imagify", "develop"], true, None),
        (&["imagify", "develop", "--no-container"], false, None),
        (&["wp-rocket", "develop", "--container"], false, None),
    ] {
        let context = BuildContext {
            is_inside: if inside { || true } else { || false },
            recommend: |_, _| Advisor::knowing(Presence::Absent { wanted: None }),
            ..context_recording(&Rc::default())
        };
        let registry = ProjectRegistry::with_known_projects();
        let args = parse(&[&["-s", "shop"], args].concat()).expect("parses");
        let place = args.placed(&registry, Some(&context)).expect("a build");
        assert_eq!(block_on(place.advisor.presence()), presence, "{args:?}");
    }
}
