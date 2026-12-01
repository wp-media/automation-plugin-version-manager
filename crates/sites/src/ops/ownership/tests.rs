//! The ownership step's pure parts: goldens of every statement, the
//! listing and owner readers, the ladder table, the root rung's
//! preconditions, the policies, entries and messages; and [`LIST`] run
//! through this machine's `sh`, `find` and `sed` on real trees.

use super::script::{self, LIST, ListKind};
use super::*;
use crate::error::Code;
use crate::remote::FileMode;
use crate::remote::fake::FakeStep;
use crate::remote::{Account, AccountName};
use crate::wp::PluginStatus;

/// The plugins directory of the tests.
const PLUGINS: &str = "/var/www/a b/wp-content/plugins";

/// The entry `name` under [`PLUGINS`].
///
/// # Arguments
///
/// * `name` - The folder or file
fn entry(name: &str) -> PluginEntry {
    PluginEntry::new(PLUGINS, name).unwrap()
}

/// The expected ownership of a `www-data` (33:33) plugins dir of `mode`.
///
/// # Arguments
///
/// * `mode` - The plugins directory's mode
fn expected(mode: u32) -> Expected {
    let named = |id, name: &str| Account::new(id, Some(AccountName::new(name).unwrap()));
    Expected::of(&Reference {
        owner: named(33, "www-data"),
        group: named(33, "www-data"),
        mode: FileMode::new(mode).unwrap(),
    })
}

/// A step output.
///
/// # Arguments
///
/// * `status` - Its exit status
/// * `stdout` - What it printed
/// * `stderr` - Its messages
fn out(status: i32, stdout: &str, stderr: &str) -> StepOutput {
    let step = FakeStep::status(status, stdout, stderr);
    StepOutput {
        status: step.status,
        stdout: step.stdout,
        stderr: step.stderr,
        stderr_truncated: false,
    }
}

/// A listing of `count` entries named `e0…`, at most 20 shown.
///
/// # Arguments
///
/// * `count` - How many
fn found(count: u64) -> Listing {
    Listing {
        count,
        entries: (0..count.min(20)).map(|i| format!("e{i}")).collect(),
        error: None,
    }
}

/// Findings: owner, group, then bits (`None`: owner/group check).
///
/// # Arguments
///
/// * `owner` - Foreign-owned entries
/// * `group` - Group-only offenders
/// * `bits` - Missing bits (dirs) for a full check
fn findings(owner: u64, group: u64, bits: Option<u64>) -> Findings {
    Findings {
        owner: found(owner),
        group: found(group),
        dirs: bits.map(found),
        files: bits.map(|_| found(0)),
        open: bits.map(|_| found(0)),
    }
}

/// The facts of a `sudo -u U -g G` identity that owns the files.
fn owner_facts() -> LadderFacts {
    LadderFacts {
        identity_owns: true,
        group_member: Some(true),
        root: Some(RootAccess::Sudo),
    }
}

/// Both rungs allowed (`mirror-root` with repair).
const ROOT: Allowed = Allowed {
    repair: true,
    root: true,
};

/// Repairs without root (`mirror`).
const MIRROR: Allowed = Allowed {
    repair: true,
    root: false,
};

#[test]
fn expected_bits_come_from_the_plugins_dir_mode() {
    let cases = [
        (0o2775, 0o2070, 0o060),
        (0o755, 0o050, 0o040),
        (0o750, 0o050, 0o040),
        (0o700, 0, 0),
        (0o777, 0o070, 0o060),
        (0o6775, 0o2070, 0o060),
        (0o1777, 0o070, 0o060),
    ];
    for (mode, dirs, files) in cases {
        let expected = expected(mode);
        assert_eq!(
            (expected.dir_bits, expected.file_bits),
            (dirs, files),
            "{mode:o}"
        );
        assert_eq!(expected.owner, OwnerIds { uid: 33, gid: 33 });
    }
}

