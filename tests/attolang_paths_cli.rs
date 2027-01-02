//! Read-only AttoLang import paths: true CLI process, no registry or compiler.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use clap::Parser;
use sha2::{Digest, Sha256};
use zed_cli::cli::Cli;
use zed_cli::config::Config;
use zed_cli::store::Store;
use zed_interfaces::package_name::PackageName;

fn invoke(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zed"))
        .current_dir(cwd)
        .args(args)
        .env("ZED_PKG_HOME", home(cwd))
        .env_remove("ZED_PKG_TOKEN")
        .env_remove("ZED_PKG_REGISTRY")
        .env_remove("ZED_PKG_ATTOLANG_JSON")
        .output()
        .expect("launch zed")
}

/// Each test project keeps its own store.
fn home(cwd: &Path) -> PathBuf {
    let root = cwd.ancestors().find(|folder| folder.join(".zed").is_dir());
    root.unwrap_or(cwd).join(".zed/home")
}

fn installed_paths(cwd: &Path) -> anyhow::Result<Vec<String>> {
    let home = home(cwd);
    let args = ["zed", "--home", home.to_str().unwrap(), "find", "x"];
    let config = Config::from_globals(&Cli::try_parse_from(args)?.globals)?;
    zed_cli::attolang::installed_paths(&config, cwd)
}

fn artifact(name: &str) -> String {
    hex::encode(Sha256::digest(name))
}

/// Lock each installed folder and keep the same files in the store, as an
/// install does. Names that no install accepts are left out.
fn lock(root: &Path, entries: &serde_json::Value) {
    let mut lock = "version = 1\n".to_owned();
    let mut seen = std::collections::BTreeSet::new();
    for entry in entries.as_array().unwrap() {
        let (Some(package), Some(version)) = (entry["package"].as_str(), entry["version"].as_str())
        else {
            continue;
        };
        let slot = root.join(entry["path"].as_str().unwrap_or_default());
        let (org, project, name) = match PackageName::parse(package) {
            Ok(full) => (
                full.org().to_owned(),
                format!("project = '{}'\n", full.project()),
                full.package().to_owned(),
            ),
            Err(_) => match package.split_once('/') {
                Some((org, name)) if !package.starts_with('@') && !name.contains('/') => {
                    (org.to_owned(), String::new(), name.to_owned())
                }
                _ => continue,
            },
        };
        if !slot.is_dir() || !seen.insert(package.to_owned()) {
            continue;
        }
        let sha256 = artifact(package);
        let store = Store::new(&home(root)).pkg_dir(&sha256);
        let _ = fs::remove_dir_all(&store);
        fs::create_dir_all(&store).unwrap();
        for file in fs::read_dir(&slot).unwrap() {
            let file = file.unwrap();
            if file.path().is_file() {
                fs::copy(file.path(), store.join(file.file_name())).unwrap();
            }
        }
        #[cfg(unix)]
        if slot.is_symlink() {
            fs::remove_file(&slot).unwrap();
            std::os::unix::fs::symlink(&store, &slot).unwrap();
        }
        lock.push_str(&format!(
            "[[package]]\norg = '{org}'\n{project}name = '{name}'\nversion = '{version}'\nsha256 = '{sha256}'\nsize = 1\nformat = 'tar.gz'\nvcs_tag = 'v1'\nvcs_commit = 'abcdef1'\nsource = 'https://registry.test'\n"
        ));
    }
    fs::write(root.join(".zpkg.lock"), lock).unwrap();
}

fn add_project(root: &Path) {
    fs::create_dir_all(root.join(".zed")).unwrap();
    fs::write(
        root.join(".ores.pkg.toml"),
        "[package]\nname = 'consumer'\n",
    )
    .unwrap();
}

fn index(root: &Path, entries: serde_json::Value) {
    lock(root, &entries);
    fs::write(
        root.join(".zed/paths.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "modules_dir": "zed_modules",
            "packages": entries
        }))
        .unwrap(),
    )
    .unwrap();
}

