//! What the config file says about containers: whether builds use one, and
//! which engine apvm works with ([`ContainerSettings`]).

use apvm_config::ConfigFile;
use apvm_core::container::Kind;
use apvm_core::{Error, Result};

/// The settings `container` and `container-engine`. By default there is
/// neither: builds run on this system.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerSettings {
    /// Whether builds run in a container unless told otherwise.
    pub is_default: bool,
    /// The engine's name as the file has it, which only its editor may have
    /// checked ([`Self::engine`]).
    engine: Option<String>,
}

impl ContainerSettings {
    /// The settings in `file`.
    ///
    /// # Arguments
    ///
    /// * `file` - What the config file holds
    pub fn of(file: &ConfigFile) -> Self {
        Self {
            is_default: file.container.unwrap_or(false),
            engine: file.container_engine.clone(),
        }
    }

    /// The only engine to use; `None`: whichever answers, Docker first.
    ///
    /// # Errors
    ///
    /// [`Error::Config`] for a name that is none, which `apvm config set` never
    /// stores. The name is not repeated: it was put there by hand, and nobody
    /// knows what it is.
    pub fn engine(&self) -> Result<Option<Kind>> {
        let Some(name) = &self.engine else {
            return Ok(None);
        };
        engine_named(name).map(Some).ok_or_else(|| {
            Error::Config(
                "container-engine in the config file is neither docker nor podman: set it with \
                 'apvm config set container-engine docker', or remove it with \
                 'apvm config unset container-engine'"
                    .to_string(),
            )
        })
    }
}

/// The engine called `name`, exactly.
///
/// # Arguments
///
/// * `name` - `docker` or `podman`
pub fn engine_named(name: &str) -> Option<Kind> {
    Kind::ALL.into_iter().find(|engine| engine.name() == name)
}

#[cfg(test)]
mod tests {
    use apvm_config::ConfigKey;

    use super::*;

    /// The settings of a file with the engine `name`.
    fn with_engine(name: &str) -> ContainerSettings {
        let mut file = ConfigFile::default();
        file.set(ConfigKey::ContainerEngine, name.to_string());
        ContainerSettings::of(&file)
    }

    #[test]
    fn without_settings_builds_run_here_and_any_engine_will_do() {
        let settings = ContainerSettings::of(&ConfigFile::default());
        assert_eq!(settings, ContainerSettings::default());
        assert!(!settings.is_default);
        assert_eq!(settings.engine().expect("none"), None);
    }

    #[test]
    fn the_file_decides_whether_a_container_is_the_default() {
        for (value, is_default) in [("true", true), ("false", false)] {
            let mut file = ConfigFile::default();
            file.set(ConfigKey::Container, value.to_string());
            assert_eq!(ContainerSettings::of(&file).is_default, is_default);
        }
    }

    #[test]
    fn an_engine_is_taken_by_its_name_and_any_other_refused_without_repeating_it() {
        for (name, engine) in [("docker", Kind::Docker), ("podman", Kind::Podman)] {
            let found = with_engine(name).engine().expect("an engine");
            assert_eq!(found, Some(engine));
        }
        for name in ["nerdctl", "Docker", "", "ghp_SECRET"] {
            let error = with_engine(name).engine().expect_err(name).to_string();
            assert!(error.contains("neither docker nor podman"), "{error}");
            assert!(!error.contains("nerdctl") && !error.contains("SECRET"));
        }
    }
}
