//! Explicit, trusted npm workspace members with a single shared registry graph.
use super::{check_root, component, graph, manifest, resolve};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(PartialEq)]
pub(super) struct Workspace {
    root: Value,
    members: BTreeMap<String, (String, Value)>,
    shared: Value,
}

fn directory(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "workspace directory must be real"
    );
    ensure!(
        path.join("node_modules")
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "shadowing workspace node_modules"
    );
    Ok(())
}

fn package(doc: &Value) -> Result<Value> {
    check_root(doc)?;
    let fields = ["name", "version", "dependencies", "devDependencies"]
        .into_iter()
        .filter_map(|key| doc.get(key).map(|v| (key.to_owned(), v.clone())))
        .collect();
    Ok(Value::Object(fields))
}

// Supported ranges are intervals. The highest lower bound must satisfy
// every requirement. Prefer an exact pin, then the narrowest matching range.
fn intersect(specs: &[&str]) -> Result<String> {
    let lower = specs
        .iter()
        .map(|s| semver::Version::parse(s.trim_start_matches(['~', '^'])))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .max()
        .context("missing dependency")?
        .to_string();
    for spec in specs {
        ensure!(
            graph::satisfies(spec, &lower)?,
            "incompatible workspace requirements"
        );
    }
    if lower.starts_with("0.0.") && specs.iter().any(|s| s.starts_with('^')) {
        return Ok(lower);
    }
    let tight = specs
        .iter()
        .find(|s| !s.starts_with(['^', '~']))
        .or_else(|| specs.iter().find(|s| s.starts_with('~')));
    Ok(tight.map_or_else(
        || format!("^{lower}"),
        |s| {
            if s.starts_with('~') {
                format!("~{lower}")
            } else {
                lower.clone()
            }
        },
    ))
}

pub(super) fn load(project: &Value) -> Result<Option<Workspace>> {
    let Some(paths) = project.get("workspaces") else {
        return Ok(None);
    };
    ensure!(
        cfg!(target_os = "linux") && project["private"] == true,
        "requires private Linux workspace"
    );
    let list = paths
        .as_array()
        .context("expected explicit workspace list")?;
    ensure!((1..=32).contains(&list.len()), "invalid workspace count");
    directory(Path::new("packages"))?;
    let expanded;
    let list = if paths == &json!(["packages/*"]) {
        let mut dirs = Vec::new();
        for entry in fs::read_dir("packages")?.take(129) {
            let entry = entry?;
            let kind = entry.file_type()?;
            ensure!(!kind.is_symlink(), "symlink in workspace glob");
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid workspace filename"))?;
            dirs.push((name, kind.is_dir()));
        }
        ensure!(dirs.len() <= 128, "workspace scan limit");
        dirs.sort();
        expanded = dirs
            .into_iter()
            .filter(|(name, is_dir)| *is_dir && !name.starts_with('.'))
            .map(|(name, _)| json!(format!("packages/{name}")))
            .collect::<Vec<_>>();
        ensure!(
            (1..=32).contains(&expanded.len()),
            "invalid expanded workspace count"
        );
        &expanded
    } else {
        list
    };
    let mut base = project.clone();
    base.as_object_mut()
        .context("invalid workspace root")?
        .remove("workspaces");
    let mut root = package(&base)?;
    root["workspaces"] = paths.clone();
    let mut members = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut total = 0u64;
    for entry in list {
        let path = entry.as_str().context("expected workspace path")?;
        let leaf = path
            .strip_prefix("packages/")
            .context("expected packages/<directory>")?;
        ensure!(
            component(leaf) && leaf.len() <= 214 && seen.insert(path.to_ascii_lowercase()),
            "unsafe or duplicate workspace path"
        );
        directory(Path::new(path))?;
        let file = Path::new(path).join("package.json");
        total = total
            .checked_add(file.symlink_metadata()?.len())
            .context("workspace size overflow")?;
        ensure!(total <= 4 << 20, "workspace manifests too large");
        let doc = package(&manifest(&file)?)?;
        let name = doc["name"]
            .as_str()
            .context("missing workspace name")?
            .to_owned();
        ensure!(
            graph::valid(&name) && name == name.to_ascii_lowercase() && project["name"] != name,
            "invalid workspace name"
        );
        let version = doc["version"]
            .as_str()
            .context("missing workspace version")?;
        graph::satisfies(version, version)?;
        ensure!(
            members.insert(name, (path.to_owned(), doc)).is_none(),
            "duplicate workspace name"
        );
    }
    let mut ranges = BTreeMap::<String, Vec<&str>>::new();
    let mut production = BTreeSet::new();
    for doc in std::iter::once(&root).chain(members.values().map(|(_, d)| d)) {
        for field in ["dependencies", "devDependencies"] {
            let Some(group) = doc.get(field) else {
                continue;
            };
            let deps = group
                .as_object()
                .context("invalid workspace dependencies")?;
            ensure!(deps.len() <= 256, "too many workspace dependencies");
            for (name, value) in deps {
                ensure!(
                    graph::valid(name)
                        && name == &name.to_ascii_lowercase()
                        && doc["name"] != name.as_str(),
                    "invalid workspace dependency"
                );
                let spec = value.as_str().context("invalid workspace spec")?;
                if let Some((_, local)) = members.get(name) {
                    ensure!(
                        graph::satisfies(
                            spec,
                            local["version"].as_str().context("missing version")?
                        )?,
                        "incompatible local workspace version"
                    );
                } else {
                    graph::satisfies(spec, "0.0.0")?;
                    if field == "dependencies" {
                        production.insert(name.clone());
                    }
                    ranges.entry(name.clone()).or_default().push(spec);
                }
            }
        }
    }
    ensure!(ranges.len() <= 256, "too many shared dependencies");
    let mut shared = json!({"dependencies":{}});
    for (name, specs) in ranges {
        let field = if production.contains(&name) {
            "dependencies"
        } else {
            "devDependencies"
        };
        shared[field][name] = json!(intersect(&specs)?);
    }
    Ok(Some(Workspace {
        root,
        members,
        shared,
    }))
}