fn package(root: &Path, org: &str, name: &str, marker: bool) {
    let dest = root.join("zed_modules").join(org).join(name);
    fs::create_dir_all(&dest).unwrap();
    if marker {
        fs::write(
            dest.join(".ores.pkg.toml"),
            "[package]\nname = 'dependency'\n",
        )
        .unwrap();
    }
}

/// The ATTO_PATH value: absolute folders inside the project, links not followed.
fn value(root: &Path, slots: &[&str]) -> String {
    let root = if cfg!(windows) {
        root.to_path_buf()
    } else {
        root.canonicalize().unwrap()
    };
    let folders = slots.iter().map(|slot| {
        slot.split('/')
            .fold(root.clone(), |folder, part| folder.join(part))
    });
    let joined = std::env::join_paths(folders).unwrap();
    joined.into_string().unwrap()
}

#[test]
fn paths_are_stable_and_only_include_attolang_packages() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("consumer with spaces");
    add_project(&root);
    package(&root, "acme", "zeta", true);
    package(&root, "acme", "alpha", true);
    package(&root, "acme", "js", false);
    // Not an AttoLang package, although it has the file of one.
    package(&root, "npm", "left-pad", true);
    index(
        &root,
        serde_json::json!([
            {"package":"npm/left-pad","version":"1.0.0","language":"universal","ecosystem":"universal","path":"zed_modules/npm/left-pad"},
            {"package":"crates-io/serde_json","version":"1.0.0","language":"universal","ecosystem":"universal","path":"zed_modules/crates-io/z1+abc"},
            {"package":"acme/zeta","version":"1.0.0","language":"universal","ecosystem":"universal","path":"zed_modules/acme/zeta"},
            {"package":"acme/js","version":"1.0.0","language":"nodejs","ecosystem":"npm","path":"zed_modules/acme/js"},
            {"package":"acme/alpha","version":"1.0.0","language":"universal","ecosystem":"universal","path":"zed_modules/acme/alpha"}
        ]),
    );
    let before = fs::read(root.join(".zed/paths.json")).unwrap();
    let locked = fs::read(root.join(".zpkg.lock")).unwrap();
    let result = invoke(&root, &["attolang", "paths"]);
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    let native_value = value(&root, &["zed_modules/acme/alpha", "zed_modules/acme/zeta"]);
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!("{native_value}\n")
    );
    let json = invoke(&root, &["oreslang", "paths", "--json"]);
    assert!(
        json.status.success(),
        "{:?}",
        String::from_utf8_lossy(&json.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(doc["env"], "ATTO_PATH");
    assert_eq!(doc["legacy_env"], "ORES_PATHS");
    assert_eq!(
        doc["paths"],
        serde_json::json!(["zed_modules/acme/alpha", "zed_modules/acme/zeta"])
    );
    assert_eq!(doc["value"], native_value);
    let canonical = invoke(&root, &["attolang", "paths", "--json"]);
    assert!(canonical.status.success());
    let canonical_doc: serde_json::Value = serde_json::from_slice(&canonical.stdout).unwrap();
    assert_eq!(
        canonical_doc, doc,
        "legacy alias must export canonical env authority"
    );
    assert_eq!(fs::read(root.join(".zed/paths.json")).unwrap(), before);
    assert_eq!(
        fs::read(root.join(".zpkg.lock")).unwrap(),
        locked,
        "export must not write a lockfile"
    );
}

#[test]
fn a_nested_folder_prints_the_same_absolute_value() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"2.0.0","path":"zed_modules/acme/math"}
        ]),
    );
    fs::create_dir_all(root.join("src/nested")).unwrap();
    let result = invoke(&root.join("src/nested"), &["attolang", "paths"]);
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!("{}\n", value(root, &["zed_modules/acme/math"]))
    );
    assert_eq!(
        installed_paths(&root.join("src/nested")).unwrap(),
        ["../../zed_modules/acme/math"]
    );
}

