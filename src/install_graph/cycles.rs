//! Packages that depend on each other, and what the terminal says about them.
//!
//! A cycle installs like any other graph, with each package once. It is still
//! worth a warning: none of its packages can be released or installed alone.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// More than this would push the rest of the install off the screen.
const MAX_SHOWN: usize = 5;

/// The chosen packages by name, each with its version and the names it needs.
#[derive(Debug, Clone, Default)]
pub(super) struct Graph(BTreeMap<String, (String, BTreeSet<String>)>);

impl Graph {
    /// A name can come twice: a project is there once as itself, and once as
    /// the published package that its dependencies need.
    pub(super) fn add<'a>(
        &mut self,
        name: &str,
        version: &str,
        dependencies: impl IntoIterator<Item = &'a String>,
    ) {
        self.0
            .entry(name.to_owned())
            .or_insert_with(|| (version.to_owned(), BTreeSet::new()))
            .1
            .extend(dependencies.into_iter().cloned());
    }

    /// At least one cycle for every package that is on one, and nothing else.
    /// Each starts and ends at its first name in the alphabet.
    pub(super) fn cycles(&self) -> BTreeSet<Vec<String>> {
        let core = self.core();
        let mut shown = BTreeSet::new();
        let mut found = BTreeSet::new();
        for start in &core {
            if shown.contains(start) {
                continue;
            }
            if let Some(members) = self.shortest_way_back(start, &core) {
                shown.extend(members.iter().copied());
                let first = (0..members.len())
                    .min_by_key(|&at| members[at])
                    .unwrap_or_default();
                found.insert(
                    members[first..]
                        .iter()
                        .chain(&members[..=first])
                        .map(|name| format!("{name}@{}", self.0[*name].0))
                        .collect(),
                );
            }
        }
        found
    }

    /// What is left after taking away, again and again, every package that
    /// needs nothing of the rest. Without a cycle that is nothing.
    fn core(&self) -> BTreeSet<&str> {
        let mut needed_by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut open: BTreeMap<&str, usize> = BTreeMap::new();
        for (name, (_, dependencies)) in &self.0 {
            let known = dependencies.iter().filter(|key| self.0.contains_key(*key));
            open.insert(name, known.clone().count());
            known.for_each(|key| needed_by.entry(key).or_default().push(name));
        }
        let mut done: Vec<&str> = open
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(name, _)| *name)
            .collect();
        while let Some(name) = done.pop() {
            open.remove(name);
            for user in needed_by.get(name).into_iter().flatten() {
                if let Some(count) = open.get_mut(user) {
                    *count -= 1;
                    if *count == 0 {
                        done.push(user);
                    }
                }
            }
        }
        open.into_keys().collect()
    }

    fn shortest_way_back<'a>(
        &'a self,
        start: &'a str,
        core: &BTreeSet<&'a str>,
    ) -> Option<Vec<&'a str>> {
        let mut came_from: BTreeMap<&str, &str> = BTreeMap::new();
        let mut queue = VecDeque::from([start]);
        while let Some(name) = queue.pop_front() {
            for next in &self.0[name].1 {
                if next == start {
                    let mut way = vec![name];
                    while let Some(before) = way.last().and_then(|at| came_from.get(at)) {
                        way.push(before);
                    }
                    way.reverse();
                    return Some(way);
                }
                if let Some(next) = core.get(next.as_str())
                    && !came_from.contains_key(next)
                {
                    came_from.insert(next, name);
                    queue.push_back(next);
                }
            }
        }
        None
    }
}

/// Print them on stderr, because stdout is for programs.
pub(super) fn report(graph: &Graph, atto: bool) {
    for line in warnings(&graph.cycles(), atto) {
        eprintln!("{line}");
    }
}

/// What to print about these cycles, line by line.
fn warnings(cycles: &BTreeSet<Vec<String>>, atto: bool) -> Vec<String> {
    let more = cycles.len().saturating_sub(MAX_SHOWN);
    let note = atto && !cycles.is_empty();
    cycles
        .iter()
        .take(MAX_SHOWN)
        .map(|cycle| {
            format!(
                "warning: circular dependency: {}",
                super::solver::render_constraint_path(cycle)
            )
        })
        .chain((more > 0).then(|| format!("warning: {more} more circular dependencies")))
        .chain(note.then(|| {
            "note: the Atto specification does not allow packages to depend on each other, \
             so a compiler can refuse to build them (E_PACKAGE_CYCLE)"
                .to_owned()
        }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(segments: &[&str]) -> Vec<String> {
        segments
            .iter()
            .map(|segment| (*segment).to_owned())
            .collect()
    }

    /// `"a b c"` is package `a`, which needs `b` and `c`.
    fn cycles(packages: &[&str]) -> Vec<String> {
        let mut graph = Graph::default();
        for package in packages {
            let (name, needs) = package.split_once(' ').unwrap_or((package, ""));
            let needs: Vec<String> = needs.split_whitespace().map(str::to_owned).collect();
            graph.add(name, "1", &needs);
        }
        graph.cycles().iter().map(|way| way.join(" ")).collect()
    }

    #[test]
    fn every_package_on_a_cycle_is_shown_on_one() {
        assert_eq!(cycles(&["a a"]), ["a@1 a@1"]);
        assert_eq!(cycles(&["b a", "a b"]), ["a@1 b@1 a@1"]);
        // Both ways in, and something that only leads there or away from there.
        assert_eq!(
            cycles(&["app b c", "c a leaf", "a b", "b c", "leaf"]),
            ["a@1 b@1 c@1 a@1"]
        );
        assert_eq!(
            cycles(&["a b c", "b a", "c a"]),
            ["a@1 b@1 a@1", "a@1 c@1 a@1"]
        );
        assert_eq!(
            cycles(&["a b", "b a c", "c d", "d c"]),
            ["a@1 b@1 a@1", "c@1 d@1 c@1"]
        );
    }

    #[test]
    fn a_graph_without_a_cycle_says_nothing() {
        assert!(cycles(&[]).is_empty());
        assert!(cycles(&["app a b", "a base", "b base", "base", "other gone"]).is_empty());
    }

    #[test]
    fn a_long_ring_is_one_cycle() {
        let ring: Vec<String> = (0..5_000)
            .map(|at| format!("p{at} p{}", (at + 1) % 5_000))
            .collect();
        let ring: Vec<&str> = ring.iter().map(String::as_str).collect();
        assert_eq!(cycles(&ring).len(), 1);
    }

    #[test]
    fn warnings_stay_short_and_mention_atto_only_for_atto() {
        let cycles: BTreeSet<_> = (0..7)
            .map(|at| {
                let name = format!("acme/p{at}@1.0.0");
                vec![name.clone(), name]
            })
            .collect();
        let lines = warnings(&cycles, false);
        assert_eq!(lines.len(), MAX_SHOWN + 1);
        assert_eq!(
            lines[0],
            "warning: circular dependency: acme/p0@1.0.0 -> acme/p0@1.0.0"
        );
        assert_eq!(lines[MAX_SHOWN], "warning: 2 more circular dependencies");
        assert!(
            warnings(&cycles, true)
                .last()
                .unwrap()
                .contains("E_PACKAGE_CYCLE")
        );
        assert!(warnings(&BTreeSet::new(), true).is_empty());
    }
}