impl Workspace {
    pub(super) fn local_only(&self) -> bool {
        self.shared.get("devDependencies").is_none()
            && self.shared["dependencies"]
                .as_object()
                .is_some_and(|d| d.is_empty())
    }
    pub(super) fn generate(&self) -> Result<Vec<u8>> {
        let mut lock: Value = if self.local_only() {
            json!({"lockfileVersion":3,"requires":true,"packages":{}})
        } else {
            serde_json::from_slice(&resolve::verified_lock(&self.shared)?)?
        };
        for key in ["name", "version"] {
            if let Some(v) = self.root.get(key) {
                lock[key] = v.clone();
            }
        }
        lock["packages"][""] = self.root.clone();
        for (name, (path, doc)) in &self.members {
            let slot = format!("node_modules/{name}");
            ensure!(
                lock["packages"].get(&slot).is_none(),
                "registry shadows workspace"
            );
            lock["packages"][path] = doc.clone();
            lock["packages"][slot] = json!({"link":true,"resolved":path});
        }
        let mut bytes = serde_json::to_vec_pretty(&lock)?;
        bytes.push(b'\n');
        ensure!(bytes.len() <= 1 << 20, "workspace lock too large");
        Ok(bytes)
    }
    pub(super) fn project(&self, lock: &mut Value) -> Result<Value> {
        ensure!(
            lock["lockfileVersion"] == 3 && lock["packages"][""] == self.root,
            "workspace lock drift"
        );
        let entries = lock["packages"]
            .as_object_mut()
            .context("missing packages")?;
        for (name, (path, doc)) in &self.members {
            let mut locked = entries.remove(path).context("missing workspace entry")?;
            if locked.is_object()
                && locked.get("name").is_none()
                && path == &format!("packages/{name}")
            {
                locked["name"] = json!(name);
            }
            ensure!(locked == *doc, "workspace member drift");
            ensure!(
                entries.remove(&format!("node_modules/{name}"))
                    == Some(json!({"link":true,"resolved":path})),
                "invalid workspace link"
            );
        }
        if self.local_only() {
            ensure!(entries.len() == 1, "unexpected workspace packages");
        }
        entries.insert(String::new(), self.shared.clone());
        Ok(self.shared.clone())
    }
    pub(super) fn links(&self, stage: &Path) -> Result<()> {
        #[cfg(unix)]
        for (name, (path, _)) in &self.members {
            let prefix = if let Some((scope, _)) = name.split_once('/') {
                let dir = stage.join(scope);
                if !dir.exists() {
                    fs::create_dir(&dir)?;
                }
                ensure!(dir.symlink_metadata()?.is_dir(), "invalid workspace scope");
                "../.."
            } else {
                ".."
            };
            std::os::unix::fs::symlink(Path::new(prefix).join(path), stage.join(name))?;
        }
        Ok(())
    }
}
