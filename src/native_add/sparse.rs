//! Opt-in exact crates.io resolution for standalone projects with stable registry versions.
mod direct;
use super::{LIMIT, read};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io::Read, path::Path, time::Duration};

const SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";

fn sparse_path(name: &str) -> Result<String> {
    ensure!(
        (1..=64).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphabetic()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)),
        "invalid native crate name"
    );
    Ok(match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    })
}

fn checksum(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

use semver::{Version, VersionReq};
use std::collections::BTreeSet;
type Names = BTreeSet<String>;
#[derive(Clone, Debug, PartialEq, Eq)]
struct Edge {
    requirement: VersionReq,
    defaults: bool,
    features: Names,
}
#[derive(Clone, Debug)]
struct Metadata {
    features: BTreeMap<String, Vec<String>>,
    edges: BTreeMap<String, (bool, Edge)>,
}
impl Metadata {
    fn parse(row: &Value) -> Result<Self> {
        let mut features = BTreeMap::new();
        for field in ["features", "features2"] {
            if field == "features2" && row.get(field).is_none() {
                continue;
            }
            for (key, value) in row[field].as_object().context("invalid feature map")? {
                let list = serde_json::from_value::<Vec<String>>(value.clone())?;
                ensure!(
                    features.len() < 512
                        && list.len() <= 256
                        && features.insert(key.clone(), list).is_none(),
                    "duplicate or excessive features"
                );
            }
        }
        let mut edges = BTreeMap::new();
        for dep in row["deps"].as_array().context("missing dependency list")? {
            if dep["kind"] == "dev" {
                continue;
            }
            ensure!(
                matches!(dep["kind"].as_str(), Some("normal" | "build"))
                    && dep["target"].is_null()
                    && dep["registry"].is_null()
                    && dep["package"].is_null(),
                "unsupported dependency options"
            );
            let child = dep["name"].as_str().context("missing dependency name")?;
            sparse_path(child)?;
            let optional = dep["optional"].as_bool().context("missing optional flag")?;
            let edge = Edge {
                requirement: VersionReq::parse(
                    dep["req"].as_str().context("missing requirement")?,
                )?,
                defaults: dep["default_features"]
                    .as_bool()
                    .context("missing default flag")?,
                features: serde_json::from_value(dep["features"].clone())?,
            };
            ensure!(
                edges.len() < 128
                    && edge.features.len() <= 256
                    && edges.insert(child.to_owned(), (optional, edge)).is_none(),
                "duplicate or excessive dependencies"
            );
        }
        Ok(Self { features, edges })
    }
    fn expand(&self, requested: &Names) -> Result<BTreeMap<String, Edge>> {
        let mut result = BTreeMap::new();
        for (name, (optional, edge)) in &self.edges {
            if !optional {
                result.insert(name.clone(), edge.clone());
            }
        }
        let mut stack: Vec<_> = requested.iter().map(String::as_str).collect();
        let mut seen = BTreeSet::new();
        while let Some(item) = stack.pop() {
            if !seen.insert(item) {
                continue;
            }
            ensure!(seen.len() <= 2048, "feature expansion limit");
            if let Some(name) = item.strip_prefix("dep:") {
                let (optional, edge) = self.edges.get(name).context("unknown optional crate")?;
                ensure!(*optional, "expected optional crate");
                result
                    .entry(name.to_owned())
                    .or_insert_with(|| edge.clone());
            } else if let Some((child, feature)) = item.split_once('/') {
                ensure!(
                    !feature.is_empty() && !feature.contains(['/', ':', '?']),
                    "unsupported feature forwarding"
                );
                if let Some(name) = child.strip_suffix('?') {
                    ensure!(
                        self.edges.get(name).is_some_and(|(optional, _)| *optional),
                        "weak forwarding requires an optional crate"
                    );
                    // Check after feature closure, independent of stack order.
                    continue;
                }
                let (_, edge) = self
                    .edges
                    .get(child)
                    .context("unknown feature dependency")?;
                result
                    .entry(child.to_owned())
                    .or_insert_with(|| edge.clone())
                    .features
                    .insert(feature.into());
            } else {
                let list = self
                    .features
                    .get(item)
                    .context("unknown or implicit feature")?;
                stack.extend(list.iter().map(String::as_str));
            }
        }
        Self::forward_weak(seen, result)
    }

    fn forward_weak(
        seen: BTreeSet<&str>,
        mut result: BTreeMap<String, Edge>,
    ) -> Result<BTreeMap<String, Edge>> {
        // Only accept weak requests when another edge already selected the
        // crate. Cargo can retain dormant dependencies in the lock even when
        // its compilation graph omits them.
        for (child, feature) in seen.into_iter().filter_map(|item| item.split_once("?/")) {
            result
                .get_mut(child)
                .context("inactive weak forwarding requires Cargo")?
                .features
                .insert(feature.into());
        }
        Ok(result)
    }
}

#[derive(Clone, Debug)]
struct Node {
    version: String,
    sum: String,
    deps: BTreeMap<String, Edge>,
    metadata: Metadata,
    enabled: Names,
}
fn releases(body: &str, name: &str) -> Result<Vec<Version>> {
    let mut versions = Vec::new();
    for line in body.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["name"] != name || row["yanked"] != false {
            continue;
        }
        let v = Version::parse(row["vers"].as_str().context("invalid sparse version")?)?;
        if v.pre.is_empty() && v.build.is_empty() {
            versions.push(v);
        }
    }
    versions.sort_unstable_by(|a, b| b.cmp(a));
    Ok(versions)
}
fn select(body: &str, name: &str, version: &str) -> Result<Node> {
    let mut found = None;
    for line in body.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["vers"] != version {
            continue;
        }
        ensure!(
            found.is_none() && row["name"] == name,
            "ambiguous sparse identity"
        );
        ensure!(row["yanked"] == false, "yanked or incomplete sparse record");
        ensure!(
            row.get("v").is_none_or(|v| v == 1 || v == 2),
            "unsupported sparse schema"
        );
        let metadata = Metadata::parse(&row)?;
        let sum = row["cksum"].as_str().context("missing checksum")?;
        ensure!(checksum(sum), "invalid sparse checksum");
        found = Some(Node {
            version: version.into(),
            sum: sum.into(),
            deps: BTreeMap::new(),
            metadata,
            enabled: Names::new(),
        });
    }
    found.context("exact crate version not found")
}

