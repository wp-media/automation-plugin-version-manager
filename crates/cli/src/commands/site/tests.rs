//! Unit tests of `apvm site`: argument parsing, the pure helpers, and
//! whole commands run against temporary inventory files through a
//! recording [`Console`].

use std::path::PathBuf;

use apvm_sites::{Group, Inventory, Owner, RunAs, Server, Site, WpUser};
use clap::{ArgAction, CommandFactory, Parser};
use tempfile::TempDir;

use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::inventory::field_table::TableRecord;
use crate::commands::remote::tests::{FakeRemote, block_on};

/// A temporary directory holding the inventory under test, and the fake
/// servers commands connect to.
struct Fixture {
    /// Keeps the directory alive.
    _dir: TempDir,
    /// `<dir>/inventory.json` (missing until written).
    path: PathBuf,
    /// What `test` and `add` reach (every server healthy unless changed).
    remote: FakeRemote,
}

impl Fixture {
    /// A fixture without an inventory file.
    fn empty() -> Self {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("inventory.json");
        Self {
            _dir: dir,
            path,
            remote: FakeRemote::healthy(),
        }
    }

    /// This fixture, its commands reaching `remote`.
    fn reaching(mut self, remote: FakeRemote) -> Self {
        self.remote = remote;
        self
    }

    /// A fixture whose file holds `inventory`.
    fn with(inventory: &Inventory) -> Self {
        let fixture = Self::empty();
        io::save(&fixture.path, inventory).expect("save");
        fixture
    }

    /// A fixture whose file holds `text` verbatim.
    fn with_text(text: &str) -> Self {
        let fixture = Self::empty();
        std::fs::write(&fixture.path, text).expect("write");
        fixture
    }

    /// The inventory in the file.
    fn load(&self) -> Inventory {
        io::load(&self.path).expect("load")
    }

    /// The site `id` in the file.
    fn site(&self, id: &str) -> Site {
        self.load().site(id).cloned().expect("the site exists")
    }

    /// The file's bytes (empty when it is missing).
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.path).unwrap_or_default()
    }

    /// Run `apvm site <args>`, answering any question with `answer`.
    fn run(&self, args: &[&str], answer: Option<bool>) -> (Result<(), Failure>, Recorder) {
        let command = parse(args);
        let mut recorder = Recorder::new();
        let result = recorder.run(answer, |console| {
            block_on(command.run(&self.path, console, &self.remote))
        });
        (result, recorder)
    }

    /// [`Fixture::run`], expecting success.
    #[track_caller]
    fn ok(&self, args: &[&str]) -> Recorder {
        let (result, recorder) = self.run(args, None);
        if let Err(failure) = result {
            panic!("`site {}` failed: {failure}", args.join(" "));
        }
        recorder
    }

    /// [`Fixture::run`], expecting a failure; the file must be unchanged.
    #[track_caller]
    fn fails(&self, args: &[&str]) -> (Failure, Recorder) {
        let before = self.bytes();
        let (result, recorder) = self.run(args, None);
        let Err(failure) = result else {
            panic!("`site {}` must fail", args.join(" "));
        };
        assert_eq!(self.bytes(), before, "a failed command wrote the file");
        (failure, recorder)
    }
}

/// Parse `apvm site <args>`.
#[track_caller]
fn parse(args: &[&str]) -> SiteArgs {
    let argv = ["apvm", "site"].iter().chain(args).copied();
    match crate::Cli::try_parse_from(argv).map(|cli| cli.command) {
        Ok(crate::Commands::Site(command)) => command,
        Ok(other) => panic!("parsed as {other:?}"),
        Err(error) => panic!("`site {}` does not parse: {error}", args.join(" ")),
    }
}

/// The clap error kind of `apvm site <args>`, when it does not parse.
fn parse_error(args: &[&str]) -> Option<clap::error::ErrorKind> {
    let argv = ["apvm", "site"].iter().chain(args).copied();
    crate::Cli::try_parse_from(argv)
        .err()
        .map(|error| error.kind())
}

/// Servers `eu-1` (sites `shop` and `blog`) and `us-1` (site `api`);
/// group `qa` lists `shop` and `api`, group `empty` lists none.
fn sample() -> Inventory {
    let mut inventory = Inventory::new();
    for (id, host) in [("eu-1", "203.0.113.10"), ("us-1", "198.51.100.7")] {
        inventory
            .add_server(Server::new(id, host))
            .expect("valid server");
    }
    for (id, server) in [("shop", "eu-1"), ("blog", "eu-1"), ("api", "us-1")] {
        inventory
            .add_site(Site::new(id, server, format!("/var/www/{id}")))
            .expect("valid site");
    }
    inventory
        .add_group(Group::new("qa", vec!["shop".into(), "api".into()]))
        .expect("valid group");
    inventory
        .add_group(Group::new("empty", Vec::new()))
        .expect("valid group");
    inventory
}

/// The problem locations of a refused input.
fn locations(failure: &Failure) -> Vec<String> {
    match failure {
        Failure::Sites(error) | Failure::Remedied { error, .. } => error
            .problems()
            .iter()
            .map(|problem| problem.location.clone())
            .collect(),
        other => panic!("not a library error: {other:?}"),
    }
}

/// `ids` as owned strings.
fn owned(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

/// A newer, read-only inventory with site `s` on server `a`.
const NEWER: &str = r#"{"version": 9, "servers": [{"id": "a", "host": "h"}],
    "sites": [{"id": "s", "server": "a", "path": "/var/www/s"}]}"#;

// ── parsing ──────────────────────────────────────────────────────────────

#[test]
fn add_needs_a_server_and_a_path() {
    for args in [
        &["add", "x", "--path", "/p"][..],
        &["add", "x", "--server", "eu-1"],
    ] {
        assert_eq!(
            parse_error(args),
            Some(clap::error::ErrorKind::MissingRequiredArgument),
            "{args:?}"
        );
    }
}

#[test]
fn edit_needs_at_least_one_change() {
    assert_eq!(
        parse_error(&["edit", "shop"]),
        Some(clap::error::ErrorKind::MissingRequiredArgument)
    );
    for change in [
        &["--path", "/p"][..],
        &["--allow-root"],
        &["--group", "qa"],
        &["--unset", "notes"],
        &["--ownership", "off"],
    ] {
        let mut args = vec!["edit", "shop"];
        args.extend(change);
        assert_eq!(parse_error(&args), None, "{args:?}");
    }
}

#[test]
fn unset_accepts_optional_fields_only() {
    let action = parse(&["edit", "s", "--unset", "url,run-as", "--unset", "timeout"]).action;
    let SiteAction::Edit(args) = action else {
        panic!("an edit");
    };
    assert_eq!(args.unset, [Field::Url, Field::RunAs, Field::Timeout]);
    for refused in ["server", "path", "id", "group", "nope"] {
        assert_eq!(
            parse_error(&["edit", "s", "--unset", refused]),
            Some(clap::error::ErrorKind::InvalidValue),
            "{refused}"
        );
    }
}

#[test]
fn malformed_values_are_argument_errors() {
    use clap::error::ErrorKind;
    let base = ["add", "x", "--server", "eu-1", "--path", "/p"];
    for (extra, kind) in [
        (&["--timeout", "soon"][..], ErrorKind::ValueValidation),
        (&["--timeout", "-1"], ErrorKind::UnknownArgument),
        (&["--timeout", "4294967296"], ErrorKind::ValueValidation),
        (&["--ownership", "root"], ErrorKind::InvalidValue),
        (&["--ownership", "Mirror"], ErrorKind::InvalidValue),
        (&["--allow-root=no"], ErrorKind::TooManyValues),
    ] {
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        assert_eq!(parse_error(&args), Some(kind), "{args:?}");
    }
}

#[test]
fn every_command_but_unlock_takes_json() {
    for args in [
        &["add", "a", "--server", "s", "--path", "/p"][..],
        &["edit", "a", "--name", "n"],
        &["list"],
        &["show", "a"],
        &["remove", "a"],
        &["test", "a"],
    ] {
        assert!(!parse(args).json(), "{args:?}");
        assert!(parse(&[args, &["--json"]].concat()).json(), "{args:?}");
    }
    // It has no document of its own yet: `--json` must not reach it.
    assert!(!parse(&["unlock", "a", "--json"]).json());
    // It is not one of the changes `edit` needs.
    assert_eq!(
        parse_error(&["edit", "a", "--json"]),
        Some(clap::error::ErrorKind::MissingRequiredArgument)
    );
}

#[test]
fn group_flags_take_repeats_and_comma_lists() {
    let action = parse(&[
        "add", "x", "--server", "s", "--path", "/p", "--group", "a,b", "--group", "c",
    ])
    .action;
    let SiteAction::Add(args) = action else {
        panic!("an add");
    };
    assert_eq!(args.groups, ["a", "b", "c"]);
    let SiteAction::List(args) = parse(&["list", "--server", "a,b", "--group", "qa"]).action else {
        panic!("a list");
    };
    assert_eq!((args.servers.len(), args.groups.len()), (2, 1));
}

// ── pure helpers ─────────────────────────────────────────────────────────

#[test]
fn every_flag_of_add_lands_in_the_site_record() {
    let action = parse(&[
        "add",
        "shop",
        "--server",
        "eu-1",
        "--path",
        "/var/www/shop",
        "--url",
        "https://shop.example.com",
        "--wp-cli",
        "/usr/bin/php8.3 -q /opt/wp-cli.phar",
        "--run-as",
        "deploy",
        "--owner",
        "ftp:www-data",
        "--ownership",
        "mirror-root",
        "--plugins-dir",
        "/var/www/shop/app/plugins",
        "--allow-root",
        "--tmp-dir",
        "/var/tmp",
        "--timeout",
        "600",
        "--wp-user",
        "ops@example.com",
        "--name",
        "Shop",
        "--notes",
        "n",
    ])
    .action;
    let SiteAction::Add(args) = action else {
        panic!("an add");
    };
    let expected = Site {
        name: Some("Shop".into()),
        url: Some("https://shop.example.com".into()),
        wp_cli: Some(owned(&["/usr/bin/php8.3", "-q", "/opt/wp-cli.phar"])),
        run_as: Some(RunAs::User("deploy".into())),
        owner: Some(Owner::Explicit {
            user: "ftp".into(),
            group: Some("www-data".into()),
        }),
        ownership: Some(OwnershipPolicy::MirrorRoot),
        plugins_dir: Some("/var/www/shop/app/plugins".into()),
        allow_root: Some(true),
        remote_tmp_dir: Some("/var/tmp".into()),
        command_timeout_secs: Some(600),
        wp_user: Some(WpUser::Named("ops@example.com".into())),
        notes: Some("n".into()),
        ..Site::new("shop", "eu-1", "/var/www/shop")
    };
    assert_eq!(args.to_site(), expected);
}

#[test]
fn flags_not_passed_leave_the_record_sparse() {
    let SiteAction::Add(args) = parse(&["add", "s", "--server", "e", "--path", "/p"]).action else {
        panic!("an add");
    };
    assert_eq!(args.to_site(), Site::new("s", "e", "/p"));
}

/// A site whose every field the library refuses.
fn refused_site() -> Site {
    Site {
        id: "Bad Id".into(),
        name: Some(String::new()),
        server: "nope".into(),
        path: "relative".into(),
        url: Some("ftp://x".into()),
        wp_cli: Some(Vec::new()),
        run_as: Some(RunAs::User("-x".into())),
        owner: Some(Owner::from("auto:g")),
        ownership: None,
        plugins_dir: Some("rel".into()),
        allow_root: None,
        remote_tmp_dir: Some("/tmp/a b".into()),
        command_timeout_secs: Some(0),
        // WordPress trims names on lookup, so the library refuses the space.
        wp_user: Some(WpUser::Named(" admin".into())),
        notes: Some(String::new()),
    }
}

#[test]
fn the_flag_map_names_every_location_a_refused_site_can_have() {
    let mut inventory = Inventory::new();
    inventory
        .add_server(Server::new("eu-1", "h"))
        .expect("valid server");
    let error = inventory.add_site(refused_site()).expect_err("refused");
    let mut named = locations(&name_flags(error, &fields::flag_map()));
    named.sort();
    assert_eq!(
        named,
        [
            "--name",
            "--notes",
            "--owner",
            "--path",
            "--plugins-dir",
            "--run-as",
            "--server",
            "--timeout",
            "--tmp-dir",
            "--url",
            "--wp-cli",
            "--wp-user",
            "<ID>",
        ]
    );
}

