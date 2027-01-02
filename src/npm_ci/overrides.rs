//! Root override rules change the requirements used to choose and verify a
//! package. Keep the declared requirements in the lock so npm can read it.
use super::range::{Spec, Want};
use super::tree::{self, Edge};
use super::valid_name;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) struct Overrides(BTreeMap<String, String>);

impl Overrides {
    pub(super) fn from_root(root: &Value) -> Result<Self> {
        let Some(rules) = root.get("overrides") else {
            return Ok(Self(BTreeMap::new()));
        };
        let rules = rules.as_object().context("overrides must be an object")?;
        let direct: BTreeMap<_, _> = tree::edges(root, true)?
            .into_iter()
            .map(|edge| (edge.name, edge.spec))
            .collect();
        rules
            .iter()
            .map(|(name, value)| rule(name, value, &direct))
            .collect::<Result<_>>()
            .map(Self)
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub(super) fn edges(&self, item: &Value, dev: bool) -> Result<Vec<Edge>> {
        let edges = tree::edges(item, dev)?;
        if self.0.is_empty() {
            return Ok(edges);
        }
        edges
            .into_iter()
            .map(|edge| {
                let Some(spec) = self.0.get(&edge.name) else {
                    return Ok(edge);
                };
                ensure!(
                    matches!(
                        Spec::parse(&edge.spec),
                        Ok(Spec::Registry { name: None, .. })
                    ),
                    "cannot override the source of {} with a version",
                    edge.name
                );
                Ok(Edge {
                    spec: spec.clone(),
                    ..edge
                })
            })
            .collect()
    }
}

fn rule(name: &str, value: &Value, direct: &BTreeMap<String, String>) -> Result<(String, String)> {
    ensure!(valid_name(name), "unsupported npm override selector");
    let value = match value {
        Value::Object(fields) if fields.len() == 1 => value["."].as_str(),
        other => other.as_str(),
    }
    .with_context(|| {
        format!("unsupported npm override for {name}, expected a version or a single `.` rule")
    })?;
    let spec = match value.strip_prefix('$') {
        Some(key) => direct.get(key).map(String::as_str).with_context(|| {
            format!("npm override for {name} refers to an unknown direct dependency")
        })?,
        None => value,
    };
    ensure!(
        !spec.trim().is_empty()
            && matches!(
                Spec::parse(spec),
                Ok(Spec::Registry {
                    name: None,
                    want: Want::Range(_)
                })
            ),
        "npm override for {name} must be a registry version or range"
    );
    ensure!(
        direct.get(name).is_none_or(|requested| requested == spec),
        "EOVERRIDE: npm override conflicts with direct dependency {name}"
    );
    Ok((name.to_owned(), spec.to_owned()))
}
