//! Writes `.atto.lock`, the file that tells an Atto compiler which folder holds
//! each package of a build.
//!
//! The format is section 4 of atto-spec's `package-dependencies-v1`.
//! The default is a copy inside the project. An explicit dependency-folder
//! projection names verified links into the user's Zed store instead.

mod links;
mod overrides;
pub(crate) use links::linked_packages;
pub use links::project_dependencies;
pub(crate) use overrides::record_overrides;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tempfile::{NamedTempFile, TempDir};
use walkdir::WalkDir;
use zed_interfaces::lockfile::Lockfile;
use zed_interfaces::package_identity;
use zed_interfaces::package_name::PackageName;
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::version::Requirement;

use crate::atto_manifest::{self, LockRequest, Wanted};

pub(crate) const FILE: &str = ".atto.lock";
const ZED_FOLDER: &str = ".zed";
const VENDOR_FOLDER: &str = "atto";
// The compilers refuse anything larger.
const MAX_LOCK_BYTES: usize = 256 * 1024;
const MAX_PACKAGES: usize = 512;
const MAX_FILES: usize = 4096;
const MAX_TREE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 255;

struct Entry {
    name: String,
    version: String,
    tree_sha256: String,
    /// `name@version`, sorted.
    deps: Vec<String>,
}

/// Bring `.atto.lock` and the copies it names up to date with the install that
/// just finished. Does nothing in a project without an Atto manifest.
///
/// A checkout can bring its own `.atto.lock` and `.zed/atto`. Unless both are
/// checked here, the copies are removed, so that a compiler cannot build them.
/// A frozen install never changes an existing `.atto.lock`.
pub(crate) fn refresh(project: &Path, frozen: bool, home: &Path) -> Result<()> {
    let request = atto_manifest::lock_request(project);
    if matches!(request, Ok(None)) {
        return Ok(());
    }
    if uses_links(project)? {
        let request = request?.context("missing Atto manifest")?;
        let store = crate::store::Store::new(home);
        let _lock = store.install_lock()?;
        return write_links(project, &request, &store, frozen);
    }
    let unreadable = request.is_err();
    let written =
        request.and_then(|request| write(project, &request.unwrap_or_default(), frozen, false));
    let Err(error) = written else {
        return Ok(());
    };
    remove_copies(project)?;
    let has_lock = fs::symlink_metadata(project.join(FILE)).is_ok();
    let error = if has_lock {
        error.context(format!(
            "the existing {FILE} was not checked and its packages in {ZED_FOLDER}/{VENDOR_FOLDER} were removed; do not build with it"
        ))
    } else {
        error.context(format!(
            "{FILE} was not written, so an Atto compiler cannot use the installed packages"
        ))
    };
    // The project is described by a `.zpkg.toml`, and its Atto manifest may be
    // from before the current format.
    if unreadable && atto_manifest::authority(project).is_none() && !(frozen && has_lock) {
        if has_lock {
            eprintln!("warning: {error:#}");
        }
        return Ok(());
    }
    Err(error)
}

pub(crate) fn uses_links(project: &Path) -> Result<bool> {
    Ok(read_regular(&project.join(FILE))?.is_some_and(|text| text.contains("\nsource = \"deps:")))
}

fn write_links(
    project: &Path,
    request: &LockRequest,
    store: &crate::store::Store,
    frozen: bool,
) -> Result<()> {
    let (_staging, entries, text) = prepare(project, request)?;
    let linked = links::render(&text, &entries)?;
    let previous = read_regular(&project.join(FILE))?;
    let changed = previous.as_deref() != Some(linked.as_str());
    ensure!(
        !frozen || !changed,
        "--frozen: {FILE} differs from the installed dependency graph"
    );
    links::install(project, store, &entries)?;
    if changed {
        replace_file(&project.join(FILE), linked.as_bytes())?;
    }
    Ok(())
}