#[test]
fn missing_or_poisoned_install_index_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    let missing = invoke(root, &["attolang", "paths"]);
    assert!(!missing.status.success());
    assert!(
        missing.stdout.is_empty(),
        "missing index must not emit paths"
    );
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("run zed install --frozen"),
        "missing-index diagnostic: {:?}",
        String::from_utf8_lossy(&missing.stderr)
    );

    package(root, "acme", "math", true);
    for dangerous in [
        "../outside",
        "zed_modules/../outside",
        "/tmp/outside",
        "zed_modules/acme/math:other",
    ] {
        index(
            root,
            serde_json::json!([
                {"package":"acme/math","version":"1.0.0","language":"oreslang","path":dangerous}
            ]),
        );
        let result = invoke(root, &["attolang", "paths"]);
        assert!(!result.status.success(), "accepted {dangerous:?}");
        assert!(
            result.stdout.is_empty(),
            "poisoned paths must not reach stdout"
        );
    }
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","language":"attolang","path":"zed_modules/acme/other"}
        ]),
    );
    let result = invoke(root, &["attolang", "paths"]);
    assert!(!result.status.success(), "accepted foreign package slot");
}

#[test]
fn missing_attolang_marker_does_not_export_unrelated_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "node", false);
    index(
        root,
        serde_json::json!([
            {"package":"acme/node","version":"1.0.0","language":"nodejs","path":"zed_modules/acme/node"}
        ]),
    );
    let result = invoke(root, &["attolang", "paths"]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("no installed AttoLang packages"));
}

#[cfg(unix)]
#[test]
fn paths_support_store_symlinks_without_following_outside_index_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let store = temp.path().join("immutable-store-entry");
    add_project(&root);
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join(".ores.pkg.toml"), "[package]\nname = 'math'\n").unwrap();
    let slot = root.join("zed_modules/acme/math");
    fs::create_dir_all(slot.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&store, &slot).unwrap();
    index(
        &root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","path":"zed_modules/acme/math"}
        ]),
    );
    let result = invoke(&root, &["attolang", "paths"]);
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!("{}\n", value(&root, &["zed_modules/acme/math"]))
    );
}

#[test]
fn duplicate_indexed_package_identity_fails_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);

    // Duplicate entries are never valid, even when both advertise the same
    // path and version. Conflicting versions must not be silently collapsed
    // by the deterministic path set.
    for second_version in ["1.0.0", "2.0.0"] {
        index(
            root,
            serde_json::json!([
                {"package":"acme/math","version":"1.0.0","language":"attolang","path":"zed_modules/acme/math"},
                {"package":"acme/math","version":second_version,"language":"oreslang","path":"zed_modules/acme/math"}
            ]),
        );
        let result = invoke(root, &["attolang", "paths", "--json"]);
        assert!(!result.status.success());
        assert!(
            result.stdout.is_empty(),
            "never print partial package paths"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("duplicate indexed package acme/math"),
            "{:?}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn oversized_installed_package_index_is_rejected_before_json_parse() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    fs::write(
        root.join(".zed/paths.json"),
        vec![b' '; 8 * 1024 * 1024 + 1],
    )
    .unwrap();
    let result = invoke(root, &["attolang", "paths"]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("byte limit"),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn index_modules_directory_rejects_portability_and_terminal_poisoning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);

    for modules in [
        "zed\\modules",
        "zed:modules",
        "zed;modules",
        "zed_modules\t",
        "zed_modules\u{001b}[31m",
        "zed_modules\u{007f}",
        "zed_modules\u{0085}",
        "zed_modules\u{2028}",
        "zed_modules\u{2029}",
        "zed_modules\u{202e}",
        "zed_modules\u{2066}",
        "zed_modules\u{061c}",
    ] {
        let document = serde_json::json!({
            "modules_dir": modules,
            "packages": [{
                "package": "acme/math",
                "version": "1.0.0",
                "language": "attolang",
                "path": format!("{modules}/acme/math")
            }]
        });
        let before = serde_json::to_vec(&document).unwrap();
        fs::write(root.join(".zed/paths.json"), &before).unwrap();

        let result = invoke(root, &["attolang", "paths", "--json"]);
        assert!(!result.status.success(), "accepted modules_dir {modules:?}");
        assert!(result.stdout.is_empty(), "printed untrusted import roots");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("unsafe ORES_PATHS character"),
            "unexpected error for {modules:?}: {:?}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(root.join(".zed/paths.json")).unwrap(), before);
    }
}

