//! `status`: the expectations table and row checks (pure), the verdict's
//! precedence, input checks, and sites over [`FakeTransport`] (absent
//! rows, `--project`/`--all` expansion, variants, a hidden plugin resolved
//! by `REGULAR_PLUGINS`, an unreachable site through
//! [`SiteManager::status`](crate::SiteManager::status)).

use std::collections::HashMap;
use std::time::Duration;

use super::*;
use crate::SiteManager;
use crate::inventory::{Inventory, Server, Site, Targets};
use crate::ops::list::ListedVariant;
use crate::ops::list::tests::{Events, LIST, hints, markers, replies, sites, slug};
use crate::ops::variants::{MARKER_ABSENT as ABSENT, MARKER_FOUND as FOUND};
use crate::remote::fake::{FakeTransport, Reply};

// ── Pure ────────────────────────────────────────────────────────────────

/// An installed plugin of `status`, version `1.0`, with `variant` (a name,
/// or a label ending in `?` for an unknown one).
///
/// # Arguments
///
/// * `status` - Its status
/// * `variant` - Its variant, if it has variants
fn installed(status: PluginStatus, variant: Option<&str>) -> Observed {
    Observed::Installed(ListedPlugin {
        name: "p".into(),
        status,
        version: Some("1.0".into()),
        file: "p/p.php".into(),
        title: None,
        variant: variant.map(|label| ListedVariant {
            detected: if label.ends_with('?') {
                SiteVariant::Unknown
            } else {
                SiteVariant::Known(label.into())
            },
            label: label.into(),
        }),
    })
}

/// Every state a plugin can be observed in, with a short name.
fn observations() -> Vec<(&'static str, Observed)> {
    vec![
        ("absent", Observed::Absent),
        ("active", installed(PluginStatus::Active, None)),
        ("network", installed(PluginStatus::ActiveNetwork, None)),
        ("inactive", installed(PluginStatus::Inactive, None)),
        ("must-use", installed(PluginStatus::MustUse, None)),
        ("dropin", installed(PluginStatus::Dropin, None)),
    ]
}

#[test]
fn every_expected_state_against_every_observed_status() {
    // Columns: absent, active, active-network, inactive, must-use, dropin
    // (plan §6.15's table).
    let table = [
        (ExpectedState::Installed, [0, 1, 1, 1, 1, 1]),
        (ExpectedState::Absent, [1, 0, 0, 0, 0, 0]),
        (ExpectedState::Active, [0, 1, 1, 0, 0, 0]),
        (ExpectedState::ActiveNetwork, [0, 0, 1, 0, 0, 0]),
        (ExpectedState::Inactive, [0, 0, 0, 1, 0, 0]),
    ];
    for (state, row) in table {
        let expectations = Expectations::new().with_state(state);
        for ((name, observed), met) in observations().into_iter().zip(row) {
            let check = expectations.evaluate(&observed);
            if met == 1 {
                assert_eq!(check, Check::Met, "{state} on {name}");
            } else {
                assert_eq!(
                    check,
                    Check::NotMet(vec![Mismatch::State {
                        expected: state,
                        found: observed.status().cloned(),
                    }]),
                    "{state} on {name}"
                );
            }
        }
    }
    // Without expectations every observed row is met.
    for (name, observed) in observations() {
        assert_eq!(
            Expectations::new().evaluate(&observed),
            Check::Met,
            "{name}"
        );
    }
}

#[test]
fn an_undetermined_plugin_is_undetermined_whatever_is_expected() {
    let observed = Observed::Undetermined(Undetermined::Ambiguous);
    for expectations in [
        Expectations::new(),
        Expectations::new().with_state(ExpectedState::Absent),
        Expectations::new().with_version("1.0"),
        Expectations::new().with_variant("pro-en"),
    ] {
        assert_eq!(
            expectations.evaluate(&observed),
            Check::Undetermined(Unknown::Plugin(Undetermined::Ambiguous))
        );
    }
}

#[test]
fn the_version_is_compared_exactly() {
    let expect = |version: &str| Expectations::new().with_version(version);
    let observed = installed(PluginStatus::Active, None);
    assert_eq!(expect("1.0").evaluate(&observed), Check::Met);
    for other in ["1.0.0", "1", " 1.0", "1.0-beta"] {
        assert_eq!(
            expect(other).evaluate(&observed),
            Check::NotMet(vec![Mismatch::Version {
                expected: other.into(),
                found: Some("1.0".into()),
            }]),
            "{other}"
        );
    }
    // No `Version` header: never equal to one.
    let Observed::Installed(mut plugin) = observed else {
        unreachable!()
    };
    plugin.version = None;
    assert_eq!(
        expect("1.0").evaluate(&Observed::Installed(plugin)),
        Check::NotMet(vec![Mismatch::Version {
            expected: "1.0".into(),
            found: None,
        }])
    );
    // Absent: not installed, said once.
    assert_eq!(
        expect("1.0")
            .with_variant("pro-en")
            .evaluate(&Observed::Absent),
        Check::NotMet(vec![Mismatch::NotInstalled])
    );
}

#[test]
fn the_variant_is_compared_and_an_unknown_one_is_undetermined() {
    let expect = Expectations::new().with_variant("pro-en");
    let on = |variant| expect.evaluate(&installed(PluginStatus::Inactive, variant));
    assert_eq!(on(Some("pro-en")), Check::Met);
    assert_eq!(
        on(Some("pro-de")),
        Check::NotMet(vec![Mismatch::Variant {
            expected: "pro-en".into(),
            found: Some("pro-de".into()),
        }])
    );
    // A plugin without variants never is one.
    assert_eq!(
        on(None),
        Check::NotMet(vec![Mismatch::Variant {
            expected: "pro-en".into(),
            found: None,
        }])
    );
    // `pro-?`: cannot tell (exit 3), never "not met".
    assert_eq!(
        on(Some("pro-?")),
        Check::Undetermined(Unknown::Variant {
            label: "pro-?".into()
        })
    );
}

