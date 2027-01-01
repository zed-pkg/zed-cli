//! What came with a project, and what zed made in it on this computer.
//!
//! `zed develop` puts folders of the project in front of `PATH` and reads
//! generated settings from `.zed/`. That is fine for files this computer made,
//! but a project can also bring them along, so zed asks before it uses those.
//!
//! In a Git checkout, tracked files came with the project. In any other folder
//! zed can't tell, so everything did, unless zed made `.zed/` there itself. It
//! then left a random token in it and a copy of the token in the zed home.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zed_interfaces::paths::{BIN_DIR, MODULES_DIR};

use crate::config::read_manifest;
use crate::project_code::{self, ProjectCode, Question};

const STATE_DIR: &str = ".zed";
const ORIGIN_FILE: &str = "origin";
const ORIGINS_DIR: &str = "project-origins";
const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_LISTED: usize = 20;

/// What `zed develop` runs or reads, besides installed packages.
const DEVELOP_INPUTS: &[&str] = &[
    ".zed/dev",
    ".zed/tools",
    ".zed/environment.lock.toml",
    ".zed/cargo-paths.toml",
    ".zed/pythonpath",
    ".zed/go.work",
    ".zed/classpath",
    ".venv",
    "node_modules/.bin",
];

/// Refuse a `.zed` that is a link, before anything is read or made through it.
pub fn ensure_real_folder(project: &Path) -> Result<()> {
    ensure_no_link(project, STATE_DIR).map(|_| ())
}

/// The path of something zed keeps in a project, such as `.zed/paths.json`.
///
/// An error if any part of it below the project is a link. Zed would then read
/// or change something in another place.
pub fn ensure_no_link(project: &Path, relative: &str) -> Result<PathBuf> {
    let mut path = project.to_path_buf();
    for name in relative.split('/') {
        ensure!(
            !matches!(name, "" | "." | ".."),
            "invalid project path `{relative}`"
        );
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(found) => ensure!(
                !found.is_symlink(),
                "{} is a link, so zed would change files somewhere else; replace it with a real \
                 file or folder",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        }
    }
    Ok(path)
}

/// Make a folder that zed keeps in a project, and return its path.
pub fn create_folder(project: &Path, relative: &str) -> Result<PathBuf> {
    let path = ensure_no_link(project, relative)?;
    fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
    Ok(path)
}

/// Write a file that zed keeps in a project in one step, and return its path.
pub fn write_file(project: &Path, relative: &str, contents: impl AsRef<[u8]>) -> Result<PathBuf> {
    let path = ensure_no_link(project, relative)?;
    project_code::replace_file(&path, contents.as_ref())?;
    Ok(path)
}

/// Make `.zed` in a project that has none, and remember that zed made it.
///
/// Best effort: without the token, `zed develop` asks once more than needed.
pub fn start(project: &Path) {
    // Unit tests share one process, and its home belongs to another test.
    if !cfg!(test)
        && fs::symlink_metadata(project.join(STATE_DIR)).is_err()
        && present_inputs(project, None).is_empty()
        && let Some(home) = project_code::configured_home()
    {
        let _ = remember_origin(project, &home);
    }
}

/// The answer that was given for the files a project brought.
#[must_use]
pub struct Approved {
    /// Only tracked files are compared again the next time.
    tracked: bool,
}

/// Return only if the files that came with the project may be used.
pub fn approve_develop(project: &Path, venv: &Path) -> Result<Approved> {
    ensure_real_folder(project)?;
    if let Some(tracked) = tracked_files(project) {
        // Reading everything is only worth it if the answer can depend on it.
        if project_code::allowed_everywhere() {
            return Ok(Approved { tracked: false });
        }
        let code = tracked_code(project, venv, &tracked)?;
        project_code::ensure_answered(project, &code, &Question::DEVELOP)?;
        return Ok(Approved { tracked: true });
    }

    let present = present_inputs(project, Some(venv));
    if !present.is_empty() && !made_here(project) {
        let mut code = ProjectCode::default();
        for input in present {
            code.add(input, &[]);
        }
        project_code::ensure_answered(project, &code, &Question::UNPACKED)?;
        if project_code::allowed_everywhere() {
            return Ok(Approved { tracked: false });
        }
        remember_origin(project, &project_code::home()?)?;
    }
    start(project);
    Ok(Approved { tracked: false })
}

impl Approved {
    /// Zed itself has now updated some of the files, which needs no new answer.
    pub fn refresh(&self, project: &Path, venv: &Path) -> Result<()> {
        if self.tracked
            && let Some(tracked) = tracked_files(project)
        {
            let code = tracked_code(project, venv, &tracked)?;
            project_code::remember_answer(project, &code, &Question::DEVELOP)?;
        }
        Ok(())
    }
}