#[test]
fn group_modes_cover_every_bit_combination() {
    assert_eq!(script::group_mode(0), None);
    assert_eq!(
        script::group_mode(0o007),
        None,
        "other bits are never added"
    );
    assert_eq!(script::group_mode(0o2070), Some("g+rwxs"));
    assert_eq!(script::group_mode(0o070), Some("g+rwx"));
    assert_eq!(script::group_mode(0o060), Some("g+rw"));
    assert_eq!(script::group_mode(0o050), Some("g+rx"));
    assert_eq!(script::group_mode(0o040), Some("g+r"));
    assert_eq!(script::group_mode(0o2000), Some("g+s"));
    assert_eq!(script::group_mode(0o2050), Some("g+rxs"));
    for bits in 0..0o10000_u32 {
        let mode = script::group_mode(bits & 0o2070);
        let mut want = String::new();
        for (bit, c) in [(0o040, 'r'), (0o020, 'w'), (0o010, 'x'), (0o2000, 's')] {
            if bits & bit != 0 {
                want.push(c);
            }
        }
        let want = (!want.is_empty()).then(|| format!("g+{want}"));
        assert_eq!(mode.map(str::to_string), want, "{bits:o}");
    }
}

#[test]
fn check_goldens_use_numeric_ids_and_the_constant_script() {
    let sudo = Identity::sudo("www-data", Some("www-data")).unwrap();
    let expected = expected(0o2775);
    let rendered: Vec<String> = script::list_kinds(true)
        .into_iter()
        .map(|kind| script::list(&sudo, &entry("akismet"), &expected, kind).render())
        .collect();
    let head = format!(
        "sudo -n -u 'www-data' -g 'www-data' -- env -u BASH_ENV -u ENV -u CDPATH sh -c {LIST} sh"
    );
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    assert_eq!(
        rendered,
        [
            format!("{head} owner {path} 33 33 '0000'"),
            format!("{head} group {path} 33 33 '0000'"),
            format!("{head} dirs {path} 33 33 '2070'"),
            format!("{head} files {path} 33 33 '0060'"),
            format!("{head} open {path} 33 33 '0000'"),
        ]
    );
    assert_eq!(
        script::list_kinds(false),
        [ListKind::Owner, ListKind::Group]
    );
    // Constant text: no quote inside, data only as positional parameters.
    assert!(!LIST[1..LIST.len() - 1].contains('\''));
    for part in [
        r#"! -uid "$u""#,
        r#"-uid "$u" ! -gid "$g""#,
        r#"-type d ! -perm "-$m""#,
        r#"-type f ! -perm "-$m""#,
        "-perm -0002 ! -type l",
        r#"find "$t" "$@" -print"#,
        r#"sed -n -e 1,20p -e "\$=""#,
    ] {
        assert!(LIST.contains(part), "{part}");
    }
    assert!(!LIST.contains("-user"), "names never stand in for ids");
}

