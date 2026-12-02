//! `list` over [`FakeTransport`]: the probe, the plugin list and the marker
//! checks of one site; filters; variants (`pro-de`, `pro-en`, `pro-?`);
//! failures; and many sites with one unreachable (the others listed).

use std::sync::Mutex;

use super::*;
use crate::error::Code;
use crate::hints::{FamilyTraits, ProjectHints, VariantHint, VariantMarker};
use crate::inventory::{Inventory, Server, Site};
use crate::ops::variants::{MARKER_ABSENT as ABSENT, MARKER_FOUND as FOUND};
use crate::progress::ClosureReporter;
use crate::remote::fake::{FakeStep, FakeTransport, Reply};
use crate::remote::{Delivery, Request};
use crate::wp::probe::tests::{Host, happy};

/// The marker file of the pro variants.
const LICENSE: &str = "inc/Pro/License/License.php";

/// A site's plugins: a plain plugin, a family (free and pro), a single
/// file, a must-use plugin and a drop-in (one line, as WP-CLI prints it).
pub(crate) const LIST: &str = concat!(
    "[",
    r#"{"name":"akismet","status":"inactive","version":"5.7.2","file":"akismet/akismet.php","title":"Akismet"},"#,
    r#"{"name":"backwpup","status":"active","version":"5.7.6","file":"backwpup/backwpup.php","title":"BackWPup"},"#,
    r#"{"name":"backwpup-pro","status":"inactive","version":"5.7.6","file":"backwpup-pro/backwpup.php","title":"BackWPup Pro"},"#,
    r#"{"name":"hello","status":"inactive","version":"1.7.2","file":"hello.php","title":"Hello Dolly"},"#,
    r#"{"name":"apvm-e2e-mu","status":"must-use","version":"","file":"apvm-e2e-mu.php","title":"APVM E2E Must-Use"},"#,
    r#"{"name":"advanced-cache.php","status":"dropin","version":"","file":"advanced-cache.php","title":""}"#,
    "]"
);

/// A slug.
pub(crate) fn slug(text: &str) -> Slug {
    Slug::new(text).unwrap()
}

/// A variant with a marker in [`LICENSE`].
fn marked(name: &str, needle: &str) -> VariantHint {
    VariantHint {
        name: name.into(),
        marker: Some(VariantMarker {
            path: LICENSE.into(),
            needle: needle.into(),
        }),
    }
}

/// BackWPup as plan §3.1 declares it, and an `akismet` project without
/// variants.
pub(crate) fn hints() -> PluginHints {
    let backwpup = ProjectHints {
        name: "backwpup".into(),
        plugins: vec![
            PluginHint {
                slug: "backwpup".into(),
                variants: vec![VariantHint {
                    name: "free".into(),
                    marker: None,
                }],
            },
            PluginHint {
                slug: "backwpup-pro".into(),
                variants: vec![
                    marked("pro-de", "https://backwpup.de/"),
                    marked("pro-en", "https://backwpup.com/"),
                ],
            },
        ],
        family: Some(FamilyTraits {
            conflicts_when_active: true,
            shared_data: true,
        }),
    };
    let akismet = ProjectHints {
        name: "akismet".into(),
        plugins: vec![PluginHint {
            slug: "akismet".into(),
            variants: Vec::new(),
        }],
        family: None,
    };
    PluginHints::new(vec![backwpup, akismet]).unwrap()
}

/// Sites `ids` on `/var/www/single`, each on its own server (`s-<id>`).
///
/// # Arguments
///
/// * `ids` - The site ids
pub(crate) fn sites(ids: &[&str]) -> Vec<ResolvedSite> {
    let mut inventory = Inventory::new();
    for (index, id) in ids.iter().enumerate() {
        let server = format!("s-{id}");
        inventory
            .add_server(Server::new(&server, format!("203.0.113.{}", index + 1)))
            .unwrap();
        let mut site = Site::new(*id, &server, "/var/www/single");
        site.url = Some("http://single.test".into());
        inventory.add_site(site).unwrap();
    }
    ids.iter()
        .map(|id| inventory.resolve_site(id).unwrap())
        .collect()
}

