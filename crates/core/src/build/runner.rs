//! Build script runner.

use std::ffi::OsString;
use std::process::Output;
use std::time::Duration;

use apvm_container::run::{Ended, Ran};
use tokio::process::Command;
use which::which;

use crate::commands::deadline::within;
use crate::commands::trust::credential_env_values;
use crate::error::{Error, Result, timed_out_text};
use crate::git::{redact_credentials, redact_credentials_in_tail};

use super::BuildContext;
use super::php::{PhpVersion, parse_printed};
use super::plugins::{BuildArtifact, Builder, ToolDependency};
use super::progress::{BuildEvent, BuildPhase, BuildStep, NullReporter, ProgressReporter};
use super::result::{BuildResult, ProducedArtifact};

/// Prints the PHP that Composer itself runs with, since Composer 2.7, whatever
/// `php` on `PATH` is. Runs no plugin.
const COMPOSER_VERSION: &str = "composer --version --no-ansi --no-plugins";

/// Prints the version of the `php` on `PATH`. No quotes, which `cmd` would not
/// pass on as they are.
const PHP_VERSION: &str = "php --version";

/// The longest time the two commands above take together: what they tell is not
/// worth a longer wait.
const PHP_ANSWER: Duration = Duration::from_secs(10);

/// The most bytes kept of each stream of a command ([`BuildRunner::run`]): a
/// script that prints without end must not fill apvm's memory.
pub(super) const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// Output from a build run.
#[derive(Debug)]
pub struct BuildOutput {
    /// Whether the build succeeded.
    pub success: bool,
    /// Standard output: from [`BuildRunner::run`], its last 4 MiB.
    pub stdout: String,
    /// Standard error: from [`BuildRunner::run`], its last 4 MiB.
    pub stderr: String,
    /// Exit code if available.
    pub exit_code: Option<i32>,
}

impl From<Output> for BuildOutput {
    fn from(output: Output) -> Self {
        Self {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            exit_code: output.status.code(),
        }
    }
}

/// Runs build scripts.
pub struct BuildRunner<'r> {
    pub(super) context: BuildContext,
    pub(super) reporter: &'r dyn ProgressReporter,
    /// Environment variables removed from every command it runs
    /// ([`without_env`](Self::without_env)); empty by default.
    removed_env: Vec<OsString>,
    /// The longest time for each command of a build
    /// ([`step_limit`](Self::step_limit)); no limit by default.
    pub(super) step_limit: Option<Duration>,
    /// apvm's GitHub token, which no error shows
    /// ([`hide_token`](Self::hide_token)); `None` by default.
    token: Option<String>,
}