#[test]
fn repair_goldens_are_adjacent_guarded_and_numeric() {
    let sudo = Identity::sudo("ftpuser", None).unwrap();
    let akismet = entry("akismet");
    assert_eq!(
        script::chgrp(&sudo, &akismet, 33).render(),
        "sudo -n -u 'ftpuser' -- chgrp -R -h -- +33 '/var/www/a b/wp-content/plugins/akismet'"
    );
    let chmods: Vec<String> =
        script::chmods(&Identity::Login, &akismet, &expected(0o2775), (true, true))
            .iter()
            .map(Statement::render)
            .collect();
    assert_eq!(
        chmods,
        [
            "find '/var/www/a b/wp-content/plugins/akismet' -type d -exec chmod g+rwxs {} +",
            "find '/var/www/a b/wp-content/plugins/akismet' -type f -exec chmod g+rw {} +",
        ]
    );
    // Nothing to add, or not needed: no command.
    assert!(script::chmods(&Identity::Login, &akismet, &expected(0o700), (true, true)).is_empty());
    let files = script::chmods(&Identity::Login, &akismet, &expected(0o2775), (false, true));
    assert_eq!(files.len(), 1);
    assert!(files[0].render().contains("-type f"));
    let checks: Vec<String> =
        script::root_preconditions(RootAccess::Sudo, &sudo, &entry("hello.php"), 1001)
            .iter()
            .map(Statement::render)
            .collect();
    let path = "'/var/www/a b/wp-content/plugins/hello.php'";
    assert_eq!(
        checks,
        [
            format!("sudo -n -u root -- stat -c %F -- {path}"),
            format!("sudo -n -u 'ftpuser' -- find {path} ! -type d -links +1 -print"),
            "sudo -n -u 'ftpuser' -- cat -- /proc/sys/fs/protected_hardlinks".to_string(),
            format!(r"sudo -n -u 'ftpuser' -- find {path} ! -uid 1001 -printf '%U %G\n'"),
        ]
    );
    let chown = RootCommand::chown(
        akismet,
        OwnerIds { uid: 33, gid: 33 },
        OwnerIds { uid: 1001, gid: 33 },
        2001,
    )
    .unwrap();
    assert_eq!(
        chown.statement(RootAccess::Sudo).render(),
        "sudo -n -u root -- chown -R -P -h --from=+33:+33 -- +1001:+33 \
         '/var/www/a b/wp-content/plugins/akismet'"
    );
}

#[test]
fn listings_read_their_count_and_first_entries() {
    let clean = script::listing(&out(0, "", ""));
    assert!(clean.is_clean());
    let two = script::listing(&out(0, "/p/a\n/p/b\x1b\n2\n", ""));
    assert_eq!(
        (two.count, two.entries.clone()),
        (2, vec!["/p/a".into(), "/p/b\\u{1b}".into()])
    );
    assert!(!two.is_clean());
    let mut many = (0..20).map(|i| format!("/p/{i}\n")).collect::<String>();
    many.push_str("5000\n");
    let many = script::listing(&out(0, &many, ""));
    assert_eq!(
        (many.count, many.entries.len(), many.error),
        (5000, 20, None)
    );
    // `find` failed: an offender even with nothing listed.
    let denied = script::listing(&out(
        1,
        "",
        "find: '/p/x': Permission denied\nfind: second\n",
    ));
    assert_eq!(denied.count, 0);
    assert_eq!(
        denied.error.as_deref(),
        Some("exit 1: find: '/p/x': Permission denied")
    );
    assert!(!denied.is_clean());
    // Shapes the script never prints are errors, never clean.
    for stdout in [
        "x\n",
        "/p/a\n",
        "/p/a\n3\n",
        "0\n",
        "/p/a\n1",
        "\n",
        "/p/a\n-1\n",
    ] {
        let listing = script::listing(&out(0, stdout, ""));
        assert!(!listing.is_clean(), "{stdout:?}");
        assert_eq!(
            listing.error.as_deref(),
            Some("its output could not be read")
        );
    }
}

#[test]
fn findings_take_listings_in_kind_order_and_ignore_open_entries() {
    let kinds = script::list_kinds(true);
    let outputs = [
        out(0, "", ""),
        out(0, "", ""),
        out(0, "", ""),
        out(0, "", ""),
        out(0, "/p/x\n1\n", ""),
    ];
    let findings = run::findings(&kinds, &outputs);
    assert!(findings.is_clean(), "o+w entries are reported only");
    assert_eq!(findings.open.as_ref().map(|o| o.count), Some(1));
    let outputs = [
        out(0, "", ""),
        out(0, "/p/x\n1\n", ""),
        out(0, "", ""),
        out(1, "", "denied"),
    ];
    let findings = run::findings(&kinds[..4], &outputs);
    assert_eq!(findings.group.count, 1);
    assert!(findings.files.as_ref().is_some_and(|f| f.error.is_some()));
    assert!(findings.open.is_none());
    assert!(!findings.is_clean());
}

