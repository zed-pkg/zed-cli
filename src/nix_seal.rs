//! Seals one finished Nix output as an ordinary zed package, and checks such a
//! package. Nix alone resolves and builds; the package needs no Nix to run.
//! See docs/nix-to-zed.md.
mod archive;
mod record;
mod tree;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use zed_interfaces::artifact::ArtifactFormat;
use zed_interfaces::manifest::is_safe_relative_path;
use zed_interfaces::{
    NixAdapterRecord, NixInteropArtifact, NixOutputOrigin, NixPackageIdentity, NixRealizedOutput,
};

pub use record::Bridge;
use record::{BRIDGE_SCHEMA, Runtime, STRICT_POLICY, check_manifest, manifest};
use tree::Tree;

const ADAPTER: &str = "zed-nix-adapter.json";
const BRIDGE: &str = "bridge.json";
const MANIFEST: &str = ".zpkg.toml";
const README: &str = "README.zed-nix.md";
const RUNTIME: &str = "zed-nix-runtime.json";
/// The files that sealing adds to the output's own.
const ADDED: [&str; 3] = [MANIFEST, README, RUNTIME];

/// One Nix output and the package that it becomes.
#[derive(Debug, Clone)]
pub struct Request {
    /// The folder with the files of the output.
    pub files: PathBuf,
    /// The output's path in the Nix store.
    pub store_path: String,
    /// What `nix path-info --json` prints for it.
    pub path_info: Vec<u8>,
    pub derivation_json: Vec<u8>,
    pub flake_lock: Vec<u8>,
    pub locked_ref: String,
    pub attribute: String,
    pub system: String,
    pub output: String,
    pub nix_version: String,
    pub store_info_json_version: u32,
    pub package: NixPackageIdentity,
    pub bins: BTreeMap<String, String>,
    pub repository: String,
    pub source_revision: String,
    pub license: String,
    pub description: String,
    pub out_dir: PathBuf,
    /// Replace the files of an earlier run.
    pub force: bool,
}

/// Read `org/name@version`.
pub fn parse_package(text: &str, target: Option<String>) -> Result<NixPackageIdentity> {
    let (package, version) = text
        .rsplit_once('@')
        .context("the package has to be org/name@version")?;
    let (org, name) = package
        .split_once('/')
        .context("the package has to be org/name@version")?;
    let package = NixPackageIdentity {
        org: org.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        target,
    };
    package.validate()?;
    Ok(package)
}

/// Read each `name=path/in/the/output`.
pub fn parse_bins(values: &[String]) -> Result<BTreeMap<String, String>> {
    values.iter().try_fold(BTreeMap::new(), |mut bins, value| {
        let (name, path) = value
            .split_once('=')
            .with_context(|| format!("the binary {value:?} has to be name=path"))?;
        if bins.insert(name.to_owned(), path.to_owned()).is_some() {
            bail!("the binary {name} is given twice");
        }
        Ok(bins)
    })
}

/// Write the package, its adapter record and the hashes that bind them.
pub fn seal(request: &Request) -> Result<Bridge> {
    let package = &request.package;
    package.validate()?;
    let artifact_file = artifact_file(package)?;
    let source = origin(request)?;
    source.validate()?;
    let revision = request.source_revision.to_ascii_lowercase();
    check_source(&source.locked_ref, &request.repository, &revision)?;

    let files = package_files(request)?;
    let manifest = manifest(
        package,
        &request.description,
        &request.license,
        &request.repository,
        &request.bins,
    )?;
    let names = files.keys().cloned().collect();
    let runtime = Runtime::new(package, &source, &request.repository, &revision, names);
    let runtime = pretty(&runtime)?;
    let readme = readme(package);

    let targets = prepare_targets(request, &artifact_file)?;
    let extras = [
        (MANIFEST, manifest.as_bytes()),
        (README, readme.as_bytes()),
        (RUNTIME, runtime.as_slice()),
    ];
    let artifact = archive::write(&request.files, &files, &extras, Vec::new())?;
    let artifact_sha256 = sha256(&artifact);
    let artifact_size = artifact.len() as u64;
    let adapter = NixAdapterRecord::nix_to_zed(
        package.clone(),
        source,
        NixInteropArtifact {
            format: ArtifactFormat::TarGz,
            sha256: artifact_sha256.clone(),
            size: artifact_size,
        },
        STRICT_POLICY,
    )
    .canonical_json_bytes()?;
    let bridge = Bridge {
        adapter_file: ADAPTER.to_owned(),
        adapter_sha256: sha256(&adapter),
        artifact_file,
        artifact_sha256,
        artifact_size,
        manifest_sha256: sha256(manifest.as_bytes()),
        runtime_projection_sha256: sha256(&runtime),
        schema: BRIDGE_SCHEMA.to_owned(),
    };
    targets
        .iter()
        .zip([&artifact, &adapter, &pretty(&bridge)?])
        .try_for_each(|(path, bytes)| write(path, bytes, request.force))?;
    Ok(bridge)
}