#[test]
fn a_definite_mismatch_wins_over_an_unknown_variant_and_all_are_listed() {
    let expectations = Expectations::new()
        .with_state(ExpectedState::Active)
        .with_version("2.0")
        .with_variant("pro-en");
    let check = expectations.evaluate(&installed(PluginStatus::Inactive, Some("pro-?")));
    assert_eq!(
        check,
        Check::NotMet(vec![
            Mismatch::State {
                expected: ExpectedState::Active,
                found: Some(PluginStatus::Inactive),
            },
            Mismatch::Version {
                expected: "2.0".into(),
                found: Some("1.0".into()),
            },
        ])
    );
    assert_eq!(
        check.to_string(),
        "expected active, found 'inactive'; expected version '2.0', found '1.0'"
    );
    assert_eq!(check.code(), Some(Code::ExpectationNotMet));
    assert_eq!(check.verdict(), Verdict::NotMet);
}

#[test]
fn checks_and_mismatches_read_as_words_with_site_text_escaped() {
    let texts = [
        (
            Mismatch::State {
                expected: ExpectedState::Installed,
                found: None,
            },
            "expected installed, found 'absent'",
        ),
        (
            Mismatch::Version {
                expected: "1".into(),
                found: Some("2\u{1b}".into()),
            },
            r"expected version '1', found '2\u{1b}'",
        ),
        (
            Mismatch::Version {
                expected: "1".into(),
                found: None,
            },
            "expected version '1', found none",
        ),
        (
            Mismatch::Variant {
                expected: "pro-en".into(),
                found: None,
            },
            "expected variant 'pro-en', but it has no variants",
        ),
        (Mismatch::NotInstalled, "not installed"),
    ];
    for (mismatch, text) in texts {
        assert_eq!(mismatch.to_string(), text);
    }
    assert_eq!(Check::Met.to_string(), "met");
    assert_eq!(Check::Met.code(), None);
    let unknown = Check::Undetermined(Unknown::Variant {
        label: "pro-?".into(),
    });
    assert_eq!(unknown.to_string(), "the variant is unknown ('pro-?')");
    assert_eq!(unknown.code(), Some(Code::Undetermined));
    assert_eq!(
        Check::Undetermined(Unknown::Plugin(Undetermined::Shadowed)).to_string(),
        "a must-use plugin or drop-in may hide it"
    );
}

#[test]
fn the_worst_verdict_wins_not_met_then_undetermined_then_met() {
    use Verdict::{Met, NotMet, Undetermined as Und};
    let cases: [(&[Verdict], Verdict); 7] = [
        (&[], Met),
        (&[Met, Met], Met),
        (&[Met, Und], Und),
        (&[Und, Met], Und),
        (&[Met, NotMet, Und], NotMet),
        (&[Und, NotMet], NotMet),
        (&[NotMet, Met], NotMet),
    ];
    for (verdicts, worst) in cases {
        assert_eq!(
            Verdict::worst(verdicts.iter().copied()),
            worst,
            "{verdicts:?}"
        );
    }
    assert_eq!([Met, NotMet, Und].map(Verdict::exit_code), [0, 1, 3]);
    assert_eq!(
        [Met, NotMet, Und].map(Verdict::as_str),
        ["met", "not_met", "undetermined"]
    );
    // A site that could not be read is undetermined; a not-met row
    // elsewhere still wins.
    let site = |checks: Vec<Check>| SiteStatusRun {
        site: "s".into(),
        attempts: 1,
        outcome: Ok(SiteStatus {
            rows: checks
                .into_iter()
                .map(|check| StatusRow {
                    plugin: slug("p"),
                    observed: Observed::Absent,
                    check,
                    ownership: None,
                })
                .collect(),
            unselected: Vec::new(),
            warnings: Vec::new(),
        }),
    };
    let failed = || SiteStatusRun {
        site: "down".into(),
        attempts: 3,
        outcome: Err(Error::Timeout {
            after: Duration::from_secs(1),
            started: false,
        }),
    };
    let not_met = || Check::NotMet(vec![Mismatch::NotInstalled]);
    let report = |sites| StatusReport {
        sites,
        warnings: Vec::new(),
    };
    assert_eq!(report(vec![site(vec![Check::Met])]).verdict(), Met);
    assert_eq!(report(vec![site(vec![]), failed()]).verdict(), Und);
    assert_eq!(
        report(vec![failed(), site(vec![Check::Met, not_met()])]).verdict(),
        NotMet
    );
    assert_eq!(report(Vec::new()).verdict(), Met);
}

/// A report of a read site `a` (an absent, a met and an unselected line)
/// and a failed site `b`.
fn lines_report() -> StatusReport {
    let row = |name: &str, observed, check| StatusRow {
        plugin: slug(name),
        observed,
        check,
        ownership: None,
    };
    let read = SiteStatusRun {
        site: "a".into(),
        attempts: 1,
        outcome: Ok(SiteStatus {
            rows: vec![
                row(
                    "gone",
                    Observed::Absent,
                    Check::NotMet(vec![Mismatch::NotInstalled]),
                ),
                row(
                    "p",
                    installed(PluginStatus::Active, Some("pro-?")),
                    Check::Met,
                ),
            ],
            unselected: vec![Unselected {
                file: Some("odd/odd.php".into()),
                status: PluginStatus::parse("weird"),
                why: Unselectable::UnknownStatus,
            }],
            warnings: Vec::new(),
        }),
    };
    let failed = SiteStatusRun {
        site: "b".into(),
        attempts: 3,
        outcome: Err(Error::Timeout {
            after: Duration::from_secs(1),
            started: false,
        }),
    };
    StatusReport {
        sites: vec![read, failed],
        warnings: Vec::new(),
    }
}

