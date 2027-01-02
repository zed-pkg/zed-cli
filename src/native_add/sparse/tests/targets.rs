use super::super::*;
use serde_json::json;

#[test]
fn collect_direct_target_feature_union() -> Result<()> {
    let doc = r#"
[dependencies]
common = {version="=1.0.0", default-features=false, features=["a"]}
[target.'cfg(windows)'.dependencies]
common = {version="=1.0.0", features=["b"]}
[target.x86_64-unknown-linux-gnu.dependencies]
unixonly = "=2.0.0"
"#
    .parse::<toml::Table>()?;
    let graph = direct::collect(&doc)?;
    assert_eq!(graph.len(), 2);
    assert!(graph["common"].defaults);
    assert_eq!(
        graph["common"].features,
        Names::from(["a".into(), "b".into()])
    );
    assert_eq!(graph["unixonly"].requirement, VersionReq::parse("=2.0.0")?);
    Ok(())
}

#[test]
fn refuse_unsupported_direct_sources_and_conflicting_targets() -> Result<()> {
    for line in [
        r#"a = { version="=1.0.0", path="../a" }"#,
        r#"a = { version="=1.0.0", git="https://example.invalid" }"#,
        r#"a = { version="=1.0.0", registry="elsewhere" }"#,
        r#"a = { version="=1.0.0", features=["dep:foo"] }"#,
        r#"a = { version="=1.0.0", default-features="no" }"#,
        r#"a = { version="^1" }"#,
        r#"a = { version="=1.0.0", optional=true }"#,
    ] {
        let raw = format!("[target.'cfg(unix)'.dependencies]\n{line}");
        assert!(direct::collect(&raw.parse()?).is_err(), "{line}");
    }
    for section in ["dependencies", "build-dependencies"] {
        let raw =
            format!("[dependencies]\na='=1.0.0'\n[target.'cfg(windows)'.{section}]\na='=2.0.0'");
        assert!(direct::collect(&raw.parse()?).is_err());
    }
    Ok(())
}

#[test]
fn weak_forwarding_requires_independent_activation() -> Result<()> {
    let meta = Metadata::parse(&json!({
        "features": {},
        "features2": {"weak":["child?/serde"], "activate":["dep:child"], "reverse":["weak","activate"], "both":["activate","weak"]},
        "deps":[{"kind":"normal","name":"child","req":"^1","default_features":false,"optional":true,"features":[]}]
    }))?;
    assert!(meta.expand(&Names::new())?.is_empty());
    assert!(meta.expand(&Names::from(["weak".into()])).is_err());
    for feature in ["both", "reverse"] {
        let edges = meta.expand(&Names::from([feature.into()]))?;
        assert!(!edges["child"].defaults);
        assert_eq!(edges["child"].features, Names::from(["serde".into()]));
    }
    Ok(())
}
