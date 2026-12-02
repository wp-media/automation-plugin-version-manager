//! Tests of the run log: names, dates, lines, permissions and retention.

use std::time::Duration;

use super::*;
use crate::error::Code;
use crate::remote::Exit;

/// 2026-10-09T10:22:31.123Z.
fn sample_time() -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_791_541_351_123)
}

/// A clock stuck at [`sample_time`].
fn fixed_clock() -> SystemTime {
    sample_time()
}

/// The names of the files in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("listed")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("utf-8")
        })
        .collect();
    names.sort();
    names
}

/// A run log name `seconds` seconds after 2026-01-01T00:00:00Z.
fn old_log(seconds: u64, operation: &str) -> String {
    let start = UNIX_EPOCH + Duration::from_secs(1_767_225_600 + seconds);
    format!("{}.log", file_stem(start, operation))
}

// ── dates ────────────────────────────────────────────────────────────────

#[test]
fn utc_fields_follow_the_gregorian_calendar() {
    let at = |secs: u64| Utc::of(UNIX_EPOCH + Duration::from_secs(secs));
    let date = |utc: Utc| {
        (
            utc.year, utc.month, utc.day, utc.hour, utc.minute, utc.second,
        )
    };
    assert_eq!(date(at(0)), (1970, 1, 1, 0, 0, 0));
    assert_eq!(date(at(951_782_400)), (2000, 2, 29, 0, 0, 0));
    assert_eq!(date(at(951_868_799)), (2000, 2, 29, 23, 59, 59));
    assert_eq!(date(at(4_107_542_400)), (2100, 3, 1, 0, 0, 0));
    assert_eq!(date(at(1_767_225_599)), (2025, 12, 31, 23, 59, 59));
    assert_eq!(date(Utc::of(sample_time())), (2026, 10, 9, 10, 22, 31));
    assert_eq!(Utc::of(sample_time()).millis, 123);
}

#[test]
fn a_time_before_1970_reads_as_the_epoch() {
    let before = UNIX_EPOCH - Duration::from_secs(10);
    assert_eq!(line_stamp(before), "1970-01-01T00:00:00.000Z");
}

#[test]
fn names_and_lines_carry_utc_stamps() {
    assert_eq!(
        file_stem(sample_time(), "install"),
        "2026-10-09T10-22-31Z-install"
    );
    assert_eq!(line_stamp(sample_time()), "2026-10-09T10:22:31.123Z");
}

#[test]
fn run_log_names_are_recognized_exactly() {
    for name in [
        "2026-10-09T10-22-31Z-install.log",
        "2026-10-09T10-22-31Z-list-2.log",
        "2026-10-09T10-22-31Z-a.log",
    ] {
        assert!(is_log_name(name), "{name}");
    }
    for name in [
        "2026-10-09T10-22-31Z.log",
        "2026-10-09T10-22-31Z-.log",
        "2026-10-09T10-22-31Z-Install.log",
        "2026-10-09T10-22-31Z-install.txt",
        "2026-10-09T10:22:31Z-install.log",
        "2026-10-09 10-22-31Z-install.log",
        "notes.log",
        "x026-10-09T10-22-31Z-install.log",
        "2026-10-09T10-22-31Zxinstall.log",
        "2026-10-09T10-22-31Z-in stall.log",
        "",
    ] {
        assert!(!is_log_name(name), "{name}");
    }
}

#[test]
fn operation_names_are_checked() {
    for operation in [
        "install",
        "list",
        "wp-run",
        "a",
        "is-active",
        "x2",
        "a-b2",
        "-",
        "a-",
        &"a".repeat(OPERATION_MAX),
    ] {
        assert!(check_operation(operation).is_ok(), "{operation}");
    }
    for operation in [
        "",
        "Install",
        "a/b",
        "..",
        "a b",
        "x\u{1b}",
        &"a".repeat(33),
        // Would read as a same-second suffix of `list`.
        "list-2",
        "a-0",
        "is-active-10",
    ] {
        let error = check_operation(operation).expect_err("refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{operation:?}");
    }
    let error = check_operation("a/b").expect_err("refused");
    assert_eq!(
        error.to_string(),
        "run log operation 'a/b': must be 1 to 32 of a-z, 0-9 and '-', not ending in \
         '-<digits>'"
    );
}