/// The fake's replies: a probe, then `more`.
///
/// # Arguments
///
/// * `more` - The replies after the probe
pub(crate) fn replies(more: impl IntoIterator<Item = Reply>) -> Vec<Reply> {
    let mut replies = happy(&Host::deploy());
    replies.extend(more);
    replies
}

/// The marker checks' answers: pro-de's, then pro-en's status.
///
/// # Arguments
///
/// * `de` - The check's status for pro-de's needle
/// * `en` - The check's status for pro-en's needle
pub(crate) fn markers(de: i32, en: i32) -> Reply {
    marker_steps((de, ""), (en, ""))
}

/// The marker checks' answers with their stderr: pro-de's, then pro-en's.
///
/// # Arguments
///
/// * `de` - The status and stderr of pro-de's check
/// * `en` - The status and stderr of pro-en's check
fn marker_steps(de: (i32, &str), en: (i32, &str)) -> Reply {
    Reply::Steps(vec![
        FakeStep::status(de.0, "", de.1),
        FakeStep::status(en.0, "", en.1),
    ])
}

/// Records events.
pub(crate) struct Events(Mutex<Vec<SiteEvent>>);

impl Events {
    /// No events yet.
    pub(crate) fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// A reporter recording into this.
    pub(crate) fn reporter(&self) -> ClosureReporter<impl Fn(&SiteEvent) + Send + Sync + '_> {
        ClosureReporter::new(|event: &SiteEvent| self.0.lock().unwrap().push(event.clone()))
    }

    /// The events so far.
    pub(crate) fn all(&self) -> Vec<SiteEvent> {
        self.0.lock().unwrap().clone()
    }
}

/// List the single site through `fake`.
///
/// # Arguments
///
/// * `fake` - The transport
/// * `filter` - Which plugins to show
async fn list_one(fake: &FakeTransport, filter: &ListFilter) -> Result<SiteListing> {
    let site = sites(&["single"]).remove(0);
    list_site(fake, &site, &hints(), filter, &crate::NullReporter).await
}

/// The listing's plugins as `name status variant` lines.
///
/// # Arguments
///
/// * `listing` - The listing
fn rows(listing: &SiteListing) -> Vec<String> {
    listing
        .plugins
        .iter()
        .map(|plugin| {
            let variant = plugin.variant.as_ref().map_or("-", |v| v.label.as_str());
            format!("{} {} {variant}", plugin.name, plugin.status)
        })
        .collect()
}

/// The script text of `request`.
///
/// # Arguments
///
/// * `request` - A call
fn script(request: &Request) -> String {
    match request.delivery() {
        Delivery::Stdin(script) => script.text().to_string(),
        other => panic!("no stdin script: {other:?}"),
    }
}

#[tokio::test]
async fn every_plugin_is_listed_in_order_with_its_variant() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(ABSENT, FOUND)]));
    let listing = list_one(&fake, &ListFilter::new()).await.unwrap();
    assert_eq!(
        rows(&listing),
        [
            "akismet inactive -",
            "backwpup active free",
            "backwpup-pro inactive pro-en",
            "hello inactive -",
            "apvm-e2e-mu must-use -",
            "advanced-cache.php dropin -",
        ]
    );
    let pro = &listing.plugins[2];
    assert_eq!(pro.version.as_deref(), Some("5.7.6"));
    assert_eq!(pro.file, "backwpup-pro/backwpup.php");
    assert_eq!(pro.title.as_deref(), Some("BackWPup Pro"));
    assert_eq!(
        pro.variant.as_ref().unwrap().detected,
        SiteVariant::Known("pro-en".into())
    );
    assert_eq!(listing.unnamed, 0);
    assert_eq!(listing.warnings, []);
    assert_eq!(fake.remaining(), 0);
    // The markers are read in one script, as the site's identity, from the
    // probed plugins directory.
    let calls = fake.calls();
    let markers = script(calls.last().unwrap());
    let sudo = "sudo -n -u 'www-data' -g 'www-data' -- env -u BASH_ENV -u ENV -u CDPATH sh -c ";
    let file = "'/var/www/single/wp-content/plugins/backwpup-pro/inc/Pro/License/License.php'";
    assert_eq!(markers.matches(sudo).count(), 2, "{markers}");
    assert!(
        markers.contains(&format!(" sh 'https://backwpup.de/' {file} </dev/null")),
        "{markers}"
    );
    assert!(markers.contains(&format!(" sh 'https://backwpup.com/' {file} </dev/null")));
    // The list is read with plugins skipped.
    let list = script(&calls[calls.len() - 2]);
    assert!(list.contains("'plugin' 'list' '--format=json'"), "{list}");
    assert!(list.contains("'--skip-plugins'"));
}

