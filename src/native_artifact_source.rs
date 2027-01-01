//! Fail-closed classification for artifacts returned by the audited public
//! native-registry edge fallback.
//!
//! Filesystem normalization is more permissive than canonical Zed extraction,
//! so callers must never select it based on archive shape alone. This module
//! recognizes only exact HTTPS artifact hosts used by protocol-audited native
//! adapters. Hostname suffixes, credentials, explicit ports, query strings,
//! and fragments are rejected.

use zed_interfaces::registry::VersionMetadata;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeArtifactSource {
    Npm,
    CratesIo,
    PyPi,
    MavenCentral,
    NuGet,
    GoProxy,
    Hackage,
    Clojars,
    Cpan,
    Cran,
    Jsr,
    PackagistGithub,
    TerraformModule,
    RubyGems,
}

pub fn audited_native_source(metadata: &VersionMetadata) -> Option<NativeArtifactSource> {
    let source = audited_native_download_url(&metadata.download_url)?;
    if !source_accepts_org(source, &metadata.org) {
        return None;
    }
    Some(source)
}

/// Whether an org name stands for another package registry. Nobody can publish
/// under these names, so what they hold never counts as a zed package.
pub fn is_other_registry(org: &str) -> bool {
    zed_interfaces::other_registry::OTHER_REGISTRIES.contains(&org)
}

/// Whether the package comes from another registry. The name decides, not the
/// download address: an unexpected address must not turn the package into one
/// whose `.zpkg.toml` and hooks count.
pub fn is_from_other_registry(metadata: &VersionMetadata) -> bool {
    is_other_registry(&metadata.org) || audited_native_source(metadata).is_some()
}

fn source_accepts_org(source: NativeArtifactSource, org: &str) -> bool {
    let normalized = org
        .trim()
        .to_ascii_lowercase()
        .replace(['_', ' ', '.'], "-");
    let aliases: &[&str] = match source {
        NativeArtifactSource::Npm => &["npm", "npmjs", "npmjs-com"],
        NativeArtifactSource::CratesIo => &["crates-io", "cargo"],
        NativeArtifactSource::PyPi => &["pypi", "python", "pip", "poetry", "uv"],
        NativeArtifactSource::MavenCentral => &[
            "maven",
            "maven-central",
            "gradle",
            "sbt",
            "java",
            "kotlin",
            "scala",
        ],
        NativeArtifactSource::NuGet => &["nuget", "dotnet", "csharp", "fsharp"],
        NativeArtifactSource::GoProxy => &["go", "golang", "go-proxy", "proxy-golang-org"],
        NativeArtifactSource::Hackage => &["hackage", "cabal", "stack", "haskell"],
        NativeArtifactSource::Clojars => &["clojars", "clojure"],
        NativeArtifactSource::Cpan => &["cpan", "perl"],
        NativeArtifactSource::Cran => &["cran", "r", "r-project"],
        NativeArtifactSource::Jsr => &["jsr", "deno", "bun"],
        NativeArtifactSource::PackagistGithub => &["packagist", "composer", "php"],
        NativeArtifactSource::TerraformModule => &["terraform", "terraform-registry"],
        NativeArtifactSource::RubyGems => &["rubygems"],
    };
    aliases.contains(&normalized.as_str())
}

fn raw_authority_has_explicit_port(raw_url: &str) -> bool {
    let Some((_, remainder)) = raw_url.split_once("://") else {
        return false;
    };
    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    authority.contains(':')
}

