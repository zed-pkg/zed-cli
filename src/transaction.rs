//! Recoverable project-tree mutations.
//!
//! Each transaction gets a UUID-v4 directory under `.zpkg-staging/`. Before a
//! managed path is changed, its previous value is renamed into that staging
//! directory and recorded in a durable JSON record. Normal errors roll back
//! through `Drop`; a hard exit leaves the record behind and the next Zed
//! lifecycle operation restores it before doing new work.
//!
//! The record is kept in the zed home, never in the project: a project folder
//! can come from anywhere, and only this computer knows what zed was doing in
//! it. Staged files without a record are left alone and stop the operation.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zed_interfaces::paths::LOCKFILE_FILE;

pub const STAGING_DIR: &str = ".zpkg-staging";
const BACKUPS_DIR: &str = "backups";
/// Below the zed home: one folder per project, one file per transaction.
const RECORDS_DIR: &str = "transactions";

static HOME: OnceLock<PathBuf> = OnceLock::new();

/// A CLI process owns a single trusted journal root. A later command cannot
/// redirect an active transaction to another home.
pub fn configure(home: &Path) -> Result<()> {
    ensure!(
        HOME.get_or_init(|| home.to_path_buf()) == home,
        "cannot change transaction home"
    );
    Ok(())
}

#[cfg(not(test))]
fn home() -> Result<PathBuf> {
    if let Some(home) = HOME.get() {
        return Ok(home.clone());
    }
    match std::env::var_os("ZED_PKG_HOME").filter(|home| !home.is_empty()) {
        Some(home) => Ok(PathBuf::from(home)),
        None => crate::config::default_zed_home(),
    }
}

/// Unit tests share a process and configure many homes, so they get their own.
#[cfg(test)]
fn home() -> Result<PathBuf> {
    static TEST_HOME: OnceLock<std::io::Result<tempfile::TempDir>> = OnceLock::new();
    Ok(TEST_HOME
        .get_or_init(tempfile::tempdir)
        .as_ref()
        .map_err(|e| std::io::Error::new(e.kind(), e.to_string()))?
        .path()
        .to_path_buf())
}

