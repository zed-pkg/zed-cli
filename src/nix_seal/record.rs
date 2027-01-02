//! What is written beside and into a sealed package.
use std::collections::BTreeMap;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use zed_interfaces::{
    Manifest, NixBuilderNetwork, NixOutputOrigin, NixPackageIdentity, NixPolicyEvidence,
    NixPolicyProfile,
};

const RUNTIME_SCHEMA: &str = "zed.nix-runtime-provenance/v1";
pub(super) const BRIDGE_SCHEMA: &str = "zed.nix-seal-bridge/v1";

pub(super) const STRICT_POLICY: NixPolicyEvidence = NixPolicyEvidence {
    profile: NixPolicyProfile::StrictV1,
    pure_evaluation: true,
    import_from_derivation: false,
    sandbox_required: true,
    builder_network: NixBuilderNetwork::Disabled,
    dirty_source: false,
    publishable: true,
};

/// The hashes that bind the files of one sealed package together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bridge {
    pub adapter_file: String,
    pub adapter_sha256: String,
    pub artifact_file: String,
    pub artifact_sha256: String,
    pub artifact_size: u64,
    pub manifest_sha256: String,
    pub runtime_projection_sha256: String,
    pub schema: String,
}

/// What the author of the package says about it.
pub(super) struct Details<'a> {
    pub(super) bins: &'a BTreeMap<String, String>,
    pub(super) description: &'a str,
    pub(super) license: &'a str,
    pub(super) repository: &'a str,
    pub(super) source_revision: &'a str,
}

/// The origin inside the package: the adapter record without the store path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Runtime {
    pub(super) origin: Origin,
    package: NixPackageIdentity,
    policy: RuntimePolicy,
    schema: String,
    sealed_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Origin {
    attribute: String,
    derivation_json_sha256: String,
    flake_lock_sha256: String,
    locked_ref: String,
    nar_hash: String,
    nar_size: u64,
    nix_version: String,
    output: String,
    repository: String,
    pub(super) source_revision: String,
    store_info_json_version: u32,
    store_path_sha256: String,
    system: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct RuntimePolicy {
    #[serde(flatten)]
    strict: NixPolicyEvidence,
    nix_required_at_zed_runtime: bool,
    portable_reference_count: u64,
}

impl Runtime {
    pub(super) fn new(
        package: &NixPackageIdentity,
        source: &NixOutputOrigin,
        details: &Details,
        sealed_paths: Vec<String>,
    ) -> Self {
        let realized = &source.realized;
        Self {
            origin: Origin {
                attribute: source.attribute.clone(),
                derivation_json_sha256: realized.derivation_json_sha256.clone(),
                flake_lock_sha256: source.flake_lock_sha256.clone(),
                locked_ref: source.locked_ref.clone(),
                nar_hash: realized.nar_hash.clone(),
                nar_size: realized.nar_size,
                nix_version: realized.nix_version.clone(),
                output: realized.output.clone(),
                repository: details.repository.to_owned(),
                source_revision: details.source_revision.to_owned(),
                store_info_json_version: realized.store_info_json_version,
                store_path_sha256: super::sha256(realized.store_path.as_bytes()),
                system: realized.system.clone(),
            },
            package: package.clone(),
            policy: RuntimePolicy {
                strict: STRICT_POLICY,
                nix_required_at_zed_runtime: false,
                portable_reference_count: 0,
            },
            schema: RUNTIME_SCHEMA.to_owned(),
            sealed_paths,
        }
    }
}

#[derive(Serialize)]
struct SealedManifest<'a> {
    package: SealedPackage<'a>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    bin: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
struct SealedPackage<'a> {
    org: &'a str,
    name: &'a str,
    version: &'a str,
    description: &'a str,
    license: &'a str,
    keywords: [&'a str; 3],
    repository: Repository<'a>,
}

#[derive(Serialize)]
struct Repository<'a> {
    vcs: &'a str,
    url: &'a str,
}

/// The `.zpkg.toml` of the package, which zed itself has to accept.
pub(super) fn manifest(package: &NixPackageIdentity, details: &Details) -> Result<String> {
    let text = toml::to_string(&SealedManifest {
        package: SealedPackage {
            org: &package.org,
            name: &package.name,
            version: &package.version,
            description: details.description,
            license: details.license,
            keywords: ["nix", "sealed", "immutable"],
            repository: Repository {
                vcs: "git",
                url: details.repository,
            },
        },
        bin: details.bins,
    })?;
    Manifest::parse(&text)
        .and_then(|manifest| manifest.validate())
        .context("zed does not accept the manifest of this package")?;
    Ok(text)
}
