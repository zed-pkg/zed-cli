//! Packages of other package managers, and files from the web, for actors that
//! are written in other languages.
//!
//! `.atto.foreign.toml` lists them. It is a file of its own because they are not
//! Atto packages, and the compilers refuse tables they do not know in an Atto
//! manifest. `zed install` writes `.atto.foreign.lock` and installs everything
//! into `.zed/foreign`. See `docs/atto-foreign.md`.

mod files;
mod manifest;
mod tools;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use walkdir::WalkDir;

use crate::atto_lock::{is_real_folder, read_regular, replace_file};
use crate::store::Store;
use manifest::{Ecosystem, FILE, Foreign};
use tools::{Files, Job};

const LOCK_FILE: &str = ".atto.foreign.lock";
const LOCK_VERSION: u32 = 1;
const ZED_FOLDER: &str = ".zed";
const FOLDER: &str = "foreign";

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Lock {
    version: u32,
    #[serde(default)]
    ecosystem: BTreeMap<String, Locked>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Locked {
    /// Of what was asked for when this was locked.
    input_sha256: String,
    /// The lock that the ecosystem's own package manager wrote.
    files: Files,
}

/// A receipt authenticates only its own frozen graph. It never authorizes
/// invoking a second package manager.
pub(crate) fn require_empty(project: &Path) -> Result<()> {
    let foreign = collect(project)?;
    ensure!(
        Job::all(&foreign)?.is_empty()
            && foreign.files.is_empty()
            && read_regular(&project.join(LOCK_FILE))?.is_none(),
        "the Atto receipt profile excludes foreign dependencies"
    );
    Ok(())
}

pub(crate) fn report(lines: Vec<String>) -> Result<()> {
    use std::io::Write;
    let out = std::io::stdout();
    lines.into_iter().try_for_each(|line| -> Result<()> {
        writeln!(out.lock(), "{line}")?;
        Ok(())
    })
}

/// A failed external resolution must also roll back the proposed Atto edge.
pub(crate) fn edit(
    project: &Path,
    home: &Path,
    transaction: &mut crate::transaction::ProjectTransaction,
) -> Result<()> {
    let file = project.join(LOCK_FILE);
    let previous = read_regular(&file)?;
    transaction.backup(&project.join(ZED_FOLDER).join(FOLDER))?;
    transaction.backup(&file)?;
    if let Some(text) = previous {
        replace_file(&file, text.as_bytes())?;
    }
    report(refresh(project, home, false)?)
}

/// Bring `.zed/foreign` and the lock up to date. Runs after the Atto packages
/// are installed, because they can need foreign packages too.
///
/// A checkout can bring its own `.zed/foreign`, so that is never trusted: each
/// install makes it again, and a failed one leaves none.
///
/// Returns what to tell the user.
pub(crate) fn refresh(project: &Path, home: &Path, frozen: bool) -> Result<Vec<String>> {
    remove(project)?;
    let foreign = collect(project)?;
    let jobs = Job::all(&foreign)?;
    let lock_path = project.join(LOCK_FILE);
    let previous = read_regular(&lock_path)?;
    if jobs.is_empty() && foreign.files.is_empty() && previous.is_none() {
        return Ok(Vec::new());
    }
    let locked = match &previous {
        Some(text) => parse_lock(text)?,
        None => BTreeMap::new(),
    };
    if frozen {
        let same =
            jobs.len() == locked.len() && jobs.iter().all(|job| find(&locked, job).is_some());
        ensure!(
            same,
            "--frozen: {LOCK_FILE} does not match {FILE}; run `zed install` and commit both files"
        );
    }

    let zed = project.join(ZED_FOLDER);
    fs::create_dir_all(&zed)?;
    ensure!(
        is_real_folder(&zed)?,
        "{} must be a folder, not a link",
        zed.display()
    );
    let staged = tempfile::Builder::new()
        .prefix(".foreign-")
        .tempdir_in(&zed)?;
    let store = Store::new(home);
    for (name, downloads) in &foreign.files {
        files::install(
            &store,
            name,
            downloads,
            &staged.path().join("files").join(name),
        )?;
    }
    let ecosystem = run_all(&jobs, &locked, home, staged.path())?;
    if ecosystem.contains_key(Ecosystem::Crates.id()) {
        let vendor = place(&std::path::absolute(project)?, Ecosystem::Crates);
        let config = serde_json::json!({ "source": {
            "crates-io": { "replace-with": "zed-foreign" },
            "zed-foreign": { "directory": vendor },
        }});
        let folder = staged.path().join(Ecosystem::Crates.id());
        fs::write(folder.join("config.toml"), toml::to_string(&config)?)?;
    }

    let installed: Vec<String> = ecosystem
        .keys()
        .cloned()
        .chain((!foreign.files.is_empty()).then(|| "files".to_owned()))
        .collect();
    if !installed.is_empty() {
        fs::rename(staged.path(), zed.join(FOLDER)).context("moving the foreign packages")?;
    }
    let wrote = write_lock(&lock_path, previous.as_ref(), ecosystem, frozen)?;
    let names = installed.join(", ");
    Ok(wrote
        .then(|| format!("wrote {LOCK_FILE}"))
        .into_iter()
        .chain(
            (!installed.is_empty())
                .then(|| format!("installed foreign packages in {ZED_FOLDER}/{FOLDER}: {names}")),
        )
        .collect())
}

/// Never follows a link: a linked `.zed` leads out of the project.
pub(crate) fn remove(project: &Path) -> Result<()> {
    let zed = project.join(ZED_FOLDER);
    if !is_real_folder(&zed)? {
        return Ok(());
    }
    crate::materialize::replace_destination(&zed.join(FOLDER))
}

/// What the project asks for, and the Atto packages that it uses.
fn collect(project: &Path) -> Result<Foreign> {
    let own = manifest::read(project)?.unwrap_or_default();
    let others = packages(project)?
        .into_iter()
        .filter_map(|(owner, folder)| {
            let foreign = manifest::read(&folder).transpose()?;
            Some(foreign.map(|foreign| (owner, foreign)))
        })
        .collect::<Result<_>>()?;
    manifest::merge(own, others)
}

/// The folders of the Atto packages in use. The copies in `.zed/atto` were
/// checked or removed just before this runs, unless there is no Atto manifest.
fn packages(project: &Path) -> Result<Vec<(String, PathBuf)>> {
    if !crate::atto_manifest::has_atto_manifest(project) {
        return Ok(Vec::new());
    }
    let by_path = match crate::atto_manifest::path_dependencies(project) {
        // As for `.atto.lock`: a `.zpkg.toml` describes the project, and its
        // Atto manifest may be from before the current format.
        Err(_) if crate::atto_manifest::authority(project).is_none() => BTreeMap::new(),
        found => found?,
    };
    Ok(by_path
        .into_iter()
        .map(|(name, folder)| (name, project.join(folder)))
        .chain(copies(project)?)
        .collect())
}

fn copies(project: &Path) -> Result<Vec<(String, PathBuf)>> {
    if crate::atto_lock::uses_links(project)? {
        return crate::atto_lock::linked_packages(project);
    }
    let copies = project.join(ZED_FOLDER).join("atto");
    if !is_real_folder(&project.join(ZED_FOLDER))? || !is_real_folder(&copies)? {
        return Ok(Vec::new());
    }
    WalkDir::new(&copies)
        .min_depth(3)
        .max_depth(3)
        .sort_by_file_name()
        .into_iter()
        .map(|entry| {
            let entry = entry?;
            let name = entry.path().strip_prefix(&copies)?;
            let name = name.to_string_lossy().replace(['/', '\\'], ".");
            Ok((name, entry.into_path()))
        })
        .collect()
}

fn parse_lock(text: &str) -> Result<BTreeMap<String, Locked>> {
    let lock: Lock = toml::from_str(text).with_context(|| format!("invalid {LOCK_FILE}"))?;
    ensure!(
        lock.version == LOCK_VERSION,
        "{LOCK_FILE} has the version {}, which this zed cannot read; update zed",
        lock.version
    );
    Ok(lock.ecosystem)
}

/// The lock for this job, unless something else was asked for since.
fn find<'a>(locked: &'a BTreeMap<String, Locked>, job: &Job) -> Option<&'a Files> {
    locked
        .get(job.ecosystem.id())
        .filter(|locked| locked.input_sha256 == job.digest())
        .map(|locked| &locked.files)
}

