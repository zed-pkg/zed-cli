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
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zed_interfaces::paths::LOCKFILE_FILE;

pub const STAGING_DIR: &str = ".zpkg-staging";
const BACKUPS_DIR: &str = "backups";
/// Below the zed home: one folder per project, one file per transaction.
const RECORDS_DIR: &str = "transactions";

static HOME: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Set the zed home that keeps the records of this process.
pub fn configure(home: &Path) {
    if let Ok(mut configured) = HOME.lock() {
        *configured = Some(home.to_path_buf());
    }
}

#[cfg(not(test))]
fn home() -> Result<PathBuf> {
    if let Some(home) = HOME.lock().ok().and_then(|home| home.clone()) {
        return Ok(home);
    }
    match std::env::var_os("ZED_PKG_HOME").filter(|home| !home.is_empty()) {
        Some(home) => Ok(PathBuf::from(home)),
        None => crate::config::default_zed_home(),
    }
}

/// Unit tests share a process and configure many homes, so they get their own.
#[cfg(test)]
fn home() -> Result<PathBuf> {
    static TEST_HOME: std::sync::LazyLock<tempfile::TempDir> =
        std::sync::LazyLock::new(|| tempfile::tempdir().unwrap());
    Ok(TEST_HOME.path().to_path_buf())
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

        let current_metadata = fs::symlink_metadata(path).ok();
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

    let mut recovered = 0usize;
    for (id, metadata) in &records {
        let root = staging.join(id.to_string());
        // Without its staged files there is nothing to put back, and the
        // project may be a new one at the same path.
        if is_folder(&root)? {
            if metadata.state == State::Active {
                restore(project, &root, metadata)?;
                recovered += 1;
                eprintln!(
                    "recovered interrupted zed transaction {id} in {}",
                    project.display()
                );
            } else {
                fs::remove_dir_all(&root)?;
            }
        }
        forget(&folder.join(format!("{id}.json")));
    }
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
    let mut parent = project.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        parent.push(component);
        match fs::symlink_metadata(&parent) {
            Ok(metadata) => ensure!(
                !metadata.is_symlink(),
                "{} is a link; refusing to change `{}` through it",
                parent.display(),
                relative.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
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
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(folder)
        .with_context(|| format!("creating {}", folder.display()))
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
mod tests {
    use super::*;

    #[test]
    fn rollback_restores_replaced_and_removes_new_paths() {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("tree/old.txt");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "old").unwrap();
        let new = temp.path().join("new.txt");
        {
            let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
            transaction.backup(&temp.path().join("tree")).unwrap();
            transaction.backup(&new).unwrap();
            fs::create_dir_all(temp.path().join("tree")).unwrap();
            fs::write(temp.path().join("tree/new.txt"), "new").unwrap();
            fs::write(&new, "new").unwrap();
        }
        assert_eq!(fs::read_to_string(&old).unwrap(), "old");
        assert!(!new.exists());
        assert!(!temp.path().join(STAGING_DIR).exists());
    }

    #[test]
    fn interrupted_uuid_transaction_is_recovered_on_next_begin() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state");
        fs::write(&path, "before").unwrap();
        let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
        let id = transaction.id();
        assert_eq!(id.get_version(), Some(uuid::Version::Random));
        transaction.backup(&path).unwrap();
        fs::write(&path, "partial").unwrap();
        // Simulate a hard exit: suppress Drop while leaving durable staging.
        std::mem::forget(transaction);

        assert_eq!(recover_pending(temp.path()).unwrap(), 1);
        assert_eq!(fs::read_to_string(path).unwrap(), "before");
    }

    #[test]
    fn commit_keeps_new_value_and_cleans_staging() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state");
        fs::write(&path, "before").unwrap();
        let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
        transaction.backup(&path).unwrap();
        fs::write(&path, "after").unwrap();
        transaction.commit().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), "after");
        assert!(!temp.path().join(STAGING_DIR).exists());
    }

    #[test]
    fn lockfile_checkpoint_stays_visible_and_exact_after_commit() {
        let temp = tempfile::tempdir().unwrap();
        let lock = temp.path().join(LOCKFILE_FILE);
        let original = b"# retained provenance\nversion = 1\n";
        fs::write(&lock, original).unwrap();

        let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
        transaction.backup(&lock).unwrap();
        assert_eq!(fs::read(&lock).unwrap(), original);
        transaction.commit().unwrap();

        assert_eq!(fs::read(&lock).unwrap(), original);
        assert!(!temp.path().join(STAGING_DIR).exists());
    }

    #[test]
    fn lockfile_checkpoint_restores_exact_bytes_after_failed_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let lock = temp.path().join(LOCKFILE_FILE);
        let original = b"# retained provenance\nversion = 1\n";
        fs::write(&lock, original).unwrap();

        {
            let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
            transaction.backup(&lock).unwrap();
            fs::write(&lock, b"version = 999\n").unwrap();
        }

        assert_eq!(fs::read(&lock).unwrap(), original);
        assert!(!temp.path().join(STAGING_DIR).exists());
    }

    /// Leave a transaction as a killed process would, after it staged `path`.
    fn interrupt(project: &Path, path: &Path) -> PathBuf {
        let mut transaction = ProjectTransaction::begin(project).unwrap();
        transaction.backup(path).unwrap();
        let root = transaction.root.clone();
        std::mem::forget(transaction);
        root
    }

    #[test]
    fn staged_files_without_a_record_are_left_alone() {
        let temp = tempfile::tempdir().unwrap();
        let first = temp.path().join("first");
        fs::create_dir(&first).unwrap();
        fs::write(first.join("state"), "before").unwrap();
        interrupt(&first, &first.join("state"));

        // The same files in another folder are not this computer's work.
        let second = temp.path().join("second");
        fs::rename(&first, &second).unwrap();
        fs::write(second.join("state"), "current").unwrap();
        for attempt in [
            recover_pending(&second).map(|_| ()),
            ProjectTransaction::begin(&second).map(|_| ()),
        ] {
            let error = attempt.unwrap_err().to_string();
            assert!(error.contains("did not put there"), "{error}");
        }
        assert_eq!(fs::read(second.join("state")).unwrap(), b"current");
        assert_eq!(
            fs::read_dir(second.join(STAGING_DIR)).unwrap().count(),
            1,
            "the staged files must still be there"
        );
    }

    #[test]
    fn a_new_project_at_the_same_path_is_not_changed() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        interrupt(&project, &project.join("generated"));
        fs::remove_dir_all(&project).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(project.join("generated"), "part of the new project").unwrap();

        assert_eq!(recover_pending(&project).unwrap(), 0);
        assert!(project.join("generated").exists());
        assert!(!records_of(&project).unwrap().exists());
    }

    #[test]
    fn records_are_removed_when_a_transaction_ends() {
        let temp = tempfile::tempdir().unwrap();
        let folder = records_of(temp.path()).unwrap();
        let transaction = ProjectTransaction::begin(temp.path()).unwrap();
        assert_eq!(records(&folder).unwrap().len(), 1);
        transaction.commit().unwrap();
        assert!(!folder.exists());
        drop(ProjectTransaction::begin(temp.path()).unwrap());
        assert!(!folder.exists());
    }

    #[test]
    fn git_and_staging_paths_are_refused() {
        let temp = tempfile::tempdir().unwrap();
        let mut transaction = ProjectTransaction::begin(temp.path()).unwrap();
        for path in [
            ".git/config",
            ".git",
            ".GIT/config",
            "vendor/client/.git/config",
            ".git./config",
            "git~1/config",
            ".zpkg-staging/other",
            "",
        ] {
            assert!(
                transaction.backup(&temp.path().join(path)).is_err(),
                "{path}"
            );
        }
        transaction
            .backup(&temp.path().join(".gitmodules"))
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_changed_through_a_link() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "outside").unwrap();
        let project = temp.path().join("project");
        fs::create_dir_all(project.join("folder")).unwrap();
        symlink(&outside, project.join("link")).unwrap();

        // While staging.
        let mut transaction = ProjectTransaction::begin(&project).unwrap();
        assert!(transaction.backup(&project.join("link/file")).is_err());
        drop(transaction);

        // While restoring: a folder became a link in the meantime.
        interrupt(&project, &project.join("folder/file"));
        fs::remove_dir(project.join("folder")).unwrap();
        symlink(&outside, project.join("folder")).unwrap();
        assert!(recover_pending(&project).is_err());
        assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_staged_files_is_refused() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        for replaced in 0..4 {
            let project = temp.path().join(format!("project-{replaced}"));
            fs::create_dir(&project).unwrap();
            fs::write(project.join("state"), "before").unwrap();
            let root = interrupt(&project, &project.join("state"));
            fs::write(project.join("state"), "current").unwrap();
            let backups = root.join(BACKUPS_DIR);
            let backup = fs::read_dir(&backups).unwrap().next().unwrap().unwrap();
            let place = [
                project.join(STAGING_DIR),
                root.clone(),
                backups.clone(),
                backup.path(),
            ][replaced]
                .clone();
            remove_path(&place).unwrap();
            symlink(&elsewhere, &place).unwrap();

            assert!(recover_pending(&project).is_err(), "{}", place.display());
            assert_eq!(fs::read(project.join("state")).unwrap(), b"current");
        }
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_link_is_restored_as_a_link() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let link = temp.path().join("package");
        symlink("store", &link).unwrap();
        interrupt(temp.path(), &link);
        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(recover_pending(temp.path()).unwrap(), 1);
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("store"));
    }
}
