use super::artifact::{split_key, validate_version_identity};
use super::*;
use crate::local_registry::{self, LocalIndex};
use crate::names::Named;
use crate::versions;
use zed_interfaces::registry::PackageMetadata;
use zed_interfaces::version::VersionScheme;

/// Registry-controlled dependency graphs must not grow provenance paths until
/// recursive solving exhausts the process stack or memory.
const MAX_DEPENDENCY_DEPTH: usize = 256;
const MAX_GRAPH_COORDINATES: usize = 10_000;

#[derive(Debug, Clone, Default)]
pub(crate) struct PreparedInstall {
    packages: BTreeMap<String, Candidate>,
    /// Without the project itself.
    pub(super) graph: super::cycles::Graph,
    pub(crate) report: PrefetchReport,
}

impl PreparedInstall {
    fn from_solved(solved: SolveState, downloaded: usize) -> Self {
        let mut graph = super::cycles::Graph::default();
        for (key, chosen) in &solved.registry {
            graph.add(key, &chosen.version.version, chosen.dependencies.keys());
        }
        for (key, member) in &solved.workspace {
            graph.add(key, &member.version, member.dependencies.keys());
        }
        Self {
            report: PrefetchReport {
                resolved: solved.registry.len(),
                downloaded,
            },
            graph,
            packages: solved.registry,
        }
    }

    pub(crate) fn exact_requirements(&self) -> BTreeMap<String, String> {
        self.packages
            .iter()
            .map(|(key, candidate)| (key.clone(), candidate.exact_requirement.clone()))
            .collect()
    }

    #[cfg(test)]
    fn selected_version(&self, key: &str) -> Option<&str> {
        self.packages
            .get(key)
            .map(|candidate| candidate.version.version.as_str())
    }
}

#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub(super) version: VersionMetadata,
    scheme: VersionScheme,
    pub(super) dependencies: BTreeMap<String, String>,
    exact_requirement: String,
}

