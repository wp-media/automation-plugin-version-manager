//! Imagify project builder.
//!
//! Imagify is a WordPress image-optimization plugin. It produces a single
//! artifact (`imagify-{version}.zip`) that is ready to install on a WordPress
//! site.
//!
//! # Version Handling
//!
//! This builder uses [`VersionRequirement::Optional`]:
//! - When no version is passed, it is auto-detected from the `imagify.php`
//!   plugin header (`Version: X.Y.Z`) and the packaging script ships the source
//!   as-is.
//! - When a version is passed and the build path is taken,
//!   [`apply_version_override`](Builder::apply_version_override) rewrites both
//!   the `Version:` header and the `IMAGIFY_VERSION` runtime constant in
//!   `imagify.php` before the packaging script runs, so the produced artifact
//!   carries the requested version everywhere it is declared — identical to the
//!   WP Rocket builder.
//!
//! # Build Process
//!
//! Unlike WP Rocket (whose packaging steps are replicated in Rust), Imagify
//! ships an official packaging script at [`BUILD_SCRIPT`] that produces the
//! exact same distribution ZIP the release CI sends to WordPress.org. This
//! builder reuses that script rather than duplicating its logic, so the two
//! never drift apart. The script, in order:
//!
//! 1. Downloads Strauss (`strauss.phar`) if missing
//! 2. Runs `composer install -o --no-dev`
//! 3. Runs `npm install` and `npm run build` (asset compilation)
//! 4. `rsync`s the repository into a temporary directory
//! 5. Applies the repo's `.distignore` exclusions
//! 6. Creates the ZIP under [`ARTIFACT_SUBDIR`]
//! 7. Restores dev dependencies
//!
//! The script accepts the output ZIP filename as its first argument, so this
//! builder passes `imagify-{version}.zip` to get a versioned artifact name
//! (matching WP Rocket's `wp-rocket-{version}.zip` convention) instead of the
//! script's default of `imagify.zip`.
//!
//! # Requirements & Platform Support
//!
//! The packaging script is a Bash script that shells out to `composer`, `npm`,
//! `curl`, `rsync`, and `zip`. These are declared as required
//! [`ToolDependency`]s so a missing tool fails early with a clear message
//! instead of a cryptic error from inside the script.
//!
//! That toolchain (`bash`, `rsync`, `zip`) is not available on Windows, so
//! **Imagify is Unix-only** on the system itself. [`ensure_platform_supported`](Builder::ensure_platform_supported)
//! rejects a Windows build up front with an actionable
//! [`Error::PlatformUnsupported`]
//! rather than failing partway through the script. There, build it in a container,
//! or in WSL (Windows Subsystem for Linux). This mirrors the Rust
//! `imagify_build_e2e` integration test, which is itself `#![cfg(unix)]`.
//!
//! A build in a container has that toolchain on every host. Before the script it
//! removes old zips, as the hook does on the system, and edits `composer.json`:
//! without `roave/security-advisories` the plugin can be built
//! with its own lowest PHP.
//!
//! (WP Rocket, by contrast, reimplements its packaging natively in Rust and so
//! builds on Windows; Imagify deliberately reuses the upstream script to avoid
//! drift, which is what makes it Unix-only.)
//!
//! # Variants
//!
//! Imagify is a single-variant plugin — it produces one ZIP file.
//!
//! # Releases
//!
//! Imagify's project is registered with `has_releases = false`: apvm does not
//! download its GitHub Releases, as only a few of them carry a zip (11 of the
//! newest 80 in December 2026) — distribution goes to the WordPress.org SVN. A
//! released version is built from its tag instead (e.g. `tag:v2.3.0`), so this
//! builder does not implement release-asset matching.

use std::path::Path;

use crate::Result;
use crate::error::Error;

use super::super::BuildContext;
use super::super::progress::{BuildEvent, BuildStep, ProgressReporter};
use super::{
    BuildArtifact, Builder, ContainerArtifact, ToolDependency, VersionOverride, VersionRequirement,
    detect_wordpress_plugin_version, rewrite_wordpress_plugin_version,
};

/// Builder for the Imagify project.
pub struct ImagifyBuilder;

