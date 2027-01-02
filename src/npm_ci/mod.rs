//! Installs the packages of an ordinary npm project from the npm registry,
//! without npm and without running package scripts.
mod archive;
mod bins;
mod cache;
mod config;
mod flags;
mod overrides;
mod place;
mod plan;
mod platform;
mod project;
mod range;
mod registry;
mod stage;
mod tree;

use anyhow::{Context, Result, bail, ensure};
use plan::Plan;
use platform::Platform;
use project::Project;
use registry::{Listings, Registry};
use serde_json::Value;
use std::io::{ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{fs, thread};

const LOCK: &str = "package-lock.json";
const SHRINKWRAP: &str = "npm-shrinkwrap.json";
const MANIFEST_LIMIT: u64 = 4 << 20;
const LOCK_LIMIT: u64 = 256 << 20;
const WORKERS: usize = 16;

fn bounded(input: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "input too large");
    Ok(data)
}

/// Read a regular file, never through a link in its place.
fn read_regular(path: &Path, max: u64) -> Result<Vec<u8>> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        fs::File::from(open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
    };
    #[cfg(not(unix))]
    let file = fs::File::open(path)?;
    ensure!(file.metadata()?.is_file(), "not a regular file");
    bounded(file, max)
}

fn read_object(path: &Path, max: u64) -> Result<Value> {
    let read = || -> Result<Value> {
        let data = read_regular(path, max)?;
        let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data);
        let value: Value = serde_json::from_slice(data)?;
        ensure!(value.is_object(), "expected a JSON object");
        Ok(value)
    };
    read().with_context(|| format!("reading {}", path.display()))
}

fn manifest(path: &Path) -> Result<Value> {
    read_object(path, MANIFEST_LIMIT)
}

fn component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.eq_ignore_ascii_case("node_modules")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-~".contains(&b))
}

fn valid_name(name: &str) -> bool {
    name.len() <= 214
        && (component(name)
            || name
                .strip_prefix('@')
                .and_then(|s| s.split_once('/'))
                .is_some_and(|(a, b)| component(a) && component(b)))
}

/// Apply `work` to every item on a few threads and keep the order.
fn parallel<T: Sync, R: Send>(
    items: &[T],
    work: impl Fn(&T) -> Result<R> + Sync,
) -> Result<Vec<R>> {
    let next = AtomicUsize::new(0);
    let run = || -> Result<Vec<(usize, R)>> {
        std::iter::from_fn(|| {
            let index = next.fetch_add(1, Ordering::Relaxed);
            items.get(index).map(|item| {
                // Stop the other threads early when one fails.
                work(item)
                    .inspect_err(|_| next.store(items.len(), Ordering::Relaxed))
                    .map(|result| (index, result))
            })
        })
        .collect()
    };
    let mut all = thread::scope(|scope| -> Result<Vec<(usize, R)>> {
        let threads: Vec<_> = (0..WORKERS.min(items.len()))
            .map(|_| scope.spawn(run))
            .collect();
        threads
            .into_iter()
            .try_fold(Vec::with_capacity(items.len()), |mut all, thread| {
                let part = thread
                    .join()
                    .map_err(|_| anyhow::anyhow!("an npm worker stopped unexpectedly"))??;
                all.extend(part);
                Ok(all)
            })
    })?;
    all.sort_by_key(|(index, _)| *index);
    Ok(all.into_iter().map(|(_, result)| result).collect())
}

fn supported() -> Result<()> {
    ensure!(
        cfg!(unix),
        "zed installs npm projects only on macOS and Linux"
    );
    Ok(())
}

fn missing(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|error| error.kind() == ErrorKind::NotFound)
}

/// The lock that npm would read, if there is one.
fn lock_file() -> Option<&'static Path> {
    [SHRINKWRAP, LOCK]
        .into_iter()
        .map(Path::new)
        .find(|path| !missing(path))
}

fn unreadable_lock() -> Option<&'static str> {
    ["yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"]
        .into_iter()
        .find(|file| !missing(Path::new(file)))
}

/// Install exactly what the project's lock says.
pub fn install() -> Result<()> {
    let lock = lock_file().context("missing required package-lock.json")?;
    install_locked(&Project::load()?, lock)
}

