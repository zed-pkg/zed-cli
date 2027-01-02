//! Seals one finished Nix output as an ordinary zed package, and checks such a
//! package. Nix alone resolves and builds; the package needs no Nix to run.
//! See docs/nix-to-zed.md.
mod archive;
mod files;
mod record;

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
    Manifest, NixAdapterRecord, NixInteropArtifact, NixOutputOrigin, NixPackageIdentity,
    NixRealizedOutput,
};

use crate::store::max_unpacked_bytes;
use files::{File, Files};
pub use record::Bridge;
use record::{BRIDGE_SCHEMA, Details, Runtime, STRICT_POLICY, manifest};

const STORE: &str = "/nix/store/";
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
    let source = origin(request)?;
    source.validate()?;
    let revision = request.source_revision.to_ascii_lowercase();
    let details = Details {
        bins: &request.bins,
        description: &request.description,
        license: &request.license,
        repository: &request.repository,
        source_revision: &revision,
    };
    let targets = prepare_targets(request)?;

    let own = files::read(&request.files)?;
    let added = added_files(package, &source, &details, own_names(&own)?)?;
    let files = own
        .into_iter()
        .chain(added.iter().map(|(name, bytes)| plain(name, bytes)))
        .collect();
    let artifact = archive::pack(&files)?;
    let evidence = NixInteropArtifact {
        format: ArtifactFormat::TarGz,
        sha256: sha256(&artifact),
        size: artifact.len() as u64,
    };
    let adapter = NixAdapterRecord::nix_to_zed(package.clone(), source, evidence, STRICT_POLICY)
        .canonical_json_bytes()?;
    let bridge = pretty(&bridge(package, &artifact, &adapter, &added)?)?;
    let checked = check(&bridge, &adapter, |_| Ok(artifact.clone()))?;

    fs::create_dir_all(&request.out_dir)?;
    targets
        .iter()
        .zip([&artifact, &adapter, &bridge])
        .try_for_each(|(path, bytes)| write(path, bytes, request.force))?;
    Ok(checked)
}

/// Check every rule and hash of a sealed package again.
pub fn verify(directory: &Path) -> Result<Bridge> {
    let read = |name: &str| read_regular(&directory.join(name));
    check(&read(BRIDGE)?, &read(ADAPTER)?, read)
}

/// Make everything that follows from the files and the adapter record again,
/// and compare it. `archive` gives the archive of a name.
fn check(
    bridge_json: &[u8],
    adapter: &[u8],
    archive: impl Fn(&str) -> Result<Vec<u8>>,
) -> Result<Bridge> {
    let found: Bridge =
        serde_json::from_slice(bridge_json).with_context(|| format!("{BRIDGE} is not valid"))?;
    check_hash("adapter record", adapter, &found.adapter_sha256)?;
    let record: NixAdapterRecord =
        serde_json::from_slice(adapter).with_context(|| format!("{ADAPTER} is not valid"))?;
    ensure!(
        record.canonical_json_bytes()? == adapter,
        "{ADAPTER} is not in its canonical form"
    );
    let NixAdapterRecord::NixToZed {
        package,
        source,
        artifact: evidence,
        ..
    } = record
    else {
        bail!("{ADAPTER} describes an export from zed to Nix");
    };
    let artifact = archive(&artifact_file(&package)?)?;
    check_hash("archive", &artifact, &evidence.sha256)?;
    ensure!(
        evidence.format == ArtifactFormat::TarGz && evidence.size == artifact.len() as u64,
        "{ADAPTER} describes another archive"
    );

    let added = check_files(&artifact, &package, &source)?;
    ensure!(
        bridge(&package, &artifact, adapter, &added)? == found,
        "{BRIDGE} does not match the other files"
    );
    Ok(found)
}

/// Check the files of an archive, and give those that sealing adds.
fn check_files(
    artifact: &[u8],
    package: &NixPackageIdentity,
    source: &NixOutputOrigin,
) -> Result<Added> {
    let tar = archive::unpack(artifact, max_unpacked_bytes())?;
    let files = archive::read(&tar)?;
    files::check(&files)?;
    let bytes = |name: &str| {
        files
            .get(name)
            .map(|file| file.bytes.as_ref())
            .with_context(|| format!("the archive has no {name}"))
    };
    let manifest = Manifest::parse(std::str::from_utf8(bytes(MANIFEST)?)?)?;
    let runtime: Runtime = serde_json::from_slice(bytes(RUNTIME)?)
        .with_context(|| format!("{RUNTIME} is not valid"))?;
    manifest
        .bin
        .iter()
        .try_for_each(|(name, path)| files::check_binary(&files, name, path))?;

    let details = Details {
        bins: &manifest.bin,
        description: manifest.package.description.as_deref().unwrap_or_default(),
        license: manifest.package.license.as_deref().unwrap_or_default(),
        repository: &manifest.package.repository.url,
        source_revision: &runtime.origin.source_revision,
    };
    check_source(&source.locked_ref, &details)?;
    let own = files
        .iter()
        .filter(|(name, _)| !ADDED.contains(&name.as_str()))
        .map(|(name, file)| (name.clone(), file.clone()))
        .collect();
    let added = added_files(package, source, &details, own_names(&own)?)?;
    added.iter().try_for_each(|(name, bytes)| {
        let (_, expected) = plain(name, bytes);
        ensure!(
            files.get(*name) == Some(&expected),
            "{name} does not match {ADAPTER} and the archive"
        );
        Ok(())
    })?;
    Ok(added)
}

