//! Chooses versions for a project without a complete lock, and places them the
//! way npm does: as high in the tree as every requirement allows.
use super::bins;
use super::overrides::Overrides;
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
    let tree = Tree::new(project, previous, registry)?;
    let queue = project
        .folders()
        .map(|(folder, _)| turn(folder.to_owned()))
        .collect();
    let packages = tree.populate(queue, BTreeSet::new())?;
    let metadata = ["name", "version"].into_iter().filter_map(|field| {
        project
            .root
            .get(field)
            .map(|value| (field.to_owned(), value.clone()))
    });
    let fields = [
        ("lockfileVersion".into(), json!(3)),
        ("requires".into(), json!(true)),
        ("packages".into(), Value::Object(packages)),
    ];
    Ok(Value::Object(fields.into_iter().chain(metadata).collect()))
}

type Turn = (usize, Vec<u8>, String);

fn turn(slot: String) -> Turn {
    (slot.matches("node_modules/").count(), collated(&slot), slot)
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
    let base = folder.rsplit('/').next().unwrap_or(folder);
    let fields = [
        "name",
        "version",
        "license",
        "workspaces",
        "devDependencies",
    ];
    let omit_name = !folder.is_empty() && manifest.get("name").is_some_and(|name| name == base);
    let fields = if omit_name { &fields[1..] } else { &fields };
    let entry = kept(manifest, fields);
    Value::Object(with_commands(
        entry,
        manifest,
        member_name(folder, manifest),
    ))
}

// npm ci reads the commands from the lock even for a linked workspace.
fn with_commands(mut entry: Map<String, Value>, item: &Value, name: &str) -> Map<String, Value> {
    let bin: Map<String, Value> = bins::of(item, name)
        .into_iter()
        .map(|bin| (bin.name, json!(bin.file)))
        .collect();
    if !bin.is_empty() {
        entry.insert("bin".into(), Value::Object(bin));
    }
    entry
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
    let entry = with_commands(entry, item, name);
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
    // Keep the first deprecated match only as a fallback.
    fn choose(
        mut fitting: impl Iterator<Item = Result<Value>>,
        current: impl Fn(&Value) -> bool,
    ) -> Result<Option<Value>> {
        let Some(first) = fitting.next().transpose()? else {
            return Ok(None);
        };
        if current(&first) {
            return Ok(Some(first));
        }
        for item in fitting {
            let item = item?;
            if current(&item) {
                return Ok(Some(item));
            }
        }
        Ok(Some(first))
    }
    choose(
        fitting
            .into_iter()
            .map(|(_, version)| listing.version(version)),
        current,
    )
}

struct Tree<'a> {
    packages: Packages,
    overrides: Overrides,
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
        let tree = Self {
            packages: Packages::new(),
            overrides: Overrides::from_root(&project.root)?,
            needs: BTreeMap::new(),
            registry,
        };
        let tree =
            project
                .folders()
                .try_fold(tree, |mut tree, (folder, manifest)| -> Result<Self> {
                    tree.insert(folder.to_owned(), folder_entry(folder, manifest))?;
                    if !folder.is_empty() {
                        let slot = child("", member_name(folder, manifest));
                        tree.insert(slot, json!({"link": true, "resolved": folder}))?;
                    }
                    Ok(tree)
                })?;
        let old = previous.and_then(|lock| lock["packages"].as_object());
        old.into_iter()
            .flatten()
            .try_fold(tree, |mut tree, (slot, item)| {
                if !is_folder(slot)
                    && item["extraneous"] != true
                    && !tree.packages.contains_key(slot)
                {
                    tree.insert(slot.clone(), item.clone())?;
                }
                Ok(tree)
            })
    }

    fn populate(
        mut self,
        mut queue: BTreeSet<Turn>,
        mut prepared: BTreeSet<String>,
    ) -> Result<Packages> {
        while let Some((_, _, slot)) = queue.pop_first() {
            if !prepared.contains(&slot) {
                let waiting: Vec<String> = std::iter::once(&slot)
                    .chain(queue.iter().map(|(_, _, slot)| slot))
                    .filter(|slot| !prepared.contains(*slot))
                    .cloned()
                    .collect();
                self.prepare(&waiting)?;
                prepared.extend(waiting);
            }
            queue.extend(self.visit(&slot)?.into_iter().map(turn));
        }
        super::flags::flag(&mut self.packages)?;
        Ok(self.packages)
    }

    fn insert(&mut self, slot: String, entry: Value) -> Result<()> {
        ensure!(self.packages.len() < MAX_PACKAGES, "too many packages");
        ensure!(slot.len() <= 2048, "the packages are nested too deeply");
        if entry.get("link").is_none() {
            for edge in self.overrides.edges(&entry, is_folder(&slot))? {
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
        for edge in self
            .overrides
            .edges(&self.packages[slot], is_folder(slot))?
        {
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
        let names = slots
            .iter()
            .try_fold(BTreeSet::new(), |mut names, slot| -> Result<_> {
                for edge in self.open_edges(slot)? {
                    if let Ok(Spec::Registry { name, .. }) = Spec::parse(&edge.spec) {
                        names.insert(name.unwrap_or(edge.name));
                    }
                }
                Ok(names)
            })?;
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
        inside
            .into_iter()
            .try_fold(vec![place.clone()], |mut placed, (slot, entry)| {
                let slot = format!("{place}/{slot}");
                self.insert(slot.clone(), entry)?;
                placed.push(slot);
                Ok(placed)
            })
    }

    /// What else limits the version of a peer: the package that needs its user,
    /// and other packages that are still waiting for it.
    fn other_wants(&self, name: &str, asker: Option<&str>) -> Result<Vec<Want>> {
        self.needs.get(name).into_iter().flatten().try_fold(
            Vec::new(),
            |mut wants, (slot, edge)| {
                let waiting =
                    edge.kind == Kind::Peer && self.found(edge_start(slot, edge), edge)?.is_none();
                if (waiting || asker == Some(slot))
                    && let Ok(Spec::Registry { name: None, want }) = Spec::parse(&edge.spec)
                {
                    wants.push(want);
                }
                Ok(wants)
            },
        )
    }

    /// The highest folder that can hold a new package. None leaves a peer deep
    /// in the tree as it is, like npm does.
    fn place(&self, start: &str, slot: &str, edge: &Edge, entry: &Value) -> Result<Option<String>> {
        let Some(reason) = self.conflict(start, slot, &edge.name, entry)? else {
            let parents = std::iter::successors(Some(start), |holder| {
                (!holder.is_empty()).then(|| {
                    if is_folder(holder) {
                        ""
                    } else {
                        container(holder)
                    }
                })
            });
            for (holder, parent) in parents.clone().zip(parents.skip(1)) {
                if self.conflict(parent, slot, &edge.name, entry)?.is_some() {
                    return Ok(Some(holder.to_owned()));
                }
            }
            return Ok(Some(String::new()));
        };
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
        for peer in self.overrides.edges(entry, false)? {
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
        let held: Packages = archive::packages_inside(&bytes)?
            .into_iter()
            .map(|(slot, manifest)| {
                let item = kept(&manifest, &["version", "license"])
                    .into_iter()
                    .chain([("inBundle".into(), json!(true))])
                    .collect();
                (slot, Value::Object(item))
            })
            .collect();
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
        Ok(held
            .into_iter()
            .filter(|(slot, _)| used.contains(slot))
            .collect())
    }
}

#[cfg(test)]
mod tests;
