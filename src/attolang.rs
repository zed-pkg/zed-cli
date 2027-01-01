//! Read-only bridge from Zed's installed package index to AttoLang imports.
//!
//! Prints a value for ATTO_PATH, or for the legacy ORES_PATHS.
//! Zed is the artifact/lock authority; this module only exports paths that
//! Zed already materialized, without running a compiler or modifying state.

mod admitted;
pub mod layers;

use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use zed_interfaces::other_registry::OTHER_REGISTRIES;
use zed_interfaces::package_name::PackageName;

use crate::config::Config;

// This file is a local install index, not a bulk data transport. Bound the
// read before parsing so malformed or tampered indexes cannot exhaust memory.
const MAX_PATHS_INDEX_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct PathsIndex {
    modules_dir: String,
    packages: Vec<IndexedPackage>,
}

#[derive(Debug, Deserialize)]
struct IndexedPackage {
    package: String,
    version: String,
    #[serde(default)]
    language: String,
    path: String,
}

/// Return deterministic, invocation-directory-relative import roots suitable
/// for joining with the host OS path separator. ATTO_PATH takes absolute ones. Nothing is written or executed.
///
/// Native AttoLang packages use .atto.pkg.toml; .ores.pkg.toml is accepted
/// as an exclusive legacy marker. Ambiguous, nonregular and symlink markers
/// fail closed before any path projection. Both AttoLang index spellings are
/// accepted but neither can override the required native source marker.
///
/// The index alone proves nothing: each folder must also be the locked
/// artifact, or a local folder that the project or the user named.
pub fn installed_paths(cfg: &Config, cwd: &Path) -> Result<Vec<String>> {
    let root = find_project_root(cwd)?;
    let index_path = root.join(".zed").join("paths.json");
    let meta = fs::symlink_metadata(&index_path)
        .context("no installed Zed package index; run zed install --frozen")?;
    if !meta.is_file() {
        bail!("expected regular Zed package index");
    }
    let file = fs::File::open(&index_path).with_context(|| {
        format!(
            "no installed Zed package index at {}; run zed install --frozen after creating .zpkg.lock",
            index_path.display()
        )
    })?;
    let mut contents = String::new();
    file.take(MAX_PATHS_INDEX_BYTES + 1)
        .read_to_string(&mut contents)
        .with_context(|| format!("failed to read Zed package index {}", index_path.display()))?;
    if contents.len() as u64 > MAX_PATHS_INDEX_BYTES {
        bail!(
            "Zed package index {} exceeds the {} byte limit; refusing import paths",
            index_path.display(),
            MAX_PATHS_INDEX_BYTES
        );
    }
    let index: PathsIndex = serde_json::from_str(&contents)
        .with_context(|| format!("invalid Zed package index {}", index_path.display()))?;
    let modules = checked_relative(&index.modules_dir)?;
    let ascent = cwd
        .strip_prefix(&root)
        .context("AttoLang project root is not an ancestor of the current directory")?
        .components()
        .count();
    let mut from_cwd = PathBuf::new();
    for _ in 0..ascent {
        from_cwd.push("..");
    }

    let mut admitted = None;
    let mut selected = BTreeSet::new();
    let mut seen_packages = BTreeSet::new();
    for package in index.packages {
        // A package of another registry is never an AttoLang package, whatever
        // files it has.
        if is_from_other_registry(&package.package) {
            continue;
        }
        let slot = module_slot(&package.package)
            .with_context(|| format!("invalid indexed package name {:?}", package.package))?;
        let shown = &package.package;
        if package.version.is_empty() {
            bail!("indexed package {shown} has an empty version");
        }
        // There can be exactly one immutable resolved package per org/name
        // slot. Do not silently deduplicate a poisoned index: duplicate
        // identities can hide conflicting versions or mismatched metadata.
        if !seen_packages.insert(package.package.clone()) {
            bail!(
                "duplicate indexed package {shown}; refusing ambiguous import paths (run zed install --frozen)"
            );
        }
        let relative = checked_relative(&package.path)?;
        let expected = modules.join(slot);
        if relative != expected {
            bail!(
                "indexed package {shown} has a path outside its module slot: {}",
                package.path
            );
        }
        let absolute = root.join(&relative);
        let native_marker = has_native_marker(&absolute)?;
        let is_atto = matches!(package.language.as_str(), "attolang" | "oreslang") || native_marker;
        if !is_atto {
            continue;
        }
        if !native_marker {
            bail!(
                "AttoLang package {shown} is missing .atto.pkg.toml or legacy .ores.pkg.toml; refusing import root"
            );
        }
        if !absolute.is_dir() {
            bail!(
                "AttoLang package {shown} is not installed at {}; run zed install --frozen",
                absolute.display()
            );
        }
        if admitted.is_none() {
            admitted = Some(admitted::Admitted::read(cfg, &root)?);
        }
        if let Some(admitted) = &admitted {
            admitted.check(shown, &package.version, &absolute)?;
        }
        crate::atto_manifest::check_name(&absolute, shown)?;
        let path = from_cwd.join(&relative);
        selected.insert(path.to_string_lossy().replace('\\', "/"));
    }
    if selected.is_empty() {
        bail!(
            "no installed AttoLang packages found in {}; packages require .atto.pkg.toml or legacy .ores.pkg.toml",
            index_path.display()
        );
    }
    Ok(selected.into_iter().collect())
}

