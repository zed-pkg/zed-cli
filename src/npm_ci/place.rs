//! Chooses versions for a project without a complete lock, and places them the
//! way npm does: as high in the tree as every requirement allows.
use super::bins;
use super::plan::{Package, source};
use super::project::{Project, member_name};
use super::range::{Spec, Want, parse_version};
use super::registry::{Listing, Listings};
use super::tree::{
    Edge, Kind, Packages, bundled, child, container, edge_start, edges, follow, is_folder, lookup,
    satisfied,
};
use super::{archive, valid_name};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const MAX_PACKAGES: usize = 50_000;

/// Write the whole lock of a project. Packages of `previous` stay as they are.
pub(super) fn lock(
    project: &Project,
    previous: Option<&Value>,
    registry: &dyn Listings,
) -> Result<Value> {
    ensure!(
        project.root.get("overrides").is_none(),
        "zed cannot choose versions with `overrides` yet. Make the lock with `npm install --package-lock-only`"
    );
    let mut tree = Tree::new(project, previous, registry)?;
    let turn = |slot: String| (slot.matches("node_modules/").count(), collated(&slot), slot);
    let mut queue: BTreeSet<_> = project
        .folders()
        .map(|(folder, _)| turn(folder.to_owned()))
        .collect();
    let mut prepared: BTreeSet<String> = BTreeSet::new();
    while let Some((_, _, slot)) = queue.pop_first() {
        if !prepared.contains(&slot) {
            let waiting: Vec<String> = std::iter::once(&slot)
                .chain(queue.iter().map(|(_, _, slot)| slot))
                .filter(|slot| !prepared.contains(*slot))
                .cloned()
                .collect();
            tree.prepare(&waiting)?;
            prepared.extend(waiting);
        }
        queue.extend(tree.visit(&slot)?.into_iter().map(turn));
    }
    let mut packages = tree.packages;
    flag(&mut packages)?;
    let mut lock = json!({"lockfileVersion": 3, "requires": true, "packages": packages});
    for field in ["name", "version"] {
        if let Some(value) = project.root.get(field) {
            lock[field] = value.clone();
        }
    }
    Ok(lock)
}

/// Sorts names in the order of JavaScript's `localeCompare`, which decides the
/// order in which npm places packages.
fn collated(text: &str) -> Vec<u8> {
    let rank = |byte: u8| match "_-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$"
        .bytes()
        .position(|other| other == byte)
    {
        Some(index) => u8::try_from(index).unwrap_or(u8::MAX),
        None => byte.to_ascii_lowercase(),
    };
    text.bytes().map(rank).collect()
}

/// The parts of a manifest that a lock keeps for a folder of the project.
fn folder_entry(folder: &str, manifest: &Value) -> Value {
    let mut entry = kept(
        manifest,
        &[
            "name",
            "version",
            "license",
            "workspaces",
            "devDependencies",
        ],
    );
    let base = folder.rsplit('/').next().unwrap_or(folder);
    if !folder.is_empty() && entry.get("name").is_some_and(|name| name == base) {
        entry.remove("name");
    }
    Value::Object(entry)
}

/// Copy these fields and those that say what a package needs. An optional
/// dependency is left out of the plain ones.
fn kept(item: &Value, more: &[&str]) -> Map<String, Value> {
    let always = [
        "dependencies",
        "optionalDependencies",
        "peerDependencies",
        "peerDependenciesMeta",
        "engines",
        "os",
        "cpu",
        "libc",
    ];
    let mut entry: Map<String, Value> = more
        .iter()
        .chain(&always)
        .filter_map(|field| Some(((*field).to_owned(), item.get(*field)?.clone())))
        .collect();
    if let (Some(Value::Object(plain)), Some(optional)) = (
        entry.get_mut("dependencies"),
        item["optionalDependencies"].as_object(),
    ) {
        plain.retain(|name, _| !optional.contains_key(name));
    }
    let names = bundled(item);
    if !names.is_empty() {
        entry.insert("bundleDependencies".into(), json!(names));
    }
    entry.retain(|_, value| {
        !(value.is_null()
            || value.as_object().is_some_and(Map::is_empty)
            || value.as_array().is_some_and(Vec::is_empty))
    });
    entry
}

