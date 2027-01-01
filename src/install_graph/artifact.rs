use super::*;
use crate::names::Named;
use crate::native_artifact_source::{
    NativeArtifactSource, audited_native_source, is_from_other_registry,
};

pub(super) fn worker_loop(
    queue: Arc<TaskQueue>,
    results: mpsc::Sender<FetchMessage>,
    context: crate::mirrored_registry::MirrorContext,
    home: PathBuf,
) {
    let store = Store::new(&home);
    let mut registry: Option<Box<dyn Registry>> = None;

    while let Some(task) = queue.pop() {
        let sequence = task.sequence;
        let key = task.key.clone();
        let message = run_fetch_task(sequence, &key, || -> Result<FetchResult> {
            if registry.is_none() {
                registry = Some(context.open(&context.registry_url)?);
            }
            let registry = registry
                .as_deref()
                .context("recursive install worker has no registry")?;
            prefetch_one(registry, &store, task)
        });
        if results.send(message).is_err() {
            return;
        }
    }
}

/// Convert a task panic into the same sequenced result channel used for normal
/// failures. Without this boundary, the worker would unwind after popping the
/// task, permanently losing that sequence while the coordinator waited for a
/// result that could never arrive.
pub(super) fn run_fetch_task<F>(sequence: usize, key: &str, work: F) -> FetchMessage
where
    F: FnOnce() -> Result<FetchResult>,
{
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|payload| {
            let detail = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic payload");
            Err(anyhow::anyhow!(
                "recursive install worker panicked while processing {} (sequence {}): {}",
                key,
                sequence,
                detail
            ))
        });
    FetchMessage { sequence, result }
}

pub(super) fn prefetch_one(
    registry: &dyn Registry,
    store: &Store,
    task: FetchTask,
) -> Result<FetchResult> {
    let (package_dir, downloaded) = ensure_artifact(registry, store, &task.version)
        .with_context(|| format!("prefetching {}@{}", task.key, task.version.version))?;
    let manifest_path = package_dir.join(MANIFEST_FILE);
    let (dependencies, atto) = if !is_from_other_registry(&task.version) && manifest_path.is_file()
    {
        let manifest = read_manifest(&package_dir).with_context(|| {
            format!(
                "reading dependency manifest for {}@{} from {}",
                task.key,
                task.version.version,
                manifest_path.display()
            )
        })?;
        if manifest.full_name() != task.key || manifest.package.version != task.version.version {
            bail!(
                "artifact manifest declares {}@{} while registry metadata selected {}@{}; refusing transitive dependency expansion",
                manifest.full_name(),
                manifest.package.version,
                task.key,
                task.version.version
            );
        }
        let atto = manifest.package.language == Language::Attolang;
        (manifest.dependencies, atto)
    } else {
        // Keep legacy manifestless artifacts installable as leaves, but never
        // hide a malformed or identity-mismatched manifest when one is present.
        // A package of another registry is a leaf whatever it contains.
        (BTreeMap::new(), false)
    };
    Ok(FetchResult {
        dependencies,
        atto,
        downloaded,
    })
}

/// Acquire one immutable artifact through the shared cache/store path.
///
/// Every caller uses the same blocking per-hash process lock, staged download,
/// integrity check, atomic cache publication, and extraction sequence. This is
/// intentionally crate-visible so the legacy transactional installer cannot
/// bypass recursive-prefetch locking.
pub(crate) fn ensure_artifact(
    registry: &dyn Registry,
    store: &Store,
    version: &VersionMetadata,
) -> Result<(PathBuf, bool)> {
    validate_version_identity(
        version,
        &version.org,
        &version.wire_name(),
        &version.version,
    )?;
    // A Terraform module must come from the commit in its address, also when the
    // store already has these bytes. Only the archive says which commit it is.
    let source = audited_native_source(version);
    let reusable =
        || source != Some(NativeArtifactSource::TerraformModule) && store.has(&version.sha256);
    if reusable() {
        return Ok((store.pkg_dir(&version.sha256), false));
    }

    let _artifact_lock = ArtifactProcessLock::acquire(store.home(), &version.sha256)?;
    if reusable() {
        return Ok((store.pkg_dir(&version.sha256), false));
    }

    let cached = store.cached_artifact(&version.sha256);
    let mut downloaded = false;
    if !cached.is_file() {
        download_atomic(registry, version, &cached)?;
        downloaded = true;
    }

    match add_to_store(store, &cached, version) {
        Ok(package_dir) => Ok((package_dir, downloaded)),
        Err(first_error) if !downloaded => {
            // A killed legacy client may have left a partial cache file. The
            // per-artifact lock makes removal and replacement safe.
            let _ = fs::remove_file(&cached);
            download_atomic(registry, version, &cached)?;
            add_to_store(store, &cached, version)
                .with_context(|| {
                    format!("cached artifact was invalid ({first_error:#}); redownload also failed")
                })
                .map(|package_dir| (package_dir, true))
        }
        Err(error) => Err(error),
    }
}

fn add_to_store(store: &Store, cached: &Path, version: &VersionMetadata) -> Result<PathBuf> {
    if let Some(source) = audited_native_source(version) {
        return crate::native_artifact_store::add_audited_native_artifact(
            store, cached, version, source,
        );
    }
    if is_from_other_registry(version) {
        bail!(
            "`{}` is not an address where {} keeps its packages",
            version.download_url,
            version.org
        );
    }
    store.add_artifact(cached, &version.sha256)
}

fn download_atomic(
    registry: &dyn Registry,
    version: &VersionMetadata,
    cached: &Path,
) -> Result<()> {
    let cache_dir = cached.parent().context("cached artifact has a parent")?;
    fs::create_dir_all(cache_dir)?;
    let staging_dir = tempfile::tempdir_in(cache_dir)?;
    let staged = staging_dir.path().join("artifact.download");
    registry.download(version, &staged)?;

    let (actual_sha256, _) = sha256_file(&staged)?;
    if actual_sha256 != version.sha256 {
        bail!(
            "artifact hash mismatch: expected {}, got {}",
            version.sha256,
            actual_sha256
        );
    }

    if cached.exists() {
        let (cached_sha256, _) = sha256_file(cached)?;
        if cached_sha256 == version.sha256 {
            return Ok(());
        }
        fs::remove_file(cached)?;
    }
    match fs::rename(&staged, cached) {
        Ok(()) => Ok(()),
        Err(error) if cached.is_file() => {
            let (cached_sha256, _) = sha256_file(cached)?;
            if cached_sha256 == version.sha256 {
                Ok(())
            } else {
                Err(error).with_context(|| {
                    format!("publishing downloaded artifact to {}", cached.display())
                })
            }
        }
        Err(error) => Err(error)
            .with_context(|| format!("publishing downloaded artifact to {}", cached.display())),
    }
}

pub(super) use crate::ops::split_key;

pub(super) fn validate_version_identity(
    version: &VersionMetadata,
    expected_org: &str,
    expected_name: &str,
    expected_version: &str,
) -> Result<()> {
    if !version.has_valid_name() {
        bail!(
            "registry returned invalid package identity `{}`; refusing",
            version.key()
        );
    }
    require_sha256(&version.sha256)?;
    if version.org != expected_org
        || version.wire_name() != expected_name
        || version.version != expected_version
    {
        bail!(
            "registry returned `{}@{}` while resolving `{expected_org}/{expected_name}@{expected_version}`; refusing",
            version.key(),
            version.version
        );
    }
    Ok(())
}