fn fetch(name: &str) -> Result<String> {
    ensure!(
        std::env::var_os("ZED_CRATE_OFFLINE").is_none(),
        "native sparse resolution needs index access"
    );
    let path = sparse_path(name)?;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(format!("https://index.crates.io/{path}"))
        .send()?;
    ensure!(
        response.status().as_u16() == 200,
        "sparse index returned {}",
        response.status()
    );
    let mut body = String::new();
    response.take(LIMIT + 1).read_to_string(&mut body)?;
    ensure!(body.len() as u64 <= LIMIT, "sparse response too large");
    Ok(body)
}

type Id = (String, Version);
type Pins = BTreeMap<Id, String>;
type Graph = BTreeMap<Id, Node>;

fn compatible(a: &Version, b: &Version) -> bool {
    a.major == b.major
        && (a.major != 0 || (a.minor == b.minor && (a.minor != 0 || a.patch == b.patch)))
}

#[derive(Default)]
struct Search {
    index: BTreeMap<String, (String, Vec<Version>)>,
    choices: Vec<(usize, usize)>,
    cursor: usize,
    conflict: bool,
    /// The choices that are not the newest version, for the person to see.
    older: Vec<String>,
}
impl Search {
    fn retry(&mut self) -> bool {
        while let Some((offset, count)) = self.choices.pop() {
            if offset + 1 < count {
                self.choices.push((offset + 1, count));
                self.cursor = 0;
                self.conflict = false;
                self.older.clear();
                return true;
            }
        }
        false
    }
}
struct Resolver<'a, F> {
    root: &'a str,
    locked: Pins,
    active: BTreeSet<Id>,
    graph: Graph,
    fetch: F,
    search: Search,
}
impl<F: Fn(&str) -> Result<String>> Resolver<'_, F> {
    fn visit(&mut self, name: &str, req: &VersionReq, depth: usize) -> Result<()> {
        let edge = Edge {
            requirement: req.clone(),
            defaults: true,
            features: Names::new(),
        };
        self.visit_edge(name, &edge, depth)
    }

    fn visit_edge(&mut self, name: &str, edge: &Edge, depth: usize) -> Result<()> {
        let saved = self.graph.clone();
        self.search.choices.clear();
        self.search.cursor = 0;
        self.search.conflict = false;
        self.search.older.clear();
        for attempt in 0..64 {
            match self.activate(name, edge, depth) {
                Ok(()) => {
                    for choice in &self.search.older {
                        eprintln!("note: {choice}, because newer versions conflict");
                    }
                    return Ok(());
                }
                Err(error) => {
                    self.active.clear();
                    self.graph.clone_from(&saved);
                    if !self.search.conflict || attempt == 63 || !self.search.retry() {
                        return Err(error);
                    }
                }
            }
        }
        anyhow::bail!("resolution attempt limit")
    }
    fn choose_id(&mut self, name: &str, req: &VersionReq) -> Result<Id> {
        let known: BTreeSet<_> = self
            .graph
            .keys()
            .chain(self.locked.keys())
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .collect();
        if let Some(v) = known.iter().rev().find(|v| req.matches(v)) {
            return Ok((name.into(), v.clone()));
        }
        let search = &mut self.search;
        let versions = &search.index.get(name).context("missing index")?.1;
        let candidates: Vec<_> = versions
            .iter()
            .filter(|v| req.matches(v) && !known.iter().any(|p| compatible(p, v)))
            .collect();
        if candidates.is_empty() {
            search.conflict = true;
            anyhow::bail!("incompatible Rust requirements for {name}");
        }
        if search.cursor == search.choices.len() {
            search.choices.push((0, candidates.len()));
        }
        let (offset, _) = search.choices[search.cursor];
        search.cursor += 1;
        if offset > 0 {
            search.older.push(format!(
                "using {name} {} instead of {}",
                candidates[offset], candidates[0]
            ));
        }
        Ok((name.into(), (*candidates[offset]).clone()))
    }
    fn activate(&mut self, name: &str, edge: &Edge, depth: usize) -> Result<()> {
        ensure!(name != self.root && depth < 32, "cycle or excessive depth");
        if !self.search.index.contains_key(name) {
            ensure!(self.search.index.len() < 128, "too many native crates");
            let body = (self.fetch)(name)?;
            ensure!(
                self.search
                    .index
                    .values()
                    .map(|(s, _)| s.len())
                    .sum::<usize>()
                    + body.len()
                    <= 32 << 20,
                "sparse index budget exceeded"
            );
            let versions = releases(&body, name)?;
            self.search.index.insert(name.into(), (body, versions));
        }
        let id = self.choose_id(name, &edge.requirement)?;
        ensure!(!self.active.contains(&id), "cycle or excessive depth");
        let fresh = !self.graph.contains_key(&id);
        if fresh {
            ensure!(self.graph.len() < 128, "too many native crates");
            let body = &self.search.index.get(name).context("missing index")?.0;
            let node = select(body, name, &id.1.to_string())?;
            if let Some(sum) = self.locked.get(&id) {
                ensure!(sum == &node.sum, "dependency checksum drift");
            }
            self.graph.insert(id.clone(), node);
        }
        let node = self.graph.get_mut(&id).context("missing crate")?;
        let before = node.enabled.len();
        for f in &edge.features {
            ensure!(!f.contains(['/', ':']), "invalid dependency feature");
            node.enabled.insert(f.clone());
        }
        if edge.defaults && node.metadata.features.contains_key("default") {
            node.enabled.insert("default".into());
        }
        if !fresh && before == node.enabled.len() {
            return Ok(());
        }
        let expanded = node.metadata.expand(&node.enabled)?;
        let old = std::mem::replace(&mut node.deps, expanded.clone());
        self.active.insert(id.clone());
        for (child, next) in expanded {
            if old.get(&child) != Some(&next) {
                self.activate(&child, &next, depth + 1)?;
            }
        }
        self.active.remove(&id);
        Ok(())
    }
}

