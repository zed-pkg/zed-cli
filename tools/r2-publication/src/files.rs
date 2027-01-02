//! The files of a release, in a fixed order.

use std::path::{Path, PathBuf};

use walkdir::{DirEntry, WalkDir};

use crate::error::{Error, io_error};

#[derive(Debug)]
pub(crate) struct SourceFile {
    pub(crate) path: PathBuf,
    /// Its place in the release, with `/` on every system.
    pub(crate) relative: String,
}

fn relative_name(root: &Path, path: &Path) -> Result<String, Error> {
    path.strip_prefix(root)
        .ok()
        .and_then(|inside| {
            inside
                .components()
                .map(|part| part.as_os_str().to_str())
                .collect::<Option<Vec<_>>>()
        })
        .map(|parts| parts.join("/"))
        .ok_or_else(|| Error::FileName(path.to_path_buf()))
}

fn checked(root: &Path, entry: DirEntry) -> Option<Result<SourceFile, Error>> {
    let kind = entry.file_type();
    let path = entry.into_path();
    if kind.is_dir() {
        None
    } else if kind.is_symlink() {
        Some(Err(Error::Symlink(path)))
    } else if kind.is_file() {
        Some(relative_name(root, &path).map(|relative| SourceFile { path, relative }))
    } else {
        Some(Err(Error::SpecialFile(path)))
    }
}

/// Symlinks and special files are refused, because they can lead out of the release.
pub(crate) fn collect(directory: &Path) -> Result<Vec<SourceFile>, Error> {
    let root = directory.canonicalize().map_err(io_error(directory))?;
    if !root.is_dir() {
        return Err(Error::NotADirectory(root));
    }
    let files = WalkDir::new(&root)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|entry| match entry {
            Ok(entry) => checked(&root, entry),
            Err(error) => Some(Err(error.into())),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if files.is_empty() {
        Err(Error::Empty(root))
    } else {
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::collect;
    use crate::error::Error;

    #[test]
    fn files_come_in_order_with_their_folders() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("a"))?;
        for name in ["b", "a/2", "a/1", "a-b", ".hidden"] {
            std::fs::write(root.path().join(name), name)?;
        }
        let names = collect(root.path()).map(|files| {
            files
                .into_iter()
                .map(|file| file.relative)
                .collect::<Vec<_>>()
        });
        assert_eq!(
            names.ok().as_deref(),
            Some(
                [".hidden", "a/1", "a/2", "a-b", "b"]
                    .map(String::from)
                    .as_slice()
            )
        );
        Ok(())
    }

    #[test]
    fn a_release_has_files_and_is_a_directory() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        assert!(matches!(collect(root.path()), Err(Error::Empty(_))));
        let file = root.path().join("file");
        std::fs::write(&file, "x")?;
        assert!(matches!(collect(&file), Err(Error::NotADirectory(_))));
        assert!(matches!(
            collect(&root.path().join("missing")),
            Err(Error::Io { .. })
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("zed.tar.gz"), "linux")?;
        std::os::unix::fs::symlink("zed.tar.gz", root.path().join("alias.tar.gz"))?;
        assert!(matches!(collect(root.path()), Err(Error::Symlink(_))));
        Ok(())
    }
}