#[test]
fn a_same_second_suffix_is_split_from_the_operation() {
    assert_eq!(split_attempt("install"), ("install", None));
    assert_eq!(split_attempt("install-2"), ("install", Some(2)));
    assert_eq!(split_attempt("install-10"), ("install", Some(10)));
    assert_eq!(split_attempt("is-active-3"), ("is-active", Some(3)));
    assert_eq!(split_attempt("is-active"), ("is-active", None));
    assert_eq!(split_attempt("x2"), ("x2", None));
    assert_eq!(split_attempt("a-"), ("a-", None));
    assert_eq!(split_attempt("-5"), ("-5", None));
    assert_eq!(split_attempt("a-2b"), ("a-2b", None));
    // Too big for a number: the whole text is the operation.
    assert_eq!(split_attempt("a-99999999999"), ("a-99999999999", None));
}

#[test]
fn run_logs_rank_by_start_then_same_second_number_then_operation() {
    let in_order = [
        "2026-10-09T10-22-30Z-list-7.log",
        "2026-10-09T10-22-31Z-install.log",
        "2026-10-09T10-22-31Z-list.log",
        "2026-10-09T10-22-31Z-install-2.log",
        "2026-10-09T10-22-31Z-install-3.log",
        "2026-10-09T10-22-31Z-install-10.log",
        "2026-10-09T10-22-32Z-list.log",
    ];
    let mut shuffled = in_order.to_vec();
    shuffled.reverse();
    shuffled.swap(1, 4);
    shuffled.sort_by_key(|name| LogRank::of(name).expect("a run log"));
    assert_eq!(shuffled, in_order);
    assert_eq!(
        LogRank::of("2026-10-09T10-22-31Z-is-active-2.log"),
        Some(LogRank {
            stamp: "2026-10-09T10-22-31Z".to_string(),
            attempt: 2,
            operation: "is-active".to_string(),
        })
    );
    assert_eq!(LogRank::of("notes.log"), None);
    assert_eq!(LogRank::of("2026-10-09T10-22-31Z-.log"), None);
}

// ── lines ────────────────────────────────────────────────────────────────

#[test]
fn every_event_has_its_lines() {
    let cases = [
        (
            SiteEvent::RunStarted {
                sites: vec!["shop".into(), "blog".into()],
            },
            vec!["pass: 2 site(s): shop, blog"],
        ),
        (
            SiteEvent::SiteStarted {
                site: "shop".into(),
            },
            vec!["shop: started"],
        ),
        (
            SiteEvent::SiteStep {
                site: "shop".into(),
                step: "probing".into(),
            },
            vec!["shop: probing"],
        ),
        (
            SiteEvent::SiteRetrying {
                site: "shop".into(),
                code: Code::SshTimeout,
                attempt: 2,
                attempts: 3,
                delay: Duration::from_secs(1),
            },
            vec!["shop: ssh_timeout; attempt 2 of 3 in 1000 ms"],
        ),
        (
            SiteEvent::SiteWarning {
                site: "shop".into(),
                message: "PHP notice".into(),
            },
            vec!["shop: warning: PHP notice"],
        ),
        (
            SiteEvent::SiteFinished {
                site: "shop".into(),
                outcome: SiteOutcome::Done,
            },
            vec!["shop: done"],
        ),
        (
            SiteEvent::SiteFinished {
                site: "blog".into(),
                outcome: SiteOutcome::Failed {
                    code: Code::SshAuthFailed,
                    message: "denied".into(),
                },
            },
            vec!["blog: failed (ssh_auth_failed): denied"],
        ),
        (
            SiteEvent::RunFinished { done: 1, failed: 1 },
            vec!["pass: 1 done, 1 failed"],
        ),
    ];
    for (event, lines) in cases {
        assert_eq!(describe(&event), lines, "{event:?}");
    }
}

