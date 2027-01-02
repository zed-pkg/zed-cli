//! Reads AttoLang manifests as Zed manifests.
//!
//! A folder with `.atto.pkg.toml`, `.atto.toml` (or its other name
//! `.atto.app.toml`), `.atto.cli.toml` or `.atto.daemon.toml` needs no
//! `.zpkg.toml`. Its packages share one lock, so an install takes the
//! dependencies of all of them. When a `.zpkg.toml` is there, only that counts.
//!
//! The rules are in atto-spec: `package-dependencies-v1`,
//! `package-sources-and-authority-v1` and `several-packages-in-one-folder-v1`.

mod folder;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};
use zed_interfaces::package_identity;
use zed_interfaces::package_name::PackageName;
use zed_interfaces::paths::MANIFEST_FILE;

pub(crate) const LIBRARY_FILE: &str = ".atto.pkg.toml";
pub(crate) const APP_FILES: [&str; 2] = [".atto.toml", ".atto.app.toml"];
const CLI_FILE: &str = ".atto.cli.toml";
const DAEMON_FILE: &str = ".atto.daemon.toml";
/// The library names the folder when there are several packages in it.
pub(crate) const FILES: [&str; 5] = [
    LIBRARY_FILE,
    APP_FILES[0],
    APP_FILES[1],
    CLI_FILE,
    DAEMON_FILE,
];
/// The org of a project whose name is not `@org.project.package`. It can use
/// packages, and cannot be published.
const LOCAL_ORG: &str = "local";
pub(crate) const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// What `[package].kind` says in this manifest, if it is there.
pub(crate) fn kind_of(file: &str) -> Option<&'static str> {
    if APP_FILES.contains(&file) {
        return Some("app");
    }
    [
        (LIBRARY_FILE, "library"),
        (CLI_FILE, "cli"),
        (DAEMON_FILE, "daemon"),
    ]
    .into_iter()
    .find_map(|(path, kind)| (file == path).then_some(kind))
}

/// Whether this folder has a manifest that Zed reads, `.zpkg.toml` or Atto's.
pub(crate) fn has_manifest(dir: &Path) -> bool {
    dir.join(MANIFEST_FILE).is_file() || has_atto_manifest(dir)
}

pub(crate) fn has_atto_manifest(dir: &Path) -> bool {
    FILES.iter().any(|file| dir.join(file).is_file())
}

/// The Atto manifest that this folder is managed by, for messages. None when a
/// `.zpkg.toml` decides.
pub(crate) fn authority(dir: &Path) -> Option<&'static str> {
    if dir.join(MANIFEST_FILE).is_file() {
        return None;
    }
    FILES.into_iter().find(|file| dir.join(file).is_file())
}

fn editable_file() -> Result<&'static str> {
    let mut found = None;
    for file in FILES
        .into_iter()
        .chain([MANIFEST_FILE, ".zpkg.lock", ".atto.lock"])
    {
        match fs::symlink_metadata(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            result => ensure!(
                result?.is_file() && FILES.contains(&file) && found.replace(file).is_none(),
                "Atto edits require one regular Atto manifest and no Zed manifest or locks ({file})"
            ),
        }
    }
    found.context("no Atto manifest")
}

pub(crate) fn edit(spec: &str, add: bool) -> Result<()> {
    let file = editable_file()?;
    let path = Path::new(file);
    let original = crate::native_add::read(path)?.context("missing manifest")?;
    let next = edited(file, &original, spec, add)?;
    let staged = crate::native_add::prepare(path, next.as_bytes())?;
    ensure!(
        editable_file()? == file && crate::native_add::read(path)?.as_ref() == Some(&original),
        "manifest changed"
    );
    staged.persist(path)?;
    println!("Updated {file}. Run zed install to resolve and lock.");
    Ok(())
}

/// Scope is explicit because all members share a lock but own different edges.
pub(crate) fn edit_member(
    project: &Path,
    kind: &str,
    spec: &str,
    add: bool,
    transaction: &mut crate::transaction::ProjectTransaction,
) -> Result<()> {
    let packages = read_packages(project)?;
    let kind = if kind == "pkg" { "library" } else { kind };
    let package = packages
        .iter()
        .find(|p| kind_of(p.file) == Some(kind))
        .context("choose an existing Atto manifest with pkg, cli, app or daemon")?;
    let file = package.file;
    let path = project.join(file);
    let original = crate::native_add::read(&path)?.context("missing manifest")?;
    let next = edited(file, &original, spec, add)?;
    let staged = crate::native_add::prepare(&path, next.as_bytes())?;
    ensure!(
        crate::native_add::read(&path)?.as_ref() == Some(&original),
        "manifest changed"
    );
    transaction.backup(&path)?;
    staged.persist(&path)?;
    // Validate the complete graph with the proposed edge, including siblings.
    project_text(project)?.context("missing Atto manifest")?;
    Ok(())
}

fn edit_spec(spec: &str, add: bool) -> Result<(&str, Option<&str>)> {
    let (key, pin) = if add {
        let (key, version) = spec
            .rsplit_once('@')
            .context("expected @org.project.package@1.2.3")?;
        ensure!(is_exact(version), "use an exact MAJOR.MINOR.PATCH");
        (key, Some(version))
    } else {
        (spec, None)
    };
    split_full(key)?;
    Ok((key, pin))
}