/// Main plugin PHP file used for version detection and override.
const PLUGIN_FILE: &str = "imagify.php";

/// WordPress plugin slug: the root directory of the packaging script's zip
/// (plan §3.1).
const PLUGIN_SLUG: &str = "imagify";

/// Runtime version constant defined in [`PLUGIN_FILE`], rewritten alongside the
/// header when a version override is applied.
const VERSION_CONSTANT: &str = "IMAGIFY_VERSION";

/// Path (relative to the repository root) of the official packaging script.
const BUILD_SCRIPT: &str = "bin/build-zip.sh";

/// Subdirectory (relative to the repository root) where the packaging script
/// writes the finished ZIP.
const ARTIFACT_SUBDIR: &str = "generatedpackages";

/// Glob pattern for matching any versioned Imagify artifact inside
/// [`ARTIFACT_SUBDIR`].
///
/// Used by `pre_build_hook` and, in a container, [`clean_artifacts`] to clean
/// up artifacts from previous builds regardless of which version produced them.
const ARTIFACT_GLOB: &str = "imagify-*.zip";

/// Why Imagify cannot be built on Windows itself, and where it can be. A
/// function of its own, so that every system tests the text.
#[cfg(any(windows, test))]
fn unsupported_on_windows() -> Error {
    Error::PlatformUnsupported {
        project: "imagify".to_string(),
        platform: "windows".to_string(),
        reason: "Imagify is packaged by its official Bash script (bin/build-zip.sh), which \
                 requires a Unix-like toolchain (bash, rsync, zip) unavailable on Windows. Build \
                 it in a container, on macOS or Linux, or in WSL (Windows Subsystem for Linux)."
            .to_string(),
    }
}

/// The step that does in a container what `pre_build_hook` does on the system:
/// it removes the zips the sources came with. The packaging script of v2.2.9 to
/// v2.3.3 would add to such a zip instead of making a new one.
fn clean_artifacts() -> BuildStep {
    BuildStep::new(
        "Cleaning previous artifacts",
        format!("rm -f {ARTIFACT_SUBDIR}/{ARTIFACT_GLOB}"),
    )
}

/// Development package that a build in a container leaves out: it conflicts
/// with every PHP that is not its newest patch release, so Composer finds no
/// solution with the plugin's lowest one, not even with `--no-dev`. It only
/// keeps versions with known holes out, which Composer 2.11 does by itself, and
/// `composer.json` is not in the zip.
const BLOCKED_PACKAGE: &str = "roave/security-advisories";

/// The step that takes [`BLOCKED_PACKAGE`] out of the `composer.json` in the
/// container.
///
/// It does nothing when the file does not name the package, or is missing. The
/// `/` may be written `\/`, as PHP's `json_encode` does. A file that Composer
/// cannot read ends the build here, with Composer's own message.
fn drop_blocked_package() -> BuildStep {
    let name = BLOCKED_PACKAGE.replace('/', r"\\?/");
    BuildStep::new(
        "Preparing Composer",
        format!(
            "if grep -qsiE '\"{name}\"' composer.json; then \
             composer remove --dev --no-update --no-interaction {BLOCKED_PACKAGE}; fi"
        ),
    )
}

/// Build the versioned artifact filename.
///
/// # Examples
///
/// ```ignore
/// assert_eq!(artifact_name("2.3.0"), "imagify-2.3.0.zip");
/// assert_eq!(artifact_name("2.3.0-beta1"), "imagify-2.3.0-beta1.zip");
/// ```
fn artifact_name(version: &str) -> String {
    format!("imagify-{version}.zip")
}

impl Builder for ImagifyBuilder {
    // =========================================================================
    // Version Handling
    // =========================================================================