#[test]
fn policies_decide_what_runs() {
    let none = Allowed {
        repair: false,
        root: false,
    };
    let cases = [
        (OwnershipPolicy::Off, true, None),
        (OwnershipPolicy::Off, false, None),
        (OwnershipPolicy::Check, true, Some(none)),
        (OwnershipPolicy::Check, false, Some(none)),
        (OwnershipPolicy::Mirror, true, Some(MIRROR)),
        (OwnershipPolicy::Mirror, false, Some(none)),
        (OwnershipPolicy::MirrorRoot, true, Some(ROOT)),
        (OwnershipPolicy::MirrorRoot, false, Some(none)),
    ];
    for (policy, repair, want) in cases {
        assert_eq!(Allowed::of(policy, repair), want, "{policy} {repair}");
    }
}

/// One row of the ladder table: name, findings, what the policy allows,
/// rungs already run, facts, the rung expected next.
type LadderCase = (
    &'static str,
    Findings,
    Allowed,
    &'static [Rung],
    LadderFacts,
    Option<Rung>,
);

#[test]
fn the_ladder_table() {
    let facts = owner_facts();
    let not_owner = LadderFacts {
        identity_owns: false,
        ..facts
    };
    let outsider = LadderFacts {
        group_member: Some(false),
        ..facts
    };
    let unknown = LadderFacts {
        group_member: None,
        ..facts
    };
    let no_root = LadderFacts {
        root: None,
        ..facts
    };
    let cases: [LadderCase; 17] = [
        ("clean", findings(0, 0, Some(0)), ROOT, &[], facts, None),
        (
            "group only, member",
            findings(0, 3, None),
            MIRROR,
            &[],
            facts,
            Some(Rung::Group),
        ),
        (
            "group only, unknown membership",
            findings(0, 3, None),
            MIRROR,
            &[],
            unknown,
            Some(Rung::Group),
        ),
        (
            "group only, not a member",
            findings(0, 3, None),
            MIRROR,
            &[],
            outsider,
            None,
        ),
        (
            "group only, identity not the owner",
            findings(0, 3, None),
            MIRROR,
            &[],
            not_owner,
            None,
        ),
        (
            "group already tried",
            findings(0, 3, None),
            MIRROR,
            &[Rung::Group],
            facts,
            None,
        ),
        (
            "owner differs, mirror",
            findings(2, 0, None),
            MIRROR,
            &[],
            facts,
            None,
        ),
        (
            "owner differs, mirror-root",
            findings(2, 0, None),
            ROOT,
            &[],
            facts,
            Some(Rung::Root),
        ),
        (
            "owner and group differ: root first",
            findings(2, 3, None),
            ROOT,
            &[],
            facts,
            Some(Rung::Root),
        ),
        (
            "owner differs, no root access",
            findings(2, 0, None),
            ROOT,
            &[],
            no_root,
            None,
        ),
        (
            "root tried, group left",
            findings(0, 3, None),
            ROOT,
            &[Rung::Root],
            facts,
            Some(Rung::Group),
        ),
        (
            "root refused, bits left but foreign",
            findings(2, 0, Some(4)),
            ROOT,
            &[Rung::Root],
            facts,
            None,
        ),
        (
            "modes",
            findings(0, 0, Some(4)),
            MIRROR,
            &[],
            facts,
            Some(Rung::Modes),
        ),
        (
            "group, then modes",
            findings(0, 1, Some(4)),
            MIRROR,
            &[Rung::Group],
            facts,
            Some(Rung::Modes),
        ),
        (
            "modes need the owner",
            findings(0, 0, Some(4)),
            MIRROR,
            &[],
            not_owner,
            None,
        ),
        (
            "modes tried",
            findings(0, 0, Some(4)),
            MIRROR,
            &[Rung::Modes],
            facts,
            None,
        ),
        (
            "check only",
            findings(2, 3, Some(4)),
            Allowed {
                repair: false,
                root: false,
            },
            &[],
            facts,
            None,
        ),
    ];
    for (name, findings, allowed, ran, facts, want) in cases {
        assert_eq!(next_rung(&findings, allowed, ran, facts), want, "{name}");
    }
    // An unreadable owner listing is never taken for "the identity owns
    // everything": no chgrp or chmod.
    let mut unreadable = findings(0, 3, Some(4));
    unreadable.owner.error = Some("exit 1".into());
    assert_eq!(next_rung(&unreadable, MIRROR, &[], facts), None);
}