#[test]
fn removal_messages_name_the_groups() {
    let mut inventory = sample();
    let lone = inventory.clone().remove_site("blog").expect("removable");
    assert_eq!(
        removal_question(&lone),
        "Remove site 'blog' from the inventory?"
    );
    assert_eq!(removed_text(&lone), "Removed site 'blog'.\n");
    inventory
        .add_group(Group::new("prod", vec!["shop".into()]))
        .expect("valid group");
    let grouped = inventory.remove_site("shop").expect("removable");
    assert_eq!(
        removal_question(&grouped),
        "Remove site 'shop' from the inventory (it also leaves 2 groups: 'qa', 'prod')?"
    );
    assert_eq!(
        removed_text(&grouped),
        "Removed site 'shop'.\nIt was removed from 2 groups: 'qa', 'prod'.\n"
    );
}

#[test]
fn edit_reports_name_the_settings_then_the_groups() {
    let before = Site::new("s", "e", "/p");
    let mut after = before.clone();
    after.notes = Some("n".into());
    after.url = Some("https://a.example".into());
    assert_eq!(
        edit_report("s", &before, &after, &[]),
        "Updated site 's': url, notes.\n"
    );
    assert_eq!(
        edit_report("s", &before, &after, &owned(&["qa"])),
        "Updated site 's': url, notes, groups.\nIt joined 1 group: 'qa'.\n"
    );
    assert_eq!(
        edit_report("s", &before, &before, &owned(&["qa", "b"])),
        "Updated site 's': groups.\nIt joined 2 groups: 'qa', 'b'.\n"
    );
    assert_eq!(
        edit_report("s", &before, &before, &[]),
        "Site 's' is unchanged.\n"
    );
}

#[test]
fn joined_text_names_the_groups_or_says_nothing() {
    assert_eq!(joined_text(&[]), "");
    assert_eq!(joined_text(&owned(&["qa"])), "It joined 1 group: 'qa'.\n");
}

#[test]
fn join_groups_skips_memberships_and_repeats_and_refuses_unknown_groups() {
    let mut inventory = sample();
    let joined = join_groups(&mut inventory, "shop", &owned(&["qa", "empty", "empty"]))
        .expect("known groups");
    assert_eq!(joined, ["empty"], "already in qa; empty joined once");
    assert_eq!(
        inventory.group("empty").map(|g| g.sites.clone()),
        Some(owned(&["shop"]))
    );
    let failure =
        join_groups(&mut inventory, "blog", &owned(&["qa", "nope"])).expect_err("unknown group");
    assert_eq!(
        failure.to_string(),
        "group 'nope' does not exist\n  'apvm group list' shows the groups"
    );
}

/// The ids `filter_sites` keeps in [`sample`].
fn filtered(servers: &[&str], groups: &[&str]) -> Result<Vec<String>, String> {
    let inventory = sample();
    filter_sites(&inventory, &owned(servers), &owned(groups))
        .map(|sites| sites.into_iter().map(|site| site.id.clone()).collect())
        .map_err(|failure| failure.to_string())
}

#[test]
fn filters_intersect_servers_and_groups_in_inventory_order() {
    let ok = |servers, groups| filtered(servers, groups).expect("known ids");
    assert_eq!(ok(&[], &[]), ["shop", "blog", "api"]);
    assert_eq!(ok(&["eu-1"], &[]), ["shop", "blog"]);
    assert_eq!(ok(&["us-1", "eu-1"], &[]), ["shop", "blog", "api"]);
    assert_eq!(ok(&[], &["qa"]), ["shop", "api"]);
    assert_eq!(ok(&[], &["qa", "empty"]), ["shop", "api"]);
    assert_eq!(ok(&["eu-1"], &["qa"]), ["shop"], "both filters apply");
    assert!(ok(&[], &["empty"]).is_empty());
}

#[test]
fn filters_refuse_unknown_ids() {
    let error = |servers, groups| filtered(servers, groups).expect_err("unknown id");
    assert!(error(&["eu-1", "x"], &["y"]).starts_with("server 'x' does not exist"));
    assert!(error(&[], &["qa", "y"]).starts_with("group 'y' does not exist"));
    assert!(error(&["EU-1"], &[]).starts_with("server 'EU-1' does not exist"));
}

// ── add ──────────────────────────────────────────────────────────────────

#[test]
fn add_saves_the_site_and_reports_it() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&[
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/srv/news",
        "--no-test",
    ]);
    assert_eq!(recorder.out, "Added site 'news'.\n");
    assert_eq!(recorder.err, "");
    assert_eq!(fixture.site("news"), Site::new("news", "us-1", "/srv/news"));
}

#[test]
fn add_joins_the_named_groups_in_the_same_change() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&[
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/srv/news",
        "--group",
        "qa,empty",
        "--no-test",
    ]);
    assert_eq!(
        recorder.out,
        "Added site 'news'.\nIt joined 2 groups: 'qa', 'empty'.\n"
    );
    let inventory = fixture.load();
    let groups: Vec<&str> = inventory.groups_of("news").map(|g| g.id.as_str()).collect();
    assert_eq!(groups, ["qa", "empty"]);
}

#[test]
fn add_with_an_unknown_group_writes_nothing() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&[
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/srv/news",
        "--group",
        "qa,nope",
    ]);
    assert_eq!(failure.code(), "invalid_input");
    assert!(
        failure
            .to_string()
            .starts_with("group 'nope' does not exist"),
        "{failure}"
    );
}

#[test]
fn add_refuses_a_taken_id_and_an_unknown_server() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&["add", "shop", "--server", "eu-1", "--path", "/x"]);
    assert_eq!(
        failure.to_string(),
        "site 'shop' already exists\n  change it with 'apvm site edit', or choose another id"
    );
    let (failure, _) = fixture.fails(&["add", "x", "--server", "eu-9", "--path", "/x"]);
    assert_eq!(locations(&failure), ["--server"]);
    assert!(
        failure
            .to_string()
            .contains("--server: unknown server 'eu-9'"),
        "{failure}"
    );
}

#[test]
fn add_refuses_invalid_input_naming_the_flags_and_creates_nothing() {
    let fixture = Fixture::empty();
    let (failure, recorder) = fixture.fails(&[
        "add",
        "Shop",
        "--server",
        "eu-1",
        "--path",
        "var/www",
        "--url",
        "http://user:secret@x.example",
        "--timeout",
        "86401",
        "--name",
        "a\u{202e}b",
    ]);
    assert_eq!(failure.code(), "invalid_input");
    assert_eq!(
        locations(&failure),
        ["<ID>", "--name", "--server", "--path", "--url", "--timeout"]
    );
    let text = failure.to_string();
    assert!(
        !text.contains("secret"),
        "user info is never echoed: {text}"
    );
    assert!(
        !text.contains('\u{202e}'),
        "invisible characters are escaped: {text}"
    );
    assert!(!text.contains("--unset"), "add has no --unset: {text}");
    assert_eq!(recorder.out, "");
    assert!(!fixture.path.exists(), "nothing was created");
}

// ── --wp-cli, --run-as, --owner, --ownership ─────────────────────────────

#[test]
fn wp_cli_is_saved_as_tokens() {
    let fixture = Fixture::with(&sample());
    for (command, tokens) in [
        ("wp", &["wp"][..]),
        ("/usr/local/bin/wp", &["/usr/local/bin/wp"]),
        ("php8.3 /opt/wp-cli.phar", &["php8.3", "/opt/wp-cli.phar"]),
        (
            "  /usr/bin/php -n -q /opt/wp-cli.phar ",
            &["/usr/bin/php", "-n", "-q", "/opt/wp-cli.phar"],
        ),
        ("ea-php81 /opt/wp", &["ea-php81", "/opt/wp"]),
    ] {
        fixture.ok(&["edit", "shop", "--wp-cli", command]);
        let saved = fixture.site("shop").wp_cli.expect("set");
        assert_eq!(saved, tokens, "{command:?}");
    }
}

#[test]
fn wp_cli_refuses_wrappers_and_names_the_token() {
    let fixture = Fixture::with(&sample());
    for (command, location) in [
        ("sudo wp", "--wp-cli[0]"),
        ("wp eval-file", "--wp-cli[0]"),
        ("env -u X wp", "--wp-cli[0]"),
        ("php -d x /opt/wp", "--wp-cli[1]"),
        ("php wp-cli.phar", "--wp-cli[1]"),
        ("'wp'", "--wp-cli[0]"),
        ("wp;id", "--wp-cli[0]"),
        ("-wp", "--wp-cli[0]"),
        ("php -n -q -n /opt/wp", "--wp-cli"),
    ] {
        // `=` passes a value that starts with '-'.
        let flag = format!("--wp-cli={command}");
        let (failure, _) = fixture.fails(&["edit", "shop", &flag]);
        assert_eq!(failure.code(), "invalid_input", "{command:?}");
        assert!(
            locations(&failure).iter().any(|at| at == location),
            "{command:?}: {:?}",
            locations(&failure)
        );
        assert!(
            !failure.to_string().contains("--unset"),
            "{command:?}: not empty"
        );
    }
}

#[test]
fn an_empty_wp_cli_is_refused_with_the_unset_remedy() {
    let fixture = Fixture::with(&sample());
    for command in ["", "  \t "] {
        let (failure, _) = fixture.fails(&["edit", "shop", "--wp-cli", command]);
        assert_eq!(locations(&failure), ["--wp-cli"], "{command:?}");
        assert!(
            failure
                .to_string()
                .ends_with("\n  to clear it: --unset wp-cli"),
            "{failure}"
        );
    }
}

#[test]
fn run_as_takes_keywords_and_users_and_root_only_with_allow_root() {
    let fixture = Fixture::with(&sample());
    for (value, expected) in [
        ("auto", RunAs::Auto),
        ("login", RunAs::Login),
        ("deploy", RunAs::User("deploy".into())),
    ] {
        fixture.ok(&["edit", "shop", "--run-as", value]);
        assert_eq!(fixture.site("shop").run_as, Some(expected), "{value}");
    }
    for refused in ["root", "ROOT", "1001", "-u", "a b", ".", ""] {
        let flag = format!("--run-as={refused}");
        let (failure, _) = fixture.fails(&["edit", "shop", &flag]);
        assert_eq!(locations(&failure), ["--run-as"], "{refused:?}");
    }
    fixture.ok(&["edit", "shop", "--run-as", "root", "--allow-root"]);
    let site = fixture.site("shop");
    assert_eq!(
        (site.run_as, site.allow_root),
        (Some(RunAs::User("root".into())), Some(true))
    );
    // Root stays allowed only while --allow-root does.
    let (failure, _) = fixture.fails(&["edit", "shop", "--unset", "allow-root"]);
    assert_eq!(locations(&failure), ["--run-as"]);
}

/// The root remedy of `apvm site add|edit` without the flag.
const ROOT_REMEDY: &str =
    "\n  root needs --allow-root: pass it, or name another user in --run-as/--owner";

/// A site of [`sample`]'s `eu-1` with these identity settings.
fn identity(run_as: Option<&str>, owner: Option<&str>, allow_root: Option<bool>) -> Site {
    Site {
        run_as: run_as.map(RunAs::from),
        owner: owner.map(Owner::from),
        allow_root,
        ..Site::new("new", "eu-1", "/var/www/new")
    }
}

/// The library's refusal of adding `site` to [`sample`].
fn refusal(site: &Site) -> apvm_sites::Error {
    sample().add_site(site.clone()).expect_err("refused")
}

#[test]
fn root_is_refused_only_when_allowing_root_removes_a_problem() {
    let inventory = sample();
    for (run_as, owner) in [
        (Some("Root"), None),
        (None, Some("ROOT")),
        (None, Some("ftp:root")),
        (Some("root"), Some("-bad")),
    ] {
        let site = identity(run_as, owner, None);
        let problems = refusal(&site).problems().len();
        assert!(
            root_is_refused(&inventory, &site, problems),
            "{run_as:?} {owner:?}"
        );
    }
    // Refused before the root check, or for something else entirely.
    for owner in ["auto:root", "AUTO:root", "-x"] {
        let site = identity(None, Some(owner), None);
        let problems = refusal(&site).problems().len();
        assert!(!root_is_refused(&inventory, &site, problems), "{owner}");
    }
    let allowed = identity(Some("root"), None, Some(true));
    assert!(!root_is_refused(&inventory, &allowed, 1));
}