impl<'r> BuildRunner<'r> {
    /// Create a new build runner with the given build context.
    ///
    /// Uses [`NullReporter`] by default — all events are discarded.
    /// Use [`with_reporter`](Self::with_reporter) to attach a consumer.
    pub fn new(context: BuildContext) -> BuildRunner<'static> {
        BuildRunner {
            context,
            reporter: &NullReporter,
            removed_env: Vec::new(),
            step_limit: None,
            token: None,
        }
    }

    /// Create a new build runner with a progress reporter.
    ///
    /// The reporter receives all build events (phase changes, step progress,
    /// command output). Consumers decide how to render them.
    pub fn with_reporter(context: BuildContext, reporter: &'r dyn ProgressReporter) -> Self {
        Self {
            context,
            reporter,
            removed_env: Vec::new(),
            step_limit: None,
            token: None,
        }
    }

    /// Run every command (setup, build, tool installs) without the
    /// environment variables `names`, which apvm's own environment otherwise
    /// passes on. Used when building code that is not from the project's
    /// registry repository (a fork PR), so its scripts don't see the
    /// credentials those variables hold (tokens, the SSH agent). Adds to
    /// earlier calls; a name that is not set is
    /// ignored. On Windows names match case-insensitively (as the OS does).
    ///
    /// # Arguments
    ///
    /// * `names` - The variable names to remove
    #[must_use]
    pub fn without_env<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.removed_env.extend(names.into_iter().map(Into::into));
        self
    }

    /// Stop every command of a build (setup, build, tool install) that takes
    /// longer than `limit`; each one has all of it. A required command then
    /// fails with [`Error::BuildTimedOut`], naming its step; an optional tool
    /// install only warns. [`run`](Self::run) has no limit.
    ///
    /// # Arguments
    ///
    /// * `limit` - The longest time for one command, above zero; `None` for
    ///   no limit. A limit needs a Tokio runtime with time enabled
    #[must_use]
    pub fn step_limit(mut self, limit: Option<Duration>) -> Self {
        self.step_limit = limit;
        self
    }

    /// Keep apvm's GitHub `token` out of errors too, wherever a command got
    /// it (`~/.apvm/config.json`, `gh auth token`). The credentials of the
    /// environment always are ([`run`](Self::run)).
    ///
    /// # Arguments
    ///
    /// * `token` - The token; `None` without one
    #[must_use]
    pub fn hide_token(mut self, token: Option<&str>) -> Self {
        self.token = token.map(String::from);
        self
    }

    /// Check if a command is available in PATH.
    pub fn command_exists(cmd: &str) -> bool {
        which(cmd).is_ok()
    }

    /// Verify all tool dependencies are available, installing those that have
    /// an install command when missing.
    ///
    /// Each [`ToolDependency`] is processed according to its `required` and
    /// `install_commands` fields:
    ///
    /// | `required` | `install_commands` | Missing behavior                               |
    /// |------------|--------------------|-------------------------------------------------|
    /// | `true`     | non-empty          | Run install commands, fail if any command fails  |
    /// | `true`     | empty              | Fail immediately                                 |
    /// | `false`    | non-empty          | Run install commands, warn if any command fails  |
    /// | `false`    | empty              | Warn and continue                                |
    ///
    /// A command stopped at the [`step_limit`](Self::step_limit) has failed.
    pub async fn ensure_tool_dependencies(&self, deps: &[ToolDependency]) -> Result<()> {
        let mut missing_required: Vec<&str> = Vec::new();

        for dep in deps {
            if Self::command_exists(dep.name) {
                continue;
            }

            let has_install = !dep.install_commands.is_empty();

            match (dep.required, has_install) {
                // Required with install commands: run them in order, fail if any fails
                (true, true) => {
                    tracing::info!(
                        "Required tool '{}' is not installed. Attempting to install...",
                        dep.name
                    );
                    let step = install_step(dep);
                    self.reporter
                        .report(&BuildEvent::StepStarted { step: step.clone() });
                    for cmd in &dep.install_commands {
                        self.run_step(&step.label, cmd).await?;
                    }
                    self.reporter.report(&BuildEvent::StepCompleted { step });
                    tracing::info!("'{}' installed successfully.", dep.name);
                }
                // Required without install commands: collect for batch error
                (true, false) => {
                    missing_required.push(dep.name);
                }
                // Optional with install commands: run them, warn on failure
                (false, true) => {
                    tracing::info!(
                        "Optional tool '{}' is not installed. Attempting to install...",
                        dep.name
                    );
                    let step = install_step(dep);
                    self.reporter
                        .report(&BuildEvent::StepStarted { step: step.clone() });
                    let mut ok = true;
                    for cmd in &dep.install_commands {
                        if let Err(e) = self.run_step(&step.label, cmd).await {
                            let e = install_problem(&e);
                            self.reporter.report(&BuildEvent::Warning(format!(
                                "Failed to install optional tool '{}': {}",
                                dep.name, e
                            )));
                            tracing::warn!("Failed to install optional tool '{}': {}", dep.name, e);
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        self.reporter.report(&BuildEvent::StepCompleted { step });
                        tracing::info!("'{}' installed successfully.", dep.name);
                    }
                }
                // Optional without install commands: warn only
                (false, false) => {
                    self.reporter.report(&BuildEvent::Warning(format!(
                        "Optional tool '{}' is not installed. Some features may not work.",
                        dep.name
                    )));
                    tracing::warn!(
                        "Optional tool '{}' is not installed. Some features may not work.",
                        dep.name
                    );
                }
            }
        }

        if !missing_required.is_empty() {
            return Err(Error::Build(format!(
                "Missing required commands: {}. Please install them and ensure they are in PATH.",
                missing_required.join(", ")
            )));
        }

        Ok(())
    }

    /// Run a shell command with repo dir as working/current directory.
    ///
    /// On Unix, delegates to `sh -c` (POSIX shell).
    /// On Windows, delegates to `cmd /C` (Windows command interpreter).
    ///
    /// Source (Unix):   <https://pubs.opengroup.org/onlinepubs/9699919799/utilities/sh.html>
    /// Source (Windows): <https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd>
    ///
    /// Its environment is apvm's without the variables named with
    /// [`without_env`](Self::without_env) and those that point git at the
    /// repository apvm runs for ([`crate::git::isolate`]): from a hook of a
    /// linked worktree, the command's git would otherwise work there instead
    /// of in the clone.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] when the shell cannot be run. [`Error::Build`] when the
    /// command fails, with its stderr, where `[REDACTED]` replaces the
    /// credentials it could print ([`hide_token`](Self::hide_token)): the
    /// message is shown, logged and passed on. A successful command's output
    /// is returned as it is. Of a stream over 4 MiB only the last 4 MiB are
    /// kept, in both cases.
    pub async fn run(&self, command: &str) -> Result<BuildOutput> {
        let ran = capture(&mut self.shell(command)).await?;
        if !ran.output.success {
            return Err(command_failed(command, &ran.output, &self.stderr_of(&ran)));
        }
        Ok(ran.output)
    }

    /// The shell that runs `command` on this system, see [`run`](Self::run).
    ///
    /// # Arguments
    ///
    /// * `command` - The shell command
    fn shell(&self, command: &str) -> Command {
        #[cfg(unix)]
        let mut shell = {
            let mut shell = crate::process::command("sh");
            shell.arg("-c").arg(command);
            shell
        };

        #[cfg(windows)]
        let mut shell = {
            let mut shell = crate::process::command("cmd");
            shell.args(["/C", command]);
            shell
        };

        shell.current_dir(self.context.repo_dir());
        crate::git::isolate(shell.as_std_mut());
        for name in &self.removed_env {
            shell.env_remove(name);
        }
        shell
    }

    /// The PHP the build commands run with: Composer's own, else (Composer
    /// older than 2.7 does not tell) the one of `php`.
    ///
    /// Asked the way a command [`run`](Self::run)s, but in the workspace above
    /// the clone, so nothing of the code to build has a part in it. Takes 10 s
    /// at most, or the [`step_limit`](Self::step_limit) if that is shorter.
    ///
    /// # Returns
    ///
    /// `None` without an answer: no Composer, one that fails or takes too
    /// long, or neither tells. That is no error, as the build itself shows
    /// what is wrong with its tools.
    ///
    /// # Panics
    ///
    /// Outside a Tokio runtime with time enabled.
    pub async fn used_php(&self) -> Option<PhpVersion> {
        let limit = self.step_limit.unwrap_or(PHP_ANSWER).min(PHP_ANSWER);
        let answer = tokio::time::timeout(limit, Box::pin(self.ask_for_php())).await;
        let php = answer.ok().flatten();
        if php.is_none() {
            tracing::debug!("The PHP of the build is not known: neither composer nor php told");
        }
        php
    }

    /// [`Self::used_php`], for as long as it takes.
    async fn ask_for_php(&self) -> Option<PhpVersion> {
        let workspace = self.context.workspace_dir();
        let above = BuildRunner {
            context: BuildContext::new(workspace.to_path_buf(), workspace.to_path_buf()),
            reporter: &NullReporter,
            removed_env: self.removed_env.clone(),
            step_limit: None,
            token: None,
        };
        let composer = above.run(COMPOSER_VERSION).await.ok()?;
        if let Some(php) = printed_php(&composer) {
            return Some(php);
        }
        printed_php(&above.run(PHP_VERSION).await.ok()?)
    }

    /// The messages of a command, without the credentials of apvm's
    /// environment and without its token. Those kept from the command
    /// ([`without_env`](Self::without_env)) count too: it runs as the same
    /// user, who can read them elsewhere.
    ///
    /// # Arguments
    ///
    /// * `ran` - The command. When the start of its messages is missing, half
    ///   a credential may be left there, which goes too
    pub(super) fn stderr_of(&self, ran: &Captured) -> String {
        let mut credentials = credential_env_values();
        credentials.extend(self.token.clone());
        if ran.stderr_cut {
            redact_credentials_in_tail(&ran.output.stderr, &credentials)
        } else {
            redact_credentials(&ran.output.stderr, &credentials)
        }
    }

    /// [`run`](Self::run) `command` as a step of a build, within the
    /// [`step_limit`](Self::step_limit).
    ///
    /// # Arguments
    ///
    /// * `label` - The step's name, for the error
    /// * `command` - The shell command
    ///
    /// # Errors
    ///
    /// As `run`; [`Error::BuildTimedOut`] when the command was stopped.
    async fn run_step(&self, label: &str, command: &str) -> Result<BuildOutput> {
        within(self.step_limit, Some(label), self.run(command)).await
    }

    /// Run a full build using a Builder.
    ///
    /// This method orchestrates the complete build process for a project by executing
    /// a well-defined sequence of steps. Each step must complete successfully before
    /// proceeding to the next.
    ///
    /// # Build Sequence
    ///
    /// ```text
    /// ┌─────────────────────────────────────────────────────────────┐
    /// │                    BUILD PROCESS FLOW                       │
    /// └─────────────────────────────────────────────────────────────┘
    ///
    /// 1. VALIDATE VARIANTS
    ///    │  └─► Ensures requested variants are supported by the builder
    ///    ▼
    /// 2. ENSURE TOOL DEPENDENCIES
    ///    │  └─► Checks all tools, auto-installs those with install commands
    ///    ▼
    /// 3. CHANGE TO BUILD SUBDIRECTORY (if specified)
    ///    │  └─► Switches working directory to project-specific build folder
    ///    ▼
    /// 4. RUN SETUP COMMANDS
    ///    │  └─► Executes dependency installation (npm install, composer install)
    ///    ▼
    /// 5. PRE-BUILD HOOK
    ///    │  └─► Builder-specific preparation (modify configs, set versions)
    ///    ▼
    /// 6. RUN BUILD COMMANDS
    ///    │  └─► Executes variant-specific build scripts (compile, bundle)
    ///    ▼
    /// 7. BUILD HOOK
    ///    │  └─► Builder-specific mid-build processing
    ///    ▼
    /// 8. POST-BUILD HOOK
    ///    │  └─► Cleanup, artifact packaging, file organization
    ///    ▼
    /// ✓ BUILD COMPLETE
    /// ```
    ///
    /// # Arguments
    ///
    /// * `builder` - A trait object implementing [`Builder`] that provides project-specific
    ///   build configuration (commands, hooks, variants)
    /// * `version` - The semantic version string for this build (e.g., `"3.17.4"`)
    /// * `variants` - Slice of variant names to build. Pass an empty slice to build all
    ///   variants defined by the builder
    ///
    /// # Returns
    ///
    /// * `Ok(BuildResult)` - All build steps completed successfully with artifact information
    /// * `Err(Error::Build)` - A build step failed with details about the failure
    /// * `Err(Error::BuildTimedOut)` - A command reached the [`step_limit`](Self::step_limit)
    /// * `Err(Error::Io)` - File system or process execution error
    ///
    /// # Errors
    ///
    /// This function will return an error if:
    /// - An invalid variant is requested (not supported by the builder)
    /// - A required command is missing from PATH
    /// - The build subdirectory doesn't exist
    /// - Any setup, build, or hook command fails
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use std::path::PathBuf;
    /// use crate::build::BuildContext;
    /// use crate::build::runner::BuildRunner;
    /// use crate::build::plugins::WpRocketBuilder;
    ///
    /// async fn build_plugin() -> Result<(), Error> {
    ///     let context = BuildContext::new(
    ///         PathBuf::from("/tmp/wp-rocket-abc123/wp-rocket"),
    ///         PathBuf::from("/tmp/wp-rocket-abc123"),
    ///     );
    ///     let mut runner = BuildRunner::new(context);
    ///     let builder = WpRocketBuilder;
    ///
    ///     let result = runner.execute_build(&builder, "3.17.4", &[]).await?;
    ///     for artifact in &result.artifacts {
    ///         println!("  - {} ({} bytes)", artifact.filename, artifact.size);
    ///     }
    ///
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Note
    ///
    /// This method mutates `self` because it may change the repo directory
    /// in the build context if the builder specifies a build subdirectory.
    pub async fn execute_build(
        &mut self,
        builder: &dyn Builder,
        version: &str,
        variants: &[&str],
    ) -> Result<BuildResult> {
        // Validate requested variants
        builder.validate_variants(variants)?;

        // Ensure all tool dependencies are met
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::DependencyCheck,
            message: "Checking tool dependencies".into(),
        });
        self.ensure_tool_dependencies(&builder.tool_dependencies())
            .await?;
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::DependencyCheck,
        });

        // Change to build subdirectory if specified
        if let Some(subdir) = builder.build_subdirectory() {
            let new_dir = self.context.repo_dir().join(subdir);
            if !new_dir.exists() {
                return Err(Error::Build(format!(
                    "Build directory '{}' does not exist. Try cloning the repository first.",
                    new_dir.display()
                )));
            }
            self.context.set_repo_dir(new_dir);
        }

        // Run setup commands
        if !builder.setup_commands().is_empty() {
            self.reporter.report(&BuildEvent::PhaseStarted {
                phase: BuildPhase::Setup,
                message: "Running setup commands".into(),
            });
            for step in builder.setup_commands() {
                tracing::debug!("Running setup: {}", step.command);
                self.reporter
                    .report(&BuildEvent::StepStarted { step: step.clone() });
                self.run_step(&step.label, &step.command).await?;
                self.reporter.report(&BuildEvent::StepCompleted { step });
            }
            self.reporter.report(&BuildEvent::PhaseCompleted {
                phase: BuildPhase::Setup,
            });
        }

        // Pre-build hook
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::PreBuild,
            message: "Running pre-build hook".into(),
        });
        builder.pre_build_hook(&self.context, version, variants, self.reporter)?;
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::PreBuild,
        });

        // Run build commands for specified variants
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::Build,
            message: "Running build commands".into(),
        });
        for step in builder.build_commands(&self.context, version, variants) {
            tracing::debug!("Running build: {}", step.command);
            self.reporter
                .report(&BuildEvent::StepStarted { step: step.clone() });
            self.run_step(&step.label, &step.command).await?;
            self.reporter.report(&BuildEvent::StepCompleted { step });
        }
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::Build,
        });

        // Build hook
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::BuildHook,
            message: "Running build hook".into(),
        });
        builder.build_hook(&self.context, version, variants, self.reporter)?;
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::BuildHook,
        });

        // Post-build hook
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::PostBuild,
            message: "Running post-build hook".into(),
        });
        builder.post_build_hook(&self.context, version, variants, self.reporter)?;
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::PostBuild,
        });

        // Collect artifacts - builder resolves paths internally
        self.reporter.report(&BuildEvent::PhaseStarted {
            phase: BuildPhase::CollectArtifacts,
            message: "Collecting build artifacts".into(),
        });
        let build_artifacts = builder.artifacts(&self.context, version, variants)?;
        let artifacts = self.collect_artifacts(&build_artifacts)?;
        self.reporter.report(&BuildEvent::PhaseCompleted {
            phase: BuildPhase::CollectArtifacts,
        });

        // Determine which variants were built
        let variants_built = if builder.has_variants() {
            if variants.is_empty() {
                builder
                    .variants()
                    .iter()
                    .map(|v| v.id.to_string())
                    .collect()
            } else {
                variants.iter().map(|v| v.to_string()).collect()
            }
        } else {
            vec![]
        };

        self.succeeded(&artifacts);

        Ok(BuildResult::new(
            artifacts,
            self.context.repo_dir().to_path_buf(),
            version.to_string(),
            variants_built,
        ))
    }

    /// Log and report that the build succeeded.
    ///
    /// # Arguments
    ///
    /// * `artifacts` - What it made
    pub(super) fn succeeded(&self, artifacts: &[ProducedArtifact]) {
        tracing::info!(
            "Build completed successfully. {} artifacts produced.",
            artifacts.len()
        );
        self.reporter.report(&BuildEvent::BuildSucceeded {
            artifacts: artifacts.iter().map(|a| a.path.clone()).collect(),
        });
    }

    /// Collect and verify artifacts after build completes.
    ///
    /// Takes artifact definitions from the builder, resolves their paths,
    /// verifies the files exist, and returns sized `ProducedArtifact` entries.
    ///
    /// # Path Resolution
    ///
    /// - **Absolute** `source_path` — used as-is (for artifacts placed outside
    ///   the repo directory, e.g., in `workspace_dir`)
    /// - **Relative** `source_path` — resolved against `repo_dir`
    ///
    /// # Arguments
    ///
    /// * `build_artifacts` - Artifact definitions from the builder
    ///
    /// # Returns
    ///
    /// * `Ok(Vec<ProducedArtifact>)` - All artifacts collected successfully
    /// * `Err(Error::Build)` - An expected artifact file was not found
    ///
    /// # Examples
    ///
    /// ```text
    /// Relative path:      BuildArtifact { source_path: "dist/plugin.zip", ... }
    ///                             ↓
    /// Resolved:            /tmp/build-abc/my-plugin/dist/plugin.zip
    ///
    /// Absolute path:      BuildArtifact { source_path: "/tmp/build-abc/plugin.zip", ... }
    ///                             ↓
    /// Used as-is:          /tmp/build-abc/plugin.zip
    /// ```
    fn collect_artifacts(
        &self,
        build_artifacts: &[BuildArtifact],
    ) -> Result<Vec<ProducedArtifact>> {
        let mut artifacts = Vec::with_capacity(build_artifacts.len());

        for artifact in build_artifacts {
            let source = std::path::Path::new(&artifact.source_path);
            let path = if source.is_absolute() {
                source.to_path_buf()
            } else {
                self.context.repo_dir().join(source)
            };

            if !path.exists() {
                return Err(Error::Build(format!(
                    "Expected artifact not found: '{}'. \
                    The build may have failed silently or the artifact path is incorrect.",
                    path.display()
                )));
            }

            let metadata = std::fs::metadata(&path)?;
            let size = metadata.len();

            artifacts.push(ProducedArtifact::new(
                artifact.variant_id.clone(),
                path,
                artifact.target_name.clone(),
                size,
            ));
        }

        Ok(artifacts)
    }

    /// Get the build context.
    pub fn context(&self) -> &BuildContext {
        &self.context
    }
}

