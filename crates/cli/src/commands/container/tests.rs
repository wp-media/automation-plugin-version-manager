//! The texts and documents that need no engine. Those of whole runs:
//! `tests/cli_container.rs` and `tests/cli_json/container.rs`.

use serde_json::{Value, json};

use apvm_core::container::shown::Shown;
use apvm_core::container::upkeep::Why;

use super::*;

/// The engine `kind` at an address of another machine.
fn used(kind: Kind, other: Option<Kind>) -> Used {
    Used {
        kind,
        context: Some(Shown::line("prod\nx")),
        address: Some(Shown::line("ssh://qa:pw@example.test")),
        is_elsewhere: true,
        other,
        other_problem: None,
    }
}

/// The result of a clean-up with nothing but `kept`.
fn cleaned(kept: Vec<Kept>) -> Cleaned {
    Cleaned {
        engine: used(Kind::Docker, None),
        images: Vec::new(),
        containers: Vec::new(),
        volumes: Vec::new(),
        kept,
    }
}

/// A status without an engine.
fn without(error: Error) -> Status {
    Status {
        engine: Err(error),
        images: Vec::new(),
        leftover_containers: 0,
        leftover_volumes: 0,
    }
}

/// The document of a reply.
fn document(reply: Result<Reply, Failure>) -> Value {
    match reply.expect("a reply") {
        Reply::Document { text, outcome } => {
            assert!(outcome.is_ok());
            serde_json::from_str(&text).expect("one document")
        }
        Reply::Printed(_) => panic!("it prints nothing itself"),
    }
}

#[test]
fn inside_a_container_status_says_so_and_clean_is_refused() {
    let status = without(Error::InsideContainer);
    assert_eq!(
        status_text(&status),
        format!(
            "Container engine: not used here\n  {}\n",
            Error::InsideContainer
        )
    );
    let document = document(json::status(&status));
    assert_eq!(
        document["container"],
        json!({
            "inside": true, "engine": null, "context": null, "address": null,
            "remote": null, "other_engine": null, "other_problem": null,
            "problem": {"reason": "insideContainer", "message": Error::InsideContainer.to_string()},
            "images": [], "leftover_containers": 0, "leftover_volumes": 0, "bytes": 0,
        })
    );

    let failure = refused(Error::InsideContainer);
    assert_eq!(failure.code(), "container_unavailable");
    assert_eq!(failure.exit_code(), 1);
    let text = failure.to_string();
    assert!(
        text.starts_with("nothing was removed: apvm runs inside a container"),
        "{text}"
    );
}

#[test]
fn an_engine_that_cannot_be_used_is_named_with_all_its_error_says() {
    let detail = Shown::text("one\ntwo");
    let error = Error::NoPermission { detail };
    let text = status_text(&without(error.clone()));
    assert!(
        text.starts_with("Container engine: docker (not usable)\n  your user may not use Docker"),
        "{text}"
    );
    // Every line of it belongs to the engine
    assert!(text.lines().skip(1).all(|line| line.starts_with("  ")));
    let document = document(json::status(&without(error.clone())));
    assert_eq!(document["container"]["engine"], "docker");
    assert_eq!(document["container"]["inside"], false);
    assert_eq!(refused(error.clone()).to_string(), error.to_string());
}

#[test]
fn an_engine_elsewhere_is_told_without_its_user() {
    let status = Status {
        engine: Ok(used(Kind::Docker, None)),
        images: Vec::new(),
        leftover_containers: 0,
        leftover_volumes: 0,
    };
    assert_eq!(
        status_text(&status),
        "Container engine: docker (ready)\n  Context: prod\\u{a}x\n  \
         Address: ssh://[REDACTED]@example.test\n  Images: none\n"
    );
    let document = document(json::status(&status));
    let engine = &document["container"];
    assert_eq!(engine["context"], "prod\\u{a}x");
    assert_eq!(engine["address"], "ssh://[REDACTED]@example.test");
    assert_eq!(engine["remote"], true);
}

