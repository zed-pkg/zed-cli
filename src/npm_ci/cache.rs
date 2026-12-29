//! Project-local cache. Hold directory handles throughout acquisition, including
//! publication, so redirecting a parent symlink cannot redirect an open or write.
#[cfg(unix)]
use super::bounded;
use anyhow::Result;
#[cfg(unix)]
use anyhow::{Context, ensure};
#[cfg(unix)]
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{AtFlags, CWD, Mode, OFlags, linkat, mkdirat, openat, unlinkat},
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
const MAX_BYTES: u64 = 8 << 20;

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
    let mut file = File::from(openat(dir, tmp.as_str(), flags, Mode::RUSR | Mode::WUSR)?);
    let result = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        match linkat(dir, tmp.as_str(), dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::EXIST) => Ok(()),
            Err(error) => Err(error.into()),
        }
    })();
    unlinkat(dir, tmp.as_str(), AtFlags::empty())?;
    result
}

#[cfg(unix)]
pub(super) fn acquire(
    url: &str,
    digest: &[u8],
    client: &reqwest::blocking::Client,
) -> Result<Vec<u8>> {
    ensure!(digest.len() == 64, "invalid digest");
    let offline = std::env::var_os("ZED_NPM_OFFLINE").is_some();
    let project = directory(CWD, ".zed", offline)?;
    let dir = directory(project, "npm", offline)?;
    let name = format!("{}.tgz", hex::encode(digest));
    if let Some(data) = read_verified(&dir, &name, digest)? {
        return Ok(data);
    }
    ensure!(!offline, "offline cache miss");
    let response = client.get(url).send()?;
    ensure!(
        response.status().as_u16() == 200,
        "registry download failed"
    );
    let data = bounded(response, MAX_BYTES)?;
    ensure!(
        Sha512::digest(&data)[..] == digest[..],
        "integrity mismatch"
    );
    publish(&dir, &name, &data)?;
    read_verified(&dir, &name, digest)?.context("published npm cache entry disappeared")
}

#[cfg(not(unix))]
pub(super) fn acquire(_: &str, _: &[u8], _: &reqwest::blocking::Client) -> Result<Vec<u8>> {
    anyhow::bail!("npm cache currently requires Unix")
}
