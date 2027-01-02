//! The packages of an npm lock by folder ("slot"), and what each one needs.
use super::range::Spec;
use super::valid_name;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};

pub(super) type Packages = Map<String, Value>;

const FOLDER: &str = "node_modules/";
const INNER: &str = "/node_modules/";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Runtime,
    Dev,
    Optional,
    Peer,
    OptionalPeer,
}

#[derive(Clone, Debug)]
pub(super) struct Edge {
    pub name: String,
    pub spec: String,
    pub kind: Kind,
}

/// The folder of one package: `packages/app/node_modules/a/node_modules/b` has
/// the owner `packages/app` and the names `a` and `b`.
pub(super) struct Slot<'a> {
    pub owner: &'a str,
    pub names: Vec<&'a str>,
}

impl<'a> Slot<'a> {
    /// None for the project itself and its workspace folders.
    pub(super) fn parse(slot: &'a str) -> Result<Option<Self>> {
        ensure!(slot.len() <= 2048, "excessive nesting in the lock");
        let (owner, rest) = match slot.strip_prefix(FOLDER) {
            Some(rest) => ("", rest),
            None => match slot.split_once(INNER) {
                Some(parts) => parts,
                None => {
                    ensure!(
                        slot.is_empty() || local_folder(slot),
                        "invalid folder `{slot}` in the lock"
                    );
                    return Ok(None);
                }
            },
        };
        let names: Vec<_> = rest.split(INNER).collect();
        ensure!(
            (owner.is_empty() || local_folder(owner)) && names.iter().all(|name| valid_name(name)),
            "invalid folder `{slot}` in the lock"
        );
        Ok(Some(Self { owner, names }))
    }

    pub(super) fn name(&self) -> &'a str {
        self.names.last().copied().unwrap_or_default()
    }
}

/// A folder inside the project, written without `.` and `..`.
pub(super) fn local_folder(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.eq_ignore_ascii_case("node_modules")
            && !part.chars().any(|c| c.is_control() || c == '\\')
    })
}

pub(super) fn child(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        format!("{FOLDER}{name}")
    } else {
        format!("{parent}{INNER}{name}")
    }
}

/// Where Node looks next after the `node_modules` of this folder.
pub(super) fn container(slot: &str) -> &str {
    if let Some((parent, _)) = slot.rsplit_once(INNER) {
        return parent;
    }
    if slot.starts_with(FOLDER) {
        return "";
    }
    slot.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// Whether this slot is the project or one of its own folders.
pub(super) fn is_folder(slot: &str) -> bool {
    !slot.starts_with(FOLDER) && !slot.contains(INNER)
}

/// What `require(name)` finds from a folder.
pub(super) fn lookup<'a>(
    packages: &'a Packages,
    mut from: &str,
    name: &str,
) -> Option<(&'a str, &'a Value)> {
    loop {
        if let Some((slot, item)) = packages.get_key_value(&child(from, name)) {
            return Some((slot, item));
        }
        if from.is_empty() {
            return None;
        }
        from = container(from);
    }
}

/// Where the search for one requirement of a package begins. A peer has to be
/// next to the package or above it.
pub(super) fn edge_start<'a>(slot: &'a str, edge: &Edge) -> &'a str {
    let peer = matches!(edge.kind, Kind::Peer | Kind::OptionalPeer);
    if peer && !is_folder(slot) {
        container(slot)
    } else {
        slot
    }
}

/// The package behind a link to a folder of the project, or the entry itself.
pub(super) fn follow<'a>(
    packages: &'a Packages,
    slot: &'a str,
    item: &'a Value,
) -> Result<(&'a str, &'a Value)> {
    if item.get("link").is_none() {
        return Ok((slot, item));
    }
    let folder = item["resolved"].as_str().unwrap_or_default();
    ensure!(
        item["link"] == true && !folder.is_empty() && is_folder(folder) && local_folder(folder),
        "`{slot}` links to `{folder}`, and zed only links folders inside the project"
    );
    packages
        .get_key_value(folder)
        .map(|(folder, item)| (folder.as_str(), item))
        .with_context(|| format!("the lock does not describe the folder `{folder}`"))
}

fn group<'a>(item: &'a Value, field: &str) -> Result<Vec<(&'a String, &'a str)>> {
    let Some(group) = item.get(field) else {
        return Ok(Vec::new());
    };
    group
        .as_object()
        .with_context(|| format!("{field} must be an object"))?
        .iter()
        .map(|(name, spec)| {
            ensure!(valid_name(name), "invalid package name `{name}`");
            let spec = spec
                .as_str()
                .with_context(|| format!("the version of {name} must be a string"))?;
            Ok((name, spec))
        })
        .collect()
}