#[test]
fn root_remedy_needs_a_refused_root_rule() {
    let inventory = sample();
    let rooted = identity(Some("root"), None, None);
    assert_eq!(
        root_remedy(&inventory, &rooted, &refusal(&rooted), RootChange::Kept).as_deref(),
        Some(&ROOT_REMEDY[3..])
    );
    // Another refusal of a root site: no root remedy.
    let taken = Site {
        id: "shop".into(),
        ..rooted.clone()
    };
    let exists = refusal(&taken);
    assert_eq!(exists.code(), apvm_sites::Code::InvalidInput);
    assert_eq!(
        root_remedy(&inventory, &taken, &exists, RootChange::Kept),
        None
    );
}

#[test]
fn root_change_wording_follows_what_the_edit_did() {
    let mut inventory = sample();
    let mut shop = inventory.site("shop").cloned().expect("known");
    shop.allow_root = Some(true);
    inventory.update_site(shop).expect("valid");
    let unset = [Field::Url, Field::AllowRoot];
    assert_eq!(
        RootChange::of_edit(&inventory, "shop", &[]),
        RootChange::Kept
    );
    assert_eq!(
        RootChange::of_edit(&inventory, "shop", &unset),
        RootChange::Revoked
    );
    assert_eq!(
        RootChange::of_edit(&inventory, "blog", &unset),
        RootChange::NeverAllowed
    );
    assert_eq!(
        RootChange::Revoked.remedy(),
        "--run-as/--owner name root, which needs --allow-root: keep it \
         (drop --unset allow-root), or name another user there first"
    );
    assert_eq!(
        RootChange::NeverAllowed.remedy(),
        "root needs --allow-root: pass --allow-root instead of --unset allow-root, \
         or name another user in --run-as/--owner"
    );
}

#[test]
fn root_remedy_is_absent_when_root_is_not_the_cause() {
    let fixture = Fixture::with(&sample());
    for args in [
        &[
            "add", "shop", "--server", "eu-1", "--path", "/x", "--run-as", "root",
        ][..],
        &[
            "add",
            "x",
            "--server",
            "eu-1",
            "--path",
            "/x",
            "--owner",
            "auto:root",
        ],
        &[
            "add",
            "x",
            "--server",
            "eu-1",
            "--path",
            "/x",
            "--owner",
            "AUTO:root",
        ],
        &["edit", "shop", "--owner", "auto:root"],
    ] {
        let (failure, _) = fixture.fails(args);
        assert!(
            !failure.to_string().contains("--allow-root"),
            "{args:?}: {failure}"
        );
    }
}

#[test]
fn unset_allow_root_on_a_site_that_never_allowed_it_says_to_pass_it() {
    let fixture = Fixture::with(&sample());
    let (failure, _) =
        fixture.fails(&["edit", "shop", "--run-as", "root", "--unset", "allow-root"]);
    assert!(
        failure.to_string().ends_with(
            "\n  root needs --allow-root: pass --allow-root instead of --unset allow-root, \
             or name another user in --run-as/--owner"
        ),
        "{failure}"
    );
}

#[test]
fn an_unknown_group_points_at_the_group_commands() {
    let fixture = Fixture::with(&sample());
    for args in [
        &[
            "add", "x", "--server", "eu-1", "--path", "/x", "--group", "nope",
        ][..],
        &["edit", "shop", "--group", "nope"],
        &["list", "--group", "nope"],
    ] {
        let (failure, _) = fixture.fails(args);
        assert_eq!(
            failure.to_string(),
            "group 'nope' does not exist\n  'apvm group list' shows the groups",
            "{args:?}"
        );
    }
}

#[test]
fn refused_root_names_allow_root_as_a_flag() {
    let fixture = Fixture::with(&sample());
    for args in [
        &["edit", "shop", "--run-as", "root"][..],
        &["edit", "shop", "--owner", "ftp:Root"],
        &[
            "add", "x", "--server", "eu-1", "--path", "/x", "--run-as", "ROOT",
        ],
    ] {
        let (failure, _) = fixture.fails(args);
        assert!(
            failure.to_string().ends_with(ROOT_REMEDY),
            "{args:?}: {failure}"
        );
    }
    // After the `--unset` remedy, on its own line.
    let (failure, _) = fixture.fails(&["edit", "shop", "--run-as", "root", "--notes", ""]);
    let text = failure.to_string();
    assert!(
        text.ends_with(&format!("\n  to clear it: --unset notes{ROOT_REMEDY}")),
        "{text}"
    );
    // Another refusal on a root site gets no root remedy.
    fixture.ok(&["edit", "blog", "--run-as", "root", "--allow-root"]);
    let (failure, _) = fixture.fails(&["edit", "blog", "--timeout", "0"]);
    assert!(!failure.to_string().contains("--allow-root"), "{failure}");
    // Turning it off under a root identity says what that flag did.
    let (failure, _) = fixture.fails(&["edit", "blog", "--unset", "allow-root"]);
    assert!(
        failure.to_string().ends_with(
            "\n  --run-as/--owner name root, which needs --allow-root: keep it \
             (drop --unset allow-root), or name another user there first"
        ),
        "{failure}"
    );
}

#[test]
fn keyword_case_variants_are_refused_not_saved_as_users() {
    let fixture = Fixture::with(&sample());
    for (flag, value) in [
        ("--run-as", "Auto"),
        ("--run-as", "LOGIN"),
        ("--owner", "Auto"),
        ("--owner", "AUTO:www-data"),
    ] {
        let (failure, _) = fixture.fails(&["edit", "shop", flag, value]);
        assert_eq!(locations(&failure), [flag], "{flag} {value}");
        assert!(
            failure.to_string().contains("in any letter case"),
            "{failure}"
        );
    }
}

#[test]
fn owner_takes_auto_a_user_or_user_and_group() {
    let fixture = Fixture::with(&sample());
    for value in ["auto", "ftpuser", "ftpuser:www-data"] {
        fixture.ok(&["edit", "shop", "--owner", value]);
        assert_eq!(
            fixture.site("shop").owner,
            Some(Owner::from(value)),
            "{value}"
        );
    }
    for refused in [
        "auto:www-data",
        "auto:",
        "a:b:c",
        ":",
        "ftp:root",
        "root",
        "x:",
    ] {
        let (failure, _) = fixture.fails(&["edit", "shop", "--owner", refused]);
        assert_eq!(locations(&failure), ["--owner"], "{refused:?}");
    }
    fixture.ok(&["edit", "shop", "--owner", "ftp:root", "--allow-root"]);
}

#[test]
fn ownership_saves_every_policy_and_unset_restores_the_default() {
    let fixture = Fixture::with(&sample());
    for policy in OwnershipPolicy::ALL {
        let recorder = fixture.ok(&["edit", "blog", "--ownership", policy.as_str()]);
        assert_eq!(fixture.site("blog").ownership, Some(policy));
        assert_eq!(recorder.out, "Updated site 'blog': ownership.\n");
    }
    fixture.ok(&["edit", "blog", "--unset", "ownership"]);
    assert_eq!(fixture.site("blog").ownership, None);
}

// ── edit ─────────────────────────────────────────────────────────────────

#[test]
fn edit_changes_sets_and_unsets_and_reports_what_changed() {
    let fixture = Fixture::with(&sample());
    fixture.ok(&[
        "edit",
        "shop",
        "--url",
        "https://a.example",
        "--name",
        "Shop",
    ]);
    let recorder = fixture.ok(&[
        "edit",
        "shop",
        "--server",
        "us-1",
        "--unset",
        "url,name",
        "--timeout",
        "30",
    ]);
    assert_eq!(
        recorder.out,
        "Updated site 'shop': server, url, timeout, name.\n"
    );
    let site = fixture.site("shop");
    assert_eq!(site.server, "us-1", "moved to another server");
    assert_eq!((site.url, site.name), (None, None));
    assert_eq!(site.command_timeout_secs, Some(30));
    assert_eq!(site.path, "/var/www/shop", "untouched settings stay");
}

#[test]
fn edit_without_a_real_change_writes_nothing() {
    let fixture = Fixture::with(&sample());
    let before = fixture.bytes();
    let recorder = fixture.ok(&[
        "edit",
        "shop",
        "--path",
        "/var/www/shop",
        "--unset",
        "url",
        "--group",
        "qa",
    ]);
    assert_eq!(recorder.out, "Site 'shop' is unchanged.\n");
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn edit_joins_groups_and_reports_them() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&["edit", "blog", "--group", "qa", "--notes", "n"]);
    assert_eq!(
        recorder.out,
        "Updated site 'blog': notes, groups.\nIt joined 1 group: 'qa'.\n"
    );
    let recorder = fixture.ok(&["edit", "blog", "--group", "empty"]);
    assert_eq!(
        recorder.out,
        "Updated site 'blog': groups.\nIt joined 1 group: 'empty'.\n"
    );
    let inventory = fixture.load();
    let groups: Vec<&str> = inventory.groups_of("blog").map(|g| g.id.as_str()).collect();
    assert_eq!(groups, ["qa", "empty"]);
}

#[test]
fn edit_with_an_unknown_group_changes_nothing_else() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&["edit", "blog", "--notes", "n", "--group", "nope"]);
    assert!(
        failure
            .to_string()
            .starts_with("group 'nope' does not exist"),
        "{failure}"
    );
}

#[test]
fn edit_refuses_an_unknown_site() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&["edit", "nope", "--notes", "n"]);
    assert_eq!(
        failure.to_string(),
        "site 'nope' does not exist\n  'apvm site list' shows the sites"
    );
    let empty = Fixture::empty();
    empty.fails(&["edit", "nope", "--notes", "n"]);
    assert!(!empty.path.exists());
}

#[test]
fn edit_refuses_invalid_input_naming_the_flags() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&[
        "edit",
        "shop",
        "--server",
        "nope",
        "--tmp-dir",
        "/tmp/a b",
        "--plugins-dir",
        "/x/../y",
    ]);
    assert_eq!(
        locations(&failure),
        ["--server", "--plugins-dir", "--tmp-dir"]
    );
}

// ── list / show ──────────────────────────────────────────────────────────

