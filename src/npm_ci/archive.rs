//! Unpacks one npm package archive.
use super::plan::Package;
use super::tree::Slot;
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_ENTRIES: usize = 200_000;
const MAX_PACKAGE_BYTES: u64 = 1 << 30;

/// Where an archive entry goes below the package folder. The first folder of
/// an archive has no meaning, whatever its name. None for the folder itself.
fn destination(raw: &str) -> Result<Option<PathBuf>> {
    ensure!(
        !raw.starts_with('/') && !raw.chars().any(|c| c.is_control() || c == '\\'),
        "unsupported archive path `{}`",
        raw.escape_debug()
    );
    let parts = raw.split('/').filter(|part| !matches!(*part, "" | "."));
    ensure!(
        parts.clone().all(|part| part != ".."),
        "unsupported archive path `{raw}`"
    );
    let path: PathBuf = parts.skip(1).collect();
    Ok((!path.as_os_str().is_empty()).then_some(path))
}

/// The package that a path belongs to, when it is one inside this package.
fn nested_package(path: &Path) -> Option<String> {
    let mut parts = path.iter().map(|part| part.to_string_lossy());
    if !parts.next()?.eq_ignore_ascii_case("node_modules") {
        return None;
    }
    let first = parts.next().unwrap_or_default();
    Some(if first.starts_with('@') {
        format!("{first}/{}", parts.next().unwrap_or_default())
    } else {
        first.into_owned()
    })
}

/// Whether a file belongs to a package that this archive may not bring, or to
/// the commands that zed links itself.
fn foreign(path: &Path, package: &Package) -> bool {
    let undeclared = nested_package(path).is_some_and(|name| !package.bundled.contains(&name));
    let separate = path
        .ancestors()
        .any(|folder| package.separate.contains(folder));
    let commands = path
        .iter()
        .zip(path.iter().skip(1))
        .any(|(folder, name)| folder.eq_ignore_ascii_case("node_modules") && name == ".bin");
    undeclared || separate || commands
}

/// Write the regular files of an archive below `root`. Links and special files
/// are left out, as npm does. So are files that could stand in for another
/// package of the lock.
pub(super) fn extract(
    bytes: &[u8],
    root: &Path,
    package: &Package,
    budget: &AtomicU64,
) -> Result<()> {
    fs::create_dir_all(root)?;
    // One byte more than allowed, so that reaching the end shows.
    let unpacked = GzDecoder::new(bytes).take(MAX_PACKAGE_BYTES + 1);
    tar::Archive::new(unpacked)
        .entries()?
        .enumerate()
        .try_fold(MAX_PACKAGE_BYTES, |left, (index, entry)| -> Result<u64> {
            ensure!(index < MAX_ENTRIES, "too many archive entries");
            let entry = entry?;
            if !entry.header().entry_type().is_file() {
                return Ok(left);
            }
            let raw = entry.path_bytes().into_owned();
            let raw = std::str::from_utf8(&raw).context("archive path is not UTF-8")?;
            let Some(path) = destination(raw)? else {
                return Ok(left);
            };
            if foreign(&path, package) {
                return Ok(left);
            }
            let size = entry.size();
            let left = left.checked_sub(size).context("package is too large")?;
            budget
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |all| {
                    all.checked_sub(size)
                })
                .map_err(|_| anyhow::anyhow!("the packages are too large together"))?;
            let target = root.join(path);
            fs::create_dir_all(target.parent().context("missing parent")?)?;
            let executable = entry.header().mode().unwrap_or(0) & 0o111 != 0;
            write_entry(entry, create(&target, executable)?, size)?;
            Ok(left)
        })?;
    Ok(())
}

fn write_entry(mut entry: impl Read, mut file: fs::File, size: u64) -> Result<()> {
    let written = std::io::copy(&mut entry, &mut file)?;
    ensure!(written == size, "truncated archive");
    Ok(file.flush()?)
}

/// The manifests of the packages inside an archive, by their slot in it.
pub(super) fn packages_inside(bytes: &[u8]) -> Result<Vec<(String, Value)>> {
    let unpacked = GzDecoder::new(bytes).take(MAX_PACKAGE_BYTES);
    tar::Archive::new(unpacked).entries()?.enumerate().try_fold(
        Vec::new(),
        |mut found, (index, entry)| {
            ensure!(index < MAX_ENTRIES, "too many archive entries");
            let entry = entry?;
            let raw = entry.path_bytes().into_owned();
            let slot = std::str::from_utf8(&raw)
                .ok()
                .and_then(|raw| raw.split_once('/'))
                .and_then(|(_, path)| path.strip_suffix("/package.json"))
                .filter(|slot| slot.starts_with("node_modules/"));
            let Some(slot) = slot else { return Ok(found) };
            if !entry.header().entry_type().is_file() || !matches!(Slot::parse(slot), Ok(Some(_))) {
                return Ok(found);
            }
            let slot = slot.to_owned();
            let manifest = serde_json::from_slice(&super::bounded(entry, super::MANIFEST_LIMIT)?)
                .with_context(|| format!("reading {slot}/package.json"))?;
            found.push((slot, manifest));
            Ok(found)
        },
    )
}

fn create(path: &Path, executable: bool) -> Result<fs::File> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(if executable { 0o755 } else { 0o644 })
            .open(path)
    };
    #[cfg(not(unix))]
    let file = {
        let _ = executable;
        fs::File::create(path)
    };
    file.with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_package() {
        for (raw, path) in [
            ("package/index.js", Some("index.js")),
            ("node/a b/.eslintrc.js", Some("a b/.eslintrc.js")),
            ("package/./a//b", Some("a/b")),
            ("package/", None),
        ] {
            assert_eq!(destination(raw).unwrap(), path.map(PathBuf::from), "{raw}");
        }
        for raw in [
            "package/../x",
            "../x",
            "/etc/x",
            "package/a\\..\\b",
            "p/a\nb",
        ] {
            assert!(destination(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn packages_inside_an_archive_are_recognized() {
        for (path, name) in [
            ("node_modules/a/index.js", Some("a")),
            ("node_modules/@o/a/index.js", Some("@o/a")),
            ("Node_Modules/a/x", Some("a")),
            ("lib/node_modules/a/x", None),
            ("index.js", None),
        ] {
            assert_eq!(nested_package(Path::new(path)).as_deref(), name, "{path}");
        }
    }

    #[test]
    fn archives_cannot_stand_in_for_other_packages() {
        let package = Package {
            slot: "node_modules/p".into(),
            name: "p".into(),
            version: "1.0.0".into(),
            source: super::super::plan::Source {
                url: String::new(),
                digest: Vec::new(),
            },
            bundled: ["own".to_owned(), "locked".to_owned()].into(),
            separate: [
                PathBuf::from("node_modules/locked"),
                PathBuf::from("node_modules/own/node_modules/deep"),
            ]
            .into(),
            direct: false,
        };
        for (path, refused) in [
            ("index.js", false),
            ("node_modules/own/index.js", false),
            ("node_modules/own/node_modules/other/index.js", false),
            ("node_modules/own/node_modules/deep/index.js", true),
            ("node_modules/own/node_modules/.bin/x", true),
            ("node_modules/locked/index.js", true),
            ("node_modules/planted/index.js", true),
            ("node_modules/.bin/x", true),
        ] {
            assert_eq!(foreign(Path::new(path), &package), refused, "{path}");
        }
    }
}
