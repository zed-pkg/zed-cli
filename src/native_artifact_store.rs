//! Hardened normalization of audited native-registry artifacts into Zed's
//! canonical `pkg/` store shape.
//!
//! This path is deliberately separate from `Store::add_artifact`: canonical
//! Zed artifacts must continue to carry their own `pkg/` root. Native package
//! archives use ecosystem-specific roots, so a caller that has independently
//! established an audited native source may opt into this normalizer.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use zed_interfaces::other_registry::decode_other_registry_name;
use zed_interfaces::paths::STORE_PKG_DIR;
use zed_interfaces::registry::VersionMetadata;
use zed_lock::{LockClass, LockManager, LockRequest};

use crate::names::Named;
use crate::native_artifact_source::NativeArtifactSource;
use crate::store::{Store, require_sha256};

const DEFAULT_MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 200_000;
/// Real gems have about five: the package, its metadata, and signatures.
const MAX_GEM_MEMBERS: usize = 64;
const COPY_BUFFER_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeArtifactLayout {
    /// The archive already has exactly one top-level `pkg/` directory.
    CanonicalPkg,
    /// Every entry is beneath one top-level directory; strip that directory.
    SingleRoot,
    /// Preserve the archive root and place all top-level entries below `pkg/`.
    ArchiveRoot,
}

