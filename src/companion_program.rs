//! Keep `zed-binary` at the version of `zed`.
//!
//! A release archive holds both programs, but the shared updater replaces only
//! the one that is running. Whoever unpacked both would keep an old
//! `zed-binary` after `zed self-update`. So if it is beside zed, it is brought
//! to the version that zed has after the update. This also repairs one that an
//! earlier update left behind.
//!
//! The shared updater ends the process, so it runs as a child here. Without a
//! `zed-binary` beside zed nothing of this happens.

use std::ffi::OsString;
use std::fs;
use std::io::{IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use semver::Version;

use crate::previous_binary::{self, Program};
use crate::update;

/// Internal command that updates zed and leaves `zed-binary` alone.
pub(crate) const UPDATE_ZED_ONLY: &str = "self-update-zed-only";

/// Update zed and then `zed-binary`. `None` means that there is nothing to do
/// here and that the shared updater should simply run.
pub(crate) fn update_both(args: &[OsString]) -> Option<Result<i32>> {
    let options = args.get(2..).unwrap_or_default();
    if previous_binary::is_read_only(options) || previous_binary::is_rollback(options) {
        return None;
    }
    // Found before the update: Linux reports the path of a replaced program
    // as deleted.
    let zed = previous_binary::running_program().ok()?;
    let companion = Companion::beside(&zed)?;
    Some(update_zed_then(&zed, &companion, options))
}

fn update_zed_then(zed: &Path, companion: &Companion, options: &[OsString]) -> Result<i32> {
    let before = reported_version(zed, Program::Zed);
    let status = Command::new(zed)
        .arg(UPDATE_ZED_ONLY)
        .args(options)
        .status()
        .context("starting the update of zed")?;
    if !status.success() {
        return Ok(status.code().unwrap_or(1));
    }

    let wanted = reported_version(zed, Program::Zed).context("reading the version of zed")?;
    if companion.version == wanted {
        return Ok(0);
    }
    // An update of zed was already agreed to. If there was none, nobody has
    // been asked yet.
    if before.as_ref() == Some(&wanted) && asks_first(options) && !confirm(companion, &wanted)? {
        return Ok(0);
    }
    companion
        .replace_with(
            &wanted,
            &download(&wanted).with_context(|| still_old(companion))?,
        )
        .with_context(|| still_old(companion))?;
    report(
        options,
        &format!("Updated zed-binary {} -> {wanted}", companion.version),
    );
    Ok(0)
}

fn still_old(companion: &Companion) -> String {
    format!(
        "zed-binary is still {}; run `zed self-update` again to retry",
        companion.version
    )
}

/// After a rollback of zed to `wanted`, put the matching `zed-binary` back
/// too. Like the rollback itself this needs no network.
pub(crate) fn roll_back_beside(zed: &Path, directory: &Path, wanted: &Version) {
    let Some(companion) = Companion::beside(zed) else {
        return;
    };
    if companion.version == *wanted {
        return;
    }
    match companion.restore(directory, wanted) {
        Ok(()) => println!("zed-binary {} replaced by {wanted}", companion.version),
        Err(error) => eprintln!(
            "warning: zed-binary is still {}: {error:#}; `zed self-update {wanted}` downloads \
             the matching one",
            companion.version
        ),
    }
}

#[derive(Debug)]
struct Companion {
    path: PathBuf,
    version: Version,
}

impl Companion {
    /// A link is left alone: what it points to belongs to another installation.
    fn beside(zed: &Path) -> Option<Self> {
        let path = zed.with_file_name(Program::ZedBinary.file_name());
        if !fs::symlink_metadata(&path).ok()?.is_file() {
            return None;
        }
        let version = reported_version(&path, Program::ZedBinary)?;
        Some(Self { path, version })
    }

    /// Keep a copy, check that the new program runs, and only then replace.
    fn replace_with(&self, wanted: &Version, program: &[u8]) -> Result<()> {
        let staged = self.stage(program)?;
        ensure!(
            reported_version(&staged, Program::ZedBinary).as_ref() == Some(wanted),
            "the new zed-binary does not run as version {wanted} on this computer"
        );
        if let Err(error) =
            previous_binary::keep_beside(&self.path, Program::ZedBinary, &self.version)
        {
            eprintln!(
                "warning: could not keep a copy of zed-binary {}: {error:#}",
                self.version
            );
        }
        staged
            .persist(&self.path)
            .with_context(|| format!("replacing {}", self.path.display()))
    }

    fn restore(&self, directory: &Path, wanted: &Version) -> Result<()> {
        let program = previous_binary::read_kept(directory, Program::ZedBinary, wanted)?
            .with_context(|| format!("no copy of version {wanted} is kept"))?;
        self.replace_with(wanted, &program)
    }

    /// Written beside the program, so that the replacement is one rename.
    fn stage(&self, program: &[u8]) -> Result<tempfile::TempPath> {
        let folder = self.path.parent().context("zed-binary has no folder")?;
        let mut file = tempfile::Builder::new()
            .prefix(".zed-new-")
            .suffix(std::env::consts::EXE_SUFFIX)
            .tempfile_in(folder)
            .with_context(|| format!("writing to {}", folder.display()))?;
        file.write_all(program)?;
        fs::set_permissions(file.path(), fs::metadata(&self.path)?.permissions())?;
        file.as_file().sync_all()?;
        // Closed here: Linux does not start a program that is open for writing.
        Ok(file.into_temp_path())
    }
}

/// The version a program prints, if it says that it is the expected program.
fn reported_version(path: &Path, program: Program) -> Option<Version> {
    let output = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())?;
    parse_version(&String::from_utf8_lossy(&output.stdout), program)
}

