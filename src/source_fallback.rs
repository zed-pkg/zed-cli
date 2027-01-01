//! Fetch locked packages from GitHub and public R2 while the HTTP registry is down.
//!
//! The backup is used only in an outage ([`crate::registry::is_outage`]), and
//! only for bytes that match a hash the lockfile or the registry supplied. It
//! never picks a version. `--allow-unverified-github` lifts the second rule: a
//! version and hash then come from GitHub, with a warning each time.
//!
//! Loopback `file://` and `http://127.0.0.1` registries stay hermetic: tests
//! and air-gapped mirrors never leak to github.com. Production hosts such as
//! `registry.zpkg.net` fall back to the copies that `zpkg-files/package-files`
//! keeps by hash, then to guessed public R2 keys and GitHub Release assets,
//! then to the GitHub tag archive, repacked exactly as `zed publish` would pack
//! that tag.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::Read as _;
use std::path::{Component, Path};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use flate2::read::GzDecoder;
use serde::Deserialize;
use zed_interfaces::artifact::ArtifactFormat;
use zed_interfaces::lockfile::LockedPackage;
use zed_interfaces::manifest::Manifest;
use zed_interfaces::mirror::MirrorDescriptorV1;
use zed_interfaces::paths::MANIFEST_FILE;
use zed_interfaces::registry::{
    AuditLogResponse, ClaimOrgResponse, PackageMetadata, PublishMeta, PublishResponse,
    SearchResponse, VersionMetadata, YankResponse,
};
use zed_interfaces::source::{
    ArtifactLocator, ArtifactQuery, ArtifactSourceKind, ArtifactsSection, GithubIdentity,
    artifact_locators, github_api_release_url, github_api_repo_url, github_api_tags_url,
    github_raw_manifest_url, github_release_asset_names, github_release_sidecar_names,
    parse_github_identity, resolve_r2_public_base, version_from_git_tag,
};
use zed_interfaces::vcs::Vcs;

use crate::names::Named;
use crate::native_artifact_source::is_other_registry;
use crate::registry::{HttpRegistry, Registry, is_outage};

const DEFAULT_MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_GITHUB_REPO_CANDIDATES: usize = 12;
const GITHUB_REPOSITORY_SEARCH_URL: &str = "https://api.github.com/search/repositories";
/// Public repository, under the package's own organization, whose index maps a
/// package name to the repository that publishes it. Overridable for test orgs.
const ORG_PACKAGE_INDEX_REPO: &str = "zed-packages";
const ORG_PACKAGE_INDEX_FILE: &str = "packages.json";
/// The index is small, operator-authored JSON; a hostile or corrupted one must
/// not be able to turn resolution into an out-of-memory abort.
const MAX_ORG_INDEX_BYTES: u64 = 256 * 1024;
const ORG_PACKAGE_INDEX_SCHEMA: &str = "zed.org-package-index/v1";

/// Releases that hold a copy of every published file, filed by hash. Written by
/// `copy-to-github-releases.mjs` in zed-infra. `ZED_PKG_COPIES_URL` names another
/// place, or none when it is empty.
const PACKAGE_COPIES_BASE: &str = "https://github.com/zpkg-files/package-files/releases/download";

thread_local! {
    static CLI_OVERRIDES: RefCell<Option<CliFallbackOverrides>> = const { RefCell::new(None) };
}

/// Hashes this process took from GitHub with no registry to confirm them.
/// Shared by all threads, because downloads run on workers.
static UNVERIFIED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn note_unverified(sha256: &str) {
    if let Ok(mut hashes) = UNVERIFIED.lock() {
        hashes.insert(sha256.to_ascii_lowercase());
    }
}

/// Whether the lockfile should say that no registry vouched for `version`.
///
/// `previous` is the entry it replaces. Metadata read back from a lockfile has
/// no download address and proves nothing new, so the mark stays until a
/// registry answers.
pub fn is_unverified(version: &VersionMetadata, previous: Option<&LockedPackage>) -> bool {
    let noted = UNVERIFIED
        .lock()
        .is_ok_and(|hashes| hashes.contains(&version.sha256.to_ascii_lowercase()));
    noted
        || version.download_url.is_empty()
            && previous.is_some_and(|locked| {
                locked.unverified
                    && locked.version == version.version
                    && locked.sha256.eq_ignore_ascii_case(&version.sha256)
            })
}

#[derive(Clone)]
struct CliFallbackOverrides {
    r2_public_base: Option<String>,
    r2_public_key: Option<String>,
    enabled: bool,
    allow_unverified: bool,
}

/// Apply clap `--r2-public-*` / `--source-fallback` without writing process env
/// (edition 2024 `set_var` is unsafe). `from_env` overlays these on env values.
pub fn apply_cli_overrides(
    r2_public_base: Option<String>,
    r2_public_key: Option<String>,
    enabled: bool,
    allow_unverified: bool,
) {
    CLI_OVERRIDES.with(|slot| {
        *slot.borrow_mut() = Some(CliFallbackOverrides {
            r2_public_base,
            r2_public_key,
            enabled,
            allow_unverified,
        });
    });
}

