//! `zed self-update --rollback` with real programs in one folder. The kept
//! older versions are scripts, so this needs no network.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _, symlink};
use std::path::Path;
use std::process::{Command, Output};

use sha2::{Digest, Sha256};

const NOW: &str = env!("CARGO_PKG_VERSION");

fn script(name: &str, version: &str) -> String {
    format!("#!/bin/sh\necho '{name} {version}'\n")
}

fn keep(folder: &Path, name: &str, version: &str) {
    let contents = script(name, version);
    let sha256 = format!("{:x}", Sha256::digest(&contents));
    let path = folder.join(format!(".previous-zed/{name}-{version}-{sha256}"));
    fs::write(&path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A folder with this zed and one kept older version of it.
fn installation() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    put(env!("CARGO_BIN_EXE_zed"), &folder.path().join("zed"));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(folder.path().join(".previous-zed"))
        .unwrap();
    keep(folder.path(), "zed", "0.0.1");
    folder
}

fn add_zed_binary(folder: &Path) {
    put(env!("CARGO_BIN_EXE_zed-binary"), &folder.join("zed-binary"));
}

/// A rollback replaces files and never changes them, so a hard link is enough
/// and saves copying large debug programs.
fn put(program: &str, destination: &Path) {
    if fs::hard_link(program, destination).is_err() {
        fs::copy(program, destination).unwrap();
    }
}

fn rollback(folder: &Path) -> Output {
    let output = Command::new(folder.join("zed"))
        .args(["self-update", "--rollback"])
        .env("HOME", folder)
        .current_dir(folder)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    output
}

fn version(program: &Path) -> String {
    let output = Command::new(program).arg("--version").output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

// One test, so that no other thread starts a program while one is written.
#[test]
fn rollback_covers_zed_binary() {
    // Both programs go back, and the replaced zed-binary is kept.
    let both = installation();
    let folder = both.path();
    add_zed_binary(folder);
    keep(folder, "zed-binary", "0.0.1");
    rollback(folder);
    assert_eq!(version(&folder.join("zed")), "zed 0.0.1");
    assert_eq!(version(&folder.join("zed-binary")), "zed-binary 0.0.1");
    let prefix = format!("zed-binary-{NOW}-");
    assert!(
        fs::read_dir(folder.join(".previous-zed"))
            .unwrap()
            .any(|entry| {
                let name = entry.unwrap().file_name();
                name.to_str().unwrap().starts_with(&prefix)
            })
    );

    // Without a matching copy, zed still goes back and says what is missing.
    let no_copy = installation();
    let folder = no_copy.path();
    add_zed_binary(folder);
    let output = rollback(folder);
    assert_eq!(version(&folder.join("zed")), "zed 0.0.1");
    assert_eq!(
        version(&folder.join("zed-binary")),
        format!("zed-binary {NOW}")
    );
    let warning = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(warning.contains("no copy of version 0.0.1"), "{warning}");

    // A link is left alone: it belongs to another installation.
    let linked = installation();
    let folder = linked.path();
    keep(folder, "zed-binary", "0.0.1");
    symlink(env!("CARGO_BIN_EXE_zed-binary"), folder.join("zed-binary")).unwrap();
    rollback(folder);
    assert!(folder.join("zed-binary").is_symlink());
}
