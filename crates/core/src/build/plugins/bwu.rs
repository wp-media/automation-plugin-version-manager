//! BackWPup project builder.
//!
//! BackWPup is a WordPress backup plugin whose build commands need a version
//! passed in (`gulp --packageVersion="{version}"`).
//!
//! # Version Handling
//!
//! This builder needs a version (the caller's, else the `9.99.99` default) because:
//! - The gulp tasks embed the version into the output zip filename
//! - The version is injected into plugin files during build
//!
//! Auto-detection is not supported because the version in source files
//! may not match the intended release version.
//!
//! # Variants
//!
//! BackWPup produces three variants:
//! - `free` - Free version for WordPress.org
//! - `pro-de` - Pro version for the German store (license server `backwpup.de`)
//! - `pro-en` - Pro version for the English store (license server `backwpup.com`)
//!
//! `free` installs to the `backwpup` plugin slug and both pro variants to
//! `backwpup-pro`, told apart on a site by a marker file. Free and pro form a
//! plugin family (see [`Builder::family_traits`]).
//!
//! # Private Libraries
//!
//! Composer installs three libraries that only private repositories have. On the
//! system it needs a GitHub token of its own for them. For a build in a container
//! apvm fetches them ([`Builder::private_libraries`]).

use super::super::BuildContext;
use super::super::progress::{BuildEvent, BuildStep, ProgressReporter};
use super::{
    BuildArtifact, BuildVariant, Builder, ContainerArtifact, FamilyTraits, PrivateLibrary,
    ToolDependency, VariantMarker, VersionRequirement,
};
use crate::Result;
use std::path::Path;

/// Builder for the BackWPup project.
pub struct BackWPupBuilder;

impl BackWPupBuilder {
    /// Variant ID for free version.
    pub const VARIANT_FREE: &'static str = "free";
    /// Variant ID for Pro German version.
    pub const VARIANT_PRO_DE: &'static str = "pro-de";
    /// Variant ID for Pro English version.
    pub const VARIANT_PRO_EN: &'static str = "pro-en";
    /// WordPress plugin slug (zip root directory) of the free variant.
    pub const SLUG_FREE: &'static str = "backwpup";
    /// WordPress plugin slug (zip root directory) shared by both pro variants.
    pub const SLUG_PRO: &'static str = "backwpup-pro";
}

/// The only file that differs between the pro-de and pro-en builds (plan
/// §3.1: a full-tree diff, POT timestamp aside), so it tells them apart.
const PRO_MARKER_PATH: &str = "inc/Pro/License/License.php";

/// The license-server URL (`WC_API_URL`) only the pro-de build contains.
const PRO_DE_NEEDLE: &str = "https://backwpup.de/";

/// The license-server URL (`WC_API_URL`) only the pro-en build contains.
const PRO_EN_NEEDLE: &str = "https://backwpup.com/";

/// The pattern for the zips of any version and variant, in the repository.
const ARTIFACT_GLOB: &str = "backwpup-*.zip";

/// What Composer installs from private repositories, written as in BackWPup's
/// `composer.json`.
const PRIVATE_LIBRARIES: &[PrivateLibrary] = &[
    PrivateLibrary {
        package: "inpsyde/backwpup-archiver",
        repo: "wp-media/backwpup-archiver",
    },
    PrivateLibrary {
        package: "inpsyde/backwpup-restore-shared",
        repo: "wp-media/backwpup-restore-shared",
    },
    PrivateLibrary {
        package: "inpsyde/backwpup-shared",
        repo: "wp-media/backwpup-shared",
    },
];

/// The step that makes the container's Composer ask git, not GitHub's API, about
/// the repositories in `composer.json`.
///
/// For `free` the gulp tasks make Composer look at every branch and tag of each.
/// Without a token GitHub answers 60 questions an hour from one network, about
/// one build's worth; then the build fails. git needs addresses
/// that end in `.git`, as only those lead to the private libraries' copies. For
/// GitHub both are the same, and `composer.json` is not in the zip. What
/// `composer.lock` names is still installed from its archive.
fn prepare_composer() -> BuildStep {
    BuildStep::new(
        "Preparing Composer",
        "composer config --global use-github-api false && \
         sed -E '/\\.git\"/!s|(\"url\": *\"https://github\\.com/[^/\"]+/[^/\"]+)\"|\\1.git\"|' \
         composer.json >composer.new && mv composer.new composer.json",
    )
}

/// Ends a build in a container if Composer cloned a private library: its files
/// are then not those of a release, and its history is with them.
fn refuse_clones() -> BuildStep {
    let packages: Vec<_> = PRIVATE_LIBRARIES.iter().map(|lib| lib.package).collect();
    BuildStep::new(
        "Checking the private libraries",
        format!(
            "for library in {}; do if [ -e \"vendor/$library/.git\" ]; then \
             echo \"Composer cloned $library instead of installing its archive\" >&2; \
             exit 1; fi; done",
            packages.join(" ")
        ),
    )
}

