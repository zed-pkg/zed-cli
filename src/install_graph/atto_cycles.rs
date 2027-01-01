//! Atto packages cannot depend on each other in a circle.
//!
//! Other ecosystems allow that, and the solver ends such a circle by itself.
//! Every Atto compiler refuses it (atto-spec, `package-dependencies-v1`,
//! section 5), so installing it would only move the error to the next build.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, bail};
use zed_interfaces::manifest::Manifest;

/// The dependencies of each Atto package in the graph, by its full name.
#[derive(Debug, Default)]
pub(super) struct AttoGraph<'a> {
    edges: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> AttoGraph<'a> {
    /// A graph that starts with the project itself, when an Atto manifest
    /// describes it. A dependency may lead back to it.
    pub(super) fn of_project(project: &Path, manifest: &'a Manifest, name: &'a str) -> Self {
        let mut graph = Self::default();
        if crate::atto_manifest::authority(project).is_some() {
            graph.add(name, &manifest.dependencies);
        }
        graph
    }

    /// The first package of a name counts, so the project outranks a published
    /// version of itself.
    pub(super) fn add(&mut self, name: &'a str, dependencies: &'a BTreeMap<String, String>) {
        self.edges
            .entry(name)
            .or_insert_with(|| dependencies.keys().map(String::as_str).collect());
    }

    pub(super) fn refuse_cycle(&self) -> Result<()> {
        if let Some(cycle) = self.cycle() {
            bail!(
                "E_PACKAGE_CYCLE: these Atto packages depend on each other in a circle, and no Atto compiler can build that:\n  {}\nMove what they share into a package of its own, or choose versions without the circle",
                cycle.join(" -> ")
            );
        }
        Ok(())
    }

    /// The first circle by name, closed: `a -> b -> a`. Without recursion,
    /// because a registry decides how deep the graph is.
    fn cycle(&self) -> Option<Vec<&'a str>> {
        let mut done = BTreeSet::new();
        for start in self.edges.keys().copied() {
            let mut path = vec![(start, 0)];
            let mut on_path = BTreeSet::from([start]);
            while let Some((name, next)) = path.last_mut() {
                let Some(dependency) = self.edges[*name].get(*next).copied() else {
                    on_path.remove(*name);
                    done.insert(*name);
                    path.pop();
                    continue;
                };
                *next += 1;
                if on_path.contains(dependency) {
                    return Some(
                        path.iter()
                            .map(|(name, _)| *name)
                            .skip_while(|name| *name != dependency)
                            .chain([dependency])
                            .collect(),
                    );
                }
                if self.edges.contains_key(dependency) && !done.contains(dependency) {
                    on_path.insert(dependency);
                    path.push((dependency, 0));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cycle_in(packages: &[(&str, &[&str])]) -> Option<String> {
        let packages: Vec<(&str, BTreeMap<String, String>)> = packages
            .iter()
            .map(|(name, all)| {
                let all = all.iter().map(|one| ((*one).into(), "=1.0.0".into()));
                (*name, all.collect())
            })
            .collect();
        let mut graph = AttoGraph::default();
        for (name, dependencies) in &packages {
            graph.add(name, dependencies);
        }
        graph.cycle().map(|cycle| cycle.join(" "))
    }

    #[test]
    fn finds_only_real_circles_and_names_them_without_the_way_there() {
        assert_eq!(cycle_in(&[]), None);
        let diamond: &[(&str, &[&str])] = &[
            ("a", &["b", "c"]),
            ("b", &["d"]),
            ("c", &["b", "d"]),
            ("d", &[]),
        ];
        assert_eq!(cycle_in(diamond), None);
        assert_eq!(cycle_in(&[("a", &["elsewhere"])]), None);
        assert_eq!(cycle_in(&[("a", &["a"])]).as_deref(), Some("a a"));
        let behind: &[(&str, &[&str])] =
            &[("a", &["b"]), ("b", &["c"]), ("c", &["d", "b"]), ("d", &[])];
        assert_eq!(cycle_in(behind).as_deref(), Some("b c b"));
    }

    #[test]
    fn the_first_package_of_a_name_counts() {
        assert_eq!(cycle_in(&[("a", &[]), ("b", &["a"]), ("a", &["b"])]), None);
    }

    #[test]
    fn a_very_long_circle_needs_no_deep_stack() {
        let names: Vec<String> = (0..10_000).map(|at| format!("p{at:05}")).collect();
        let next: Vec<BTreeMap<String, String>> = (0..names.len())
            .map(|at| BTreeMap::from([(names[(at + 1) % names.len()].clone(), String::new())]))
            .collect();
        let mut graph = AttoGraph::default();
        for (name, dependencies) in names.iter().zip(&next) {
            graph.add(name, dependencies);
        }
        assert_eq!(graph.cycle().map(|cycle| cycle.len()), Some(10_001));
    }
}
