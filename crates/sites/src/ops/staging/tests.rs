//! Staging over [`FakeTransport`]: the scripts each step sends (as the
//! identity, typed paths only), the space check, checksum-tool selection,
//! every failure's code, and cleanup.

use std::io::Write;
use std::path::Path;

use zip::ZipWriter;
use zip::write::SimpleFileOptions;

use super::*;
use crate::error::Code;
use crate::remote::Delivery;
use crate::remote::fake::{FakeStep, FakeTransport, Reply};
use crate::wp::probe::tests::{Host, happy, site};

/// The staging directory `mktemp` prints in these tests.
const DIR: &str = "/tmp/apvm.Ab3dE6gH9k";
/// The content directory of the fake probe.
const CONTENT: &str = "/var/www/single/wp-content";

/// A `df -Pk` answer with `available` KiB free.
///
/// # Arguments
///
/// * `available` - The free KiB
fn df(available: u64) -> FakeStep {
    FakeStep::ok(format!(
        "Filesystem     1024-blocks     Used Available Capacity Mounted on\n\
         overlay           90243936 10630268  {available}      13% /\n"
    ))
}

/// `tool` at `/usr/bin/<name>`.
///
/// # Arguments
///
/// * `tool` - The checksum tool
fn program(tool: ChecksumTool) -> ChecksumProgram {
    ChecksumProgram::from_found(&format!("/usr/bin/{}", tool.name())).unwrap()
}

/// The site `www-data` (uid 33) stages on, in `/tmp`, with `sha256sum`.
fn staging_site() -> StagingSite {
    StagingSite {
        identity: Identity::sudo("www-data", Some("www-data")).unwrap(),
        uid: 33,
        tmp_dir: "/tmp".into(),
        content_dir: Some(CONTENT.into()),
        checksum: Some(program(ChecksumTool::Sha256sum)),
        timeout: Duration::from_secs(30),
        upload_timeout: Duration::from_secs(60),
    }
}

/// A local plugin zip (`demo/demo.php` and a data file of `size` bytes),
/// inspected; the temp dir that holds it.
///
/// # Arguments
///
/// * `size` - The data file's size
fn package(size: usize) -> (PluginPackage, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_zip(dir.path(), size);
    let package = PluginPackage::inspect(&path, &PluginHints::default()).unwrap();
    (package, dir)
}

/// Write `demo.zip` into `dir`.
///
/// # Arguments
///
/// * `dir` - Where
/// * `size` - The data file's size
fn write_zip(dir: &Path, size: usize) -> PathBuf {
    let mut writer = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    let main = "<?php\n/**\n * Plugin Name: Demo\n * Version: 1.0.0\n */\n";
    writer.start_file("demo/demo.php", options).unwrap();
    writer.write_all(main.as_bytes()).unwrap();
    writer.start_file("demo/data.bin", options).unwrap();
    writer.write_all(&vec![7u8; size]).unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let path = dir.join("demo.zip");
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The create step's reply: the sweep's answer, then `mktemp`'s.
///
/// # Arguments
///
/// * `sweep` - The sweep's answer
/// * `made` - `mktemp`'s answer
fn created(sweep: FakeStep, made: FakeStep) -> Reply {
    Reply::Steps(vec![sweep, made])
}

/// A create step that made [`DIR`].
fn made_ok() -> Reply {
    created(FakeStep::ok(""), FakeStep::ok(format!("{DIR}\n")))
}

/// The replies of one successful upload of `package`: space, upload,
/// verification by SHA-256.
///
/// # Arguments
///
/// * `package` - The local zip
/// * `index` - The package number the server shows
fn uploaded(package: &PluginPackage, index: u32) -> Vec<Reply> {
    let path = format!("{DIR}/package-{index}.zip");
    vec![
        Reply::Steps(vec![df(1_000_000), df(1_000_000)]),
        Reply::ok(""),
        Reply::Steps(vec![
            FakeStep::ok(format!("{} {path}\n", package.size())),
            FakeStep::ok(format!("{}  {path}\n", package.sha256())),
        ]),
    ]
}

/// The stdin script text of `request`.
///
/// # Arguments
///
/// * `request` - A call
fn script_text(request: &Request) -> String {
    match request.delivery() {
        Delivery::Stdin(script) => script.text().to_string(),
        other => panic!("not a stdin script: {other:?}"),
    }
}

/// Create the staging directory on `fake`.
///
/// # Arguments
///
/// * `fake` - The transport (its first reply is the create step's)
async fn create(fake: &FakeTransport) -> Staging<'_> {
    Staging::create(fake, staging_site()).await.unwrap()
}

