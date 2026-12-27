//! Tests of `apvm cache --json` over real cache directories.

use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::{Value, json};
use tempfile::TempDir;

use apvm_core::maintenance::IssueContext;
use apvm_storage::ArtifactStore;

use super::super::tests::{all_actions, clean_args, seed, seed_more};
use super::super::{CacheArgs, repair_text};
use super::*;
use crate::commands::inventory::Recorder;
use crate::commands::json::finish;

/// A cache directory that is deleted with it, missing at first.
struct Cache {
    /// Keeps its parent.
    _parent: TempDir,
    /// The directory.
    dir: PathBuf,
}

/// What a run printed.
struct Ran {
    /// The document.
    document: Value,
    /// The diagnostics.
    err: String,
    /// The questions asked.
    asked: Vec<String>,
    /// The failure.
    failure: Option<Failure>,
}

impl Cache {
    /// No cache yet.
    fn missing() -> Self {
        let parent = TempDir::new().expect("temp dir");
        let dir = parent.path().join("cache");
        Self {
            _parent: parent,
            dir,
        }
    }

    /// Two builds, of `backwpup` and `wp-rocket`, and a release of the first.
    fn seeded() -> Self {
        let cache = Self::missing();
        seed(&cache.dir);
        seed_more(&cache.dir, "backwpup");
        cache
    }

    /// A cache whose database is no database.
    fn corrupt() -> Self {
        let cache = Self::seeded();
        for name in ["apvm.db-wal", "apvm.db-shm"] {
            let _ = fs::remove_file(cache.dir.join(name));
        }
        fs::write(cache.dir.join("apvm.db"), b"not a sqlite database").expect("database");
        cache
    }

    /// Run `action` with `--json`, its question answered with `answer`
    /// (`None`: nobody can be asked), and its document printed.
    fn run(&self, action: &CacheAction, answer: Option<bool>) -> Ran {
        let mut recorder = Recorder::new();
        let result = recorder.run(answer, |console| {
            let reply = reply(action, &CacheMaintenance::new(&self.dir), console);
            finish(reply, console)
        });
        Ran {
            document: serde_json::from_str(&recorder.out).expect("one document"),
            err: recorder.err,
            asked: recorder.asked,
            failure: result.err(),
        }
    }

    /// The directory as a document shows it.
    fn shown(&self) -> String {
        self.dir.display().to_string()
    }

    /// The file of the build of `wp-rocket`.
    fn rocket_file(&self) -> PathBuf {
        let store = ArtifactStore::open(&self.dir).expect("store");
        let builds = store.list_builds(Some("wp-rocket"), None).expect("builds");
        builds[0].artifacts[0].path.clone()
    }

    /// Set the stored build time of `project`'s build, in Unix milliseconds.
    fn set_built_at_ms(&self, project: &str, ms: i64) {
        let database = rusqlite::Connection::open(self.dir.join("apvm.db")).expect("database");
        let changed = database
            .execute(
                "UPDATE builds SET built_at_ms = ?1 WHERE project = ?2",
                rusqlite::params![ms, project],
            )
            .expect("update");
        assert_eq!(changed, 1, "one build of {project}");
    }

    /// `oldest_build` and `newest_build` of `info`.
    fn build_times(&self) -> (Value, Value) {
        let report = &mut self.run(&CacheAction::Info, None).document["report"];
        (report["oldest_build"].take(), report["newest_build"].take())
    }

    /// How many builds and releases it has.
    fn entries(&self) -> u64 {
        let store = ArtifactStore::open(&self.dir).expect("store");
        let usage = store.usage().expect("usage");
        usage.build_count + usage.release_count
    }
}