#[test]
fn indexed_package_path_rejects_terminal_and_host_separator_poisoning() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);

    for path in [
        "zed_modules\\acme\\math",
        "zed_modules/acme/math:extra",
        "zed_modules/acme/math;extra",
        "zed_modules/acme/math\t",
        "zed_modules/acme/math\u{001b}[2J",
        "zed_modules/acme/math\u{007f}",
        "zed_modules/acme/math\u{0085}",
        "zed_modules/acme/math\u{2028}",
        "zed_modules/acme/math\u{2029}",
        "zed_modules/acme/math\u{202e}",
        "zed_modules/acme/math\u{2069}",
        "zed_modules/acme/math\u{200f}",
    ] {
        index(
            root,
            serde_json::json!([{
                "package": "acme/math",
                "version": "1.0.0",
                "language": "attolang",
                "path": path
            }]),
        );
        let result = invoke(root, &["oreslang", "paths"]);
        assert!(!result.status.success(), "accepted path {path:?}");
        assert!(result.stdout.is_empty(), "printed untrusted import roots");
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("unsafe ORES_PATHS character"),
            "unexpected error for {path:?}: {:?}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn duplicate_json_fields_and_schema_type_confusion_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    for payload in [
        r#"{"modules_dir":"zed_modules","modules_dir":"elsewhere","packages":[]}"#,
        r#"{"modules_dir":"zed_modules","packages":[{"package":"acme/math","package":"acme/other","version":"1.0.0","path":"zed_modules/acme/math"}]}"#,
        r#"{"modules_dir":null,"packages":[]}"#,
        r#"{"modules_dir":"zed_modules","packages":null}"#,
        r#"{"modules_dir":"zed_modules","packages":[{"package":"acme/math","version":1,"path":"zed_modules/acme/math"}]}"#,
    ] {
        fs::write(root.join(".zed/paths.json"), payload).unwrap();
        let result = invoke(root, &["attolang", "paths"]);
        assert!(
            !result.status.success(),
            "accepted malformed index {payload}"
        );
        assert!(
            result.stdout.is_empty(),
            "published paths from invalid schema"
        );
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("invalid Zed package index"),
            "unexpected error for {payload}: {:?}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}

#[test]
fn later_poisoned_package_cannot_leak_earlier_valid_import_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","language":"attolang","path":"zed_modules/acme/math"},
            {"package":"acme/rogue","version":"1.0.0","language":"attolang","path":"zed_modules/acme/rogue\u{202e}"}
        ]),
    );

    for args in [
        &["attolang", "paths"][..],
        &["attolang", "paths", "--json"][..],
        &["oreslang", "paths", "--json"][..],
    ] {
        let result = invoke(root, args);
        assert!(!result.status.success(), "accepted poisoned later entry");
        assert!(result.stdout.is_empty(), "printed a partial valid prefix");
    }
}

#[test]
fn native_zpkg_project_marker_without_legacy_root_marker_is_supported() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir_all(root.join(".zed")).unwrap();
    fs::write(root.join(".zpkg.toml"), "[package]\nname='consumer'\n").unwrap();
    package(root, "acme", "math", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","path":"zed_modules/acme/math"}
        ]),
    );

    let locked = fs::read(root.join(".zpkg.lock")).unwrap();
    let result = invoke(root, &["attolang", "paths"]);
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        String::from_utf8(result.stdout).unwrap(),
        format!("{}\n", value(root, &["zed_modules/acme/math"]))
    );
    assert_eq!(
        fs::read(root.join(".zpkg.lock")).unwrap(),
        locked,
        "read-only projection wrote a lock"
    );
}

