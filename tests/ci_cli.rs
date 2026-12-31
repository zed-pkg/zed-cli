//! `zed ci` as a program, against a registry in a folder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use zed_cli::pack::pack;
use zed_interfaces::lockfile::{LockedPackage, Lockfile};
use zed_interfaces::manifest::Manifest;
use zed_interfaces::registry::VersionMetadata;

const APP: &str = r#"[package]
org = "acme"
name = "app"
version = "1.0.0"

[package.repository]
url = "https://example.invalid/acme/app"

[dependencies]
"acme/widget" = "^1.0.0"
"#;

struct Build {
    root: tempfile::TempDir,
}

impl Build {
    /// A registry holding `acme/widget` 1.0.0, and a project that locks it.
    fn new() -> Self {
        let build = Self {
            root: tempfile::tempdir().unwrap(),
        };
        let widget = build.path("widget");
        let versions = build.path("registry/packages/acme/widget/versions");
        let artifacts = build.path("registry/artifacts");
        for folder in [&widget, &versions, &artifacts, &build.path("app")] {
            fs::create_dir_all(folder).unwrap();
        }
        let text = "[package]\norg = \"acme\"\nname = \"widget\"\nversion = \"1.0.0\"\n\n\
                    [package.repository]\nurl = \"https://example.invalid/acme/widget\"\n";
        fs::write(widget.join(".zpkg.toml"), text).unwrap();
        fs::write(widget.join("payload.txt"), "payload\n").unwrap();
        let manifest = Manifest::parse(text).unwrap();
        let packed = pack(&widget, &manifest, Some(&build.path("packed"))).unwrap();
        let artifact = artifacts.join(format!("{}.tar.gz", packed.sha256));
        fs::copy(&packed.path, &artifact).unwrap();
        let version = VersionMetadata {
            org: "acme".into(),
            project: None,
            name: "widget".into(),
            version: "1.0.0".into(),
            sha256: packed.sha256,
            size: packed.size,
            format: packed.format,
            vcs_tag: "v1.0.0".into(),
            vcs_commit: Some("0123456789abcdef0123456789abcdef01234567".into()),
            download_url: file_url(&artifact),
            published_at: "1970-01-01T00:00:00Z".into(),
            yanked: false,
            mirrors: Vec::new(),
            signatures: Vec::new(),
            registry_received_at: None,
        };
        fs::write(
            versions.join("1.0.0.json"),
            serde_json::to_string(&version).unwrap(),
        )
        .unwrap();
        let mut lock = Lockfile::default();
        lock.upsert(LockedPackage {
            org: version.org,
            project: version.project,
            name: version.name,
            version: version.version,
            sha256: version.sha256,
            size: version.size,
            format: version.format,
            vcs_tag: version.vcs_tag,
            vcs_commit: version.vcs_commit,
            source: file_url(&build.path("registry")),
            mirrors: Vec::new(),
            signed_by: None,
            signing_key: None,
            unverified: false,
        });
        fs::write(build.path("app/.zpkg.toml"), APP).unwrap();
        fs::write(build.path("app/.zpkg.lock"), lock.to_toml_string().unwrap()).unwrap();
        build
    }

    fn path(&self, path: &str) -> PathBuf {
        self.root.path().join(path)
    }

    fn zed(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zed"));
        for (name, _) in std::env::vars() {
            if name.starts_with("ZED_") || name.starts_with("F2E_") {
                command.env_remove(name);
            }
        }
        command
            .args(args)
            .current_dir(self.path("app"))
            .env("ZED_PKG_HOME", self.path("home"))
            .env("ZED_PKG_REGISTRY", file_url(&self.path("registry")))
            .output()
            .unwrap()
    }
}

fn file_url(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Find `payload.txt` below a folder, following links.
fn payload(folder: &Path) -> Option<PathBuf> {
    fs::read_dir(folder).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        if path.is_dir() {
            payload(&path)
        } else {
            path.ends_with("payload.txt").then_some(path)
        }
    })
}

#[test]
fn a_locked_project_is_installed_as_copies_and_its_files_stay_the_same() {
    let build = Build::new();
    let lock = fs::read(build.path("app/.zpkg.lock")).unwrap();
    let output = build.zed(&["ci"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(fs::read(build.path("app/.zpkg.lock")).unwrap(), lock);
    assert_eq!(
        fs::read_to_string(build.path("app/.zpkg.toml")).unwrap(),
        APP
    );
    // The project still works after the store is gone, as in the next stage
    // of a container build.
    fs::remove_dir_all(build.path("home")).unwrap();
    let installed = payload(&build.path("app")).expect("the package was installed");
    assert_eq!(fs::read_to_string(installed).unwrap(), "payload\n");
}

#[test]
fn a_missing_lockfile_stops_before_anything_is_installed() {
    let build = Build::new();
    fs::remove_file(build.path("app/.zpkg.lock")).unwrap();
    let output = build.zed(&["ci"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("commit both files"),
        "{}",
        stderr(&output)
    );
    assert!(!build.path("app/.zpkg.lock").exists());
    assert!(payload(&build.path("app")).is_none());
}

#[test]
fn the_files_are_checked_before_an_unfinished_install_is_touched() {
    let build = Build::new();
    fs::remove_file(build.path("app/.zpkg.lock")).unwrap();
    let staging = build.path("app").join(zed_cli::transaction::STAGING_DIR);
    let unfinished = staging.join("unfinished");
    fs::create_dir_all(&unfinished).unwrap();
    let output = build.zed(&["ci"]);
    assert!(!output.status.success());
    let message = stderr(&output);
    assert!(message.contains("commit both files"), "{message}");
    assert!(unfinished.is_dir());
}

#[test]
fn a_manifest_the_lockfile_does_not_satisfy_is_refused() {
    let build = Build::new();
    fs::write(
        build.path("app/.zpkg.toml"),
        APP.replace("^1.0.0", "^2.0.0"),
    )
    .unwrap();
    let output = build.zed(&["ci"]);
    assert!(!output.status.success());
    assert!(payload(&build.path("app")).is_none());
}

#[test]
fn a_package_that_differs_from_the_lockfile_is_refused() {
    let build = Build::new();
    let artifact = fs::read_dir(build.path("registry/artifacts"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(artifact, "something else").unwrap();
    let output = build.zed(&["ci"]);
    assert!(!output.status.success());
    assert!(payload(&build.path("app")).is_none());
}
