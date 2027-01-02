//! Cargo locks include dependencies of every target, including inactive ones.
//! Compilation and target-specific feature isolation still belong to Cargo.
use super::{Edge, Names, Version, VersionReq, sparse_path};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;

pub(super) type Direct = BTreeMap<String, Edge>;

fn dependency(value: &toml::Value) -> Result<Edge> {
    let (pin, defaults, features) = if let Some(raw) = value.as_str() {
        (raw, true, Names::new())
    } else {
        let fields = value.as_table().context("expected exact dependency")?;
        ensure!(
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "version" | "default-features" | "features")),
            "unsupported native direct dependency options"
        );
        let pin = fields
            .get("version")
            .and_then(toml::Value::as_str)
            .context("missing direct version")?;
        let defaults = fields
            .get("default-features")
            .map(|v| v.as_bool().context("invalid default-features"))
            .transpose()?
            .unwrap_or(true);
        let features = fields
            .get("features")
            .map(|v| -> Result<Names> {
                let values = v.as_array().context("invalid direct features")?;
                ensure!(values.len() <= 256, "too many direct features");
                values
                    .iter()
                    .map(|v| {
                        let name = v.as_str().context("invalid direct feature")?;
                        ensure!(
                            !name.is_empty() && !name.contains(['/', ':', '?']),
                            "invalid direct feature"
                        );
                        Ok(name.to_owned())
                    })
                    .collect()
            })
            .transpose()?
            .unwrap_or_default();
        (pin, defaults, features)
    };
    let version = Version::parse(
        pin.strip_prefix('=')
            .context("requires exact locked dependencies")?,
    )?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty(),
        "expected stable version"
    );
    Ok(Edge {
        requirement: VersionReq::parse(pin)?,
        defaults,
        features,
    })
}

fn merge(mut all: Direct, table: &toml::Table) -> Result<Direct> {
    let Some(deps) = table.get("dependencies") else {
        return Ok(all);
    };
    for (name, raw) in deps.as_table().context("invalid dependencies")? {
        sparse_path(name)?;
        let edge = dependency(raw).with_context(|| format!("native dependency {name}"))?;
        if let Some(previous) = all.get_mut(name) {
            ensure!(
                previous.requirement == edge.requirement,
                "conflicting target versions for {name}"
            );
            previous.defaults |= edge.defaults;
            previous.features.extend(edge.features);
            ensure!(previous.features.len() <= 256, "too many direct features");
        } else {
            ensure!(all.len() < 128, "too many native crates");
            all.insert(name.clone(), edge);
        }
    }
    Ok(all)
}

pub(super) fn collect(doc: &toml::Table) -> Result<Direct> {
    let root = merge(Direct::new(), doc)?;
    let Some(targets) = doc.get("target") else {
        return Ok(root);
    };
    let targets = targets.as_table().context("invalid target table")?;
    ensure!(targets.len() <= 128, "too many native targets");
    targets.iter().try_fold(root, |all, (selector, value)| {
        let table = value.as_table().context("invalid target entry")?;
        ensure!(
            !selector.trim().is_empty() && table.keys().all(|k| k == "dependencies"),
            "unsupported target dependency table"
        );
        merge(all, table)
    })
}
