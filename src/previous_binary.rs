//! A way back from `zed self-update`.
//!
//! Before an update may replace the running program, a copy of it is kept in
//! `.previous-zed` beside the program. `zed self-update --rollback` puts the
//! most recent copy of another version back, without a network. The program
//! being replaced is kept too, so a rollback can itself be undone.
//!
//! The copies are beside the program, not in the zed home, because a rollback
//! runs them: whoever can write there could already replace zed itself, while
//! the zed home may belong to somebody else, as it can under `sudo`. For the
//! same reason the folder and each copy must be private to the current user.
//!
//! The file name of a copy records its version and SHA-256. That finds damage;
//! it says nothing about who made the copy.
//!
//! A `zed-binary` beside zed is kept and put back in the same way.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use zed_interfaces::manifest::is_sha256_hex;

const DIRECTORY: &str = ".previous-zed";
/// Enough for the version before this one, and the one before that.
const KEEP: usize = 3;
const LEFTOVER_AGE: Duration = Duration::from_secs(60 * 60);
/// Arguments with which `self-update` never replaces the program.
const READ_ONLY: [&str; 4] = ["--check", "--dry-run", "--help", "-h"];

/// A program of the release archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Program {
    Zed,
    ZedBinary,
}

impl Program {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Zed => "zed",
            Self::ZedBinary => "zed-binary",
        }
    }

    pub(crate) const fn file_name(self) -> &'static str {
        match (self, cfg!(windows)) {
            (Self::Zed, true) => "zed.exe",
            (Self::ZedBinary, true) => "zed-binary.exe",
            (_, false) => self.name(),
        }
    }
}

pub(crate) fn is_read_only(options: &[OsString]) -> bool {
    options
        .iter()
        .any(|option| READ_ONLY.iter().any(|known| option == known))
}

pub(crate) fn is_rollback(options: &[OsString]) -> bool {
    options.iter().any(|option| option == "--rollback")
}

/// Handle the part of `zed self-update` that belongs to zed itself. `None`
/// means that the shared updater should continue.
pub(crate) fn before_update(args: &[OsString], version: &str) -> Option<Result<i32>> {
    let options = args.get(2..).unwrap_or_default();
    if is_rollback(options) {
        return Some(rollback_command(options, version).map(|()| 0));
    }
    if !is_read_only(options)
        && let Err(error) = keep_running_program(version)
    {
        // Updating may be the only way to repair an installation, so a full
        // or read-only home directory must not prevent it.
        eprintln!(
            "warning: could not keep a copy of zed {version}, so `zed self-update --rollback` \
             will not bring it back: {error:#}"
        );
    }
    None
}

fn rollback_command(options: &[OsString], version: &str) -> Result<()> {
    ensure!(
        options.len() == 1,
        "`--rollback` cannot be combined with other self-update arguments"
    );
    let exe = running_program()?;
    let directory = directory_beside(&exe)?;
    let copy = newest_other_version(&directory, Program::Zed, version)?.with_context(|| {
        format!(
            "no other version of zed is kept in {}; to install a specific one, run `zed self-update VERSION`",
            directory.display()
        )
    })?;

    let staging = tempfile::tempdir_in(&directory).context("creating a staging directory")?;
    let staged = staging.path().join(Program::Zed.file_name());
    stage(&copy, &staged)?;
    ensure_reports_version(&staged, &copy.version)?;

    keep(&directory, &exe, Program::Zed, version)?;
    replace(&exe, &staged).with_context(|| format!("replacing {}", exe.display()))?;
    println!("zed {version} replaced by zed {}", copy.version);
    crate::companion_program::roll_back_beside(&exe, &directory, &copy.version);
    Ok(())
}

/// Replace the program at `exe`, which has its links resolved already.
#[cfg(unix)]
fn replace(exe: &Path, staged: &Path) -> Result<()> {
    let permissions = fs::metadata(exe)?.permissions();
    let folder = exe.parent().context("the running zed has no folder")?;
    let new = tempfile::Builder::new()
        .prefix(".zed-new-")
        .tempfile_in(folder)?;
    fs::copy(staged, new.path())?;
    fs::set_permissions(new.path(), permissions)?;
    new.as_file().sync_all()?;
    new.persist(exe)?;
    Ok(())
}

/// Windows can't replace a running program directly.
#[cfg(not(unix))]
fn replace(_exe: &Path, staged: &Path) -> Result<()> {
    self_replace::self_replace(staged)?;
    Ok(())
}

