//! APVM CLI - Automation Plugin Version Manager
//!
//! Command-line interface for building and managing WordPress plugin versions.

// Use `status::print_line` instead: the one place that decides what a failed
// write to stderr means.
#![cfg_attr(not(test), deny(clippy::print_stderr))]

mod broken_pipe;
mod color;
mod commands;
mod defaults;
mod paths;
mod prompt;
mod sanitize;
mod status;
mod update_check;
mod usage;
mod usual_path;

// `openssl` is a dependency only to turn on its `vendored` feature (OpenSSL
// built from source and linked statically, for the Linux cross builds);
// naming it marks it used for Cargo's `unused_dependencies` lint.
#[cfg(feature = "vendored-openssl")]
use openssl as _;

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

use clap::{CommandFactory, Parser, Subcommand};
use tokio::runtime::Runtime;

use apvm_core::config_io::load_config_file_raw;
use apvm_core::container::{Kind, inside_container};
use apvm_core::license;
use apvm_core::projects::ProjectRegistry;
use apvm_core::{Advisor, Apvm};
use apvm_sites::PluginHints;
use apvm_sites::inventory::io as inventory_io;

use crate::commands::json::{self, Reply};
use crate::commands::license::Typed;
use crate::commands::{
    BuildArgs, BuildSetup, CacheArgs, ConfigArgs, Console, ContainerArgs, ContainerSettings,
    Failure, GroupArgs, INTERNAL_ERROR, InfoArgs, LicenseArgs, ServerArgs, SiteArgs, SkillArgs,
    Terminal, WpArgs, error_document, show_failure,
};
use crate::paths::Paths;

// ─────────────────────────────────────────────────────────────────────────────
// CLI Definition
// ─────────────────────────────────────────────────────────────────────────────

/// Combined version string used by `--version`.
///
/// `CARGO_PKG_VERSION` and `CARGO_PKG_AUTHORS` are set by Cargo at compile time
/// from `[package]` in `Cargo.toml`.
/// Source: <https://doc.rust-lang.org/cargo/reference/environment-variables.html>
///
/// Produces output like:
/// ```text
/// apvm 1.2.1
/// Sandy Figueroa <sandy@wp-media.me>
/// ```
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\n", env!("CARGO_PKG_AUTHORS"));

/// Automation Plugin Version Manager - Build and manage WordPress plugins
#[derive(Parser, Debug)]
#[command(name = "apvm")]
#[command(version = VERSION, about, before_help = concat!("Author: ", env!("CARGO_PKG_AUTHORS")))]
#[command(propagate_version = true)]
struct Cli {
    /// Enable verbose output (shows commands and full output)
    #[arg(long, global = true)]
    verbose: bool,

    /// Print one JSON document on stdout instead of text (progress,
    /// questions and errors stay on stderr)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

/// Available commands
#[derive(Subcommand, Debug)]
enum Commands {
    /// Build a plugin from a git reference (PR, branch, tag, commit, release)
    Build(BuildArgs),
    /// List all available plugins
    List,
    /// Show detailed information about a plugin
    Info(InfoArgs),
    /// Inspect and maintain the artifact cache
    Cache(CacheArgs),
    /// View or change configuration settings
    Config(ConfigArgs),
    /// Show or remove the images apvm makes for builds in a container
    Container(ContainerArgs),
    /// Store WP Rocket licenses in a private file on this machine
    ///
    /// A license is a name you choose, the email it was bought with, and its
    /// key. They are kept in ~/.apvm/licenses.json, or in the file APVM_LICENSES
    /// names, which only you can read. The key is asked for without showing it,
    /// and apvm never prints it. `apvm build wp-rocket <GIT_REF> --license
    /// <NAME>` puts one into the zip it delivers, `apvm wp install … wp-rocket
    /// <GIT_REF> --license <NAME>` into the plugin it installs on sites.
    /// `apvm license default <NAME>` makes one the default: a build typed at a
    /// terminal then uses it without --license, an install never does.
    License(LicenseArgs),
    /// Manage the SSH servers of the site inventory, and test SSH to them
    Server(ServerArgs),
    /// Manage the WordPress sites of the site inventory, and probe them over SSH
    Site(SiteArgs),
    /// Manage the groups of sites of the site inventory (never connects to them)
    Group(GroupArgs),
    /// Manage plugins on the inventory's sites over SSH: list, check, install, activate, deactivate, remove, ownership, any WP-CLI command
    Wp(WpArgs),
    /// Install or remove the apvm agent skill (Claude Code and other agents; project-local or global)
    Skill(SkillArgs),
    /// Update apvm to the latest version
    Update,
    /// Uninstall apvm from this system
    Uninstall {
        /// Skip the confirmation prompt
        #[arg(short = 'y', long = "yes")]
        yes: bool,
    },
}

// ─────────────────────────────────────────────────────────────────────────────
// Main Entry Point
// ─────────────────────────────────────────────────────────────────────────────

/// How long the exit waits for blocking work still running once the command
/// ended ([`run_to_end`]).
///
/// It never cuts off work that must finish: commands await their own
/// blocking work. What can be left is work given up on: the update check's
/// DNS lookup, the read of a `--repo` directory that did not answer in time,
/// or a build's cache write that did not end in time (reported as a warning;
/// ending it half-way leaves no record in the cache).
const EXIT_PATIENCE: Duration = Duration::from_secs(2);

/// The stack the whole run gets ([`on_own_stack`]): what Linux and macOS give a
/// program's main thread. Windows gives it 1 MB, and a debug build of
/// `apvm wp install --container` has needed 1.9 MB.
const STACK_SIZE: usize = 8 * 1024 * 1024;

/// Main entry point: runs the command on a stack of its own.
///
/// The whole run sits inside [`broken_pipe::run`]: a closed output pipe
/// (`apvm list | head -1`) then unwinds — dropping build workspaces and temp
/// files — and exits quietly with [`broken_pipe::EXIT_CODE`].
fn main() -> ExitCode {
    broken_pipe::install();

    // Initialize tracing (only if RUST_LOG is set)
    init_tracing();

    let args: Vec<OsString> = std::env::args_os().collect();
    on_own_stack(STACK_SIZE, || broken_pipe::run(|| start(&args)))
}

/// Run `body` on a thread with a stack of `size` bytes and wait for it, so that
/// apvm does not depend on what the system gives its main thread: 1 MB on
/// Windows, elsewhere what `ulimit -s` says.
///
/// The thread is called `main`, as panic messages name it. A panic goes on in
/// the caller, without a second message. Signals end the process whichever
/// thread it has.
///
/// # Arguments
///
/// * `size` - The size of the stack in bytes. The system reserves it, and only
///   takes memory for what is used
/// * `body` - The work. When the system refuses the thread, it runs on the
///   caller's stack: most commands need far less than `size`
///
/// # Returns
///
/// `body`'s value.
fn on_own_stack<T: Send>(size: usize, body: impl Fn() -> T + Sync) -> T {
    thread::scope(|scope| {
        let builder = thread::Builder::new().name("main".into()).stack_size(size);
        match builder.spawn_scoped(scope, &body) {
            Ok(thread) => thread
                .join()
                .unwrap_or_else(|payload| panic::resume_unwind(payload)),
            Err(_) => body(),
        }
    })
}

/// Build the async runtime and run the command on it.
///
/// A `current_thread` Tokio runtime is enough for a CLI (git, GitHub API,
/// builds) and has lower overhead. It is built by hand rather than with
/// `#[tokio::main]`, so that [`run_to_end`] shuts it down.
///
/// # Arguments
///
/// * `args` - The raw arguments, the program's name first
fn start(args: &[OsString]) -> ExitCode {
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => run_to_end(runtime, run(args), EXIT_PATIENCE),
        Err(e) => {
            let message = no_runtime(&e, args, &mut Terminal::new().console());
            status::try_print_line(&format!("Error: {message}"));
            ExitCode::FAILURE
        }
    }
}

