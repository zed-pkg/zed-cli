use super::{bounded, check_root, check_shape, graph, manifest, stage_package, verified_source};
use anyhow::{Context, Result, ensure};
use reqwest::blocking::Client;
use semver::Version;
use serde_json::{Value, json};
use std::{collections::VecDeque, io::Write, path::Path, time::Duration};

// Reserve all direct slots before visiting transitive requirements. Reuse the
// nearest visible match, hoist new names and nest incompatible versions.
fn candidate(project: &Value, fetch: &mut impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    check_root(project)?;
    if let (Some(prod), Some(dev)) = (
        project["dependencies"].as_object(),
        project["devDependencies"].as_object(),
    ) {
        ensure!(
            !prod.keys().any(|k| dev.contains_key(k)),
            "overlapping root requirements"
        );
    }
    let root: serde_json::Map<String, Value> =
        ["name", "version", "dependencies", "devDependencies"]
            .into_iter()
            .filter_map(|key| {
                project
                    .get(key)
                    .map(|value| (key.to_owned(), value.clone()))
            })
            .collect();
    let mut lock = json!({"lockfileVersion":3,"requires":true,"packages":{"":root}});
    for field in ["name", "version"] {
        if let Some(v) = project.get(field) {
            lock[field] = v.clone();
        }
    }
    let mut queue = VecDeque::new();
    for field in ["dependencies", "devDependencies"] {
        if let Some(group) = project.get(field) {
            queue.push_back((String::new(), group.clone()));
        }
    }
    let mut edges = 0;
    while let Some((parent, group)) = queue.pop_front() {
        let deps = group.as_object().context("expected dependencies object")?;
        edges += deps.len();
        ensure!(edges <= 4096 && deps.len() <= 256, "too many dependencies");
        for (name, req) in deps {
            ensure!(graph::valid(name), "invalid package name");
            let spec = req.as_str().context("invalid range")?;
            graph::satisfies(spec, "0.0.0")?;
            let packages = lock["packages"]
                .as_object_mut()
                .context("missing packages")?;
            let top = format!("node_modules/{name}");
            let slot = if packages.contains_key(&top) {
                let (_, existing) = graph::lookup(packages, &parent, name)?;
                if graph::satisfies(
                    spec,
                    existing["version"].as_str().context("missing version")?,
                )? {
                    continue;
                }
                ensure!(!parent.is_empty(), "conflicting root requirement");
                format!("{parent}/node_modules/{name}")
            } else {
                top
            };
            ensure!(
                slot.len() <= 2048 && !packages.contains_key(&slot),
                "invalid nested slot"
            );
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
                queue.push_back((slot.clone(), next.clone()));
                entry["dependencies"] = next.clone();
            }
            if let Some(peers) = item.get("peerDependencies") {
                // Exact root pins cannot move. Diagnose conflicts before expanding
                // the provider's own dependency graph.
                for (peer, range) in peers.as_object().context("invalid peers")? {
                    if let Some(pin) = project["dependencies"]
                        .get(peer)
                        .or_else(|| project["devDependencies"].get(peer))
                        .and_then(Value::as_str)
                        .filter(|s| !s.starts_with(['^', '~']))
                    {
                        ensure!(
                            graph::satisfies(
                                range.as_str().context("invalid peer requirement")?,
                                pin
                            )?,
                            "incompatible peer {peer} of {name}"
                        );
                    }
                }
                entry["peerDependencies"] = peers.clone();
            }
            packages.insert(slot, entry);
        }
    }
    Ok(lock)
}

fn resolve(project: &Value, mut fetch: impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    finish(project, candidate(project, &mut fetch)?)
}