#[test]
fn an_engine_at_an_unknown_address_may_be_elsewhere() {
    let told = |is_elsewhere| {
        engine_lines(&Used {
            context: None,
            address: None,
            is_elsewhere,
            ..used(Kind::Podman, None)
        })
    };
    let unknown = "  Address: unknown, it may be another machine's\n";
    assert_eq!((told(true).as_str(), told(false).as_str()), (unknown, ""));
}

#[test]
fn the_other_engine_is_told_with_the_reason_if_it_was_asked() {
    let note = "  Note: docker is installed too; apvm uses podman, and does not look into docker\n";
    let not_asked = used(Kind::Podman, Some(Kind::Docker));
    assert!(engine_lines(&not_asked).ends_with(note));

    let error = Error::NotRunning {
        engine: Kind::Docker,
        detail: Shown::text("one\ntwo"),
    };
    let used = Used {
        other_problem: Some(error.clone()),
        ..not_asked
    };
    let text = engine_lines(&used);
    let (_, told) = text.split_once("  Note: ").expect("a note");
    let mut lines = told.lines();
    assert_eq!(
        lines.next(),
        Some(
            "docker is installed too, but cannot be used; apvm uses podman, and does not look \
             into docker"
        )
    );
    // Every line of the reason belongs to the note
    let why: Option<Vec<&str>> = lines.map(|line| line.strip_prefix("    ")).collect();
    assert_eq!(why.expect("indented").join("\n"), error.to_string());

    let status = Status {
        engine: Ok(used.clone()),
        images: Vec::new(),
        leftover_containers: 0,
        leftover_volumes: 0,
    };
    let clean = Cleaned {
        engine: used,
        ..cleaned(Vec::new())
    };
    for reply in [json::status(&status), json::cleaned(&clean, true)] {
        let document = document(reply);
        assert_eq!(document["container"]["other_engine"], "docker");
        assert_eq!(
            document["container"]["other_problem"],
            json!({"reason": "notRunning", "message": error.to_string()})
        );
    }
}

#[test]
fn a_reason_of_several_lines_stays_with_its_item() {
    let kept = Kept {
        kind: Thing::Image,
        name: "localhost/apvm-build:x-base".into(),
        why: Why::Refused {
            said: Some(Shown::text("one\ntwo")),
        },
    };
    let text = cleaned_text(&cleaned(vec![kept.clone()]), true);
    let end = "  Left 1 item(s) in place:\n    - localhost/apvm-build:x-base: \
               the engine did not remove it: one\n      two\n";
    assert!(text.ends_with(end), "{text}");
    assert!(text.starts_with("Nothing would be removed from docker.\n"));
    let document = document(json::cleaned(&cleaned(vec![kept]), true));
    assert_eq!(
        document["container"]["kept"],
        json!([{"kind": "image", "name": "localhost/apvm-build:x-base", "reason": "refused",
                "message": "the engine did not remove it: one\ntwo"}])
    );
}

#[test]
fn only_the_start_of_a_digest_is_shown() {
    let digest = "0123456789abcdef".repeat(4);
    for (name, shown) in [
        (format!("sha256:{digest}"), "sha256:0123456789ab"),
        (
            format!("docker.io/library/php@sha256:{digest}"),
            "docker.io/library/php@sha256:0123456789ab",
        ),
        ("sha256:0f".to_string(), "sha256:0f"),
        (
            "localhost/apvm-build:x-base".to_string(),
            "localhost/apvm-build:x-base",
        ),
    ] {
        assert_eq!(short(&name), shown);
    }
}

#[test]
fn an_image_whose_time_is_not_known_has_a_row_too() {
    let image = Image {
        name: "sha256:0f".into(),
        purpose: Purpose::Nameless,
        bytes: 1024,
        created: None,
        current: false,
        shared: false,
    };
    assert_eq!(
        image_rows(std::slice::from_ref(&image)),
        "    sha256:0f  1.0 KiB  -  left over, without a name\n"
    );
    let shared = Image {
        shared: true,
        ..image.clone()
    };
    let images = [image, shared];
    assert!(image_rows(&images).ends_with(
        "left over, without a name; an image of yours has it too: removing it frees nothing\n"
    ));
    let cleaned = Cleaned {
        images: images.to_vec(),
        ..cleaned(Vec::new())
    };
    assert_eq!(freed_text(&cleaned), "1.0 KiB freed");
}
