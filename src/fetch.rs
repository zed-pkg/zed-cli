//! Resolver-only export of a frozen Zed dependency graph.
//!
//! `zed fetch --frozen --output <dir>` verifies the existing `.zpkg.lock`,
//! downloads and extracts each exact artifact through the normal hardened
//! registry/store boundary, and atomically publishes a content-addressed
//! bundle. It never creates project adapters, project references, build-cache
//! output, `zed_modules/`, or a rewritten lockfile.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, CommandFactory, Parser, Subcommand};
use flags2env::BundledFlags2Env;
use serde::Serialize;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;
use zed_interfaces::lockfile::{LockedPackage, Lockfile};
use zed_interfaces::manifest::is_slug;
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::registry::VersionMetadata;

use crate::cli::Globals;
use crate::config::Config;
use crate::mirrored_registry::{TrustAnchors, metadata_from_lock};
use crate::names::Named;
use crate::registry::Registry;
use crate::store::{Store, require_sha256};

const FETCH_CONTRACT: &str = include_str!("../.fetch-cli-flags.toml");
const FETCH_SCHEMA: &str = "zed.fetch/v1";

#[derive(Debug, Clone, Args)]
pub struct FetchArgs {
    /// Use `.zpkg.lock` as the sole dependency authority. Version 1 requires
    /// this explicit opt-in so the command can never silently resolve latest
    /// versions or mutate the lock.
    #[arg(long, env = "ZED_PKG_FROZEN")]
    pub frozen: bool,

    /// New directory to create atomically. It must be outside the project tree
    /// and must not already exist.
    #[arg(long, env = "ZED_PKG_FETCH_OUTPUT", value_name = "DIR")]
    pub output: PathBuf,
}

#[derive(Debug, Parser)]
#[command(
    name = "zed",
    version,
    about = "zed: the universal package manager backed by the VCS hosts you already use"
)]
struct FetchCli {
    #[command(flatten)]
    globals: Globals,

    #[command(subcommand)]
    command: FetchCommand,
}

#[derive(Debug, Subcommand)]
enum FetchCommand {
    /// Verify and export exactly the artifact graph pinned by `.zpkg.lock`.
    Fetch(FetchArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Fetch,
    FetchHelp {
        help_index: usize,
        target_index: usize,
    },
    RootHelp,
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchReport {
    pub output: PathBuf,
    pub packages: usize,
    pub lock_sha256: String,
    /// One line per package that could not be served by its recorded source.
    ///
    /// A bundle built while the registry was down is byte-identical to one
    /// built while it was up — the pins guarantee that — but the *fact* that
    /// it happened belongs in the build log, because it usually means someone
    /// should be paged.
    pub degraded: Vec<String>,
}

#[derive(Debug, Serialize)]
struct FetchIndex {
    schema: &'static str,
    lock_sha256: String,
    packages: Vec<FetchedPackage>,
}

#[derive(Debug, Serialize)]
struct FetchedPackage {
    org: String,
    name: String,
    version: String,
    sha256: String,
    size: u64,
    format: String,
    vcs_tag: String,
    vcs_commit: Option<String>,
    source_kind: &'static str,
    path: String,
}

/// Route only the modular `fetch` command and augmented root help here. Every
/// established command continues through the repository's existing `Cli` enum.
pub fn dispatch(args: Vec<OsString>) -> Option<Result<i32>> {
    match route(&args) {
        Route::Fetch => Some(run_cli(args)),
        Route::FetchHelp {
            help_index,
            target_index,
        } => {
            let mut rewritten = args;
            rewritten[help_index] = OsString::from("fetch");
            rewritten.remove(target_index);
            rewritten.push(OsString::from("--help"));
            Some(run_cli(rewritten))
        }
        Route::RootHelp => Some(print_root_help().map(|()| 0)),
        Route::Existing => None,
    }
}

/// Add the modular command to top-level help and generated shell completions.
pub fn augment_root_command(command: clap::Command) -> clap::Command {
    if command
        .get_subcommands()
        .any(|subcommand| subcommand.get_name() == "fetch")
    {
        return command;
    }

    let fetch = <FetchArgs as Args>::augment_args(
        clap::Command::new("fetch")
            .about("Verify and export exactly the artifact graph pinned by .zpkg.lock"),
    );
    command.subcommand(fetch)
}

fn print_root_help() -> Result<()> {
    let mut command =
        augment_root_command(crate::dev::augment_root_command(crate::cli::Cli::command()));
    command.print_help().context("printing zed help")?;
    println!();
    Ok(())
}

fn run_cli(args: Vec<OsString>) -> Result<i32> {
    let string_args = utf8_args(&args)?;
    normalize_boolean_environment()?;
    validate_fetch_flags(&string_args)?;

    let cli = match FetchCli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let code = error.exit_code();
            error.print().context("printing zed fetch argument error")?;
            return Ok(code);
        }
    };

    let cfg = Config::from_globals(&cli.globals)?;
    let cwd = env::current_dir().context("reading the current directory")?;
    match cli.command {
        FetchCommand::Fetch(options) => {
            let report = run(&cwd, &cfg, options)?;
            for note in &report.degraded {
                // stderr, not stdout: stdout is protocol-safe for automation
                // and must stay parseable when a fetch degrades.
                eprintln!("warning: {note}");
            }
            println!(
                "fetched {} package(s) to {} (lock sha256 {})",
                report.packages,
                report.output.display(),
                report.lock_sha256
            );
            Ok(0)
        }
    }
}

