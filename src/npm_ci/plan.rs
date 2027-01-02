//! What a `package-lock.json` puts where on this computer.
use super::platform::Platform;
use super::project::{Project, folder_manifest, member_name, same_requirements};
use super::range::parse_version;
use super::tree::{
    Edge, Kind, Packages, Slot, bundled, child, container, edge_start, edges, follow, is_folder,
    lookup, satisfied,
};
use super::valid_name;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// Bytes on the public registry, and the digest that they must have.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Source {
    pub url: String,
    pub digest: Vec<u8>,
}

#[derive(Debug)]
pub(super) struct Package {
    pub slot: String,
    pub name: String,
    pub version: String,
    pub source: Source,
    /// Packages that its archive may bring along.
    pub bundled: BTreeSet<String>,
    /// Places below it, relative to its folder, that belong to other packages.
    pub separate: BTreeSet<PathBuf>,
    /// Whether the project itself asks for it.
    pub direct: bool,
}

/// A folder of the project that packages can require by name.
#[derive(Debug)]
pub(super) struct Link {
    pub slot: String,
    pub folder: String,
}

#[derive(Debug)]
pub(super) struct Plan {
    pub packages: Vec<Package>,
    /// Slots of packages that come inside the archive of another one.
    pub inside: Vec<String>,
    pub links: Vec<Link>,
}

/// The place of a package on the public registry. The integrity decides which
/// bytes are accepted, and the address has to be one of the same package.
pub(super) fn source(name: &str, version: &str, item: &Value) -> Result<Source> {
    let folder = format!("https://registry.npmjs.org/{name}/-/");
    let url = match item.get("resolved") {
        None => {
            let base = name.rsplit('/').next().unwrap_or(name);
            format!("{folder}{base}-{version}.tgz")
        }
        Some(url) => {
            let url = url
                .as_str()
                .context("the address of a package must be a string")?;
            let file = url.strip_prefix(&folder).with_context(|| {
                format!(
                    "{name} comes from `{}`, and zed installs npm packages only from registry.npmjs.org",
                    without_credentials(url)
                )
            })?;
            ensure!(
                file.ends_with(".tgz")
                    && !file.starts_with('.')
                    && file
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-+~".contains(&b)),
                "invalid address of {name}"
            );
            url.to_owned()
        }
    };
    // Several digests may be listed, and a stronger one always counts.
    let sha512 = item["integrity"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .find_map(|digest| digest.strip_prefix("sha512-"))
        .with_context(|| {
            format!("{name} {version} has no SHA-512 integrity in the lock, so zed cannot check it")
        })?;
    let digest = STANDARD
        .decode(sha512.split('?').next().unwrap_or(sha512))
        .with_context(|| format!("invalid integrity of {name}"))?;
    ensure!(digest.len() == 64, "invalid integrity of {name}");
    Ok(Source { url, digest })
}

fn without_credentials(url: &str) -> String {
    let short: String = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if let (Some(scheme), Some(at)) = (short.find("://"), short.rfind('@'))
        && at >= scheme + 3
        && !short[scheme + 3..at].contains('/')
    {
        return format!("{}{}", &short[..scheme + 3], &short[at + 1..]);
    }
    short
}

/// The packages of a lock, after its version and the project were checked.
fn packages<'a>(project: &Project, lock: &'a Value) -> Result<&'a Packages> {
    let packages = lock["packages"].as_object();
    let (Some(packages), Some(2 | 3)) = (packages, lock["lockfileVersion"].as_u64()) else {
        anyhow::bail!(
            "zed reads package-lock.json versions 2 and 3. Update this one with `npm install --package-lock-only --lockfile-version 3`"
        );
    };
    for (folder, manifest) in project.folders() {
        let stale = |what: &str| {
            format!(
                "package-lock.json does not match {what}. Update it with `npm install --package-lock-only`"
            )
        };
        let file = if folder.is_empty() {
            "package.json".to_owned()
        } else {
            format!("{folder}/package.json")
        };
        let item = packages.get(folder).with_context(|| stale(&file))?;
        ensure!(same_requirements(manifest, item)?, stale(&file));
        if !folder.is_empty() {
            let link = &packages[""];
            let link = packages
                .get(&child("", member_name(folder, manifest)))
                .unwrap_or(link);
            ensure!(
                link["link"] == true && link["resolved"] == folder,
                stale(&file)
            );
        }
    }
    Ok(packages)
}

