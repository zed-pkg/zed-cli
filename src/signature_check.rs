//! Checks who signed a version that the registry answers with.
//!
//! The registry refuses an upload without a signature of one of the org's
//! active keys. Checking it here again means that nobody has to trust the
//! registry's storage: a version whose hash or signature was changed there, or
//! whose signature was taken away, is not installed. What a lockfile pins needs
//! no check, because its hash decides.
//!
//! The registry also says which keys an org has. A registry that lies about
//! that is noticed by projects that locked an earlier version, because the
//! lockfile keeps the key. See [`compare_with_lock`].

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};
use zed_interfaces::lockfile::{LockedPackage, Lockfile};
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::registry::VersionMetadata;
use zed_interfaces::signing::{
    PublisherKeyStateV1, PublisherKeyV1, VersionAttestationV1, version_attestation_preimage,
};

use crate::names::Named;
use crate::publisher_keys;

/// What the publisher signed about this version.
fn signed_bytes(version: &VersionMetadata) -> Result<Vec<u8>> {
    version_attestation_preimage(&VersionAttestationV1 {
        org: version.org.clone(),
        project: version.project.clone(),
        name: version.name.clone(),
        version: version.version.clone(),
        sha256: version.sha256.clone(),
        size: version.size,
        format: version.format,
        vcs_tag: version.vcs_tag.clone(),
        vcs_commit: version.vcs_commit.clone().unwrap_or_default(),
        published_at: version.published_at.clone(),
        mirrors: version.mirrors.clone(),
    })
    .map_err(|error| anyhow!("cannot read what was signed: {error}"))
}

/// The key that signed this version, when it is one of `keys` and still counts.
pub(crate) fn signer(version: &VersionMetadata, keys: &[PublisherKeyV1]) -> Option<PublisherKeyV1> {
    let preimage = signed_bytes(version).ok()?;
    publisher_keys::verify(&preimage, &version.signatures, keys, None)
        .ok()
        .map(|verified| verified.key)
}

/// Refuse a version that the org's keys do not vouch for. `keys` are all keys
/// that the registry knows for the org. Without any, nobody promised a signature.
pub(crate) fn check(version: &VersionMetadata, keys: &[PublisherKeyV1]) -> Result<()> {
    let name = || format!("{}@{}", version.key(), version.version);
    let known = version
        .signatures
        .iter()
        .find_map(|signature| keys.iter().find(|key| key.key_id == signature.key_id));
    if let Some(key) = known {
        if signer(version, keys).is_some() {
            return Ok(());
        }
        if key.state == PublisherKeyStateV1::Revoked {
            bail!(
                "{} is signed with the key `{}`, which {} no longer trusts ({}). \
                 Use a newer version that another key signed",
                name(),
                key.key_id,
                version.org,
                key.revoked_reason.as_deref().unwrap_or("it was revoked")
            );
        }
        bail!(
            "{} does not fit its signature by `{}`, so somebody changed it after it was \
             published. Do not install it, and tell its publisher",
            name(),
            key.key_id
        );
    }
    // From before the org signed, it may be unsigned, or signed with a key that
    // nobody registered.
    let Some(since) = keys
        .iter()
        .filter(|key| key.state == PublisherKeyStateV1::Active)
        .filter_map(|key| key.enrolled_at.as_deref())
        .min_by_key(|at| instant(at))
    else {
        return Ok(());
    };
    let received = version.registry_received_at.as_deref().and_then(instant);
    if received.is_some() && received < instant(since) {
        return Ok(());
    }
    bail!(
        "{} has no signature of {}, which signs everything since {since}. Somebody may have \
         replaced it. Do not install it, and tell its publisher",
        name(),
        version.org
    )
}

/// An RFC 3339 time in UTC, so that two can be compared. `None` for anything else.
fn instant(text: &str) -> Option<(&str, String)> {
    let (seconds, rest) = text.split_at_checked(19)?;
    let fraction = rest.strip_suffix('Z')?;
    let digits = fraction.strip_prefix('.').unwrap_or(fraction);
    (digits.bytes().all(|byte| byte.is_ascii_digit()) && seconds.as_bytes()[10] == b'T')
        .then(|| (seconds, format!("{digits:0<9}")))
}