/// Stored times (`built_at_ms`) and the text `info` has for each, without its
/// `Z`: no fraction for a whole second, else three digits, trailing zeros
/// kept. The Node.js bindings pin the same times with their own ending.
const GOLDEN_TIMES: [(i64, &str); 9] = [
    (0, "1970-01-01T00:00:00"),
    (-1, "1969-12-31T23:59:59.999"),
    (951_782_400_000, "2000-02-29T00:00:00"),
    (1_791_541_351_000, "2026-10-09T10:22:31"),
    (1_791_541_351_100, "2026-10-09T10:22:31.100"),
    (1_791_541_351_120, "2026-10-09T10:22:31.120"),
    (1_791_541_351_123, "2026-10-09T10:22:31.123"),
    (253_402_207_200_999, "9999-12-30T22:00:00.999"),
    (-62_167_219_200_000, "0000-01-01T00:00:00"),
];

/// `clear`, confirmed with `-y` or not.
fn clear_with(yes: bool) -> CacheAction {
    CacheAction::Clear { yes }
}

/// The `notices` of a document whose one advice is `message`.
fn hint(message: &str) -> Value {
    json!([{"kind": "hint", "message": message}])
}

#[test]
fn without_a_cache_there_is_no_report_and_nothing_is_created_or_asked() {
    let cache = Cache::missing();
    for action in all_actions() {
        let ran = cache.run(&action, None);
        let expected = match action {
            CacheAction::Verify { checksum } => json!({
                "schema": 1, "ok": true, "cache_dir": cache.shown(),
                "check": if checksum { "checksum" } else { "size" },
                "issues": null, "remedies": [],
            }),
            _ => json!({"schema": 1, "cache_dir": cache.shown(), "report": null}),
        };
        assert_eq!(ran.document, expected, "{action:?}");
        assert!(ran.failure.is_none(), "{action:?}: {:?}", ran.failure);
        assert_eq!(ran.err, "", "{action:?}");
        assert!(ran.asked.is_empty(), "{action:?}");
    }
    assert!(!cache.dir.exists());
}

#[test]
fn info_has_the_totals_the_times_and_every_project() {
    let cache = Cache::seeded();
    let mut ran = cache.run(&CacheAction::Info, None);
    let report = &mut ran.document["report"];
    for time in ["oldest_build", "newest_build"] {
        let time = report[time].take();
        let time = time.as_str().expect("a time");
        DateTime::parse_from_rfc3339(time).expect("RFC 3339 with an offset");
    }
    assert!(report["database_bytes"].take().as_u64() > Some(0));
    let project = |name: &str, bytes: u64, releases: u64| {
        json!({"project": name, "builds_bytes": bytes, "releases_bytes": releases * 10,
               "build_count": 1, "release_count": releases})
    };
    assert_eq!(
        ran.document,
        json!({"schema": 1, "cache_dir": cache.shown(), "report": {
            "total_bytes": 34, "builds_bytes": 24, "releases_bytes": 10,
            "build_count": 2, "release_count": 1, "file_count": 3,
            "database_bytes": null, "oldest_build": null, "newest_build": null,
            "projects": [project("backwpup", 10, 1), project("wp-rocket", 14, 0)],
        }})
    );
}

#[test]
fn the_view_of_info_has_every_value_in_its_place() {
    let time = |text: &str| Some(text.parse::<DateTime<Utc>>().expect("a time"));
    let report = UsageReport {
        total_bytes: 1,
        builds_bytes: 2,
        releases_bytes: 3,
        build_count: 4,
        release_count: 5,
        file_count: 6,
        database_bytes: 7,
        oldest_build: time("2026-01-02T03:04:05Z"),
        newest_build: time("2026-06-07T08:09:10Z"),
        projects: vec![ProjectUsage {
            project: "p".to_string(),
            builds_bytes: 8,
            releases_bytes: 9,
            build_count: 10,
            release_count: 11,
        }],
    };
    assert_eq!(
        serde_json::to_value(Usage::from(report)).expect("serializes"),
        json!({"total_bytes": 1, "builds_bytes": 2, "releases_bytes": 3, "build_count": 4,
               "release_count": 5, "file_count": 6, "database_bytes": 7,
               "oldest_build": "2026-01-02T03:04:05Z", "newest_build": "2026-06-07T08:09:10Z",
               "projects": [{"project": "p", "builds_bytes": 8, "releases_bytes": 9,
                             "build_count": 10, "release_count": 11}]})
    );
}

