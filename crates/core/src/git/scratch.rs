//! Temporary directories that git and build tools work in.

use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// How long removing a directory waits for the processes that write to it.
const PATIENCE: Duration = Duration::from_secs(1);

/// The pause between two attempts to remove a directory.
const PAUSE: Duration = Duration::from_millis(5);

/// A temporary directory that child processes write to, removed on drop.
///
/// A killed process still ends the system call it is in: it can create a file
/// in a directory that was just emptied, which then can't be removed (seen in
/// about 1 of 200 stopped builds that write without a pause). A plain
/// [`TempDir`] gives up there and leaves the directory; this one tries again
/// for up to [`PATIENCE`], blocking. A process ends within milliseconds.
#[derive(Debug)]
pub(super) struct ScratchDir(TempDir);

impl ScratchDir {
    /// The directory's path.
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl From<TempDir> for ScratchDir {
    /// Take over the removal of `dir`.
    fn from(dir: TempDir) -> Self {
        Self(dir)
    }
}

impl Drop for ScratchDir {
    /// Remove the directory ([`remove`]).
    fn drop(&mut self) {
        remove(&mut self.0);
    }
}

/// Remove `dir`, trying again while it fills up. Once it is gone, `dir` is
/// disarmed: its own drop must not remove the path again, as it could be
/// another process's by then. After a failure that drop is one more try.
fn remove(dir: &mut TempDir) {
    let path = dir.path();
    match while_not_empty(PATIENCE, || std::fs::remove_dir_all(path)) {
        Ok(()) => dir.disable_cleanup(true),
        Err(error) => tracing::debug!(%error, "cannot remove {}", path.display()),
    }
}

/// Call `remove` until it does not fail with "directory not empty", the sign
/// of a file made meanwhile, or `patience` has passed. Any other error would
/// only come again.
///
/// # Errors
///
/// The last error of `remove`.
fn while_not_empty(
    patience: Duration,
    mut remove: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let start = Instant::now();
    loop {
        match remove() {
            Err(error)
                if error.kind() == ErrorKind::DirectoryNotEmpty && start.elapsed() < patience =>
            {
                std::thread::sleep(PAUSE);
            }
            ended => return ended,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run [`while_not_empty`] over the outcomes `errors`, then success.
    ///
    /// # Returns
    ///
    /// Its result, and how often it tried.
    fn removing(patience: Duration, errors: &[ErrorKind]) -> (io::Result<()>, usize) {
        let mut tries = 0;
        let removed = while_not_empty(patience, || {
            tries += 1;
            errors
                .get(tries - 1)
                .map_or(Ok(()), |&kind| Err(kind.into()))
        });
        (removed, tries)
    }

    #[test]
    fn a_directory_that_fills_up_again_is_removed_again() {
        let again = [ErrorKind::DirectoryNotEmpty; 2];
        let (removed, tries) = removing(Duration::from_secs(60), &again);
        assert!(removed.is_ok());
        assert_eq!(tries, 3);
    }

    #[test]
    fn one_that_stays_full_is_given_up() {
        let always = [ErrorKind::DirectoryNotEmpty; 1000];
        let (removed, tries) = removing(Duration::from_millis(20), &always);
        assert_eq!(removed.unwrap_err().kind(), ErrorKind::DirectoryNotEmpty);
        assert!(tries > 1, "{tries}");
    }

    #[test]
    fn another_error_is_not_retried() {
        let denied = [ErrorKind::PermissionDenied];
        let (removed, tries) = removing(Duration::from_secs(60), &denied);
        assert_eq!(removed.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(tries, 1);
    }

    /// Create files in `dir` without a pause for a moment.
    #[cfg(unix)]
    fn write_for_a_moment(dir: &Path) {
        let start = Instant::now();
        let files = (0..).map(|file: u32| dir.join(file.to_string()));
        for file in files.take_while(|_| start.elapsed() < Duration::from_millis(30)) {
            // Fails once the directory is gone.
            let _ = std::fs::write(file, "");
        }
    }

    // Unix: Windows also refuses to remove a file that is open.
    #[cfg(unix)]
    #[test]
    fn a_writer_that_ends_soon_after_does_not_keep_it() {
        // Several times: without a retry, about every second one is left.
        for _ in 0..8 {
            let dir = ScratchDir::from(TempDir::new().unwrap());
            let path = dir.path().to_path_buf();
            std::thread::scope(|scope| {
                let writer = scope.spawn(|| write_for_a_moment(&path));
                while !path.join("9").exists() && !writer.is_finished() {
                    std::thread::yield_now();
                }
                drop(dir);
                assert!(!path.exists());
            });
        }
    }

    #[test]
    fn a_path_that_was_removed_is_not_removed_again() {
        let mut dir = TempDir::new().unwrap();
        let path = dir.path().to_path_buf();
        remove(&mut dir);
        assert!(!path.exists());

        // Somebody else takes the name.
        std::fs::create_dir(&path).unwrap();
        drop(dir);

        // Fails if it is gone.
        std::fs::remove_dir(&path).unwrap();
    }

    #[test]
    fn dropping_it_removes_the_directory_and_its_content() {
        let dir = ScratchDir::from(TempDir::new().unwrap());
        let path = dir.path().to_path_buf();
        std::fs::create_dir(path.join("sub")).unwrap();
        std::fs::write(path.join("sub/file"), "x").unwrap();
        drop(dir);
        assert!(!path.exists());
    }
}