fn locked_entry(name: &str, alias: bool, item: &Value) -> Result<Value> {
    let mut entry = kept(item, &["version", "license", "deprecated"]);
    entry.insert("resolved".into(), item["dist"]["tarball"].clone());
    entry.insert("integrity".into(), item["dist"]["integrity"].clone());
    if alias {
        entry.insert("name".into(), json!(name));
    }
    if item["hasInstallScript"] == true {
        entry.insert("hasInstallScript".into(), json!(true));
    }
    let bin: Map<String, Value> = bins::of(item, name)
        .into_iter()
        .map(|bin| (bin.name, json!(bin.file)))
        .collect();
    if !bin.is_empty() {
        entry.insert("bin".into(), Value::Object(bin));
    }
    let entry = Value::Object(entry);
    source(name, item["version"].as_str().unwrap_or_default(), &entry)?;
    Ok(entry)
}

/// The version that npm would take: what `latest` names when it fits, and the
/// highest one otherwise. Deprecated versions come last.
fn pick(listing: &Listing, wants: &[&Want]) -> Result<Option<Value>> {
    let current = |item: &Value| {
        item.get("deprecated")
            .is_none_or(|note| note == false || note == "")
    };
    let latest = listing.tags.get("latest");
    if let [Want::Tag(tag)] = wants {
        return listing
            .tags
            .get(tag)
            .map(|version| listing.version(version))
            .transpose();
    }
    let fits = |version: &str| {
        wants.iter().all(|want| match want {
            Want::Range(_) => want.accepts(version),
            Want::Tag(tag) => listing.tags.get(tag).is_some_and(|it| it == version),
        })
    };
    let open = wants
        .iter()
        .all(|want| matches!(want, Want::Range(range) if range.is_any()));
    if let Some(latest) = latest.filter(|latest| open || fits(latest)) {
        let item = listing.version(latest)?;
        if current(&item) {
            return Ok(Some(item));
        }
    }
    let mut fitting: Vec<_> = listing
        .versions
        .keys()
        .filter(|version| fits(version))
        .filter_map(|version| Some((parse_version(version).ok()?, version)))
        .collect();
    fitting.sort_by(|(a, _), (b, _)| b.cmp(a));
    let mut deprecated = None;
    for (_, version) in fitting {
        let item = listing.version(version)?;
        if current(&item) {
            return Ok(Some(item));
        }
        deprecated = deprecated.or(Some(item));
    }
    Ok(deprecated)
}

struct Tree<'a> {
    packages: Packages,
    /// Who needs a name, for quick checks before a package takes a place.
    needs: BTreeMap<String, Vec<(String, Edge)>>,
    registry: &'a dyn Listings,
}

impl<'a> Tree<'a> {
    fn new(
        project: &Project,
        previous: Option<&Value>,
        registry: &'a dyn Listings,
    ) -> Result<Self> {
        let mut tree = Self {
            packages: Packages::new(),
            needs: BTreeMap::new(),
            registry,
        };
        for (folder, manifest) in project.folders() {
            tree.insert(folder.to_owned(), folder_entry(folder, manifest))?;
            if !folder.is_empty() {
                let slot = child("", member_name(folder, manifest));
                tree.insert(slot, json!({"link": true, "resolved": folder}))?;
            }
        }
        let old = previous.and_then(|lock| lock["packages"].as_object());
        for (slot, item) in old.into_iter().flatten() {
            if !is_folder(slot) && item["extraneous"] != true && !tree.packages.contains_key(slot) {
                tree.insert(slot.clone(), item.clone())?;
            }
        }
        Ok(tree)
    }