/// The root rung's preconditions' outputs: a directory, no links,
/// protected hardlinks, and `owners`.
///
/// # Arguments
///
/// * `owners` - What the owner listing printed
fn preconditions(owners: &str) -> Vec<StepOutput> {
    vec![
        out(0, "directory\n", ""),
        out(0, "", ""),
        out(0, "1\n", ""),
        out(0, owners, ""),
    ]
}

/// Decide the root rung for `outputs` on folder `akismet` (login uid 2001,
/// expected 33:33).
///
/// # Arguments
///
/// * `outputs` - The preconditions' outputs
fn decide(outputs: &[StepOutput]) -> Result<RootPlan, String> {
    root_plan(
        outputs,
        &entry("akismet"),
        false,
        OwnerIds { uid: 33, gid: 33 },
        2001,
    )
}

#[test]
fn the_root_rung_runs_one_guarded_chown_per_foreign_pair() {
    let plan = decide(&preconditions("1001 1001\n1001 1001\n1002 33\n1001 1001\n")).unwrap();
    let rendered: Vec<String> = plan
        .commands
        .iter()
        .map(|c| c.statement(RootAccess::Sudo).render())
        .collect();
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    assert_eq!(
        rendered,
        [
            format!("sudo -n -u root -- chown -R -P -h --from=+1001:+1001 -- +33:+33 {path}"),
            format!("sudo -n -u root -- chown -R -P -h --from=+1002:+33 -- +33:+33 {path}"),
        ]
    );
    assert!(plan.skipped.is_empty());
}

#[test]
fn root_and_the_login_user_are_never_handed_over() {
    let plan = decide(&preconditions("0 0\n1001 1001\n2001 2001\n")).unwrap();
    assert_eq!(plan.commands.len(), 1, "only 1001's");
    assert_eq!(plan.skipped.len(), 2);
    assert!(plan.skipped[0].starts_with("+0:+0 (invalid root chown: from: must not be root"));
    assert!(
        plan.skipped[1].contains("must not be the login user"),
        "{:?}",
        plan.skipped
    );
    let refused = decide(&preconditions("0 0\n2001 2001\n")).unwrap_err();
    assert!(
        refused.starts_with("every foreign owner is one root never hands over"),
        "{refused}"
    );
}

#[test]
fn root_rung_preconditions_refuse_and_nothing_runs() {
    let ok = preconditions("1001 1001\n");
    let with = |index: usize, output: StepOutput| {
        let mut outputs = ok.clone();
        outputs[index] = output;
        outputs
    };
    let cases = [
        (
            with(0, out(0, "symbolic link\n", "")),
            "root's stat shows a symbolic link, not a directory",
        ),
        (
            with(0, out(0, "regular file\n", "")),
            "root's stat shows a regular file, not a directory",
        ),
        (
            with(0, out(1, "", "sudo: a password is required\n")),
            "root's stat of the plugin failed (exit 1: sudo: a password is required)",
        ),
        (
            with(1, out(0, "/p/akismet/a\n/p/akismet/b\n", "")),
            "the plugin has multi-linked files, which chown would change everywhere: /p/akismet/a, /p/akismet/b",
        ),
        (
            with(1, out(1, "", "find: denied\n")),
            "multi-linked files could not be listed (exit 1: find: denied)",
        ),
        (
            with(2, out(0, "0\n", "")),
            "fs.protected_hardlinks is 0, not 1",
        ),
        (
            with(2, out(1, "", "cat: no such file\n")),
            "fs.protected_hardlinks could not be read (exit 1: cat: no such file)",
        ),
        (
            with(3, out(1, "", "find: -printf: unknown primary\n")),
            "the foreign owners could not be listed (exit 1: find: -printf: unknown primary)",
        ),
        (with(3, out(0, "x y\n", "")), "unexpected owner line x y"),
        (
            with(3, out(0, "1 2 3\n", "")),
            "unexpected owner line 1 2 3",
        ),
        (
            with(3, out(0, "", "")),
            "no foreign owner was found any more",
        ),
        (ok[..3].to_vec(), "its checks did not all run"),
    ];
    for (outputs, want) in cases {
        assert_eq!(decide(&outputs).unwrap_err(), want);
    }
    let many: String = (1..=17).map(|uid| format!("{} 1\n", 5000 + uid)).collect();
    assert_eq!(
        decide(&preconditions(&many)).unwrap_err(),
        "17 foreign owner/group pairs, more than 16"
    );
}

