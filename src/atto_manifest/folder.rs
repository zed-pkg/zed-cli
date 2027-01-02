//! Compiler-facing ownership of source files in a shared manifest folder.
use super::{LIBRARY_FILE, Name, Package};
use anyhow::{Context, Result as Checked, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub(super) struct Layout {
    source: Option<Value>,
    project_root: Option<Value>,
    entrypoint: Option<Value>,
}

impl Layout {
    pub(super) fn read(document: &Table) -> Self {
        Self {
            source: document.get("source").cloned(),
            project_root: document.get("project").and_then(|p| p.get("root")).cloned(),
            entrypoint: document
                .get("entrypoints")
                .and_then(|p| p.get("main"))
                .cloned(),
        }
    }

    fn roots(&self, file: &'static str) -> Checked<Option<&[Value]>> {
        ensure!(
            self.project_root
                .as_ref()
                .is_none_or(|v| v.as_str() == Some(".")),
            "E_FOLDER_ROOTS: {file} must use the shared folder as its project root"
        );
        ensure!(
            self.source.as_ref().is_none_or(Value::is_table),
            "E_FOLDER_ROOTS: expected [source] in {file}"
        );
        let roots = self.source.as_ref().and_then(|s| s.get("roots"));
        if file == LIBRARY_FILE && roots.is_none() {
            return Ok(None);
        }
        roots
            .and_then(Value::as_array)
            .filter(|r| !r.is_empty())
            .map(|r| Some(r.as_slice()))
            .with_context(|| format!("E_FOLDER_ROOTS: {file} needs nonempty [source].roots"))
    }
}

#[derive(Default)]
struct Ownership {
    roots: BTreeMap<PathBuf, &'static str>,
    fallback: Option<&'static str>,
}

impl Ownership {
    fn add(mut self, dir: &Path, package: &Package) -> Checked<Self> {
        let file = package.file;
        ensure!(
            matches!(package.name, Name::Full { .. }),
            "E_FOLDER_NAMES: {file} needs @org.project.package"
        );
        let Some(roots) = package.layout.roots(file)? else {
            self.fallback = Some(file);
            return Ok(self);
        };
        for raw in roots {
            let relative = raw
                .as_str()
                .context("E_FOLDER_ROOTS: expected a relative path")?;
            relative.split('/').try_fold(
                dir.to_owned(),
                |parent, component| -> Checked<PathBuf> {
                    ensure!(
                        !matches!(component, "" | "." | "..")
                            && component
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)),
                        "E_FOLDER_ROOTS: invalid root {relative} in {file}"
                    );
                    let path = parent.join(component);
                    ensure!(
                        !path.is_symlink(),
                        "E_FOLDER_ROOTS: linked root {relative} in {file}"
                    );
                    Ok(path)
                },
            )?;
            let root = PathBuf::from(relative);
            ensure!(
                !self
                    .roots
                    .keys()
                    .any(|p| p.starts_with(&root) || root.starts_with(p)),
                "E_FOLDER_ROOTS: overlapping source root {relative} in {file}"
            );
            self.roots.insert(root, file);
        }
        Ok(self)
    }

    fn owner(&self, path: &Path) -> Option<&'static str> {
        self.roots
            .iter()
            .find_map(|(root, file)| path.starts_with(root).then_some(*file))
            .or(self.fallback)
    }
}

pub(super) fn check(dir: &Path, packages: &[Package]) -> Checked<()> {
    if packages.len() < 2 {
        return Ok(());
    }
    let ownership = packages
        .iter()
        .try_fold(Ownership::default(), |plan, p| plan.add(dir, p))?;
    for p in packages {
        if let Some(value) = &p.layout.entrypoint {
            let raw = value
                .as_str()
                .context("E_FOLDER_FILE: invalid main entrypoint")?;
            let path = Path::new(raw.strip_prefix("./").unwrap_or(raw));
            ensure!(
                !path.is_absolute()
                    && !raw.contains('\\')
                    && !raw.split('/').any(|s| s == ".." || s.is_empty())
                    && ownership.owner(path) == Some(p.file),
                "E_FOLDER_FILE: {} does not own {raw}",
                p.file
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atto_manifest::read_packages;

    #[test]
    fn several_packages_v1() -> Checked<()> {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/several-packages-v1.json"
        ))?;
        let cases = vectors["cases"].as_array().context("missing cases")?;
        assert_eq!(cases.len(), 15);
        for case in cases {
            let dir = tempfile::tempdir()?;
            let id = case["id"].as_str().context("missing id")?;
            for (file, manifest) in case["manifests"].as_object().context("missing manifests")? {
                let root_section = manifest
                    .get("roots")
                    .map(|roots| format!("[source]\nroots = {roots}\n"))
                    .unwrap_or_default();
                std::fs::write(
                    dir.path().join(file),
                    format!(
                        "[package]\nname = {}\nversion = \"1.0.0\"\n{root_section}",
                        manifest["name"]
                    ),
                )?;
            }
            let result = read_packages(dir.path());
            if let Some(code) = case["error"].as_str() {
                let error = result
                    .err()
                    .with_context(|| format!("{id} unexpectedly accepted"))?;
                assert!(format!("{error:#}").contains(code), "{id}: {error:#}");
            } else {
                let packages = result?;
                let plan = if packages.len() == 1 {
                    Ownership {
                        fallback: Some(packages[0].file),
                        ..Ownership::default()
                    }
                } else {
                    packages
                        .iter()
                        .try_fold(Ownership::default(), |plan, p| plan.add(dir.path(), p))?
                };
                for (path, expected) in case["owners"].as_object().context("missing ownership")? {
                    assert_eq!(
                        plan.owner(Path::new(path)),
                        expected.as_str(),
                        "{id} at {path}"
                    );
                }
            }
        }
        Ok(())
    }
}