    fn insert(&mut self, slot: String, entry: Value) -> Result<()> {
        ensure!(self.packages.len() < MAX_PACKAGES, "too many packages");
        ensure!(slot.len() <= 2048, "the packages are nested too deeply");
        if entry.get("link").is_none() {
            for edge in edges(&entry, is_folder(&slot))? {
                self.needs
                    .entry(edge.name.clone())
                    .or_default()
                    .push((slot.clone(), edge));
            }
        }
        self.packages.insert(slot, entry);
        Ok(())
    }

    /// The slot that a requirement leads to, and whether that is what it wants.
    fn found(&self, from: &str, edge: &Edge) -> Result<Option<(&str, bool)>> {
        let Some((slot, item)) = lookup(&self.packages, from, &edge.name) else {
            return Ok(None);
        };
        let (to, item) = follow(&self.packages, slot, item)?;
        let fits = satisfied(edge, item, to != slot).unwrap_or(false);
        Ok(Some((slot, fits)))
    }

    fn open_edges(&self, slot: &str) -> Result<Vec<Edge>> {
        let mut open = Vec::new();
        for edge in edges(&self.packages[slot], is_folder(slot))? {
            let fits = matches!(self.found(edge_start(slot, &edge), &edge)?, Some((_, true)));
            if !fits && edge.kind != Kind::OptionalPeer {
                open.push(edge);
            }
        }
        open.sort_by_cached_key(|edge| collated(&edge.name));
        Ok(open)
    }

    /// Get the version lists that these packages need, several at a time.
    fn prepare(&self, slots: &[String]) -> Result<()> {
        let mut names = BTreeSet::new();
        for slot in slots {
            for edge in self.open_edges(slot)? {
                if let Ok(Spec::Registry { name, .. }) = Spec::parse(&edge.spec) {
                    names.insert(name.unwrap_or(edge.name));
                }
            }
        }
        self.registry
            .prepare(&names.into_iter().collect::<Vec<_>>());
        Ok(())
    }

    /// Place what a package needs, and then the peers of what was placed.
    /// Returns the new slots.
    fn visit(&mut self, slot: &str) -> Result<Vec<String>> {
        let mut placed = Vec::new();
        for edge in self.open_edges(slot)? {
            if edge.kind != Kind::Peer || is_folder(slot) {
                placed.extend(self.need(slot, &edge, None)?);
            }
        }
        let mut next = 0;
        while next < placed.len() {
            let package = placed[next].clone();
            next += 1;
            for edge in self.open_edges(&package)? {
                if edge.kind == Kind::Peer {
                    let more = self.need(&package, &edge, Some(slot))?;
                    placed.extend(more);
                }
            }
        }
        Ok(placed)
    }

    /// Place one requirement of `slot`. `asker` is the package that needs
    /// `slot`, when the requirement is a peer.
    fn need(&mut self, slot: &str, edge: &Edge, asker: Option<&str>) -> Result<Vec<String>> {
        let own = is_folder(slot);
        let start = edge_start(slot, edge).to_owned();
        // An earlier requirement may have brought it already.
        if matches!(self.found(&start, edge)?, Some((_, true)))
            || (edge.kind == Kind::Peer && self.registry.legacy_peers())
        {
            return Ok(Vec::new());
        }
        let label = if slot.is_empty() { "the project" } else { slot };
        let optional = edge.kind == Kind::Optional;
        let spec = match Spec::parse(&edge.spec) {
            Ok(spec) => spec,
            Err(_) if optional && !own => return Ok(Vec::new()),
            Err(error) => {
                return Err(error.context(format!("{} in {label}", edge.name)));
            }
        };
        let Spec::Registry { name: alias, want } = spec else {
            bail!(
                "{label} needs {} from `{}`, and zed gets npm packages only from registry.npmjs.org",
                edge.name,
                edge.spec.escape_debug()
            );
        };
        let name = alias.as_deref().unwrap_or(&edge.name);
        ensure!(valid_name(name), "invalid package name");
        let listing: Option<Arc<Listing>> = self.registry.get(name)?;
        let others = if edge.kind == Kind::Peer {
            self.other_wants(&edge.name, asker)?
        } else {
            Vec::new()
        };
        let all: Vec<&Want> = std::iter::once(&want).chain(&others).collect();
        let item = match &listing {
            None => None,
            Some(listing) => match pick(listing, &all)? {
                None => pick(listing, &[&want])?,
                found => found,
            },
        };
        let Some(item) = item else {
            // npm leaves out optional packages that do not exist.
            ensure!(
                optional,
                "npm has no version of {name} for {label}, which needs {}",
                edge.spec.escape_debug()
            );
            return Ok(Vec::new());
        };
        let entry = locked_entry(name, alias.is_some(), &item).with_context(|| name.to_owned())?;
        let Some(holder) = self.place(&start, slot, edge, &entry)? else {
            return Ok(Vec::new());
        };
        let place = child(&holder, &edge.name);
        let inside = self.inside(name, &entry)?;
        self.insert(place.clone(), entry)?;
        let mut placed = vec![place.clone()];
        for (slot, entry) in inside {
            let slot = format!("{place}/{slot}");
            self.insert(slot.clone(), entry)?;
            placed.push(slot);
        }
        Ok(placed)
    }

