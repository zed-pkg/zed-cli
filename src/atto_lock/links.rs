//! An explicit dependency-folder projection of an already installed graph.
//! Derive every slot from a checked identity. The lookup never scans the home.
use super::{
    Entry, FILE, LOCKFILE_FILE, VENDOR_FOLDER, ZED_FOLDER, prepare, read_regular, remove_copies,
    replace_file, tree_digest, vendor_path,
};
use crate::{
    atto_manifest,
    store::{Store, require_sha256},
};
use anyhow::{Context, Result as Checked, bail, ensure};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};
use zed_interfaces::lockfile::Lockfile;

pub fn project_dependencies(project: &Path, home: &Path, vendor: bool) -> Checked<()> {
    crate::project_lock::with_lock(project, "project Atto dependency sources", || {
        crate::transaction::recover_pending(project)?;
        let request = atto_manifest::lock_request(project)?.context("missing Atto manifest")?;
        let prior = read_regular(&project.join(FILE))?.context("run zed install first")?;
        let store = Store::new(home);
        let _lock = store.install_lock()?;
        let (_stage, entries, vendored) = prepare(project, &request)?;
        let linked = render(&vendored, &entries)?;
        ensure!(
            prior == vendored || prior == linked,
            "stale Atto lock pair, run zed install first"
        );
        if vendor {
            return super::write(project, &request, false, true);
        }
        if prior == vendored {
            super::check_edit(project)?;
        }
        install(project, &store, &entries)?;
        if linked != prior {
            replace_file(&project.join(FILE), linked.as_bytes())?;
            remove_copies(project)?;
        }
        Ok(())
    })
}

fn slot(entry: &Entry) -> Checked<String> {
    atto_manifest::split_full(&entry.name)?;
    ensure!(
        atto_manifest::is_exact(&entry.version),
        "expected an exact dependency version"
    );
    Ok(format!("{}/{}", vendor_path(&entry.name)?, entry.version))
}

pub(super) fn render(text: &str, entries: &[Entry]) -> Checked<String> {
    entries.iter().try_fold(text.to_owned(), |current, entry| {
        let from = format!(
            "source = \"vendor:{ZED_FOLDER}/{VENDOR_FOLDER}/{}\"",
            vendor_path(&entry.name)?
        );
        let to = format!("source = \"deps:{}\"", slot(entry)?);
        ensure!(current.contains(&from), "missing Atto vendor source");
        Ok(current.replacen(&from, &to, 1))
    })
}

fn root() -> Checked<PathBuf> {
    let home = match std::env::var_os("ATTO_HOME") {
        Some(value) => PathBuf::from(value),
        None => dirs::home_dir()
            .context("cannot determine Atto home")?
            .join(".atto"),
    };
    ensure!(
        home.is_absolute() && !home.components().any(|part| part == Component::ParentDir),
        "ATTO_HOME must be an absolute path without parent traversal"
    );
    Ok(home)
}

fn real_directory(dir: &Path) -> Checked<()> {
    let meta = dir.symlink_metadata()?;
    ensure!(meta.is_dir(), "{} must be a real directory", dir.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o022 == 0,
            "{} must be writable only by its owner",
            dir.display()
        );
    }
    Ok(())
}

fn directory(path: &Path) -> Checked<()> {
    let made = fs::create_dir(path);
    match made {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    real_directory(path)
}

fn link_path(entry: &Entry, create: bool) -> Checked<PathBuf> {
    let home = root()?;
    let path = home.join("deps").join(slot(entry)?);
    let parents = path
        .ancestors()
        .skip(1)
        .take_while(|p| p.starts_with(&home))
        .collect::<Vec<_>>();
    for parent in parents.into_iter().rev() {
        if create {
            directory(parent)?;
        } else {
            real_directory(parent)?;
        }
    }
    Ok(path)
}

/// Only consult the exact links in the verified projection, even if a stale
/// .zed/atto directory is present in the checkout.
pub(crate) fn linked_packages(project: &Path) -> Checked<Vec<(String, PathBuf)>> {
    let request = atto_manifest::lock_request(project)?.context("missing Atto manifest")?;
    let (_stage, entries, vendored) = prepare(project, &request)?;
    let prior = read_regular(&project.join(FILE))?.context("missing Atto lock")?;
    ensure!(
        render(&vendored, &entries)? == prior,
        "stale linked Atto projection"
    );
    entries
        .iter()
        .map(|entry| {
            let folder = verified_target(entry)?;
            Ok((entry.name.trim_start_matches('@').to_owned(), folder))
        })
        .collect()
}

pub(super) fn verify(entry: &Entry) -> Checked<()> {
    verified_target(entry).map(|_| ())
}

fn verified_target(entry: &Entry) -> Checked<PathBuf> {
    let link = link_path(entry, false)?;
    ensure!(link.is_symlink(), "missing Atto link {}", link.display());
    let target = link.canonicalize()?;
    ensure!(
        target.is_dir() && tree_digest(&target)? == entry.tree_sha256,
        "changed Atto dependency files for {}",
        entry.name
    );
    Ok(target)
}

pub(super) fn install(project: &Path, store: &Store, entries: &[Entry]) -> Checked<()> {
    let text = read_regular(&project.join(LOCKFILE_FILE))?.context("missing manager lock")?;
    let lock = Lockfile::parse(&text)?;
    for entry in entries {
        let package = lock
            .find_by_name(&entry.name)
            .context("missing package in manager lock")?;
        require_sha256(&package.sha256)?;
        let target = store.pkg_dir(&package.sha256);
        real_directory(&target)?;
        ensure!(
            tree_digest(&target)? == entry.tree_sha256,
            "Atto store digest mismatch for {}",
            entry.name
        );
        let link = link_path(entry, true)?;
        publish(&link, &target.canonicalize()?, entry)?;
        verify(entry)?;
    }
    Ok(())
}

#[cfg(unix)]
fn publish(link: &Path, target: &Path, entry: &Entry) -> Checked<()> {
    use std::os::unix::fs::symlink;
    let previous = match link.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(symlink(target, link)?),
        Err(e) => return Err(e.into()),
        Ok(meta) => {
            ensure!(
                meta.is_symlink(),
                "refusing to replace real path {}",
                link.display()
            );
            fs::read_link(link)?
        }
    };
    if let Ok(current) = link.canonicalize() {
        if current == target {
            return Ok(());
        }
        if current.is_dir() && tree_digest(&current).is_ok_and(|hash| hash == entry.tree_sha256) {
            bail!(
                "{} already points to a different verified store",
                link.display()
            );
        }
    }
    let temp = tempfile::tempdir_in(link.parent().context("missing link parent")?)?;
    let replacement = temp.path().join("replacement");
    symlink(target, &replacement)?;
    ensure!(fs::read_link(link)? == previous, "dependency link changed");
    fs::rename(replacement, link)?;
    Ok(())
}

#[cfg(not(unix))]
fn publish(_link: &Path, _target: &Path, _entry: &Entry) -> Checked<()> {
    bail!("dependency links currently require Unix, use zed attolang vendor")
}