#[test]
fn list_and_show_read_without_creating_the_file() {
    let fixture = Fixture::empty();
    assert!(fixture.ok(&["list"]).out.starts_with("No sites yet."));
    let (failure, recorder) = fixture.fails(&["show", "shop", "--json"]);
    assert_eq!(failure.code(), "invalid_input");
    let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON error");
    assert_eq!(doc["error"]["message"], "site 'shop' does not exist");
    let (_, recorder) = fixture.fails(&["list", "--server", "eu-1", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON error");
    assert_eq!(doc["error"]["message"], "server 'eu-1' does not exist");
    assert!(!fixture.path.exists());
}

#[test]
fn list_filters_and_renders() {
    let fixture = Fixture::with(&sample());
    let all = fixture.ok(&["list"]).out;
    assert_eq!(all.lines().count(), 4, "{all}");
    let out = fixture
        .ok(&["list", "--server", "eu-1", "--group", "qa", "--json"])
        .out;
    let doc: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    assert_eq!(doc["sites"][0]["id"], "shop");
    assert_eq!(doc["sites"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        fixture.ok(&["list", "--group", "empty"]).out,
        "No site matches the filters.\n"
    );
}

#[test]
fn show_renders_the_site() {
    let fixture = Fixture::with(&sample());
    let text = fixture.ok(&["show", "shop"]).out;
    assert!(
        text.starts_with("Site 'shop'\n  server  eu-1 (203.0.113.10)\n"),
        "{text}"
    );
    assert!(text.contains("\n  groups  qa\n"), "{text}");
    let out = fixture.ok(&["show", "api", "--json"]).out;
    let doc: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    assert_eq!(doc["site"]["groups"], serde_json::json!(["qa"]));
    assert_eq!(doc["effective"]["server"]["host"], "198.51.100.7");
}

#[test]
fn json_output_carries_the_wp_user_exactly() {
    let mut inventory = sample();
    for (id, wp_user) in [
        ("shop", WpUser::None),
        ("blog", WpUser::Named("ops@example.com".into())),
    ] {
        let mut site = inventory.site(id).expect("site").clone();
        site.wp_user = Some(wp_user);
        inventory.update_site(site).expect("valid site");
    }
    let fixture = Fixture::with(&inventory);
    let show = |id: &str| -> serde_json::Value {
        serde_json::from_str(&fixture.ok(&["show", id, "--json"]).out).expect("JSON")
    };
    for (id, stored, effective) in [
        (
            "shop",
            Some(serde_json::json!(false)),
            serde_json::json!(false),
        ),
        (
            "blog",
            Some(serde_json::json!("ops@example.com")),
            serde_json::json!("ops@example.com"),
        ),
        // Unset: omitted from the record, `null` (picked per run) in effective.
        ("api", None, serde_json::Value::Null),
    ] {
        let doc = show(id);
        assert_eq!(doc["site"].get("wp_user"), stored.as_ref(), "{id}");
        assert_eq!(doc["effective"].get("wp_user"), Some(&effective), "{id}");
    }
    // `effective` has exactly these keys.
    let doc = show("api");
    let mut keys: Vec<&str> = doc["effective"]
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "allow_root",
            "command_timeout_secs",
            "id",
            "owner",
            "ownership",
            "path",
            "plugins_dir",
            "remote_tmp_dir",
            "run_as",
            "server",
            "url",
            "wp_cli",
            "wp_user",
        ]
    );
    let list: serde_json::Value =
        serde_json::from_str(&fixture.ok(&["list", "--json"]).out).expect("JSON");
    let stored: Vec<Option<&serde_json::Value>> = list["sites"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|site| site.get("wp_user"))
        .collect();
    assert_eq!(
        stored,
        [
            Some(&serde_json::json!(false)),
            Some(&serde_json::json!("ops@example.com")),
            None,
        ]
    );
}

#[test]
fn an_invalid_file_fails_every_command_and_is_never_rewritten() {
    let fixture = Fixture::with_text(
        r#"{"version": 1, "servers": [{"id": "a", "host": "h"}],
            "sites": [{"id": "s", "server": "b", "path": "/p"}]}"#,
    );
    for args in [
        &["list"][..],
        &["show", "s"],
        &["add", "t", "--server", "a", "--path", "/q"],
        &["edit", "s", "--notes", "n"],
        &["remove", "s", "-y"],
    ] {
        let (failure, _) = fixture.fails(args);
        assert_eq!(failure.code(), "inventory_invalid", "{args:?}");
    }
    let (_, recorder) = fixture.fails(&["list", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON error");
    assert_eq!(doc["error"]["problems"][0]["location"], "sites[0].server");
}

#[test]
fn a_newer_inventory_is_shown_with_a_warning_but_never_changed() {
    let fixture = Fixture::with_text(NEWER);
    let recorder = fixture.ok(&["list"]);
    assert!(recorder.out.contains("s   a"), "{}", recorder.out);
    assert!(recorder.err.contains("read-only"), "{}", recorder.err);
    assert!(fixture.ok(&["show", "s"]).out.starts_with("Site 's'"));
    for args in [
        &["add", "t", "--server", "a", "--path", "/q"][..],
        &["edit", "s", "--notes", "n"],
        &["edit", "s", "--notes", ""],
        &["remove", "s", "-y"],
    ] {
        let (failure, _) = fixture.fails(args);
        assert_eq!(failure.code(), "inventory_read_only", "{args:?}");
        assert!(!failure.to_string().contains("--unset"), "{args:?}");
    }
    let (result, recorder) = fixture.run(&["remove", "s"], Some(true));
    assert_eq!(result.map_err(|f| f.code()), Err("inventory_read_only"));
    assert!(recorder.asked.is_empty(), "refused before asking");
    assert_eq!(fixture.bytes(), NEWER.as_bytes());
}

// ── remove ───────────────────────────────────────────────────────────────

#[test]
fn remove_with_yes_removes_the_site_and_its_memberships() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&["remove", "shop", "-y"]);
    assert_eq!(
        recorder.out,
        "Removed site 'shop'.\nIt was removed from 1 group: 'qa'.\n"
    );
    assert!(recorder.asked.is_empty());
    let inventory = fixture.load();
    assert!(inventory.site("shop").is_none());
    assert_eq!(
        inventory.group("qa").map(|g| g.sites.clone()),
        Some(owned(&["api"]))
    );
    assert!(inventory.server("eu-1").is_some(), "the server stays");
}

#[test]
fn remove_asks_and_a_no_changes_nothing() {
    let fixture = Fixture::with(&sample());
    let before = fixture.bytes();
    let (result, recorder) = fixture.run(&["remove", "shop"], Some(false));
    assert!(result.is_ok());
    assert_eq!(
        recorder.asked,
        ["Remove site 'shop' from the inventory (it also leaves 1 group: 'qa')? [y/N]"]
    );
    assert_eq!(recorder.out, "Aborted. Nothing changed.\n");
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn remove_asks_and_a_yes_removes() {
    let fixture = Fixture::with(&sample());
    let (result, recorder) = fixture.run(&["remove", "blog"], Some(true));
    assert!(result.is_ok());
    assert_eq!(
        recorder.asked,
        ["Remove site 'blog' from the inventory? [y/N]"]
    );
    assert_eq!(recorder.out, "Removed site 'blog'.\n");
    assert!(fixture.load().site("blog").is_none());
}

#[test]
fn remove_without_a_terminal_needs_yes() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&["remove", "blog"]);
    assert_eq!(failure.code(), "confirmation_required");
    assert_eq!(
        failure.to_string(),
        "not removing site 'blog': it needs a confirmation, and stdin is not a terminal; \
         pass -y (--yes) to remove it without asking"
    );
}

#[test]
fn remove_refuses_an_unknown_site_before_asking() {
    let fixture = Fixture::with(&sample());
    let (result, recorder) = fixture.run(&["remove", "nope"], Some(true));
    assert_eq!(result.map_err(|f| f.code()), Err("invalid_input"));
    assert!(recorder.asked.is_empty());
}

/// Remove `blog` (asking) while another process applies `edit` during the
/// question; the result and the inventory after.
fn remove_blog_while(
    edit: impl Fn(&mut Inventory) -> Result<(), apvm_sites::Error>,
) -> (Result<(), Failure>, Inventory) {
    let fixture = Fixture::with(&sample());
    let command = parse(&["remove", "blog"]);
    let mut recorder = Recorder::new();
    let result = recorder.run_asking(
        |_| {
            io::update(&fixture.path, &edit).expect("concurrent edit");
            Ok(Some(true))
        },
        |console| block_on(command.run(&fixture.path, console, &FakeRemote::healthy())),
    );
    (result, fixture.load())
}

#[test]
fn remove_refuses_when_the_site_changed_while_confirming() {
    // The question named the site; another process repoints it to another
    // WordPress meanwhile: what was confirmed is not what would go.
    let (result, inventory) = remove_blog_while(|inventory| {
        let mut site = inventory.site("blog").cloned().expect("known");
        site.path = "/var/www/other".into();
        inventory.update_site(site).map(drop)
    });
    let failure = result.expect_err("refused");
    assert_eq!(failure.code(), "inventory_changed");
    assert_eq!(
        failure.to_string(),
        "site 'blog' or its groups changed while you were confirming; nothing was removed: \
         run the command again"
    );
    assert!(inventory.site("blog").is_some(), "nothing was removed");
}

#[test]
fn remove_refuses_when_its_groups_changed_while_confirming() {
    let (result, inventory) =
        remove_blog_while(|inventory| inventory.add_group(Group::new("late", owned(&["blog"]))));
    assert_eq!(result.map_err(|f| f.code()), Err("inventory_changed"));
    assert!(inventory.site("blog").is_some(), "nothing was removed");
}

#[test]
fn remove_ignores_changes_elsewhere_while_confirming() {
    let (result, inventory) = remove_blog_while(|inventory| {
        inventory.add_site(Site::new("late", "eu-1", "/var/www/late"))
    });
    assert!(result.is_ok(), "{result:?}");
    assert!(inventory.site("blog").is_none());
    assert!(inventory.site("late").is_some(), "the other edit is kept");
}

#[cfg(unix)]
#[test]
fn every_write_leaves_a_private_file() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::empty();
    io::update(&fixture.path, |inventory| {
        inventory.add_server(Server::new("a", "h"))
    })
    .expect("seed");
    fixture.ok(&["add", "s", "--server", "a", "--path", "/p"]);
    let mode = std::fs::metadata(&fixture.path)
        .expect("written")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

// ── every flag, from clap's own definition ───────────────────────────────
//
// These tests enumerate the flags clap really accepts, independently of the
// field table in `fields`, so a flag the table forgets (or mishandles) is
// caught: it must save its value, report its change, be refused together
// with its `--unset`, and get the `--unset` remedy when empty.

/// The `apvm site <command>` definition.
fn command_def(command: &str) -> clap::Command {
    let cli = crate::Cli::command();
    let site = cli.find_subcommand("site").expect("site").clone();
    site.find_subcommand(command).expect("subcommand").clone()
}

/// Flags that are not settings of the site record (`--group` joins
/// groups; `--verbose` is global).
const NOT_SETTINGS: [&str; 7] = [
    "unset",
    "json",
    "yes",
    "group",
    "verbose",
    "no-test",
    "trust-new-host-key",
];

/// The flags that a site must have, so `--unset` cannot clear them.
const REQUIRED: [&str; 2] = ["server", "path"];

/// The long names of the flags of `command` that set a value (switches
/// included), in definition order.
fn setting_flags(command: &str) -> Vec<(String, bool)> {
    command_def(command)
        .get_arguments()
        .filter_map(|arg| Some((arg.get_long()?, arg)))
        .filter(|(long, _)| !NOT_SETTINGS.contains(long))
        .map(|(long, arg)| {
            (
                long.to_string(),
                matches!(arg.get_action(), ArgAction::SetTrue),
            )
        })
        .collect()
}

/// The `--unset` values clap accepts for `site edit`.
fn unset_values() -> Vec<String> {
    let def = command_def("edit");
    let unset = def
        .get_arguments()
        .find(|arg| arg.get_long() == Some("unset"))
        .expect("--unset");
    unset
        .get_possible_values()
        .iter()
        .map(|value| value.get_name().to_string())
        .collect()
}

/// A valid sample value for a value flag, unlike any value of [`sample`]
/// and [`everything_set`].
fn sample_value(flag: &str) -> &'static str {
    match flag {
        "server" => "us-1",
        "path" => "/srv/sample",
        "url" => "https://sample.example.com",
        "wp-cli" => "/opt/sample/wp",
        "run-as" => "sampleuser",
        "owner" => "sampleowner:samplegroup",
        "ownership" => "off",
        "plugins-dir" => "/srv/sample/plugins",
        "tmp-dir" => "/srv/sample-tmp",
        "timeout" => "4321",
        "wp-user" => "sample-wp-user",
        "name" => "Sample name",
        "notes" => "Sample notes",
        other => panic!("no sample value for --{other}: add one to `sample_value`"),
    }
}

/// The arguments that pass `flag` (with its sample value unless a switch).
fn flag_args(flag: &str, switch: bool) -> Vec<String> {
    let mut args = vec![format!("--{flag}")];
    if !switch {
        args.push(sample_value(flag).to_string());
    }
    args
}

/// The setting a flag changes, by its `--unset` / report name
/// (`--no-wp-user` changes `wp-user`).
fn field_of(flag: &str) -> &str {
    flag.strip_prefix("no-").unwrap_or(flag)
}

/// Whether `json` holds the value `flag` was given: its sample (as a
/// string, a number, or the tokens of `--wp-cli`), or for a switch `true`
/// in the field of the same name (`false` in `wp_user` for `--no-wp-user`).
fn holds(json: &serde_json::Value, flag: &str, switch: bool) -> bool {
    if switch {
        let on = !flag.starts_with("no-");
        return json[field_of(flag).replace('-', "_")] == serde_json::json!(on);
    }
    let sample = sample_value(flag);
    match json {
        serde_json::Value::Object(map) => map.values().any(|value| holds(value, flag, false)),
        serde_json::Value::Array(items) => {
            let tokens: Vec<&str> = items.iter().filter_map(serde_json::Value::as_str).collect();
            tokens.join(" ") == sample
        }
        serde_json::Value::String(text) => text == sample,
        serde_json::Value::Number(number) => number.to_string() == sample,
        _ => false,
    }
}

