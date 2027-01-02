//! zed resumes only the transactions that it started on this computer.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::{Command, Output};

use zed_cli::transaction::STAGING_DIR;

const ID: &str = "7f0c0a52-5d0e-4a86-9d0b-0d7d3c1c9b11";

fn git(folder: &Path, arguments: &[&str]) {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(arguments)
        .current_dir(folder)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn zed(project: &Path, home: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zed"))
        .args(arguments)
        .current_dir(project)
        .env("HOME", home)
        .env("ZED_PKG_HOME", home.join("zed"))
        .env("ZED_PKG_REGISTRY", "http://127.0.0.1:9")
        .output()
        .unwrap()
}

/// Copy a project that has staged files and an old-style record in it.
fn check(relative: &str, existed: bool, prepare: impl Fn(&Path, &Path)) {
    let temp = copy_project(relative, existed, prepare);
    let clone = temp.path().join("clone");
    let outside = temp.path().join("outside");
    check_copy(&clone, &outside, temp.path());
}
fn copy_project(
    relative: &str,
    existed: bool,
    prepare: impl Fn(&Path, &Path),
) -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let outside = temp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "outside").unwrap();

    let origin = temp.path().join("origin");
    let staged = origin.join(STAGING_DIR).join(ID);
    fs::create_dir_all(staged.join("backups")).unwrap();
    fs::write(staged.join("backups/0000"), "staged").unwrap();
    fs::write(
        staged.join("transaction.json"),
        serde_json::json!({
            "id": ID,
            "state": "active",
            "entries": [{"relative": relative, "backup": "backups/0000", "existed": existed}],
        })
        .to_string(),
    )
    .unwrap();
    fs::write(origin.join("notes.txt"), "current").unwrap();
    prepare(&origin, &outside);
    git(&origin, &["init", "-q"]);
    git(&origin, &["add", "-Af"]);
    git(&origin, &["commit", "-qm", "project"]);
    git(temp.path(), &["clone", "-q", "origin", "clone"]);

    temp
}
fn check_copy(clone: &Path, outside: &Path, root: &Path) {
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    for arguments in [
        &["install"][..],
        &["install", "--frozen"][..],
        &["add", "acme/widget"][..],
        &["uninstall"][..],
    ] {
        let output = zed(clone, &home, arguments);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{arguments:?}");
        assert!(
            message.contains("did not put there"),
            "{arguments:?}: {message}"
        );
    }
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside");
    assert_eq!(fs::read(clone.join("notes.txt")).unwrap(), b"current");
    let description = fs::read(clone.join(".git/description")).unwrap_or_default();
    assert_ne!(description, b"staged");
    assert!(
        clone
            .join(STAGING_DIR)
            .join(ID)
            .join("backups/0000")
            .exists()
    );
}

#[test]
fn a_copy_with_a_linked_folder_is_left_alone() {
    for existed in [true, false] {
        check("link/file", existed, |origin, outside| {
            symlink(outside, origin.join("link")).unwrap();
        });
    }
}

#[test]
fn a_copy_with_a_git_path_is_left_alone() {
    check(".git/description", true, |_, _| {});
}

#[test]
fn a_copy_with_a_project_file_is_left_alone() {
    for existed in [true, false] {
        check("notes.txt", existed, |_, _| {});
    }
}