fn edited(file: &'static str, original: &[u8], spec: &str, add: bool) -> Result<String> {
    let (key, pin) = edit_spec(spec, add)?;
    ensure!(
        original.len() as u64 <= MAX_MANIFEST_BYTES,
        "manifest too large"
    );
    let text = std::str::from_utf8(original)?;
    let package = parse(file, text)?;
    ensure!(
        package.about.get("name").and_then(Value::as_str) != Some(key),
        "self dependency"
    );
    let mut expected: Table = toml::from_str(text)?;
    let has_table = expected.contains_key("dependencies");
    let deps = expected
        .entry("dependencies")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .context("expected dependency table")?;
    let mut next = text.to_owned();
    if let Some(version) = pin {
        add_pin(deps, key, version, text, has_table, &mut next)?;
    } else {
        remove_pin(deps, key, text, &mut next)?;
    }
    ensure!(
        next.len() as u64 <= MAX_MANIFEST_BYTES,
        "manifest too large"
    );
    parse(file, &next)?;
    ensure!(
        toml::from_str::<Table>(&next)? == expected,
        "ambiguous edit"
    );
    Ok(next)
}

fn add_pin(
    deps: &mut Table,
    key: &str,
    version: &str,
    text: &str,
    has_table: bool,
    next: &mut String,
) -> Result<()> {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    ensure!(
        deps.insert(key.into(), Value::String(version.into()))
            .is_none(),
        "already declared"
    );
    let entry = format!("\"{key}\" = \"{version}\"{nl}");
    if !has_table {
        if !next.ends_with('\n') {
            next.push_str(nl);
        }
        next.push_str(&format!("[dependencies]{nl}{entry}"));
    } else {
        let mut offset = 0;
        let header = text
            .split_inclusive('\n')
            .find(|line| {
                offset += line.len();
                line.split('#').next().unwrap_or_default().trim() == "[dependencies]"
            })
            .context("expected [dependencies] on its own line")?;
        if !header.ends_with('\n') {
            next.push_str(nl);
            offset = next.len();
        }
        next.insert_str(offset, &entry);
    }
    Ok(())
}

fn remove_pin(deps: &mut Table, key: &str, text: &str, next: &mut String) -> Result<()> {
    let value = deps.remove(key).context("missing dependency")?;
    ensure!(
        value.as_str().is_some_and(is_exact),
        "only remove exact string pins"
    );
    let mut offset = 0;
    let line = text
        .split_inclusive('\n')
        .find(|line| {
            let matches = line
                .split_once('=')
                .is_some_and(|(k, _)| k.trim() == format!("\"{key}\""));
            if !matches {
                offset += line.len();
            }
            matches
        })
        .context("expected a double-quoted dependency key")?;
    next.replace_range(offset..offset + line.len(), "");
    Ok(())
}

/// Generic commands never edit Atto manifests.
pub(crate) fn refuse_edit(dir: &Path, instead: &str) -> Result<()> {
    if let Some(file) = authority(dir) {
        bail!("this project is described by {file}, which Zed only reads; {instead}");
    }
    Ok(())
}

/// The Zed manifest of a folder that has only Atto manifests: the dependencies
/// of all its packages. None when there are no such manifests.
pub(crate) fn project_text(dir: &Path) -> Result<Option<String>> {
    packages_text(dir, &read_packages(dir)?)
}

/// The first Atto manifest next to this file.
pub(crate) fn present(path: &Path) -> Option<&'static str> {
    let dir = path.parent().unwrap_or(Path::new("."));
    FILES.into_iter().find(|file| dir.join(file).is_file())
}

/// What `zed validate` checks when it is given this manifest.
pub(crate) struct Checked {
    /// The manifests that were read, for messages.
    pub(crate) files: String,
    /// All of them as one Zed manifest.
    pub(crate) text: String,
}

