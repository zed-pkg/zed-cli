//! Builds the new `node_modules` folders beside the old ones, and swaps them in
//! once everything is checked.
use super::bins::{self, Bin, Offer};
use super::plan::{Package, Plan};
use super::project::{Project, folder_manifest};
use super::range::parse_version;
use super::registry::{Listings, Registry};
use super::tree::Slot;
use super::{archive, manifest, missing, parallel};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;

const MARKER: &str = ".zed-npm.json";
const TOTAL_BYTES: u64 = 8 << 30;

pub(super) struct Report {
    /// Packages with install scripts, which zed never runs.
    pub scripts: Vec<String>,
}

/// Where each `node_modules` folder is built.
struct Stage<'a> {
    root: PathBuf,
    owners: BTreeMap<&'a str, PathBuf>,
}

impl Stage<'_> {
    fn path(&self, slot: &str) -> Result<PathBuf> {
        let place = Slot::parse(slot)?.context("not a package")?;
        let owner = self
            .owners
            .get(place.owner)
            .with_context(|| format!("`{slot}` is outside the project's folders"))?;
        let (first, names) = place.names.split_first().context("not a package")?;
        Ok(names.iter().fold(owner.join(first), |path, name| {
            path.join("node_modules").join(name)
        }))
    }
}

/// The folder that holds `node_modules/.bin` for packages next to this holder.
fn bin_folder(stage: &Stage<'_>, holder: &str) -> Result<PathBuf> {
    match stage.owners.get(holder) {
        Some(owner) => Ok(owner.join(".bin")),
        None => Ok(stage.path(holder)?.join("node_modules/.bin")),
    }
}

fn unpack(
    stage: &Stage<'_>,
    registry: &Registry,
    budget: &AtomicU64,
    package: &Package,
) -> Result<(Offer, bool)> {
    let folder = stage.path(&package.slot)?;
    let data = registry.archive(package)?;
    archive::extract(&data, &folder, package, budget)?;
    let own = manifest(&folder.join("package.json"))?;
    let same_version = |found: &str| {
        let plain = |text| {
            parse_version(text).map(|version| semver::Version {
                build: semver::BuildMetadata::EMPTY,
                ..version
            })
        };
        matches!((plain(found), plain(&package.version)), (Ok(a), Ok(b)) if a == b)
    };
    ensure!(
        own["name"] == package.name.as_str() && own["version"].as_str().is_some_and(same_version),
        "the archive holds another package: {} {}",
        own["name"],
        own["version"]
    );
    let offer = Offer {
        slot: package.slot.clone(),
        direct: package.direct,
        bins: offered(&own, &package.name, &folder)?,
    };
    Ok((offer, has_script(&own, &folder)))
}

/// The commands of an unpacked package, ready to run.
fn offered(own: &Value, name: &str, folder: &Path) -> Result<Vec<Bin>> {
    bins::of(own, name)
        .into_iter()
        .try_fold(Vec::new(), |mut ready, bin| {
            let path = folder.join(&bin.file);
            if !path.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
                return Ok(ready);
            }
            if let Some(repaired) = bins::unix_shebang(&fs::read(&path)?) {
                fs::write(&path, repaired)?;
            }
            if bins::prepare(folder, &bin.file)? {
                ready.push(bin);
            }
            Ok(ready)
        })
}