#[test]
fn a_failed_site_becomes_one_undetermined_line_per_requested_slug() {
    let report = lines_report();
    let shown =
        |plugins: &PluginSelection| -> Vec<(String, Option<String>, Verdict, Option<Code>)> {
            report
                .lines(plugins)
                .iter()
                .map(|(site, line)| {
                    let fields = line.fields(true);
                    let plugin = fields.plugin.map(str::to_string);
                    (site.to_string(), plugin, line.verdict(), line.code())
                })
                .collect()
        };
    let read = [
        (
            "a",
            Some("gone"),
            Verdict::NotMet,
            Some(Code::ExpectationNotMet),
        ),
        ("a", Some("p"), Verdict::Met, None),
        ("a", None, Verdict::Undetermined, Some(Code::Undetermined)),
    ];
    let expected = |failed: &[Option<&str>]| {
        let failed = failed
            .iter()
            .map(|plugin| ("b", *plugin, Verdict::Undetermined, Some(Code::Timeout)));
        read.into_iter()
            .chain(failed)
            .map(|(site, plugin, verdict, code)| {
                (site.to_string(), plugin.map(str::to_string), verdict, code)
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        shown(&named(&["gone", "p"])),
        expected(&[Some("gone"), Some("p")])
    );
    assert_eq!(
        shown(&PluginSelection::Project("backwpup".into())),
        expected(&[None])
    );
    assert_eq!(
        shown(&PluginSelection::All {
            exclude: Vec::new()
        }),
        expected(&[None])
    );
}

#[test]
fn line_fields_show_the_site_text_and_a_met_check_only_under_an_assertion() {
    let report = lines_report();
    let plugins = named(&["gone", "p"]);
    let lines = report.lines(&plugins);
    let absent = lines[0].1.fields(false);
    assert_eq!(absent.status, Some("absent"));
    assert_eq!(absent.check, Some(Verdict::NotMet));
    assert_eq!(absent.message.as_deref(), Some("not installed"));
    let met = |assertion| lines[1].1.fields(assertion);
    assert_eq!(
        met(true),
        LineFields {
            plugin: Some("p"),
            status: Some("active"),
            version: Some("1.0"),
            variant: Some("pro-?"),
            variant_known: Some(false),
            file: Some("p/p.php"),
            check: Some(Verdict::Met),
            code: None,
            message: None,
        }
    );
    assert_eq!(met(false).check, None, "a plain query only tells");
    let unselected = lines[2].1.fields(false);
    assert_eq!(
        (unselected.plugin, unselected.status, unselected.file),
        (None, Some("weird"), Some("odd/odd.php"))
    );
    assert_eq!(unselected.check, Some(Verdict::Undetermined));
    assert!(
        unselected
            .message
            .is_some_and(|m| m.contains("does not know"))
    );
    let failed = lines[3].1.fields(false);
    assert_eq!((failed.status, failed.version), (None, None));
    assert_eq!(failed.check, Some(Verdict::Undetermined));
    assert_eq!(failed.code, Some(Code::Timeout));
    assert!(failed.message.is_some());
}

#[test]
fn queries_are_checked_before_any_site_is_reached() {
    let hints = hints();
    let ok = Expectations::new()
        .with_state(ExpectedState::Active)
        .with_version("5.7.7")
        .with_variant("pro-en");
    let named = PluginSelection::Slugs(vec![slug("backwpup-pro")]);
    let problems = |plugins: &PluginSelection, expectations: &Expectations| {
        let query = Query {
            plugins,
            expectations,
        };
        let error = check_query(query, &hints).unwrap_err();
        assert_eq!(error.code(), Code::InvalidInput);
        error
            .problems()
            .iter()
            .map(|p| format!("{}: {}", p.location, p.message))
            .collect::<Vec<_>>()
    };
    let query = Query {
        plugins: &named,
        expectations: &ok,
    };
    assert!(check_query(query, &hints).is_ok());
    let none = Expectations::new();
    assert_eq!(
        problems(&PluginSelection::Slugs(Vec::new()), &none),
        ["plugins: name at least one plugin"]
    );
    assert_eq!(
        problems(&PluginSelection::Project("nope".into()), &none),
        ["project: unknown apvm project 'nope' (known: backwpup, akismet)"]
    );
    let bad = Expectations::new()
        .with_state(ExpectedState::Absent)
        .with_version("")
        .with_variant("pro-xx");
    assert_eq!(
        problems(&named, &bad),
        [
            "version: must not be empty",
            "variant: unknown variant 'pro-xx' (known: free, pro-de, pro-en)",
            "expect: an absent plugin has no version or variant to expect",
        ]
    );
    // Typed names of any length are shown cut and escaped.
    let typed = format!("a\u{1b}{}", "x".repeat(5_000));
    let cut = format!("'a\\u{{1b}}{}…'", "x".repeat(crate::MAX_PRINTED_CHARS - 2));
    let huge = Expectations::new().with_variant(typed.clone());
    assert_eq!(
        problems(&named, &huge),
        [format!(
            "variant: unknown variant {cut} (known: free, pro-de, pro-en)"
        )]
    );
    assert_eq!(
        problems(&PluginSelection::Project(typed), &none),
        [format!(
            "project: unknown apvm project {cut} (known: backwpup, akismet)"
        )]
    );
    let long = "9".repeat(65);
    for (version, message) in [
        ("1\u{7}", r"version: '1\u{7}' holds a control character"),
        (long.as_str(), "version: must be at most 64 bytes"),
    ] {
        let expectations = Expectations::new().with_version(version);
        assert_eq!(problems(&named, &expectations), [message]);
    }
    let longest = Expectations::new().with_version("9".repeat(64));
    assert!(longest.check(&hints).is_ok());
    assert!(!Expectations::new().is_assertion());
    assert!(Expectations::new().with_variant("free").is_assertion());
}

// ── Sites ───────────────────────────────────────────────────────────────

/// Query the single site of `fake`.
///
/// # Arguments
///
/// * `fake` - The transport
/// * `plugins` - Which plugins
/// * `expectations` - What is asserted
async fn query_one(
    fake: &FakeTransport,
    plugins: PluginSelection,
    expectations: Expectations,
) -> SiteStatus {
    let site = sites(&["single"]).remove(0);
    let query = Query {
        plugins: &plugins,
        expectations: &expectations,
    };
    status_site(fake, &site, &hints(), query, &crate::NullReporter)
        .await
        .unwrap()
}

/// `slugs` as a selection.
///
/// # Arguments
///
/// * `slugs` - The slugs
fn named(slugs: &[&str]) -> PluginSelection {
    PluginSelection::Slugs(slugs.iter().map(|s| slug(s)).collect())
}

/// Each row as `plugin status variant verdict`.
///
/// # Arguments
///
/// * `status` - A site's rows
fn rows(status: &SiteStatus) -> Vec<String> {
    status
        .rows
        .iter()
        .map(|row| {
            let (state, variant) = match &row.observed {
                Observed::Absent => ("absent", "-"),
                Observed::Undetermined(_) => ("?", "-"),
                Observed::Installed(plugin) => (
                    plugin.status.as_str(),
                    plugin.variant.as_ref().map_or("-", |v| v.label.as_str()),
                ),
            };
            let verdict = row.check.verdict().as_str();
            format!("{} {state} {variant} {verdict}", row.plugin)
        })
        .collect()
}

#[tokio::test]
async fn rows_follow_the_request_absent_ones_included_with_variants() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(ABSENT, FOUND)]));
    let status = query_one(
        &fake,
        named(&["backwpup-pro", "akismet", "nope", "backwpup"]),
        Expectations::new(),
    )
    .await;
    assert_eq!(
        rows(&status),
        [
            "backwpup-pro inactive pro-en met",
            "akismet inactive - met",
            "nope absent - met",
            "backwpup active free met",
        ]
    );
    assert_eq!(status.verdict(), Verdict::Met);
    assert_eq!(status.warnings, []);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn expectations_mark_each_row_and_need_no_marker_read_without_markers() {
    // backwpup (free) has one unmarked variant: no marker script runs.
    let fake = FakeTransport::new(replies([Reply::ok(LIST)]));
    let status = query_one(
        &fake,
        named(&["backwpup", "akismet", "nope"]),
        Expectations::new().with_state(ExpectedState::Active),
    )
    .await;
    assert_eq!(
        rows(&status),
        [
            "backwpup active free met",
            "akismet inactive - not_met",
            "nope absent - not_met",
        ]
    );
    assert_eq!(
        status.rows[2].check.to_string(),
        "expected active, found 'absent'"
    );
    assert_eq!(status.verdict(), Verdict::NotMet);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn a_variant_is_met_not_met_or_undetermined_by_its_markers() {
    for (de, en, verdict) in [
        (ABSENT, FOUND, Verdict::Met),
        (FOUND, ABSENT, Verdict::NotMet),
        (ABSENT, ABSENT, Verdict::Undetermined),
        (FOUND, FOUND, Verdict::Undetermined),
    ] {
        let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(de, en)]));
        let status = query_one(
            &fake,
            named(&["backwpup-pro"]),
            Expectations::new().with_variant("pro-en"),
        )
        .await;
        assert_eq!(status.verdict(), verdict, "{de} {en}");
    }
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(ABSENT, ABSENT)]));
    let status = query_one(
        &fake,
        named(&["backwpup-pro"]),
        Expectations::new().with_variant("pro-en"),
    )
    .await;
    assert_eq!(
        status.rows[0].check,
        Check::Undetermined(Unknown::Variant {
            label: "pro-?".into()
        })
    );
}