#[tokio::test]
async fn sites_are_read_from_their_probe() {
    let fake = FakeTransport::new(happy(&Host::deploy()));
    let resolved = site(|_| {});
    let probe = probe::probe(&fake, &resolved).await.unwrap();
    let staging = StagingSite::new(&probe, &resolved).unwrap();
    assert_eq!(
        staging.identity(),
        &Identity::sudo("www-data", Some("www-data")).unwrap()
    );
    assert_eq!(staging.uid, 33);
    assert_eq!(staging.tmp_dir(), "/tmp");
    assert_eq!(staging.content_dir(), Some(CONTENT));
    assert_eq!(staging.checksum(), Some(&program(ChecksumTool::Sha256sum)));
    assert_eq!(
        staging.checksum().map(ChecksumProgram::path),
        Some("/usr/bin/sha256sum")
    );
    assert_eq!(staging.timeout, probe::DEFAULT_TIMEOUT);
    assert_eq!(staging.upload_timeout, UPLOAD_TIMEOUT);
    let custom = staging.with_timeouts(Duration::from_secs(1), Duration::from_secs(2));
    assert_eq!(
        (custom.timeout, custom.upload_timeout),
        (Duration::from_secs(1), Duration::from_secs(2))
    );
    // The site's own temporary directory and timeout.
    let tuned = site(|site| {
        site.remote_tmp_dir = Some("/var/tmp/apvm+x".into());
        site.command_timeout_secs = Some(42);
    });
    let staging = StagingSite::new(&probe, &tuned).unwrap();
    assert_eq!(staging.tmp_dir(), "/var/tmp/apvm+x");
    assert_eq!(staging.timeout, Duration::from_secs(42));
    // Another site's probe is refused.
    let mut other = resolved.clone();
    other.id = "other".into();
    let error = StagingSite::new(&probe, &other).unwrap_err();
    assert_eq!(error.code(), Code::InvalidInput);
    assert_eq!(
        error.to_string(),
        "invalid staging: probe: probes site 'single', not 'other'"
    );
}

#[tokio::test]
async fn a_probe_without_a_usable_checksum_tool_or_content_dir_stages_without_them() {
    let fake = FakeTransport::new(happy(&Host::deploy()));
    let resolved = site(|_| {});
    let mut probe = probe::probe(&fake, &resolved).await.unwrap();
    probe.host.checksum = None;
    probe.facts.content_dir_realpath = Some("/srv/it's here".into());
    let staging = StagingSite::new(&probe, &resolved).unwrap();
    assert_eq!(staging.checksum(), None);
    // A content directory that is not a remote path is not checked.
    probe.facts.content_dir_realpath = Some("relative".into());
    assert_eq!(
        StagingSite::new(&probe, &resolved).unwrap().content_dir(),
        None
    );
    probe.host.checksum = Some("/usr/bin/openssl".into());
    let staging = StagingSite::new(&probe, &resolved).unwrap();
    assert_eq!(staging.checksum(), Some(&program(ChecksumTool::Openssl)));
}

#[tokio::test]
async fn a_checksum_tool_without_an_absolute_path_is_staging_failed() {
    let fake = FakeTransport::new(happy(&Host::deploy()));
    let resolved = site(|_| {});
    let mut probe = probe::probe(&fake, &resolved).await.unwrap();
    // What a shell may print for a built-in: apvm does not guess which
    // program the identity's PATH would find.
    for found in ["sha256sum", "/usr/bin/../bin/sha256sum", "/opt/a=b/shasum"] {
        probe.host.checksum = Some(found.into());
        let error = StagingSite::new(&probe, &resolved).unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{found}");
        assert_eq!(
            error.to_string(),
            format!("the server's checksum tool '{found}' is not an absolute path apvm can run")
        );
    }
}