#[derive(Debug, Clone)]
pub(super) struct CandidateRequest {
    key: String,
    org: String,
    name: String,
    version: String,
    scheme: VersionScheme,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Constraint {
    requirement: String,
    path: Vec<String>,
    propagate: bool,
}

#[derive(Debug, Clone)]
pub(super) struct WorkspaceMember {
    pub(super) version: String,
    pub(super) scheme: VersionScheme,
    pub(super) dependencies: BTreeMap<String, String>,
}

impl WorkspaceMember {
    pub(super) fn of(manifest: &Manifest) -> Self {
        Self {
            version: manifest.package.version.clone(),
            scheme: manifest.package.version_scheme,
            dependencies: manifest.dependencies.clone(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct SolverWorkspace {
    pub(super) members: BTreeMap<String, WorkspaceMember>,
}

impl SolverWorkspace {
    pub(super) fn discover(project: &Path) -> Self {
        let mut current = Some(project);
        while let Some(directory) = current {
            if directory.join(MANIFEST_FILE).is_file()
                && let Ok(manifest) = read_manifest(directory)
                && let Some(workspace) = manifest.workspace.as_ref()
            {
                return Self::collect(directory, &workspace.members);
            }
            current = directory.parent();
        }
        Self::default()
    }

    fn collect(root: &Path, patterns: &[String]) -> Self {
        let mut workspace = Self::default();
        for pattern in patterns {
            let mut candidates = vec![root.to_path_buf()];
            for segment in pattern.split('/') {
                let mut next = Vec::new();
                for base in &candidates {
                    if segment.contains('*') {
                        let Ok(glob) = Glob::new(segment) else {
                            continue;
                        };
                        let matcher = glob.compile_matcher();
                        if let Ok(entries) = fs::read_dir(base) {
                            for entry in entries.flatten() {
                                let name = entry.file_name();
                                if entry.path().is_dir()
                                    && matcher.is_match(Path::new(&name))
                                    && !name.to_string_lossy().starts_with('.')
                                {
                                    next.push(entry.path());
                                }
                            }
                        }
                    } else {
                        let candidate = base.join(segment);
                        if candidate.is_dir() {
                            next.push(candidate);
                        }
                    }
                }
                candidates = next;
            }
            for member_dir in candidates {
                if let Ok(member) = read_manifest(&member_dir) {
                    workspace.members.insert(
                        member.full_name(),
                        WorkspaceMember {
                            version: member.package.version,
                            scheme: member.package.version_scheme,
                            dependencies: member.dependencies,
                        },
                    );
                }
            }
        }
        workspace
    }
}

fn constraint_depth(constraints: &[Constraint]) -> usize {
    constraints
        .iter()
        .map(|constraint| constraint.path.len())
        .min()
        .unwrap_or(usize::MAX)
}

// Both are functions of their own because `solve` calls itself once per level
// of the tree, and every local of it takes stack on each level.
fn warn_unreadable(key: &str, constraints: &[Constraint], versions: &[String]) {
    for constraint in constraints {
        versions::warn_unreadable(key, &constraint.requirement, versions);
    }
}

fn no_version(
    key: String,
    constraints: Vec<Constraint>,
    available: Vec<String>,
    yanked: &[String],
    latest: Option<&str>,
    attempts: Vec<(String, Box<SolveFailure>)>,
) -> Box<SolveFailure> {
    let withdrawn = (!yanked.is_empty() && attempts.is_empty())
        .then(|| versions::withdrawn(&key, yanked, latest));
    Box::new(SolveFailure {
        key,
        constraints,
        available: if withdrawn.is_some() {
            Vec::new()
        } else {
            available
        },
        selected: None,
        withdrawn,
        attempts,
    })
}

pub(super) fn render_constraint_path(path: &[String]) -> String {
    const HEAD: usize = 4;
    const TAIL: usize = 8;
    if path.len() <= HEAD + TAIL {
        return path.join(" -> ");
    }
    let omitted = path.len() - HEAD - TAIL;
    format!(
        "{} -> ... {omitted} segment(s) omitted ... -> {}",
        path[..HEAD].join(" -> "),
        path[path.len() - TAIL..].join(" -> ")
    )
}

#[derive(Debug, Clone, Default)]
struct SolveState {
    atto_pins: BTreeMap<String, String>,
    constraints: BTreeMap<String, Vec<Constraint>>,
    registry: BTreeMap<String, Candidate>,
    workspace: BTreeMap<String, WorkspaceMember>,
}

impl SolveState {
    fn add_constraint(&mut self, key: String, mut constraint: Constraint) -> Result<bool> {
        split_key(&key)?;
        if let Some(version) = self.atto_pins.get(&key) {
            constraint.requirement = format!("={version}");
        }
        let depth = constraint.path.len().saturating_sub(1);
        if depth > MAX_DEPENDENCY_DEPTH {
            bail!(
                "dependency graph exceeds the maximum depth of {MAX_DEPENDENCY_DEPTH} while resolving `{key}` via {}; refusing",
                render_constraint_path(&constraint.path)
            );
        }
        if !self.constraints.contains_key(&key) && self.constraints.len() >= MAX_GRAPH_COORDINATES {
            bail!(
                "dependency graph exceeds the {MAX_GRAPH_COORDINATES}-coordinate limit while adding `{key}`; refusing"
            );
        }
        let constraints = self.constraints.entry(key).or_default();
        if constraints.contains(&constraint) {
            return Ok(false);
        }
        constraints.push(constraint);
        constraints.sort();
        Ok(true)
    }

    fn unresolved_depth(&self) -> Option<usize> {
        self.constraints
            .iter()
            .filter(|(key, _)| {
                !self.registry.contains_key(*key) && !self.workspace.contains_key(*key)
            })
            .map(|(_, constraints)| constraint_depth(constraints))
            .min()
    }

    fn unresolved_key(&self) -> Option<String> {
        self.constraints
            .iter()
            .filter(|(key, _)| {
                !self.registry.contains_key(*key) && !self.workspace.contains_key(*key)
            })
            .min_by(
                |(left_key, left_constraints), (right_key, right_constraints)| {
                    constraint_depth(left_constraints)
                        .cmp(&constraint_depth(right_constraints))
                        .then_with(|| left_key.cmp(right_key))
                },
            )
            .map(|(key, _)| key.clone())
    }
}

#[derive(Debug, Clone)]
struct SolveFailure {
    key: String,
    constraints: Vec<Constraint>,
    available: Vec<String>,
    selected: Option<String>,
    withdrawn: Option<String>,
    attempts: Vec<(String, Box<SolveFailure>)>,
}

impl SolveFailure {
    fn selected(key: &str, constraints: &[Constraint], version: &str) -> Box<Self> {
        Box::new(Self {
            key: key.to_string(),
            constraints: constraints.to_vec(),
            available: Vec::new(),
            selected: Some(version.to_string()),
            withdrawn: None,
            attempts: Vec::new(),
        })
    }

    fn render(&self) -> String {
        let mut lines = Vec::new();
        self.render_into(0, &mut lines);
        lines.join("\n")
    }

    fn render_into(&self, depth: usize, lines: &mut Vec<String>) {
        let indent = "  ".repeat(depth);
        if let Some(reason) = &self.withdrawn {
            lines.push(format!("{indent}version conflict: {reason}"));
        }
        match self.selected.as_deref() {
            Some(version) => lines.push(format!(
                "{indent}version conflict for {}: selected {version}, but it does not satisfy every active requirement",
                self.key
            )),
            None if self.withdrawn.is_some() => {}
            None => lines.push(format!(
                "{indent}version conflict for {}: no version satisfies every active requirement",
                self.key
            )),
        }
        for constraint in self.constraints.iter().take(32) {
            lines.push(format!(
                "{indent}  - `{}` via {}",
                constraint.requirement,
                render_constraint_path(&constraint.path)
            ));
        }
        if self.constraints.len() > 32 {
            lines.push(format!(
                "{indent}  - ... {} additional requirement paths omitted",
                self.constraints.len() - 32
            ));
        }
        if !self.available.is_empty() {
            lines.push(format!(
                "{indent}  available versions: {}",
                self.available.join(", ")
            ));
        }
        for (version, failure) in self.attempts.iter().take(8) {
            lines.push(format!("{indent}  candidate {version} led to:"));
            failure.render_into(depth + 2, lines);
        }
        if self.attempts.len() > 8 {
            lines.push(format!(
                "{indent}  ... {} additional candidate failures omitted",
                self.attempts.len() - 8
            ));
        }
    }
}

enum SearchOutcome {
    Solved(SolveState),
    // In a box, so that each level of the search takes less stack.
    Unsatisfiable(Box<SolveFailure>),
}

pub(super) trait SolveSource {
    fn package(&mut self, org: &str, name: &str) -> Result<PackageMetadata>;
    fn candidate(
        &mut self,
        key: &str,
        org: &str,
        name: &str,
        version: &str,
        scheme: VersionScheme,
    ) -> Result<Candidate>;

    fn prefetch(&mut self, requests: &[CandidateRequest]) -> Result<()> {
        for request in requests {
            self.candidate(
                &request.key,
                &request.org,
                &request.name,
                &request.version,
                request.scheme,
            )?;
        }
        Ok(())
    }

    fn downloaded(&self) -> usize;
}

pub(super) struct RegistrySource<'a> {
    registry: &'a dyn Registry,
    pool: &'a FetchPool,
    packages: BTreeMap<String, PackageMetadata>,
    candidates: BTreeMap<(String, String), Candidate>,
    next_sequence: usize,
    buffered: BTreeMap<usize, Result<FetchResult>>,
    downloaded: usize,
}

impl<'a> RegistrySource<'a> {
    pub(super) fn new(registry: &'a dyn Registry, pool: &'a FetchPool) -> Self {
        Self {
            registry,
            pool,
            packages: BTreeMap::new(),
            candidates: BTreeMap::new(),
            next_sequence: 0,
            buffered: BTreeMap::new(),
            downloaded: 0,
        }
    }
}

impl SolveSource for RegistrySource<'_> {
    fn package(&mut self, org: &str, name: &str) -> Result<PackageMetadata> {
        let key = crate::names::join(org, name);
        if let Some(package) = self.packages.get(&key) {
            return Ok(package.clone());
        }
        let package = self.registry.get_package(org, name)?;
        if !package.is(org, name) {
            bail!(
                "registry returned package `{}` while resolving `{key}`; refusing",
                package.key()
            );
        }
        self.packages.insert(key, package.clone());
        Ok(package)
    }

    fn candidate(
        &mut self,
        key: &str,
        org: &str,
        name: &str,
        version: &str,
        scheme: VersionScheme,
    ) -> Result<Candidate> {
        let cache_key = (key.to_string(), version.to_string());
        if let Some(candidate) = self.candidates.get(&cache_key) {
            return Ok(candidate.clone());
        }

        let request = CandidateRequest {
            key: key.to_string(),
            org: org.to_string(),
            name: name.to_string(),
            version: version.to_string(),
            scheme,
        };
        self.prefetch(std::slice::from_ref(&request))?;
        self.candidates
            .get(&cache_key)
            .cloned()
            .with_context(|| format!("candidate prefetch produced no result for {key}@{version}"))
    }

    fn prefetch(&mut self, requests: &[CandidateRequest]) -> Result<()> {
        let mut pending = Vec::new();
        for request in requests {
            let cache_key = (request.key.clone(), request.version.clone());
            if self.candidates.contains_key(&cache_key) {
                continue;
            }

            let metadata =
                self.registry
                    .get_version(&request.org, &request.name, &request.version)?;
            validate_version_identity(&metadata, &request.org, &request.name, &request.version)?;
            let exact_requirement = exact_requirement(request.scheme, &request.version);
            if metadata.yanked {
                self.candidates.insert(
                    cache_key,
                    Candidate {
                        exact_requirement,
                        version: metadata,
                        scheme: request.scheme,
                        dependencies: BTreeMap::new(),
                    },
                );
                continue;
            }

            let sequence = self.next_sequence;
            self.next_sequence += 1;
            self.pool.submit(FetchTask {
                sequence,
                key: request.key.clone(),
                version: metadata.clone(),
            })?;
            pending.push((
                sequence,
                cache_key,
                metadata,
                request.scheme,
                exact_requirement,
            ));
        }

        for (sequence, cache_key, metadata, scheme, exact_requirement) in pending {
            let fetched =
                super::resolver::receive_in_order(self.pool, &mut self.buffered, sequence)?;
            self.downloaded += usize::from(fetched.downloaded);
            self.candidates.insert(
                cache_key,
                Candidate {
                    exact_requirement,
                    version: metadata,
                    scheme,
                    dependencies: fetched.dependencies,
                },
            );
        }
        Ok(())
    }

    fn downloaded(&self) -> usize {
        self.downloaded
    }
}

fn exact_requirement(scheme: VersionScheme, raw: &str) -> String {
    match scheme {
        VersionScheme::Semver => format!("={raw}"),
        VersionScheme::Calver => version::normalize_calver(raw)
            .map(|normalized| format!("={normalized}"))
            .unwrap_or_else(|| raw.to_string()),
        VersionScheme::Opaque => raw.to_string(),
    }
}

struct GraphSolver<'a, S> {
    source: &'a mut S,
    workspace: &'a SolverWorkspace,
    /// Machine-local project registrations, when this install may use them.
    /// They are resolved lazily — only for keys the solver actually reaches —
    /// so an ambiguous or broken registration for an unrelated package never
    /// affects this graph.
    local: Option<&'a LocalIndex>,
    /// How much authority those registrations have. The solver is where the
    /// network would first be contacted, so `only` has to be enforced here.
    local_mode: LocalRegistryMode,
    /// Keys whose local-registry situation has already been reported, so a
    /// backtracking search cannot repeat the same diagnostic.
    warned: BTreeSet<String>,
}

impl<S> GraphSolver<'_, S> {
    /// The local project that satisfies every accumulated constraint on `key`,
    /// expressed in the same shape as a workspace member: both are live source
    /// the solver must not try to download.
    ///
    /// A registration that satisfies nothing returns `None` and the key falls
    /// through to the registry, matching the installer's own rule.
    fn local_member(
        &mut self,
        key: &str,
        constraints: &[Constraint],
    ) -> Result<Option<WorkspaceMember>> {
        let Some(index) = self.local else {
            return Ok(None);
        };
        let (selection, skipped) = local_registry::select_with(index, key, |manifest| {
            constraints.iter().all(|constraint| {
                versions::requirement_matches(
                    key,
                    manifest.package.version_scheme,
                    &constraint.requirement,
                    &manifest.package.version,
                )
            })
        })?;
        let first_report = self.warned.insert(key.to_string());
        if first_report {
            for (entry, health) in &skipped {
                eprintln!(
                    "warning: local registration of {key} at {} is unusable: {}",
                    entry.path,
                    health.label()
                );
            }
        }
        if selection.is_none() {
            if first_report && !index.candidates_for(key).is_empty() {
                eprintln!(
                    "note: {key} is registered locally but no registration satisfies \
                     the requirements on it; falling back to the configured registry"
                );
            }
            if self.local_mode.requires_local() {
                bail!(
                    "--local-registry=only: no registered local project satisfies {key}; \
                     register one with `zed local register <path>`"
                );
            }
        }
        Ok(selection.map(|selection| WorkspaceMember {
            version: selection.manifest.package.version.clone(),
            scheme: selection.manifest.package.version_scheme,
            dependencies: selection.manifest.dependencies.clone(),
        }))
    }
}

impl<S: SolveSource> GraphSolver<'_, S> {
    fn solve(&mut self, mut state: SolveState) -> Result<SearchOutcome> {
        if let Some(failure) = self.propagate(&mut state)? {
            return Ok(SearchOutcome::Unsatisfiable(failure));
        }
        self.prefetch_frontier(&state)?;

        let Some(key) = state.unresolved_key() else {
            return Ok(SearchOutcome::Solved(state));
        };
        let constraints = state.constraints.get(&key).cloned().unwrap_or_default();

        if let Some(member) = self.workspace.members.get(&key) {
            if constraints.iter().any(|constraint| {
                !versions::requirement_matches(
                    &key,
                    member.scheme,
                    &constraint.requirement,
                    &member.version,
                )
            }) {
                let mut failure = SolveFailure::selected(&key, &constraints, &member.version);
                failure.available = vec![member.version.clone()];
                return Ok(SearchOutcome::Unsatisfiable(failure));
            }
            state.workspace.insert(key, member.clone());
            return self.solve(state);
        }

        // Workspace members outrank registrations: they are declared by the
        // tree being installed, while a registration is machine-global state.
        if let Some(member) = self.local_member(&key, &constraints)? {
            state.workspace.insert(key, member);
            return self.solve(state);
        }

        let (org, name) = split_key(&key)?;
        let package = self.source.package(&org, &name)?;
        let mut versions = package.versions.clone();
        versions::sort_desc(&key, &mut versions);
        warn_unreadable(&key, &constraints, &versions);
        let mut attempts = Vec::new();
        let mut yanked = Vec::new();

        for published in &versions {
            if constraints.iter().any(|constraint| {
                !versions::requirement_matches(
                    &key,
                    package.version_scheme,
                    &constraint.requirement,
                    published,
                )
            }) {
                continue;
            }
            let candidate =
                self.source
                    .candidate(&key, &org, &name, published, package.version_scheme)?;
            if candidate.version.yanked {
                yanked.push(published.clone());
                continue;
            }
            let mut branch = state.clone();
            branch.registry.insert(key.clone(), candidate);
            match self.solve(branch)? {
                SearchOutcome::Solved(solved) => return Ok(SearchOutcome::Solved(solved)),
                SearchOutcome::Unsatisfiable(failure) => {
                    attempts.push((published.clone(), failure));
                }
            }
        }

        Ok(SearchOutcome::Unsatisfiable(no_version(
            key,
            constraints,
            versions,
            &yanked,
            package.latest.as_deref(),
            attempts,
        )))
    }

