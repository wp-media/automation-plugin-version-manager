//! Tests of [`embed`]: nothing but the license's file differs, and the
//! result is private, complete or absent.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use apvm_sites::{PluginHints, PluginPackage};
use tempfile::TempDir;

use super::*;
use crate::build::fs::create_zip_archive;

const ROOT: &str = "wp-rocket";
const ENTRY: &str = "wp-rocket/licence-data.php";
const MAIN: &str = "wp-rocket/wp-rocket.php";
const KEY: &str = "fakekey1";
const HEADER: &[u8] = b"<?php\n/* Plugin Name: WP Rocket */\n";

/// All that a reader can tell about one entry.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    name: Vec<u8>,
    /// The general-purpose flags (bit 11: the name is UTF-8).
    flags: u16,
    content: Vec<u8>,
    method: CompressionMethod,
    mode: Option<u32>,
    time: Option<DateTime>,
    comment: Vec<u8>,
}

/// The license's file; its content holds [`KEY`].
fn license_file() -> LicenseFile {
    LicenseFile {
        name: "licence-data.php",
        content: format!("<?php define( 'WP_ROCKET_KEY', '{KEY}' );\n"),
    }
}

/// The entries of the zip `path`, in order, their checksums verified.
fn entries(path: &Path) -> Vec<Entry> {
    let mut zip = ZipArchive::new(File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|index| {
            let mut entry = zip.by_index(index).unwrap();
            let mut content = Vec::new();
            entry.read_to_end(&mut content).unwrap();
            Entry {
                name: entry.name_raw().to_vec(),
                flags: entry.flags().as_u16(),
                content,
                method: entry.compression(),
                mode: entry.unix_mode(),
                time: entry.last_modified(),
                comment: entry.comment_raw().to_vec(),
            }
        })
        .collect()
}

/// The names in the folder `dir`, sorted.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A time zips can hold.
fn time(year: u16) -> DateTime {
    DateTime::from_date_and_time(year, 5, 6, 7, 8, 10).unwrap()
}

/// A folder with `source.zip`, whose entries `fill` writes after the main
/// file, and an empty folder `out`.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    /// See [`Fixture`].
    fn new(fill: impl FnOnce(&mut ZipWriter<File>)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("out")).unwrap();
        let fixture = Self { dir };
        let mut zip = ZipWriter::new(File::create(fixture.source()).unwrap());
        add(&mut zip, MAIN, HEADER, SimpleFileOptions::default());
        fill(&mut zip);
        zip.finish().unwrap();
        fixture
    }

    /// A zip with an empty license file between two others.
    fn plain() -> Self {
        Self::new(|zip| {
            let options = SimpleFileOptions::default();
            add(zip, ENTRY, b"<?php\n", options);
            add(zip, "wp-rocket/z.txt", b"last", options);
        })
    }

    /// The zip to read.
    fn source(&self) -> PathBuf {
        self.dir.path().join("source.zip")
    }

    /// The folder to write to.
    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    /// The zip to write.
    fn target(&self) -> PathBuf {
        self.out().join("licensed.zip")
    }

    /// [`embed`] from [`Self::source`] to `target`.
    fn embed_to(&self, target: &Path) -> Result<u64> {
        embed(&self.source(), ROOT, &license_file(), target)
    }

    /// Embeds, checks that all but the license's file is as in the source,
    /// and returns the file's entry before (if any) and after.
    fn embed_and_compare(&self) -> (Option<Entry>, Entry) {
        let size = self.embed_to(&self.target()).unwrap();
        assert_eq!(size, fs::metadata(self.target()).unwrap().len());
        assert_eq!(names_in(&self.out()), ["licensed.zip"]);

        let mut before = entries(&self.source());
        let mut after = entries(&self.target());
        let replaced = before.iter().position(|e| e.name == ENTRY.as_bytes());
        let replaced = replaced.map(|index| before.remove(index));
        let added = after.pop().unwrap();
        assert_eq!(added.name, ENTRY.as_bytes(), "not the last entry");
        assert_eq!(after, before);
        (replaced, added)
    }

    /// Embeds into `target`, which must fail with `Error::Build` naming only
    /// the target, without the key, and leave no file behind.
    fn embed_refused(&self, target: &Path) -> String {
        let before = names_in(&self.out());
        let error = self.embed_to(target).unwrap_err();
        assert!(matches!(error, Error::Build(_)), "{error:?}");
        assert_eq!(names_in(&self.out()), before);
        let text = format!("{error} {error:?}");
        assert!(text.contains(&target.display().to_string()), "{text}");
        for hidden in [KEY, TEMP_PREFIX, "source.zip"] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
        error.to_string()
    }
}

/// Adds the file `name` with `content` to `zip`.
fn add(zip: &mut ZipWriter<File>, name: &str, content: &[u8], options: SimpleFileOptions) {
    zip.start_file(name, options).unwrap();
    zip.write_all(content).unwrap();
}