    /// What else limits the version of a peer: the package that needs its user,
    /// and other packages that are still waiting for it.
    fn other_wants(&self, name: &str, asker: Option<&str>) -> Result<Vec<Want>> {
        let mut wants = Vec::new();
        for (slot, edge) in self.needs.get(name).into_iter().flatten() {
            let waiting =
                edge.kind == Kind::Peer && self.found(edge_start(slot, edge), edge)?.is_none();
            if (waiting || asker == Some(slot))
                && let Ok(Spec::Registry { name: None, want }) = Spec::parse(&edge.spec)
            {
                wants.push(want);
            }
        }
        Ok(wants)
    }

    /// The highest folder that can hold a new package. None leaves a peer deep
    /// in the tree as it is, like npm does.
    fn place(&self, start: &str, slot: &str, edge: &Edge, entry: &Value) -> Result<Option<String>> {
        let mut best = None;
        let mut holder = start;
        let mut conflict = None;
        loop {
            if let Some(reason) = self.conflict(holder, slot, &edge.name, entry)? {
                conflict = Some(reason);
                break;
            }
            best = Some(holder.to_owned());
            if holder.is_empty() {
                break;
            }
            holder = if is_folder(holder) {
                ""
            } else {
                container(holder)
            };
        }
        if best.is_some() {
            return Ok(best);
        }
        let reason = conflict.unwrap_or_default();
        if edge.kind == Kind::Peer {
            ensure!(
                !is_folder(start),
                "incompatible peer {} of {}: {reason}",
                edge.name,
                if slot.is_empty() { "the project" } else { slot }
            );
            return Ok(None);
        }
        ensure!(!is_folder(start), "{reason}");
        ensure!(
            !self.packages.contains_key(&child(start, &edge.name)),
            "{reason}"
        );
        Ok(Some(start.to_owned()))
    }