#[tokio::test]
async fn a_project_shows_its_installed_slugs_or_every_slug_absent() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(FOUND, ABSENT)]));
    let project = || PluginSelection::Project("backwpup".into());
    let status = query_one(&fake, project(), Expectations::new()).await;
    assert_eq!(
        rows(&status),
        [
            "backwpup active free met",
            "backwpup-pro inactive pro-de met"
        ]
    );
    // Only free installed: pro is not shown (expanded per site).
    let only_free = r#"[{"name":"backwpup","status":"inactive","version":"5.7.6","file":"backwpup/backwpup.php","title":"BackWPup"}]"#;
    let fake = FakeTransport::new(replies([Reply::ok(only_free)]));
    let status = query_one(&fake, project(), Expectations::new()).await;
    assert_eq!(rows(&status), ["backwpup inactive free met"]);
    // Nothing installed: each slug absent, so `installed` is not met
    // (never vacuously met by an empty selection).
    let akismet = r#"[{"name":"akismet","status":"active","version":"1","file":"akismet/akismet.php","title":"A"}]"#;
    let fake = FakeTransport::new(replies([Reply::ok(akismet)]));
    let expect = Expectations::new().with_state(ExpectedState::Installed);
    let status = query_one(&fake, project(), expect).await;
    assert_eq!(
        rows(&status),
        ["backwpup absent - not_met", "backwpup-pro absent - not_met"]
    );
    assert_eq!(
        status.warnings,
        [],
        "nothing-selected is not a warning here"
    );
}

