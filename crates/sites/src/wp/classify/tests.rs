//! [`classify`]'s tables (plan §6.12, P9.1).

use super::*;

/// The classification of `line`, split on spaces.
///
/// # Arguments
///
/// * `line` - The arguments, space-separated
fn of(line: &str) -> WpClassification {
    let args: Vec<&str> = line.split(' ').collect();
    classify(&args)
}

/// The refusal of `args`; panics when they are not refused.
///
/// # Arguments
///
/// * `args` - The arguments
fn refusal(args: &[&str]) -> Refusal {
    match classify(args) {
        WpClassification::Refused(refusal) => refusal,
        other => panic!("{args:?} is {other:?}, not refused"),
    }
}

/// WP-CLI 2.12's global parameters (`config-spec.php`), written out here
/// so the table does not depend on the rule's own list.
const GLOBALS: [&str; 17] = [
    "allow-root",
    "blog",
    "color",
    "context",
    "debug",
    "exec",
    "http",
    "path",
    "prompt",
    "quiet",
    "require",
    "skip-packages",
    "skip-plugins",
    "skip-themes",
    "ssh",
    "url",
    "user",
];

#[test]
fn read_only_paths_at_every_depth_with_their_arguments() {
    for line in [
        // Depth 1.
        "help",
        "help plugin install",
        // Depth 2.
        "plugin list --format=json",
        "plugin get akismet --field=version",
        "plugin status",
        "plugin is-installed akismet",
        "plugin is-active akismet",
        "plugin path akismet --dir",
        "theme list",
        "theme get twentytwentyfive",
        "theme status",
        "option get siteurl",
        "option list --search=blog*",
        "option pluck my_option key",
        "core version --extra",
        "core is-installed --network",
        "core check-update",
        "core verify-checksums",
        "config get DB_NAME",
        "config list",
        "config has WP_DEBUG",
        "user list --role=administrator",
        "user get 1",
        "post list --post_type=page",
        "post get 1",
        "term list category",
        "term get category 1",
        "comment list",
        "comment get 1",
        "comment count",
        "site list",
        "db size --tables",
        "db tables",
        "transient get my_transient",
        "rewrite list",
        "role list",
        "cli version",
        "cli info",
        // Depth 3.
        "post meta get 1 _edit_lock",
        "post meta list 1",
        "cron event list",
        "cron schedule list",
        "language core list",
        "language plugin list --all",
        "language theme list",
        // Options anywhere, the allowed overrides included.
        "--format=json plugin list",
        "plugin --skip-plugins list",
        "option get siteurl --url=https://sub.example.com --user=admin --debug --quiet",
        "plugin list --skip-themes=twentytwentyfive --skip-plugins=akismet --debug=bootstrap",
    ] {
        assert_eq!(of(line), WpClassification::ReadOnly, "{line}");
    }
    // Every table entry is read-only on its own.
    for path in READ_ONLY {
        assert_eq!(classify(path), WpClassification::ReadOnly, "{path:?}");
    }
}

#[test]
fn everything_else_may_write() {
    for line in [
        "eval echo 1;",
        "eval-file /tmp/x.php",
        "option update blogname x",
        "option delete x",
        "plugin activate akismet",
        "plugin delete akismet",
        "plugin install akismet",
        "plugin uninstall akismet",
        "plugin deactivate akismet",
        "cache flush",
        "transient delete --all",
        "post create --post_title=x",
        "post meta update 1 k v",
        "cron event run --due-now",
        "db query SELECT",
        "db export",
        "core update",
        "user create bob bob@example.com",
        "cli alias list",
        "cli check-update",
        // A command path is matched as words, never as a prefix of one.
        "plugin listing",
        "options get x",
        "post meta",
        "language core install de_DE",
        // Aliases and old spellings WP-CLI rewrites are not on the list.
        "post-meta get 1 k",
        // A read-only path after another positional is another command.
        "x plugin list",
        "-- plugin list",
        // Only options, no command.
        "--info",
        "--version",
    ] {
        assert_eq!(of(line), WpClassification::MayWrite, "{line}");
    }
}