#[test]
fn info_writes_every_time_exactly_as_released_versions_do() {
    let cache = Cache::seeded();
    for (ms, text) in GOLDEN_TIMES {
        cache.set_built_at_ms("backwpup", ms);
        cache.set_built_at_ms("wp-rocket", ms);
        let expected = json!(format!("{text}Z"));
        assert_eq!(cache.build_times(), (expected.clone(), expected), "{ms} ms");
    }
}

#[test]
fn info_has_the_oldest_and_the_newest_time_each_in_its_field() {
    let cache = Cache::seeded();
    let expected = (
        json!("1969-12-31T23:59:59.999Z"),
        json!("2026-10-09T10:22:31.120Z"),
    );
    // Both ways round, so neither field just follows the order of the rows.
    for (older, newer) in [("backwpup", "wp-rocket"), ("wp-rocket", "backwpup")] {
        cache.set_built_at_ms(older, -1);
        cache.set_built_at_ms(newer, 1_791_541_351_120);
        assert_eq!(cache.build_times(), expected, "{older} is older");
    }
}

#[test]
fn info_of_an_empty_cache_has_no_times() {
    let cache = Cache::missing();
    drop(ArtifactStore::open(&cache.dir).expect("store"));
    let report = cache.run(&CacheAction::Info, None).document["report"].take();
    assert_eq!(report["oldest_build"], Value::Null);
    assert_eq!(report["newest_build"], Value::Null);
    assert_eq!(report["projects"], json!([]));
}

#[test]
fn clean_tells_what_it_removed_or_would() {
    let cache = Cache::seeded();
    for (dry_run, left) in [(true, 3), (false, 1)] {
        let args = CleanArgs {
            project: Some("backwpup".to_string()),
            dry_run,
            ..clean_args()
        };
        let ran = cache.run(&CacheAction::Clean(args), None);
        assert_eq!(
            ran.document,
            json!({"schema": 1, "cache_dir": cache.shown(), "report": {
                "dry_run": dry_run, "builds_deleted": 1, "releases_deleted": 1,
                "bytes_freed": 20, "failures": [],
            }})
        );
        assert_eq!(ran.err, "");
        assert_eq!(cache.entries(), left);
    }
}

#[cfg(unix)]
#[test]
fn what_clean_and_clear_could_not_remove_is_told_with_its_remedy_and_does_not_fail() {
    for action in [CacheAction::Clean(clean_args()), clear_with(true)] {
        let cache = Cache::seeded();
        // The store removes nothing behind a symlink.
        let version = cache.dir.join("wp-rocket/commits/3.17.4");
        let elsewhere = cache.dir.with_file_name("elsewhere");
        fs::rename(&version, &elsewhere).expect("move");
        std::os::unix::fs::symlink(&elsewhere, &version).expect("symlink");

        let ran = cache.run(&action, None);
        assert!(ran.failure.is_none(), "{action:?}: {:?}", ran.failure);
        let report = &ran.document["report"];
        assert_eq!(report["builds_deleted"], 2, "{action:?}");
        let failure = report["failures"][0].as_str().expect("a failure");
        assert!(failure.contains("behind a symlink"), "{failure}");
        assert_eq!(ran.document["notices"], hint(GC_RETRIES), "{action:?}");
        assert_eq!(
            ran.err,
            failures_text(&[failure.to_string()], GC_RETRIES),
            "{action:?}"
        );
    }
}

#[test]
fn a_refused_filter_is_invalid_input_with_or_without_a_cache() {
    let mut age = clean_args();
    age.older_than = Some("30y".to_string());
    let mut project = clean_args();
    project.project = Some("Bad/Name".to_string());
    let refused = [CacheAction::Clean(age), CacheAction::Clean(project)];
    for cache in [Cache::missing(), Cache::seeded()] {
        for (action, part) in refused.iter().zip(["unknown time unit", "invalid project"]) {
            let error = cache.run(action, None).document["error"].take();
            assert_eq!(error["code"], "invalid_input", "{error}");
            let message = error["message"].as_str().expect("a message");
            assert!(message.contains(part), "{message}");
        }
    }
}