#[tokio::test]
async fn pro_de_is_told_apart_and_an_unknown_variant_is_pro_question_mark() {
    for (de, en, label) in [
        (FOUND, ABSENT, "pro-de"),
        (ABSENT, FOUND, "pro-en"),
        (ABSENT, ABSENT, "pro-?"),
    ] {
        let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(de, en)]));
        let filter = ListFilter::new().with_slugs([slug("backwpup-pro")]);
        let listing = list_one(&fake, &filter).await.unwrap();
        assert_eq!(
            rows(&listing),
            [format!("backwpup-pro inactive {label}")],
            "{de} {en}"
        );
        assert_eq!(listing.warnings, []);
    }
    // Both markers found: unknown, and said why.
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(FOUND, FOUND)]));
    let filter = ListFilter::new().with_slugs([slug("backwpup-pro")]);
    let listing = list_one(&fake, &filter).await.unwrap();
    let variant = listing.plugins[0].variant.as_ref().unwrap();
    assert_eq!(
        (&variant.detected, variant.label.as_str()),
        (&SiteVariant::Unknown, "pro-?")
    );
    assert_eq!(
        listing.warnings,
        [ListWarning::AmbiguousVariant {
            slug: slug("backwpup-pro"),
            variants: vec!["pro-de".into(), "pro-en".into()],
        }]
    );
    assert_eq!(
        listing.warnings[0].to_string(),
        "the markers of several variants of 'backwpup-pro' match: pro-de, pro-en"
    );
}

/// The single pro plugin's variant, label and warnings when its checks
/// answer `de` and `en`.
///
/// # Arguments
///
/// * `de` - The status and stderr of pro-de's check
/// * `en` - The status and stderr of pro-en's check
async fn pro_with(de: (i32, &str), en: (i32, &str)) -> (SiteVariant, String, Vec<ListWarning>) {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), marker_steps(de, en)]));
    let filter = ListFilter::new().with_slugs([slug("backwpup-pro")]);
    let listing = list_one(&fake, &filter).await.unwrap();
    let variant = listing.plugins[0].variant.clone().unwrap();
    (variant.detected, variant.label, listing.warnings)
}

#[tokio::test]
async fn a_check_that_cannot_tell_makes_the_variant_unknown_never_the_other_one() {
    let unreadable = |reason: &str| ListWarning::UnreadableMarkers {
        slug: slug("backwpup-pro"),
        reason: reason.into(),
    };
    // grep could not read the file (2) while the other check found its
    // needle: before audit F2 this named pro-en.
    let denied = "grep: /x/License.php: Permission denied\n";
    assert_eq!(
        pro_with((2, denied), (FOUND, "")).await,
        (
            SiteVariant::Unknown,
            "pro-?".to_string(),
            vec![unreadable(
                "exit 2: grep: /x/License.php: Permission denied"
            )]
        )
    );
    assert_eq!(
        pro_with((FOUND, ""), (2, "not a regular file\n")).await,
        (
            SiteVariant::Unknown,
            "pro-?".to_string(),
            vec![unreadable("exit 2: not a regular file")]
        )
    );
    // A refused sudo exits 1, grep's own "no match": not an answer.
    let refused = "sudo: a password is required\n";
    let (variant, label, warnings) = pro_with((1, refused), (1, refused)).await;
    assert_eq!((variant, label.as_str()), (SiteVariant::Unknown, "pro-?"));
    assert_eq!(
        warnings,
        [unreadable("exit 1: sudo: a password is required")],
        "one warning per plugin, the first failure's"
    );
    assert_eq!(
        warnings[0].to_string(),
        "cannot read the variant markers of 'backwpup-pro' (exit 1: sudo: a password is \
         required); its variant is unknown"
    );
    // No stderr: the status alone; control characters escaped; only the
    // first non-blank line, cut.
    let (_, _, warnings) = pro_with((127, ""), (ABSENT, "")).await;
    assert_eq!(warnings, [unreadable("exit 127")]);
    let noisy = format!("\n  \r\nbad \u{1b}[31m{}\nsecond line\n", "x".repeat(300));
    let (_, _, warnings) = pro_with((ABSENT, ""), (2, &noisy)).await;
    let ListWarning::UnreadableMarkers { reason, .. } = &warnings[0] else {
        panic!("{warnings:?}");
    };
    assert!(reason.starts_with(r"exit 2: bad \u{1b}[31mxxx"), "{reason}");
    assert!(reason.ends_with("x…"), "{reason}");
    assert!(!reason.contains("second"), "{reason}");
}

