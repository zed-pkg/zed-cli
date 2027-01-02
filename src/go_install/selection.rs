//! Go's minimal version selection over the full module graph.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use anyhow::{Result, ensure};

use super::Requirement;
use super::version::Pin;

const MAX_VERSIONS: usize = 128;
const MAX_MODULES: usize = 64;
const MAX_EDGES: usize = 1024;

/// Modules that the graph must not refer to: the ones being built.
pub(super) struct MainModules<'a> {
    pub(super) name: &'a str,
    pub(super) excluded: &'a BTreeSet<Requirement>,
    pub(super) members: &'a BTreeSet<String>,
}

/// The highest required version of each module. `load` gives the requirements
/// of one version. A version that is not selected in the end can still
/// introduce requirements, so each one is loaded, and only once.
pub(super) fn select_versions(
    main: &MainModules<'_>,
    requirements: &BTreeSet<Requirement>,
    load: impl FnMut(&str, &Pin) -> Result<BTreeMap<String, Pin>>,
) -> Result<BTreeMap<String, Pin>> {
    Graph {
        edges: requirements.len(),
        queue: requirements.iter().cloned().collect(),
        visited: BTreeSet::new(),
        selected: BTreeMap::new(),
    }
    .resolve(main, load)
}

struct Graph {
    edges: usize,
    queue: VecDeque<Requirement>,
    visited: BTreeSet<Requirement>,
    selected: BTreeMap<String, Pin>,
}

impl Graph {
    fn resolve(
        mut self,
        main: &MainModules<'_>,
        mut load: impl FnMut(&str, &Pin) -> Result<BTreeMap<String, Pin>>,
    ) -> Result<BTreeMap<String, Pin>> {
        let mut omitted = BTreeSet::new();
        while let Some((path, pin)) = self.queue.pop_front() {
            ensure!(
                path != main.name && !main.members.contains(&path),
                "dependency on main module unsupported"
            );
            // A main-module exclusion removes this precise edge before any
            // fetch. Never synthesize an alternative from arbitrary go.sum rows.
            if main.excluded.contains(&(path.clone(), pin.clone())) {
                omitted.insert(path);
                continue;
            }
            if !self.visited.insert((path.clone(), pin.clone())) {
                continue;
            }
            ensure!(
                self.visited.len() <= MAX_VERSIONS,
                "too many module versions"
            );
            self.selected
                .entry(path.clone())
                .and_modify(|selected| *selected = pin.clone().max(selected.clone()))
                .or_insert_with(|| pin.clone());
            ensure!(self.selected.len() <= MAX_MODULES, "too many modules");
            let required = load(&path, &pin)?;
            self.edges += required.len();
            ensure!(self.edges <= MAX_EDGES, "too many module edges");
            self.queue.extend(required);
        }
        ensure!(
            omitted.iter().all(|path| self.selected.contains_key(path)),
            "excluded dependency has no remaining requirement"
        );
        Ok(self.selected)
    }
}