fn inputs(project: &Path, venv: Option<&Path>) -> Vec<String> {
    let modules = read_manifest(project).map_or_else(
        |_| MODULES_DIR.to_string(),
        |manifest| manifest.modules_dir().to_string(),
    );
    let mut inputs: Vec<String> = DEVELOP_INPUTS.iter().map(ToString::to_string).collect();
    inputs.push(format!("{}/{BIN_DIR}", modules.trim_end_matches('/')));
    if let Some(venv) = venv {
        let venv = venv.strip_prefix(project).unwrap_or(venv);
        if venv.is_relative() {
            inputs.push(portable(venv));
        }
    }
    inputs
}

/// The inputs that exist, without empty folders.
fn present_inputs(project: &Path, venv: Option<&Path>) -> Vec<String> {
    let mut present = inputs(project, venv);
    present.retain(|input| holds_a_file(&project.join(input)));
    present.sort();
    present.dedup();
    present
}

fn holds_a_file(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_dir() {
        return true;
    }
    // A folder that can't be read counts as one with files in it.
    fs::read_dir(path).map_or(true, |mut entries| {
        entries.any(|entry| entry.map_or(true, |entry| holds_a_file(&entry.path())))
    })
}

fn origin_record(project: &Path, home: &Path) -> Result<PathBuf> {
    let project = fs::canonicalize(project)
        .with_context(|| format!("resolving project root {}", project.display()))?;
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    Ok(home.join(ORIGINS_DIR).join(hex::encode(digest)))
}

fn made_here(project: &Path) -> bool {
    let recorded = || -> Result<bool> {
        let record = fs::read(origin_record(project, &project_code::home()?)?)?;
        let token = fs::read(project.join(STATE_DIR).join(ORIGIN_FILE))?;
        Ok(!token.is_empty() && token == record)
    };
    recorded().unwrap_or(false)
}

fn remember_origin(project: &Path, home: &Path) -> Result<()> {
    let state = project.join(STATE_DIR);
    ensure_real_folder(project)?;
    fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let token = Uuid::new_v4().to_string();
    for path in [origin_record(project, home)?, state.join(ORIGIN_FILE)] {
        project_code::replace_file(&path, token.as_bytes())?;
    }
    Ok(())
}

/// The tracked files below `project`, or `None` if this isn't a checkout with
/// files in it or Git can't be asked.
fn tracked_files(project: &Path) -> Option<Vec<PathBuf>> {
    let mut command = Command::new("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    let output = command
        .args(["-c", "core.fsmonitor=false", "-c", "core.hooksPath="])
        .args(["ls-files", "-z"])
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let files: Vec<PathBuf> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| PathBuf::from(os_string(name)))
        .collect();
    (!files.is_empty()).then_some(files)
}

#[cfg(unix)]
fn os_string(bytes: &[u8]) -> OsString {
    std::os::unix::ffi::OsStringExt::from_vec(bytes.to_vec())
}

#[cfg(not(unix))]
fn os_string(bytes: &[u8]) -> OsString {
    String::from_utf8_lossy(bytes).into_owned().into()
}

fn tracked_code(project: &Path, venv: &Path, tracked: &[PathBuf]) -> Result<ProjectCode> {
    let inputs = inputs(project, Some(venv));
    let folded: Vec<String> = inputs.iter().map(|input| fold(input)).collect();
    let mut brought = BTreeSet::new();
    for file in tracked {
        let name = fold(&portable(file));
        for (input, folded) in inputs.iter().zip(&folded) {
            if covers(folded, &name) {
                brought.insert(file.clone());
            } else if covers(&name, folded) {
                // A tracked link or submodule that the input is inside of.
                brought.insert(PathBuf::from(input));
            }
        }
    }

    let mut scan = Scan::default();
    for path in &brought {
        scan.add(project, path)?;
    }
    let mut code = ProjectCode::default();
    let total = scan.entries.len();
    for (index, (label, contents)) in scan.entries.into_iter().enumerate() {
        if index < MAX_LISTED {
            code.add(label, &[&contents]);
        } else {
            code.add_hidden(&label, &contents);
        }
    }
    if total > MAX_LISTED {
        code.add(format!("and {} more", total - MAX_LISTED), &[]);
    }
    Ok(code)
}

#[derive(Default)]
struct Scan {
    /// What to show, and what the answer is for.
    entries: Vec<(String, Vec<u8>)>,
    bytes: u64,
}