    fn prefetch_frontier(&mut self, state: &SolveState) -> Result<()> {
        let Some(frontier_depth) = state.unresolved_depth() else {
            return Ok(());
        };
        let mut requests = Vec::new();
        for (key, constraints) in &state.constraints {
            if state.registry.contains_key(key)
                || state.workspace.contains_key(key)
                || self.workspace.members.contains_key(key)
                || constraint_depth(constraints) != frontier_depth
            {
                continue;
            }
            // Prefetching a key the local registry will satisfy would contact
            // the registry for a package this install never downloads — and in
            // `only` mode reaching the registry at all is the error.
            let constraints = constraints.clone();
            if self.local_member(key, &constraints)?.is_some() {
                continue;
            }

            let (org, name) = split_key(key)?;
            let package = self.source.package(&org, &name)?;
            let mut versions = package.versions.clone();
            versions::sort_desc(key, &mut versions);
            let Some(published) = versions.into_iter().find(|published| {
                constraints.iter().all(|constraint| {
                    versions::requirement_matches(
                        key,
                        package.version_scheme,
                        &constraint.requirement,
                        published,
                    )
                })
            }) else {
                continue;
            };
            requests.push(CandidateRequest {
                key: key.clone(),
                org,
                name,
                version: published,
                scheme: package.version_scheme,
            });
        }

        // Submit one best candidate for every coordinate in the shallowest
        // active provenance wave before waiting. Shallower packages can add
        // constraints to deeper coordinates, so delaying those deeper fetches
        // avoids acquiring a version that a still-unresolved parent will make
        // ineligible. Equal-depth breadth still saturates the bounded pool.
        self.source.prefetch(&requests)
    }