/// Install the project in the current folder, and lock its versions first when
/// it has no lock yet.
pub fn install_project(frozen: bool) -> Result<()> {
    let project = Project::load()?;
    if let Some(lock) = lock_file() {
        return install_locked(&project, lock);
    }
    if let Some(other) = unreadable_lock() {
        bail!(
            "zed cannot read {other} yet. Use the tool that wrote it, or run `npm install --package-lock-only` to make a package-lock.json"
        );
    }
    ensure!(!frozen, "--frozen needs a package-lock.json");
    stage::check_root()?;
    supported()?;
    let registry = Registry::online()?;
    let bytes = generate(&project, &registry)?;
    ensure!(
        Project::load()? == project,
        "the project changed during resolution"
    );
    write_lock(&bytes)?;
    writeln!(std::io::stderr(), "wrote {LOCK}")?;
    install_locked(&project, Path::new(LOCK))
}

fn install_locked(project: &Project, path: &Path) -> Result<()> {
    supported()?;
    let lock = read_object(path, LOCK_LIMIT)?;
    let platform = Platform::current();
    let plan = Plan::from_lock(project, &lock, &platform)?;
    let report = stage::install(project, &plan, &Registry::for_downloads()?)?;
    report_install(
        project,
        plan.packages.len(),
        &report.scripts,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

fn report_install(
    project: &Project,
    count: usize,
    scripts: &[String],
    out: &mut impl Write,
    warnings: &mut impl Write,
) -> Result<()> {
    writeln!(
        out,
        "installed {count} npm package{} into node_modules",
        if count == 1 { "" } else { "s" }
    )?;
    if !scripts.is_empty() {
        writeln!(
            warnings,
            "zed did not run the install scripts of {}. If one of them does not work without its script, and you trust it, run `npm rebuild <package>`",
            scripts.join(", ")
        )?;
    }
    let own: Vec<_> = ["preinstall", "install", "postinstall", "prepare"]
        .into_iter()
        .filter(|name| project.root["scripts"][*name].is_string())
        .map(|name| format!("`npm run {name}`"))
        .collect();
    if !own.is_empty() {
        writeln!(
            warnings,
            "zed did not run this project's own install scripts. To run them, use {}",
            own.join(", ")
        )?;
    }
    Ok(())
}

fn generate(project: &Project, registry: &Registry) -> Result<Vec<u8>> {
    let lock = place::lock(project, None, registry)?;
    finish(project, &lock, registry)
}

/// Check a new lock by the rules for existing ones, and get its archives.
fn finish(project: &Project, lock: &Value, registry: &Registry) -> Result<Vec<u8>> {
    let plan = Plan::from_lock(project, lock, &Platform::current())?;
    parallel(&plan.packages, |package| {
        registry
            .archive(package)
            .map(|_| ())
            .with_context(|| format!("{} {}", package.name, package.version))
    })?;
    let mut bytes = serde_json::to_vec_pretty(lock)?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() as u64 <= LOCK_LIMIT,
        "generated package-lock.json is too large"
    );
    Ok(bytes)
}

fn write_lock(bytes: &[u8]) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(".")?;
    file.as_file().write_all(bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    file.as_file().sync_all()?;
    file.persist_noclobber(LOCK)?;
    Ok(())
}

/// Write a new lock for the project in the current folder.
pub fn generate_lock() -> Result<()> {
    supported()?;
    ensure!(lock_file().is_none(), "lock already exists");
    let project = Project::load()?;
    let bytes = generate(&project, &Registry::online()?)?;
    ensure!(
        Project::load()? == project,
        "the project changed during resolution"
    );
    write_lock(&bytes)
}

/// The lock after `project` got new requirements. Packages that are already
/// locked keep their versions.
pub(crate) fn extend_lock(original: &Value, next: &Value, old: Option<&[u8]>) -> Result<Vec<u8>> {
    let previous = old
        .map(|bytes| -> Result<Value> {
            let lock = serde_json::from_slice(bytes)?;
            Plan::from_lock(
                &Project::load_with(original.clone())?,
                &lock,
                &Platform::current(),
            )
            .context("refusing to change existing npm pins")?;
            Ok(lock)
        })
        .transpose()?;
    let project = Project::load_with(next.clone())?;
    let registry = Registry::online()?;
    let lock = place::lock(&project, previous.as_ref(), &registry)?;
    finish(&project, &lock, &registry)
}

#[cfg(test)]
mod tests;
