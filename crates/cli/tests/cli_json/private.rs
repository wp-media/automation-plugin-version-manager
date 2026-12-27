//! What no sample file may hold: GitHub tokens, license keys, and paths of the
//! machine it was written on.

use std::path::Path;

/// How GitHub's tokens start.
const PREFIXES: [&str; 6] = ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];

/// The key of every license the samples store.
pub const LICENSE_KEY: &str = "fakekey1";

/// Why the document `text`, already named ([`crate::scene::Scene::named`]),
/// may not be a sample, if so. Never quotes a token.
pub fn problem(text: &str) -> Option<String> {
    if without_tokens(text) != text {
        return Some(
            "its document holds a GitHub token (hidden here): print it masked, as `mask_token` \
             does (`src/commands/config.rs`)"
                .into(),
        );
    }
    if text.to_ascii_lowercase().contains(LICENSE_KEY) {
        return Some("its document holds a license key: print the license's name".into());
    }
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let repository = std::fs::canonicalize(repository).expect("the repository");
    let home = std::env::var("HOME").unwrap_or_default();
    path_problem(text, &[&repository.display().to_string(), &home])
}

/// Why `text` may not be a sample: it holds one of `paths` (an empty one and
/// `/` do not count).
fn path_problem(text: &str, paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .filter(|path| path.len() > 1)
        .find(|path| text.contains(**path))
        .map(|path| {
            format!(
                "its document holds a path of this machine, {path}: use a path of the scene, or \
                 name it in `Scene::names` (tests/cli_json/scene.rs)"
            )
        })
}

/// `text` with what follows the prefix of each GitHub token as `<TOKEN>`,
/// in any case (a refusal may repeat a value in lower case).
pub fn without_tokens(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut shown = String::new();
    let mut at = 0;
    while let Some(secret) = PREFIXES
        .iter()
        .filter_map(|prefix| Some(at + lower[at..].find(prefix)? + prefix.len()))
        .min()
    {
        shown.push_str(&text[at..secret]);
        at = secret + secret_len(&lower[secret..]);
        if at > secret {
            shown.push_str("<TOKEN>");
        }
    }
    shown + &text[at..]
}

/// How long the secret is that `text`, what follows a token's prefix in
/// lower case, starts with; 0 when it is none: nothing, the `xxxx` of apvm's
/// own instructions, or what `mask_token` prints (`***`, then `...` and at
/// most four characters).
fn secret_len(text: &str) -> usize {
    let masked = text.strip_prefix("***");
    let rest = masked.map_or(text, |rest| rest.strip_prefix("...").unwrap_or(rest));
    let is_other = |c: char| !c.is_ascii_alphanumeric() && c != '_';
    let secret = &rest[..rest.find(is_other).unwrap_or(rest.len())];
    let harmless = if masked.is_some() {
        secret.len() <= 4
    } else {
        secret.bytes().all(|byte| byte == b'x')
    };
    if harmless {
        0
    } else {
        text.len() - rest.len() + secret.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_refused_and_never_quoted() {
        for (text, shown) in [
            ("\"ghp_SECRET12\"", "\"ghp_<TOKEN>\""),
            ("bad value 'ghp_secret'", "bad value 'ghp_<TOKEN>'"),
            ("a\\nGITHUB_PAT_1A_secret, b", "a\\nGITHUB_PAT_<TOKEN>, b"),
            ("gho_secret ghs_secret", "gho_<TOKEN> ghs_<TOKEN>"),
            ("ghp_***...secret", "ghp_<TOKEN>"),
            ("ghp_***secret \u{e9}", "ghp_<TOKEN> \u{e9}"),
        ] {
            assert_eq!(without_tokens(text), shown);
            let problem = problem(text).expect("refused");
            assert!(!problem.to_lowercase().contains("secret"), "{problem}");
        }
    }

    #[test]
    fn a_masked_token_and_a_placeholder_are_allowed() {
        for text in [
            "\"value\": \"ghp_***...mnop\",",
            "\"value\": \"github_pat_***\",",
            "\"value\": \"***...1234\",",
            "export GITHUB_TOKEN=ghp_xxxxxxxxxxxx\\n",
            "a known prefix: ghp_, gho_",
        ] {
            assert_eq!(without_tokens(text), text);
            assert_eq!(problem(text), None);
        }
    }

    #[test]
    fn a_license_key_is_refused_and_not_quoted() {
        for text in ["\"fakekey1\"", "bad 'FakeKey1'"] {
            let problem = problem(text).expect("refused").to_lowercase();
            assert!(!problem.contains(LICENSE_KEY), "{problem}");
        }
        assert_eq!(problem("\"name\": \"reseller\""), None);
    }

    #[test]
    fn a_path_of_this_machine_is_refused() {
        let paths = ["/home/me/apvm", "/home/me"];
        for text in ["\"/home/me/apvm/x\"", "\"/home/me/.apvm\""] {
            let found = path_problem(text, &paths).expect("refused");
            assert!(
                found.contains("a path of this machine, /home/me"),
                "{found}"
            );
        }
        assert_eq!(path_problem("\"<HOME>/.apvm\"", &paths), None);
        assert_eq!(path_problem("\"/srv/shop\"", &["", "/"]), None);
        let here = concat!("\"", env!("CARGO_MANIFEST_DIR"), "\"");
        assert!(problem(here).is_some());
    }
}