/// What to say when the async runtime could not start; its document is
/// printed here when `--json` was asked for (the arguments are not parsed
/// yet).
///
/// # Arguments
///
/// * `error` - Why it could not start
/// * `args` - The raw arguments
/// * `console` - The run's console
fn no_runtime(error: &io::Error, args: &[OsString], console: &mut Console<'_>) -> String {
    let message = format!("could not start the async runtime: {error}");
    if usage::json_requested(args)
        && let Ok(document) = error_document(INTERNAL_ERROR, &message, Vec::new())
    {
        console.show(&document, true);
    }
    message
}

/// Run `future` on `runtime`, then shut the runtime down, waiting at most
/// `patience` for blocking work still running.
///
/// Merely dropping a runtime waits for that work without a limit, so a
/// thread stuck on a file lock would keep apvm from exiting. A panic (a
/// closed output pipe, see [`broken_pipe`]) is held back until the same
/// shutdown is done, then goes on unwinding.
///
/// # Arguments
///
/// * `runtime` - The runtime, used up by this call
/// * `future` - The work
/// * `patience` - The longest wait after `future` ended; with nothing
///   running there is no wait
///
/// # Returns
///
/// `future`'s value.
fn run_to_end<F: Future>(runtime: Runtime, future: F, patience: Duration) -> F::Output {
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| runtime.block_on(future)));
    runtime.shutdown_timeout(patience);
    outcome.unwrap_or_else(|payload| panic::resume_unwind(payload))
}

/// Run one CLI invocation end to end.
///
/// Parses the arguments (`--version`, `--help` and argument errors end here,
/// in [`usage::end`], so they need no home directory), runs the command
/// ([`execute`], which with `--json` also prints its document), reports its
/// error if any, and — as the very last output — surfaces an
/// available-update notice via [`update_check`]. Owns the final [`ExitCode`]
/// so ordering between the command's error and the update notice is
/// guaranteed.
///
/// # Arguments
///
/// * `args` - The raw arguments, the program's name first
async fn run(args: &[OsString]) -> ExitCode {
    // The run's one console: it keeps the notices of the `--json` document.
    let mut terminal = Terminal::new();
    let mut console = terminal.console();

    let cli = match parse(args) {
        Ok(cli) => cli,
        Err(error) => {
            return ExitCode::from(usage::end(&error, &Cli::command(), args, &mut console));
        }
    };
    if cli.json {
        status::set_best_effort();
        prompt::require_visible();
    }
    // Boxed, so that the frames below do not each carry the size of a command
    let (result, checker) = Box::pin(execute(cli, &mut console)).await;

    // Report the command's own error first... Written without panicking:
    // the command already failed, and that exit status must survive a
    // closed stderr instead of becoming the broken-pipe status. A quiet
    // status query (`apvm wp is-active --quiet`) prints nothing at all.
    let (exit, silent) = exit_status(&result);
    if let Err(e) = &result
        && !silent
    {
        status::try_print_line(&format!("Error: {e}"));
    }

    // ...then the update notice, as the last thing printed. Skipped entirely
    // when no check was started (ineligible command, non-TTY, or opted out).
    if let Some(checker) = checker {
        checker.finish_and_report().await;
    }

    ExitCode::from(exit)
}