#[tokio::test]
async fn all_shows_every_regular_plugin_and_tells_what_it_left_out() {
    let fake = FakeTransport::new(replies([Reply::ok(LIST), markers(ABSENT, FOUND)]));
    let plugins = PluginSelection::All {
        exclude: vec![slug("akismet"), slug("nope")],
    };
    let status = query_one(&fake, plugins, Expectations::new()).await;
    assert_eq!(
        rows(&status),
        [
            "backwpup active free met",
            "backwpup-pro inactive pro-en met",
            "hello inactive - met",
        ]
    );
    let warnings: Vec<String> = status.warnings.iter().map(ToString::to_string).collect();
    assert_eq!(warnings, ["excluded 'nope' is not installed here"]);
}

/// A list `--all` cannot fully select: akismet (active), an unknown
/// status, a regular plugin apvm cannot name, `gone` of an unknown status,
/// a must-use plugin.
const PARTLY_SELECTABLE: &str = concat!(
    "[",
    r#"{"name":"akismet","status":"active","version":"5.0","file":"akismet/akismet.php","title":"A"},"#,
    r#"{"name":"odd","status":"paused","version":"1","file":"odd/odd.php","title":"O"},"#,
    r#"{"name":"My Plugin","status":"inactive","version":"2","file":"My Plugin/my.php","title":"M"},"#,
    r#"{"name":"gone","status":"paused","version":"1","file":"gone/gone.php","title":"G"},"#,
    r#"{"name":"mu","status":"must-use","version":"","file":"mu.php","title":"MU"}"#,
    "]"
);