#[test]
fn a_single_file_plugin_must_be_a_regular_file() {
    let mut outputs = preconditions("1001 1001\n");
    outputs[0] = out(0, "regular file\n", "");
    let hello = entry("hello.php");
    let to = OwnerIds { uid: 33, gid: 33 };
    let plan = root_plan(&outputs, &hello, true, to, 2001).unwrap();
    assert!(
        plan.commands[0]
            .statement(RootAccess::RootLogin)
            .render()
            .ends_with("'/var/www/a b/wp-content/plugins/hello.php'")
    );
    outputs[0] = out(0, "directory\n", "");
    assert_eq!(
        root_plan(&outputs, &hello, true, to, 2001).unwrap_err(),
        "root's stat shows a directory, not a regular file"
    );
    outputs[0] = out(0, "symbolic link\n", "");
    assert!(root_plan(&outputs, &hello, true, to, 2001).is_err());
}

#[test]
fn entries_are_the_folder_or_the_single_file() {
    let row = |file: &str, status: PluginStatus| {
        let name = file.split('/').next().unwrap().trim_end_matches(".php");
        PluginRow::new(name.into(), status, Some("1".into()), file.into(), None).unwrap()
    };
    let (folder, single) =
        entry_of(PLUGINS, &row("akismet/akismet.php", PluginStatus::Active)).unwrap();
    assert_eq!(
        (folder.path(), single),
        ("/var/www/a b/wp-content/plugins/akismet", false)
    );
    let (file, single) = entry_of(PLUGINS, &row("hello.php", PluginStatus::Inactive)).unwrap();
    assert_eq!(
        (file.path(), single),
        ("/var/www/a b/wp-content/plugins/hello.php", true)
    );
    // A folder the entry rule refuses is never put into a command.
    let error = entry_of(PLUGINS, &row("-x/-x.php", PluginStatus::Active)).unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
}

#[test]
fn administrators_get_one_command_per_mismatched_kind() {
    let expected = expected(0o2775);
    let akismet = entry("akismet");
    assert!(admin_commands(&findings(0, 0, Some(0)), &expected, &akismet).is_empty());
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    let mut all = findings(2, 1, Some(3));
    all.files = Some(found(1));
    assert_eq!(
        admin_commands(&all, &expected, &akismet),
        [
            format!("chown -R -P -h -- +33:+33 {path}"),
            format!("chgrp -R -h -- +33 {path}"),
            format!("find {path} -type d -exec chmod g+rwxs {{}} +"),
            format!("find {path} -type f -exec chmod g+rw {{}} +"),
        ]
    );
    // An unreadable listing gets its command too.
    let mut unread = findings(0, 0, None);
    unread.owner.error = Some("exit 1".into());
    assert_eq!(
        admin_commands(&unread, &expected, &akismet),
        [format!("chown -R -P -h -- +33:+33 {path}")]
    );
}