    /// Imagify's version lives in the `imagify.php` plugin header, so it is
    /// [`Optional`](VersionRequirement::Optional): auto-detected when no version
    /// is passed, or overridden into the source when one is (see
    /// [`apply_version_override`](Self::apply_version_override)).
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Optional
    }

    /// Detect version from the `imagify.php` plugin header.
    ///
    /// Reads the standard WordPress `Version:` header from the main plugin file
    /// in the checked-out repository.
    fn detect_version(&self, working_dir: &Path) -> Result<Option<String>> {
        detect_wordpress_plugin_version(&working_dir.join(PLUGIN_FILE))
    }

    /// The single file [`detect_version`](Self::detect_version) reads, enabling
    /// pre-clone version detection.
    fn version_source_files(&self) -> Vec<&'static str> {
        vec![PLUGIN_FILE]
    }

    fn main_file(&self) -> Option<&'static str> {
        Some(PLUGIN_FILE)
    }

    /// Rewrite the requested version into `imagify.php` before packaging.
    ///
    /// Overrides both the `Version:` header and the `IMAGIFY_VERSION` runtime
    /// constant so the produced zip carries `version` everywhere it is declared.
    /// Runs before the packaging script rsyncs the source, so the rewrite flows
    /// into the artifact. A no-op when the source already matches; errors if
    /// either declaration is missing.
    fn apply_version_override(
        &self,
        working_dir: &Path,
        version: &str,
    ) -> Result<Option<VersionOverride>> {
        rewrite_wordpress_plugin_version(
            &working_dir.join(PLUGIN_FILE),
            version,
            Some(VERSION_CONSTANT),
        )
    }

    // =========================================================================
    // Commands and Setup
    // =========================================================================

    /// Imagify can only be built on Unix-like systems.
    ///
    /// The build delegates to Imagify's official Bash packaging script
    /// (`bin/build-zip.sh`), which requires `bash`, `rsync`, and `zip` — none
    /// of which ship with Windows. Rather than let the build fail partway
    /// through the script (or fail the up-front tool check with a cryptic
    /// "missing rsync/zip"), reject Windows here with an actionable error.
    /// It can be built in a container, on macOS or Linux, or in WSL (Windows
    /// Subsystem for Linux).
    fn ensure_platform_supported(&self) -> Result<()> {
        #[cfg(windows)]
        {
            Err(unsupported_on_windows())
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }

    /// Tools the packaging script shells out to.
    ///
    /// All are required: the script calls each one and runs under
    /// `set -euo pipefail`, so a missing tool would abort it mid-way. Declaring
    /// them here surfaces the problem up front with an actionable message.
    fn tool_dependencies(&self) -> Vec<ToolDependency> {
        vec![
            ToolDependency::required("bash"),
            ToolDependency::required("composer"),
            ToolDependency::required("npm"),
            ToolDependency::required("curl"),
            ToolDependency::required("rsync"),
            ToolDependency::required("zip"),
        ]
    }

    /// No setup commands needed — the packaging script installs its own PHP and
    /// JS dependencies internally.
    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![]
    }

    // =========================================================================
    // Build Hooks
    // =========================================================================

    /// Remove any Imagify artifacts left in `ARTIFACT_SUBDIR` by a previous
    /// build.
    ///
    /// Builds normally run in a fresh, isolated workspace, so there is usually
    /// nothing to remove. This guards the case where the same working tree is
    /// reused: `zip` appends to an existing archive rather than replacing it,
    /// which could otherwise leave stale files inside the ZIP.
    fn pre_build_hook(
        &self,
        context: &BuildContext,
        _version: &str,
        _variants: &[&str],
        reporter: &dyn ProgressReporter,
    ) -> Result<()> {
        let step = BuildStep::new(
            "Cleaning previous artifacts",
            format!("rm {ARTIFACT_SUBDIR}/{ARTIFACT_GLOB}"),
        );
        reporter.report(&BuildEvent::StepStarted { step: step.clone() });

        let pattern = context.repo_dir().join(ARTIFACT_SUBDIR).join(ARTIFACT_GLOB);
        let pattern_str = pattern.to_string_lossy();

        let entries = glob::glob(&pattern_str).map_err(|_| {
            Error::Build(format!(
                "Failed to read glob pattern in imagify pre_build_hook: {pattern_str}"
            ))
        })?;

        for entry in entries.flatten() {
            std::fs::remove_file(&entry).map_err(|e| {
                Error::Build(format!(
                    "Failed to remove previous artifact '{}': {}",
                    entry.display(),
                    e
                ))
            })?;
        }

        reporter.report(&BuildEvent::StepCompleted { step });
        Ok(())
    }

    // =========================================================================
    // Build Execution
    // =========================================================================

    /// Run the official packaging script, requesting a versioned output name.
    ///
    /// The script derives the repository root from its own location, so it does
    /// not matter that the runner executes it from `repo_dir`. It is invoked
    /// via `bash` explicitly (rather than relying on the executable bit or the
    /// shebang) because it uses Bash-only features and the runner's default
    /// shell may be a POSIX `sh`.
    fn build_commands(
        &self,
        _context: &BuildContext,
        version: &str,
        _variants: &[&str],
    ) -> Vec<BuildStep> {
        vec![BuildStep::new(
            "Building Imagify plugin",
            format!("bash {BUILD_SCRIPT} \"{}\"", artifact_name(version)),
        )]
    }

    /// Return the single artifact produced by the build.
    ///
    /// The script writes to `{repo_dir}/{ARTIFACT_SUBDIR}/imagify-{version}.zip`,
    /// so a relative `source_path` is returned for the runner to resolve against
    /// `repo_dir`.
    fn artifacts(
        &self,
        context: &BuildContext,
        version: &str,
        _variants: &[&str],
    ) -> Result<Vec<BuildArtifact>> {
        let name = artifact_name(version);
        let relative = format!("{ARTIFACT_SUBDIR}/{name}");
        let artifact = context.repo_dir().join(&relative);

        if !artifact.exists() {
            return Err(Error::Build(format!(
                "Expected artifact '{}' not found. Build may have failed.",
                artifact.display()
            )));
        }

        Ok(vec![BuildArtifact {
            variant_id: None,
            source_path: relative,
            target_name: name,
        }])
    }

    // =========================================================================
    // Builds in a Container
    // =========================================================================

    fn supports_container(&self) -> bool {
        true
    }

    /// The official script as on the system, after a step for the hook that is
    /// not called in a container ([`pre_build_hook`](Self::pre_build_hook)) and
    /// one that makes the script work with the plugin's lowest PHP: `roave/security-advisories` prevents that.
    fn container_commands(
        &self,
        context: &BuildContext,
        version: &str,
        variants: &[&str],
    ) -> Vec<BuildStep> {
        let mut steps = vec![clean_artifacts(), drop_blocked_package()];
        steps.extend(self.build_commands(context, version, variants));
        steps
    }

    /// The zip is where the script writes it, in the repository.
    fn container_artifacts(
        &self,
        context: &BuildContext,
        version: &str,
        _variants: &[&str],
    ) -> Vec<ContainerArtifact> {
        vec![ContainerArtifact {
            variant_id: None,
            dir: format!("{}/{ARTIFACT_SUBDIR}", context.repo_dir().display()),
            glob: artifact_name(version),
        }]
    }

    // =========================================================================
    // WordPress Plugin Identity
    // =========================================================================

    /// Every build installs to `imagify`, the zip's root directory;
    /// there are no variants, so `variant` is ignored.
    fn plugin_slug(&self, _variant: Option<&str>) -> Option<&'static str> {
        Some(PLUGIN_SLUG)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::BuildContext;
    use crate::build::progress::NullReporter;
    use std::io::Write;
    use tempfile::TempDir;

    fn builder() -> ImagifyBuilder {
        ImagifyBuilder
    }

    /// Create a test build context with workspace_dir and repo_dir.
    ///
    /// Returns (TempDir, BuildContext) — keep TempDir alive for the test.
    fn test_context() -> (TempDir, BuildContext) {
        let workspace = TempDir::new().unwrap();
        let repo_dir = workspace.path().join("imagify");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let context = BuildContext::new(repo_dir, workspace.path().to_path_buf());
        (workspace, context)
    }

    /// Absolute path to the versioned artifact inside the repo's
    /// `generatedpackages/` directory, creating the directory.
    fn artifact_path(context: &BuildContext, version: &str) -> std::path::PathBuf {
        let dir = context.repo_dir().join(ARTIFACT_SUBDIR);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(artifact_name(version))
    }

    // =========================================================================
    // Version Handling
    // =========================================================================

    #[test]
    fn test_version_requirement_is_optional() {
        assert_eq!(
            builder().version_requirement(),
            VersionRequirement::Optional
        );
    }

    #[test]
    fn test_version_source_files_is_the_plugin_file() {
        // Must be exactly the file `detect_version` reads, so pre-clone
        // detection agrees with a full checkout.
        assert_eq!(builder().version_source_files(), vec![PLUGIN_FILE]);
    }

    #[test]
    fn test_apply_version_override_rewrites_header_and_constant() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(PLUGIN_FILE),
            "<?php\n * Version: 2.3.0\ndefine( 'IMAGIFY_VERSION', '2.3.0' );\n",
        )
        .unwrap();

        let applied = builder()
            .apply_version_override(dir.path(), "2.9.9")
            .unwrap()
            .expect("override applied");
        assert_eq!(applied.file, PLUGIN_FILE);
        assert_eq!(applied.from, "2.3.0");
        assert_eq!(applied.to, "2.9.9");
        assert_eq!(
            applied.sites,
            vec!["Version: header".to_string(), "IMAGIFY_VERSION".to_string()]
        );

        let rewritten = std::fs::read_to_string(dir.path().join(PLUGIN_FILE)).unwrap();
        assert!(rewritten.contains(" * Version: 2.9.9"));
        assert!(rewritten.contains("define( 'IMAGIFY_VERSION', '2.9.9' );"));
    }

    #[test]
    fn test_apply_version_override_noop_when_matching() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(PLUGIN_FILE),
            "<?php\n * Version: 2.3.0\ndefine( 'IMAGIFY_VERSION', '2.3.0' );\n",
        )
        .unwrap();
        let applied = builder()
            .apply_version_override(dir.path(), "2.3.0")
            .unwrap();
        assert!(applied.is_none());
    }

    #[test]
    fn test_apply_version_override_errors_without_source() {
        let dir = TempDir::new().unwrap();
        assert!(
            builder()
                .apply_version_override(dir.path(), "2.9.9")
                .is_err()
        );
    }

    #[test]
    fn test_detect_version_from_plugin_header() {
        let dir = TempDir::new().unwrap();
        let plugin_file = dir.path().join(PLUGIN_FILE);

        let mut f = std::fs::File::create(&plugin_file).unwrap();
        writeln!(f, "<?php").unwrap();
        writeln!(f, "/**").unwrap();
        writeln!(f, " * Plugin Name: Imagify").unwrap();
        writeln!(f, " * Version: 2.3.0").unwrap();
        writeln!(f, " */").unwrap();

        let version = builder().detect_version(dir.path()).unwrap();
        assert_eq!(version, Some("2.3.0".to_string()));
    }

    #[test]
    fn test_detect_version_beta() {
        let dir = TempDir::new().unwrap();
        let plugin_file = dir.path().join(PLUGIN_FILE);

        let mut f = std::fs::File::create(&plugin_file).unwrap();
        writeln!(f, "<?php").unwrap();
        writeln!(f, " * Version: 2.4.0-beta1").unwrap();

        let version = builder().detect_version(dir.path()).unwrap();
        assert_eq!(version, Some("2.4.0-beta1".to_string()));
    }

    #[test]
    fn test_detect_version_missing_file() {
        let dir = TempDir::new().unwrap();
        let version = builder().detect_version(dir.path()).unwrap();
        assert_eq!(version, None);
    }

    #[test]
    fn test_detect_version_no_header() {
        let dir = TempDir::new().unwrap();
        let plugin_file = dir.path().join(PLUGIN_FILE);

        let mut f = std::fs::File::create(&plugin_file).unwrap();
        writeln!(f, "<?php").unwrap();
        writeln!(f, "// Just some code, no plugin header").unwrap();

        let version = builder().detect_version(dir.path()).unwrap();
        assert_eq!(version, None);
    }

    // =========================================================================
    // Platform Support
    // =========================================================================

    /// On Windows the builder rejects up front.
    #[test]
    #[cfg(windows)]
    fn test_ensure_platform_supported_errors_on_windows() {
        let err = builder().ensure_platform_supported().unwrap_err();
        assert_eq!(err.to_string(), unsupported_on_windows().to_string());
    }

    #[test]
    fn the_refusal_on_windows_says_why_and_ends_with_the_ways_out() {
        assert_eq!(
            unsupported_on_windows().to_string(),
            "Building 'imagify' is not supported on windows.\n\
             Imagify is packaged by its official Bash script (bin/build-zip.sh), which requires \
             a Unix-like toolchain (bash, rsync, zip) unavailable on Windows. Build it in a \
             container, on macOS or Linux, or in WSL (Windows Subsystem for Linux)."
        );
    }

    /// On Unix (macOS/Linux) the builder is supported, so the gate is a no-op.
    #[test]
    #[cfg(not(windows))]
    fn test_ensure_platform_supported_ok_on_unix() {
        assert!(builder().ensure_platform_supported().is_ok());
    }

    // =========================================================================
    // Tool Dependencies
    // =========================================================================

    #[test]
    fn test_tool_dependencies() {
        let deps = builder().tool_dependencies();

        let names: Vec<&str> = deps.iter().map(|d| d.name).collect();
        for expected in ["bash", "composer", "npm", "curl", "rsync", "zip"] {
            assert!(
                names.contains(&expected),
                "tool dependencies should include '{expected}'"
            );
        }

        // All are required system tools with no auto-install commands.
        assert!(deps.iter().all(|d| d.required));
        assert!(deps.iter().all(|d| d.install_commands.is_empty()));
    }

    // =========================================================================
    // Setup Commands
    // =========================================================================

    #[test]
    fn test_setup_commands_empty() {
        assert!(builder().setup_commands().is_empty());
    }

    // =========================================================================
    // Variants
    // =========================================================================

    #[test]
    fn test_no_variants() {
        assert!(builder().variants().is_empty());
    }

    #[test]
    fn test_has_no_variants() {
        assert!(!builder().has_variants());
    }

    #[test]
    fn test_validate_variants_ignores_input() {
        // No variants → any requested variant list is accepted.
        assert!(builder().validate_variants(&["anything"]).is_ok());
        assert!(builder().validate_variants(&[]).is_ok());
    }

    // =========================================================================
    // Defaults
    // =========================================================================

    #[test]
    fn test_no_default_version() {
        assert_eq!(builder().default_version(), None);
    }

    #[test]
    fn test_no_default_variants() {
        assert!(builder().default_variants().is_empty());
    }

    // =========================================================================
    // WordPress Plugin Identity (plan §3.1)
    // =========================================================================

    #[test]
    fn test_plugin_slug_is_the_zip_root_whatever_the_variant() {
        let b = builder();
        assert_eq!(b.plugin_slug(None), Some("imagify"));
        assert_eq!(b.plugin_slug(Some("anything")), Some("imagify"));
    }

    #[test]
    fn test_no_marker_and_no_family() {
        assert_eq!(builder().variant_marker("anything"), None);
        assert_eq!(builder().family_traits(), None);
    }

    // =========================================================================
    // Build Commands
    // =========================================================================

    #[test]
    fn test_build_commands_structure() {
        let (_ws, context) = test_context();
        let version = "2.3.0";
        let commands = builder().build_commands(&context, version, &[]);

        // Single step: invoke the packaging script.
        assert_eq!(commands.len(), 1);
        assert!(commands[0].command.contains("bash"));
        assert!(commands[0].command.contains(BUILD_SCRIPT));
        // The versioned artifact name is passed as the script argument.
        assert!(
            commands[0].command.contains(&artifact_name(version)),
            "build command should request versioned zip name '{}'",
            artifact_name(version)
        );
        assert_eq!(commands[0].label, "Building Imagify plugin");
    }

    #[test]
    fn test_build_commands_version_affects_artifact_name() {
        let (_ws, context) = test_context();
        let cmds_a = builder().build_commands(&context, "2.3.0", &[]);
        let cmds_b = builder().build_commands(&context, "2.4.0-beta1", &[]);

        assert!(cmds_a[0].command.contains("imagify-2.3.0.zip"));
        assert!(cmds_b[0].command.contains("imagify-2.4.0-beta1.zip"));
        assert_ne!(cmds_a[0], cmds_b[0]);
    }

    #[test]
    fn test_build_commands_variants_ignored() {
        // Variants are irrelevant for Imagify.
        let (_ws, context) = test_context();
        let cmds_a = builder().build_commands(&context, "2.3.0", &[]);
        let cmds_b = builder().build_commands(&context, "2.3.0", &["nonexistent"]);
        assert_eq!(cmds_a, cmds_b);
    }

    // =========================================================================
    // Builds in a Container
    // =========================================================================

    #[test]
    fn a_container_gets_two_steps_before_the_same_script() {
        let context = BuildContext::new("/work/imagify".into(), "/work".into());
        let script = BuildStep::new(
            "Building Imagify plugin",
            r#"bash bin/build-zip.sh "imagify-2.3.6.zip""#,
        );
        assert_eq!(
            builder().container_commands(&context, "2.3.6", &["ignored"]),
            [
                BuildStep::new(
                    "Cleaning previous artifacts",
                    "rm -f generatedpackages/imagify-*.zip",
                ),
                BuildStep::new(
                    "Preparing Composer",
                    r#"if grep -qsiE '"roave\\?/security-advisories"' composer.json; then "#
                        .to_string()
                        + "composer remove --dev --no-update --no-interaction \
                           roave/security-advisories; fi",
                ),
                script.clone(),
            ]
        );
        // On the system there are no such steps.
        assert_eq!(builder().build_commands(&context, "2.3.6", &[]), [script]);
        assert_eq!(
            builder().container_artifacts(&context, "2.3.6", &["ignored"]),
            [ContainerArtifact {
                variant_id: None,
                dir: "/work/imagify/generatedpackages".to_string(),
                glob: "imagify-2.3.6.zip".to_string(),
            }]
        );
    }

    /// Runs the real step in a shell: a zip of the sources must not be there
    /// when the script makes its own.
    #[test]
    #[cfg(unix)]
    fn a_container_build_starts_without_the_zips_of_the_sources() {
        let (_ws, context) = test_context();
        let clean = || {
            let mut shell = std::process::Command::new("sh");
            let step = &builder().container_commands(&context, "2.3.0", &[])[0];
            shell.arg("-c").arg(&step.command);
            shell.current_dir(context.repo_dir()).output().unwrap()
        };
        let out = clean();
        assert!(out.status.success(), "no folder, no error: {out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");

        let zips = ["2.3.0", "1.0"].map(|version| artifact_path(&context, version));
        let other = context.repo_dir().join(ARTIFACT_SUBDIR).join("notes.txt");
        for file in zips.iter().chain([&other]) {
            std::fs::write(file, "old").unwrap();
        }
        assert!(clean().status.success());
        assert!(zips.iter().all(|zip| !zip.exists()));
        assert!(other.exists());
        assert!(clean().status.success(), "nothing left, no error");
    }

    /// Runs the real step in a shell, with a stand-in for Composer.
    #[test]
    #[cfg(unix)]
    fn composer_is_asked_only_when_composer_json_names_the_package() {
        const NAME: &str = "composer_is_asked_only_when_composer_json_names_the_package";
        crate::build::stand_ins::in_child(module_path!(), NAME, |tools| {
            tools.put("composer", "exit 0");
            let dir = TempDir::new().unwrap();
            let run = || {
                let mut shell = std::process::Command::new("sh");
                let step = drop_blocked_package().command;
                shell.arg("-c").arg(step).current_dir(dir.path());
                shell.output().unwrap()
            };
            let asked = "remove --dev --no-update --no-interaction roave/security-advisories";
            for (content, expected) in [
                (None, None),
                (Some(""), None),
                (Some(r#"{"require-dev": {"phpunit/phpunit": "^9"}}"#), None),
                (
                    Some(r#"{"require-dev": {"roave/security-advisories-x": "1"}}"#),
                    None,
                ),
                (
                    Some(r#"{"require-dev": {"x-roave/security-advisories": "1"}}"#),
                    None,
                ),
                (
                    Some(
                        "{\r\n\"require-dev\": {\r\n\"roave/security-advisories\": \"dev-master\"}}",
                    ),
                    Some(asked),
                ),
                (
                    Some(r#"{"require-dev":{"roave\/security-advisories":"dev-latest"}}"#),
                    Some(asked),
                ),
                (
                    Some(r#"{"require-dev":{"Roave/Security-Advisories":"dev-latest"}}"#),
                    Some(asked),
                ),
            ] {
                if let Some(content) = content {
                    std::fs::write(dir.path().join("composer.json"), content).unwrap();
                }
                let out = run();
                assert!(out.status.success(), "{content:?}: {out:?}");
                assert!(out.stderr.is_empty(), "{content:?}: {out:?}");
                let runs = tools.runs("composer");
                assert_eq!(runs.len(), usize::from(expected.is_some()), "{content:?}");
                if let Some(expected) = expected {
                    assert!(runs[0].ends_with(&format!(": {expected}")), "{runs:?}");
                }
            }

            // Composer's failure is the step's, with its own message.
            tools.put("composer", "echo 'Parse error' >&2; exit 1");
            let out = run();
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(String::from_utf8_lossy(&out.stderr), "Parse error\n");
        });
    }

    // =========================================================================
    // Pre-build Hook
    // =========================================================================

    #[test]
    fn test_pre_build_removes_previous_artifact() {
        let (_ws, context) = test_context();
        let artifact = artifact_path(&context, "2.3.0");
        std::fs::File::create(&artifact).unwrap();
        assert!(artifact.exists());

        builder()
            .pre_build_hook(&context, "2.3.0", &[], &NullReporter)
            .unwrap();
        assert!(!artifact.exists());
    }

    #[test]
    fn test_pre_build_removes_artifacts_from_other_versions() {
        let (_ws, context) = test_context();
        let old = artifact_path(&context, "2.2.9");
        let current = artifact_path(&context, "2.3.0");
        std::fs::File::create(&old).unwrap();
        std::fs::File::create(&current).unwrap();

        builder()
            .pre_build_hook(&context, "2.3.0", &[], &NullReporter)
            .unwrap();
        assert!(!old.exists(), "old version artifact should be removed");
        assert!(
            !current.exists(),
            "current version artifact should be removed"
        );
    }

    #[test]
    fn test_pre_build_noop_when_no_artifacts_dir() {
        // Fresh checkout: generatedpackages/ does not exist yet — must not error.
        let (_ws, context) = test_context();
        builder()
            .pre_build_hook(&context, "2.3.0", &[], &NullReporter)
            .unwrap();
    }

    // =========================================================================
    // Artifacts
    // =========================================================================

    #[test]
    fn test_artifacts_found() {
        let (_ws, context) = test_context();
        let version = "2.3.0";
        let artifact = artifact_path(&context, version);
        std::fs::File::create(&artifact).unwrap();

        let artifacts = builder().artifacts(&context, version, &[]).unwrap();
        assert_eq!(artifacts.len(), 1);
        // Relative to repo_dir, inside generatedpackages/.
        assert_eq!(
            artifacts[0].source_path,
            format!("{ARTIFACT_SUBDIR}/{}", artifact_name(version))
        );
        assert_eq!(artifacts[0].target_name, artifact_name(version));
        assert!(artifacts[0].variant_id.is_none());
    }

    #[test]
    fn test_artifacts_not_found_errors() {
        let (_ws, context) = test_context();
        let result = builder().artifacts(&context, "2.3.0", &[]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("imagify-2.3.0.zip"));
        assert!(err.contains("not found"));
    }

    // =========================================================================
    // Artifact Name Helper
    // =========================================================================

    #[test]
    fn test_artifact_name_format() {
        assert_eq!(artifact_name("2.3.0"), "imagify-2.3.0.zip");
        assert_eq!(artifact_name("2.4.0-beta1"), "imagify-2.4.0-beta1.zip");
        assert_eq!(artifact_name("1.0.0"), "imagify-1.0.0.zip");
    }

    // =========================================================================
    // Releases
    // =========================================================================

    #[test]
    fn test_does_not_match_release_assets() {
        // Imagify is registered with has_releases = false and downloads no
        // release assets; the default (no matching) must hold.
        let b = builder();
        assert!(!b.matches_release_asset("imagify-2.3.0.zip"));
        assert!(!b.matches_release_asset("imagify.zip"));
        assert!(b.variant_from_release_asset("imagify-2.3.0.zip").is_none());
    }
}