fn keep_running_program(version: &str) -> Result<()> {
    let exe = running_program()?;
    keep(&directory_beside(&exe)?, &exe, Program::Zed, version)
}

/// Keep a copy of a program in the folder beside it.
pub(crate) fn keep_beside(path: &Path, program: Program, version: &semver::Version) -> Result<()> {
    keep(
        &directory_beside(path)?,
        path,
        program,
        &version.to_string(),
    )
}

/// The checked contents of the last kept copy with this version.
pub(crate) fn read_kept(
    directory: &Path,
    program: Program,
    version: &semver::Version,
) -> Result<Option<Vec<u8>>> {
    copies(directory, program)?
        .into_iter()
        .find(|copy| copy.version == *version)
        .map(|copy| read_unchanged(&copy))
        .transpose()
}

/// The program itself, also when it was started through a link.
pub(crate) fn running_program() -> Result<PathBuf> {
    env::current_exe()
        .and_then(fs::canonicalize)
        .context("locating the running zed")
}

fn directory_beside(program: &Path) -> Result<PathBuf> {
    let folder = program.parent().context("the running zed has no folder")?;
    Ok(folder.join(DIRECTORY))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeptCopy {
    path: PathBuf,
    version: semver::Version,
    sha256: String,
    kept_at: SystemTime,
}

/// `<program>-<version>-<sha256>`. The hash has a fixed length, so a version
/// that contains `-` stays unambiguous. A copy of `zed-binary` is not one of
/// zed, because `binary-…` is not a version.
fn parse_name(program: Program, name: &str) -> Option<(semver::Version, String)> {
    let (version, sha256) = name
        .strip_prefix(program.name())?
        .strip_prefix('-')?
        .rsplit_once('-')?;
    if !is_sha256_hex(sha256) {
        return None;
    }
    Some((semver::Version::parse(version).ok()?, sha256.to_owned()))
}

/// Every copy of a program in the directory, the most recently kept one first.
fn copies(directory: &Path, program: Program) -> Result<Vec<KeptCopy>> {
    if !is_private_directory(directory)? {
        return Ok(Vec::new());
    }
    let entries =
        fs::read_dir(directory).with_context(|| format!("reading {}", directory.display()))?;
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        // Not following links: a copy is always a plain file made by `keep`.
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_file() {
            continue;
        }
        if let Some((version, sha256)) = entry
            .file_name()
            .to_str()
            .and_then(|name| parse_name(program, name))
        {
            found.push(KeptCopy {
                path: entry.path(),
                version,
                sha256,
                kept_at: metadata.modified()?,
            });
        }
    }
    found.sort_by(|left, right| {
        right
            .kept_at
            .cmp(&left.kept_at)
            .then_with(|| right.version.cmp(&left.version))
    });
    Ok(found)
}

fn newest_other_version(
    directory: &Path,
    program: Program,
    current: &str,
) -> Result<Option<KeptCopy>> {
    let current = semver::Version::parse(current).context("reading the version of this zed")?;
    Ok(copies(directory, program)?
        .into_iter()
        .find(|copy| copy.version != current))
}

fn keep(directory: &Path, path: &Path, program: Program, version: &str) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    create_private_directory(directory)?;
    remove_leftovers(directory)?;

    // Written under a temporary name first, so an interrupted copy is never
    // mistaken for a complete one.
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("writing to {}", directory.display()))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    let destination = directory.join(format!("{}-{version}-{sha256}", program.name()));
    file.persist(&destination)
        .with_context(|| format!("writing {}", destination.display()))?;

    for old in copies(directory, program)?.into_iter().skip(KEEP) {
        fs::remove_file(&old.path).with_context(|| format!("removing {}", old.path.display()))?;
    }
    Ok(())
}

/// Remove what an update or rollback left behind when it was killed. One that
/// may still be running is left alone.
fn remove_leftovers(directory: &Path) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        let old = metadata.modified()?.elapsed().unwrap_or_default() > LEFTOVER_AGE;
        if !old || !entry.file_name().as_encoded_bytes().starts_with(b".tmp") {
            continue;
        }
        if metadata.is_dir() {
            fs::remove_dir_all(entry.path())
        } else {
            fs::remove_file(entry.path())
        }
        .with_context(|| format!("removing {}", entry.path().display()))?;
    }
    Ok(())
}