fn render(
    root: &str,
    version: &str,
    format: i64,
    direct: &direct::Direct,
    pins: &Graph,
) -> Result<String> {
    let resolve = |name: &str, req: &VersionReq| -> Result<Id> {
        let mut hits = pins.keys().filter(|(n, v)| n == name && req.matches(v));
        let found = hits.next().context("missing locked edge")?;
        ensure!(hits.next().is_none(), "ambiguous locked edge");
        Ok(found.clone())
    };
    let label = |id: &Id| {
        if pins.keys().filter(|(n, _)| n == &id.0).count() > 1 {
            format!("{} {}", id.0, id.1)
        } else {
            id.0.clone()
        }
    };
    let mut links = BTreeMap::new();
    for (id, node) in pins {
        let children = node
            .deps
            .iter()
            .map(|(n, e)| resolve(n, &e.requirement))
            .collect::<Result<Vec<_>>>()?;
        links.insert(id.clone(), children);
    }
    // Feature activation can connect previously completed branches.
    let mut complete = BTreeSet::new();
    for _ in 0..32 {
        let layer: Vec<_> = links
            .iter()
            .filter(|(_, children)| children.iter().all(|k| complete.contains(k)))
            .map(|(id, _)| id.clone())
            .collect();
        complete.extend(layer);
        if complete.len() == pins.len() {
            break;
        }
    }
    ensure!(complete.len() == pins.len(), "cycle or excessive depth");
    let mut entries = BTreeMap::new();
    let mut local = format!("[[package]]\nname = \"{root}\"\nversion = \"{version}\"\n");
    if !direct.is_empty() {
        let names = direct
            .iter()
            .map(|(name, edge)| resolve(name, &edge.requirement).map(|id| label(&id)))
            .collect::<Result<Vec<_>>>()?;
        local.push_str(&format!(
            "dependencies = {}\n",
            serde_json::to_string(&names)?
        ));
    }
    entries.insert((root.to_owned(), Version::parse(version)?), local);
    for (id, node) in pins {
        let name = &id.0;
        let mut entry = format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{}\"\nsource = \"{SOURCE}\"\nchecksum = \"{}\"\n",
            node.version, node.sum
        );
        if !node.deps.is_empty() {
            let deps = links[id].iter().map(label).collect::<Vec<_>>();
            entry.push_str(&format!(
                "dependencies = {}\n",
                serde_json::to_string(&deps)?
            ));
        }
        entries.insert(id.clone(), entry);
    }
    Ok(format!(
        "version = {format}\n\n{}",
        entries.into_values().collect::<Vec<_>>().join("\n")
    ))
}