/// Every requirement of a package, or of the project with `dev`. An optional
/// dependency wins over a plain one of the same name, as in npm.
pub(super) fn edges(item: &Value, dev: bool) -> Result<Vec<Edge>> {
    let optional = group(item, "optionalDependencies")?;
    let runtime = group(item, "dependencies")?;
    let edge = |(name, spec): &(&String, &str), kind| Edge {
        name: (*name).clone(),
        spec: (*spec).to_owned(),
        kind,
    };
    let named = |list: &[(&String, &str)], name: &String| list.iter().any(|(it, _)| *it == name);
    let mut all: Vec<Edge> = runtime
        .iter()
        .filter(|(name, _)| !named(&optional, name))
        .map(|it| edge(it, Kind::Runtime))
        .chain(optional.iter().map(|it| edge(it, Kind::Optional)))
        .collect();
    if dev {
        let dev = group(item, "devDependencies")?;
        all.extend(
            dev.iter()
                .filter(|(name, _)| !named(&runtime, name) && !named(&optional, name))
                .map(|it| edge(it, Kind::Dev)),
        );
    }
    for peer in group(item, "peerDependencies")? {
        if all.iter().any(|it| it.name == *peer.0) {
            continue;
        }
        let optional = item["peerDependenciesMeta"][peer.0]["optional"] == true;
        all.push(edge(
            &peer,
            if optional {
                Kind::OptionalPeer
            } else {
                Kind::Peer
            },
        ));
    }
    Ok(all)
}

/// The packages that come inside the archive of this one.
pub(super) fn bundled(item: &Value) -> Vec<String> {
    let listed = ["bundleDependencies", "bundledDependencies"]
        .into_iter()
        .find_map(|field| item.get(field));
    match listed {
        Some(Value::Array(names)) => names
            .iter()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect(),
        Some(Value::Bool(true)) => item["dependencies"]
            .as_object()
            .map(|all| all.keys().cloned().collect())
            .unwrap_or_default(),
        None
        | Some(
            Value::Null
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_)
            | Value::Bool(false),
        ) => Vec::new(),
    }
}

/// Whether a package is what an edge asks for. `linked` packages are folders of
/// the project.
pub(super) fn satisfied(edge: &Edge, item: &Value, linked: bool) -> Result<bool> {
    let spec = Spec::parse(&edge.spec).with_context(|| format!("the version of {}", edge.name))?;
    let Spec::Registry { name, want } = spec else {
        return Ok(linked);
    };
    let version = match item["version"].as_str() {
        Some(version) => version,
        None if linked => return Ok(want == super::range::Want::any()),
        None => return Ok(false),
    };
    let wanted = name.as_deref().unwrap_or(&edge.name);
    let same_name = linked || item["name"].as_str().unwrap_or(&edge.name) == wanted;
    Ok(same_name && want.accepts(version))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn slots_stay_inside_the_project() {
        let slot = Slot::parse("packages/app/node_modules/@a/b/node_modules/c")
            .unwrap()
            .unwrap();
        assert_eq!((slot.owner, slot.name()), ("packages/app", "c"));
        assert!(Slot::parse("packages/app").unwrap().is_none());
        for bad in [
            "../x",
            "/abs",
            "node_modules/..",
            "node_modules/a/../b",
            "../node_modules/a",
            "a/../node_modules/b",
            "node_modules/a/b",
            "node_modules/.bin",
            "node_modules/",
        ] {
            assert!(Slot::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lookup_goes_up_like_node() {
        let packages = json!({
            "node_modules/a": {"version": "1.0.0"},
            "node_modules/b/node_modules/a": {"version": "2.0.0"},
            "packages/app/node_modules/a": {"version": "3.0.0"},
        });
        let packages = packages.as_object().unwrap();
        for (from, slot) in [
            ("", "node_modules/a"),
            ("node_modules/b", "node_modules/b/node_modules/a"),
            ("node_modules/c", "node_modules/a"),
            ("packages/app", "packages/app/node_modules/a"),
            ("packages/app/node_modules/x", "packages/app/node_modules/a"),
            ("packages/app/inner", "packages/app/node_modules/a"),
            ("packages/other", "node_modules/a"),
        ] {
            assert_eq!(lookup(packages, from, "a").unwrap().0, slot, "{from}");
        }
        assert!(lookup(packages, "node_modules/b", "z").is_none());
    }

    #[test]
    fn edges_follow_npm_precedence() {
        let item = json!({
            "dependencies": {"a": "1", "b": "1"},
            "optionalDependencies": {"b": "2"},
            "devDependencies": {"a": "3", "d": "1"},
            "peerDependencies": {"a": "4", "p": "1", "q": "1"},
            "peerDependenciesMeta": {"q": {"optional": true}},
        });
        let found: Vec<_> = edges(&item, true)
            .unwrap()
            .into_iter()
            .map(|edge| (edge.name, edge.spec, edge.kind))
            .collect();
        let expected = [
            ("a", "1", Kind::Runtime),
            ("b", "2", Kind::Optional),
            ("d", "1", Kind::Dev),
            ("p", "1", Kind::Peer),
            ("q", "1", Kind::OptionalPeer),
        ];
        assert_eq!(
            found,
            expected.map(|(name, spec, kind)| (name.to_owned(), spec.to_owned(), kind))
        );
    }
}
