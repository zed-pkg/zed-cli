//! Reading without following links and without reading too much.

use std::fs::File;
use std::io::Read;
use std::os::fd::AsFd;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use rustix::fs::{Mode, OFlags, openat};
use rustix::io::Errno;

/// The contents of a regular file in `directory`, or `None` if it is missing.
pub(super) fn read(directory: impl AsFd, name: &str, limit: u64) -> Result<Option<Vec<u8>>> {
    // Not waiting, in case it is a pipe.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let file = match openat(directory, name, flags, Mode::empty()) {
        Ok(descriptor) => File::from(descriptor),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("opening {name}")),
    };
    ensure!(file.metadata()?.is_file(), "regular file required: {name}");
    bounded(file, limit)
        .with_context(|| format!("reading {name}"))
        .map(Some)
}

pub(super) fn open_directory(parent: impl AsFd, name: impl AsRef<Path>) -> Result<File> {
    let name = name.as_ref();
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(parent, name, flags, Mode::empty())
        .map(File::from)
        .with_context(|| format!("opening the folder {}", name.display()))
}

pub(super) fn bounded(input: impl Read, limit: u64) -> Result<Vec<u8>> {
    let data = read_all(input.take(limit + 1), Vec::new())?;
    ensure!(data.len() as u64 <= limit, "input too large");
    Ok(data)
}

fn read_all(mut input: impl Read, mut data: Vec<u8>) -> std::io::Result<Vec<u8>> {
    input.read_to_end(&mut data)?;
    Ok(data)
}
