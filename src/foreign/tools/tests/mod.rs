use super::*;

#[test]
fn an_npm_lock_has_only_packages_with_hashes_from_a_registry() {
    let lock =
        |package: &str| format!("{{\"packages\":{{\"\":{{}},\"node_modules/a\":{package}}}}}");
    let good = r#"{"resolved":"https://r.example/a.tgz","integrity":"sha512-x"}"#;
    assert!(check_npm_lock(&lock(good)).is_ok());
    assert!(check_npm_lock(&lock(r#"{"inBundle":true}"#)).is_ok());
    for package in [
        r#"{"resolved":"git+ssh://git@github.com/a/a.git#abc","integrity":"sha512-x"}"#,
        r#"{"resolved":"https://r.example/a.tgz"}"#,
        r#"{"resolved":"../a","link":true}"#,
        r#"{"resolved":"http://r.example/a.tgz","integrity":"sha512-x"}"#,
    ] {
        assert!(check_npm_lock(&lock(package)).is_err(), "{package}");
    }
}

#[test]
fn a_python_lock_has_only_versions_and_hashes() {
    let hash = "0".repeat(64);
    let good = format!(
        "idna==3.20 ; python_full_version < '3.10' \\\n    --hash=sha256:{hash} \\\n    --hash=sha256:{hash}\n"
    );
    check_requirements(&good).unwrap();
    for line in [
        "-e ./evil==1",
        "--index-url https://evil.example/simple",
        "idna @ https://evil.example/idna==1.whl",
        "./evil==1",
        "idna==3.20 --config-settings=x",
        "idna",
    ] {
        assert!(check_requirements(line).is_err(), "{line}");
    }
}