/// Where the records of one project are, whatever path it was opened by.
fn records_of(project: &Path) -> Result<PathBuf> {
    let project = fs::canonicalize(project)
        .with_context(|| format!("canonicalizing project root {}", project.display()))?;
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    Ok(home()?.join(RECORDS_DIR).join(hex::encode(digest)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Active,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    relative: PathBuf,
    backup: PathBuf,
    existed: bool,
    /// The value was itself a link, as installed packages often are.
    link: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Metadata {
    id: Uuid,
    /// For a person who reads the record; the folder it is in decides.
    project: String,
    state: State,
    entries: Vec<Entry>,
}

/// A transaction over paths contained by one project.
pub struct ProjectTransaction {
    project: PathBuf,
    root: PathBuf,
    record: PathBuf,
    metadata: Metadata,
    finished: bool,
}

impl ProjectTransaction {
    /// Recover older interrupted operations, then create a fresh UUID-v4
    /// staging directory.
    pub fn begin(project: &Path) -> Result<Self> {
        recover_pending(project)?;
        let id = Uuid::new_v4();
        let root = project.join(STAGING_DIR).join(id.to_string());
        let transaction = Self {
            project: project.to_path_buf(),
            root,
            record: records_of(project)?.join(format!("{id}.json")),
            metadata: Metadata {
                id,
                project: project.display().to_string(),
                state: State::Active,
                entries: Vec::new(),
            },
            finished: false,
        };
        // The record comes first: staged files without one are never touched.
        transaction.save()?;
        fs::create_dir_all(transaction.root.join(BACKUPS_DIR))?;
        Ok(transaction)
    }

    pub fn id(&self) -> Uuid {
        self.metadata.id
    }

    /// Move the current value of a project-relative path into the staging
    /// area. If the path does not exist, recovery records that it must remove
    /// any newly created value.
    ///
    /// The project lockfile is the one managed path that is both a mutable
    /// output during normal resolution and an immutable input during a frozen
    /// install. Its rollback snapshot is therefore copied atomically while the
    /// source remains visible. A non-frozen caller may overwrite it normally;
    /// a frozen caller may commit without rewriting it; and either caller still
    /// gets exact-byte rollback after an error or interrupted process.
    pub fn backup(&mut self, path: &Path) -> Result<()> {
        let relative = project_relative(&self.project, path)?;
        ensure_inside(&self.project, &relative)?;
        if self
            .metadata
            .entries
            .iter()
            .any(|entry| covers(&entry.relative, &relative))
        {
            return Ok(());
        }
        if self
            .metadata
            .entries
            .iter()
            .any(|entry| covers(&relative, &entry.relative))
        {
            bail!(
                "cannot stage parent `{}` after one of its children",
                relative.display()
            );
        }

        self.stage(path, relative)
    }

    fn stage(&mut self, path: &Path, relative: PathBuf) -> Result<()> {
        let current_metadata = match fs::symlink_metadata(path) {
            Ok(meta) => Some(meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let existed = current_metadata.is_some();
        let preserve_source = relative == Path::new(LOCKFILE_FILE)
            && current_metadata
                .as_ref()
                .is_some_and(|metadata| metadata.file_type().is_file());
        let backup = PathBuf::from(BACKUPS_DIR).join(format!(
            "{:04}-{}",
            self.metadata.entries.len(),
            Uuid::new_v4()
        ));
        let entry = Entry {
            relative,
            backup,
            existed,
            link: current_metadata.is_some_and(|metadata| metadata.is_symlink()),
        };
        // Persist intent first. Recovery can distinguish all crash windows by
        // checking which side of the rename/copy exists.
        self.metadata.entries.push(entry.clone());
        self.save()?;
        if existed {
            let backup_path = self.root.join(&entry.backup);
            fs::create_dir_all(backup_path.parent().context("backup parent")?)?;
            if preserve_source {
                copy_file_atomically(path, &backup_path).with_context(|| {
                    format!(
                        "checkpointing immutable transaction input {} as {}",
                        path.display(),
                        backup_path.display()
                    )
                })?;
            } else {
                fs::rename(path, &backup_path).with_context(|| {
                    format!("staging {} as {}", path.display(), backup_path.display())
                })?;
            }
        }
        Ok(())
    }

    /// Make the new tree authoritative and remove the recovery area.
    pub fn commit(mut self) -> Result<()> {
        self.metadata.state = State::Committed;
        self.save()?;
        // Once the committed marker is durable, old backups must never be
        // restored. Cleanup can be retried by recover_pending on the next
        // invocation if an antivirus/indexer temporarily holds a file open.
        self.finished = true;
        if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!(
                "warning: committed transaction {} but could not remove {}: {error}; \
                 the next zed invocation will finish cleanup",
                self.metadata.id,
                self.root.display()
            );
        } else {
            remove_empty_staging_parent(&self.project);
            forget(&self.record);
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let encoded = serde_json::to_vec_pretty(&self.metadata)?;
        let folder = self.record.parent().context("record folder")?;
        create_private_folder(folder)?;
        let temporary = folder.join(format!(".{}", Uuid::new_v4()));
        fs::write(&temporary, encoded)
            .with_context(|| format!("writing {}", temporary.display()))?;
        fs::rename(&temporary, &self.record)
            .with_context(|| format!("writing {}", self.record.display()))?;
        Ok(())
    }

    fn rollback(&mut self) -> Result<()> {
        restore(&self.project, &self.root, &self.metadata)?;
        forget(&self.record);
        self.finished = true;
        Ok(())
    }
}

impl Drop for ProjectTransaction {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.rollback();
        }
    }
}

/// Recover every transaction that zed started in this project on this computer
/// and could not finish.
///
/// Anything else in the staging folder came with the project, or belongs to
/// another zed home. That is an error, and nothing is changed.
pub fn recover_pending(project: &Path) -> Result<usize> {
    let folder = records_of(project)?;
    let records = records(&folder)?;
    let staging = project.join(STAGING_DIR);
    ensure_only_known(&staging, &records)?;

    let recovered = records
        .iter()
        .try_fold(0usize, |count, (id, metadata)| -> Result<usize> {
            let root = staging.join(id.to_string());
            // Without its staged files there is nothing to put back, and the
            // project may be a new one at the same path.
            let active = is_folder(&root)? && metadata.state == State::Active;
            if active {
                restore(project, &root, metadata)?;
                eprintln!(
                    "recovered interrupted zed transaction {id} in {}",
                    project.display()
                );
            } else if metadata.state == State::Committed && is_folder(&root)? {
                fs::remove_dir_all(&root)?;
            }
            forget(&folder.join(format!("{id}.json")));
            Ok(count + usize::from(active))
        })?;
    remove_empty_staging_parent(project);
    Ok(recovered)
}

fn records(folder: &Path) -> Result<BTreeMap<Uuid, Metadata>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", folder.display())),
    };
    let mut records = BTreeMap::new();
    for entry in entries {
        let path = entry?.path();
        let Some(id) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
            .and_then(|name| Uuid::parse_str(name).ok())
        else {
            continue;
        };
        let metadata: Metadata = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("invalid transaction record {}", path.display()))?;
        ensure!(
            metadata.id == id,
            "transaction record {} has another id",
            path.display()
        );
        records.insert(id, metadata);
    }
    Ok(records)
}

