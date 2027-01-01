//! What `zed publish` refuses because packages depend on each other.
//!
//! They compile and install, but no one of them can be released or checked
//! alone. The registry has the same check (`workers/shared/circular.js` in
//! zed-infra), and both run the cases in `circular-publish-v1.json`. Asking here
//! too gives the answer before anything is uploaded, and sees what the registry
//! cannot: packages in local folders that are not published yet.

use super::artifact::split_key;
use super::cycles::Graph;
use super::resolver::{project_trust_anchors, run_with_pool};
use super::solver::{RegistrySource, SolveSource, SolverWorkspace, WorkspaceMember};
use super::*;
use crate::pack::PackagedTarget;
use crate::versions;

/// The registry refuses more than this as well, because it cannot check them.
const MAX_FOLLOWED: usize = 400;

type Dependencies = BTreeMap<String, String>;

/// Answers each `(name, requirement)` with the newest version that fits and
/// what that one depends on. `None` is a package that cannot be found.
trait Lookup {
    fn newest(
        &mut self,
        wanted: &[(String, String)],
    ) -> Result<Vec<Option<(String, Dependencies)>>>;
}

#[derive(Debug, PartialEq, Eq)]
enum Found {
    Cycles(BTreeSet<Vec<String>>),
    TooMany,
}

/// Stop when one of these packages is on a cycle or leads to one.
pub(crate) fn refuse_cycles(
    project: &Path,
    cfg: &Config,
    packages: &[PackagedTarget],
) -> Result<()> {
    let with_dependencies: Vec<&Manifest> = packages
        .iter()
        .map(|package| &package.manifest)
        .filter(|manifest| !manifest.dependencies.is_empty())
        .collect();
    if with_dependencies.is_empty() {
        return Ok(());
    }
    let context = cfg.mirror_context(project_trust_anchors(project));
    let registry = context.open(&cfg.registry)?;
    let mut local = local_packages(project);
    for package in packages {
        local.insert(
            package.manifest.full_name(),
            WorkspaceMember::of(&package.manifest),
        );
    }
    run_with_pool(cfg, &context, DEFAULT_INSTALL_CONCURRENCY, |pool| {
        let mut lookup = Published {
            source: RegistrySource::new(registry.as_ref(), pool),
            local,
            // A folder has no other way to say that a package is not there.
            may_be_unreachable: !cfg.registry.starts_with("file://"),
        };
        for manifest in with_dependencies {
            let (name, version) = (manifest.full_name(), &manifest.package.version);
            if let Some(why) = refusal(&find(&name, version, &manifest.dependencies, &mut lookup)?)
            {
                bail!("{name}@{version} cannot be published: {why}");
            }
        }
        Ok(())
    })
}

fn refusal(found: &Found) -> Option<String> {
    match found {
        Found::TooMany => Some(format!(
            "it leads to more than {MAX_FOLLOWED} dependencies, and so many cannot be checked \
             for circular dependencies"
        )),
        Found::Cycles(cycles) if cycles.is_empty() => None,
        Found::Cycles(cycles) => {
            let ways: Vec<String> = cycles.iter().map(|way| way.join(" -> ")).collect();
            Some(format!(
                "packages that depend on each other are not accepted.\n\
                 Circular dependencies found:\n  {}\n\
                 Move what they share into a package of its own, or make them one package.",
                ways.join("\n  ")
            ))
        }
    }
}

/// Follow everything that this version depends on, level by level.
fn find(
    name: &str,
    version: &str,
    dependencies: &Dependencies,
    lookup: &mut impl Lookup,
) -> Result<Found> {
    let mut graph = Graph::default();
    let mut seen = BTreeSet::new();
    let mut level = vec![(name.to_owned(), version.to_owned(), dependencies.clone())];
    while !level.is_empty() {
        let mut wanted = Vec::new();
        for (at, version, dependencies) in &level {
            graph.add(at, version, dependencies.keys());
            for (dependency, requirement) in dependencies {
                let key = (dependency.clone(), requirement.clone());
                // Any version of the package itself closes the cycle. What an
                // older one needs does not matter.
                if seen.insert(key.clone()) && dependency != name {
                    wanted.push(key);
                }
            }
        }
        if seen.len() > MAX_FOLLOWED {
            return Ok(Found::TooMany);
        }
        let found = lookup.newest(&wanted)?;
        level = wanted
            .into_iter()
            .zip(found)
            .filter_map(|((name, _), found)| {
                found.map(|(version, dependencies)| (name, version, dependencies))
            })
            .collect();
    }
    Ok(Found::Cycles(graph.cycles()))
}

/// Members of the workspace, and everything that path dependencies lead to.
/// A folder that cannot be read is no reason to stop here: packing has read
/// what the package itself needs, and the registry checks again.
fn local_packages(project: &Path) -> BTreeMap<String, WorkspaceMember> {
    let mut found = SolverWorkspace::discover(project).members;
    let mut seen = BTreeSet::new();
    let mut folders = vec![project.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(folder) = folder.canonicalize() else {
            continue;
        };
        if !seen.insert(folder.clone()) {
            continue;
        }
        let Ok(manifest) =
            crate::config::read_dependency_manifest(&folder).or_else(|_| read_manifest(&folder))
        else {
            continue;
        };
        if let Ok(paths) = crate::local_overrides::read(&folder)
            && let Ok(paths) =
                crate::local_overrides::resolve(&folder, manifest.modules_dir(), &paths)
        {
            folders.extend(paths.into_values());
        }
        found.insert(manifest.full_name(), WorkspaceMember::of(&manifest));
    }
    found
}

