//! Tests of the events and the simple reporters.

use std::sync::Mutex;

use super::*;

#[test]
fn short_output_is_kept_whole() {
    let text = CappedText::new(b"line 1\nline 2\n");
    assert_eq!(text.text, "line 1\nline 2\n");
    assert!(!text.truncated);
    assert_eq!(CappedText::new(b""), CappedText::default());
}

#[test]
fn output_of_exactly_the_limit_is_not_cut() {
    let bytes = vec![b'a'; EVENT_OUTPUT_LIMIT];
    let text = CappedText::new(&bytes);
    assert_eq!(text.text.len(), EVENT_OUTPUT_LIMIT);
    assert!(!text.truncated);
}

#[test]
fn longer_output_is_cut_at_the_limit() {
    let bytes = vec![b'a'; EVENT_OUTPUT_LIMIT + 1];
    let text = CappedText::new(&bytes);
    assert_eq!(text.text.len(), EVENT_OUTPUT_LIMIT);
    assert!(text.truncated);
}

#[test]
fn a_character_the_cut_splits_is_dropped() {
    for character in ["é", "€", "😀"] {
        // The character starts one byte before the limit.
        let mut bytes = vec![b'a'; EVENT_OUTPUT_LIMIT - 1];
        bytes.extend_from_slice(character.as_bytes());
        let text = CappedText::new(&bytes);
        assert_eq!(text.text, "a".repeat(EVENT_OUTPUT_LIMIT - 1), "{character}");
        assert!(text.truncated);
    }
}

#[test]
fn a_character_ending_at_the_limit_is_kept() {
    let mut bytes = vec![b'a'; EVENT_OUTPUT_LIMIT - 2];
    bytes.extend_from_slice("é!".as_bytes());
    let text = CappedText::new(&bytes);
    assert!(text.text.ends_with('é'));
    assert!(text.truncated);
}

#[test]
fn invalid_utf8_is_replaced_not_dropped() {
    let text = CappedText::new(b"a\xffb");
    assert_eq!(text.text, "a\u{fffd}b");
    assert!(!text.truncated);
}

#[test]
fn split_characters_are_found_only_at_the_end() {
    assert_eq!(without_split_char(b"abc"), b"abc");
    assert_eq!(without_split_char(b""), b"");
    assert_eq!(without_split_char("aé".as_bytes()), "aé".as_bytes());
    assert_eq!(without_split_char(&"€".as_bytes()[..2]), b"");
    assert_eq!(without_split_char(&"x😀".as_bytes()[..4]), b"x");
    // A stray continuation byte is not a split character: kept (replaced
    // later).
    assert_eq!(without_split_char(b"a\x80"), b"a\x80");
}

#[test]
fn a_command_event_caps_both_streams_and_keeps_the_transport_cut() {
    let long = vec![b'x'; EVENT_OUTPUT_LIMIT + 10];
    let event = CommandEvent::new(
        "wp plugin list",
        254,
        b"[]",
        &long,
        Duration::from_millis(1500),
    );
    assert_eq!(event.command, "wp plugin list");
    assert_eq!(event.exit_code, 254);
    assert!(!event.stdout.truncated);
    assert!(event.stderr.truncated);
    assert_eq!(event.elapsed, Duration::from_millis(1500));
    assert!(event.clone().with_stdout_truncated(true).stdout.truncated);
    assert!(!event.clone().with_stdout_truncated(false).stdout.truncated);
    // A cut here stays a cut whatever the transport says.
    let cut = CommandEvent::new("wp", 0, &long, b"", Duration::ZERO);
    assert!(cut.with_stdout_truncated(false).stdout.truncated);
}

#[test]
fn outcomes_follow_the_work_result() {
    assert_eq!(SiteOutcome::of(&Ok::<_, Error>(1)), SiteOutcome::Done);
    assert!(SiteOutcome::Done.is_done());
    let error = Error::Timeout {
        after: Duration::from_secs(300),
        started: true,
    };
    let message = error.to_string();
    let outcome = SiteOutcome::of(&Err::<(), _>(error));
    assert_eq!(
        outcome,
        SiteOutcome::Failed {
            code: Code::Timeout,
            message,
        }
    );
    assert!(!outcome.is_done());
}

/// A finished event for `site`.
fn finished(site: &str) -> SiteEvent {
    SiteEvent::SiteFinished {
        site: site.into(),
        outcome: SiteOutcome::Done,
    }
}

#[test]
fn closure_and_fanout_reporters_deliver_every_event_in_order() {
    let first = Mutex::new(Vec::new());
    let second = Mutex::new(Vec::new());
    let a = ClosureReporter::new(|event: &SiteEvent| {
        first.lock().expect("first").push(event.clone());
    });
    let b = ClosureReporter::new(|event: &SiteEvent| {
        second.lock().expect("second").push(event.clone());
    });
    let fanout = Fanout::new(vec![&a, &NullReporter, &b]);
    fanout.report(&finished("shop"));
    fanout.report(&finished("blog"));
    let expected = [finished("shop"), finished("blog")];
    assert_eq!(*first.lock().expect("first"), expected);
    assert_eq!(*second.lock().expect("second"), expected);
    // An empty fanout accepts events too.
    Fanout::default().report(&finished("shop"));
}