#[test]
fn the_view_of_gc_has_every_count() {
    let report = GcReport {
        stale_build_rows: 1,
        stale_release_rows: 2,
        orphan_dirs_removed: 3,
        orphan_bytes_removed: 4,
        stale_temp_files_removed: 5,
        damaged_artifacts: 6,
        damaged_bytes_removed: 7,
        failures: vec!["/c/a.zip: denied".to_string()],
    };
    assert_eq!(
        serde_json::to_value(Collected::from(report)).expect("serializes"),
        json!({"stale_build_rows": 1, "stale_release_rows": 2, "orphan_dirs_removed": 3,
               "orphan_bytes_removed": 4, "stale_temp_files_removed": 5, "damaged_artifacts": 6,
               "damaged_bytes_removed": 7, "failures": ["/c/a.zip: denied"]})
    );
}

#[cfg(unix)]
#[test]
fn what_gc_left_in_place_is_told_without_failing() {
    let cache = Cache::seeded();
    let version = cache.dir.join("wp-rocket/commits/3.17.4");
    let elsewhere = cache.dir.with_file_name("elsewhere");
    fs::write(cache.rocket_file(), b"resized").expect("damage");
    fs::rename(&version, &elsewhere).expect("move");
    std::os::unix::fs::symlink(&elsewhere, &version).expect("symlink");

    let ran = cache.run(&CacheAction::Gc { checksum: false }, None);
    assert!(ran.failure.is_none(), "{:?}", ran.failure);
    let failures = &ran.document["report"]["failures"];
    let failure = failures[0].as_str().expect("a failure");
    assert_eq!(ran.err, left_in_place_text(&[failure.to_string()]));
    assert_eq!(ran.document["notices"], Value::Null);
}

#[test]
fn each_kind_of_problem_has_its_own_fields() {
    let text = |text: &str| text.to_string();
    let problem = |kind: &str, expected: Value, actual: Value, details: Value| json!({"kind": kind, "expected": expected, "actual": actual, "details": details});
    for (found, expected) in [
        (
            VerifyProblem::Missing,
            problem("missing", Value::Null, Value::Null, Value::Null),
        ),
        (
            VerifyProblem::SizeMismatch {
                expected: 3,
                actual: 4,
            },
            problem("size_mismatch", json!(3), json!(4), Value::Null),
        ),
        (
            VerifyProblem::ChecksumMismatch {
                expected: text("aa"),
                actual: text("bb"),
            },
            problem("checksum_mismatch", json!("aa"), json!("bb"), Value::Null),
        ),
        (
            VerifyProblem::Unreadable {
                details: text("denied"),
            },
            problem("unreadable", Value::Null, Value::Null, json!("denied")),
        ),
        (
            VerifyProblem::InvalidRecord {
                details: text("negative"),
            },
            problem(
                "invalid_record",
                Value::Null,
                Value::Null,
                json!("negative"),
            ),
        ),
    ] {
        let issue = VerifyIssue {
            project: text("p"),
            context: IssueContext::Release { tag: text("v1") },
            filename: text("f.zip"),
            path: "/c/p/releases/v1/f.zip".into(),
            problem: found,
        };
        assert_eq!(
            serde_json::to_value(Issue::from(issue)).expect("serializes"),
            json!({"project": "p", "filename": "f.zip", "path": "/c/p/releases/v1/f.zip",
                   "problem": expected})
        );
    }
}