// Work on a private manifest. Rebuild after reserving each wave of root slots.
fn auto_peers(
    mut staged: Value,
    mut fetch: impl FnMut(&str) -> Result<Value>,
) -> Result<(Value, Value)> {
    for round in 0..=8 {
        let lock = candidate(&staged, &mut fetch)?;
        let mut missing = std::collections::BTreeMap::<String, Vec<&str>>::new();
        let packages = lock["packages"].as_object().context("missing packages")?;
        let edges: usize = packages
            .values()
            .filter_map(|item| item["peerDependencies"].as_object())
            .map(|peers| peers.len())
            .sum();
        ensure!(edges <= 4096, "too many peers");
        for (slot, item) in packages {
            let Some(peers) = item.get("peerDependencies") else {
                continue;
            };
            let peers = peers.as_object().context("invalid peers")?;
            ensure!(peers.len() <= 256, "too many peers");
            for (name, range) in peers {
                ensure!(
                    graph::valid(name)
                        && !slot.ends_with(&format!("/node_modules/{name}"))
                        && slot != &format!("node_modules/{name}")
                        && item["dependencies"].get(name).is_none(),
                    "invalid peer edge"
                );
                let spec = range.as_str().context("invalid peer requirement")?;
                graph::satisfies(spec, "0.0.0")?;
                if staged["dependencies"].get(name).is_none()
                    && staged["devDependencies"].get(name).is_none()
                {
                    missing.entry(name.clone()).or_default().push(spec);
                }
            }
        }
        if missing.is_empty() {
            let verified = finish(&staged, lock)?;
            return Ok((staged, verified));
        }
        ensure!(
            round < 8 && missing.len() <= 32,
            "automatic peer limit exceeded"
        );
        for (name, ranges) in missing {
            let doc = fetch(&name)?;
            ensure!(doc["name"] == name.as_str(), "peer identity mismatch");
            let versions = doc["versions"]
                .as_object()
                .context("missing peer versions")?;
            let version = versions
                .keys()
                .filter(|v| {
                    ranges
                        .iter()
                        .all(|spec| graph::satisfies(spec, v).unwrap_or(false))
                })
                .filter_map(|v| Version::parse(v).ok())
                .max()
                .with_context(|| format!("no compatible peer for {name}"))?;
            staged["dependencies"][&name] = json!(version.to_string());
        }
    }
    anyhow::bail!("automatic peer limit exceeded")
}

fn finish(project: &Value, mut lock: Value) -> Result<Value> {
    graph::plan(project, &lock)?;
    // A direct development pin may also satisfy a production edge. Mark
    // development-only slots after computing the complete runtime closure.
    let packages = lock["packages"]
        .as_object_mut()
        .context("missing packages")?;
    let mut runtime = std::collections::BTreeSet::new();
    let mut pending = vec![String::new()];
    while let Some(parent) = pending.pop() {
        for field in ["dependencies", "peerDependencies"] {
            let Some(group) = packages[&parent][field].as_object() else {
                continue;
            };
            for name in group.keys() {
                let (slot, _) = graph::lookup(packages, &parent, name)?;
                if runtime.insert(slot.to_owned()) {
                    pending.push(slot.to_owned());
                }
            }
        }
    }
    for (slot, entry) in packages {
        if !slot.is_empty() && !runtime.contains(slot) {
            entry["dev"] = json!(true);
        }
    }
    Ok(lock)
}

/// Generate a new v3 lock after verifying all package bytes.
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
    let workspace = super::workspace::load(&project)?;
    let bytes = if let Some(ws) = &workspace {
        ws.generate()?
    } else {
        verified_lock(&project)?
    };
    ensure!(
        workspace == super::workspace::load(&project)?,
        "workspace changed during resolution"
    );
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

pub(crate) fn verified_lock(project: &Value) -> Result<Vec<u8>> {
    verify(&mut project.clone(), false)
}

