use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use zed_interfaces::manifest::Manifest;
use zed_interfaces::paths::{MANIFEST_FILE, ZED_HOME_DIR_NAME};

use zed_interfaces::mirror::{MirrorDescriptorV1, MirrorKindV1, default_public_mirrors};

use crate::cli::Globals;
use crate::local_registry::LocalPortability;
use crate::mirrored_registry::{FallbackPolicy, MirrorContext, TrustAnchors};
use crate::publisher_keys::TrustCache;
use crate::registry::Registry;

const CANONICAL_ZED_HOME_DIR_NAME: &str = ".zpkg";

fn select_default_zed_home(user_home: &Path) -> PathBuf {
    let canonical = user_home.join(CANONICAL_ZED_HOME_DIR_NAME);
    let legacy = user_home.join(ZED_HOME_DIR_NAME);
    if canonical.exists() || !legacy.exists() {
        canonical
    } else {
        legacy
    }
}

pub(crate) fn default_zed_home() -> Result<PathBuf> {
    let user_home =
        dirs::home_dir().context("could not determine home directory; set ZED_PKG_HOME")?;
    Ok(select_default_zed_home(&user_home))
}

#[derive(Debug, Clone)]
pub struct Config {
    pub registry: String,
    pub home: PathBuf,
    pub token: Option<String>,
    pub auth_url: String,
    pub supabase_url: Option<String>,
    pub supabase_key: Option<String>,
    pub interactive: bool,
    /// Extra mirrors from operator configuration, ahead of anything a package
    /// declares. This is where a corporate cache or an air-gapped directory
    /// goes: a site should be able to redirect fetches without editing every
    /// dependency's manifest.
    pub mirrors: Vec<MirrorDescriptorV1>,
    pub fallback: FallbackPolicy,
    /// This machine's filesystem view for the local project registry: path
    /// rewrites across a container boundary, and how registered checkouts are
    /// materialized.
    pub local: LocalPortability,
}