#[test]
fn search_replace_reads_only_as_a_bare_dry_run_without_files() {
    for line in [
        "search-replace http://a https://a --dry-run",
        "search-replace --dry-run http://a https://a --all-tables --format=count",
        // The last one counts.
        "search-replace a b --no-dry-run --dry-run",
        "search-replace a b --dry-run --no-log --no-export",
        "search-replace a b --dry-run --export_insert_size=10",
    ] {
        assert_eq!(of(line), WpClassification::ReadOnly, "{line}");
    }
    for line in [
        "search-replace a b",
        // `--log` and `--export` write files even in a dry run (§3.5).
        "search-replace a b --dry-run --log",
        "search-replace a b --dry-run --log=/tmp/sr.log",
        "search-replace a b --log=/tmp/sr.log --dry-run",
        "search-replace a b --dry-run --export",
        "search-replace a b --dry-run --export=/tmp/x.sql",
        // A value may turn the dry run off (`0`, empty); the last counts.
        "search-replace a b --dry-run=0",
        "search-replace a b --dry-run=",
        "search-replace a b --dry-run=1",
        "search-replace a b --dry-run --no-dry-run",
        // `--dry-run` makes no other command read-only.
        "plugin delete akismet --dry-run",
        "transient delete --all --dry-run",
        "media regenerate --dry-run",
    ] {
        assert_eq!(of(line), WpClassification::MayWrite, "{line}");
    }
}

#[test]
fn every_global_parameter_but_the_overrides_is_refused_in_every_form_and_position() {
    let value_ok = ["url", "user", "skip-plugins", "skip-themes", "debug"];
    let flag_ok = ["skip-plugins", "skip-themes", "debug", "quiet"];
    for name in GLOBALS {
        let value = if name == "url" {
            format!("--{name}=https://x.example.com")
        } else {
            format!("--{name}=x")
        };
        let forms = [
            (format!("--{name}"), flag_ok.contains(&name)),
            (format!("--no-{name}"), false),
            (value, value_ok.contains(&name)),
        ];
        for (form, allowed) in forms {
            // First, after the command, after `--`, last.
            let placements = [
                vec![form.as_str(), "option", "get", "siteurl"],
                vec!["option", form.as_str(), "get", "siteurl"],
                vec!["eval", "--", form.as_str(), "echo 1;"],
                vec!["plugin", "list", form.as_str()],
            ];
            for (at, args) in placements.iter().enumerate() {
                let classified = classify(args);
                if allowed {
                    assert!(
                        !matches!(classified, WpClassification::Refused(_)),
                        "{args:?}: {classified:?}"
                    );
                    continue;
                }
                let index = [0, 1, 2, 2][at];
                assert!(
                    matches!(
                        &classified,
                        WpClassification::Refused(Refusal::Argument { index: i, arg, .. })
                            if *i == index && *arg == form
                    ),
                    "{args:?}: {classified:?}"
                );
            }
        }
    }
}

#[test]
fn exec_and_require_are_refused_in_any_position_and_spelling() {
    for args in [
        &["--exec=system('id');", "option", "get", "siteurl"][..],
        &["option", "get", "siteurl", "--exec=system('id');"],
        &["eval", "echo 1;", "--", "--require=/tmp/x.php"],
        &["--require=/tmp/x.php"],
        &["plugin", "list", "--exec"],
        &["plugin", "list", "--exec="],
        &["plugin", "list", "--require"],
        &["plugin", "list", "--no-require"],
        &["plugin", "list", "--exec=\n"],
    ] {
        let refused = refusal(args);
        assert!(matches!(refused, Refusal::Argument { .. }), "{args:?}");
        assert!(
            refused.to_string().contains("WP-CLI global parameter"),
            "{refused}"
        );
    }
    // WP-CLI matches names exactly: these are no globals.
    for line in [
        "eval echo 1; --req=/tmp/x.php",
        "eval echo 1; --REQUIRE=/tmp/x",
    ] {
        assert_eq!(of(line), WpClassification::MayWrite, "{line}");
    }
}