/// Verify and export the exact graph in the nearest ancestor lockfile.
///
/// The output is intentionally not installation-shaped. It contains immutable
/// package payloads addressed by artifact digest plus a source-redacted index:
///
/// ```text
/// output/
/// ├── packages/<sha256>/pkg/...
/// └── metadata/
///     ├── index.json
///     ├── lock.sha256
///     └── zed-version.txt
/// ```
pub fn run(requested_root: &Path, cfg: &Config, options: FetchArgs) -> Result<FetchReport> {
    if !options.frozen {
        bail!("`zed fetch` version 1 is frozen-only; pass --frozen or set ZED_PKG_FROZEN=1");
    }

    let requested_root = fs::canonicalize(requested_root)
        .with_context(|| format!("reading invocation directory {}", requested_root.display()))?;
    let project = lock_root(&requested_root).with_context(|| {
        format!(
            "`zed fetch --frozen` requires {LOCKFILE_FILE} at or above {}",
            requested_root.display()
        )
    })?;
    let lock_path = project.join(LOCKFILE_FILE);
    let lock_bytes = fs::read(&lock_path)
        .with_context(|| format!("reading frozen lockfile {}", lock_path.display()))?;
    let lock_text = std::str::from_utf8(&lock_bytes)
        .with_context(|| format!("{} is not UTF-8", lock_path.display()))?;
    let lock = Lockfile::parse(lock_text).context("parsing frozen lockfile")?;
    let packages = validate_locked_packages(&lock, &cfg.registry)?;
    // Anchored in what this lockfile already established: the mirrors recorded
    // at resolution time and the publisher key pinned on first use.
    let context = cfg.mirror_context(TrustAnchors::from_lockfile(&lock));
    let lock_sha256 = sha256_bytes(&lock_bytes);

    let output = prepare_output_path(&requested_root, &project, &options.output)?;
    let parent = output.parent().context("fetch output has no parent")?;

    // Both temporary directories live beside the final output, so the final
    // directory rename is atomic on one filesystem. The temporary Store is
    // isolated from `ZED_PKG_HOME` and is removed on success or failure.
    let staging = tempfile::Builder::new()
        .prefix(".zed-fetch-bundle-")
        .tempdir_in(parent)
        .context("creating atomic fetch staging directory")?;
    let isolated_store = tempfile::Builder::new()
        .prefix(".zed-fetch-store-")
        .tempdir_in(parent)
        .context("creating isolated fetch store")?;
    let store = Store::new(isolated_store.path());

    fs::create_dir_all(staging.path().join("packages"))?;
    fs::create_dir_all(staging.path().join("metadata"))?;

    let mut registries: BTreeMap<String, Box<dyn Registry>> = BTreeMap::new();
    let mut fetched = Vec::with_capacity(packages.len());
    let mut degraded: Vec<String> = Vec::new();
    for locked in &packages {
        let locked_source = effective_source(locked, &cfg.registry);
        let configured = cfg.registry.trim_end_matches('/');
        // A committed lock can name a machine-local `file://` registry that
        // does not exist here (a throwaway publish directory, another
        // developer's path). The pin, not that path, is the authority, so read
        // the pinned version from the configured registry — and through its
        // fallback, GitHub — and verify it exactly as before.
        let source = if locked_source != configured && missing_local_source(locked_source) {
            degraded.push(format!(
                "{}@{}: the locked local registry is not present on this machine; \
                 reading the pinned version from the configured registry",
                locked.full_name(),
                locked.version
            ));
            configured
        } else {
            locked_source
        };
        if !registries.contains_key(source) {
            registries.insert(source.to_string(), context.open(source)?);
        }
        let registry = registries
            .get(source)
            .context("registry cache lost a just-inserted source")?;
        let metadata = match registry.get_locked_version(locked) {
            Ok(metadata) => {
                verify_registry_metadata(locked, &metadata)?;
                metadata
            }
            // The record the registry would have returned is already pinned in
            // the lock. When the registry cannot answer and the lock names
            // somewhere else to look, a frozen restore proceeds from the pin —
            // which is the authority the store verifies against regardless.
            Err(registry_error)
                if !locked.mirrors.is_empty()
                    && context.policy.allows_artifacts()
                    && !crate::registry::is_final_answer(&registry_error) =>
            {
                degraded.push(format!(
                    "{}@{}: registry unavailable ({}); restoring from the pinned mirrors",
                    locked.full_name(),
                    locked.version,
                    first_line(&registry_error)
                ));
                metadata_from_lock(locked)
            }
            Err(registry_error) => {
                return Err(registry_error).with_context(|| {
                    format!(
                        "reading frozen registry record for {}@{}",
                        locked.full_name(),
                        locked.version
                    )
                });
            }
        };
        let package = ensure_artifact(registry.as_ref(), &store, &metadata)?;

        let relative = PathBuf::from("packages").join(&locked.sha256).join("pkg");
        let destination = staging.path().join(&relative);
        if !destination.exists() {
            copy_package_tree(&package, &destination)?;
        }

        fetched.push(FetchedPackage {
            org: locked.org.clone(),
            name: locked.wire_name().into_owned(),
            version: locked.version.clone(),
            sha256: locked.sha256.clone(),
            size: locked.size,
            format: locked.format.to_string(),
            vcs_tag: locked.vcs_tag.clone(),
            vcs_commit: locked.vcs_commit.clone(),
            source_kind: source_kind(source),
            path: relative.to_string_lossy().replace('\\', "/"),
        });
    }

    let index = FetchIndex {
        schema: FETCH_SCHEMA,
        lock_sha256: lock_sha256.clone(),
        packages: fetched,
    };
    fs::write(
        staging.path().join("metadata/index.json"),
        format!("{}\n", serde_json::to_string_pretty(&index)?),
    )?;
    fs::write(
        staging.path().join("metadata/lock.sha256"),
        format!("{lock_sha256}  {LOCKFILE_FILE}\n"),
    )?;
    fs::write(
        staging.path().join("metadata/zed-version.txt"),
        format!("{}\n", env!("CARGO_PKG_VERSION")),
    )?;

    let staged_path = staging.keep();
    if let Err(error) = fs::rename(&staged_path, &output) {
        let _ = fs::remove_dir_all(&staged_path);
        return Err(error).with_context(|| {
            format!(
                "atomically publishing frozen fetch bundle to {}",
                output.display()
            )
        });
    }

    Ok(FetchReport {
        output,
        packages: packages.len(),
        lock_sha256,
        degraded,
    })
}