pub fn audited_native_download_url(raw_url: &str) -> Option<NativeArtifactSource> {
    let url = reqwest::Url::parse(raw_url).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || raw_authority_has_explicit_port(raw_url)
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }

    let host = url.host_str()?.to_ascii_lowercase();
    let path = url.path();
    match host.as_str() {
        "registry.npmjs.org" if path.ends_with(".tgz") => Some(NativeArtifactSource::Npm),
        "static.crates.io" if path.starts_with("/crates/") && path.ends_with(".crate") => {
            Some(NativeArtifactSource::CratesIo)
        }
        "crates.io" if path.starts_with("/api/v1/crates/") && path.ends_with("/download") => {
            Some(NativeArtifactSource::CratesIo)
        }
        "files.pythonhosted.org"
            if path.starts_with("/packages/")
                && (path.ends_with(".tar.gz") || path.ends_with(".zip")) =>
        {
            Some(NativeArtifactSource::PyPi)
        }
        "repo1.maven.org" if path.starts_with("/maven2/") && path.ends_with(".jar") => {
            Some(NativeArtifactSource::MavenCentral)
        }
        "api.nuget.org" if path.starts_with("/v3-flatcontainer/") && path.ends_with(".nupkg") => {
            Some(NativeArtifactSource::NuGet)
        }
        "proxy.golang.org" if path.contains("/@v/") && path.ends_with(".zip") => {
            Some(NativeArtifactSource::GoProxy)
        }
        "hackage.haskell.org" if path.starts_with("/package/") && path.ends_with(".tar.gz") => {
            Some(NativeArtifactSource::Hackage)
        }
        "repo.clojars.org" if path.ends_with(".jar") => Some(NativeArtifactSource::Clojars),
        "cpan.metacpan.org" if path.starts_with("/authors/id/") && path.ends_with(".tar.gz") => {
            Some(NativeArtifactSource::Cpan)
        }
        "cran.r-project.org" if path.starts_with("/src/contrib/") && path.ends_with(".tar.gz") => {
            Some(NativeArtifactSource::Cran)
        }
        "rubygems.org" if path.starts_with("/downloads/") && path.ends_with(".gem") => {
            Some(NativeArtifactSource::RubyGems)
        }
        "npm.jsr.io" if path.ends_with(".tgz") => Some(NativeArtifactSource::Jsr),
        "codeload.github.com" if is_packagist_codeload_path(path) => {
            Some(NativeArtifactSource::PackagistGithub)
        }
        "codeload.github.com" if is_terraform_codeload_path(path) => {
            Some(NativeArtifactSource::TerraformModule)
        }
        _ => None,
    }
}

fn is_terraform_codeload_path(path: &str) -> bool {
    let segments = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if segments.len() != 4 || segments[2] != "tar.gz" {
        return false;
    }
    is_safe_github_component(segments[0])
        && is_safe_github_component(segments[1])
        && is_git_commit(segments[3])
}

fn is_packagist_codeload_path(path: &str) -> bool {
    let segments = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if segments.len() != 4 || !matches!(segments[2], "zip" | "legacy.zip") {
        return false;
    }
    is_safe_github_component(segments[0])
        && is_safe_github_component(segments[1])
        && is_git_commit(segments[3])
}