impl Config {
    pub fn from_globals(globals: &Globals) -> Result<Self> {
        let configured_home = match &globals.home {
            Some(h) => h.clone(),
            None => default_zed_home()?,
        };
        // Store paths become symlink targets during installation. Keeping a
        // relative --home here would make that target relative to the nested
        // zed_modules/<org>/ (or node_modules/@<org>/) link directory rather
        // than to the project where the user invoked zed.
        let home = if configured_home.is_absolute() {
            configured_home
        } else {
            std::env::current_dir()
                .context("could not determine current directory")?
                .join(configured_home)
        };
        let registry = crate::registry::canonical_registry_url(&globals.registry)
            .trim_end_matches('/')
            .to_string();
        let auth_url = globals
            .auth_url
            .clone()
            .unwrap_or_else(|| format!("{registry}/shared-auth"))
            .trim_end_matches('/')
            .to_string();
        let mirrors = load_configured_mirrors(&home, &registry)?;
        let cfg = Self {
            registry,
            home,
            token: globals.token.clone(),
            auth_url,
            supabase_url: globals
                .supabase_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.trim_end_matches('/').to_string()),
            supabase_key: globals
                .supabase_key
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            interactive: globals.interactive,
            mirrors,
            local: LocalPortability {
                path_map: globals.local_path_map.clone(),
                link_policy: globals.local_link_policy.map(Into::into),
                ephemeral: globals.local_ephemeral,
            },
            fallback: if globals.no_mirrors {
                FallbackPolicy::Disabled
            } else if globals.trust_mirror_metadata {
                FallbackPolicy::Full
            } else {
                // Bytes-only by default. Falling back for a pinned artifact is
                // always safe — the pin decides — whereas trusting a mirror for
                // *metadata* is a real trust decision, and one an operator
                // should make deliberately rather than discover afterwards.
                FallbackPolicy::ArtifactsOnly
            },
        };
        crate::project_code::configure(&cfg.home, globals.allow_project_code);
        crate::transaction::configure(&cfg.home);
        crate::source_fallback::apply_cli_overrides(
            globals.r2_public_base.clone(),
            globals.r2_public_key.clone(),
            globals.source_fallback,
            globals.allow_unverified_github,
        );
        Ok(cfg)
    }

    /// The mirror policy this invocation runs under, shared by every registry
    /// client it opens (including the ones built inside prefetch workers).
    pub fn mirror_context(&self, anchors: TrustAnchors) -> MirrorContext {
        MirrorContext {
            registry_url: self.registry.clone(),
            configured: self.mirrors.clone(),
            anchors,
            policy: self.fallback,
            trust_cache: TrustCache::new(&self.home),
            max_artifact_bytes: crate::registry::max_artifact_bytes(),
        }
    }

    /// A registry client for the configured registry, with fallback but no
    /// per-package trust anchors. For operations that read one thing and do
    /// not consult a lockfile.
    pub fn open_registry(&self) -> Result<Box<dyn Registry>> {
        self.mirror_context(TrustAnchors::default())
            .open(&self.registry)
    }

    /// A registry client anchored in what a project's lockfile already trusts.
    pub fn open_registry_with(&self, anchors: TrustAnchors) -> Result<Box<dyn Registry>> {
        self.mirror_context(anchors).open(&self.registry)
    }

    /// Explicit token flag/env wins, followed by the refreshable human auth
    /// session and finally a legacy saved registry token.
    pub fn resolve_token(&self) -> Result<Option<String>> {
        if self.token.is_some() {
            return Ok(self.token.clone());
        }
        if let Some(token) = crate::auth::resolve_bearer(self)? {
            return Ok(Some(token));
        }
        Ok(Credentials::load(&self.home)
            .ok()
            .and_then(|c| c.token_for(&self.registry)))
    }

    /// Resolve the dedicated Shared Auth delegation used only for private
    /// package reads. Explicit/legacy registry tokens remain the write lane.
    pub fn resolve_private_read_token(&self) -> Result<Option<String>> {
        crate::auth::resolve_registry_read_bearer(self)
    }
}

/// Operator-configured mirrors, from `<zed home>/mirrors.toml` and
/// `ZED_PKG_MIRRORS`.
///
/// A malformed configuration file is a hard error, not a warning. Mirrors are
/// a resilience mechanism: discovering during an outage that the file has been
/// silently ignored since a typo three months ago is the exact failure this
/// whole feature exists to prevent.
fn load_configured_mirrors(home: &Path, registry: &str) -> Result<Vec<MirrorDescriptorV1>> {
    #[derive(Debug, Default, Deserialize)]
    struct MirrorsFile {
        #[serde(default, rename = "mirror")]
        mirrors: Vec<MirrorDescriptorV1>,
    }

    let mut mirrors: Vec<MirrorDescriptorV1> = Vec::new();

    // Env first: a CI job pointing at a local cache should win over a stale
    // file baked into an image.
    if let Ok(raw) = std::env::var("ZED_PKG_MIRRORS") {
        for (index, entry) in raw
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .enumerate()
        {
            let mut mirror = if let Some(path) = entry.strip_prefix("file://") {
                let mut mirror = MirrorDescriptorV1::object_store(entry);
                mirror.kind = MirrorKindV1::Directory;
                mirror.url = None;
                mirror.path = Some(path.to_owned());
                mirror
            } else {
                MirrorDescriptorV1::object_store(entry)
            };
            mirror.id = Some(format!("env-{index}"));
            // Ahead of everything but the canonical registry itself.
            mirror.priority = Some(1);
            mirror.validate().map_err(|error| {
                anyhow!("ZED_PKG_MIRRORS entry {} is invalid: {error}", index + 1)
            })?;
            mirrors.push(mirror);
        }
    }

    let path = home.join("mirrors.toml");
    if path.is_file() {
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let parsed: MirrorsFile =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for mirror in parsed.mirrors {
            mirror
                .validate()
                .map_err(|error| anyhow!("{}: {error}", path.display()))?;
            mirrors.push(mirror);
        }
    }

    mirrors.extend(default_public_mirrors(registry));
    Ok(mirrors)
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default)]
    pub registries: BTreeMap<String, RegistryCredentials>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RegistryCredentials {
    pub token: String,
}

