//! Info command implementation.
//!
//! Displays detailed information about a specific plugin, including what its
//! builds install on a WordPress site: the plugin slug of each variant, the
//! marker that tells same-slug variants apart, and the family traits of a
//! project with several slugs.

use clap::Args;
use serde::Serialize;

use apvm_core::Apvm;
use apvm_core::build::plugins::{
    BuildVariant, Builder, FamilyTraits, ToolDependency, VariantMarker, VersionRequirement,
};
use apvm_core::projects::{Project, ProjectRegistry};

use super::inventory::{Console, Failure};
use super::json::Reply;

/// Indent of the lines under a variant: the column of the variant's name.
const VARIANT_DETAIL_INDENT: &str = "               ";

/// Arguments for the info command.
#[derive(Args, Debug)]
pub struct InfoArgs {
    /// Plugin name (e.g., "backwpup")
    pub plugin: String,
}

impl InfoArgs {
    /// The command's `--json` answer: an [`Info`].
    ///
    /// # Arguments
    ///
    /// * `registry` - The registered plugins
    /// * `_console` - The run's console (`main`'s); there is nothing to tell
    ///
    /// # Errors
    ///
    /// The plugin is not registered (`invalid_input`), or those of
    /// [`Reply::document`].
    pub fn reply(
        &self,
        registry: &ProjectRegistry,
        _console: &mut Console<'_>,
    ) -> Result<Reply, Failure> {
        Reply::document(&Info::of(registry.get(&self.plugin)?), Ok(()))
    }

    /// Execute the info command.
    pub fn execute(&self, apvm: &Apvm) -> apvm_core::Result<()> {
        let project = apvm.registry.get(&self.plugin)?;
        let builder = project.builder.as_ref();

        // General info
        println!("Plugin: {}", project.name);
        println!("  Repository:  {}", project.repo_url);
        println!("  GitHub:      {}/{}", project.owner, project.repo);
        println!("  Branch:      {}", project.default_branch);
        if project.is_private {
            println!("  Private:     yes (requires GITHUB_TOKEN)");
        } else {
            println!("  Private:     no");
        }
        if let Some(line) = slugs_line(&project.plugin_slugs()) {
            println!("{line}");
        }

        // Version info
        println!();
        println!("Version:");
        match builder.version_requirement() {
            VersionRequirement::Required => {
                println!("  Requirement: Required (must be provided via --ver)");
            }
            VersionRequirement::Embedded => {
                println!("  Requirement: Embedded (auto-detected from source, --ver ignored)");
            }
            VersionRequirement::Optional => {
                println!("  Requirement: Optional (auto-detected or override with --ver)");
            }
        }
        if let Some(default) = builder.default_version() {
            println!("  Default:     {}", default);
        }

        // Variants info
        println!();
        let variants = builder.variants();
        if variants.is_empty() {
            println!("Variants:      none (single output)");
        } else {
            println!("Variants:");
            for v in &variants {
                println!("  {:<12} {:<14} {}", v.id, v.name, v.description);
                for line in variant_identity_lines(builder, v.id) {
                    println!("{line}");
                }
            }
            let defaults = builder.default_variants();
            if !defaults.is_empty() {
                println!("  Default:     {}", defaults.join(", "));
            }
        }

        // Plugin family
        if let Some(traits) = builder.family_traits() {
            println!();
            for line in family_lines(traits) {
                println!("{line}");
            }
        }

        // Tool dependencies
        let deps = builder.tool_dependencies();
        if !deps.is_empty() {
            println!();
            println!("Tool dependencies:");
            for dep in &deps {
                let status = if dep.required { "required" } else { "optional" };
                if dep.install_commands.is_empty() {
                    println!("  {:<12} ({})", dep.name, status);
                } else {
                    println!(
                        "  {:<12} ({}, auto-install: {})",
                        dep.name,
                        status,
                        dep.install_commands.join(" && ")
                    );
                }
            }
        }

        Ok(())
    }
}