impl Scan {
    /// Add a file, or everything in a folder, also behind a link.
    fn add(&mut self, project: &Path, relative: &Path) -> Result<()> {
        ensure!(
            self.entries.len() < MAX_FILES && self.bytes <= MAX_BYTES,
            "this project brings too many tools for zed to check; read them, then pass \
             --allow-project-code"
        );
        let path = project.join(relative);
        let shown = portable(relative);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            // Tracked, but not in this folder now.
            return Ok(());
        };
        if metadata.is_symlink() {
            let target = fs::read_link(&path)?;
            self.entries.push((
                format!("{shown} -> {}", target.display()),
                target.as_os_str().as_encoded_bytes().to_vec(),
            ));
        }
        let Ok(metadata) = fs::metadata(&path) else {
            return Ok(());
        };
        if metadata.is_dir() {
            let mut names = fs::read_dir(&path)
                .and_then(|entries| {
                    entries
                        .map(|entry| entry.map(|entry| entry.file_name()))
                        .collect::<io::Result<Vec<_>>>()
                })
                .with_context(|| format!("reading {}", path.display()))?;
            names.sort();
            for name in names {
                self.add(project, &relative.join(name))?;
            }
        } else if metadata.is_file() {
            let mut hasher = Sha256::new();
            let mut file =
                File::open(&path).with_context(|| format!("reading {}", path.display()))?;
            self.bytes += io::copy(&mut file, &mut hasher)
                .with_context(|| format!("reading {}", path.display()))?;
            self.entries.push((shown, hasher.finalize().to_vec()));
        }
        Ok(())
    }
}

fn covers(parent: &str, child: &str) -> bool {
    child
        .strip_prefix(parent)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn portable(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// One spelling for the names that a macOS or Windows disk treats as equal.
fn fold(name: &str) -> String {
    name.chars()
        .filter(|character| !matches!(character, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .collect::<String>()
        .to_uppercase()
        .to_lowercase()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn items(project: &Path, tracked: &[&str]) -> Vec<String> {
        let tracked: Vec<PathBuf> = tracked.iter().map(PathBuf::from).collect();
        let code = tracked_code(project, Path::new(".zed/dev/python/venv"), &tracked).unwrap();
        code.items().to_vec()
    }

    #[test]
    fn only_tracked_inputs_need_an_answer() {
        let project = tempfile::tempdir().unwrap();
        for name in [".zed/dev/bin/a", ".zed/dev/bin/b", "src/main.rs"] {
            write(&project.path().join(name), "x");
        }
        assert_eq!(
            items(project.path(), &[".zed/dev/bin/a", "src/main.rs"]),
            [".zed/dev/bin/a"]
        );
        assert!(items(project.path(), &["src/main.rs", ".zed/device"]).is_empty());
    }

    #[test]
    fn other_spellings_of_an_input_are_found() {
        let inputs = [
            ".ZED/dev/bin/x",
            "node_module\u{17f}/.bin/x",
            ".zed/\u{200d}tools",
        ];
        for input in inputs {
            let name = fold(input);
            assert!(
                DEVELOP_INPUTS.iter().any(|known| covers(known, &name)),
                "{input}"
            );
        }
    }

    #[test]
    fn long_lists_are_cut_but_every_file_counts() {
        let project = tempfile::tempdir().unwrap();
        let names: Vec<String> = (10..40).map(|n| format!(".zed/tools/{n}")).collect();
        for name in &names {
            write(&project.path().join(name), "x");
        }
        let tracked: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        let before = tracked_code(project.path(), Path::new(".venv"), &tracked).unwrap();
        assert_eq!(before.items().len(), MAX_LISTED + 1);
        assert_eq!(before.items().last().unwrap(), "and 10 more");
        write(&project.path().join(".zed/tools/39"), "y");
        let after = tracked_code(project.path(), Path::new(".venv"), &tracked).unwrap();
        assert_ne!(before.digest(), after.digest());
    }

    #[cfg(unix)]
    #[test]
    fn links_and_what_they_lead_to_count() {
        use std::os::unix::fs::symlink;
        let project = tempfile::tempdir().unwrap();
        write(&project.path().join("vendor/.bin/tool"), "x");
        symlink("vendor", project.path().join("node_modules")).unwrap();
        assert_eq!(
            items(project.path(), &["node_modules"]),
            ["node_modules/.bin/tool"]
        );
        fs::create_dir_all(project.path().join(".zed/dev")).unwrap();
        symlink("../../vendor/.bin", project.path().join(".zed/dev/bin")).unwrap();
        assert_eq!(
            items(project.path(), &[".zed/dev/bin"]),
            [".zed/dev/bin -> ../../vendor/.bin", ".zed/dev/bin/tool"]
        );
    }

    #[test]
    fn a_folder_that_zed_started_is_recognized_until_it_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let project = folder.path().join("project");
        fs::create_dir(&project).unwrap();
        remember_origin(&project, home.path()).unwrap();
        let record = fs::read(origin_record(&project, home.path()).unwrap()).unwrap();
        let token = project.join(STATE_DIR).join(ORIGIN_FILE);
        assert_eq!(fs::read(&token).unwrap(), record);
        remember_origin(&project, home.path()).unwrap();
        assert_ne!(fs::read(&token).unwrap(), record, "each token is new");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_state_folder_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        ensure_real_folder(project.path()).unwrap();
        std::os::unix::fs::symlink(outside.path(), project.path().join(STATE_DIR)).unwrap();
        assert!(ensure_real_folder(project.path()).is_err());
        assert!(crate::project_lock::acquire(project.path(), "test").is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
