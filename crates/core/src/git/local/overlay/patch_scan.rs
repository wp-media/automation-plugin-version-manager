//! A bounded-memory scan of the patch [`super::tracked`] wrote: the paths
//! it changes, and the symlinks and regular files it leaves, read back from the file itself so
//! the overlay can check exactly what `git apply` will do.
//!
//! Only header lines matter. With `--no-renames` each file section starts
//! with `diff --git a/<path> b/<path>` (the same path twice, C-quoted by git
//! when it holds special bytes). What a section leaves is told by the mode in
//! its `new mode <mode>` or `new file mode <mode>` line or, when the mode
//! stays the same, at the end of its `index <old>..<new> <mode>` line, for
//! binary files too; a deletion has none of these. No other patch line can start like these: content lines start with ` `, `+`, `-`
//! or `\`, and base85 binary lines contain no space.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use tokio::io::AsyncReadExt;

use super::entry_path;
use crate::{Error, Result};

/// The start of a file section's header.
const DIFF_HEADER: &[u8] = b"diff --git ";

/// The start of the lines that give the current file a mode.
const MODE_LINES: [&[u8]; 2] = [b"new mode ", b"new file mode "];

/// The start of a blob-id line; it ends with the mode when the mode is
/// unchanged.
const INDEX_LINE: &[u8] = b"index ";

/// git's mode for a symbolic link.
const SYMLINK_MODE: &[u8] = b"120000";

/// How git's modes for regular files start (`100644`, `100755`).
const REGULAR_MODE_PREFIX: &[u8] = b"100";

/// Longest header line accepted (a path is far shorter); longer content
/// lines are only skipped.
const MAX_LINE: usize = 64 * 1024;

/// Read size while scanning the file.
const CHUNK: usize = 64 * 1024;

/// What a patch changes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PatchScan {
    /// Distinct paths with a file section (a typechange's delete + add is
    /// one path).
    pub paths: HashSet<PathBuf>,
    /// Paths the patch leaves as symlinks (created, or retargeted).
    pub symlinks: HashSet<PathBuf>,
    /// Paths the patch leaves as regular files (created or changed).
    pub files: HashSet<PathBuf>,
}

/// A line-by-line scanner fed arbitrary chunks; keeps at most [`MAX_LINE`]
/// bytes of the current line.
#[derive(Debug, Default)]
pub(super) struct Scanner {
    /// The current line so far (capped).
    line: Vec<u8>,
    /// Whether the current line exceeded [`MAX_LINE`].
    truncated: bool,
    /// The path of the file section being read.
    current: Option<PathBuf>,
    /// The result so far.
    scan: PatchScan,
    /// The first malformed header, if any.
    error: Option<String>,
}

impl Scanner {
    /// Feeds the next bytes of the patch.
    pub fn feed(&mut self, mut chunk: &[u8]) {
        while let Some(end) = chunk.iter().position(|b| *b == b'\n') {
            self.push(&chunk[..end]);
            self.end_line();
            chunk = &chunk[end + 1..];
        }
        self.push(chunk);
    }

    /// Ends the scan (a last line without a newline counts).
    ///
    /// # Returns
    /// The scan, or why the patch is malformed.
    pub fn finish(mut self) -> std::result::Result<PatchScan, String> {
        if !self.line.is_empty() || self.truncated {
            self.end_line();
        }
        match self.error {
            Some(error) => Err(error),
            None => Ok(self.scan),
        }
    }

    /// Appends to the current line, up to [`MAX_LINE`] bytes.
    fn push(&mut self, bytes: &[u8]) {
        let room = MAX_LINE.saturating_sub(self.line.len());
        self.truncated |= bytes.len() > room;
        self.line.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }

    /// Handles the completed line and starts a new one.
    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        let truncated = std::mem::take(&mut self.truncated);
        if self.error.is_none() {
            self.error = self.handle(&line, truncated).err();
        }
    }

    /// Records a header line; ignores every other line.
    fn handle(&mut self, line: &[u8], truncated: bool) -> std::result::Result<(), String> {
        if let Some(rest) = line.strip_prefix(DIFF_HEADER) {
            if truncated {
                return Err("a patch header line is too long".into());
            }
            let path = header_path(rest)
                .and_then(|p| entry_path(&p))
                .ok_or_else(|| {
                    format!(
                        "unrecognized patch header: {}",
                        apvm_sites::printable(&String::from_utf8_lossy(line))
                    )
                })?;
            self.scan.paths.insert(path.clone());
            self.current = Some(path);
        } else if let Some(mode) = mode_left(line) {
            let path = self
                .current
                .clone()
                .ok_or("a mode line before any file header")?;
            if mode == SYMLINK_MODE {
                self.scan.symlinks.insert(path);
            } else if mode.starts_with(REGULAR_MODE_PREFIX) {
                self.scan.files.insert(path);
            }
        }
        Ok(())
    }
}

