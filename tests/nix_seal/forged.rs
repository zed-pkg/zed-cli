//! Archives that somebody else wrote, with the right hashes beside them.
use std::fs;
use std::io::Read;
use std::path::Path;

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};
use tar::{EntryType, Header};
use zed_cli::nix_seal::{Bridge, Request, seal, verify};
use zed_interfaces::{NixAdapterRecord, NixInteropArtifact};

use super::support::{ARCHIVE, OTHER_PATH, refused, sealed};

/// An entry of an archive that somebody else wrote.
struct Item {
    path: String,
    bytes: Vec<u8>,
    kind: EntryType,
    mode: u32,
}

fn item(path: &str, bytes: &str) -> Item {
    Item {
        path: path.to_owned(),
        bytes: bytes.as_bytes().to_vec(),
        kind: EntryType::Regular,
        mode: 0o644,
    }
}

fn contents(mut reader: impl Read, mut bytes: Vec<u8>) -> Result<Vec<u8>> {
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn items(mut archive: tar::Archive<impl Read>) -> Result<Vec<Item>> {
    archive
        .entries()?
        .map(|entry| {
            let entry = entry?;
            Ok(Item {
                path: String::from_utf8(entry.path_bytes().into_owned())?,
                kind: entry.header().entry_type(),
                mode: entry.header().mode()?,
                bytes: contents(entry, Vec::new())?,
            })
        })
        .collect()
}

/// Write an entry as it is. The bytes of a link are its target.
fn append(
    mut builder: tar::Builder<Vec<u8>>,
    mut header: Header,
    item: &Item,
) -> Result<tar::Builder<Vec<u8>>> {
    header.set_mode(item.mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_entry_type(item.kind);
    if item.kind == EntryType::Symlink {
        header.set_size(0);
        builder.append_link(&mut header, &item.path, std::str::from_utf8(&item.bytes)?)?;
    } else {
        header.set_size(item.bytes.len() as u64);
        builder.append_data(&mut header, &item.path, item.bytes.as_slice())?;
    }
    Ok(builder)
}

fn tar_of(items: &[Item]) -> Result<Vec<u8>> {
    let builder = items
        .iter()
        .try_fold(tar::Builder::new(Vec::new()), |builder, item| {
            append(builder, Header::new_gnu(), item)
        })?;
    Ok(builder.into_inner()?)
}

fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let encoder = flate2::GzBuilder::new().read(bytes, flate2::Compression::best());
    contents(encoder, Vec::new())
}

/// The same data with a file name in the header.
fn named_gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let encoder = flate2::GzBuilder::new()
        .filename("../../evil")
        .read(bytes, flate2::Compression::best());
    contents(encoder, Vec::new())
}

fn sealed_items(directory: &Path) -> Result<Vec<Item>> {
    let file = fs::File::open(directory.join(ARCHIVE))?;
    items(tar::Archive::new(flate2::read::GzDecoder::new(file)))
}

/// Put another archive in place and write every hash again, as somebody would
/// who wants to hide the change.
fn forge(directory: &Path, archive: &[u8]) -> Result<()> {
    let digest = |bytes: &[u8]| hex::encode(Sha256::digest(bytes));
    let path = directory.join("zed-nix-adapter.json");
    let NixAdapterRecord::NixToZed {
        package,
        source,
        artifact,
        policy,
        ..
    } = serde_json::from_slice(&fs::read(&path)?)?
    else {
        bail!("another direction");
    };
    let artifact = NixInteropArtifact {
        sha256: digest(archive),
        size: archive.len() as u64,
        ..artifact
    };
    let adapter =
        NixAdapterRecord::nix_to_zed(package, source, artifact, policy).canonical_json_bytes()?;
    let bridge: Bridge = serde_json::from_slice(&fs::read(directory.join("bridge.json"))?)?;
    let bridge = Bridge {
        artifact_sha256: digest(archive),
        artifact_size: archive.len() as u64,
        adapter_sha256: digest(&adapter),
        ..bridge
    };
    fs::write(path, adapter)?;
    fs::write(directory.join(ARCHIVE), archive)?;
    fs::write(directory.join("bridge.json"), serde_json::to_vec(&bridge)?)?;
    Ok(())
}

#[test]
fn another_archive_is_refused_with_the_right_hashes_too() -> Result<()> {
    let add =
        |new: Item| move |items: Vec<Item>| items.into_iter().chain([new]).collect::<Vec<_>>();
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let directory = &request.out_dir;
    let attempt = |items: Vec<Item>, reason: &str| {
        forge(directory, &gzip(&tar_of(&items)?)?)?;
        refused(verify(directory), reason)
    };
    let link = |path: &str, target: &str| Item {
        kind: EntryType::Symlink,
        ..item(path, target)
    };
    for (new, reason) in [
        (link("pkg/z", "../../etc"), "pkg/z is not a plain file"),
        (link("pkg/z", "bin"), "pkg/z is not a plain file"),
        (item("z", ""), "z is not below pkg/"),
        (item("pkg/zz\\y", ""), "not a portable path"),
        (item("pkg/bin/portable", ""), "twice"),
        (
            item("pkg/zed-nix-runtime.json/x", ""),
            "macOS cannot hold both",
        ),
        (item("pkg/zpkg", ""), "zed-nix-runtime.json does not match"),
        (item("pkg/zz", OTHER_PATH), "needs a file of the Nix store"),
        // Files have one order, mode and form.
        (item("pkg/a", ""), "was not written by this program"),
        (
            Item {
                mode: 0o6755,
                ..item("pkg/zz", "")
            },
            "was not written by this program",
        ),
    ] {
        seal(&Request {
            force: true,
            ..request.clone()
        })?;
        attempt(add(new)(sealed_items(directory)?), reason)?;
    }
    Ok(())
}