#[test]
fn a_command_logs_its_exit_and_output_line_by_line() {
    let command = CommandEvent::new(
        "wp plugin list",
        Exit::Status(1),
        b"[]\n",
        b"Warning: one\r\nError: two\n",
        Duration::from_millis(42),
    )
    .with_stdout_truncated(true);
    let event = SiteEvent::Command {
        site: "shop".into(),
        command,
    };
    assert_eq!(
        describe(&event),
        [
            "shop: $ wp plugin list",
            "shop: exit status 1, after 42 ms",
            "shop: stdout| []",
            "shop: stdout cut",
            "shop: stderr| Warning: one",
            "shop: stderr| Error: two",
        ]
    );
}

#[test]
fn calls_that_did_not_end_with_a_status_say_how_they_ended() {
    let line = |exit: Exit| {
        let command = CommandEvent::new("wp cli version", exit, b"", b"", Duration::from_secs(2));
        describe(&SiteEvent::Command {
            site: "shop".into(),
            command,
        })[1]
            .clone()
    };
    assert_eq!(
        line(Exit::TransportFailed),
        "shop: the transport failed (exit 255), after 2000 ms"
    );
    assert_eq!(
        line(Exit::Killed { signal: Some(9) }),
        "shop: killed by signal 9, after 2000 ms"
    );
    assert_eq!(line(Exit::TimedOut), "shop: timed out, after 2000 ms");
    assert_eq!(
        line(Exit::Status(254)),
        "shop: exit status 254, after 2000 ms"
    );
}

#[test]
fn remote_text_is_escaped_in_the_log() {
    let command = CommandEvent::new(
        "wp \u{1b}[2J",
        Exit::Status(0),
        b"a\x1b[31mred\x07",
        b"",
        Duration::ZERO,
    );
    let lines = describe(&SiteEvent::Command {
        site: "shop".into(),
        command,
    });
    assert_eq!(lines[0], "shop: $ wp \\u{1b}[2J");
    assert_eq!(lines[2], "shop: stdout| a\\u{1b}[31mred\\u{7}");
    let warning = describe(&SiteEvent::SiteWarning {
        site: "s\u{202e}x".into(),
        message: "line\nbreak".into(),
    });
    assert_eq!(warning, ["s\\u{202e}x: warning: line\\u{a}break"]);
    assert!(
        lines
            .iter()
            .chain(&warning)
            .all(|line| !line.chars().any(char::is_control))
    );
}

// ── the file ─────────────────────────────────────────────────────────────

#[test]
fn a_callers_note_is_stamped_and_escaped_like_an_event() {
    let temp = tempfile::tempdir().expect("tempdir");
    let log = LogFileReporter::create_at(temp.path(), "install", sample_time(), fixed_clock)
        .expect("log");
    log.note("package: 'a.zip'\nforged line\u{1b}[2J");
    let path = log.finish().expect("finished");
    let text = fs::read_to_string(&path).expect("read");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(
        text.starts_with("2026-10-09T10:22:31.123Z package: 'a.zip'"),
        "{text}"
    );
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn a_run_log_is_created_private_and_written_line_by_line() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("logs").join("sites");
    let log = LogFileReporter::create_at(&dir, "list", sample_time(), fixed_clock).expect("log");
    assert_eq!(log.path(), dir.join("2026-10-09T10-22-31Z-list.log"));
    log.report(&SiteEvent::SiteStarted {
        site: "shop".into(),
    });
    log.report(&SiteEvent::RunFinished { done: 1, failed: 0 });
    let path = log.finish().expect("finished");
    assert_eq!(
        fs::read_to_string(&path).expect("read"),
        "2026-10-09T10:22:31.123Z shop: started\n2026-10-09T10:22:31.123Z pass: 1 done, 0 failed\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&temp.path().join("logs")), 0o700);
    }
}

