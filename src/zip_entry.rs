//! How zed reads the metadata of one ZIP entry.
//!
//! The `zip` crate changed what it reports between 8.x and 9.x. Every place
//! that decides whether to refuse an entry, or whether to make it executable,
//! asks here, so those decisions do not depend on the version of the crate.

use std::borrow::Cow;
use std::io::Read;

use zip::read::ZipFile;

const SYMLINK_BITS: u32 = 0o120000;

/// The Unix mode of an entry, whichever system its archive says it is from.
///
/// An archive made on Windows, by zed too, says it is from MS-DOS and still
/// carries the Unix mode in the upper half of its external attributes. Since
/// 9.0, `ZipFile::unix_mode` leaves that half out for such an entry, which
/// hides both a link and the executable bit.
pub(crate) fn unix_mode<R: Read + ?Sized>(entry: &ZipFile<'_, R>) -> Option<u32> {
    match entry.external_attributes() >> 16 {
        0 => entry.unix_mode(),
        stored => Some(stored),
    }
}

/// Whether an entry is a symbolic link, by the mode [`unix_mode`] finds.
pub(crate) fn is_symlink<R: Read + ?Sized>(entry: &ZipFile<'_, R>) -> bool {
    unix_mode(entry).is_some_and(|mode| mode & SYMLINK_BITS == SYMLINK_BITS)
}

/// Whether an entry is neither a directory nor a symbolic link.
pub(crate) fn is_file<R: Read + ?Sized>(entry: &ZipFile<'_, R>) -> bool {
    !entry.is_dir() && !is_symlink(entry)
}

/// The name of an entry for a message. Never use it as a path.
pub(crate) fn display_name<'a, R: Read + ?Sized>(entry: &'a ZipFile<'_, R>) -> Cow<'a, str> {
    String::from_utf8_lossy(entry.name_raw())
}

#[cfg(test)]
mod tests;