/// `args` as `&str`s.
fn strs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// The site `id` in the fixture's file, as JSON.
fn site_json(fixture: &Fixture, id: &str) -> serde_json::Value {
    serde_json::to_value(fixture.site(id)).expect("serializes")
}

#[test]
fn mirror_root_is_saved_with_a_deprecation_warning_on_add_edit_and_show() {
    let warning = format!("{}\n", crate::status::warn_line(super::MIRROR_ROOT_WARNING));
    let fixture = Fixture::with(&sample());
    let args = [
        "add",
        "x",
        "--server",
        "eu-1",
        "--path",
        "/p",
        "--no-test",
        "--ownership",
        "mirror-root",
    ];
    let recorder = fixture.ok(&args);
    assert_eq!(recorder.out, "Added site 'x'.\n");
    assert_eq!(recorder.err, warning);
    assert_eq!(site_json(&fixture, "x")["ownership"], "mirror-root");
    let recorder = fixture.ok(&["edit", "shop", "--ownership", "mirror-root"]);
    assert_eq!(recorder.err, warning);
    for args in [["show", "shop"], ["show", "x"]] {
        assert_eq!(fixture.ok(&args).err, warning, "{args:?}");
    }
    // Any other policy: no warning.
    let recorder = fixture.ok(&["edit", "shop", "--ownership", "mirror"]);
    assert_eq!(recorder.err, "");
    assert_eq!(fixture.ok(&["show", "shop"]).err, "");
}

#[test]
fn show_as_text_warns_about_mirror_root_after_the_site() {
    let fixture = Fixture::with(&sample());
    fixture.ok(&["edit", "shop", "--ownership", "mirror-root"]);
    let command = parse(&["show", "shop"]);
    // One buffer for both streams, as a terminal (or `2>&1`) shows them.
    let shown = std::cell::RefCell::new(String::new());
    let mut out = |text: &str| shown.borrow_mut().push_str(text);
    let mut err = |text: &str| shown.borrow_mut().push_str(text);
    let mut ask = |_: &str| Ok(None);
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        ask: &mut ask,
        notices: Vec::new(),
    };
    let result = block_on(command.run(&fixture.path, &mut console, &fixture.remote));
    assert!(result.is_ok(), "{result:?}");
    let recorder = fixture.ok(&["show", "shop"]);
    assert!(recorder.err.contains(super::MIRROR_ROOT_WARNING));
    assert_eq!(
        shown.into_inner(),
        format!("{}{}", recorder.out, recorder.err)
    );
}

#[test]
fn show_with_json_holds_the_mirror_root_notice() {
    let fixture = Fixture::with(&sample());
    let plain = fixture.ok(&["show", "shop", "--json"]);
    assert!(!plain.out.contains("notices"), "{}", plain.out);
    fixture.ok(&["edit", "shop", "--ownership", "mirror-root"]);
    let recorder = fixture.ok(&["show", "shop", "--json"]);
    let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
    assert_eq!(
        doc["notices"],
        serde_json::json!([
            {"kind": "mirror_root_deprecated", "message": super::MIRROR_ROOT_WARNING}
        ])
    );
    assert_eq!(recorder.err, fixture.ok(&["show", "shop"]).err);
}

#[test]
fn json_reads_of_a_newer_inventory_hold_the_read_only_notice() {
    let fixture = Fixture::with_text(NEWER);
    for args in [
        &["list", "--json"][..],
        &["show", "s", "--json"],
        &["test", "s", "--json"],
    ] {
        let (_, recorder) = fixture.run(args, None);
        let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
        assert_eq!(doc["notices"][0]["kind"], "inventory_read_only", "{args:?}");
    }
}

#[test]
fn every_flag_of_add_saves_its_value() {
    let flags = setting_flags("add");
    assert!(flags.len() >= 13, "{flags:?}");
    for (flag, switch) in flags {
        if REQUIRED.contains(&flag.as_str()) {
            continue;
        }
        let fixture = Fixture::with(&sample());
        let mut args = owned(&["add", "x", "--server", "eu-1", "--path", "/p", "--no-test"]);
        args.extend(flag_args(&flag, switch));
        let recorder = fixture.ok(&strs(&args));
        assert_eq!(recorder.out, "Added site 'x'.\n", "--{flag}");
        assert_eq!(recorder.err, "", "--{flag}: no warning");
        assert!(
            holds(&site_json(&fixture, "x"), &flag, switch),
            "--{flag} was not saved"
        );
    }
}

#[test]
fn every_flag_of_edit_alone_is_a_saved_and_reported_change() {
    let flags = setting_flags("edit");
    assert!(flags.len() >= 13, "{flags:?}");
    for (flag, switch) in flags {
        let fixture = Fixture::with(&sample());
        let mut args = owned(&["edit", "shop"]);
        args.extend(flag_args(&flag, switch));
        let recorder = fixture.ok(&strs(&args));
        assert_eq!(
            recorder.out,
            format!("Updated site 'shop': {}.\n", field_of(&flag)),
            "--{flag}"
        );
        assert_eq!(recorder.err, "", "--{flag}: no warning");
        assert!(
            holds(&site_json(&fixture, "shop"), &flag, switch),
            "--{flag} was not saved"
        );
    }
}

#[test]
fn unset_offers_exactly_the_optional_settings() {
    let mut settable: Vec<String> = setting_flags("edit")
        .into_iter()
        .map(|(flag, _)| field_of(&flag).to_string())
        .filter(|field| !REQUIRED.contains(&field.as_str()))
        .collect();
    let mut unset = unset_values();
    settable.sort();
    settable.dedup();
    unset.sort();
    assert_eq!(unset, settable);
}

/// The sample inventory with every optional setting of `shop` set.
fn everything_set() -> Inventory {
    let mut inventory = sample();
    let mut shop = inventory.site("shop").cloned().expect("known");
    shop.name = Some("N".into());
    shop.url = Some("https://shop.example.com".into());
    shop.wp_cli = Some(owned(&["/usr/bin/wp"]));
    shop.run_as = Some(RunAs::Login);
    shop.owner = Some(Owner::from("ftp:www-data"));
    shop.ownership = Some(OwnershipPolicy::Check);
    shop.plugins_dir = Some("/var/www/shop/app/plugins".into());
    shop.allow_root = Some(true);
    shop.remote_tmp_dir = Some("/var/tmp".into());
    shop.command_timeout_secs = Some(60);
    shop.wp_user = Some(WpUser::Named("ops".into()));
    shop.notes = Some("n".into());
    inventory.update_site(shop).expect("valid site");
    inventory
}

#[test]
fn every_unset_value_alone_clears_its_setting_only() {
    for field in unset_values() {
        let fixture = Fixture::with(&everything_set());
        let before = fixture.site("shop");
        let recorder = fixture.ok(&["edit", "shop", "--unset", &field]);
        assert_eq!(
            recorder.out,
            format!("Updated site 'shop': {field}.\n"),
            "{field}"
        );
        let after = fixture.site("shop");
        let changed = field_table::changed(&before, &after);
        assert_eq!(changed.len(), 1, "{field}: {changed:?}");
        assert_eq!(after.get(changed[0]), None, "{field} is cleared");
    }
}

#[test]
fn setting_and_unsetting_one_field_is_refused_for_every_field() {
    for (flag, switch) in setting_flags("edit") {
        if REQUIRED.contains(&flag.as_str()) {
            continue;
        }
        let field = field_of(&flag);
        let fixture = Fixture::with(&sample());
        let mut args = owned(&["edit", "shop"]);
        args.extend(flag_args(&flag, switch));
        args.extend(["--unset".to_string(), field.to_string()]);
        let (failure, _) = fixture.fails(&strs(&args));
        // Named by the flag typed (`--no-wp-user`, not its field).
        assert_eq!(
            failure.to_string(),
            format!("--{flag} and --unset {field} contradict each other: pass only one"),
            "{args:?}"
        );
        assert_eq!(failure.code(), "invalid_input");
    }
}

#[test]
fn every_text_flag_refuses_an_empty_value_naming_the_remedy() {
    for (flag, switch) in setting_flags("edit") {
        if switch || ["ownership", "timeout"].contains(&flag.as_str()) {
            continue;
        }
        let fixture = Fixture::with(&sample());
        let long = format!("--{flag}");
        let (failure, _) = fixture.fails(&["edit", "shop", &long, ""]);
        assert_eq!(failure.code(), "invalid_input", "{long}");
        assert_eq!(locations(&failure), [long.as_str()], "{long}");
        let remedy = format!("\n  to clear it: --unset {flag}");
        let required = REQUIRED.contains(&flag.as_str());
        assert_eq!(
            failure.to_string().ends_with(&remedy),
            !required,
            "{long}: {failure}"
        );
    }
}

#[test]
fn relative_remote_paths_are_refused_not_warned_about() {
    let fixture = Fixture::with(&sample());
    for flag in ["--path", "--plugins-dir", "--tmp-dir"] {
        let (failure, recorder) = fixture.fails(&["edit", "shop", flag, "rel/dir"]);
        assert_eq!(locations(&failure), [flag], "{flag}");
        assert_eq!(recorder.err, "", "{flag}: an error, not a warning");
    }
}

// ── probes (plan P4.3) ───────────────────────────────────────────────────

use crate::commands::remote::tests::{unknown_key, unreachable};

/// What the fixture's remote was asked.
fn asked(fixture: &Fixture) -> Vec<String> {
    fixture.remote.asked.borrow().clone()
}

#[test]
fn add_probes_the_site_first_then_saves_it() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&["add", "news", "--server", "us-1", "--path", "/srv/news"]);
    assert_eq!(asked(&fixture), ["site:news"]);
    assert!(
        recorder
            .out
            .starts_with("Site 'news' on server 'us-1' (198.51.100.7)\n  ✓ ready\n"),
        "{}",
        recorder.out
    );
    assert!(
        recorder
            .out
            .contains("  runs as         sudo -u www-data -g www-data (uid 33)\n"),
        "{}",
        recorder.out
    );
    assert!(
        recorder.out.ends_with("\nAdded site 'news'.\n"),
        "{}",
        recorder.out
    );
    assert_eq!(fixture.site("news"), Site::new("news", "us-1", "/srv/news"));
    let trusted = Fixture::with(&sample());
    trusted.ok(&[
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/srv/news",
        "--trust-new-host-key",
    ]);
    assert_eq!(asked(&trusted), ["site:news+trust"]);
    assert_eq!(
        parse_error(&[
            "add",
            "a",
            "--server",
            "s",
            "--path",
            "/p",
            "--no-test",
            "--trust-new-host-key"
        ]),
        Some(clap::error::ErrorKind::ArgumentConflict)
    );
}

#[test]
fn add_refuses_bad_input_before_probing() {
    let fixture = Fixture::with(&sample());
    for args in [
        &[
            "add", "news", "--server", "us-1", "--path", "/p", "--group", "nope",
        ][..],
        &["add", "news", "--server", "nope", "--path", "/p"],
        &["add", "shop", "--server", "us-1", "--path", "/p"],
        &[
            "add", "news", "--server", "us-1", "--path", "/p", "--run-as", "root",
        ],
    ] {
        fixture.fails(args);
    }
    assert!(asked(&fixture).is_empty());
    let newer = Fixture::with_text(r#"{"version": 7}"#);
    let (failure, _) = newer.fails(&["add", "a", "--server", "s", "--path", "/p"]);
    assert_eq!(failure.code(), "inventory_read_only");
    assert!(asked(&newer).is_empty());
}

#[test]
fn a_failed_probe_saves_the_site_and_its_groups_only_when_the_user_says_so() {
    let remote = || FakeRemote::healthy().failing_site("news", unknown_key());
    let args = [
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/srv/news",
        "--group",
        "qa",
    ];
    let fixture = Fixture::with(&sample()).reaching(remote());
    let (result, recorder) = fixture.run(&args, Some(true));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        recorder.asked,
        ["The test failed (ssh_host_key_unknown). Save site 'news' anyway? [y/N]"]
    );
    assert!(
        recorder.out.contains("--trust-new-host-key"),
        "{}",
        recorder.out
    );
    assert!(
        recorder
            .out
            .ends_with("Added site 'news'.\nIt joined 1 group: 'qa'.\n"),
        "{}",
        recorder.out
    );
    for answer in [Some(false), None] {
        let fixture = Fixture::with(&sample()).reaching(remote());
        let before = fixture.bytes();
        let (result, _) = fixture.run(&args, answer);
        let Err(failure) = result else {
            panic!("not saved for {answer:?}");
        };
        assert_eq!(failure.code(), "ssh_host_key_unknown");
        assert!(
            failure
                .to_string()
                .starts_with("site 'news' was not added: its test failed (ssh_host_key_unknown)"),
            "{failure}"
        );
        assert_eq!(fixture.bytes(), before, "nothing written for {answer:?}");
    }
}