#[test]
fn arguments_are_refused_with_their_index_and_value() {
    let refused = refusal(&["option", "get", "--path=/var/www/other"]);
    assert_eq!(refused.index(), Some(2));
    assert_eq!(
        refused.to_string(),
        "argument 2 '--path=/var/www/other' is a WP-CLI global parameter that apvm sets or \
         refuses; only --url=…, --user=…, --skip-plugins[=…], --skip-themes[=…], --debug[=…] \
         and --quiet are allowed"
    );
    // NUL, a bad `--url=` override.
    let nul = refusal(&["eval", "echo 1;\0"]);
    assert_eq!(nul.index(), Some(1));
    assert!(nul.to_string().contains("NUL"), "{nul}");
    let url = refusal(&["option", "get", "siteurl", "--url=ftp://x"]);
    assert_eq!(url.index(), Some(3));
    // The first refused argument is named.
    assert_eq!(refusal(&["--ssh=x", "--http=y"]).index(), Some(0));
}

#[test]
fn a_leading_alias_is_refused_and_a_later_at_sign_is_data() {
    for alias in ["@prod", "@all", "@"] {
        let refused = refusal(&[alias, "option", "get", "siteurl"]);
        assert_eq!(refused.index(), Some(0), "{alias}");
        assert!(refused.to_string().contains("alias"), "{refused}");
    }
    assert_eq!(
        of("option get admin_email @example"),
        WpClassification::ReadOnly
    );
}

#[test]
fn refused_commands_with_their_reasons() {
    let cases: [(&str, &str); 13] = [
        (
            "shell",
            "'wp shell' is interactive: apvm runs WP-CLI without a terminal",
        ),
        ("shell --basic", "'wp shell' is interactive"),
        ("db cli", "'wp db cli' is interactive"),
        ("db connect --database=x", "'wp db connect' is interactive"),
        (
            "post edit 1",
            "'wp post edit' opens an editor: apvm runs WP-CLI without a terminal",
        ),
        ("config edit", "'wp config edit' opens an editor"),
        ("post create --edit", "'--edit' opens an editor"),
        ("post create --edit=1", "'--edit' opens an editor"),
        ("server --port=8080", "'wp server' runs until it is stopped"),
        (
            "cli update --yes",
            "'wp cli update' changes WP-CLI itself, not the site",
        ),
        ("package install x/y", "'wp package' changes WP-CLI itself"),
        (
            "plugin uninstall akismet --deactivate",
            "'wp plugin uninstall … --deactivate' skips the two-phase removal (deactivate, \
             then uninstall); use 'apvm wp uninstall'",
        ),
        (
            "plugin deactivate akismet --uninstall=yes",
            "'wp plugin deactivate … --uninstall' skips the two-phase removal",
        ),
    ];
    for (line, message) in cases {
        let args: Vec<&str> = line.split(' ').collect();
        let refused = refusal(&args);
        assert!(
            refused.to_string().starts_with(message),
            "{line}: {refused}"
        );
        assert_eq!(refused.index(), None, "{line}");
    }
    // Their negated options turn nothing on: may-write, not refused.
    for line in [
        "plugin uninstall akismet --no-deactivate",
        "plugin deactivate akismet --no-uninstall",
        "post create --no-edit",
        // `--deactivate` elsewhere is another command's option.
        "plugin delete akismet --deactivate",
    ] {
        assert_eq!(of(line), WpClassification::MayWrite, "{line}");
    }
    // Help about them only reads.
    for line in ["help shell", "help post edit", "help package install"] {
        assert_eq!(of(line), WpClassification::ReadOnly, "{line}");
    }
}

#[test]
fn nothing_to_run_is_refused() {
    assert_eq!(
        classify::<&str>(&[]),
        WpClassification::Refused(Refusal::Empty)
    );
    assert_eq!(Refusal::Empty.to_string(), "no WP-CLI command was given");
}

#[test]
fn arguments_are_checked_before_the_command() {
    // A refused command with a refused argument names the argument.
    let refused = refusal(&["shell", "--require=/tmp/x.php"]);
    assert_eq!(refused.index(), Some(1));
}

#[test]
fn names_and_confirmation() {
    assert_eq!(WpClassification::ReadOnly.as_str(), "read-only");
    assert_eq!(WpClassification::MayWrite.as_str(), "may-write");
    assert_eq!(
        WpClassification::Refused(Refusal::LongRunning).as_str(),
        "refused"
    );
    assert!(WpClassification::MayWrite.needs_confirmation());
    assert!(!WpClassification::ReadOnly.needs_confirmation());
    assert!(!WpClassification::Refused(Refusal::Empty).needs_confirmation());
}