/// Ends a build in a container if a zip has the history of a private library,
/// whatever the gulp tasks did, which run Composer again and pack a folder of
/// their choice.
fn refuse_history() -> BuildStep {
    let packages: Vec<_> = PRIVATE_LIBRARIES.iter().map(|lib| lib.package).collect();
    BuildStep::new(
        "Checking the zips",
        format!(
            "for zip in {ARTIFACT_GLOB}; do if unzip -Z1 \"$zip\" | \
             grep -E '(^|/)({})/\\.git(/|$)' >/dev/null; then \
             echo \"$zip holds the history of a private library\" >&2; exit 1; fi; done",
            packages.join("|")
        ),
    )
}

/// The variants to build: all of them if none is named.
fn wanted<'a>(variants: &[&'a str]) -> Vec<&'a str> {
    if variants.is_empty() {
        vec![
            BackWPupBuilder::VARIANT_FREE,
            BackWPupBuilder::VARIANT_PRO_DE,
            BackWPupBuilder::VARIANT_PRO_EN,
        ]
    } else {
        variants.to_vec()
    }
}

/// The pattern for the name of a variant's zip. The gulp tasks end it with the
/// first 8 characters of the commit; `None` for an unknown variant.
fn artifact_glob(variant: &str, version: &str) -> Option<String> {
    let name = match variant {
        BackWPupBuilder::VARIANT_FREE => "backwpup",
        BackWPupBuilder::VARIANT_PRO_DE => "backwpup-pro-de",
        BackWPupBuilder::VARIANT_PRO_EN => "backwpup-pro-en",
        _ => return None,
    };
    Some(format!("{name}-{version}-*.zip"))
}

/// The steps that build the assets and then the zips.
///
/// # Arguments
///
/// * `gulp` - How gulp is started
/// * `version` - The version being built
/// * `variants` - The variants to build (empty = all)
fn gulp_steps(gulp: &str, version: &str, variants: &[&str]) -> Vec<BuildStep> {
    let mut steps = vec![
        BuildStep::new("Building assets", format!("{gulp} buildAssets")),
        BuildStep::new(
            "Compiling Tailwind CSS",
            "npx tailwindcss -i ./src/input.css -o ./assets/css/backwpup-admin.css",
        ),
    ];
    let options = format!("--packageVersion=\"{version}\" --compressPath=.");
    steps.extend(wanted(variants).into_iter().filter_map(|variant| {
        let (label, command) = match variant {
            BackWPupBuilder::VARIANT_FREE => {
                ("Building Free variant", format!("{gulp} free {options}"))
            }
            BackWPupBuilder::VARIANT_PRO_DE => (
                "Building Pro (German) variant",
                format!("{gulp} pro {options} --language=de"),
            ),
            BackWPupBuilder::VARIANT_PRO_EN => (
                "Building Pro (English) variant",
                format!("{gulp} pro {options} --language=en"),
            ),
            _ => return None, // Unknown ones are refused before the build
        };
        Some(BuildStep::new(label, command))
    }));
    steps
}

impl Builder for BackWPupBuilder {
    // =========================================================================
    // Version Handling
    // =========================================================================

    /// BackWPup needs a version for building (falls back to [`Self::default_version`]).
    ///
    /// The gulp tasks use `--packageVersion` to:
    /// 1. Name the output zip file (e.g., `backwpup-5.1.0-abc123.zip`)
    /// 2. Inject version into plugin headers
    fn version_requirement(&self) -> VersionRequirement {
        VersionRequirement::Required
    }

    /// BackWPup does not support version auto-detection.
    ///
    /// While the source files contain version headers, the build process
    /// is designed to receive the version externally to support building
    /// pre-release versions from branches.
    fn detect_version(&self, _working_dir: &Path) -> Result<Option<String>> {
        Ok(None)
    }