pub(super) fn add(dir: &Path, raw: &str, name: &str, version: &str) -> Result<()> {
    sparse_path(name)?;
    let mut doc = raw.parse::<toml::Table>()?;
    ensure!(
        doc.keys().all(|s| matches!(
            s.as_str(),
            "package" | "dependencies" | "lib" | "bin" | "profile" | "lints" | "target"
        )),
        "unsupported Cargo project layout"
    );
    let package = doc
        .get("package")
        .and_then(|v| v.as_table())
        .context("standalone package required")?;
    ensure!(!package.contains_key("workspace"), "unsupported workspace");
    let root = package
        .get("name")
        .and_then(|v| v.as_str())
        .context("missing package name")?
        .to_owned();
    sparse_path(&root)?;
    ensure!(root != name, "self dependency");
    let root_version = semver::Version::parse(
        package
            .get("version")
            .and_then(|v| v.as_str())
            .context("missing package version")?,
    )?
    .to_string();
    let mut deps = direct::collect(&doc)?;
    ensure!(!deps.contains_key(name), "dependency already declared");
    ensure!(deps.len() < 128, "too many native crates");
    let mut resolver = Resolver {
        root: &root,
        locked: Pins::new(),
        active: Default::default(),
        graph: Graph::new(),
        search: Search::default(),
        fetch,
    };
    let lock = dir.join("Cargo.lock");
    let mut format = 4;
    if let Some(bytes) = read(&lock)? {
        let old = std::str::from_utf8(&bytes)?.parse::<toml::Table>()?;
        format = old
            .get("version")
            .and_then(|v| v.as_integer())
            .context("missing lock version")?;
        ensure!(matches!(format, 3 | 4), "unsupported lock");
        for p in old
            .get("package")
            .and_then(|v| v.as_array())
            .context("missing locked packages")?
        {
            let id = p
                .get("name")
                .and_then(|s| s.as_str())
                .context("invalid locked name")?;
            if id == root {
                continue;
            }
            sparse_path(id)?;
            let v = p
                .get("version")
                .and_then(|s| s.as_str())
                .context("invalid locked version")?;
            let parsed = Version::parse(v)?;
            ensure!(
                parsed.pre.is_empty() && parsed.build.is_empty(),
                "unsupported locked version"
            );
            let sum = p
                .get("checksum")
                .and_then(|s| s.as_str())
                .context("missing checksum")?;
            ensure!(checksum(sum), "dependency pin drift");
            ensure!(
                resolver.locked.len() < 128
                    && !resolver
                        .locked
                        .keys()
                        .any(|(n, other)| n == id && compatible(other, &parsed)),
                "duplicate compatible lock entries"
            );
            resolver.locked.insert((id.into(), parsed), sum.into());
        }
        for (id, edge) in &deps {
            ensure!(
                resolver
                    .locked
                    .keys()
                    .any(|(name, v)| name == id && edge.requirement.matches(v)),
                "dependency pin drift"
            );
            resolver.visit_edge(id, edge, 0)?;
        }
        ensure!(
            old == render(&root, &root_version, format, &deps, &resolver.graph)?
                .parse::<toml::Table>()?,
            "unsupported or stale lock"
        );
    }
    ensure!(
        deps.is_empty() || !resolver.graph.is_empty(),
        "requires exact locked dependencies"
    );
    doc.entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .context("invalid dependencies")?
        .insert(name.to_owned(), toml::Value::String(format!("={version}")));
    let requirement = VersionReq::parse(&format!("={version}"))?;
    resolver.visit(name, &requirement, 0)?;
    deps.insert(
        name.to_owned(),
        Edge {
            requirement,
            defaults: true,
            features: Names::new(),
        },
    );
    let generated = render(&root, &root_version, format, &deps, &resolver.graph)?;
    let mut edited = raw.to_owned();
    if let Some(index) = raw.lines().position(|l| l.trim() == "[dependencies]") {
        let offset = raw
            .split_inclusive('\n')
            .take(index + 1)
            .map(str::len)
            .sum();
        edited.insert_str(offset, &format!("\n{name} = \"={version}\"\n"));
    } else {
        edited.push_str(&format!("\n[dependencies]\n{name} = \"={version}\"\n"));
    }
    ensure!(
        edited.parse::<toml::Table>()? == doc,
        "unsupported manifest edit"
    );
    fs::write(dir.join("Cargo.toml"), edited)?;
    fs::write(lock, generated)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    mod targets;
    use super::*;
    use serde_json::json;
    #[test]
    fn feature_union() -> Result<()> {
        let index = |name: &str| -> Result<String> {
            let edge = |child: &str, optional: bool| json!({"name":child,"kind":"normal","optional":optional,"default_features":false,"features":[],"req":"1"});
            let (features, deps) = match name {
                "left" => (
                    json!({"default":["shared/left"]}),
                    vec![edge("shared", false)],
                ),
                "right" => (
                    json!({"default":["shared/right"]}),
                    vec![edge("shared", false)],
                ),
                "shared" => (
                    json!({"left":[],"right":["extra"],"extra":["dep:leaf"],"default":["missing"]}),
                    vec![edge("leaf", true)],
                ),
                "leaf" => (json!({}), vec![]),
                _ => anyhow::bail!("unexpected crate"),
            };
            Ok(json!({"name":name,"vers":"1.0.0","features":features,"deps":deps,"cksum":"b".repeat(64),"yanked":false}).to_string())
        };
        for order in [["left", "right"], ["right", "left"]] {
            let mut resolver = Resolver {
                root: "app",
                graph: Graph::new(),
                search: Search::default(),
                locked: Pins::new(),
                active: Default::default(),
                fetch: index,
            };
            let req = VersionReq::parse("1")?;
            resolver.visit(order[0], &req, 0)?;
            assert_eq!(
                resolver.graph.keys().any(|(n, _)| n == "leaf"),
                order[0] == "right"
            );
            resolver.visit(order[1], &req, 0)?;
            let shared = &resolver.graph[&("shared".into(), Version::new(1, 0, 0))];
            assert_eq!(shared.enabled, Names::from(["left".into(), "right".into()]));
            assert!(shared.deps.contains_key("leaf") && resolver.graph.len() == 4);
            assert!(resolver.visit("shared", &req, 0).is_err());
        }
        Ok(())
    }
    #[test]
    fn shared_graph() -> Result<()> {
        let index = |name: &str| -> Result<String> {
            let mut deps = vec![];
            if name != "shared" {
                let child = if name == "looped" { name } else { "shared" };
                deps.push(json!({"kind":"normal","optional":false,"name":child,"req":"^1","features":[],"default_features":true}));
            }
            Ok(["1.0.0","1.2.0","1.1.0","1.4.0","2.0.0","1.5.0-alpha"].map(|v|json!({"name":name,"vers":v,"yanked":v=="1.4.0","cksum":"a".repeat(64),"features":{},"deps":deps}).to_string()).join("\n"))
        };
        let mut r = Resolver {
            root: "demo",
            graph: Graph::new(),
            search: Search::default(),
            locked: Pins::new(),
            active: Default::default(),
            fetch: index,
        };
        let req = VersionReq::parse("^1")?;
        for id in ["left", "right"] {
            r.visit(id, &req, 0)?;
        }
        assert_eq!(r.graph.len(), 3);
        assert_eq!(
            r.graph[&("shared".into(), Version::new(1, 2, 0))].version,
            "1.2.0"
        );
        r.visit("shared", &VersionReq::parse("^2")?, 0)?;
        assert_eq!(r.graph.len(), 4);
        assert!(r.visit("looped", &req, 0).is_err());
        r.graph.clear();
        r.locked
            .insert(("shared".into(), Version::new(1, 0, 0)), "a".repeat(64));
        r.visit("left", &req, 0)?;
        assert_eq!(
            r.graph[&("shared".into(), Version::new(1, 0, 0))].version,
            "1.0.0"
        );
        r.graph.clear();
        r.locked
            .insert(("shared".into(), Version::new(1, 0, 0)), "b".repeat(64));
        assert!(r.visit("left", &req, 0).is_err());
        Ok(())
    }
    #[test]
    fn backtrack_shared_version() -> Result<()> {
        let index = |name: &str| -> Result<String> {
            let dep = |child: &str, req: &str| json!({"kind":"normal","optional":false,"name":child,"req":req,"features":[],"default_features":true});
            let row = |v: &str, deps: Vec<Value>| {
                json!({"name":name,"vers":v,"deps":deps,"cksum":"c".repeat(64),"features":{},"yanked":false}).to_string()
            };
            Ok(match name {
                "outer" => row("1.0.0", vec![dep("left", "1"), dep("right", "1")]),
                "left" => row("1.0.0", vec![dep("shared", "^1")]),
                "right" => row("1.0.0", vec![dep("shared", "=1.0.0")]),
                "shared" => {
                    [row("1.0.0", vec![]), row("1.1.0", vec![dep("extra", "1")])].join("\n")
                }
                "extra" => row("1.0.0", vec![]),
                _ => anyhow::bail!("unexpected package"),
            })
        };
        let mut r = Resolver {
            root: "demo",
            locked: Pins::new(),
            active: Default::default(),
            graph: Graph::new(),
            search: Search::default(),
            fetch: index,
        };
        r.visit("outer", &VersionReq::parse("1")?, 0)?;
        assert_eq!(r.graph.len(), 4);
        assert!(
            r.graph
                .contains_key(&("shared".into(), Version::new(1, 0, 0)))
        );
        assert!(!r.graph.keys().any(|(n, _)| n == "extra"));
        assert_eq!(r.search.older, ["using shared 1.0.0 instead of 1.1.0"]);
        assert!(r.visit("shared", &VersionReq::parse("=1.1.0")?, 0).is_err());
        assert_eq!(r.graph.len(), 4);
        Ok(())
    }
    #[test]
    fn path_layout() -> Result<()> {
        for (name, expected) in [
            ("a", "1/a"),
            ("ab", "2/ab"),
            ("abc", "3/a/abc"),
            ("itoa", "it/oa/itoa"),
        ] {
            assert_eq!(sparse_path(name)?, expected);
        }
        for name in ["", "../itoa", "_a", "A", "a/b", "🍏"] {
            assert!(sparse_path(name).is_err());
        }
        Ok(())
    }
    #[test]
    fn exact_record() -> Result<()> {
        let sum = "a".repeat(64);
        let row = json!({"name":"itoa","vers":"1.0.18","yanked":false,"cksum":sum,"features":{},"deps":[{"kind":"dev"},{"kind":"normal","optional":true,"name":"opt","default_features":true,"features":[],"req":"^1"}]});
        let run = |s: &str| select(s, "itoa", "1.0.18");
        assert_eq!(run(&row.to_string())?.sum, sum);
        assert!(run(&format!("{row}\n{row}")).is_err());
        for (key, value) in [
            ("v", json!(3)),
            ("name", json!("other")),
            ("vers", json!("1.0.17")),
            ("yanked", json!(true)),
            ("cksum", json!("bad")),
            ("features2", json!({"default":[42]})),
            ("deps", json!([{"kind":"build","optional":false}])),
        ] {
            let mut invalid = row.clone();
            invalid[key] = value;
            assert!(run(&invalid.to_string()).is_err(), "{key}");
        }
        Ok(())
    }
}