#[test]
fn verify_fails_with_its_report_and_the_texts_diagnostics() {
    let cache = Cache::seeded();
    let verify = |checksum| CacheAction::Verify { checksum };
    let healthy = cache.run(&verify(true), None);
    assert_eq!(
        healthy.document,
        json!({"schema": 1, "ok": true, "cache_dir": cache.shown(), "check": "checksum",
               "issues": [], "remedies": []})
    );
    assert_eq!(
        (healthy.err.as_str(), healthy.failure.is_none()),
        ("", true)
    );

    let path = cache.rocket_file();
    fs::remove_file(&path).expect("damage");
    let ran = cache.run(&verify(false), None);
    let gc = "Run `apvm cache gc` to remove the damaged entries; the next build caches them again.";
    let problem = json!({"kind": "missing", "expected": null, "actual": null, "details": null});
    assert_eq!(
        ran.document,
        json!({"schema": 1, "ok": false, "cache_dir": cache.shown(), "check": "size",
               "issues": [{"project": "wp-rocket", "filename": "wp-rocket-3.17.4.zip",
                           "path": path.display().to_string(), "problem": problem}],
               "remedies": [gc]})
    );
    assert_eq!(
        ran.err,
        format!("Found 1 cache issue(s):\n  - [wp-rocket] wp-rocket-3.17.4.zip: missing\n\n{gc}\n")
    );
    let failure = ran.failure.expect("it fails");
    assert_eq!(failure.exit_code(), 1);
    assert_eq!(failure.code(), CACHE_DAMAGED);
    let action = verify(false);
    let text = CacheArgs { action }.execute(&cache.dir);
    assert_eq!(failure.to_string(), text.expect_err("too").to_string());
}

#[test]
fn repair_tells_what_it_did_and_what_to_do_about_releases() {
    let cache = Cache::corrupt();
    let ran = cache.run(&CacheAction::Repair, None);
    assert!(ran.failure.is_none(), "{:?}", ran.failure);
    let report = &ran.document["report"];
    let copy = report["quarantined_database"].as_str().expect("a copy");
    assert!(fs::exists(copy).expect("readable"), "{copy}");
    assert_eq!(
        *report,
        json!({"outcome": "recovered", "quarantined_database": copy, "builds_adopted": 2,
               "artifacts_adopted": 2, "entries_skipped": 0, "orphan_release_dirs": 1})
    );
    let advice = "1 cached release(s) could not be re-indexed (re-download or `apvm cache gc`)";
    assert_eq!(ran.document["notices"], hint(advice));

    let again = cache.run(&CacheAction::Repair, None);
    assert_eq!(
        again.document,
        json!({"schema": 1, "cache_dir": cache.shown(), "report": {
            "outcome": "healthy", "quarantined_database": null, "builds_adopted": 0,
            "artifacts_adopted": 0, "entries_skipped": 0, "orphan_release_dirs": 0}})
    );
}

#[test]
fn the_outcome_of_repair_is_that_of_the_text() {
    for (copy, rebuilt, outcome, text) in [
        (None, false, "healthy", "Cache database is healthy"),
        (None, true, "rebuilt", "Rebuilt the missing"),
        (Some("/c/copy"), false, "recovered", "Recovered a corrupt"),
        (Some("/c/copy"), true, "recovered", "Recovered a corrupt"),
    ] {
        let report = RepairReport {
            quarantined_database: copy.map(PathBuf::from),
            rebuilt_missing_database: rebuilt,
            entries_skipped: 4,
            ..RepairReport::default()
        };
        assert!(repair_text(&report).starts_with(text), "{outcome}");
        let view = serde_json::to_value(Repaired::from(report)).expect("serializes");
        assert_eq!(view["outcome"], outcome);
        assert_eq!(view["quarantined_database"], json!(copy));
        assert_eq!(view["entries_skipped"], 4);
    }
}

