//! Restore pinned public Go modules, and build a command from verified inputs.
//!
//! The trust anchor is the project's `go.sum`: every `go.mod` and archive has
//! to match it before it is used. No sum database is asked. The project files
//! are only read, and the compiler sees a private manifest with the complete
//! selection and a file proxy that holds the verified modules.

mod build;
mod cache;
mod checksum;
mod files;
mod manifest;
mod modules;
mod selection;
mod version;
mod workspace;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};

use cache::Cache;
use checksum::{Sums, ensure_pinned, parse_sums};
use manifest::{GoVersion, parse_main_manifest};
use version::Pin;

const MIB: u64 = 1 << 20;

/// A module path and the version that is required of it.
type Requirement = (String, Pin);

/// What the project files ask for.
struct Inputs {
    name: String,
    go: GoVersion,
    direct: BTreeMap<String, Pin>,
    excluded: BTreeSet<Requirement>,
    sums: Sums,
    raw_sums: Vec<u8>,
    /// Modules of the workspace. Empty for a single project.
    members: BTreeSet<String>,
    /// Every requirement of a member, also where another one asks for more.
    requirements: BTreeSet<Requirement>,
}

/// Restore the modules of the project at `root`. With `command`, also build
/// that package and put the program into `zed-go-bin`. Each verified module is
/// written to `output`.
pub fn install(
    root: &Path,
    offline: bool,
    command: Option<&str>,
    output: &mut dyn Write,
) -> Result<()> {
    let inputs = read_inputs(root)?;
    ensure!(!inputs.direct.is_empty(), "no requirements");
    ensure_pinned(&inputs.sums, &inputs.direct)?;
    if let Some(command) = command {
        let owners = inputs
            .direct
            .keys()
            .filter(|path| contains_package(path, command))
            .count();
        ensure!(
            manifest::is_module_path(command) && owners == 1,
            "unpinned command"
        );
    }

    let work = tempfile::tempdir()?;
    let directory = work.path().canonicalize()?;
    let setting = std::env::var_os("ZED_NATIVE_CACHE");
    let cache = Cache::open(root, setting.as_deref(), offline)?;
    let modules = modules::restore(&directory, &inputs, cache, offline, command, output)?;
    match command {
        Some(command) => build::install(root, &directory, &inputs, &modules, command),
        None => Ok(()),
    }
}

fn read_inputs(root: &Path) -> Result<Inputs> {
    let directory = std::fs::File::open(root)?;
    if exists(&root.join("go.work"))? {
        ensure!(
            !exists(&root.join("go.mod"))?,
            "workspace root module unsupported"
        );
        return workspace::read(&directory);
    }
    let raw_sums = files::read(&directory, "go.sum", MIB)?.context("missing go.sum")?;
    let raw = files::read(&directory, "go.mod", MIB)?.context("missing go.mod")?;
    let (manifest, excluded) = parse_main_manifest(&raw)?;
    Ok(Inputs {
        name: manifest.name,
        excluded,
        go: manifest.go,
        requirements: manifest.requirements.clone().into_iter().collect(),
        direct: manifest.requirements,
        sums: parse_sums(&raw_sums)?,
        raw_sums,
        members: BTreeSet::new(),
    })
}

/// Also true for a link that leads nowhere.
fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Is `package` the module `path` itself or a package inside it?
fn contains_package(path: &str, package: &str) -> bool {
    package
        .strip_prefix(path)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