/// How a command of a build ended, on the system ([`capture`]) or in a
/// container ([`Ran`]).
pub(super) struct Captured {
    /// Its exit status, and the last 4 MiB of each stream.
    pub(super) output: BuildOutput,
    /// Whether the start of its stderr is missing.
    stderr_cut: bool,
}

impl From<Ran> for Captured {
    /// A step in a container. One that was cut off has no exit status.
    fn from(ran: Ran) -> Self {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        Self {
            output: BuildOutput {
                success: ran.ended == Ended::Done,
                stdout: text(&ran.stdout),
                stderr: text(&ran.stderr),
                exit_code: match ran.ended {
                    Ended::Done => Some(0),
                    Ended::Failed(code) => code,
                    Ended::CutOff => None,
                },
            },
            stderr_cut: ran.stderr_cut,
        }
    }
}

/// Run a command of a build on the system to its end.
///
/// # Arguments
///
/// * `command` - The program that runs it
///
/// # Errors
///
/// [`Error::Io`] when that cannot be run. How the command ended is no error
/// here.
async fn capture(command: &mut Command) -> Result<Captured> {
    let tail = crate::process::output_tail(command, OUTPUT_LIMIT).await?;
    Ok(Captured {
        output: tail.output.into(),
        stderr_cut: tail.stderr_cut,
    })
}