fn max_artifact_bytes() -> u64 {
    std::env::var("ZED_PKG_MAX_ARTIFACT_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_ARTIFACT_BYTES)
}

#[derive(Debug, Clone)]
pub struct SourceFallbackConfig {
    pub enabled: bool,
    /// Let GitHub name a version and its hash while the registry is down.
    pub allow_unverified: bool,
    pub r2_public_base: Option<String>,
    pub r2_public_key: Option<String>,
    pub github_token: Option<String>,
    pub allow_loopback: bool,
}

impl SourceFallbackConfig {
    pub fn from_env() -> Self {
        let mut config = Self {
            enabled: env_bool("ZED_PKG_SOURCE_FALLBACK", true),
            allow_unverified: env_bool("ZED_PKG_ALLOW_UNVERIFIED_GITHUB", false),
            r2_public_base: env_nonempty("ZED_PKG_R2_PUBLIC_BASE"),
            r2_public_key: env_nonempty("ZED_PKG_R2_PUBLIC_KEY"),
            github_token: env_nonempty("ZED_PKG_GITHUB_TOKEN")
                .or_else(|| env_nonempty("GITHUB_TOKEN"))
                .or_else(|| env_nonempty("GH_TOKEN")),
            // Test-org / local canaries bind the registry to 127.0.0.1 so they
            // can take it down. Production loopback stays hermetic.
            allow_loopback: env_bool("ZED_PKG_SOURCE_FALLBACK_ALLOW_LOOPBACK", false),
        };
        CLI_OVERRIDES.with(|slot| {
            if let Some(over) = slot.borrow().as_ref() {
                if over.r2_public_base.is_some() {
                    config.r2_public_base = over.r2_public_base.clone();
                }
                if over.r2_public_key.is_some() {
                    config.r2_public_key = over.r2_public_key.clone();
                }
                config.enabled = over.enabled;
                config.allow_unverified = over.allow_unverified;
            }
        });
        config
    }
}

pub struct FallbackRegistry {
    inner: HttpRegistry,
    config: SourceFallbackConfig,
    client: reqwest::blocking::Client,
    /// Only for zpkg.net, or where the user asked for it. The hashes of a
    /// private registry's files are not GitHub's business.
    copies_base: Option<String>,
    cache: Mutex<HashMap<String, VersionMetadata>>,
    github_identities: Mutex<HashMap<String, GithubIdentity>>,
    github_repositories: Mutex<HashMap<String, GithubRepo>>,
    github_tag_cache: Mutex<HashMap<String, Vec<GithubTag>>>,
    github_smart_ref_cache: Mutex<HashMap<String, GitSmartRefs>>,
    github_api_degraded: AtomicBool,
}

impl FallbackRegistry {
    pub fn wrap(inner: HttpRegistry, registry_url: &str) -> Box<dyn Registry> {
        let config = SourceFallbackConfig::from_env();
        if !config.enabled {
            return Box::new(inner);
        }
        if is_loopback_registry(registry_url) && !config.allow_loopback {
            return Box::new(inner);
        }
        match reqwest::blocking::Client::builder()
            .user_agent(concat!("zed-cli/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(15))
            .build()
        {
            Ok(client) => Box::new(Self {
                inner,
                config,
                client,
                copies_base: copies_base(registry_url, std::env::var("ZED_PKG_COPIES_URL").ok()),
                cache: Mutex::new(HashMap::new()),
                github_identities: Mutex::new(HashMap::new()),
                github_repositories: Mutex::new(HashMap::new()),
                github_tag_cache: Mutex::new(HashMap::new()),
                github_smart_ref_cache: Mutex::new(HashMap::new()),
                github_api_degraded: AtomicBool::new(false),
            }),
            Err(_) => Box::new(inner),
        }
    }

    fn r2_base(&self) -> String {
        resolve_r2_public_base(
            None,
            self.config.r2_public_base.as_deref(),
            self.config.r2_public_key.as_deref(),
        )
    }

    /// Fetch a GitHub tag archive and repack it as a Zed artifact. The raw
    /// archive's size is unrelated to the packed artifact's, so only the
    /// global cap bounds the download; the caller verifies the packed digest.
    fn download_tag_archive(
        &self,
        identity: &GithubIdentity,
        url: &str,
        version: &VersionMetadata,
        dest: &Path,
    ) -> Result<()> {
        let raw = tempfile::NamedTempFile::new().context("tag archive tempfile")?;
        match self.config.github_token.as_deref() {
            // github.com/<owner>/<repo>/archive/... is anonymous-only, so a
            // private repository 404s there even with a token. The REST
            // tarball endpoint honours the token and redirects to a signed
            // codeload URL for the same tag.
            Some(token) => {
                let api_url = github_api_tarball_url(identity, &version.vcs_tag);
                download_url(&self.client, &api_url, raw.path(), 0, Some(token))?;
            }
            None => download_url(&self.client, url, raw.path(), 0, None)?,
        }
        repack_tag_archive(
            raw.path(),
            Some(identity),
            &version.org,
            &version.wire_name(),
            &version.version,
            dest,
        )
    }

    /// Record the commit a version's tag points at. Fallback metadata otherwise
    /// carries no commit, and a frozen restore compares VCS provenance against
    /// the lock exactly, so it would refuse a digest-identical artifact. The
    /// commit comes from GitHub, never from the archive; if GitHub cannot say,
    /// the field stays empty and that comparison fails closed as before.
    fn fill_tag_commit(&self, identity: &GithubIdentity, metadata: &mut VersionMetadata) {
        if metadata.vcs_commit.is_some() {
            return;
        }
        let url = format!(
            "{}/commits/{}",
            github_api_repo_url(identity),
            metadata.vcs_tag
        );
        if !self.github_api_degraded.load(Ordering::Relaxed) {
            match self.github_headers(self.client.get(url)).send() {
                Ok(response) if response.status().is_success() => {
                    metadata.vcs_commit = response
                        .json::<GithubCommit>()
                        .ok()
                        .and_then(|commit| commit_sha(&commit.sha));
                    if metadata.vcs_commit.is_some() {
                        return;
                    }
                }
                Ok(response) if github_api_status_is_degradable(response.status()) => {
                    self.github_api_degraded.store(true, Ordering::Relaxed);
                }
                Err(_) => {
                    self.github_api_degraded.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
        metadata.vcs_commit = self
            .github_smart_refs(identity)
            .ok()
            .and_then(|refs| refs.tag_commits.get(&metadata.vcs_tag).cloned())
            .and_then(|sha| commit_sha(&sha));
    }

    fn github_headers(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        let request = request.header("Accept", "application/vnd.github+json");
        match &self.config.github_token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }

    fn cached(&self, org: &str, name: &str, version: &str) -> Option<VersionMetadata> {
        self.cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&cache_key(org, name, version)).cloned())
    }

    fn remember(&self, metadata: VersionMetadata) {
        if let Ok(mut guard) = self.cache.lock() {
            guard.insert(
                cache_key(&metadata.org, &metadata.wire_name(), &metadata.version),
                metadata,
            );
        }
    }

    fn cached_github_identity(&self, org: &str, name: &str) -> Option<GithubIdentity> {
        self.github_identities
            .lock()
            .ok()
            .and_then(|guard| guard.get(&package_key(org, name)).cloned())
    }

    fn remember_github_identity(&self, org: &str, name: &str, identity: &GithubIdentity) {
        if let Ok(mut guard) = self.github_identities.lock() {
            guard.insert(package_key(org, name), identity.clone());
        }
    }

    fn github_repo(&self, identity: &GithubIdentity) -> Result<GithubRepo> {
        let key = github_identity_key(identity);
        if let Some(repo) = self
            .github_repositories
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
        {
            return Ok(repo);
        }

        let api_result = if self.github_api_degraded.load(Ordering::Relaxed) {
            None
        } else {
            Some(
                self.github_headers(self.client.get(github_api_repo_url(identity)))
                    .send(),
            )
        };

        let repo = match api_result {
            Some(Ok(response)) if response.status().is_success() => response
                .json()
                .with_context(|| format!("decode GitHub repository {}", identity.web_url()))?,
            Some(Ok(response)) if github_api_status_is_degradable(response.status()) => {
                self.github_api_degraded.store(true, Ordering::Relaxed);
                self.github_repo_via_smart_http(identity).with_context(|| {
                    format!(
                        "GitHub REST repository lookup for {} returned {}; smart-HTTP fallback also failed",
                        identity.web_url(),
                        response.status()
                    )
                })?
            }
            Some(Ok(response)) => bail!(
                "GitHub repository {} returned {}",
                identity.web_url(),
                response.status()
            ),
            Some(Err(error)) => {
                self.github_api_degraded.store(true, Ordering::Relaxed);
                self.github_repo_via_smart_http(identity).with_context(|| {
                    format!(
                        "GitHub REST repository lookup for {} failed ({error}); smart-HTTP fallback also failed",
                        identity.web_url()
                    )
                })?
            }
            None => self.github_repo_via_smart_http(identity)?,
        };

        if let Ok(mut guard) = self.github_repositories.lock() {
            guard.insert(key, repo.clone());
        }
        Ok(repo)
    }

    fn github_repo_via_smart_http(&self, identity: &GithubIdentity) -> Result<GithubRepo> {
        let refs = self.github_smart_refs(identity)?;
        let default_branch = refs.default_branch.clone().with_context(|| {
            format!(
                "GitHub smart-HTTP advertisement for {} did not report HEAD's branch",
                identity.web_url()
            )
        })?;
        Ok(GithubRepo {
            default_branch,
            html_url: identity.web_url(),
        })
    }

    fn github_manifest(&self, identity: &GithubIdentity, default_branch: &str) -> Result<Manifest> {
        // Admission is bound to GitHub's reported default branch. A stale
        // `main`/`master` branch must never be allowed to self-claim a package
        // when GitHub reports another branch as authoritative.
        self.fetch_manifest(identity, default_branch)
    }

    fn resolve_github_identity(&self, org: &str, name: &str) -> Result<GithubIdentity> {
        // `npm/x` is a package on npm. The GitHub account `npm` is someone else.
        if is_other_registry(org) {
            bail!("{org} packages do not come from GitHub repositories");
        }
        if !github_guess_is_safe(org, name) {
            bail!(
                "refusing unsafe GitHub fallback identity `{package}`",
                package = crate::names::join(org, name)
            );
        }
        if let Some(identity) = self.cached_github_identity(org, name) {
            return Ok(identity);
        }

        let guessed = guessed_github_identity(org, name);
        let guessed_failure = match self.github_repo(&guessed) {
            Ok(repo) => match self.github_manifest(&guessed, &repo.default_branch) {
                Ok(manifest)
                    if manifest_self_claims_github_identity(&manifest, org, name, &guessed) =>
                {
                    self.remember_github_identity(org, name, &guessed);
                    return Ok(guessed);
                }
                Ok(_) => format!(
                    "{} exists but its committed {MANIFEST_FILE} does not self-claim package {package}",
                    guessed.web_url(),
                    package = crate::names::join(org, name)
                ),
                Err(error) => format!(
                    "{} exists but has no admissible {MANIFEST_FILE}: {error:#}",
                    guessed.web_url()
                ),
            },
            Err(error) => format!("{} was unavailable: {error:#}", guessed.web_url()),
        };

        // A package's repository need not be named after it: `next-loggers` is
        // published from `ores-otel/ores.otel.log`, and a repository name is
        // not a valid package slug anyway when it carries dots. The owning
        // organization declares that mapping in a public index, which is read
        // over raw.githubusercontent.com — no API call, so it keeps working
        // when GitHub's unauthenticated API budget is exhausted. The mapping
        // only *locates* a repository: the committed manifest there must still
        // self-claim this exact package, so a wrong entry cannot hijack it.
        let index_failure = match self.index_github_identity(org, name) {
            Ok(identity) => {
                self.remember_github_identity(org, name, &identity);
                return Ok(identity);
            }
            Err(error) => format!("{guessed_failure}; org package index: {error:#}"),
        };

        let discovered = self
            .search_github_identity(org, name)
            .with_context(|| index_failure)?;
        self.remember_github_identity(org, name, &discovered);
        Ok(discovered)
    }

    /// Resolve a package through its organization's declared package index.
    fn index_github_identity(&self, org: &str, name: &str) -> Result<GithubIdentity> {
        if !env_bool("ZED_PKG_ORG_PACKAGE_INDEX", true) {
            bail!("org package index lookups are disabled");
        }
        let url = org_package_index_url(org);
        let response = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .with_context(|| format!("fetch org package index {url}"))?;
        if !response.status().is_success() {
            bail!("org package index {url} returned {}", response.status());
        }
        let mut body = Vec::new();
        response
            .take(MAX_ORG_INDEX_BYTES.saturating_add(1))
            .read_to_end(&mut body)
            .with_context(|| format!("read org package index {url}"))?;
        if body.len() as u64 > MAX_ORG_INDEX_BYTES {
            bail!("org package index {url} exceeds {MAX_ORG_INDEX_BYTES} bytes");
        }
        let index: OrgPackageIndex = serde_json::from_slice(&body)
            .with_context(|| format!("decode org package index {url}"))?;
        let identity = index_repository_for(&index, org, name)?;
        // raw.githubusercontent.com again: locating a package must not spend
        // the API budget the artifact and release lookups still need.
        let manifest = self.fetch_manifest(&identity, "HEAD").with_context(|| {
            format!(
                "org package index names {}, which has no admissible {MANIFEST_FILE}",
                identity.web_url()
            )
        })?;
        if !indexed_claim(&manifest, org, name, &identity) {
            bail!(
                "org package index names {}, whose committed {MANIFEST_FILE} does not self-claim package {package}",
                identity.web_url(),
                package = crate::names::join(org, name)
            );
        }
        Ok(identity)
    }

    fn search_github_identity(&self, org: &str, name: &str) -> Result<GithubIdentity> {
        let query = github_repository_search_query(org, name);
        let response = self
            .github_headers(
                self.client
                    .get(GITHUB_REPOSITORY_SEARCH_URL)
                    .query(&[("q", query.as_str()), ("per_page", "20")]),
            )
            .send()
            .with_context(|| {
                format!(
                    "search GitHub repositories for {package}",
                    package = crate::names::join(org, name)
                )
            })?;
        if !response.status().is_success() {
            bail!(
                "GitHub repository search for {package} returned {}",
                response.status(),
                package = crate::names::join(org, name)
            );
        }
        let search: GithubRepositorySearch = response.json().with_context(|| {
            format!(
                "decode GitHub repository search for {package}",
                package = crate::names::join(org, name)
            )
        })?;
        if !github_search_result_is_complete(&search) {
            bail!(
                "GitHub repository search for {package} returned total_count={} with {} item(s); bounded admission requires a complete result set of at most {} candidates",
                search.total_count,
                search.items.len(),
                MAX_GITHUB_REPO_CANDIDATES,
                package = crate::names::join(org, name)
            );
        }

        let mut matches = Vec::new();
        for repo in search.items {
            let Some(candidate) = parse_github_identity(&repo.html_url) else {
                continue;
            };
            if !candidate.owner.eq_ignore_ascii_case(org) {
                continue;
            }
            let Ok(manifest) = self.github_manifest(&candidate, &repo.default_branch) else {
                continue;
            };
            if manifest_self_claims_github_identity(&manifest, org, name, &candidate) {
                matches.push(candidate);
            }
        }
        matches.sort_by(|left, right| {
            left.owner
                .to_ascii_lowercase()
                .cmp(&right.owner.to_ascii_lowercase())
                .then_with(|| {
                    left.repo
                        .to_ascii_lowercase()
                        .cmp(&right.repo.to_ascii_lowercase())
                })
        });
        matches.dedup_by(|left, right| same_github_identity(left, right));

        match matches.as_slice() {
            [identity] => Ok(identity.clone()),
            [] => {
                let hint = if self.config.github_token.is_none() {
                    "; private repositories also require ZED_PKG_GITHUB_TOKEN, GITHUB_TOKEN, or GH_TOKEN"
                } else {
                    ""
                };
                bail!(
                    "no manifest-validated GitHub repository was found for {package}{hint}",
                    package = crate::names::join(org, name)
                )
            }
            _ => bail!(
                "multiple GitHub repositories claim package identity {package}: {}; refusing ambiguous fallback",
                matches
                    .iter()
                    .map(GithubIdentity::web_url)
                    .collect::<Vec<_>>()
                    .join(", "),
                package = crate::names::join(org, name)
            ),
        }
    }

    fn github_get_package(&self, org: &str, name: &str) -> Result<PackageMetadata> {
        let identity = self.resolve_github_identity(org, name)?;
        let repo = self.github_repo(&identity)?;
        let manifest = self.github_manifest(&identity, &repo.default_branch);
        let tags = self.github_tags(&identity)?;
        let versions = versions_from_tags(&tags);
        let (description, vcs, repo_url, version_scheme, keywords) = match manifest {
            Ok(manifest) => (
                manifest.package.description.clone(),
                manifest.package.repository.vcs,
                manifest.package.repository.url.clone(),
                manifest.package.version_scheme,
                manifest.package.keywords.clone(),
            ),
            Err(_) => (
                None,
                Vcs::Git,
                repo.html_url.clone(),
                Default::default(),
                Vec::new(),
            ),
        };
        Ok(PackageMetadata {
            org: org.to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            description,
            vcs,
            repo_url,
            version_scheme,
            latest: versions.first().cloned(),
            tags: keywords,
            versions,
            mirrors: Vec::new(),
            signing_keys: Vec::new(),
        })
    }

    fn github_get_version(&self, org: &str, name: &str, version: &str) -> Result<VersionMetadata> {
        if let Some(cached) = self.cached(org, name, version) {
            return Ok(cached);
        }
        let identity = self.resolve_github_identity(org, name)?;
        let tag = format!("v{version}");
        if let Some(mut metadata) = self.release_sidecar(&identity, org, name, version, &tag) {
            self.fill_tag_commit(&identity, &mut metadata);
            self.remember(metadata.clone());
            return Ok(metadata);
        }
        if let Some(mut metadata) = self.ghcr_version(&identity, org, name, version, &tag) {
            self.fill_tag_commit(&identity, &mut metadata);
            self.remember(metadata.clone());
            return Ok(metadata);
        }
        // GitHub may be down too. Guess CDN keys from org/name so a public
        // R2 origin can still serve the packed tarball.
        let fetched = self
            .fetch_manifest(&identity, &tag)
            .or_else(|_| self.fetch_manifest(&identity, version));
        let empty = ArtifactsSection::EMPTY;
        let fallback_repo = identity.web_url();
        let (artifacts, repo_url) = match &fetched {
            Ok(manifest) => (
                &manifest.package.artifacts,
                manifest.package.repository.url.as_str(),
            ),
            Err(_) => (&empty, fallback_repo.as_str()),
        };
        let query = ArtifactQuery {
            org,
            name,
            version,
            vcs_tag: &tag,
            sha256: None,
            format: ArtifactFormat::TarGz,
            repo_url: Some(repo_url),
            artifacts: Some(artifacts),
            registry_base: None,
            r2_public_base: self.config.r2_public_base.as_deref(),
            r2_public_key: self.config.r2_public_key.as_deref(),
        };
        let locators = artifact_locators(&query);
        let download_url = locators
            .iter()
            .find(|locator| locator.kind != ArtifactSourceKind::GithubArchive)
            .or_else(|| locators.last())
            .map(|locator| locator.url.clone())
            .context("no fallback locator")?;
        let mut metadata = VersionMetadata {
            org: org.to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            version: version.to_string(),
            sha256: String::new(),
            size: 0,
            format: ArtifactFormat::TarGz,
            vcs_tag: tag,
            vcs_commit: None,
            download_url,
            published_at: "1970-01-01T00:00:00Z".to_string(),
            yanked: false,
            mirrors: fallback_mirrors(&locators, &self.r2_base()),
            signatures: Vec::new(),
            registry_received_at: None,
            owner_id: None,
        };
        self.fill_tag_commit(&identity, &mut metadata);
        self.fill_digest(&mut metadata)?;
        self.remember(metadata.clone());
        Ok(metadata)
    }

    fn fill_digest(&self, metadata: &mut VersionMetadata) -> Result<()> {
        if zed_interfaces::manifest::is_sha256_hex(&metadata.sha256) {
            return Ok(());
        }
        let tmp = tempfile::NamedTempFile::new().context("fallback digest tempfile")?;
        self.download_locators(metadata, tmp.path())?;
        let (sha256, size) = sha256_and_size(tmp.path())?;
        metadata.sha256 = sha256;
        metadata.size = size;
        Ok(())
    }

    fn fetch_manifest(&self, identity: &GithubIdentity, git_ref: &str) -> Result<Manifest> {
        let url = github_raw_manifest_url(identity, git_ref);
        let response = self
            .github_headers(self.client.get(&url))
            .send()
            .with_context(|| format!("fetch {MANIFEST_FILE} from {url}"))?;
        if !response.status().is_success() {
            bail!(
                "{MANIFEST_FILE} not found at {}@{git_ref} ({})",
                identity.web_url(),
                response.status()
            );
        }
        let text = response.text()?;
        Manifest::parse(&text).map_err(|error| anyhow!(error))
    }

    fn github_tags(&self, identity: &GithubIdentity) -> Result<Vec<GithubTag>> {
        let key = github_identity_key(identity);
        if let Some(tags) = self
            .github_tag_cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
        {
            return Ok(tags);
        }

        let api_result = if self.github_api_degraded.load(Ordering::Relaxed) {
            None
        } else {
            Some(
                self.github_headers(self.client.get(github_api_tags_url(identity)))
                    .send(),
            )
        };

        let tags = match api_result {
            Some(Ok(response)) if response.status().is_success() => {
                response.json().unwrap_or_default()
            }
            Some(Ok(response)) if github_api_status_is_degradable(response.status()) => {
                self.github_api_degraded.store(true, Ordering::Relaxed);
                self.github_tags_via_smart_http(identity).with_context(|| {
                    format!(
                        "GitHub REST tags for {} returned {}; smart-HTTP fallback also failed",
                        identity.web_url(),
                        response.status()
                    )
                })?
            }
            Some(Ok(response)) => {
                let hint = if self.config.github_token.is_none()
                    && response.status() == reqwest::StatusCode::NOT_FOUND
                {
                    " (repository may be private; private repositories need ZED_PKG_GITHUB_TOKEN, GITHUB_TOKEN, or GH_TOKEN)"
                } else {
                    ""
                };
                bail!(
                    "GitHub tags for {} returned {}{hint}",
                    identity.web_url(),
                    response.status()
                );
            }
            Some(Err(error)) => {
                self.github_api_degraded.store(true, Ordering::Relaxed);
                self.github_tags_via_smart_http(identity).with_context(|| {
                    format!(
                        "GitHub REST tags for {} failed ({error}); smart-HTTP fallback also failed",
                        identity.web_url()
                    )
                })?
            }
            None => self.github_tags_via_smart_http(identity)?,
        };

        if let Ok(mut guard) = self.github_tag_cache.lock() {
            guard.insert(key, tags.clone());
        }
        Ok(tags)
    }

    fn github_tags_via_smart_http(&self, identity: &GithubIdentity) -> Result<Vec<GithubTag>> {
        let refs = self.github_smart_refs(identity)?;
        let mut names: Vec<String> = refs.tag_commits.keys().cloned().collect();
        names.sort();
        Ok(names.into_iter().map(|name| GithubTag { name }).collect())
    }

    fn github_smart_refs(&self, identity: &GithubIdentity) -> Result<GitSmartRefs> {
        let key = github_identity_key(identity);
        if let Some(refs) = self
            .github_smart_ref_cache
            .lock()
            .ok()
            .and_then(|guard| guard.get(&key).cloned())
        {
            return Ok(refs);
        }

        let url = format!(
            "https://github.com/{}/{}.git/info/refs?service=git-upload-pack",
            identity.owner, identity.repo
        );
        let mut request = self
            .client
            .get(&url)
            .header("Accept", "application/x-git-upload-pack-advertisement");
        if let Some(token) = self.config.github_token.as_deref() {
            request = request.basic_auth("x-access-token", Some(token));
        }
        let response = request
            .send()
            .with_context(|| format!("fetch GitHub smart refs from {url}"))?;
        if !response.status().is_success() {
            bail!(
                "GitHub smart refs for {} returned {}",
                identity.web_url(),
                response.status()
            );
        }
        let bytes = response.bytes().context("read GitHub smart refs")?;
        let refs = parse_git_smart_refs(bytes.as_ref())?;
        if let Ok(mut guard) = self.github_smart_ref_cache.lock() {
            guard.insert(key, refs.clone());
        }
        Ok(refs)
    }

    fn release_sidecar(
        &self,
        identity: &GithubIdentity,
        org: &str,
        name: &str,
        version: &str,
        tag: &str,
    ) -> Option<VersionMetadata> {
        let release = if self.github_api_degraded.load(Ordering::Relaxed) {
            None
        } else {
            match self
                .github_headers(self.client.get(github_api_release_url(identity, tag)))
                .send()
            {
                Ok(response) if response.status().is_success() => {
                    response.json::<GithubRelease>().ok()
                }
                Ok(response) if github_api_status_is_degradable(response.status()) => {
                    self.github_api_degraded.store(true, Ordering::Relaxed);
                    None
                }
                Err(_) => {
                    self.github_api_degraded.store(true, Ordering::Relaxed);
                    None
                }
                _ => None,
            }
        };
        for sidecar in github_release_sidecar_names(org, name, version) {
            let url = zed_interfaces::source::github_release_download_url(identity, tag, &sidecar);
            let Ok(response) = self.client.get(&url).send() else {
                continue;
            };
            if !response.status().is_success() {
                continue;
            }
            if let Ok(mut metadata) = response.json::<VersionMetadata>() {
                if metadata.org.is_empty() {
                    metadata.org = org.to_string();
                }
                if metadata.name.is_empty() {
                    (metadata.project, metadata.name) = crate::names::levels(name);
                }
                if metadata.version.is_empty() {
                    metadata.version = version.to_string();
                }
                return Some(metadata);
            }
        }
        release
            .and_then(|release| release_asset_metadata(&release, identity, org, name, version, tag))
    }

    fn ghcr_version(
        &self,
        identity: &GithubIdentity,
        org: &str,
        name: &str,
        version: &str,
        tag: &str,
    ) -> Option<VersionMetadata> {
        use zed_interfaces::source::ghcr_manifest_url;
        let url = ghcr_manifest_url(identity, tag);
        let mut request = self
            .client
            .get(&url)
            .header("Accept", "application/vnd.oci.image.manifest.v1+json");
        if let Some(token) = &self.config.github_token {
            match crate::github_packages::ghcr_registry_token(&self.client, token, identity, "pull")
            {
                Ok(bearer) => request = request.bearer_auth(bearer),
                Err(_) => return None,
            }
        }
        let Ok(response) = request.send() else {
            return None;
        };
        if !response.status().is_success() {
            return None;
        }
        let Ok(manifest) = response.json::<serde_json::Value>() else {
            return None;
        };
        let layer = manifest.get("layers")?.as_array()?.first()?;
        let digest = layer.get("digest")?.as_str()?.to_string();
        let size = layer.get("size")?.as_u64().unwrap_or(0);
        let sha256 = digest
            .strip_prefix("sha256:")
            .unwrap_or(digest.as_str())
            .to_string();
        let repo_url = identity.web_url();
        let locators = artifact_locators(&ArtifactQuery {
            org,
            name,
            version,
            vcs_tag: tag,
            sha256: Some(sha256.as_str()),
            format: ArtifactFormat::TarGz,
            repo_url: Some(repo_url.as_str()),
            artifacts: Some(&ArtifactsSection::EMPTY),
            registry_base: None,
            r2_public_base: self.config.r2_public_base.as_deref(),
            r2_public_key: self.config.r2_public_key.as_deref(),
        });
        Some(VersionMetadata {
            org: org.to_string(),
            project: crate::names::levels(name).0,
            name: crate::names::levels(name).1,
            version: version.to_string(),
            sha256,
            size,
            format: ArtifactFormat::TarGz,
            vcs_tag: tag.to_string(),
            vcs_commit: None,
            download_url: url,
            published_at: "1970-01-01T00:00:00Z".to_string(),
            yanked: false,
            mirrors: locators
                .iter()
                .map(zed_interfaces::mirror::MirrorDescriptorV1::from_locator)
                .collect(),
            signatures: Vec::new(),
            registry_received_at: None,
            owner_id: None,
        })
    }

    fn download_locators(&self, version: &VersionMetadata, dest: &Path) -> Result<()> {
        let mut errors = Vec::new();
        let packed_digest = zed_interfaces::manifest::is_sha256_hex(&version.sha256);
        if !packed_digest && !self.config.allow_unverified {
            bail!("no known hash to check the bytes against");
        }
        // First, because it needs only the hash. The others have to find out
        // which repository the package comes from.
        if let Some(base) = self.copies_base.as_deref().filter(|_| packed_digest) {
            for url in package_copy_urls(base, &version.sha256, version.format) {
                let copied = download_url(&self.client, &url, dest, version.size, None)
                    .and_then(|()| check_hash(dest, &version.sha256));
                match copied {
                    Ok(()) => return Ok(()),
                    Err(error) => errors.push(format!("{url}: {error:#}")),
                }
            }
        }
        // Artifact fallback must use the same manifest-validated canonical repository
        // identity as metadata/version fallback. A cold cache is not permission to
        // regress to the conventional org/name guess because valid repositories can
        // carry suffixes such as `.rs`.
        // With a hash to check, GitHub being unreachable must not stop R2 from
        // serving the bytes, so an unresolved identity becomes the plain guess.
        let identity = match self.resolve_github_identity(&version.org, &version.wire_name()) {
            Ok(identity) => identity,
            Err(_) if packed_digest && github_guess_is_safe(&version.org, &version.wire_name()) => {
                guessed_github_identity(&version.org, &version.wire_name())
            }
            Err(error) => return Err(error),
        };
        let repo_url = identity.web_url();
        let locators = artifact_locators(&ArtifactQuery {
            org: &version.org,
            name: &version.wire_name(),
            version: &version.version,
            vcs_tag: &version.vcs_tag,
            sha256: packed_digest.then_some(version.sha256.as_str()),
            format: version.format,
            repo_url: Some(repo_url.as_str()),
            artifacts: Some(&ArtifactsSection::EMPTY),
            registry_base: None,
            r2_public_base: self.config.r2_public_base.as_deref(),
            r2_public_key: self.config.r2_public_key.as_deref(),
        });
        // The GitHub tag archive stays in the chain even when a digest is
        // pinned. It is the last locator and is repacked deterministically, so
        // a digest derived from it is reproducible, and every caller verifies
        // the bytes against the pin. Skipping it broke installs whose digest
        // had been derived from that same archive in another registry instance.
        for locator in locators {
            if locator.kind == ArtifactSourceKind::Registry {
                continue;
            }
            let result = if locator.kind == ArtifactSourceKind::GithubPackages {
                crate::github_packages::download_ghcr_layer(
                    &self.client,
                    self.config.github_token.as_deref(),
                    &locator.url,
                    dest,
                    version.size,
                    max_artifact_bytes(),
                )
            } else if locator.kind == ArtifactSourceKind::GithubArchive {
                self.download_tag_archive(&identity, &locator.url, version, dest)
            } else {
                download_url(&self.client, &locator.url, dest, version.size, None)
            };
            let result = result.and_then(|()| {
                if packed_digest {
                    check_hash(dest, &version.sha256)?;
                }
                Ok(())
            });
            match result {
                Ok(()) => return Ok(()),
                Err(error) => errors.push(format!("{}: {error:#}", locator.url)),
            }
        }
        bail!(
            "no GitHub/R2/GHCR fallback succeeded for {}@{} ({})",
            version.key(),
            version.version,
            errors.join("; ")
        )
    }
}

impl Registry for FallbackRegistry {
    fn get_package(&self, org: &str, name: &str) -> Result<PackageMetadata> {
        match self.inner.get_package(org, name) {
            Ok(package) => Ok(package),
            Err(error) if !is_outage(&error) => Err(error),
            Err(error) if is_other_registry(org) => Err(error),
            Err(error) if !self.config.allow_unverified => {
                Err(error.context(needs_registry(&crate::names::join(org, name))))
            }
            Err(error) => match self.github_get_package(org, name) {
                Ok(package) => {
                    eprintln!(
                        "warning: {package}: the registry is down, so its versions come from GitHub and nobody has verified them ({error})",
                        package = crate::names::join(org, name)
                    );
                    Ok(package)
                }
                Err(fallback) => Err(error.context(format!(
                    "registry unavailable and the GitHub fallback also failed: {fallback:#}"
                ))),
            },
        }
    }

    fn get_version(&self, org: &str, name: &str, version: &str) -> Result<VersionMetadata> {
        match self.inner.get_version(org, name, version) {
            Ok(metadata) => Ok(metadata),
            Err(error) if !is_outage(&error) => Err(error),
            Err(error) if is_other_registry(org) => Err(error),
            Err(error) if !self.config.allow_unverified => {
                Err(error.context(needs_registry(&format!(
                    "{package}@{version}",
                    package = crate::names::join(org, name)
                ))))
            }
            Err(error) => match self.github_get_version(org, name, version) {
                Ok(metadata) => {
                    eprintln!(
                        "warning: {package}@{version}: the registry is down, so its hash comes from GitHub and nobody has verified it ({error})",
                        package = crate::names::join(org, name)
                    );
                    note_unverified(&metadata.sha256);
                    Ok(metadata)
                }
                Err(fallback) => Err(error.context(format!(
                    "registry unavailable and the GitHub/R2 fallback also failed: {fallback:#}"
                ))),
            },
        }
    }

    fn get_locked_version(&self, locked: &LockedPackage) -> Result<VersionMetadata> {
        match self.inner.get_locked_version(locked) {
            Err(error) if is_outage(&error) => {
                eprintln!(
                    "warning: {}@{}: the registry is down; using the locked record ({error})",
                    locked.full_name(),
                    locked.version
                );
                Ok(crate::mirrored_registry::metadata_from_lock(locked))
            }
            answer => answer,
        }
    }

    fn download(&self, version: &VersionMetadata, dest: &Path) -> Result<()> {
        match self.inner.download(version, dest) {
            Ok(()) => Ok(()),
            Err(error) if !is_outage(&error) => Err(error),
            Err(error) => match self.download_locators(version, dest) {
                Ok(()) => Ok(()),
                Err(fallback) => Err(error.context(format!(
                    "registry download failed and the GitHub/R2 fallback also failed: {fallback:#}"
                ))),
            },
        }
    }

    fn publish(
        &self,
        meta: &PublishMeta,
        artifact: &Path,
        token: Option<&str>,
    ) -> Result<PublishResponse> {
        self.inner.publish(meta, artifact, token)
    }

    fn claim_org(&self, slug: &str, token: Option<&str>) -> Result<ClaimOrgResponse> {
        self.inner.claim_org(slug, token)
    }

    fn search(&self, query: &str) -> Result<SearchResponse> {
        self.inner.search(query)
    }

    fn yank(
        &self,
        org: &str,
        name: &str,
        version: &str,
        yanked: bool,
        token: Option<&str>,
    ) -> Result<YankResponse> {
        self.inner.yank(org, name, version, yanked, token)
    }

    fn audit_log(
        &self,
        org: &str,
        limit: Option<u64>,
        token: Option<&str>,
    ) -> Result<AuditLogResponse> {
        self.inner.audit_log(org, limit, token)
    }
}

fn needs_registry(package: &str) -> String {
    format!(
        "the registry is down, and {package} is not locked, so there is no hash to check a copy \
         against. Locked packages still install. To accept what GitHub serves without that \
         check, pass --allow-unverified-github"
    )
}

#[derive(Debug, Deserialize)]
struct GithubRepositorySearch {
    total_count: usize,
    items: Vec<GithubRepo>,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRepo {
    default_branch: String,
    #[serde(default)]
    html_url: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

fn release_asset_metadata(
    release: &GithubRelease,
    identity: &GithubIdentity,
    org: &str,
    name: &str,
    version: &str,
    tag: &str,
) -> Option<VersionMetadata> {
    for format in [ArtifactFormat::TarGz, ArtifactFormat::Zip] {
        for asset_name in github_release_asset_names(org, name, version, format.extension()) {
            let Some(asset) = release.assets.iter().find(|asset| asset.name == asset_name) else {
                continue;
            };
            let Some(sha256) = asset
                .digest
                .as_deref()
                .and_then(|digest| digest.strip_prefix("sha256:"))
            else {
                continue;
            };
            if !zed_interfaces::manifest::is_sha256_hex(sha256) || asset.size == 0 {
                continue;
            }
            let Ok(url) = reqwest::Url::parse(&asset.browser_download_url) else {
                continue;
            };
            if url.scheme() != "https"
                || !matches!(url.host_str(), Some(host) if host.eq_ignore_ascii_case("github.com"))
            {
                continue;
            }
            let repo_url = identity.web_url();
            let locators = artifact_locators(&ArtifactQuery {
                org,
                name,
                version,
                vcs_tag: tag,
                sha256: Some(sha256),
                format,
                repo_url: Some(repo_url.as_str()),
                artifacts: Some(&ArtifactsSection::EMPTY),
                registry_base: None,
                r2_public_base: None,
                r2_public_key: None,
            });
            return Some(VersionMetadata {
                org: org.to_string(),
                project: crate::names::levels(name).0,
                name: crate::names::levels(name).1,
                version: version.to_string(),
                sha256: sha256.to_string(),
                size: asset.size,
                format,
                vcs_tag: tag.to_string(),
                vcs_commit: None,
                download_url: asset.browser_download_url.clone(),
                published_at: release
                    .published_at
                    .clone()
                    .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string()),
                yanked: false,
                mirrors: locators
                    .iter()
                    .map(zed_interfaces::mirror::MirrorDescriptorV1::from_locator)
                    .collect(),
                signatures: Vec::new(),
                registry_received_at: None,
                owner_id: None,
            });
        }
    }
    None
}

#[derive(Debug, Clone, Deserialize)]
struct GithubTag {
    name: String,
}

#[derive(Debug, Deserialize)]
struct GithubCommit {
    sha: String,
}

#[derive(Debug, Clone, Default)]
struct GitSmartRefs {
    default_branch: Option<String>,
    tag_commits: HashMap<String, String>,
}

fn github_api_status_is_degradable(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::FORBIDDEN
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

fn github_identity_key(identity: &GithubIdentity) -> String {
    format!(
        "{}/{}",
        identity.owner.to_ascii_lowercase(),
        identity.repo.to_ascii_lowercase()
    )
}

fn parse_git_smart_refs(bytes: &[u8]) -> Result<GitSmartRefs> {
    let mut refs = GitSmartRefs::default();
    let mut offset = 0usize;
    let mut tag_refs: HashMap<String, (String, bool)> = HashMap::new();

    while offset < bytes.len() {
        if bytes.len().saturating_sub(offset) < 4 {
            bail!("truncated Git smart-HTTP pkt-line header");
        }
        let header = std::str::from_utf8(&bytes[offset..offset + 4])
            .context("non-UTF8 Git smart-HTTP pkt-line length")?;
        let length = usize::from_str_radix(header, 16)
            .with_context(|| format!("invalid Git smart-HTTP pkt-line length `{header}`"))?;
        offset += 4;
        if length == 0 || length == 1 || length == 2 {
            continue;
        }
        if length < 4 {
            bail!("invalid Git smart-HTTP pkt-line length {length}");
        }
        let payload_len = length - 4;
        if bytes.len().saturating_sub(offset) < payload_len {
            bail!("truncated Git smart-HTTP pkt-line payload");
        }
        let payload = &bytes[offset..offset + payload_len];
        offset += payload_len;
        let line = std::str::from_utf8(payload)
            .context("non-UTF8 Git smart-HTTP advertisement")?
            .trim_end_matches(['\r', '\n']);
        if line.is_empty() || line.starts_with("# service=") {
            continue;
        }

        let (ref_line, capabilities) = line.split_once('\0').unwrap_or((line, ""));
        for capability in capabilities.split_whitespace() {
            if let Some(branch) = capability.strip_prefix("symref=HEAD:refs/heads/")
                && !branch.is_empty()
            {
                refs.default_branch = Some(branch.to_string());
            }
        }

        let Some((sha, reference)) = ref_line.split_once(' ') else {
            continue;
        };
        let Some(sha) = commit_sha(sha) else {
            continue;
        };
        let Some(raw_tag) = reference.strip_prefix("refs/tags/") else {
            continue;
        };
        let (tag, peeled) = match raw_tag.strip_suffix("^{}") {
            Some(tag) => (tag, true),
            None => (raw_tag, false),
        };
        if tag.is_empty() {
            continue;
        }
        match tag_refs.get(tag) {
            Some((_, true)) if !peeled => {}
            _ => {
                tag_refs.insert(tag.to_string(), (sha, peeled));
            }
        }
    }

    refs.tag_commits = tag_refs
        .into_iter()
        .map(|(tag, (sha, _))| (tag, sha))
        .collect();
    if refs.default_branch.is_none() && refs.tag_commits.is_empty() {
        bail!("Git smart-HTTP advertisement contained no usable HEAD or tags");
    }
    Ok(refs)
}

/// A full lowercase 40-hex Git commit id, or nothing. Abbreviated or oddly
/// cased ids would never compare equal to a lock's recorded commit anyway.
fn commit_sha(value: &str) -> Option<String> {
    (value.len() == 40
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| value.to_owned())
}

/// Ceiling on files taken from one GitHub tag archive (inode-exhaustion guard,
/// matching the store's extraction bound).
const MAX_TAG_ARCHIVE_FILES: usize = 200_000;

/// Rebuild, from a GitHub tag archive, the artifact `zed publish` would have
/// produced for that tag.
///
/// `git archive` output has a `<repo>-<tag>/` root, a `pax_global_header`
/// entry, and gzip bytes GitHub does not promise to keep stable; the store
/// accepts none of that, and a raw polyglot manifest still declares targets
/// the published artifact does not. The tree is extracted and packed with the
/// same [`crate::pack::pack_all`] publish uses, keeping the root package.
/// Packing is deterministic, so the digest names the tree rather than
/// GitHub's compressor, and it equals the published digest for a tag packed
/// by this packer — a pinned lockfile can be satisfied from github.com alone.
fn repack_tag_archive(
    raw: &Path,
    identity: Option<&GithubIdentity>,
    org: &str,
    name: &str,
    version: &str,
    dest: &Path,
) -> Result<()> {
    let staging = tempfile::tempdir().context("tag archive staging directory")?;
    let tree = staging.path().join("tree");
    extract_tag_archive(raw, &tree)?;
    let manifest = crate::config::read_publish_manifest(&tree)
        .context("GitHub tag archive has no valid package manifest")?;
    let declared = &manifest.package;
    let claimed = declared.is(org, name)
        || declared.org == org
            && identity.is_some_and(|id| indexed_claim(&manifest, org, name, id));
    if !claimed || declared.version != version {
        bail!(
            "GitHub tag archive declares {}@{}, expected {package}@{version}",
            declared.key(),
            declared.version,
            package = crate::names::join(org, name)
        );
    }
    // The same manifest hardening `zed pack` / `zed publish` apply before
    // packing; without it the derived `.zpkg.toml` — and so the digest —
    // differs from the published artifact. Their preflights guard a local
    // checkout's untracked inputs, which a tag archive cannot contain.
    let manifest =
        crate::pack_inputs::harden_manifest(crate::pack_guard::harden_manifest(manifest));
    let out = staging.path().join("out");
    // Pack only the target that provides the requested package. Packing every
    // declared target would fail on a sibling rooted at generated output that
    // a source tag cannot contain, making this package unresolvable for a
    // reason that has nothing to do with it.
    let root = if manifest.is_polyglot() {
        let mut selected = None;
        for (target, target_package) in manifest.target_package_names() {
            let is_root = manifest
                .targets
                .get(&target)
                .is_some_and(|section| section.dir == ".");
            let provided = if is_root {
                manifest.package.name.clone()
            } else {
                target_package
            };
            let provided =
                zed_interfaces::package_wire_name(manifest.package.project.as_deref(), &provided);
            if provided == name {
                selected = Some(target);
                break;
            }
        }
        let target = selected.with_context(|| {
            format!(
                "GitHub tag archive for {package}@{version} publishes no such package",
                package = crate::names::join(org, name)
            )
        })?;
        crate::pack::pack_target(&tree, &manifest, &target, Some(&out))
            .context("repack GitHub tag archive")?
    } else {
        crate::pack::pack_all(&tree, &manifest, Some(&out))
            .context("repack GitHub tag archive")?
            .into_iter()
            .find(|package| package.manifest.package.wire_name() == name)
            .with_context(|| {
                format!(
                    "GitHub tag archive for {package}@{version} publishes no root package",
                    package = crate::names::join(org, name)
                )
            })?
    };
    // Callers hand over a store cache path whose directory may not exist yet
    // (a frozen fetch uses a fresh isolated store); `download_url` creates it
    // for the other locators, so this one must too.
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).context("create repacked artifact directory")?;
    }
    fs::copy(&root.packed.path, dest).context("stage repacked GitHub tag archive")?;
    Ok(())
}

/// Extract a GitHub tag archive's tree, without its `<repo>-<tag>/` root, into
/// `tree`. Links, specials, and escaping paths fail closed and sizes are
/// capped, exactly as in the store's extractor: the bytes come from the network.
fn extract_tag_archive(raw: &Path, tree: &Path) -> Result<()> {
    let budget = max_artifact_bytes();
    let mut total: u64 = 0;
    let mut files = 0usize;
    let file = fs::File::open(raw).context("open GitHub tag archive")?;
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    for entry in archive.entries().context("read GitHub tag archive")? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let kind = entry.header().entry_type();
        if matches!(
            kind,
            tar::EntryType::Directory | tar::EntryType::XGlobalHeader | tar::EntryType::XHeader
        ) {
            continue;
        }
        // `zed pack` walks the working tree and takes regular files only, so a
        // published artifact never contains links or specials. Skipping them
        // here keeps a repacked tag byte-identical to what publishing that tag
        // produces; failing instead would make any repository that merely
        // carries a symlink unresolvable from github.com.
        if kind != tar::EntryType::Regular {
            continue;
        }
        let mut components = path.components();
        if !matches!(components.next(), Some(Component::Normal(_))) {
            bail!(
                "GitHub tag archive entry `{}` has no root directory",
                path.display()
            );
        }
        let rel = components.as_path();
        if rel.as_os_str().is_empty()
            || !rel.components().all(|c| matches!(c, Component::Normal(_)))
        {
            bail!(
                "GitHub tag archive entry `{}` escapes the archive root",
                path.display()
            );
        }
        files += 1;
        if files > MAX_TAG_ARCHIVE_FILES {
            bail!("GitHub tag archive has more than {MAX_TAG_ARCHIVE_FILES} files; refusing");
        }
        let size = entry.header().size()?;
        total = total.saturating_add(size);
        if total > budget {
            bail!("GitHub tag archive expands past the {budget}-byte cap; refusing");
        }
        let target = tree.join(rel);
        if target.exists() {
            bail!("GitHub tag archive repeats entry `{}`", path.display());
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::File::create(&target)?;
        let copied = std::io::copy(&mut (&mut entry).take(size), &mut out)?;
        if copied != size {
            bail!("GitHub tag archive entry `{}` is truncated", path.display());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if entry.header().mode()? & 0o111 != 0 {
                0o755
            } else {
                0o644
            };
            fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
        }
    }
    if files == 0 {
        bail!("GitHub tag archive contains no files");
    }
    Ok(())
}

/// Mirrors recorded on fallback-derived version metadata. An R2 locator is a
/// complete object URL, but an object-store mirror is a *base* that
/// `artifact_urls` appends keys to, so every R2 locator collapses to the one
/// public base. Registry locators are dropped: the registry already heads the
/// mirror chain.
fn fallback_mirrors(locators: &[ArtifactLocator], r2_base: &str) -> Vec<MirrorDescriptorV1> {
    let mut mirrors: Vec<MirrorDescriptorV1> = Vec::new();
    for locator in locators {
        let mirror = match locator.kind {
            ArtifactSourceKind::Registry => continue,
            ArtifactSourceKind::R2 => {
                MirrorDescriptorV1::object_store(r2_base.trim_end_matches('/'))
            }
            ArtifactSourceKind::GithubRelease
            | ArtifactSourceKind::GithubPackages
            | ArtifactSourceKind::GithubArchive => MirrorDescriptorV1::from_locator(locator),
        };
        if !mirrors
            .iter()
            .any(|seen| seen.kind == mirror.kind && seen.url == mirror.url)
        {
            mirrors.push(mirror);
        }
    }
    mirrors
}

/// An organization's declaration of where its packages are published.
#[derive(Debug, Deserialize)]
struct OrgPackageIndex {
    #[serde(default)]
    schema: String,
    #[serde(default)]
    packages: std::collections::BTreeMap<String, OrgPackageEntry>,
}

#[derive(Debug, Deserialize)]
struct OrgPackageEntry {
    #[serde(default)]
    repository: String,
}

/// Where an organization declares its package index.
fn org_package_index_url(org: &str) -> String {
    let repo = env_nonempty("ZED_PKG_ORG_PACKAGE_INDEX_REPO")
        .unwrap_or_else(|| ORG_PACKAGE_INDEX_REPO.to_string());
    format!("https://raw.githubusercontent.com/{org}/{repo}/HEAD/{ORG_PACKAGE_INDEX_FILE}")
}

/// The repository an index names for one package, rejecting anything that is
/// not a GitHub repository this organization could legitimately point at.
fn index_repository_for(index: &OrgPackageIndex, org: &str, name: &str) -> Result<GithubIdentity> {
    if index.schema != ORG_PACKAGE_INDEX_SCHEMA {
        bail!(
            "org package index for {org} declares schema `{}`, expected `{ORG_PACKAGE_INDEX_SCHEMA}`",
            index.schema
        );
    }
    let entry = index
        .packages
        .get(name)
        .with_context(|| format!("org package index for {org} does not declare `{name}`"))?;
    let identity = parse_github_identity(&entry.repository).with_context(|| {
        format!(
            "org package index entry for {package} is not a GitHub repository URL",
            package = crate::names::join(org, name)
        )
    })?;
    Ok(identity)
}

fn versions_from_tags(tags: &[GithubTag]) -> Vec<String> {
    let mut versions: Vec<String> = tags
        .iter()
        .filter_map(|tag| version_from_git_tag(&tag.name))
        .collect();
    zed_interfaces::version::sort_desc(&mut versions);
    versions
}

fn download_url(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    declared_size: u64,
    token: Option<&str>,
) -> Result<()> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("bad fallback url {url}"))?;
    if parsed.scheme() != "https"
        && parsed.scheme() != "http"
        && !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost"))
    {
        bail!("refusing fallback download over {}", parsed.scheme());
    }
    if parsed.scheme() == "http" {
        let loopback = matches!(parsed.host_str(), Some("localhost"))
            || parsed
                .host_str()
                .and_then(|host| host.parse::<std::net::IpAddr>().ok())
                .is_some_and(|ip| ip.is_loopback());
        if !loopback {
            bail!("refusing plaintext fallback download from {url}");
        }
    }
    // The token is only ever sent to api.github.com (REST tarball for private
    // repositories); reqwest drops Authorization on the cross-host redirect to
    // codeload, so it never reaches R2, GHCR, or an arbitrary mirror.
    let mut request = client.get(parsed.clone());
    if let Some(token) = token
        && matches!(parsed.host_str(), Some("api.github.com"))
    {
        request = request.bearer_auth(token);
    }
    let response = request.send().with_context(|| format!("GET {url}"))?;
    if !response.status().is_success() {
        bail!("{url} returned {}", response.status());
    }
    fs::create_dir_all(dest.parent().context("dest has parent")?)?;
    let cap = max_artifact_bytes();
    let limit = if declared_size > 0 {
        declared_size.saturating_add(1024 * 1024).min(cap)
    } else {
        cap
    };
    let mut file = fs::File::create(dest)?;
    let mut limited = response.take(limit.saturating_add(1));
    let copied = std::io::copy(&mut limited, &mut file)?;
    if copied > limit {
        let _ = fs::remove_file(dest);
        bail!("fallback artifact exceeded {limit} bytes from {url}");
    }
    if copied == 0 {
        let _ = fs::remove_file(dest);
        bail!("fallback artifact from {url} was empty");
    }
    Ok(())
}

/// REST tarball for a tag: the only GitHub archive URL that accepts a token.
fn github_api_tarball_url(identity: &GithubIdentity, tag: &str) -> String {
    format!(
        "https://api.github.com/repos/{}/{}/tarball/{tag}",
        identity.owner, identity.repo
    )
}

/// Where the copy of a published file can be. The first tag is the first three
/// digits of the hash. A GitHub release takes at most 1000 files, so a file
/// that did not fit there has a release of its own.
fn package_copy_urls(base: &str, sha256: &str, format: ArtifactFormat) -> [String; 2] {
    let shard: String = sha256.chars().take(3).collect();
    let extension = format.extension();
    [format!("files-{shard}"), format!("file-{sha256}")]
        .map(|tag| format!("{base}/{tag}/{sha256}.{extension}"))
}

/// The base address of the copies for this registry, if it has any.
fn copies_base(registry_url: &str, chosen: Option<String>) -> Option<String> {
    let base = match chosen {
        Some(base) => base.trim().trim_end_matches('/').to_owned(),
        None if is_zpkg_registry(registry_url) => PACKAGE_COPIES_BASE.to_owned(),
        None => return None,
    };
    (!base.is_empty()).then_some(base)
}

fn is_zpkg_registry(registry_url: &str) -> bool {
    reqwest::Url::parse(registry_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| host == "zpkg.net" || host.ends_with(".zpkg.net"))
}

/// Remove the file and fail unless it has this hash.
fn check_hash(path: &Path, expected: &str) -> Result<()> {
    let (sha256, _) = sha256_and_size(path)?;
    if sha256 != expected {
        let _ = fs::remove_file(path);
        bail!("sha256 is {sha256}, expected {expected}");
    }
    Ok(())
}

fn sha256_and_size(path: &Path) -> Result<(String, u64)> {
    use sha2::{Digest, Sha256};
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        size += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), size))
}