/// Check every hash and rule of a sealed package again.
pub fn verify(directory: &Path) -> Result<Bridge> {
    let bridge: Bridge = serde_json::from_slice(&read_regular(&directory.join(BRIDGE))?)
        .with_context(|| format!("{BRIDGE} is not valid"))?;
    ensure!(
        bridge.schema == BRIDGE_SCHEMA && bridge.adapter_file == ADAPTER,
        "{BRIDGE} has an unknown format"
    );
    let (package, source, artifact) = read_record(directory, &bridge)?;
    ensure!(
        bridge.artifact_file == artifact_file(&package)?,
        "{BRIDGE} names another archive than {ADAPTER}"
    );
    let bytes = read_regular(&directory.join(&bridge.artifact_file))?;
    check_hash("archive", &bytes, &bridge.artifact_sha256)?;
    let expected = NixInteropArtifact {
        format: ArtifactFormat::TarGz,
        sha256: bridge.artifact_sha256.clone(),
        size: bytes.len() as u64,
    };
    ensure!(
        artifact == expected && bridge.artifact_size == expected.size,
        "{ADAPTER} and {BRIDGE} describe another archive"
    );

    check_archive(&bytes, &bridge, &package, &source)?;
    Ok(bridge)
}

/// The paths of the three files, in the order of writing.
fn prepare_targets(request: &Request, artifact_file: &str) -> Result<[PathBuf; 3]> {
    let targets = [artifact_file, ADAPTER, BRIDGE].map(|name| request.out_dir.join(name));
    targets
        .iter()
        .try_for_each(|path| check_target(path, request.force))?;
    fs::create_dir_all(&request.out_dir)?;
    Ok(targets)
}

/// The files of the output, if each of them can be in a package.
fn package_files(request: &Request) -> Result<Tree> {
    let files = tree::read(&request.files)?;
    tree::check(&files)?;
    if let Some(taken) = ADDED.iter().find(|name| files.contains_key(**name)) {
        bail!("the output has a file {taken}, which sealing adds itself");
    }
    request
        .bins
        .iter()
        .try_for_each(|(name, path)| tree::check_binary(&files, name, path))?;
    Ok(files)
}

fn read_record(
    directory: &Path,
    bridge: &Bridge,
) -> Result<(NixPackageIdentity, NixOutputOrigin, NixInteropArtifact)> {
    let adapter = read_regular(&directory.join(ADAPTER))?;
    check_hash("adapter record", &adapter, &bridge.adapter_sha256)?;
    let record: NixAdapterRecord =
        serde_json::from_slice(&adapter).with_context(|| format!("{ADAPTER} is not valid"))?;
    record.validate()?;
    let NixAdapterRecord::NixToZed {
        package,
        source,
        artifact,
        ..
    } = record
    else {
        bail!("{ADAPTER} describes an export from zed to Nix");
    };
    Ok((package, source, artifact))
}

fn check_archive(
    bytes: &[u8],
    bridge: &Bridge,
    package: &NixPackageIdentity,
    source: &NixOutputOrigin,
) -> Result<()> {
    let members = archive::read(bytes, &[MANIFEST, RUNTIME])?;
    let files = archive::tree(&members)?;
    tree::check(&files)?;
    let find = |name: &str| {
        members
            .iter()
            .find(|member| member.path == name)
            .map(|member| member.bytes.as_slice())
            .with_context(|| format!("the archive has no {name}"))
    };
    let (manifest, runtime) = (find(MANIFEST)?, find(RUNTIME)?);
    check_hash("manifest", manifest, &bridge.manifest_sha256)?;
    check_hash("runtime record", runtime, &bridge.runtime_projection_sha256)?;
    check_manifest(std::str::from_utf8(manifest)?, package)?;

    let runtime: Runtime =
        serde_json::from_slice(runtime).with_context(|| format!("{RUNTIME} is not valid"))?;
    let Runtime { origin, .. } = &runtime;
    check_source(
        &source.locked_ref,
        &origin.repository,
        &origin.source_revision,
    )?;
    let sealed = files
        .keys()
        .filter(|path| !ADDED.contains(&path.as_str()))
        .cloned()
        .collect();
    ensure!(
        runtime
            == Runtime::new(
                package,
                source,
                &origin.repository,
                &origin.source_revision,
                sealed
            ),
        "{RUNTIME} does not match {ADAPTER} and the archive"
    );
    Ok(())
}

fn artifact_file(package: &NixPackageIdentity) -> Result<String> {
    let file = format!("{}-{}.tar.gz", package.name, package.version);
    ensure!(
        is_safe_relative_path(&file) && !file.contains(['/', '\\']),
        "the version {:?} cannot be part of a file name",
        package.version
    );
    Ok(file)
}