#[test]
fn test_probes_the_selection_in_inventory_order() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&["test", "api", "-s", "shop", "--group", "qa"]);
    assert_eq!(asked(&fixture), ["site:shop", "site:api"]);
    assert!(
        recorder.out.ends_with("\n2 of 2 sites ready; 0 failed.\n"),
        "{}",
        recorder.out
    );
    let all = Fixture::with(&sample());
    all.ok(&["test", "--all-sites", "-j", "1"]);
    assert_eq!(asked(&all), ["site:shop", "site:blog", "site:api"]);
    let server = Fixture::with(&sample());
    server.ok(&["test", "--server", "us-1", "--trust-new-host-key"]);
    assert_eq!(asked(&server), ["site:api+trust"]);
}

#[test]
fn test_warns_about_parts_of_the_selection_without_sites() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&["test", "shop", "-g", "empty"]);
    assert!(
        recorder.err.contains("group 'empty' has no sites"),
        "{}",
        recorder.err
    );
    let text = recorder.err;
    let recorder = fixture.ok(&["test", "shop", "-g", "empty", "--json"]);
    assert_eq!(recorder.err, text, "warnings stay on stderr with --json");
    let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
    assert_eq!(json["warnings"][0], "group 'empty' has no sites");
    assert_eq!(json["ok"], true);
    assert_eq!(json["sites"][0]["site"], "shop");
}

#[test]
fn test_fails_when_any_probe_fails_after_reporting_all() {
    let fixture = Fixture::with(&sample())
        .reaching(FakeRemote::healthy().failing_site("blog", unreachable()));
    let (failure, recorder) = fixture.fails(&["test", "--server", "eu-1"]);
    assert_eq!(failure.code(), "ssh_unreachable");
    assert_eq!(failure.to_string(), "1 of 2 sites failed the test");
    assert!(recorder.out.contains("Site 'shop'"), "{}", recorder.out);
    assert!(
        recorder.out.contains("  ✗ ssh_unreachable"),
        "{}",
        recorder.out
    );
    let (failure, _) = fixture.fails(&["test", "blog"]);
    assert_eq!(
        failure.to_string(),
        "site 'blog' failed its test (ssh_unreachable)"
    );
    let (result, recorder) = fixture.run(&["test", "blog", "--json"], None);
    assert!(result.is_err());
    let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("one document");
    assert_eq!(json["sites"][0]["error"]["code"], "ssh_unreachable");
}

#[test]
fn unknown_targets_name_the_flag_typed_and_connect_nowhere() {
    let fixture = Fixture::with(&sample());
    let problems = |args: &[&str]| -> Vec<String> {
        let (failure, _) = fixture.fails(args);
        let Failure::Sites(error) = failure else {
            panic!("a library refusal");
        };
        error
            .problems()
            .iter()
            .map(|problem| format!("{}: {}", problem.location, problem.message))
            .collect()
    };
    let found = problems(&[
        "test", "nope", "-s", "gone", "-g", "nogroup", "--server", "x",
    ]);
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found[0].starts_with("<ID>: "), "{found:?}");
    assert!(found[1].starts_with("--site: "), "{found:?}");
    assert!(found[2].starts_with("--group: "), "{found:?}");
    assert!(found[3].starts_with("--server: "), "{found:?}");
    let empty = problems(&["test", "-g", "empty"]);
    assert!(
        empty.contains(&"--group: group 'empty' has no sites".to_string()),
        "{empty:?}"
    );
    assert!(asked(&fixture).is_empty());
    let (result, recorder) = fixture.run(&["test", "nope", "--json"], None);
    assert!(result.is_err());
    let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON error");
    assert_eq!(json["error"]["problems"][0]["location"], "<ID>");
}

#[test]
fn test_needs_a_target_and_a_sane_job_count() {
    assert_eq!(
        parse_error(&["test"]),
        Some(clap::error::ErrorKind::MissingRequiredArgument)
    );
    for jobs in ["0", "33", "x"] {
        assert_eq!(
            parse_error(&["test", "shop", "-j", jobs]),
            Some(clap::error::ErrorKind::ValueValidation),
            "-j {jobs}"
        );
    }
    let SiteAction::Test(args) = parse(&["test", "shop"]).action else {
        panic!("test");
    };
    assert_eq!(args.jobs.get(), 4);
    let SiteAction::Test(args) = parse(&["test", "--all-sites", "--jobs", "32"]).action else {
        panic!("test");
    };
    assert_eq!(args.jobs.get(), 32);
    assert!(parse(&["test", "shop", "--json"]).json());
}

// ── the WordPress user (plan P4.6) ───────────────────────────────────────

#[test]
fn wp_user_and_no_wp_user_conflict() {
    for args in [
        &[
            "add",
            "x",
            "--server",
            "e",
            "--path",
            "/p",
            "--wp-user",
            "a",
            "--no-wp-user",
        ][..],
        &["edit", "x", "--no-wp-user", "--wp-user", "a"][..],
    ] {
        assert_eq!(
            parse_error(args),
            Some(clap::error::ErrorKind::ArgumentConflict),
            "{args:?}"
        );
    }
    assert_eq!(
        parse_error(&["edit", "x", "--no-wp-user=yes"]),
        Some(clap::error::ErrorKind::TooManyValues),
        "a switch"
    );
}

#[test]
fn wp_user_round_trips_through_add_edit_and_unset() {
    let fixture = Fixture::with(&sample());
    // `false` is a login: only `--no-wp-user` means none.
    fixture.ok(&["add", "x", "--server", "eu-1", "--path", "/p", "--no-test"]);
    fixture.ok(&["edit", "x", "--wp-user", "false"]);
    assert_eq!(
        fixture.site("x").wp_user,
        Some(WpUser::Named("false".into()))
    );
    assert_eq!(site_json(&fixture, "x")["wp_user"], "false");
    let recorder = fixture.ok(&["edit", "x", "--no-wp-user"]);
    assert_eq!(recorder.out, "Updated site 'x': wp-user.\n");
    assert_eq!(fixture.site("x").wp_user, Some(WpUser::None));
    assert_eq!(site_json(&fixture, "x")["wp_user"], false);
    fixture.ok(&["edit", "x", "--wp-user", "7"]);
    assert_eq!(
        site_json(&fixture, "x")["wp_user"],
        "7",
        "an ID stays a string"
    );
    let recorder = fixture.ok(&["edit", "x", "--unset", "wp-user"]);
    assert_eq!(recorder.out, "Updated site 'x': wp-user.\n");
    assert_eq!(fixture.site("x").wp_user, None);
    assert!(site_json(&fixture, "x").get("wp_user").is_none());

    let added = Fixture::with(&sample());
    added.ok(&[
        "add",
        "y",
        "--server",
        "eu-1",
        "--path",
        "/p",
        "--no-test",
        "--no-wp-user",
    ]);
    assert_eq!(added.site("y").wp_user, Some(WpUser::None));
}

#[test]
fn an_empty_or_refused_wp_user_names_the_flag() {
    let fixture = Fixture::with(&sample());
    let (failure, _) = fixture.fails(&["edit", "shop", "--wp-user", ""]);
    assert_eq!(locations(&failure), ["--wp-user"]);
    assert!(
        failure
            .to_string()
            .ends_with("\n  to clear it: --unset wp-user"),
        "{failure}"
    );
    let (failure, _) = fixture.fails(&["edit", "shop", "--wp-user=-admin"]);
    assert_eq!(locations(&failure), ["--wp-user"]);
    let (failure, _) = fixture.fails(&["edit", "shop", "--no-wp-user", "--unset", "wp-user"]);
    assert_eq!(
        failure.to_string(),
        "--no-wp-user and --unset wp-user contradict each other: pass only one"
    );
}

/// The sample inventory with `shop`'s `wp_user` `false` and `blog`'s `ops`
/// (`api` unset).
fn with_wp_users() -> Inventory {
    let mut inventory = sample();
    for (id, wp_user) in [
        ("shop", WpUser::None),
        ("blog", WpUser::Named("ops".into())),
    ] {
        let mut site = inventory.site(id).expect("site").clone();
        site.wp_user = Some(wp_user);
        inventory.update_site(site).expect("valid site");
    }
    inventory
}

#[test]
fn list_and_show_name_the_wp_user_picked_or_none() {
    let fixture = Fixture::with(&with_wp_users());
    assert_eq!(
        fixture.ok(&["list"]).out,
        "ID    SERVER  PATH           URL  WP USER  NAME\n\
         shop  eu-1    /var/www/shop       none\n\
         blog  eu-1    /var/www/blog       ops\n\
         api   us-1    /var/www/api        picked\n"
    );
    for (id, row) in [
        ("shop", "  wp user      none "),
        ("blog", "  wp user      ops "),
        ("api", "  wp user      picked "),
    ] {
        let text = fixture.ok(&["show", id]).out;
        let line = text
            .lines()
            .find(|line| line.starts_with("  wp user "))
            .unwrap_or_else(|| panic!("{id}: no wp user row: {text}"));
        assert!(line.starts_with(row), "{id}: {line}");
        let from = if id == "api" { "built-in" } else { "site" };
        assert!(line.ends_with(&format!(" {from}")), "{id}: {line}");
    }
}

use crate::commands::remote::check::{WarningSummary, WpUserSummary};
use crate::commands::remote::tests::summary;

/// `summary()` with `wp_user`, `wp_user_off` and `warnings` replaced.
fn found(
    wp_user: Option<WpUserSummary>,
    off: bool,
    warnings: Vec<WarningSummary>,
) -> crate::commands::remote::check::SiteSummary {
    let mut found = summary();
    found.wp_user = wp_user;
    found.wp_user_off = off;
    found.warnings = warnings;
    found
}

