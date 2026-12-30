//! Read-only, offline project inspection for IDE integrations.
//!
//! `zed inspect` is intentionally dispatched before the ordinary CLI startup
//! path so it never loads credentials, initializes registry clients, or runs
//! transaction recovery. The implementation only reads project and local-store
//! metadata and emits one JSON document on stdout.

use crate::names::Named;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::error::ErrorKind;
use clap::{Command, CommandFactory, Parser, ValueEnum};
use serde::Serialize;
use zed_interfaces::lockfile::Lockfile;
use zed_interfaces::manifest::Manifest;
use zed_interfaces::paths::{LOCKFILE_FILE, MANIFEST_FILE, MODULES_DIR, store_entry_rel};

pub const SCHEMA_VERSION: &str = "1.1";
const MAX_INSPECTION_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
#[value(rename_all = "lower")]
pub enum InspectFormat {
    Json,
}

#[derive(Debug, Parser)]
#[command(
    name = "inspect",
    about = "Inspect local Zed package state without mutation or network access"
)]
struct InspectArgs {
    /// Output format. JSON is the stable IDE integration contract.
    #[arg(long, value_enum, default_value = "json")]
    format: InspectFormat,

    /// Existing absolute project root to inspect.
    #[arg(long, value_name = "ABSOLUTE_PATH")]
    root: PathBuf,
}

pub fn command() -> Command {
    InspectArgs::command()
}

/// Intercept `zed inspect` before normal CLI startup loads process configuration
/// or runs recovery. Returns `None` for every other command.
pub fn dispatch(args: &[OsString]) -> Option<Result<i32>> {
    let index = inspect_command_index(args)?;
    let parse_args = std::iter::once(OsString::from("inspect"))
        .chain(args.iter().skip(index + 1).cloned())
        .collect::<Vec<_>>();
    let parsed = match InspectArgs::try_parse_from(parse_args) {
        Ok(parsed) => parsed,
        Err(error) => {
            let kind = error.kind();
            if let Err(print_error) = error.print() {
                return Some(Err(print_error.into()));
            }
            return Some(Ok(
                if matches!(kind, ErrorKind::DisplayHelp | ErrorKind::DisplayVersion) {
                    0
                } else {
                    2
                },
            ));
        }
    };
    Some(run(parsed).map(|()| 0))
}