/// Create the directory, or accept an existing one that is safe to use. An
/// unsafe one is refused before anything about it is changed.
fn create_private_directory(directory: &Path) -> Result<()> {
    if is_private_directory(directory)? {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(directory)
        .with_context(|| format!("creating {}", directory.display()))
}

/// `false` if there is nothing at this path, an error if it can't be trusted.
fn is_private_directory(directory: &Path) -> Result<bool> {
    // Not following a link: it would let somebody else choose the directory.
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", directory.display()));
        }
    };
    ensure!(
        metadata.is_dir(),
        "{} is not a folder; refusing to use it",
        directory.display()
    );
    ensure_private(directory, &metadata)?;
    Ok(true)
}

/// Only the current user may own or write what a rollback runs.
#[cfg(unix)]
fn ensure_private(path: &Path, metadata: &fs::Metadata) -> Result<()> {
    ensure_private_to(path, metadata, rustix::process::geteuid().as_raw())
}

#[cfg(unix)]
fn ensure_private_to(path: &Path, metadata: &fs::Metadata, user: u32) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    ensure!(
        metadata.uid() == user,
        "{} belongs to another user; refusing to use it",
        path.display()
    );
    ensure!(
        metadata.mode() & 0o022 == 0,
        "{} can be changed by other users; refusing to use it",
        path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)]
fn ensure_private(_path: &Path, _metadata: &fs::Metadata) -> Result<()> {
    Ok(())
}

/// Read a copy through one handle, so the file that was checked is the file
/// that is read.
fn read_private(path: &Path) -> Result<Vec<u8>> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        // Not waiting either, in case it is a pipe.
        options.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits().cast_signed());
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "{} is not a plain file; refusing to install it",
        path.display()
    );
    ensure_private(path, &metadata)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(bytes)
}

fn read_unchanged(copy: &KeptCopy) -> Result<Vec<u8>> {
    let bytes = read_private(&copy.path)?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    ensure!(
        actual == copy.sha256,
        "{} has changed since it was kept; refusing to install it",
        copy.path.display()
    );
    Ok(bytes)
}