/// Where each requirement of a package leads: the slot, and the package behind
/// it when the slot is a link.
struct Step<'a> {
    edge: Edge,
    found: Option<(&'a str, &'a str)>,
}

fn steps<'a>(packages: &'a Packages, slot: &'a str, item: &Value) -> Result<Vec<Step<'a>>> {
    edges(item, is_folder(slot))
        .with_context(|| format!("`{slot}` in the lock"))?
        .into_iter()
        .map(|edge| {
            let found = lookup(packages, edge_start(slot, &edge), &edge.name)
                .map(|(slot, item)| follow(packages, slot, item).map(|(target, _)| (slot, target)))
                .transpose()?;
            Ok(Step { edge, found })
        })
        .collect()
}

/// Packages that cannot be used on this computer, and those that need one of
/// them.
fn unusable<'a>(
    packages: &'a Packages,
    all: &BTreeMap<&'a str, Vec<Step<'a>>>,
    platform: &Platform,
) -> BTreeSet<&'a str> {
    let mut found: BTreeSet<&str> = packages
        .iter()
        .filter(|(slot, item)| !is_folder(slot) && !platform.accepts(item))
        .map(|(slot, _)| slot.as_str())
        .collect();
    loop {
        let more: Vec<&str> = all
            .iter()
            .filter(|(slot, _)| !is_folder(slot) && !found.contains(*slot))
            .filter(|(_, steps)| {
                steps.iter().any(|step| {
                    step.edge.kind == Kind::Runtime
                        && step.found.is_some_and(|(_, to)| found.contains(to))
                })
            })
            .map(|(slot, _)| *slot)
            .collect();
        if more.is_empty() {
            return found;
        }
        found.extend(more);
    }
}

/// Whether this package is part of the archive of the one that holds it.
fn in_archive(item: &Value) -> bool {
    item["inBundle"] == true && item.get("integrity").is_none()
}