pub(super) fn verify(project: &mut Value, auto: bool) -> Result<Vec<u8>> {
    ensure!(
        std::env::var_os("ZED_NPM_OFFLINE").is_none(),
        "lock generation requires registry access"
    );
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut cache = std::collections::BTreeMap::<String, Vec<u8>>::new();
    let fetch = |name: &str| -> Result<Value> {
        if let Some(data) = cache.get(name) {
            return Ok(serde_json::from_slice(data)?);
        }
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
        let remaining = (32usize << 20)
            .checked_sub(cache.values().map(Vec::len).sum())
            .context("registry budget exceeded")?;
        let data = bounded(response, (4 << 20).min(remaining as u64))?;
        let doc = serde_json::from_slice(&data)?;
        cache.insert(name.into(), data);
        Ok(doc)
    };
    let lock = if auto {
        let (updated, lock) = auto_peers(project.clone(), fetch)?;
        *project = updated;
        lock
    } else {
        resolve(project, fetch)?
    };
    let mut bytes = serde_json::to_vec_pretty(&lock)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= 1 << 20, "lock too large");
    let stage = tempfile::tempdir_in(".")?;
    graph::plan(project, &lock)?
        .into_iter()
        .try_fold(128 << 20, |remaining, (slot, pkg)| {
            let source = verified_source(&pkg)?;
            stage_package(&client, &stage.path().join(slot), remaining, pkg, source)
        })?;
    Ok(bytes)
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
        let l = resolve(&p, registry).unwrap();
        assert_eq!(l["packages"]["node_modules/b"]["version"], "2.0.0");
        assert_eq!(
            l["packages"]["node_modules/a/node_modules/b"]["version"],
            "1.9.0"
        );
        assert_eq!(l["packages"].as_object().unwrap().len(), 4);
    }
    #[test]
    fn direct_dev_reservations_and_shared_runtime() {
        let mut p = json!({"dependencies":{"a":"1.9.0"},"devDependencies":{"b":"2.0.0"}});
        let l = resolve(&p, registry).unwrap();
        assert_eq!(l["packages"]["node_modules/b"]["dev"], true);
        assert!(
            l["packages"]["node_modules/a/node_modules/b"]
                .get("dev")
                .is_none()
        );
        p["devDependencies"]["b"] = json!("1.9.0");
        let shared = resolve(&p, registry).unwrap();
        assert!(shared["packages"]["node_modules/b"].get("dev").is_none());
    }
    #[test]
    fn dev_cycle_and_overlap() {
        let l = resolve(&json!({"devDependencies":{"a":"1.9.0"}}), registry).unwrap();
        assert_eq!(l["packages"]["node_modules/b"]["dev"], true);
        assert!(
            resolve(
                &json!({"dependencies":{"a":"1.9.0"},"devDependencies":{"a":"1.9.0"}}),
                |_| panic!()
            )
            .is_err()
        );
    }
    #[test]
    fn explicit_peer_is_preserved_and_joins_runtime_closure() {
        let p = json!({"dependencies":{"a":"1.9.0"},"devDependencies":{"b":"1.9.0"}});
        let fetch = |name: &str| {
            let mut doc = registry(name)?;
            let item = &mut doc["versions"]["1.9.0"];
            item.as_object_mut().unwrap().remove("dependencies");
            if name == "a" {
                item["peerDependencies"] = json!({"b":"^1.8.0"});
            }
            Ok(doc)
        };
        let l = resolve(&p, fetch).unwrap();
        assert_eq!(
            l["packages"]["node_modules/a"]["peerDependencies"]["b"],
            "^1.8.0"
        );
        assert!(l["packages"]["node_modules/b"].get("dev").is_none());
        for invalid in [
            json!({"dependencies":{"a":"1.9.0"}}),
            json!({"dependencies":{"a":"1.9.0","b":"2.0.0"}}),
            json!({"peerDependencies":{"a":"1.9.0"}}),
        ] {
            assert!(resolve(&invalid, fetch).is_err());
        }
    }

    #[test]
    fn automatic_peer_intersection_and_chain() -> Result<()> {
        let fetch = |name: &str| -> Result<Value> {
            let mut doc = registry(name)?;
            for item in doc["versions"]
                .as_object_mut()
                .context("missing test versions")?
                .values_mut()
            {
                item.as_object_mut()
                    .context("missing test package")?
                    .remove("dependencies");
                match name {
                    "a" => item["peerDependencies"] = json!({"host":"^1.8.0"}),
                    "b" => item["peerDependencies"] = json!({"host":"~1.9.0"}),
                    "host" => item["peerDependencies"] = json!({"child":"2.0.0"}),
                    "bad" => item["peerDependencies"] = json!({"host":"2.0.0"}),
                    "child" => {}
                    unexpected => anyhow::bail!("unexpected package {unexpected}"),
                }
            }
            Ok(doc)
        };
        let (p, lock) = auto_peers(json!({"dependencies":{"a":"1.9.0","b":"2.0.0"}}), fetch)?;
        assert_eq!(p["dependencies"]["host"], "1.9.0");
        assert_eq!(p["dependencies"]["child"], "2.0.0");
        assert_eq!(resolve(&p, fetch)?, lock);
        for conflict in [
            json!({"dependencies":{"a":"1.9.0","bad":"2.0.0"}}),
            json!({"dependencies":{"a":"1.9.0"},"devDependencies":{"host":"2.0.0"}}),
        ] {
            assert!(auto_peers(conflict, fetch).is_err());
        }
        Ok(())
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
