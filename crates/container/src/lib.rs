//! # apvm-container
//!
//! What apvm needs to run a plugin's build commands in a container. It knows
//! containers, not plugins:
//!
//! - [`Php`]: the PHP versions a build container can have, each with the
//!   pinned official image its PHP comes from.
//! - [`inside_container`]: whether apvm itself runs in a container, where it
//!   must not start another one.
//! - [`Engine`]: Docker or Podman, found and asked whether it can be used;
//!   the one way to run its program. [`presence()`] is the quick question for
//!   advice.
//! - [`held::Held`]: a container that is gone when apvm is.
//! - [`image`]: the images builds run in, with what they cost
//!   ([`Engine::missing`], [`Engine::image`]).
//! - [`run::Container`]: the container of one build: sources in, commands, the
//!   zip out. What runs in it may be hostile.
//! - [`upkeep`]: what apvm keeps in an engine, told and removed.
//! - [`Error`]: every reason why there is no container build, with its text.
//!   What others say in it is a [`shown::Shown`], safe to print.
//!
//! apvm-core re-exports it as `apvm_core::container`, and builds in it when a
//! request has a `ContainerRequest`.

pub mod engine;
pub mod error;
pub mod held;
pub mod image;
mod inside;
mod php;
pub mod run;
pub mod shown;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod test_support;
pub mod upkeep;

pub use engine::{Engine, Kind, Presence, presence};
pub use error::{Error, Result};
pub use inside::inside_container;
pub use php::Php;

#[cfg(test)]
mod tests {
    /// The only apvm dependency lines allowed, exactly as written and only
    /// in their section: the leaf crate apvm-process, and its test helpers
    /// in tests (never in release builds).
    const ALLOWED: [(&str, &str); 2] = [
        ("[dependencies]", "apvm-process = { workspace = true }"),
        (
            "[dev-dependencies]",
            r#"apvm-process = { workspace = true, features = ["test-support"] }"#,
        ),
    ];

    /// The lines of a Cargo manifest that would make the crate depend on
    /// another apvm crate: any mention of `apvm-` or a `path` outside
    /// comments, the package name and [`ALLOWED`].
    ///
    /// # Arguments
    ///
    /// * `manifest` - The manifest's text
    fn apvm_dependency_lines(manifest: &str) -> Vec<&str> {
        let mut section = "";
        let mut found = Vec::new();
        for line in manifest.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.starts_with('[') {
                section = line;
            }
            let allowed =
                ALLOWED.contains(&(section, line)) || line == r#"name = "apvm-container""#;
            if !allowed && (line.contains("apvm-") || line.contains("path = \"")) {
                found.push(line);
            }
        }
        found
    }

    #[test]
    fn the_crate_depends_on_no_apvm_crate_but_process() {
        let manifest = include_str!("../Cargo.toml");
        assert_eq!(apvm_dependency_lines(manifest), Vec::<&str>::new());
    }

    #[test]
    fn the_dependency_guard_allows_process_in_its_sections_only() {
        for (section, line) in ALLOWED {
            let manifest = format!("{section}\n{line}");
            assert_eq!(
                apvm_dependency_lines(&manifest),
                Vec::<&str>::new(),
                "{manifest}"
            );
        }
        let (plain, support) = (ALLOWED[0].1, ALLOWED[1].1);
        for manifest in [
            format!("[dependencies]\n{support}"),
            format!("[build-dependencies]\n{plain}"),
            plain.to_string(),
        ] {
            assert!(!apvm_dependency_lines(&manifest).is_empty(), "{manifest}");
        }
    }

    #[test]
    fn the_dependency_guard_catches_every_spelling() {
        for manifest in [
            "[dependencies]\napvm-core = { workspace = true }",
            "[dependencies]\napvm-process = { path = \"../process\" }",
            "[dependencies.apvm-sites]\nworkspace = true",
            "[dependencies]\nconfig = { package = \"apvm-config\", workspace = true }",
            "[target.'cfg(unix)'.dependencies]\napvm-core.workspace = true",
            "[dependencies]\nsibling = { path = \"../core\" }",
        ] {
            assert!(!apvm_dependency_lines(manifest).is_empty(), "{manifest}");
        }
    }
}