fn inspect_command_index(args: &[OsString]) -> Option<usize> {
    let mut index = 1;
    while index < args.len() {
        let token = args[index].to_string_lossy();
        if token == "inspect" {
            return Some(index);
        }
        if global_option_takes_value(&token) {
            index += if token.contains('=') { 1 } else { 2 };
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return None;
    }
    None
}

fn global_option_takes_value(token: &str) -> bool {
    const OPTIONS: &[&str] = &[
        "--registry",
        "--home",
        "--token",
        "--auth-url",
        "--supabase-url",
        "--supabase-key",
        "--global-bin-dir",
    ];
    OPTIONS.iter().any(|option| {
        token == *option
            || token
                .strip_prefix(option)
                .is_some_and(|remainder| remainder.starts_with('='))
    })
}

fn run(args: InspectArgs) -> Result<()> {
    debug_assert_eq!(args.format, InspectFormat::Json);
    if !args.root.is_absolute() {
        bail!("--root must be an absolute path");
    }
    if !args.root.is_dir() {
        bail!(
            "--root must name an existing directory: {}",
            args.root.display()
        );
    }
    let root = fs::canonicalize(&args.root)
        .with_context(|| format!("canonicalizing project root {}", args.root.display()))?;
    let report = inspect_project(&root)?;
    let stdout = io::stdout();
    let mut output = stdout.lock();
    serde_json::to_writer(&mut output, &report)?;
    writeln!(&mut output)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Health {
    Healthy,
    Warning,
    Error,
}

#[derive(Debug, Serialize)]
struct InspectReport {
    schema_version: &'static str,
    root: String,
    cli: CliIdentity,
    package: ProjectPackageState,
    workspace_members: Vec<String>,
    adapter_outputs: Vec<AdapterOutput>,
    locked_packages: Vec<LockedPackageState>,
    interop: InteropInspection,
    summary: InspectSummary,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Debug, Serialize)]
struct InteropInspection {
    git_submodules: InteropStatus,
    mise: InteropStatus,
    nix_develop: InteropStatus,
}

#[derive(Debug, Serialize)]
struct InteropStatus {
    detected: bool,
    declared: bool,
    verified: bool,
    source: Option<String>,
}

impl InteropStatus {
    fn absent() -> Self {
        Self {
            detected: false,
            declared: false,
            verified: false,
            source: None,
        }
    }
}

#[derive(Debug, Serialize)]
struct CliIdentity {
    implementation: &'static str,
    command: &'static str,
    offline: bool,
    mutates_project: bool,
    loads_credentials: bool,
}

#[derive(Debug, Serialize)]
struct ProjectPackageState {
    manifest: String,
    lockfile: String,
    materialization_dir: String,
    identity: Option<PackageIdentity>,
}

#[derive(Debug, Serialize)]
struct PackageIdentity {
    org: String,
    name: String,
    version: String,
}

#[derive(Debug, Serialize)]
struct AdapterOutput {
    kind: &'static str,
    path: String,
    present: bool,
}

#[derive(Debug, Serialize)]
struct LockedPackageState {
    org: String,
    name: String,
    version: String,
    sha256: String,
    store_present: Option<bool>,
    materialized: bool,
}

#[derive(Debug, Serialize)]
struct InspectSummary {
    health: Health,
    errors: usize,
    warnings: usize,
    frozen_ready: bool,
    recovery_pending: bool,
}

#[derive(Debug, Serialize)]
struct Diagnostic {
    code: &'static str,
    severity: Severity,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    location: Location,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    actions: Vec<RecommendedAction>,
}

#[derive(Debug, Serialize)]
struct Location {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    column: Option<usize>,
}

#[derive(Debug, Serialize)]
struct RecommendedAction {
    id: &'static str,
    title: &'static str,
    kind: &'static str,
    argv: Vec<&'static str>,
    cwd: String,
    mutates_project: bool,
    requires_network: bool,
    executes_package_code: bool,
}

fn inspect_project(root: &Path) -> Result<InspectReport> {
    let manifest_path = root.join(MANIFEST_FILE);
    let lock_path = root.join(LOCKFILE_FILE);
    let mut diagnostics = Vec::new();

    let manifest = read_manifest(&manifest_path, root, &mut diagnostics);
    let lockfile = read_lockfile(&lock_path, root, &mut diagnostics);

    let materialization_dir = manifest
        .as_ref()
        .and_then(|manifest| manifest.install.dir.as_deref())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(MODULES_DIR));
    let materialization_path = root.join(&materialization_dir);

    let recovery_path = root.join(crate::transaction::STAGING_DIR);
    let recovery_pending = recovery_path.is_dir();
    if recovery_pending {
        diagnostics.push(Diagnostic {
            code: "RECOVERY_PENDING",
            severity: Severity::Warning,
            message: "An interrupted project transaction is present; inspection left it untouched."
                .to_string(),
            detail: None,
            location: location(&recovery_path),
            actions: vec![install_action(
                root,
                true,
                "recover-frozen",
                "Recover with the locked graph",
            )],
        });
    }

    let mut direct_missing = BTreeSet::new();
    if let (Some(manifest), Some(lockfile)) = (&manifest, &lockfile) {
        for dependency in manifest
            .dependencies
            .keys()
            .chain(manifest.build_dependencies.keys())
        {
            if lockfile.find_by_name(dependency).is_none() {
                direct_missing.insert(dependency.clone());
            }
        }
        for dependency in &direct_missing {
            diagnostics.push(Diagnostic {
                code: "LOCK_STALE",
                severity: Severity::Warning,
                message: format!("Direct dependency `{dependency}` is not pinned in the lockfile."),
                detail: None,
                location: location(&lock_path),
                actions: vec![install_action(
                    root,
                    false,
                    "refresh-lock",
                    "Refresh the lockfile",
                )],
            });
        }
    }

    if let Some(lockfile) = &lockfile
        && !lockfile.packages.is_empty()
        && !materialization_path.is_dir()
    {
        diagnostics.push(Diagnostic {
            code: "MATERIALIZATION_MISSING",
            severity: Severity::Warning,
            message: "The lockfile has packages but the materialization directory is absent."
                .to_string(),
            detail: None,
            location: location(&materialization_path),
            actions: vec![install_action(
                root,
                true,
                "restore-frozen",
                "Restore locked packages",
            )],
        });
    }

    let store_root = local_store_root();
    let locked_packages = lockfile
        .as_ref()
        .map(|lockfile| {
            lockfile
                .packages
                .iter()
                .map(|package| {
                    let materialized = materialization_path
                        .join(&package.org)
                        .join(&*package.wire_name())
                        .exists();
                    if materialization_path.is_dir() && !materialized {
                        diagnostics.push(Diagnostic {
                            code: "PACKAGE_NOT_MATERIALIZED",
                            severity: Severity::Warning,
                            message: format!(
                                "Locked package `{}` is not materialized in the project.",
                                package.key()
                            ),
                            detail: None,
                            location: location(
                                &materialization_path
                                    .join(&package.org)
                                    .join(&*package.wire_name()),
                            ),
                            actions: vec![install_action(
                                root,
                                true,
                                "restore-frozen",
                                "Restore locked packages",
                            )],
                        });
                    }
                    LockedPackageState {
                        org: package.org.clone(),
                        name: package.wire_name().into_owned(),
                        version: package.version.clone(),
                        sha256: package.sha256.clone(),
                        store_present: store_root
                            .as_ref()
                            .map(|home| home.join(store_entry_rel(&package.sha256)).is_dir()),
                        materialized,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let interop = InteropInspection {
        git_submodules: inspect_git_submodules(root, &manifest_path, &mut diagnostics),
        mise: inspect_mise(root, &mut diagnostics),
        nix_develop: inspect_nix(root, &mut diagnostics),
    };

    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .count();
    let warnings = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Warning)
        .count();
    let health = if errors > 0 {
        Health::Error
    } else if warnings > 0 {
        Health::Warning
    } else {
        Health::Healthy
    };
    let frozen_ready =
        manifest.is_some() && lockfile.is_some() && direct_missing.is_empty() && !recovery_pending;

    let identity = manifest.as_ref().map(|manifest| PackageIdentity {
        org: manifest.package.org.clone(),
        name: manifest.package.wire_name().into_owned(),
        version: manifest.package.version.clone(),
    });
    let workspace_members = manifest.as_ref().map(workspace_members).unwrap_or_default();

    Ok(InspectReport {
        schema_version: SCHEMA_VERSION,
        root: display(root),
        cli: CliIdentity {
            implementation: "zed-pkg",
            command: "inspect",
            offline: true,
            mutates_project: false,
            loads_credentials: false,
        },
        package: ProjectPackageState {
            manifest: display(&manifest_path),
            lockfile: display(&lock_path),
            materialization_dir: display(&materialization_path),
            identity,
        },
        workspace_members,
        adapter_outputs: adapter_outputs(root),
        locked_packages,
        interop,
        summary: InspectSummary {
            health,
            errors,
            warnings,
            frozen_ready,
            recovery_pending,
        },
        diagnostics,
    })
}

fn inspect_git_submodules(
    root: &Path,
    manifest_path: &Path,
    diagnostics: &mut Vec<Diagnostic>,
) -> InteropStatus {
    let (declared, declaration_valid) =
        match crate::git_submodules::manifest_consumes_gitmodules(root) {
            Ok(declared) => (declared, true),
            Err(error) => {
                diagnostics.push(Diagnostic {
                    code: "GIT_SUBMODULE_DECLARATION_INVALID",
                    severity: Severity::Error,
                    message: "The Git-submodule consumption declaration is invalid.".to_string(),
                    detail: Some(error.to_string()),
                    location: location(manifest_path),
                    actions: Vec::new(),
                });
                (false, false)
            }
        };
    let discovered_root = crate::git_submodules::find_root(root);
    let detected = discovered_root.is_some();
    let source = discovered_root
        .as_ref()
        .map(|project| display(&project.join(".gitmodules")));
    let mut verified = false;

    if declared && !detected {
        diagnostics.push(Diagnostic {
            code: "GIT_SUBMODULES_MISSING",
            severity: Severity::Error,
            message: "Git-submodule consumption is declared without .gitmodules.".to_string(),
            detail: Some(
                "[interop.git].consume_gitmodules is true, but no .gitmodules file was found in the owning checkout."
                    .to_string(),
            ),
            location: location(manifest_path),
            actions: Vec::new(),
        });
    } else if let Some(project) = discovered_root {
        match crate::git_submodules::preflight_gitmodules_metadata(&project) {
            Ok(()) => verified = true,
            Err(error) => diagnostics.push(Diagnostic {
                code: "GIT_SUBMODULES_INVALID",
                severity: Severity::Error,
                message: "Git-submodule metadata failed static validation.".to_string(),
                detail: Some(error.to_string()),
                location: location(&project.join(".gitmodules")),
                actions: Vec::new(),
            }),
        }
        if !declared {
            diagnostics.push(Diagnostic {
                code: "GIT_SUBMODULES_UNDECLARED",
                severity: Severity::Warning,
                message: "The checkout contains .gitmodules, but Zed consumption is not declared."
                    .to_string(),
                detail: Some(
                    "Add [interop.git].consume_gitmodules = true to .zpkg.toml before asking Zed to synchronize the checkout."
                        .to_string(),
                ),
                location: location(manifest_path),
                actions: Vec::new(),
            });
        }
    }

    InteropStatus {
        detected,
        declared,
        verified: verified && declaration_valid,
        source,
    }
}

fn inspect_mise(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> InteropStatus {
    let present = ["mise.toml", ".mise.toml", ".tool-versions"]
        .into_iter()
        .map(|name| root.join(name))
        .filter(|path| path.exists())
        .collect::<Vec<_>>();
    if present.is_empty() {
        return InteropStatus::absent();
    }

    let source = present.first().map(|path| display(path));
    if present.len() > 1 {
        diagnostics.push(Diagnostic {
            code: "MISE_CONFIG_AMBIGUOUS",
            severity: Severity::Error,
            message: "Multiple project-local mise configurations are present.".to_string(),
            detail: Some(
                "Static inspection will not guess which project-local configuration takes precedence."
                    .to_string(),
            ),
            location: location(&present[0]),
            actions: Vec::new(),
        });
        return InteropStatus {
            detected: true,
            declared: true,
            verified: false,
            source,
        };
    }

    let verified = crate::environment::import_mise(root, None, None, true).is_ok();
    if !verified {
        diagnostics.push(Diagnostic {
            code: "MISE_CONFIG_UNVERIFIED",
            severity: Severity::Warning,
            message: "The mise configuration does not satisfy frozen verification.".to_string(),
            detail: Some(
                "The project-local mise configuration and lock were inspected without changing either file."
                    .to_string(),
            ),
            location: location(&present[0]),
            actions: Vec::new(),
        });
    }
    InteropStatus {
        detected: true,
        declared: true,
        verified,
        source,
    }
}

fn inspect_nix(root: &Path, diagnostics: &mut Vec<Diagnostic>) -> InteropStatus {
    let flake = [root.join(".nix/flake.nix"), root.join("flake.nix")]
        .into_iter()
        .find(|path| path.exists());
    let Some(flake) = flake else {
        return InteropStatus::absent();
    };
    let lock = flake.parent().unwrap_or(root).join("flake.lock");
    let mut verified = false;

    if !is_regular_file(&flake) {
        diagnostics.push(Diagnostic {
            code: "NIX_FLAKE_NOT_REGULAR",
            severity: Severity::Error,
            message: "The Nix flake is not a regular file.".to_string(),
            detail: Some("Static inspection refuses indirect or non-regular flakes.".to_string()),
            location: location(&flake),
            actions: Vec::new(),
        });
    } else if !lock.exists() {
        diagnostics.push(Diagnostic {
            code: "NIX_LOCK_MISSING",
            severity: Severity::Warning,
            message: "The Nix flake lock is missing.".to_string(),
            detail: Some(
                "nix develop cannot be assessed reproducibly without the adjacent flake.lock."
                    .to_string(),
            ),
            location: location(&lock),
            actions: Vec::new(),
        });
    } else if !is_regular_file(&lock) {
        diagnostics.push(Diagnostic {
            code: "NIX_LOCK_NOT_REGULAR",
            severity: Severity::Error,
            message: "The Nix flake lock is not a regular file.".to_string(),
            detail: Some(
                "Static inspection refuses indirect or non-regular flake locks.".to_string(),
            ),
            location: location(&lock),
            actions: Vec::new(),
        });
    } else {
        verified = read_bounded_json(&lock).is_ok_and(|value| {
            value
                .get("root")
                .and_then(serde_json::Value::as_str)
                .is_some()
                && value
                    .get("nodes")
                    .and_then(serde_json::Value::as_object)
                    .is_some()
        });
        if !verified {
            diagnostics.push(Diagnostic {
                code: "NIX_LOCK_INVALID",
                severity: Severity::Error,
                message: "The Nix flake lock is invalid.".to_string(),
                detail: Some(
                    "flake.lock must be bounded JSON with root and nodes entries before nix develop is considered reproducible."
                        .to_string(),
                ),
                location: location(&lock),
                actions: Vec::new(),
            });
        }
    }

    InteropStatus {
        detected: true,
        declared: true,
        verified,
        source: Some(display(&flake)),
    }
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
}

fn read_bounded_json(path: &Path) -> Result<serde_json::Value> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("inspecting {}", path.display()))?;
    anyhow::ensure!(
        metadata.file_type().is_file(),
        "{} is not a regular file",
        path.display()
    );
    anyhow::ensure!(
        metadata.len() <= MAX_INSPECTION_FILE_BYTES,
        "{} exceeds the {}-byte inspection limit",
        path.display(),
        MAX_INSPECTION_FILE_BYTES
    );
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
}

fn read_manifest(path: &Path, root: &Path, diagnostics: &mut Vec<Diagnostic>) -> Option<Manifest> {
    let text = match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match crate::atto_manifest::project_text(root) {
                Ok(Some(text)) => Ok(text),
                Ok(None) => Err(error),
                // Reported as an invalid manifest, because this never parses.
                Err(_) => Ok(String::new()),
            }
        }
        text => text,
    };
    match text {
        Ok(text) => match Manifest::parse(&text) {
            Ok(manifest) => Some(manifest),
            Err(_) => {
                diagnostics.push(Diagnostic {
                    code: "MANIFEST_INVALID",
                    severity: Severity::Error,
                    message: "The project manifest is invalid.".to_string(),
                    detail: Some(
                        "Source content and parser excerpts are intentionally omitted from IDE diagnostics."
                            .to_string(),
                    ),
                    location: location(path),
                    actions: Vec::new(),
                });
                None
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            diagnostics.push(Diagnostic {
                code: "MANIFEST_MISSING",
                severity: Severity::Error,
                message: format!("No {MANIFEST_FILE} exists at the selected project root."),
                detail: None,
                location: location(path),
                actions: vec![RecommendedAction {
                    id: "initialize-manifest",
                    title: "Initialize a Zed package manifest",
                    kind: "zed-command",
                    argv: vec!["zed", "init"],
                    cwd: display(root),
                    mutates_project: true,
                    requires_network: false,
                    executes_package_code: false,
                }],
            });
            None
        }
        Err(_) => {
            diagnostics.push(Diagnostic {
                code: "MANIFEST_UNREADABLE",
                severity: Severity::Error,
                message: "The project manifest could not be read.".to_string(),
                detail: None,
                location: location(path),
                actions: Vec::new(),
            });
            None
        }
    }
}

fn read_lockfile(path: &Path, root: &Path, diagnostics: &mut Vec<Diagnostic>) -> Option<Lockfile> {
    match fs::read_to_string(path) {
        Ok(text) => match Lockfile::parse(&text) {
            Ok(lockfile) => Some(lockfile),
            Err(_) => {
                diagnostics.push(Diagnostic {
                    code: "LOCK_INVALID",
                    severity: Severity::Error,
                    message: "The project lockfile is invalid or unsupported.".to_string(),
                    detail: Some(
                        "Source content and parser excerpts are intentionally omitted from IDE diagnostics."
                            .to_string(),
                    ),
                    location: location(path),
                    actions: vec![install_action(root, false, "refresh-lock", "Refresh the lockfile")],
                });
                None
            }
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            diagnostics.push(Diagnostic {
                code: "LOCK_MISSING",
                severity: Severity::Warning,
                message: format!("No {LOCKFILE_FILE} exists at the selected project root."),
                detail: None,
                location: location(path),
                actions: vec![install_action(
                    root,
                    false,
                    "create-lock",
                    "Resolve and create the lockfile",
                )],
            });
            None
        }
        Err(_) => {
            diagnostics.push(Diagnostic {
                code: "LOCK_UNREADABLE",
                severity: Severity::Error,
                message: "The project lockfile could not be read.".to_string(),
                detail: None,
                location: location(path),
                actions: Vec::new(),
            });
            None
        }
    }
}

fn workspace_members(manifest: &Manifest) -> Vec<String> {
    let Some(workspace) = manifest.workspace.as_ref() else {
        return Vec::new();
    };
    serde_json::to_value(workspace)
        .ok()
        .and_then(|value| value.get("members").cloned())
        .and_then(|members| members.as_array().cloned())
        .map(|members| {
            members
                .iter()
                .filter_map(|member| member.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn adapter_outputs(root: &Path) -> Vec<AdapterOutput> {
    const OUTPUTS: &[(&str, &str)] = &[
        ("go-work", ".zed/go.work"),
        ("pythonpath", ".zed/pythonpath"),
        ("cargo-paths", ".zed/cargo-paths.toml"),
        ("pub-deps", ".zed/pub-deps.yaml"),
    ];
    OUTPUTS
        .iter()
        .map(|(kind, relative)| {
            let path = root.join(relative);
            AdapterOutput {
                kind,
                path: display(&path),
                present: path.is_file(),
            }
        })
        .collect()
}

fn local_store_root() -> Option<PathBuf> {
    std::env::var_os("ZED_PKG_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            dirs::home_dir().map(|home| home.join(zed_interfaces::paths::ZED_HOME_DIR_NAME))
        })
}

fn install_action(
    root: &Path,
    frozen: bool,
    id: &'static str,
    title: &'static str,
) -> RecommendedAction {
    let argv = if frozen {
        vec!["zed", "install", "--frozen"]
    } else {
        vec!["zed", "install"]
    };
    RecommendedAction {
        id,
        title,
        kind: "zed-command",
        argv,
        cwd: display(root),
        mutates_project: true,
        requires_network: true,
        executes_package_code: true,
    }
}

fn location(path: &Path) -> Location {
    Location {
        path: display(path),
        line: None,
        column: None,
    }
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
[package]
org = "acme"
name = "demo"
version = "1.0.0"

[package.repository]
vcs = "git"
url = "https://example.invalid/acme/demo"
"#;

    #[test]
    fn healthy_local_project_is_frozen_ready_without_mutation() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(MANIFEST_FILE), MANIFEST).unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert_eq!(report.summary.health, Health::Healthy);
        assert!(report.summary.frozen_ready);
        assert!(report.diagnostics.is_empty());
        assert_eq!(report.package.identity.unwrap().org, "acme");
        assert!(!project.path().join(MODULES_DIR).exists());
    }

    #[test]
    fn malformed_manifest_is_structured_and_does_not_echo_source_secrets() {
        let project = tempfile::tempdir().unwrap();
        let secret = "ghp_fake_secret_that_must_not_escape";
        fs::write(
            project.path().join(MANIFEST_FILE),
            format!("[package\nsecret = \"{secret}\"\n"),
        )
        .unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();

        let report = inspect_project(project.path()).unwrap();
        let json = serde_json::to_string(&report).unwrap();
        assert_eq!(report.summary.health, Health::Error);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "MANIFEST_INVALID")
        );
        assert!(!json.contains(secret));
    }

    #[test]
    fn pending_transaction_is_reported_but_never_recovered() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(MANIFEST_FILE), MANIFEST).unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();
        let staging = project.path().join(crate::transaction::STAGING_DIR);
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("sentinel"), "keep").unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert!(report.summary.recovery_pending);
        assert!(!report.summary.frozen_ready);
        let recovery = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "RECOVERY_PENDING")
            .expect("recovery diagnostic")
            .actions
            .first()
            .expect("recovery action");
        assert!(recovery.mutates_project);
        assert!(recovery.requires_network);
        assert!(recovery.executes_package_code);
        assert_eq!(
            fs::read_to_string(staging.join("sentinel")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn missing_direct_lock_entry_is_reported_as_stale() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join(MANIFEST_FILE),
            format!("{MANIFEST}\n[dependencies]\n\"acme/dep\" = \"^1\"\n"),
        )
        .unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert!(!report.summary.frozen_ready);
        assert!(report.diagnostics.iter().any(|d| d.code == "LOCK_STALE"));
    }

    #[test]
    fn declared_git_submodule_consumption_requires_metadata() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join(MANIFEST_FILE),
            format!("{MANIFEST}\n[interop.git]\nconsume_gitmodules = true\n"),
        )
        .unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert!(report.interop.git_submodules.declared);
        assert!(!report.interop.git_submodules.detected);
        assert!(!report.interop.git_submodules.verified);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "GIT_SUBMODULES_MISSING")
        );
    }

    #[test]
    fn multiple_mise_inputs_are_reported_without_running_mise() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(MANIFEST_FILE), MANIFEST).unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();
        fs::write(project.path().join("mise.toml"), "[tools]\nnode = \"22\"\n").unwrap();
        fs::write(project.path().join(".tool-versions"), "node 22\n").unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert!(report.interop.mise.detected);
        assert!(!report.interop.mise.verified);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "MISE_CONFIG_AMBIGUOUS")
        );
    }

    #[test]
    fn nix_lock_is_validated_as_bounded_data() {
        let project = tempfile::tempdir().unwrap();
        fs::write(project.path().join(MANIFEST_FILE), MANIFEST).unwrap();
        fs::write(project.path().join(LOCKFILE_FILE), "version = 1\n").unwrap();
        fs::write(project.path().join("flake.nix"), "{ outputs = _: {}; }\n").unwrap();
        fs::write(
            project.path().join("flake.lock"),
            r#"{"root":"root","nodes":{"root":{}}}"#,
        )
        .unwrap();

        let report = inspect_project(project.path()).unwrap();
        assert!(report.interop.nix_develop.detected);
        assert!(report.interop.nix_develop.verified);
        assert_eq!(
            report.interop.nix_develop.source.as_deref(),
            Some(display(&project.path().join("flake.nix")).as_str())
        );
    }

    #[test]
    fn command_detection_skips_global_options_without_loading_them() {
        let args = vec![
            OsString::from("zed"),
            OsString::from("--token"),
            OsString::from("ignored-secret"),
            OsString::from("inspect"),
            OsString::from("--root"),
            OsString::from("/tmp/example"),
        ];
        assert_eq!(inspect_command_index(&args), Some(3));
        assert_eq!(std::ffi::OsStr::new("inspect"), args[3].as_os_str());
    }
}