/// Refuse to edit on top of stale, partial or unverifiable compiler inputs.
pub(crate) fn check_edit(project: &Path) -> Result<()> {
    let request = atto_manifest::lock_request(project)?.context("missing Atto manifest")?;
    let manager = project.join(LOCKFILE_FILE);
    let prior = project.join(FILE);
    let zed = project.join(ZED_FOLDER);
    let vendor = zed.join(VENDOR_FOLDER);
    for path in [&zed, &vendor] {
        ensure!(
            !path.try_exists()? || is_real_folder(path)?,
            "{} must be a real folder",
            path.display()
        );
        ensure!(!path.is_symlink(), "{} must not be a link", path.display());
    }
    for path in [&manager, &prior] {
        if let Some(metadata) = path.symlink_metadata().map(Some).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(error)
            }
        })? {
            ensure!(
                metadata.is_file() && metadata.len() <= MAX_LOCK_BYTES as u64,
                "invalid {}",
                path.display()
            );
        }
    }
    let Some(previous) = read_regular(&prior)? else {
        ensure!(!vendor.try_exists()?, "untracked Atto vendor tree");
        if let Some(text) = read_regular(&manager)? {
            ensure!(
                request.wanted.is_empty() && Lockfile::parse(&text)?.packages.is_empty(),
                "incomplete Atto lock pair, run zed install first"
            );
        }
        return Ok(());
    };
    let (_staging, entries, expected) = prepare(project, &request)?;
    if previous.contains("\nsource = \"deps:") {
        ensure!(
            links::render(&expected, &entries)? == previous,
            "stale Atto dependency lock"
        );
        return entries.iter().try_for_each(links::verify);
    }
    ensure!(
        expected == previous,
        "stale Atto lock pair, run zed install first"
    );
    for entry in entries {
        let slot = vendor_path(&entry.name)?;
        let directory =
            slot.split('/')
                .try_fold(vendor.clone(), |parent, part| -> Result<PathBuf> {
                    let child = parent.join(part);
                    ensure!(
                        is_real_folder(&child)?,
                        "missing or linked Atto vendor folder"
                    );
                    Ok(child)
                })?;
        ensure!(
            tree_digest(&directory)? == entry.tree_sha256,
            "changed Atto vendor files for {}",
            entry.name
        );
    }
    Ok(())
}

/// The transaction owns the old vendor directory and lock. Render even the
/// empty graph so removing the last dependency leaves a verifiable lock pair.
pub(crate) fn finish_edit(project: &Path, linked: bool, store: &crate::store::Store) -> Result<()> {
    let request = atto_manifest::lock_request(project)?.context("missing Atto manifest")?;
    if linked {
        return write_links(project, &request, store, false);
    }
    write(project, &request, false, true)
}

fn write(project: &Path, request: &LockRequest, frozen: bool, keep_empty: bool) -> Result<()> {
    let lock_path = project.join(FILE);
    let previous = read_regular(&lock_path)?;
    if !keep_empty && previous.is_none() && request.wanted.is_empty() {
        return remove_copies(project);
    }
    let (staged, entries, text) = prepare(project, request)?;
    if frozen && previous.as_ref().is_some_and(|old| *old != text) {
        bail!(
            "--frozen: {FILE} does not match {LOCKFILE_FILE} and the installed packages; run `zed install` and commit both files"
        );
    }
    remove_copies(project)?;
    if !entries.is_empty() {
        let vendor = project.join(ZED_FOLDER).join(VENDOR_FOLDER);
        fs::rename(staged.path().join(VENDOR_FOLDER), &vendor)
            .with_context(|| format!("moving the packages to {}", vendor.display()))?;
    }
    // Last, so an interrupted install leaves a lock that the compilers refuse
    // and never one that names other files.
    if previous.as_ref() != Some(&text) {
        replace_file(&lock_path, text.as_bytes())?;
        println!("wrote {FILE} ({} package(s))", entries.len());
    }
    Ok(())
}

/// Never follows a link: a linked `.zed` leads out of the project.
fn remove_copies(project: &Path) -> Result<()> {
    let zed = project.join(ZED_FOLDER);
    if !is_real_folder(&zed)? {
        return Ok(());
    }
    crate::materialize::replace_destination(&zed.join(VENDOR_FOLDER))
}

/// Remove the copies of packages that `zed uninstall` took away. The lock stays,
/// like `.zpkg.lock` does.
pub(crate) fn remove_uninstalled(project: &Path) -> Result<()> {
    let vendor = project.join(ZED_FOLDER).join(VENDOR_FOLDER);
    if !is_real_folder(&project.join(ZED_FOLDER))? || !is_real_folder(&vendor)? {
        return Ok(());
    }
    let modules = modules_folder(project)?;
    for folder in WalkDir::new(&vendor).min_depth(3).max_depth(3) {
        let folder = folder?;
        let levels: Vec<_> = folder
            .path()
            .strip_prefix(&vendor)?
            .iter()
            .map(|level| level.to_string_lossy())
            .collect();
        let [org, project, name] = &levels[..] else {
            continue;
        };
        let installed =
            crate::attolang::module_slot(&package_identity(org, Some(project.as_ref()), name))
                .is_some_and(|slot| modules.join(slot).exists());
        if !installed {
            crate::materialize::replace_destination(folder.path())?;
        }
    }
    Ok(())
}