fn cache_key(org: &str, name: &str, version: &str) -> String {
    format!(
        "{package}@{version}",
        package = crate::names::join(org, name)
    )
}

fn package_key(org: &str, name: &str) -> String {
    crate::names::join(org, name)
}

fn github_repository_search_query(org: &str, name: &str) -> String {
    format!("org:{org} {name} in:name fork:false")
}

fn same_github_identity(left: &GithubIdentity, right: &GithubIdentity) -> bool {
    left.owner.eq_ignore_ascii_case(&right.owner) && left.repo.eq_ignore_ascii_case(&right.repo)
}

fn github_search_result_is_complete(search: &GithubRepositorySearch) -> bool {
    search.total_count <= MAX_GITHUB_REPO_CANDIDATES && search.items.len() == search.total_count
}

fn manifest_github_identity_for_package(
    manifest: &Manifest,
    org: &str,
    name: &str,
) -> Option<GithubIdentity> {
    if !manifest.package.is(org, name) {
        return None;
    }
    parse_github_identity(&manifest.package.repository.url)
}

// Only an organization index may introduce a target alias. Repository
// guesses and global search still require the canonical root package.
fn indexed_claim(manifest: &Manifest, org: &str, name: &str, identity: &GithubIdentity) -> bool {
    let own_name = manifest.package.wire_name();
    if own_name == name {
        return manifest_self_claims_github_identity(manifest, org, name, identity);
    }
    if !manifest_self_claims_github_identity(manifest, org, &own_name, identity) {
        return false;
    }
    // A target shares the project of its manifest.
    let name = match manifest.package.project.as_deref() {
        Some(project) => match name.split_once('.') {
            Some((claimed, target)) if claimed == project => target,
            _ => return false,
        },
        None => name,
    };
    let mut matches = manifest
        .target_package_names()
        .into_iter()
        .filter(|(_, package)| package == name);
    let Some((target, _)) = matches.next() else {
        return false;
    };
    matches.next().is_none()
        && manifest
            .targets
            .get(&target)
            .is_some_and(|section| section.dir != "." && section.name.as_deref() == Some(name))
}

