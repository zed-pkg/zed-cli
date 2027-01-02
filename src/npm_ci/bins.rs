//! The commands that packages offer in `node_modules/.bin`.
use super::tree::{child, container};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

/// A command and the file that it runs, relative to the package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bin {
    pub name: String,
    pub file: PathBuf,
}

/// The commands of a manifest, without those that would leave the package.
pub(super) fn of(manifest: &Value, package: &str) -> Vec<Bin> {
    let bin = |name: &str, file: &str| {
        let name = name.rsplit('/').next().unwrap_or(name);
        let parts = file.split('/').filter(|part| !matches!(*part, "" | "."));
        let safe = !name.is_empty()
            && !name.starts_with('.')
            && !format!("{name}{file}")
                .chars()
                .any(|c| c.is_control() || c == '\\')
            && parts.clone().all(|part| part != "..");
        let file: PathBuf = parts.collect();
        (safe && !file.as_os_str().is_empty()).then(|| Bin {
            name: name.to_owned(),
            file,
        })
    };
    match &manifest["bin"] {
        Value::String(file) => bin(package, file).into_iter().collect(),
        Value::Object(all) => all
            .iter()
            .filter_map(|(name, file)| bin(name, file.as_str()?))
            .collect(),
        Value::Null | Value::Number(_) | Value::Bool(_) | Value::Array(_) => Vec::new(),
    }
}

/// The commands of the package in one slot.
pub(super) struct Offer {
    pub slot: String,
    pub direct: bool,
    pub bins: Vec<Bin>,
}

/// Which file each `.bin` entry runs, relative to its `.bin` folder. The first
/// package wins, and those that the project itself asks for come first.
pub(super) fn links(mut offers: Vec<Offer>) -> BTreeMap<(String, String), PathBuf> {
    offers.sort_by(|a, b| (!a.direct, &a.slot).cmp(&(!b.direct, &b.slot)));
    offers
        .into_iter()
        .fold(BTreeMap::new(), |mut links, offer| {
            let holder = container(&offer.slot).to_owned();
            let package = Path::new("..").join(&offer.slot[child(&holder, "").len()..]);
            for bin in offer.bins {
                links
                    .entry((holder.clone(), bin.name))
                    .or_insert_with(|| package.join(bin.file));
            }
            links
        })
}

/// Make a command's file executable, and repair a first line with a Windows
/// line end, which no Unix system can run. False when there is no such file.
#[cfg(unix)]
pub(super) fn prepare(root: &Path, file: &Path) -> Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let root = root.canonicalize()?;
    let path = match root.join(file).canonicalize() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        path => path?,
    };
    ensure!(
        path.starts_with(&root),
        "a command is outside its package: {}",
        file.display()
    );
    let metadata = path.metadata()?;
    if !metadata.is_file() {
        return Ok(false);
    }
    let mode = metadata.permissions().mode();
    if mode & 0o111 != 0o111 {
        fs::set_permissions(&path, fs::Permissions::from_mode(mode | 0o111))
            .with_context(|| format!("making {} executable", path.display()))?;
    }
    Ok(true)
}

#[cfg(not(unix))]
pub(super) fn prepare(_: &Path, _: &Path) -> Result<bool> {
    anyhow::bail!("npm installs currently require Unix")
}

/// The file with a first line that Unix can run, when it needs a change.
pub(super) fn unix_shebang(data: &[u8]) -> Option<Vec<u8>> {
    let end = data.iter().position(|b| *b == b'\n')?;
    let line = data[..end].strip_suffix(b"\r")?;
    line.starts_with(b"#!")
        .then(|| [line, &data[end..]].concat())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn names(manifest: Value) -> Vec<(String, String)> {
        of(&manifest, "@org/tool")
            .into_iter()
            .map(|bin| {
                // Windows shows the same path with backslashes.
                let file = bin.file.display().to_string().replace('\\', "/");
                (bin.name, file)
            })
            .collect()
    }

    #[test]
    fn commands_stay_inside_their_package() {
        let pair = |a: &str, b: &str| vec![(a.to_owned(), b.to_owned())];
        assert_eq!(names(json!({"bin": "./cli.js"})), pair("tool", "cli.js"));
        assert_eq!(
            names(json!({"bin": {"../../x": "/bin/x.js"}})),
            pair("x", "bin/x.js")
        );
        for bad in [
            json!({"bin": {"x": "../../../etc/passwd"}}),
            json!({"bin": {"..": "a"}}),
            json!({"bin": {"a": ""}}),
            json!({"bin": {"a": 1}}),
            json!({"bin": {"a\nb": "x"}}),
        ] {
            assert!(names(bad.clone()).is_empty(), "{bad}");
        }
    }

    #[test]
    fn direct_packages_win_a_command() {
        let offer = |slot: &str, direct| Offer {
            slot: slot.into(),
            direct,
            bins: vec![Bin {
                name: "x".into(),
                file: "x.js".into(),
            }],
        };
        let links = links(vec![
            offer("node_modules/a", false),
            offer("node_modules/@o/b", true),
            offer("node_modules/@o/b/node_modules/c", false),
        ]);
        let link = |holder: &str| links[&(holder.to_owned(), "x".to_owned())].clone();
        assert_eq!(link(""), Path::new("../@o/b/x.js"));
        assert_eq!(link("node_modules/@o/b"), Path::new("../c/x.js"));
    }

    #[test]
    fn windows_line_ends_are_repaired() {
        assert_eq!(
            unix_shebang(b"#!/usr/bin/env node\r\na\r\n").unwrap(),
            b"#!/usr/bin/env node\na\r\n"
        );
        assert!(unix_shebang(b"#!/bin/sh\na\r\n").is_none());
        assert!(unix_shebang(b"a\r\n").is_none());
    }
}
