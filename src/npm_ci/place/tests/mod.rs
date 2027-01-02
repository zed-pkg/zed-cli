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
            json!({"dependencies": {"a": "1"}, "overrides": {"a":"file:../a"}}),
            Vec::new()
        )
        .is_err()
    );
}

#[test]
fn workspace_commands_survive_lock_replay() {
    let scoped = json!({"name":"@scope/tool", "version":"1.0.0", "bin":"./cli.js"});
    let named = json!({"name":"demo", "bin":{"run-demo":"./run.js", "unusable":"../outside"}});
    assert_eq!(
        folder_entry("packages/tool", &scoped)["bin"],
        json!({"tool":"cli.js"})
    );
    assert_eq!(
        folder_entry("packages/demo", &named)["bin"],
        json!({"run-demo":"run.js"})
    );
    assert!(folder_entry("", &json!({})).get("bin").is_none());
}

#[test]
fn root_overrides_apply_before_placement_and_leave_declared_specs_in_the_lock() {
    let packages = solve(
        json!({
            "dependencies":{"a":"1","b":"1"},
            "overrides":{"@scope/shared":{".":"^2.0.0"}}
        }),
        vec![
            ("a", "1.0.0", json!({"dependencies":{"@scope/shared":"1"}})),
            (
                "b",
                "1.0.0",
                json!({"optionalDependencies":{"@scope/shared":"3"}}),
            ),
            ("@scope/shared", "1.0.0", json!({})),
            ("@scope/shared", "2.2.0", json!({})),
            ("@scope/shared", "3.0.0", json!({})),
        ],
    )
    .unwrap();
    assert_eq!(packages["node_modules/@scope/shared"]["version"], "2.2.0");
    assert_eq!(
        packages["node_modules/a"]["dependencies"]["@scope/shared"],
        "1"
    );
    assert_eq!(
        packages["node_modules/b"]["optionalDependencies"]["@scope/shared"],
        "3"
    );
    assert_eq!(packages.as_object().unwrap().len(), 4);
}

#[test]
fn override_references_and_peer_checks_agree_on_frozen_replay() {
    use super::super::{Plan, Platform};
    let project = Project {
        root: json!({
            "dependencies":{"a":"1","b":"^2.0.0"},
            "overrides":{"b":"$b"}
        }),
        members: BTreeMap::new(),
    };
    let registry = Fake(vec![
        ("a", "1.0.0", json!({"peerDependencies":{"b":"1"}})),
        ("b", "1.0.0", json!({})),
        ("b", "2.1.0", json!({})),
    ]);
    let locked = lock(&project, None, &registry).unwrap();
    let platform = Platform::current();
    Plan::from_lock(&project, &locked, &platform).unwrap();
    assert_eq!(locked["packages"]["node_modules/b"]["version"], "2.1.0");
    let changed = Project {
        root: json!({"dependencies":{"a":"1","b":"^2.0.0"},"overrides":{"b":"2.1.0"}}),
        members: BTreeMap::new(),
    };
    assert!(
        Plan::from_lock(&changed, &locked, &platform)
            .unwrap_err()
            .to_string()
            .contains("EOVERRIDE")
    );
}

#[test]
fn overrides_cannot_change_sources_or_hide_an_unsupported_rule() {
    for rules in [
        json!({"a":"file:../a"}),
        json!({"a":"npm:other@1"}),
        json!({"a":"latest"}),
        json!({"a":"$absent"}),
        json!({"a@1":"2"}),
        json!({"a":{"b":"1"}}),
        json!({"a":{".":"1","b":"2"}}),
        json!({"a":false}),
        json!([]),
    ] {
        assert!(Overrides::from_root(&json!({"overrides":rules})).is_err());
    }
    let rules = Overrides::from_root(&json!({"overrides":{"a":"1"}})).unwrap();
    for original in ["file:../a", "npm:other@1", "git+https://example.invalid/a"] {
        assert!(
            rules
                .edges(&json!({"dependencies":{"a":original}}), false)
                .is_err()
        );
    }
}