/// Refuse staged files that no record of this computer accounts for.
fn ensure_only_known(staging: &Path, records: &BTreeMap<Uuid, Metadata>) -> Result<()> {
    if !is_folder(staging)? {
        return Ok(());
    }
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        // Such as a `.DS_Store`.
        if entry.file_type()?.is_file() {
            continue;
        }
        let known = entry
            .file_name()
            .to_str()
            .and_then(|name| Uuid::parse_str(name).ok())
            .is_some_and(|id| records.contains_key(&id));
        ensure!(
            known,
            "{} holds staged files that this zed did not put there, so nothing was changed. \
             They may have come with the project, or be from an older zed or another \
             ZED_PKG_HOME. Move what you need out of {}, then delete that folder",
            entry.path().display(),
            staging.display()
        );
    }
    Ok(())
}

/// `false` if nothing is there. A link or a file in its place is an error.
fn is_folder(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "{} is not a plain folder; refusing to use it",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn restore(project: &Path, root: &Path, metadata: &Metadata) -> Result<()> {
    // Everything is checked before anything is changed.
    is_folder(&project.join(STAGING_DIR))?;
    is_folder(root)?;
    is_folder(&root.join(BACKUPS_DIR))?;
    for entry in &metadata.entries {
        ensure_inside(project, &entry.relative)?;
        validate_relative(&entry.backup)?;
        ensure!(
            entry.backup.parent() == Some(Path::new(BACKUPS_DIR)),
            "unsafe transaction backup `{}`",
            entry.backup.display()
        );
        let backup = root.join(&entry.backup);
        ensure!(
            entry.link || !fs::symlink_metadata(&backup).is_ok_and(|found| found.is_symlink()),
            "{} was replaced by a link; refusing to restore it",
            backup.display()
        );
    }
    for entry in metadata.entries.iter().rev() {
        let destination = project.join(&entry.relative);
        let backup = root.join(&entry.backup);
        if entry.existed {
            if fs::symlink_metadata(&backup).is_ok() {
                remove_path(&destination)?;
                fs::create_dir_all(destination.parent().context("destination parent")?)?;
                fs::rename(&backup, &destination)?;
            }
            // With no backup, interruption happened before the source rename
            // or before an atomic lockfile checkpoint completed; the original
            // destination is still authoritative.
        } else {
            remove_path(&destination)?;
        }
    }
    fs::remove_dir_all(root)?;
    remove_empty_staging_parent(project);
    Ok(())
}

/// Allow only paths that stay in the project, whatever its files are, and that
/// belong to neither Git nor the staging area.
fn ensure_inside(project: &Path, relative: &Path) -> Result<()> {
    validate_relative(relative)?;
    ensure!(
        !relative.as_os_str().is_empty()
            && !relative.starts_with(STAGING_DIR)
            && !relative
                .components()
                .any(|component| is_git_folder(component.as_os_str())),
        "refusing to transact over `{}`",
        relative.display()
    );
    for ancestor in relative.ancestors().skip(1) {
        let parent = project.join(ancestor);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) => ensure!(
                !metadata.is_symlink(),
                "{} is a link; refusing to change `{}` through it",
                parent.display(),
                relative.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", parent.display()));
            }
        }
    }
    Ok(())
}

/// Also the other spellings that Windows and macOS accept for `.git`.
fn is_git_folder(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    let name = name.trim_end_matches(['.', ' ']);
    name == ".git" || name.starts_with("git~")
}

/// Best effort: a record without staged files is dropped by the next recovery.
fn forget(record: &Path) {
    let _ = fs::remove_file(record);
    if let Some(folder) = record.parent() {
        let _ = fs::remove_dir(folder);
    }
}

fn create_private_folder(folder: &Path) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    #[cfg(unix)]
    let created = fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder);
    #[cfg(not(unix))]
    let created = fs::create_dir_all(folder);
    created.with_context(|| format!("creating {}", folder.display()))
}

fn project_relative(project: &Path, path: &Path) -> Result<PathBuf> {
    let relative = path.strip_prefix(project).with_context(|| {
        format!(
            "transaction path {} is outside project {}",
            path.display(),
            project.display()
        )
    })?;
    Ok(relative.to_path_buf())
}

fn validate_relative(path: &Path) -> Result<()> {
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!("unsafe transaction-relative path `{}`", path.display());
    }
    Ok(())
}

fn covers(parent: &Path, child: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

fn copy_file_atomically(source: &Path, destination: &Path) -> Result<()> {
    let file_name = destination
        .file_name()
        .context("transaction backup has no filename")?
        .to_string_lossy();
    let temporary = destination.with_file_name(format!(".{file_name}.{}", Uuid::new_v4()));
    fs::copy(source, &temporary)?;
    fs::rename(&temporary, destination)?;
    Ok(())
}

fn remove_path(path: &Path) -> Result<()> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if metadata.file_type().is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn remove_empty_staging_parent(project: &Path) {
    let _ = fs::remove_dir(project.join(STAGING_DIR));
}

#[cfg(test)]
mod tests;