/// Resolve one of the `installed_paths` without following the links in the
/// modules folder, so the result names the project and not a store entry.
pub fn absolute_path(cwd: &Path, relative: &str) -> PathBuf {
    let mut folder = cwd.to_path_buf();
    for part in Path::new(relative).components() {
        match part {
            Component::ParentDir => {
                folder.pop();
            }
            part => folder.push(part),
        }
    }
    folder
}

/// A native marker is compiler-owned source identity. Never allow a Zed index
/// to choose between conflicting markers, or to launder a dangling symlink,
/// directory or external file into a compiler source root.
fn has_native_marker(root: &Path) -> Result<bool> {
    let mut found: Option<&str> = None;
    for name in [".atto.pkg.toml", ".ores.pkg.toml"] {
        let path = root.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect native AttoLang marker {}", path.display()));
            }
        };
        if !metadata.file_type().is_file() {
            bail!(
                "native AttoLang marker {} must be a regular file, not a symlink or directory",
                path.display()
            );
        }
        if let Some(other) = found {
            bail!(
                "ambiguous AttoLang package root {}: both {} and {} exist",
                root.display(),
                other,
                name
            );
        }
        found = Some(name);
    }
    Ok(found.is_some())
}

fn find_project_root(cwd: &Path) -> Result<PathBuf> {
    for ancestor in cwd.ancestors() {
        let native_marker = has_native_marker(ancestor)?;
        if native_marker
            || ancestor.join(".zpkg.toml").is_file()
            || ancestor.join(".zed").join("paths.json").is_file()
        {
            return Ok(ancestor.to_path_buf());
        }
    }
    bail!(
        "no AttoLang/Zed project root found above {}; expected .atto.pkg.toml, .ores.pkg.toml or .zpkg.toml",
        cwd.display()
    )
}

fn is_from_other_registry(name: &str) -> bool {
    name.split_once('/')
        .is_some_and(|(registry, _)| OTHER_REGISTRIES.contains(&registry))
}

/// The folder of a package below the modules folder: `acme/http` for the older
/// two-level name `acme/http`, `acme/net.http` for `@acme.net.http`, and
/// `com.acme/net.http` for `com.acme.net.http`.
pub(crate) fn module_slot(name: &str) -> Option<PathBuf> {
    if !name.contains('/') {
        let name = PackageName::parse(name).ok()?;
        return Some(Path::new(name.org()).join(format!("{}.{}", name.project(), name.package())));
    }
    let (org, name) = name.split_once('/')?;
    (valid_segment(org) && valid_segment(name)).then(|| Path::new(org).join(name))
}

fn valid_segment(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Prevent path-list delimiters, traversal, and absolute targets from entering
/// compiler search paths. Zed's symlink or copy store mode is still supported:
/// these are lexical paths inside the project's installed module slots.
fn checked_relative(raw: &str) -> Result<PathBuf> {
    // A Zed index is a portable wire format, not a host-specific PathBuf.
    // Reject both host path-list delimiters so the same index is admitted
    // consistently on POSIX and Windows. Backslashes change meaning across
    // hosts. C0/C1 controls,
    // Unicode separators, and bidirectional formatting marks can forge
    // terminal output or hide the actual compiler import root.
    if raw.is_empty()
        || raw.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    ':' | ';' | '\\'
                        | '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                )
        })
    {
        bail!("invalid package index path (empty or unsafe ORES_PATHS character)");
    }
    let path = Path::new(raw);
    if !path
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        bail!("package index path must be relative and traversal-free: {raw}");
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::{checked_relative, valid_segment};

    #[test]
    fn rejects_import_path_injection() {
        for value in [
            "",
            "../outside",
            "/tmp/rogue",
            "zed_modules/../rogue",
            "a:b",
            "a;b",
            "a\nb",
            ".",
            "x\0y",
        ] {
            assert!(checked_relative(value).is_err(), "{value:?}");
        }
        assert!(checked_relative("zed_modules/acme/actor").is_ok());
    }

    #[test]
    fn restricts_package_slot_names() {
        for value in ["", "..", "evil/name", "UPPER", "-leading", "trailing-"] {
            assert!(!valid_segment(value), "{value:?}");
        }
        assert!(valid_segment("acme-utils-2"));
    }

    #[test]
    fn rejects_portability_and_terminal_spoofing_in_index_paths() {
        for value in [
            "zed\\modules/acme/math",
            "zed_modules\\acme\\math",
            "zed_modules\t/acme/math",
            "zed_modules\u{001b}[31m/acme/math",
            "zed_modules\u{007f}/acme/math",
            "zed_modules\u{0085}/acme/math",
            "zed_modules\u{2028}/acme/math",
            "zed_modules\u{2029}/acme/math",
            "zed_modules\u{202e}/acme/math",
            "zed_modules\u{2066}/acme/math",
            "zed_modules\u{061c}/acme/math",
        ] {
            assert!(checked_relative(value).is_err(), "accepted {value:?}");
        }
    }

    #[test]
    fn permits_safe_relative_import_roots_without_overcanonicalizing() {
        for value in [
            "zed_modules/acme/math",
            "zed modules/acme/math",
            "zed_modules/acme/actor-v2",
        ] {
            assert!(checked_relative(value).is_ok(), "rejected {value:?}");
        }
    }
}
