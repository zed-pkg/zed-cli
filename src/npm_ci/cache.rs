//! Project-local by default, opt-in private per-user cache. Hold directory handles throughout acquisition, including
//! publication, so redirecting a parent symlink cannot redirect an open or write.
use super::plan::Source;
#[cfg(unix)]
use super::{bounded, registry};
use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, ensure};
#[cfg(unix)]
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{AtFlags, CWD, Mode, OFlags, fstat, linkat, mkdirat, openat, unlinkat},
    io::Errno,
};
#[cfg(unix)]
use sha2::{Digest, Sha512};
#[cfg(unix)]
use std::{
    fs::File,
    hash::{BuildHasher, RandomState},
    io::Write,
};

#[cfg(unix)]
const MAX_BYTES: u64 = 512 << 20;

#[cfg(unix)]
fn directory(parent: impl AsFd, name: &str, offline: bool) -> Result<OwnedFd> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let open = || openat(&parent, name, flags, Mode::empty());
    match open() {
        Err(Errno::NOENT) => {
            ensure!(!offline, "offline cache miss");
            match mkdirat(&parent, name, Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => (),
                Err(error) => return Err(error.into()),
            }
            Ok(open()?)
        }
        result => Ok(result.context("unsafe cache directory")?),
    }
}

#[cfg(unix)]
fn private_directory(dir: &OwnedFd) -> Result<()> {
    let metadata = fstat(dir)?;
    ensure!(
        metadata.st_uid == rustix::process::geteuid().as_raw()
            && metadata.st_mode & 0o7777 == 0o700,
        "shared npm cache requires an owner-only directory (mode 0700)"
    );
    Ok(())
}

#[cfg(unix)]
fn cache_dir(offline: bool) -> Result<OwnedFd> {
    use std::path::{Component, Path};

    let Some(value) = std::env::var_os("ZED_NATIVE_CACHE") else {
        let dir = directory(directory(CWD, ".zed", offline)?, "npm", offline)?;
        ignore_in_git(&dir)?;
        return Ok(dir);
    };
    // Never create the caller's base or follow any symlink along the walk.
    // Keep using the opened directory even if a pathname gets renamed.
    let path = Path::new(&value);
    ensure!(
        path.is_absolute() && path.file_name().is_some(),
        "ZED_NATIVE_CACHE requires an absolute, non-root directory"
    );
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let root = openat(CWD, "/", flags, Mode::empty())?;
    let root = path
        .components()
        .skip(1)
        .try_fold(root, |root, component| {
            let Component::Normal(name) = component else {
                anyhow::bail!("invalid ZED_NATIVE_CACHE path");
            };
            openat(&root, name, flags, Mode::empty())
                .context("missing or unsafe ZED_NATIVE_CACHE directory")
        })?;
    private_directory(&root)?;
    let npm = directory(root, "npm", offline)?;
    private_directory(&npm)?;
    Ok(npm)
}

/// Keep the archives in a project out of its Git repository.
#[cfg(unix)]
fn ignore_in_git(dir: &OwnedFd) -> Result<()> {
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    match openat(dir, ".gitignore", flags, Mode::RUSR | Mode::WUSR) {
        Ok(file) => Ok(File::from(file).write_all(b"*\n")?),
        // Also when a read-only cache is used offline.
        Err(_) => Ok(()),
    }
}

#[cfg(unix)]
fn read_verified(dir: &OwnedFd, name: &str, digest: &[u8]) -> Result<Option<Vec<u8>>> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = match openat(dir, name, flags, Mode::empty()) {
        Err(Errno::NOENT) => return Ok(None),
        result => File::from(result.context("unsafe cache file")?),
    };
    ensure!(file.metadata()?.is_file(), "invalid cache entry");
    let data = bounded(file, MAX_BYTES)?;
    ensure!(
        Sha512::digest(&data)[..] == digest[..],
        "integrity mismatch"
    );
    Ok(Some(data))
}

#[cfg(unix)]
fn publish(dir: &OwnedFd, name: &str, data: &[u8]) -> Result<()> {
    // Never replace another writer's entry. The caller validates whichever
    // complete file won, including when the competing file is corrupt.
    let tmp = format!(".pending-{:016x}", RandomState::new().hash_one(name));
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC;
    let file = File::from(openat(dir, tmp.as_str(), flags, Mode::RUSR | Mode::WUSR)?);
    let result = (|| -> Result<()> {
        (&file).write_all(data)?;
        file.sync_all()?;
        match linkat(dir, tmp.as_str(), dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::EXIST) => Ok(()),
            Err(error) => Err(error.into()),
        }
    })();
    unlinkat(dir, tmp.as_str(), AtFlags::empty())?;
    result
}

/// The bytes of a locked archive, from the cache or from the registry.
#[cfg(unix)]
pub(super) fn acquire(source: &Source, client: &reqwest::blocking::Client) -> Result<Vec<u8>> {
    let digest = source.digest.as_slice();
    ensure!(digest.len() == 64, "invalid digest");
    let offline = std::env::var_os("ZED_NPM_OFFLINE").is_some();
    let dir = cache_dir(offline)?;
    let name = format!("{}.tgz", hex::encode(digest));
    if let Some(data) = read_verified(&dir, &name, digest)? {
        return Ok(data);
    }
    ensure!(!offline, "offline cache miss");
    let data = registry::get(client, &source.url, "*/*", MAX_BYTES)?
        .context("the registry does not have this version")?;
    ensure!(
        Sha512::digest(&data)[..] == digest[..],
        "integrity mismatch"
    );
    publish(&dir, &name, &data)?;
    Ok(data)
}

#[cfg(not(unix))]
pub(super) fn acquire(_: &Source, _: &reqwest::blocking::Client) -> Result<Vec<u8>> {
    anyhow::bail!("npm cache currently requires Unix")
}
