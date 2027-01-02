//! Audit the effective root decision alongside every original requirement.
//! The compiler lock continues to describe the package's declared deps.
use super::{
    Entry, LOCKFILE_FILE, LockRequest, MAX_LOCK_BYTES, prepare, read_regular, replace_file,
};
use crate::atto_manifest;
use anyhow::{Context, Result as Checked, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Decisions {
    #[serde(default)]
    atto_override: Vec<Decision>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Decision {
    name: String,
    version: String,
    requested: Vec<String>,
}

fn decision(
    request: &LockRequest,
    entries: &[Entry],
    name: &str,
    version: &str,
) -> Checked<Decision> {
    let direct = request
        .wanted
        .iter()
        .filter(|edge| edge.name == name)
        .map(|edge| format!("{} {}", edge.by, edge.requirement));
    let transitive = entries.iter().flat_map(|entry| {
        entry.deps.iter().filter_map(move |dep| {
            let (key, declared) = dep.rsplit_once('@')?;
            (key == name).then(|| format!("{} ={declared}", entry.name))
        })
    });
    let requested = direct
        .chain(transitive)
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        !requested.is_empty()
            && entries
                .iter()
                .any(|e| e.name == name && e.version == version),
        "unused or unsatisfied Atto override {name}@{version}"
    );
    Ok(Decision {
        name: name.to_owned(),
        version: version.to_owned(),
        requested: requested.into_iter().collect(),
    })
}

pub(crate) fn record_overrides(
    project: &Path,
    frozen: bool,
    pins: &BTreeMap<String, String>,
    report: &mut impl std::io::Write,
) -> Checked<()> {
    if pins.is_empty() && (!frozen || atto_manifest::authority(project).is_none()) {
        return Ok(());
    }
    let path = project.join(LOCKFILE_FILE);
    let text = read_regular(&path)?.context("missing Zed lock")?;
    if pins.is_empty() {
        ensure!(
            toml::from_str::<Decisions>(&text)?.atto_override.is_empty(),
            "--frozen: stale Atto override decisions"
        );
        return Ok(());
    }
    let request = atto_manifest::lock_request(project)?.context("missing Atto manifest")?;
    ensure!(
        &request.pins == pins,
        "Atto overrides changed during install"
    );
    let (_stage, entries, _projection) = prepare(project, &request)?;
    let decisions = Decisions {
        atto_override: pins
            .iter()
            .map(|(name, pin)| decision(&request, &entries, name, pin))
            .collect::<Checked<Vec<_>>>()?,
    };
    if frozen {
        ensure!(
            toml::from_str::<Decisions>(&text)? == decisions,
            "--frozen: Atto overrides or their original requirements changed"
        );
    } else {
        let combined = format!("{text}\n{}", toml::to_string(&decisions)?);
        ensure!(
            combined.len() <= MAX_LOCK_BYTES,
            "Atto override audit exceeds compiler lock limit"
        );
        zed_interfaces::lockfile::Lockfile::parse(&combined)?;
        replace_file(&path, combined.as_bytes())?;
    }
    for item in decisions.atto_override {
        writeln!(
            report,
            "Atto override {}@{} requested by {}",
            item.name,
            item.version,
            item.requested.join(", ")
        )?;
    }
    Ok(())
}
