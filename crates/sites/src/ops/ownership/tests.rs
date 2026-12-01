//! The ownership step's pure parts: goldens of every statement, the
//! listing reader, the ladder table, the policies, entries, an
//! administrator's commands and messages; and [`LIST`] run through this
//! machine's `sh`, `find` and `sed` on real trees.

use super::script::{self, LIST, ListKind};
use super::*;
use crate::error::Code;
use crate::remote::FileMode;
use crate::remote::fake::FakeStep;
use crate::remote::steps::StepOutput;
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
        ..Listing::default()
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
    }
}

/// `mirror-root` with repair: the same rungs as `mirror`.
const ROOT: Allowed = Allowed {
    repair: true,
    root_asked: true,
};

/// Repairs as the identity (`mirror`).
const MIRROR: Allowed = Allowed {
    repair: true,
    root_asked: false,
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
        // busybox `find` has no `-uid`/`-gid`: told apart before listing.
        "owner | group) find /dev/null >/dev/null 2>&1 || exit 70; \
         find /dev/null -uid 0 -gid 0 >/dev/null 2>&1 || exit 65 ;;",
    ] {
        assert!(LIST.contains(part), "{part}");
    }
    assert_eq!(script::NO_UID, 65);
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
    // Every repair runs as the identity, never as root.
    for statement in script::chmods(&sudo, &akismet, &expected(0o2775), (true, true))
        .iter()
        .chain([&script::chgrp(&sudo, &akismet, 33)])
    {
        assert!(
            statement.render().starts_with("sudo -n -u 'ftpuser' -- "),
            "{}",
            statement.render()
        );
    }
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
        assert!(!listing.unsupported);
    }
    // busybox `find`: unsupported, an error too (never clean).
    let busybox = script::listing(&out(65, "", ""));
    assert!(busybox.unsupported && !busybox.is_clean());
    assert_eq!(
        busybox.error.as_deref(),
        Some("exit 65: this server's find has no -uid/-gid (busybox find?)")
    );
    let mut findings = findings(0, 0, None);
    assert!(!findings.unsupported());
    findings.group = busybox;
    assert!(findings.unsupported());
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
        root_asked: false,
    };
    let root_check = Allowed {
        repair: false,
        root_asked: true,
    };
    let cases = [
        (OwnershipPolicy::Off, true, None),
        (OwnershipPolicy::Off, false, None),
        (OwnershipPolicy::Check, true, Some(none)),
        (OwnershipPolicy::Check, false, Some(none)),
        (OwnershipPolicy::Mirror, true, Some(MIRROR)),
        (OwnershipPolicy::Mirror, false, Some(none)),
        (OwnershipPolicy::MirrorRoot, true, Some(ROOT)),
        (OwnershipPolicy::MirrorRoot, false, Some(root_check)),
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
    let cases: [LadderCase; 16] = [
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
            "owner differs, mirror-root: never root",
            findings(2, 0, None),
            ROOT,
            &[],
            facts,
            None,
        ),
        (
            "owner and group differ: nothing the identity may change",
            findings(2, 3, None),
            ROOT,
            &[],
            facts,
            None,
        ),
        (
            "bits left but foreign entries",
            findings(2, 0, Some(4)),
            MIRROR,
            &[],
            facts,
            None,
        ),
        (
            "mirror-root repairs like mirror",
            findings(0, 3, Some(4)),
            ROOT,
            &[],
            facts,
            Some(Rung::Group),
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
                root_asked: true,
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

#[test]
fn entries_are_the_folder_or_the_single_file() {
    let row = |file: &str, status: PluginStatus| {
        let name = file.split('/').next().unwrap().trim_end_matches(".php");
        PluginRow::new(name.into(), status, Some("1".into()), file.into(), None).unwrap()
    };
    let folder = entry_of(PLUGINS, &row("akismet/akismet.php", PluginStatus::Active)).unwrap();
    assert_eq!(folder.path(), "/var/www/a b/wp-content/plugins/akismet");
    let file = entry_of(PLUGINS, &row("hello.php", PluginStatus::Inactive)).unwrap();
    assert_eq!(file.path(), "/var/www/a b/wp-content/plugins/hello.php");
    // A folder the entry rule refuses is never put into a command.
    let error = entry_of(PLUGINS, &row("-x/-x.php", PluginStatus::Active)).unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
}

#[test]
fn administrators_get_a_gated_chown_or_the_identity_commands() {
    let expected = expected(0o2775);
    let akismet = entry("akismet");
    assert!(admin_commands(&findings(0, 0, Some(0)), &expected, &akismet).is_empty());
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    // One command: the chown runs only if `find` worked and found no
    // multi-linked file.
    let gated = format!(
        "l=$(find {path} ! -type d -links +1 -print) && test -z \"$l\" && \
         chown -R -P -h -- +33:+33 {path}"
    );
    let dirs = format!("find {path} -type d -exec chmod g+rwxs {{}} +");
    let files = format!("find {path} -type f -exec chmod g+rw {{}} +");
    // A foreign owner: the gated chown sets the group too (no chgrp),
    // then the bits.
    let mut all = findings(2, 1, Some(3));
    all.files = Some(found(1));
    assert_eq!(
        admin_commands(&all, &expected, &akismet),
        [gated.clone(), dirs, files.clone()]
    );
    // Only the group: chgrp, no chown.
    let mut group = findings(0, 1, Some(0));
    group.files = Some(found(2));
    assert_eq!(
        admin_commands(&group, &expected, &akismet),
        [format!("chgrp -R -h -- +33 {path}"), files]
    );
    // An unreadable owner listing gets the gated chown too.
    let mut unread = findings(0, 0, None);
    unread.owner.error = Some("exit 1".into());
    assert_eq!(admin_commands(&unread, &expected, &akismet), [gated]);
    // A `find` that cannot check: nothing is known to fix, no command.
    let mut busybox = findings(0, 0, Some(2));
    busybox.owner.unsupported = true;
    busybox.owner.error = Some("exit 65".into());
    assert!(admin_commands(&busybox, &expected, &akismet).is_empty());
}

/// Unix-only: it runs `sh`, and a plugins directory must be an absolute
/// POSIX path (`/…`), which a Windows temp dir is not.
#[cfg(unix)]
#[test]
fn the_gated_command_runs_chown_only_without_multi_linked_files() {
    // The gate itself, through this machine's `sh`, with `chown` replaced
    // by `echo` (no root needed): a hardlink stops it, a failed `find`
    // stops it, a clean tree reaches it.
    let dir = tempfile::tempdir().unwrap();
    let tree = dir.path().join("plugin");
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("a"), "x").unwrap();
    let plugins = dir.path().to_str().unwrap();
    let akismet = PluginEntry::new(plugins, "plugin").unwrap();
    let mut owner = findings(1, 0, None);
    owner.owner.entries = vec!["x".into()];
    let command = admin_commands(&owner, &expected(0o755), &akismet).remove(0);
    let run = |command: &str| {
        let text = command.replace("&& chown ", "&& echo chown ");
        std::process::Command::new("sh")
            .args(["-c", &text])
            .output()
            .unwrap()
    };
    let clean = run(&command);
    assert!(clean.status.success());
    assert!(String::from_utf8_lossy(&clean.stdout).starts_with("chown -R -P -h -- +33:+33 "));
    std::fs::hard_link(tree.join("a"), dir.path().join("elsewhere")).unwrap();
    let linked = run(&command);
    assert!(!linked.status.success() && linked.stdout.is_empty());
    let missing = command.replace("/plugin'", "/gone'");
    let failed = run(&missing);
    assert!(!failed.status.success() && failed.stdout.is_empty());
}

#[test]
fn unfixable_messages_name_entries_commands_and_the_precaution() {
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
        repair_allowed: true,
        mirror_root: false,
    };
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    assert_eq!(
        unfixable_message(&report, MIRROR),
        format!(
            "the ownership of '/var/www/a b/wp-content/plugins/akismet' does not match: 2 \
             entries not owned by uid 33: e0, e1 (the check failed: exit 1: find: denied); apvm \
             never runs this as root; it acts by name inside the plugins directory, so an \
             administrator can review it and run it as root only while no process of another \
             account can write there: stop PHP-FPM or the web server, cron/WP-Cron, and \
             FTP/SFTP sessions of the site's users: l=$(find {path} ! -type d -links +1 \
             -print) && test -z \"$l\" && chown -R -P -h -- +33:+33 {path}"
        )
    );
    // `mirror-root` says it acts as `mirror`.
    let deprecated = unfixable_message(&report, ROOT);
    assert!(
        deprecated.ends_with(
            "; the site's ownership 'mirror-root' is deprecated and acts as 'mirror': apvm \
             never runs chown as root"
        ),
        "{deprecated}"
    );
    // Several commands: one `&&` chain, so a copied line stops at a
    // failure.
    let bits = findings(0, 1, Some(1));
    let report = OwnershipReport {
        commands: admin_commands(&bits, &expected, &akismet),
        findings: bits,
        ..report
    };
    let message = unfixable_message(
        &report,
        Allowed {
            repair: false,
            root_asked: false,
        },
    );
    assert!(
        message.contains(
            "; not repaired (the site's ownership policy or the request is check-only); apvm \
             never runs this as root;"
        ),
        "{message}"
    );
    assert!(
        message.ends_with(&format!(
            ": chgrp -R -h -- +33 {path} && find {path} -type d -exec chmod g+rwxs {{}} +"
        )),
        "{message}"
    );
    // busybox `find`: no commands, install GNU findutils instead.
    let mut busybox = findings(0, 0, None);
    busybox.owner = script::listing(&out(65, "", ""));
    let report = OwnershipReport {
        commands: admin_commands(&busybox, &expected, &akismet),
        findings: busybox,
        ..report
    };
    let message = unfixable_message(&report, MIRROR);
    assert!(
        message.contains("install GNU findutils and coreutils"),
        "{message}"
    );
    assert!(!message.contains("administrator"), "{message}");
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
    // Without `-g`: membership unknown.
    probed.identity.identity = Identity::sudo("www-data", None).unwrap();
    probed.identity.creation = Creation::CheckAfter;
    assert_eq!(LadderFacts::of(&probed).group_member, None);
    // The login user: membership from `id -G`.
    probed.identity.identity = Identity::Login;
    probed.host.login.groups = vec![33];
    assert_eq!(LadderFacts::of(&probed).group_member, Some(true));
    probed.host.login.groups = vec![2001];
    assert_eq!(LadderFacts::of(&probed).group_member, Some(false));
    // Another identity than the owner cannot chgrp or chmod its files.
    probed.identity.uid = 2001;
    assert!(!LadderFacts::of(&probed).identity_owns);
    // Root (`allow_root`) never repairs, even for root-owned plugins: it
    // reports the commands instead (no repair ever runs as root).
    probed.identity.uid = 0;
    assert!(
        !LadderFacts::of(&probed).identity_owns,
        "root never repairs"
    );
    probed.identity.reference.owner = Account::new(0, None);
    assert!(
        !LadderFacts::of(&probed).identity_owns,
        "root never repairs"
    );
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
    fn a_find_without_uid_is_told_apart_for_owner_and_group_only() {
        let dir = tempfile::tempdir().unwrap();
        // A `find` that, like busybox's, rejects `-uid` (and `-gid`).
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let real = ["/usr/bin/find", "/bin/find"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .unwrap();
        let fake = bin.join("find");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do case $a in -uid | -gid) \
                 echo \"find: unrecognized: $a\" >&2; exit 1 ;; esac; done\nexec {real} \"$@\"\n"
            ),
        )
        .unwrap();
        chmod(&fake, 0o755);
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        let meta = std::fs::metadata(&tree).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let run_with = |kind: &str| {
            let output = Command::new("sh")
                .args(["-c", LIST.trim_matches('\''), "sh", kind])
                .arg(&tree)
                .args([
                    meta.uid().to_string(),
                    meta.gid().to_string(),
                    "0070".into(),
                ])
                .env("PATH", &path)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            script::listing(&StepOutput {
                status: output.status.code().unwrap(),
                stdout: output.stdout,
                stderr: output.stderr,
                stderr_truncated: false,
            })
        };
        for kind in ["owner", "group"] {
            let listing = run_with(kind);
            assert!(listing.unsupported, "{kind}: {listing:?}");
            assert!(!listing.is_clean());
        }
        // The other kinds need no `-uid` and still run.
        let dirs = run_with("dirs");
        assert!(!dirs.unsupported && dirs.error.is_none(), "{dirs:?}");
        // A `find` that does not work at all is an error, never
        // "unsupported" (which would skip a check).
        std::fs::write(&fake, "#!/bin/sh\nexit 1\n").unwrap();
        for kind in ["owner", "group"] {
            let listing = run_with(kind);
            assert!(!listing.unsupported, "{kind}: {listing:?}");
            assert_eq!(listing.error.as_deref(), Some("exit 70"), "{kind}");
        }
    }

    #[test]
    fn busybox_find_is_unsupported_for_owner_and_group() {
        // Verified on Alpine's BusyBox 1.37; runs where `busybox` exists.
        let Some(busybox) = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("busybox"))
                .find(|path| path.is_file())
        }) else {
            eprintln!("skipped: no busybox on PATH");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        for applet in ["find", "sed", "sh"] {
            std::os::unix::fs::symlink(&busybox, bin.join(applet)).unwrap();
        }
        let meta = std::fs::metadata(dir.path()).unwrap();
        for (kind, unsupported) in [("owner", true), ("group", true), ("dirs", false)] {
            let output = Command::new(bin.join("sh"))
                .args(["-c", LIST.trim_matches('\''), "sh", kind])
                .arg(dir.path())
                .args([
                    meta.uid().to_string(),
                    meta.gid().to_string(),
                    "0000".into(),
                ])
                .env("PATH", &bin)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let listing = script::listing(&StepOutput {
                status: output.status.code().unwrap(),
                stdout: output.stdout,
                stderr: output.stderr,
                stderr_truncated: false,
            });
            assert_eq!(listing.unsupported, unsupported, "{kind}: {listing:?}");
        }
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

#[test]
fn a_new_report_is_empty_and_lists_each_mismatch_in_order() {
    let expected = Expected::new(OwnerIds { uid: 33, gid: 34 }, 0o2775);
    assert_eq!(
        expected,
        Expected {
            owner: OwnerIds { uid: 33, gid: 34 },
            dir_bits: 0o2070,
            file_bits: 0o060,
        }
    );
    assert_eq!(
        (expected.dir_mode(), expected.file_mode()),
        (Some("g+rwxs"), Some("g+rw"))
    );
    let none = Expected::new(OwnerIds { uid: 0, gid: 0 }, 0o700);
    assert_eq!((none.dir_mode(), none.file_mode()), (None, None));
    let mut report = OwnershipReport::new("/p/a\u{1b}", expected);
    assert!(report.findings.is_clean() && report.repairs.is_empty());
    assert!(report.commands.is_empty() && !report.repair_allowed && !report.mirror_root);
    assert!(report.mismatches().is_empty());
    report.findings = findings(1, 2, Some(3));
    report.findings.files = Some(found(1));
    report.findings.open = Some(found(5));
    assert_eq!(
        report.mismatches(),
        [
            "1 entries not owned by uid 33: e0",
            "2 entries not in gid 34: e0, e1",
            "3 directories without g+rwxs: e0, e1, e2",
            "1 files without g+rw: e0",
        ]
    );
    assert!(
        report
            .summary()
            .starts_with(r"the ownership of '/p/a\u{1b}' does not match: 1 entries"),
        "{}",
        report.summary()
    );
}

#[test]
fn the_owner_precheck_blocks_only_a_foreign_owner_or_a_failed_listing() {
    let expected = expected(0o2775);
    let akismet = entry("akismet");
    let mirror = Allowed {
        repair: true,
        root_asked: false,
    };
    // Every entry the expected owner's, or a find that cannot tell: clear.
    assert_eq!(
        precheck(found(0), expected, &akismet, mirror),
        OwnerPrecheck::Clear
    );
    let busybox = Listing {
        unsupported: true,
        error: Some("exit 65".into()),
        ..Listing::default()
    };
    assert_eq!(
        precheck(busybox, expected, &akismet, mirror),
        OwnerPrecheck::Clear
    );
    // Another owner: the entries, the gated command, nothing ran.
    let path = "'/var/www/a b/wp-content/plugins/akismet'";
    let OwnerPrecheck::Foreign(message) = precheck(found(2), expected, &akismet, mirror) else {
        panic!("a foreign owner is not clear");
    };
    for part in [
        "the ownership of '/var/www/a b/wp-content/plugins/akismet' does not match: 2 entries \
         not owned by uid 33: e0, e1",
        &format!(
            "l=$(find {path} ! -type d -links +1 -print) && test -z \"$l\" && chown -R -P -h \
             -- +33:+33 {path}"
        ),
        "found before any step ran, so nothing was changed",
    ] {
        assert!(message.contains(part), "{part}: {message}");
    }
    assert!(!message.contains("chgrp"), "{message}");
    // A listing that failed fails closed; a check-only site says so.
    let unread = Listing {
        error: Some("exit 1: find: Permission denied".into()),
        ..Listing::default()
    };
    let check_only = Allowed {
        repair: false,
        root_asked: false,
    };
    let OwnerPrecheck::Foreign(message) = precheck(unread, expected, &akismet, check_only) else {
        panic!("a failed listing is not clear");
    };
    assert!(message.contains("the check failed: exit 1"), "{message}");
    assert!(message.contains("not repaired"), "{message}");
}