/// Compare new versions with the keys that the lockfile remembers. Refuses a
/// package that was signed and now is not, and warns about another key.
pub(crate) fn compare_with_lock(
    previous: &Lockfile,
    registry: &str,
    resolved: &BTreeMap<String, VersionMetadata>,
    keys: &BTreeMap<String, Vec<PublisherKeyV1>>,
) -> Result<()> {
    for version in resolved.values() {
        let Some(locked) = previous.find_by_name(&version.key()) else {
            continue;
        };
        let Some(pinned) = locked.signing_key.as_deref() else {
            continue;
        };
        if locked.sha256 == version.sha256 || locked.source != registry {
            continue;
        }
        let known = keys.get(&version.org).map_or(&[][..], Vec::as_slice);
        match signer(version, known) {
            Some(key) if key.public_key_multibase == pinned => {}
            Some(key) => eprintln!(
                "warning: {}@{} is signed with the key `{}`. Version {} in {LOCKFILE_FILE} was \
                 signed with `{}`. {} registered both keys, or its account was taken over. If \
                 you did not expect this, ask its publisher",
                version.key(),
                version.version,
                key.key_id,
                locked.version,
                locked.signed_by.as_deref().unwrap_or("another key"),
                version.org,
            ),
            None => bail!(
                "{}@{} is not signed, but version {} in {LOCKFILE_FILE} was. Ask its publisher. \
                 If {} stopped signing, remove `signing_key` of this package from {LOCKFILE_FILE}",
                version.key(),
                version.version,
                locked.version,
                version.org
            ),
        }
    }
    Ok(())
}

/// Which key a lockfile entry names: the one that signed, or for the same
/// bytes the one that is there already.
pub(crate) fn pin(
    version: &VersionMetadata,
    keys: Option<&Vec<PublisherKeyV1>>,
    previous: Option<&LockedPackage>,
) -> (Option<String>, Option<String>) {
    if let Some(key) = keys.and_then(|keys| signer(version, keys)) {
        return (Some(key.key_id), Some(key.public_key_multibase));
    }
    match previous.filter(|locked| locked.sha256 == version.sha256) {
        Some(locked) => (locked.signed_by.clone(), locked.signing_key.clone()),
        None => (None, None),
    }
}

/// The key to sign an upload with. `None` when the org has registered none and
/// the manifest names none.
pub(crate) fn key_for_publish(
    store: &publisher_keys::KeyStore,
    org: &str,
    named: Option<&str>,
    registered: &[PublisherKeyV1],
) -> Result<Option<publisher_keys::StoredPrivateKey>> {
    let active: Vec<&PublisherKeyV1> = registered
        .iter()
        .filter(|key| key.state == PublisherKeyStateV1::Active)
        .collect();
    if active.is_empty() {
        let Some(key_id) = named else {
            return Ok(None);
        };
        return match store.load(org, key_id) {
            Ok(stored) => Ok(Some(stored)),
            Err(error) => {
                eprintln!(
                    "warning: the manifest names the signing key `{key_id}`, but this machine \
                     cannot load it ({error:#}); publishing unsigned"
                );
                Ok(None)
            }
        };
    }
    let mut held = store.held(org).context("reading the signing keys")?;
    held.sort_by_key(|key| Some(key.key_id.as_str()) != named);
    for stored in held {
        let matching = active
            .iter()
            .find(|key| key.public_key_multibase == stored.public_key_multibase);
        if let Some(key) = matching {
            // The name in the registry counts, whatever the file here says.
            return Ok(Some(publisher_keys::StoredPrivateKey {
                key_id: key.key_id.clone(),
                ..stored
            }));
        }
    }
    let names: Vec<&str> = active.iter().map(|key| key.key_id.as_str()).collect();
    bail!(
        "{org} signs its packages, and this computer has none of its keys ({}). Publish from a \
         computer that has one, or set {} to one. An owner can also add a key for this computer: \
         `zed key generate --org {org} --key-id <name>`",
        names.join(", "),
        publisher_keys::SIGNING_KEY_ENV
    )
}

#[cfg(test)]
#[path = "signature_check_tests.rs"]
mod tests;