/// The command `args` ask for.
///
/// # Arguments
///
/// * `args` - The raw arguments, the program's name first
///
/// # Errors
///
/// What clap refuses, `--help` and `--version` (errors to clap too),
/// `--json` with a command that prints nothing
/// ([`usage::json_with_quiet`]), and a value that was meant to be the option
/// `--license` or `--no-license` ([`usage::license_as_a_value`]).
fn parse(args: &[OsString]) -> std::result::Result<Cli, clap::Error> {
    let cli = Cli::try_parse_from(args)?;
    if cli.json && is_quiet(&cli.command) {
        return Err(usage::json_with_quiet(Cli::command(), args));
    }
    let values = typed(&cli.command);
    let mut values = values.iter();
    if let Some(pasted) = values.find_map(|(_, it)| usage::pasted_option(it)) {
        return Err(usage::license_as_a_value(Cli::command(), args, pasted));
    }
    Ok(cli)
}

/// All that was typed to a `command` that has the option `--license`
/// (`build` and `wp install`), whichever argument clap took it for: what
/// [`BuildArgs::typed`] and [`WpArgs::typed`] search for a key too.
///
/// # Arguments
///
/// * `command` - The command parsed
fn typed(command: &Commands) -> Vec<Typed> {
    let registry = ProjectRegistry::with_known_projects;
    match command {
        Commands::Build(args) => args.typed(&registry()),
        Commands::Wp(args) => args.typed(&registry()),
        _ => Vec::new(),
    }
}

/// Whether `command` prints nothing at all (`apvm wp is-active --quiet`).
///
/// # Arguments
///
/// * `command` - The command parsed
fn is_quiet(command: &Commands) -> bool {
    matches!(command, Commands::Wp(args) if args.is_quiet())
}

/// The failure of a `command` that could not start because of `error`, with
/// the exit code that command documents for it ([`WpArgs::not_started`];
/// any other command: 1). The config file's errors are
/// [`Failure::unusable_config`]'s instead.
///
/// # Arguments
///
/// * `command` - The parsed command
/// * `error` - What stopped it
fn not_started(command: &Commands, error: apvm_core::Error) -> Failure {
    let failure = Failure::command(error, INTERNAL_ERROR);
    match command {
        Commands::Wp(args) => args.not_started(failure),
        _ => failure,
    }
}

/// [`not_started`], its document printed with `--json`.
///
/// # Arguments
///
/// * `cli` - The parsed arguments
/// * `error` - What stopped the command
/// * `console` - The run's console
fn refuse_start(cli: &Cli, error: apvm_core::Error, console: &mut Console<'_>) -> Failure {
    let failure = not_started(&cli.command, error);
    if cli.json {
        show_failure(&failure, console);
    }
    failure
}

/// Run the parsed command, with the non-blocking background update check
/// started first so the two overlap. With `--json`, its document is printed
/// here, whatever stopped it.
///
/// Every path of apvm derives from the home directory: without one, no
/// command runs, and that is reported as any command's error.
///
/// # Arguments
///
/// * `cli` - The parsed arguments
/// * `console` - The run's console, for the `--json` document
///
/// # Returns
///
/// The command's result, and the update check to finish once that result is
/// reported (`None` when none was started).
async fn execute(
    cli: Cli,
    console: &mut Console<'_>,
) -> (
    std::result::Result<(), CommandError>,
    Option<update_check::Checker>,
) {
    if let Err(e) = defaults::require_home() {
        return (Err(refuse_start(&cli, e, console).into()), None);
    }
    // Config + notifier state live under the APVM home.
    let paths = Paths::new(defaults::default_apvm_dir().clone());
    let checker = update_check::maybe_start(&paths, update_check_eligible(&cli.command));
    let result = if cli.json {
        json::finish(reply(&cli, &paths, console).await, console).map_err(Into::into)
    } else {
        dispatch(cli, &paths).await
    };
    (result, checker)
}

/// Whether `command` may show the update notice: not `update` (does its
/// own check), `uninstall` (about to remove apvm), or a `--quiet` status
/// query (`apvm wp is-active --quiet` prints nothing at all).
///
/// # Arguments
///
/// * `command` - The command parsed
fn update_check_eligible(command: &Commands) -> bool {
    !is_quiet(command) && !matches!(command, Commands::Update | Commands::Uninstall { .. })
}

/// The exit code of a command's `result` (plan §5.5: 0 on success; a
/// status query's [`Failure::Unmet`] 1 or 3, its [`Failure::Refused`] 2;
/// any other error 1), and
/// whether its error must not be printed (`--quiet`).
///
/// # Arguments
///
/// * `result` - The command's result
fn exit_status(result: &std::result::Result<(), CommandError>) -> (u8, bool) {
    let Err(error) = result else {
        return (0, false);
    };
    match error.downcast_ref::<Failure>() {
        Some(failure) => (failure.exit_code(), failure.is_silent()),
        None => (1, false),
    }
}