/// Copy the packages into a new folder next to their final place, and render
/// the lock that describes them.
fn prepare(project: &Path, request: &LockRequest) -> Result<(TempDir, Vec<Entry>, String)> {
    let zed = project.join(ZED_FOLDER);
    fs::create_dir_all(&zed)?;
    ensure!(
        is_real_folder(&zed)?,
        "{} must be a folder, not a link",
        zed.display()
    );
    let zpkg_lock = read_regular(&project.join(LOCKFILE_FILE))?
        .with_context(|| format!("there is no {LOCKFILE_FILE}"))?;
    ensure!(
        zpkg_lock.len() <= MAX_LOCK_BYTES,
        "{LOCKFILE_FILE} is larger than the 256 KiB that the compilers read"
    );
    let staged = tempfile::Builder::new().prefix(".atto-").tempdir_in(&zed)?;
    let entries = collect(
        &modules_folder(project)?,
        &staged.path().join(VENDOR_FOLDER),
        &Lockfile::parse(&zpkg_lock)?,
        request,
    )?;
    let text = render(&request.root, &zpkg_lock, &entries)?;
    ensure!(
        text.len() <= MAX_LOCK_BYTES,
        "it would be larger than the 256 KiB that the compilers read"
    );
    Ok((staged, entries, text))
}

/// Every package that the project reaches, sorted by name. Each is copied from
/// `modules` to `vendor`, and its digest is that of the copy.
fn collect(
    modules: &Path,
    vendor: &Path,
    lock: &Lockfile,
    request: &LockRequest,
) -> Result<Vec<Entry>> {
    let mut queue: VecDeque<Wanted> = request.wanted.iter().cloned().collect();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    while let Some(Wanted {
        by,
        name,
        requirement,
    }) = queue.pop_front()
    {
        let locked = lock.find_by_name(&name).with_context(|| {
            format!(
                "{by} uses {name}, which is installed from a local folder and not from the registry"
            )
        })?;
        let effective = request
            .pins
            .get(&name)
            .map(|version| format!("={version}"))
            .unwrap_or_else(|| requirement.clone());
        ensure!(
            Requirement::parse(&effective).matches(&locked.version),
            "{by} needs {name} {effective}, but {LOCKFILE_FILE} has {}",
            locked.version
        );
        if entries.contains_key(&name) {
            continue;
        }
        ensure!(
            entries.len() < MAX_PACKAGES,
            "there are more than {MAX_PACKAGES} packages"
        );
        let slot = crate::attolang::module_slot(&name)
            .with_context(|| format!("`{name}` is not a package name"))?;
        let copy = vendor.join(vendor_path(&name)?);
        crate::materialize::copy_directory(&modules.join(slot), &copy)?;
        let library = atto_manifest::locked_library(&copy)?;
        ensure!(
            library.name == name && library.version == locked.version,
            "the package {name}@{} calls itself {}@{}",
            locked.version,
            library.name,
            library.version
        );
        let tree_sha256 =
            tree_digest(&copy).with_context(|| format!("{name}@{}", locked.version))?;
        let deps: BTreeSet<String> = library
            .dependencies
            .iter()
            .map(|(name, version)| format!("{name}@{version}"))
            .collect();
        queue.extend(
            library
                .dependencies
                .into_iter()
                .map(|(wanted, version)| Wanted {
                    by: name.clone(),
                    name: wanted,
                    requirement: format!("={version}"),
                }),
        );
        entries.insert(
            name.clone(),
            Entry {
                name,
                version: locked.version.clone(),
                tree_sha256,
                deps: deps.into_iter().collect(),
            },
        );
    }
    Ok(entries.into_values().collect())
}

