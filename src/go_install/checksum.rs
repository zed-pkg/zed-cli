//! `go.sum` entries and the `h1:` hash that Go uses for modules.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Seek};

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::MIB;
use super::files::bounded;
use super::version::Pin;

const MAX_MEMBERS: usize = 4096;
const MAX_UNPACKED: u64 = 64 * MIB;
const REGULAR_FILE: u32 = 0o100_000;
const FILE_TYPE: u32 = 0o170_000;

/// Hashes by module path and version. The hash of a `go.mod` has the version
/// with `/go.mod` after it.
pub(super) type Sums = BTreeMap<(String, String), String>;

pub(super) fn parse_sums(raw: &[u8]) -> Result<Sums> {
    std::str::from_utf8(raw)
        .context("invalid go.sum")?
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|row| !row.is_empty())
        .try_fold(Sums::new(), |mut sums, row| {
            let [path, version, hash] = row[..] else {
                anyhow::bail!("invalid go.sum");
            };
            ensure!(is_h1(hash), "invalid go.sum");
            ensure!(
                sums.insert((path.to_owned(), version.to_owned()), hash.to_owned())
                    .is_none(),
                "duplicate sum"
            );
            Ok(sums)
        })
}

fn is_h1(hash: &str) -> bool {
    hash.strip_prefix("h1:")
        .and_then(|encoded| encoded.strip_suffix('='))
        .is_some_and(|digits| {
            digits.len() == 43
                && digits
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        })
}

pub(super) fn archive_sum<'a>(sums: &'a Sums, path: &str, pin: &Pin) -> Option<&'a String> {
    sums.get(&(path.to_owned(), pin.to_string()))
}

pub(super) fn manifest_sum<'a>(sums: &'a Sums, path: &str, pin: &Pin) -> Option<&'a String> {
    sums.get(&(path.to_owned(), format!("{pin}/go.mod")))
}

/// A direct requirement needs both of its hashes.
pub(super) fn ensure_pinned(sums: &Sums, requirements: &BTreeMap<String, Pin>) -> Result<()> {
    ensure!(
        requirements.iter().all(|(path, pin)| {
            archive_sum(sums, path, pin).is_some() && manifest_sum(sums, path, pin).is_some()
        }),
        "missing pinned sum"
    );
    Ok(())
}

pub(super) fn h1<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let digest = files
        .into_iter()
        .fold(Sha256::new(), |digest, (name, data)| {
            digest.chain_update(format!("{:x}  {name}\n", Sha256::digest(data)))
        })
        .finalize();
    format!("h1:{}", STANDARD.encode(digest))
}

pub(super) fn verify_manifest(path: &str, pin: &Pin, manifest: &[u8], sums: &Sums) -> Result<()> {
    let expected = manifest_sum(sums, path, pin).context("missing transitive go.mod pin")?;
    ensure!(
        h1([("go.mod", manifest)]) == *expected,
        "go.mod checksum mismatch"
    );
    Ok(())
}

/// Check the archive of a module whose manifest was verified already.
pub(super) fn verify_archive(
    path: &str,
    pin: &Pin,
    manifest: &[u8],
    archive: &[u8],
    sums: &Sums,
) -> Result<()> {
    let expected = archive_sum(sums, path, pin).context("missing selected archive pin")?;
    let prefix = format!("{path}@{pin}/");
    let members = read_members(
        &mut ZipArchive::new(Cursor::new(archive)).context("not a zip file")?,
        &prefix,
        declared_members(archive),
    )?;
    let files = members
        .iter()
        .map(|(name, data)| (name.as_str(), data.as_slice()));
    ensure!(h1(files) == *expected, "module checksum mismatch");
    ensure!(
        members
            .get(&format!("{prefix}go.mod"))
            .is_some_and(|data| data == manifest),
        "archive go.mod differs"
    );
    Ok(())
}

/// The number of members in the record at the end of the archive. The library
/// merges members with equal names, which this shows.
fn declared_members(archive: &[u8]) -> Option<usize> {
    let end = archive
        .windows(4)
        .rposition(|bytes| bytes == b"PK\x05\x06")?;
    match archive.get(end + 10..end + 12)? {
        [low, high] => Some(usize::from(u16::from_le_bytes([*low, *high]))),
        [..] => None,
    }
}

#[derive(Default)]
struct Members {
    files: BTreeMap<String, Vec<u8>>,
    lowercase: BTreeSet<String>,
    size: u64,
}

fn read_members<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    prefix: &str,
    declared: Option<usize>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let count = archive.len();
    ensure!((1..=MAX_MEMBERS).contains(&count), "zip limits");
    ensure!(
        declared == Some(count),
        "duplicate or nonregular zip member"
    );
    (0..count)
        .try_fold(Members::default(), |mut members, index| {
            let file = archive.by_index(index)?;
            let name = file.name().to_owned();
            members.size = members.size.saturating_add(file.size());
            ensure!(members.size <= MAX_UNPACKED, "zip limits");
            ensure!(
                name.strip_prefix(prefix)
                    .is_some_and(|path| path.split('/').all(is_safe_part)),
                "invalid zip path"
            );
            ensure!(
                members.lowercase.insert(name.to_lowercase())
                    && file
                        .unix_mode()
                        .is_none_or(|mode| matches!(mode & FILE_TYPE, 0 | REGULAR_FILE)),
                "duplicate or nonregular zip member"
            );
            let size = file.size();
            members.files.insert(name, bounded(file, size)?);
            Ok(members)
        })
        .map(|members| members.files)
}

fn is_safe_part(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && !part
            .chars()
            .any(|character| character.is_ascii_control() || matches!(character, '\\' | ':'))
}