fn has_script(own: &Value, folder: &Path) -> bool {
    let named = ["preinstall", "install", "postinstall"].iter().any(|name| {
        own["scripts"][*name]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    });
    named || (own["gypfile"] != false && folder.join("binding.gyp").exists())
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> Result<()> {
    fs::create_dir_all(link.parent().context("missing parent")?)?;
    std::os::unix::fs::symlink(target, link).with_context(|| format!("linking {}", link.display()))
}

#[cfg(not(unix))]
fn symlink(_: &Path, _: &Path) -> Result<()> {
    anyhow::bail!("npm installs currently require Unix")
}

/// Whether zed may take away what is in a `node_modules` folder: when zed or
/// npm made it, or when it only holds caches of build tools.
fn replaceable(path: &Path, npm_project: bool) -> Result<bool> {
    let Ok(meta) = path.symlink_metadata() else {
        return Ok(true);
    };
    if !meta.is_dir() {
        return Ok(false);
    }
    let has = |file: &str| path.join(file).symlink_metadata().is_ok();
    if has(".modules.yaml") || has(".yarn-integrity") || has(".yarn-state.yml") {
        return Ok(false);
    }
    if npm_project || has(MARKER) || has(".package-lock.json") {
        return Ok(true);
    }
    for entry in fs::read_dir(path)? {
        if !entry?.file_name().to_string_lossy().starts_with('.') {
            return Ok(false);
        }
    }
    Ok(true)
}

fn target(owner: &str) -> PathBuf {
    Path::new(owner).join("node_modules")
}

fn check_target(owner: &str, npm_project: bool) -> Result<()> {
    let path = target(owner);
    ensure!(
        replaceable(&path, npm_project)?,
        "{} was not made by zed or npm. Remove it and run the install again",
        path.display()
    );
    Ok(())
}

/// Refuse early when the project's `node_modules` cannot be replaced.
pub(super) fn check_root() -> Result<()> {
    check_target("", false)
}

fn check_targets(plan: &Plan, project: &Project) -> Result<()> {
    check_root()?;
    let root = target("");
    let npm_project = [MARKER, ".package-lock.json"]
        .iter()
        .any(|file| root.join(file).symlink_metadata().is_ok());
    for owner in plan.owners(project).into_iter().filter(|it| !it.is_empty()) {
        folder_manifest(owner)?;
        check_target(owner, npm_project)?;
    }
    Ok(())
}

/// Put the new folders in place. When one step fails, put the old ones back.
fn swap(stage: &Stage<'_>) -> Result<()> {
    let old = stage.root.join("old");
    fs::create_dir(&old)?;
    let mut undo: Vec<(PathBuf, PathBuf)> = Vec::new();
    let result =
        stage
            .owners
            .iter()
            .enumerate()
            .try_for_each(|(index, (owner, new))| -> Result<()> {
                let path = target(owner);
                let fresh = new.is_dir();
                if !missing(&path) {
                    let only_caches = !path.join(MARKER).exists() && !fresh;
                    if only_caches
                        && !path.join(".package-lock.json").exists()
                        && !has_packages(&path)
                    {
                        return Ok(());
                    }
                    let kept = old.join(index.to_string());
                    fs::rename(&path, &kept)
                        .with_context(|| format!("moving {}", path.display()))?;
                    undo.push((kept, path.clone()));
                }
                if fresh {
                    fs::rename(new, &path)
                        .with_context(|| format!("creating {}", path.display()))?;
                    undo.push((path, new.clone()));
                }
                Ok(())
            });
    if result.is_err() {
        for (from, to) in undo.iter().rev() {
            fs::rename(from, to).with_context(|| {
                format!("could not put {} back after a failed install", to.display())
            })?;
        }
    }
    result
}

fn has_packages(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
    })
}

pub(super) fn install(project: &Project, plan: &Plan, registry: &Registry) -> Result<Report> {
    check_targets(plan, project)?;
    let temporary = tempfile::Builder::new()
        .prefix(".zed-npm-")
        .tempdir_in(".")?;
    let stage = Stage {
        root: temporary.path().to_owned(),
        owners: plan
            .owners(project)
            .into_iter()
            .enumerate()
            .map(|(index, owner)| (owner, temporary.path().join(index.to_string())))
            .collect(),
    };
    let budget = AtomicU64::new(TOTAL_BYTES);
    let unpacked = parallel(&plan.packages, |package| {
        unpack(&stage, registry, &budget, package)
            .with_context(|| format!("{} {}", package.name, package.version))
    })?;
    let scripts: std::collections::BTreeSet<_> = plan
        .packages
        .iter()
        .zip(&unpacked)
        .filter(|(_, (_, script))| *script)
        .map(|(package, _)| package.name.clone())
        .collect();
    let mut offers: Vec<Offer> = unpacked.into_iter().map(|(offer, _)| offer).collect();
    for slot in &plan.inside {
        let folder = stage.path(slot)?;
        let file = folder.join("package.json");
        if missing(&file) {
            continue;
        }
        let name = Slot::parse(slot)?.context("not a package")?.name();
        offers.push(Offer {
            slot: slot.clone(),
            direct: false,
            bins: offered(&manifest(&file)?, name, &folder)?,
        });
    }
    for link in &plan.links {
        let folder = Path::new(&link.folder);
        let up = "../".repeat(link.slot.matches('/').count());
        symlink(&Path::new(&up).join(folder), &stage.path(&link.slot)?)?;
        let own = folder_manifest(&link.folder)?;
        let name = super::project::member_name(&link.folder, &own);
        let offered = bins::of(&own, name);
        for bin in &offered {
            // Its file may only exist after a build, as npm allows too.
            bins::prepare(folder, &bin.file)?;
        }
        offers.push(Offer {
            slot: link.slot.clone(),
            direct: true,
            bins: offered,
        });
    }
    for ((holder, name), file) in bins::links(offers) {
        symlink(&file, &bin_folder(&stage, &holder)?.join(name))?;
    }
    fs::create_dir_all(&stage.owners[""])?;
    for folder in stage.owners.values().filter(|folder| folder.is_dir()) {
        fs::write(
            folder.join(MARKER),
            "{\"note\": \"Made by zed install, which replaces this folder.\"}\n",
        )?;
    }
    ensure!(
        Project::load()? == *project,
        "the project changed during the install"
    );
    check_targets(plan, project)?;
    swap(&stage)?;
    Ok(Report {
        scripts: scripts.into_iter().collect(),
    })
}