/// What to do with the folder that an archive keeps its files in.
enum ArchiveRoot {
    Keep,
    /// Leave out the top folder if it is the only one.
    StripSingle,
    /// Leave out exactly this folder, which every file must be in.
    Strip(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeArtifactResult {
    pub package_dir: PathBuf,
    pub layout: NativeArtifactLayout,
    pub entries: usize,
    pub unpacked_bytes: u64,
}

pub(crate) fn add_native_artifact(
    store: &Store,
    archive: &Path,
    expected_sha256: &str,
) -> Result<NativeArtifactResult> {
    add_native_archive_artifact(store, archive, expected_sha256, ArchiveRoot::StripSingle)
}

/// Materialize an artifact only after the caller has classified its exact
/// download URL as one of the protocol-audited native sources.
///
/// The source decides the filesystem policy. We never infer permission from
/// archive shape: NuGet and Python ZIP layouts retain their roots, known
/// source-distribution wrappers may be stripped, and JVM JARs remain JAR
/// files instead of being exploded into a class tree.
pub(crate) fn add_audited_native_artifact(
    store: &Store,
    archive: &Path,
    metadata: &VersionMetadata,
    source: NativeArtifactSource,
) -> Result<PathBuf> {
    let package_dir = match source {
        NativeArtifactSource::RubyGems => {
            add_native_archive(
                store,
                archive,
                &metadata.sha256,
                ArchiveRoot::Keep,
                extract_gem,
            )?
            .package_dir
        }
        NativeArtifactSource::MavenCentral | NativeArtifactSource::Clojars => {
            add_native_file_artifact(store, archive, metadata, "jar")?
        }
        NativeArtifactSource::NuGet => {
            add_native_archive_artifact(store, archive, &metadata.sha256, ArchiveRoot::Keep)?
                .package_dir
        }
        NativeArtifactSource::PyPi => {
            let root = if metadata.download_url.ends_with(".tar.gz") {
                ArchiveRoot::StripSingle
            } else {
                ArchiveRoot::Keep
            };
            add_native_archive_artifact(store, archive, &metadata.sha256, root)?.package_dir
        }
        NativeArtifactSource::Npm
        | NativeArtifactSource::CratesIo
        | NativeArtifactSource::Hackage
        | NativeArtifactSource::Cpan
        | NativeArtifactSource::Cran
        | NativeArtifactSource::Jsr
        | NativeArtifactSource::PackagistGithub => {
            add_native_archive_artifact(store, archive, &metadata.sha256, ArchiveRoot::StripSingle)?
                .package_dir
        }
        NativeArtifactSource::GoProxy => {
            // Go puts every file below `<module>@<version>/`, and the module
            // name has slashes of its own.
            let module = decode_other_registry_name(&metadata.wire_name())
                .unwrap_or_else(|| metadata.wire_name().to_string());
            let root = ArchiveRoot::Strip(format!("{module}@{}", metadata.version));
            add_native_archive_artifact(store, archive, &metadata.sha256, root)?.package_dir
        }
        NativeArtifactSource::TerraformModule => {
            // The address ends in the full commit id, and GitHub writes the
            // commit it packed into the archive.
            let wanted = metadata.download_url.rsplit('/').next().unwrap_or("");
            let packed = archived_commit(archive)?;
            if packed.as_deref() != Some(wanted) {
                bail!(
                    "the archive at {} was made from commit {}, not the one in its address",
                    metadata.download_url,
                    packed.as_deref().unwrap_or("(none given)")
                );
            }
            add_native_archive_artifact(store, archive, &metadata.sha256, ArchiveRoot::StripSingle)?
                .package_dir
        }
    };
    Ok(package_dir)
}

fn add_native_archive_artifact(
    store: &Store,
    archive: &Path,
    expected_sha256: &str,
    root: ArchiveRoot,
) -> Result<NativeArtifactResult> {
    let extract = extract_native_archive;
    add_native_archive(store, archive, expected_sha256, root, extract)
}

fn add_native_archive(
    store: &Store,
    archive: &Path,
    expected_sha256: &str,
    root: ArchiveRoot,
    extract: impl FnOnce(&Path, &Path) -> Result<ExtractionStats>,
) -> Result<NativeArtifactResult> {
    require_sha256(expected_sha256)?;
    verify_sha256(archive, expected_sha256)?;

    if store.has(expected_sha256) {
        touch_last_used(store, expected_sha256);
        return Ok(NativeArtifactResult {
            package_dir: store.pkg_dir(expected_sha256),
            layout: NativeArtifactLayout::CanonicalPkg,
            entries: 0,
            unpacked_bytes: 0,
        });
    }

    let lock_path = store
        .home()
        .join("locks")
        .join(format!("native-{expected_sha256}.lock"));
    let _lock = LockManager::global().acquire_blocking(
        LockRequest::exclusive(&lock_path)
            .operation(format!("native artifact extraction of {expected_sha256}"))
            .class(LockClass::Artifact)
            .queue_same_process(),
    )?;

    if store.has(expected_sha256) {
        touch_last_used(store, expected_sha256);
        return Ok(NativeArtifactResult {
            package_dir: store.pkg_dir(expected_sha256),
            layout: NativeArtifactLayout::CanonicalPkg,
            entries: 0,
            unpacked_bytes: 0,
        });
    }

    let entry = store.entry_dir(expected_sha256);
    let parent = entry.parent().context("native store entry has a parent")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    let raw = staging.path().join("raw");
    fs::create_dir(&raw)?;

    let stats = extract(archive, &raw)?;
    let layout = normalize_root(&raw, staging.path(), &root)?;
    let package_dir = staging.path().join(STORE_PKG_DIR);
    if !package_dir.is_dir() {
        bail!("native artifact normalization did not produce `{STORE_PKG_DIR}/`");
    }
    if raw.exists() {
        fs::remove_dir_all(&raw)?;
    }

    let staging_path = staging.keep();
    match fs::rename(&staging_path, &entry) {
        Ok(()) => {}
        Err(_) if entry.exists() => {
            let _ = fs::remove_dir_all(&staging_path);
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_path);
            return Err(error).with_context(|| {
                format!("publishing native artifact store entry {}", entry.display())
            });
        }
    }

    touch_last_used(store, expected_sha256);
    Ok(NativeArtifactResult {
        package_dir: store.pkg_dir(expected_sha256),
        layout,
        entries: stats.entries,
        unpacked_bytes: stats.unpacked_bytes,
    })
}

fn add_native_file_artifact(
    store: &Store,
    archive: &Path,
    metadata: &VersionMetadata,
    extension: &str,
) -> Result<PathBuf> {
    require_sha256(&metadata.sha256)?;
    verify_sha256(archive, &metadata.sha256)?;
    if store.has(&metadata.sha256) {
        touch_last_used(store, &metadata.sha256);
        return Ok(store.pkg_dir(&metadata.sha256));
    }

    let lock_path = store
        .home()
        .join("locks")
        .join(format!("native-{}.lock", metadata.sha256));
    let _lock = LockManager::global().acquire_blocking(
        LockRequest::exclusive(&lock_path)
            .operation(format!(
                "native file materialization of {}",
                metadata.sha256
            ))
            .class(LockClass::Artifact)
            .queue_same_process(),
    )?;
    if store.has(&metadata.sha256) {
        touch_last_used(store, &metadata.sha256);
        return Ok(store.pkg_dir(&metadata.sha256));
    }

    let entry = store.entry_dir(&metadata.sha256);
    let parent = entry.parent().context("native store entry has a parent")?;
    fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    let package_dir = staging.path().join(STORE_PKG_DIR);
    fs::create_dir(&package_dir)?;

    // The name the registry gives the file, such as `commons-lang3-3.14.0.jar`.
    // Build tools read the version from it.
    let filename = metadata.download_url.rsplit('/').next().unwrap_or("");
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "._+-".contains(c);
    if filename.starts_with('.')
        || !filename.chars().all(is_plain)
        || !filename.ends_with(&format!(".{extension}"))
    {
        bail!("native file artifact produced an unsafe filename");
    }
    fs::copy(archive, package_dir.join(filename))?;

    let staging_path = staging.keep();
    match fs::rename(&staging_path, &entry) {
        Ok(()) => {}
        Err(_) if entry.exists() => {
            let _ = fs::remove_dir_all(&staging_path);
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging_path);
            return Err(error).with_context(|| {
                format!("publishing native file store entry {}", entry.display())
            });
        }
    }