fn lock_root(requested: &Path) -> Option<PathBuf> {
    requested
        .ancestors()
        .find(|candidate| candidate.join(LOCKFILE_FILE).is_file())
        .map(Path::to_path_buf)
}

fn validate_locked_packages(
    lock: &Lockfile,
    fallback_registry: &str,
) -> Result<Vec<LockedPackage>> {
    let mut packages = lock.packages.clone();
    packages.sort_by(|left, right| {
        (&left.org, &left.wire_name(), &left.version, &left.sha256).cmp(&(
            &right.org,
            &right.wire_name(),
            &right.version,
            &right.sha256,
        ))
    });

    let mut identities = BTreeSet::new();
    for package in &packages {
        if !package.has_valid_name() {
            bail!(
                "lockfile entry `{}` has an invalid package identity",
                package.key()
            );
        }
        require_sha256(&package.sha256)?;
        if package.version.trim().is_empty() {
            bail!(
                "lockfile entry `{}` has an empty version",
                package.full_name()
            );
        }
        if !identities.insert((package.org.clone(), package.wire_name().into_owned())) {
            bail!(
                "lockfile contains duplicate package identity `{}`; refusing an ambiguous frozen graph",
                package.full_name()
            );
        }
        validate_source(effective_source(package, fallback_registry))?;
    }
    Ok(packages)
}

/// A `file://` lock source whose registry directory is absent on this machine.
/// Immutable Nix store inputs never qualify: a missing store path is a broken
/// derivation, not an outage to route around, and must stay hermetic.
fn missing_local_source(source: &str) -> bool {
    source_kind(source) == "file"
        && reqwest::Url::parse(source)
            .ok()
            .and_then(|url| url.to_file_path().ok())
            .is_some_and(|path| !path.is_dir())
}

fn effective_source<'a>(package: &'a LockedPackage, fallback_registry: &'a str) -> &'a str {
    let source = package.source.trim();
    if source.is_empty() {
        fallback_registry.trim_end_matches('/')
    } else {
        source.trim_end_matches('/')
    }
}

/// Frozen `file:` sources are local only when they have no host, an empty
/// host, or the URL-parser domain `localhost`. The parser lowercases domain
/// hosts, matching `Url::to_file_path()`. IPv4/IPv6 (including loopback)
/// and any other name are non-local: Windows `to_file_path()` would otherwise
/// turn them into UNC paths.
fn file_url_authority_is_local(url: &reqwest::Url) -> bool {
    match url.host_str() {
        None | Some("") | Some("localhost") => true,
        Some(_) => false,
    }
}

fn file_path_is_unc(path: &Path) -> bool {
    path.components().next().is_some_and(|component| {
        matches!(
            component,
            Component::Prefix(prefix) if matches!(
                prefix.kind(),
                std::path::Prefix::UNC(_, _) | std::path::Prefix::VerbatimUNC(_, _)
            )
        )
    })
}

fn validate_source(source: &str) -> Result<()> {
    if source.starts_with("file://") {
        let url = reqwest::Url::parse(source).map_err(|_| {
            anyhow::anyhow!("frozen lockfile contains an invalid file registry source")
        })?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!(
                "frozen file registry sources may not embed credentials, query strings, or fragments"
            );
        }
        if !file_url_authority_is_local(&url) {
            bail!("frozen file registry source is not a local absolute path");
        }
        let path = url.to_file_path().map_err(|_| {
            anyhow::anyhow!("frozen file registry source is not a local absolute path")
        })?;
        if !path.is_absolute() || file_path_is_unc(&path) {
            bail!("frozen file registry source is not a local absolute path");
        }
        return Ok(());
    }
    if source.starts_with("https://") || source.starts_with("http://") {
        let url = reqwest::Url::parse(source).map_err(|_| {
            anyhow::anyhow!("frozen lockfile contains an invalid HTTP registry source")
        })?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            bail!(
                "frozen registry sources may not embed credentials, query strings, or fragments; use an explicit secret-delivery mechanism"
            );
        }
        return Ok(());
    }
    bail!("frozen lockfile contains an unsupported registry source scheme")
}

fn source_kind(source: &str) -> &'static str {
    if let Some(path) = source.strip_prefix("file://") {
        if Path::new(path).starts_with("/nix/store") {
            "immutable-nix-store-input"
        } else {
            "file"
        }
    } else if source.starts_with("https://") {
        "https"
    } else if source.starts_with("http://") {
        "http"
    } else {
        "other"
    }
}