#[test]
fn test_shows_the_wordpress_user_each_site_acts_as() {
    let configured = WpUserSummary {
        id: 7,
        login: Some("ops".into()),
        source: "configured",
    };
    let missing =
        crate::commands::remote::check::warning(&apvm_sites::wp::ProbeWarning::WpUserMissing);
    let remote = FakeRemote::healthy()
        .finding("shop", found(None, true, Vec::new()))
        .finding("blog", found(Some(configured), false, Vec::new()))
        .finding("api", found(None, false, vec![missing]));
    let fixture = Fixture::with(&with_wp_users()).reaching(remote);
    let recorder = fixture.ok(&["test", "--all-sites"]);
    let text = &recorder.out;
    for shown in [
        "  WordPress user  none (wp_user: false)\n",
        "  WordPress user  ops (#7, wp_user)\n",
        "  WordPress user  none\n",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    // A missing user is a warning with its remedies; the test passes.
    assert!(
        text.contains("  warn  no WordPress user may act on plugins"),
        "{text}"
    );
    assert!(
        text.contains(
            "    or run plugin changes without a WordPress user: apvm site edit api --no-wp-user\n"
        ),
        "{text}"
    );
    assert!(
        text.ends_with("\n3 of 3 sites ready; 0 failed.\n"),
        "{text}"
    );

    let picked = Fixture::with(&sample());
    let text = picked.ok(&["test", "api"]).out;
    assert!(
        text.contains("  WordPress user  admin (#1, picked)\n"),
        "{text}"
    );

    let recorder = fixture.ok(&["test", "--all-sites", "--json"]);
    let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
    assert_eq!(json["ok"], true);
    let probes: Vec<&serde_json::Value> = json["sites"]
        .as_array()
        .expect("sites")
        .iter()
        .map(|site| &site["probe"]["wp_user"])
        .collect();
    assert_eq!(
        probes,
        [
            &serde_json::Value::Null,
            &serde_json::json!({"id": 7, "login": "ops", "source": "configured"}),
            &serde_json::Value::Null,
        ]
    );
    assert_eq!(
        json["sites"][2]["probe"]["warnings"][0]["code"],
        "wp_user_missing"
    );
}

#[test]
fn test_fails_on_an_invalid_wp_user_with_its_remedies() {
    let invalid = apvm_sites::Error::Probe(Box::new(apvm_sites::wp::ProbeFailure::WpUserInvalid {
        user: "ops".into(),
        reason: apvm_sites::wp::probe::WpUserRefusal::Unknown {
            message: Some("Error: Invalid user ID, email or login: 'ops'".into()),
        },
    }));
    let fixture = Fixture::with(&with_wp_users())
        .reaching(FakeRemote::healthy().failing_site("blog", invalid));
    let (failure, recorder) = fixture.fails(&["test", "blog"]);
    assert_eq!(failure.code(), "wp_user_invalid");
    assert_eq!(
        failure.to_string(),
        "site 'blog' failed its test (wp_user_invalid)"
    );
    let text = &recorder.out;
    assert!(
        text.contains("  ✗ wp_user_invalid: the site's wp_user 'ops' is not a WordPress user"),
        "{text}"
    );
    assert!(
        text.contains(
            "    or let apvm pick one on every run: apvm site edit blog --unset wp-user\n"
        ),
        "{text}"
    );
    let (_, recorder) = fixture.run(&["test", "blog", "--json"], None);
    let json: serde_json::Value = serde_json::from_str(&recorder.out).expect("one document");
    let error = &json["sites"][0]["error"];
    assert_eq!(error["code"], "wp_user_invalid");
    assert_eq!(error["remedies"].as_array().map(Vec::len), Some(2));
}

// ── unlock ───────────────────────────────────────────────────────────────

#[test]
fn unlock_parses_and_reaches_the_sites_lock() {
    use crate::commands::site::unlock::Unlocked;
    use crate::commands::site::unlock::tests::FakeLocks;
    let locks = FakeLocks::held("held by 'a@b' (uid 33)", Unlocked::Removed);
    let fixture =
        Fixture::with(&sample()).reaching(FakeRemote::healthy().with_locks(locks.clone()));
    let recorder = fixture.ok(&["unlock", "shop", "-y"]);
    assert_eq!(
        recorder.out,
        "Site 'shop' is locked: held by 'a@b' (uid 33).\nRemoved the lock of site 'shop'.\n"
    );
    assert_eq!(locks.calls(), ["holder:shop", "unlock:shop:7"]);
    // The inventory is only read.
    assert_eq!(fixture.load(), sample());
    assert_eq!(
        parse_error(&["unlock"]),
        Some(clap::error::ErrorKind::MissingRequiredArgument)
    );
}

#[test]
fn an_empty_list_says_how_to_add_one_but_a_filter_without_a_match_does_not() {
    let fixture = Fixture::with(&Inventory::new());
    let text = fixture.ok(&["list"]).out;
    let doc: serde_json::Value =
        serde_json::from_str(&fixture.ok(&["list", "--json"]).out).expect("JSON");
    assert_eq!(
        doc["notices"],
        serde_json::json!([{"kind": "hint", "message": text.trim_end()}])
    );
    let fixture = Fixture::with(&sample());
    let out = fixture.ok(&["list", "--group", "empty", "--json"]).out;
    assert_eq!(out, "{\n  \"schema\": 1,\n  \"sites\": []\n}\n");
}

#[test]
fn test_json_holds_the_remedies_of_warnings_and_keeps_those_of_errors_in_their_field() {
    let mut found = crate::commands::remote::tests::summary();
    found.wp_user = None;
    found.warnings.push(crate::commands::remote::check::warning(
        &apvm_sites::wp::ProbeWarning::WpUserMissing,
    ));
    let fixture = Fixture::with(&sample()).reaching(
        FakeRemote::healthy()
            .finding("shop", found)
            .failing_site("blog", unreachable()),
    );
    let (_, text) = fixture.run(&["test", "shop", "blog"], None);
    let (_, recorder) = fixture.run(&["test", "shop", "blog", "--json"], None);
    let doc: serde_json::Value = serde_json::from_str(&recorder.out).expect("JSON");
    let hints = doc["notices"].as_array().expect("notices");
    assert_eq!(hints.len(), 2, "{doc}");
    for (hint, flag) in hints.iter().zip(["--wp-user <", "--no-wp-user"]) {
        assert_eq!(hint["kind"], "hint");
        let message = hint["message"].as_str().expect("a message");
        assert!(message.contains(flag), "{message}");
        assert!(text.out.contains(&format!("    {message}\n")), "{message}");
    }
    let remedies = doc["sites"][1]["error"]["remedies"].as_array();
    assert!(
        remedies.is_some_and(|remedies| !remedies.is_empty()),
        "{doc}"
    );
}

#[test]
fn test_json_says_what_a_site_without_file_mods_needs() {
    let mut found = crate::commands::remote::tests::summary();
    found.wordpress.disallow_file_mods = true;
    let fixture = Fixture::with(&sample()).reaching(FakeRemote::healthy().finding("shop", found));
    let advice = "disallowed (DISALLOW_FILE_MODS): installs and removals need --allow-file-mods";
    let text = fixture.ok(&["test", "shop"]).out;
    assert!(
        text.lines()
            .any(|line| line.starts_with("  file mods ") && line.ends_with(advice)),
        "{text}"
    );
    let out = fixture.ok(&["test", "shop", "--json"]).out;
    let doc: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    assert_eq!(
        doc["notices"],
        serde_json::json!([{"kind": "hint", "message": format!("file mods {advice}")}])
    );
    // A site that allows them: nothing to say.
    let out = fixture.ok(&["test", "blog", "--json"]).out;
    let doc: serde_json::Value = serde_json::from_str(&out).expect("JSON");
    assert!(doc.get("notices").is_none(), "{doc}");
}

// ── the order of the two streams ─────────────────────────────────────────

/// All that `apvm site <args>` tells, in order, as a terminal (or `2>&1`)
/// shows it; its question is an `ASKED` line, answered with a no.
fn told(fixture: &Fixture, args: &[&str]) -> String {
    let command = parse(args);
    let told = std::cell::RefCell::new(String::new());
    let mut out = |text: &str| told.borrow_mut().push_str(text);
    let mut err = |text: &str| told.borrow_mut().push_str(text);
    let mut ask = |_: &str| {
        told.borrow_mut().push_str("ASKED\n");
        Ok(Some(false))
    };
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        ask: &mut ask,
        notices: Vec::new(),
    };
    // Whether it fails is not what is looked at.
    let _ = block_on(command.run(&fixture.path, &mut console, &fixture.remote));
    told.into_inner()
}

/// `site add news`, not tested, in two groups named in another order than
/// the inventory's, with the deprecated ownership policy.
const ADD_NEWS: [&str; 11] = [
    "add",
    "news",
    "--server",
    "us-1",
    "--path",
    "/srv/news",
    "--group",
    "empty,qa",
    "--ownership",
    "mirror-root",
    "--no-test",
];

/// The line that warns about the deprecated policy.
fn mirror_root_line() -> String {
    format!("{}\n", crate::status::warn_line(MIRROR_ROOT_WARNING))
}

#[test]
fn as_text_the_deprecation_follows_the_result_and_with_json_precedes_it() {
    let warning = mirror_root_line();
    for (args, result) in [
        (
            &ADD_NEWS[..],
            "Added site 'news'.\nIt joined 2 groups: 'empty', 'qa'.\n",
        ),
        (
            &[
                "edit",
                "blog",
                "--ownership",
                "mirror-root",
                "--group",
                "qa",
            ],
            "Updated site 'blog': ownership, groups.\nIt joined 1 group: 'qa'.\n",
        ),
    ] {
        let shown = told(&Fixture::with(&sample()), args);
        assert_eq!(shown, format!("{result}{warning}"));
        let fixture = Fixture::with(&sample());
        let shown = told(&fixture, &[args, &["--json"]].concat());
        assert!(
            shown.starts_with(&format!("{warning}{{\n")),
            "{args:?}: {shown}"
        );
    }
}

// ── the `--json` documents of the changes ────────────────────────────────

/// The record of `id` as `site show --json` prints it.
fn shown(fixture: &Fixture, id: &str) -> serde_json::Value {
    fixture.ok(&["show", id, "--json"]).document()["site"].take()
}

/// [`ADD_NEWS`], tested first, with `--json`.
fn add_news_json() -> Vec<&'static str> {
    [&ADD_NEWS[..10], &["--json"]].concat()
}

/// A fixture whose site `news` fails its probe, ssh having refused the
/// server's host certificate and recorded its key: a report, advice and a
/// key to tell.
fn failing() -> Fixture {
    let remote = FakeRemote::healthy()
        .failing_site("news", unreachable())
        .recording("h")
        .refusing_certificate("Certificate invalid: expired");
    Fixture::with(&sample()).reaching(remote)
}

/// The report of the failed probe of [`failing`], as text mode prints it.
fn failing_report() -> String {
    let (_, recorder) = failing().run(&ADD_NEWS[..10], None);
    assert!(recorder.out.contains("✗ ssh_unreachable"));
    recorder.out
}

/// Another process adds a site `news` to the inventory `path`.
fn take_news(path: &Path) {
    io::update(path, |inventory| {
        inventory.add_site(Site::new("news", "eu-1", "/theirs"))
    })
    .expect("concurrent edit");
}

/// Another process removes the group `empty` from the inventory `path`.
fn drop_empty_group(path: &Path) {
    io::update(path, |inventory| inventory.remove_group("empty").map(drop))
        .expect("concurrent edit");
}

#[test]
fn add_json_holds_the_saved_site_its_groups_and_its_test() {
    let fixture = Fixture::with(&sample());
    let recorder = fixture.ok(&add_news_json());
    let doc = recorder.document();
    assert_eq!((&doc["ok"], &doc["added"]), (&true.into(), &true.into()));
    assert_eq!(doc["site"], shown(&fixture, "news"));
    // Joined in the order named, listed in the inventory's.
    assert_eq!(doc["joined"], serde_json::json!(["empty", "qa"]));
    assert_eq!(doc["site"]["groups"], serde_json::json!(["qa", "empty"]));
    // The test is the item `site test` prints for it.
    let test = fixture.ok(&["test", "news", "--json"]).document()["sites"][0].take();
    assert_eq!(doc["test"], test);
    assert_eq!(recorder.notice_kinds(), [MIRROR_ROOT_DEPRECATED]);
    // Nothing was asked, so stderr has the warning only, not the report.
    assert_eq!(recorder.err, mirror_root_line());
}

#[test]
fn add_json_without_a_test_has_a_null_one() {
    let fixture = Fixture::with(&sample());
    let args = [
        "add",
        "news",
        "--server",
        "us-1",
        "--path",
        "/p",
        "--no-wp-user",
    ];
    let recorder = fixture.ok(&[&args[..], &["--no-test", "--json"]].concat());
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "ok": true, "added": true,
            "site": {"id": "news", "server": "us-1", "path": "/p", "wp_user": false,
                "groups": []},
            "joined": [], "test": null})
    );
    assert_eq!(recorder.err, "");
    assert!(asked(&fixture).is_empty());
}

#[test]
fn add_json_keeps_the_advice_of_a_passed_probe() {
    let mut found = crate::commands::remote::tests::summary();
    found.wordpress.disallow_file_mods = true;
    let fixture = Fixture::with(&sample()).reaching(FakeRemote::healthy().finding("news", found));
    let recorder = fixture.ok(&add_news_json());
    assert_eq!(recorder.notice_kinds(), [HINT, MIRROR_ROOT_DEPRECATED]);
    let doc = recorder.document();
    let advice = doc["notices"][0]["message"].as_str().expect("a message");
    assert!(advice.contains("--allow-file-mods"), "{advice}");
}