    touch_last_used(store, &metadata.sha256);
    Ok(store.pkg_dir(&metadata.sha256))
}

#[derive(Debug, Clone, Copy)]
struct ExtractionStats {
    entries: usize,
    unpacked_bytes: u64,
}

fn max_unpacked_bytes() -> u64 {
    std::env::var("ZED_PKG_MAX_UNPACKED_BYTES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_MAX_UNPACKED_BYTES)
}

fn verify_sha256(path: &Path, expected_sha256: &str) -> Result<()> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("opening native artifact {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; COPY_BUFFER_BYTES];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected_sha256 {
        bail!(
            "native artifact hash mismatch: expected {expected_sha256}, got {actual} ({})",
            path.display()
        );
    }
    Ok(())
}

fn extract_native_archive(archive: &Path, destination: &Path) -> Result<ExtractionStats> {
    let mut file = fs::File::open(archive)?;
    let mut magic = [0_u8; 4];
    let read = file.read(&mut magic)?;
    file.rewind()?;

    if read >= 2 && magic[..2] == [0x1f, 0x8b] {
        return extract_tar_gz(file, destination);
    }
    if read == 4 && magic == [b'P', b'K', 0x03, 0x04] {
        return extract_zip(file, destination);
    }
    bail!(
        "unsupported native artifact format in {}; expected gzip-compressed tar or zip",
        archive.display()
    )
}

/// A gem is a tar file with the package in `data.tar.gz`, next to its metadata
/// and checksums.
fn extract_gem(archive: &Path, destination: &Path) -> Result<ExtractionStats> {
    // The caller made this folder for us, and nothing else is beside it.
    let payload = destination.with_file_name("data.tar.gz");
    let mut found = false;
    let mut gem = tar::Archive::new(fs::File::open(archive)?);
    for (index, member) in gem.entries()?.enumerate() {
        let mut member = member?;
        if index >= MAX_GEM_MEMBERS {
            bail!("a gem has more than {MAX_GEM_MEMBERS} members");
        }
        if member.path()? != Path::new("data.tar.gz") {
            continue;
        }
        if found || !member.header().entry_type().is_file() {
            bail!("a gem must hold one regular file named `data.tar.gz`");
        }
        std::io::copy(&mut member, &mut fs::File::create(&payload)?)?;
        found = true;
    }
    if !found {
        bail!("the gem has no `data.tar.gz`");
    }
    let stats = extract_tar_gz(fs::File::open(&payload)?, destination)?;
    fs::remove_file(&payload)?;
    Ok(stats)
}

/// The commit in a `git archive` tarball, if the archive names one.
fn archived_commit(archive: &Path) -> Result<Option<String>> {
    let mut tar = tar::Archive::new(GzDecoder::new(fs::File::open(archive)?));
    match tar.entries()?.next() {
        Some(first) => git_archive_commit(&mut first?),
        None => Ok(None),
    }
}