/// Checks the entry of the license's file but for its time.
fn assert_license_entry(entry: &Entry) {
    assert_eq!(entry.content, license_file().content.as_bytes());
    assert_eq!(entry.mode, Some(0o100_644));
    assert_eq!(entry.method, CompressionMethod::Deflated);
}

#[test]
fn everything_but_the_license_file_is_copied_as_it_was() {
    let options = SimpleFileOptions::default();
    let fixture = Fixture::new(|zip| {
        zip.set_raw_comment(b"a comment \xff".as_slice().into())
            .unwrap();
        zip.add_directory("wp-rocket/inc/", options.unix_permissions(0o750))
            .unwrap();
        let old = options
            .unix_permissions(0o600)
            .last_modified_time(time(1999));
        add(zip, ENTRY, b"<?php\n", old);
        let stored = options.compression_method(CompressionMethod::Stored);
        add(zip, "wp-rocket/stored", b"as is", stored);
        let script = options
            .unix_permissions(0o755)
            .last_modified_time(time(2020));
        add(zip, "wp-rocket/run.sh", &[b'x'; 5000], script);
        add(zip, "wp-rocket/large", b"zip64", options.large_file(true));
        add(zip, "wp-rocket/\u{e9}t\u{e9}.php", b"utf-8", options);
        // The name in code page 437, without the UTF-8 flag.
        zip.start_file_with_options(options.name(b"wp-rocket/caf\x82"))
            .unwrap();
        zip.add_symlink("wp-rocket/link", "run.sh", options)
            .unwrap();
        // Neither is the license's file.
        add(zip, "wp-rocket/LICENCE-data.php", b"case", options);
        add(zip, "wp-rocket/inc/licence-data.php", b"deeper", options);
        add(zip, "wp-rocket/licence-data.php.bak", b"longer", options);
        add(zip, "wp-rocket/empty", b"", options);
    });

    let (replaced, added) = fixture.embed_and_compare();

    assert_license_entry(&added);
    assert_eq!(added.time, Some(time(1999)));
    assert_eq!(added.time, replaced.unwrap().time);
    let open = |path| ZipArchive::new(File::open(path).unwrap()).unwrap();
    assert_eq!(open(fixture.target()).comment(), b"a comment \xff");
}

#[test]
fn the_license_file_is_added_when_the_zip_has_none() {
    let (replaced, added) = Fixture::new(|_| ()).embed_and_compare();
    assert_eq!(replaced, None);
    assert_license_entry(&added);
    assert_eq!(added.time, Some(DateTime::default_for_write()));
}

/// A link would send the key wherever it points when unpacked.
#[test]
fn a_symbolic_link_in_the_license_files_place_becomes_a_file() {
    let fixture = Fixture::new(|zip| {
        zip.add_symlink(ENTRY, "../../elsewhere", SimpleFileOptions::default())
            .unwrap();
    });
    let (_, added) = fixture.embed_and_compare();
    assert_license_entry(&added);
}

#[test]
fn a_zip_of_this_crate_passes_the_inspection_of_installs() {
    let fixture = Fixture::new(|_| ());
    let tree = tempfile::tempdir().unwrap();
    fs::write(tree.path().join("wp-rocket.php"), HEADER).unwrap();
    fs::write(tree.path().join("licence-data.php"), "<?php\n").unwrap();
    fs::create_dir_all(tree.path().join("inc/empty")).unwrap();
    create_zip_archive(tree.path(), &fixture.source(), ROOT, &[]).unwrap();

    let (replaced, added) = fixture.embed_and_compare();

    assert!(replaced.is_some());
    assert_license_entry(&added);
    let package = PluginPackage::inspect(fixture.target(), &PluginHints::default()).unwrap();
    assert_eq!(package.slug(), ROOT);
    assert_eq!(package.main_file(), MAIN);
}

/// The `zip` program (Unix builds use it) stores more: extra fields with
/// times and owners.
#[cfg(unix)]
#[test]
fn a_zip_of_the_zip_program_is_copied_and_passes_the_inspection() {
    let fixture = Fixture::new(|_| ());
    fs::remove_file(fixture.source()).unwrap();
    let root = fixture.dir.path().join(ROOT);
    fs::create_dir_all(root.join("inc/empty")).unwrap();
    fs::write(root.join("wp-rocket.php"), HEADER).unwrap();
    fs::write(root.join("licence-data.php"), "<?php\n").unwrap();
    fs::write(root.join("inc/\u{e9}.css"), [b'a'; 3000]).unwrap();
    std::os::unix::fs::symlink("wp-rocket.php", root.join("link")).unwrap();
    let zip = Command::new("zip")
        .args(["-q", "-r", "-y", "source.zip", ROOT])
        .current_dir(fixture.dir.path())
        .output();
    let Ok(zip) = zip else {
        eprintln!("skipped: `zip` is not installed");
        return;
    };
    assert!(zip.status.success(), "{zip:?}");

    let (replaced, added) = fixture.embed_and_compare();

    assert_license_entry(&added);
    assert_eq!(added.time, replaced.unwrap().time);
    PluginPackage::inspect(fixture.target(), &PluginHints::default()).unwrap();
}

