//! What the images are made of, and what they are called.
//!
//! One base with everything but PHP, and on top of it one image per PHP.
//! Alpine, PHP and Composer are pinned by digest or checksum; Alpine's
//! packages are not, as its mirror keeps only the newest: `apk` checks their
//! signatures with the keys of the pinned Alpine.

use sha2::{Digest, Sha256};

use crate::{Kind, Php};

/// The label of every image apvm makes; its value is [`hash`].
pub(super) const LABEL: &str = "dev.apvm.image";

/// The name of every image apvm makes, before the tag.
pub(super) const REPOSITORY: &str = "localhost/apvm-build";

/// How the tag of a base ends.
pub(super) const BASE_TAG: &str = "-base";

/// `alpine:3.23`, the index of all platforms; read from Docker Hub on
/// 2026-12-27.
const ALPINE: &str = "docker.io/library/alpine@\
                      sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2";

/// Makes the base, as root in [`ALPINE`].
pub(super) const BASE: &str = include_str!("recipe/base.sh");

/// Prints a PHP as a tar, as root in the official image of [`Php::digest`].
pub(super) const PHP_OUT: &str = include_str!("recipe/php-out.sh");

/// Puts that tar into the base.
pub(super) const PHP_IN: &str = include_str!("recipe/php-in.sh");

/// What the container of a step runs: it ends with its stdin, and after an
/// hour in any case.
pub(super) const HOLD: &str = "echo up; read -t 3600 -r _";

/// The line [`HOLD`] prints when it is ready.
pub(super) const READY: &str = "up";

/// What `commit` changes besides [`LABEL`]. The container's label goes, or
/// containers of the image would have it. The proxies the engine gave the
/// container are emptied: they may hold a password, and the engine sets them
/// again when it starts a container.
const CHANGES: [&str; 3] = [
    "LABEL dev.apvm.container=",
    r#"CMD ["sh"]"#,
    "ENV HTTP_PROXY= http_proxy= HTTPS_PROXY= https_proxy= NO_PROXY= no_proxy= \
     ALL_PROXY= all_proxy= FTP_PROXY= ftp_proxy=",
];

/// Options of `run` against settings of Podman (`containers.conf`) that would
/// write this machine's environment into the image, or make its files
/// read-only. Docker has no such settings.
const PODMANS: [&str; 5] = [
    "--env-host=false",
    "--unsetenv-all",
    "--env",
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    "--read-only=false",
];

/// One of apvm's images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    /// Everything but PHP.
    Base,
    /// The base with a PHP: what builds run in.
    Php(Php),
}

impl Part {
    /// Its name with its tag: `localhost/apvm-build:<hash>-php7.4`.
    pub(super) fn name(self) -> String {
        let hash = hash();
        match self {
            Self::Base => format!("{REPOSITORY}:{hash}{BASE_TAG}"),
            Self::Php(php) => format!("{REPOSITORY}:{hash}-php{php}"),
        }
    }

    /// The pinned image it is taken from.
    pub(super) fn source(self) -> String {
        match self {
            Self::Base => ALPINE.to_string(),
            Self::Php(php) => format!("docker.io/library/php@{}", php.digest()),
        }
    }
}

/// Every pinned image apvm may download.
pub(super) fn sources() -> impl Iterator<Item = String> {
    let php = Php::ALL.into_iter().map(Part::Php);
    std::iter::once(Part::Base).chain(php).map(Part::source)
}

/// Names the recipe: another apvm with the same one uses the same images, any
/// change of it makes new ones.
pub(super) fn hash() -> String {
    let sources: Vec<String> = sources().collect();
    let scripts = [BASE, PHP_OUT, PHP_IN];
    let sources = sources.iter().map(String::as_str);
    hash_of(scripts.into_iter().chain(CHANGES).chain(sources))
}

/// The first 12 hexadecimal digits of SHA-256 over texts, each with its
/// length, so that nothing can move from one to the next unseen.
///
/// # Arguments
///
/// * `texts` - The texts
fn hash_of<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut sha256 = Sha256::new();
    for text in texts {
        sha256.update((text.len() as u64).to_le_bytes());
        sha256.update(text);
    }
    let start = sha256.finalize();
    start[..6]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The arguments of `run` for the container of a step, after those of
/// [`Held::start`](crate::held::Held::start).
///
/// # Arguments
///
/// * `engine` - The engine
/// * `image` - The image it starts from
pub(super) fn run(engine: Kind, image: &str) -> Vec<String> {
    let podmans: &[&str] = match engine {
        Kind::Docker => &[],
        Kind::Podman => &PODMANS,
    };
    // Whatever the engine's settings say, the scripts need root
    let options = ["--user", "0:0"].iter().chain(podmans);
    let command = [image, "sh", "-c", HOLD];
    options.chain(&command).map(ToString::to_string).collect()
}