    /// Why a package cannot be in the `node_modules` of `holder`.
    fn conflict(
        &self,
        holder: &str,
        asker: &str,
        name: &str,
        entry: &Value,
    ) -> Result<Option<String>> {
        let place = child(holder, name);
        if self.packages.contains_key(&place) {
            return Ok(Some(format!("another version of {name} is needed there")));
        }
        let version = entry["version"].as_str().unwrap_or_default();
        for (slot, edge) in self.needs.get(name).into_iter().flatten() {
            let start = edge_start(slot, edge);
            let below = holder.is_empty()
                || start == holder
                || start
                    .strip_prefix(holder)
                    .is_some_and(|rest| rest.starts_with('/'));
            if !below || satisfied(edge, entry, false).unwrap_or(false) {
                continue;
            }
            let shadowed = match self.found(start, edge)? {
                Some((at, fits)) => fits && at.len() < place.len(),
                None => false,
            };
            if shadowed || (start == holder && slot == holder) {
                return Ok(Some(format!("{slot} needs {name} {}", edge.spec)));
            }
        }
        for peer in edges(entry, false)? {
            if !matches!(peer.kind, Kind::Peer | Kind::OptionalPeer) {
                continue;
            }
            let Some((at, fits)) = self.found(holder, &peer)? else {
                continue;
            };
            if !fits {
                return Ok(Some(format!(
                    "incompatible peer {} of {name}: {name} {version} needs {}",
                    peer.name, peer.spec
                )));
            }
            // It has to share the peer with the package that uses it.
            let shared = self.needs.get(&peer.name).into_iter().flatten();
            for (_, own) in shared.filter(|(slot, _)| slot == asker) {
                if self
                    .found(edge_start(asker, own), own)?
                    .is_some_and(|(it, _)| it != at)
                    || !self.found(holder, own)?.is_some_and(|(_, fits)| fits)
                {
                    return Ok(Some(format!("{asker} uses another {}", peer.name)));
                }
            }
        }
        Ok(None)
    }

    /// The packages that come inside an archive, by their slot in it.
    fn inside(&self, name: &str, entry: &Value) -> Result<Packages> {
        let names = bundled(entry);
        if names.is_empty() {
            return Ok(Packages::new());
        }
        let version = entry["version"].as_str().unwrap_or_default();
        let bytes = self.registry.archive(&Package {
            slot: String::new(),
            name: name.to_owned(),
            version: version.to_owned(),
            source: source(name, version, entry)?,
            bundled: BTreeSet::new(),
            separate: BTreeSet::new(),
            direct: false,
        })?;
        let mut held = Packages::new();
        for (slot, manifest) in archive::packages_inside(&bytes)? {
            let mut item = kept(&manifest, &["version", "license"]);
            item.insert("inBundle".into(), json!(true));
            held.insert(slot, Value::Object(item));
        }
        let mut queue: Vec<String> = names
            .iter()
            .map(|name| child("", name))
            .filter(|slot| held.contains_key(slot))
            .collect();
        let mut used: BTreeSet<String> = queue.iter().cloned().collect();
        while let Some(slot) = queue.pop() {
            for edge in edges(&held[&slot], false)? {
                if let Some((to, _)) = lookup(&held, &slot, &edge.name)
                    && used.insert(to.to_owned())
                {
                    queue.push(to.to_owned());
                }
            }
        }
        held.retain(|slot, _| used.contains(slot));
        Ok(held)
    }
}

/// Every slot that the project leads to without these kinds of requirement.
fn reached(packages: &Packages, without: &[Kind]) -> Result<BTreeSet<String>> {
    let mut queue: Vec<&str> = packages
        .keys()
        .map(String::as_str)
        .filter(|slot| is_folder(slot))
        .collect();
    let mut seen: BTreeSet<String> = queue.iter().map(|slot| (*slot).to_owned()).collect();
    while let Some(slot) = queue.pop() {
        for edge in edges(&packages[slot], is_folder(slot))? {
            if without.contains(&edge.kind) {
                continue;
            }
            if let Some((at, item)) = lookup(packages, edge_start(slot, &edge), &edge.name) {
                let (to, _) = follow(packages, at, item)?;
                if seen.insert(to.to_owned()) {
                    queue.push(to);
                }
            }
        }
    }
    Ok(seen)
}