fn manifest_self_claims_github_identity(
    manifest: &Manifest,
    org: &str,
    name: &str,
    candidate: &GithubIdentity,
) -> bool {
    manifest_github_identity_for_package(manifest, org, name)
        .is_some_and(|declared| same_github_identity(candidate, &declared))
}

pub fn is_loopback_registry(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    match parsed.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn env_bool(key: &str, default: bool) -> bool {
    match std::env::var(key) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

/// True when the names can be used in a GitHub guess.
pub fn github_guess_is_safe(org: &str, name: &str) -> bool {
    crate::names::is_pair(org, name)
}

/// Where a package probably lives: `github.com/org/name`, or
/// `github.com/org/project` for one with three levels. Only a guess, so the
/// repository's own manifest or the locked hash must confirm it.
fn guessed_github_identity(org: &str, name: &str) -> GithubIdentity {
    let (project, name) = crate::names::levels(name);
    GithubIdentity::guessed_from_package(org, project.as_deref().unwrap_or(&name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use zed_interfaces::source::{r2_object_keys, resolve_r2_public_base};

    fn pkt(payload: &str) -> String {
        format!("{:04x}{payload}", payload.len() + 4)
    }

    #[test]
    fn smart_http_refs_recover_default_branch_and_peeled_tags() {
        let commit = "a".repeat(40);
        let tag_object = "b".repeat(40);
        let peeled = "c".repeat(40);
        let first =
            format!("{commit} HEAD\0multi_ack symref=HEAD:refs/heads/trunk agent=git/github\n");
        let lightweight = format!("{commit} refs/tags/v1.0.0\n");
        let annotated = format!("{tag_object} refs/tags/v2.0.0\n");
        let annotated_peeled = format!("{peeled} refs/tags/v2.0.0^{{}}\n");
        let advertisement = format!(
            "{}0000{}{}{}{}0000",
            pkt("# service=git-upload-pack\n"),
            pkt(&first),
            pkt(&lightweight),
            pkt(&annotated),
            pkt(&annotated_peeled)
        );
        let refs = parse_git_smart_refs(advertisement.as_bytes()).unwrap();
        assert_eq!(refs.default_branch.as_deref(), Some("trunk"));
        assert_eq!(refs.tag_commits.get("v1.0.0"), Some(&commit));
        assert_eq!(refs.tag_commits.get("v2.0.0"), Some(&peeled));
    }

    #[test]
    fn github_rest_quota_and_server_failures_are_degradable() {
        assert!(github_api_status_is_degradable(
            reqwest::StatusCode::FORBIDDEN
        ));
        assert!(github_api_status_is_degradable(
            reqwest::StatusCode::TOO_MANY_REQUESTS
        ));
        assert!(github_api_status_is_degradable(
            reqwest::StatusCode::BAD_GATEWAY
        ));
        assert!(!github_api_status_is_degradable(
            reqwest::StatusCode::NOT_FOUND
        ));
        assert!(!github_api_status_is_degradable(
            reqwest::StatusCode::UNAUTHORIZED
        ));
    }

    /// Answers every request from `routes`, in the order given; `None` ends
    /// the match list and stands for any path.
    fn serve(routes: Vec<(Option<String>, u16, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                use std::io::Write as _;
                let mut stream = stream.unwrap();
                let mut request = [0_u8; 8192];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = request.split(' ').nth(1).unwrap_or_default();
                let (_, status, body) = routes
                    .iter()
                    .find(|(route, _, _)| route.as_deref().is_none_or(|route| route == path))
                    .unwrap();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(body);
            }
        });
        base
    }

    /// The identity is seeded, so no test here talks to GitHub.
    fn fallback(registry: &str, r2: Option<String>) -> FallbackRegistry {
        let registry = FallbackRegistry {
            inner: HttpRegistry::new(registry.to_owned()).unwrap(),
            config: SourceFallbackConfig {
                enabled: true,
                allow_unverified: false,
                r2_public_base: r2,
                r2_public_key: None,
                github_token: None,
                allow_loopback: true,
            },
            client: reqwest::blocking::Client::new(),
            copies_base: None,
            cache: Mutex::new(HashMap::new()),
            github_identities: Mutex::new(HashMap::new()),
            github_repositories: Mutex::new(HashMap::new()),
            github_tag_cache: Mutex::new(HashMap::new()),
            github_smart_ref_cache: Mutex::new(HashMap::new()),
            github_api_degraded: AtomicBool::new(false),
        };
        registry.remember_github_identity(
            "acme",
            "tool",
            &parse_github_identity("https://github.com/acme/tool").unwrap(),
        );
        registry
    }

    fn locked(sha256: &str) -> LockedPackage {
        LockedPackage {
            org: "acme".into(),
            project: None,
            name: "tool".into(),
            version: "1.0.0".into(),
            sha256: sha256.into(),
            size: 5,
            format: ArtifactFormat::TarGz,
            vcs_tag: "v1.0.0".into(),
            vcs_commit: None,
            source: "https://registry.example.test".into(),
            mirrors: Vec::new(),
            signed_by: None,
            signing_key: None,
            owner_id: None,
            unverified: false,
        }
    }

    #[test]
    fn the_unverified_mark_stays_until_a_registry_answers() {
        let mut entry = locked(&"c".repeat(64));
        let from_lock = crate::mirrored_registry::metadata_from_lock(&entry);
        assert!(!is_unverified(&from_lock, Some(&entry)));
        entry.unverified = true;
        assert!(is_unverified(&from_lock, Some(&entry)));

        let mut answered = from_lock.clone();
        answered.download_url = "https://registry.example.test/artifact".into();
        assert!(!is_unverified(&answered, Some(&entry)));

        answered.sha256 = "d".repeat(64);
        note_unverified(&answered.sha256);
        assert!(is_unverified(&answered, None));
    }

    #[test]
    fn a_registry_that_says_no_is_not_overruled() {
        for status in [401, 403, 404, 410, 451, 500] {
            let registry = fallback(&serve(vec![(None, status, Vec::new())]), None);
            let locked = locked(&"a".repeat(64));
            let metadata = crate::mirrored_registry::metadata_from_lock(&locked);
            let dest = tempfile::NamedTempFile::new().unwrap();
            for error in [
                registry.get_package("acme", "tool").unwrap_err(),
                registry.get_version("acme", "tool", "1.0.0").unwrap_err(),
                registry.get_locked_version(&locked).unwrap_err(),
                registry.download(&metadata, dest.path()).unwrap_err(),
            ] {
                assert!(!is_outage(&error), "{status}: {error:#}");
                assert_eq!(
                    crate::registry::is_final_answer(&error),
                    status < 500,
                    "{status}: {error:#}"
                );
                assert!(!format!("{error:#}").contains("GitHub"), "{error:#}");
            }
        }
    }

    #[test]
    fn an_outage_serves_the_lock_and_never_picks_a_version() {
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        let mut registries = vec![closed];
        registries.extend([502, 503, 504].map(|status| serve(vec![(None, status, Vec::new())])));
        for base in registries {
            let registry = fallback(&base, None);
            for error in [
                registry.get_package("acme", "tool").unwrap_err(),
                registry.get_version("acme", "tool", "1.0.0").unwrap_err(),
            ] {
                assert!(is_outage(&error), "{error:#}");
                assert!(format!("{error:#}").contains("--allow-unverified-github"));
            }
            let locked = locked(&"a".repeat(64));
            let metadata = registry.get_locked_version(&locked).unwrap();
            assert_eq!(metadata.sha256, locked.sha256);
            assert_eq!(metadata.size, locked.size);
        }
    }

    #[test]
    fn a_backup_copy_with_the_wrong_hash_is_passed_over() {
        let good = b"right".to_vec();
        let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&good));
        let r2 = serve(vec![
            (
                Some("/packages/acme/tool/1.0.0/tool-1.0.0.tar.gz".into()),
                200,
                good.clone(),
            ),
            (None, 200, b"wrong".to_vec()),
        ]);
        let registry = fallback(&serve(vec![(None, 503, Vec::new())]), Some(r2));
        let metadata = registry.get_locked_version(&locked(&sha256)).unwrap();
        let dest = tempfile::NamedTempFile::new().unwrap();
        registry.download(&metadata, dest.path()).unwrap();
        assert_eq!(fs::read(dest.path()).unwrap(), good);
    }

    #[test]
    fn a_locked_package_installs_from_the_github_copies_alone() {
        let good = b"right".to_vec();
        let sha256 = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&good));
        let copy = format!("/files-{}/{sha256}.tar.gz", &sha256[..3]);
        let own_copy = format!("/file-{sha256}/{sha256}.tar.gz");
        // The zpkg org name says nothing about a GitHub account here, so only
        // the hash can lead to the file.
        let mut entry = locked(&sha256);
        entry.org = "some_org".into();
        entry.project = Some("net".into());

        for (place, served, installs) in [
            (&copy, good.clone(), true),
            (&own_copy, good.clone(), true),
            (&copy, b"wrong".to_vec(), false),
        ] {
            let mut registry = fallback(&serve(vec![(None, 503, Vec::new())]), None);
            registry.copies_base = Some(serve(vec![
                (Some(place.clone()), 200, served),
                (None, 404, Vec::new()),
            ]));
            let metadata = registry.get_locked_version(&entry).unwrap();
            let dest = tempfile::NamedTempFile::new().unwrap();
            assert_eq!(registry.download(&metadata, dest.path()).is_ok(), installs);
            if installs {
                assert_eq!(fs::read(dest.path()).unwrap(), good);
            }
        }
    }

    #[test]
    fn only_zpkg_uses_the_github_copies_unless_told_otherwise() {
        let default = Some(PACKAGE_COPIES_BASE.to_owned());
        for (registry, expected) in [
            ("https://zpkg.net", &default),
            ("https://registry.zpkg.net/", &default),
            ("https://packages.acme.example", &None),
            ("https://notzpkg.net", &None),
            ("https://zpkg.net.evil.example", &None),
            ("not an address", &None),
        ] {
            assert_eq!(&copies_base(registry, None), expected, "{registry}");
        }
        let mine = Some("https://files.acme.example/".to_owned());
        assert_eq!(
            copies_base("https://packages.acme.example", mine).as_deref(),
            Some("https://files.acme.example")
        );
        assert_eq!(copies_base("https://zpkg.net", Some(String::new())), None);
    }

    #[test]
    fn loopback_registries_are_hermetic() {
        assert!(is_loopback_registry("http://127.0.0.1:18080"));
        assert!(is_loopback_registry("http://localhost:8080"));
        assert!(!is_loopback_registry("https://registry.zpkg.net"));
    }

    #[test]
    fn tag_names_become_published_versions() {
        let tags = vec![
            GithubTag {
                name: "v1.2.0".into(),
            },
            GithubTag {
                name: "v1.0.0".into(),
            },
            GithubTag {
                name: "0.9.0".into(),
            },
        ];
        assert_eq!(
            versions_from_tags(&tags),
            vec![
                "1.2.0".to_string(),
                "1.0.0".to_string(),
                "0.9.0".to_string()
            ]
        );
    }

    #[test]
    fn release_asset_digest_recovers_version_metadata_without_a_sidecar() {
        let identity = GithubIdentity {
            owner: "acme".into(),
            repo: "http-kit".into(),
        };
        let sha256 = "cd".repeat(32);
        let release = GithubRelease {
            published_at: Some("2026-09-01T00:00:00Z".into()),
            assets: vec![GithubReleaseAsset {
                name: "zpkg-acme-http-kit-1.2.0.tar.gz".into(),
                browser_download_url:
                    "https://github.com/acme/http-kit/releases/download/v1.2.0/zpkg-acme-http-kit-1.2.0.tar.gz"
                        .into(),
                size: 42,
                digest: Some(format!("sha256:{sha256}")),
            }],
        };
        let metadata =
            release_asset_metadata(&release, &identity, "acme", "http-kit", "1.2.0", "v1.2.0")
                .unwrap();
        assert_eq!(metadata.sha256, sha256);
        assert_eq!(metadata.size, 42);
        assert_eq!(metadata.format, ArtifactFormat::TarGz);
        assert_eq!(
            metadata.download_url,
            "https://github.com/acme/http-kit/releases/download/v1.2.0/zpkg-acme-http-kit-1.2.0.tar.gz"
        );
        assert_eq!(metadata.published_at, "2026-09-01T00:00:00Z");
    }

    #[test]
    fn private_archives_use_the_authenticated_rest_tarball() {
        let identity = GithubIdentity {
            owner: "acme".into(),
            repo: "http-kit".into(),
        };
        assert_eq!(
            github_api_tarball_url(&identity, "v1.2.0"),
            "https://api.github.com/repos/acme/http-kit/tarball/v1.2.0"
        );
    }

    #[test]
    fn indexed_target_requires_exact_explicit_unique_claim() {
        let mut manifest = Manifest::parse(
            r#"
[package]
org = "acme"
name = "sdk"
version = "0.1.0"
[package.repository]
vcs = "git"
url = "https://github.com/acme/sdk"
[targets.rust]
dir = "sdk/rust"
name = "sdk-rust"
adapter = "rust"
"#,
        )
        .unwrap();
        let id = GithubIdentity::guessed_from_package("acme", "sdk");
        assert!(indexed_claim(&manifest, "acme", "sdk-rust", &id));
        assert!(!manifest_self_claims_github_identity(
            &manifest, "acme", "sdk-rust", &id
        ));
        assert!(!indexed_claim(&manifest, "other", "sdk-rust", &id));
        assert!(!indexed_claim(
            &manifest,
            "acme",
            "sdk-rust",
            &GithubIdentity::guessed_from_package("acme", "other")
        ));
        let duplicate = manifest.targets["rust"].clone();
        manifest.targets.insert("second".into(), duplicate);
        assert!(!indexed_claim(&manifest, "acme", "sdk-rust", &id));
        manifest.targets.remove("second");
        manifest.targets.get_mut("rust").unwrap().name = None;
        assert!(!indexed_claim(&manifest, "acme", "sdk-rust", &id));
    }

    #[test]
    fn manifest_identity_preserves_repository_suffixes() {
        let manifest = Manifest::parse(
            r#"
[package]
org = "ores-otel"
name = "ores-otel-sidecar"
version = "0.1.0"

[package.repository]
vcs = "git"
url = "https://github.com/ores-otel/ores-otel-sidecar.rs"
"#,
        )
        .unwrap();
        let identity =
            manifest_github_identity_for_package(&manifest, "ores-otel", "ores-otel-sidecar")
                .unwrap();
        assert_eq!(identity.owner, "ores-otel");
        assert_eq!(identity.repo, "ores-otel-sidecar.rs");
        assert!(manifest_self_claims_github_identity(
            &manifest,
            "ores-otel",
            "ores-otel-sidecar",
            &identity,
        ));
        let guessed = GithubIdentity::guessed_from_package("ores-otel", "ores-otel-sidecar");
        assert!(
            !manifest_self_claims_github_identity(
                &manifest,
                "ores-otel",
                "ores-otel-sidecar",
                &guessed,
            ),
            "a conventional org/name repo must not inherit a package claim whose manifest points at a different canonical repository"
        );
        assert!(
            manifest_github_identity_for_package(&manifest, "ores-otel", "different-package")
                .is_none()
        );
    }

    #[test]
    fn repository_search_query_is_org_scoped_and_name_only() {
        assert_eq!(
            github_repository_search_query("ores-otel", "ores-otel-sidecar"),
            "org:ores-otel ores-otel-sidecar in:name fork:false"
        );
        assert!(github_guess_is_safe("ores-otel", "ores-otel-sidecar"));
        assert!(!github_guess_is_safe("ores-otel", "sidecar in:description"));
    }

    #[test]
    fn repository_search_admission_requires_complete_bounded_results() {
        let repo = |suffix: usize| GithubRepo {
            default_branch: "main".into(),
            html_url: format!("https://github.com/acme/http-kit-{suffix}"),
        };
        let complete = GithubRepositorySearch {
            total_count: MAX_GITHUB_REPO_CANDIDATES,
            items: (0..MAX_GITHUB_REPO_CANDIDATES).map(repo).collect(),
        };
        assert!(github_search_result_is_complete(&complete));

        let truncated = GithubRepositorySearch {
            total_count: MAX_GITHUB_REPO_CANDIDATES + 1,
            items: (0..MAX_GITHUB_REPO_CANDIDATES).map(repo).collect(),
        };
        assert!(!github_search_result_is_complete(&truncated));

        let incomplete = GithubRepositorySearch {
            total_count: 2,
            items: vec![repo(0)],
        };
        assert!(!github_search_result_is_complete(&incomplete));
    }

    #[test]
    fn github_repo_decode_requires_reported_default_branch() {
        let missing = serde_json::from_str::<GithubRepo>(
            r#"{"html_url":"https://github.com/acme/http-kit"}"#,
        );
        assert!(missing.is_err());

        let present = serde_json::from_str::<GithubRepo>(
            r#"{"default_branch":"trunk","html_url":"https://github.com/acme/http-kit"}"#,
        )
        .unwrap();
        assert_eq!(present.default_branch, "trunk");
    }

    #[test]
    fn r2_public_key_env_is_the_guessable_origin() {
        assert_eq!(
            resolve_r2_public_base(None, None, Some("pub-zed")),
            "https://pub-zed.r2.dev"
        );
        let query = ArtifactQuery {
            org: "zed-pkg",
            name: "zed-cli",
            version: "0.1.0",
            vcs_tag: "v0.1.0",
            sha256: None,
            format: ArtifactFormat::TarGz,
            repo_url: Some("https://github.com/zed-pkg/zed-cli"),
            artifacts: None,
            registry_base: None,
            r2_public_base: None,
            r2_public_key: None,
        };
        assert!(
            r2_object_keys(&query)
                .iter()
                .any(|key| key == "github/zed-pkg/zed-cli/v0.1.0/zed-cli-0.1.0.tar.gz")
        );
    }

    #[test]
    fn pinned_downloads_try_the_tag_archive_last() {
        let sha256 = "ab".repeat(32);
        let query = ArtifactQuery {
            org: "ores-wasm-loaders",
            name: "owls-interfaces",
            version: "0.1.1",
            vcs_tag: "v0.1.1",
            sha256: Some(&sha256),
            format: ArtifactFormat::TarGz,
            repo_url: Some("https://github.com/ores-wasm-loaders/owls-interfaces"),
            artifacts: Some(&ArtifactsSection::EMPTY),
            registry_base: None,
            r2_public_base: Some("https://cdn.zpkg.net"),
            r2_public_key: None,
        };
        let locators = artifact_locators(&query);
        let archive = locators
            .iter()
            .position(|locator| locator.kind == ArtifactSourceKind::GithubArchive)
            .expect("a pinned query still yields the GitHub tag archive");
        assert_eq!(archive, locators.len() - 1);
    }

    const FIXTURE_MANIFEST: &[u8] = br#"[package]
