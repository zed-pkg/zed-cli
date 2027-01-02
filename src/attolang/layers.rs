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

// std and actor are siblings. A combined application may select both,
// but the libraries may never import one another.
fn includes(profile: &str, layer: &str) -> bool {
    match profile {
        "core" => layer == "core",
        "alloc" => matches!(layer, "core" | "alloc"),
        "std" => matches!(layer, "core" | "alloc" | "std"),
        "actor" | "alloc+actor" => matches!(layer, "core" | "alloc" | "actor"),
        "std+actor" => matches!(layer, "core" | "alloc" | "std" | "actor"),
        _ => false,
    }
}

fn allowed(layer: &str, cap: &str) -> bool {
    match cap {
        "pure" => true,
        "allocator" => layer != "core",
        "target.atomic" | "target.mmio" => matches!(layer, "core" | "alloc"),
        "actor.runtime" => layer == "actor",
        "os.fs" | "os.net" | "os.process" | "os.clock" | "os.stdio" | "host.scheduler"
        | "host.ffi" => layer == "std",
        _ => false,
    }
}

fn plan(bytes: &[u8], profile: &str) -> Result<Value> {
    ensure!(
        includes(profile, "core"),
        "unknown library profile {profile}"
    );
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
        ensure!(
            matches!(layer.as_str(), "core" | "alloc" | "std" | "actor"),
            "unknown library layer {layer}"
        );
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
            unit.execution == "NOT_EXECUTED" && units.insert(p, layer.as_str()).is_none(),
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
                        .is_some_and(|dep_layer| includes(units[p], dep_layer)),
                "duplicate, missing or upward import: {p} -> {dep}"
            );
            dependents.entry(dep.as_str()).or_default().push(p);
        }
        if includes(profile, units[p]) {
            if unit.layer == "alloc" {
                capabilities.insert("allocator");
            }
            capabilities.extend(
                unit.capabilities
                    .iter()
                    .map(String::as_str)
                    .filter(|&cap| cap != "pure"),
            );
        }
        pending.insert(p, unit.imports.len());
        if unit.imports.is_empty() {
            ready.insert(p);
        }
    }
    let mut paths = Vec::new();
    while let Some(p) = ready.pop_first() {
        pending.remove(p);
        if includes(profile, units[p]) {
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
            assert_eq!(output["requiredCapabilities"].as_array().unwrap().len(), n);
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

    #[test]
    fn actor_and_std_are_independent_even_when_both_selected() {
        let unit = |layer: &str, cap: &str, imports: Vec<&str>| {
            json!({
                "path":format!("stdlib/{layer}/x.atto"),"layer":layer,
                "capabilities":[cap],"imports":imports,"execution":"NOT_EXECUTED"
            })
        };
        let mut data = json!({"schema":"atto.library.layers.v1","status":"CANDIDATE_NOT_EXECUTED",
            "proof":{"compiledGuestCases":0,"freestandingImageLinked":false,"backendParityVerified":false},
            "sources":[unit("actor","actor.runtime",vec!["stdlib/alloc/x.atto"]),
              unit("std","os.process",vec!["stdlib/core/x.atto"]),unit("alloc","pure",vec!["stdlib/core/x.atto"]),unit("core","pure",vec![])]});
        let run = |v: &Value, p| plan(v.to_string().as_bytes(), p);
        for p in ["core", "alloc", "std"] {
            let output = run(&data, p).unwrap();
            assert!(!output["paths"].to_string().contains("actor"));
            assert!(!output["requiredCapabilities"].to_string().contains("actor"));
        }
        for p in ["actor", "alloc+actor"] {
            let output = run(&data, p).unwrap();
            assert_eq!(
                output["paths"],
                json!([
                    "stdlib/core/x.atto",
                    "stdlib/alloc/x.atto",
                    "stdlib/actor/x.atto"
                ])
            );
            assert_eq!(
                output["requiredCapabilities"],
                json!(["actor.runtime", "allocator"])
            );
        }
        let full = run(&data, "std+actor").unwrap();
        assert_eq!(full["paths"].as_array().unwrap().len(), 4);
        assert_eq!(
            full["requiredCapabilities"],
            json!(["actor.runtime", "allocator", "os.process"])
        );
        assert!(run(&data, "core+static-actor").is_err());
        for (i, dep) in [(0, "std"), (1, "actor"), (2, "actor"), (3, "actor")] {
            let mut bad = data.clone();
            bad["sources"][i as usize]["imports"] = json!([format!("stdlib/{dep}/x.atto")]);
            assert!(run(&bad, "std+actor").is_err());
        }
        for (i, cap) in [(0, "os.fs"), (0, "target.atomic"), (1, "actor.runtime")] {
            let mut bad = data.clone();
            bad["sources"][i as usize]["capabilities"] = json!([cap]);
            assert!(run(&bad, "core").is_err());
        }
        data["sources"][0]["layer"] = json!("std+actor");
        assert!(run(&data, "core").is_err());
    }
}
