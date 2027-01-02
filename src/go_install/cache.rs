//! Downloads that passed verification, by the hash of their address.
//!
//! A project has its own `.zed-go-cache`. `ZED_NATIVE_CACHE` names a folder
//! that several projects share. Entries are checked again each time they are
//! used, so the cache is not trusted.

use std::ffi::OsStr;
use std::fs::File;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
use std::path::{Component, Path};

use anyhow::{Context, Result, ensure};
use rustix::fs::{AtFlags, Mode, OFlags, linkat, mkdirat, openat, renameat, unlinkat};
use rustix::io::Errno;

use super::files;

const LOCAL: &str = ".zed-go-cache";
const SHARED: &str = "go";

/// Holds the open folder, so replacing a path later can't redirect a write.
pub(super) struct Cache {
    directory: File,
    shared: bool,
}

impl Cache {
    pub(super) fn open(root: &Path, shared: Option<&OsStr>, offline: bool) -> Result<Self> {
        match shared {
            None => Ok(Self {
                directory: open_local(&root.join(LOCAL), offline)?,
                shared: false,
            }),
            Some(path) => Ok(Self {
                directory: open_shared(Path::new(path), offline)?,
                shared: true,
            }),
        }
    }

    /// A shared cache also saves downloads while online. A local one is for
    /// working offline, and is refreshed otherwise.
    pub(super) fn is_shared(&self) -> bool {
        self.shared
    }

    pub(super) fn read(&self, key: &str, limit: u64) -> Result<Option<Vec<u8>>> {
        files::read(&self.directory, key, limit)
    }

    pub(super) fn publish(&self, key: &str, data: &[u8]) -> Result<()> {
        let pending = format!(".pending-{}", uuid::Uuid::new_v4().simple());
        let written = self
            .write_new(&pending, data)
            .and_then(|()| self.name_entry(&pending, key, data));
        match unlinkat(&self.directory, &pending, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => written,
            Err(error) => written.and(Err(error.into())),
        }
        .with_context(|| format!("writing the cache entry {key}"))
    }

    fn write_new(&self, name: &str, data: &[u8]) -> Result<()> {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
        let mode = Mode::RUSR | Mode::WUSR;
        let mut file = File::from(openat(&self.directory, name, flags, mode)?);
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    }

    /// In a shared cache the first writer wins, and a second one has to agree.
    fn name_entry(&self, pending: &str, key: &str, data: &[u8]) -> Result<()> {
        if !self.shared {
            renameat(&self.directory, pending, &self.directory, key)?;
            return Ok(());
        }
        match linkat(
            &self.directory,
            pending,
            &self.directory,
            key,
            AtFlags::empty(),
        ) {
            Ok(()) => Ok(()),
            Err(Errno::EXIST) => {
                let existing = self.read(key, data.len() as u64)?;
                ensure!(
                    existing.as_deref() == Some(data),
                    "cache publication conflict"
                );
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn open_local(path: &Path, offline: bool) -> Result<File> {
    if !offline {
        match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(error).with_context(|| format!("creating {}", path.display()));
            }
            Ok(()) | Err(_) => {}
        }
    }
    files::open_directory(rustix::fs::CWD, path).context("missing or invalid cache")
}

/// Walk down from `/` one folder at a time. A link on the way is refused, also
/// where the folder it leads to would be private.
fn open_shared(path: &Path, offline: bool) -> Result<File> {
    const INVALID: &str = "ZED_NATIVE_CACHE requires an absolute non-root directory";
    ensure!(path.is_absolute() && path.parent().is_some(), INVALID);
    let parent = path
        .components()
        .try_fold(File::open("/")?, |directory, component| match component {
            Component::RootDir => Ok(directory),
            Component::Normal(name) => files::open_directory(&directory, name),
            Component::Prefix(_) | Component::CurDir | Component::ParentDir => {
                anyhow::bail!(INVALID)
            }
        })?;
    ensure_private(&parent)?;
    if !offline {
        match mkdirat(&parent, SHARED, Mode::RWXU) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error).context("creating the shared cache"),
        }
    }
    let directory = files::open_directory(&parent, SHARED)?;
    ensure_private(&directory)?;
    Ok(directory)
}

fn ensure_private(directory: &File) -> Result<()> {
    let metadata = directory.metadata()?;
    ensure!(
        metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "shared cache must be owned by the current user and private"
    );
    Ok(())
}