impl Credentials {
    fn path(home: &Path) -> PathBuf {
        home.join("credentials.toml")
    }

    pub fn load(home: &Path) -> Result<Self> {
        let path = Self::path(home);
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(&path)?;
        Ok(toml::from_str(&text)?)
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        fs::create_dir_all(home)?;
        let path = Self::path(home);
        let text = toml::to_string_pretty(self)?;
        // Create with 0600 from the first byte — a write-then-chmod leaves a
        // window where the token file is readable at the default umask.
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)?;
            // An existing file keeps its old mode; enforce 0600 either way.
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(text.as_bytes())?;
        }
        #[cfg(not(unix))]
        fs::write(&path, text)?;
        Ok(())
    }

    pub fn token_for(&self, registry: &str) -> Option<String> {
        let saved = |key: &str| self.registries.get(key).map(|r| r.token.clone());
        saved(registry.trim_end_matches('/')).or_else(|| {
            // Tokens for the public registry used to be saved under this address.
            crate::registry::is_public_registry(registry)
                .then(|| saved(crate::registry::WEBSITE_URL))
                .flatten()
        })
    }

    /// The same credentials with this token for the registry.
    #[must_use]
    pub fn with_token(self, registry: &str, token: String) -> Self {
        let key = registry.trim_end_matches('/').to_string();
        Self {
            registries: self
                .registries
                .into_iter()
                .chain([(key, RegistryCredentials { token })])
                .collect(),
        }
    }

    pub fn set_token(&mut self, registry: &str, token: String) {
        self.registries.insert(
            registry.trim_end_matches('/').to_string(),
            RegistryCredentials { token },
        );
    }
}

#[derive(Debug)]
struct ManifestOverride {
    project: PathBuf,
    text: String,
}

#[derive(Debug)]
struct ResolvedRequirements {
    project: PathBuf,
    requirements: BTreeMap<String, String>,
}

thread_local! {
    static MANIFEST_OVERRIDE: RefCell<Option<ManifestOverride>> = const { RefCell::new(None) };
    static INSTALL_PREFETCH_CONFIG: RefCell<Option<Config>> = const { RefCell::new(None) };
    static RESOLVED_REQUIREMENTS: RefCell<Option<ResolvedRequirements>> = const { RefCell::new(None) };
}

struct ManifestOverrideGuard;

impl Drop for ManifestOverrideGuard {
    fn drop(&mut self) {
        MANIFEST_OVERRIDE.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

struct InstallPrefetchGuard;

impl Drop for InstallPrefetchGuard {
    fn drop(&mut self) {
        INSTALL_PREFETCH_CONFIG.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

struct ResolvedRequirementsGuard;

impl Drop for ResolvedRequirementsGuard {
    fn drop(&mut self) {
        RESOLVED_REQUIREMENTS.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

fn normalized_project(project: &Path) -> PathBuf {
    fs::canonicalize(project).unwrap_or_else(|_| project.to_path_buf())
}

/// Mark one facade operation so an in-memory manifest proposed by `zed add`
/// or `zed remove` is completely solved before the implementation-local
/// reinstall begins. The context is thread-local and panic-safe; ordinary
/// manifest overrides remain side-effect free.
pub(crate) fn with_install_prefetch<T>(
    cfg: &Config,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    INSTALL_PREFETCH_CONFIG.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err(anyhow!(
                "an install prefetch context is already active on this thread"
            ));
        }
        *slot = Some(cfg.clone());
        Ok(())
    })?;
    let guard = InstallPrefetchGuard;
    let result = operation();
    drop(guard);
    result
}

/// Apply the solver's exact registry selections only to the root consumer
/// manifest. Package manifests read from the immutable store remain untouched.
/// This lets the existing transactional installer materialize one already
/// solved graph instead of independently making greedy version choices.
pub(crate) fn with_resolved_requirements<T>(
    project: &Path,
    requirements: BTreeMap<String, String>,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let project = normalized_project(project);
    RESOLVED_REQUIREMENTS.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err(anyhow!(
                "a resolved dependency graph is already active on this thread"
            ));
        }
        *slot = Some(ResolvedRequirements {
            project,
            requirements,
        });
        Ok(())
    })?;
    let guard = ResolvedRequirementsGuard;
    let result = operation();
    drop(guard);
    result
}

