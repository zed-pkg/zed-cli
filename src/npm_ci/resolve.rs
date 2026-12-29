use super::{bounded, check_shape, graph, manifest, stage_package, verified_source};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use semver::Version;
use serde_json::{Value, json};
use std::{collections::VecDeque, io::Write, path::Path, time::Duration};

// Select the highest matching stable version once per name. Fail closed on
// conflicts. No backtracking or nested placement in this initial generator.
fn resolve(project: &Value, mut fetch: impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    check_shape(project)?;
    ensure!(
        project.get("devDependencies").is_none(),
        "production dependencies only"
    );
    let mut root = json!({});
    for field in ["name", "version", "dependencies"] {
        if let Some(v) = project.get(field) {
            root[field] = v.clone();
        }
    }
    let mut lock = json!({"lockfileVersion":3,"requires":true,"packages":{"":root}});
    for field in ["name", "version"] {
        if let Some(v) = project.get(field) {
            lock[field] = v.clone();
        }
    }
    let mut queue = VecDeque::from([project["dependencies"].clone()]);
    let mut edges = 0;
    while let Some(group) = queue.pop_front() {
        let deps = group.as_object().context("expected dependencies object")?;
        edges += deps.len();
        ensure!(edges <= 4096 && deps.len() <= 256, "too many dependencies");
        for (name, req) in deps {
            ensure!(graph::valid(name), "invalid package name");
            let spec = req.as_str().context("invalid range")?;
            graph::satisfies(spec, "0.0.0")?;
            let slot = format!("node_modules/{name}");
            let packages = lock["packages"].as_object_mut().unwrap();
            if let Some(existing) = packages.get(&slot) {
                ensure!(
                    graph::satisfies(spec, existing["version"].as_str().unwrap())?,
                    "flat version conflict for {name}"
                );
                continue;
            }
            ensure!(packages.len() <= 256, "too many packages");
            let doc = fetch(name)?;
            ensure!(doc["name"] == name.as_str(), "registry identity mismatch");
            let versions = doc["versions"].as_object().context("missing versions")?;
            let (key, item) = versions
                .iter()
                .filter(|(v, _)| graph::satisfies(spec, v).unwrap_or(false))
                .max_by_key(|(v, _)| Version::parse(v).ok())
                .with_context(|| format!("no stable version for {name} {spec}"))?;
            ensure!(
                item["name"] == name.as_str() && item["version"] == key.as_str(),
                "version identity mismatch"
            );
            check_shape(item)?;
            let mut entry = json!({"version":key,"resolved":item["dist"]["tarball"],"integrity":item["dist"]["integrity"]});
            verified_source(&graph::Package {
                name,
                version: key,
                item: &entry,
            })?;
            if let Some(next) = item.get("dependencies") {
                queue.push_back(next.clone());
                entry["dependencies"] = next.clone();
            }
            packages.insert(slot, entry);
        }
    }
    graph::plan(project, &lock)?;
    Ok(lock)
}

/// Generate a new production-only v3 lock after verifying all package bytes.
pub fn generate_lock() -> Result<()> {
    ensure!(cfg!(unix), "currently Unix only");
    ensure!(
        std::env::var_os("ZED_NPM_OFFLINE").is_none(),
        "lock generation requires registry access"
    );
    let dest = Path::new("package-lock.json");
    ensure!(
        dest.symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "lock already exists"
    );
    let project = manifest(Path::new("package.json"))?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut budget = 32usize << 20;
    let lock = resolve(&project, |name| {
        let response = client
            .get(format!(
                "https://registry.npmjs.org/{}",
                name.replace('/', "%2F")
            ))
            .header("Accept", "application/vnd.npm.install-v1+json")
            .send()?;
        ensure!(
            response.status().is_success(),
            "registry returned {}",
            response.status()
        );
        let data = bounded(response, (4 << 20).min(budget as u64))?;
        budget -= data.len();
        Ok(serde_json::from_slice(&data)?)
    })?;
    let mut bytes = serde_json::to_vec_pretty(&lock)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= 1 << 20, "lock too large");
    let stage = tempfile::tempdir_in(".")?;
    let mut remaining = 128 << 20;
    for (slot, pkg) in graph::plan(&project, &lock)? {
        let source = verified_source(&pkg)?;
        remaining = stage_package(&client, &stage.path().join(slot), remaining, pkg, source)?;
    }
    ensure!(
        manifest(Path::new("package.json"))? == project,
        "project changed during resolution"
    );
    let mut file = tempfile::NamedTempFile::new_in(".")?;
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn registry(name: &str) -> Result<Value> {
        let mut doc = json!({"name":name,"versions":{}});
        for v in ["1.9.0", "1.10.0", "1.11.0-beta.1", "2.0.0"] {
            let mut item = json!({"name":name,"version":v,"dist":{"tarball":format!("https://registry.npmjs.org/{name}/-/{name}-{v}.tgz"),"integrity":format!("sha512-{}==","A".repeat(86))}});
            item["dependencies"] = if name == "a" {
                json!({"b":"~1.9.0"})
            } else {
                json!({"a":"^1.0.0"})
            };
            doc["versions"][v] = item;
        }
        Ok(doc)
    }
    #[test]
    fn stable_cycle() {
        let p = json!({"dependencies":{"a":"^1.0.0"}});
        let l = resolve(&p, registry).unwrap();
        assert_eq!(l["packages"]["node_modules/a"]["version"], "1.10.0");
        assert_eq!(l["packages"]["node_modules/b"]["version"], "1.9.0");
        assert_eq!(l, resolve(&p, registry).unwrap());
    }
    #[test]
    fn conflict() {
        let p = json!({"dependencies":{"a":"1.9.0","b":"2.0.0"}});
        assert!(
            resolve(&p, registry)
                .unwrap_err()
                .to_string()
                .contains("flat version conflict")
        );
    }
    #[test]
    fn reject_metadata_drift() {
        for field in ["name", "version", "bin", "dist"] {
            let p = json!({"dependencies":{"a":"1.9.0"}});
            assert!(
                resolve(&p, |name| {
                    let mut doc = registry(name)?;
                    doc["versions"]["1.9.0"][field] = json!("bad");
                    Ok(doc)
                })
                .is_err()
            );
        }
    }
    #[test]
    fn invalid_spec_before_network() {
        assert!(resolve(&json!({"dependencies":{"a":"latest"}}), |_| panic!()).is_err());
    }
}