    fn propagate(&self, state: &mut SolveState) -> Result<Option<Box<SolveFailure>>> {
        loop {
            for (key, candidate) in &state.registry {
                let constraints = state.constraints.get(key).cloned().unwrap_or_default();
                if constraints.iter().any(|constraint| {
                    !versions::requirement_matches(
                        key,
                        candidate.scheme,
                        &constraint.requirement,
                        &candidate.version.version,
                    )
                }) {
                    return Ok(Some(SolveFailure::selected(
                        key,
                        &constraints,
                        &candidate.version.version,
                    )));
                }
            }
            for (key, member) in &state.workspace {
                let constraints = state.constraints.get(key).cloned().unwrap_or_default();
                if constraints.iter().any(|constraint| {
                    !versions::requirement_matches(
                        key,
                        member.scheme,
                        &constraint.requirement,
                        &member.version,
                    )
                }) {
                    return Ok(Some(SolveFailure::selected(
                        key,
                        &constraints,
                        &member.version,
                    )));
                }
            }

            let mut additions = Vec::new();
            for (key, candidate) in &state.registry {
                let parents = state.constraints.get(key).cloned().unwrap_or_default();
                for parent in parents {
                    if !parent.propagate {
                        continue;
                    }
                    for (dependency, requirement) in &candidate.dependencies {
                        additions.push((
                            dependency.clone(),
                            child_constraint(
                                &parent,
                                key,
                                &candidate.version.version,
                                dependency,
                                requirement,
                            ),
                        ));
                    }
                }
            }
            for (key, member) in &state.workspace {
                let parents = state.constraints.get(key).cloned().unwrap_or_default();
                for parent in parents {
                    if !parent.propagate {
                        continue;
                    }
                    for (dependency, requirement) in &member.dependencies {
                        additions.push((
                            dependency.clone(),
                            child_constraint(
                                &parent,
                                key,
                                &member.version,
                                dependency,
                                requirement,
                            ),
                        ));
                    }
                }
            }

            let mut changed = false;
            for (key, constraint) in additions {
                changed |= state.add_constraint(key, constraint)?;
            }
            if !changed {
                return Ok(None);
            }
        }
    }
}

