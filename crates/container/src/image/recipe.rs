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

/// The label with the number of steps in an image's history
/// ([`Part::history`]). What somebody makes of the image has this label too,
/// and a step more.
pub(super) const HISTORY: &str = "dev.apvm.history";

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

/// Prints a PHP as a tar, as root in the official image of [`Php::digest`], and
/// its size for [`size_in`].
pub(super) const PHP_OUT: &str = include_str!("recipe/php-out.sh");

/// Puts that tar into the base. Its argument is the tar's size.
pub(super) const PHP_IN: &str = include_str!("recipe/php-in.sh");

/// The last line each script prints, on stderr. An exit status of 0 alone does
/// not tell that it ran to its end ([`CUT_OFF`](crate::engine::CUT_OFF)).
pub(super) const DONE: &str = "apvm: done";

/// The size of the tar that [`PHP_OUT`] made.
///
/// # Arguments
///
/// * `said` - What the script said on stderr
pub(super) fn size_in(said: &str) -> Option<u64> {
    let size = |line: &str| {
        let size = line.trim().strip_prefix("apvm: ")?.strip_suffix(" bytes")?;
        size.parse().ok()
    };
    said.lines().rev().find_map(size)
}

/// What the container of a step runs: it ends with its stdin, and after an
/// hour in any case.
pub(super) const HOLD: &str = "echo up; read -t 3600 -r _";

/// The line [`HOLD`] prints when it is ready.
pub(super) const READY: &str = "up";

/// What `commit` changes besides [`LABEL`] and [`HISTORY`]. The container's label goes, or
/// containers of the image would have it.
const CHANGES: [&str; 2] = ["LABEL dev.apvm.container=", r#"CMD ["sh"]"#];

/// The variables with proxies that engines give their containers. They may
/// hold a password, and what a container was started with stays in its image:
/// Docker's older store (`overlay2`) keeps it even where `commit` changes it.
/// So a container that becomes an image is started with empty ones; the engine
/// sets them again when it starts a container of the image.
pub(super) const PROXIES: [&str; 10] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
    "ALL_PROXY",
    "all_proxy",
    "FTP_PROXY",
    "ftp_proxy",
];

/// [`Proxy::passed_as`] for each of [`PROXIES`].
const PASSED_AS: [&str; 10] = [
    "APVM_PROXY_0",
    "APVM_PROXY_1",
    "APVM_PROXY_2",
    "APVM_PROXY_3",
    "APVM_PROXY_4",
    "APVM_PROXY_5",
    "APVM_PROXY_6",
    "APVM_PROXY_7",
    "APVM_PROXY_8",
    "APVM_PROXY_9",
];