/// Every ecosystem at once; they have nothing in common and mostly wait for
/// the network.
fn run_all(
    jobs: &[Job],
    locked: &BTreeMap<String, Locked>,
    home: &Path,
    staged: &Path,
) -> Result<BTreeMap<String, Locked>> {
    // Not below the project: Cargo and others read settings from every folder
    // above, and those of a checkout can name programs to run.
    let base = home.join("foreign");
    fs::create_dir_all(&base)?;
    let results: Vec<Result<(String, Locked)>> = std::thread::scope(|scope| {
        let running: Vec<_> = jobs
            .iter()
            .map(|job| {
                let base = &base;
                scope.spawn(move || {
                    let id = job.ecosystem.id();
                    run(job, find(locked, job), base, &staged.join(id))
                        .with_context(|| format!("installing the {id} packages of {FILE}"))
                })
            })
            .collect();
        running
            .into_iter()
            .map(|thread| match thread.join() {
                Ok(result) => result,
                Err(_) => bail!("installing foreign packages stopped unexpectedly"),
            })
            .collect()
    });
    results.into_iter().collect()
}

fn run(job: &Job, locked: Option<&Files>, base: &Path, target: &Path) -> Result<(String, Locked)> {
    let work: TempDir = tempfile::Builder::new().prefix("work-").tempdir_in(base)?;
    let files = job.run(work.path(), locked)?;
    fs::create_dir_all(target)?;
    move_folder(&work.path().join(job.output()), &target.join(job.output()))?;
    Ok((
        job.ecosystem.id().to_owned(),
        Locked {
            input_sha256: job.digest(),
            files,
        },
    ))
}

