//! The `tar.gz` of a package: the same files always give the same bytes, and
//! only those bytes are accepted for them.
use std::io::{Error, Read, Write};

use anyhow::{Context, Result, bail, ensure};
use flate2::bufread::GzDecoder;
use flate2::{Compression, GzBuilder};
use tar::{Archive, Builder, Entry, EntryType, Header};
use zed_interfaces::paths::ARCHIVE_ROOT;

use super::files::{File, Files};

pub(super) fn pack(files: &Files) -> Result<Vec<u8>> {
    let gzip = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::best());
    Ok(write(files, gzip)?.finish()?)
}

/// How every gzip file of this program begins: no name, no comment, no time.
const GZIP_START: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 2, 255];

/// The tar inside a gzip file, which has to end where the gzip data ends.
pub(super) fn unpack(gzip: &[u8], limit: u64) -> Result<Vec<u8>> {
    ensure!(
        gzip.starts_with(&GZIP_START),
        "the archive was not written by this program"
    );
    let (tar, rest) = decode(GzDecoder::new(gzip), limit, Vec::new())
        .context("the archive is not a complete gzip file")?;
    ensure!(
        tar.len() as u64 <= limit,
        "the archive unpacks to more than {limit} bytes"
    );
    ensure!(rest.is_empty(), "the archive has data after its end");
    Ok(tar)
}

fn decode(mut gzip: GzDecoder<&[u8]>, limit: u64, mut tar: Vec<u8>) -> Result<(Vec<u8>, &[u8])> {
    gzip.by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut tar)?;
    Ok((tar, gzip.into_inner()))
}

/// The files of a tar, if writing them gives exactly this tar again. So it has
/// nothing that another program could read in another way.
pub(super) fn read(tar: &[u8]) -> Result<Files<'_>> {
    let files = entries(tar, Archive::new(tar))?;
    let rest = write(&files, Expected(tar))
        .context("the archive was not written by this program or was changed")?;
    ensure!(rest.0.is_empty(), "the archive has data after its end");
    Ok(files)
}

fn entries<'a>(tar: &'a [u8], mut archive: Archive<&[u8]>) -> Result<Files<'a>> {
    archive
        .entries()?
        .try_fold(Files::new(), |mut files, item| {
            let (path, file) = entry(tar, &item?)?;
            if files.insert(path.clone(), file).is_some() {
                bail!("the archive has {path} twice");
            }
            Ok(files)
        })
}

fn entry<'a, R: Read>(tar: &'a [u8], item: &Entry<'_, R>) -> Result<(String, File<'a>)> {
    let path = String::from_utf8(item.path_bytes().into_owned())?;
    let kind = item.header().entry_type();
    ensure!(
        kind == EntryType::Regular,
        "{path} is not a plain file: {kind:?}"
    );
    let path = path
        .strip_prefix(ARCHIVE_ROOT)
        .and_then(|path| path.strip_prefix('/'))
        .with_context(|| format!("{path} is not below {ARCHIVE_ROOT}/"))?
        .to_owned();
    let start = usize::try_from(item.raw_file_position())?;
    let bytes = start
        .checked_add(usize::try_from(item.size())?)
        .and_then(|end| tar.get(start..end))
        .with_context(|| format!("{path} is not complete"))?;
    let file = File {
        executable: item.header().mode()? & 0o111 != 0,
        bytes: bytes.into(),
    };
    Ok((path, file))
}

fn write<W: Write>(files: &Files, out: W) -> Result<W> {
    let builder = files
        .iter()
        .try_fold(Builder::new(out), |builder, (path, file)| {
            append(builder, Header::new_gnu(), path, file)
        })?;
    Ok(builder.into_inner()?)
}

/// Add a file without the time, the user or the system of this build.
fn append<W: Write>(
    mut builder: Builder<W>,
    mut header: Header,
    path: &str,
    file: &File,
) -> Result<Builder<W>> {
    header.set_entry_type(EntryType::Regular);
    header.set_mode(if file.executable { 0o755 } else { 0o644 });
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(file.bytes.len() as u64);
    builder.append_data(
        &mut header,
        format!("{ARCHIVE_ROOT}/{path}"),
        file.bytes.as_ref(),
    )?;
    Ok(builder)
}

/// Takes only the bytes that it expects.
struct Expected<'a>(&'a [u8]);

impl Write for Expected<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .strip_prefix(bytes)
            .ok_or_else(|| Error::other("the bytes differ"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