#[tokio::test]
async fn an_unreadable_check_is_a_site_warning_event() {
    let fake = FakeTransport::new(replies([
        Reply::ok(LIST),
        marker_steps((2, "grep: x: Permission denied\n"), (2, "")),
    ]));
    let site = sites(&["single"]).remove(0);
    let events = Events::new();
    let filter = ListFilter::new().with_slugs([slug("backwpup-pro")]);
    let listing = list_site(&fake, &site, &hints(), &filter, &events.reporter())
        .await
        .unwrap();
    assert_eq!(rows(&listing), ["backwpup-pro inactive pro-?"]);
    let messages: Vec<String> = events
        .all()
        .into_iter()
        .filter_map(|event| match event {
            SiteEvent::SiteWarning { site, message } if site == "single" => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [
            "cannot read the variant markers of 'backwpup-pro' (exit 2: grep: x: Permission \
          denied); its variant is unknown"
        ]
    );
}

#[tokio::test]
async fn a_variant_plugin_apvm_cannot_name_is_unknown_without_a_check() {
    // Two headered files in each family folder: WP-CLI's `backwpup-pro`
    // cannot single either out, so apvm names neither.
    let list = concat!(
        "[",
        r#"{"name":"backwpup-pro","status":"active","version":"5.7.6","file":"backwpup-pro/backwpup.php","title":"BackWPup Pro"},"#,
        r#"{"name":"backwpup-pro","status":"inactive","version":"1","file":"backwpup-pro/extra.php","title":"Extra"},"#,
        r#"{"name":"backwpup","status":"active","version":"5.7.6","file":"backwpup/backwpup.php","title":"BackWPup"},"#,
        r#"{"name":"backwpup","status":"inactive","version":"1","file":"backwpup/extra.php","title":"Extra"},"#,
        r#"{"name":"backwpup-pro","status":"must-use","version":"","file":"backwpup-pro.php","title":"MU"},"#,
        r#"{"name":"akismet","status":"inactive","version":"1","file":"akismet/akismet.php","title":"A"},"#,
        r#"{"name":"akismet","status":"inactive","version":"1","file":"akismet/x.php","title":"X"}"#,
        "]"
    );
    // No marker script: the reply list holds none.
    let fake = FakeTransport::new(replies([Reply::ok(list)]));
    let listing = list_one(&fake, &ListFilter::new()).await.unwrap();
    assert_eq!(
        rows(&listing),
        [
            "backwpup-pro active pro-?",
            "backwpup-pro inactive pro-?",
            // An unmarked slug's one variant needs no check.
            "backwpup active free",
            "backwpup inactive free",
            // A must-use plugin is never a family member.
            "backwpup-pro must-use -",
            "akismet inactive -",
            "akismet inactive -",
        ]
    );
    assert_eq!(
        listing.plugins[0].variant.as_ref().unwrap().detected,
        SiteVariant::Unknown
    );
    assert_eq!(listing.warnings, []);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn filters_keep_slugs_projects_and_statuses_and_skip_needless_markers() {
    let cases: [(ListFilter, &[&str]); 5] = [
        (
            ListFilter::new().with_slugs([slug("akismet"), slug("nope"), slug("akismet")]),
            &["akismet inactive -"],
        ),
        (
            ListFilter::new().with_status(PluginStatus::Active),
            &["backwpup active free"],
        ),
        (
            ListFilter::new()
                .with_slugs([slug("hello"), slug("akismet")])
                .with_status(PluginStatus::Inactive),
            // WP-CLI's order, not the order asked.
            &["akismet inactive -", "hello inactive -"],
        ),
        (
            ListFilter::new().with_slugs([slug("apvm-e2e-mu")]),
            &["apvm-e2e-mu must-use -"],
        ),
        (
            ListFilter::new().with_status(PluginStatus::ActiveNetwork),
            &[],
        ),
    ];
    for (filter, expected) in cases {
        // No marker script: backwpup-pro is not shown.
        let fake = FakeTransport::new(replies([Reply::ok(LIST)]));
        let listing = list_one(&fake, &filter).await.unwrap();
        assert_eq!(rows(&listing), expected, "{filter:?}");
        assert_eq!(fake.remaining(), 0);
        assert_eq!(fake.calls().len(), happy(&Host::deploy()).len() + 1);
    }
    let filter = ListFilter::new()
        .with_project(&hints(), "backwpup")
        .unwrap();
    assert_eq!(filter.slugs(), [slug("backwpup"), slug("backwpup-pro")]);
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(FOUND, ABSENT)]));
    let listing = list_one(&fake, &filter).await.unwrap();
    assert_eq!(
        rows(&listing),
        ["backwpup active free", "backwpup-pro inactive pro-de"]
    );
}