fn verify_registry_metadata(locked: &LockedPackage, metadata: &VersionMetadata) -> Result<()> {
    if metadata.org != locked.org
        || metadata.wire_name() != locked.wire_name()
        || metadata.version != locked.version
    {
        bail!(
            "registry identity changed for {}@{}; refusing frozen fetch",
            locked.full_name(),
            locked.version
        );
    }
    require_sha256(&metadata.sha256)?;
    if metadata.sha256 != locked.sha256 {
        bail!(
            "registry artifact digest changed for {}@{} (lock {} vs registry {}); refusing",
            locked.full_name(),
            locked.version,
            locked.sha256,
            metadata.sha256
        );
    }
    if metadata.size != locked.size {
        bail!(
            "registry artifact size changed for {}@{} (lock {} vs registry {}); refusing",
            locked.full_name(),
            locked.version,
            locked.size,
            metadata.size
        );
    }
    if metadata.format != locked.format {
        bail!(
            "registry artifact format changed for {}@{} (lock {} vs registry {}); refusing",
            locked.full_name(),
            locked.version,
            locked.format,
            metadata.format
        );
    }
    if metadata.vcs_tag != locked.vcs_tag || metadata.vcs_commit != locked.vcs_commit {
        bail!(
            "registry VCS provenance changed for {}@{}; refusing frozen fetch",
            locked.full_name(),
            locked.version
        );
    }
    Ok(())
}

fn ensure_artifact(
    registry: &dyn Registry,
    store: &Store,
    metadata: &VersionMetadata,
) -> Result<PathBuf> {
    require_sha256(&metadata.sha256)?;
    if !metadata.has_valid_name() {
        bail!("registry returned an invalid package identity");
    }
    if store.has(&metadata.sha256) {
        return Ok(store.pkg_dir(&metadata.sha256));
    }
    let cached = store.cached_artifact(&metadata.sha256);
    if !cached.exists() {
        registry.download(metadata, &cached)?;
    }
    store.add_artifact(&cached, &metadata.sha256)
}

fn prepare_output_path(
    requested_root: &Path,
    project: &Path,
    requested_output: &Path,
) -> Result<PathBuf> {
    if requested_output.as_os_str().is_empty()
        || requested_output
            .components()
            .any(|component| component == Component::ParentDir)
    {
        bail!("--output must be a non-empty path without `..` components");
    }

    let raw = if requested_output.is_absolute() {
        requested_output.to_path_buf()
    } else {
        requested_root.join(requested_output)
    };
    let project = fs::canonicalize(project)?;

    // Reject project-tree and project-ancestor destinations before inspecting
    // the parent, so the source tree remains an immutable input on every path.
    if raw.starts_with(&project) || project.starts_with(&raw) {
        bail!(
            "--output must be outside the project tree and may not contain it ({})",
            project.display()
        );
    }
    if fs::symlink_metadata(&raw).is_ok() {
        bail!("fetch output already exists: {}", raw.display());
    }

    let parent = raw.parent().context("fetch output has no parent")?;
    let parent_metadata = fs::metadata(parent).with_context(|| {
        format!(
            "fetch output parent must already exist and be a directory: {}",
            parent.display()
        )
    })?;
    if !parent_metadata.is_dir() {
        bail!(
            "fetch output parent must already exist and be a directory: {}",
            parent.display()
        );
    }
    let canonical_parent = fs::canonicalize(parent)
        .with_context(|| format!("canonicalizing fetch output parent {}", parent.display()))?;
    let name = raw
        .file_name()
        .filter(|name| !name.is_empty())
        .context("fetch output has no directory name")?;
    let output = canonical_parent.join(name);

    // A symlinked parent can redirect an apparently external path back into
    // the project. Canonicalize it before creating staging or final state.
    if output.starts_with(&project) || project.starts_with(&output) {
        bail!("canonical fetch output must remain outside the project tree");
    }
    if fs::symlink_metadata(&output).is_ok() {
        bail!("fetch output already exists: {}", output.display());
    }
    Ok(output)
}

fn copy_package_tree(source: &Path, destination: &Path) -> Result<()> {
    for entry in WalkDir::new(source).follow_links(false).sort_by_file_name() {
        let entry = entry?;
        if entry.depth() == 0 {
            fs::create_dir_all(destination)?;
            continue;
        }
        let relative = entry.path().strip_prefix(source)?;
        let target = destination.join(relative);
        let file_type = entry.file_type();
        if file_type.is_symlink() {
            bail!(
                "verified store package unexpectedly contains a symlink at {}",
                relative.display()
            );
        }
        if file_type.is_dir() {
            fs::create_dir_all(&target)?;
        } else if file_type.is_file() {
            fs::create_dir_all(target.parent().context("package file parent")?)?;
            fs::copy(entry.path(), &target)?;
        } else {
            bail!(
                "verified store package contains unsupported special file {}",
                relative.display()
            );
        }
    }
    Ok(())
}