/// Why a command failed: an `apvm-core` error, or an inventory command's
/// own failure (which renders its problems one per line). [`run`] prints it
/// after `Error: ` and exits with [`exit_status`]'s code.
type CommandError = Box<dyn std::error::Error>;

/// Run the command with `--json`, for [`json::finish`] to print its
/// document. The counterpart of [`dispatch`].
///
/// The `match` has no `_`: a new command does not compile without a JSON
/// path. What a command that prints its own document returns is wrapped,
/// never propagated with `?`: that would print a second one.
///
/// # Arguments
///
/// * `cli` - The parsed arguments
/// * `paths` - The APVM home's paths
/// * `console` - The run's console, for the notices of the document
///
/// # Errors
///
/// What stopped the command before it had a document.
async fn reply(
    cli: &Cli,
    paths: &Paths,
    console: &mut Console<'_>,
) -> std::result::Result<Reply, Failure> {
    let command = &cli.command;
    let inventory = || paths.inventory_file(inventory_io::env_override());
    let licenses = || paths.licenses_file(license::env_override());
    let control_dir = paths.ssh_control_dir();
    match command {
        Commands::Build(args) => {
            let (config, containers) = load_settings(paths).map_err(Failure::unusable_config)?;
            let apvm = connect(config).await.map_err(|e| not_started(command, e))?;
            let setup = BuildSetup {
                licenses: &licenses(),
                containers: &containers,
                is_inside: inside_container,
                recommend: Advisor::recommend,
            };
            args.reply(&apvm, setup, cli.verbose, console).await
        }
        Commands::List => commands::list::reply(&instance(command, paths).await?.registry),
        Commands::Info(args) => args.reply(&instance(command, paths).await?.registry, console),
        Commands::Cache(args) => {
            let config = load_config(paths).map_err(Failure::unusable_config)?;
            args.reply(&config.cache_dir, console)
        }
        Commands::Config(args) => args.reply(paths, console),
        Commands::Container(args) => {
            let (_, containers) = load_settings(paths).map_err(Failure::unusable_config)?;
            let engine = containers.engine().map_err(|e| not_started(command, e))?;
            args.reply(engine).await
        }
        Commands::License(args) => args.reply(&licenses(), console),
        Commands::Server(args) => Ok(Reply::Printed(
            args.execute(&inventory(), control_dir).await,
        )),
        Commands::Site(args) => Ok(Reply::Printed(
            args.execute(&inventory(), control_dir).await,
        )),
        Commands::Group(args) => Ok(Reply::Printed(args.execute(&inventory()))),
        Commands::Wp(args) => {
            let hints = plugin_hints().map_err(|e| not_started(command, e))?;
            let outcome = wp(args, paths, &hints, &inventory(), control_dir, cli.verbose).await;
            Ok(Reply::Printed(outcome))
        }
        Commands::Skill(args) => args.reply(cli.verbose, console),
        Commands::Update => commands::update::reply(paths, console).await,
        Commands::Uninstall { yes } => {
            let engine = chosen_engine(paths).unwrap_or_default();
            commands::uninstall::reply(*yes, engine, console).await
        }
    }
}

/// The apvm instance a `command` run with `--json` needs: the effective
/// configuration ([`load_config`]), then [`connect`].
///
/// # Arguments
///
/// * `command` - The parsed command
/// * `paths` - The APVM home's paths
///
/// # Errors
///
/// [`Failure::unusable_config`] for the config file; else [`not_started`]'s.
async fn instance(command: &Commands, paths: &Paths) -> std::result::Result<Apvm, Failure> {
    let config = load_config(paths).map_err(Failure::unusable_config)?;
    connect(config).await.map_err(|e| not_started(command, e))
}