#[test]
fn unfixable_messages_name_entries_reasons_and_commands() {
    let expected = expected(0o2775);
    let akismet = entry("akismet");
    let mut found_now = findings(2, 0, Some(0));
    found_now.owner.error = Some("exit 1: find: denied".into());
    let report = OwnershipReport {
        entry: akismet.path().into(),
        expected,
        commands: admin_commands(&found_now, &expected, &akismet),
        findings: found_now,
        repairs: Vec::new(),
        root_refused: Some("fs.protected_hardlinks is 0, not 1".into()),
        root_skipped: vec!["+0:+0 (root)".into()],
    };
    assert_eq!(
        unfixable_message(&report, true),
        "the ownership of '/var/www/a b/wp-content/plugins/akismet' does not match: 2 entries \
         not owned by uid 33: e0, e1 (the check failed: exit 1: find: denied); the root repair \
         did not run: fs.protected_hardlinks is 0, not 1; left to an administrator: +0:+0 \
         (root); an administrator can run, as root: chown -R -P -h -- +33:+33 \
         '/var/www/a b/wp-content/plugins/akismet'"
    );
    let report = OwnershipReport {
        findings: findings(0, 0, Some(1)),
        root_refused: None,
        root_skipped: Vec::new(),
        commands: Vec::new(),
        ..report
    };
    assert_eq!(
        unfixable_message(&report, false),
        "the ownership of '/var/www/a b/wp-content/plugins/akismet' does not match: 1 \
         directories without g+rwxs: e0; not repaired (the site's ownership policy or the \
         request is check-only)"
    );
}

#[tokio::test]
async fn ladder_facts_of_a_probe() {
    use crate::remote::fake::FakeTransport;
    use crate::wp::probe::probe;
    use crate::wp::probe::tests::{Host, happy, site};
    let mut probed = probe(&FakeTransport::new(happy(&Host::deploy())), &site(|_| {}))
        .await
        .unwrap();
    // deploy → `sudo -u www-data -g www-data`: correct at creation.
    assert_eq!(LadderFacts::of(&probed), owner_facts());
    // Without `-g`: membership unknown; no sudo: no root.
    probed.identity.identity = Identity::sudo("www-data", None).unwrap();
    probed.identity.creation = Creation::CheckAfter;
    probed.host.sudo = None;
    let facts = LadderFacts::of(&probed);
    assert_eq!((facts.group_member, facts.root), (None, None));
    // The login user: membership from `id -G`; a root login is root.
    probed.identity.identity = Identity::Login;
    probed.host.login.groups = vec![33];
    assert_eq!(LadderFacts::of(&probed).group_member, Some(true));
    probed.host.login.groups = vec![2001];
    assert_eq!(LadderFacts::of(&probed).group_member, Some(false));
    probed.host.login.user.id = 0;
    assert_eq!(LadderFacts::of(&probed).root, Some(RootAccess::RootLogin));
    // Another identity than the owner cannot chgrp or chmod its files.
    probed.identity.uid = 2001;
    assert!(!LadderFacts::of(&probed).identity_owns);
    probed.identity.uid = 0;
    assert!(LadderFacts::of(&probed).identity_owns, "root may");
}

/// Hermetic runs of [`LIST`] through this machine's `sh`, `find` and
/// `sed` (GNU on Linux, BSD on macOS) on trees owned by the test's user.
#[cfg(unix)]
mod hermetic {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::Path;
    use std::process::{Command, Stdio};

    use super::*;

    /// Run [`LIST`] for `kind` on `path`, expecting `uid:gid` and `bits`.
    ///
    /// # Arguments
    ///
    /// * `kind` - `owner`, `group`, `dirs`, `files`, `open` (or another word)
    /// * `path` - The tree
    /// * `ids` - The expected uid and gid
    /// * `bits` - The required bits, octal digits
    fn run(kind: &str, path: &Path, ids: (u32, u32), bits: &str) -> StepOutput {
        let output = Command::new("sh")
            .args(["-c", LIST.trim_matches('\''), "sh", kind])
            .arg(path)
            .args([ids.0.to_string(), ids.1.to_string(), bits.to_string()])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        StepOutput {
            status: output.status.code().unwrap(),
            stdout: output.stdout,
            stderr: output.stderr,
            stderr_truncated: false,
        }
    }