org = "ores-wasm-loaders"
name = "owls-interfaces"
version = "0.1.1"
description = "Release manifests and host contracts for shared WASM loaders"
license = "MIT"

[package.repository]
vcs = "git"
url = "https://github.com/ores-wasm-loaders/owls-interfaces"

[targets.repository]
dir = "."
"#;

    /// A `git archive`-shaped tarball of a polyglot repository: pax global
    /// header, `<root>/` directory, a nested file, and an executable, all
    /// with non-zero mtimes.
    fn git_archive_fixture(root: &str, mtime: u64, level: u32) -> tempfile::NamedTempFile {
        let fixture = tempfile::NamedTempFile::new().unwrap();
        let encoder = GzEncoder::new(
            fs::File::create(fixture.path()).unwrap(),
            Compression::new(level),
        );
        let mut builder = tar::Builder::new(encoder);
        let comment = b"52 comment=291406191b55606e34b7980b42112e9c77ab690b\n";
        let mut pax = tar::Header::new_ustar();
        pax.set_entry_type(tar::EntryType::XGlobalHeader);
        pax.set_size(comment.len() as u64);
        builder
            .append_data(&mut pax, "pax_global_header", comment.as_slice())
            .unwrap();
        let mut dir = tar::Header::new_ustar();
        dir.set_entry_type(tar::EntryType::Directory);
        dir.set_size(0);
        dir.set_mode(0o775);
        dir.set_mtime(mtime);
        builder
            .append_data(&mut dir, format!("{root}/"), std::io::empty())
            .unwrap();
        for (path, mode, body) in [
            ("rust/src/lib.rs", 0o664, b"pub fn owls() {}\n".as_slice()),
            (".zpkg.toml", 0o664, FIXTURE_MANIFEST),
            ("scripts/run.sh", 0o775, b"#!/bin/sh\n".as_slice()),
        ] {
            let mut header = tar::Header::new_ustar();
            header.set_size(body.len() as u64);
            header.set_mode(mode);
            header.set_mtime(mtime);
            builder
                .append_data(&mut header, format!("{root}/{path}"), body)
                .unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        fixture
    }

    fn repack(fixture: &Path, name: &str, dest: &Path) -> Result<()> {
        repack_tag_archive(fixture, None, "ores-wasm-loaders", name, "0.1.1", dest)
    }

    #[test]
    fn tag_archives_repack_into_the_published_root_artifact() {
        let first = git_archive_fixture("owls-interfaces-0.1.1", 1_757_080_440, 9);
        let second = git_archive_fixture("owls-interfaces-291406191b55", 42, 1);
        let out = tempfile::tempdir().unwrap();
        // `a` lands in a cache directory that does not exist yet, as in a
        // frozen fetch's fresh isolated store.
        let (a, b) = (
            out.path().join("cache/artifacts/a.tar.gz"),
            out.path().join("b.tar.gz"),
        );
        repack(first.path(), "owls-interfaces", &a).unwrap();
        repack(second.path(), "owls-interfaces", &b).unwrap();
        assert_eq!(sha256_and_size(&a).unwrap(), sha256_and_size(&b).unwrap());

        let mut archive = tar::Archive::new(GzDecoder::new(fs::File::open(&a).unwrap()));
        let mut manifest = None;
        let mut entries = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().into_owned();
            assert_eq!(entry.header().mtime().unwrap(), 0, "{path}");
            // Packing on Windows cannot see executable bits yet.
            if cfg!(unix) && path == "pkg/scripts/run.sh" {
                assert_eq!(entry.header().mode().unwrap(), 0o755);
            }
            if path == "pkg/.zpkg.toml" {
                let mut text = String::new();
                entry.read_to_string(&mut text).unwrap();
                manifest = Some(Manifest::parse(&text).unwrap());
            }
            entries.push(path);
        }
        for expected in [
            "pkg/.zpkg.toml",
            "pkg/rust/src/lib.rs",
            "pkg/scripts/run.sh",
        ] {
            assert!(entries.iter().any(|path| path == expected), "{entries:?}");
        }
        // The published root artifact carries a single-target manifest, so a
        // consumer that requests `rust` is not refused over `[targets]`.
        let manifest = manifest.expect("packed manifest");
        assert_eq!(manifest.package.name, "owls-interfaces");
        assert!(manifest.targets.is_empty());
        // `zed pack` hardens the manifest before packing; skipping that changes
        // the derived manifest bytes and so the digest a lockfile pins.
        for hardened in [".zedinclude", "**/.git/**"] {
            assert!(
                manifest.publish.exclude.iter().any(|rule| rule == hardened),
                "{:?}",
                manifest.publish.exclude
            );
        }
    }

    #[test]
    fn the_org_package_index_lives_in_a_public_org_repository() {
        assert_eq!(
            org_package_index_url("oresoftware"),
            "https://raw.githubusercontent.com/oresoftware/zed-packages/HEAD/packages.json"
        );
    }

    #[test]
    fn an_index_locates_a_repository_that_is_not_named_after_the_package() {
        let index: OrgPackageIndex = serde_json::from_str(
            r#"{
                "schema": "zed.org-package-index/v1",
                "packages": {
                    "next-loggers": {
                        "repository": "https://github.com/ores-otel/ores.otel.log"
                    }
                }
            }"#,
        )
        .unwrap();
        let identity = index_repository_for(&index, "oresoftware", "next-loggers").unwrap();
        assert_eq!(identity.owner, "ores-otel");
        assert_eq!(identity.repo, "ores.otel.log");

        // A package the organization has not declared is not resolvable, and a
        // stale or hostile schema is refused outright rather than guessed at.
        let missing = index_repository_for(&index, "oresoftware", "not-declared")
            .unwrap_err()
            .to_string();
        assert!(missing.contains("does not declare"), "{missing}");

        let wrong_schema: OrgPackageIndex =
            serde_json::from_str(r#"{"schema": "something-else", "packages": {}}"#).unwrap();
        let error = index_repository_for(&wrong_schema, "oresoftware", "next-loggers")
            .unwrap_err()
            .to_string();
        assert!(error.contains("expected"), "{error}");
    }

    #[test]
    fn an_index_entry_must_be_a_github_repository_url() {
        for repository in [
            "https://example.test/ores-otel/ores.otel.log",
            "not a url",
            "",
        ] {
            let index: OrgPackageIndex = serde_json::from_str(&format!(
                r#"{{"schema": "zed.org-package-index/v1",
                     "packages": {{"next-loggers": {{"repository": "{repository}"}}}}}}"#
            ))
            .unwrap();
            assert!(
                index_repository_for(&index, "oresoftware", "next-loggers").is_err(),
                "{repository} must not resolve"
            );
        }
    }

    #[test]
    fn tag_commits_must_be_full_lowercase_git_ids() {
        let sha = "291406191b55606e34b7980b42112e9c77ab690b";
        assert_eq!(commit_sha(sha).as_deref(), Some(sha));
        assert_eq!(commit_sha("2914061"), None);
        assert_eq!(commit_sha(&sha.to_ascii_uppercase()), None);
        assert_eq!(commit_sha(&format!("{sha}0")), None);
        assert_eq!(
            commit_sha("../../../etc/passwd-padding-to-forty-chars"),
            None
        );
    }

    #[test]
    fn tag_archive_identity_must_match_the_request() {
        let fixture = git_archive_fixture("other-0.1.1", 1, 6);
        let out = tempfile::tempdir().unwrap();
        let error = repack(fixture.path(), "other", &out.path().join("a.tar.gz"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("expected ores-wasm-loaders/other@0.1.1"),
            "{error}"
        );
    }

    #[test]
    fn tag_archive_links_are_skipped_like_publish_does() {
        // `zed pack` takes regular files only, so a link in the source tree is
        // absent from the published artifact. A repacked tag must agree, or a
        // repository that merely carries a symlink becomes uninstallable.
        let fixture = tempfile::NamedTempFile::new().unwrap();
        let mut builder = tar::Builder::new(GzEncoder::new(
            fs::File::create(fixture.path()).unwrap(),
            Compression::default(),
        ));
        let mut manifest = tar::Header::new_ustar();
        manifest.set_size(FIXTURE_MANIFEST.len() as u64);
        manifest.set_mode(0o644);
        builder
            .append_data(
                &mut manifest,
                "owls-interfaces-0.1.1/.zpkg.toml",
                FIXTURE_MANIFEST,
            )
            .unwrap();
        let body = b"pub fn owls() {}\n".as_slice();
        let mut file = tar::Header::new_ustar();
        file.set_size(body.len() as u64);
        file.set_mode(0o644);
        builder
            .append_data(&mut file, "owls-interfaces-0.1.1/rust/src/lib.rs", body)
            .unwrap();
        let mut link = tar::Header::new_ustar();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        builder
            .append_link(
                &mut link,
                "owls-interfaces-0.1.1/clients/publish.sh",
                "/etc/passwd",
            )
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let out = tempfile::tempdir().unwrap();
        let packed = out.path().join("a.tar.gz");
        repack(fixture.path(), "owls-interfaces", &packed).unwrap();

        let mut archive = tar::Archive::new(GzDecoder::new(fs::File::open(&packed).unwrap()));
        let entries: Vec<String> = archive
            .entries()
            .unwrap()
            .map(|entry| {
                entry
                    .unwrap()
                    .path()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(entries.iter().any(|path| path == "pkg/rust/src/lib.rs"));
        assert!(
            !entries.iter().any(|path| path.contains("publish.sh")),
            "{entries:?}"
        );
    }

    #[test]
    fn fallback_mirrors_use_object_store_bases_not_object_urls() {
        use zed_interfaces::mirror::MirrorKindV1;
        let query = ArtifactQuery {
            org: "ores-wasm-loaders",
            name: "owls-interfaces",
            version: "0.1.1",
            vcs_tag: "v0.1.1",
            sha256: None,
            format: ArtifactFormat::TarGz,
            repo_url: Some("https://github.com/ores-wasm-loaders/owls-interfaces"),
            artifacts: None,
            registry_base: None,
            r2_public_base: Some("https://cdn.zpkg.net"),
            r2_public_key: None,
        };
        let locators = artifact_locators(&query);
        assert!(
            locators
                .iter()
                .filter(|locator| locator.kind == ArtifactSourceKind::R2)
                .count()
                > 1
        );
        let mirrors = fallback_mirrors(&locators, "https://cdn.zpkg.net/");
        let stores: Vec<_> = mirrors
            .iter()
            .filter(|mirror| mirror.kind == MirrorKindV1::ObjectStore)
            .collect();
        assert_eq!(stores.len(), 1);
        assert_eq!(stores[0].url.as_deref(), Some("https://cdn.zpkg.net"));
        assert!(
            mirrors
                .iter()
                .all(|mirror| mirror.kind != MirrorKindV1::ZedRegistry)
        );
    }
}