/// Check all Atto manifests of a folder, because they share one lock. `path` is
/// one of them, or a `.zpkg.toml` that is not there. None for anything else.
pub(crate) fn validate(path: &Path) -> Result<Option<Checked>> {
    let name = path.file_name().and_then(|name| name.to_str());
    let exists = fs::symlink_metadata(path).is_ok();
    let named = name.is_some_and(|name| FILES.contains(&name)) && exists;
    if !named && (name != Some(MANIFEST_FILE) || exists) {
        return Ok(None);
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let packages = read_packages(dir)?;
    let files: Vec<&str> = packages.iter().map(|package| package.file).collect();
    Ok(packages_text(dir, &packages)?.map(|text| Checked {
        files: files.join(", "),
        text,
    }))
}

/// Only the root folder owns version decisions. Reading an installed library
/// must never give it the ability to override another package's requirements.
pub(crate) fn version_overrides(dir: &Path) -> Result<BTreeMap<String, String>> {
    if authority(dir).is_none() {
        return Ok(BTreeMap::new());
    }
    merged_overrides(&read_packages(dir)?)
}

fn merged_overrides(packages: &[Package]) -> Result<BTreeMap<String, String>> {
    packages.iter().flat_map(|p| &p.overrides).try_fold(
        BTreeMap::new(),
        |mut pins, (key, value)| {
            ensure!(
                !packages.iter().any(|p| p.raw_name() == key
                    || p.dependencies
                        .get(key)
                        .is_some_and(|dep| dep.path.is_some())),
                "[overrides] cannot replace a root or path package {key}"
            );
            ensure!(
                packages.iter().any(|p| !p.dependencies.is_empty()),
                "[overrides] names {key}, which no package uses"
            );
            if let Some(old) = pins.insert(key.clone(), value.clone()) {
                ensure!(
                    old == *value,
                    "conflicting overrides for {key}: {old} and {value}"
                );
            }
            Ok(pins)
        },
    )
}

fn packages_text(dir: &Path, packages: &[Package]) -> Result<Option<String>> {
    let pins = merged_overrides(packages)?;
    let Some(first) = packages.first() else {
        return Ok(None);
    };
    let mut requirements: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in packages {
        for (name, dependency) in &package.dependencies {
            if is_sibling(package, name, dependency, packages)? {
                continue;
            }
            let wanted = pins
                .get(name)
                .map(|v| format!("={v}"))
                .unwrap_or_else(|| dependency.requirement());
            let all = requirements.entry(name.clone()).or_default();
            if wanted != "*" && !all.contains(&wanted) {
                all.push(wanted);
            }
        }
    }
    let dependencies = requirements
        .into_iter()
        .map(|(name, all)| {
            let wanted = if all.is_empty() {
                "*".to_owned()
            } else {
                all.join(", ")
            };
            (name, wanted)
        })
        .collect();
    let paths = local_paths(dir, packages)?;
    first.to_zed(dependencies, paths).map(Some)
}

/// The Zed manifest of the library in a folder that another package uses by
/// path. The other packages in that folder are none of its user's business.
pub(crate) fn library_text(dir: &Path) -> Result<Option<String>> {
    if authority(dir).is_none() {
        return Ok(None);
    }
    let library = read_library(dir)?;
    let dependencies = library
        .dependencies
        .iter()
        .map(|(name, dependency)| (name.clone(), dependency.requirement()))
        .collect();
    library.to_zed(dependencies, BTreeMap::new()).map(Some)
}

/// The manifest that a published package carries as its `.zpkg.toml`. None when
/// the folder has no Atto manifest that counts.
pub(crate) fn publish_text(dir: &Path) -> Result<Option<String>> {
    if authority(dir).is_none() {
        return Ok(None);
    }
    let mut packages = read_packages(dir)?;
    let package = packages.remove(0);
    if let Some(other) = packages.first() {
        bail!(
            "{} has {} and {}; Zed cannot publish one of several packages in a folder yet",
            dir.display(),
            package.file,
            other.file
        );
    }
    let file = package.file;
    crate::atto_publish::refuse_app(file)?;
    if let Name::Local(_) = package.name {
        bail!("{file}: a published package needs a full name, such as \"@org.project.package\"");
    }
    ensure!(
        package.version.is_some(),
        "{file}: a published package needs a version"
    );
    ensure!(
        package.about.contains_key("repository"),
        "{file}: a published package names its repository:\n\n[package.repository]\nvcs = \"git\"\nurl = \"https://github.com/<owner>/<repository>\"\n"
    );
    ensure!(
        file != LIBRARY_FILE || !package.namespaces.is_empty(),
        "{file}: [namespaces] lists nothing, so nobody could import this library; add for example\n\n[namespaces]\ndefault = \"src/lib.atto\"\n"
    );
    let dependencies = package
        .dependencies
        .iter()
        .map(|(name, dependency)| {
            ensure!(
                dependency.version.is_some(),
                "{file}: a published package gives a version for {name}, next to the path"
            );
            Ok((name.clone(), dependency.requirement()))
        })
        .collect::<Result<_>>()?;
    package.to_zed(dependencies, BTreeMap::new()).map(Some)
}

/// The manifest as it is published: a dependency with a path and a version
/// keeps only the version, because the path means nothing elsewhere. None when
/// there is nothing to change, so that other manifests keep their exact text.
pub(crate) fn without_paths(text: &str) -> Result<Option<String>> {
    let mut document: Table = toml::from_str(text)?;
    let mut changed = false;
    if let Some(dependencies) = document
        .get_mut("dependencies")
        .and_then(Value::as_table_mut)
    {
        for (_, dependency) in dependencies.iter_mut() {
            if let Some(table) = dependency.as_table_mut() {
                changed |= table.remove("path").is_some();
            }
        }
    }
    changed
        .then(|| toml::to_string(&document).context("rewriting the published manifest"))
        .transpose()
}

/// What other packages can import from the library in this folder.
pub(crate) fn public_namespaces(dir: &Path) -> Result<Vec<String>> {
    if authority(dir) != Some(LIBRARY_FILE) {
        return Ok(Vec::new());
    }
    Ok(read_library(dir)?.namespaces)
}

/// What `.atto.lock` must cover for the packages of one folder.
#[derive(Default)]
pub(crate) struct LockRequest {
    /// Every package of the folder as `name@version`, sorted, with commas.
    pub(crate) root: String,
    /// The packages that must come from the lock.
    pub(crate) wanted: Vec<Wanted>,
    pub(crate) pins: BTreeMap<String, String>,
}

/// One version dependency, and the package that asks for it.
#[derive(Clone)]
pub(crate) struct Wanted {
    pub(crate) by: String,
    pub(crate) name: String,
    /// In Zed's spelling, such as `=1.4.2`.
    pub(crate) requirement: String,
}

/// An installed library as the compilers read it.
pub(crate) struct Library {
    pub(crate) name: String,
    pub(crate) version: String,
    /// Exact versions, by package name.
    pub(crate) dependencies: BTreeMap<String, String>,
}

/// None when the folder has no Atto manifest.
pub(crate) fn lock_request(dir: &Path) -> Result<Option<LockRequest>> {
    let packages = read_packages(dir)?;
    if packages.is_empty() {
        return Ok(None);
    }
    let mut roots = packages
        .iter()
        .map(Package::identity)
        .collect::<Result<Vec<_>>>()?;
    roots.sort();
    let mut wanted: Vec<Wanted> = packages.iter().flat_map(Package::wanted).collect();
    // A folder used by path is not locked, but what it asks for is.
    for folder in local_paths(dir, &packages)?.values() {
        wanted.extend(read_library(&dir.join(folder))?.wanted());
    }
    Ok(Some(LockRequest {
        root: roots.join(","),
        pins: merged_overrides(&packages)?,
        wanted,
    }))
}

/// The folders that the packages of this folder use by path, by name.
pub(crate) fn path_dependencies(dir: &Path) -> Result<BTreeMap<String, String>> {
    local_paths(dir, &read_packages(dir)?)
}

/// The library in an installed folder, if a compiler can use it from a lock.
pub(crate) fn locked_library(dir: &Path) -> Result<Library> {
    let library = read_library(dir)?;
    let dependencies = library
        .dependencies
        .iter()
        .map(|(name, dependency)| match dependency {
            Dependency {
                version: Some(version),
                path: None,
            } => Ok((name.clone(), version.clone())),
            _ => bail!(
                "{} uses {name} by path, which a published package cannot do",
                library.raw_name()
            ),
        })
        .collect::<Result<_>>()?;
    Ok(Library {
        name: library.raw_name().to_owned(),
        version: library.version.clone().unwrap_or_default(),
        dependencies,
    })
}

struct Package {
    layout: folder::Layout,
    file: &'static str,
    /// `[package]`, or `[project]` in manifests from before the rename.
    about: Table,
    name: Name,
    version: Option<String>,
    dependencies: BTreeMap<String, Dependency>,
    namespaces: Vec<String>,
    overrides: BTreeMap<String, String>,
}

enum Name {
    Full {
        org: String,
        project: String,
        name: String,
    },
    Local(String),
}

struct Dependency {
    version: Option<String>,
    path: Option<String>,
}

impl Name {
    fn key(&self) -> String {
        match self {
            Self::Full { org, project, name } => package_identity(org, Some(project), name),
            Self::Local(name) => format!("{LOCAL_ORG}/{name}"),
        }
    }
}

impl Dependency {
    fn requirement(&self) -> String {
        match &self.version {
            // Zed reads a bare version as "this or newer".
            Some(version) if is_exact(version) => format!("={version}"),
            Some(range) => range.replace(' ', ", "),
            None => "*".to_owned(),
        }
    }
}

impl Package {
    /// The name as the manifest spells it.
    fn raw_name(&self) -> &str {
        self.about
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    /// `name@version`, as a compiler reads it from this manifest.
    fn identity(&self) -> Result<String> {
        let name = self.raw_name();
        ensure!(
            split_full(name).is_ok() || split_full(&format!("@a.b.{name}")).is_ok(),
            "{} calls the package `{name}`; write @org.project.package",
            self.file
        );
        let version = self.version.as_deref().filter(|version| is_exact(version));
        let version =
            version.with_context(|| format!("{} needs a version, such as \"1.0.0\"", self.file))?;
        Ok(format!("{name}@{version}"))
    }

    fn wanted(&self) -> impl Iterator<Item = Wanted> + '_ {
        self.dependencies
            .iter()
            .filter(|(_, dependency)| dependency.path.is_none())
            .map(|(name, dependency)| Wanted {
                by: self.raw_name().to_owned(),
                name: name.clone(),
                requirement: dependency.requirement(),
            })
    }

    fn to_zed(
        &self,
        dependencies: BTreeMap<String, String>,
        paths: BTreeMap<String, String>,
    ) -> Result<String> {
        let mut package = Table::new();
        let text = |value: &str| Value::String(value.to_owned());
        let place = match &self.name {
            Name::Full { org, project, name } => {
                package.insert("org".into(), text(org));
                package.insert("project".into(), text(project));
                package.insert("name".into(), text(name));
                format!("{org}/{project}.{name}")
            }
            Name::Local(name) => {
                package.insert("org".into(), text(LOCAL_ORG));
                package.insert("name".into(), text(name));
                format!("{LOCAL_ORG}/{name}")
            }
        };
        let version = self.version.as_deref().unwrap_or("0.0.0");
        package.insert("version".into(), text(version));
        package.insert("language".into(), text("attolang"));
        for key in ["description", "license"] {
            if let Some(value) = self.about.get(key).and_then(Value::as_str) {
                package.insert(key.into(), text(value));
            }
        }
        let repository = self.about.get("repository").cloned().unwrap_or_else(|| {
            let mut unknown = Table::new();
            unknown.insert("vcs".into(), text("git"));
            unknown.insert("url".into(), text(&format!("https://localhost/{place}")));
            Value::Table(unknown)
        });
        package.insert("repository".into(), repository);

        let strings = |map: BTreeMap<String, String>| -> Table {
            map.into_iter()
                .map(|(key, value)| (key, Value::String(value)))
                .collect()
        };
        let mut document = Table::new();
        document.insert("package".into(), Value::Table(package));
        document.insert("dependencies".into(), Value::Table(strings(dependencies)));
        if !paths.is_empty() {
            let mut overrides = Table::new();
            overrides.insert("path".into(), Value::Table(strings(paths)));
            document.insert("overrides".into(), Value::Table(overrides));
        }
        toml::to_string(&document).with_context(|| format!("converting {}", self.file))
    }
}

fn read_packages(dir: &Path) -> Result<Vec<Package>> {
    let present: Vec<&'static str> = FILES
        .into_iter()
        .filter(|file| fs::symlink_metadata(dir.join(file)).is_ok())
        .collect();
    if APP_FILES.iter().all(|file| present.contains(file)) {
        bail!(
            "E_FOLDER_KIND: {} has both {} and {}; they are two names for the same manifest, so keep one",
            dir.display(),
            APP_FILES[0],
            APP_FILES[1]
        );
    }
    let packages = present
        .into_iter()
        .map(|file| read_package(dir, file))
        .collect::<Result<Vec<_>>>()?;
    let mut named: BTreeMap<String, &str> = BTreeMap::new();
    let mut family = None;
    for package in &packages {
        let Name::Full { org, project, .. } = &package.name else {
            continue;
        };
        if let Some(other) = named.insert(package.name.key(), package.file) {
            bail!(
                "E_FOLDER_NAMES: {other} and {} both name {}",
                package.file,
                package.name.key()
            );
        }
        let (first_org, first_project) = *family.get_or_insert((org, project));
        ensure!(
            (first_org, first_project) == (org, project),
            "E_FOLDER_NAMES: {} names {}, but the packages of one folder share their organization ({first_org}) and project ({first_project})",
            package.file,
            package.name.key()
        );
    }
    folder::check(dir, &packages)?;
    Ok(packages)
}

fn read_library(dir: &Path) -> Result<Package> {
    ensure!(
        dir.join(LIBRARY_FILE).is_file(),
        "{} has no {LIBRARY_FILE}; only a library can be a dependency",
        dir.display()
    );
    read_package(dir, LIBRARY_FILE)
}

fn read_package(dir: &Path, file: &'static str) -> Result<Package> {
    let path = dir.join(file);
    let metadata =
        fs::symlink_metadata(&path).with_context(|| format!("reading {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "{} must be a regular file, not a link or a folder",
        path.display()
    );
    ensure!(
        metadata.len() <= MAX_MANIFEST_BYTES,
        "{} is larger than 1 MiB",
        path.display()
    );
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(file, &text).with_context(|| format!("invalid manifest {}", path.display()))
}

fn parse_overrides(file: &str, overrides: Table) -> Result<BTreeMap<String, String>> {
    overrides
        .into_iter()
        .map(|(key, value)| {
            split_full(&key)?;
            ensure!(
                file != LIBRARY_FILE,
                "[overrides] is not allowed in {LIBRARY_FILE}"
            );
            let version = value
                .as_str()
                .filter(|version| is_exact(version))
                .with_context(|| format!("override {key} requires an exact MAJOR.MINOR.PATCH"))?;
            Ok((key, version.to_owned()))
        })
        .collect()
}

fn parse(file: &'static str, text: &str) -> Result<Package> {
    let mut document: Table = toml::from_str(text)?;
    let layout = folder::Layout::read(&document);
    let mut table = |key: &str| -> Result<Option<Table>> {
        match document.remove(key) {
            None => Ok(None),
            Some(Value::Table(table)) => Ok(Some(table)),
            Some(_) => bail!("[{key}] must be a table"),
        }
    };
    let about = match table("package")? {
        Some(about) => about,
        None => table("project")?.context("it has no [package] table")?,
    };
    let overrides = parse_overrides(file, table("overrides")?.unwrap_or_default())?;
    let string = |key: &str| match about.get(key) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => bail!("[package].{key} must be a string"),
    };
    let name = parse_name(&string("name")?.context("[package].name is missing")?)?;
    if let (Some(own), Some(kind)) = (string("kind")?, kind_of(file)) {
        ensure!(
            own == kind,
            "[package].kind is `{own}`, but {file} describes the kind `{kind}`"
        );
    }
    let version = string("version")?;
    if let Some(version) = &version {
        ensure!(
            semver::Version::parse(version).is_ok(),
            "[package].version `{version}` is not MAJOR.MINOR.PATCH"
        );
    }
    let namespaces = table("namespaces")?.unwrap_or_default();
    let namespaces = namespaces.into_iter().map(|(name, _)| name).collect();
    let ranges_allowed = APP_FILES.contains(&file);
    let dependencies = table("dependencies")?
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| {
            let dependency = parse_dependency(&key, value, ranges_allowed)
                .with_context(|| format!("[dependencies].\"{key}\""))?;
            Ok((key, dependency))
        })
        .collect::<Result<_>>()?;
    Ok(Package {
        layout,
        file,
        about,
        name,
        version,
        dependencies,
        namespaces,
        overrides,
    })
}

