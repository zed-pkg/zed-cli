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

use crate::store::MAX_ARCHIVE_ENTRIES;

const STORE: &[u8] = b"/nix/store/";
/// The shortest store path: the folder, 32 characters, a dash and a name.
const STORE_PATH_MIN: usize = STORE.len() + 34;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct File<'a> {
    pub(super) executable: bool,
    pub(super) bytes: Cow<'a, [u8]>,
}

/// Every file by its path in the package, in the order of the archive.
pub(super) type Files<'a> = BTreeMap<String, File<'a>>;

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
    read_folder(&real, Files::new(), &real, "", &[])
}

/// `above` are the folders that this one was reached through.
fn read_folder(
    root: &Path,
    files: Files<'static>,
    folder: &Path,
    name: &str,
    above: &[PathBuf],
) -> Result<Files<'static>> {
    ensure!(
        above.iter().all(|other| other != folder),
        "the link {name} leads to a folder that it lies in"
    );
    let above = [above, &[folder.to_owned()]].concat();
    fs::read_dir(folder)?.try_fold(files, |files, item| {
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
        read_entry(root, files, &path, &name, &above)
    })
}

fn read_entry(
    root: &Path,
    mut files: Files<'static>,
    path: &Path,
    name: &str,
    above: &[PathBuf],
) -> Result<Files<'static>> {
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
        return read_folder(root, files, &real, name, above);
    }
    if !found.is_file() {
        bail!("{name} is not a file or a folder");
    }
    ensure!(
        files.len() < MAX_ARCHIVE_ENTRIES,
        "the output has more than {MAX_ARCHIVE_ENTRIES} files"
    );
    let file = File {
        executable: found.permissions().mode() & 0o111 != 0,
        bytes: fs::read(&real)
            .with_context(|| format!("read {name}"))?
            .into(),
    };
    files.insert(name.to_owned(), file);
    Ok(files)
}

/// Every name is portable, and no file needs the Nix store.
pub(super) fn check(files: &Files) -> Result<()> {
    files.iter().try_for_each(|(path, file)| {
        ensure!(
            is_safe_relative_path(path)
                && !path.contains('\\')
                && path.split('/').all(|part| part != "."),
            "{path:?} is not a portable path"
        );
        ensure!(
            path.match_indices('/')
                .all(|(at, _)| !files.contains_key(&path[..at])),
            "{path} lies below another file"
        );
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
        assert!(check(&named(&["a", "b/c.d/..e", "é"])).is_ok());
        for name in ["../a", "a/../b", "a\\b", "./a", "a//b", "/a", "a/", ""] {
            assert!(check(&named(&[name])).is_err(), "{name:?}");
        }
        assert!(check(&named(&["a", "a/b/c"])).is_err());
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
