//! Files and folders that only the current user can change.

use std::fs;
use std::io::Read as _;
use std::path::Path;

use anyhow::{Context, Result, ensure};

/// Create the directory, or accept an existing one that is safe to use. An
/// unsafe one is refused before anything about it is changed.
pub(crate) fn create_private_directory(directory: &Path) -> Result<()> {
    if is_private_directory(directory)? {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(directory)
        .with_context(|| format!("creating {}", directory.display()))
}

/// `false` if there is nothing at this path, an error if it can't be trusted.
pub(crate) fn is_private_directory(directory: &Path) -> Result<bool> {
    // Not following a link: it would let somebody else choose the directory.
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", directory.display()));
        }
    };
    ensure!(
        metadata.is_dir(),
        "{} is not a folder; refusing to use it",
        directory.display()
    );
    ensure_private(directory, &metadata)?;
    Ok(true)
}

/// Only the current user may own or write what a rollback runs.
#[cfg(unix)]
fn ensure_private(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    ensure_private_to(path, metadata, rustix::process::geteuid().as_raw())
}

#[cfg(unix)]
pub(crate) fn ensure_private_to(path: &Path, metadata: &fs::Metadata, user: u32) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        metadata.uid() == user,
        "{} belongs to another user; refusing to use it",
        path.display()
    );
    ensure!(
        metadata.mode() & 0o022 == 0,
        "{} can be changed by other users; refusing to use it",
        path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn ensure_private(_path: &Path, _metadata: &fs::Metadata) -> Result<()> {
    Ok(())
}

/// Read a copy through one handle, so the file that was checked is the file
/// that is read.
pub(crate) fn read_private(path: &Path) -> Result<Vec<u8>> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        // Not waiting either, in case it is a pipe.
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed());
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "{} is not a plain file; refusing to install it",
        path.display()
    );
    ensure_private(path, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(bytes)
}