/// The mode `line` says the current section leaves its file with (see the
/// module docs).
///
/// # Returns
/// `None` for a line that names no such mode.
fn mode_left(line: &[u8]) -> Option<&[u8]> {
    if let Some(ids) = line.strip_prefix(INDEX_LINE) {
        let space = ids.iter().position(|byte| *byte == b' ')?;
        return Some(&ids[space + 1..]);
    }
    MODE_LINES
        .iter()
        .find_map(|start| line.strip_prefix(*start))
}

/// Scans the patch file at `path`.
///
/// # Errors
/// [`Error::Git`] for a malformed header; [`Error::Io`] when the file
/// cannot be read.
pub(super) async fn scan_file(path: &Path) -> Result<PatchScan> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut scanner = Scanner::default();
    let mut buf = vec![0; CHUNK];
    loop {
        let read = file.read(&mut buf).await?;
        if read == 0 {
            break;
        }
        scanner.feed(&buf[..read]);
    }
    scanner
        .finish()
        .map_err(|e| Error::Git(format!("git diff-index wrote an unexpected patch: {e}")))
}

/// The path of a `diff --git ` header (`rest` is what follows that prefix):
/// `a/<p> b/<p>` or `"a/<q>" "b/<q>"` (C-quoted), both sides equal.
///
/// # Returns
/// The path bytes, or `None` for any other shape.
pub(super) fn header_path(rest: &[u8]) -> Option<Vec<u8>> {
    if rest.first() == Some(&b'"') {
        let (a, used) = unquote(rest)?;
        let (b, used_b) = unquote(rest.get(used..)?.strip_prefix(b" ")?)?;
        let (a, b) = (a.strip_prefix(b"a/")?, b.strip_prefix(b"b/")?);
        return (used + 1 + used_b == rest.len() && a == b).then(|| a.to_vec());
    }
    let len = rest.len().checked_sub(5)?;
    if len % 2 != 0 {
        return None;
    }
    let half = len / 2;
    let (a, b) = (&rest[2..2 + half], &rest[5 + half..]);
    let shape = rest.starts_with(b"a/") && &rest[2 + half..5 + half] == b" b/";
    (shape && a == b && !a.is_empty()).then(|| a.to_vec())
}