/// Write the checked bytes themselves, so what runs is what was checked.
fn stage(copy: &KeptCopy, staged: &Path) -> Result<()> {
    let bytes = read_unchanged(copy)?;
    fs::write(staged, bytes).with_context(|| format!("writing {}", staged.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staged, fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

fn ensure_reports_version(program: &Path, expected: &semver::Version) -> Result<()> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .context("starting the kept copy of zed")?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || text.split_whitespace().last() != Some(&expected.to_string()) {
        bail!(
            "the kept copy of zed {expected} does not run on this computer; nothing was replaced"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(directory: &Path) -> Vec<String> {
        copies(directory, Program::Zed)
            .unwrap()
            .into_iter()
            .map(|copy| copy.version.to_string())
            .collect()
    }

    fn keep_at(directory: &Path, version: &str, contents: &[u8], seconds: u64) -> PathBuf {
        let program = directory.with_file_name("program");
        fs::write(&program, contents).unwrap();
        keep(directory, &program, Program::Zed, version).unwrap();
        let path = copies(directory, Program::Zed)
            .unwrap()
            .into_iter()
            .find(|copy| copy.version.to_string() == version)
            .unwrap()
            .path;
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(time)
            .unwrap();
        path
    }

    #[test]
    fn names_are_read_back_including_pre_releases() {
        let sha256 = "a".repeat(64);
        let (version, hash) =
            parse_name(Program::Zed, &format!("zed-0.4.0-rc.1-{sha256}")).unwrap();
        assert_eq!(version.to_string(), "0.4.0-rc.1");
        assert_eq!(hash, sha256);
        for name in ["zed", "zed-0.4.0", "zed-0.4.0-abc", ".tmpAbc", "zed-x-aaaa"] {
            assert!(parse_name(Program::Zed, name).is_none(), "{name}");
        }
    }

    #[test]
    fn copies_of_the_two_programs_are_kept_apart() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        let program = root.path().join("program");
        keep_at(&directory, "0.3.0", b"zed three", 1);
        for version in ["0.1.0", "0.2.0", "0.3.0", "0.4.0"] {
            fs::write(&program, version).unwrap();
            keep(&directory, &program, Program::ZedBinary, version).unwrap();
        }
        assert_eq!(kept(&directory), ["0.3.0"]);
        assert_eq!(copies(&directory, Program::ZedBinary).unwrap().len(), KEEP);
        let read = |version: &str| {
            let version = semver::Version::parse(version).unwrap();
            read_kept(&directory, Program::ZedBinary, &version).unwrap()
        };
        assert_eq!(read("0.3.0").as_deref(), Some(b"0.3.0".as_slice()));
        assert_eq!(read("0.1.0"), None);
    }

    #[test]
    fn rollback_picks_the_last_other_version_not_the_highest() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        keep_at(&directory, "0.5.0", b"five", 1);
        keep_at(&directory, "0.3.0", b"three", 2);
        keep_at(&directory, "0.4.0", b"four", 3);
        let copy = newest_other_version(&directory, Program::Zed, "0.4.0")
            .unwrap()
            .unwrap();
        assert_eq!(copy.version.to_string(), "0.3.0");
    }

    #[test]
    fn nothing_to_go_back_to_is_not_an_error() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        assert!(
            newest_other_version(&directory, Program::Zed, "0.3.0")
                .unwrap()
                .is_none()
        );
        keep_at(&directory, "0.3.0", b"three", 1);
        assert!(
            newest_other_version(&directory, Program::Zed, "0.3.0")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn only_the_latest_copies_are_kept() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        for (index, version) in ["0.1.0", "0.2.0", "0.3.0", "0.4.0"].iter().enumerate() {
            keep_at(&directory, version, version.as_bytes(), index as u64);
        }
        assert_eq!(kept(&directory), ["0.4.0", "0.3.0", "0.2.0"]);
    }

    #[test]
    fn files_of_a_killed_update_are_removed_later() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        keep_at(&directory, "0.3.0", b"three", 1);
        let (old, recent) = (directory.join(".tmpOld"), directory.join(".tmpNew"));
        fs::write(&recent, b"part").unwrap();
        let long_ago = SystemTime::now() - LEFTOVER_AGE * 2;
        fs::File::create(&old)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        keep_at(&directory, "0.4.0", b"four", 2);
        assert!(!old.exists());
        assert!(recent.exists());
        assert_eq!(kept(&directory), ["0.4.0", "0.3.0"]);
    }

    #[test]
    fn a_changed_copy_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        let path = keep_at(&directory, "0.3.0", b"three", 1);
        fs::write(&path, b"something else").unwrap();
        let copy = newest_other_version(&directory, Program::Zed, "0.4.0")
            .unwrap()
            .unwrap();
        let staged = root.path().join("staged");
        let error = stage(&copy, &staged).unwrap_err().to_string();
        assert!(error.contains("has changed since it was kept"), "{error}");
        assert!(!staged.exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_ignored_and_the_directory_is_private() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        keep_at(&directory, "0.4.0", b"four", 1);
        let outside = root.path().join("outside");
        fs::write(&outside, b"three").unwrap();
        let sha256 = format!("{:x}", Sha256::digest(b"three"));
        symlink(&outside, directory.join(format!("zed-0.3.0-{sha256}"))).unwrap();
        assert!(
            newest_other_version(&directory, Program::Zed, "0.4.0")
                .unwrap()
                .is_none()
        );
        let mode = fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_others_control_is_refused_and_left_alone() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let program = root.path().join("program");
        fs::write(&program, b"three").unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        let link = root.path().join("link");
        symlink(&target, &link).unwrap();

        let shared = root.path().join("shared");
        keep_at(&shared, "0.3.0", b"three", 1);
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o770)).unwrap();

        for (directory, before) in [(&link, 0o755), (&shared, 0o770)] {
            assert!(keep(directory, &program, Program::Zed, "0.4.0").is_err());
            assert!(newest_other_version(directory, Program::Zed, "0.4.0").is_err());
            assert_eq!(mode(directory), before);
        }
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_others_control_is_refused() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        let path = keep_at(&directory, "0.3.0", b"three", 1);
        let copy = newest_other_version(&directory, Program::Zed, "0.4.0")
            .unwrap()
            .unwrap();
        let staged = root.path().join("staged");

        fs::set_permissions(&path, fs::Permissions::from_mode(0o620)).unwrap();
        assert!(stage(&copy, &staged).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let metadata = fs::metadata(&path).unwrap();
        assert!(ensure_private_to(&path, &metadata, metadata.uid()).is_ok());
        assert!(ensure_private_to(&path, &metadata, metadata.uid() + 1).is_err());

        // Replaced by a link after it was found.
        let moved = root.path().join("moved");
        fs::rename(&path, &moved).unwrap();
        symlink(&moved, &path).unwrap();
        assert!(stage(&copy, &staged).is_err());
        assert!(!staged.exists());
    }
}