fn check_source(locked_ref: &str, repository: &str, revision: &str) -> Result<()> {
    ensure!(
        reqwest::Url::parse(repository).is_ok_and(|url| url.scheme() == "https"),
        "the repository has to be an https address: {repository}"
    );
    ensure!(
        matches!(revision.len(), 40 | 64) && revision.bytes().all(|b| b.is_ascii_hexdigit()),
        "the source revision has to be a full commit: {revision}"
    );
    ensure!(
        locked_ref.to_ascii_lowercase().contains(revision),
        "the locked reference does not name the source revision {revision}"
    );
    Ok(())
}

/// The record of the selected output, from every form that Nix has printed.
fn path_info(json: &[u8], store_path: &str) -> Result<Value> {
    let named = |record: &Value| record.get("path").and_then(Value::as_str) == Some(store_path);
    let value: Value = serde_json::from_slice(json).context("the path info is not valid JSON")?;
    let found = match &value {
        Value::Array(records) => records.iter().find(|record| named(record)),
        Value::Object(records) => records
            .get(store_path)
            .or_else(|| named(&value).then_some(&value)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    };
    found
        .filter(|record| record.is_object())
        .cloned()
        .with_context(|| format!("the path info has no record of {store_path}"))
}

fn strings(record: &Value, names: &[&str]) -> Result<Vec<String>> {
    names.iter().find_map(|name| record.get(name)).map_or_else(
        || Ok(Vec::new()),
        |value| {
            serde_json::from_value(value.clone())
                .with_context(|| format!("{} in the path info is not a list of texts", names[0]))
        },
    )
}

fn origin(request: &Request) -> Result<NixOutputOrigin> {
    let store_path = &request.store_path;
    let info = path_info(&request.path_info, store_path)?;
    let outside: Vec<String> = strings(&info, &["references"])?
        .into_iter()
        .filter(|reference| reference != store_path)
        .collect();
    ensure!(
        outside.is_empty(),
        "the output needs other files of the Nix store: {}",
        outside.join(", ")
    );
    [
        ("flake.lock", &request.flake_lock),
        ("the derivation", &request.derivation_json),
    ]
    .iter()
    .try_for_each(|(name, json)| {
        serde_json::from_slice::<Value>(json)
            .map(drop)
            .with_context(|| format!("{name} is not valid JSON"))
    })?;
    let text = |name: &str| info.get(name).and_then(Value::as_str).unwrap_or_default();
    Ok(NixOutputOrigin {
        locked_ref: request.locked_ref.clone(),
        flake_lock_sha256: sha256(&request.flake_lock),
        attribute: request.attribute.clone(),
        realized: NixRealizedOutput {
            system: request.system.clone(),
            output: request.output.clone(),
            derivation_json_sha256: sha256(&request.derivation_json),
            store_path: store_path.clone(),
            nar_hash: text("narHash").to_owned(),
            nar_size: info
                .get("narSize")
                .and_then(Value::as_u64)
                .unwrap_or_default(),
            references: Vec::new(),
            signatures: strings(&info, &["signatures", "sigs"])?,
            nix_version: request.nix_version.clone(),
            store_info_json_version: request.store_info_json_version,
        },
    })
}

fn readme(package: &NixPackageIdentity) -> String {
    format!(
        "# `{}/{}@{}`\n\nThis package was made from one finished Nix output that needs no other \
         files of the Nix store. It does not need Nix to install or run. The full record of its \
         origin is published beside the archive.\n",
        package.org, package.name, package.version
    )
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn check_hash(name: &str, bytes: &[u8], expected: &str) -> Result<()> {
    ensure!(
        sha256(bytes) == expected,
        "the SHA-256 of the {name} does not match"
    );
    Ok(())
}

fn pretty(value: &impl serde::Serialize) -> Result<Vec<u8>> {
    Ok(format!("{}\n", serde_json::to_string_pretty(value)?).into_bytes())
}

/// Read a file, never through a link in its place.
fn read_regular(path: &Path) -> Result<Vec<u8>> {
    let read = || {
        ensure!(
            fs::symlink_metadata(path)?.is_file(),
            "it is not a regular file"
        );
        Ok(fs::read(path)?)
    };
    read().with_context(|| format!("read {}", path.display()))
}

fn check_target(path: &Path, force: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(found) if !found.is_file() => bail!("{} is not a regular file", path.display()),
        Ok(_) if !force => bail!("{} exists; --force replaces it", path.display()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("look at {}", path.display())),
    }
}

/// Write a file under another name first, so that it is never half written.
fn write(path: &Path, bytes: &[u8], force: bool) -> Result<()> {
    let folder = path.parent().context("the file has no folder")?;
    let file = NamedTempFile::new_in(folder)?;
    file.as_file().write_all(bytes)?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    file.as_file().sync_all()?;
    if force {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    Ok(())
}