/// The error of a command of a build that failed.
///
/// # Arguments
///
/// * `command` - The shell command
/// * `output` - How it ended
/// * `stderr` - Its messages, safe to show ([`BuildRunner::stderr_of`])
pub(super) fn command_failed(command: &str, output: &BuildOutput, stderr: &str) -> Error {
    Error::Build(format!(
        "Command '{command}' failed with exit code {:?}: {stderr}",
        output.exit_code
    ))
}

/// The PHP version `output` names, on stdout or, where Composer prints it, on
/// stderr.
fn printed_php(output: &BuildOutput) -> Option<PhpVersion> {
    parse_printed(&output.stdout).or_else(|| parse_printed(&output.stderr))
}

/// The step reported while `tool`'s install commands run.
///
/// # Arguments
///
/// * `tool` - The missing tool
fn install_step(tool: &ToolDependency) -> BuildStep {
    let kind = if tool.required {
        "required"
    } else {
        "optional"
    };
    BuildStep::new(
        format!("Installing {kind} tool '{}'", tool.name),
        tool.install_commands.join(" && "),
    )
}

/// Why an optional tool was not installed, for the warning. A command that
/// was stopped at its limit does not say `The build was stopped`, as
/// [`Error::BuildTimedOut`] does: the build goes on.
///
/// # Arguments
///
/// * `error` - What the install command ended with
fn install_problem(error: &Error) -> String {
    match error {
        Error::BuildTimedOut { limit, .. } => timed_out_text(*limit, None),
        error => error.to_string(),
    }
}

#[cfg(all(test, unix))]
mod php_tests;