#[test]
fn canonical_project_and_mixed_native_package_markers_roundtrip() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    fs::remove_file(root.join(".ores.pkg.toml")).unwrap();
    fs::write(
        root.join(".atto.pkg.toml"),
        "[package]\nname = 'consumer'\n",
    )
    .unwrap();

    package(root, "acme", "modern", false);
    fs::write(
        root.join("zed_modules/acme/modern/.atto.pkg.toml"),
        "[package]\nname = 'modern'\n",
    )
    .unwrap();
    package(root, "acme", "legacy", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/modern","version":"1.0.0","language":"universal","path":"zed_modules/acme/modern"},
            {"package":"acme/legacy","version":"1.0.0","language":"oreslang","path":"zed_modules/acme/legacy"}
        ]),
    );

    let result = invoke(root, &["attolang", "paths", "--json"]);
    assert!(
        result.status.success(),
        "{:?}",
        String::from_utf8_lossy(&result.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(doc["env"], "ATTO_PATH");
    assert_eq!(
        doc["paths"],
        serde_json::json!(["zed_modules/acme/legacy", "zed_modules/acme/modern"])
    );
}

#[test]
fn ambiguous_markers_in_project_or_installed_package_are_rejected_without_output() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","language":"attolang","path":"zed_modules/acme/math"}
        ]),
    );

    // The project root must not silently prefer the canonical marker over
    // a conflicting legacy marker, even if .zpkg.toml also exists.
    fs::write(root.join(".atto.pkg.toml"), "[project]\nname='other'\n").unwrap();
    let project_conflict = invoke(root, &["attolang", "paths", "--json"]);
    assert!(!project_conflict.status.success());
    assert!(project_conflict.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&project_conflict.stderr)
            .contains("ambiguous AttoLang package root")
    );
    fs::remove_file(root.join(".atto.pkg.toml")).unwrap();

    // A conflicting installed source marker must refuse all exports.
    fs::write(
        root.join("zed_modules/acme/math/.atto.pkg.toml"),
        "[project]\nname='other'\n",
    )
    .unwrap();
    let package_conflict = invoke(root, &["attolang", "paths", "--json"]);
    assert!(!package_conflict.status.success());
    assert!(package_conflict.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&package_conflict.stderr)
            .contains("ambiguous AttoLang package root")
    );
}

#[test]
fn tagged_attolang_package_missing_native_manifest_is_not_exportable() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "unmarked", false);
    index(
        root,
        serde_json::json!([
            {"package":"acme/unmarked","version":"1.0.0","language":"attolang","path":"zed_modules/acme/unmarked"}
        ]),
    );
    let result = invoke(root, &["attolang", "paths", "--json"]);
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("missing .atto.pkg.toml or legacy .ores.pkg.toml")
    );
}

#[cfg(unix)]
#[test]
fn symlinked_or_directory_native_markers_cannot_authorize_imports() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", false);
    let marker = root.join("zed_modules/acme/math/.atto.pkg.toml");
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","language":"attolang","path":"zed_modules/acme/math"}
        ]),
    );

    fs::create_dir(&marker).unwrap();
    let directory = invoke(root, &["attolang", "paths", "--json"]);
    assert!(!directory.status.success());
    assert!(directory.stdout.is_empty());
    fs::remove_dir(&marker).unwrap();

    let external = temp.path().join("external-marker.toml");
    fs::write(&external, "[package]\nname='external'\n").unwrap();
    std::os::unix::fs::symlink(&external, &marker).unwrap();
    let symlink = invoke(root, &["attolang", "paths", "--json"]);
    assert!(!symlink.status.success());
    assert!(symlink.stdout.is_empty());
    assert!(String::from_utf8_lossy(&symlink.stderr).contains("must be a regular file"));
}