/// Run one installer operation with an in-memory root manifest. Package
/// manifests read from the store still come from disk; only the exact consumer
/// directory is overridden. The guard is thread-local and panic-safe, so a
/// manifestless install never creates or leaves a temporary `.zpkg.toml`.
pub(crate) fn with_manifest_override<T>(
    project: &Path,
    text: String,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    with_manifest_override_for_local_mode(
        project,
        text,
        crate::local_registry::LocalRegistryMode::from_env()?,
        operation,
    )
}

/// The selected mode must govern prefetch as well as materialization. Reading
/// the environment here again can silently undo --local-registry=off/only.
pub(crate) fn with_manifest_override_for_local_mode<T>(
    project: &Path,
    text: String,
    local_mode: crate::local_registry::LocalRegistryMode,
    operation: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let project = normalized_project(project);
    MANIFEST_OVERRIDE.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_some() {
            return Err(anyhow!(
                "a manifest override is already active on this thread"
            ));
        }
        *slot = Some(ManifestOverride {
            project: project.clone(),
            text,
        });
        Ok(())
    })?;
    let guard = ManifestOverrideGuard;
    let prefetch_cfg = INSTALL_PREFETCH_CONFIG.with(|slot| slot.borrow().clone());
    let result = match prefetch_cfg {
        Some(cfg) => {
            let prepared = crate::install_graph::prepare(&project, &cfg, local_mode)?;
            with_resolved_requirements(&project, prepared.exact_requirements(), operation)
        }
        None => operation(),
    };
    drop(guard);
    result
}

fn apply_resolved_requirements(project: &Path, manifest: &mut Manifest) {
    RESOLVED_REQUIREMENTS.with(|slot| {
        let slot = slot.borrow();
        let Some(resolved) = slot.as_ref().filter(|resolved| resolved.project == project) else {
            return;
        };
        for (key, requirement) in &resolved.requirements {
            manifest
                .dependencies
                .insert(key.clone(), requirement.clone());
        }
    });
}

pub fn read_manifest(project: &Path) -> Result<Manifest> {
    let normalized = normalized_project(project);
    let override_text = MANIFEST_OVERRIDE.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|manifest| manifest.project == normalized)
            .map(|manifest| manifest.text.clone())
    });

    let mut manifest = if let Some(text) = override_text {
        Manifest::parse(&text)
            .with_context(|| format!("invalid in-memory manifest for {}", project.display()))?
    } else {
        let text = manifest_text(project)?;
        Manifest::parse(&text)
            .with_context(|| format!("invalid manifest in {}", project.display()))?
    };
    apply_resolved_requirements(&normalized, &mut manifest);
    Ok(manifest)
}

/// The text of `.zpkg.toml`, or of the folder's Atto manifests as one Zed
/// manifest.
pub(crate) fn manifest_text(project: &Path) -> Result<String> {
    let path = project.join(MANIFEST_FILE);
    match fs::read_to_string(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::atto_manifest::project_text(project)?
                .with_context(|| format!("no {MANIFEST_FILE} found in {}", project.display()))
        }
        text => text.with_context(|| format!("reading {}", path.display())),
    }
}

