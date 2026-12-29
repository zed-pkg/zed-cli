use super::{bounded, component};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use std::{fs, io::Cursor, path::Path};

// Legacy npm releases include these root metadata files. Only permit
// regular files at the exact root names, never hidden path components.
fn allowed(relative: &str, regular: bool) -> bool {
    relative.split('/').all(component)
        || (regular
            && matches!(
                relative,
                ".npmignore" | ".eslintrc" | ".coveralls.yml" | ".travis.yml"
            ))
}

pub(super) fn extract(bytes: &[u8], root: &Path, remaining: u64) -> Result<u64> {
    fs::create_dir_all(root)?;
    let unpacked = bounded(GzDecoder::new(bytes), remaining.min(32 << 20))?;
    let left = remaining - unpacked.len() as u64;
    for (i, entry) in tar::Archive::new(Cursor::new(unpacked))
        .entries()?
        .enumerate()
    {
        ensure!(i < 4096, "too many archive entries");
        let mut entry = entry?;
        let path = entry.path_bytes();
        let raw = std::str::from_utf8(&path)?;
        let relative = raw
            .strip_prefix("package/")
            .context("invalid archive prefix")?;
        let kind = entry.header().entry_type();
        if kind.is_dir() && relative.is_empty() {
            continue;
        }
        let relative = if kind.is_dir() {
            relative.trim_end_matches('/')
        } else {
            relative
        };
        ensure!(
            allowed(relative, kind.is_file()),
            "unsupported archive path"
        );
        let dest = root.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(dest)?;
            continue;
        }
        ensure!(kind.is_file(), "unsupported archive entry");
        fs::create_dir_all(dest.parent().context("missing parent")?)?;
        std::io::copy(&mut entry, &mut fs::File::create_new(dest)?)?;
    }
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_metadata_is_root_only() {
        assert!(allowed(".npmignore", true));
        assert!(!allowed(".npmignore", false));
        for path in [
            ".npmrc",
            ".git/config",
            "../.npmignore",
            "src/.eslintrc",
            ".travis.yml/x",
        ] {
            assert!(!allowed(path, true));
        }
    }
}