/// The plugin block's line naming the WordPress plugin slug(s) the
/// project's builds install to.
///
/// # Arguments
///
/// * `slugs` - The declared slugs, in variant order, each once
///
/// # Returns
///
/// `Slug:` for one slug, `Slugs:` for several, or `None` when the builder
/// declares none (the line is then left out).
fn slugs_line(slugs: &[&str]) -> Option<String> {
    match slugs {
        [] => None,
        [slug] => Some(format!("  Slug:        {slug}")),
        _ => Some(format!("  Slugs:       {}", slugs.join(", "))),
    }
}

/// The lines printed under a variant: the slug it installs to and the
/// marker that identifies it, each when the builder declares one (built-in
/// builders declare markers only for variants sharing a slug).
///
/// The needle is quoted with Rust's debug escaping, so a quote, a backslash
/// or a control character in it cannot blur the line.
///
/// # Arguments
///
/// * `builder` - The project's builder
/// * `variant` - The variant id
///
/// # Returns
///
/// Zero to two lines, aligned with the variant's name column.
fn variant_identity_lines(builder: &dyn Builder, variant: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(slug) = builder.plugin_slug(Some(variant)) {
        lines.push(format!("{VARIANT_DETAIL_INDENT}Slug:    {slug}"));
    }
    if let Some(marker) = builder.variant_marker(variant) {
        lines.push(format!(
            "{VARIANT_DETAIL_INDENT}Marker:  {} contains {:?}",
            marker.path, marker.needle
        ));
    }
    lines
}

/// The `Family:` section: how the project's sibling plugins behave when they
/// are on one site together.
///
/// # Arguments
///
/// * `traits` - The family traits the builder declares
///
/// # Returns
///
/// The section's lines, header included.
fn family_lines(traits: FamilyTraits) -> Vec<String> {
    let conflicts = if traits.conflicts_when_active {
        "yes (when several are active, only one runs per request)"
    } else {
        "no"
    };
    let shared_data = if traits.shared_data {
        "yes (each one's uninstall removes data the others use)"
    } else {
        "no"
    };
    vec![
        "Family:".to_string(),
        format!("  Conflicts:   {conflicts}"),
        format!("  Shared data: {shared_data}"),
    ]
}

// ─────────────────────────────────────────────────────────────────────────────
// The `--json` document
// ─────────────────────────────────────────────────────────────────────────────

/// The `--json` document.
#[derive(Serialize)]
struct Info<'a> {
    /// The project.
    plugin: Plugin<'a>,
    /// Where the version of a build comes from.
    version: Version,
    /// What it can build; empty for a single output.
    variants: Vec<Variant>,
    /// How its sibling plugins behave on one site; `None` without siblings.
    family: Option<Family>,
    /// The tools a build needs.
    tools: Vec<Tool>,
}

/// The project of the `--json` document.
#[derive(Serialize)]
struct Plugin<'a> {
    /// The name `apvm build` takes.
    name: &'a str,
    /// URL of its git repository.
    repo_url: &'a str,
    /// Owner of its GitHub repository.
    owner: &'a str,
    /// Name of its GitHub repository.
    repo: &'a str,
    /// The branch it is developed on.
    default_branch: &'a str,
    /// Whether the repository is private (needs a token).
    private: bool,
    /// The WordPress plugin slugs its builds install to, each once.
    slugs: Vec<&'static str>,
}

/// The version of a build in the `--json` document.
#[derive(Serialize)]
struct Version {
    /// `required`, `embedded` or `optional`.
    requirement: &'static str,
    /// The version used without `--ver`, when the builder has one.
    default: Option<&'static str>,
}

/// A variant of the `--json` document.
#[derive(Serialize)]
struct Variant {
    /// What `--variants` takes.
    id: &'static str,
    /// Its name.
    name: &'static str,
    /// What it is.
    description: &'static str,
    /// Whether it is built without `--variants`.
    default: bool,
    /// The WordPress plugin slug it installs to, when declared.
    slug: Option<&'static str>,
    /// What tells it from a variant with the same slug, when declared.
    marker: Option<Marker>,
}

