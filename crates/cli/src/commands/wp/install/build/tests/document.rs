//! What the one `--json` document of an install says of its build, however
//! far the run went.

use serde_json::json;

use super::*;
use crate::commands::inventory::print_json_failure;

/// The document of `ran`, a failure's printed as the command does.
fn document(ran: &mut Ran) -> Value {
    let notices = ran.console.notices.clone();
    let result = std::mem::replace(&mut ran.result, Ok(()));
    ran.console.run(None, |console| {
        console.notices = notices;
        print_json_failure(&result, true, console);
    });
    ran.result = result;
    ran.console.document()
}

/// A fresh install of `build` with `--json`, the terminal answering
/// `answer`.
fn run_json(build: Build, run: RunArgs, answer: Option<bool>) -> Ran {
    let request = install(vec![imagify()], IfInstalled::Fail);
    run_install(request, &[site("shop", &[])], Some(build), run, answer)
}

/// The notices of a build that finished, and of one that did not.
fn notices(finished: bool) -> Vec<Value> {
    let mut notices = vec![json!({"kind": "build", "message": "careful"})];
    if !finished {
        let message = "PR #9172 (branch: someone:fix) @ c45bc8f";
        notices.insert(0, json!({"kind": "reference", "message": message}));
    }
    notices
}

/// Check that `document` has `code` and the build of `file`, and no path of
/// `dir`.
fn assert_has_build(document: &Value, file: &str, dir: &Path) {
    let build = &document["build"];
    assert_eq!(build["commit_short"], "3fb4102", "{document}");
    assert_eq!(build["artifacts"][0]["filename"], file, "{document}");
    assert_eq!(build["artifacts"][0]["path"], Value::Null, "{document}");
    // Not the whole document: here the run log is in a temporary directory.
    for key in ["build", "packages", "error"] {
        let text = document[key].to_string();
        assert!(!text.contains(&*dir.to_string_lossy()), "{text}");
    }
}

#[test]
fn a_result_has_the_build_and_the_version_of_its_zip() {
    let dir = TempDir::new().expect("dir");
    let build = Build::Packages(vec![imagify_zip(dir.path(), "2.2.7")]);
    let mut ran = run_json(build, run_args(false, false, true), None);
    let document = document(&mut ran);
    assert_eq!(document["ok"], true);
    assert_eq!(
        document["packages"],
        json!([{"plugin": "imagify", "variant": null, "variant_known": null,
                "version": "2.2.7", "file": "imagify.zip", "source": "build"}])
    );
    assert_eq!(document["source"]["input"], "develop");
    assert_has_build(&document, "imagify.zip", dir.path());
    // The reference is in `build`.
    assert_eq!(document["notices"], json!(notices(true)));
}

#[test]
fn nothing_built_is_null_with_what_was_asked_for() {
    let installed = [("imagify/imagify.php", "active", "2.2.6")];
    for (sites, run) in [
        (site("shop", &[]), run_args(true, false, true)),
        (site("shop", &installed), run_args(false, false, true)),
    ] {
        let request = install(vec![imagify()], IfInstalled::Skip);
        let ran = run_install(request, &[sites], Some(Build::Fails), run, None);
        assert_eq!(ran.calls, ["plan"]);
        let document = ran.console.document();
        assert_eq!(document["build"], Value::Null);
        assert!(document.as_object().expect("fields").contains_key("build"));
        assert_eq!(document["source"]["plugin"], "imagify");
        assert_eq!(document["packages"][0]["file"], Value::Null);
        assert_eq!(document["packages"][0]["version"], Value::Null);
        assert!(document.get("notices").is_none(), "{document}");
    }
}

#[test]
fn zips_alone_have_no_source_and_no_build() {
    let dir = TempDir::new().expect("dir");
    let zip = PackageSource::zip(imagify_zip(dir.path(), "2.2.7"));
    let request = install(vec![zip], IfInstalled::Fail);
    let run = run_args(false, false, true);
    let ran = run_install(request, &[site("shop", &[])], None, run, None);
    let document = ran.console.document();
    assert_eq!(document["packages"][0]["source"], "zip");
    for key in ["source", "build"] {
        assert_eq!(document.get(key), Some(&Value::Null), "{key}");
    }
}

#[test]
fn a_build_that_failed_keeps_what_it_told() {
    for (build, code, hints) in [
        (Build::Fails, "build_failed", 0),
        (
            Build::TimesOut(BuildLimits::DEFAULT_STEP, Some("npm ci")),
            "build_timed_out",
            1,
        ),
    ] {
        let mut ran = run_json(build, run_args(false, true, true), None);
        let document = document(&mut ran);
        assert_eq!(document["error"]["code"], code);
        assert!(document.get("build").is_none(), "{document}");
        let told = document["notices"].as_array().expect("notices");
        assert_eq!(told[..2], notices(false));
        let kinds: Vec<&Value> = told[2..].iter().map(|note| &note["kind"]).collect();
        let expected = [vec!["hint"; hints], vec!["run_log"]].concat();
        assert_eq!(kinds, expected);
    }
}

#[test]
fn a_build_the_plan_refuses_is_in_the_error() {
    let dir = TempDir::new().expect("dir");
    let build = Build::Refused(vec![imagify_zip(dir.path(), "2.2.7")]);
    let mut ran = run_json(build, run_args(false, true, true), None);
    assert_eq!(ran.calls, ["plan", "build"], "nothing applied");
    assert!(ran.dropped, "its zips are removed");
    let failure = ran.result.as_ref().expect_err("refused");
    assert_eq!(failure.exit_code(), 1);
    let document = document(&mut ran);
    assert_eq!(document["error"]["code"], "invalid_input");
    assert_eq!(document["error"]["message"], "another plugin");
    assert_has_build(&document, "imagify.zip", dir.path());
    assert_eq!(document["notices"][0], notices(true)[0]);
}

#[test]
fn a_finished_build_is_told_when_its_new_question_is_declined_or_refused() {
    // No terminal: refused.
    let mut ran = run_network_switch(run_args(false, false, true), &[None]);
    let refused = document(&mut ran);
    assert_eq!(refused["error"]["code"], "confirmation_required");
    // Declined: exit 0.
    let ran = run_network_switch(run_args(false, false, true), &[Some(false)]);
    assert!(ran.result.is_ok(), "{:?}", ran.result);
    let declined = ran.console.document();
    assert_eq!(declined["aborted"], true);
    assert_eq!(declined["dry_run"], false);
    for document in [&refused, &declined] {
        assert_has_build(document, "backwpup-pro.zip", &std::env::temp_dir());
        assert_eq!(document["notices"][0], notices(true)[0]);
        assert!(document.get("packages").is_none(), "{document}");
    }
}

#[test]
fn a_question_declined_before_the_build_has_no_build() {
    let installed = [("imagify/imagify.php", "active", "2.2.6")];
    let request = install(vec![imagify()], IfInstalled::Replace);
    let run = run_args(false, false, true);
    let sites = [site("shop", &installed)];
    let ran = run_install(request, &sites, Some(Build::Fails), run, Some(false));
    assert_eq!(ran.calls, ["plan"]);
    assert_eq!(
        ran.console.document(),
        json!({"schema": 1, "operation": "install", "dry_run": false, "aborted": true,
               "ok": true})
    );
}
