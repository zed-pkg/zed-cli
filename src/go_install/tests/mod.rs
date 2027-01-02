//! The rules without files or a network. `tests/zed_go_cli.rs` runs the whole
//! program.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use super::manifest::{is_module_path, parse_manifest};
use super::selection::{MainModules, select_versions};
use super::version::Pin;

fn requirements(pairs: &[(&str, &str)]) -> Result<BTreeMap<String, Pin>> {
    pairs
        .iter()
        .map(|(path, pin)| Ok(((*path).to_owned(), Pin::parse(pin)?)))
        .collect()
}

fn message<T>(result: Result<T>) -> String {
    result
        .err()
        .map(|error| format!("{error:#}"))
        .unwrap_or_default()
}

#[test]
fn versions_sort_by_number_and_time() -> Result<()> {
    let sorted = [
        "v0.0.0-20240229010203-abcdef012345",
        "v0.0.0-20240229010204-000000000000",
        "v0.0.0",
        "v0.2.9",
        "v0.2.10-0.20240301000000-012345abcdef",
        "v0.2.10",
        "v1.9.0",
        "v1.10.0",
    ];
    let mut pins = sorted
        .iter()
        .rev()
        .map(|pin| Pin::parse(pin))
        .collect::<Result<Vec<_>>>()?;
    pins.sort();
    let text = pins.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(text, sorted);
    Ok(())
}

#[test]
fn other_versions_are_refused() {
    for pin in [
        "1.2.3",
        "v1.2",
        "v1.2.3.4",
        "v01.2.3",
        "v1.2.3-rc.1",
        "v1.2.3+incompatible",
        "v0.0.0-20240230010203-abcdef012345",
        "v0.0.0-20230229010203-abcdef012345",
        "v0.0.0-20241301010203-abcdef012345",
        "v0.0.0-20240229240203-abcdef012345",
        "v0.0.0-20240229010203-ABCDEF012345",
        "v0.0.0-20240229010203-abcdef01234",
        "v0.0.0-20240229010203-abcdef012345a",
        "v0.1.0-20240229010203-abcdef012345",
        "v0.0.0-0.20240229010203-abcdef012345",
        "v0.0.0-00000229010203-abcdef012345",
        "v1.0.0000000000000000000000000000000000000000000000000000000000000",
    ] {
        assert!(Pin::parse(pin).is_err(), "{pin}");
    }
}

#[test]
fn module_paths_have_a_host_and_a_name() {
    for path in ["example.com/a", "github.com/Azure/go_x-1.v2/v3", "a-b.c/_d"] {
        assert!(is_module_path(path), "{path}");
    }
    for path in [
        "example.com",
        "example/a",
        "Example.com/a",
        "example.com/",
        "example.com/a//b",
        "example.com/../b",
        "example.com/-a",
        "example.com/a b",
        ".com/a",
        "",
    ] {
        assert!(!is_module_path(path), "{path}");
    }
}

#[test]
fn manifests_are_read_strictly() -> Result<()> {
    let manifest = parse_manifest(
        b"module example.com/app // the app\n\ngo 1.21.3\nrequire example.com/a v1.2.3 // indirect\n\
          require (\n\texample.com/b/v2 v2.0.0\n)\n",
    )?;
    assert_eq!(manifest.name, "example.com/app");
    assert_eq!(manifest.go.text, "1.21.3");
    assert_eq!(
        manifest.requirements,
        requirements(&[("example.com/a", "v1.2.3"), ("example.com/b/v2", "v2.0.0")])?
    );

    let head = "module example.com/app\ngo 1.21\n";
    for (rest, expected) in [
        ("module example.com/b\n", "bad module"),
        ("go 1.22\n", "bad go directive"),
        ("replace a => b\n", "unsupported go.mod directive"),
        ("toolchain go1.21\n", "unsupported go.mod directive"),
        ("require example.com/a\n", "bad require"),
        ("require nodots/a v1.0.0\n", "bad require"),
        ("require example.com/a v2.0.0\n", "major suffix mismatch"),
        ("require example.com/a/v2 v1.0.0\n", "major suffix mismatch"),
        ("require example.com/a/v1 v1.0.0\n", "major suffix mismatch"),
        (
            "require example.com/a v1.0.0\nrequire example.com/a v1.0.1\n",
            "invalid pin",
        ),
        ("require example.com/app v1.0.0\n", "invalid go.mod"),
        ("require (\n", "invalid go.mod"),
    ] {
        let error = message(parse_manifest(format!("{head}{rest}").as_bytes()));
        assert!(error.contains(expected), "{rest}: {error}");
    }
    assert!(parse_manifest(b"module example.com/app\n").is_err());
    Ok(())
}