/// The marker of a [`Variant`]: a file of the plugin and a text in it.
#[derive(Serialize)]
struct Marker {
    /// The file, from the plugin's directory.
    path: String,
    /// The text, raw.
    needle: String,
}

/// The family traits of the `--json` document.
#[derive(Serialize)]
struct Family {
    /// Whether only one of the active siblings runs.
    conflicts_when_active: bool,
    /// Whether uninstalling one removes data the others use.
    shared_data: bool,
}

/// A tool of the `--json` document.
#[derive(Serialize)]
struct Tool {
    /// The command looked for.
    name: &'static str,
    /// Whether a build fails without it.
    required: bool,
    /// What installs it when it is missing, in order; may be empty.
    install_commands: Vec<&'static str>,
}

impl<'a> Info<'a> {
    /// What the document says of `project`.
    fn of(project: &'a Project) -> Self {
        let builder = project.builder.as_ref();
        Self {
            plugin: Plugin::from(project),
            version: Version::of(builder),
            variants: variants(builder),
            family: builder.family_traits().map(Family::from),
            tools: builder
                .tool_dependencies()
                .into_iter()
                .map(Tool::from)
                .collect(),
        }
    }
}

impl<'a> From<&'a Project> for Plugin<'a> {
    /// The project's own fields.
    fn from(project: &'a Project) -> Self {
        Self {
            name: &project.name,
            repo_url: &project.repo_url,
            owner: &project.owner,
            repo: &project.repo,
            default_branch: &project.default_branch,
            private: project.is_private,
            slugs: project.plugin_slugs(),
        }
    }
}

impl Version {
    /// Where `builder` takes the version from.
    fn of(builder: &dyn Builder) -> Self {
        Self {
            requirement: requirement_name(&builder.version_requirement()),
            default: builder.default_version(),
        }
    }
}

/// The stable name of `requirement` in the document.
fn requirement_name(requirement: &VersionRequirement) -> &'static str {
    match requirement {
        VersionRequirement::Required => "required",
        VersionRequirement::Embedded => "embedded",
        VersionRequirement::Optional => "optional",
    }
}

/// The variants of `builder`, in its order. A builder with variants and no
/// default ones builds them all ([`Builder::default_variants`]), so then each
/// is a default.
fn variants(builder: &dyn Builder) -> Vec<Variant> {
    let defaults = builder.default_variants();
    let describe = |BuildVariant {
                        id,
                        name,
                        description,
                    }| Variant {
        id,
        name,
        description,
        default: defaults.is_empty() || defaults.contains(&id),
        slug: builder.plugin_slug(Some(id)),
        marker: builder.variant_marker(id).map(Marker::from),
    };
    builder.variants().into_iter().map(describe).collect()
}

impl From<VariantMarker> for Marker {
    /// The same fields.
    fn from(VariantMarker { path, needle }: VariantMarker) -> Self {
        Self { path, needle }
    }
}

impl From<FamilyTraits> for Family {
    /// The same fields.
    fn from(traits: FamilyTraits) -> Self {
        Self {
            conflicts_when_active: traits.conflicts_when_active,
            shared_data: traits.shared_data,
        }
    }
}