/// Fail if the package in `dir` calls itself something else than the name it is
/// published and installed as. The compilers read the name from this manifest.
/// Packages with an older two-level name may keep a plain one.
pub(crate) fn check_name(dir: &Path, published: &str) -> Result<()> {
    for file in [LIBRARY_FILE, ".ores.pkg.toml"] {
        let path = dir.join(file);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_MANIFEST_BYTES,
            "{} must be a file of at most 1 MiB",
            path.display()
        );
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let document: Table = toml::from_str(&text)
            .with_context(|| format!("invalid manifest {}", path.display()))?;
        for table in ["package", "project"] {
            let Some(name) = document.get(table).and_then(|about| about.get("name")) else {
                continue;
            };
            let name = name.as_str().unwrap_or_default();
            let plain = !name.is_empty() && !name.contains(['@', '.', '/', '\'', '"']);
            ensure!(
                name == published || (plain && published.contains('/')),
                "{file} in package {published} says that its name is `{name}`"
            );
        }
    }
    Ok(())
}

fn parse_name(text: &str) -> Result<Name> {
    // A plain title may have dots too, as in `My app 1.2.3`.
    if text.starts_with('@') || PackageName::parse(text).is_ok() {
        let name = split_full(text)?;
        return Ok(Name::Full {
            org: name.org().to_owned(),
            project: name.project().to_owned(),
            name: name.package().to_owned(),
        });
    }
    let slug: String = text
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c if c.is_ascii_lowercase() || c.is_ascii_digit() => c,
            _ => '-',
        })
        .collect();
    let slug = slug.trim_matches('-');
    ensure!(!slug.is_empty(), "[package].name must not be empty");
    Ok(Name::Local(slug.chars().take(64).collect()))
}