#[test]
fn the_real_clock_names_a_log_too() {
    let temp = tempfile::tempdir().expect("tempdir");
    let log = LogFileReporter::create(temp.path(), "status").expect("log");
    let name = log
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("name");
    assert!(is_log_name(name), "{name}");
    assert!(name.ends_with("-status.log"), "{name}");
}

#[test]
fn an_existing_directory_keeps_its_mode() {
    let temp = tempfile::tempdir().expect("tempdir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o750)).expect("chmod");
    }
    LogFileReporter::create_at(temp.path(), "list", sample_time(), fixed_clock).expect("log");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(temp.path())
            .expect("meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o750);
    }
}

#[cfg(unix)]
#[test]
fn log_directories_others_control_are_refused() {
    assert!(log_dir_rule(501, 0o40700, 501).is_ok());
    assert!(log_dir_rule(501, 0o40755, 501).is_ok());
    assert!(log_dir_rule(501, 0o41777, 501).is_ok(), "sticky");
    assert_eq!(
        log_dir_rule(0, 0o40755, 501),
        Err("belongs to user 0, not to this user (501)".to_string())
    );
    assert_eq!(
        log_dir_rule(502, 0o40700, 501),
        Err("belongs to user 502, not to this user (501)".to_string())
    );
    for mode in [0o40775, 0o40757, 0o40777] {
        let why = log_dir_rule(501, mode, 501).expect_err("writable by others");
        assert!(why.contains("without the sticky bit"), "{mode:o}: {why}");
    }
}

#[cfg(unix)]
#[test]
fn a_group_writable_log_directory_is_refused_before_anything_is_written() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("logs");
    fs::create_dir(&dir).expect("logs");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).expect("chmod");
    let error =
        LogFileReporter::create_at(&dir, "list", sample_time(), fixed_clock).expect_err("refused");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(
        error.to_string().starts_with("run log directory '"),
        "{error}"
    );
    assert!(names(&dir).is_empty());
    // Sticky, like /tmp: accepted.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o1777)).expect("chmod");
    assert!(LogFileReporter::create_at(&dir, "list", sample_time(), fixed_clock).is_ok());
}

#[test]
fn runs_started_in_the_same_second_get_their_own_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let create = || LogFileReporter::create_at(temp.path(), "list", sample_time(), fixed_clock);
    let first = create().expect("first");
    let second = create().expect("second");
    let third = create().expect("third");
    assert!(first.path().ends_with("2026-10-09T10-22-31Z-list.log"));
    assert!(second.path().ends_with("2026-10-09T10-22-31Z-list-2.log"));
    assert!(third.path().ends_with("2026-10-09T10-22-31Z-list-3.log"));
}

#[cfg(unix)]
#[test]
fn a_link_at_the_name_is_never_written_through() {
    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("target");
    fs::write(&target, "keep").expect("target");
    let logs = temp.path().join("logs");
    fs::create_dir(&logs).expect("logs");
    std::os::unix::fs::symlink(&target, logs.join("2026-10-09T10-22-31Z-list.log")).expect("link");
    let log = LogFileReporter::create_at(&logs, "list", sample_time(), fixed_clock).expect("log");
    log.report(&SiteEvent::SiteStarted {
        site: "shop".into(),
    });
    assert!(log.path().ends_with("2026-10-09T10-22-31Z-list-2.log"));
    log.finish().expect("finished");
    assert_eq!(fs::read_to_string(&target).expect("target"), "keep");
}

#[test]
fn a_refused_operation_creates_nothing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("logs");
    let error =
        LogFileReporter::create_at(&dir, "../x", sample_time(), fixed_clock).expect_err("refused");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!dir.exists());
}