    /// `backwpup.php`, the main plugin file at the root of `backwpup-pro`
    /// (BackWPup reads no version file, so the default would be empty).
    fn identity_files(&self) -> Vec<&'static str> {
        vec!["backwpup.php"]
    }

    fn main_file(&self) -> Option<&'static str> {
        Some("backwpup.php")
    }

    // =========================================================================
    // Commands and Setup
    // =========================================================================

    fn tool_dependencies(&self) -> Vec<ToolDependency> {
        vec![
            ToolDependency::required("npm"),
            ToolDependency::required("composer"),
            ToolDependency::required_with_install("gulp", vec!["npm install --global gulp-cli"]),
        ]
    }

    fn setup_commands(&self) -> Vec<BuildStep> {
        vec![
            BuildStep::new(
                "Installing PHP dependencies",
                "composer install --no-dev --prefer-dist --no-progress --no-interaction",
            ),
            BuildStep::new(
                "Installing JS dependencies",
                "npm install --no-audit --no-fund --no-progress",
            ),
        ]
    }

    // =========================================================================
    // Variants
    // =========================================================================

    fn variants(&self) -> Vec<BuildVariant> {
        vec![
            BuildVariant {
                id: Self::VARIANT_FREE,
                name: "Free",
                description: "BackWPup Free version",
            },
            BuildVariant {
                id: Self::VARIANT_PRO_DE,
                name: "Pro (German)",
                description: "BackWPup Pro German version",
            },
            BuildVariant {
                id: Self::VARIANT_PRO_EN,
                name: "Pro (English)",
                description: "BackWPup Pro English version",
            },
        ]
    }

    // =========================================================================
    // Defaults
    // =========================================================================

    /// Default version for BackWPup builds.
    ///
    /// Uses `9.99.99` as a development version marker to indicate
    /// this is not an official release.
    fn default_version(&self) -> Option<&'static str> {
        Some("9.99.99")
    }

    /// Default variants for BackWPup builds.
    ///
    /// Builds `free` and `pro-en` by default, skipping `pro-de`
    /// which is rarely needed in QA testing.
    fn default_variants(&self) -> Vec<&'static str> {
        vec![Self::VARIANT_FREE, Self::VARIANT_PRO_EN]
    }

    // =========================================================================
    // Build Hooks
    // =========================================================================

    fn pre_build_hook(
        &self,
        context: &BuildContext,
        _version: &str,
        _variants: &[&str],
        reporter: &dyn ProgressReporter,
    ) -> Result<()> {
        // Remove previous build artifacts matching backwpup-*.zip pattern
        reporter.report(&BuildEvent::StepStarted {
            step: BuildStep::new("Cleaning previous artifacts", "rm backwpup-*.zip"),
        });
        let pattern = context.repo_dir().join(ARTIFACT_GLOB);
        let pattern_str = pattern.to_string_lossy();

        let entries = glob::glob(&pattern_str).map_err(|_| {
            crate::error::Error::Build(format!(
                "Failed to read glob pattern in backwpup pre_build_hook: {}",
                pattern_str
            ))
        })?;

        for entry in entries.flatten() {
            std::fs::remove_file(&entry).map_err(|e| {
                crate::error::Error::Build(format!(
                    "Failed to remove previous artifact {}: {}",
                    entry.display(),
                    e
                ))
            })?;
        }

        reporter.report(&BuildEvent::StepCompleted {
            step: BuildStep::new("Cleaning previous artifacts", "rm backwpup-*.zip"),
        });

        Ok(())
    }

    // =========================================================================
    // Build Execution
    // =========================================================================

    fn build_commands(
        &self,
        _context: &BuildContext,
        version: &str,
        variants: &[&str],
    ) -> Vec<BuildStep> {
        gulp_steps("gulp", version, variants)
    }

    fn artifacts(
        &self,
        context: &BuildContext,
        version: &str,
        variants: &[&str],
    ) -> crate::Result<Vec<BuildArtifact>> {
        // Actual build output format (includes 8-char commit hash):
        // - Free:   backwpup-{version}-{commit8}.zip
        // - Pro DE: backwpup-pro-de-{version}-{commit8}.zip
        // - Pro EN: backwpup-pro-en-{version}-{commit8}.zip
        //
        // We use glob to find the actual files since commit hash is embedded in filename.
        // pre_build_hook cleans all backwpup-*.zip, so only current build artifacts exist.
        let mut artifacts = Vec::new();

        for variant in wanted(variants) {
            let Some(pattern) = artifact_glob(variant, version) else {
                continue;
            };

            let full_pattern = context.repo_dir().join(&pattern);
            let pattern_str = full_pattern.to_string_lossy();

            let matches: Vec<_> = glob::glob(&pattern_str)
                .map_err(|e| {
                    crate::error::Error::Build(format!("Invalid glob pattern '{}': {}", pattern, e))
                })?
                .filter_map(|r| r.ok())
                .filter(|p| p.is_file())
                .collect();

            match matches.len() {
                0 => {
                    return Err(crate::error::Error::Build(format!(
                        "No artifact found matching '{}'. Build may have failed.",
                        pattern
                    )));
                }
                1 => {
                    let path = &matches[0];
                    let filename = path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| pattern.clone());

                    // source_path is relative to working_dir
                    artifacts.push(BuildArtifact {
                        variant_id: Some(variant.to_string()),
                        source_path: filename.clone(),
                        target_name: filename, // Keep original name with commit hash
                    });
                }
                n => {
                    return Err(crate::error::Error::Build(format!(
                        "Pattern '{}' matched {} files (expected 1): {}",
                        pattern,
                        n,
                        matches
                            .iter()
                            .filter_map(|p| p.file_name())
                            .map(|s| s.to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )));
                }
            }
        }

        Ok(artifacts)
    }

    // =========================================================================
    // Builds in a Container
    // =========================================================================

    fn supports_container(&self) -> bool {
        true
    }

    /// As on the system, after a step for the hook that is not called there
    /// ([`pre_build_hook`](Self::pre_build_hook)), with these differences:
    ///
    /// - Every step has the Composer home with the archives of the private
    ///   libraries, as the gulp tasks run Composer again
    /// - Composer does not ask for PHP's extensions, of which the image lacks some
    ///   (`mysqli`, `zip`): a site needs them, the build does not
    /// - gulp is the plugin's own (`npx --no-install`); the image has none
    /// - Two steps make sure that the private libraries' history, which is in the
    ///   container, does not get into a zip
    fn container_commands(
        &self,
        context: &BuildContext,
        version: &str,
        variants: &[&str],
    ) -> Vec<BuildStep> {
        let home = format!("{}/composer", context.workspace_dir().display());
        let clean = BuildStep::new(
            "Cleaning previous artifacts",
            format!("rm -f {ARTIFACT_GLOB}"),
        );
        let mut steps = vec![clean, prepare_composer()];
        steps.extend(self.setup_commands());
        steps.push(refuse_clones());
        steps.extend(gulp_steps("npx --no-install gulp", version, variants));
        steps.push(refuse_history());
        for step in &mut steps {
            step.command = format!(
                "export COMPOSER_HOME={home} COMPOSER_IGNORE_PLATFORM_REQ='ext-*'; {}",
                step.command
            );
        }
        steps
    }

    /// The zips are where the gulp tasks write them, in the repository.
    fn container_artifacts(
        &self,
        context: &BuildContext,
        version: &str,
        variants: &[&str],
    ) -> Vec<ContainerArtifact> {
        let artifact = |variant| {
            Some(ContainerArtifact {
                variant_id: Some(String::from(variant)),
                dir: context.repo_dir().display().to_string(),
                glob: artifact_glob(variant, version)?,
            })
        };
        wanted(variants).into_iter().filter_map(artifact).collect()
    }

    fn private_libraries(&self) -> &'static [PrivateLibrary] {
        PRIVATE_LIBRARIES
    }

    // =========================================================================
    // Release Asset Matching
    // =========================================================================

    /// Match BackWPup release assets.
    ///
    /// Release assets follow the pattern `backwpup-{variant}-{version}.zip`:
    /// - `backwpup-free-5.6.8.zip`
    /// - `backwpup-pro-de-5.6.8.zip`
    /// - `backwpup-pro-en-5.6.8.zip`
    fn matches_release_asset(&self, asset_name: &str) -> bool {
        asset_name.starts_with("backwpup-") && asset_name.ends_with(".zip")
    }

    /// Determine which variant a BackWPup release asset belongs to.
    fn variant_from_release_asset(&self, asset_name: &str) -> Option<String> {
        if asset_name.starts_with("backwpup-pro-de-") {
            Some(Self::VARIANT_PRO_DE.to_string())
        } else if asset_name.starts_with("backwpup-pro-en-") {
            Some(Self::VARIANT_PRO_EN.to_string())
        } else if asset_name.starts_with("backwpup-free-") || asset_name.starts_with("backwpup-") {
            // "backwpup-free-X.Y.Z.zip" or legacy "backwpup-X.Y.Z.zip"
            Some(Self::VARIANT_FREE.to_string())
        } else {
            None
        }
    }

    // =========================================================================
    // WordPress Plugin Identity
    // =========================================================================

    /// `free` installs to `backwpup`; `pro-de` and `pro-en` both install to
    /// `backwpup-pro` (plan §3.1). `None` (no variant) or an unknown variant
    /// has no slug.
    fn plugin_slug(&self, variant: Option<&str>) -> Option<&'static str> {
        match variant? {
            Self::VARIANT_FREE => Some(Self::SLUG_FREE),
            Self::VARIANT_PRO_DE | Self::VARIANT_PRO_EN => Some(Self::SLUG_PRO),
            _ => None,
        }
    }

    /// The pro variants share a slug and differ only in the license-server
    /// URL in `inc/Pro/License/License.php`; `free` has its slug to itself
    /// and needs no marker.
    fn variant_marker(&self, variant: &str) -> Option<VariantMarker> {
        let needle = match variant {
            Self::VARIANT_PRO_DE => PRO_DE_NEEDLE,
            Self::VARIANT_PRO_EN => PRO_EN_NEEDLE,
            _ => return None,
        };
        Some(VariantMarker {
            path: PRO_MARKER_PATH.to_string(),
            needle: needle.to_string(),
        })
    }

    /// Free and pro are a family: both main files return early once one
    /// edition is loaded (only one runs per request), and each edition's
    /// uninstall routine drops the tables and options both use (plan §3.1).
    fn family_traits(&self) -> Option<FamilyTraits> {
        Some(FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::BuildContext;
    use crate::build::progress::NullReporter;
    use tempfile::TempDir;

    fn builder() -> BackWPupBuilder {
        BackWPupBuilder
    }

    /// Create a test build context. Returns (TempDir, BuildContext).
    fn test_context() -> (TempDir, BuildContext) {
        let workspace = TempDir::new().unwrap();
        let repo_dir = workspace.path().join("backwpup");
        std::fs::create_dir_all(&repo_dir).unwrap();
        let context = BuildContext::new(repo_dir, workspace.path().to_path_buf());
        (workspace, context)
    }

    // =========================================================================
    // 1.1 – Version Handling
    // =========================================================================

    #[test]
    fn test_version_requirement_is_required() {
        assert_eq!(
            builder().version_requirement(),
            VersionRequirement::Required
        );
    }

    #[test]
    fn test_detect_version_returns_none() {
        let dir = TempDir::new().unwrap();
        let version = builder().detect_version(dir.path()).unwrap();
        assert_eq!(version, None);
    }

    // =========================================================================
    // 1.3 – Tool Dependencies
    // =========================================================================

    #[test]
    fn test_tool_dependencies() {
        let deps = builder().tool_dependencies();
        assert_eq!(deps.len(), 3);

        let names: Vec<&str> = deps.iter().map(|d| d.name).collect();
        assert!(names.contains(&"npm"));
        assert!(names.contains(&"composer"));
        assert!(names.contains(&"gulp"));

        // npm and composer are required without install commands
        let npm = deps.iter().find(|d| d.name == "npm").unwrap();
        assert!(npm.required);
        assert!(npm.install_commands.is_empty());

        let composer = deps.iter().find(|d| d.name == "composer").unwrap();
        assert!(composer.required);
        assert!(composer.install_commands.is_empty());

        // gulp is required WITH install commands
        let gulp = deps.iter().find(|d| d.name == "gulp").unwrap();
        assert!(gulp.required);
        assert!(!gulp.install_commands.is_empty());
        assert!(gulp.install_commands[0].contains("npm install --global gulp-cli"));
    }

    // =========================================================================
    // 1.4 – Setup Commands
    // =========================================================================

    #[test]
    fn test_setup_commands() {
        let cmds = builder().setup_commands();
        assert_eq!(cmds.len(), 2);

        // First: composer install
        assert!(cmds[0].command.contains("composer install"));
        assert!(cmds[0].command.contains("--no-dev"));
        assert!(cmds[0].label.contains("PHP"));

        // Second: npm install
        assert!(cmds[1].command.contains("npm install"));
        assert!(cmds[1].label.contains("JS"));
    }

    // =========================================================================
    // 1.5–1.6 – Variants
    // =========================================================================

    #[test]
    fn test_variants() {
        let variants = builder().variants();
        assert_eq!(variants.len(), 3);

        let ids: Vec<&str> = variants.iter().map(|v| v.id).collect();
        assert!(ids.contains(&BackWPupBuilder::VARIANT_FREE));
        assert!(ids.contains(&BackWPupBuilder::VARIANT_PRO_DE));
        assert!(ids.contains(&BackWPupBuilder::VARIANT_PRO_EN));

        // Verify names are non-empty
        for v in &variants {
            assert!(!v.name.is_empty());
            assert!(!v.description.is_empty());
        }
    }

    #[test]
    fn test_has_variants_true() {
        assert!(builder().has_variants());
    }

    // =========================================================================
    // 1.7–1.8 – Defaults
    // =========================================================================

    #[test]
    fn test_default_version() {
        assert_eq!(builder().default_version(), Some("9.99.99"));
    }

    #[test]
    fn test_default_variants() {
        let defaults = builder().default_variants();
        assert_eq!(defaults.len(), 2);
        assert!(defaults.contains(&BackWPupBuilder::VARIANT_FREE));
        assert!(defaults.contains(&BackWPupBuilder::VARIANT_PRO_EN));
        // pro-de excluded by default
        assert!(!defaults.contains(&BackWPupBuilder::VARIANT_PRO_DE));
    }

    // =========================================================================
    // 1.9–1.13 – Build Commands
    // =========================================================================

    #[test]
    fn test_build_commands_all_variants() {
        let (_ws, context) = test_context();
        let commands = builder().build_commands(&context, "5.1.0", &[]);

        // 2 common (buildAssets + tailwind) + 3 variant commands = 5
        assert_eq!(commands.len(), 5);

        // First two are always the asset builds
        assert!(commands[0].command.contains("gulp buildAssets"));
        assert!(commands[1].command.contains("tailwindcss"));

        // Then one command per variant
        let cmd_strs: Vec<&str> = commands[2..].iter().map(|c| c.command.as_str()).collect();
        assert!(cmd_strs.iter().any(|c| c.contains("gulp free")));
        assert!(
            cmd_strs
                .iter()
                .any(|c| c.contains("gulp pro") && c.contains("--language=de"))
        );
        assert!(
            cmd_strs
                .iter()
                .any(|c| c.contains("gulp pro") && c.contains("--language=en"))
        );
    }

    #[test]
    fn test_build_commands_specific_variants() {
        let (_ws, context) = test_context();
        let commands = builder().build_commands(&context, "5.1.0", &["free"]);

        // 2 common + 1 variant = 3
        assert_eq!(commands.len(), 3);
        assert!(commands[2].command.contains("gulp free"));
    }

    #[test]
    fn test_build_commands_version_in_command() {
        let (_ws, context) = test_context();
        let commands = builder().build_commands(&context, "5.1.0", &["free"]);

        // Version appears in --packageVersion
        assert!(commands[2].command.contains("--packageVersion=\"5.1.0\""));
    }

    #[test]
    fn test_build_commands_pro_de_language_flag() {
        let (_ws, context) = test_context();
        let commands = builder().build_commands(&context, "5.1.0", &["pro-de"]);

        assert!(commands[2].command.contains("--language=de"));
        assert!(commands[2].command.contains("gulp pro"));
    }

    #[test]
    fn test_build_commands_pro_en_language_flag() {
        let (_ws, context) = test_context();
        let commands = builder().build_commands(&context, "5.1.0", &["pro-en"]);

        assert!(commands[2].command.contains("--language=en"));
        assert!(commands[2].command.contains("gulp pro"));
    }

    // =========================================================================
    // 1.14–1.15 – Pre-build Hook
    // =========================================================================

    #[test]
    fn test_pre_build_hook_removes_artifacts() {
        let (_ws, context) = test_context();

        // Create dummy artifacts in repo_dir
        let zip1 = context.repo_dir().join("backwpup-5.1.0-abcd1234.zip");
        let zip2 = context
            .repo_dir()
            .join("backwpup-pro-en-5.1.0-abcd1234.zip");
        std::fs::File::create(&zip1).unwrap();
        std::fs::File::create(&zip2).unwrap();
        assert!(zip1.exists());
        assert!(zip2.exists());

        builder()
            .pre_build_hook(&context, "5.1.0", &[], &NullReporter)
            .unwrap();

        assert!(!zip1.exists());
        assert!(!zip2.exists());
    }

    #[test]
    fn test_pre_build_hook_noop_no_artifacts() {
        let (_ws, context) = test_context();
        // No artifacts exist — should not error
        builder()
            .pre_build_hook(&context, "5.1.0", &[], &NullReporter)
            .unwrap();
    }

    // =========================================================================
    // 1.16–1.18 – Artifacts
    // =========================================================================

    #[test]
    fn test_artifacts_found() {
        let (_ws, context) = test_context();
        let version = "5.1.0";

        // Create expected artifact files in repo_dir (simulates gulp output)
        let free = context
            .repo_dir()
            .join(format!("backwpup-{}-abcd1234.zip", version));
        let pro_en = context
            .repo_dir()
            .join(format!("backwpup-pro-en-{}-abcd1234.zip", version));
        std::fs::File::create(&free).unwrap();
        std::fs::File::create(&pro_en).unwrap();

        let artifacts = builder()
            .artifacts(&context, version, &["free", "pro-en"])
            .unwrap();
        assert_eq!(artifacts.len(), 2);

        let filenames: Vec<&str> = artifacts.iter().map(|a| a.target_name.as_str()).collect();
        assert!(
            filenames
                .iter()
                .any(|f| f.starts_with("backwpup-5.1.0-") && !f.contains("pro"))
        );
        assert!(
            filenames
                .iter()
                .any(|f| f.starts_with("backwpup-pro-en-5.1.0-"))
        );

        // All have variant_id set
        for a in &artifacts {
            assert!(a.variant_id.is_some());
        }
    }

    #[test]
    fn test_artifacts_not_found_error() {
        let (_ws, context) = test_context();
        let result = builder().artifacts(&context, "5.1.0", &["free"]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("No artifact found"));
    }

    #[test]
    fn test_artifacts_multiple_matches_error() {
        let (_ws, context) = test_context();
        let version = "5.1.0";

        // Create two files matching the same glob pattern
        let dup1 = context
            .repo_dir()
            .join(format!("backwpup-{}-aaaa1111.zip", version));
        let dup2 = context
            .repo_dir()
            .join(format!("backwpup-{}-bbbb2222.zip", version));
        std::fs::File::create(&dup1).unwrap();
        std::fs::File::create(&dup2).unwrap();

        let result = builder().artifacts(&context, version, &["free"]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("matched"));
        assert!(err.contains("2"));
    }

    // =========================================================================
    // Builds in a Container
    // =========================================================================

    /// The paths in a container.
    fn in_container() -> BuildContext {
        BuildContext::new("/work/backwpup-pro".into(), "/work".into())
    }

    /// What every command in a container starts with.
    const ENV: &str = "export COMPOSER_HOME=/work/composer COMPOSER_IGNORE_PLATFORM_REQ='ext-*'; ";

    /// The commands of a build in a container, without [`ENV`] and the two
    /// checks, which are where they belong.
    fn container_commands(variants: &[&str]) -> Vec<String> {
        let steps = builder().container_commands(&in_container(), "5.1.0", variants);
        let command = |step: BuildStep| step.command.strip_prefix(ENV).expect("ENV").to_string();
        let mut commands: Vec<_> = steps.into_iter().map(command).collect();
        assert_eq!(commands.pop(), Some(refuse_history().command));
        // Right after both installs
        assert_eq!(commands.remove(4), refuse_clones().command);
        commands
    }

    #[test]
    fn a_container_build_of_each_variant_has_the_systems_commands_with_the_plugins_gulp() {
        let gulp = "npx --no-install gulp";
        let options = "--packageVersion=\"5.1.0\" --compressPath=.";
        let free = format!("{gulp} free {options}");
        let pro_de = format!("{gulp} pro {options} --language=de");
        let pro_en = format!("{gulp} pro {options} --language=en");
        for (variants, expected) in [
            (&["free"][..], vec![&free]),
            (&["pro-de"], vec![&pro_de]),
            (&["pro-en"], vec![&pro_en]),
            (&["pro-en", "free"], vec![&pro_en, &free]),
            (&[], vec![&free, &pro_de, &pro_en]),
        ] {
            let commands = container_commands(variants);
            assert_eq!(commands[0], "rm -f backwpup-*.zip");
            assert!(commands[1].starts_with("composer config --global use-github-api false"));
            let setup = builder().setup_commands();
            assert_eq!(commands[2], setup[0].command);
            assert_eq!(commands[3], setup[1].command);
            assert_eq!(commands[4], format!("{gulp} buildAssets"));
            let on_system = builder().build_commands(&in_container(), "5.1.0", variants);
            assert_eq!(commands[5], on_system[1].command);
            assert_eq!(commands[6..].iter().collect::<Vec<_>>(), expected);
            // The same as on the system but for how gulp is started
            let started = |step: BuildStep| step.command.replacen("gulp", gulp, 1);
            let on_system: Vec<_> = on_system.into_iter().map(started).collect();
            assert_eq!(commands[4..], on_system);
        }
    }

    /// Runs the step before the first `composer install` over a `composer.json`.
    #[cfg(unix)]
    #[test]
    fn a_container_build_completes_the_addresses_of_repositories_only() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("composer"),
            "#!/bin/sh\necho \"$*\" >>asked\n",
        )
        .unwrap();
        let command = format!(
            "chmod +x composer; PATH=.:$PATH; {}",
            prepare_composer().command
        );
        let json = |more: &str| {
            format!(
                r#"{{"homepage": "https://github.com/o/plugin",
"repositories": [
  {{"type": "vcs", "url": "https://github.com/wp-media/backwpup-shared{more}"}},
  {{"type": "vcs", "url":"https://github.com/wp-media/my.lib{more}"}},
  {{"type": "vcs", "url": "https://github.com/wp-media/done.git"}},
  {{"type": "path", "url": "packages/assert"}},
  {{"type": "composer", "url": "https://wpackagist.org"}},
  {{"type": "package", "dist": {{"url": "https://github.com/o/r/archive/1.zip"}}}}
]}}"#
            )
        };
        let file = dir.path().join("composer.json");
        std::fs::write(&file, json("")).unwrap();
        // Twice: what is complete stays
        for _ in 0..2 {
            let ran = std::process::Command::new("sh")
                .args(["-c", &command])
                .current_dir(dir.path())
                .status();
            assert!(ran.unwrap().success());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), json(".git"));
        }
        let asked = std::fs::read_to_string(dir.path().join("asked")).unwrap();
        assert_eq!(asked, "config --global use-github-api false\n".repeat(2));
    }

    /// Whether `step` succeeds in `dir`, and what it says.
    #[cfg(unix)]
    fn run(step: &BuildStep, dir: &Path) -> (bool, String) {
        let out = std::process::Command::new("sh")
            .args(["-c", &step.command])
            .current_dir(dir)
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn a_container_build_ends_when_composer_cloned_a_private_library() {
        for library in PRIVATE_LIBRARIES {
            let dir = TempDir::new().unwrap();
            let vendor = dir.path().join("vendor");
            // Not there, installed, and another package's clone
            assert_eq!(run(&refuse_clones(), dir.path()), (true, String::new()));
            std::fs::create_dir_all(vendor.join(library.package)).unwrap();
            std::fs::create_dir_all(vendor.join("o/public/.git")).unwrap();
            assert_eq!(run(&refuse_clones(), dir.path()), (true, String::new()));

            std::fs::create_dir(vendor.join(library.package).join(".git")).unwrap();
            let said = format!(
                "Composer cloned {} instead of installing its archive\n",
                library.package
            );
            assert_eq!(run(&refuse_clones(), dir.path()), (false, said));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_container_build_ends_when_a_zip_has_the_history_of_a_private_library() {
        use std::io::Write;
        let write = |dir: &Path, zip: &str, names: &[String]| {
            let mut zip = zip::ZipWriter::new(std::fs::File::create(dir.join(zip)).unwrap());
            for name in names {
                let options = zip::write::SimpleFileOptions::default();
                zip.start_file(name.as_str(), options).unwrap();
                zip.write_all(b"x").unwrap();
            }
            zip.finish().unwrap();
        };
        for library in PRIVATE_LIBRARIES {
            let dir = TempDir::new().unwrap();
            let inside = |name: &str| format!("backwpup/vendor/{}/{name}", library.package);
            let fine = [
                inside(".gitattributes"),
                inside("src/a.php"),
                "backwpup/vendor/o/public/.git/HEAD".to_string(),
            ];
            write(dir.path(), "backwpup-1.0-abcd1234.zip", &fine);
            assert_eq!(run(&refuse_history(), dir.path()), (true, String::new()));

            // Also in another zip than the first, and in another folder
            let name = format!("backwpup-pro/lib/{}/.git/HEAD", library.package);
            write(
                dir.path(),
                "backwpup-pro-en-1.0-abcd1234.zip",
                std::slice::from_ref(&name),
            );
            let said = "backwpup-pro-en-1.0-abcd1234.zip holds the history of a private library\n";
            let said = said.to_string();
            assert_eq!(run(&refuse_history(), dir.path()), (false, said));
        }
    }

    #[test]
    fn a_container_build_leaves_the_zip_of_each_variant_in_the_repository() {
        let artifact = |id: &str, glob: &str| ContainerArtifact {
            variant_id: Some(id.to_string()),
            dir: "/work/backwpup-pro".to_string(),
            glob: glob.to_string(),
        };
        let free = artifact("free", "backwpup-5.1.0-*.zip");
        let pro_de = artifact("pro-de", "backwpup-pro-de-5.1.0-*.zip");
        let pro_en = artifact("pro-en", "backwpup-pro-en-5.1.0-*.zip");
        for (variants, expected) in [
            (&["free"][..], vec![&free]),
            (&["pro-de"], vec![&pro_de]),
            (&["pro-en"], vec![&pro_en]),
            (&["pro-en", "free"], vec![&pro_en, &free]),
            (&[], vec![&free, &pro_de, &pro_en]),
        ] {
            let found = builder().container_artifacts(&in_container(), "5.1.0", variants);
            assert_eq!(found.iter().collect::<Vec<_>>(), expected, "{variants:?}");
        }
        // No pattern takes another variant's zip
        let matches = |glob: &str, name: &str| glob::Pattern::new(glob).unwrap().matches(name);
        for (zip, glob) in [
            ("backwpup-5.1.0-abcd1234.zip", &free.glob),
            ("backwpup-pro-de-5.1.0-abcd1234.zip", &pro_de.glob),
            ("backwpup-pro-en-5.1.0-abcd1234.zip", &pro_en.glob),
        ] {
            for other in [&free.glob, &pro_de.glob, &pro_en.glob] {
                assert_eq!(matches(other, zip), other == glob, "{other}: {zip}");
            }
        }
    }

    #[test]
    fn a_container_build_gets_the_three_private_libraries() {
        assert!(builder().supports_container());
        let libraries = builder().private_libraries();
        let names: Vec<_> = libraries.iter().map(|l| (l.package, l.repo)).collect();
        assert_eq!(
            names,
            [
                ("inpsyde/backwpup-archiver", "wp-media/backwpup-archiver"),
                (
                    "inpsyde/backwpup-restore-shared",
                    "wp-media/backwpup-restore-shared"
                ),
                ("inpsyde/backwpup-shared", "wp-media/backwpup-shared"),
            ]
        );
    }

    // =========================================================================
    // 1.19–1.22 – Release Asset Matching
    // =========================================================================

    #[test]
    fn test_matches_release_asset_valid() {
        let b = builder();
        assert!(b.matches_release_asset("backwpup-free-5.6.8.zip"));
        assert!(b.matches_release_asset("backwpup-pro-de-5.6.8.zip"));
        assert!(b.matches_release_asset("backwpup-pro-en-5.6.8.zip"));
        assert!(b.matches_release_asset("backwpup-5.6.8.zip")); // legacy format
    }

    #[test]
    fn test_matches_release_asset_invalid() {
        let b = builder();
        assert!(!b.matches_release_asset("unrelated.zip"));
        assert!(!b.matches_release_asset("backwpup-free-5.6.8.tar.gz"));
        assert!(!b.matches_release_asset("wp-rocket-3.17.4.zip"));
        assert!(!b.matches_release_asset(""));
    }

    #[test]
    fn test_variant_from_release_asset() {
        let b = builder();
        assert_eq!(
            b.variant_from_release_asset("backwpup-free-5.6.8.zip"),
            Some(BackWPupBuilder::VARIANT_FREE.to_string())
        );
        assert_eq!(
            b.variant_from_release_asset("backwpup-pro-de-5.6.8.zip"),
            Some(BackWPupBuilder::VARIANT_PRO_DE.to_string())
        );
        assert_eq!(
            b.variant_from_release_asset("backwpup-pro-en-5.6.8.zip"),
            Some(BackWPupBuilder::VARIANT_PRO_EN.to_string())
        );
        // Legacy format (no variant prefix) → mapped to free
        assert_eq!(
            b.variant_from_release_asset("backwpup-5.6.8.zip"),
            Some(BackWPupBuilder::VARIANT_FREE.to_string())
        );
    }

    #[test]
    fn test_variant_from_release_asset_unknown() {
        let b = builder();
        assert_eq!(b.variant_from_release_asset("unrelated.zip"), None);
        assert_eq!(b.variant_from_release_asset(""), None);
    }

    // =========================================================================
    // WordPress Plugin Identity (plan §3.1)
    // =========================================================================

    #[test]
    fn test_plugin_slug_per_variant() {
        let b = builder();
        assert_eq!(b.plugin_slug(Some("free")), Some("backwpup"));
        assert_eq!(b.plugin_slug(Some("pro-de")), Some("backwpup-pro"));
        assert_eq!(b.plugin_slug(Some("pro-en")), Some("backwpup-pro"));
    }

    #[test]
    fn test_plugin_slug_needs_a_known_variant() {
        let b = builder();
        assert_eq!(b.plugin_slug(None), None);
        for unknown in ["", "pro", "Free", "pro-fr"] {
            assert_eq!(b.plugin_slug(Some(unknown)), None, "{unknown:?}");
        }
    }

    #[test]
    fn test_variant_marker_tells_the_pro_variants_apart() {
        let b = builder();
        let marker = |needle: &str| {
            Some(VariantMarker {
                path: "inc/Pro/License/License.php".to_string(),
                needle: needle.to_string(),
            })
        };
        assert_eq!(b.variant_marker("pro-de"), marker("https://backwpup.de/"));
        assert_eq!(b.variant_marker("pro-en"), marker("https://backwpup.com/"));
        // free has its slug to itself; unknown variants have no marker.
        assert_eq!(b.variant_marker("free"), None);
        assert_eq!(b.variant_marker("pro"), None);
    }

    #[test]
    fn test_family_traits() {
        assert_eq!(
            builder().family_traits(),
            Some(FamilyTraits {
                conflicts_when_active: true,
                shared_data: true,
            })
        );
    }

    #[test]
    fn test_every_variant_declares_a_slug() {
        let b = builder();
        for variant in b.variants() {
            assert!(b.plugin_slug(Some(variant.id)).is_some(), "{}", variant.id);
        }
    }
}
