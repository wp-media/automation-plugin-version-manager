//! Puts a license's file into a plugin zip.
//!
//! The new zip is made in memory: every other entry is copied as stored,
//! without decompressing it, and the license's file goes in last. Only then
//! is it written, to a private temporary file beside the target, which a
//! rename puts in place. So there is a complete zip under the final name or
//! none, the key is never in a file others can read, and an error removes
//! the temporary file. No error text holds the file's content.

use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, System, ZipArchive, ZipWriter};

use super::LicenseFile;
use super::names::{TEMP_PREFIX, TEMP_SUFFIX};
use crate::build::fs::{create_private, naming};
use crate::error::{Error, Result};

#[cfg(test)]
mod tests;

/// The mode of the license's file inside the zip, as of any plugin file.
const ENTRY_MODE: u32 = 0o644;

/// Write a copy of a plugin zip with a license's file in its root folder,
/// in place of the one it has. Blocking, and deliberately not async: the
/// delivery of a build must not wait.
///
/// # Arguments
///
/// * `source` - The zip, already accepted by
///   [`PluginPackage::inspect`](apvm_sites::PluginPackage::inspect): one
///   root folder, no name twice, no damaged entry
/// * `root` - Its root folder, e.g. `wp-rocket`
/// * `file` - The license's file
/// * `target` - The new zip, in an existing folder. A file or symbolic link
///   there is replaced (never what the link points to); on Unix the new
///   file is its owner's only (`0600`)
///
/// # Returns
///
/// The new zip's size in bytes.
///
/// # Errors
///
/// [`Error::Build`], naming `target` and neither `source` nor the temporary
/// file. Nothing new is left, and what was at `target` is unchanged.
pub(crate) fn embed(source: &Path, root: &str, file: &LicenseFile, target: &Path) -> Result<u64> {
    let failed =
        |what: &str, error: &io::Error| Error::Build(naming(what, target, error).to_string());
    let entry = format!("{root}/{}", file.name);
    let zip = File::open(source)
        .and_then(|zip| with_entry(BufReader::new(zip), &entry, file.content.as_bytes()))
        .map_err(|error| failed("Failed to make the licensed zip", &error))?;
    write_private(target, &zip)
        .map_err(|error| failed("Failed to write the licensed zip", &error))?;
    Ok(zip.len() as u64)
}

/// The zip `source` with the file `name` holding `content`, as its last
/// entry. The same input always gives the same bytes.
///
/// In memory, because a [`ZipWriter`] dropped after an error still finishes
/// its zip, and prints to stderr when it cannot (a full disk). The caller's
/// inspection has already held the whole zip in memory and bounds its size.
///
/// # Arguments
///
/// * `source` - The zip
/// * `name` - The entry's full name; one that exists is replaced and gives
///   the new one its time
/// * `content` - The entry's content
///
/// # Errors
///
/// The zip crate's error, or `InvalidData` when `name` is a folder with
/// entries in the zip: unpacked, the file would not fit beside it.
fn with_entry(source: impl Read + Seek, name: &str, content: &[u8]) -> io::Result<Vec<u8>> {
    let mut source = ZipArchive::new(source)?;
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.set_raw_comment(source.comment().into())?;
    let mut time = None;
    for index in 0..source.len() {
        let entry = source.by_index_raw(index)?;
        match entry.name_raw().strip_prefix(name.as_bytes()) {
            Some([]) => time = entry.last_modified(),
            Some([b'/', ..]) => {
                let taken = format!("'{name}' is a folder in the built zip");
                return Err(io::Error::new(io::ErrorKind::InvalidData, taken));
            }
            _ => zip.raw_copy_file(entry)?,
        }
    }
    zip.start_file(name, entry_options(time))?;
    zip.write_all(content)?;
    Ok(zip.finish()?.into_inner())
}

/// How the license's file is stored: deflated, with [`ENTRY_MODE`].
///
/// # Arguments
///
/// * `time` - The replaced entry's time; `None` (there is none, or it is no
///   date) gives the zip crate's default
fn entry_options(time: Option<DateTime>) -> SimpleFileOptions {
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        // Not the platform's: DOS, the default on Windows, has no modes.
        .system(System::Unix)
        .unix_permissions(ENTRY_MODE);
    match time {
        Some(time) => options.last_modified_time(time),
        None => options,
    }
}

/// Put `bytes` at `target` through a private temporary file beside it. Not
/// synced to disk, as no delivered zip is: a lost one is built again.
///
/// # Errors
///
/// The system's error, not naming the temporary file, which is removed.
fn write_private(target: &Path, bytes: &[u8]) -> io::Result<()> {
    // A bare file name has the parent "", which stands for the current folder.
    let dir = target.parent().unwrap_or(Path::new(""));
    // Not `tempfile_in`: its errors name the temporary file, as do those of
    // writing to the `NamedTempFile` instead of the file in it.
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .suffix(TEMP_SUFFIX)
        .make_in(dir, create_private)?;
    temp.as_file_mut().write_all(bytes)?;
    temp.persist(target).map_err(|refused| refused.error)?;
    Ok(())
}