#[tokio::test]
async fn create_sweeps_then_makes_the_directory_as_the_identity() {
    let fake = FakeTransport::new([made_ok()]);
    let staging = create(&fake).await;
    assert_eq!(staging.dir().path(), DIR);
    assert_eq!(staging.warnings(), []);
    let text = script_text(&fake.calls()[0]);
    // Both behind the temporary directory's check, run by the identity
    // with its uid; the sweep first.
    let guard = "sudo -n -u 'www-data' -g 'www-data' -- env -u BASH_ENV -u ENV -u CDPATH sh -c '";
    assert_eq!(text.matches(guard).count(), 2, "{text}");
    let sweep = text.find("sh '33' '/tmp' sweep </dev/null; printf");
    let made = text.find("sh '33' '/tmp' mktemp </dev/null; printf");
    assert!(sweep.is_some() && sweep < made, "{text}");
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn an_unsafe_tmp_dir_is_refused_before_mktemp() {
    let refused = |line: &str| FakeStep::status(73, "", line);
    let made = refused("apvm: others can write /tmp/x, which is not sticky\n");
    let sweep = refused("apvm: others can write /tmp/x, which is not sticky\n");
    let fake = FakeTransport::new([created(sweep, made)]);
    let error = Staging::create(&fake, staging_site()).await.unwrap_err();
    assert_eq!(error.code(), Code::StagingFailed);
    assert_eq!(
        error.to_string(),
        "refusing to stage in '/tmp': others can write /tmp/x, which is not sticky; \
         it must be owned by root or the site's identity, and writable by other \
         accounts only when sticky (as /tmp is)"
    );
    // Another status of the check (a directory it cannot enter) is a
    // failed create.
    let made = FakeStep::status(70, "", "sh: cd: ./x: No such file or directory\n");
    let fake = FakeTransport::new([created(FakeStep::ok(""), made)]);
    let error = Staging::create(&fake, staging_site()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot create a staging directory in '/tmp': exit status 70: \
         sh: cd: ./x: No such file or directory"
    );
}

#[tokio::test]
async fn a_skipped_sweep_is_its_own_warning() {
    let sweep = FakeStep::status(
        65,
        "",
        "apvm: others may write /tmp, which the identity owns\n",
    );
    let fake = FakeTransport::new([created(sweep, FakeStep::ok(format!("{DIR}\n")))]);
    let staging = create(&fake).await;
    assert_eq!(
        staging.warnings(),
        [StagingWarning::SweepSkipped { dir: "/tmp".into() }]
    );
    assert_eq!(
        staging.warnings()[0].to_string(),
        "old staging directories in '/tmp' were not removed: others may write it, \
         and the site's identity owns it"
    );
}

#[tokio::test]
async fn a_failed_sweep_is_a_warning() {
    let sweep = FakeStep::status(1, "", "find: '/tmp/x': Permission denied\n");
    let fake = FakeTransport::new([created(sweep, FakeStep::ok(format!("{DIR}\n")))]);
    let staging = create(&fake).await;
    assert_eq!(
        staging.warnings(),
        [StagingWarning::SweepFailed {
            dir: "/tmp".into(),
            line: Some("find: '/tmp/x': Permission denied".into()),
        }]
    );
    assert_eq!(
        staging.warnings()[0].to_string(),
        "cannot remove old staging directories in '/tmp': find: '/tmp/x': Permission denied"
    );
}

#[tokio::test]
async fn a_sweep_failure_of_the_guard_drops_its_prefix() {
    let sweep = FakeStep::status(
        1,
        "",
        "apvm: cannot move /tmp/apvm-q.OLDQUARAN1/2\napvm: left /tmp/apvm-q.OLDQUARAN1\n",
    );
    let fake = FakeTransport::new([created(sweep, FakeStep::ok(format!("{DIR}\n")))]);
    let staging = create(&fake).await;
    assert_eq!(
        staging.warnings(),
        [StagingWarning::SweepFailed {
            dir: "/tmp".into(),
            line: Some("left /tmp/apvm-q.OLDQUARAN1".into()),
        }]
    );
    assert_eq!(
        staging.warnings()[0].to_string(),
        "cannot remove old staging directories in '/tmp': left /tmp/apvm-q.OLDQUARAN1"
    );
}

#[test]
fn guard_lines_lose_only_a_leading_apvm_prefix() {
    assert_eq!(
        guard_line(b"apvm: left /tmp/x\n\n").as_deref(),
        Some("left /tmp/x")
    );
    assert_eq!(
        guard_line(b"rm: cannot remove 'apvm: x'\n").as_deref(),
        Some("rm: cannot remove 'apvm: x'")
    );
    assert_eq!(guard_line(b"apvm:left\n").as_deref(), Some("apvm:left"));
    assert_eq!(guard_line(b"\n").as_deref(), None);
}

#[tokio::test]
async fn create_failures_are_staging_failed() {
    let failed = FakeStep::status(1, "", "mktemp: failed to create directory\n");
    let printed = |text: &str| FakeStep::ok(text.to_string());
    let cases = [
        (
            failed,
            "cannot create a staging directory in '/tmp': exit status 1: \
             mktemp: failed to create directory",
        ),
        (
            printed("/var/tmp/apvm.Ab3dE6gH9k\n"),
            "'mktemp -d' printed '/var/tmp/apvm.Ab3dE6gH9k\\u{a}', not a staging directory in '/tmp'",
        ),
        (
            printed("/tmp/apvm.Ab3dE6gH9k/../x\n"),
            "'mktemp -d' printed '/tmp/apvm.Ab3dE6gH9k/../x\\u{a}', not a staging directory in '/tmp'",
        ),
        (
            printed(""),
            "'mktemp -d' printed '', not a staging directory in '/tmp'",
        ),
        (
            printed("/tmp/apvm.Ab3dE6gH9k\n/tmp/apvm.Ab3dE6gH9z\n"),
            "'mktemp -d' printed '/tmp/apvm.Ab3dE6gH9k\\u{a}/tmp/apvm.Ab3dE6gH9z\\u{a}', \
             not a staging directory in '/tmp'",
        ),
    ];
    for (made, message) in cases {
        let fake = FakeTransport::new([created(FakeStep::ok(""), made)]);
        let error = Staging::create(&fake, staging_site()).await.unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{error}");
        assert_eq!(error.to_string(), message);
    }
}

#[tokio::test]
async fn create_keeps_transport_failures_and_refuses_cut_output() {
    let fake = FakeTransport::new([Reply::timed_out("")]);
    let error = Staging::create(&fake, staging_site()).await.unwrap_err();
    assert_eq!(error.code(), Code::Timeout);
    // A script cut after the sweep: its outputs cannot be split.
    let fake = FakeTransport::new([Reply::ok("")]);
    let error = Staging::create(&fake, staging_site()).await.unwrap_err();
    assert_eq!(error.code(), Code::StagingFailed);
    assert!(
        error
            .to_string()
            .starts_with("cannot read the output of staging step 'create': "),
        "{error}"
    );
}

#[tokio::test]
async fn uploads_are_checked_streamed_and_verified_in_numbered_files() {
    let (first, _a) = package(10_000);
    let (second, _b) = package(20_000);
    let mut replies = vec![made_ok()];
    replies.extend(uploaded(&first, 1));
    replies.extend(uploaded(&second, 2));
    let fake = FakeTransport::new(replies);
    let mut staging = create(&fake).await;
    let one = staging.upload(&first).await.unwrap();
    let two = staging.upload(&second).await.unwrap();
    assert_eq!(one.zip.path(), format!("{DIR}/package-1.zip"));
    assert_eq!(two.zip.path(), format!("{DIR}/package-2.zip"));
    assert_eq!(
        (one.verification, two.verification),
        (Verification::Sha256, Verification::Sha256)
    );
    assert_eq!(staging.warnings(), []);
    let calls = fake.calls();
    let sudo = "sudo -n -u 'www-data' -g 'www-data' --";
    // Space: df of the temporary and the content directory, as the identity.
    let space = script_text(&calls[1]);
    assert!(
        space.contains(&format!("{sudo} df -Pk '/tmp' </dev/null")),
        "{space}"
    );
    assert!(
        space.contains(&format!("{sudo} df -Pk '{CONTENT}' </dev/null")),
        "{space}"
    );
    // The upload: tee into the typed path, the local file on stdin.
    let Delivery::Upload { script, payload } = calls[2].delivery() else {
        panic!("not an upload: {:?}", calls[2]);
    };
    assert!(
        script.script().contains(&format!(
            "cd / && {sudo} tee -- '{DIR}/package-1.zip' >/dev/null; "
        )),
        "{}",
        script.script()
    );
    // Hashed while it streams against the inspection's SHA-256 (audit L3).
    assert_eq!(
        payload,
        &Payload::Inspected {
            path: first.path().to_path_buf(),
            sha256: first.sha256().to_string(),
        }
    );
    assert_eq!(calls[2].timeout(), Duration::from_secs(60));
    // Verification: size, then SHA-256.
    let verify = script_text(&calls[3]);
    assert!(
        verify.contains(&format!("{sudo} wc -c -- '{DIR}/package-1.zip' </dev/null")),
        "{verify}"
    );
    assert!(
        verify.contains(&format!(
            "{sudo} env '/usr/bin/sha256sum' -- '{DIR}/package-1.zip' </dev/null"
        )),
        "{verify}"
    );
    assert!(script_text(&calls[6]).contains("package-2.zip"));
    assert_eq!(fake.remaining(), 0);
}

#[tokio::test]
async fn too_little_space_fails_before_anything_is_uploaded() {
    let (zip, _dir) = package(10_000);
    let fake = FakeTransport::new([made_ok(), Reply::Steps(vec![df(0), df(1_000_000)])]);
    let mut staging = create(&fake).await;
    let error = staging.upload(&zip).await.unwrap_err();
    assert_eq!(error.code(), Code::InsufficientSpace);
    let needed = zip.size().div_ceil(1024);
    assert_eq!(
        error.to_string(),
        format!("'/tmp' has 0 KiB free, and the package needs {needed} KiB there")
    );
    assert_eq!(
        fake.calls().len(),
        2,
        "no upload after a failed space check"
    );
}

#[test]
fn space_needs_the_zip_in_tmp_and_twice_its_content() {
    let space = |tmp: Option<u64>, content: Option<Option<u64>>| Space {
        tmp: ("/tmp", tmp),
        content: content.map(|free| (CONTENT, free)),
    };
    // 2048 bytes zipped (2 KiB), 1500 unpacked (3000 bytes: 3 KiB there).
    let check = |space: Space<'_>| space.check(2048, 1500);
    assert_eq!(check(space(Some(2), Some(Some(3)))), Ok(vec![]));
    assert_eq!(
        check(space(Some(1), Some(Some(3)))),
        Err(StagingFailure::InsufficientSpace {
            dir: "/tmp".into(),
            needed_kib: 2,
            free_kib: 1,
        })
    );
    assert_eq!(
        check(space(Some(2), Some(Some(2)))),
        Err(StagingFailure::InsufficientSpace {
            dir: CONTENT.into(),
            needed_kib: 3,
            free_kib: 2,
        })
    );
    // Unknown space is a warning, never a guess.
    assert_eq!(
        check(space(None, None)),
        Ok(vec![
            StagingWarning::SpaceUnknown { dir: None },
            StagingWarning::SpaceUnknown {
                dir: Some("/tmp".into())
            },
        ])
    );
    assert_eq!(
        check(space(Some(2), Some(None))),
        Ok(vec![StagingWarning::SpaceUnknown {
            dir: Some(CONTENT.into())
        }])
    );
    // Sizes round up to whole KiB, and huge sizes do not overflow.
    assert!(space(Some(0), Some(Some(0))).check(0, 0).is_ok());
    assert!(space(Some(0), Some(Some(9))).check(1, 0).is_err());
    let huge = space(Some(u64::MAX), Some(Some(u64::MAX)));
    assert!(huge.check(u64::MAX, u64::MAX).is_ok());
    assert_eq!(
        StagingWarning::SpaceUnknown { dir: None }.to_string(),
        "the free space of the content directory is unknown; it was not checked"
    );
}

#[tokio::test]
async fn unknown_space_is_a_warning_kept_once() {
    let (zip, _dir) = package(100);
    let unreadable = || Reply::Steps(vec![FakeStep::status(1, "", "df: nope\n"), df(9_999)]);
    let mut replies = vec![made_ok()];
    for index in 1..=2 {
        let mut one = uploaded(&zip, index);
        one[0] = unreadable();
        replies.extend(one);
    }
    let fake = FakeTransport::new(replies);
    let mut staging = create(&fake).await;
    staging.upload(&zip).await.unwrap();
    staging.upload(&zip).await.unwrap();
    assert_eq!(
        staging.warnings(),
        [StagingWarning::SpaceUnknown {
            dir: Some("/tmp".into())
        }]
    );
}

#[tokio::test]
async fn a_failed_tee_is_staging_failed_and_its_number_is_not_reused() {
    let (zip, _dir) = package(100);
    let mut replies = vec![
        made_ok(),
        Reply::Steps(vec![df(9_999), df(9_999)]),
        Reply::status(1, "", "tee: /tmp/x: No space left on device\n"),
    ];
    replies.extend(uploaded(&zip, 2));
    let fake = FakeTransport::new(replies);
    let mut staging = create(&fake).await;
    let error = staging.upload(&zip).await.unwrap_err();
    assert_eq!(error.code(), Code::StagingFailed);
    assert_eq!(
        error.to_string(),
        format!(
            "cannot write '{DIR}/package-1.zip': exit status 1: \
             tee: /tmp/x: No space left on device"
        )
    );
    let again = staging.upload(&zip).await.unwrap();
    assert_eq!(again.zip.index(), 2);
}

/// The outcome of one upload whose verification step answers `steps`,
/// with `tool` as the site's checksum tool.
///
/// # Arguments
///
/// * `tool` - The checksum tool
/// * `steps` - `wc -c`'s answer, then the tool's (given `size` and
///   `sha256` of the local zip)
async fn verified(
    tool: Option<ChecksumTool>,
    steps: impl FnOnce(u64, &str) -> Vec<FakeStep>,
) -> (Result<StagedPackage>, Vec<StagingWarning>) {
    let (zip, _dir) = package(500);
    let mut replies = uploaded(&zip, 1);
    replies[2] = Reply::Steps(steps(zip.size(), zip.sha256()));
    replies.insert(0, made_ok());
    let fake = FakeTransport::new(replies);
    let site = StagingSite {
        checksum: tool.map(program),
        ..staging_site()
    };
    let mut staging = Staging::create(&fake, site).await.unwrap();
    let result = staging.upload(&zip).await;
    if let Some(Delivery::Stdin(script)) = fake.calls().last().map(Request::delivery) {
        let tools = ["sha256sum", "shasum", "openssl"];
        let has_digest = tools.iter().any(|tool| script.text().contains(tool));
        assert_eq!(has_digest, tool.is_some(), "{}", script.text());
        // By its absolute path, never by the identity's PATH.
        if let Some(tool) = tool {
            let by_path = format!("-- env '/usr/bin/{}' ", tool.name());
            assert!(script.text().contains(&by_path), "{}", script.text());
        }
    }
    (result, staging.warnings().to_vec())
}

#[tokio::test]
async fn a_different_digest_or_size_is_upload_corrupted() {
    let other = "0".repeat(64);
    let (result, _) = verified(Some(ChecksumTool::Sha256sum), |size, _| {
        vec![
            FakeStep::ok(format!("{size} x\n")),
            FakeStep::ok(format!("{other}  x\n")),
        ]
    })
    .await;
    let error = result.unwrap_err();
    assert_eq!(error.code(), Code::UploadCorrupted);
    assert!(
        error.to_string().starts_with(&format!(
            "'{DIR}/package-1.zip' has SHA-256 {other} on the server, the local zip "
        )),
        "{error}"
    );
    let (result, _) = verified(Some(ChecksumTool::Sha256sum), |size, sha| {
        vec![
            FakeStep::ok(format!("{} x\n", size - 1)),
            FakeStep::ok(format!("{sha}  x\n")),
        ]
    })
    .await;
    let error = result.unwrap_err();
    assert_eq!(error.code(), Code::UploadCorrupted);
    assert!(error.to_string().contains("bytes on the server"), "{error}");
}

#[tokio::test]
async fn uppercase_digests_match_and_openssl_output_is_read() {
    let (result, warnings) = verified(Some(ChecksumTool::Openssl), |size, sha| {
        vec![
            FakeStep::ok(format!("      {size} x\n")),
            FakeStep::ok(format!("{} *x\n", sha.to_uppercase())),
        ]
    })
    .await;
    assert_eq!(result.unwrap().verification, Verification::Sha256);
    assert_eq!(warnings, []);
}

#[tokio::test]
async fn without_a_checksum_tool_the_size_alone_is_compared_with_a_warning() {
    let (result, warnings) =
        verified(None, |size, _| vec![FakeStep::ok(format!("{size} x\n"))]).await;
    assert_eq!(result.unwrap().verification, Verification::SizeOnly);
    assert_eq!(warnings, [StagingWarning::NoChecksumTool]);
    // Without a tool, a different size is still caught.
    let (result, _) = verified(None, |size, _| {
        vec![FakeStep::ok(format!("{} x\n", size + 1))]
    })
    .await;
    assert_eq!(result.unwrap_err().code(), Code::UploadCorrupted);
}

/// A verification step's answers, given the local zip's size and SHA-256.
type VerifySteps = fn(u64, &str) -> Vec<FakeStep>;

#[tokio::test]
async fn a_checksum_tool_that_does_not_run_fails_closed() {
    // As the real servers answer (harness, Debian): `env` for a missing
    // program (127), sudo for a command it cannot find (1, never 127).
    let cases: [(VerifySteps, &str); 2] = [
        (
            |size, _| {
                vec![
                    FakeStep::ok(format!("{size} x\n")),
                    FakeStep::status(
                        127,
                        "",
                        "env: '/usr/bin/shasum': No such file or directory\n",
                    ),
                ]
            },
            "'shasum' of '/tmp/apvm.Ab3dE6gH9k/package-1.zip' failed: exit status 127: \
             env: '/usr/bin/shasum': No such file or directory",
        ),
        (
            |size, _| {
                vec![
                    FakeStep::ok(format!("{size} x\n")),
                    FakeStep::status(1, "", "sudo: env: command not found\n"),
                ]
            },
            "'shasum' of '/tmp/apvm.Ab3dE6gH9k/package-1.zip' failed: exit status 1: \
             sudo: env: command not found",
        ),
    ];
    for (steps, message) in cases {
        let (result, warnings) = verified(Some(ChecksumTool::Shasum), steps).await;
        let error = result.unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{error}");
        assert_eq!(error.to_string(), message);
        assert_eq!(warnings, []);
    }
}

#[tokio::test]
async fn failed_or_unreadable_verification_is_staging_failed() {
    let cases: [(VerifySteps, &str); 4] = [
        (
            |_, sha| {
                vec![
                    FakeStep::status(1, "", "wc: x: Permission denied\n"),
                    FakeStep::ok(format!("{sha}  x\n")),
                ]
            },
            "'wc -c' of '/tmp/apvm.Ab3dE6gH9k/package-1.zip' failed: exit status 1: \
             wc: x: Permission denied",
        ),
        (
            |_, sha| {
                vec![
                    FakeStep::ok("x\x1b[31m\n"),
                    FakeStep::ok(format!("{sha}  x\n")),
                ]
            },
            "cannot read the output of staging step 'verify': 'wc -c' printed 'x\\u{1b}[31m\\u{a}'",
        ),
        (
            |size, _| {
                vec![
                    FakeStep::ok(format!("{size} x\n")),
                    FakeStep::status(1, "", "sha256sum: x: Is a directory\n"),
                ]
            },
            "'sha256sum' of '/tmp/apvm.Ab3dE6gH9k/package-1.zip' failed: exit status 1: \
             sha256sum: x: Is a directory",
        ),
        (
            |size, _| {
                vec![
                    FakeStep::ok(format!("{size} x\n")),
                    FakeStep::ok("SHA2-256(x)= abc\n"),
                ]
            },
            "cannot read the output of staging step 'verify': 'sha256sum' printed \
             'SHA2-256(x)= abc\\u{a}'",
        ),
    ];
    for (steps, message) in cases {
        let (result, _) = verified(Some(ChecksumTool::Sha256sum), steps).await;
        let error = result.unwrap_err();
        assert_eq!(error.code(), Code::StagingFailed, "{error}");
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn missing_verification_outputs_are_unreadable() {
    let expected = Expected {
        path: "/tmp/apvm.Ab3dE6gH9k/package-1.zip",
        size: 3,
        sha256: "ab",
    };
    let error = expected.read(None, &[]).unwrap_err();
    assert_eq!(error.code(), Code::StagingFailed);
    let size = StepOutput {
        status: 0,
        stdout: b"3 x\n".to_vec(),
        stderr: Vec::new(),
        stderr_truncated: false,
    };
    let error = expected
        .read(Some(ChecksumTool::Sha256sum), &[size])
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "cannot read the output of staging step 'verify': no digest"
    );
}

#[tokio::test]
async fn remove_deletes_the_directory_as_the_identity() {
    let fake = FakeTransport::new([made_ok(), Reply::ok("")]);
    let staging = create(&fake).await;
    assert_eq!(staging.remove().await, []);
    let text = script_text(&fake.calls()[1]);
    assert!(
        text.contains(&format!(
            "cd / && sudo -n -u 'www-data' -g 'www-data' -- rm -rf -- '{DIR}' </dev/null; rc=$?"
        )),
        "{text}"
    );
}

#[tokio::test]
async fn a_failed_removal_is_a_warning_after_the_others() {
    let sweep = FakeStep::status(1, "", "find: x\n");
    let replies = [
        created(sweep, FakeStep::ok(format!("{DIR}\n"))),
        Reply::status(1, "", "rm: cannot remove 'x': Operation not permitted\n"),
    ];
    let fake = FakeTransport::new(replies);
    let warnings = create(&fake).await.remove().await;
    assert_eq!(warnings.len(), 2);
    assert_eq!(
        warnings[1].to_string(),
        format!(
            "cannot remove the staging directory '{DIR}': \
             rm: cannot remove 'x': Operation not permitted"
        )
    );
    // A transport failure is a warning too.
    let replies = [made_ok(), Reply::timed_out("")];
    let fake = FakeTransport::new(replies);
    let warnings = create(&fake).await.remove().await;
    let [StagingWarning::CleanupFailed { reason, .. }] = warnings.as_slice() else {
        panic!("{warnings:?}");
    };
    assert!(
        reason.as_deref().unwrap_or_default().contains("timeout"),
        "{reason:?}"
    );
    // A failure without stderr names the exit.
    let fake = FakeTransport::new([made_ok(), Reply::status(2, "", "")]);
    let warnings = create(&fake).await.remove().await;
    assert_eq!(
        warnings,
        [StagingWarning::CleanupFailed {
            dir: DIR.into(),
            reason: Some("exit status 2".into()),
        }]
    );
}

#[tokio::test]
async fn failure_codes_follow_the_plan() {
    let failure = |failure: StagingFailure| fail(failure).code();
    assert_eq!(
        failure(StagingFailure::InsufficientSpace {
            dir: "/tmp".into(),
            needed_kib: 1,
            free_kib: 0
        }),
        Code::InsufficientSpace
    );
    assert_eq!(
        failure(StagingFailure::SizeMismatch {
            path: "p".into(),
            expected: 1,
            found: 2
        }),
        Code::UploadCorrupted
    );
    assert_eq!(
        failure(StagingFailure::Unreadable {
            step: "create",
            reason: "x".into()
        }),
        Code::StagingFailed
    );
    // Quoted paths and escaped command output.
    let error = fail(StagingFailure::UnexpectedDir {
        dir: "/tmp".into(),
        printed: "a'\u{7}".into(),
    });
    assert_eq!(
        error.to_string(),
        "'mktemp -d' printed 'a\\'\\u{7}', not a staging directory in '/tmp'"
    );
}

#[tokio::test]
async fn unexpected_mktemp_output_is_cut_in_messages() {
    // Megabytes of output end as a 120-character excerpt.
    let printed = "x".repeat(4 << 20);
    let fake = FakeTransport::new([created(FakeStep::ok(""), FakeStep::ok(printed))]);
    let error = Staging::create(&fake, staging_site()).await.unwrap_err();
    assert_eq!(error.code(), Code::StagingFailed);
    assert_eq!(
        error.to_string(),
        format!(
            "'mktemp -d' printed '{}', not a staging directory in '/tmp'",
            "x".repeat(120)
        )
    );
}

#[tokio::test]
async fn inspect_runs_on_the_blocking_pool() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_zip(dir.path(), 64);
    let package = inspect(path.clone(), PluginHints::default()).await.unwrap();
    assert_eq!(package.slug(), "demo");
    assert_eq!(package.path(), path.as_path());
    let missing = dir.path().join("missing.zip");
    let error = inspect(missing, PluginHints::default()).await.unwrap_err();
    assert_eq!(error.code(), Code::PackageInvalid);
}

#[test]
fn internal_errors_say_what_did_not_finish() {
    let error = Error::Internal {
        context: "the package inspection did not finish",
        reason: "task 7 panicked\n".into(),
    };
    assert_eq!(error.code(), Code::InternalError);
    assert_eq!(
        error.to_string(),
        "the package inspection did not finish: task 7 panicked\\u{a}"
    );
}

#[tokio::test]
async fn inspect_all_keeps_the_order_and_stops_at_the_first_refused_zip() {
    let dir = tempfile::tempdir().unwrap();
    let good = write_zip(dir.path(), 1);
    let broken = dir.path().join("broken.zip");
    std::fs::write(&broken, "not a zip").unwrap();
    let missing = dir.path().join("missing.zip");
    let hints = PluginHints::default();
    let packages = inspect_all(&[good.clone(), good.clone()], &hints)
        .await
        .unwrap();
    let paths: Vec<&Path> = packages.iter().map(PluginPackage::path).collect();
    assert_eq!(paths, [good.as_path(), good.as_path()]);
    assert!(inspect_all(&[], &hints).await.unwrap().is_empty());
    // The broken zip is named, not the missing one after it.
    let error = inspect_all(&[good, broken, missing], &hints)
        .await
        .unwrap_err();
    assert_eq!(error.code(), Code::PackageInvalid);
    assert!(error.to_string().contains("broken.zip"), "{error}");
}
