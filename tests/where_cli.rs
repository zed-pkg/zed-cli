//! `zed where` as a program: its output, and several of them at once.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const PROJECTS: usize = 30;

fn zed(home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zed"));
    command
        .args(args)
        .env("ZED_PKG_HOME", home)
        .env_remove("ZED_PKG_WHERE_JSON")
        .env_remove("ZED_PKG_INTERACTIVE")
        .env_remove("ZED_PKG_LOCAL_REGISTRY_FILE");
    command
}

/// A zed home that knows about projects which all use `acme/widget`.
fn computer(root: &Path) -> std::path::PathBuf {
    let home = root.join("home");
    fs::create_dir(&home).unwrap();
    let hash = "a".repeat(64);
    let mut projects = serde_json::Map::new();
    for index in 0..PROJECTS {
        let project = root.join(format!("project-{index:02}"));
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join(".zpkg.lock"),
            format!(
                "version = 1\n\n[[package]]\norg = \"acme\"\nname = \"widget\"\n\
                 version = \"1.{index}.0\"\nsha256 = \"{hash}\"\nsize = 1\nformat = \"tar.gz\"\n\
                 vcs_tag = \"v1.{index}.0\"\nvcs_commit = \"artifact-sha256:{hash}\"\n\
                 source = \"file:///dev/null\"\n"
            ),
        )
        .unwrap();
        projects.insert(project.to_str().unwrap().to_owned(), serde_json::json!([]));
    }
    fs::write(
        home.join("refs.json"),
        serde_json::json!({ "projects": projects }).to_string(),
    )
    .unwrap();
    home
}

fn uses(output: &std::process::Output) -> usize {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(answer["schema"], "zed.where.v1");
    answer["uses"].as_array().unwrap().len()
}

#[test]
fn several_at_once_all_give_the_whole_answer() {
    let root = tempfile::tempdir().unwrap();
    let home = computer(root.path());
    // First without an index, then with one that is damaged.
    for damaged in [false, true] {
        if damaged {
            fs::write(home.join("index.sqlite3"), "not a database".repeat(100)).unwrap();
        }
        let running: Vec<_> = (0..8)
            .map(|_| {
                zed(&home, &["where", "acme/widget", "--json"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in running {
            assert_eq!(uses(&child.wait_with_output().unwrap()), PROJECTS);
        }
    }
    let after = zed(&home, &["where", "acme/widget", "--json"]).output();
    assert_eq!(uses(&after.unwrap()), PROJECTS);
}

#[test]
fn people_get_a_version_and_a_folder_per_line() {
    let root = tempfile::tempdir().unwrap();
    let home = computer(root.path());
    let output = zed(&home, &["where", "acme/widget@=1.7.0"])
        .output()
        .unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success());
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.starts_with("1.7.0  "), "{text}");
    assert!(text.trim_end().ends_with("project-07"), "{text}");

    let none = zed(&home, &["where", "acme/missing"]).output().unwrap();
    assert!(none.status.success());
    assert_eq!(
        String::from_utf8(none.stdout).unwrap().trim_end(),
        "no project zed knows on this computer uses acme/missing"
    );
}
