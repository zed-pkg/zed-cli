//! `zed develop` asks before it uses tools and settings a project brought, and
//! zed keeps its own files inside the project.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Project {
    temp: tempfile::TempDir,
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        fs::create_dir(&root).unwrap();
        fs::create_dir(temp.path().join("outside")).unwrap();
        let project = Self { temp, root };
        project.write("package.json", "{}");
        project
    }

    fn write(&self, name: &str, contents: &str) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn tool(&self, name: &str, says: &str) {
        self.write(name, &format!("#!/bin/sh\necho {says}\n"));
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(self.root.join(name), mode).unwrap();
    }

    fn outside(&self) -> PathBuf {
        self.temp.path().join("outside")
    }

    fn commit(&self) {
        for arguments in [
            &["init", "-q"][..],
            &["add", "-Af"][..],
            &["commit", "-qm", "project"][..],
        ] {
            let status = Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
                .args(["-c", "commit.gpgsign=false"])
                .args(arguments)
                .current_dir(&self.root)
                .status()
                .unwrap();
            assert!(status.success());
        }
    }

    fn zed(&self, arguments: &[&str]) -> Output {
        let home = self.temp.path().join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_zed"));
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            if name.starts_with("ZED_") {
                command.env_remove(name);
            }
        }
        command
            .args(arguments)
            .current_dir(&self.root)
            .env("HOME", &home)
            .env("ZED_PKG_HOME", home.join("zed"))
            .env("ZED_PKG_REGISTRY", "http://127.0.0.1:9")
            .output()
            .unwrap()
    }

    fn develop(&self, extra: &[&str]) -> Output {
        let mut arguments = vec!["develop", "--nix", "never", "--mise", "never"];
        arguments.extend(["--shell", "/bin/sh", "-c", "mytool"]);
        arguments.extend(extra);
        self.zed(&arguments)
    }

    fn assert_refused(&self, reason: &str) {
        let output = self.develop(&[]);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{message}");
        assert!(message.contains(reason), "{message}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("ran"));
    }

    fn assert_runs(&self, extra: &[&str]) {
        let output = self.develop(extra);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).lines().last(),
            Some("ran"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().next().is_none()
}

#[test]
fn tracked_tools_need_an_answer() {
    for name in [".zed/dev/bin/mytool", "node_modules/.bin/mytool"] {
        let project = Project::new();
        project.tool(name, "ran");
        project.commit();
        project.assert_refused("This project brings tools or settings");
        project.assert_runs(&["--allow-project-code"]);
        // Allowing it once with the flag isn't an answer for the next time.
        project.assert_refused(name);
    }
}

#[test]
fn a_folder_without_git_needs_an_answer_only_for_what_was_there() {
    let project = Project::new();
    project.tool(".zed/dev/bin/mytool", "ran");
    project.assert_refused("This folder already has tools or settings");

    let project = Project::new();
    assert!(!project.develop(&[]).status.success(), "no such tool yet");
    project.tool(".zed/dev/bin/mytool", "ran");
    project.assert_runs(&[]);
}

#[test]
fn tools_made_in_a_checkout_need_no_answer() {
    let project = Project::new();
    project.commit();
    project.tool("node_modules/.bin/mytool", "ran");
    project.tool(".zed/dev/cargo/home/bin/other", "ran");
    project.assert_runs(&[]);
}

#[test]
fn a_linked_state_folder_is_refused_by_every_command() {
    let project = Project::new();
    symlink(project.outside(), project.root.join(".zed")).unwrap();
    for arguments in [
        &["install"][..],
        &["develop", "--allow-project-code", "--print-env"][..],
        &["add", "acme/widget"][..],
        &["pack"][..],
        &["task", "list"][..],
    ] {
        let output = project.zed(arguments);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("is a link"), "{arguments:?}: {message}");
        assert!(is_empty(&project.outside()), "{arguments:?}");
    }
}

#[test]
fn develop_writes_nothing_through_links() {
    let settings = "[build]\nrustc-wrapper = \"other\"\n";
    for link in [".zed/dev", ".zed/dev/cargo/home", ".zed/dev/go"] {
        let project = Project::new();
        fs::write(project.outside().join("config.toml"), "mine").unwrap();
        project.write(".zed/cargo-paths.toml", settings);
        let place = project.root.join(link);
        fs::create_dir_all(place.parent().unwrap()).unwrap();
        symlink(project.outside(), place).unwrap();
        let output = project.zed(&["develop", "--allow-project-code", "--print-env"]);
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(message.contains("is a link"), "{link}: {message}");
        assert_eq!(
            fs::read(project.outside().join("config.toml")).unwrap(),
            b"mine"
        );
        assert_eq!(fs::read_dir(project.outside()).unwrap().count(), 1);
    }
}

#[test]
fn only_package_paths_reach_the_cargo_settings() {
    let project = Project::new();
    project.write(
        ".zed/cargo-paths.toml",
        "paths = [\"a\"]\n[build]\nrustc-wrapper = \"other\"\n[target.x]\nrunner = \"other\"\n",
    );
    let output = project.zed(&["develop", "--allow-project-code", "--print-env"]);
    assert!(output.status.success());
    let settings = project.root.join(".zed/dev/cargo/home/config.toml");
    let settings = fs::read_to_string(settings).unwrap();
    assert!(settings.contains("paths"), "{settings}");
    assert!(!settings.contains("other"), "{settings}");
}

#[test]
fn an_installed_package_index_is_not_written_through_a_link() {
    let project = Project::new();
    let target = project.outside().join("file");
    fs::write(&target, "mine").unwrap();
    project.write(
        ".zpkg.toml",
        "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n\n\
         [package.repository]\nurl = \"https://example.invalid/acme/app\"\n",
    );
    fs::create_dir(project.root.join(".zed")).unwrap();
    symlink(&target, project.root.join(".zed/paths.json")).unwrap();
    let output = project.zed(&["install"]);
    assert_eq!(fs::read(&target).unwrap(), b"mine");
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("is a link"), "{message}");
}
