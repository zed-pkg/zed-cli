//! The `tar.gz` of a package: the same files always give the same bytes.
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use flate2::read::MultiGzDecoder;
use flate2::{Compression, GzBuilder};
use tar::{Archive, Builder, EntryType, Header};

use super::tree::{Entry, Tree, check_contents};

/// A file that the sealer adds.
pub(super) type Extra<'a> = (&'a str, &'a [u8]);

/// An entry of an archive, with its bytes if they were asked for.
pub(super) struct Member {
    pub(super) path: String,
    pub(super) entry: Entry,
    pub(super) bytes: Vec<u8>,
}

/// Write the files below `root`, and refuse one that names a store path.
pub(super) fn write<W: Write>(root: &Path, tree: &Tree, extras: &[Extra], out: W) -> Result<W> {
    let gzip = GzBuilder::new().mtime(0).write(out, Compression::best());
    let builder =
        tree.iter()
            .try_fold(Builder::new(gzip), |builder, (path, entry)| match entry {
                Entry::Dir => append(
                    builder,
                    &format!("{path}/"),
                    EntryType::Directory,
                    0o755,
                    &[],
                ),
                Entry::Link(target) => append_link(builder, path, target),
                Entry::File { executable } => {
                    let bytes =
                        fs::read(root.join(path)).with_context(|| format!("read {path}"))?;
                    check_contents(path, &bytes)?;
                    let mode = if *executable { 0o755 } else { 0o644 };
                    append(builder, path, EntryType::Regular, mode, &bytes)
                }
            })?;
    let builder = extras.iter().try_fold(builder, |builder, (path, bytes)| {
        append(builder, path, EntryType::Regular, 0o644, bytes)
    })?;
    Ok(builder.into_inner()?.finish()?)
}

/// A header without the time, the user or the system of this build.
fn header(mut header: Header, kind: EntryType, mode: u32) -> Result<Header> {
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_username("root")?;
    header.set_groupname("root")?;
    header.set_mtime(0);
    header.set_size(0);
    Ok(header)
}

fn append<W: Write>(
    mut builder: Builder<W>,
    path: &str,
    kind: EntryType,
    mode: u32,
    bytes: &[u8],
) -> Result<Builder<W>> {
    let sized = |mut header: Header| {
        header.set_size(bytes.len() as u64);
        header
    };
    builder.append_data(
        &mut sized(header(Header::new_gnu(), kind, mode)?),
        path,
        bytes,
    )?;
    Ok(builder)
}

fn append_link<W: Write>(mut builder: Builder<W>, path: &str, target: &str) -> Result<Builder<W>> {
    builder.append_link(
        &mut header(Header::new_gnu(), EntryType::Symlink, 0o777)?,
        path,
        target,
    )?;
    Ok(builder)
}

/// Every entry, with the bytes of the files named in `keep`.
pub(super) fn read(archive: &[u8], keep: &[&str]) -> Result<Vec<Member>> {
    members(Archive::new(MultiGzDecoder::new(archive)), keep)
}

fn members<R: Read>(mut archive: Archive<R>, keep: &[&str]) -> Result<Vec<Member>> {
    archive
        .entries()?
        .map(|item| {
            let item = item?;
            let path = String::from_utf8(item.path_bytes().into_owned())?
                .trim_end_matches('/')
                .to_owned();
            let kind = item.header().entry_type();
            if kind.is_dir() {
                return Ok(Member {
                    path,
                    entry: Entry::Dir,
                    bytes: Vec::new(),
                });
            }
            if kind.is_symlink() {
                let target = item.link_name_bytes().context("a link has no target")?;
                let entry = Entry::Link(String::from_utf8(target.into_owned())?);
                return Ok(Member {
                    path,
                    entry,
                    bytes: Vec::new(),
                });
            }
            ensure!(kind.is_file(), "{path} is not a file, a folder or a link");
            let executable = item.header().mode()? & 0o111 != 0;
            let bytes = contents(item, Vec::new())?;
            check_contents(&path, &bytes)?;
            let bytes = if keep.contains(&path.as_str()) {
                bytes
            } else {
                Vec::new()
            };
            Ok(Member {
                path,
                entry: Entry::File { executable },
                bytes,
            })
        })
        .collect()
}

fn contents(mut file: impl Read, mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The entries by path. An archive may hold each path once.
pub(super) fn tree(members: &[Member]) -> Result<Tree> {
    members.iter().try_fold(Tree::new(), |mut tree, member| {
        if tree
            .insert(member.path.clone(), member.entry.clone())
            .is_some()
        {
            bail!("the archive has two entries for {}", member.path);
        }
        Ok(tree)
    })
}