#[tokio::test]
async fn all_under_an_assertion_shows_what_it_cannot_select_as_undetermined() {
    let fake = FakeTransport::new(replies([Reply::ok(PARTLY_SELECTABLE)]));
    let plugins = PluginSelection::All {
        exclude: vec![slug("gone")],
    };
    let expect = Expectations::new().with_state(ExpectedState::Active);
    let status = query_one(&fake, plugins, expect).await;
    assert_eq!(rows(&status), ["akismet active - met"]);
    // Each kind is one undetermined row; `gone` is excluded by name; the
    // must-use plugin is not --all's.
    let unselected: Vec<(Option<&str>, Unselectable, String)> = status
        .unselected
        .iter()
        .map(|u| (u.file.as_deref(), u.why, u.to_string()))
        .collect();
    assert_eq!(
        unselected,
        [
            (
                Some("odd/odd.php"),
                Unselectable::UnknownStatus,
                "'odd/odd.php' has a status apvm does not know ('paused'); --all cannot check it"
                    .to_string()
            ),
            (
                Some("My Plugin/my.php"),
                Unselectable::Unnameable,
                "'My Plugin/my.php' cannot be named in a WP-CLI command; --all cannot check it"
                    .to_string()
            ),
        ]
    );
    assert_eq!(status.unselected[1].status, PluginStatus::Inactive);
    assert_eq!(status.verdict(), Verdict::Undetermined);
    // The rows replace the warnings; `gone` is not "not installed".
    assert_eq!(status.warnings, []);
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn each_kind_left_out_alone_makes_an_assertion_over_all_undetermined() {
    let akismet = r#"{"name":"akismet","status":"active","version":"5.0","file":"akismet/akismet.php","title":"A"}"#;
    use Unselectable::{UnknownStatus, Unnameable, Unreadable};
    let cases: [(&str, &[Unselectable]); 3] = [
        (
            r#"{"name":"odd","status":"paused","version":"1","file":"odd/odd.php","title":"O"}"#,
            &[UnknownStatus],
        ),
        (
            r#"{"name":"My Plugin","status":"inactive","version":"2","file":"My Plugin/my.php","title":"M"}"#,
            &[Unnameable],
        ),
        // A row without a file may be the one WP-CLI takes for any slug, so
        // akismet cannot be named either.
        (
            r#"{"name":null,"status":"inactive","version":"3","file":null,"title":"Bad"}"#,
            &[Unnameable, Unreadable],
        ),
    ];
    for (extra, why) in cases {
        let list = format!("[{akismet},{extra}]");
        let all = || PluginSelection::All {
            exclude: Vec::new(),
        };
        let expect = Expectations::new().with_state(ExpectedState::Active);
        let fake = FakeTransport::new(replies([Reply::ok(list.clone())]));
        let status = query_one(&fake, all(), expect).await;
        let whys: Vec<Unselectable> = status.unselected.iter().map(|u| u.why).collect();
        assert_eq!(whys, why, "{extra}");
        // Only an unreadable row has no file to show.
        for unselected in &status.unselected {
            let unreadable = unselected.why == Unreadable;
            assert_eq!(unselected.file.is_none(), unreadable, "{extra}");
        }
        assert_eq!(status.verdict(), Verdict::Undetermined, "{extra}");
        // A plain query only warns: nothing is asserted of it.
        let fake = FakeTransport::new(replies([Reply::ok(list)]));
        let status = query_one(&fake, all(), Expectations::new()).await;
        assert_eq!(status.unselected, [], "{extra}");
        assert_eq!(status.verdict(), Verdict::Met, "{extra}");
        assert!(!status.warnings.is_empty(), "{extra}");
    }
    // Named slugs and projects never have unselected rows.
    let fake = FakeTransport::new(replies([Reply::ok(PARTLY_SELECTABLE)]));
    let expect = Expectations::new().with_state(ExpectedState::Active);
    let status = query_one(&fake, named(&["akismet"]), expect).await;
    assert_eq!(
        (status.unselected.len(), status.verdict()),
        (0, Verdict::Met)
    );
}

#[tokio::test]
async fn a_plain_all_query_tells_of_unreadable_rows_exactly_once() {
    let list = r#"[{"name":"akismet","status":"active","version":"5.0","file":"akismet/akismet.php","title":"A"},{"name":null,"status":"inactive","version":"3","file":null,"title":"Bad"}]"#;
    let fake = FakeTransport::new(replies([Reply::ok(list)]));
    let all = PluginSelection::All {
        exclude: Vec::new(),
    };
    let status = query_one(&fake, all, Expectations::new()).await;
    let unreadable: Vec<&StatusWarning> = status
        .warnings
        .iter()
        .filter(|w| {
            matches!(
                w,
                StatusWarning::List(ListWarning::UnnamedPlugins { .. })
                    | StatusWarning::Selection(PlanWarning::UnreadableRows { .. })
            )
        })
        .collect();
    assert_eq!(
        unreadable,
        [&StatusWarning::Selection(PlanWarning::UnreadableRows {
            count: 1
        })],
        "{:?}",
        status.warnings
    );
}

#[tokio::test]
async fn a_plugin_a_must_use_one_may_hide_is_resolved_by_the_regular_read() {
    let mu = r#"[{"name":"akismet","status":"must-use","version":"","file":"akismet.php","title":"MU"}]"#;
    let hex: String = "akismet/akismet.php"
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let regular = format!(
        r#"[{{"name":"akismet","status":"active","version":"5.0","file":"akismet/akismet.php","title":"Akismet","file_hex":"{hex}"}}]"#
    );
    let fake = FakeTransport::new(replies([Reply::ok(mu), Reply::ok(regular)]));
    let site = sites(&["single"]).remove(0);
    let events = Events::new();
    let plugins = named(&["akismet"]);
    let expectations = Expectations::new().with_state(ExpectedState::Active);
    let query = Query {
        plugins: &plugins,
        expectations: &expectations,
    };
    let status = status_site(&fake, &site, &hints(), query, &events.reporter())
        .await
        .unwrap();
    assert_eq!(rows(&status), ["akismet active - met"]);
    let Observed::Installed(plugin) = &status.rows[0].observed else {
        panic!("{status:?}")
    };
    assert_eq!(
        (plugin.file.as_str(), plugin.version.as_deref()),
        ("akismet/akismet.php", Some("5.0"))
    );
    let steps = events.all();
    let read = steps.iter().any(|event| {
        matches!(event, SiteEvent::SiteStep { step, .. } if step == "reading regular plugins")
    });
    assert!(read, "{steps:?}");
    assert_eq!(fake.remaining(), 0);
    // Nothing regular behind it: the must-use plugin itself is what the
    // slug names, installed but not active.
    let fake = FakeTransport::new(replies([Reply::ok(mu), Reply::ok("[]")]));
    let status = query_one(&fake, named(&["akismet"]), expectations.clone()).await;
    assert_eq!(rows(&status), ["akismet must-use - not_met"]);
}

#[tokio::test]
async fn an_unreadable_list_fails_the_site_never_shows_it_absent() {
    let fake = FakeTransport::new(replies([Reply::ok("not json")]));
    let site = sites(&["single"]).remove(0);
    let plugins = named(&["akismet"]);
    let expectations = Expectations::new().with_state(ExpectedState::Absent);
    let query = Query {
        plugins: &plugins,
        expectations: &expectations,
    };
    let result = status_site(&fake, &site, &hints(), query, &crate::NullReporter).await;
    assert!(result.is_err(), "{result:?}");
}

/// Transports to fake servers, by server id.
struct Fakes(HashMap<String, Arc<FakeTransport>>);

impl crate::manager::Transports for Fakes {
    fn transport(&self, server: &ResolvedServer) -> Arc<dyn Transport> {
        let fake = self.0.get(&server.id).cloned();
        fake.unwrap_or_else(|| Arc::new(FakeTransport::new(Vec::new()))) as Arc<dyn Transport>
    }
}

/// A manager of sites `(id, replies)`, each on server `s-<id>`.
///
/// # Arguments
///
/// * `sites` - The sites and their fakes' replies
fn manager(sites: Vec<(&str, Vec<Reply>)>) -> SiteManager {
    let mut inventory = Inventory::new();
    let mut fakes = HashMap::new();
    for (id, replies) in sites {
        let server = format!("s-{id}");
        inventory
            .add_server(Server::new(&server, "203.0.113.1"))
            .unwrap();
        let mut site = Site::new(id, &server, "/var/www/single");
        site.url = Some("http://single.test".into());
        inventory.add_site(site).unwrap();
        fakes.insert(server, Arc::new(FakeTransport::new(replies)));
    }
    SiteManager::with_transports(
        inventory,
        hints(),
        Box::new(Fakes(fakes)),
        NonZeroUsize::MIN.saturating_add(1),
    )
}

/// A site whose server cannot be reached.
fn unreachable() -> Vec<Reply> {
    vec![Reply::Fails(Box::new(|| Error::Timeout {
        after: Duration::from_secs(10),
        started: false,
    }))]
}

/// A probe, then `plugin list` with `backwpup` of `status`.
///
/// # Arguments
///
/// * `status` - backwpup's status
fn free(status: &str) -> Vec<Reply> {
    replies([Reply::ok(format!(
        r#"[{{"name":"backwpup","status":"{status}","version":"5.7.6","file":"backwpup/backwpup.php","title":"BackWPup"}}]"#
    ))])
}

#[tokio::test]
async fn the_manager_reports_every_site_and_an_unreachable_one_is_undetermined() {
    let all = Targets::new().with_all_sites(true);
    let plugins = named(&["backwpup"]);
    let expectations = Expectations::new().with_state(ExpectedState::Active);
    let query = Query {
        plugins: &plugins,
        expectations: &expectations,
    };
    let none = &crate::NullReporter;
    // Met everywhere: met.
    let sites = manager(vec![("a", free("active"))]);
    let report = sites.status(&all, query, none).await.unwrap();
    assert_eq!(report.verdict(), Verdict::Met);
    // One unreachable: undetermined, never "not active".
    let sites = manager(vec![("a", free("active")), ("b", unreachable())]);
    let report = sites.status(&all, query, none).await.unwrap();
    assert_eq!(report.verdict(), Verdict::Undetermined);
    let ids: Vec<&str> = report.sites.iter().map(|s| s.site.as_str()).collect();
    assert_eq!(ids, ["a", "b"]);
    let failure = report.sites[1].outcome.as_ref().unwrap_err();
    assert_eq!(failure.code(), Code::Timeout);
    // And one not met: not met wins.
    let sites = manager(vec![
        ("a", free("active")),
        ("b", unreachable()),
        ("c", free("inactive")),
    ]);
    let report = sites.status(&all, query, none).await.unwrap();
    assert_eq!(report.verdict(), Verdict::NotMet);
    assert_eq!(report.verdict().exit_code(), 1);
    // A refused query reaches no site.
    let bad = Expectations::new().with_variant("nope");
    let refused = Query {
        plugins: &plugins,
        expectations: &bad,
    };
    let sites = manager(vec![("a", Vec::new())]);
    let error = sites.status(&all, refused, none).await.unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
}

// ── --ownership ─────────────────────────────────────────────────────────

/// A checked report of `akismet` (`www-data` 33:33, plugins dir `2775`)
/// whose owner and directories listings found `owner` and `dirs`
/// entries; `failed` gives the owner listing an error.
///
/// # Arguments
///
/// * `owner` - Entries of another owner
/// * `dirs` - Directories missing bits
/// * `failed` - Whether the owner listing failed
fn checked(owner: u64, dirs: u64, failed: bool) -> RowOwnership {
    use crate::ops::ownership::{Expected, Listing};
    use crate::remote::OwnerIds;
    let listing = |count: u64| Listing {
        count,
        entries: (0..count).map(|n| format!("e{n}")).collect(),
        ..Listing::default()
    };
    let expected = Expected::new(OwnerIds { uid: 33, gid: 33 }, 0o2775);
    let mut report = OwnershipReport::new("/p/akismet", expected);
    report.findings.owner = listing(owner);
    if failed {
        report.findings.owner.error = Some("exit 1: find: denied".into());
    }
    report.findings.dirs = Some(listing(dirs));
    report.findings.files = Some(listing(0));
    report.findings.open = Some(listing(3));
    RowOwnership::Checked(Box::new(report))
}

#[test]
fn ownership_adds_to_a_check_mismatched_not_met_unknown_undetermined() {
    let owned = checked(0, 0, false);
    let foreign = checked(2, 1, false);
    let unreadable = checked(0, 0, true);
    let off = RowOwnership::NotChecked("the site's ownership policy is off".into());
    let state = Mismatch::NotInstalled;
    // Owned (o+w entries never mismatch): the check is unchanged.
    for check in [Check::Met, Check::NotMet(vec![state.clone()])] {
        assert_eq!(check.clone().with_ownership(Some(&owned)), check);
        assert_eq!(check.clone().with_ownership(None), check);
    }
    // A definite mismatch: not met, listed after the others.
    let mismatch = Mismatch::Ownership(
        "2 entries not owned by uid 33: e0, e1; 1 directories without g+rwxs: e0".into(),
    );
    assert_eq!(
        Check::Met.with_ownership(Some(&foreign)),
        Check::NotMet(vec![mismatch.clone()])
    );
    assert_eq!(
        Check::NotMet(vec![state.clone()]).with_ownership(Some(&foreign)),
        Check::NotMet(vec![state.clone(), mismatch.clone()])
    );
    let variant = Check::Undetermined(Unknown::Variant {
        label: "pro-?".into(),
    });
    assert_eq!(
        variant.clone().with_ownership(Some(&foreign)),
        Check::NotMet(vec![mismatch.clone()])
    );
    assert_eq!(
        mismatch.to_string(),
        "ownership: 2 entries not owned by uid 33: e0, e1; 1 directories without g+rwxs: e0"
    );
    // Cannot tell (a failed listing, policy off): a met row is
    // undetermined; a worse check stays.
    let unknown = Check::Met.with_ownership(Some(&unreadable));
    assert_eq!(unknown.verdict(), Verdict::Undetermined);
    assert_eq!(
        unknown.to_string(),
        "ownership not checked: entries not owned by uid 33 (the check failed: exit 1: find: \
         denied)"
    );
    assert_eq!(
        Check::Met.with_ownership(Some(&off)).to_string(),
        "ownership not checked: the site's ownership policy is off"
    );
    assert_eq!(variant.clone().with_ownership(Some(&off)), variant);
    assert_eq!(
        Check::NotMet(vec![state.clone()]).with_ownership(Some(&unreadable)),
        Check::NotMet(vec![state])
    );
}

#[test]
fn a_busybox_find_makes_the_ownership_undetermined_with_advice() {
    let RowOwnership::Checked(mut report) = checked(0, 0, false) else {
        unreachable!()
    };
    report.findings.owner.error = Some("exit 65: no -uid".into());
    report.findings.owner.unsupported = true;
    let check = Check::Met.with_ownership(Some(&RowOwnership::Checked(report)));
    assert_eq!(check.verdict(), Verdict::Undetermined);
    assert!(
        check
            .to_string()
            .ends_with("install GNU findutils and coreutils"),
        "{check}"
    );
}

#[test]
fn ownership_is_an_assertion_an_absent_plugin_cannot_meet() {
    let ownership = Expectations::new().with_ownership(true);
    assert!(ownership.is_assertion());
    assert!(!Expectations::new().with_ownership(false).is_assertion());
    assert_eq!(
        ownership.evaluate(&Observed::Absent),
        Check::NotMet(vec![Mismatch::NotInstalled])
    );
    assert_eq!(
        ownership.evaluate(&installed(PluginStatus::Active, None)),
        Check::Met
    );
    let absent = ownership.clone().with_state(ExpectedState::Absent);
    let error = absent.check(&hints()).unwrap_err();
    let problems: Vec<String> = error
        .problems()
        .iter()
        .map(|p| format!("{}: {}", p.location, p.message))
        .collect();
    assert_eq!(
        problems,
        ["expect: an absent plugin has no files whose ownership to check"]
    );
    assert!(ownership.check(&hints()).is_ok());
}

/// The answers of a full ownership check (owner, group, dirs, files,
/// open): `owner` as the owner listing's stdout, the rest clean.
///
/// # Arguments
///
/// * `owner` - The owner listing's stdout
fn ownership_check(owner: &str) -> Reply {
    use crate::remote::fake::FakeStep;
    let mut steps = vec![FakeStep::ok(owner)];
    steps.extend((0..4).map(|_| FakeStep::ok("")));
    Reply::Steps(steps)
}

/// Every script the fake was sent, as text.
///
/// # Arguments
///
/// * `fake` - The transport
fn scripts(fake: &FakeTransport) -> String {
    fake.calls()
        .iter()
        .map(|call| format!("{call:?}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn ownership_checks_each_installed_regular_plugin_and_never_repairs() {
    let foreign = "/var/www/single/wp-content/plugins/hello.php\n1\n";
    // The must-use plugin's name is looked up among regular plugins first.
    let fake = FakeTransport::new(replies([
        Reply::ok(LIST),
        Reply::ok("[]"),
        ownership_check(""),
        ownership_check(foreign),
    ]));
    let status = query_one(
        &fake,
        named(&["akismet", "hello", "nope", "apvm-e2e-mu"]),
        Expectations::new().with_ownership(true),
    )
    .await;
    assert_eq!(
        rows(&status),
        [
            "akismet inactive - met",
            "hello inactive - not_met",
            "nope absent - not_met",
            "apvm-e2e-mu must-use - undetermined",
        ]
    );
    assert_eq!(fake.remaining(), 0);
    let report = |index: usize| match &status.rows[index].ownership {
        Some(RowOwnership::Checked(report)) => (**report).clone(),
        other => panic!("{other:?}"),
    };
    // The folder plugin's folder, the single-file plugin's file.
    assert_eq!(
        report(0).entry,
        "/var/www/single/wp-content/plugins/akismet"
    );
    assert!(report(0).findings.is_clean() && report(0).commands.is_empty());
    let hello = report(1);
    assert_eq!(hello.entry, "/var/www/single/wp-content/plugins/hello.php");
    assert!(!hello.repair_allowed, "report only");
    assert_eq!(hello.commands.len(), 1, "{:?}", hello.commands);
    assert!(hello.commands[0].contains("chown -R -P -h -- +33:+33 "));
    assert_eq!(status.rows[2].ownership, None, "absent: nothing to check");
    assert_eq!(
        status.rows[3].ownership,
        Some(RowOwnership::NotChecked(
            "a must-use plugin or drop-in; apvm never touches those".into()
        ))
    );
    // Report only: nothing but reads was sent.
    let sent = scripts(&fake);
    assert!(sent.contains("-uid"), "the checks ran: {sent}");
    for repair in ["chgrp", "chmod", "chown"] {
        assert!(!sent.contains(repair), "{repair}: {sent}");
    }
}

#[tokio::test]
async fn ownership_is_not_checked_on_an_off_site_nor_when_its_check_is_unreadable() {
    // Policy off: no check is sent.
    let fake = FakeTransport::new(replies([Reply::ok(LIST)]));
    let mut site = sites(&["single"]).remove(0);
    site.ownership.value = crate::inventory::OwnershipPolicy::Off;
    let plugins = named(&["akismet"]);
    let expectations = Expectations::new().with_ownership(true);
    let query = Query {
        plugins: &plugins,
        expectations: &expectations,
    };
    let status = status_site(&fake, &site, &hints(), query, &crate::NullReporter)
        .await
        .unwrap();
    assert_eq!(rows(&status), ["akismet inactive - undetermined"]);
    assert_eq!(
        status.rows[0].check.to_string(),
        "ownership not checked: the site's ownership policy is off"
    );
    assert_eq!(fake.remaining(), 0);
    // A check whose output cannot be split: not checked, the site read.
    let fake = FakeTransport::new(replies([Reply::ok(LIST), Reply::ok("garbage")]));
    let status = query_one(&fake, named(&["akismet"]), expectations).await;
    assert_eq!(rows(&status), ["akismet inactive - undetermined"]);
    let text = status.rows[0].check.to_string();
    assert!(
        text.starts_with("ownership not checked: the check could not be read: probe_failed: "),
        "{text}"
    );
}