// The runner shells out through `sh -c`, so these tests are Unix-gated (the
// same assumption the git and end-to-end cache tests make).
#[cfg(all(test, unix))]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tempfile::TempDir;

    use super::*;
    use crate::build::plugins::BuildVariant;
    use crate::process::test_support::{self, during, jump, lines_written, must_end};

    /// A tool name that is never on `PATH`, to drive the "missing tool" paths.
    const MISSING_TOOL: &str = "apvm-test-tool-that-does-not-exist";
    /// A second never-installed tool, for the batched-error case.
    const OTHER_MISSING_TOOL: &str = "apvm-test-other-missing-tool";

    /// Reporter that keeps every event, so tests can assert on the timeline.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<BuildEvent>>);

    impl ProgressReporter for Recorder {
        fn report(&self, event: &BuildEvent) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    impl Recorder {
        /// Snapshot of all events received so far.
        fn events(&self) -> Vec<BuildEvent> {
            self.0.lock().unwrap().clone()
        }

        /// The phases that were started, in order.
        fn phases_started(&self) -> Vec<BuildPhase> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    BuildEvent::PhaseStarted { phase, .. } => Some(phase),
                    _ => None,
                })
                .collect()
        }

        /// Messages of every `Warning` event, in order.
        fn warnings(&self) -> Vec<String> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    BuildEvent::Warning(message) => Some(message),
                    _ => None,
                })
                .collect()
        }

        /// Labels of every completed step, in order.
        fn completed_steps(&self) -> Vec<String> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    BuildEvent::StepCompleted { step } => Some(step.label),
                    _ => None,
                })
                .collect()
        }
    }

    /// Fully scriptable builder: every hook records its call (and the repo dir
    /// it saw) so tests can verify ordering and the build-subdirectory switch.
    #[derive(Default)]
    struct ScriptBuilder {
        deps: Vec<ToolDependency>,
        setup: Vec<&'static str>,
        build: Vec<&'static str>,
        artifacts: Vec<BuildArtifact>,
        variants: Vec<&'static str>,
        subdir: Option<&'static str>,
        hook_calls: Mutex<Vec<(&'static str, PathBuf)>>,
    }

    impl ScriptBuilder {
        /// Record that hook `name` ran with `context`.
        fn record_hook(&self, name: &'static str, context: &BuildContext) {
            self.hook_calls
                .lock()
                .unwrap()
                .push((name, context.repo_dir().to_path_buf()));
        }

        /// Names of the hooks that ran, in order.
        fn hooks_run(&self) -> Vec<&'static str> {
            self.hook_calls
                .lock()
                .unwrap()
                .iter()
                .map(|(name, _)| *name)
                .collect()
        }
    }

    impl Builder for ScriptBuilder {
        fn tool_dependencies(&self) -> Vec<ToolDependency> {
            self.deps.clone()
        }
        fn setup_commands(&self) -> Vec<BuildStep> {
            self.setup
                .iter()
                .map(|cmd| BuildStep::new("setup", *cmd))
                .collect()
        }
        fn pre_build_hook(
            &self,
            context: &BuildContext,
            _: &str,
            _: &[&str],
            _: &dyn ProgressReporter,
        ) -> Result<()> {
            self.record_hook("pre", context);
            Ok(())
        }
        fn build_hook(
            &self,
            context: &BuildContext,
            _: &str,
            _: &[&str],
            _: &dyn ProgressReporter,
        ) -> Result<()> {
            self.record_hook("build", context);
            Ok(())
        }
        fn post_build_hook(
            &self,
            context: &BuildContext,
            _: &str,
            _: &[&str],
            _: &dyn ProgressReporter,
        ) -> Result<()> {
            self.record_hook("post", context);
            Ok(())
        }
        fn variants(&self) -> Vec<BuildVariant> {
            self.variants
                .iter()
                .map(|id| BuildVariant {
                    id,
                    name: id,
                    description: id,
                })
                .collect()
        }
        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            self.build
                .iter()
                .map(|cmd| BuildStep::new("build", *cmd))
                .collect()
        }
        fn artifacts(&self, _: &BuildContext, _: &str, _: &[&str]) -> Result<Vec<BuildArtifact>> {
            Ok(self.artifacts.clone())
        }
        fn build_subdirectory(&self) -> Option<&'static str> {
            self.subdir
        }
    }

    /// A single-output artifact at `source_path`, delivered as `plugin.zip`.
    fn artifact(source_path: impl Into<String>) -> BuildArtifact {
        BuildArtifact {
            variant_id: None,
            source_path: source_path.into(),
            target_name: "plugin.zip".to_string(),
        }
    }

    /// A temp workspace containing a `repo/` directory, plus its context.
    fn workspace() -> (TempDir, BuildContext) {
        let workspace = TempDir::new().unwrap();
        let repo = workspace.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        let context = BuildContext::new(repo, workspace.path().to_path_buf());
        (workspace, context)
    }

    /// Unwrap a [`Error::Build`] message, failing on any other outcome.
    fn build_error<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Build(message)) => message,
            other => panic!("expected Error::Build, got {other:?}"),
        }
    }

    /// Resolve symlinks (macOS `/var` → `/private/var`) for path equality.
    fn canonical(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap()
    }

    // ---- run -----------------------------------------------------------------

    #[tokio::test]
    async fn run_captures_stdout_and_executes_in_the_repo_dir() {
        let (_ws, context) = workspace();
        let runner = BuildRunner::new(context.clone());

        let output = runner.run("echo hello; pwd -P").await.unwrap();

        assert!(output.success);
        assert_eq!(output.exit_code, Some(0));
        let mut lines = output.stdout.lines();
        assert_eq!(lines.next(), Some("hello"));
        assert_eq!(
            lines.next().map(PathBuf::from),
            Some(canonical(context.repo_dir()))
        );
    }

    #[tokio::test]
    async fn run_failure_reports_command_exit_code_and_stderr() {
        let (_ws, context) = workspace();
        let runner = BuildRunner::new(context);

        let message = build_error(runner.run("echo boom >&2; exit 3").await);

        // All three are what a user needs to diagnose a failed build step.
        assert!(message.contains("echo boom >&2; exit 3"), "{message}");
        assert!(message.contains("exit code Some(3)"), "{message}");
        assert!(message.contains("boom"), "{message}");
    }

    #[test]
    fn without_env_accumulates_names() {
        let (_ws, context) = workspace();
        let runner = BuildRunner::new(context)
            .without_env(["A"])
            .without_env(vec![String::from("B")]);
        assert_eq!(
            runner.removed_env,
            [OsString::from("A"), OsString::from("B")]
        );
    }

    #[test]
    fn command_exists_detects_present_and_missing_tools() {
        assert!(BuildRunner::command_exists("sh"));
        assert!(!BuildRunner::command_exists(MISSING_TOOL));
    }

    // ---- ensure_tool_dependencies -------------------------------------------

    #[tokio::test]
    async fn present_tools_never_run_their_install_commands() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let runner = BuildRunner::with_reporter(context.clone(), &recorder);
        let deps = [ToolDependency::required_with_install(
            "sh",
            vec!["touch installed"],
        )];

        runner.ensure_tool_dependencies(&deps).await.unwrap();

        assert!(!context.repo_dir().join("installed").exists());
        assert!(recorder.events().is_empty(), "{:?}", recorder.events());
    }

    #[tokio::test]
    async fn missing_required_tools_fail_together_in_one_error() {
        let (_ws, context) = workspace();
        let runner = BuildRunner::new(context);
        let deps = [
            ToolDependency::required(MISSING_TOOL),
            ToolDependency::required("sh"),
            ToolDependency::required(OTHER_MISSING_TOOL),
        ];

        let message = build_error(runner.ensure_tool_dependencies(&deps).await);

        // Batched: the user learns about every missing tool at once.
        assert!(
            message.contains(&format!(
                "Missing required commands: {MISSING_TOOL}, {OTHER_MISSING_TOOL}."
            )),
            "{message}"
        );
    }

    #[tokio::test]
    async fn missing_required_tool_runs_install_commands_in_order() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let runner = BuildRunner::with_reporter(context.clone(), &recorder);
        let deps = [ToolDependency::required_with_install(
            MISSING_TOOL,
            vec!["echo one >> log", "echo two >> log"],
        )];

        runner.ensure_tool_dependencies(&deps).await.unwrap();

        let log = std::fs::read_to_string(context.repo_dir().join("log")).unwrap();
        assert_eq!(log, "one\ntwo\n");
        assert_eq!(
            recorder.completed_steps(),
            [format!("Installing required tool '{MISSING_TOOL}'")]
        );
    }

    #[tokio::test]
    async fn failed_required_install_aborts_without_running_later_commands() {
        let (_ws, context) = workspace();
        let runner = BuildRunner::new(context.clone());
        let deps = [ToolDependency::required_with_install(
            MISSING_TOOL,
            vec!["exit 7", "touch after"],
        )];

        let message = build_error(runner.ensure_tool_dependencies(&deps).await);

        assert!(message.contains("exit code Some(7)"), "{message}");
        assert!(!context.repo_dir().join("after").exists());
    }

    #[tokio::test]
    async fn failed_optional_install_only_warns_and_stops_installing() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let runner = BuildRunner::with_reporter(context.clone(), &recorder);
        let deps = [ToolDependency::optional_with_install(
            MISSING_TOOL,
            vec!["exit 1", "touch after"],
        )];

        runner.ensure_tool_dependencies(&deps).await.unwrap();

        let warnings = recorder.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].starts_with(&format!("Failed to install optional tool '{MISSING_TOOL}'"))
        );
        assert!(!context.repo_dir().join("after").exists());
        assert!(
            recorder.completed_steps().is_empty(),
            "a failed install must not be reported as completed"
        );
    }

    #[tokio::test]
    async fn successful_optional_install_completes_without_warning() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let runner = BuildRunner::with_reporter(context.clone(), &recorder);
        let deps = [ToolDependency::optional_with_install(
            MISSING_TOOL,
            vec!["touch installed"],
        )];

        runner.ensure_tool_dependencies(&deps).await.unwrap();

        assert!(context.repo_dir().join("installed").exists());
        assert!(recorder.warnings().is_empty());
        assert_eq!(
            recorder.completed_steps(),
            [format!("Installing optional tool '{MISSING_TOOL}'")]
        );
    }

    #[tokio::test]
    async fn missing_optional_tool_without_install_only_warns() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let runner = BuildRunner::with_reporter(context, &recorder);
        let deps = [ToolDependency::optional(MISSING_TOOL)];

        runner.ensure_tool_dependencies(&deps).await.unwrap();

        assert_eq!(
            recorder.warnings(),
            [format!(
                "Optional tool '{MISSING_TOOL}' is not installed. Some features may not work."
            )]
        );
    }

    // ---- execute_build ------------------------------------------------------

    #[tokio::test]
    async fn execute_build_runs_every_phase_in_order_and_collects_artifacts() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let builder = ScriptBuilder {
            setup: vec!["echo setup > setup.txt"],
            build: vec!["test -f setup.txt && printf 'zipbytes' > out.zip"],
            artifacts: vec![artifact("out.zip")],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::with_reporter(context.clone(), &recorder);

        let result = runner.execute_build(&builder, "1.2.3", &[]).await.unwrap();

        assert_eq!(
            recorder.phases_started(),
            [
                BuildPhase::DependencyCheck,
                BuildPhase::Setup,
                BuildPhase::PreBuild,
                BuildPhase::Build,
                BuildPhase::BuildHook,
                BuildPhase::PostBuild,
                BuildPhase::CollectArtifacts,
            ]
        );
        assert_eq!(builder.hooks_run(), ["pre", "build", "post"]);

        let expected = context.repo_dir().join("out.zip");
        assert_eq!(result.version, "1.2.3");
        assert_eq!(result.build_dir, context.repo_dir());
        assert!(result.variants_built.is_empty(), "single-output build");
        assert_eq!(result.artifacts.len(), 1);
        let produced = &result.artifacts[0];
        assert_eq!(produced.path, expected);
        assert_eq!(produced.filename, "plugin.zip");
        assert_eq!(produced.size, "zipbytes".len() as u64);
        assert!(matches!(
            recorder.events().last(),
            Some(BuildEvent::BuildSucceeded { artifacts }) if *artifacts == [expected.clone()]
        ));
    }

    #[tokio::test]
    async fn execute_build_skips_the_setup_phase_without_setup_commands() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let builder = ScriptBuilder::default();
        let mut runner = BuildRunner::with_reporter(context, &recorder);

        runner.execute_build(&builder, "1.0.0", &[]).await.unwrap();

        assert!(!recorder.phases_started().contains(&BuildPhase::Setup));
    }

    #[tokio::test]
    async fn execute_build_rejects_an_unknown_variant_before_doing_anything() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let builder = ScriptBuilder {
            variants: vec!["free", "pro"],
            setup: vec!["touch ran"],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::with_reporter(context.clone(), &recorder);

        let message = build_error(runner.execute_build(&builder, "1.0.0", &["gold"]).await);

        assert_eq!(message, "Unknown variant 'gold'. Available: free, pro");
        assert!(recorder.events().is_empty(), "nothing may start");
        assert!(!context.repo_dir().join("ran").exists());
    }

    #[tokio::test]
    async fn execute_build_switches_into_the_build_subdirectory() {
        let (_ws, context) = workspace();
        let subdir = context.repo_dir().join("plugin");
        std::fs::create_dir(&subdir).unwrap();
        let builder = ScriptBuilder {
            subdir: Some("plugin"),
            setup: vec!["pwd -P > setup-dir"],
            build: vec!["printf x > out.zip"],
            artifacts: vec![artifact("out.zip")],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context.clone());

        let result = runner.execute_build(&builder, "1.0.0", &[]).await.unwrap();

        // Commands, hooks, artifact resolution and the result all use the
        // subdirectory — not the repo root.
        let setup_dir = std::fs::read_to_string(subdir.join("setup-dir")).unwrap();
        assert_eq!(PathBuf::from(setup_dir.trim()), canonical(&subdir));
        assert!(
            builder
                .hook_calls
                .lock()
                .unwrap()
                .iter()
                .all(|(_, dir)| *dir == subdir)
        );
        assert_eq!(result.artifacts[0].path, subdir.join("out.zip"));
        assert_eq!(result.build_dir, subdir);
        assert_eq!(runner.context().repo_dir(), subdir);
    }

    #[tokio::test]
    async fn execute_build_fails_when_the_build_subdirectory_is_missing() {
        let (_ws, context) = workspace();
        let builder = ScriptBuilder {
            subdir: Some("missing"),
            setup: vec!["touch ran"],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context.clone());

        let message = build_error(runner.execute_build(&builder, "1.0.0", &[]).await);

        assert!(message.starts_with("Build directory '"), "{message}");
        assert!(message.contains("missing"), "{message}");
        assert!(!context.repo_dir().join("ran").exists());
    }

    #[tokio::test]
    async fn a_failing_build_command_stops_the_pipeline() {
        let (_ws, context) = workspace();
        let recorder = Recorder::default();
        let builder = ScriptBuilder {
            build: vec!["exit 2", "touch after"],
            artifacts: vec![artifact("out.zip")],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::with_reporter(context.clone(), &recorder);

        let message = build_error(runner.execute_build(&builder, "1.0.0", &[]).await);

        assert!(message.contains("exit code Some(2)"), "{message}");
        assert!(!context.repo_dir().join("after").exists());
        // Only the pre-build hook ran; nothing after the failed step did.
        assert_eq!(builder.hooks_run(), ["pre"]);
        assert!(
            !recorder
                .phases_started()
                .contains(&BuildPhase::CollectArtifacts)
        );
        assert!(
            !recorder
                .events()
                .iter()
                .any(|e| matches!(e, BuildEvent::BuildSucceeded { .. }))
        );
    }

    #[tokio::test]
    async fn a_missing_artifact_fails_the_build_with_its_path() {
        let (_ws, context) = workspace();
        let builder = ScriptBuilder {
            artifacts: vec![artifact("never-built.zip")],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context.clone());

        let message = build_error(runner.execute_build(&builder, "1.0.0", &[]).await);

        let expected = context.repo_dir().join("never-built.zip");
        assert!(
            message.starts_with(&format!(
                "Expected artifact not found: '{}'",
                expected.display()
            )),
            "{message}"
        );
    }

    #[tokio::test]
    async fn an_absolute_artifact_path_is_used_as_is() {
        // Builders such as WP Rocket package into the workspace, outside the
        // repo; an absolute path must not be re-rooted under `repo_dir`.
        let (ws, context) = workspace();
        let outside = ws.path().join("staged.zip");
        std::fs::write(&outside, b"abc").unwrap();
        let builder = ScriptBuilder {
            artifacts: vec![artifact(outside.to_string_lossy())],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context);

        let result = runner.execute_build(&builder, "1.0.0", &[]).await.unwrap();

        assert_eq!(result.artifacts[0].path, outside);
        assert_eq!(result.artifacts[0].size, 3);
    }

    #[tokio::test]
    async fn variants_built_lists_every_variant_when_none_requested() {
        let (_ws, context) = workspace();
        let builder = ScriptBuilder {
            variants: vec!["free", "pro"],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context);

        let all = runner.execute_build(&builder, "1.0.0", &[]).await.unwrap();
        let some = runner
            .execute_build(&builder, "1.0.0", &["pro"])
            .await
            .unwrap();

        assert_eq!(all.variants_built, ["free", "pro"]);
        assert_eq!(some.variants_built, ["pro"]);
    }

    #[tokio::test]
    async fn a_lone_variant_counts_as_single_output() {
        // `has_variants` needs more than one variant; a single one is treated
        // as a variant-less build (empty `variants_built`).
        let (_ws, context) = workspace();
        let builder = ScriptBuilder {
            variants: vec!["only"],
            ..ScriptBuilder::default()
        };
        let mut runner = BuildRunner::new(context);

        let result = runner.execute_build(&builder, "1.0.0", &[]).await.unwrap();

        assert!(result.variants_built.is_empty());
    }

    #[tokio::test]
    async fn dropping_a_running_step_kills_its_process() {
        // A cancelled build (e.g. its Node.js worker exited) must not leave
        // the current build step running.
        use crate::process::test_support::{running, sleeper_script, stops_soon, wait_for_pid};
        let (ws, context) = workspace();
        let pid_file = ws.path().join("pid");
        let runner = BuildRunner::new(context);
        let script = sleeper_script(&pid_file);

        let pending = tokio::spawn(async move { runner.run(&script).await });
        let pid = tokio::task::spawn_blocking(move || wait_for_pid(&pid_file))
            .await
            .unwrap();
        assert!(running(&pid), "precondition: the step is running");

        pending.abort();
        let _ = pending.await;

        assert!(
            stops_soon(&pid),
            "the step {pid} outlived its dropped build"
        );
    }

    // ---- step_limit ---------------------------------------------------------

    const HOUR: Duration = Duration::from_secs(3600);

    /// Runs for a minute with a process of its own (their PIDs in `pids`).
    const ENDLESS: &str = "echo $$ >> pids; sleep 60 & echo $! >> pids; wait";

    /// Leaves a process behind that holds the output pipe, and ends.
    const LEAVES_A_CHILD: &str = "echo $$ >> pids; sleep 60 & echo $! >> pids";

    /// Says that it runs (a line in `runs`), then waits for the next file
    /// `go-<n>`, for 40 s at most.
    const WAITS: &str = "echo run >> runs; n=$(grep -c run runs); i=0; \
        while [ ! -e go-$n ]; do i=$((i + 1)); [ $i -lt 2000 ] || exit 9; sleep 0.02; done";

    /// Run `test` in a [`workspace`], on a runtime whose clock [`jump`]
    /// moves; a hanging test fails.
    fn on_a_clock(test: impl AsyncFnOnce(BuildContext) + Send + 'static) {
        must_end(|| {
            let (_ws, context) = workspace();
            test_support::runtime().block_on(async { test(context).await });
        });
    }

    /// Run `work`, letting an hour pass once its [`ENDLESS`] command runs.
    async fn stopped_after_an_hour<T>(
        context: &BuildContext,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let pids = context.repo_dir().join("pids");
        let hour_passes = async {
            lines_written(&pids, 2).await;
            jump(HOUR);
        };
        during(work, hour_passes).await
    }

    /// Check that the two processes of [`ENDLESS`] are gone.
    async fn assert_killed(context: &BuildContext) {
        if test_support::tree_visible() {
            let pids = test_support::recorded_pids(&context.repo_dir().join("pids"));
            assert_eq!(pids.len(), 2, "the command and its own process");
            test_support::assert_all_gone(pids, "a process of the step").await;
        }
    }

    /// The step named by a limit of an hour that was reached.
    fn timed_out_step<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::BuildTimedOut {
                limit: HOUR,
                step: Some(step),
            }) => step,
            other => panic!("not stopped at the step limit: {other:?}"),
        }
    }

    #[test]
    fn every_kind_of_command_is_stopped_at_the_limit_with_its_label() {
        let install = ToolDependency::required_with_install(MISSING_TOOL, vec![ENDLESS]);
        let (setup, build) = (vec![ENDLESS, "touch after"], vec![ENDLESS, "touch after"]);
        let cases = [
            (
                vec![install],
                vec![],
                vec!["touch after"],
                "Installing required tool",
            ),
            (vec![], setup, vec!["touch after"], "setup"),
            (vec![], vec![], build, "build"),
        ];
        for (deps, setup, build, label) in cases {
            on_a_clock(async move |context: BuildContext| {
                let builder = ScriptBuilder {
                    deps,
                    setup,
                    build,
                    ..ScriptBuilder::default()
                };
                let mut runner = BuildRunner::new(context.clone()).step_limit(Some(HOUR));

                let work = runner.execute_build(&builder, "1.0.0", &[]);
                let step = timed_out_step(stopped_after_an_hour(&context, work).await);

                assert!(step.starts_with(label), "{step}");
                assert_killed(&context).await;
                assert!(!context.repo_dir().join("after").exists(), "it went on");
            });
        }
    }

    /// Run two [`WAITS`] commands with `runner`, each for 50 minutes.
    async fn run_for_50_minutes_twice(
        context: &BuildContext,
        runner: BuildRunner<'_>,
    ) -> Result<BuildResult> {
        let mut runner = runner;
        let builder = ScriptBuilder {
            setup: vec![WAITS],
            build: vec![WAITS],
            ..ScriptBuilder::default()
        };
        let time_passes = async {
            for run in 1..=2 {
                lines_written(&context.repo_dir().join("runs"), run).await;
                jump(HOUR * 5 / 6);
                std::fs::write(context.repo_dir().join(format!("go-{run}")), "").unwrap();
            }
        };
        let start = tokio::time::Instant::now();
        let work = runner.execute_build(&builder, "1.0.0", &[]);
        let result = during(work, time_passes).await;
        assert!(start.elapsed() >= HOUR * 5 / 3, "control: the time passed");
        result
    }

    #[test]
    fn each_command_has_the_whole_limit() {
        on_a_clock(async |context: BuildContext| {
            let runner = BuildRunner::new(context.clone()).step_limit(Some(HOUR));
            run_for_50_minutes_twice(&context, runner).await.unwrap();
        });
    }

    #[test]
    fn without_a_step_limit_and_in_run_nothing_is_stopped() {
        on_a_clock(async |context: BuildContext| {
            let runner = BuildRunner::new(context.clone());
            run_for_50_minutes_twice(&context, runner).await.unwrap();
        });
        on_a_clock(async |context: BuildContext| {
            let runner = BuildRunner::new(context.clone()).step_limit(Some(HOUR));
            let hours_pass = async {
                lines_written(&context.repo_dir().join("runs"), 1).await;
                jump(HOUR * 2);
                std::fs::write(context.repo_dir().join("go-1"), "").unwrap();
            };
            during(runner.run(WAITS), hours_pass).await.unwrap();
        });
    }

    #[test]
    fn an_optional_tool_install_stopped_at_the_limit_only_warns() {
        on_a_clock(async |context: BuildContext| {
            let recorder = Recorder::default();
            let install = vec![ENDLESS, "touch after"];
            let builder = ScriptBuilder {
                deps: vec![ToolDependency::optional_with_install(MISSING_TOOL, install)],
                build: vec!["touch built"],
                ..ScriptBuilder::default()
            };
            let mut runner =
                BuildRunner::with_reporter(context.clone(), &recorder).step_limit(Some(HOUR));

            let work = runner.execute_build(&builder, "1.0.0", &[]);
            stopped_after_an_hour(&context, work).await.unwrap();

            assert_eq!(
                recorder.warnings(),
                [format!(
                    "Failed to install optional tool '{MISSING_TOOL}': it did not finish within 1 h"
                )]
            );
            assert_killed(&context).await;
            assert!(!context.repo_dir().join("after").exists());
            assert_eq!(recorder.completed_steps(), ["build"], "the build went on");
        });
    }

    #[test]
    fn a_command_whose_child_holds_the_output_is_stopped_at_the_limit() {
        on_a_clock(async |context: BuildContext| {
            let pids = context.repo_dir().join("pids");
            let runner = BuildRunner::new(context.clone()).step_limit(Some(HOUR));
            let left_behind = std::cell::Cell::new(None);
            let hour_passes = async {
                lines_written(&pids, 2).await;
                let recorded = test_support::lines(&pids);
                while test_support::running(&recorded[0]) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // Out of the command's process tree now, so not killed with it.
                left_behind.set(test_support::recorded_pids(&pids).pop());
                assert!(test_support::running(&recorded[1]), "control");
                jump(HOUR);
            };

            let work = runner.run_step("package", LEAVES_A_CHILD);
            let ended = during(work, hour_passes).await;

            if let Some(pid) = left_behind.take() {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
            assert_eq!(timed_out_step(ended), "package");
        });
    }
}

