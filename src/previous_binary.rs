//! A way back from `zed self-update`.
//!
//! Before an update may replace the running program, a copy of it is kept in
//! `<zed home>/previous-zed`. `zed self-update --rollback` puts the most recent
//! copy of another version back, without a network. The program being replaced
//! is kept too, so a rollback can itself be undone.
//!
//! The file name of a copy records its version and SHA-256. A copy that no
//! longer matches either is never installed.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use zed_interfaces::manifest::is_sha256_hex;

const DIRECTORY: &str = "previous-zed";
/// Enough for the version before this one, and the one before that.
const KEEP: usize = 3;
/// Arguments with which `self-update` never replaces the program.
const READ_ONLY: [&str; 4] = ["--check", "--dry-run", "--help", "-h"];

/// Handle the part of `zed self-update` that belongs to zed itself. `None`
/// means that the shared updater should continue.
pub(crate) fn before_update(args: &[OsString], version: &str) -> Option<Result<i32>> {
    let options = args.get(2..).unwrap_or_default();
    if options.iter().any(|option| option == "--rollback") {
        return Some(rollback_command(options, version).map(|()| 0));
    }
    if !options
        .iter()
        .any(|option| READ_ONLY.iter().any(|known| option == known))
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
    let directory = directory()?;
    let copy = newest_other_version(&directory, version)?.with_context(|| {
        format!(
            "no other version of zed is kept in {}; to install a specific one, run `zed self-update VERSION`",
            directory.display()
        )
    })?;

    let exe = env::current_exe().context("locating the running zed")?;
    let staging = tempfile::tempdir().context("creating a staging directory")?;
    let staged = staging.path().join(program_name());
    stage(&copy, &staged)?;
    ensure_reports_version(&staged, &copy.version)?;

    keep(&directory, &exe, version)?;
    self_replace::self_replace(&staged).with_context(|| format!("replacing {}", exe.display()))?;
    println!("zed {version} replaced by zed {}", copy.version);
    Ok(())
}

fn keep_running_program(version: &str) -> Result<()> {
    let exe = env::current_exe().context("locating the running zed")?;
    keep(&directory()?, &exe, version)
}

fn directory() -> Result<PathBuf> {
    let home = match env::var_os("ZED_PKG_HOME").filter(|home| !home.is_empty()) {
        Some(home) => PathBuf::from(home),
        None => crate::config::default_zed_home()?,
    };
    Ok(home.join(DIRECTORY))
}

fn program_name() -> &'static str {
    if cfg!(windows) { "zed.exe" } else { "zed" }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeptCopy {
    path: PathBuf,
    version: semver::Version,
    sha256: String,
    kept_at: SystemTime,
}

/// `zed-<version>-<sha256>`. The hash has a fixed length, so a version that
/// contains `-` stays unambiguous.
fn parse_name(name: &str) -> Option<(semver::Version, String)> {
    let (version, sha256) = name.strip_prefix("zed-")?.rsplit_once('-')?;
    if !is_sha256_hex(sha256) {
        return None;
    }
    Some((semver::Version::parse(version).ok()?, sha256.to_owned()))
}

/// Every copy in the directory, the most recently kept one first.
fn copies(directory: &Path) -> Result<Vec<KeptCopy>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", directory.display()));
        }
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        // Not following links: a copy is always a plain file made by `keep`.
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_file() {
            continue;
        }
        if let Some((version, sha256)) = entry.file_name().to_str().and_then(parse_name) {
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

fn newest_other_version(directory: &Path, current: &str) -> Result<Option<KeptCopy>> {
    let current = semver::Version::parse(current).context("reading the version of this zed")?;
    Ok(copies(directory)?
        .into_iter()
        .find(|copy| copy.version != current))
}

fn keep(directory: &Path, program: &Path, version: &str) -> Result<()> {
    let bytes = fs::read(program).with_context(|| format!("reading {}", program.display()))?;
    let sha256 = format!("{:x}", Sha256::digest(&bytes));
    create_private_directory(directory)?;

    // Written under a temporary name first, so an interrupted copy is never
    // mistaken for a complete one.
    let mut file = tempfile::NamedTempFile::new_in(directory)
        .with_context(|| format!("writing to {}", directory.display()))?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    let destination = directory.join(format!("zed-{version}-{sha256}"));
    file.persist(&destination)
        .with_context(|| format!("writing {}", destination.display()))?;

    for old in copies(directory)?.into_iter().skip(KEEP) {
        fs::remove_file(&old.path).with_context(|| format!("removing {}", old.path.display()))?;
    }
    Ok(())
}

fn create_private_directory(directory: &Path) -> Result<()> {
    fs::create_dir_all(directory).with_context(|| format!("creating {}", directory.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("protecting {}", directory.display()))?;
    }
    Ok(())
}

/// Write the checked bytes themselves, so what runs is what was checked.
fn stage(copy: &KeptCopy, staged: &Path) -> Result<()> {
    let bytes = fs::read(&copy.path).with_context(|| format!("reading {}", copy.path.display()))?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    ensure!(
        actual == copy.sha256,
        "{} has changed since it was kept; refusing to install it",
        copy.path.display()
    );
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
    use std::time::Duration;

    fn kept(directory: &Path) -> Vec<String> {
        copies(directory)
            .unwrap()
            .into_iter()
            .map(|copy| copy.version.to_string())
            .collect()
    }

    fn keep_at(directory: &Path, version: &str, contents: &[u8], seconds: u64) -> PathBuf {
        let program = directory.with_file_name("program");
        fs::write(&program, contents).unwrap();
        keep(directory, &program, version).unwrap();
        let path = copies(directory)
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
        let (version, hash) = parse_name(&format!("zed-0.4.0-rc.1-{sha256}")).unwrap();
        assert_eq!(version.to_string(), "0.4.0-rc.1");
        assert_eq!(hash, sha256);
        for name in ["zed", "zed-0.4.0", "zed-0.4.0-abc", ".tmpAbc", "zed-x-aaaa"] {
            assert!(parse_name(name).is_none(), "{name}");
        }
    }

    #[test]
    fn rollback_picks_the_last_other_version_not_the_highest() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        keep_at(&directory, "0.5.0", b"five", 1);
        keep_at(&directory, "0.3.0", b"three", 2);
        keep_at(&directory, "0.4.0", b"four", 3);
        let copy = newest_other_version(&directory, "0.4.0").unwrap().unwrap();
        assert_eq!(copy.version.to_string(), "0.3.0");
    }

    #[test]
    fn nothing_to_go_back_to_is_not_an_error() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        assert!(newest_other_version(&directory, "0.3.0").unwrap().is_none());
        keep_at(&directory, "0.3.0", b"three", 1);
        assert!(newest_other_version(&directory, "0.3.0").unwrap().is_none());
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
    fn a_changed_copy_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join(DIRECTORY);
        let path = keep_at(&directory, "0.3.0", b"three", 1);
        fs::write(&path, b"something else").unwrap();
        let copy = newest_other_version(&directory, "0.4.0").unwrap().unwrap();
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
        assert!(newest_other_version(&directory, "0.4.0").unwrap().is_none());
        let mode = fs::metadata(&directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
