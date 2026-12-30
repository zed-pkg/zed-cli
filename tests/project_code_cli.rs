//! `zed` asks before it runs a checked-out project's own code.
#![cfg(unix)]

use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

struct Project {
    root: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self {
            root: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
        };
        project.write(
            ".zpkg.toml",
            "[package]\norg = \"acme\"\nname = \"app\"\nversion = \"1.0.0\"\n\n\
             [package.repository]\nurl = \"https://github.com/acme/app\"\n",
        );
        project.write("src.txt", "source\n");
        project
    }

    fn write(&self, path: &str, contents: &str) {
        let path = self.root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn ran(&self, name: &str) -> bool {
        self.root.path().join(name).exists()
    }

    /// `answer` stands in for a terminal; without it there is none.
    fn zed(&self, args: &[&str], answer: Option<&str>, env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zed"));
        for (name, _) in std::env::vars() {
            if name.starts_with("ZED_") || name.starts_with("F2E_") {
                command.env_remove(name);
            }
        }
        let tty = if answer.is_some() { "true" } else { "false" };
        let mut child = command
            .current_dir(self.root.path())
            .args(args)
            .env("ZED_PKG_HOME", self.home.path().join("zed"))
            .env(
                "ZED_PKG_REGISTRY",
                file_url(&self.home.path().join("registry")),
            )
            .env("ZED_PKG_FORCE_CI", "false")
            .env("ZED_PKG_FORCE_STDIN_TTY", tty)
            .env("ZED_PKG_FORCE_STDERR_TTY", tty)
            .env("TERM", "xterm")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // A command that stops before asking closes its input early.
        let _ = child
            .stdin
            .take()
            .unwrap()
            .write_all(answer.unwrap_or_default().as_bytes());
        child.wait_with_output().unwrap()
    }
}

fn file_url(path: &Path) -> String {
    fs::create_dir_all(path).unwrap();
    format!("file://{}", path.display())
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn install_asks_once_and_again_when_a_hook_changes() {
    let project = Project::new();
    project.write(".zpkg/pre-install.sh", "touch hook-ran\n");

    let refused = project.zed(&["install"], None, &[]);
    assert!(!refused.status.success());
    let message = text(&refused);
    assert!(message.contains(".zpkg/pre-install.sh"), "{message}");
    assert!(message.contains("--allow-project-code"), "{message}");
    let declined = project.zed(&["install"], Some("n\n"), &[]);
    assert!(!declined.status.success());
    assert!(!project.ran("hook-ran"));
    assert!(!project.ran(".zpkg.lock"));

    let allowed = project.zed(&["install"], Some("y\n"), &[]);
    assert!(allowed.status.success(), "{}", text(&allowed));
    assert!(project.ran("hook-ran"));
    let remembered = project.zed(&["install"], None, &[]);
    assert!(remembered.status.success(), "{}", text(&remembered));

    project.write(".zpkg/pre-install.sh", "touch other-ran\n");
    let changed = project.zed(&["install"], None, &[]);
    assert!(!changed.status.success());
    assert!(
        text(&changed).contains("changed since"),
        "{}",
        text(&changed)
    );
    assert!(!project.ran("other-ran"));
}

#[test]
fn install_asks_before_the_conformance_checker_too() {
    let project = Project::new();
    project.write("contracts/schema.json", "{}\n");
    project.write("conformance/check.sh", "sh conformance/helper.sh\n");
    project.write("conformance/helper.sh", "touch checker-ran\n");

    let refused = project.zed(&["install"], None, &[]);
    assert!(!refused.status.success());
    assert!(text(&refused).contains("conformance/check.sh"));
    assert!(!project.ran("checker-ran"));
    // Skipping hooks does not skip the question about the checker.
    let skipped = project.zed(&["install"], None, &[("ZED_SKIP_LIFECYCLE", "1")]);
    assert!(!skipped.status.success());

    let allowed = project.zed(&["install"], Some("y\n"), &[]);
    assert!(allowed.status.success(), "{}", text(&allowed));
    assert!(project.ran("checker-ran"));
    project.write("conformance/helper.sh", "touch other-ran\n");
    assert!(!project.zed(&["install"], None, &[]).status.success());
    assert!(!project.ran("other-ran"));
}

#[test]
fn only_the_flag_answers_in_ci() {
    let project = Project::new();
    project.write(".zpkg/pre-install.sh", "touch hook-ran\n");
    let forbidden = project.zed(&["--allow-project-code=false", "install"], Some("y\n"), &[]);
    assert!(!forbidden.status.success());
    // Any tool may set CI, so it is not an answer.
    for ci in ["ZED_PKG_FORCE_CI", "CI", "JENKINS_URL"] {
        let refused = project.zed(&["install"], None, &[(ci, "true")]);
        assert!(!refused.status.success(), "{ci}");
        assert!(text(&refused).contains("ZED_PKG_ALLOW_PROJECT_CODE=true"));
    }
    assert!(!project.ran("hook-ran"));
    let ci = [("ZED_PKG_FORCE_CI", "true")];
    let flag = project.zed(&["--allow-project-code", "install"], None, &ci);
    assert!(flag.status.success(), "{}", text(&flag));
    assert!(project.ran("hook-ran"));
}

#[test]
fn a_project_without_its_own_code_is_never_asked_about() {
    let project = Project::new();
    let output = project.zed(&["install"], None, &[]);
    assert!(output.status.success(), "{}", text(&output));
}

#[test]
fn a_failing_pre_hook_stops_the_operation_and_a_post_hook_sees_its_phase() {
    let project = Project::new();
    project.write(".zed/pre-pack", "exit 17\n");
    project.write(
        ".zpkg/post-pack.sh",
        "printf '%s' \"$ZED_LIFECYCLE_PHASE\" > phase.txt\n",
    );
    let failed = project.zed(&["--allow-project-code", "pack"], None, &[]);
    assert!(!failed.status.success());
    assert!(text(&failed).contains("pre-pack hook .zed/pre-pack failed"));
    assert!(!project.ran("phase.txt"));

    project.write(".zed/pre-pack", "exit 0\n");
    let packed = project.zed(&["--allow-project-code", "pack"], None, &[]);
    assert!(packed.status.success(), "{}", text(&packed));
    let phase = fs::read_to_string(project.root.path().join("phase.txt")).unwrap();
    assert_eq!(phase, "post-pack");
}