#[test]
fn a_directory_that_cannot_be_created_is_an_error() {
    let temp = tempfile::tempdir().expect("tempdir");
    let file = temp.path().join("file");
    fs::write(&file, "").expect("file");
    assert!(
        LogFileReporter::create_at(&file.join("logs"), "list", sample_time(), fixed_clock).is_err()
    );
}

#[test]
fn the_first_write_failure_is_kept_and_stops_writing() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("read-only.log");
    fs::write(&path, "").expect("file");
    // A handle opened for reading only: every write fails.
    let log = LogFileReporter {
        path: path.clone(),
        state: Mutex::new(LogState {
            file: Some(File::open(&path).expect("open")),
            error: None,
        }),
        clock: fixed_clock,
    };
    log.report(&SiteEvent::SiteStarted {
        site: "shop".into(),
    });
    assert!(log.state.lock().expect("state").file.is_none());
    log.report(&SiteEvent::SiteStarted {
        site: "blog".into(),
    });
    assert!(log.finish().is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "");
}

// ── retention ────────────────────────────────────────────────────────────

#[test]
fn only_the_newest_run_logs_are_kept_and_nothing_else_is_touched() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let old: Vec<String> = (0..60).map(|index| old_log(index * 60, "list")).collect();
    for name in &old {
        fs::write(dir.join(name), "").expect("old log");
    }
    let others = ["notes.txt", "keep.log", "2026-01-01T00-00-00Z-Upper.log"];
    for name in others {
        fs::write(dir.join(name), "").expect("other");
    }
    // A directory with a run log's name is not a run log.
    let oldest_dir = old_log(0, "dir");
    fs::create_dir(dir.join(&oldest_dir)).expect("dir");
    let log = LogFileReporter::create_at(dir, "list", sample_time(), fixed_clock).expect("log");
    let current = log
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .expect("name")
        .to_string();

    let mut expected: Vec<String> = old[old.len() - (LOG_RETENTION - 1)..].to_vec();
    expected.push(current);
    expected.extend(others.iter().map(ToString::to_string));
    expected.push(oldest_dir);
    expected.sort();
    assert_eq!(names(dir), expected);
}

#[cfg(unix)]
#[test]
fn a_link_with_a_run_log_name_is_neither_counted_nor_followed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let target = temp.path().join("target.txt");
    fs::write(&target, "keep").expect("target");
    let dir = temp.path().join("logs");
    fs::create_dir(&dir).expect("logs");
    let link = old_log(0, "link");
    std::os::unix::fs::symlink(&target, dir.join(&link)).expect("link");
    for index in 1..=LOG_RETENTION as u64 {
        fs::write(dir.join(old_log(index * 60, "list")), "").expect("old log");
    }
    LogFileReporter::create_at(&dir, "list", sample_time(), fixed_clock).expect("log");
    let names = names(&dir);
    assert_eq!(names.len(), LOG_RETENTION + 1, "the link stays");
    assert!(names.contains(&link));
    assert!(!names.contains(&old_log(60, "list")), "the oldest log went");
    assert_eq!(fs::read_to_string(&target).expect("target"), "keep");
}

#[test]
fn the_current_log_is_kept_even_when_its_clock_is_behind() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    for index in 0..LOG_RETENTION as u64 {
        fs::write(dir.join(old_log(index * 60, "list")), "").expect("old log");
    }
    let past = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let log = LogFileReporter::create_at(dir, "list", past, fixed_clock).expect("log");
    let names = names(dir);
    assert_eq!(names.len(), LOG_RETENTION);
    assert!(log.path().exists());
    assert!(
        !names.contains(&old_log(0, "list")),
        "the oldest other log went"
    );
}

