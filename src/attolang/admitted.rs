//! Which installed folders a project may use: `.zed/paths.json` is only a list
//! of names and can be written by anybody, so each folder must be what the
//! lockfile or a declared local folder says it is.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use walkdir::WalkDir;
use zed_interfaces::lockfile::Lockfile;
use zed_interfaces::paths::{LOCKFILE_FILE, current_platform};
use zed_interfaces::version::Requirement;

use crate::config::Config;
use crate::local_registry::{self, LocalIndex, LocalRegistryMode};
use crate::store::{Store, require_sha256};

pub(super) struct Admitted {
    store: Store,
    /// Package identity to its locked version and artifact hash.
    locked: BTreeMap<String, (String, String)>,
    /// Folders that the project names itself: path dependencies and workspace
    /// members.
    folders: BTreeMap<String, PathBuf>,
    /// Folders that this user registered on this machine.
    registered: Option<LocalIndex>,
}

impl Admitted {
    pub(super) fn read(cfg: &Config, root: &Path) -> Result<Self> {
        let lock = root.join(LOCKFILE_FILE);
        let text = fs::read_to_string(&lock).with_context(|| {
            format!("no {LOCKFILE_FILE} in {}; run zed install", root.display())
        })?;
        let mut locked = BTreeMap::new();
        for package in Lockfile::parse(&text)?.packages {
            require_sha256(&package.sha256)?;
            let name = package.full_name();
            if locked
                .insert(name.clone(), (package.version, package.sha256))
                .is_some()
            {
                bail!("{LOCKFILE_FILE} lists {name} twice");
            }
        }
        let mode = LocalRegistryMode::from_env()?;
        let registered = mode
            .enabled()
            .then(|| local_registry::load(cfg))
            .transpose()?;
        Ok(Self {
            store: Store::new(&cfg.home),
            locked,
            folders: crate::ops::declared_folders(root)?,
            registered,
        })
    }

    /// Fail unless `slot` holds this version of the package.
    pub(super) fn check(&self, name: &str, version: &str, slot: &Path) -> Result<()> {
        let sources = match self.locked.get(name) {
            Some((locked, sha256)) if locked == version => self.store_folders(sha256)?,
            Some((locked, _)) => bail!(
                "{name}@{version} is installed, but {LOCKFILE_FILE} has {locked}; run zed install"
            ),
            None => self.local_folder(name, version)?.into_iter().collect(),
        };
        if sources.is_empty() && self.locked.contains_key(name) {
            bail!("the files of {name}@{version} are not in the Zed store; run zed install");
        }
        if sources.is_empty() {
            bail!(
                "{name} is installed, but neither {LOCKFILE_FILE} nor a path dependency names it; run zed install"
            );
        }
        for source in &sources {
            if holds(slot, source)? {
                return Ok(());
            }
        }
        bail!(
            "{} is not the {name}@{version} that this project uses; run zed install",
            slot.display()
        );
    }

    /// The unpacked artifact, what its build steps made of it on this
    /// platform, and the language folders inside either.
    fn store_folders(&self, sha256: &str) -> Result<Vec<PathBuf>> {
        let unpacked = self.store.pkg_dir(sha256);
        let mut roots = vec![unpacked];
        let built = self.store.build_entry(&current_platform(), sha256);
        if let Some(entries) = built.parent().and_then(|folder| fs::read_dir(folder).ok()) {
            for entry in entries {
                let entry = entry?;
                if entry.file_name().to_string_lossy().starts_with(sha256) {
                    let key = entry.file_name().to_string_lossy().into_owned();
                    roots.push(self.store.build_pkg_dir(&current_platform(), &key));
                }
            }
        }
        roots.retain(|root| root.is_dir());
        Ok(with_language_folders(roots))
    }

    fn local_folder(&self, name: &str, version: &str) -> Result<Vec<PathBuf>> {
        let mut folder = self.folders.get(name).cloned();
        if folder.is_none()
            && let Some(index) = &self.registered
        {
            let exact = Requirement::parse(&format!("={version}"));
            folder = local_registry::select(index, name, &exact)?
                .0
                .map(|selection| selection.dir);
        }
        Ok(with_language_folders(folder.into_iter().collect()))
    }
}

fn with_language_folders(roots: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    for root in roots {
        if let Ok(manifest) = crate::config::read_manifest(&root) {
            folders.extend(
                manifest
                    .targets
                    .values()
                    .map(|target| root.join(&target.dir)),
            );
        }
        folders.insert(0, root);
    }
    folders
}

/// A linked slot leads to the source, and a copied one has the same files.
fn holds(slot: &Path, source: &Path) -> Result<bool> {
    let Ok(source) = fs::canonicalize(source) else {
        return Ok(false);
    };
    let real = fs::canonicalize(slot).with_context(|| format!("reading {}", slot.display()))?;
    if real == source {
        return Ok(true);
    }
    if fs::symlink_metadata(slot)?.file_type().is_symlink() {
        return Ok(false);
    }
    let (Some(copy), Some(original)) = (files(&real, false)?, files(&source, true)?) else {
        return Ok(false);
    };
    let listed = |files: &[File]| -> Vec<(PathBuf, u64)> {
        files.iter().map(|file| (file.0.clone(), file.1)).collect()
    };
    if listed(&copy) != listed(&original) {
        return Ok(false);
    }
    for (copy, original) in copy.iter().zip(&original) {
        if fs::read(&copy.2)? != fs::read(&original.2)? {
            return Ok(false);
        }
    }
    Ok(true)
}

type File = (PathBuf, u64, PathBuf);

/// Every file below `root` with its size, in order. `None` when a copy has a
/// link, which an install never makes.
fn files(root: &Path, links: bool) -> Result<Option<Vec<File>>> {
    let mut found = Vec::new();
    for entry in WalkDir::new(root).follow_links(links).sort_by_file_name() {
        let entry = entry?;
        if entry.file_type().is_dir() {
            continue;
        }
        if !entry.file_type().is_file() {
            return Ok(None);
        }
        let relative = entry.path().strip_prefix(root)?.to_path_buf();
        found.push((
            relative,
            entry.metadata()?.len(),
            entry.path().to_path_buf(),
        ));
    }
    Ok(Some(found))
}