/// The files that sealing adds to the output's own.
type Added = [(&'static str, Vec<u8>); 3];

fn added_files(
    package: &NixPackageIdentity,
    source: &NixOutputOrigin,
    details: &Details,
    names: Vec<String>,
) -> Result<Added> {
    check_source(&source.locked_ref, details)?;
    let runtime = Runtime::new(package, source, details, names);
    Ok([
        (MANIFEST, manifest(package, details)?.into_bytes()),
        (README, readme(package).into_bytes()),
        (RUNTIME, pretty(&runtime)?),
    ])
}

fn plain<'a>(name: &str, bytes: &'a [u8]) -> (String, File<'a>) {
    let file = File {
        executable: false,
        bytes: bytes.into(),
    };
    (name.to_owned(), file)
}

/// The names of the output's own files. `files::check` refuses a name that
/// macOS takes for an added one.
fn own_names(files: &Files) -> Result<Vec<String>> {
    files
        .keys()
        .map(|name| {
            ensure!(
                !ADDED.contains(&name.as_str()),
                "the output has a file {name}, which sealing adds itself"
            );
            Ok(name.clone())
        })
        .collect()
}

fn bridge(
    package: &NixPackageIdentity,
    artifact: &[u8],
    adapter: &[u8],
    added: &Added,
) -> Result<Bridge> {
    let [(_, manifest), _, (_, runtime)] = added;
    Ok(Bridge {
        adapter_file: ADAPTER.to_owned(),
        adapter_sha256: sha256(adapter),
        artifact_file: artifact_file(package)?,
        artifact_sha256: sha256(artifact),
        artifact_size: artifact.len() as u64,
        manifest_sha256: sha256(manifest),
        runtime_projection_sha256: sha256(runtime),
        schema: BRIDGE_SCHEMA.to_owned(),
    })
}

/// The paths of the three files, in the order of writing.
fn prepare_targets(request: &Request) -> Result<[PathBuf; 3]> {
    let artifact = artifact_file(&request.package)?;
    let targets = [&artifact, ADAPTER, BRIDGE].map(|name| request.out_dir.join(name));
    targets
        .iter()
        .try_for_each(|path| check_target(path, request.force))?;
    Ok(targets)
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

fn check_source(locked_ref: &str, details: &Details) -> Result<()> {
    let (repository, revision) = (details.repository, details.source_revision);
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

/// The record of the selected output: in a list, under its path, or under
/// `info` and its name as in versions 2 and 3.
fn path_info(json: &[u8], store_path: &str, version: u32) -> Result<Value> {
    let named = |record: &Value| record.get("path").and_then(Value::as_str) == Some(store_path);
    let short = store_path.strip_prefix(STORE).unwrap_or(store_path);
    let value: Value = serde_json::from_slice(json).context("the path info is not valid JSON")?;
    let found = match &value {
        Value::Array(records) => records.iter().find(|record| named(record)),
        Value::Object(records) => records
            .get(store_path)
            .or_else(|| value.get("info")?.get(short))
            .or_else(|| named(&value).then_some(&value)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    };
    let record = found
        .filter(|record| record.is_object())
        .with_context(|| format!("the path info has no record of {store_path}"))?;
    [&value, record]
        .iter()
        .filter_map(|from| from.get("version"))
        .try_for_each(|found| {
            ensure!(
                found.as_u64() == Some(version.into()),
                "the path info has the JSON version {found}, not {version}"
            );
            Ok(())
        })?;
    Ok(record.clone())
}

/// A list of texts, or of signatures with a key name as in version 3.
fn strings(record: &Value, name: &str) -> Result<Vec<String>> {
    let text = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(fields) => {
            let field = |name| fields.get(name).and_then(Value::as_str);
            Some(format!("{}:{}", field("keyName")?, field("sig")?))
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Array(_) => None,
    };
    match record.get(name) {
        None => Some(Vec::new()),
        Some(value) => value
            .as_array()
            .and_then(|items| items.iter().map(text).collect()),
    }
    .with_context(|| format!("{name} in the path info is not a list of texts"))
}

fn origin(request: &Request) -> Result<NixOutputOrigin> {
    let store_path = &request.store_path;
    let info = path_info(
        &request.path_info,
        store_path,
        request.store_info_json_version,
    )?;
    let outside: Vec<String> = strings(&info, "references")?
        .into_iter()
        .filter(|reference| {
            reference != store_path && Some(reference.as_str()) != store_path.strip_prefix(STORE)
        })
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
    let nar_size = info
        .get("narSize")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    ensure!(
        nar_size <= max_unpacked_bytes(),
        "the output is larger than zed installs"
    );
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
            nar_size,
            references: Vec::new(),
            signatures: [strings(&info, "signatures")?, strings(&info, "sigs")?].concat(),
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
