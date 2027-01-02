use super::*;

fn requirement(text: &str) -> Result<String> {
    let foreign = parse(&format!("[dependencies]\n{text}\n"))?;
    let package = foreign.packages.into_values().flatten().next();
    Ok(package.context("no package")?.1.requirement)
}

#[test]
fn a_version_alone_is_exact_in_every_ecosystem() {
    for (entry, expected) in [
        ("\"npm/@types/node\" = \"22.1.0\"", "22.1.0"),
        ("\"npm/express\" = \"^4.21\"", "^4.21"),
        ("\"pypi/requests\" = \"2.32.5\"", "==2.32.5"),
        ("\"pypi/numpy\" = \">=2,<3\"", ">=2,<3"),
        ("\"crates-io/serde\" = \"1.0.230\"", "=1.0.230"),
        ("\"crates-io/serde\" = \"^1\"", "^1"),
        (
            "\"go-proxy/github.com/BurntSushi/toml\" = \"v1.4.0\"",
            "v1.4.0",
        ),
        (
            "\"maven/com.google.guava:guava\" = \"33.0.0-jre\"",
            "33.0.0-jre",
        ),
        ("\"maven/a:b\" = \"[1.2,2)\"", "[1.2,2)"),
    ] {
        assert_eq!(requirement(entry).unwrap(), expected, "{entry}");
    }
}

/// Package managers also accept addresses, folders and tags in these places.
#[test]
fn nothing_but_versions_reaches_a_package_manager() {
    for entry in [
        "\"npm/express\" = \"latest\"",
        "\"npm/express\" = \"git+ssh://git@example.com/x\"",
        "\"npm/express\" = \"file:../x\"",
        "\"npm/express\" = \"npm:other@1.0.0\"",
        "\"npm/express\" = \"4.21\"",
        "\"npm/--registry=x\" = \"1.0.0\"",
        "\"pypi/requests\" = \"@ https://example.com/x.whl\"",
        "\"pypi/requests\" = \"==1 ; python_version > '3'\"",
        "\"pypi/requests\" = \"==1\\n-e .\"",
        "\"pypi/requests\" = \"^2\"",
        "\"crates-io/serde\" = \"1.0\"",
        "\"go-proxy/github.com/a/b\" = \"^1.2.0\"",
        "\"maven/a:b\" = \"</version>\"",
        "\"npm/express\" = { version = \"1.0.0\", features = [\"x\"] }",
        "\"npm/express\" = { version = \"1.0.0\", url = \"x\" }",
    ] {
        assert!(requirement(entry).is_err(), "{entry}");
    }
}

#[test]
fn errors_say_what_to_write() {
    for (entry, expected) in [
        ("\"pip/requests\" = \"1\"", "write `pypi`, not `pip`"),
        ("\"cargo/serde\" = \"1\"", "write `crates-io`, not `cargo`"),
        ("\"pypi/Flask_Cors\" = \"1\"", "written `pypi/flask-cors`"),
        ("\"hex/jason\" = \"1\"", "is not one of"),
        ("\"npm/express\" = \"4.21\"", "such as ^4.21"),
    ] {
        let error = format!("{:#}", requirement(entry).unwrap_err());
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn files_need_a_hash_a_platform_and_https() {
    let hash = "a".repeat(64);
    let file = |platform: &str, url: &str, hash: &str| {
        parse(&format!(
            "[files.tool]\n{platform} = {{ url = \"{url}\", sha256 = \"{hash}\" }}\n"
        ))
    };
    assert!(file("any", "https://cdn.example.com/a.so", &hash).is_ok());
    assert!(file("linux-x86_64", "https://cdn.example.com/a.so", &hash).is_ok());
    for (platform, url, hash) in [
        ("darwin", "https://cdn.example.com/a", hash.as_str()),
        ("any", "http://cdn.example.com/a", hash.as_str()),
        ("any", "file:///etc/passwd", hash.as_str()),
        ("any", "https://me:secret@example.com/a", hash.as_str()),
        ("any", "https://cdn.example.com/a", "abc"),
    ] {
        assert!(file(platform, url, hash).is_err(), "{platform} {url}");
    }
}

#[test]
fn the_project_decides_when_its_packages_disagree() {
    let needs =
        |version: &str| parse(&format!("[dependencies]\n\"npm/ms\" = \"{version}\"\n")).unwrap();
    let others = || {
        vec![
            ("@a.b.c".to_owned(), needs("2.0.0")),
            ("@a.b.d".to_owned(), needs("2.1.3")),
        ]
    };
    let error = merge(Foreign::default(), others()).unwrap_err().to_string();
    assert!(
        error.contains("@a.b.c needs npm/ms 2.0.0, and @a.b.d needs 2.1.3"),
        "{error}"
    );
    let merged = merge(needs("^2"), others()).unwrap();
    let package = merged.packages.get(&Ecosystem::Npm).unwrap().get("ms");
    assert_eq!(package.unwrap().requirement, "^2");
}

#[test]
fn a_package_cannot_choose_where_others_come_from() {
    let other = parse("[sources]\nnpm = \"https://elsewhere.example/\"\n").unwrap();
    let merged = merge(Foreign::default(), vec![("@a.b.c".to_owned(), other)]).unwrap();
    assert!(merged.sources.is_empty());
}
