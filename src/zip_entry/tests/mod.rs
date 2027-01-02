//! An archive made on Windows, and entry names that leave the archive root.

use std::fs;
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;

use super::*;
use crate::native_artifact_store::add_native_artifact;
use crate::pack::sha256_file;
use crate::store::Store;

/// A ZIP with a program, a text file and, if asked, a link, that says it was
/// made on MS-DOS. This is what zed writes on Windows, whatever runs the test.
fn ms_dos_zip(link: Option<(&str, &str)>) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .unix_permissions(0o755);
    writer.start_file("pkg/bin/tool", options).unwrap();
    writer.write_all(b"program").unwrap();
    writer
        .start_file("pkg/notes.txt", options.unix_permissions(0o644))
        .unwrap();
    writer.write_all(b"notes").unwrap();
    if let Some((name, target)) = link {
        writer.add_symlink(name, target, options).unwrap();
    }
    say_ms_dos(writer.finish().unwrap().into_inner())
}

/// Change only the system each central header names, and keep its mode.
fn say_ms_dos(mut bytes: Vec<u8>) -> Vec<u8> {
    const CENTRAL_HEADER: &[u8] = b"PK\x01\x02";
    const MADE_BY_SYSTEM: usize = 5;
    let headers: Vec<usize> = bytes
        .windows(CENTRAL_HEADER.len())
        .enumerate()
        .filter(|(_, window)| *window == CENTRAL_HEADER)
        .map(|(offset, _)| offset)
        .collect();
    assert!(headers.len() >= 2, "expected a central header per entry");
    for header in headers {
        bytes[header + MADE_BY_SYSTEM] = 0;
    }
    bytes
}

/// Write an archive next to a new store, and give its path and its sha256.
fn archive_and_store(root: &Path, bytes: &[u8]) -> (PathBuf, String, Store) {
    let archive = root.join("package.zip");
    fs::write(&archive, bytes).unwrap();
    let (sha256, _) = sha256_file(&archive).unwrap();
    (archive, sha256, Store::new(&root.join("home")))
}

#[test]
fn an_ms_dos_entry_keeps_its_link_type_and_executable_bit() {
    let bytes = ms_dos_zip(Some(("pkg/link", "../outside")));
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();

    let link = archive.by_name("pkg/link").unwrap();
    assert!(is_symlink(&link));
    assert!(!is_file(&link));
    drop(link);

    let tool = archive.by_name("pkg/bin/tool").unwrap();
    assert!(is_file(&tool));
    assert_eq!(unix_mode(&tool).unwrap() & 0o777, 0o755);
    drop(tool);

    let notes = archive.by_name("pkg/notes.txt").unwrap();
    assert!(is_file(&notes));
    assert_eq!(unix_mode(&notes).unwrap() & 0o777, 0o644);
}

#[test]
fn the_store_keeps_executables_of_a_zip_made_on_windows() {
    let root = tempfile::tempdir().unwrap();
    let (archive, sha256, store) = archive_and_store(root.path(), &ms_dos_zip(None));
    let package = store.add_artifact(&archive, &sha256).unwrap();
    assert_eq!(fs::read(package.join("bin/tool")).unwrap(), b"program");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let executable = |path: &str| {
            let metadata = fs::metadata(package.join(path)).unwrap();
            metadata.permissions().mode() & 0o111 != 0
        };
        assert!(executable("bin/tool"));
        assert!(!executable("notes.txt"));
    }
}

#[test]
fn both_stores_refuse_a_link_in_a_zip_made_on_windows() {
    let root = tempfile::tempdir().unwrap();
    let bytes = ms_dos_zip(Some(("pkg/link", "../outside")));
    let (archive, sha256, store) = archive_and_store(root.path(), &bytes);

    let error = store.add_artifact(&archive, &sha256).unwrap_err();
    assert!(format!("{error:#}").contains("is a symlink"), "{error:#}");
    let error = add_native_artifact(&store, &archive, &sha256).unwrap_err();
    assert!(
        format!("{error:#}").contains("link or special filesystem entry"),
        "{error:#}"
    );
    assert!(!store.has(&sha256));
}

/// `enclosed_name` is the crate's, so this holds the crate to what zed relies
/// on. Before 9.0 it accepted the last three.
#[test]
fn the_crate_refuses_names_that_leave_the_archive_root() {
    for name in [
        "../outside",
        "pkg/../../outside",
        "pkg\\..\\..\\outside",
        "pkg/nul\0byte",
        "pkg/c:outside",
        "/c:../outside",
        "\\\\?\\pkg\\../../outside",
    ] {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"outside").unwrap();
        let mut archive = zip::ZipArchive::new(writer.finish().unwrap()).unwrap();
        let entry = archive.by_index(0).unwrap();
        assert_eq!(entry.enclosed_name(), None, "{name:?}");
    }
}