/// The first line of an error chain. Degradation notes list one line per
/// package; a full multi-line cause chain each would bury the summary.
fn first_line(error: &anyhow::Error) -> String {
    error
        .to_string()
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn route(args: &[OsString]) -> Route {
    let help_requested = args
        .iter()
        .skip(1)
        .any(|value| value == OsStr::new("--help") || value == OsStr::new("-h"));
    let Some((command_index, command)) = first_command(args) else {
        return if help_requested {
            Route::RootHelp
        } else {
            Route::Existing
        };
    };

    match command.as_str() {
        "fetch" => Route::Fetch,
        "help" => match next_positional(args, command_index + 1) {
            Some((target_index, target)) if target == "fetch" => Route::FetchHelp {
                help_index: command_index,
                target_index,
            },
            None => Route::RootHelp,
            _ => Route::Existing,
        },
        _ => Route::Existing,
    }
}

fn first_command(args: &[OsString]) -> Option<(usize, String)> {
    let mut index = 1;
    while index < args.len() {
        let token = args[index].to_string_lossy();
        if token == "--" {
            return next_positional(args, index + 1);
        }
        if global_option_takes_value(&token) {
            index += if token.contains('=') { 1 } else { 2 };
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        return Some((index, token.into_owned()));
    }
    None
}

fn next_positional(args: &[OsString], mut index: usize) -> Option<(usize, String)> {
    while index < args.len() {
        let token = args[index].to_string_lossy();
        if !token.starts_with('-') {
            return Some((index, token.into_owned()));
        }
        index += 1;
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
    ];
    OPTIONS.iter().any(|option| {
        token == *option
            || token
                .strip_prefix(option)
                .is_some_and(|remainder| remainder.starts_with('='))
    })
}

fn utf8_args(args: &[OsString]) -> Result<Vec<String>> {
    args.iter()
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .context("flags-2-env requires UTF-8 command-line arguments")
        })
        .collect()
}