/// The arguments that make an image of a container.
///
/// # Arguments
///
/// * `engine` - The engine
/// * `container` - The container's name
/// * `part` - The image it becomes
pub(super) fn commit(engine: Kind, container: &str, part: Part) -> Vec<String> {
    let mut args = vec!["commit".to_string()];
    if engine == Kind::Podman {
        // Else it tells its progress, and stops half-way when nobody is left
        // to read that. Docker has no such option, nor needs it
        args.push("-q".to_string());
    }
    let label = format!("LABEL {LABEL}={}", hash());
    for change in std::iter::once(label.as_str()).chain(CHANGES) {
        args.extend(["--change".to_string(), change.to_string()]);
    }
    args.extend([container.to_string(), part.name()]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_tells_the_recipe_and_the_php() {
        let hash = hash();
        assert_eq!(hash.len(), 12);
        assert!(hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(
            Part::Base.name(),
            format!("localhost/apvm-build:{hash}-base")
        );
        assert_eq!(
            Part::Php(Php::V8_4).name(),
            format!("localhost/apvm-build:{hash}-php8.4")
        );
    }

    #[test]
    fn every_text_changes_the_hash_and_so_does_its_place() {
        let hash = hash_of(["one", "two", "three"]);
        // `printf` of the lengths and texts through `sha256sum`
        assert_eq!(hash, "007bafab12e3");
        for other in [
            &["One", "two", "three"][..],
            &["one", "tw", "three"],
            &["one", "two", "three "],
            &["onet", "wo", "three"],
            &["two", "one", "three"],
            &["one", "two"],
            &["one", "two", "three", ""],
        ] {
            assert_ne!(hash_of(other.iter().copied()), hash, "{other:?}");
        }
    }

    #[test]
    fn everything_that_makes_an_image_is_in_the_hash() {
        let sources: Vec<String> = sources().collect();
        let mut texts = vec![BASE, PHP_OUT, PHP_IN];
        texts.extend(CHANGES);
        texts.extend(sources.iter().map(String::as_str));
        assert_eq!(texts.len(), 3 + 3 + 1 + Php::ALL.len());
        assert_eq!(hash_of(texts), hash());
    }

    #[test]
    fn everything_from_the_network_is_pinned() {
        for source in sources() {
            let (name, digest) = source.split_once("@sha256:").expect("a digest");
            assert!(["docker.io/library/alpine", "docker.io/library/php"].contains(&name));
            assert_eq!(digest.len(), 64, "{source}");
            assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()), "{source}");
        }
        // Composer: over HTTPS, and nothing of it is used before the check
        let download = BASE.find("https://getcomposer.org/download/").expect("it");
        let check = BASE.find("sha256sum -c -").expect("its check");
        let used = BASE.find("chmod 755").expect("its use");
        assert!(download < check && check < used);
        for script in [BASE, PHP_OUT, PHP_IN] {
            assert!(!script.contains("http://"));
        }
    }

    #[test]
    fn a_script_stops_at_its_first_failure_and_has_unix_lines() {
        for script in [BASE, PHP_OUT, PHP_IN] {
            assert!(!script.contains('\r'), "see .gitattributes");
            let first = script.lines().find(|line| !line.starts_with('#'));
            assert_eq!(first, Some("set -eu"));
        }
    }

    #[test]
    fn a_step_runs_as_root_and_without_podmans_settings() {
        let hold = ["img", "sh", "-c", "echo up; read -t 3600 -r _"];
        assert_eq!(
            run(Kind::Docker, "img"),
            [&["--user", "0:0"][..], &hold].concat()
        );
        let podman = [
            "--user",
            "0:0",
            "--env-host=false",
            "--unsetenv-all",
            "--env",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "--read-only=false",
        ];
        assert_eq!(run(Kind::Podman, "img"), [&podman[..], &hold].concat());
    }

    #[test]
    fn an_image_has_apvms_label_and_no_proxy() {
        let label = format!("LABEL dev.apvm.image={}", hash());
        let proxies = "ENV HTTP_PROXY= http_proxy= HTTPS_PROXY= https_proxy= NO_PROXY= no_proxy= ALL_PROXY= all_proxy= FTP_PROXY= ftp_proxy=";
        let expected = [
            "commit",
            "--change",
            &label,
            "--change",
            "LABEL dev.apvm.container=",
            "--change",
            r#"CMD ["sh"]"#,
            "--change",
            proxies,
            "apvm-image-1-00000000",
            &Part::Base.name(),
        ];
        let name = "apvm-image-1-00000000";
        assert_eq!(commit(Kind::Docker, name, Part::Base), expected);
        let podmans = commit(Kind::Podman, name, Part::Base);
        assert_eq!(podmans[..2], ["commit", "-q"]);
        assert_eq!(podmans[2..], expected[1..]);
    }
}