/// The store can be on another disk than the project.
fn move_folder(from: &Path, to: &Path) -> Result<()> {
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    for entry in WalkDir::new(from) {
        let entry = entry?;
        let target = to.join(entry.path().strip_prefix(from)?);
        let kind = entry.file_type();
        if kind.is_dir() {
            fs::create_dir_all(&target)?;
        } else if kind.is_symlink() {
            // `node_modules/.bin` has relative links.
            #[cfg(unix)]
            std::os::unix::fs::symlink(fs::read_link(entry.path())?, &target)?;
            #[cfg(not(unix))]
            fs::copy(entry.path(), &target).map(drop)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Whether the lock was written.
fn write_lock(
    path: &Path,
    previous: Option<&String>,
    ecosystem: BTreeMap<String, Locked>,
    frozen: bool,
) -> Result<bool> {
    if ecosystem.is_empty() {
        if previous.is_some() && !frozen {
            fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
        }
        return Ok(false);
    }
    let lock = Lock {
        version: LOCK_VERSION,
        ecosystem,
    };
    let text = format!(
        "# Written by zed install from {FILE}. Commit it, and do not edit it.\n{}",
        toml::to_string_pretty(&lock)?
    );
    if previous == Some(&text) {
        return Ok(false);
    }
    ensure!(
        !frozen,
        "--frozen: the packages do not match {LOCK_FILE}; run `zed install` and commit it"
    );
    replace_file(path, text.as_bytes())?;
    Ok(true)
}

fn place(project: &Path, ecosystem: Ecosystem) -> PathBuf {
    project
        .join(ZED_FOLDER)
        .join(FOLDER)
        .join(ecosystem.id())
        .join(tools::output(ecosystem))
}

/// The environment in which programs of each language find what is installed.
pub fn environment(project: &Path) -> Result<BTreeMap<&'static str, String>> {
    let project = std::path::absolute(project)?;
    let root = project.join(ZED_FOLDER).join(FOLDER);
    ensure!(
        root.is_dir(),
        "no foreign packages are installed here; list them in {FILE} and run `zed install`"
    );
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let variables = |ecosystem: Ecosystem| {
        let folder = place(&project, ecosystem);
        if !folder.is_dir() {
            return Vec::new();
        }
        match ecosystem {
            Ecosystem::Npm => vec![("NODE_PATH", text(folder))],
            Ecosystem::PyPi => vec![("PYTHONPATH", text(folder))],
            Ecosystem::Maven => vec![("CLASSPATH", text(folder.join("*")))],
            Ecosystem::Go => vec![("GOMODCACHE", text(folder)), ("GOPROXY", "off".to_owned())],
            // Cargo has no variable for this; see config.toml there.
            Ecosystem::Crates => Vec::new(),
        }
    };
    Ok(Ecosystem::ALL
        .into_iter()
        .flat_map(variables)
        .chain([("ATTO_FOREIGN", text(root))])
        .collect())
}
