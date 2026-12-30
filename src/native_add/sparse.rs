//! Opt-in exact crates.io resolution for standalone projects with one stable version per crate.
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
#[derive(Debug)]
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
                    !child.ends_with('?') && !feature.is_empty() && !feature.contains(['/', ':']),
                    "unsupported feature forwarding"
                );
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
        Ok(result)
    }
}

#[derive(Debug)]
struct Node {
    version: String,
    sum: String,
    deps: BTreeMap<String, Edge>,
    metadata: Metadata,
    enabled: Names,
}
fn choose(body: &str, name: &str, req: &VersionReq) -> Result<String> {
    let mut best = None;
    for line in body.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["name"] != name || row["yanked"] != false {
            continue;
        }
        let v = Version::parse(row["vers"].as_str().context("invalid sparse version")?)?;
        if v.pre.is_empty()
            && v.build.is_empty()
            && req.matches(&v)
            && best.as_ref().is_none_or(|b| &v > b)
        {
            best = Some(v);
        }
    }
    Ok(best.context("no compatible stable crate")?.to_string())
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

type Pins = BTreeMap<String, (String, String)>;
type Graph = BTreeMap<String, Node>;
struct Resolver<'a, F> {
    root: &'a str,
    locked: Pins,
    active: std::collections::BTreeSet<String>,
    graph: Graph,
    fetch: F,
}
impl<F: Fn(&str) -> Result<String>> Resolver<'_, F> {
    fn visit(&mut self, name: &str, req: &VersionReq, depth: usize) -> Result<()> {
        self.activate(
            name,
            &Edge {
                requirement: req.clone(),
                defaults: true,
                features: Names::new(),
            },
            depth,
        )
    }
    fn activate(&mut self, name: &str, edge: &Edge, depth: usize) -> Result<()> {
        let req = &edge.requirement;
        ensure!(
            name != self.root && depth < 32 && !self.active.contains(name),
            "cycle or excessive depth"
        );
        let fresh = !self.graph.contains_key(name);
        if fresh {
            ensure!(self.graph.len() < 128, "too many native crates");
            let body = (self.fetch)(name)?;
            let version = if let Some((version, _)) = self.locked.get(name) {
                version.clone()
            } else {
                choose(&body, name, req)?
            };
            let v = Version::parse(&version)?;
            ensure!(
                v.pre.is_empty() && v.build.is_empty() && req.matches(&v),
                "incompatible Rust requirements for {name}"
            );
            let node = select(&body, name, &version)?;
            drop(body);
            if let Some((_, sum)) = self.locked.get(name) {
                ensure!(sum == &node.sum, "dependency checksum drift");
            }
            self.graph.insert(name.to_owned(), node);
        }
        let node = self.graph.get_mut(name).context("missing crate")?;
        ensure!(
            req.matches(&Version::parse(&node.version)?),
            "incompatible Rust requirements for {name}"
        );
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
        self.active.insert(name.into());
        for (child, next) in expanded {
            if old.get(&child) != Some(&next) {
                self.activate(&child, &next, depth + 1)?;
            }
        }
        self.active.remove(name);
        Ok(())
    }
}

fn render(
    root: &str,
    version: &str,
    format: i64,
    direct: &toml::Table,
    pins: &Graph,
) -> Result<String> {
    // Late feature activation may connect two previously completed branches.
    let mut complete = Names::new();
    for _ in 0..32 {
        let layer: Vec<_> = pins
            .iter()
            .filter(|(_, n)| n.deps.keys().all(|k| complete.contains(k)))
            .map(|(k, _)| k.clone())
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
        local.push_str(&format!(
            "dependencies = {}\n",
            serde_json::to_string(
                &direct
                    .keys()
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
            )?
        ));
    }
    entries.insert(root, local);
    for (name, node) in pins {
        let mut entry = format!(
            "[[package]]\nname = \"{name}\"\nversion = \"{}\"\nsource = \"{SOURCE}\"\nchecksum = \"{}\"\n",
            node.version, node.sum
        );
        if !node.deps.is_empty() {
            entry.push_str(&format!(
                "dependencies = {}\n",
                serde_json::to_string(&node.deps.keys().collect::<Vec<_>>())?
            ));
        }
        entries.insert(name.as_str(), entry);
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
            "package" | "dependencies" | "lib" | "bin" | "profile" | "lints"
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
    let deps = doc
        .entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .context("invalid dependencies")?;
    ensure!(!deps.contains_key(name), "dependency already declared");
    ensure!(deps.len() < 128, "too many native crates");
    let mut resolver = Resolver {
        root: &root,
        locked: Pins::new(),
        active: Default::default(),
        graph: Graph::new(),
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
            semver::Version::parse(v)?;
            let sum = p
                .get("checksum")
                .and_then(|s| s.as_str())
                .context("missing checksum")?;
            ensure!(checksum(sum), "dependency pin drift");
            resolver
                .locked
                .insert(id.to_owned(), (v.to_owned(), sum.to_owned()));
        }
        for (id, value) in deps.iter() {
            sparse_path(id)?;
            let pin = value
                .as_str()
                .and_then(|s| s.strip_prefix('='))
                .context("requires exact locked dependencies")?;
            ensure!(
                resolver.locked.get(id).is_some_and(|(v, _)| v == pin),
                "dependency pin drift"
            );
            resolver.visit(id, &VersionReq::parse(&format!("={pin}"))?, 0)?;
        }
        ensure!(
            old == render(&root, &root_version, format, deps, &resolver.graph)?
                .parse::<toml::Table>()?,
            "unsupported or stale lock"
        );
    }
    ensure!(
        deps.is_empty() || !resolver.graph.is_empty(),
        "requires exact locked dependencies"
    );
    deps.insert(name.to_owned(), toml::Value::String(format!("={version}")));
    resolver.visit(name, &VersionReq::parse(&format!("={version}"))?, 0)?;
    let generated = render(&root, &root_version, format, deps, &resolver.graph)?;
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
                locked: Pins::new(),
                active: Default::default(),
                fetch: index,
            };
            let req = VersionReq::parse("1")?;
            resolver.visit(order[0], &req, 0)?;
            assert_eq!(resolver.graph.contains_key("leaf"), order[0] == "right");
            resolver.visit(order[1], &req, 0)?;
            let shared = &resolver.graph["shared"];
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
            locked: Pins::new(),
            active: Default::default(),
            fetch: index,
        };
        let req = VersionReq::parse("^1")?;
        for id in ["left", "right"] {
            r.visit(id, &req, 0)?;
        }
        assert_eq!(r.graph.len(), 3);
        assert_eq!(r.graph["shared"].version, "1.2.0");
        assert!(r.visit("shared", &VersionReq::parse("^2")?, 0).is_err());
        assert!(r.visit("looped", &req, 0).is_err());
        r.graph.clear();
        r.locked
            .insert("shared".into(), ("1.0.0".into(), "a".repeat(64)));
        r.visit("left", &req, 0)?;
        assert_eq!(r.graph["shared"].version, "1.0.0");
        r.graph.clear();
        r.locked.get_mut("shared").unwrap().1 = "b".repeat(64);
        assert!(r.visit("left", &req, 0).is_err());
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