impl From<ToolDependency> for Tool {
    /// The same fields.
    fn from(tool: ToolDependency) -> Self {
        Self {
            name: tool.name,
            required: tool.required,
            install_commands: tool.install_commands,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::commands::inventory::Recorder;
    use apvm_core::build::plugins::{
        BackWPupBuilder, BuildArtifact, ImagifyBuilder, WpRocketBuilder,
    };
    use apvm_core::{BuildContext, BuildStep};

    /// The answer of `info <plugin> --json` for the plugins of `registry`.
    fn reply(registry: &ProjectRegistry, plugin: &str) -> Result<Value, Failure> {
        let args = InfoArgs {
            plugin: plugin.to_string(),
        };
        match Recorder::new().run(None, |console| args.reply(registry, console))? {
            Reply::Document {
                text,
                outcome: Ok(()),
            } => Ok(serde_json::from_str(&text).expect("JSON")),
            other => panic!("a document: {other:?}"),
        }
    }

    /// The document of a project built by `builder`.
    fn document(builder: Box<dyn Builder>) -> Value {
        let mut registry = ProjectRegistry::new();
        registry.register(Project {
            name: "x".into(),
            repo_url: "https://example.test/x.git".into(),
            owner: "o".into(),
            repo: "r".into(),
            default_branch: "main".into(),
            is_private: true,
            has_releases: false,
            builder,
        });
        reply(&registry, "x").expect("a document")
    }

    #[test]
    fn a_builder_that_declares_nothing_has_every_key_without_a_value() {
        assert_eq!(
            document(Box::new(OddNeedle { variants: &[] })),
            json!({
                "schema": 1,
                "plugin": {"name": "x", "repo_url": "https://example.test/x.git", "owner": "o",
                           "repo": "r", "default_branch": "main", "private": true, "slugs": []},
                "version": {"requirement": "optional", "default": null},
                "variants": [],
                "family": null,
                "tools": [],
            })
        );
    }

    #[test]
    fn a_needle_is_raw_and_without_default_variants_all_are_built() {
        let builder = OddNeedle {
            variants: &["a", "b"],
        };
        let variant = |id: &str| {
            json!({"id": id, "name": "N", "description": "D", "default": true, "slug": null,
                   "marker": {"path": "a.php", "needle": "say \"hi\"\nnow"}})
        };
        assert_eq!(
            document(Box::new(builder))["variants"],
            json!([variant("a"), variant("b")])
        );
    }

    #[test]
    fn only_the_default_variants_are_marked() {
        let document = document(Box::new(BackWPupBuilder));
        let defaults: Vec<_> = document["variants"]
            .as_array()
            .expect("variants")
            .iter()
            .filter(|variant| variant["default"] == true)
            .map(|variant| variant["id"].clone())
            .collect();
        assert_eq!(defaults, ["free", "pro-en"]);
    }

    /// A builder whose family traits differ from each other, as do the
    /// `required` of its tools.
    struct Mixed;

    impl Builder for Mixed {
        fn setup_commands(&self) -> Vec<BuildStep> {
            Vec::new()
        }

        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            Vec::new()
        }

        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> apvm_core::Result<Vec<BuildArtifact>> {
            Ok(Vec::new())
        }

        fn family_traits(&self) -> Option<FamilyTraits> {
            Some(FamilyTraits {
                conflicts_when_active: true,
                shared_data: false,
            })
        }

        fn tool_dependencies(&self) -> Vec<ToolDependency> {
            let tool = |name, required, install_commands| ToolDependency {
                name,
                required,
                install_commands,
            };
            vec![
                tool("must", true, Vec::new()),
                tool("may", false, vec!["get may", "check may"]),
            ]
        }
    }

    #[test]
    fn each_trait_and_tool_field_has_its_own_value() {
        let document = document(Box::new(Mixed));
        assert_eq!(
            document["family"],
            json!({"conflicts_when_active": true, "shared_data": false})
        );
        assert_eq!(
            document["tools"],
            json!([
                {"name": "must", "required": true, "install_commands": []},
                {"name": "may", "required": false, "install_commands": ["get may", "check may"]},
            ])
        );
    }

    #[test]
    fn each_version_requirement_has_its_name() {
        for (requirement, name) in [
            (VersionRequirement::Required, "required"),
            (VersionRequirement::Embedded, "embedded"),
            (VersionRequirement::Optional, "optional"),
        ] {
            assert_eq!(requirement_name(&requirement), name);
        }
    }

    #[test]
    fn an_unknown_plugin_is_invalid_input() {
        let failure = reply(&ProjectRegistry::with_known_projects(), "nope").expect_err("unknown");
        assert_eq!(failure.code(), "invalid_input");
        assert_eq!(failure.exit_code(), 1);
    }

    #[test]
    fn slugs_line_names_one_or_several_slugs() {
        assert_eq!(slugs_line(&[]), None);
        assert_eq!(
            slugs_line(&["wp-rocket"]).as_deref(),
            Some("  Slug:        wp-rocket")
        );
        assert_eq!(
            slugs_line(&["backwpup", "backwpup-pro"]).as_deref(),
            Some("  Slugs:       backwpup, backwpup-pro")
        );
    }

    #[test]
    fn backwpup_variants_show_their_slug_and_marker() {
        let lines = |variant| variant_identity_lines(&BackWPupBuilder, variant);
        assert_eq!(lines("free"), ["               Slug:    backwpup"]);
        assert_eq!(
            lines("pro-de"),
            [
                "               Slug:    backwpup-pro",
                "               Marker:  inc/Pro/License/License.php contains \
                 \"https://backwpup.de/\"",
            ]
        );
        assert_eq!(
            lines("pro-en"),
            [
                "               Slug:    backwpup-pro",
                "               Marker:  inc/Pro/License/License.php contains \
                 \"https://backwpup.com/\"",
            ]
        );
        assert!(lines("unknown").is_empty());
    }

    /// A builder that declares `variants`, and for each a marker whose needle
    /// holds a quote and a newline.
    struct OddNeedle {
        /// Their ids.
        variants: &'static [&'static str],
    }