/// Dispatch to the appropriate command handler, for text output
/// ([`reply`]: `--json`).
///
/// Separated from [`run`] so the update-notifier orchestration stays free of
/// per-command branching. Each handler owns its user-facing success output;
/// this returns the command's `Result` for [`run`] to map to an exit code.
async fn dispatch(cli: Cli, paths: &Paths) -> std::result::Result<(), CommandError> {
    // Config command doesn't need APVM instance — handle it early
    if let Commands::Config(args) = &cli.command {
        return Ok(args.execute(paths)?);
    }

    // Container command only asks the engine, which the config file may name —
    // handle it early
    if let Commands::Container(args) = &cli.command {
        return Ok(args.execute(chosen_engine(paths)?).await?);
    }

    // License command only uses its file (APVM_LICENSES when set and not
    // empty, else ~/.apvm/licenses.json) — handle it early
    let licenses = || paths.licenses_file(license::env_override());
    if let Commands::License(args) = &cli.command {
        return Ok(args.execute(&licenses())?);
    }

    // Update command has its own GitHub client — handle it early
    if matches!(cli.command, Commands::Update) {
        return Ok(commands::update::execute(paths).await?);
    }

    // Skill command is self-contained (embedded files, no network) — handle
    // it early
    if let Commands::Skill(args) = &cli.command {
        return Ok(args.execute(cli.verbose)?);
    }

    // Uninstall command is self-contained — handle it early. A config file that
    // cannot be read must not keep anybody from it
    if let Commands::Uninstall { yes } = &cli.command {
        return Ok(
            commands::uninstall::execute(*yes, chosen_engine(paths).unwrap_or_default()).await?,
        );
    }

    // Inventory commands need neither the config file nor a GitHub client;
    // only `server test|add` and `site test|add` connect (SSH, with shared
    // connections in ~/.apvm/ssh-mux). APVM_INVENTORY (when set and not
    // empty) replaces the default ~/.apvm/inventory.json.
    let inventory = || paths.inventory_file(inventory_io::env_override());
    let control_dir = paths.ssh_control_dir();
    match &cli.command {
        Commands::Server(args) => return Ok(args.execute(&inventory(), control_dir).await?),
        Commands::Site(args) => return Ok(args.execute(&inventory(), control_dir).await?),
        Commands::Group(args) => return Ok(args.execute(&inventory())?),
        Commands::Wp(args) => {
            let hints = plugin_hints().map_err(|e| not_started(&cli.command, e))?;
            return Ok(wp(args, paths, &hints, &inventory(), control_dir, cli.verbose).await?);
        }
        _ => {}
    }

    let (config, containers) = load_settings(paths)?;

    // Cache maintenance operates on the resolved cache directory and needs no
    // GitHub client — handle it before creating the APVM instance. It works
    // regardless of the `cache` on/off setting.
    if let Commands::Cache(args) = &cli.command {
        return Ok(args.execute(&config.cache_dir)?);
    }

    let apvm = connect(config).await?;

    // Dispatch to the appropriate command
    match cli.command {
        Commands::Build(args) => {
            let setup = BuildSetup {
                licenses: &licenses(),
                containers: &containers,
                is_inside: inside_container,
                recommend: Advisor::recommend,
            };
            args.execute(&apvm, setup, cli.verbose).await?;
        }
        Commands::List => {
            commands::list::execute(&apvm);
        }
        Commands::Info(args) => {
            args.execute(&apvm)?;
        }
        Commands::Cache(_) => unreachable!("handled above"),
        Commands::Config(_) => unreachable!("handled above"),
        Commands::Container(_) => unreachable!("handled above"),
        Commands::License(_) => unreachable!("handled above"),
        Commands::Server(_) => unreachable!("handled above"),
        Commands::Site(_) => unreachable!("handled above"),
        Commands::Group(_) => unreachable!("handled above"),
        Commands::Wp(_) => unreachable!("handled above"),
        Commands::Skill(_) => unreachable!("handled above"),
        Commands::Update => unreachable!("handled above"),
        Commands::Uninstall { .. } => unreachable!("handled above"),
    }

    Ok(())
}

/// The effective configuration: the config file's values over the
/// defaults, then `APVM_CACHE_DIR` (if set) over the cache directory —
/// applied before any command runs, so both the `cache` command (which
/// uses the directory directly) and builds see the same location.
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
///
/// # Returns
///
/// It, and what the same file says about containers, which is no part of the
/// core's configuration.
///
/// # Errors
///
/// The config file cannot be read or parsed.
fn load_settings(paths: &Paths) -> apvm_core::Result<(apvm_core::Config, ContainerSettings)> {
    let file = load_config_file_raw(paths.config_file())?;
    let containers = ContainerSettings::of(&file);
    let config = file.merge(&paths.to_config());
    Ok((
        apvm_core::config_io::apply_env_overrides(config),
        containers,
    ))
}

/// The configuration of [`load_settings`] alone.
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
///
/// # Errors
///
/// As there.
fn load_config(paths: &Paths) -> apvm_core::Result<apvm_core::Config> {
    load_settings(paths).map(|(config, _)| config)
}

/// The container engine the config file names, if any.
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
///
/// # Errors
///
/// Those of [`load_settings`] and [`ContainerSettings::engine`].
fn chosen_engine(paths: &Paths) -> apvm_core::Result<Option<Kind>> {
    let (_, containers) = load_settings(paths)?;
    containers.engine()
}

/// The apvm instance of `config`, with automatic token resolution
/// (config → `GITHUB_TOKEN` → `GH_TOKEN` → gh CLI); the token's source
/// is logged for debugging.
///
/// # Arguments
///
/// * `config` - The effective configuration ([`load_config`])
///
/// # Errors
///
/// The instance cannot be made.
async fn connect(config: apvm_core::Config) -> apvm_core::Result<Apvm> {
    let apvm = Apvm::new_with_token_resolution(config).await?;
    if let Some(source) = apvm.token_source() {
        tracing::info!("GitHub token from: {}", source);
    } else {
        tracing::debug!("No GitHub token found, using anonymous mode");
    }
    Ok(apvm)
}

/// What apvm's own builders declare about their WordPress plugins (no config
/// file or GitHub client needed).
///
/// # Errors
///
/// Invalid declarations (not expected).
fn plugin_hints() -> apvm_core::Result<PluginHints> {
    ProjectRegistry::with_known_projects().plugin_hints()
}

/// Run an `apvm wp` command; the run logs go to `~/.apvm/logs/sites`. Only
/// `wp install <PLUGIN> <GIT_REF>` builds, so only it loads the config and
/// makes an apvm instance: that once its build runs, but what the config says
/// about containers is read before the plan (a failure of either is the
/// build's, `--json` included).
///
/// # Arguments
///
/// * `args` - The command
/// * `paths` - The APVM home's paths
/// * `hints` - The plugins apvm knows ([`plugin_hints`])
/// * `inventory` - The inventory file
/// * `control_dir` - Where shared SSH connections' sockets go
/// * `verbose` - `--verbose` (a build's commands and output)
///
/// # Errors
///
/// The command's failure; with `--json` its document is printed already.
async fn wp(
    args: &WpArgs,
    paths: &Paths,
    hints: &PluginHints,
    inventory: &std::path::Path,
    control_dir: &std::path::Path,
    verbose: bool,
) -> std::result::Result<(), Failure> {
    let context = commands::wp::Context {
        inventory,
        log_dir: paths.sites_logs_dir(),
        hints,
    };
    let build = args.builds().then(|| commands::wp::BuildContext {
        licenses: paths.licenses_file(license::env_override()),
        cache_dir: build_cache_dir(paths.clone()),
        containers: build_containers(paths.clone()),
        is_inside: inside_container,
        recommend: Advisor::recommend,
        connect: build_connect(paths.clone()),
        verbose,
    });
    args.execute(&context, control_dir, build).await
}