fn parse_version(output: &str, program: Program) -> Option<Version> {
    let (name, version) = output.trim().split_once(' ')?;
    (name == program.name())
        .then(|| Version::parse(version).ok())
        .flatten()
}

fn download(version: &Version) -> Result<Vec<u8>> {
    update::download_program(&format!("v{version}"), Program::ZedBinary.file_name())
}

/// The rule of the shared updater.
fn asks_first(options: &[OsString]) -> bool {
    let has = |names: &[&str]| {
        options
            .iter()
            .any(|option| names.iter().any(|name| option == name))
    };
    has(&["--interactive"])
        || (!has(&["--non-interactive", "--yes", "-y"])
            && std::io::stdin().is_terminal()
            && std::io::stdout().is_terminal())
}

fn confirm(companion: &Companion, wanted: &Version) -> Result<bool> {
    print!(
        "Update zed-binary {} -> {wanted} as well? [y/N] ",
        companion.version
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

/// With `--json`, standard output holds only the result of the updater.
fn report(options: &[OsString], message: &str) {
    if options.iter().any(|option| option == "--json") {
        eprintln!("{message}");
    } else {
        println!("{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn only_the_expected_program_has_a_version() {
        let read = |output: &str| {
            parse_version(output, Program::ZedBinary).map(|version| version.to_string())
        };
        assert_eq!(read("zed-binary 0.3.2\n").as_deref(), Some("0.3.2"));
        assert_eq!(
            read("zed-binary 0.4.0-rc.1\r\n").as_deref(),
            Some("0.4.0-rc.1")
        );
        for other in ["zed 0.3.2", "other 0.3.2", "zed-binary", "zed-binary x", ""] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    #[test]
    fn questions_follow_the_options() {
        assert!(asks_first(&options(&["--interactive"])));
        for quiet in ["--non-interactive", "--yes", "-y"] {
            assert!(!asks_first(&options(&["0.3.2", quiet])), "{quiet}");
        }
    }

    #[test]
    fn checks_and_rollbacks_use_the_usual_path() {
        for option in ["--check", "--dry-run", "--help", "-h", "--rollback"] {
            assert!(
                update_both(&options(&["zed", "self-update", option])).is_none(),
                "{option}"
            );
        }
    }
}