#[test]
fn an_unknown_project_is_refused_naming_the_known_ones() {
    let error = ListFilter::new()
        .with_project(&hints(), "rocket")
        .unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(
        error.to_string(),
        "invalid plugin selection: project: unknown apvm project 'rocket' (known: backwpup, \
         akismet)"
    );
    let error = ListFilter::new()
        .with_project(&PluginHints::default(), "x")
        .unwrap_err();
    assert!(error.to_string().ends_with("(known: none)"), "{error}");
    // A typed name of any length is shown cut and escaped.
    let typed = format!("a\u{1b}{}", "x".repeat(5_000));
    let error = ListFilter::new()
        .with_project(&hints(), &typed)
        .unwrap_err();
    let shown = format!(
        "project 'a\\u{{1b}}{}…' (known:",
        "x".repeat(crate::MAX_PRINTED_CHARS - 2)
    );
    assert!(error.to_string().contains(&shown), "{error}");
}

#[tokio::test]
async fn a_pro_outside_its_folder_is_an_unknown_variant_without_a_check() {
    // A single-file `backwpup-pro.php`: no folder to read markers in.
    let list = r#"[{"name":"backwpup-pro","status":"active","version":"1","file":"backwpup-pro.php","title":"X"}]"#;
    let fake = FakeTransport::new(replies([Reply::ok(list)]));
    let listing = list_one(&fake, &ListFilter::new()).await.unwrap();
    assert_eq!(rows(&listing), ["backwpup-pro active pro-?"]);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn notices_and_unnamed_plugins_are_warnings_and_events() {
    let list = format!(
        "PHP Deprecated:  Something old in /x.php on line 1\n{}",
        r#"[{"name":"akismet","status":"active","version":"1","file":"akismet/akismet.php","title":"A"},{"name":null,"status":"inactive","version":"1","file":null,"title":"B"}]"#
    );
    let fake = FakeTransport::new(replies([Reply::ok(list)]));
    let site = sites(&["single"]).remove(0);
    let events = Events::new();
    let listing = list_site(
        &fake,
        &site,
        &hints(),
        &ListFilter::new(),
        &events.reporter(),
    )
    .await
    .unwrap();
    assert_eq!(rows(&listing), ["akismet active -"]);
    assert_eq!(listing.unnamed, 1);
    let texts: Vec<String> = listing.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(
        texts[0].starts_with("WP-CLI printed 1 other line(s) around the plugin list (first: "),
        "{texts:?}"
    );
    assert_eq!(
        texts[1],
        "1 plugin(s) have a file name that is not valid UTF-8 and are not shown"
    );
    let events = events.all();
    let steps: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            SiteEvent::SiteStep { step, .. } => Some(step.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(steps, ["probing", "reading plugins"]);
    let command = events.iter().find_map(|event| match event {
        SiteEvent::Command { site, command } => Some((site, command)),
        _ => None,
    });
    let (site_id, command) = command.unwrap();
    assert_eq!(site_id, "single");
    assert_eq!(command.command, "wp plugin list");
    assert_eq!(command.exit, Exit::Status(0));
    assert!(command.stdout.text.contains("akismet"));
    let warnings = events
        .iter()
        .filter(|event| matches!(event, SiteEvent::SiteWarning { .. }))
        .count();
    assert_eq!(warnings, 2);

    // With a slug filter, unnamed rows are only a warning when they may be
    // the slug.
    let fake = FakeTransport::new(replies([Reply::ok(
        r#"[{"name":null,"status":"inactive","version":"1","file":null,"title":"B"}]"#,
    )]));
    let filter = ListFilter::new().with_slugs([slug("akismet")]);
    let listing = list_one(&fake, &filter).await.unwrap();
    assert_eq!(rows(&listing), Vec::<String>::new());
    assert_eq!(
        listing.warnings,
        [ListWarning::UnreadableMatches {
            slug: slug("akismet"),
            count: 1
        }]
    );
}

#[tokio::test]
async fn unreadable_lists_and_markers_fail_the_site() {
    let fake = FakeTransport::new(replies([Reply::ok("<html>maintenance</html>")]));
    let error = list_one(&fake, &ListFilter::new()).await.unwrap_err();
    assert_eq!(error.code(), Code::WpCommandFailed);

    // A marker script cut short: its checks are never guessed.
    let fake = FakeTransport::new(replies([Reply::ok(LIST), Reply::ok("")]));
    let error = list_one(&fake, &ListFilter::new()).await.unwrap_err();
    assert_eq!(error.code(), Code::ProbeFailed);
    assert!(error.to_string().contains("variant markers"), "{error}");
    assert!(is_marker_failure(&error));
    // The probe's own probe_failed, and other codes, are not.
    let probe = Error::Probe(Box::new(ProbeFailure::Unreadable {
        step: "I (WP-CLI)",
        reason: "x".into(),
    }));
    assert_eq!(probe.code(), Code::ProbeFailed);
    assert!(!is_marker_failure(&probe));

    // A connection lost while reading the markers keeps its code.
    let lost = Reply::status(255, "", "Connection to x closed by remote host.\r\n");
    let fake = FakeTransport::new(replies([Reply::ok(LIST), lost]));
    let error = list_one(&fake, &ListFilter::new()).await.unwrap_err();
    assert_eq!(error.code(), Code::SshConnectionLost);
    assert!(!is_marker_failure(&error));
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_site_fails_after_its_retries_and_the_others_are_listed() {
    let sites = sites(&["a", "b", "c"]);
    // ssh's own failure: no nonce line, nothing ran.
    let refused = || Reply::Unframed {
        exit: Exit::from_code(255),
        stdout: Vec::new(),
        stderr: b"ssh: connect to host 203.0.113.2 port 22: Connection refused\r\n".to_vec(),
    };
    let a = Arc::new(FakeTransport::new(replies([
        Reply::ok(LIST),
        markers(ABSENT, FOUND),
    ])));
    let b = Arc::new(FakeTransport::new([refused(), refused(), refused()]));
    let c = Arc::new(FakeTransport::new(replies([Reply::ok(
        r#"[{"name":"akismet","status":"active","version":"1","file":"akismet/akismet.php","title":"A"}]"#,
    )])));
    let transports = |server: &ResolvedServer| -> Arc<dyn Transport> {
        match server.id.as_str() {
            "s-a" => a.clone(),
            "s-b" => b.clone(),
            _ => c.clone(),
        }
    };
    let events = Events::new();
    let runs = list(
        &sites,
        NonZeroUsize::new(2).unwrap(),
        transports,
        &hints(),
        &ListFilter::new(),
        &events.reporter(),
    )
    .await;
    let ids: Vec<&str> = runs.iter().map(|run| run.site.id.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(rows(runs[0].outcome.as_ref().unwrap()).len(), 6);
    assert_eq!(
        runs[1].outcome.as_ref().unwrap_err().code(),
        Code::SshUnreachable
    );
    assert_eq!(runs[1].attempts, 3);
    assert_eq!(
        rows(runs[2].outcome.as_ref().unwrap()),
        ["akismet active -"]
    );
    assert_eq!(b.remaining(), 0);
    let retries = events
        .all()
        .into_iter()
        .filter(|event| matches!(event, SiteEvent::SiteRetrying { site, .. } if site == "b"))
        .count();
    assert_eq!(retries, 2);
    assert!(matches!(
        events.all().last(),
        Some(SiteEvent::RunFinished { done: 2, failed: 1 })
    ));
}