/// Mark packages that only development, optional features or peers need, as npm
/// does, so that `npm ci --omit=dev` leaves out the right ones.
fn flag(packages: &mut Packages) -> Result<()> {
    let optional = [Kind::Optional, Kind::OptionalPeer];
    let peer = [Kind::Peer, Kind::OptionalPeer];
    let without_dev = reached(packages, &[Kind::Dev])?;
    let without_optional = reached(packages, &optional)?;
    let without_both = reached(packages, &[Kind::Dev, Kind::Optional, Kind::OptionalPeer])?;
    let without_peer = reached(packages, &peer)?;
    for (slot, item) in packages.iter_mut() {
        let Some(entry) = item.as_object_mut() else {
            continue;
        };
        if is_folder(slot) || entry.contains_key("link") {
            continue;
        }
        let dev = !without_dev.contains(slot);
        let optional = !without_optional.contains(slot);
        let both = !dev && !optional && !without_both.contains(slot);
        for (field, on) in [
            ("dev", dev),
            ("optional", optional),
            ("devOptional", both),
            ("peer", !without_peer.contains(slot)),
        ] {
            if on {
                entry.insert(field.into(), json!(true));
            } else {
                entry.remove(field);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `name version` with the fields that matter to a test.
    struct Fake(Vec<(&'static str, &'static str, Value)>);

    impl Listings for Fake {
        fn get(&self, name: &str) -> Result<Option<Arc<Listing>>> {
            let versions: Map<String, Value> = self
                .0
                .iter()
                .filter(|(own, _, _)| *own == name)
                .map(|(_, version, extra)| {
                    let base = name.rsplit('/').next().unwrap();
                    let mut item = extra.clone();
                    item["name"] = json!(name);
                    item["version"] = json!(version);
                    item["dist"] = json!({
                        "tarball": format!("https://registry.npmjs.org/{name}/-/{base}-{version}.tgz"),
                        "integrity": format!("sha512-{}==", "A".repeat(86)),
                    });
                    ((*version).to_owned(), item)
                })
                .collect();
            if versions.is_empty() {
                return Ok(None);
            }
            let latest = versions
                .iter()
                .find(|(_, item)| item["latest"] == true)
                .or(versions.iter().next_back())
                .map(|(version, _)| version.clone());
            let doc = json!({"name": name, "dist-tags": {"latest": latest}, "versions": versions});
            Ok(Some(Arc::new(serde_json::from_str(&doc.to_string())?)))
        }
        fn prepare(&self, _: &[String]) {}
        fn archive(&self, _: &Package) -> Result<Vec<u8>> {
            bail!("no archives here")
        }
        fn legacy_peers(&self) -> bool {
            false
        }
    }

    fn solve(root: Value, all: Vec<(&'static str, &'static str, Value)>) -> Result<Value> {
        let project = Project {
            root,
            members: BTreeMap::new(),
        };
        lock(&project, None, &Fake(all)).map(|lock| lock["packages"].clone())
    }

    fn versions(packages: &Value) -> Vec<(String, String)> {
        packages
            .as_object()
            .unwrap()
            .iter()
            .filter(|(slot, _)| !slot.is_empty())
            .map(|(slot, item)| {
                let slot = slot.replace("node_modules/", "");
                (slot, item["version"].as_str().unwrap().to_owned())
            })
            .collect()
    }

    fn list(all: &[(&str, &str)]) -> Vec<(String, String)> {
        all.iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn versions_are_chosen_and_nested_like_npm() {
        let all = vec![
            (
                "a",
                "1.0.0",
                json!({"dependencies": {"b": "^1.0.0", "c": "*"}}),
            ),
            ("b", "1.0.0", json!({"dependencies": {"a": "^1.0.0"}})),
            (
                "b",
                "1.2.0",
                json!({"deprecated": "broken", "dependencies": {"a": "^1.0.0"}}),
            ),
            ("b", "1.3.0-rc.1", json!({})),
            ("b", "2.0.0", json!({})),
            ("c", "1.0.0", json!({"latest": true})),
            ("c", "1.1.0", json!({})),
        ];
        let packages = solve(json!({"dependencies": {"a": "1", "b": "2"}}), all).unwrap();
        assert_eq!(
            versions(&packages),
            list(&[
                ("a", "1.0.0"),
                ("a/b", "1.0.0"),
                ("b", "2.0.0"),
                ("c", "1.0.0")
            ])
        );
    }

    #[test]
    fn peers_are_installed_and_shared() {
        let all = || {
            vec![
                ("host", "1.8.0", json!({})),
                ("host", "1.9.0", json!({})),
                ("host", "2.0.0", json!({})),
                (
                    "p",
                    "1.0.0",
                    json!({"peerDependencies": {"host": "^1.0.0 || ^2.0.0"}}),
                ),
                (
                    "q",
                    "1.0.0",
                    json!({"peerDependencies": {"host": "~1.8.0"}}),
                ),
                (
                    "soft",
                    "1.0.0",
                    json!({"peerDependencies": {"host": "*"}, "peerDependenciesMeta": {"host": {"optional": true}}}),
                ),
                (
                    "old",
                    "1.0.0",
                    json!({"dependencies": {"host": "^1.0.0", "p": "1"}}),
                ),
            ]
        };
        let root = |dependencies: Value| json!({"dependencies": dependencies});
        // One version that both peers accept.
        let both = solve(root(json!({"p": "1", "q": "1"})), all()).unwrap();
        assert_eq!(both["node_modules/host"]["version"], "1.8.0");
        assert_eq!(both["node_modules/host"]["peer"], true);
        // Nothing is installed for an optional peer.
        let soft = solve(root(json!({"soft": "1"})), all()).unwrap();
        assert_eq!(versions(&soft), list(&[("soft", "1.0.0")]));
        // A package shares its own version of a peer with those that it uses.
        let nested = solve(root(json!({"host": "2", "old": "1"})), all()).unwrap();
        assert_eq!(
            versions(&nested),
            list(&[
                ("host", "2.0.0"),
                ("old", "1.0.0"),
                ("old/host", "1.9.0"),
                ("old/p", "1.0.0"),
            ])
        );
        let error = solve(root(json!({"host": "2", "q": "1"})), all()).unwrap_err();
        assert!(
            error.to_string().contains("incompatible peer host"),
            "{error}"
        );
    }

    #[test]
    fn flags_say_what_needs_a_package() {
        let all = vec![
            (
                "a",
                "1.0.0",
                json!({"optionalDependencies": {"native": "1", "gone": "1"}, "dependencies": {"native": "1", "both": "1"}}),
            ),
            (
                "native",
                "1.0.0",
                json!({"os": ["none"], "dependencies": {"mixed": "1"}}),
            ),
            (
                "d",
                "1.0.0",
                json!({"dependencies": {"both": "1", "only": "1", "mixed": "1"}}),
            ),
            ("both", "1.0.0", json!({})),
            ("only", "1.0.0", json!({})),
            ("mixed", "1.0.0", json!({})),
        ];
        let packages = solve(
            json!({"dependencies": {"a": "1"}, "devDependencies": {"d": "1"}}),
            all,
        )
        .unwrap();
        let flags = |name: &str| {
            let item = &packages[format!("node_modules/{name}")];
            ["dev", "optional", "devOptional"].map(|flag| item[flag] == true)
        };
        assert_eq!(flags("a"), [false; 3]);
        assert_eq!(flags("both"), [false; 3]);
        assert_eq!(flags("native"), [false, true, false]);
        assert_eq!(flags("only"), [true, false, false]);
        assert_eq!(flags("mixed"), [false, false, true]);
        assert!(
            packages["node_modules/a"]["dependencies"]
                .get("native")
                .is_none()
        );
    }

    #[test]
    fn requirements_outside_the_registry_are_refused() {
        for spec in [
            "git+https://example.com/a",
            "file:../a",
            "owner/a",
            "workspace:*",
        ] {
            let error = solve(json!({"dependencies": {"a": spec}}), Vec::new()).unwrap_err();
            assert!(error.to_string().contains("only from registry.npmjs.org"));
        }
        assert!(
            solve(
                json!({"dependencies": {"a": "1"}, "overrides": {}}),
                Vec::new()
            )
            .is_err()
        );
    }
}