// Compare the library on real filesystem fixtures with the actual CLI process.
// On Windows, repeat both startup-only and path-admission invocations because
// previous debug-executable stack overflows changed cases between reruns.
#[test]
fn library_and_cli_path_admission_agree_across_startup_phases() {
    let valid = tempfile::tempdir().unwrap();
    let root = valid.path();
    add_project(root);
    package(root, "acme", "math", true);
    index(
        root,
        serde_json::json!([
            {"package":"acme/math","version":"1.0.0","path":"zed_modules/acme/math"}
        ]),
    );
    let invalid = tempfile::tempdir().unwrap();
    add_project(invalid.path());
    fs::write(invalid.path().join(".atto.pkg.toml"), "").unwrap();

    let expected = vec!["zed_modules/acme/math".to_owned()];
    let expected_value = &format!("{}\n", value(root, &["zed_modules/acme/math"]));
    assert_eq!(installed_paths(root).unwrap(), expected);
    let error = installed_paths(invalid.path()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("ambiguous AttoLang package root")
    );
    eprintln!("direct library: valid and ambiguous marker fixtures passed");

    let attempts = if cfg!(windows) { 8 } else { 1 };
    let failures: Vec<_> = (0..attempts)
        .flat_map(|attempt| {
            [
                ("root help", root, vec!["--help"]),
                ("subcommand help", root, vec!["attolang", "paths", "--help"]),
                ("valid paths", root, vec!["attolang", "paths"]),
                (
                    "ambiguous paths",
                    invalid.path(),
                    vec!["attolang", "paths"],
                ),
            ]
            .into_iter()
            .filter_map(move |(phase, cwd, args)| {
                let output = invoke(cwd, &args);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let accepted = match phase {
                    "valid paths" => {
                        output.status.success()
                            && output.stdout == expected_value.as_bytes()
                    }
                    "ambiguous paths" => {
                        !output.status.success()
                            && output.stdout.is_empty()
                            && stderr.contains("ambiguous AttoLang package root")
                    }
                    _ => output.status.success() && !output.stdout.is_empty(),
                };
                let overflow = stderr.contains("overflowed its stack");
                eprintln!(
                    "attempt {attempt}: {phase}: accepted={accepted}, status={}, stack_overflow={overflow}",
                    output.status
                );
                (!accepted).then_some((attempt, phase, output.status, overflow))
            })
        })
        .collect();
    assert!(failures.is_empty(), "CLI phase failures: {failures:?}");
}

#[cfg(unix)]
#[test]
fn rejects_redirected_index() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    add_project(root);
    fs::create_dir_all(root.join(".zed")).unwrap();
    fs::write(root.join("other.json"), "{}").unwrap();
    std::os::unix::fs::symlink("../other.json", root.join(".zed/paths.json")).unwrap();
    let out = invoke(root, &["attolang", "paths"]);
    assert!(!out.status.success() && out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("regular Zed package index"));
}

