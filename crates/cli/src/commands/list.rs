//! List command implementation.
//!
//! Displays all registered plugins available for building.

use apvm_core::Apvm;
use apvm_core::projects::{Project, ProjectRegistry};
use serde::Serialize;

use super::inventory::Failure;
use super::json::Reply;

/// Execute the list command.
///
/// Prints all registered plugins with their repository and visibility.
pub fn execute(apvm: &Apvm) {
    let projects = by_name(&apvm.registry);

    if projects.is_empty() {
        println!("No plugins registered.");
        return;
    }

    println!("Available plugins:\n");
    for project in &projects {
        let visibility = if project.is_private {
            "(private)"
        } else {
            "(public)"
        };
        println!(
            "  {:<14} {}/{} {}",
            project.name, project.owner, project.repo, visibility
        );
    }
}

/// The command's `--json` answer: `{"plugins": [{name, owner, repo, private}]}`.
///
/// # Arguments
///
/// * `registry` - The registered plugins
///
/// # Errors
///
/// Those of [`Reply::document`].
pub fn reply(registry: &ProjectRegistry) -> Result<Reply, Failure> {
    let plugins = by_name(registry).into_iter().map(Plugin::from).collect();
    Reply::document(&List { plugins }, Ok(()))
}

/// The registered projects in name order, as both outputs show them.
///
/// # Arguments
///
/// * `registry` - The registered plugins
fn by_name(registry: &ProjectRegistry) -> Vec<&Project> {
    let mut projects: Vec<_> = registry.list().collect();
    projects.sort_by_key(|project| &project.name);
    projects
}

/// The `--json` document.
#[derive(Serialize)]
struct List<'a> {
    /// In name order.
    plugins: Vec<Plugin<'a>>,
}

/// A plugin of the `--json` document.
#[derive(Serialize)]
struct Plugin<'a> {
    /// The name `apvm build` takes.
    name: &'a str,
    /// Owner of its GitHub repository.
    owner: &'a str,
    /// Name of its GitHub repository.
    repo: &'a str,
    /// Whether that repository is private (needs a token).
    private: bool,
}

impl<'a> From<&'a Project> for Plugin<'a> {
    /// What the document says of `project`.
    fn from(project: &'a Project) -> Self {
        Self {
            name: &project.name,
            owner: &project.owner,
            repo: &project.repo,
            private: project.is_private,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// The document [`reply`] gives for `registry`.
    fn document(registry: &ProjectRegistry) -> Value {
        match reply(registry) {
            Ok(Reply::Document {
                text,
                outcome: Ok(()),
            }) => serde_json::from_str(&text).expect("JSON"),
            other => panic!("a document: {other:?}"),
        }
    }

    #[test]
    fn the_document_holds_every_plugin_in_name_order() {
        let plugin = |name: &str, repo: &str, private: bool| json!({"name": name, "owner": "wp-media", "repo": repo, "private": private});
        assert_eq!(
            document(&ProjectRegistry::with_known_projects()),
            json!({"schema": 1, "plugins": [
                plugin("backwpup", "backwpup-pro", true),
                plugin("imagify", "imagify-plugin", false),
                plugin("wp-rocket", "wp-rocket", false),
            ]})
        );
    }

    #[test]
    fn no_plugins_is_an_empty_list() {
        assert_eq!(
            document(&ProjectRegistry::new()),
            json!({"schema": 1, "plugins": []})
        );
    }
}
