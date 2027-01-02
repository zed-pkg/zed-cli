//! The project's own manifests: its `package.json` and its workspaces.
use super::tree::{bundled, edges, local_folder};
use super::{manifest, valid_name};
use anyhow::{Context, Result, bail, ensure};
use globset::GlobBuilder;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;
use walkdir::WalkDir;

const MAX_FOLDERS: usize = 200_000;

#[derive(Debug, PartialEq)]
pub(super) struct Project {
    pub root: Value,
    /// Workspace folders and their manifests.
    pub members: BTreeMap<String, Value>,
}

/// The name that others use for a workspace. npm takes the folder's name when
/// the manifest has none.
pub(super) fn member_name<'a>(folder: &'a str, manifest: &'a Value) -> &'a str {
    manifest["name"]
        .as_str()
        .unwrap_or_else(|| folder.rsplit('/').next().unwrap_or(folder))
}

/// The manifest of a folder that is really inside the project.
pub(super) fn folder_manifest(folder: &str) -> Result<Value> {
    ensure!(
        local_folder(folder),
        "`{folder}` is not a folder of this project"
    );
    for (index, _) in folder.match_indices('/').chain([(folder.len(), "")]) {
        let part = &folder[..index];
        ensure!(
            Path::new(part)
                .symlink_metadata()
                .with_context(|| format!("reading `{part}`"))?
                .is_dir(),
            "`{part}` must be a real folder"
        );
    }
    manifest(&Path::new(folder).join("package.json"))
}

fn patterns(root: &Value) -> Result<Vec<String>> {
    let list = match root.get("workspaces") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(map)) => map.get("packages").cloned().unwrap_or(Value::Null),
        Some(list) => list.clone(),
    };
    list.as_array()
        .context("workspaces must be a list of folders")?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .context("workspaces must be a list of folders")
        })
        .collect()
}

/// The workspace folders below the current one. A later pattern wins over an
/// earlier one, and `!` takes folders out.
fn member_folders(patterns: &[String]) -> Result<Vec<String>> {
    if patterns.is_empty() {
        return Ok(Vec::new());
    }
    let rules = patterns
        .iter()
        .map(|pattern| {
            let (adds, text) = match pattern.strip_prefix('!') {
                Some(rest) => (false, rest),
                None => (true, pattern.as_str()),
            };
            let text = text
                .trim_start_matches("./")
                .trim_start_matches('/')
                .trim_end_matches('/');
            ensure!(
                !text.split('/').any(|part| part == ".."),
                "the workspace `{pattern}` is outside the project"
            );
            let glob = GlobBuilder::new(text)
                .literal_separator(true)
                .build()
                .with_context(|| format!("the workspace pattern `{pattern}`"))?;
            Ok((adds, glob.compile_matcher()))
        })
        .collect::<Result<Vec<_>>>()?;
    let walk = WalkDir::new(".")
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            entry.file_type().is_dir()
                && !name.starts_with('.')
                && !name.eq_ignore_ascii_case("node_modules")
        });
    walk.enumerate()
        .try_fold(Vec::new(), |mut found, (count, entry)| {
            ensure!(
                count < MAX_FOLDERS,
                "too many folders to search for workspaces"
            );
            let entry = entry?;
            let path = entry.path().strip_prefix(".")?;
            let matched = rules
                .iter()
                .rev()
                .find(|(_, glob)| glob.is_match(path))
                .is_some_and(|(adds, _)| *adds);
            if matched && entry.path().join("package.json").symlink_metadata().is_ok() {
                let folder = path.to_str().context("a workspace path is not UTF-8")?;
                found.push(folder.to_owned());
            }
            Ok(found)
        })
}

fn check(manifest: &Value) -> Result<()> {
    if let Some(name) = manifest.get("name") {
        let name = name.as_str().context("the name must be a string")?;
        ensure!(
            name.is_empty() || valid_name(name),
            "invalid package name `{}`",
            name.escape_debug()
        );
    }
    edges(manifest, true).map(|_| ())
}

impl Project {
    pub(super) fn load() -> Result<Self> {
        Self::load_with(manifest(Path::new("package.json"))?)
    }

    /// With this root manifest in place of the one on disk.
    pub(super) fn load_with(root: Value) -> Result<Self> {
        check(&root).context("package.json")?;
        let folders = member_folders(&patterns(&root)?)?;
        let members = folders
            .into_iter()
            .map(|folder| {
                let manifest = folder_manifest(&folder)?;
                check(&manifest).with_context(|| format!("{folder}/package.json"))?;
                let name = member_name(&folder, &manifest);
                ensure!(valid_name(name), "invalid workspace name `{name}`");
                Ok((folder, manifest))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        members.iter().try_fold(
            BTreeMap::new(),
            |mut names, (folder, manifest)| -> Result<_> {
                if let Some(other) = names.insert(member_name(folder, manifest), folder) {
                    bail!("the workspaces {other} and {folder} have the same name");
                }
                Ok(names)
            },
        )?;
        Ok(Self { root, members })
    }

    /// The project's own folders, with an empty path for the project itself.
    pub(super) fn folders(&self) -> impl Iterator<Item = (&str, &Value)> {
        std::iter::once(("", &self.root)).chain(
            self.members
                .iter()
                .map(|(folder, manifest)| (folder.as_str(), manifest)),
        )
    }
}

/// Whether two manifests ask for the same packages.
pub(super) fn same_requirements(left: &Value, right: &Value) -> Result<bool> {
    let listed = |item: &Value| -> Result<std::collections::BTreeSet<(String, String, u8)>> {
        Ok(edges(item, true)?
            .into_iter()
            .map(|edge| (edge.name, edge.spec, edge.kind as u8))
            .collect())
    };
    Ok(listed(left)? == listed(right)? && bundled(left) == bundled(right))
}