fn render(root: &str, zpkg_lock: &str, entries: &[Entry]) -> Result<String> {
    let mut text = format!(
        "# .atto.lock v1: generated from .zpkg.lock; do not edit by hand\n[lock]\nversion = \"1\"\nroot = \"{root}\"\noffline = \"true\"\nuses = \".zpkg.lock\"\nuses_sha256 = \"{}\"\n",
        hex::encode(Sha256::digest(zpkg_lock))
    );
    for entry in entries {
        write!(
            text,
            "\n[[package]]\nname = \"{}\"\nversion = \"{}\"\nsource = \"vendor:{ZED_FOLDER}/{VENDOR_FOLDER}/{}\"\ntree_sha256 = \"{}\"\ndeps = \"{}\"\n",
            entry.name,
            entry.version,
            vendor_path(&entry.name)?,
            entry.tree_sha256,
            entry.deps.join(",")
        )?;
    }
    Ok(text)
}

/// `acme/net/http` for `@acme.net.http`, and `com.acme/net/http` for `com.acme.net.http`.
fn vendor_path(name: &str) -> Result<String> {
    Ok(PackageName::parse(name)?.levels().join("/"))
}

/// The tree digest of the specification: every file, by its path in the package.
fn tree_digest(folder: &Path) -> Result<String> {
    let mut files: BTreeMap<String, [u8; 32]> = BTreeMap::new();
    let mut bytes = 0;
    for entry in WalkDir::new(folder).min_depth(1) {
        let entry = entry?;
        let parts: Vec<_> = entry
            .path()
            .strip_prefix(folder)?
            .iter()
            .map(|part| part.to_string_lossy())
            .collect();
        let path = parts.join("/");
        ensure!(
            path.len() <= MAX_PATH_BYTES
                && path
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-./".contains(&byte)),
            "the compilers refuse the file name `{}`; it can have ASCII letters, digits, `_`, `-` and `.`",
            path.escape_debug()
        );
        if entry.file_type().is_dir() {
            continue;
        }
        ensure!(
            entry.file_type().is_file(),
            "`{path}` is not a regular file"
        );
        bytes += entry.metadata()?.len();
        ensure!(
            files.len() < MAX_FILES && bytes <= MAX_TREE_BYTES,
            "it is larger than the {MAX_FILES} files or 256 MiB that the compilers read"
        );
        files.insert(path, Sha256::digest(fs::read(entry.path())?).into());
    }
    let length = |value: usize| (value as u64).to_le_bytes();
    let mut tree = Sha256::new();
    tree.update(b"atto-dependency-tree-v1\0");
    tree.update(length(files.len()));
    for (path, digest) in &files {
        tree.update(length(path.len()));
        tree.update(path);
        tree.update(digest);
    }
    Ok(hex::encode(tree.finalize()))
}

fn modules_folder(project: &Path) -> Result<PathBuf> {
    Ok(project.join(crate::config::read_manifest(project)?.modules_dir()))
}

pub(crate) fn is_real_folder(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(found.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// The text of a file that is not a link. None when there is no such file.
pub(crate) fn read_regular(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        found => ensure!(
            found?.is_file(),
            "{} must be a regular file, not a link or a folder",
            path.display()
        ),
    }
    fs::read_to_string(path)
        .map(Some)
        .with_context(|| format!("reading {}", path.display()))
}

pub(crate) fn replace_file(path: &Path, contents: &[u8]) -> Result<()> {
    let folder = path.parent().context("the lock has no folder")?;
    let mut temporary = NamedTempFile::new_in(folder)?;
    temporary.write_all(contents)?;
    temporary.as_file().sync_all()?;
    #[cfg(unix)]
    {
        // The lock is committed and shared, unlike a private temporary file.
        use std::os::unix::fs::PermissionsExt;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    temporary
        .persist(path)
        .with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test vector of atto-spec's `conformance/package-dependencies-v1.json`.
    #[test]
    fn the_tree_digest_is_that_of_the_specification() {
        let package = tempfile::tempdir().unwrap();
        let write = |file: &str, text: &str| {
            let path = package.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write("src/lib.atto", "pub fnc one(): int { return 1; }\n");
        write(
            ".atto.pkg.toml",
            "[package]\nname = \"@acme.net.http\"\nversion = \"1.4.2\"\n",
        );
        write("src-x.atto", "");
        assert_eq!(
            tree_digest(package.path()).unwrap(),
            "481337c02a05e8341659756ad8c6ef7bb9dfa7a4e656a426ccab4bb5bef7f555"
        );
        write("docs/read me.md", "");
        let error = tree_digest(package.path()).unwrap_err().to_string();
        assert!(error.contains("docs/read me.md"), "{error}");
    }
}
