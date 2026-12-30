//! Read a declared dependency graph, without treating it as a source or target proof.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    schema: String,
    status: String,
    sources: Vec<Unit>,
    proof: Proof,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Proof {
    compiled_guest_cases: u64,
    freestanding_image_linked: bool,
    backend_parity_verified: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unit {
    path: String,
    layer: String,
    imports: Vec<String>,
    capabilities: Vec<String>,
    execution: String,
}

fn rank(name: &str) -> Result<usize> {
    ["core", "alloc", "std"]
        .iter()
        .position(|&s| s == name)
        .context("expected core, alloc or std")
}

fn allowed(layer: &str, cap: &str) -> bool {
    match cap {
        "pure" => true,
        "allocator" => layer != "core",
        "target.atomic" | "target.mmio" => layer != "std",
        "os.fs" | "os.net" | "os.process" | "os.clock" | "os.stdio" | "host.scheduler"
        | "host.ffi" => layer == "std",
        _ => false,
    }
}

fn plan(bytes: &[u8], profile: &str) -> Result<Value> {
    let max = rank(profile)?;
    let inventory: Inventory = serde_json::from_slice(bytes)?;
    ensure!(
        inventory.schema == "atto.library.layers.v1"
            && inventory.status == "CANDIDATE_NOT_EXECUTED"
            && !inventory.sources.is_empty(),
        "expected candidate library inventory"
    );
    let proof = inventory.proof;
    ensure!(
        proof.compiled_guest_cases == 0
            && !proof.freestanding_image_linked
            && !proof.backend_parity_verified,
        "unexpected execution claim"
    );
    let mut units = BTreeMap::new();
    for unit in &inventory.sources {
        let layer = &unit.layer;
        let level = rank(layer)?;
        let p = unit.path.as_str();
        let canonical = p
            .strip_prefix(&format!("stdlib/{layer}/"))
            .and_then(|s| s.strip_suffix(".atto"))
            .is_some_and(|s| {
                s.split('/').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                })
            });
        ensure!(
            canonical || (layer == "std" && p == "stdlib/test.atto"),
            "invalid path or layer: {p}"
        );
        ensure!(
            unit.execution == "NOT_EXECUTED" && units.insert(p, level).is_none(),
            "duplicate path or unexpected execution claim: {p}"
        );
        let mut seen = BTreeSet::new();
        for cap in &unit.capabilities {
            ensure!(
                allowed(layer, cap) && seen.insert(cap),
                "invalid capability {cap} in {p}"
            );
        }
    }
    let mut pending = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut ready = BTreeSet::new();
    let mut capabilities = BTreeSet::new();
    for unit in &inventory.sources {
        let p = unit.path.as_str();
        let mut seen = BTreeSet::new();
        for dep in &unit.imports {
            ensure!(
                seen.insert(dep)
                    && units
                        .get(dep.as_str())
                        .is_some_and(|level| *level <= units[p]),
                "duplicate, missing or upward import: {p} -> {dep}"
            );
            dependents.entry(dep.as_str()).or_default().push(p);
        }
        if units[p] <= max {
            capabilities.extend(unit.capabilities.iter().map(String::as_str));
        }
        pending.insert(p, unit.imports.len());
        if unit.imports.is_empty() {
            ready.insert(p);
        }
    }
    let mut paths = Vec::new();
    while let Some(p) = ready.pop_first() {
        pending.remove(p);
        if units[p] <= max {
            paths.push(p);
        }
        for &user in dependents.get(p).into_iter().flatten() {
            let count = pending.get_mut(user).context("invalid import graph")?;
            *count -= 1;
            if *count == 0 {
                ready.insert(user);
            }
        }
    }
    ensure!(pending.is_empty(), "library import cycle");
    ensure!(!paths.is_empty(), "no units in selected profile");
    Ok(
        json!({"profile":profile,"paths":paths,"requiredCapabilities":capabilities,"execution":"NOT_EXECUTED"}),
    )
}

pub fn print_plan(path: &Path, profile: &str) -> Result<()> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= LIMIT,
        "expected a regular inventory of at most 4 MiB"
    );
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "oversize inventory");
    println!("{}", plan(&bytes, profile)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layered_profiles_and_invalid_graphs() {
        let mut v = json!({"schema":"atto.library.layers.v1","status":"CANDIDATE_NOT_EXECUTED","proof":{"compiledGuestCases":0,"freestandingImageLinked":false,"backendParityVerified":false},"sources":[
 {"path":"stdlib/test.atto","layer":"std","capabilities":["os.stdio"],"imports":["stdlib/alloc/a.atto"],"execution":"NOT_EXECUTED"},
 {"path":"stdlib/alloc/a.atto","layer":"alloc","capabilities":["allocator"],"imports":["stdlib/core/b.atto"],"execution":"NOT_EXECUTED"},
 {"path":"stdlib/core/b.atto","layer":"core","capabilities":["pure"],"imports":[],"execution":"NOT_EXECUTED"}]});
        let run = |v: &Value, p| plan(v.to_string().as_bytes(), p);
        for (n, p) in ["core", "alloc", "std"].into_iter().enumerate() {
            let output = run(&v, p).unwrap();
            assert_eq!(output["paths"].as_array().unwrap().len(), n + 1);
            assert_eq!(output["paths"][0], "stdlib/core/b.atto");
            assert_eq!(
                output["requiredCapabilities"].as_array().unwrap().len(),
                n + 1
            );
        }
        for dep in [
            "stdlib/core/b.atto",
            "stdlib/alloc/a.atto",
            "stdlib/test.atto",
            "missing",
        ] {
            v["sources"][2]["imports"] = json!([dep]);
            assert!(run(&v, "std").is_err());
        }
        v["sources"][2]["imports"] = json!([]);
        for (i, k, bad) in [
            (1, "imports", json!(["stdlib/test.atto"])),
            (2, "capabilities", json!(["allocator"])),
            (1, "capabilities", json!(["os.fs"])),
            (0, "layer", json!("core")),
            (0, "path", json!("stdlib/std/../a.atto")),
            (1, "execution", json!("PASS")),
        ] {
            let mut invalid = v.clone();
            invalid["sources"][i as usize][k] = bad;
            assert!(run(&invalid, "core").is_err());
        }
    }
}
