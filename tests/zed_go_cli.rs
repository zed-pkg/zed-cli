//! `zed-go` with modules made up here. They are put into the cache under the
//! address they would be downloaded from, so nothing uses the network.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Write as _};
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use base64::Engine as _;
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;

const LIB: &str = "example.com/Lib";
const TOOL: &str = "example.com/tool";
const PSEUDO: &str = "v0.0.0-20240229010203-abcdef012345";

fn h1(files: &BTreeMap<String, Vec<u8>>) -> String {
    let lines = files
        .iter()
        .map(|(name, data)| format!("{:x}  {name}\n", Sha256::digest(data)))
        .collect::<String>();
    let digest = Sha256::digest(lines);
    format!(
        "h1:{}",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

struct Module {
    path: &'static str,
    pin: &'static str,
    manifest: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl Module {
    fn new(path: &'static str, pin: &'static str, requires: &str, source: &str) -> Self {
        let manifest = format!("module {path}\n\ngo 1.18\n{requires}");
        let files = [("go.mod", manifest.as_str()), ("main.go", source)]
            .into_iter()
            .map(|(name, data)| (format!("{path}@{pin}/{name}"), data.as_bytes().to_vec()))
            .collect();
        Self {
            path,
            pin,
            manifest,
            files,
        }
    }

    fn sums(&self) -> String {
        let manifest = BTreeMap::from([("go.mod".to_owned(), self.manifest.clone().into_bytes())]);
        format!(
            "{path} {pin} {}\n{path} {pin}/go.mod {}\n",
            h1(&self.files),
            h1(&manifest),
            path = self.path,
            pin = self.pin,
        )
    }

    fn archive(&self) -> Vec<u8> {
        zip_of(
            self.files
                .iter()
                .map(|(name, data)| (name.as_str(), data.as_slice(), 0o644)),
        )
    }

    fn entry(&self, cache: &Path, extension: &str) -> PathBuf {
        let escaped = self.path.replace('L', "!l");
        let url = format!(
            "https://proxy.golang.org/{escaped}/@v/{}{extension}",
            self.pin
        );
        cache.join(format!("{:x}", Sha256::digest(url)))
    }

    fn store(&self, cache: &Path) {
        fs::write(self.entry(cache, ".mod"), &self.manifest).unwrap();
        fs::write(self.entry(cache, ".zip"), self.archive()).unwrap();
    }
}

fn zip_of<'a>(files: impl Iterator<Item = (&'a str, &'a [u8], u32)>) -> Vec<u8> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data, mode) in files {
        archive
            .start_file(name, SimpleFileOptions::default().unix_permissions(mode))
            .unwrap();
        archive.write_all(data).unwrap();
    }
    archive.finish().unwrap().into_inner()
}

fn library() -> Module {
    Module::new(
        LIB,
        PSEUDO,
        "",
        "package lib\n\nfunc Answer() int { return 42 }\n",
    )
}

fn tool() -> Module {
    Module::new(
        TOOL,
        "v1.2.0",
        &format!("require {LIB} {PSEUDO}\n"),
        "package main\n\nimport (\n\t\"fmt\"\n\n\tlib \"example.com/Lib\"\n)\n\nfunc main() { fmt.Println(lib.Answer()) }\n",
    )
}

/// A project that requires the tool, which requires the library.
struct Project(tempfile::TempDir);

impl Project {
    fn new() -> Self {
        let project = Self(tempfile::tempdir().unwrap());
        fs::create_dir(project.cache()).unwrap();
        project.write(
            "go.mod",
            &format!("module example.com/app\n\ngo 1.18\n\nrequire {TOOL} v1.2.0\n"),
        );
        project.write("go.sum", &format!("{}{}", tool().sums(), library().sums()));
        tool().store(&project.cache());
        library().store(&project.cache());
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn cache(&self) -> PathBuf {
        self.path(".zed-go-cache")
    }

    fn write(&self, name: &str, contents: &str) {
        fs::write(self.path(name), contents).unwrap();
    }

    fn change(&self, name: &str, from: &str, to: &str) {
        let before = fs::read_to_string(self.path(name)).unwrap();
        assert!(before.contains(from), "{name} has no {from}");
        self.write(name, &before.replacen(from, to, 1));
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zed-go"));
        command
            .args(args)
            .current_dir(self.0.path())
            .env_remove("ZED_NATIVE_CACHE");
        command
    }

    fn offline(&self) -> Output {
        self.command(&["--offline"]).output().unwrap()
    }

    fn refuses(&self, expected: &str) {
        let output = self.offline();
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{expected}: {error}");
        assert!(
            error.starts_with("zed-go: ") && error.contains(expected),
            "{expected}: {error}"
        );
    }
}

fn verified(output: &Output) -> &str {
    assert!(output.status.success(), "{output:?}");
    std::str::from_utf8(&output.stdout).unwrap()
}

fn all_verified() -> String {
    format!("verified {LIB}@{PSEUDO}\nverified {TOOL}@v1.2.0\n")
}

#[test]
fn a_project_is_verified_and_stays_as_it_is() {
    let project = Project::new();
    let read = || ["go.mod", "go.sum"].map(|name| fs::read(project.path(name)).unwrap());
    let before = read();
    assert_eq!(verified(&project.offline()), all_verified());
    assert_eq!(read(), before);
    assert!(!project.path("zed-go-bin").exists());
}

#[test]
fn wrong_or_missing_hashes_are_refused() {
    let tool_sums = tool().sums();
    let library_sums = library().sums();
    let hash = |sums: &str, line: usize| {
        sums.lines()
            .nth(line)
            .unwrap()
            .split(' ')
            .next_back()
            .unwrap()[..12]
            .to_owned()
    };
    for (sums, line, expected) in [
        (&tool_sums, 0, "module checksum mismatch"),
        (&tool_sums, 1, "go.mod checksum mismatch"),
        (&library_sums, 0, "module checksum mismatch"),
        (&library_sums, 1, "go.mod checksum mismatch"),
    ] {
        let project = Project::new();
        let start = hash(sums, line);
        let other = if start.ends_with('A') { "B" } else { "A" };
        project.change("go.sum", &start, &format!("{}{other}", &start[..11]));
        project.refuses(expected);
    }
    for (sums, line, expected) in [
        (&tool_sums, 0, "missing pinned sum"),
        (&tool_sums, 1, "missing pinned sum"),
        (&library_sums, 0, "missing selected archive pin"),
        (&library_sums, 1, "missing transitive go.mod pin"),
    ] {
        let project = Project::new();
        let removed = format!("{}\n", sums.lines().nth(line).unwrap());
        project.change("go.sum", &removed, "");
        project.refuses(expected);
    }
    let project = Project::new();
    let first = format!("{}\n", tool_sums.lines().next().unwrap());
    project.change("go.sum", &first, &first.repeat(2));
    project.refuses("duplicate sum");
}

#[test]
fn changed_cache_entries_are_refused() {
    let project = Project::new();
    let entry = library().entry(&project.cache(), ".zip");
    let good = fs::read(&entry).unwrap();
    fs::write(&entry, "tamper").unwrap();
    project.refuses("not a zip file");
    fs::remove_file(&entry).unwrap();
    project.refuses("offline cache miss");
    let elsewhere = project.path("elsewhere");
    fs::write(&elsewhere, good).unwrap();
    symlink(&elsewhere, &entry).unwrap();
    project.refuses("opening");
}

/// The hash in `go.sum` is right here, so only the other rules can refuse.
#[test]
fn unsafe_archives_are_refused() {
    let prefix = format!("{TOOL}@v1.2.0/");
    let manifest = tool().manifest;
    for (name, mode, expected) in [
        ("../outside", 0o644, "invalid zip path"),
        ("a//b", 0o644, "invalid zip path"),
        ("a\\b", 0o644, "invalid zip path"),
        ("c:b", 0o644, "invalid zip path"),
        ("GO.MOD", 0o644, "duplicate or nonregular"),
        ("link", 0o120_777, "duplicate or nonregular"),
    ] {
        let project = Project::new();
        let extra = format!("{prefix}{name}");
        let go_mod = format!("{prefix}go.mod");
        let archive = if mode > 0o777 {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            writer
                .start_file(&go_mod, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(manifest.as_bytes()).unwrap();
            writer
                .add_symlink(&extra, "target", SimpleFileOptions::default())
                .unwrap();
            writer.finish().unwrap().into_inner()
        } else {
            zip_of(
                [
                    (go_mod.as_str(), manifest.as_bytes(), 0o644),
                    (extra.as_str(), b"target".as_slice(), mode),
                ]
                .into_iter(),
            )
        };
        let files = BTreeMap::from([
            (go_mod.clone(), manifest.clone().into_bytes()),
            (extra.clone(), b"target".to_vec()),
        ]);
        project.change("go.sum", &h1(&tool().files), &h1(&files));
        fs::write(tool().entry(&project.cache(), ".zip"), archive).unwrap();
        project.refuses(expected);
    }
}

#[test]
fn a_shared_cache_has_to_be_private() {
    let project = Project::new();
    let shared = project.0.path().canonicalize().unwrap().join("shared");
    let run = |cache: &Path| {
        project
            .command(&["--offline"])
            .env("ZED_NATIVE_CACHE", cache)
            .output()
            .unwrap()
    };
    let private = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    fs::create_dir(&shared).unwrap();
    fs::rename(project.cache(), shared.join("go")).unwrap();
    private(&shared, 0o700);
    private(&shared.join("go"), 0o700);
    assert_eq!(verified(&run(&shared)), all_verified());

    let link = shared.with_file_name("link");
    symlink(shared.parent().unwrap(), &link).unwrap();
    for refused in [
        PathBuf::from("relative"),
        PathBuf::from("/"),
        PathBuf::new(),
        shared.join("../shared"),
        link.join("shared"),
        shared.with_file_name("absent"),
    ] {
        assert!(!run(&refused).status.success(), "{}", refused.display());
    }
    for open in [shared.clone(), shared.join("go")] {
        private(&open, 0o750);
        assert!(!run(&shared).status.success(), "{}", open.display());
        private(&open, 0o700);
    }
    assert!(!project.cache().exists());
}

#[test]
fn a_workspace_uses_the_hashes_of_all_members() {
    let project = Project::new();
    for (name, module) in [("app", tool()), ("tools", library())] {
        fs::create_dir(project.path(name)).unwrap();
        project.write(
            &format!("{name}/go.mod"),
            &format!(
                "module example.com/{name}\n\ngo 1.18\n\nrequire {} {}\n",
                module.path, module.pin
            ),
        );
        project.write(&format!("{name}/go.sum"), &module.sums());
    }
    let workspace = "go 1.18\nuse (\n\t./tools\n\t./app\n)\n";
    project.write("go.work", workspace);
    project.refuses("workspace root module unsupported");
    fs::remove_file(project.path("go.mod")).unwrap();
    fs::remove_file(project.path("go.sum")).unwrap();
    assert_eq!(verified(&project.offline()), all_verified());

    for (line, expected) in [
        ("replace a => ./app\n", "unsupported go.work directive"),
        ("use ../outside\n", "unsupported workspace path"),
        ("use ./app\n", "duplicate or excessive workspace members"),
    ] {
        project.write("go.work", &format!("{workspace}{line}"));
        project.refuses(expected);
    }
    project.write("go.work", &workspace.replace("1.18", "1.17"));
    project.refuses("unsupported workspace version");
    project.write("go.work", workspace);
    project.change("tools/go.mod", "go 1.18", "go 1.19");
    project.refuses("workspace go version too low");
    project.change("tools/go.mod", "go 1.19", "go 1.18");

    let other = library().sums().replacen("h1:", "h1:A", 1);
    let line = other.lines().next().unwrap();
    project.write("go.work.sum", &format!("{}=\n", &line[..line.len() - 2]));
    project.refuses("conflicting workspace checksums");
    fs::remove_file(project.path("go.work.sum")).unwrap();

    fs::rename(project.path("tools"), project.path("real")).unwrap();
    symlink("real", project.path("tools")).unwrap();
    project.refuses("tools");
}

#[test]
fn a_command_has_to_be_required_and_is_built_with_go() {
    let project = Project::new();
    for command in ["example.org/other", "tool", LIB] {
        let output = project
            .command(&["--offline", "--install", command])
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(error.contains("unpinned command"), "{command}: {error}");
    }
    if Command::new("go").arg("version").output().is_err() {
        eprintln!("Go is not installed: the build itself is not tested");
        return;
    }
    let temporary = project.path("temporary");
    fs::create_dir(&temporary).unwrap();
    let install = || {
        project
            .command(&["--offline", "--install", TOOL])
            // Settings of the caller have no effect.
            .envs([("GOFLAGS", "-bogus"), ("GOPROXY", "off")])
            .env("TMPDIR", &temporary)
            .output()
            .unwrap()
    };
    assert_eq!(verified(&install()), all_verified());
    let program = project.path("zed-go-bin/tool");
    let answer = Command::new(&program).output().unwrap();
    assert_eq!(answer.stdout, b"42\n");
    // The module cache of Go does not stay behind.
    assert_eq!(fs::read_dir(&temporary).unwrap().count(), 0);

    fs::write(&program, "mine").unwrap();
    assert!(!install().status.success());
    assert_eq!(fs::read(&program).unwrap(), b"mine");
}

#[test]
fn arguments_are_checked() {
    let project = Project::new();
    let code = |args: &[&str]| project.command(args).output().unwrap().status.code();
    assert_eq!(code(&["--help"]), Some(0));
    for args in [
        &["--unknown"][..],
        &["--install"],
        &["--install", TOOL, "--install", TOOL],
        &["extra"],
    ] {
        assert_eq!(code(args), Some(2), "{args:?}");
    }
}