pub(crate) fn split_full(text: &str) -> Result<PackageName> {
    PackageName::parse(text).with_context(|| format!("`{text}` is not a package name"))
}

fn parse_dependency(key: &str, value: Value, ranges_allowed: bool) -> Result<Dependency> {
    split_full(key)?;
    let mut table = match value {
        Value::String(version) => {
            Table::from_iter([("version".to_owned(), Value::String(version))])
        }
        Value::Table(table) => table,
        _ => bail!("write a version, or a table with `version` or `path`"),
    };
    let mut string = |field: &str| match table.remove(field) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => bail!("`{field}` must be a string"),
    };
    let version = string("version")?;
    let path = string("path")?;
    let source = string("source")?;
    if let Some(field) = table.keys().find(|field| *field != "npm") {
        bail!("`{field}` is not known here");
    }
    ensure!(
        source.is_none() || path.is_none(),
        "`source` and `path` cannot be combined"
    );
    if let Some(source) = source.filter(|source| source != "zed") {
        bail!("packages from the source `{source}` are not supported yet");
    }
    ensure!(!table.contains_key("npm"), "`npm` needs `source = \"npm\"`");
    ensure!(
        version.is_some() || path.is_some(),
        "write a `version` or a `path`"
    );
    if let Some(path) = &path {
        check_path(path)?;
    }
    if let Some(version) = &version
        && !is_exact(version)
    {
        ensure!(
            is_range(version),
            "`{version}` is not a version; write all three numbers, such as 1.4.2"
        );
        ensure!(
            ranges_allowed && path.is_none(),
            "`{version}` is a range; only an app's dependencies from the registry can have one"
        );
    }
    Ok(Dependency { version, path })
}