    /// Set `path`'s mode.
    ///
    /// # Arguments
    ///
    /// * `path` - The file or directory
    /// * `mode` - Its mode
    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn the_listings_find_what_mismatches() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("plug in");
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        for name in ["a.php", "sub/b.php", "sub/odd\nname.php"] {
            std::fs::write(tree.join(name), "x").unwrap();
            chmod(&tree.join(name), 0o664);
        }
        chmod(&tree, 0o775);
        chmod(&tree.join("sub"), 0o755);
        chmod(&tree.join("a.php"), 0o646);
        std::os::unix::fs::symlink("/", tree.join("link")).unwrap();
        let meta = std::fs::metadata(&tree).unwrap();
        let ids = (meta.uid(), meta.gid());
        let listing =
            |kind: &str, ids: (u32, u32), bits: &str| script::listing(&run(kind, &tree, ids, bits));
        assert!(listing("owner", ids, "0000").is_clean());
        assert!(listing("group", ids, "0000").is_clean());
        // Another owner: every entry, the link and the odd name included
        // (7 lines for 6 entries: the count is of lines).
        let other = listing("owner", (ids.0 + 1, ids.1), "0000");
        assert_eq!((other.count, other.error.clone()), (7, None), "{other:?}");
        let group = listing("group", (ids.0, ids.1 + 1), "0000");
        assert_eq!(group.count, 7);
        let dirs = listing("dirs", ids, "0070");
        assert_eq!(dirs.count, 1, "{dirs:?}");
        assert!(dirs.entries[0].ends_with("plug in/sub"), "{dirs:?}");
        let files = listing("files", ids, "0060");
        assert_eq!(files.count, 1);
        assert!(files.entries[0].ends_with("plug in/a.php"));
        let open = listing("open", ids, "0000");
        assert_eq!(open.count, 1, "the link is never listed: {open:?}");
        assert!(
            listing("bogus", ids, "0000")
                .error
                .is_some_and(|e| e == "exit 64")
        );
        // A single file is an entry too.
        let single = script::listing(&run("files", &tree.join("a.php"), ids, "0060"));
        assert_eq!(single.count, 1);
    }

    #[test]
    fn many_offenders_show_twenty_and_count_all() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..45 {
            std::fs::write(dir.path().join(format!("f{index}")), "x").unwrap();
        }
        let meta = std::fs::metadata(dir.path()).unwrap();
        let listing = script::listing(&run("owner", dir.path(), (meta.uid() + 1, 0), "0000"));
        assert_eq!(
            (listing.count, listing.entries.len(), listing.error),
            (46, 20, None)
        );
    }

    #[test]
    fn a_find_error_counts_as_an_offender() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone");
        let meta = std::fs::metadata(dir.path()).unwrap();
        let listing = script::listing(&run("owner", &missing, (meta.uid(), meta.gid()), "0000"));
        assert_eq!(listing.count, 0);
        assert!(
            listing
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("exit 1: ")),
            "{listing:?}"
        );
        assert!(!listing.is_clean());
        // An unreadable subtree (skipped as root, which reads anything).
        if meta.uid() == 0 {
            return;
        }
        let locked = dir.path().join("locked");
        std::fs::create_dir_all(locked.join("inner")).unwrap();
        chmod(&locked, 0o000);
        let listing = script::listing(&run("owner", dir.path(), (meta.uid(), meta.gid()), "0000"));
        chmod(&locked, 0o755);
        assert_eq!(listing.count, 0);
        assert!(listing.error.is_some(), "{listing:?}");
    }
}