/// The registry as it will be when the local packages are published too.
struct Published<'a> {
    source: RegistrySource<'a>,
    local: BTreeMap<String, WorkspaceMember>,
    may_be_unreachable: bool,
}

impl Lookup for Published<'_> {
    fn newest(
        &mut self,
        wanted: &[(String, String)],
    ) -> Result<Vec<Option<(String, Dependencies)>>> {
        wanted
            .iter()
            .map(|(name, requirement)| self.newest_of(name, requirement))
            .collect()
    }
}

impl Published<'_> {
    fn newest_of(
        &mut self,
        key: &str,
        requirement: &str,
    ) -> Result<Option<(String, Dependencies)>> {
        let (org, name) = split_key(key)?;
        let published = match self.source.package(&org, &name) {
            Ok(package) => Some(package),
            Err(error) => {
                if self.may_be_unreachable && !crate::registry::is_final_answer(&error) {
                    warn_unchecked(key, &error);
                }
                None
            }
        };
        let fits = |scheme, version: &str| {
            versions::requirement_matches(key, scheme, requirement, version)
        };
        let mut candidates: Vec<String> = published
            .iter()
            .flat_map(|package| {
                let scheme = package.version_scheme;
                package
                    .versions
                    .iter()
                    .filter(move |version| fits(scheme, version))
            })
            .cloned()
            .collect();
        // What is published cannot change, so it counts before the folder.
        let local = self
            .local
            .get(key)
            .filter(|local| fits(local.scheme, &local.version))
            .filter(|local| !candidates.contains(&local.version));
        candidates.extend(local.map(|local| local.version.clone()));
        versions::sort_desc(key, &mut candidates);
        for version in candidates {
            if let Some(local) = local.filter(|local| local.version == version) {
                return Ok(Some((version, local.dependencies.clone())));
            }
            let Some(package) = &published else {
                continue;
            };
            let candidate =
                self.source
                    .candidate(key, &org, &name, &version, package.version_scheme);
            match candidate {
                Ok(candidate) if candidate.version.yanked => {}
                Ok(candidate) => return Ok(Some((version, candidate.dependencies))),
                // Listed, but it cannot be loaded. That is not this package's
                // fault, and the registry goes on without it too.
                Err(error) => {
                    if !crate::registry::is_final_answer(&error) {
                        warn_unchecked(&format!("{key}@{version}"), &error);
                    }
                    return Ok(Some((version, Dependencies::new())));
                }
            }
        }
        Ok(None)
    }
}

fn warn_unchecked(package: &str, error: &anyhow::Error) {
    eprintln!("warning: could not look for circular dependencies through {package}: {error:#}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Shared {
        cases: Vec<Case>,
    }

    #[derive(Deserialize)]
    struct Case {
        id: String,
        publish: New,
        registry: BTreeMap<String, Dependencies>,
        circles: BTreeSet<Vec<String>>,
    }

    #[derive(Deserialize)]
    struct New {
        name: String,
        version: String,
        dependencies: Dependencies,
    }

    struct Memory(BTreeMap<String, Dependencies>);

    impl Lookup for Memory {
        fn newest(
            &mut self,
            wanted: &[(String, String)],
        ) -> Result<Vec<Option<(String, Dependencies)>>> {
            let answer = |(name, requirement): &(String, String)| {
                let mut versions: Vec<String> = self
                    .0
                    .keys()
                    .filter_map(|full| full.rsplit_once('@'))
                    .filter(|(at, version)| {
                        at == name && versions::satisfies(name, requirement, version)
                    })
                    .map(|(_, version)| version.to_owned())
                    .collect();
                versions::sort_desc(name, &mut versions);
                let version = versions.into_iter().next()?;
                let dependencies = self.0[&format!("{name}@{version}")].clone();
                Some((version, dependencies))
            };
            Ok(wanted.iter().map(answer).collect())
        }
    }

    #[test]
    fn the_registry_and_zed_refuse_the_same_packages() {
        let shared: Shared = serde_json::from_str(include_str!(
            "../../tests/fixtures/circular-publish-v1.json"
        ))
        .unwrap();
        assert!(shared.cases.len() >= 12);
        for case in shared.cases {
            let New {
                name,
                version,
                dependencies,
            } = case.publish;
            let found = find(&name, &version, &dependencies, &mut Memory(case.registry)).unwrap();
            assert_eq!(refusal(&found).is_some(), !case.circles.is_empty());
            assert_eq!(found, Found::Cycles(case.circles), "{}", case.id);
        }
    }

    #[test]
    fn too_many_dependencies_are_refused_and_not_passed() {
        let many = (0..=MAX_FOLLOWED)
            .map(|at| (format!("@a.b.p{at}"), "=1.0.0".to_owned()))
            .collect();
        let found = find("@a.b.top", "1.0.0", &many, &mut Memory(BTreeMap::new())).unwrap();
        assert_eq!(found, Found::TooMany);
        assert!(refusal(&found).unwrap().contains("more than 400"));
    }
}