/// Decodes the C-quoted string at the start of `text` (git's `quote_c`:
/// `\a \b \t \n \v \f \r \" \\` and three-digit octal bytes).
///
/// # Returns
/// The decoded bytes and the bytes consumed (both quotes included), or
/// `None` when `text` does not start with a well-formed quoted string.
pub(super) fn unquote(text: &[u8]) -> Option<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut i = 1;
    if text.first() != Some(&b'"') {
        return None;
    }
    loop {
        match *text.get(i)? {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let (byte, used) = unescape(text.get(i + 1..)?)?;
                out.push(byte);
                i += 1 + used;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
}

/// Decodes one escape (after its `\`).
///
/// # Returns
/// The byte and the bytes consumed.
fn unescape(text: &[u8]) -> Option<(u8, usize)> {
    let simple = match *text.first()? {
        b'a' => 0x07,
        b'b' => 0x08,
        b't' => b'\t',
        b'n' => b'\n',
        b'v' => 0x0b,
        b'f' => 0x0c,
        b'r' => b'\r',
        b'"' => b'"',
        b'\\' => b'\\',
        b'0'..=b'3' => {
            let digits = text.get(..3)?;
            if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                return None;
            }
            let value = digits.iter().fold(0u8, |acc, d| acc * 8 + (d - b'0'));
            return Some((value, 3));
        }
        _ => return None,
    };
    Some((simple, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scans `patch` fed in chunks of `size` bytes.
    fn scan(patch: &[u8], size: usize) -> std::result::Result<PatchScan, String> {
        let mut scanner = Scanner::default();
        for chunk in patch.chunks(size) {
            scanner.feed(chunk);
        }
        scanner.finish()
    }

    /// A set of paths.
    fn set(paths: &[&str]) -> HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    const PATCH: &[u8] = b"diff --git a/m b/m\n\
        deleted file mode 100644\n\
        --- a/m\n\
        +++ /dev/null\n\
        @@ -1 +0,0 @@\n\
        -new file mode 120000\n\
        diff --git a/m b/m\n\
        new file mode 120000\n\
        --- /dev/null\n\
        +++ b/m\n\
        @@ -0,0 +1 @@\n\
        +/etc/passwd\n\
        \\ No newline at end of file\n\
        diff --git \"a/sp ace\\303\\251\\t\" \"b/sp ace\\303\\251\\t\"\n\
        old mode 100644\n\
        new mode 120000\n\
        diff --git a/l b/l\n\
        index 2e65efe2a145dda7ee51d1741299f848e5bf752e..63d8dbd40c23542e740659a7168a0ce3138ea748 120000\n\
        --- a/l\n\
        +++ b/l\n\
        diff --git a/f b/f\n\
        index 2e65efe..63d8dbd 100644\n\
        diff --git a/s.sh b/s.sh\n\
        old mode 100644\n\
        new mode 100755";

    #[test]
    fn finds_paths_and_symlinks_whatever_the_chunking() {
        for size in [1, 2, 7, 64, PATCH.len()] {
            let scanned = scan(PATCH, size).expect("scan");
            assert_eq!(
                scanned.paths,
                set(&["m", "sp ace\u{e9}\t", "l", "f", "s.sh"]),
                "{size}"
            );
            assert_eq!(
                scanned.symlinks,
                set(&["m", "sp ace\u{e9}\t", "l"]),
                "{size}"
            );
            assert_eq!(scanned.files, set(&["f", "s.sh"]), "{size}");
        }
    }

    #[test]
    fn finds_what_each_kind_of_section_leaves() {
        let binary = "GIT binary patch\nliteral 2\nJcmZSh001\n\nliteral 0\nHcmV?d00001\n\n";
        for (section, is_file, is_link) in [
            ("new file mode 100644\nindex 0000..ab12\n", true, false),
            ("new file mode 100755\nindex 0000..ab12\n", true, false),
            ("index ab12..cd34 100644\n", true, false),
            (
                "old mode 100644\nnew mode 100755\nindex ab12..cd34\n",
                true,
                false,
            ),
            ("new file mode 120000\nindex 0000..ab12\n", false, true),
            ("index ab12..cd34 120000\n", false, true),
            ("deleted file mode 100644\nindex ab12..0000\n", false, false),
            ("index ab12..cd34 160000\n", false, false),
        ] {
            let patch = format!("diff --git a/x b/x\n{section}{binary}");
            let scanned = scan(patch.as_bytes(), 5).expect("scan");
            assert_eq!(scanned.files.len(), usize::from(is_file), "{section}");
            assert_eq!(scanned.symlinks.len(), usize::from(is_link), "{section}");
        }
    }

    #[test]
    fn content_lines_are_never_headers() {
        let patch = b"diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1 @@\n\
                      -diff --git a/x b/x\n+new file mode 120000\n new mode 120000\n\
                      +new mode 100644\n-index a..b 100644\n";
        let scanned = scan(patch, 5).expect("scan");
        assert_eq!(scanned.paths, set(&["f"]));
        assert!(scanned.symlinks.is_empty());
        assert!(scanned.files.is_empty());
    }

    #[test]
    fn long_content_lines_are_skipped_but_long_headers_refused() {
        let mut patch = b"diff --git a/f b/f\n+".to_vec();
        patch.extend(vec![b'x'; MAX_LINE * 2]);
        patch.extend(b"\nnew file mode 120000\n");
        let scanned = scan(&patch, 4096).expect("scan");
        assert_eq!(scanned.symlinks, set(&["f"]));

        let name = "n".repeat(MAX_LINE);
        let long = format!("diff --git a/{name} b/{name}\n");
        assert!(scan(long.as_bytes(), 4096).is_err());
    }

    #[test]
    fn malformed_headers_and_orphan_mode_lines_are_errors() {
        for patch in [
            &b"diff --git a/x b/y\n"[..],
            b"diff --git a/x\n",
            b"diff --git x x\n",
            b"diff --git \"a/x\" b/x\n",
            b"diff --git \"a/x\\q\" \"b/x\\q\"\n",
            b"new file mode 120000\n",
            b"index a..b 100644\n",
        ] {
            assert!(
                scan(patch, 3).is_err(),
                "{}",
                String::from_utf8_lossy(patch)
            );
        }
        assert_eq!(scan(b"", 1), Ok(PatchScan::default()));
    }

    #[test]
    fn header_path_reads_both_forms() {
        assert_eq!(header_path(b"a/x y b/x y"), Some(b"x y".to_vec()));
        assert_eq!(header_path(b"a/b/ b/b/"), Some(b"b/".to_vec()));
        assert_eq!(
            header_path(b"\"a/\\\"q\\\\\" \"b/\\\"q\\\\\""),
            Some(b"\"q\\".to_vec())
        );
        assert_eq!(header_path(b"a/x b/x "), None);
        assert_eq!(header_path(b"a/ b/"), None);
    }

    #[test]
    fn unquote_decodes_git_escapes() {
        assert_eq!(
            unquote(b"\"\\a\\b\\t\\n\\v\\f\\r\\\"\\\\\\377\" tail"),
            Some((b"\x07\x08\t\n\x0b\x0c\r\"\\\xff".to_vec(), 24))
        );
        for bad in [&b"x"[..], b"\"open", b"\"\\8\"", b"\"\\40\"", b"\"\\z\""] {
            assert_eq!(unquote(bad), None, "{}", String::from_utf8_lossy(bad));
        }
    }
}