#[cfg(unix)]
#[test]
fn backslash_component_cannot_be_reinterpreted_as_traversal_on_export() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);

    // Unix accepts backslashes as literal filename bytes, but an exporter
    // that converts them to slashes would turn the validated slot below into
    // an ORES_PATHS string containing an unvalidated parent traversal.
    let modules = "zed_modules\\..\\outside";
    let slot = root.join(modules).join("acme/math");
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join(".ores.pkg.toml"), b"[package]\nname = 'math'\n").unwrap();
    fs::write(
        root.join(".zed/paths.json"),
        serde_json::to_vec(&serde_json::json!({
            "modules_dir": modules,
            "packages": [
                {"package":"acme/math","version":"1.0.0","language":"attolang","path":format!("{modules}/acme/math")}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    for args in [
        &["attolang", "paths"][..],
        &["oreslang", "paths", "--json"][..],
    ] {
        let output = invoke(root, args);
        assert!(
            !output.status.success(),
            "accepted rewritten traversal: {args:?}"
        );
        assert!(output.stdout.is_empty(), "never emit unsafe import paths");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("unsafe ORES_PATHS character"),
            "{:?}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn alternate_separators_and_controls_fail_before_projection() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "math", true);

    for poisoned in [
        "zed_modules\\acme\\math",
        "zed_modules/acme/math\\..\\..\\outside",
        "zed_modules/acme/math\tspoof",
        "zed_modules/acme/math\u{7f}",
    ] {
        index(
            root,
            serde_json::json!([
                {"package":"acme/math","version":"1.0.0","language":"attolang","path":poisoned}
            ]),
        );
        let output = invoke(root, &["attolang", "paths"]);
        assert!(
            !output.status.success(),
            "accepted poisoned index path: {poisoned:?}"
        );
        assert!(output.stdout.is_empty(), "never print partial ORES_PATHS");
    }
}

#[test]
fn a_three_level_package_is_found_in_its_own_folder() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    add_project(root);
    package(root, "acme", "net.http_cli", false);
    let slot = "zed_modules/acme/net.http_cli";
    let manifest = root.join(slot).join(".atto.pkg.toml");
    fs::write(&manifest, "[package]\nname = \"@acme.net.http_cli\"\n").unwrap();
    let entry = |name: &str, path: &str| {
        index(
            root,
            serde_json::json!([{"package": name, "version": "1.0.0", "language": "attolang", "path": path}]),
        );
        invoke(root, &["attolang", "paths"])
    };
    let found = entry("@acme.net.http_cli", slot);
    assert_eq!(
        String::from_utf8(found.stdout).unwrap(),
        format!("{}\n", value(root, &[slot]))
    );
    for (name, path) in [
        ("@acme.net.other", slot),
        ("@acme.net", slot),
        ("@acme.net.http.cli", slot),
        ("@acme.'net'.http_cli", "zed_modules/acme/net.http_cli/.."),
        ("@acme.net.http_cli", "zed_modules/other/net.http_cli"),
    ] {
        let refused = entry(name, path);
        assert!(!refused.status.success(), "{name} at {path}");
        assert!(refused.stdout.is_empty(), "{name} at {path}");
    }
}

/// One installed three-level package, as an install leaves it.
fn installed(root: &Path, inner_name: &str) -> PathBuf {
    add_project(root);
    package(root, "evil", "tools.fmt", false);
    let slot = root.join("zed_modules/evil/tools.fmt");
    fs::write(
        slot.join(".atto.pkg.toml"),
        format!("[package]\nname = \"{inner_name}\"\n"),
    )
    .unwrap();
    index(
        root,
        serde_json::json!([
            {"package":"@evil.tools.fmt","version":"1.0.0","path":"zed_modules/evil/tools.fmt"}
        ]),
    );
    slot
}

fn refused(root: &Path, why: &str) {
    let result = invoke(root, &["attolang", "paths"]);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success() && result.stdout.is_empty());
    assert!(stderr.contains(why), "{stderr}");
}

#[test]
fn an_index_without_a_matching_lock_or_folder_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let slot = installed(root, "@evil.tools.fmt");
    assert!(invoke(root, &["attolang", "paths"]).status.success());

    let lock = root.join(".zpkg.lock");
    let text = fs::read_to_string(&lock).unwrap();
    fs::remove_file(&lock).unwrap();
    refused(root, "no .zpkg.lock");
    fs::write(&lock, "version = 1\n").unwrap();
    refused(root, "nor a path dependency names it");
    fs::write(
        &lock,
        text.replace("version = '1.0.0'", "version = '1.0.1'"),
    )
    .unwrap();
    refused(root, "has 1.0.1");
    fs::write(
        &lock,
        text.replace(&artifact("@evil.tools.fmt"), &artifact("x")),
    )
    .unwrap();
    refused(root, "are not in the Zed store");
    fs::write(&lock, &text).unwrap();
    assert!(invoke(root, &["attolang", "paths"]).status.success());

    fs::write(slot.join("extra.atto"), "").unwrap();
    refused(root, "is not the @evil.tools.fmt@1.0.0");
    fs::remove_file(slot.join("extra.atto")).unwrap();
    // The same size, so only the bytes differ.
    fs::write(
        slot.join(".atto.pkg.toml"),
        "[package]\nname = '@evil.tools.fmt'\n",
    )
    .unwrap();
    refused(root, "is not the @evil.tools.fmt@1.0.0");
}

#[cfg(unix)]
#[test]
fn links_that_an_install_did_not_make_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    let slot = installed(&root, "@evil.tools.fmt");
    let outside = temp.path().join("outside");
    fs::rename(&slot, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &slot).unwrap();
    refused(&root, "is not the @evil.tools.fmt@1.0.0");

    fs::remove_file(&slot).unwrap();
    fs::create_dir(&slot).unwrap();
    std::os::unix::fs::symlink(outside.join(".atto.pkg.toml"), slot.join(".atto.pkg.toml"))
        .unwrap();
    refused(&root, "");
}

#[test]
fn a_package_that_claims_another_name_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    installed(temp.path(), "@acme.net.http");
    refused(temp.path(), "says that its name is `@acme.net.http`");
}