/// `MAJOR.MINOR.PATCH` and nothing else.
pub(crate) fn is_exact(text: &str) -> bool {
    semver::Version::parse(text)
        .is_ok_and(|version| version.pre.is_empty() && version.build.is_empty())
}

fn is_range(text: &str) -> bool {
    if let Some((from, to)) = text.split_once(' ') {
        return from.strip_prefix(">=").is_some_and(is_exact)
            && to.strip_prefix('<').is_some_and(is_exact);
    }
    text.strip_prefix(['^', '~']).is_some_and(is_exact)
}

fn check_path(path: &str) -> Result<()> {
    let drive = path.as_bytes().get(1) == Some(&b':');
    ensure!(
        !path.is_empty()
            && !path.starts_with(['/', '~'])
            && !drive
            && !path.contains(['\\', '$', '`'])
            && !path.chars().any(char::is_control),
        "the path `{path}` must be relative and use `/`"
    );
    Ok(())
}

/// Whether this dependency is another package of the same folder.
fn is_sibling(
    package: &Package,
    name: &str,
    dependency: &Dependency,
    packages: &[Package],
) -> Result<bool> {
    let here = dependency
        .path
        .as_deref()
        .is_some_and(|path| fold(Path::new(path)).as_os_str().is_empty());
    if !here {
        return Ok(false);
    }
    let sibling = packages
        .iter()
        .find(|other| other.file == LIBRARY_FILE && other.name.key() == name)
        .with_context(|| {
            format!(
                "{} looks for {name} in its own folder, but no {LIBRARY_FILE} there has that name",
                package.file
            )
        })?;
    ensure!(
        sibling.file != package.file,
        "{} cannot depend on itself",
        package.file
    );
    check_version(name, dependency, sibling)?;
    Ok(true)
}

fn check_version(name: &str, dependency: &Dependency, found: &Package) -> Result<()> {
    if let Some(wanted) = &dependency.version {
        let actual = found.version.as_deref().unwrap_or("none");
        ensure!(
            wanted == actual,
            "{name} in that folder has the version {actual}, not {wanted}"
        );
    }
    Ok(())
}

/// Every folder that is used by path, also by the packages in those folders.
/// Paths are relative to `root`.
fn local_paths(root: &Path, packages: &[Package]) -> Result<BTreeMap<String, String>> {
    let mut found: BTreeMap<String, String> = BTreeMap::new();
    let mut queue = Vec::new();
    for package in packages {
        for (name, dependency) in &package.dependencies {
            if !is_sibling(package, name, dependency, packages)? {
                queue.push((
                    PathBuf::new(),
                    package.file,
                    name.clone(),
                    dependency.path.clone(),
                    dependency.version.clone(),
                ));
            }
        }
    }
    while let Some((base, file, name, path, version)) = queue.pop() {
        let Some(path) = path else { continue };
        let folder = fold(&base.join(&path));
        let shown = match folder.to_string_lossy().replace('\\', "/") {
            shown if shown.is_empty() => ".".to_owned(),
            shown => shown,
        };
        if let Some(other) = found.get(&name) {
            ensure!(
                *other == shown,
                "{name} is used from two folders, {other} and {shown}"
            );
            continue;
        }
        let place = root.join(&folder);
        refuse_links(root, &folder)?;
        ensure!(
            place.is_dir(),
            "{file} uses {name} from `{path}`, but there is no folder {}",
            place.display()
        );
        found.insert(name.clone(), shown);
        if place.join(MANIFEST_FILE).is_file() && !place.join(LIBRARY_FILE).is_file() {
            // A Zed package without an Atto manifest cannot be imported.
            bail!("{} has no {LIBRARY_FILE}", place.display());
        }
        let library = read_library(&place)?;
        ensure!(
            library.name.key() == name,
            "{} is named {}, not {name}",
            place.join(LIBRARY_FILE).display(),
            library.name.key()
        );
        check_version(
            &name,
            &Dependency {
                version,
                path: None,
            },
            &library,
        )?;
        for (name, dependency) in library.dependencies {
            queue.push((
                folder.clone(),
                LIBRARY_FILE,
                name,
                dependency.path,
                dependency.version,
            ));
        }
    }
    Ok(found)
}