fn child_constraint(
    parent: &Constraint,
    parent_key: &str,
    parent_version: &str,
    dependency: &str,
    requirement: &str,
) -> Constraint {
    let cycle_back_edge = parent
        .path
        .iter()
        .any(|segment| crate::names::split_version(segment).0 == dependency);
    let mut path = parent.path.clone();
    if let Some(last) = path.last_mut() {
        *last = format!("{parent_key}@{parent_version}");
    }
    path.push(dependency.to_string());
    Constraint {
        requirement: requirement.to_string(),
        path,
        propagate: !cycle_back_edge,
    }
}

pub(super) fn solve_install(
    project: &Path,
    manifest: &Manifest,
    registry: &dyn Registry,
    pool: &FetchPool,
    local: Option<&LocalIndex>,
    local_mode: LocalRegistryMode,
) -> Result<PreparedInstall> {
    if manifest.dependencies.is_empty() {
        return Ok(PreparedInstall::default());
    }

    let root = format!("{}@{}", manifest.full_name(), manifest.package.version);
    let mut state = SolveState {
        atto_pins: crate::atto_manifest::version_overrides(project)?,
        ..SolveState::default()
    };
    for (key, requirement) in &manifest.dependencies {
        split_key(key)?;
        state.add_constraint(
            key.clone(),
            Constraint {
                requirement: requirement.clone(),
                path: vec![root.clone(), key.clone()],
                propagate: true,
            },
        )?;
    }

    let mut workspace = SolverWorkspace::discover(project);
    // `[overrides.path]` resolves a dependency from a developer-controlled
    // checkout instead of the registry. The solver runs before the installer's
    // own override handling, so without this it would still ask the registry
    // for an overridden package — and fail when the registry is unreachable or
    // the package's repository cannot be guessed from its identity. A local
    // checkout is the same kind of authority as a workspace member, so it
    // enters the solve the same way.
    let raw_overrides = crate::local_overrides::read(project)?;
    if !raw_overrides.is_empty() {
        let resolved =
            crate::local_overrides::resolve(project, manifest.modules_dir(), &raw_overrides)?;
        for (key, directory) in resolved {
            let local = crate::config::read_dependency_manifest(&directory).with_context(|| {
                format!(
                    "reading local path override `{key}` from {}",
                    directory.display()
                )
            })?;
            if local.full_name() != key {
                bail!(
                    "local path override `{key}` points to package `{}` at {}",
                    local.full_name(),
                    directory.display()
                );
            }
            workspace.members.insert(
                key,
                WorkspaceMember {
                    version: local.package.version,
                    scheme: local.package.version_scheme,
                    dependencies: local.dependencies,
                },
            );
        }
    }
    let root_key = manifest.full_name();
    if manifest.dependencies.contains_key(&root_key) {
        // A direct self-dependency is an explicit published-artifact test.
        // Package-internal cycles remain supported and terminate through the
        // existing cycle-back-edge propagation rule.
        workspace.members.remove(&root_key);
    }
    let mut source = RegistrySource::new(registry, pool);
    let outcome = GraphSolver {
        source: &mut source,
        workspace: &workspace,
        local,
        local_mode,
        warned: BTreeSet::new(),
    }
    .solve(state)?;

    match outcome {
        SearchOutcome::Solved(solved) => {
            for (key, version) in &solved.atto_pins {
                if !solved
                    .registry
                    .get(key)
                    .is_some_and(|pkg| pkg.version.version == *version)
                {
                    bail!("unused or non-registry Atto override {key}@{version}");
                }
            }
            Ok(PreparedInstall::from_solved(solved, source.downloaded()))
        }
        SearchOutcome::Unsatisfiable(failure) => bail!(failure.render()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zed_interfaces::vcs::Vcs;

    #[derive(Default)]
    struct MemorySource {
        packages: BTreeMap<String, PackageMetadata>,
        candidates: BTreeMap<(String, String), Candidate>,
    }

    impl MemorySource {
        fn publish(&mut self, key: &str, version_text: &str, dependencies: &[(&str, &str)]) {
            let (org, name) = key.split_once('/').unwrap();
            let metadata = VersionMetadata {
                org: org.to_string(),
                project: crate::names::levels(name).0,
                name: crate::names::levels(name).1,
                version: version_text.to_string(),
                sha256: format!("{:064x}", self.candidates.len() + 1),
                size: 1,
                format: zed_interfaces::ArtifactFormat::TarGz,
                vcs_tag: format!("v{version_text}"),
                vcs_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
                download_url: "https://example.invalid/artifact".to_string(),
                published_at: "1970-01-01T00:00:00Z".to_string(),
                yanked: false,
                mirrors: Vec::new(),
                signatures: Vec::new(),
                registry_received_at: None,
                owner_id: None,
            };
            self.candidates.insert(
                (key.to_string(), version_text.to_string()),
                Candidate {
                    exact_requirement: format!("={version_text}"),
                    version: metadata,
                    scheme: VersionScheme::Semver,
                    dependencies: dependencies
                        .iter()
                        .map(|(key, requirement)| ((*key).to_string(), (*requirement).to_string()))
                        .collect(),
                },
            );
            let package = self
                .packages
                .entry(key.to_string())
                .or_insert_with(|| PackageMetadata {
                    org: org.to_string(),
                    project: crate::names::levels(name).0,
                    name: crate::names::levels(name).1,
                    description: None,
                    vcs: Vcs::Git,
                    repo_url: format!("https://example.invalid/{key}"),
                    version_scheme: VersionScheme::Semver,
                    latest: None,
                    tags: Vec::new(),
                    versions: Vec::new(),
                    mirrors: Vec::new(),
                    signing_keys: Vec::new(),
                });
            package.versions.push(version_text.to_string());
            version::sort_desc(&mut package.versions);
            package.latest = package.versions.first().cloned();
        }

        fn publish_with_scheme(
            &mut self,
            key: &str,
            version_text: &str,
            scheme: VersionScheme,
            yanked: bool,
            dependencies: &[(&str, &str)],
        ) {
            self.publish(key, version_text, dependencies);
            let cache_key = (key.to_string(), version_text.to_string());
            let candidate = self
                .candidates
                .get_mut(&cache_key)
                .expect("published candidate must exist");
            candidate.scheme = scheme;
            candidate.exact_requirement = exact_requirement(scheme, version_text);
            candidate.version.yanked = yanked;
            self.packages
                .get_mut(key)
                .expect("published package must exist")
                .version_scheme = scheme;
        }
    }

    impl SolveSource for MemorySource {
        fn package(&mut self, org: &str, name: &str) -> Result<PackageMetadata> {
            self.packages
                .get(&crate::names::join(org, name))
                .cloned()
                .with_context(|| {
                    format!(
                        "missing package {package}",
                        package = crate::names::join(org, name)
                    )
                })
        }

        fn candidate(
            &mut self,
            key: &str,
            _org: &str,
            _name: &str,
            version: &str,
            _scheme: VersionScheme,
        ) -> Result<Candidate> {
            self.candidates
                .get(&(key.to_string(), version.to_string()))
                .cloned()
                .with_context(|| format!("missing candidate {key}@{version}"))
        }

        fn downloaded(&self) -> usize {
            0
        }
    }

    fn solve_memory(
        source: &mut MemorySource,
        dependencies: &[(&str, &str)],
    ) -> Result<PreparedInstall> {
        let root = "consumer/app@0.1.0".to_string();
        let mut state = SolveState::default();
        for (key, requirement) in dependencies {
            state.add_constraint(
                (*key).to_string(),
                Constraint {
                    requirement: (*requirement).to_string(),
                    path: vec![root.clone(), (*key).to_string()],
                    propagate: true,
                },
            )?;
        }
        let workspace = SolverWorkspace::default();
        let outcome = GraphSolver {
            source,
            workspace: &workspace,
            local: None,
            local_mode: LocalRegistryMode::Off,
            warned: BTreeSet::new(),
        }
        .solve(state)?;
        match outcome {
            SearchOutcome::Solved(solved) => Ok(PreparedInstall::from_solved(solved, 0)),
            SearchOutcome::Unsatisfiable(failure) => bail!(failure.render()),
        }
    }

    #[test]
    fn unresolved_selection_finishes_shallower_provenance_before_deeper_keys() {
        let mut state = SolveState::default();
        state
            .add_constraint(
                "test/a-deep".to_string(),
                Constraint {
                    requirement: "^1".to_string(),
                    path: vec![
                        "consumer/app@0.1.0".to_string(),
                        "test/parent@1.0.0".to_string(),
                        "test/a-deep".to_string(),
                    ],
                    propagate: true,
                },
            )
            .unwrap();
        state
            .add_constraint(
                "test/z-shallow".to_string(),
                Constraint {
                    requirement: "^1".to_string(),
                    path: vec![
                        "consumer/app@0.1.0".to_string(),
                        "test/z-shallow".to_string(),
                    ],
                    propagate: true,
                },
            )
            .unwrap();

        assert_eq!(state.unresolved_depth(), Some(2));
        assert_eq!(state.unresolved_key().as_deref(), Some("test/z-shallow"));
    }

    #[test]
    fn overlapping_ranges_select_the_highest_common_version() {
        let mut source = MemorySource::default();
        source.publish("test/shared", "1.5.0", &[]);
        source.publish("test/shared", "1.9.0", &[]);
        source.publish("test/left", "1.0.0", &[("test/shared", "^1")]);
        source.publish("test/right", "1.0.0", &[("test/shared", "<=1.5.0")]);

        let solved = solve_memory(
            &mut source,
            &[("test/left", "=1.0.0"), ("test/right", "=1.0.0")],
        )
        .unwrap();
        assert_eq!(solved.selected_version("test/shared"), Some("1.5.0"));
    }

    #[test]
    fn rejected_candidate_constraints_do_not_leak_into_the_next_branch() {
        let mut source = MemorySource::default();
        source.publish("test/leaf", "1.0.0", &[]);
        source.publish("test/leaf", "2.0.0", &[]);
        source.publish("test/router", "1.0.0", &[("test/leaf", "^1")]);
        source.publish("test/router", "2.0.0", &[("test/leaf", "^2")]);
        source.publish("test/policy", "1.0.0", &[("test/leaf", "^1")]);

        let solved = solve_memory(
            &mut source,
            &[("test/router", ">=1"), ("test/policy", "=1.0.0")],
        )
        .unwrap();
        assert_eq!(solved.selected_version("test/router"), Some("1.0.0"));
        assert_eq!(solved.selected_version("test/leaf"), Some("1.0.0"));
    }

    #[test]
    fn backtracks_across_more_than_one_coordinate() {
        let mut source = MemorySource::default();
        source.publish("test/core", "1.0.0", &[]);
        source.publish("test/core", "2.0.0", &[]);
        source.publish("test/b", "1.0.0", &[("test/core", "^1")]);
        source.publish("test/b", "2.0.0", &[("test/core", "^2")]);
        source.publish("test/a", "1.0.0", &[("test/b", "^1")]);
        source.publish("test/a", "2.0.0", &[("test/b", "^2")]);
        source.publish("test/policy", "1.0.0", &[("test/core", "^1")]);

        let solved =
            solve_memory(&mut source, &[("test/a", ">=1"), ("test/policy", "=1.0.0")]).unwrap();
        assert_eq!(solved.selected_version("test/a"), Some("1.0.0"));
        assert_eq!(solved.selected_version("test/b"), Some("1.0.0"));
        assert_eq!(solved.selected_version("test/core"), Some("1.0.0"));
    }

    #[test]
    fn unsatisfiable_diagnostic_lists_every_requirement_path_deterministically() {
        let mut source = MemorySource::default();
        source.publish("test/shared", "1.0.0", &[]);
        source.publish("test/shared", "2.0.0", &[]);
        source.publish("test/left", "1.0.0", &[("test/shared", "^1")]);
        source.publish("test/right", "1.0.0", &[("test/shared", "^2")]);

        let error = solve_memory(
            &mut source,
            &[("test/left", "=1.0.0"), ("test/right", "=1.0.0")],
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("`^1` via consumer/app@0.1.0 -> test/left@1.0.0 -> test/shared"));
        assert!(error.contains("`^2` via consumer/app@0.1.0 -> test/right@1.0.0 -> test/shared"));
        let second = solve_memory(
            &mut source,
            &[("test/right", "=1.0.0"), ("test/left", "=1.0.0")],
        )
        .unwrap_err()
        .to_string();
        assert_eq!(error, second);
    }

    #[test]
    fn opaque_versions_accept_only_exact_requirements() {
        let mut source = MemorySource::default();
        source.publish_with_scheme(
            "test/opaque",
            "legacy-api",
            VersionScheme::Opaque,
            false,
            &[],
        );
        source.publish_with_scheme(
            "test/opaque",
            "release-candidate-1",
            VersionScheme::Opaque,
            false,
            &[],
        );

        let solved = solve_memory(&mut source, &[("test/opaque", "legacy-api")]).unwrap();
        assert_eq!(solved.selected_version("test/opaque"), Some("legacy-api"));

        let error = solve_memory(&mut source, &[("test/opaque", "^1")])
            .unwrap_err()
            .to_string();
        assert!(error.contains("no version"), "{error}");
    }

    #[test]
    fn yanked_only_matches_are_rejected_with_frozen_guidance() {
        let mut source = MemorySource::default();
        source.publish_with_scheme("test/yanked", "1.0.0", VersionScheme::Semver, true, &[]);

        let error = solve_memory(&mut source, &[("test/yanked", "^1")])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("withdrew every version that the requirement allows (1.0.0)"),
            "{error}"
        );
        assert!(error.contains("--frozen"), "{error}");
    }

    #[test]
    fn dependency_cycles_terminate_with_one_selected_version_per_key() {
        let mut source = MemorySource::default();
        source.publish("test/a", "1.0.0", &[("test/b", "^1")]);
        source.publish("test/b", "1.0.0", &[("test/a", "^1")]);
        let solved = solve_memory(&mut source, &[("test/a", "^1")]).unwrap();
        assert_eq!(solved.report.resolved, 2);
        assert_eq!(solved.selected_version("test/a"), Some("1.0.0"));
        assert_eq!(solved.selected_version("test/b"), Some("1.0.0"));

        // One cycle, however many ways lead into it.
        let solved = solve_memory(&mut source, &[("test/a", "^1"), ("test/b", "^1")]).unwrap();
        let cycle = ["test/a@1.0.0", "test/b@1.0.0", "test/a@1.0.0"].map(str::to_owned);
        assert_eq!(solved.graph.cycles(), BTreeSet::from([cycle.to_vec()]));
    }

    #[test]
    fn a_cycle_of_versions_that_were_not_chosen_is_not_reported() {
        let mut source = MemorySource::default();
        source.publish("test/a", "1.0.0", &[]);
        source.publish("test/a", "1.1.0", &[("test/b", "^1"), ("test/c", "^2")]);
        source.publish("test/b", "1.0.0", &[("test/a", "^1")]);
        source.publish("test/c", "1.0.0", &[]);
        source.publish("test/c", "2.0.0", &[]);
        let solved = solve_memory(&mut source, &[("test/a", "^1"), ("test/c", "^1")]).unwrap();
        assert_eq!(solved.selected_version("test/a"), Some("1.0.0"));
        assert!(solved.graph.cycles().is_empty(), "{:?}", solved.graph);
    }

    #[test]
    fn matching_package_self_dependency_resolves_exactly_once() {
        let mut source = MemorySource::default();
        source.publish("test/self", "1.0.0", &[("test/self", "^1")]);

        let solved = solve_memory(&mut source, &[("test/self", "^1")]).unwrap();
        assert_eq!(solved.report.resolved, 1);
        assert_eq!(solved.selected_version("test/self"), Some("1.0.0"));
        assert_eq!(solved.exact_requirements().len(), 1);
    }

    #[test]
    fn conflicting_package_self_dependency_reports_both_paths() {
        let mut source = MemorySource::default();
        source.publish("test/self", "1.0.0", &[("test/self", "^2")]);

        let error = solve_memory(&mut source, &[("test/self", "^1")])
            .unwrap_err()
            .to_string();
        assert!(error.contains("version conflict for test/self"), "{error}");
        assert!(
            error.contains("`^1` via consumer/app@0.1.0 -> test/self"),
            "{error}"
        );
        assert!(
            error.contains("`^2` via consumer/app@0.1.0 -> test/self@1.0.0 -> test/self"),
            "{error}"
        );
    }

    fn publish_linear_chain(source: &mut MemorySource, count: usize) -> String {
        assert!(count > 0);
        for index in (0..count).rev() {
            let key = format!("test/depth-{index:04}");
            if index + 1 < count {
                let next = format!("test/depth-{:04}", index + 1);
                source.publish(&key, "1.0.0", &[(next.as_str(), "=1.0.0")]);
            } else {
                source.publish(&key, "1.0.0", &[]);
            }
        }
        "test/depth-0000".to_string()
    }

    #[test]
    fn nested_chain_at_the_depth_limit_resolves() {
        let mut source = MemorySource::default();
        let root = publish_linear_chain(&mut source, MAX_DEPENDENCY_DEPTH);
        let solved = solve_memory(&mut source, &[(root.as_str(), "=1.0.0")]).unwrap();
        assert_eq!(solved.report.resolved, MAX_DEPENDENCY_DEPTH);
    }

    #[test]
    fn nested_chain_beyond_the_depth_limit_is_rejected_deterministically() {
        let mut source = MemorySource::default();
        let root = publish_linear_chain(&mut source, MAX_DEPENDENCY_DEPTH + 1);
        let error = solve_memory(&mut source, &[(root.as_str(), "=1.0.0")])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("exceeds the maximum depth of 256"),
            "{error}"
        );
        assert!(error.contains("test/depth-0256"), "{error}");
        assert!(error.contains("segment(s) omitted"), "{error}");
    }

    #[test]
    fn graph_coordinate_limit_is_enforced_before_unbounded_growth() {
        let mut state = SolveState::default();
        for index in 0..MAX_GRAPH_COORDINATES {
            let key = format!("test/width-{index:05}");
            state
                .add_constraint(
                    key.clone(),
                    Constraint {
                        requirement: "=1.0.0".to_string(),
                        path: vec!["consumer/app@0.1.0".to_string(), key],
                        propagate: true,
                    },
                )
                .unwrap();
        }
        let key = "test/width-overflow".to_string();
        let error = state
            .add_constraint(
                key.clone(),
                Constraint {
                    requirement: "=1.0.0".to_string(),
                    path: vec!["consumer/app@0.1.0".to_string(), key],
                    propagate: true,
                },
            )
            .unwrap_err()
            .to_string();
        assert!(error.contains("10000-coordinate limit"), "{error}");
    }
}
