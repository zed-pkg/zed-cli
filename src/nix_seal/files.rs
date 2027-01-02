//! The files of a package. It has no links: zed refuses them, so each becomes
//! a copy of what it leads to.
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use zed_interfaces::manifest::is_safe_relative_path;
use zed_interfaces::nix::is_nix_store_path;

use crate::store::{MAX_ARCHIVE_ENTRIES, max_unpacked_bytes};

const STORE: &[u8] = b"/nix/store/";
/// The shortest store path: the folder, 32 characters, a dash and a name.
const STORE_PATH_MIN: usize = STORE.len() + 34;

/// The longest name of a file, and the longest path that still fits below
/// zed's own folders on macOS.
const MAX_NAME: usize = 255;
const MAX_PATH: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct File<'a> {
    pub(super) executable: bool,
    pub(super) bytes: Cow<'a, [u8]>,
}

/// Every file by its path in the package, in the order of the archive.
pub(super) type Files<'a> = BTreeMap<String, File<'a>>;

/// The files read so far, and what reading them took. Links can lead to the
/// same folder or file many times, so folders and bytes count each time.
#[derive(Default)]
struct Reading {
    files: Files<'static>,
    entries: usize,
    bytes: u64,
}

impl Reading {
    fn count(self, bytes: u64) -> Result<Self> {
        let entries = self.entries + 1;
        let bytes = self.bytes.saturating_add(bytes);
        let limit = max_unpacked_bytes();
        ensure!(
            entries <= MAX_ARCHIVE_ENTRIES,
            "the output has more than {MAX_ARCHIVE_ENTRIES} files and folders, with those behind links"
        );
        ensure!(
            bytes <= limit,
            "the output has more than {limit} bytes, with those behind links"
        );
        Ok(Self {
            entries,
            bytes,
            ..self
        })
    }

    fn with(mut self, name: &str, file: File<'static>) -> Self {
        self.files.insert(name.to_owned(), file);
        self
    }
}

/// Read the files below a folder. Folders without a file are left out, as in
/// every zed package.
pub(super) fn read(root: &Path) -> Result<Files<'static>> {
    let real = root
        .canonicalize()
        .with_context(|| format!("open {}", root.display()))?;
    ensure!(
        real.is_dir(),
        "the output is not a folder: {}",
        root.display()
    );
    Ok(read_folder(&real, Reading::default(), &real, "", &[])?.files)
}

/// `above` are the folders that this one was reached through.
fn read_folder(
    root: &Path,
    reading: Reading,
    folder: &Path,
    name: &str,
    above: &[PathBuf],
) -> Result<Reading> {
    ensure!(
        above.iter().all(|other| other != folder),
        "the link {name} leads to a folder that it lies in"
    );
    let above = [above, &[folder.to_owned()]].concat();
    fs::read_dir(folder)?.try_fold(reading.count(0)?, |reading, item| {
        let path = item?.path();
        let own = path
            .file_name()
            .and_then(|own| own.to_str())
            .with_context(|| format!("{} is not valid UTF-8", path.display()))?;
        let name = if name.is_empty() {
            own.to_owned()
        } else {
            format!("{name}/{own}")
        };
        check_name(&name)?;
        read_entry(root, reading, &path, &name, &above)
    })
}

fn read_entry(
    root: &Path,
    reading: Reading,
    path: &Path,
    name: &str,
    above: &[PathBuf],
) -> Result<Reading> {
    let real = path
        .canonicalize()
        .with_context(|| format!("the link {name} leads to nothing"))?;
    ensure!(
        real.starts_with(root),
        "the link {name} leaves the output: {}",
        real.display()
    );
    let found = fs::metadata(&real)?;
    if found.is_dir() {
        return read_folder(root, reading, &real, name, above);
    }
    if !found.is_file() {
        bail!("{name} is not a file or a folder");
    }
    let reading = reading.count(found.len())?;
    let file = File {
        executable: found.permissions().mode() & 0o111 != 0,
        bytes: fs::read(&real)
            .with_context(|| format!("read {name}"))?
            .into(),
    };
    Ok(reading.with(name, file))
}