/// Reads the global header that `git archive` puts first. It holds the commit
/// id as a comment and nothing else. Any other content could change how the
/// entries after it are read, so it does not count.
fn git_archive_commit<R: Read>(entry: &mut tar::Entry<'_, R>) -> Result<Option<String>> {
    if !entry.header().entry_type().is_pax_global_extensions() {
        return Ok(None);
    }
    let mut record = Vec::new();
    entry.by_ref().take(64).read_to_end(&mut record)?;
    // "52 comment=" and a newline around a 40-character id.
    let commit = record
        .strip_prefix(b"52 comment=")
        .and_then(|rest| rest.strip_suffix(b"\n"))
        .filter(|id| id.len() == 40)
        .filter(|id| id.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
    Ok(commit.map(|id| String::from_utf8_lossy(id).into_owned()))
}

fn extract_tar_gz(file: fs::File, destination: &Path) -> Result<ExtractionStats> {
    let decoder = GzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    let mut entries = 0_usize;
    let mut unpacked_bytes = 0_u64;

    for item in archive.entries()? {
        let mut item = item?;
        entries = entries
            .checked_add(1)
            .context("native tar entry count overflow")?;
        if entries > MAX_ARCHIVE_ENTRIES {
            bail!("native artifact has more than {MAX_ARCHIVE_ENTRIES} entries");
        }

        let entry_type = item.header().entry_type();
        if entries == 1 && git_archive_commit(&mut item)?.is_some() {
            continue;
        }
        if !(entry_type.is_file() || entry_type.is_dir()) {
            bail!("native tar contains a link or special filesystem entry");
        }
        let path = item.path()?.into_owned();
        let relative = safe_relative_path(&path)?;
        if relative.as_os_str().is_empty() {
            continue;
        }

        if entry_type.is_dir() {
            fs::create_dir_all(destination.join(relative))?;
            continue;
        }

        let size = item.size();
        unpacked_bytes = unpacked_bytes
            .checked_add(size)
            .context("native tar expanded size overflow")?;
        if unpacked_bytes > max_unpacked_bytes() {
            bail!("native artifact exceeds maximum unpacked byte limit");
        }

        let output = destination.join(relative);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut target = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .with_context(|| format!("creating native tar entry {}", output.display()))?;
        std::io::copy(&mut item, &mut target)?;
        set_executable_if_requested(&output, item.header().mode().unwrap_or(0))?;
    }

    Ok(ExtractionStats {
        entries,
        unpacked_bytes,
    })
}

fn extract_zip<R: Read + Seek>(reader: R, destination: &Path) -> Result<ExtractionStats> {
    let mut archive = zip::ZipArchive::new(reader)?;
    if archive.len() > MAX_ARCHIVE_ENTRIES {
        bail!("native artifact has more than {MAX_ARCHIVE_ENTRIES} entries");
    }

    let mut unpacked_bytes = 0_u64;
    for index in 0..archive.len() {
        let mut item = archive.by_index(index)?;
        if is_zip_symlink_or_special(item.unix_mode()) {
            bail!("native zip contains a link or special filesystem entry");
        }
        let enclosed = item
            .enclosed_name()
            .context("native zip entry escapes the archive root")?
            .to_path_buf();
        let relative = safe_relative_path(&enclosed)?;
        if relative.as_os_str().is_empty() {
            continue;
        }

        let output = destination.join(relative);
        if item.is_dir() {
            fs::create_dir_all(&output)?;
            continue;
        }
        if !item.is_file() {
            bail!("native zip contains an unsupported entry type");
        }

        unpacked_bytes = unpacked_bytes
            .checked_add(item.size())
            .context("native zip expanded size overflow")?;
        if unpacked_bytes > max_unpacked_bytes() {
            bail!("native artifact exceeds maximum unpacked byte limit");
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut target = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output)
            .with_context(|| format!("creating native zip entry {}", output.display()))?;
        std::io::copy(&mut item, &mut target)?;
        set_executable_if_requested(&output, item.unix_mode().unwrap_or(0))?;
    }

    Ok(ExtractionStats {
        entries: archive.len(),
        unpacked_bytes,
    })
}

fn normalize_root(raw: &Path, staging: &Path, root: &ArchiveRoot) -> Result<NativeArtifactLayout> {
    if let ArchiveRoot::Strip(root) = root {
        strip_known_root(raw, root)?;
        fs::rename(raw, staging.join(STORE_PKG_DIR))?;
        return Ok(NativeArtifactLayout::SingleRoot);
    }
    let mut top_level = fs::read_dir(raw)?
        .map(|entry| entry.map(|value| value.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    top_level.sort();
    if top_level.is_empty() {
        bail!("native artifact is empty");
    }

    if top_level.len() == 1
        && top_level[0]
            .file_name()
            .is_some_and(|name| name == STORE_PKG_DIR)
        && top_level[0].is_dir()
    {
        fs::rename(&top_level[0], staging.join(STORE_PKG_DIR))?;
        return Ok(NativeArtifactLayout::CanonicalPkg);
    }

    let package = staging.join(STORE_PKG_DIR);
    fs::create_dir(&package)?;

    if matches!(root, ArchiveRoot::StripSingle) && top_level.len() == 1 && top_level[0].is_dir() {
        move_directory_contents(&top_level[0], &package)?;
        return Ok(NativeArtifactLayout::SingleRoot);
    }

    for path in top_level {
        let name = path
            .file_name()
            .context("native archive top-level entry has a file name")?;
        fs::rename(&path, package.join(name))?;
    }
    Ok(NativeArtifactLayout::ArchiveRoot)
}

/// Moves what is below `root` up to `raw`. Anything beside that folder means
/// the archive isn't the package it should be.
fn strip_known_root(raw: &Path, root: &str) -> Result<()> {
    let root = safe_relative_path(Path::new(root))?;
    let mut folder = raw.to_path_buf();
    for part in root.components() {
        let names = fs::read_dir(&folder)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<Vec<_>>>()?;
        if names != [part.as_os_str()] {
            bail!("the archive has files outside `{}`", root.display());
        }
        folder.push(part);
    }
    // Moved out first: the package may hold a folder named like the root.
    let inner = raw.with_file_name("inner");
    fs::rename(&folder, &inner)?;
    fs::remove_dir_all(raw)?;
    fs::rename(&inner, raw)?;
    Ok(())
}

fn move_directory_contents(source: &Path, destination: &Path) -> Result<()> {
    let mut entries = fs::read_dir(source)?
        .map(|entry| entry.map(|value| value.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .context("native archive root entry has a file name")?;
        fs::rename(&path, destination.join(name))?;
    }
    fs::remove_dir(source)?;
    Ok(())
}

fn safe_relative_path(path: &Path) -> Result<PathBuf> {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => output.push(value),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!(
                    "native artifact contains an unsafe path: {}",
                    path.display()
                );
            }
        }
    }
    Ok(output)
}

fn is_zip_symlink_or_special(mode: Option<u32>) -> bool {
    let Some(mode) = mode else {
        return false;
    };
    let file_type = mode & 0o170000;
    file_type != 0 && file_type != 0o100000 && file_type != 0o040000
}

#[cfg(unix)]
fn set_executable_if_requested(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if mode & 0o111 == 0 {
        return Ok(());
    }
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn set_executable_if_requested(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

fn touch_last_used(store: &Store, sha256: &str) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let _ = fs::write(
        store.entry_dir(sha256).join(".last-used"),
        stamp.to_string(),
    );
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zed_interfaces::other_registry::encode_other_registry_name;

    use super::*;

    fn digest(path: &Path) -> String {
        let bytes = fs::read(path).unwrap();
        hex::encode(Sha256::digest(bytes))
    }

    fn write_tar_gz(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(encoder);
        for (name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, *name, *bytes).unwrap();
        }
        let encoder = tar.into_inner().unwrap();
        encoder.finish().unwrap();
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o644);
        for (name, bytes) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn strips_one_native_archive_root_without_changing_store_identity() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("npm.tgz");
        write_tar_gz(
            &archive,
            &[
                ("package/package.json", br#"{"name":"demo"}"#),
                ("package/index.js", b"ok"),
            ],
        );
        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        let result = add_native_artifact(&store, &archive, &sha).unwrap();
        assert_eq!(result.layout, NativeArtifactLayout::SingleRoot);
        assert_eq!(
            fs::read_to_string(result.package_dir.join("index.js")).unwrap(),
            "ok"
        );
        assert!(result.package_dir.join("package.json").is_file());
        assert_eq!(store.entry_dir(&sha).file_name().unwrap(), sha.as_str());
    }

    /// A tarball as `git archive` and GitHub write it.
    fn write_git_archive(path: &Path, global: &[u8]) {
        let file = fs::File::create(path).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_ustar();
        header.set_entry_type(tar::EntryType::XGlobalHeader);
        header.set_size(global.len() as u64);
        tar.append_data(&mut header, "pax_global_header", global)
            .unwrap();
        let mut dir = tar::Header::new_ustar();
        dir.set_entry_type(tar::EntryType::Directory);
        dir.set_mode(0o775);
        dir.set_size(0);
        tar.append_data(&mut dir, "module-abc/", std::io::empty())
            .unwrap();
        let mut main = tar::Header::new_ustar();
        main.set_mode(0o664);
        main.set_size(2);
        tar.append_data(&mut main, "module-abc/main.tf", &b"ok"[..])
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();
    }

    fn terraform_metadata(archive: &Path, commit: &str) -> VersionMetadata {
        serde_json::from_value(serde_json::json!({
            "org": "terraform",
            "name": "acme--module--aws",
            "version": "1.0.0",
            "sha256": digest(archive),
            "size": 1,
            "format": "tar.gz",
            "vcs_tag": "v1.0.0",
            "vcs_commit": commit,
            "published_at": "2026-12-31T00:00:00Z",
            "download_url":
                format!("https://codeload.github.com/acme/module/tar.gz/{commit}"),
        }))
        .unwrap()
    }

    #[test]
    fn a_terraform_module_installs_only_from_the_commit_in_its_address() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("module.tgz");
        let commit = "b".repeat(40);
        write_git_archive(&archive, format!("52 comment={commit}\n").as_bytes());
        let store = Store::new(&temp.path().join("home"));
        let install = |commit: &str| {
            let metadata = terraform_metadata(&archive, commit);
            let source = crate::native_artifact_source::audited_native_source(&metadata).unwrap();
            add_audited_native_artifact(&store, &archive, &metadata, source)
        };

        let package = install(&commit).unwrap();
        assert_eq!(fs::read_to_string(package.join("main.tf")).unwrap(), "ok");
        assert!(!package.join("pax_global_header").exists());

        // Also once the same bytes are in the store.
        let error = install(&"c".repeat(40)).unwrap_err().to_string();
        assert!(error.contains("not the one in its address"), "{error}");
    }

    #[test]
    fn a_global_header_with_anything_but_a_commit_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let commit = format!("52 comment={}\n", "b".repeat(40));
        for (index, global) in [
            format!("{commit}18 path=../escape\n"),
            "18 path=../escape\n".to_string(),
            format!("52 comment={}\n", "B".repeat(40)),
            String::new(),
        ]
        .iter()
        .enumerate()
        {
            let archive = temp.path().join(format!("{index}.tgz"));
            write_git_archive(&archive, global.as_bytes());
            let store = Store::new(&temp.path().join("home"));
            let error = add_native_artifact(&store, &archive, &digest(&archive)).unwrap_err();
            assert!(error.to_string().contains("special filesystem entry"));
        }
    }

    #[test]
    fn wraps_flat_jar_or_nupkg_layout_under_pkg() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("artifact.zip");
        write_zip(
            &archive,
            &[
                ("META-INF/MANIFEST.MF", b"manifest"),
                ("demo.class", b"class"),
            ],
        );
        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        let result = add_native_artifact(&store, &archive, &sha).unwrap();
        assert_eq!(result.layout, NativeArtifactLayout::ArchiveRoot);
        assert!(result.package_dir.join("META-INF/MANIFEST.MF").is_file());
        assert!(result.package_dir.join("demo.class").is_file());
    }

    #[test]
    fn preserves_an_already_canonical_pkg_root() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("canonical.tgz");
        write_tar_gz(&archive, &[("pkg/file.txt", b"hello")]);
        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        let result = add_native_artifact(&store, &archive, &sha).unwrap();
        assert_eq!(result.layout, NativeArtifactLayout::CanonicalPkg);
        assert_eq!(
            fs::read_to_string(result.package_dir.join("file.txt")).unwrap(),
            "hello"
        );
    }

    #[test]
    fn rejects_path_traversal_before_publication() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("bad.tgz");
        let file = fs::File::create(&archive).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut tar = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        // tar crate itself rejects traversal on normal append paths; write a
        // raw GNU header name to ensure our extraction boundary sees it.
        header.as_mut_bytes()[0..11].copy_from_slice(b"../evil.txt");
        header.set_cksum();
        tar.append(&header, &b"bad"[..]).unwrap();
        let encoder = tar.into_inner().unwrap();
        encoder.finish().unwrap();

        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        assert!(add_native_artifact(&store, &archive, &sha).is_err());
        assert!(!store.has(&sha));
    }

    #[test]
    fn rejects_hash_mismatch_before_extraction() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("artifact.zip");
        write_zip(&archive, &[("package/file.txt", b"hello")]);
        let store = Store::new(&temp.path().join("home"));
        assert!(add_native_artifact(&store, &archive, &"0".repeat(64)).is_err());
    }

    #[test]
    fn rejects_zip_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("symlink.zip");
        let file = fs::File::create(&archive).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        // FileOptions::unix_permissions deliberately removes the file-type
        // bits. A start_file() entry with 0o120777 is still a regular file,
        // so it cannot exercise the extractor's link rejection. Use the
        // writer's real symlink API and verify the encoded ZIP metadata.
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o777);
        zip.add_symlink("package/link", "../outside", options)
            .unwrap();
        zip.finish().unwrap();

        let mut encoded = zip::ZipArchive::new(fs::File::open(&archive).unwrap()).unwrap();
        let link = encoded.by_name("package/link").unwrap();
        assert_eq!(link.unix_mode().unwrap_or(0) & 0o170000, 0o120000);
        drop(link);
        drop(encoded);

        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        let error = add_native_artifact(&store, &archive, &sha).unwrap_err();
        assert!(
            format!("{error:#}").contains("link or special filesystem entry"),
            "expected real ZIP link rejection: {error:#}"
        );
        assert!(!store.has(&sha));
    }

    #[test]
    fn rejects_unsupported_container_magic() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("artifact.gem");
        fs::write(&archive, b"not a zip or gzip tar").unwrap();
        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        assert!(add_native_artifact(&store, &archive, &sha).is_err());
    }

    #[test]
    fn top_level_entries_are_deterministic() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("flat.zip");
        write_zip(&archive, &[("b.txt", b"b"), ("a.txt", b"a")]);
        let sha = digest(&archive);
        let store = Store::new(&temp.path().join("home"));
        let result = add_native_artifact(&store, &archive, &sha).unwrap();
        let names = fs::read_dir(result.package_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect::<BTreeSet<_>>();
        assert_eq!(
            names,
            BTreeSet::from(["a.txt".to_string(), "b.txt".to_string()])
        );
    }
    fn metadata(url: &str, name: &str, version: &str, sha256: String) -> VersionMetadata {
        VersionMetadata {
            org: "native".to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            version: version.to_string(),
            sha256,
            size: 1,
            format: Default::default(),
            vcs_tag: format!("v{version}"),
            vcs_commit: None,
            download_url: url.to_string(),
            published_at: "2026-01-01T00:00:00Z".to_string(),
            yanked: false,
            mirrors: Vec::new(),
            signatures: Vec::new(),
            registry_received_at: None,
            owner_id: None,
        }
    }

    #[test]
    fn audited_npm_strips_package_wrapper() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("npm.tgz");
        write_tar_gz(&archive, &[("package/index.js", b"ok")]);
        let sha = digest(&archive);
        let meta = metadata(
            "https://registry.npmjs.org/demo/-/demo-1.0.0.tgz",
            "demo",
            "1.0.0",
            sha,
        );
        let store = Store::new(&temp.path().join("home"));
        let package =
            add_audited_native_artifact(&store, &archive, &meta, NativeArtifactSource::Npm)
                .unwrap();
        assert!(package.join("index.js").is_file());
        assert!(!package.join("package").exists());
    }

    #[test]
    fn audited_nuget_preserves_single_directory_as_package_content() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("demo.nupkg");
        write_zip(&archive, &[("lib/net8.0/demo.dll", b"dll")]);
        let sha = digest(&archive);
        let meta = metadata(
            "https://api.nuget.org/v3-flatcontainer/demo/1.0.0/demo.1.0.0.nupkg",
            "demo",
            "1.0.0",
            sha,
        );
        let store = Store::new(&temp.path().join("home"));
        let package =
            add_audited_native_artifact(&store, &archive, &meta, NativeArtifactSource::NuGet)
                .unwrap();
        assert!(package.join("lib/net8.0/demo.dll").is_file());
        assert!(!package.join("net8.0/demo.dll").exists());
    }

    fn write_gem(path: &Path, members: &[(&str, &[u8])]) {
        let mut gem = tar::Builder::new(fs::File::create(path).unwrap());
        for (name, bytes) in members {
            let mut header = tar::Header::new_ustar();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o444);
            gem.append_data(&mut header, name, *bytes).unwrap();
        }
        gem.finish().unwrap();
    }

    #[test]
    fn a_gem_installs_what_is_in_its_data_archive() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data.tar.gz");
        // A single folder is the package's own, not a wrapper around it.
        write_tar_gz(&data, &[("lib/demo.rb", b"ok")]);
        let data = fs::read(data).unwrap();
        let add = |members: &[(&str, &[u8])]| {
            let archive = temp.path().join("demo.gem");
            write_gem(&archive, members);
            let url = "https://rubygems.org/downloads/demo-1.0.0.gem";
            let meta = metadata(url, "demo", "1.0.0", digest(&archive));
            let store = Store::new(&temp.path().join("home"));
            add_audited_native_artifact(&store, &archive, &meta, NativeArtifactSource::RubyGems)
        };
        let package = add(&[("metadata.gz", b"meta"), ("data.tar.gz", &data)]).unwrap();
        assert!(package.join("lib/demo.rb").is_file());
        assert!(!package.join("metadata.gz").exists());
        assert!(!package.with_file_name("data.tar.gz").exists());

        assert!(add(&[("metadata.gz", b"meta")]).is_err());
        assert!(add(&[("data.tar.gz", &data), ("data.tar.gz", &data)]).is_err());
        assert!(add(&vec![("metadata.gz", b"".as_slice()); MAX_GEM_MEMBERS + 1]).is_err());
    }

    #[test]
    fn a_go_module_loses_exactly_its_own_folder() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("module.zip");
        let add = |files: &[(&str, &[u8])]| {
            write_zip(&archive, files);
            let meta = metadata(
                "https://proxy.golang.org/example.com/!acme/demo/@v/v1.0.0.zip",
                &encode_other_registry_name("example.com/Acme/demo").unwrap(),
                "v1.0.0",
                digest(&archive),
            );
            let store = Store::new(&temp.path().join("home"));
            add_audited_native_artifact(&store, &archive, &meta, NativeArtifactSource::GoProxy)
        };
        // The module's only folder stays, whatever its name.
        let inner = "example.com/Acme/demo@v1.0.0/example.com/demo.go";
        let package = add(&[(inner, b"package demo")]).unwrap();
        assert!(package.join("example.com/demo.go").is_file());

        assert!(add(&[(inner, b"a"), ("example.com/other.go", b"b")]).is_err());
        assert!(add(&[("example.com/Acme/demo@v1.0.1/demo.go", b"c")]).is_err());
    }

    #[test]
    fn audited_maven_keeps_jar_as_file() {
        let temp = tempfile::tempdir().unwrap();
        let archive = temp.path().join("demo.jar");
        write_zip(
            &archive,
            &[
                ("META-INF/MANIFEST.MF", b"manifest"),
                ("Demo.class", b"class"),
            ],
        );
        let sha = digest(&archive);
        let meta = metadata(
            "https://repo1.maven.org/maven2/com/acme/demo/1.0.0/demo-1.0.0.jar",
            &encode_other_registry_name("com.acme:demo").unwrap(),
            "1.0.0",
            sha,
        );
        let store = Store::new(&temp.path().join("home"));
        let package = add_audited_native_artifact(
            &store,
            &archive,
            &meta,
            NativeArtifactSource::MavenCentral,
        )
        .unwrap();
        assert!(package.join("demo-1.0.0.jar").is_file());
        assert!(!package.join("META-INF").exists());
    }
}