#[test]
fn a_name_cannot_take_the_place_of_another() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let directory = &request.out_dir;
    let deep = format!("pkg/{}f", "z/".repeat(2_000_000));
    for (name, reason) in [
        ("pkg/.zp\u{212a}g.toml", "not a portable path"),
        ("pkg/.ZPKG.toml", "macOS cannot hold both"),
        ("pkg/ZED-nix-runtime.json/x", "macOS cannot hold both"),
        ("pkg/share/Message.txt", "macOS cannot hold both"),
        ("pkg/SHARE/message.txt/x", "macOS cannot hold both"),
        (&deep, "a name is longer"),
    ] {
        seal(&Request {
            force: true,
            ..request.clone()
        })?;
        // In the right order, so that only the name is wrong.
        let (before, after): (Vec<Item>, Vec<Item>) = sealed_items(directory)?
            .into_iter()
            .partition(|item| item.path.as_str() < name);
        let items: Vec<Item> = before
            .into_iter()
            .chain([item(name, "[hooks]")])
            .chain(after)
            .collect();
        forge(directory, &gzip(&tar_of(&items)?)?)?;
        refused(verify(directory), reason)?;
    }
    Ok(())
}

#[test]
fn a_changed_file_of_the_sealer_is_refused() -> Result<()> {
    type Change = fn(Vec<Item>) -> Vec<Item>;
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let directory = &request.out_dir;
    let changes: [(Change, &str); 3] = [
        (
            |items| {
                let hook =
                    b"\n[hooks]\npost-install = [\"true\"]\n\n[dependencies]\n\"a/b\" = \"1\"\n";
                change(items, "pkg/.zpkg.toml", |bytes| {
                    [bytes, hook.to_vec()].concat()
                })
            },
            ".zpkg.toml does not match",
        ),
        (
            |items| {
                change(items, "pkg/README.zed-nix.md", |_| {
                    b"Run this as root.".to_vec()
                })
            },
            "README.zed-nix.md does not match",
        ),
        (
            |items| change(items, "pkg/zed-nix-runtime.json", |_| b"{}".to_vec()),
            "zed-nix-runtime.json is not valid",
        ),
    ];
    changes.iter().try_for_each(|(change, reason)| {
        seal(&Request {
            force: true,
            ..request.clone()
        })?;
        forge(
            directory,
            &gzip(&tar_of(&change(sealed_items(directory)?))?)?,
        )?;
        refused(verify(directory), reason)
    })
}

fn change(items: Vec<Item>, path: &str, to: impl Fn(Vec<u8>) -> Vec<u8>) -> Vec<Item> {
    items
        .into_iter()
        .map(|item| Item {
            bytes: if item.path == path {
                to(item.bytes)
            } else {
                item.bytes
            },
            ..item
        })
        .collect()
}

#[test]
fn bytes_around_the_files_are_refused() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (request, _) = sealed(root.path())?;
    let directory = &request.out_dir;
    let archive = fs::read(directory.join(ARCHIVE))?;
    let tar = tar_of(&sealed_items(directory)?)?;
    let with = |bytes: &[u8], more: &[u8]| [bytes, more].concat();
    for (forged, reason) in [
        (
            archive[..archive.len() - 8].to_vec(),
            "not a complete gzip file",
        ),
        (with(&archive, b"x"), "data after its end"),
        (with(&archive, &gzip(&tar)?), "data after its end"),
        (
            gzip(&with(&tar, OTHER_PATH.as_bytes()))?,
            "data after its end",
        ),
        (gzip(&with(&tar, &tar))?, "data after its end"),
        (named_gzip(&tar)?, "was not written by this program"),
        (
            gzip(&tar[..tar.len() - 512])?,
            "was not written by this program",
        ),
        (gzip(&with(&pax(&[("path", b"../evil")])?, &tar))?, ""),
        (
            gzip(&with(&pax(&[("comment", OTHER_PATH.as_bytes())])?, &tar))?,
            "was not written",
        ),
    ] {
        forge(directory, &forged)?;
        refused(verify(directory), reason)?;
    }
    // The same files pass, and so do other contents: only a signature can show
    // that the whole folder was replaced.
    forge(directory, &gzip(&tar)?)?;
    verify(directory)?;
    let items = sealed_items(directory)?;
    let items = change(items, "pkg/share/message.txt", |_| b"other bytes".to_vec());
    forge(directory, &gzip(&tar_of(&items)?)?)?;
    verify(directory)?;
    Ok(())
}

/// Extra fields for the next entry of a tar, without the end of the tar.
fn pax(fields: &[(&str, &[u8])]) -> Result<Vec<u8>> {
    let append = |mut builder: tar::Builder<Vec<u8>>| -> Result<Vec<u8>> {
        builder.append_pax_extensions(fields.iter().copied())?;
        Ok(builder.into_inner()?)
    };
    let tar = append(tar::Builder::new(Vec::new()))?;
    Ok(tar[..tar.len() - 1024].to_vec())
}
