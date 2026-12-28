//! Samples of `config`, and the search for a token in what it prints.

use std::fs;

use crate::common::{stderr, stdout};
use crate::proof::{Row, Sample, runs, sample};
use crate::scene::{Scene, Stderr};

/// The one token of this file, with nothing in it that a document says
/// otherwise. Only its mask, `ghp_***...1234`, may be shown.
const TOKEN: &str = "ghp_FAKEFAKEFAKEFAKE1234";

/// The commands of this file.
pub const ROWS: &[Row] = &[
    runs(
        "config",
        &[
            sample(all_set, &[]),
            Sample {
                case: "no-file",
                ..sample(Scene::bare, &[])
            },
        ],
    ),
    runs(
        "config get",
        &[
            sample(all_set, &["token"]),
            Sample {
                case: "not-set",
                ..sample(Scene::bare, &["token"])
            },
        ],
    ),
    runs(
        "config set",
        &[
            sample(Scene::bare, &["token", TOKEN]),
            Sample {
                case: "boolean",
                ..sample(Scene::bare, &["cache", "off"])
            },
            Sample {
                case: "container-engine",
                ..sample(Scene::bare, &["container-engine", "Podman"])
            },
            Sample {
                case: "unknown-prefix",
                ..sample(Scene::bare, &["token", "FAKEFAKEFAKEFAKE1234"])
            },
            Sample {
                case: "refused-key",
                exit: 1,
                ..sample(Scene::bare, &[TOKEN, "token"])
            },
            Sample {
                case: "refused-value",
                exit: 1,
                ..sample(Scene::bare, &["cache", TOKEN])
            },
        ],
    ),
    runs(
        "config unset",
        &[
            sample(token_set, &["token"]),
            Sample {
                case: "not-the-last",
                ..sample(all_set, &["token"])
            },
            Sample {
                case: "not-set",
                ..sample(Scene::bare, &["cache"])
            },
        ],
    ),
    runs("config path", &[sample(all_set, &[])]),
];

/// A home whose config file holds `config`.
fn with_config(config: &str) -> Option<Scene> {
    let scene = Scene::bare()?;
    let file = scene.sandbox().config_file();
    fs::create_dir_all(file.parent().expect("parent")).expect("apvm home");
    fs::write(file, config).expect("config file");
    Some(scene)
}

/// A home where every setting is set.
fn all_set() -> Option<Scene> {
    with_config(&format!(
        r#"{{"github_token": "{TOKEN}", "cache_dir": "/srv/apvm", "cache_enabled": false,
            "container": true, "container_engine": "docker"}}"#
    ))
}

/// A home where only the token is set.
fn token_set() -> Option<Scene> {
    with_config(&format!(r#"{{"github_token": "{TOKEN}"}}"#))
}

/// The prefixes a mask shows.
const PREFIXES: [&str; 6] = ["github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

/// Whether `text` holds a part of `token` no mask shows: five of its
/// characters in a row after the prefix (all of them in a shorter one), in
/// any case.
fn leaks(text: &str, token: &str) -> bool {
    let secret = PREFIXES
        .iter()
        .find_map(|prefix| token.strip_prefix(prefix))
        .unwrap_or(token)
        .to_lowercase();
    let secret: Vec<char> = secret.trim().chars().collect();
    let text = text.to_lowercase();
    let length = secret.len().clamp(1, 5);
    secret
        .windows(length)
        .any(|part| text.contains(&part.iter().collect::<String>()))
}

#[test]
fn a_leak_is_found_and_a_mask_is_none() {
    assert!(!leaks("ghp_***...1234", "ghp_FAKEFAKE1234"));
    for text in ["ghp_FAKEFAKE1234", "...e1234", "FAKEF", "fakef"] {
        assert!(leaks(text, "ghp_FAKEFAKE1234"), "{text}");
    }
    assert!(leaks("a zq7.", "zq7"));
}

#[test]
fn a_stored_token_is_in_no_output() {
    for token in [
        TOKEN,
        "github_pat_FAKEFAKEFAKEFAKE1234",
        "ghp_zq7",
        "zq7",
        "zq7xwvj89",
        "FAKEFAKEFAKEFAKE1234",
        // Only a file edited by hand has these.
        "ghp_FAKEFAKEFAKE\u{e9}\u{20ac}",
        "FAKEFAKEFAKE\u{1b}[31m",
        "FAKEF AKEFAKE\n",
    ] {
        let config = serde_json::json!({"github_token": token, "cache_enabled": false});
        for args in [
            &["config", "--json"][..],
            &["config", "--json", "get", "token"],
            &["config", "--json", "set", "token", token],
            &["config", "--json", "set", "cache", "true"],
            &["config", "--json", "unset", "cache"],
            &["config", "--json", "unset", "token"],
            &["config", "--json", "path"],
        ] {
            let scene = with_config(&config.to_string()).expect("scene");
            let out = scene.run("config", args, Stderr::Open);
            let refused = args.contains(&token) && token.contains(['\u{e9}', '\u{1b}']);
            assert_eq!(out.status.success(), !refused, "{token:?}, {args:?}");
            let output = format!("{}{}", stdout(&out), stderr(&out));
            assert!(!leaks(&output, token), "{token:?}, {args:?}:\n{output}");
        }
    }
}

#[test]
fn nothing_typed_or_in_a_corrupt_file_is_on_stdout_and_stderr_is_the_texts() {
    let wrong_type = format!(r#"{{"cache_enabled": "{TOKEN}"}}"#);
    let cut = format!(r#"{{"github_token": "{TOKEN}"#);
    let bad_token = format!("{TOKEN}\u{e9}");
    for (config, args) in [
        ("{}", &["config", "set", TOKEN, "token"][..]),
        ("{}", &["config", "get", TOKEN]),
        ("{}", &["config", "unset", TOKEN]),
        ("{}", &["config", "set", "cache", TOKEN]),
        ("{}", &["config", "set", "container-engine", TOKEN]),
        ("{}", &["config", "set", "token", &bad_token]),
        ("{}", &["config", "set", "Token", TOKEN]),
        ("{}", &["config", "get", "token", TOKEN]),
        ("{}", &["config", TOKEN]),
        (&wrong_type, &["config"]),
        (&wrong_type, &["config", "set", "token", TOKEN]),
        (&cut, &["config", "get", "token"]),
        (&cut, &["config", "unset", "token"]),
    ] {
        let run = |args: &[&str]| {
            let scene = with_config(config).expect("scene");
            let out = scene.run("config", args, Stderr::Open);
            let errors = scene.named(&stderr(&out));
            (out, errors)
        };
        let (text, text_errors) = run(args);
        let json_args = [&["--json"], args].concat();
        let (json, json_errors) = run(&json_args);
        assert!(!json.status.success(), "{args:?}");
        assert_eq!(json.status.code(), text.status.code(), "{args:?}");
        assert_eq!(json_errors, text_errors, "{args:?}");
        let document = crate::lab::json(&json);
        assert_eq!(document["error"]["code"], "invalid_input", "{args:?}");
        let output = stdout(&json);
        assert!(!leaks(&output, TOKEN), "{args:?}:\n{output}");
    }
}