fn validate_fetch_flags(argv: &[String]) -> Result<()> {
    let parser_argv: Vec<String> = argv
        .iter()
        .filter(|token| !matches!(token.as_str(), "--help" | "-h" | "--version" | "-V"))
        .cloned()
        .collect();
    let parsed = parse_embedded(&parser_argv)?;
    if !parsed.unknown_options.is_empty() {
        bail!(
            "flags2env rejected unknown zed fetch option(s): {}",
            parsed
                .unknown_options
                .iter()
                .map(|value| redact_option_value(value))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !parsed.errors.is_empty() {
        bail!(
            "flags2env rejected invalid zed fetch value(s): {}",
            parsed
                .errors
                .iter()
                .map(|value| redact_option_value(value))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(())
}

fn parse_embedded(argv: &[String]) -> Result<flags2env::StructuredParse> {
    let contract_dir = tempfile::tempdir().context("creating zed fetch flags2env directory")?;
    let contract_path = contract_dir.path().join(".cli-flags.toml");
    fs::write(&contract_path, FETCH_CONTRACT).context("writing embedded zed fetch contract")?;
    let contract_path = contract_path
        .to_str()
        .context("embedded zed fetch contract path is not valid UTF-8")?;

    let parser = BundledFlags2Env::new();
    parser
        .audit_config(Some(contract_path))
        .map_err(|error| anyhow::anyhow!("zed fetch flags2env audit failed: {error}"))?;
    parser
        .parse_structured(argv, Some(contract_path))
        .map_err(|error| anyhow::anyhow!("zed fetch flags2env parse failed: {error}"))
}

fn normalize_boolean_environment() -> Result<()> {
    for key in ["ZED_PKG_FROZEN", "ZED_PKG_INTERACTIVE"] {
        let Some(raw) = env::var_os(key) else {
            continue;
        };
        let raw = raw
            .to_str()
            .with_context(|| format!("boolean environment variable `{key}` is not UTF-8"))?;
        let normalized = match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => "true",
            "false" | "0" | "no" | "off" => "false",
            _ => bail!(
                "boolean environment variable `{key}` must be true/false, 1/0, yes/no, or on/off"
            ),
        };
        if raw != normalized {
            // SAFETY: this runs once at process startup before worker threads.
            #[allow(unsafe_code)]
            unsafe {
                env::set_var(key, normalized)
            };
        }
    }
    Ok(())
}

fn redact_option_value(value: &str) -> String {
    match value.split_once('=') {
        Some((option, _)) if option.starts_with('-') => format!("{option}=<redacted>"),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use flate2::{Compression, GzBuilder};
    use serde_json::Value;
    use zed_interfaces::artifact::ArtifactFormat;
    use zed_interfaces::lockfile::LockedPackage;

    use super::*;

    fn config(home: PathBuf) -> Config {
        Config {
            registry: "file:///intentionally-wrong-fallback".to_string(),
            home,
            token: None,
            auth_url: "http://127.0.0.1/unused".to_string(),
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            mirrors: Vec::new(),
            fallback: crate::mirrored_registry::FallbackPolicy::Disabled,
            local: Default::default(),
        }
    }

    fn create_artifact(registry: &Path, files: &[(&str, &[u8])]) -> (String, u64) {
        let archive_dir = tempfile::tempdir().unwrap();
        let archive_path = archive_dir.path().join("artifact.tar.gz");
        let file = fs::File::create(&archive_path).unwrap();
        let encoder = GzBuilder::new()
            .mtime(0)
            .write(file, Compression::default());
        let mut archive = tar::Builder::new(encoder);
        archive.mode(tar::HeaderMode::Deterministic);
        for (path, bytes) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_cksum();
            archive
                .append_data(&mut header, format!("pkg/{path}"), Cursor::new(*bytes))
                .unwrap();
        }
        let encoder = archive.into_inner().unwrap();
        encoder.finish().unwrap();

        let bytes = fs::read(&archive_path).unwrap();
        let sha256 = sha256_bytes(&bytes);
        let size = bytes.len() as u64;
        let destination = registry.join("artifacts").join(format!("{sha256}.tar.gz"));
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::write(destination, bytes).unwrap();
        (sha256, size)
    }

    fn seed_package(
        registry: &Path,
        org: &str,
        name: &str,
        version: &str,
        files: &[(&str, &[u8])],
    ) -> LockedPackage {
        let (sha256, size) = create_artifact(registry, files);
        let metadata = VersionMetadata {
            org: org.to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            version: version.to_string(),
            sha256: sha256.clone(),
            size,
            format: ArtifactFormat::TarGz,
            vcs_tag: format!("v{version}"),
            vcs_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            download_url: "ignored-by-file-registry".to_string(),
            published_at: "1970-01-01T00:00:00Z".to_string(),
            yanked: false,
            mirrors: Vec::new(),
            signatures: Vec::new(),
            registry_received_at: None,
            owner_id: None,
        };
        let version_path = registry
            .join("packages")
            .join(org)
            .join(name)
            .join("versions")
            .join(format!("{version}.json"));
        fs::create_dir_all(version_path.parent().unwrap()).unwrap();
        fs::write(
            version_path,
            serde_json::to_string_pretty(&metadata).unwrap(),
        )
        .unwrap();

        LockedPackage {
            org: org.to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            version: version.to_string(),
            sha256,
            size,
            format: ArtifactFormat::TarGz,
            vcs_tag: format!("v{version}"),
            vcs_commit: metadata.vcs_commit,
            source: format!("file://{}", registry.display()),
            mirrors: Vec::new(),
            signed_by: None,
            signing_key: None,
            owner_id: None,
            unverified: false,
        }
    }

    fn write_lock(project: &Path, packages: Vec<LockedPackage>) -> Vec<u8> {
        let lock = Lockfile {
            version: Lockfile::CURRENT_VERSION,
            packages,
            native_dependencies: Vec::new(),
            nix_adapters: Vec::new(),
            tools: Vec::new(),
        };
        let bytes = lock.to_toml_string().unwrap().into_bytes();
        fs::write(project.join(LOCKFILE_FILE), &bytes).unwrap();
        bytes
    }

    /// Serialize intentionally malformed lock fixtures without invoking the
    /// shared writer's validity checks. Production code never calls this; the
    /// negative tests need malformed bytes to reach the resolver boundary.
    fn write_unchecked_lock(project: &Path, packages: Vec<LockedPackage>) -> Vec<u8> {
        let lock = Lockfile {
            version: Lockfile::CURRENT_VERSION,
            packages,
            native_dependencies: Vec::new(),
            nix_adapters: Vec::new(),
            tools: Vec::new(),
        };
        let bytes = toml::to_string(&lock).unwrap().into_bytes();
        fs::write(project.join(LOCKFILE_FILE), &bytes).unwrap();
        bytes
    }

    fn file_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut files = BTreeMap::new();
        for entry in WalkDir::new(root).sort_by_file_name().into_iter().flatten() {
            if entry.file_type().is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(relative, fs::read(entry.path()).unwrap());
            }
        }
        files
    }

    fn no_fetch_staging(parent: &Path) -> bool {
        fs::read_dir(parent).unwrap().flatten().all(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".zed-fetch-")
        })
    }

    fn assert_source_rejected_without_echo(source: &str, markers: &[&str]) {
        let error = super::validate_source(source).expect_err("source must fail closed");
        let message = format!("{error:#}");
        assert!(
            message.contains("not a local absolute path")
                || message.contains("may not embed")
                || message.contains("invalid file registry source")
                || message.contains("unsupported registry source scheme"),
            "unexpected diagnostic: {message}"
        );
        assert!(
            !message.contains(source),
            "untrusted source was echoed: {message}"
        );
        for marker in markers {
            assert!(
                !message.contains(*marker),
                "secret marker `{marker}` was echoed: {message}"
            );
        }
    }

    #[test]
    fn non_local_file_registry_authority_fails_closed_without_source_echo() {
        assert_source_rejected_without_echo(
            "file://remote-registry/secret-source",
            &["remote-registry", "secret-source"],
        );
        assert_source_rejected_without_echo(
            "file://remote-registry.invalid/private/path",
            &["remote-registry.invalid", "private/path"],
        );
    }

    #[test]
    fn file_authority_localhost_policy_is_exact_and_cross_platform() {
        assert!(super::file_url_authority_is_local(
            &reqwest::Url::parse("file:///tmp/zed-registry").unwrap()
        ));
        assert!(super::file_url_authority_is_local(
            &reqwest::Url::parse("file://localhost/tmp/zed-registry").unwrap()
        ));
        assert!(super::file_url_authority_is_local(
            &reqwest::Url::parse("file:///C:/zed-registry").unwrap()
        ));
        assert!(super::file_url_authority_is_local(
            &reqwest::Url::parse("file://LocalHost/tmp/zed-registry").unwrap()
        ));
        assert!(super::file_url_authority_is_local(
            &reqwest::Url::parse("file://LOCALHOST/tmp/zed-registry").unwrap()
        ));
        for source in [
            "file://remote-registry/secret-source",
            "file://127.0.0.1/tmp/zed-registry",
            "file://[::1]/tmp/zed-registry",
            "file://[fe80::1]/tmp/zed-registry",
        ] {
            let url = reqwest::Url::parse(source).unwrap();
            assert!(
                !super::file_url_authority_is_local(&url),
                "authority must be non-local before to_file_path: {source}"
            );
            assert_source_rejected_without_echo(source, &["secret-source", "zed-registry"]);
        }
        let local_registry = tempfile::tempdir().unwrap();
        let local_url = reqwest::Url::from_directory_path(local_registry.path()).unwrap();
        super::validate_source(local_url.as_str()).unwrap();
        let mut localhost_url = local_url;
        localhost_url.set_host(Some("localhost")).unwrap();
        super::validate_source(localhost_url.as_str()).unwrap();
    }

    #[test]
    fn file_source_query_fragment_and_userinfo_are_rejected_without_echo() {
        assert_source_rejected_without_echo(
            "file:///tmp/zed-registry?token=super-secret-query-value",
            &["super-secret-query-value"],
        );
        assert_source_rejected_without_echo(
            "file:///tmp/zed-registry#super-secret-fragment",
            &["super-secret-fragment"],
        );
        assert_source_rejected_without_echo(
            "file://user:super-secret-password@localhost/tmp/zed-registry",
            &["super-secret-password"],
        );
    }

    #[test]
    fn weakened_windows_unc_acceptance_is_rejected_by_the_authority_classifier() {
        let remote = reqwest::Url::parse("file://remote-registry/secret-source").unwrap();
        assert!(remote.host_str().is_some());
        assert!(!super::file_url_authority_is_local(&remote));
        let weakened_accepts_any_host_on_windows = remote.host_str().is_none();
        assert!(
            !weakened_accepts_any_host_on_windows,
            "suite must keep rejecting remote file authorities"
        );
    }

    #[test]
    fn frozen_fetch_is_deterministic_source_redacted_and_project_read_only() {
        let project = tempfile::tempdir().unwrap();
        let registry = tempfile::tempdir().unwrap();
        let outputs = tempfile::tempdir().unwrap();
        fs::write(project.path().join("owned.txt"), b"consumer-owned\n").unwrap();
        let locked = seed_package(
            registry.path(),
            "acme",
            "http-kit",
            "1.2.3",
            &[
                ("lib/value.txt", b"verified payload\n"),
                (
                    ".zpkg.toml",
                    b"[package]\norg='acme'\nname='http-kit'\nversion='1.2.3'\n",
                ),
            ],
        );
        let lock_bytes = write_lock(project.path(), vec![locked.clone()]);
        let before = file_snapshot(project.path());
        let home = outputs.path().join("global-home-must-not-be-created");
        let cfg = config(home.clone());

        let first = outputs.path().join("first");
        let second = outputs.path().join("second");
        let report = run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: true,
                output: first.clone(),
            },
        )
        .unwrap();
        run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: true,
                output: second.clone(),
            },
        )
        .unwrap();

        assert_eq!(report.packages, 1);
        assert_eq!(report.lock_sha256, sha256_bytes(&lock_bytes));
        assert_eq!(file_snapshot(&first), file_snapshot(&second));
        assert_eq!(file_snapshot(project.path()), before);
        assert!(
            !home.exists(),
            "fetch must not use the ambient global store"
        );
        assert!(
            first
                .join("packages")
                .join(&locked.sha256)
                .join("pkg/lib/value.txt")
                .is_file()
        );

        let index_text = fs::read_to_string(first.join("metadata/index.json")).unwrap();
        assert!(!index_text.contains(&registry.path().to_string_lossy().to_string()));
        let index: Value = serde_json::from_str(&index_text).unwrap();
        assert_eq!(index["schema"], FETCH_SCHEMA);
        assert_eq!(index["lock_sha256"], sha256_bytes(&lock_bytes));
        assert_eq!(index["packages"][0]["source_kind"], "file");
        assert_eq!(index["packages"][0]["sha256"], locked.sha256);
        assert!(no_fetch_staging(outputs.path()));
    }

    #[test]
    fn missing_local_lock_source_reads_the_pin_from_the_configured_registry() {
        let project = tempfile::tempdir().unwrap();
        let registry = tempfile::tempdir().unwrap();
        let outputs = tempfile::tempdir().unwrap();
        let mut locked = seed_package(
            registry.path(),
            "ores-wasm-loaders",
            "owls-interfaces",
            "0.1.1",
            &[("rust/src/lib.rs", b"pub fn owls() {}\n")],
        );
        // The lock was written on a machine whose publish directory is gone.
        let vanished = outputs.path().join("vanished-publish-registry");
        locked.source = format!("file://{}", vanished.display());
        write_lock(project.path(), vec![locked.clone()]);
        let mut cfg = config(outputs.path().join("home"));
        cfg.registry = format!("file://{}", registry.path().display());

        let bundle = outputs.path().join("bundle");
        let report = run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: true,
                output: bundle.clone(),
            },
        )
        .unwrap();

        assert_eq!(report.packages, 1);
        assert_eq!(report.degraded.len(), 1, "{:?}", report.degraded);
        let vanished_text = vanished.to_string_lossy().to_string();
        assert!(
            !report.degraded[0].contains(&vanished_text),
            "diagnostics must not echo the lock source: {:?}",
            report.degraded
        );
        assert!(
            bundle
                .join("packages")
                .join(&locked.sha256)
                .join("pkg/rust/src/lib.rs")
                .is_file()
        );

        assert!(missing_local_source(&locked.source));
        assert!(!missing_local_source(&cfg.registry));
        assert!(!missing_local_source(
            "file:///nix/store/00000000000000000000000000000000-missing-zed-registry"
        ));
        assert!(!missing_local_source("https://registry.zpkg.net"));
    }

    #[test]
    fn tampered_lock_digest_fails_before_atomic_publish() {
        let project = tempfile::tempdir().unwrap();
        let registry = tempfile::tempdir().unwrap();
        let outputs = tempfile::tempdir().unwrap();
        let mut locked = seed_package(
            registry.path(),
            "acme",
            "tamper-target",
            "1.0.0",
            &[("payload.txt", b"trusted\n")],
        );
        // Keep the digest structurally valid so the failure is the intended
        // registry-versus-lock mismatch rather than lock-shape validation.
        locked.sha256 = "f".repeat(64);
        write_lock(project.path(), vec![locked]);
        let output = outputs.path().join("must-not-exist");

        let error = run(
            project.path(),
            &config(outputs.path().join("home")),
            FetchArgs {
                frozen: true,
                output: output.clone(),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("digest changed"));
        assert!(!output.exists());
        assert!(no_fetch_staging(outputs.path()));
    }

    #[test]
    fn fetch_rejects_missing_frozen_opt_in_existing_outputs_and_project_paths() {
        let project = tempfile::tempdir().unwrap();
        let outputs = tempfile::tempdir().unwrap();
        write_lock(project.path(), Vec::new());
        let cfg = config(outputs.path().join("home"));

        let error = run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: false,
                output: outputs.path().join("not-frozen"),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("frozen-only"));

        let existing = outputs.path().join("existing");
        fs::create_dir(&existing).unwrap();
        let error = run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: true,
                output: existing,
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("already exists"));

        let error = run(
            project.path(),
            &cfg,
            FetchArgs {
                frozen: true,
                output: project.path().join("generated"),
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("outside the project tree"));
        assert!(!project.path().join("generated").exists());
    }

    #[test]
    fn duplicate_identities_and_credential_bearing_sources_fail_closed() {
        let project = tempfile::tempdir().unwrap();
        let outputs = tempfile::tempdir().unwrap();
        let package = LockedPackage {
            org: "acme".to_string(),
            project: None,
            name: "duplicate".to_string(),
            version: "1.0.0".to_string(),
            sha256: "a".repeat(64),
            size: 1,
            format: ArtifactFormat::TarGz,
            vcs_tag: "v1.0.0".to_string(),
            vcs_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            source: "file:///registry".to_string(),
            mirrors: Vec::new(),
            signed_by: None,
            signing_key: None,
            owner_id: None,
            unverified: false,
        };
        write_unchecked_lock(project.path(), vec![package.clone(), package]);
        let error = run(
            project.path(),
            &config(outputs.path().join("home")),
            FetchArgs {
                frozen: true,
                output: outputs.path().join("duplicate"),
            },
        )
        .unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("duplicate locked package identity")
                && message.contains("acme/duplicate"),
            "unexpected duplicate diagnostic: {message}"
        );

        let mut credentialed = LockedPackage {
            org: "acme".to_string(),
            project: None,
            name: "credentialed".to_string(),
            version: "1.0.0".to_string(),
            sha256: "b".repeat(64),
            size: 1,
            format: ArtifactFormat::TarGz,
            vcs_tag: "v1.0.0".to_string(),
            vcs_commit: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            source: "https://person:super-secret@example.com/registry".to_string(),
            mirrors: Vec::new(),
            signed_by: None,
            signing_key: None,
            owner_id: None,
            unverified: false,
        };
        write_unchecked_lock(project.path(), vec![credentialed.clone()]);
        let error = run(
            project.path(),
            &config(outputs.path().join("home-2")),
            FetchArgs {
                frozen: true,
                output: outputs.path().join("credentialed"),
            },
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("may not embed credentials"));
        assert!(!message.contains("super-secret"));

        credentialed.source = "https://example.com/registry?token=also-secret".to_string();
        write_unchecked_lock(project.path(), vec![credentialed]);
        let error = run(
            project.path(),
            &config(outputs.path().join("home-3")),
            FetchArgs {
                frozen: true,
                output: outputs.path().join("query-secret"),
            },
        )
        .unwrap_err();
        assert!(!error.to_string().contains("also-secret"));
    }

    #[test]
    fn modular_route_help_and_completion_model_include_fetch() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            route(&args(&["zed", "fetch", "--frozen", "--output", "x"])),
            Route::Fetch
        );
        assert_eq!(
            route(&args(&["zed", "--home", "/tmp/home", "fetch", "--help"])),
            Route::Fetch
        );
        assert!(matches!(
            route(&args(&["zed", "help", "fetch"])),
            Route::FetchHelp { .. }
        ));
        assert_eq!(route(&args(&["zed", "install"])), Route::Existing);

        let command =
            augment_root_command(crate::dev::augment_root_command(crate::cli::Cli::command()));
        let fetch = command
            .get_subcommands()
            .find(|subcommand| subcommand.get_name() == "fetch")
            .expect("fetch command must be visible");
        assert!(
            fetch
                .get_arguments()
                .any(|argument| argument.get_long() == Some("frozen"))
        );
        assert!(
            fetch
                .get_arguments()
                .any(|argument| argument.get_long() == Some("output"))
        );
    }

    #[test]
    fn embedded_fetch_flags_contract_is_valid_and_rejects_unknown_options() {
        let valid = vec![
            "zed".to_string(),
            "fetch".to_string(),
            "--frozen".to_string(),
            "--output".to_string(),
            "/tmp/bundle".to_string(),
        ];
        let parsed = parse_embedded(&valid).unwrap();
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        assert!(
            parsed.unknown_options.is_empty(),
            "{:?}",
            parsed.unknown_options
        );

        let invalid = vec![
            "zed".to_string(),
            "fetch".to_string(),
            "--surprise".to_string(),
        ];
        let parsed = parse_embedded(&invalid).unwrap();
        assert!(!parsed.unknown_options.is_empty());
    }
}