#[test]
fn same_second_runs_are_pruned_oldest_first() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let stem = file_stem(sample_time(), "install");
    let name = |attempt: u32| match attempt {
        1 => format!("{stem}.log"),
        n => format!("{stem}-{n}.log"),
    };
    // Eleven runs in one second, after one a second earlier.
    let earlier = format!(
        "{}.log",
        file_stem(sample_time() - Duration::from_secs(1), "list")
    );
    fs::write(dir.join(&earlier), "").expect("earlier");
    for attempt in 1..=11 {
        fs::write(dir.join(name(attempt)), "").expect("log");
    }
    prune(dir, 3, &dir.join(name(11)));
    // Name order would have kept `.log` and `-9` (`-10`, `-11` sort
    // before `-2`) and deleted the newest.
    assert_eq!(names(dir), [name(10), name(11), name(9)]);
}

#[test]
fn the_current_log_is_kept_whatever_its_rank() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    let stem = file_stem(sample_time(), "list");
    for name in [
        format!("{stem}.log"),
        format!("{stem}-2.log"),
        format!("{stem}-3.log"),
    ] {
        fs::write(dir.join(name), "").expect("log");
    }
    prune(dir, 2, &dir.join(format!("{stem}.log")));
    assert_eq!(names(dir), [format!("{stem}-3.log"), format!("{stem}.log")]);
}

/// Start `count` runs of `operation` in one second in `dir`, each noting its
/// number, and return their file names in start order.
fn same_second_runs(dir: &Path, operation: &str, count: u32) -> Vec<String> {
    (1..=count)
        .map(|run| {
            let log = LogFileReporter::create_at(dir, operation, sample_time(), fixed_clock)
                .expect("log");
            log.note(&format!("run {run}"));
            let path = log.finish().expect("finished");
            path.file_name()
                .and_then(|name| name.to_str())
                .expect("name")
                .to_string()
        })
        .collect()
}

#[test]
fn same_second_runs_keep_every_log_with_its_own_lines() {
    for count in [2, 3] {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let made = same_second_runs(dir, "install", count);
        let stem = file_stem(sample_time(), "install");
        let mut expected = vec![format!("{stem}.log")];
        expected.extend((2..=count).map(|n| format!("{stem}-{n}.log")));
        assert_eq!(made, expected, "names in start order");
        expected.sort();
        assert_eq!(names(dir), expected, "{count} runs: every log kept");
        for (run, name) in (1..).zip(&made) {
            assert_eq!(
                fs::read_to_string(dir.join(name)).expect("log"),
                format!("2026-10-09T10:22:31.123Z run {run}\n"),
                "{name} holds its own run only"
            );
        }
    }
}

#[test]
fn same_second_runs_at_the_limit_prune_only_older_logs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    // Two short of the limit: only the third run deletes one (the oldest).
    let old: Vec<String> = (0..LOG_RETENTION as u64 - 2)
        .map(|index| old_log(index * 60, "list"))
        .collect();
    for name in &old {
        fs::write(dir.join(name), "").expect("old log");
    }
    let made = same_second_runs(dir, "install", 3);
    let names = names(dir);
    assert_eq!(names.len(), LOG_RETENTION);
    for name in &made {
        assert!(names.contains(name), "{name} kept");
    }
    assert!(!names.contains(&old[0]), "the oldest log went");
    assert!(names.contains(&old[1]), "only the oldest went");
}

#[test]
fn a_same_second_run_past_ten_is_pruned_after_its_elders_never_itself() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    // `-10` sorts before `-2` by name; by rank it is the newest, and current.
    let made = same_second_runs(dir, "install", 10);
    let current = dir.join(&made[9]);
    prune(dir, 2, &current);
    assert_eq!(names(dir), [made[9].clone(), made[8].clone()]);
}

#[test]
fn fewer_logs_than_the_limit_are_all_kept() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path();
    for index in 0..3 {
        fs::write(dir.join(old_log(index * 60, "list")), "").expect("old log");
    }
    LogFileReporter::create_at(dir, "list", sample_time(), fixed_clock).expect("log");
    assert_eq!(names(dir).len(), 4);
    assert_eq!(LOG_RETENTION, 50);
}
