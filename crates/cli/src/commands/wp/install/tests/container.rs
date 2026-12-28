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

/// `install -s shop <args>` prepared with `build`: the request, and the log.
fn prepared(args: &[&str], build: BuildContext) -> Result<(BuildPackageRequest, String), Failure> {
    let args = parse(&[&["-s", "shop"], args].concat()).expect("parses");
    let hints = hints();
    let context = Context {
        inventory: Path::new("unused"),
        log_dir: Path::new("unused"),
        hints: &hints,
    };
    let registry = ProjectRegistry::with_known_projects();
    let (_, notes, packager) = block_on(args.prepared(&context, &registry, Some(build)))?;
    let request = packager.expect("a build").request().clone();
    Ok((request, notes.log.concat()))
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
        let (build, log) = prepared(&args, context_with(keys)).expect("prepared");
        assert_eq!(build.container, request, "{option:?}, {keys:?}");
        assert_eq!(log, build.log_line());
        assert_eq!(log.ends_with(" container yes"), request.is_some(), "{log}");
        let source = build::source_text(&build);
        let told = source.ends_with("; in a container)\n\n");
        assert_eq!(told, request.is_some(), "{source}");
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
    for (option, is_stopped) in [
        (&[][..], true),
        (&["--container"], true),
        (&["--no-container"], false),
    ] {
        let args = parse(&[&["-s", "shop", "wp-rocket", "develop"], option].concat());
        let args = args.expect("parses");
        let made = Rc::new(Cell::new(false));
        let prepared = block_on(args.prepared(&context, &registry, Some(unreadable(&made))));
        let (_, _, packager) = prepared.expect("a plan needs no config");
        let failure = block_on(packager.expect("a build").make()).expect_err("no instance");
        let stopped = failure.to_string() == "no config in tests";
        assert_eq!(stopped, is_stopped, "{option:?}: {failure}");
        assert_eq!(made.get(), !is_stopped, "{option:?}");
    }
    // Nor is it read for zips alone
    let zip = parse(&["-s", "shop", "--zip", "a.zip"]).expect("parses");
    let (placed, failure) = zip.placed(Some(&unreadable(&Rc::default())));
    assert_eq!(placed, Placed::default());
    assert!(failure.is_none());
}