/// Remove `.` and `..` by text. A `..` that has nothing to remove stays.
fn fold(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut folded = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir
                if folded
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_))) =>
            {
                folded.pop();
            }
            other => folded.push(other),
        }
    }
    folded
}

fn refuse_links(root: &Path, folder: &Path) -> Result<()> {
    let mut place = root.to_path_buf();
    for part in folder.components() {
        place.push(part);
        let is_link = fs::symlink_metadata(&place).is_ok_and(|found| found.is_symlink());
        ensure!(
            !is_link,
            "{} is a link; a path dependency names the real folder",
            place.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zed_interfaces::manifest::Manifest;

    fn write(dir: &Path, file: &str, text: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(file), text).unwrap();
    }

    fn package(name: &str, rest: &str) -> String {
        format!("schema_version = \"1\"\n[package]\nname = \"{name}\"\nversion = \"1.4.2\"\n{rest}")
    }

    fn read(dir: &Path) -> Result<Manifest> {
        Ok(Manifest::parse(&project_text(dir)?.unwrap())?)
    }

    #[test]
    fn a_library_becomes_a_zed_manifest() {
        let dir = tempfile::tempdir().unwrap();
        assert!(project_text(dir.path()).unwrap().is_none());
        assert!(!has_manifest(dir.path()));
        write(
            dir.path(),
            LIBRARY_FILE,
            &package(
                "@acme.net.http_core",
                "license = \"MIT\"\n[package.repository]\nvcs = \"git\"\nurl = \"https://github.com/acme/http\"\n[dependencies]\n\"@acme.ui.forms\" = \"2.0.1\"\n\"@acme.ui.text\" = { version = \"0.3.0\", source = \"zed\" }\n",
            ),
        );
        let manifest = read(dir.path()).unwrap();
        assert!(has_manifest(dir.path()));
        assert_eq!(manifest.full_name(), "@acme.net.http_core");
        assert_eq!(
            manifest.package.repository.url,
            "https://github.com/acme/http"
        );
        assert_eq!(manifest.package.license.as_deref(), Some("MIT"));
        assert_eq!(manifest.dependencies["@acme.ui.forms"], "=2.0.1");
        assert_eq!(manifest.dependencies["@acme.ui.text"], "=0.3.0");
    }

    #[test]
    fn a_domain_can_own_packages() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            LIBRARY_FILE,
            &package(
                "com.acme.net.http",
                "[dependencies]\n\"org.example.ui.forms\" = \"2.0.1\"\n\"@acme.net.http\" = \"1.0.0\"\n",
            ),
        );
        let manifest = read(dir.path()).unwrap();
        assert_eq!(manifest.package.org, "com.acme");
        assert_eq!(manifest.full_name(), "com.acme.net.http");
        assert_eq!(manifest.dependencies["org.example.ui.forms"], "=2.0.1");
        assert_eq!(manifest.dependencies["@acme.net.http"], "=1.0.0");

        check_name(dir.path(), "com.acme.net.http").unwrap();
        assert!(check_name(dir.path(), "@acme.net.http").is_err());
    }

    #[test]
    fn a_project_without_a_full_name_can_still_use_packages() {
        for (text, name) in [
            ("[project]\nname = \"Rate Limiter\"\n", "local/rate-limiter"),
            (
                "[package]\nname = \"atto-env\"\nversion = \"0.1.0\"\n",
                "local/atto-env",
            ),
            ("[project]\nname = \"My app 1.2.3\"\n", "local/my-app-1-2-3"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(dir.path(), ".atto.toml", text);
            assert_eq!(read(dir.path()).unwrap().full_name(), name);
        }
    }

    #[test]
    fn only_an_app_may_write_a_range() {
        for (range, zed) in [
            ("^1.4.2", "^1.4.2"),
            ("~1.4.2", "~1.4.2"),
            (">=1.4.2 <3.0.0", ">=1.4.2, <3.0.0"),
        ] {
            let text = package(
                "@a.b.c",
                &format!("[dependencies]\n\"@x.y.z\" = \"{range}\"\n"),
            );
            for (file, allowed) in FILES
                .into_iter()
                .map(|file| (file, APP_FILES.contains(&file)))
            {
                let dir = tempfile::tempdir().unwrap();
                write(dir.path(), file, &text);
                match read(dir.path()) {
                    Ok(manifest) => {
                        assert!(allowed, "{file}");
                        assert_eq!(manifest.dependencies["@x.y.z"], zed);
                    }
                    Err(error) => {
                        assert!(!allowed, "{file}: {error:#}");
                        assert!(format!("{error:#}").contains("is a range"), "{error:#}");
                    }
                }
            }
        }
    }

    #[test]
    fn unclear_dependencies_are_refused() {
        for (line, message) in [
            ("\"@x.y.z\" = \"*\"", "is not a version"),
            ("\"@x.y.z\" = \"1.4\"", "is not a version"),
            ("\"@x.y.z\" = \"latest\"", "is not a version"),
            ("\"@x.y.z\" = \"=1.4.2\"", "is not a version"),
            ("\"@x.y.z\" = 1", "write a version"),
            ("\"@x.y.z\" = {}", "write a `version` or a `path`"),
            ("\"@x.y\" = \"1.4.2\"", "is not a package name"),
            ("\"@x.Y.z\" = \"1.4.2\"", "is not a package name"),
            ("\"@com.x.y.z\" = \"1.4.2\"", "is not a package name"),
            ("\"x/y\" = \"1.4.2\"", "is not a package name"),
            (
                "\"@x.y.z\" = { version = \"1.4.2\", source = \"npm\" }",
                "`npm` are not supported yet",
            ),
            (
                "\"@x.y.z\" = { version = \"1.4.2\", git = \"a\" }",
                "`git` is not known",
            ),
            ("\"@x.y.z\" = { path = \"/etc\" }", "must be relative"),
            ("\"@x.y.z\" = { path = \"$HOME/x\" }", "must be relative"),
            ("\"@x.y.z\" = { path = \"missing\" }", "there is no folder"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                ".atto.toml",
                &package("@a.b.c", &format!("[dependencies]\n{line}\n")),
            );
            let error = format!("{:#}", read(dir.path()).unwrap_err());
            assert!(error.contains(message), "{line}: {error}");
        }
    }

    #[test]
    fn libraries_and_unused_overrides_are_refused() {
        for (file, message) in [
            (LIBRARY_FILE, "is not allowed"),
            (CLI_FILE, "which no package uses"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            write(
                dir.path(),
                file,
                &package("@a.b.c", "[overrides]\n\"@x.y.z\" = \"1.0.0\"\n"),
            );
            let error = format!("{:#}", read(dir.path()).unwrap_err());
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn packages_in_one_folder_are_installed_together() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            LIBRARY_FILE,
            &package("@acme.net.http", "[dependencies]\n\"@x.y.z\" = \"1.0.0\"\n"),
        );
        write(
            dir.path(),
            CLI_FILE,
            &package(
                "@acme.net.http-cli",
                "[source]\nroots = [\"cmd\"]\n[dependencies]\n\"@acme.net.http\" = { path = \".\", version = \"1.4.2\" }\n\"@x.y.args\" = \"2.0.0\"\n",
            ),
        );
        let manifest = read(dir.path()).unwrap();
        assert_eq!(manifest.full_name(), "@acme.net.http");
        let wanted: Vec<_> = manifest
            .dependencies
            .iter()
            .map(|(k, v)| format!("{k}{v}"))
            .collect();
        assert_eq!(wanted, ["@x.y.args=2.0.0", "@x.y.z=1.0.0"]);
        // Somebody who uses the library by path gets only what it needs.
        let library = Manifest::parse(&library_text(dir.path()).unwrap().unwrap()).unwrap();
        assert_eq!(library.dependencies.len(), 1);

        write(dir.path(), DAEMON_FILE, &package("@acme.web.daemon", ""));
        let error = format!("{:#}", read(dir.path()).unwrap_err());
        assert!(
            error.contains("share their organization (acme) and project (net)"),
            "{error}"
        );
        write(dir.path(), DAEMON_FILE, &package("@acme.net.http", ""));
        let error = format!("{:#}", read(dir.path()).unwrap_err());
        assert!(error.contains("both name"), "{error}");
    }

    #[test]
    fn both_names_of_the_app_manifest_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        for file in APP_FILES {
            write(dir.path(), file, &package("@a.b.c", ""));
        }
        let error = format!("{:#}", read(dir.path()).unwrap_err());
        assert!(error.contains("two names for the same manifest"), "{error}");
    }

    #[test]
    fn folders_used_by_path_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        write(
            &app,
            ".atto.toml",
            &package(
                "@acme.bar.app",
                "[dependencies]\n\"@acme.bar.baz\" = { path = \"../libs/baz\" }\n",
            ),
        );
        write(
            &dir.path().join("libs/baz"),
            LIBRARY_FILE,
            &package(
                "@acme.bar.baz",
                "[dependencies]\n\"@acme.bar.low\" = { path = \"../low\", version = \"1.4.2\" }\n",
            ),
        );
        let low = dir.path().join("libs/low");
        write(&low, LIBRARY_FILE, &package("@acme.bar.low", ""));
        let text = project_text(&app).unwrap().unwrap();
        let document: Table = toml::from_str(&text).unwrap();
        assert_eq!(
            document["overrides"]["path"]["@acme.bar.baz"].as_str(),
            Some("../libs/baz")
        );
        assert_eq!(
            document["overrides"]["path"]["@acme.bar.low"].as_str(),
            Some("../libs/low")
        );

        write(
            &low,
            LIBRARY_FILE,
            &package("@acme.bar.low", "").replace("1.4.2", "1.5.0"),
        );
        assert!(format!("{:#}", project_text(&app).unwrap_err()).contains("has the version 1.5.0"));
        write(&low, LIBRARY_FILE, &package("@acme.bar.other", ""));
        assert!(
            format!("{:#}", project_text(&app).unwrap_err()).contains("is named @acme.bar.other")
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("real"),
            LIBRARY_FILE,
            &package("@acme.bar.baz", ""),
        );
        std::os::unix::fs::symlink("real", dir.path().join("link")).unwrap();
        write(
            dir.path(),
            ".atto.toml",
            &package(
                "@acme.bar.app",
                "[dependencies]\n\"@acme.bar.baz\" = { path = \"link\" }\n",
            ),
        );
        assert!(format!("{:#}", project_text(dir.path()).unwrap_err()).contains("is a link"));
        std::os::unix::fs::symlink("real/.atto.pkg.toml", dir.path().join(CLI_FILE)).unwrap();
        assert!(format!("{:#}", project_text(dir.path()).unwrap_err()).contains("regular file"));
    }
}