#[test]
fn add_json_of_a_failed_probe_that_is_not_saved_says_so_once() {
    // Declined, or nobody to ask.
    for answer in [Some(false), None] {
        let fixture = failing();
        let before = fixture.bytes();
        let (result, recorder) = fixture.run(&add_news_json(), answer);
        assert_eq!(result.map_err(|f| f.code()), Err("ssh_unreachable"));
        let doc = recorder.document();
        assert_eq!((&doc["ok"], &doc["added"]), (&false.into(), &false.into()));
        // The site asked for, in no group: it joined none.
        assert_eq!(
            doc["site"],
            serde_json::json!({"id": "news", "server": "us-1", "path": "/srv/news",
                "ownership": "mirror-root", "groups": []})
        );
        assert_eq!(doc["joined"], serde_json::json!([]));
        assert_eq!(doc["test"]["error"]["code"], "ssh_unreachable");
        assert_eq!(doc.get("error"), None, "its reason is in `test`");
        // The certificate's advice, then what to do; no policy was saved.
        assert_eq!(recorder.notice_kinds(), [HINT, HINT]);
        let message = |at: usize| doc["notices"][at]["message"].to_string();
        assert!(message(0).contains("Certificate invalid"), "{doc}");
        assert!(message(1).contains("--no-test"), "{doc}");
        assert_eq!(recorder.err, failing_report(), "{answer:?}");
        assert_eq!(fixture.bytes(), before, "nothing written for {answer:?}");
    }
}

#[test]
fn add_json_of_a_failed_probe_saved_anyway_warns_in_the_order_told() {
    let fixture = failing();
    let (result, recorder) = fixture.run(&add_news_json(), Some(true));
    assert!(result.is_ok(), "{result:?}");
    let doc = recorder.document();
    assert_eq!((&doc["ok"], &doc["added"]), (&true.into(), &true.into()));
    assert_eq!(doc["test"]["ok"], false);
    assert_eq!(doc["site"], shown(&fixture, "news"));
    assert_eq!(doc["joined"], serde_json::json!(["empty", "qa"]));
    assert_eq!(
        recorder.notice_kinds(),
        [HINT, "saved_untested", MIRROR_ROOT_DEPRECATED]
    );
    let warnings = recorder.err.strip_prefix(&failing_report());
    assert_eq!(warnings.map(|text| text.lines().count()), Some(2));
}

#[test]
fn add_json_shows_the_report_before_it_asks() {
    let told = told(&failing(), &add_news_json());
    let expected = format!("{}ASKED\n{{\n", failing_report());
    assert!(told.starts_with(&expected), "{told}");
}

#[test]
fn add_json_refused_before_connecting_is_one_error_document() {
    let fixture = Fixture::with(&sample());
    let base = ["add", "news", "--server", "us-1", "--path", "/p", "--json"];
    for (extra, location, hint) in [
        (&["--timeout", "0"][..], Some("--timeout"), None),
        // An unknown group refuses the site.
        (&["--group", "qa,nope"], None, Some("apvm group list")),
        (
            &["--run-as", "root"],
            Some("--run-as"),
            Some("--allow-root"),
        ),
        (&["--wp-user", " ops"], Some("--wp-user"), None),
    ] {
        let (_, recorder) = fixture.fails(&[&base[..], extra].concat());
        let doc = recorder.document();
        assert_eq!(doc["error"]["code"], "invalid_input", "{extra:?}");
        let problems = &doc["error"]["problems"];
        assert_eq!(problems[0]["location"].as_str(), location, "{doc}");
        let kinds = if hint.is_some() { vec![HINT] } else { vec![] };
        assert_eq!(recorder.notice_kinds(), kinds, "{doc}");
        let told = doc["notices"][0]["message"].as_str().unwrap_or_default();
        assert!(told.contains(hint.unwrap_or_default()), "{doc}");
        assert_eq!(recorder.err, "", "{extra:?}");
    }
    assert!(asked(&fixture).is_empty());
}

#[test]
fn add_json_failures_after_the_question_are_one_error_document() {
    /// What ends the run while its question is open.
    #[derive(Clone, Copy, Debug)]
    enum End {
        /// The question cannot be asked.
        NoQuestion,
        /// Another process changes the inventory.
        Edit(fn(&Path)),
    }
    // The advice and the key that ssh recorded are kept, in the report's
    // words; nothing was saved, so nothing says it was.
    for (end, code) in [
        (End::NoQuestion, "confirmation_required"),
        (End::Edit(take_news), "invalid_input"),
        (End::Edit(drop_empty_group), "invalid_input"),
    ] {
        let fixture = failing();
        let command = parse(&add_news_json());
        let mut recorder = Recorder::new();
        let result = recorder.run_asking(
            |_| match end {
                End::NoQuestion => Err(std::io::Error::other("no tty")),
                End::Edit(edit) => {
                    edit(&fixture.path);
                    Ok(Some(true))
                }
            },
            |console| block_on(command.run(&fixture.path, console, &fixture.remote)),
        );
        assert_eq!(result.map_err(|f| f.code()), Err(code), "{end:?}");
        let doc = recorder.document();
        assert_eq!(doc["error"]["code"], code);
        assert_eq!(doc.get("added"), None);
        // An edit's refusal has its own remedy, told last.
        let edited = matches!(end, End::Edit(_));
        let kinds = [
            &[HINT, "host_key_trusted"][..],
            &[HINT][..usize::from(edited)],
        ]
        .concat();
        assert_eq!(recorder.notice_kinds(), kinds, "{end:?}: {doc}");
        let key = doc["notices"][1]["message"].as_str().expect("the key");
        let report = failing_report();
        assert!(report.contains(&format!("  host key  {key}\n")), "{key}");
        // The report is on stderr, so the key is not told there again.
        let after = recorder.err.strip_prefix(&report).expect("the report");
        assert_eq!(after.lines().count(), usize::from(edited), "{after}");
        let ours = fixture.load().site("news").map(|site| site.path.clone());
        assert_ne!(ours.as_deref(), Some("/srv/news"), "{end:?}");
    }
}

#[test]
fn add_json_tells_a_trusted_key_when_the_save_after_a_passed_probe_is_refused() {
    let recording = || FakeRemote::healthy().recording("h");
    let not_saving = || FakeRemote::healthy().not_saving_keys();
    let args = [&add_news_json()[..], &["--trust-new-host-key"]].concat();
    for (remote, edit, said) in [
        (
            recording(),
            take_news as fn(&Path),
            "trusted the new key of h and recorded it in ~/.ssh/known_hosts",
        ),
        (
            not_saving(),
            drop_empty_group,
            "a new host key was trusted for this run only",
        ),
    ] {
        let fixture = Fixture::with(&sample());
        let path = fixture.path.clone();
        let fixture = fixture.reaching(remote.meanwhile(move || edit(&path)));
        let (result, recorder) = fixture.run(&args, None);
        assert_eq!(result.map_err(|f| f.code()), Err("invalid_input"));
        let doc = recorder.document();
        assert_eq!(recorder.notice_kinds(), ["host_key_trusted", HINT]);
        let message = doc["notices"][0]["message"].as_str().expect("a message");
        assert!(message.starts_with(said), "{message}");
        // The report was shown nowhere, so stderr tells it too.
        assert!(recorder.err.ends_with(&format!("{message}\n")));
        assert_eq!(recorder.err.lines().count(), 1, "{}", recorder.err);
    }
    // Saved: the document has it in `test`, and no notice.
    let recorder = Fixture::with(&sample()).reaching(recording()).ok(&args);
    let doc = recorder.document();
    assert_eq!(
        doc["test"]["host_keys"]["recorded"],
        serde_json::json!(["h"])
    );
    assert_eq!(recorder.notice_kinds(), [MIRROR_ROOT_DEPRECATED]);
}

#[test]
fn edit_json_holds_the_saved_site_and_what_changed() {
    let mut inventory = everything_set();
    inventory
        .add_group(Group::new("late", Vec::new()))
        .expect("valid group");
    let fixture = Fixture::with(&inventory);
    let args = [
        "edit",
        "shop",
        "--server",
        "us-1",
        "--no-wp-user",
        "--allow-root",
        "--unset",
        "url",
        // It is in `qa` already.
        "--group",
        "late,qa,empty",
        "--json",
    ];
    let recorder = fixture.ok(&args);
    let doc = recorder.document();
    // As `--unset` names them, in the order of the text; root was allowed
    // already.
    assert_eq!(
        doc["changed"],
        serde_json::json!(["server", "url", "wp-user", "groups"])
    );
    assert_eq!(doc["joined"], serde_json::json!(["late", "empty"]));
    assert_eq!(
        doc["site"]["groups"],
        serde_json::json!(["qa", "empty", "late"])
    );
    assert_eq!(doc["site"]["wp_user"], false);
    assert_eq!(doc["site"], shown(&fixture, "shop"));
    assert_eq!(recorder.notice_kinds(), [""; 0]);
    // Again: nothing changes.
    let before = fixture.bytes();
    let recorder = fixture.ok(&args);
    let site = shown(&fixture, "shop");
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "changed": [], "site": site, "joined": []})
    );
    assert_eq!(recorder.err, "");
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn every_unset_value_is_the_name_in_changed() {
    for field in unset_values() {
        let fixture = Fixture::with(&everything_set());
        let recorder = fixture.ok(&["edit", "shop", "--unset", &field, "--json"]);
        assert_eq!(recorder.document()["changed"], serde_json::json!([field]));
    }
}

#[test]
fn edit_json_that_is_refused_is_one_error_document() {
    let fixture = Fixture::with(&sample());
    for (args, says, hint) in [
        (
            &["edit", "nope", "--name", "n"][..],
            "site 'nope' does not exist",
            Some("'apvm site list' shows the sites"),
        ),
        (
            &["edit", "blog", "--name", "n", "--group", "nope"],
            "group 'nope' does not exist",
            Some("'apvm group list' shows the groups"),
        ),
        (
            &["edit", "blog", "--wp-user", ""],
            "--wp-user",
            Some("to clear it: --unset wp-user"),
        ),
        (
            &["edit", "blog", "--no-wp-user", "--unset", "wp-user"],
            "contradict each other",
            None,
        ),
    ] {
        let (_, recorder) = fixture.fails(&[args, &["--json"]].concat());
        let doc = recorder.document();
        assert_eq!(doc["error"]["code"], "invalid_input");
        let message = doc["error"]["message"].as_str().expect("a message");
        assert!(message.contains(says), "{message}");
        assert_eq!(doc["notices"][0]["message"].as_str(), hint, "{args:?}");
    }
}

#[test]
fn remove_json_names_what_went() {
    let mut inventory = sample();
    inventory
        .add_group(Group::new("prod", owned(&["shop"])))
        .expect("valid group");
    let fixture = Fixture::with(&inventory);
    assert_eq!(
        fixture.ok(&["remove", "shop", "-y", "--json"]).document(),
        serde_json::json!({"schema": 1, "removed": {"site": "shop", "groups": ["qa", "prod"]}})
    );
    // Confirmed on a terminal: the same document, and the list is empty.
    let (result, recorder) = fixture.run(&["remove", "blog", "--json"], Some(true));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(recorder.asked.len(), 1);
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "removed": {"site": "blog", "groups": []}})
    );
    assert_eq!(recorder.err, "");
    assert_eq!(fixture.load().sites().len(), 1);
}

#[test]
fn a_removal_that_does_not_happen_is_one_document_too() {
    let fixture = Fixture::with(&sample());
    let before = fixture.bytes();
    let (result, recorder) = fixture.run(&["remove", "shop", "--json"], Some(false));
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(
        recorder.document(),
        serde_json::json!({"schema": 1, "operation": "site remove", "aborted": true, "ok": true})
    );
    assert_eq!(recorder.err, "Aborted. Nothing changed.\n");
    assert_eq!(fixture.bytes(), before);
    // Refused: nobody to ask, and an unknown site (its remedy is a hint).
    for (id, code, kinds) in [
        ("shop", "confirmation_required", &[][..]),
        ("nope", "invalid_input", &[HINT]),
    ] {
        let (_, recorder) = fixture.fails(&["remove", id, "--json"]);
        assert_eq!(recorder.document()["error"]["code"], code);
        assert_eq!(recorder.notice_kinds(), kinds);
    }
}