    impl Builder for OddNeedle {
        fn variants(&self) -> Vec<BuildVariant> {
            let variant = |id: &&'static str| BuildVariant {
                id,
                name: "N",
                description: "D",
            };
            self.variants.iter().map(variant).collect()
        }

        fn setup_commands(&self) -> Vec<BuildStep> {
            Vec::new()
        }

        fn build_commands(&self, _: &BuildContext, _: &str, _: &[&str]) -> Vec<BuildStep> {
            Vec::new()
        }

        fn artifacts(
            &self,
            _: &BuildContext,
            _: &str,
            _: &[&str],
        ) -> apvm_core::Result<Vec<BuildArtifact>> {
            Ok(Vec::new())
        }

        fn variant_marker(&self, _variant: &str) -> Option<VariantMarker> {
            Some(VariantMarker {
                path: "a.php".to_string(),
                needle: "say \"hi\"\nnow".to_string(),
            })
        }
    }

    #[test]
    fn marker_needles_are_escaped_and_missing_slugs_omitted() {
        assert_eq!(
            variant_identity_lines(&OddNeedle { variants: &[] }, "x"),
            ["               Marker:  a.php contains \"say \\\"hi\\\"\\nnow\""]
        );
    }

    #[test]
    fn single_output_builders_declare_one_slug() {
        for (builder, slug) in [
            (&WpRocketBuilder as &dyn Builder, "wp-rocket"),
            (&ImagifyBuilder, "imagify"),
        ] {
            assert!(builder.variants().is_empty());
            assert_eq!(builder.plugin_slug(None), Some(slug));
            assert_eq!(builder.family_traits(), None);
        }
    }

    #[test]
    fn family_lines_describe_each_trait() {
        let both = FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        };
        assert_eq!(
            family_lines(both),
            [
                "Family:",
                "  Conflicts:   yes (when several are active, only one runs per request)",
                "  Shared data: yes (each one's uninstall removes data the others use)",
            ]
        );
        let neither = FamilyTraits {
            conflicts_when_active: false,
            shared_data: false,
        };
        assert_eq!(
            family_lines(neither),
            ["Family:", "  Conflicts:   no", "  Shared data: no"]
        );
    }
}