#[test]
fn a_corrupt_database_is_cache_failed_with_its_remedy_in_the_message_only() {
    let cache = Cache::corrupt();
    for action in all_actions() {
        if matches!(action, CacheAction::Repair) {
            continue;
        }
        let ran = cache.run(&action, Some(true));
        let error = &ran.document["error"];
        assert_eq!(error["code"], "cache_failed", "{action:?}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("run `apvm cache repair`"), "{message}");
        assert_eq!(message, ran.failure.expect("it fails").to_string());
        assert_eq!(ran.document["notices"], Value::Null, "{action:?}");
        assert!(ran.asked.is_empty(), "{action:?}: no question about it");
    }
}

#[test]
fn someone_elses_directory_is_refused_and_left_as_it_is() {
    let cache = Cache::missing();
    let precious = cache.dir.join("my-plugin/releases/1.0/important.txt");
    fs::create_dir_all(precious.parent().expect("a parent")).expect("directories");
    fs::write(&precious, b"user data").expect("file");
    for action in all_actions() {
        let ran = cache.run(&action, Some(true));
        assert_eq!(ran.document["error"]["code"], "cache_failed", "{action:?}");
        assert!(ran.asked.is_empty(), "{action:?}");
    }
    assert!(precious.exists());
    assert_eq!(fs::read_dir(&cache.dir).expect("directory").count(), 1);
}

// Unix only: permission bits; skipped where they are not enforced (root).
#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_read_is_an_error_not_an_empty_cache() {
    use std::os::unix::fs::PermissionsExt;
    let cache = Cache::seeded();
    let chmod = |mode: u32| {
        fs::set_permissions(&cache.dir, fs::Permissions::from_mode(mode)).expect("chmod");
    };
    chmod(0o000);
    if fs::read_dir(&cache.dir).is_ok() {
        chmod(0o755);
        eprintln!("skipped: permissions are not enforced for this user");
        return;
    }
    let runs: Vec<Ran> = all_actions()
        .iter()
        .map(|action| cache.run(action, Some(true)))
        .collect();
    chmod(0o755);
    for ran in runs {
        let error = &ran.document["error"];
        assert_eq!(error["code"], "cache_failed", "{error}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("Permission denied"), "{message}");
        assert!(ran.asked.is_empty());
    }
    assert_eq!(cache.entries(), 3);
}

#[test]
fn clear_that_nobody_can_confirm_is_refused_and_removes_nothing() {
    let cache = Cache::seeded();
    let ran = cache.run(&clear_with(false), None);
    let message = format!(
        "not clearing the cache in {}: it needs a confirmation, and stdin is not a terminal; \
         pass -y (--yes) to clear it without asking",
        cache.shown()
    );
    assert_eq!(
        ran.document,
        json!({"schema": 1, "error":
               {"code": "confirmation_required", "message": message, "problems": []}})
    );
    assert_eq!(ran.failure.expect("it fails").exit_code(), 1);
    assert_eq!(cache.entries(), 3);
}

#[test]
fn clear_whose_question_cannot_be_asked_removes_nothing() {
    let cache = Cache::seeded();
    let result = Recorder::new().run_asking(
        |_| Err(io::Error::other("closed")),
        |console| {
            reply(
                &clear_with(false),
                &CacheMaintenance::new(&cache.dir),
                console,
            )
        },
    );
    assert!(matches!(result, Err(Failure::Prompt(_))), "{result:?}");
    assert_eq!(cache.entries(), 3);
}

#[test]
fn clear_asks_once_and_does_as_answered() {
    let question = |cache: &Cache| {
        format!(
            "Remove ALL cached artifacts in {}? [y/N]",
            cache.dir.display()
        )
    };
    let cache = Cache::seeded();
    let declined = cache.run(&clear_with(false), Some(false));
    assert_eq!(
        declined.document,
        json!({"schema": 1, "operation": "cache clear", "aborted": true, "ok": true})
    );
    assert_eq!(declined.err, "Aborted. Nothing was removed.\n");
    assert_eq!(declined.asked, [question(&cache)]);
    assert!(declined.failure.is_none());
    assert_eq!(cache.entries(), 3);

    for (yes, answer) in [(false, Some(true)), (true, None)] {
        let cache = Cache::seeded();
        let ran = cache.run(&clear_with(yes), answer);
        assert_eq!(
            ran.document,
            json!({"schema": 1, "cache_dir": cache.shown(), "report": {
                "dry_run": false, "builds_deleted": 2, "releases_deleted": 1,
                "bytes_freed": 34, "failures": []}})
        );
        assert_eq!(ran.asked.len(), usize::from(!yes), "-y asks nothing");
        assert_eq!(ran.err, "");
        assert_eq!(cache.entries(), 0);
    }
}