/// Options of `run` against settings of Podman (`containers.conf`) that would
/// write this machine's environment into the image, or make its files
/// read-only. Docker has no such settings. A remote Podman gets those it knows
/// ([`Engine::run`](crate::Engine::run)).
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

    /// The number of steps in its history: the two of [`ALPINE`], and one for
    /// each commit.
    const fn history(self) -> u8 {
        match self {
            Self::Base => 3,
            Self::Php(_) => 4,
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
pub(crate) fn sources() -> impl Iterator<Item = String> {
    let php = Php::ALL.into_iter().map(Part::Php);
    std::iter::once(Part::Base).chain(php).map(Part::source)
}

/// Names the recipe: another apvm with the same one uses the same images, any
/// change of it makes new ones.
pub(crate) fn hash() -> String {
    let sources: Vec<String> = sources().collect();
    let histories = [Part::Base, Part::Php(Php::ALL[0])].map(history_label);
    let scripts = [BASE, PHP_OUT, PHP_IN];
    let made = sources.iter().chain(&histories).map(String::as_str);
    hash_of(scripts.into_iter().chain(CHANGES).chain(made))
}

/// The change that gives an image its label [`HISTORY`].
fn history_label(part: Part) -> String {
    format!("LABEL {HISTORY}={}", part.history())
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
/// * `proxies` - Whether it gets the engine's proxies; not if it becomes an
///   image ([`PROXIES`])
pub(super) fn run(engine: Kind, image: &str, proxies: bool) -> Vec<String> {
    let podmans: &[&str] = match engine {
        Kind::Docker => &[],
        Kind::Podman => &PODMANS,
    };
    // Whatever the engine's settings say, the scripts need root
    let mut args: Vec<String> = ["--user", "0:0"].map(String::from).into();
    args.extend(podmans.iter().map(ToString::to_string));
    if !proxies {
        let empty = |name| ["--env".to_string(), format!("{name}=")];
        args.extend(PROXIES.into_iter().flat_map(empty));
    }
    args.extend([image, "sh", "-c", HOLD].map(String::from));
    args
}

/// A proxy the engine gives its containers.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Proxy {
    /// Its variable: one of [`PROXIES`].
    name: &'static str,
    /// The variable that carries it into the container. Not `name`, as the
    /// engine's program would use that itself; and not told apart by case,
    /// which Windows does not do.
    pub(super) passed_as: &'static str,
    /// Its value, which may have a password in it.
    pub(super) value: String,
}

/// The proxies in an environment.
///
/// # Arguments
///
/// * `env` - The environment, as `env` prints it
pub(super) fn proxies_in(env: &str) -> Vec<Proxy> {
    let value = |name: &str| {
        let mut values = env.lines().filter_map(|line| {
            line.strip_prefix(name)
                .and_then(|rest| rest.strip_prefix('='))
        });
        values.next().filter(|value| !value.is_empty())
    };
    let set = PROXIES.into_iter().zip(PASSED_AS);
    set.filter_map(|(name, passed_as)| {
        let value = value(name)?.to_string();
        Some(Proxy {
            name,
            passed_as,
            value,
        })
    })
    .collect()
}

/// A script that first takes the proxies from the variables that carry them.
///
/// # Arguments
///
/// * `script` - The script
/// * `proxies` - The proxies; their values are not in the result
pub(super) fn with_proxies(script: &str, proxies: &[Proxy]) -> String {
    let take = |proxy: &Proxy| format!("export {}=\"${}\"\n", proxy.name, proxy.passed_as);
    proxies.iter().map(take).collect::<String>() + script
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
    let labels = [format!("LABEL {LABEL}={}", hash()), history_label(part)];
    for change in labels.iter().map(String::as_str).chain(CHANGES) {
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
        texts.extend(["LABEL dev.apvm.history=3", "LABEL dev.apvm.history=4"]);
        assert_eq!(texts.len(), 3 + 2 + 1 + Php::ALL.len() + 2);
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
            let mut lines = script.lines().filter(|line| !line.starts_with('#'));
            assert_eq!(lines.next(), Some("set -eu"));
            assert_eq!(lines.next(), Some("umask 022"));
            // Only the last word tells that it came to its end
            assert_eq!(lines.next_back(), Some(&*format!("echo '{DONE}' >&2")));
            assert_eq!(script.matches(DONE).count(), 1);
        }
    }

    #[test]
    fn the_size_of_the_tar_is_the_last_one_said() {
        let said = "apvm: 1 bytes\nOK: 9 MiB\napvm: 25600000 bytes\napvm: done\n";
        assert_eq!(size_in(said), Some(25_600_000));
        for none in [
            "",
            "apvm: done",
            "apvm: bytes",
            "apvm: -1 bytes",
            "12 bytes",
        ] {
            assert_eq!(size_in(none), None, "{none}");
        }
    }

    /// The script itself, with a folder of this machine in the place of `/opt`:
    /// what is not whole is not unpacked, and ends as a script that was cut off,
    /// without its last word.
    #[cfg(unix)]
    #[test]
    fn a_php_whose_end_is_missing_does_not_go_in() {
        use std::io::{Seek, Write};
        let opt = tempfile::tempdir().expect("a folder");
        let script = PHP_IN.replace("/opt", &opt.path().display().to_string());
        let mut tar = tempfile::tempfile().expect("a file");
        tar.write_all(&[0; 1024]).expect("written");
        tar.rewind().expect("its start");
        let done = std::process::Command::new("sh")
            .args(["-c", &script, "sh", "1025"])
            .stdin(tar)
            .output()
            .expect("a shell");
        assert!(done.status.success(), "{done:?}");
        assert_eq!((done.stdout, done.stderr), (Vec::new(), Vec::new()));
        // Checked before anything is unpacked, and nothing of it stays
        let [checked, unpacked, removed] =
            ["-eq \"$1\"", "tar -C", "rm /opt/php.tar"].map(|part| PHP_IN.find(part).expect("it"));
        assert!(checked < unpacked && unpacked < removed);
    }

    #[test]
    fn a_step_runs_as_root_and_without_podmans_settings() {
        let hold = ["img", "sh", "-c", "echo up; read -t 3600 -r _"];
        assert_eq!(
            run(Kind::Docker, "img", true),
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
        assert_eq!(
            run(Kind::Podman, "img", true),
            [&podman[..], &hold].concat()
        );
    }

    #[test]
    fn what_becomes_an_image_is_started_with_empty_proxies() {
        for engine in Kind::ALL {
            let with = run(engine, "img", true);
            let without = run(engine, "img", false);
            let options = with.len() - 4;
            assert_eq!(without[..options], with[..options]);
            let empty = "--env HTTP_PROXY= --env http_proxy= --env HTTPS_PROXY= --env https_proxy= --env NO_PROXY= --env no_proxy= --env ALL_PROXY= --env all_proxy= --env FTP_PROXY= --env ftp_proxy=";
            let end = without.len() - 4;
            assert_eq!(without[options..end].join(" "), empty);
            assert_eq!(without[end..], with[options..]);
        }
    }

    #[test]
    fn the_proxies_of_an_environment_are_taken_without_their_values_in_the_script() {
        let env = "PATH=/bin\nhttp_proxy=http://qa:fake@example.test:1\nHTTP_PROXY=\nMY_no_proxy=x\nno_proxy_=y\nNO_PROXY=a=b,c\n";
        let proxies = proxies_in(env);
        let found: Vec<_> = proxies
            .iter()
            .map(|proxy| (proxy.name, proxy.passed_as, proxy.value.as_str()))
            .collect();
        let expected = [
            (
                "http_proxy",
                "APVM_PROXY_1",
                "http://qa:fake@example.test:1",
            ),
            ("NO_PROXY", "APVM_PROXY_4", "a=b,c"),
        ];
        assert_eq!(found, expected);
        assert_eq!(
            with_proxies("run", &proxies),
            "export http_proxy=\"$APVM_PROXY_1\"\nexport NO_PROXY=\"$APVM_PROXY_4\"\nrun"
        );
        assert_eq!(proxies_in(""), []);
        assert_eq!(with_proxies("run", &[]), "run");
        // Each has a carrier of its own
        let carriers: std::collections::HashSet<_> = PASSED_AS.into();
        assert_eq!(carriers.len(), PROXIES.len());
    }

    #[test]
    fn an_image_has_apvms_labels() {
        let label = format!("LABEL dev.apvm.image={}", hash());
        let expected = [
            "commit",
            "--change",
            &label,
            "--change",
            "LABEL dev.apvm.history=3",
            "--change",
            "LABEL dev.apvm.container=",
            "--change",
            r#"CMD ["sh"]"#,
            "apvm-image-1-00000000",
            &Part::Base.name(),
        ];
        let name = "apvm-image-1-00000000";
        assert_eq!(commit(Kind::Docker, name, Part::Base), expected);
        let podmans = commit(Kind::Podman, name, Part::Base);
        assert_eq!(podmans[..2], ["commit", "-q"]);
        assert_eq!(podmans[2..], expected[1..]);
        let php = commit(Kind::Docker, name, Part::Php(Php::V8_4));
        assert!(php.contains(&"LABEL dev.apvm.history=4".to_string()));
    }
}
