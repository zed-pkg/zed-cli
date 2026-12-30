use super::{check_root, check_shape, component};
use anyhow::{Context, Result, ensure};
use semver::{Version, VersionReq};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, VecDeque};

pub(super) struct Package<'a> {
    pub name: &'a str,
    pub version: &'a str,
    pub item: &'a Value,
}

pub(super) fn valid(name: &str) -> bool {
    name.len() <= 214
        && (component(name)
            || name
                .strip_prefix('@')
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(a, b)| component(a) && component(b)))
}

// Bare versions are exact in npm. Only complete stable triples are supported.
pub(super) fn satisfies(spec: &str, version: &str) -> Result<bool> {
    let minimum = spec.strip_prefix(['^', '~']).unwrap_or(spec);
    for text in [minimum, version] {
        let v = Version::parse(text)?;
        ensure!(
            v.pre.is_empty()
                && v.build.is_empty()
                && v.major.max(v.minor).max(v.patch) <= 9_007_199_254_740_991,
            "unsupported npm version"
        );
    }
    if minimum == spec {
        return Ok(version == spec);
    }
    Ok(VersionReq::parse(spec)?.matches(&Version::parse(version)?))
}

pub(super) fn lookup<'a>(
    packages: &'a Map<String, Value>,
    mut parent: &str,
    name: &str,
) -> Result<(&'a str, &'a Value)> {
    loop {
        let slot = if parent.is_empty() {
            format!("node_modules/{name}")
        } else {
            format!("{parent}/node_modules/{name}")
        };
        if let Some((key, item)) = packages.get_key_value(&slot) {
            return Ok((key, item));
        }
        ensure!(!parent.is_empty(), "unresolved locked dependency {name}");
        parent = parent.rsplit_once("/node_modules/").map_or("", |(p, _)| p);
    }
}

// Peer edges constrain existing root providers only. Never make an otherwise
// unreachable package reachable or silently bind to a nested copy.
fn check_peers(
    packages: &Map<String, Value>,
    slot: &str,
    consumer: &str,
    item: &Value,
    budget: &mut usize,
) -> Result<()> {
    let Some(peers) = item.get("peerDependencies") else {
        return Ok(());
    };
    let peers = peers.as_object().context("invalid peerDependencies")?;
    ensure!(peers.len() <= 256, "too many peers");
    *budget = budget
        .checked_sub(peers.len())
        .context("too many graph edges")?;
    let root = &packages[""];
    for (name, spec) in peers {
        ensure!(valid(name) && name != consumer, "invalid peer name");
        ensure!(
            item["dependencies"].get(name).is_none(),
            "overlapping peer dependency {name}"
        );
        ensure!(
            root["dependencies"].get(name).is_some() || root["devDependencies"].get(name).is_some(),
            "peer {name} of {consumer} requires an explicit root dependency"
        );
        let (provider, entry) = lookup(packages, slot, name)?;
        ensure!(
            provider == format!("node_modules/{name}"),
            "shadowed peer {name} of {consumer}"
        );
        let version = entry["version"].as_str().context("missing peer version")?;
        ensure!(
            satisfies(spec.as_str().context("invalid peer requirement")?, version)
                .with_context(|| format!("unsupported peer requirement for {name}"))?,
            "incompatible peer {name} of {consumer}"
        );
    }
    Ok(())
}

pub(super) fn plan<'a>(project: &Value, lock: &'a Value) -> Result<BTreeMap<&'a str, Package<'a>>> {
    ensure!(lock["lockfileVersion"] == 3, "requires npm lock v3");
    let packages = lock["packages"].as_object().context("missing packages")?;
    ensure!(
        (2..=257).contains(&packages.len()),
        "unsupported graph size"
    );
    let root = packages.get("").context("missing lock root")?;
    check_root(project)?;
    check_root(root)?;
    if let (Some(prod), Some(dev)) = (
        root["dependencies"].as_object(),
        root["devDependencies"].as_object(),
    ) {
        ensure!(
            !prod.keys().any(|k| dev.contains_key(k)),
            "overlapping root requirements"
        );
    }
    let mut queue = VecDeque::new();
    for field in ["dependencies", "devDependencies"] {
        ensure!(project.get(field) == root.get(field), "lock drift");
        if let Some(group) = root.get(field) {
            queue.push_back(("", group));
        }
    }
    let mut edge_budget = 4096usize;
    let mut result = BTreeMap::new();
    while let Some((parent, group)) = queue.pop_front() {
        let edges = group.as_object().context("invalid dependency group")?;
        ensure!(edges.len() <= 256, "too many edges");
        edge_budget = edge_budget
            .checked_sub(edges.len())
            .context("too many graph edges")?;
        for (name, spec) in edges {
            ensure!(valid(name), "invalid package name");
            let (slot, item) = lookup(packages, parent, name)?;
            ensure!(slot.len() <= 2048, "excessive nesting");
            let version = item["version"].as_str().context("missing version")?;
            ensure!(
                satisfies(spec.as_str().context("invalid requirement")?, version)?,
                "incompatible locked version of {name}"
            );
            if result.contains_key(slot) {
                continue;
            }
            check_shape(item)?;
            check_peers(packages, slot, name, item, &mut edge_budget)?;
            ensure!(
                item.get("name").is_none_or(|n| n == name.as_str()),
                "lock identity mismatch"
            );
            result.insert(
                slot,
                Package {
                    name,
                    version,
                    item,
                },
            );
            if let Some(next) = item.get("dependencies") {
                queue.push_back((slot, next))
            }
        }
    }
    ensure!(
        result.len() + 1 == packages.len(),
        "unreachable lock entries"
    );
    Ok(result)
}