/// A name that Linux and macOS read in the same way. Other letters than those of
/// ASCII have several forms, which macOS takes for the same name.
fn check_name(path: &str) -> Result<()> {
    ensure!(
        path.len() <= MAX_PATH && path.split('/').all(|part| part.len() <= MAX_NAME),
        "a name is longer than {MAX_NAME} bytes, or its path than {MAX_PATH}: {}",
        path.chars().take(80).collect::<String>()
    );
    ensure!(
        is_safe_relative_path(path)
            && path.split('/').all(|part| part != ".")
            && path
                .bytes()
                .all(|byte| (byte.is_ascii_graphic() || byte == b' ') && byte != b'\\'),
        "{path:?} is not a portable path: only ASCII letters, digits and signs are"
    );
    Ok(())
}

/// zed can unpack the files on Linux and macOS, none takes the place of another,
/// and none needs the Nix store.
pub(super) fn check(files: &Files) -> Result<()> {
    ensure!(
        files.len() <= MAX_ARCHIVE_ENTRIES,
        "the package has more than {MAX_ARCHIVE_ENTRIES} files"
    );
    files.keys().try_for_each(|path| check_name(path))?;
    let lower: BTreeMap<String, &String> = files
        .keys()
        .map(|path| (path.to_ascii_lowercase(), path))
        .collect();
    files.iter().try_for_each(|(path, file)| {
        let small = path.to_ascii_lowercase();
        let taken = small
            .match_indices('/')
            .find_map(|(at, _)| lower.get(&small[..at]))
            .or_else(|| lower.get(&small).filter(|other| **other != path));
        if let Some(other) = taken {
            bail!("macOS cannot hold both {other} and {path}");
        }
        check_contents(path, &file.bytes)
    })
}

fn check_contents(name: &str, bytes: &[u8]) -> Result<()> {
    let found = bytes.windows(STORE_PATH_MIN).position(|window| {
        window.starts_with(STORE) && std::str::from_utf8(window).is_ok_and(is_nix_store_path)
    });
    if let Some(at) = found {
        let word = bytes[at..].split(|byte| !byte.is_ascii_graphic()).next();
        let shown = word.map(|text| &text[..text.len().min(120)]);
        bail!(
            "{name} needs a file of the Nix store: {}",
            String::from_utf8_lossy(shown.unwrap_or_default())
        );
    }
    Ok(())
}

pub(super) fn check_binary(files: &Files, name: &str, path: &str) -> Result<()> {
    ensure!(
        files.get(path).is_some_and(|file| file.executable),
        "the binary {name} is not an executable file of the output: {path}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[&str]) -> Files<'static> {
        let file = File {
            executable: false,
            bytes: Cow::Borrowed(b"x"),
        };
        names
            .iter()
            .map(|name| ((*name).to_owned(), file.clone()))
            .collect()
    }

    #[test]
    fn names_are_portable() {
        assert!(check(&named(&["a", "b/c.d/..e", "x y/[+@]", "B/d"])).is_ok());
        for name in [
            "../a", "a/../b", "a\\b", "./a", "a//b", "/a", "a/", "", "é", "a\nb",
        ] {
            assert!(check(&named(&[name])).is_err(), "{name:?}");
        }
        let long = |part: &str, count| vec![part; count].join("/");
        assert!(check(&named(&[&"n".repeat(255), &long("a", 256)])).is_ok());
        for name in ["n".repeat(256), long("a", 257), "a/".repeat(4_000_000)] {
            assert!(check(&named(&[&name])).is_err());
        }
    }

    #[test]
    fn no_file_takes_the_place_of_another() {
        for names in [
            ["a", "a/b/c"],
            ["a", "A/b/c"],
            ["A/b", "a/B/c"],
            ["Tool", "tool"],
            ["x/.zpkg.toml", "x/.ZPKG.toml"],
        ] {
            assert!(check(&named(&names)).is_err(), "{names:?}");
        }
        assert!(check(&named(&["a", "a.b", "a-b/c"])).is_ok());
    }

    #[test]
    fn a_store_path_is_found_anywhere() {
        let path = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-glibc";
        for text in [
            path.to_owned(),
            format!("\0{path}/lib\0"),
            format!("/nix/store/{path}"),
        ] {
            assert!(check_contents("x", text.as_bytes()).is_err(), "{text:?}");
        }
        for text in [
            "",
            "/nix/store/",
            "/nix/store/tool",
            &path[..44],
            &path.replace('a', "e"),
        ] {
            assert!(check_contents("x", text.as_bytes()).is_ok(), "{text:?}");
        }
    }
}