/// What makes `wp install`'s apvm instance once its build runs: the
/// effective config ([`load_config`]; a failure is
/// [`Failure::unusable_config`]), then [`connect`].
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
fn build_connect(paths: Paths) -> commands::wp::Connect {
    Box::new(move || {
        let config = load_config(&paths).map_err(Failure::unusable_config);
        Box::pin(async move { Ok(connect(config?).await?) })
    })
}

/// What reads the cache directory for `wp install --license`: from the
/// effective config, whose failure is [`build_connect`]'s.
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
fn build_cache_dir(paths: Paths) -> commands::wp::CacheDir {
    Box::new(move || {
        let config = load_config(&paths).map_err(Failure::unusable_config)?;
        Ok(config.cache_dir)
    })
}

/// What reads the container settings for `wp install <PLUGIN> <GIT_REF>`: from
/// the config file, whose failure is [`build_connect`]'s.
///
/// # Arguments
///
/// * `paths` - The APVM home's paths
fn build_containers(paths: Paths) -> commands::wp::Containers {
    Box::new(move || {
        let (_, containers) = load_settings(&paths).map_err(Failure::unusable_config)?;
        Ok(containers)
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Initialization
// ─────────────────────────────────────────────────────────────────────────────

/// Initialize tracing/logging.
///
/// Enabled only when the `RUST_LOG` environment variable is set (`--verbose`
/// is separate: it shows the build commands' own output). Logs go to stderr,
/// so stdout keeps only the command's output, and are colored only when
/// stderr is a terminal and `NO_COLOR` is not set to a non-empty value.
///
/// # Examples
///
/// ```bash
/// # Normal usage (quiet — spinner only)
/// apvm build backwpup 123
///
/// # Verbose (shows commands and output)
/// apvm build backwpup 123 --verbose
///
/// # Debug mode (full tracing)
/// RUST_LOG=debug apvm build backwpup 123
///
/// # Trace mode (maximum verbosity)
/// RUST_LOG=trace apvm build backwpup 123
/// ```
fn init_tracing() {
    if tracing_requested() {
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_target(false) // Cleaner output without module paths
            // Diagnostics are not the command's output: keep them off stdout
            // (`RUST_LOG=debug apvm list | grep …` must still work), styled
            // by the same rules as apvm's other stderr text.
            .with_writer(std::io::stderr)
            .with_ansi(color::colors_enabled(color::Stream::Stderr))
            // A failed log write (closed stderr) is dropped: tracing would
            // otherwise report it with `eprintln!` on that same stream and
            // panic — possibly while unwinding, which aborts.
            .log_internal_errors(false)
            .init();
    }
}

/// Whether `RUST_LOG` diagnostics are enabled for this run (the variable is
/// set). Other output adapts to it, e.g. the build spinner steps aside.
pub(crate) fn tracing_requested() -> bool {
    std::env::var("RUST_LOG").is_ok()
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    use super::*;
    use crate::commands::Recorder;

    /// Far longer than any wait these tests expect.
    const TOO_LONG: Duration = Duration::from_secs(30);

    /// A runtime like `main`'s.
    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
    }

    /// What [`run_to_end`] gives for `end`, called while a blocking task
    /// waits for a file lock held during the whole call. Fails, instead of
    /// hanging, when the call waits for that task.
    fn end_with_a_stuck_task(end: fn() -> u8) -> thread::Result<u8> {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("lock");
        let held = File::create(&path).expect("the lock file");
        held.lock().expect("the lock");

        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let work = async move {
                let (started, waiting) = tokio::sync::oneshot::channel();
                tokio::task::spawn_blocking(move || {
                    let file = File::open(&path).expect("the lock file");
                    let _ = started.send(());
                    let _ = file.lock();
                });
                waiting.await.expect("the task started");
                end()
            };
            let run = || run_to_end(runtime(), work, Duration::from_millis(100));
            let _ = done.send(panic::catch_unwind(AssertUnwindSafe(run)));
        });
        // `held` is released only when this function returns.
        outcome
            .recv_timeout(TOO_LONG)
            .expect("the end must not wait for the stuck task")
    }

    /// The name and the id of the thread this runs on.
    fn this_thread() -> (Option<String>, thread::ThreadId) {
        let thread = thread::current();
        (thread.name().map(str::to_string), thread.id())
    }

    #[test]
    fn a_run_has_a_thread_of_its_own_called_main() {
        let (name, id) = on_own_stack(STACK_SIZE, this_thread);
        assert_eq!(name.as_deref(), Some("main"));
        assert_ne!(id, thread::current().id());
    }

    #[test]
    fn a_panic_on_the_own_stack_goes_on_in_the_caller() {
        let run = || on_own_stack(STACK_SIZE, || panic::panic_any("a real bug"));
        let payload = panic::catch_unwind(run).expect_err("the panic goes on");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"a real bug"));
    }

    #[test]
    fn a_run_without_a_thread_of_its_own_is_on_the_callers() {
        // No system has room for it
        let too_large = 1 << (usize::BITS - 1);
        assert_eq!(on_own_stack(too_large, this_thread), this_thread());
    }

    #[test]
    fn a_stuck_blocking_task_does_not_delay_the_end() {
        assert_eq!(end_with_a_stuck_task(|| 7).expect("no panic"), 7);
    }

    #[test]
    fn a_stuck_blocking_task_does_not_delay_a_panic() {
        // A closed stdout panics: its exit status must still be reached.
        let payload = end_with_a_stuck_task(|| panic::panic_any("closed pipe"))
            .expect_err("the panic goes on");
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"closed pipe"));
    }

    #[test]
    fn blocking_work_that_ends_in_time_is_waited_for_and_no_longer() {
        let finished = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&finished);
        let work = async move {
            let (started, running) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let _ = started.send(());
                thread::sleep(Duration::from_millis(100));
                flag.store(true, Ordering::SeqCst);
            });
            running.await.expect("the task started");
        };
        let start = Instant::now();
        run_to_end(runtime(), work, TOO_LONG);
        assert!(finished.load(Ordering::SeqCst), "the work was cut off");
        assert!(start.elapsed() < TOO_LONG, "the whole patience was spent");
    }

    #[test]
    fn cli_definition_is_consistent() {
        // clap's own self-check: catches duplicate short/long flags (e.g. a
        // second `-v` next to `--ver`), invalid defaults, broken
        // `conflicts_with` targets and similar wiring mistakes that would
        // otherwise only panic at runtime when the affected command is parsed.
        Cli::command().debug_assert();
    }

    #[test]
    fn a_runtime_that_cannot_start_has_a_document_only_with_json() {
        let shown = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            let error = io::Error::other("no descriptors");
            let mut recorder = Recorder::new();
            let message = recorder.run(None, |console| no_runtime(&error, &args, console));
            assert_eq!(message, "could not start the async runtime: no descriptors");
            (recorder.out, message)
        };
        for text in [
            &["apvm", "list"][..],
            &["apvm", "wp", "run", "--", "--json"],
        ] {
            assert_eq!(shown(text).0, "", "{text:?}");
        }
        let (out, message) = shown(&["apvm", "list", "--json"]);
        let document: serde_json::Value = serde_json::from_str(&out).expect("one document");
        assert_eq!(document["error"]["code"], "internal_error");
        assert_eq!(document["error"]["message"], message);
    }

    #[test]
    fn update_and_uninstall_parse_without_arguments() {
        // `run` keys the update-notifier opt-out on these exact variants.
        assert!(matches!(
            Cli::try_parse_from(["apvm", "update"]).map(|c| c.command),
            Ok(Commands::Update)
        ));
        assert!(matches!(
            Cli::try_parse_from(["apvm", "uninstall", "--yes"]).map(|c| c.command),
            Ok(Commands::Uninstall { yes: true })
        ));
        assert!(matches!(
            Cli::try_parse_from(["apvm", "uninstall"]).map(|c| c.command),
            Ok(Commands::Uninstall { yes: false })
        ));
    }

    #[test]
    fn update_notice_is_skipped_for_update_uninstall_and_quiet_queries() {
        let eligible = |args: &[&str]| {
            let argv = std::iter::once("apvm").chain(args.iter().copied());
            update_check_eligible(&Cli::try_parse_from(argv).unwrap().command)
        };
        for quiet in [
            &["wp", "is-active", "-s", "a", "x", "--quiet"][..],
            &["wp", "is-installed", "-s", "a", "x", "--quiet"],
            &["update"],
            &["uninstall", "-y"],
        ] {
            assert!(!eligible(quiet), "{quiet:?}");
        }
        for shown in [
            &["wp", "is-active", "-s", "a", "x"][..],
            &["wp", "is-installed", "-s", "a", "x", "--json"],
            &["wp", "status", "-s", "a", "x"],
            &["wp", "list", "-s", "a"],
            &["list"],
        ] {
            assert!(eligible(shown), "{shown:?}");
        }
    }

    #[test]
    fn exit_codes_are_0_1_or_a_status_querys_own_and_quiet_ones_print_nothing() {
        let unmet = |exit, quiet| -> std::result::Result<(), CommandError> {
            Err(Box::new(Failure::Unmet {
                message: "m".into(),
                code: "undetermined",
                exit,
                quiet,
            }))
        };
        assert_eq!(exit_status(&Ok(())), (0, false));
        assert_eq!(exit_status(&unmet(3, true)), (3, true));
        assert_eq!(exit_status(&unmet(1, false)), (1, false));
        let other: std::result::Result<(), CommandError> = Err("boom".into());
        assert_eq!(exit_status(&other), (1, false));
        let usage: std::result::Result<(), CommandError> =
            Err(Box::new(Failure::Usage("bad".into())));
        assert_eq!(exit_status(&usage), (1, false));
        let refused: std::result::Result<(), CommandError> =
            Err(Box::new(Failure::Usage("bad".into()).refused()));
        assert_eq!(exit_status(&refused), (2, false));
    }

    #[test]
    fn a_command_that_cannot_start_exits_with_its_documented_code() {
        let exit = |line: &str| {
            let cli = Cli::try_parse_from(line.split(' ')).expect(line);
            let error = apvm_core::Error::Config("no home".into());
            let failure = not_started(&cli.command, error);
            assert_eq!(failure.to_string(), "Configuration error: no home");
            exit_status(&Err(failure.into()))
        };
        for (line, code) in [
            // Status queries: 1 would mean "not met".
            ("apvm wp status -s a x", 2),
            ("apvm wp is-installed -s a x", 2),
            ("apvm wp is-installed -s a x --quiet", 2),
            ("apvm wp is-active -s a x", 2),
            ("apvm wp is-active -s a x --quiet", 2),
            // One site: any other status would be WP-CLI's own.
            ("apvm wp run -s a -- cache flush", 255),
            ("apvm wp run -s a -s b -- cache flush", 1),
            ("apvm wp run -g qa -- cache flush", 1),
            ("apvm wp list -s a", 1),
            ("apvm wp install -s a --zip x.zip", 1),
            ("apvm wp activate -s a x", 1),
            ("apvm wp deactivate -s a x", 1),
            ("apvm wp uninstall -s a x", 1),
            ("apvm wp reset -s a x", 1),
            ("apvm wp delete -s a x", 1),
            ("apvm wp ownership -s a x", 1),
            ("apvm list", 1),
            ("apvm server list", 1),
        ] {
            // Never silent: `--quiet` hides answers, not errors.
            assert_eq!(exit(line), (code, false), "{line}");
        }
    }

    #[test]
    fn json_is_global_and_reaches_the_commands_own_flag() {
        let parse = |line: &str| Cli::try_parse_from(line.split(' ')).expect(line);
        // Before, between and after the subcommands; `list` has no flag of
        // its own, `server list` has.
        for line in ["apvm --json list", "apvm list --json"] {
            assert!(parse(line).json, "{line}");
        }
        for line in [
            "apvm --json server list",
            "apvm server --json list",
            "apvm server list --json",
        ] {
            let cli = parse(line);
            assert!(cli.json, "{line}");
            assert!(
                matches!(&cli.command, Commands::Server(args) if args.json()),
                "{line}"
            );
        }
        for line in ["apvm list", "apvm server list"] {
            assert!(!parse(line).json, "{line}");
        }
    }

    #[test]
    fn json_after_two_dashes_is_not_apvms() {
        let json = |line: &str| Cli::try_parse_from(line.split(' ')).expect(line).json;
        assert!(!json("apvm wp run -s x -- plugin list --json"));
        assert!(json("apvm wp run -s x --json -- plugin list"));
        assert!(json("apvm --json wp run -s x -- plugin list"));
        assert!(!json("apvm config set token -- --json"));
    }

    #[test]
    fn what_stops_a_command_before_it_starts_has_a_code_of_its_own() {
        let code = |line: &str, error| {
            let cli = Cli::try_parse_from(line.split(' ')).expect(line);
            not_started(&cli.command, error).code()
        };
        // Not `build_failed`: nothing was built.
        for line in ["apvm list", "apvm wp status -s a x"] {
            let broken = apvm_core::Error::Project("no slug".into());
            assert_eq!(code(line, broken), "internal_error", "{line}");
            let no_home = apvm_core::Error::Config("no home".into());
            assert_eq!(code(line, no_home), "invalid_input", "{line}");
        }
    }

    #[test]
    fn without_a_home_directory_json_gives_one_document_and_text_none() {
        let refused = |line: &str| {
            let cli = Cli::try_parse_from(line.split(' ')).expect(line);
            let error = apvm_core::Error::Config("no home".into());
            let mut recorder = Recorder::new();
            let failure = recorder.run(None, |console| refuse_start(&cli, error, console));
            // stderr is left to `run`.
            assert_eq!(recorder.err, "", "{line}");
            (recorder.out, failure.exit_code())
        };
        for (line, exit) in [
            ("apvm list", 1),
            ("apvm wp is-active -s a x", 2),
            ("apvm wp run -s a -- x", 255),
        ] {
            assert_eq!(refused(line), (String::new(), exit), "{line}");
            let (out, code) = refused(&line.replacen("apvm", "apvm --json", 1));
            assert_eq!(code, exit, "{line}");
            let document: serde_json::Value = serde_json::from_str(&out).expect("one document");
            let error = &document["error"];
            assert_eq!(error["code"], "invalid_input", "{line}");
            assert_eq!(error["message"], "Configuration error: no home", "{line}");
        }
    }

    #[test]
    fn an_installs_build_never_quotes_the_config_file_in_its_document() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let paths = Paths::new(dir.path().to_path_buf());
        std::fs::write(paths.config_file(), r#"{"cache_enabled": "ghp_x"}"#).expect("config");
        let Err(failure) = runtime().block_on(build_connect(paths)()) else {
            panic!("the config file is not valid");
        };
        assert!(failure.to_string().contains("ghp_x"), "{failure}");
        let document = failure.to_json().expect("serializes");
        assert!(document.contains("invalid_input"), "{document}");
        assert!(!document.contains("ghp_x"), "{document}");
    }

    #[test]
    fn verbose_is_global_and_accepted_after_the_subcommand() {
        // `apvm build … --verbose` is the documented form, so the flag must
        // stay `global = true`.
        let cli = Cli::try_parse_from(["apvm", "list", "--verbose"]).expect("parses");
        assert!(cli.verbose);
    }
}