/// Numeric order, a cycle, and a requirement that only a version which is not
/// selected in the end introduces.
#[test]
fn every_version_is_loaded_once_and_the_highest_wins() -> Result<()> {
    let graph = [
        (("a", "v1.9.0"), vec![("c", "v1.0.0")]),
        (("a", "v1.10.0"), vec![]),
        (("b", "v1.0.0"), vec![("a", "v1.10.0")]),
        (("c", "v1.0.0"), vec![("b", "v1.0.0")]),
    ]
    .into_iter()
    .map(|((path, pin), edges)| Ok(((path.to_owned(), Pin::parse(pin)?), requirements(&edges)?)))
    .collect::<Result<BTreeMap<_, _>>>()?;
    let members = BTreeSet::new();
    let main = MainModules {
        name: "root",
        members: &members,
        excluded: &BTreeSet::new(),
    };
    let start = requirements(&[("a", "v1.9.0"), ("b", "v1.0.0")])?
        .into_iter()
        .collect();
    let mut loaded = Vec::new();
    let selected = select_versions(&main, &start, |path, pin| {
        let version = (path.to_owned(), pin.clone());
        loaded.push(version.clone());
        graph
            .get(&version)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("unknown version"))
    })?;
    assert_eq!(
        selected,
        requirements(&[("a", "v1.10.0"), ("b", "v1.0.0"), ("c", "v1.0.0")])?
    );
    loaded.sort();
    assert!(loaded.iter().eq(graph.keys()), "{loaded:?}");
    Ok(())
}

#[test]
fn a_graph_has_limits_and_does_not_lead_back() -> Result<()> {
    let members = BTreeSet::from(["tools".to_owned()]);
    let main = MainModules {
        name: "root",
        members: &members,
        excluded: &BTreeSet::new(),
    };
    let start = BTreeSet::from([("0".to_owned(), Pin::parse("v1.0.0")?)]);
    let endless = select_versions(&main, &start, |path, pin| {
        Ok(BTreeMap::from([(
            (path.parse::<u32>()? + 1).to_string(),
            pin.clone(),
        )]))
    });
    assert!(message(endless).contains("too many modules"));
    for name in ["root", "tools"] {
        let back = select_versions(&main, &start, |_, pin| {
            Ok(BTreeMap::from([(name.to_owned(), pin.clone())]))
        });
        assert!(message(back).contains("main module"), "{name}");
    }
    Ok(())
}

#[test]
fn exclusions_require_a_standalone_main_module() -> Result<()> {
    use super::manifest::parse_main_manifest;
    let head = "module acme.test/main\ngo 1.21\nrequire acme.test/lib v1.0.0\n";
    let one = "exclude acme.test/lib v1.1.0\n";
    let block = "exclude (\nacme.test/lib v1.1.0\n)\n";
    let raw = format!("{head}{one}");
    assert!(parse_manifest(raw.as_bytes()).is_err());
    assert_eq!(
        parse_main_manifest(raw.as_bytes())?.1,
        parse_main_manifest(format!("{head}{block}").as_bytes())?.1
    );
    for extra in [
        "exclude acme.test/lib v1.0.0",
        "exclude acme.test/lib v2.0.0",
        "exclude (",
        "exclude acme.test/lib latest",
        "exclude acme.test/lib v1.1.0",
    ] {
        assert!(
            parse_main_manifest(format!("{raw}{extra}").as_bytes()).is_err(),
            "{extra}"
        );
    }
    assert!(parse_main_manifest(raw.replace("1.21", "1.15").as_bytes()).is_err());
    Ok(())
}
