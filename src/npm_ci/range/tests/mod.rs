use super::*;

fn accepts(range: &str, version: &str) -> bool {
    Range::parse(range)
        .unwrap()
        .accepts(&parse_version(version).unwrap())
}

#[test]
fn ranges_mean_what_npm_says() {
    for (range, yes, no) in [
        ("1.2.3", &["1.2.3", "v1.2.3"][..], &["1.2.4", "1.2.3-a"][..]),
        (
            "^1.2.3",
            &["1.2.3", "1.9.0"],
            &["2.0.0", "2.0.0-a", "1.2.2", "1.3.0-a"],
        ),
        ("^0.2.3", &["0.2.9"], &["0.3.0", "0.2.2"]),
        ("^0.0.3", &["0.0.3"], &["0.0.4"]),
        ("^0.0", &["0.0.9"], &["0.1.0"]),
        ("^0", &["0.9.0"], &["1.0.0"]),
        ("^1.x", &["1.0.0", "1.5.0"], &["2.0.0"]),
        ("~1.2.3", &["1.2.9"], &["1.3.0"]),
        ("~1", &["1.9.9"], &["2.0.0"]),
        ("~> 1.2", &["1.2.9"], &["1.3.0"]),
        ("", &["0.0.1", "9.0.0"], &["1.0.0-a"]),
        ("*", &["0.0.1", "9.0.0"], &["1.0.0-a"]),
        (
            "1.x || >=2.5.0 || 5.0.0 - 7.2.3",
            &["1.2.3", "2.5.0", "6.0.0"],
            &["2.4.0"],
        ),
        ("1.2 - 2", &["1.2.0", "2.9.9"], &["1.1.9", "3.0.0"]),
        (">= 1.2.3 < 2", &["1.2.3", "1.9.0"], &["2.0.0", "2.0.0-a"]),
        (">1.2", &["1.3.0"], &["1.2.9"]),
        ("<=1.2", &["1.2.9"], &["1.3.0"]),
        (
            ">1.2.3-beta.2",
            &["1.2.3-beta.10", "1.2.3"],
            &["1.2.3-beta.2", "1.2.4-a"],
        ),
        (
            "^1.0.0-rc.1",
            &["1.0.0-rc.2", "1.4.0"],
            &["1.0.0-beta", "1.1.0-rc.3"],
        ),
        (
            "^14 || ^16.10.0 || >=18",
            &["14.0.0", "16.11.0", "20.0.0"],
            &["16.9.0", "17.0.0"],
        ),
    ] {
        for version in yes {
            assert!(accepts(range, version), "{range} should accept {version}");
        }
        for version in no {
            assert!(!accepts(range, version), "{range} should refuse {version}");
        }
    }
    for bad in [
        "1.2.3.4",
        "nope",
        "^",
        ">=",
        "01.2.3",
        "1.2.3, 1.3.0",
        "=>1",
    ] {
        assert!(Range::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn requirements_name_their_source() {
    let Spec::Registry { name, want } = Spec::parse("npm:string-width@^4.2.0").unwrap() else {
        panic!()
    };
    assert_eq!(name.as_deref(), Some("string-width"));
    assert!(want.accepts("4.2.3") && !want.accepts("5.0.0"));
    let Spec::Registry { name, .. } = Spec::parse("npm:@org/a@1").unwrap() else {
        panic!()
    };
    assert_eq!(name.as_deref(), Some("@org/a"));
    assert!(matches!(
        Spec::parse("next").unwrap(),
        Spec::Registry {
            want: Want::Tag(_),
            ..
        }
    ));
    for other in [
        "file:../a",
        "git+https://x/y",
        "owner/repo",
        "workspace:*",
        "https://x/y.tgz",
    ] {
        assert_eq!(Spec::parse(other).unwrap(), Spec::Other, "{other}");
    }
    assert!(Spec::parse("npm:../evil@1").is_err());
    assert!(Spec::parse("$(x)").is_err());
}