/// `without_env` against variables the process really inherits, on every
/// platform (the module above is Unix-only).
#[cfg(test)]
pub(crate) mod env_tests {
    use tempfile::TempDir;

    use super::*;
    use crate::commands::trust::CREDENTIAL_ENV_VARS;

    /// Set (to `1`) only in the child process that a test re-runs itself in
    /// ([`in_child_with_credentials`]).
    pub(crate) const CHILD_ENV: &str = "APVM_TEST_RUNNER_ENV_CHILD";

    /// The value the child gets for credential variable `name`.
    fn fake_value(name: &str) -> String {
        format!("apvm-test-{name}")
    }

    /// Run `check` with every [`CREDENTIAL_ENV_VARS`] set, see
    /// [`rerun_with_env`].
    async fn in_child_with_credentials(name: &str, check: impl AsyncFnOnce()) {
        if std::env::var_os(CHILD_ENV).is_some() {
            check().await;
            return;
        }
        rerun_with_env(name, CREDENTIAL_ENV_VARS.map(|var| (var, fake_value(var))));
    }

    /// [`rerun`] the test `name` of this module.
    fn rerun_with_env<V: AsRef<std::ffi::OsStr>>(
        name: &str,
        env: impl IntoIterator<Item = (&'static str, V)>,
    ) {
        rerun(module_path!(), name, env);
    }

    /// Setting env vars in this (multi-threaded) test process is unsound, so
    /// a test re-runs itself as a child of the test binary, and the child,
    /// which finds [`CHILD_ENV`] set, does the checks.
    ///
    /// # Arguments
    ///
    /// * `module` - The test's `module_path!()`
    /// * `name` - The test
    /// * `env` - The variables the child gets
    pub(crate) fn rerun<V: AsRef<std::ffi::OsStr>>(
        module: &str,
        name: &str,
        env: impl IntoIterator<Item = (&'static str, V)>,
    ) {
        let module = module.split_once("::").map_or(module, |(_, rest)| rest);
        let name = format!("{module}::{name}");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", &name, "--nocapture", "--test-threads=1"])
            // One that is ignored runs only if it was asked for
            .arg("--include-ignored")
            .envs(env)
            .env(CHILD_ENV, "1");
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        // Guards against a filter that matched nothing (0 tests also passes).
        assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
    }

    #[tokio::test]
    async fn without_env_hides_credentials_from_commands() {
        let name = "without_env_hides_credentials_from_commands";
        in_child_with_credentials(name, check_visibility).await;
    }

    #[tokio::test]
    async fn a_failed_command_shows_no_credential_it_printed() {
        let name = "a_failed_command_shows_no_credential_it_printed";
        in_child_with_credentials(name, check_redaction).await;
    }

    /// Composer is given its credentials as JSON, and prints one alone. A
    /// token of digits is JSON too, but no less a secret.
    #[tokio::test]
    async fn a_failed_command_shows_no_secret_of_composer_auth() {
        if std::env::var_os(CHILD_ENV).is_none() {
            let auth = r#"{
                "http-basic": {
                    "repo.test": {"username": "wp-media", "password": "fake-password"},
                    "acf.test": {"username": "FAKEFAKEFAKEFAKEFAKE", "password": "https://me.test"}
                },
                "custom-headers": {"other.test": ["API-TOKEN: fake-header-key"]}
            }"#;
            let name = "a_failed_command_shows_no_secret_of_composer_auth";
            rerun_with_env(name, [("COMPOSER_AUTH", auth), ("NPM_TOKEN", "1234567890")]);
            return;
        }
        let dir = TempDir::new().unwrap();
        let said = "wp-media:fake-password at repo.test, FAKEFAKEFAKEFAKEFAKE, \
                    api-token: fake-header-key, 1234567890";
        std::fs::write(dir.path().join("said"), said).unwrap();
        let context = BuildContext::new(dir.path().to_path_buf(), dir.path().to_path_buf());
        let error = BuildRunner::new(context).run(SAYS).await.unwrap_err();
        let shown = "wp-media:[REDACTED] at repo.test, [REDACTED], api-token: [REDACTED], \
                     [REDACTED]";
        assert!(error.to_string().ends_with(shown), "{error}");
    }

    /// A shell command that prints the file `said` on stdout.
    #[cfg(unix)]
    const TELLS: &str = "cat said";

    /// A shell command that prints the file `said` on stdout.
    #[cfg(windows)]
    const TELLS: &str = "type said";

    /// A runner in a directory whose file `said` holds `text`.
    fn runner_with_said(text: &str) -> (TempDir, BuildRunner<'static>) {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join("said"), text).unwrap();
        let context = BuildContext::new(dir.path().to_path_buf(), dir.path().to_path_buf());
        (dir, BuildRunner::new(context))
    }

    #[tokio::test]
    async fn output_is_whole_up_to_the_limit_and_then_its_end() {
        let most = "x".repeat(OUTPUT_LIMIT - 3) + "end";
        for text in [most.clone(), format!("start{most}")] {
            let (_dir, runner) = runner_with_said(&text);
            let stdout = runner.run(TELLS).await.unwrap().stdout;
            assert!(stdout == most, "{} bytes", stdout.len());
            let error = runner.run(SAYS).await.unwrap_err().to_string();
            let (_, stderr) = error.split_once("Some(1): ").unwrap();
            assert!(stderr == most, "{} bytes", stderr.len());
        }
    }

    /// The limit may cut a credential in two, whose rest is still a secret.
    #[tokio::test]
    async fn a_credential_cut_in_two_by_the_limit_is_not_shown() {
        let token = "apvm-test-own-token";
        let after = format!("{} {token}", "x".repeat(OUTPUT_LIMIT));
        for shown in [1, 10, token.len()] {
            let after = &after[after.len() - (OUTPUT_LIMIT - shown)..];
            let (_dir, runner) = runner_with_said(&format!("start {token}{after}"));
            let runner = runner.hide_token(Some(token));
            let error = runner.run(SAYS).await.unwrap_err().to_string();
            let (_, stderr) = error.split_once("Some(1): ").unwrap();
            let clean = after.replace(token, "[REDACTED]");
            assert!(stderr == clean, "{shown} shown: {}", &stderr[..30]);
        }
    }

    /// A repository whose config and index hold `name`: which one a git
    /// command works on shows in what it reads.
    fn repository(name: &str) -> TempDir {
        let dir = TempDir::new().unwrap();
        std::fs::write(dir.path().join(name), "").unwrap();
        for args in [
            &["init", "--quiet"][..],
            &["config", "apvm.test", name],
            &["add", name],
        ] {
            let mut git = crate::git::command();
            let status = git.args(args).current_dir(dir.path()).status().unwrap();
            assert!(status.success(), "git {args:?}");
        }
        dir
    }

    /// Git exports the variables that locate a repository to its hooks, so a
    /// build started there must not hand them to its commands: their `git
    /// commit` would land in the caller's repository.
    #[tokio::test]
    async fn commands_work_on_the_clone_not_on_the_repository_apvm_runs_for() {
        if std::env::var_os(CHILD_ENV).is_some() {
            check_repository().await;
            return;
        }
        let caller = repository("caller");
        let git_dir = caller.path().join(".git");
        let env = crate::git::REPOSITORY_ENV_VARS.iter().map(|var| {
            let value = match *var {
                "GIT_WORK_TREE" => caller.path().to_path_buf(),
                "GIT_INDEX_FILE" => git_dir.join("index"),
                _ => git_dir.clone(),
            };
            (*var, value)
        });
        rerun_with_env(
            "commands_work_on_the_clone_not_on_the_repository_apvm_runs_for",
            // Configuration, not a location: a caller's own, so it is kept.
            env.chain([("GIT_CONFIG_COUNT", "0".into())]),
        );
    }

    /// The child's checks: no command gets a variable that locates a
    /// repository, so git reads the clone's config and index.
    async fn check_repository() {
        let clone = repository("clone");
        let context = BuildContext::new(clone.path().to_path_buf(), clone.path().to_path_buf());
        let runner = BuildRunner::new(context);
        for var in crate::git::REPOSITORY_ENV_VARS {
            assert!(std::env::var_os(var).is_some(), "{var} is not tested");
            let unset = runner.run(&is_unset(var)).await;
            unset.unwrap_or_else(|e| panic!("{var} is passed on: {e}"));
        }
        let read = "git config --get apvm.test && git ls-files";
        assert_eq!(runner.run(read).await.unwrap().stdout, "clone\nclone\n");
        let kept = runner.run(&is_set_to("GIT_CONFIG_COUNT", "0")).await;
        kept.expect("other variables still pass");
    }

    /// A shell command that succeeds only when `name` is set to `value`.
    #[cfg(unix)]
    fn is_set_to(name: &str, value: &str) -> String {
        format!(r#"test "${name}" = '{value}'"#)
    }

    /// A shell command that succeeds only when `name` is unset (not just
    /// empty).
    #[cfg(unix)]
    fn is_unset(name: &str) -> String {
        format!(r#"test -z "${{{name}+set}}""#)
    }

    /// A shell command that succeeds only when `name` is set to `value`.
    #[cfg(windows)]
    fn is_set_to(name: &str, value: &str) -> String {
        // std passes the inner `"` to `cmd` as `\"`, which cmd keeps
        // literally; both sides are mangled the same way, so `==` holds.
        format!(r#"if not "%{name}%"=="{value}" exit 1"#)
    }

    /// A shell command that succeeds only when `name` is unset (`cmd` has
    /// no empty variables: setting one to nothing deletes it).
    #[cfg(windows)]
    fn is_unset(name: &str) -> String {
        format!("if defined {name} exit 1")
    }

    /// A shell command that prints the file `said` on stderr and fails.
    #[cfg(unix)]
    const SAYS: &str = "cat said >&2; exit 1";

    /// A shell command that prints the file `said` on stderr and fails.
    #[cfg(windows)]
    const SAYS: &str = "type said 1>&2 & exit 1";

    /// The child's checks: each credential of the environment, even one kept
    /// from the command, and apvm's token are replaced in a failed command's
    /// error, alone and as git sends it; the rest of its stderr is whole.
    async fn check_redaction() {
        let own = "apvm-test-own-token";
        let agent = fake_value("SSH_AUTH_SOCK");
        let said = |hidden: &dyn Fn(&str) -> String| -> String {
            let secret = CREDENTIAL_ENV_VARS
                .iter()
                .filter(|v| **v != "SSH_AUTH_SOCK");
            let mut values: Vec<String> = secret.map(|v| fake_value(v)).collect();
            values.push(own.into());
            let line = |value: &String| {
                let sent = crate::git::credential(value);
                format!("T={} Basic {}.\n", hidden(value), hidden(&sent))
            };
            let lines: String = values.iter().map(line).collect();
            format!("npm ERR! 1 failed, agent {agent}\n{lines}")
        };
        let workspace = TempDir::new().unwrap();
        let context = BuildContext::new(
            workspace.path().to_path_buf(),
            workspace.path().to_path_buf(),
        );
        std::fs::write(workspace.path().join("said"), said(&str::to_string)).unwrap();
        let plain = BuildRunner::new(context.clone()).hide_token(Some(own));
        let stripped = BuildRunner::new(context)
            .hide_token(Some(own))
            .without_env(CREDENTIAL_ENV_VARS);
        for runner in [plain, stripped] {
            let error = runner.run(SAYS).await.unwrap_err().to_string();
            let (_, stderr) = error.split_once("Some(1): ").unwrap();
            assert_eq!(stderr, said(&|_| "[REDACTED]".into()));
        }
    }

    /// The child's checks: each credential reaches a plain runner's
    /// commands and is unset for a runner without them, which still passes
    /// every other variable on.
    async fn check_visibility() {
        let workspace = TempDir::new().unwrap();
        let context = BuildContext::new(
            workspace.path().to_path_buf(),
            workspace.path().to_path_buf(),
        );
        let plain = BuildRunner::new(context.clone());
        let stripped = BuildRunner::new(context).without_env(CREDENTIAL_ENV_VARS);
        for var in CREDENTIAL_ENV_VARS {
            plain
                .run(&is_set_to(var, &fake_value(var)))
                .await
                .unwrap_or_else(|e| panic!("an unstripped runner passes {var} on: {e}"));
            stripped
                .run(&is_unset(var))
                .await
                .unwrap_or_else(|e| panic!("a stripped runner hides {var}: {e}"));
        }
        stripped
            .run(&is_set_to(CHILD_ENV, "1"))
            .await
            .expect("other variables still pass");
    }
}
