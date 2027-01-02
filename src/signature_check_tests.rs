use zed_interfaces::signing::DetachedSignatureV1;

use super::*;
use crate::publisher_keys::{KeyStore, StoredPrivateKey, sign_preimage};

/// zed-infra has the same file and has to make the same bytes.
const CASES: &str = include_str!("../tests/fixtures/signed-versions-v1.json");

/// The version of one case as the registry answers it, its key and the signed text.
fn cases() -> Vec<(VersionMetadata, PublisherKeyV1, String)> {
    let file: serde_json::Value = serde_json::from_str(CASES).unwrap();
    let cases = file["cases"].as_array().unwrap();
    cases
        .iter()
        .map(|case| {
            let mut answer = case["meta"].as_object().unwrap().clone();
            for field in ["org", "project", "name", "version"] {
                answer.insert(field.into(), case[field].clone());
            }
            answer.insert("download_url".into(), "https://cdn.example.test/x".into());
            answer.insert("signatures".into(), vec![case["signature"].clone()].into());
            (
                serde_json::from_value(answer.into()).unwrap(),
                serde_json::from_value(case["key"].clone()).unwrap(),
                case["signed"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn one() -> (VersionMetadata, PublisherKeyV1) {
    let (version, key, _) = cases().remove(0);
    (version, key)
}

fn another_key(store: &KeyStore) -> StoredPrivateKey {
    store.generate("acme", "another").unwrap().0
}

fn refusal(version: &VersionMetadata, keys: &[PublisherKeyV1]) -> String {
    check(version, keys).unwrap_err().to_string()
}

#[test]
fn the_registry_and_zed_agree_on_what_is_signed() {
    for (version, key, signed) in cases() {
        assert_eq!(
            String::from_utf8(signed_bytes(&version).unwrap()).unwrap(),
            signed
        );
        check(&version, std::slice::from_ref(&key)).unwrap();
        assert_eq!(signer(&version, &[key]).unwrap().key_id, "acme-2026");
    }
}

#[test]
fn a_changed_version_is_refused() {
    type Change = fn(&mut VersionMetadata);
    let changes: [Change; 7] = [
        |version| version.sha256 = "0".repeat(64),
        |version| version.size += 1,
        |version| version.version = "1.4.1".into(),
        |version| version.name = "https".into(),
        |version| version.vcs_commit = None,
        |version| version.published_at = "2026-12-30T10:00:00Z".into(),
        |version| version.signatures[0].signature_multibase = "z1".into(),
    ];
    for change in changes {
        let (mut version, key) = one();
        change(&mut version);
        assert!(refusal(&version, &[key]).contains("somebody changed it"));
    }
}

#[test]
fn a_retired_key_still_counts_and_a_stolen_one_does_not() {
    let (version, mut key) = one();
    key.state = PublisherKeyStateV1::Retired;
    check(&version, std::slice::from_ref(&key)).unwrap();
    key.state = PublisherKeyStateV1::Revoked;
    key.revoked_reason = Some("reported as stolen on 2027-01-01".into());
    let error = refusal(&version, &[key]);
    assert!(
        error.contains("no longer trusts (reported as stolen on 2027-01-01)"),
        "{error}"
    );
}

#[test]
fn a_version_without_a_signature_has_to_be_older_than_the_key() {
    let (mut version, mut key) = one();
    key.enrolled_at = Some("2027-01-01T10:00:01.000Z".into());
    let keys = [key.clone()];
    let unknown = DetachedSignatureV1 {
        key_id: "nobody".into(),
        ..version.signatures[0].clone()
    };
    for signatures in [vec![], vec![unknown]] {
        version.signatures = signatures;
        for before in ["2026-12-31T23:59:59Z", "2027-01-01T10:00:00.999Z"] {
            version.registry_received_at = Some(before.into());
            check(&version, &keys).unwrap();
        }
        for after in [
            Some("2027-01-01T10:00:01.000Z"),
            Some("2027-01-01T10:00:01.5Z"),
            Some("earlier"),
            None,
        ] {
            version.registry_received_at = after.map(str::to_owned);
            assert!(
                refusal(&version, &keys).contains("has no signature of acme"),
                "{after:?}"
            );
        }
        check(&version, &[]).unwrap();
        check(
            &version,
            &[PublisherKeyV1 {
                state: PublisherKeyStateV1::Retired,
                ..key.clone()
            }],
        )
        .unwrap();
    }
}

#[test]
fn the_lockfile_remembers_who_signed() {
    let home = tempfile::tempdir().unwrap();
    let (version, key) = one();
    let other = another_key(&KeyStore::new(home.path()));
    let keys = BTreeMap::from([("acme".to_owned(), vec![key.clone(), other.public()])]);
    let registry = "https://registry.example.test";
    let (signed_by, signing_key) = pin(&version, keys.get("acme"), None);
    assert_eq!(signing_key.as_ref(), Some(&key.public_key_multibase));

    let locked = |sha256: &str, source: &str| {
        let text = format!(
            "version = 1\n[[package]]\norg = \"acme\"\nproject = \"net\"\nname = \"http\"\nversion = \"1.3.0\"\n\
             sha256 = \"{sha256}\"\nsize = 1\nformat = \"tar.gz\"\nvcs_tag = \"v1.3.0\"\nvcs_commit = \"{commit}\"\nsource = \"{source}\"\n\
             signed_by = \"{}\"\nsigning_key = \"{}\"\n",
            signed_by.as_deref().unwrap(),
            signing_key.as_deref().unwrap(),
            commit = "c".repeat(40)
        );
        Lockfile::parse(&text).unwrap()
    };
    let compare = |lock: &Lockfile, version: &VersionMetadata| {
        compare_with_lock(
            lock,
            registry,
            &BTreeMap::from([(version.key(), version.clone())]),
            &keys,
        )
    };
    let older = locked(&"1".repeat(64), registry);
    compare(&older, &version).unwrap();

    // Another registered key is a warning.
    let mut by_other = version.clone();
    by_other.signatures = vec![sign_preimage(&other, &signed_bytes(&version).unwrap()).unwrap()];
    compare(&older, &by_other).unwrap();
    assert_eq!(
        pin(&by_other, keys.get("acme"), None).0.as_deref(),
        Some("another")
    );

    let unsigned = VersionMetadata {
        signatures: Vec::new(),
        ..version.clone()
    };
    let error = compare(&older, &unsigned).unwrap_err().to_string();
    assert!(
        error.contains("is not signed, but version 1.3.0"),
        "{error}"
    );
    compare(
        &locked(&"1".repeat(64), "https://other.example.test"),
        &unsigned,
    )
    .unwrap();

    // The same bytes stay good, and keep their key for the next time.
    let same = locked(&version.sha256, registry);
    compare(&same, &unsigned).unwrap();
    let kept = pin(&unsigned, None, same.find_by_name("@acme.net.http"));
    assert_eq!(kept, (signed_by.clone(), signing_key.clone()));
    assert_eq!(
        pin(&unsigned, None, older.find_by_name("@acme.net.http")),
        (None, None)
    );
}

#[test]
fn publishing_takes_the_key_that_the_registry_knows() {
    let home = tempfile::tempdir().unwrap();
    let store = KeyStore::new(home.path());
    let choose =
        |named, registered: &[PublisherKeyV1]| key_for_publish(&store, "acme", named, registered);
    assert_eq!(choose(None, &[]).unwrap(), None);
    assert_eq!(
        choose(Some("gone"), &[]).unwrap(),
        None,
        "a warning, as before"
    );

    let (one, two) = (
        store.generate("acme", "one").unwrap().0,
        store.generate("acme", "two").unwrap().0,
    );
    assert_eq!(
        choose(None, &[]).unwrap(),
        None,
        "nobody asked for a signature"
    );
    assert_eq!(choose(Some("one"), &[]).unwrap().unwrap(), one);

    let renamed = PublisherKeyV1 {
        key_id: "office".into(),
        ..two.public()
    };
    let chosen = choose(None, std::slice::from_ref(&renamed))
        .unwrap()
        .unwrap();
    assert_eq!(
        (chosen.key_id.as_str(), &chosen.private_key_multibase),
        ("office", &two.private_key_multibase)
    );
    assert_eq!(
        choose(Some("two"), &[one.public(), two.public()])
            .unwrap()
            .unwrap()
            .key_id,
        "two"
    );

    let retired = PublisherKeyV1 {
        state: PublisherKeyStateV1::Retired,
        ..one.public()
    };
    assert_eq!(
        choose(None, std::slice::from_ref(&retired)).unwrap(),
        None,
        "the org stopped signing"
    );
    let (_, strangers) = self::one();
    let error = choose(Some("one"), &[retired, strangers])
        .unwrap_err()
        .to_string();
    assert!(error.contains("none of its keys (acme-2026)"), "{error}");
}

#[test]
fn a_key_id_is_a_safe_name() {
    let home = tempfile::tempdir().unwrap();
    let store = KeyStore::new(home.path());
    for (org, key_id) in [
        ("acme", "../x"),
        ("acme", ""),
        ("acme", ".x"),
        ("acme", "a b"),
        ("../acme", "x"),
    ] {
        assert!(store.generate(org, key_id).is_err(), "{org} {key_id}");
    }
    store.generate("com.acme", "Laptop_1.a-b").unwrap();
}