/// The manifest as it is published. It differs from [`read_manifest`] for Atto
/// projects only: there an install also takes what is used by path.
pub(crate) fn read_publish_manifest(project: &Path) -> Result<Manifest> {
    match crate::atto_manifest::publish_text(project)? {
        Some(text) => Manifest::parse(&text)
            .with_context(|| format!("invalid manifest in {}", project.display())),
        None => read_manifest(project),
    }
}

/// The manifest of a package that is used from its own folder, and not from the
/// registry. Of several Atto packages in that folder, it is the library.
pub(crate) fn read_dependency_manifest(directory: &Path) -> Result<Manifest> {
    match crate::atto_manifest::library_text(directory)? {
        Some(text) => Manifest::parse(&text)
            .with_context(|| format!("invalid manifest in {}", directory.display())),
        None => read_manifest(directory),
    }
}

pub fn write_manifest(project: &Path, manifest: &Manifest) -> Result<()> {
    let mut text = manifest.to_toml_string()?;
    if let Some(consumes_gitmodules) =
        crate::git_submodules::manifest_gitmodules_consumption(project)?
    {
        text = crate::git_submodules::set_manifest_consumes_gitmodules(&text, consumes_gitmodules)?;
    }
    fs::write(project.join(MANIFEST_FILE), text)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASIC_MANIFEST: &str = r#"
[package]
org = "manifestless"
name = "consumer"
version = "0.0.0"

[package.repository]
vcs = "git"
url = "https://localhost/manifestless/consumer"

[dependencies]
"acme/http-kit" = "^1"
"#;

    #[test]
    fn manifest_override_is_scoped_and_never_written_to_disk() {
        let project = tempfile::tempdir().unwrap();

        with_manifest_override(project.path(), BASIC_MANIFEST.to_string(), || {
            let manifest = read_manifest(project.path())?;
            assert_eq!(
                manifest
                    .dependencies
                    .get("acme/http-kit")
                    .map(String::as_str),
                Some("^1")
            );
            assert!(!project.path().join(MANIFEST_FILE).exists());
            Ok(())
        })
        .unwrap();

        assert!(read_manifest(project.path()).is_err());
        assert!(!project.path().join(MANIFEST_FILE).exists());
    }

    #[test]
    fn manifest_rewrite_preserves_gitmodules_consumption_declaration() {
        let project = tempfile::tempdir().unwrap();
        fs::write(
            project.path().join(MANIFEST_FILE),
            format!("{BASIC_MANIFEST}\n[interop.git]\nconsume_gitmodules = true\n"),
        )
        .unwrap();
        let manifest = read_manifest(project.path()).unwrap();

        write_manifest(project.path(), &manifest).unwrap();

        assert_eq!(
            crate::git_submodules::manifest_gitmodules_consumption(project.path()).unwrap(),
            Some(true)
        );
    }

    #[test]
    fn nested_manifest_overrides_fail_closed() {
        let project = tempfile::tempdir().unwrap();
        let error = with_manifest_override(project.path(), BASIC_MANIFEST.to_string(), || {
            with_manifest_override(project.path(), BASIC_MANIFEST.to_string(), || Ok(()))
        })
        .unwrap_err();
        assert!(error.to_string().contains("already active"));
    }

    #[test]
    fn solved_requirements_are_consumer_scoped_and_restored() {
        let project = tempfile::tempdir().unwrap();
        let dependency = tempfile::tempdir().unwrap();
        fs::write(project.path().join(MANIFEST_FILE), BASIC_MANIFEST).unwrap();
        fs::write(dependency.path().join(MANIFEST_FILE), BASIC_MANIFEST).unwrap();

        with_resolved_requirements(
            project.path(),
            BTreeMap::from([
                ("acme/http-kit".to_string(), "=1.5.0".to_string()),
                ("acme/transitive".to_string(), "=2.0.0".to_string()),
            ]),
            || {
                let root = read_manifest(project.path())?;
                assert_eq!(
                    root.dependencies.get("acme/http-kit").map(String::as_str),
                    Some("=1.5.0")
                );
                assert_eq!(
                    root.dependencies.get("acme/transitive").map(String::as_str),
                    Some("=2.0.0")
                );
                let package = read_manifest(dependency.path())?;
                assert_eq!(
                    package
                        .dependencies
                        .get("acme/http-kit")
                        .map(String::as_str),
                    Some("^1")
                );
                assert!(!package.dependencies.contains_key("acme/transitive"));
                Ok(())
            },
        )
        .unwrap();

        let restored = read_manifest(project.path()).unwrap();
        assert_eq!(
            restored
                .dependencies
                .get("acme/http-kit")
                .map(String::as_str),
            Some("^1")
        );
        assert!(!restored.dependencies.contains_key("acme/transitive"));
    }

    #[test]
    fn nested_solved_graphs_fail_closed() {
        let project = tempfile::tempdir().unwrap();
        let error = with_resolved_requirements(project.path(), BTreeMap::new(), || {
            with_resolved_requirements(project.path(), BTreeMap::new(), || Ok(()))
        })
        .unwrap_err();
        assert!(error.to_string().contains("already active"));
    }

    #[test]
    fn install_prefetch_context_is_scoped_and_nested_contexts_fail_closed() {
        let home = tempfile::tempdir().unwrap();
        let cfg = Config {
            registry: "file:///unused".to_string(),
            home: home.path().to_path_buf(),
            token: None,
            auth_url: "https://localhost/unused".to_string(),
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            mirrors: Vec::new(),
            fallback: crate::mirrored_registry::FallbackPolicy::Disabled,
            local: Default::default(),
        };

        with_install_prefetch(&cfg, || {
            let active = INSTALL_PREFETCH_CONFIG.with(|slot| slot.borrow().is_some());
            assert!(active);
            let nested = with_install_prefetch(&cfg, || Ok(())).unwrap_err();
            assert!(nested.to_string().contains("already active"));
            Ok(())
        })
        .unwrap();

        let active = INSTALL_PREFETCH_CONFIG.with(|slot| slot.borrow().is_some());
        assert!(!active);
    }

    #[test]
    fn relative_home_is_resolved_from_the_invocation_directory() {
        let globals = Globals {
            registry: "https://reg.example.com/".to_string(),
            home: Some(PathBuf::from(".zed-home")),
            token: None,
            auth_url: None,
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            git_submodules: false,
            no_mirrors: false,
            trust_mirror_metadata: false,
            r2_public_base: None,
            r2_public_key: None,
            source_fallback: true,
            allow_unverified_github: false,
            allow_project_code: None,
            local_path_map: None,
            local_link_policy: None,
            local_ephemeral: false,
        };
        let cfg = Config::from_globals(&globals).unwrap();

        assert!(cfg.home.is_absolute());
        assert_eq!(cfg.home, std::env::current_dir().unwrap().join(".zed-home"));
        assert_eq!(cfg.registry, "https://reg.example.com");
    }

    #[test]
    fn default_home_prefers_new_location_but_preserves_legacy_only_store() -> Result<()> {
        let home = tempfile::tempdir()?;
        assert_eq!(
            select_default_zed_home(home.path()),
            home.path().join(CANONICAL_ZED_HOME_DIR_NAME)
        );

        fs::create_dir_all(home.path().join(ZED_HOME_DIR_NAME))?;
        assert_eq!(
            select_default_zed_home(home.path()),
            home.path().join(ZED_HOME_DIR_NAME)
        );

        fs::create_dir_all(home.path().join(CANONICAL_ZED_HOME_DIR_NAME))?;
        assert_eq!(
            select_default_zed_home(home.path()),
            home.path().join(CANONICAL_ZED_HOME_DIR_NAME)
        );
        Ok(())
    }

    #[test]
    fn credentials_roundtrip_normalizes_registry_slashes() {
        let home = tempfile::tempdir().unwrap();
        let mut creds = Credentials::default();
        // Stored with a trailing slash, looked up without — and vice versa —
        // must hit the same entry.
        creds.set_token("https://reg.example.com/", "tok-a".to_string());
        creds.save(home.path()).unwrap();

        let mut loaded = Credentials::load(home.path()).unwrap();
        assert_eq!(
            loaded.token_for("https://reg.example.com").as_deref(),
            Some("tok-a")
        );
        assert_eq!(
            loaded.token_for("https://reg.example.com/").as_deref(),
            Some("tok-a")
        );
        assert_eq!(loaded.token_for("https://other.example.com"), None);

        // Saved before the public registry had an address of its own.
        assert_eq!(loaded.token_for("https://registry.zpkg.net"), None);
        loaded.set_token("https://zpkg.net", "old".into());
        assert_eq!(
            loaded.token_for("https://registry.zpkg.net").as_deref(),
            Some("old")
        );
        assert_eq!(loaded.token_for("https://other.example.com"), None);
        loaded.set_token("https://registry.zpkg.net", "new".into());
        assert_eq!(
            loaded.token_for("https://registry.zpkg.net").as_deref(),
            Some("new")
        );
    }

    #[test]
    fn credentials_load_without_file_is_empty_not_an_error() {
        let home = tempfile::tempdir().unwrap();
        let creds = Credentials::load(home.path()).unwrap();
        assert!(creds.registries.is_empty());
    }

    #[test]
    fn credentials_load_rejects_malformed_toml() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("credentials.toml"), "not = [valid").unwrap();
        assert!(Credentials::load(home.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn credentials_file_is_0600_even_over_a_lax_existing_file() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("credentials.toml");

        let mut creds = Credentials::default();
        creds.set_token("https://reg.example.com", "s3cret".to_string());
        creds.save(home.path()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "fresh credentials file must be 0600");

        // An existing file keeps its inode (and would keep its old mode);
        // save() must clamp it back down rather than trust it.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        creds.save(home.path()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "re-saving must re-enforce 0600");
    }

    #[test]
    fn resolve_token_prefers_explicit_over_saved_credentials() {
        let home = tempfile::tempdir().unwrap();
        let mut creds = Credentials::default();
        creds.set_token("https://reg.example.com", "from-file".to_string());
        creds.save(home.path()).unwrap();

        let explicit = Config {
            registry: "https://reg.example.com".to_string(),
            home: home.path().to_path_buf(),
            token: Some("from-flag".to_string()),
            auth_url: "https://reg.example.com/shared-auth".to_string(),
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            mirrors: Vec::new(),
            fallback: crate::mirrored_registry::FallbackPolicy::Disabled,
            local: Default::default(),
        };
        assert_eq!(
            explicit.resolve_token().unwrap().as_deref(),
            Some("from-flag")
        );

        let fallback = Config {
            token: None,
            ..explicit.clone()
        };
        assert_eq!(
            fallback.resolve_token().unwrap().as_deref(),
            Some("from-file")
        );

        let unknown_registry = Config {
            registry: "https://elsewhere.example.com".to_string(),
            home: home.path().to_path_buf(),
            token: None,
            auth_url: "https://elsewhere.example.com/shared-auth".to_string(),
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            mirrors: Vec::new(),
            fallback: crate::mirrored_registry::FallbackPolicy::Disabled,
            local: Default::default(),
        };
        assert_eq!(unknown_registry.resolve_token().unwrap(), None);
    }

    #[test]
    fn resolve_token_survives_a_corrupt_credentials_file() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("credentials.toml"), "not = [valid").unwrap();
        let cfg = Config {
            registry: "https://reg.example.com".to_string(),
            home: home.path().to_path_buf(),
            token: None,
            auth_url: "https://reg.example.com/shared-auth".to_string(),
            supabase_url: None,
            supabase_key: None,
            interactive: false,
            mirrors: Vec::new(),
            fallback: crate::mirrored_registry::FallbackPolicy::Disabled,
            local: Default::default(),
        };
        // A corrupt file must degrade to "no saved token", not a panic/err.
        assert_eq!(cfg.resolve_token().unwrap(), None);
    }
}