fn is_safe_github_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && !value.contains("..")
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn is_git_commit(value: &str) -> bool {
    (matches!(value.len(), 40 | 64)
        && value
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_protocol_audited_native_artifact_hosts() {
        let cases = [
            (
                "https://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz",
                NativeArtifactSource::Npm,
            ),
            (
                "https://static.crates.io/crates/serde/serde-1.0.0.crate",
                NativeArtifactSource::CratesIo,
            ),
            (
                "https://files.pythonhosted.org/packages/aa/bb/hash/requests-2.32.5.tar.gz",
                NativeArtifactSource::PyPi,
            ),
            (
                "https://repo1.maven.org/maven2/com/google/guava/guava/33.4.8/guava-33.4.8.jar",
                NativeArtifactSource::MavenCentral,
            ),
            (
                "https://api.nuget.org/v3-flatcontainer/newtonsoft.json/13.0.3/newtonsoft.json.13.0.3.nupkg",
                NativeArtifactSource::NuGet,
            ),
            (
                "https://proxy.golang.org/github.com/owner/repo/@v/v1.2.3.zip",
                NativeArtifactSource::GoProxy,
            ),
            (
                "https://hackage.haskell.org/package/aeson-2.2.3.0/aeson-2.2.3.0.tar.gz",
                NativeArtifactSource::Hackage,
            ),
            (
                "https://repo.clojars.org/org/example/demo/1.0.0/demo-1.0.0.jar",
                NativeArtifactSource::Clojars,
            ),
            (
                "https://cpan.metacpan.org/authors/id/A/AB/ABC/Demo-1.0.tar.gz",
                NativeArtifactSource::Cpan,
            ),
            (
                "https://cran.r-project.org/src/contrib/jsonlite_2.0.0.tar.gz",
                NativeArtifactSource::Cran,
            ),
            (
                "https://npm.jsr.io/~/123/@jsr/scope__name/1.0.0.tgz",
                NativeArtifactSource::Jsr,
            ),
            (
                &format!(
                    "https://codeload.github.com/acme/widget/legacy.zip/{}",
                    "a".repeat(40)
                ),
                NativeArtifactSource::PackagistGithub,
            ),
        ];
        for (url, expected) in cases {
            assert_eq!(audited_native_download_url(url), Some(expected), "{url}");
        }

        let packagist_url = format!(
            "https://codeload.github.com/acme/widget/zip/{}",
            "a".repeat(40)
        );
        assert_eq!(
            audited_native_download_url(&packagist_url),
            Some(NativeArtifactSource::PackagistGithub),
        );

        let terraform_url = format!(
            "https://codeload.github.com/acme/terraform-module/tar.gz/{}",
            "b".repeat(40)
        );
        assert_eq!(
            audited_native_download_url(&terraform_url),
            Some(NativeArtifactSource::TerraformModule),
        );
    }

    #[test]
    fn rejects_host_confusion_credentials_ports_queries_fragments_and_wrong_paths() {
        for url in [
            "http://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz",
            "https://registry.npmjs.org.evil.test/lodash/-/lodash-4.17.21.tgz",
            "https://user:pass@registry.npmjs.org/lodash/-/lodash-4.17.21.tgz",
            "https://user@registry.npmjs.org/lodash/-/lodash-4.17.21.tgz",
            "https://registry.npmjs.org:443/lodash/-/lodash-4.17.21.tgz",
            "HTTPS://registry.npmjs.org:443/lodash/-/lodash-4.17.21.tgz",
            "https://registry.npmjs.org:444/lodash/-/lodash-4.17.21.tgz",
            "https://static.crates.io:443/crates/serde/serde-1.0.0.crate",
            "https://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz?x=1",
            "https://registry.npmjs.org/lodash/-/lodash-4.17.21.tgz#fragment",
            "https://repo1.maven.org/maven2/com/acme/demo/1.0.0/demo-1.0.0.pom",
            "https://proxy.golang.org/github.com/owner/repo/@v/v1.2.3.info",
            "https://cran.r-project.org/web/packages/jsonlite/DESCRIPTION",
            "https://codeload.github.com/acme/widget/legacy.zip/not-a-commit",
            "https://github.com/acme/widget/archive/refs/tags/v1.0.0.zip",
            "https://codeload.github.com/acme/widget/tar.gz/not-a-commit",
        ] {
            assert_eq!(audited_native_download_url(url), None, "{url}");
        }
    }

    #[test]
    fn metadata_ecosystem_must_match_the_audited_download_source() {
        let mut metadata = VersionMetadata {
            org: "npm".to_string(),
            project: None,
            name: "demo".to_string(),
            version: "1.0.0".to_string(),
            sha256: "0".repeat(64),
            size: 1,
            format: Default::default(),
            vcs_tag: "v1.0.0".to_string(),
            vcs_commit: None,
            download_url: "https://registry.npmjs.org/demo/-/demo-1.0.0.tgz".to_string(),
            published_at: "2026-01-01T00:00:00Z".to_string(),
            yanked: false,
            mirrors: Vec::new(),
            signatures: Vec::new(),
            registry_received_at: None,
            owner_id: None,
        };
        assert_eq!(
            audited_native_source(&metadata),
            Some(NativeArtifactSource::Npm)
        );

        metadata.org = "maven".to_string();
        assert_eq!(audited_native_source(&metadata), None);
        assert!(is_from_other_registry(&metadata));

        metadata.org = "acme".to_string();
        assert_eq!(audited_native_source(&metadata), None);
        assert!(!is_from_other_registry(&metadata));
    }
}