#[test]
fn an_explicit_wordpress_user_is_only_the_value_form() {
    assert!(sets_user(&["option", "get", "x", "--user=admin"]));
    assert!(sets_user(&["--user=", "option", "get", "x"]));
    for args in [
        &["option", "get", "x"][..],
        &["user", "get", "admin"],
        &["eval", "--user"],
        &["eval", "--users=x"],
        &["eval", "x--user=1"],
    ] {
        assert!(!sets_user(args), "{args:?}");
    }
}

#[test]
fn quoting_characters_are_data() {
    // Shell metacharacters reach WP-CLI as data; they classify like any
    // positional.
    for line in [
        "option get $(id)",
        "option get ;rm",
        "option get 'x'",
        "option get a\\b",
    ] {
        assert_eq!(of(line), WpClassification::ReadOnly, "{line}");
    }
    assert_eq!(
        classify(&["eval", "echo \"a'b\\c\n$(id)\";"]),
        WpClassification::MayWrite
    );
}

#[test]
fn wp_clis_top_level_aliases_are_read_as_their_commands() {
    // `sql` is `db` and `blog` is `site` (Runner::back_compat_conversions).
    for (line, message) in [
        ("sql cli", "'wp db cli' is interactive"),
        ("sql connect --database=x", "'wp db connect' is interactive"),
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        let refused = refusal(&args);
        assert!(
            refused.to_string().starts_with(message),
            "{line}: {refused}"
        );
    }
    for line in ["sql size", "sql tables", "blog list", "--quiet sql size"] {
        assert_eq!(of(line), WpClassification::ReadOnly, "{line}");
    }
    for line in ["sql query SELECT", "sql export", "blog create --slug=x"] {
        assert_eq!(of(line), WpClassification::MayWrite, "{line}");
    }
    // Only as the command: a later `sql` is an argument.
    assert_eq!(of("option get sql"), WpClassification::ReadOnly);
    assert_eq!(of("help sql cli"), WpClassification::ReadOnly);
}

#[test]
fn runs_php_is_eval_or_eval_file_as_the_command_only() {
    for line in [
        "eval echo",
        "eval-file /tmp/x.php",
        "--quiet eval echo",
        "eval --skip-plugins echo",
        "eval-file - --skip-themes",
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        assert!(runs_php(&args), "{line}");
    }
    for line in [
        "option get eval",
        "help eval",
        "evaluate x",
        "--eval",
        "plugin list",
        "eval-files x",
    ] {
        let args: Vec<&str> = line.split(' ').collect();
        assert!(!runs_php(&args), "{line}");
    }
    assert!(!runs_php::<&str>(&[]));
}

#[test]
fn arguments_too_long_for_one_remote_command_are_refused_without_quoting_them() {
    let max = allowlist::WP_CLI_ARG_MAX_BYTES;
    let longest = "a".repeat(max);
    assert_eq!(
        classify(&["option", "get", longest.as_str()]),
        WpClassification::ReadOnly
    );
    let over = format!("{longest}a");
    let refused = refusal(&["option", "get", over.as_str()]);
    assert_eq!(
        refused,
        Refusal::ArgumentTooLong {
            index: 2,
            bytes: max + 1
        }
    );
    assert_eq!(refused.index(), Some(2));
    // The message is short: the argument itself is not in it.
    assert!(refused.to_string().len() < 200, "{refused}");
    // A long argument is refused for its length even when it is also a
    // refused global parameter.
    let exec = format!("--exec={over}");
    assert!(matches!(
        refusal(&["eval", exec.as_str()]),
        Refusal::ArgumentTooLong { index: 1, .. }
    ));
    // Each argument fits, but not all of them together.
    let count = allowlist::WP_CLI_ARGS_MAX_BYTES / max;
    let mut args = vec!["option", "get"];
    args.extend(vec![longest.as_str(); count]);
    assert!(
        9 + count * max > allowlist::WP_CLI_ARGS_MAX_BYTES,
        "the case is over"
    );
    let refused = refusal(&args);
    assert!(
        matches!(refused, Refusal::TooLong { bytes } if bytes == 9 + count * max),
        "{refused}"
    );
    assert_eq!(refused.index(), None);
}