impl Plan {
    pub(super) fn from_lock(project: &Project, lock: &Value, platform: &Platform) -> Result<Self> {
        let packages = packages(project, lock)?;
        for slot in packages.keys() {
            Slot::parse(slot)?;
        }
        let all = packages
            .iter()
            .filter(|(_, item)| item.get("link").is_none())
            .map(|(slot, item)| Ok((slot.as_str(), steps(packages, slot, item)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let unusable = unusable(packages, &all, platform);
        // npm trusts the lock over the requirements when the project overrides
        // versions, and so does zed.
        let overridden = project.root.get("overrides").is_some();

        let mut queue: VecDeque<&str> = project
            .folders()
            .filter_map(|(folder, _)| packages.get_key_value(folder))
            .map(|(folder, _)| folder.as_str())
            .collect();
        let mut seen: BTreeSet<&str> = queue.iter().copied().collect();
        let mut links: BTreeMap<&str, &str> = project
            .members
            .iter()
            .map(|(folder, manifest)| child("", member_name(folder, manifest)))
            .filter_map(|slot| packages.get_key_value(&slot))
            .map(|(slot, item)| Ok((slot.as_str(), follow(packages, slot, item)?.0)))
            .collect::<Result<_>>()?;
        let mut direct = BTreeSet::new();
        while let Some(slot) = queue.pop_front() {
            let label = if slot.is_empty() { "the project" } else { slot };
            for step in all.get(slot).into_iter().flatten() {
                let Edge { name, spec, kind } = &step.edge;
                let peer = matches!(kind, Kind::Peer | Kind::OptionalPeer);
                let Some((at, to)) = step.found else {
                    ensure!(
                        peer || *kind == Kind::Optional,
                        "the lock has no {name}, which {label} needs"
                    );
                    continue;
                };
                if unusable.contains(to) {
                    ensure!(
                        peer || *kind == Kind::Optional,
                        "{label} needs {name}, which does not support {}",
                        platform.describe()
                    );
                    continue;
                }
                let item = &packages[to];
                if !peer && !overridden {
                    // Requirements inside packages may be in a form that only
                    // older npm versions could read.
                    let fits = satisfied(&step.edge, item, at != to);
                    let fits = if is_folder(slot) {
                        fits?
                    } else {
                        fits.unwrap_or(true)
                    };
                    ensure!(
                        fits || (item.get("resolved").is_some() && !registry_spec(spec)),
                        "the lock has {name} {}, but {label} needs {spec}",
                        item["version"].as_str().unwrap_or("without a version")
                    );
                }
                if at != to {
                    links.insert(at, to);
                }
                if is_folder(slot) {
                    direct.insert(to);
                }
                if seen.insert(to) {
                    queue.push_back(to);
                }
            }
        }
        for folder in seen.iter().filter(|slot| is_folder(slot)) {
            if !folder.is_empty() && !project.members.contains_key(*folder) {
                ensure!(
                    same_requirements(&folder_manifest(folder)?, &packages[*folder])?,
                    "package-lock.json does not match {folder}/package.json. Update it with `npm install --package-lock-only`"
                );
            }
        }
        let used = seen.iter().filter(|slot| !is_folder(slot));
        let inside = used
            .clone()
            .filter(|slot| in_archive(&packages[**slot]))
            .map(|slot| (*slot).to_owned())
            .collect();
        let packages = used
            .filter_map(|slot| package(packages, slot, direct.contains(slot)).transpose())
            .collect::<Result<Vec<_>>>()?;
        if cfg!(target_os = "macos") {
            packages
                .iter()
                .try_fold(BTreeSet::new(), |mut folders, package| -> Result<_> {
                    ensure!(
                        folders.insert(package.slot.to_lowercase()),
                        "two packages differ only in the case of their name: {}",
                        package.slot
                    );
                    Ok(folders)
                })?;
        }
        let links = links
            .into_iter()
            .map(|(slot, folder)| Link {
                slot: slot.to_owned(),
                folder: folder.to_owned(),
            })
            .collect();
        Ok(Self {
            packages,
            inside,
            links,
        })
    }

    /// Every folder of the project whose `node_modules` belongs to this plan.
    pub(super) fn owners<'a>(&'a self, project: &'a Project) -> BTreeSet<&'a str> {
        project
            .folders()
            .map(|(folder, _)| folder)
            .chain(self.links.iter().map(|link| link.folder.as_str()))
            .collect()
    }
}

/// Whether a requirement names a version and not an address.
fn registry_spec(spec: &str) -> bool {
    matches!(
        super::range::Spec::parse(spec),
        Ok(super::range::Spec::Registry { .. })
    )
}

/// None for a package that comes inside the archive of another one.
fn package(packages: &Packages, slot: &str, direct: bool) -> Result<Option<Package>> {
    let item = &packages[slot];
    if in_archive(item) {
        let holder = container(slot);
        ensure!(
            !is_folder(holder) && packages.contains_key(holder),
            "`{slot}` has no integrity in the lock, so zed cannot check it"
        );
        return Ok(None);
    }
    let own_name = Slot::parse(slot)?.context("not a package")?;
    let name = item["name"].as_str().unwrap_or(own_name.name());
    ensure!(valid_name(name), "invalid package name in `{slot}`");
    let version = item["version"].as_str().context("missing version")?;
    parse_version(version).with_context(|| format!("the version of {name}"))?;
    let inside = child(slot, "");
    let below = packages
        .iter()
        .filter_map(|(other, item)| Some((other.strip_prefix(&inside)?, item)));
    let (from_archive, separate): (Vec<_>, Vec<_>) = below.partition(|(_, item)| in_archive(item));
    let from_archive = from_archive
        .into_iter()
        .map(|(rest, _)| rest)
        .filter(|rest| !rest.contains("/node_modules/"));
    let bundled = bundled(item)
        .into_iter()
        .chain(from_archive.map(str::to_owned))
        .collect();
    let separate = separate
        .into_iter()
        .map(|(rest, _)| Path::new("node_modules").join(rest))
        .collect();
    Ok(Some(Package {
        slot: slot.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        source: source(name, version, item)?,
        bundled,
        separate,
        direct,
    }))
}