#[test]
fn the_same_input_gives_the_same_bytes_also_from_a_licensed_zip() {
    let fixture = Fixture::plain();
    let again = fixture.out().join("again.zip");
    let relicensed = fixture.out().join("relicensed.zip");
    fixture.embed_to(&fixture.target()).unwrap();
    fixture.embed_to(&again).unwrap();
    embed(&fixture.target(), ROOT, &license_file(), &relicensed).unwrap();

    let bytes = fs::read(fixture.target()).unwrap();
    assert_eq!(fs::read(again).unwrap(), bytes);
    assert_eq!(fs::read(relicensed).unwrap(), bytes);
}

#[test]
fn an_existing_target_is_replaced() {
    let fixture = Fixture::plain();
    fs::write(fixture.target(), vec![b'x'; 100_000]).unwrap();
    let (_, added) = fixture.embed_and_compare();
    assert_license_entry(&added);
}

#[cfg(unix)]
#[test]
fn a_link_at_the_target_is_replaced_and_what_it_points_to_is_not() {
    let fixture = Fixture::plain();
    let theirs = fixture.dir.path().join("theirs");
    fs::write(&theirs, "theirs").unwrap();
    std::os::unix::fs::symlink(&theirs, fixture.target()).unwrap();

    fixture.embed_and_compare();

    assert!(fs::symlink_metadata(fixture.target()).unwrap().is_file());
    assert_eq!(fs::read_to_string(theirs).unwrap(), "theirs");
}

/// The rename is the last step: the key has already been written.
#[test]
fn a_folder_at_the_target_is_an_error_and_stays() {
    let fixture = Fixture::plain();
    fs::create_dir(fixture.target()).unwrap();
    let text = fixture.embed_refused(&fixture.target());
    assert!(text.contains("Failed to write the licensed zip"), "{text}");
    assert!(fixture.target().is_dir());
}

#[test]
fn a_missing_output_folder_is_an_error_and_is_not_made() {
    let fixture = Fixture::plain();
    let missing = fixture.out().join("missing");
    let text = fixture.embed_refused(&missing.join("licensed.zip"));
    assert!(text.contains("Failed to write the licensed zip"), "{text}");
    assert!(!missing.exists());
}

#[test]
fn a_source_that_cannot_be_copied_is_an_error_and_keeps_the_old_target() {
    let fixture = Fixture::plain();
    fs::write(fixture.target(), "old").unwrap();
    let whole = fs::read(fixture.source()).unwrap();
    // The first entry's header, which is read only when it is copied.
    let mut damaged = whole.clone();
    damaged[..4].fill(0);
    for bytes in [&whole[..whole.len() / 2], b"", &damaged] {
        fs::write(fixture.source(), bytes).unwrap();
        let text = fixture.embed_refused(&fixture.target());
        assert!(text.contains("Failed to make the licensed zip"), "{text}");
    }
    fs::remove_file(fixture.source()).unwrap();
    fixture.embed_refused(&fixture.target());
    assert_eq!(fs::read_to_string(fixture.target()).unwrap(), "old");
}

/// Unpacked, a file and a folder of one name exclude each other.
#[test]
fn a_folder_in_the_license_files_place_is_an_error() {
    for name in [format!("{ENTRY}/"), format!("{ENTRY}/x.php")] {
        let options = SimpleFileOptions::default();
        let fixture = Fixture::new(|zip| {
            if name.ends_with('/') {
                zip.add_directory(&*name, options).unwrap();
            } else {
                add(zip, &name, b"", options);
            }
        });
        let text = fixture.embed_refused(&fixture.target());
        let reason = format!("'{ENTRY}' is a folder in the built zip");
        assert!(text.ends_with(&reason), "{text}");
    }
}

/// The umask belongs to the whole process, so the test runs itself again in
/// one of its own.
#[cfg(unix)]
#[test]
fn the_zip_is_its_owners_only_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;

    const CHILD: &str = "APVM_TEST_EMBED_UMASK_0";
    if std::env::var_os(CHILD).is_some() {
        let fixture = Fixture::plain();
        let mode = |path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(fixture.source()), 0o666, "the umask is not 0");
        // A file others can read is there already.
        fs::write(fixture.target(), "old").unwrap();
        fixture.embed_to(&fixture.target()).unwrap();
        assert_eq!(mode(fixture.target()), 0o600);
        return;
    }
    let name = "license::embed::tests::the_zip_is_its_owners_only_whatever_the_umask";
    let child = Command::new("sh")
        .args(["-c", r#"umask 0 && exec "$0" --exact "$1""#])
        .arg(std::env::current_exe().unwrap())
        .arg(name)
        .env(CHILD, "1")
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{out}");
    assert!(out.contains("1 passed"), "the child ran no test: {out}");
}
