
use super::*;

#[test]
fn rollback_restores_replaced_and_removes_new_paths() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let old = temp.path().join("tree/old.txt");
    fs::create_dir_all(old.parent().context("missing parent")?)?;
    fs::write(&old, "old")?;
    let new = temp.path().join("new.txt");
    {
        let mut transaction = ProjectTransaction::begin(temp.path())?;
        transaction.backup(&temp.path().join("tree"))?;
        transaction.backup(&new)?;
        fs::create_dir_all(temp.path().join("tree"))?;
        fs::write(temp.path().join("tree/new.txt"), "new")?;
        fs::write(&new, "new")?;
    }
    assert_eq!(fs::read_to_string(&old)?, "old");
    assert!(!new.exists());
    assert!(!temp.path().join(STAGING_DIR).exists());
    Ok(())
}

#[test]
fn interrupted_uuid_transaction_is_recovered_on_next_begin() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("state");
    fs::write(&path, "before")?;
    let mut transaction = ProjectTransaction::begin(temp.path())?;
    let id = transaction.id();
    assert_eq!(id.get_version(), Some(uuid::Version::Random));
    transaction.backup(&path)?;
    fs::write(&path, "partial")?;
    // Simulate a hard exit: suppress Drop while leaving durable staging.
    std::mem::forget(transaction);

    assert_eq!(recover_pending(temp.path())?, 1);
    assert_eq!(fs::read_to_string(path)?, "before");
    Ok(())
}

#[test]
fn commit_keeps_new_value_and_cleans_staging() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("state");
    fs::write(&path, "before")?;
    let mut transaction = ProjectTransaction::begin(temp.path())?;
    transaction.backup(&path)?;
    fs::write(&path, "after")?;
    transaction.commit()?;
    assert_eq!(fs::read_to_string(path)?, "after");
    assert!(!temp.path().join(STAGING_DIR).exists());
    Ok(())
}

#[test]
fn lockfile_checkpoint_stays_visible_and_exact_after_commit() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let lock = temp.path().join(LOCKFILE_FILE);
    let original = b"# retained provenance\nversion = 1\n";
    fs::write(&lock, original)?;

    let mut transaction = ProjectTransaction::begin(temp.path())?;
    transaction.backup(&lock)?;
    assert_eq!(fs::read(&lock)?, original);
    transaction.commit()?;

    assert_eq!(fs::read(&lock)?, original);
    assert!(!temp.path().join(STAGING_DIR).exists());
    Ok(())
}

#[test]
fn lockfile_checkpoint_restores_exact_bytes_after_failed_rewrite() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let lock = temp.path().join(LOCKFILE_FILE);
    let original = b"# retained provenance\nversion = 1\n";
    fs::write(&lock, original)?;

    {
        let mut transaction = ProjectTransaction::begin(temp.path())?;
        transaction.backup(&lock)?;
        fs::write(&lock, b"version = 999\n")?;
    }

    assert_eq!(fs::read(&lock)?, original);
    assert!(!temp.path().join(STAGING_DIR).exists());
    Ok(())
}

/// Leave a transaction as a killed process would, after it staged `path`.
fn interrupt(project: &Path, path: &Path) -> Result<PathBuf> {
    let mut transaction = ProjectTransaction::begin(project)?;
    transaction.backup(path)?;
    let root = transaction.root.clone();
    std::mem::forget(transaction);
    Ok(root)
}

#[test]
fn staged_files_without_a_record_are_left_alone() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let first = temp.path().join("first");
    fs::create_dir(&first)?;
    fs::write(first.join("state"), "before")?;
    interrupt(&first, &first.join("state"))?;

    // The same files in another folder are not this computer's work.
    let second = temp.path().join("second");
    fs::rename(&first, &second)?;
    fs::write(second.join("state"), "current")?;
    for attempt in [
        recover_pending(&second).map(|_| ()),
        ProjectTransaction::begin(&second).map(|_| ()),
    ] {
        let error = attempt.unwrap_err().to_string();
        assert!(error.contains("did not put there"), "{error}");
    }
    assert_eq!(fs::read(second.join("state"))?, b"current");
    assert_eq!(
        fs::read_dir(second.join(STAGING_DIR))?.count(),
        1,
        "the staged files must still be there"
    );
    Ok(())
}

#[test]
fn a_new_project_at_the_same_path_is_not_changed() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let project = temp.path().join("project");
    fs::create_dir(&project)?;
    interrupt(&project, &project.join("generated"))?;
    fs::remove_dir_all(&project)?;
    fs::create_dir(&project)?;
    fs::write(project.join("generated"), "part of the new project")?;

    assert_eq!(recover_pending(&project)?, 0);
    assert!(project.join("generated").exists());
    assert!(!records_of(&project)?.exists());
    Ok(())
}

#[test]
fn records_are_removed_when_a_transaction_ends() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let folder = records_of(temp.path())?;
    let transaction = ProjectTransaction::begin(temp.path())?;
    assert_eq!(records(&folder)?.len(), 1);
    transaction.commit()?;
    assert!(!folder.exists());
    drop(ProjectTransaction::begin(temp.path())?);
    assert!(!folder.exists());
    Ok(())
}

#[test]
fn git_and_staging_paths_are_refused() -> Result<()> {
    let temp = tempfile::tempdir()?;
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
            ProjectTransaction::begin(temp.path())?
                .backup(&temp.path().join(path))
                .is_err(),
            "{path}"
        );
    }
    ProjectTransaction::begin(temp.path())?.backup(&temp.path().join(".gitmodules"))?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn nothing_is_changed_through_a_link() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let outside = temp.path().join("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("file"), "outside")?;
    let project = temp.path().join("project");
    fs::create_dir_all(project.join("folder"))?;
    symlink(&outside, project.join("link"))?;

    // While staging.
    assert!(
        ProjectTransaction::begin(&project)?
            .backup(&project.join("link/file"))
            .is_err()
    );

    // While restoring: a folder became a link in the meantime.
    interrupt(&project, &project.join("folder/file"))?;
    fs::remove_dir(project.join("folder"))?;
    symlink(&outside, project.join("folder"))?;
    assert!(recover_pending(&project).is_err());
    assert_eq!(fs::read(outside.join("file"))?, b"outside");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_link_in_place_of_staged_files_is_refused() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir(&elsewhere)?;
    for replaced in 0..4 {
        let project = temp.path().join(format!("project-{replaced}"));
        fs::create_dir(&project)?;
        fs::write(project.join("state"), "before")?;
        let root = interrupt(&project, &project.join("state"))?;
        fs::write(project.join("state"), "current")?;
        let backups = root.join(BACKUPS_DIR);
        let backup = fs::read_dir(&backups)?.next().context("no backup")??;
        let place = [
            project.join(STAGING_DIR),
            root.clone(),
            backups.clone(),
            backup.path(),
        ][replaced]
            .clone();
        remove_path(&place)?;
        symlink(&elsewhere, &place)?;

        assert!(recover_pending(&project).is_err(), "{}", place.display());
        assert_eq!(fs::read(project.join("state"))?, b"current");
    }
    assert_eq!(fs::read_dir(&elsewhere)?.count(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_staged_link_is_restored_as_a_link() -> Result<()> {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir()?;
    let link = temp.path().join("package");
    symlink("store", &link)?;
    interrupt(temp.path(), &link)?;
    assert!(fs::symlink_metadata(&link).is_err());
    assert_eq!(recover_pending(temp.path())?, 1);
    assert_eq!(fs::read_link(&link)?, Path::new("store"));
    Ok(())
}
