//! Public installer facade.
//!
//! Graph solving and artifact acquisition happen before the implementation's
//! project transaction. Non-frozen installs expose the solver's exact registry
//! selections only to the root consumer manifest, so the established installer
//! writes the lockfile, adapters, and materialization from that one graph rather
//! than independently making greedy choices. Frozen replay remains lock-driven.
//!
//! Adopted Git submodules are verified before mutation and recorded through an
//! additive lock extension after the ordinary install transaction. Older lock
//! readers ignore that extension; this facade keeps it exact across install,
//! add, remove, and frozen replay.
//!
//! Dart's provisional adapter fragment is finalized here after materialization,
//! replacing Zed directory-derived keys with the native package identities from
//! each dependency's `pubspec.yaml`. The hook is a no-op for every other
//! adapter and is shared by normal and manifestless frozen installs.
//!
//! `.atto.lock` names the digest of the final `.zpkg.lock`, so it comes last.

use std::path::Path;

use anyhow::{Context, Result};
use zed_interfaces::manifest::Manifest;
use zed_interfaces::paths::IGNORE_FILE;

use crate::cli::{Adapter, InstallMode};
use crate::config::{self, Config};

const MAX_REPORTED_PUBLISH_IGNORE_CONFLICTS: usize = 20;

#[derive(Debug)]
pub(crate) struct GitLockFinalizeError;

impl std::fmt::Display for GitLockFinalizeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("finalizing adopted Git submodule lock metadata")
    }
}

impl std::error::Error for GitLockFinalizeError {}

#[path = "ops.rs"]
mod implementation;

pub use implementation::{
    InstallOutcome, InstallPermissions, WorkspaceInfo, build_publish_meta, cache_clean, find, gc,
    login, org_audit, org_claim, split_key, store_prune, store_status, yank,
};
pub(crate) use implementation::{build_cmd, declared_folders, run};

pub(crate) use implementation::{
    detect_adapter, detect_native_manifest_target, detect_structure_target, detect_target,
};

#[cfg(test)]
pub(crate) use implementation::legacy_ensure_artifact_for_test;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublishIgnoreConflict {
    path_family: String,
    manifest_rule: String,
    ignore_rule: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PublishIgnoreAnalysis {
    manifest_rule_count: usize,
    ignore_rule_count: usize,
    ordered_rules: Vec<String>,
    conflicts: Vec<PublishIgnoreConflict>,
}

#[cfg(test)]
fn parse_zedignore_rules(contents: &str) -> Vec<String> {
    crate::publish_ignore::parse_rules(contents)
}

fn read_zedignore_rules(project: &Path) -> Result<Vec<String>> {
    crate::publish_ignore::read_rules(project)
}

fn normalize_publish_ignore_rule(rule: &str) -> Option<(bool, String)> {
    let rule = rule.trim();
    let (excludes, body) = match rule.strip_prefix('!') {
        Some(body) => (false, body),
        None => (true, rule),
    };
    let mut path_family = body.trim().replace('\\', "/");
    path_family = path_family
        .strip_prefix("**/")
        .unwrap_or(&path_family)
        .to_owned();
    while let Some(stripped) = path_family.strip_suffix("/**") {
        path_family = stripped.to_owned();
    }
    let path_family = path_family.trim_matches('/').to_ascii_lowercase();
    (!path_family.is_empty()).then_some((excludes, path_family))
}

fn analyze_publish_ignore_rules(
    manifest_rules: &[String],
    ignore_rules: &[String],
) -> PublishIgnoreAnalysis {
    let ordered_rules = manifest_rules
        .iter()
        .chain(ignore_rules)
        .cloned()
        .collect::<Vec<_>>();
    let mut conflicts = Vec::new();

    for manifest_rule in manifest_rules {
        let Some((manifest_excludes, manifest_family)) =
            normalize_publish_ignore_rule(manifest_rule)
        else {
            continue;
        };
        for ignore_rule in ignore_rules {
            let Some((ignore_excludes, ignore_family)) = normalize_publish_ignore_rule(ignore_rule)
            else {
                continue;
            };
            if manifest_family == ignore_family && manifest_excludes != ignore_excludes {
                conflicts.push(PublishIgnoreConflict {
                    path_family: manifest_family.clone(),
                    manifest_rule: manifest_rule.clone(),
                    ignore_rule: ignore_rule.clone(),
                });
            }
        }
    }

    conflicts.sort_by(|left, right| {
        (&left.path_family, &left.manifest_rule, &left.ignore_rule).cmp(&(
            &right.path_family,
            &right.manifest_rule,
            &right.ignore_rule,
        ))
    });
    conflicts.dedup();

    PublishIgnoreAnalysis {
        manifest_rule_count: manifest_rules.len(),
        ignore_rule_count: ignore_rules.len(),
        ordered_rules,
        conflicts,
    }
}

fn warn_publish_ignore_pair(
    context: Option<&str>,
    ignore_label: &str,
    manifest_rules: &[String],
    ignore_rules: &[String],
) -> bool {
    if manifest_rules.is_empty() || ignore_rules.is_empty() {
        return false;
    }

    let analysis = analyze_publish_ignore_rules(manifest_rules, ignore_rules);
    let context = context
        .map(|value| format!("{value}: "))
        .unwrap_or_default();
    eprintln!(
        "warning: {context}both .zpkg.toml [publish].exclude ({} rule(s)) and {} ({} rule(s)) are defined; zed-pkg applies their ordered union (manifest first, {} second; {} total rule(s))",
        analysis.manifest_rule_count,
        ignore_label,
        analysis.ignore_rule_count,
        ignore_label,
        analysis.ordered_rules.len()
    );

    for conflict in analysis
        .conflicts
        .iter()
        .take(MAX_REPORTED_PUBLISH_IGNORE_CONFLICTS)
    {
        eprintln!(
            "warning: {context}conflicting publish-ignore rules for `{}`: .zpkg.toml has `{}` and {} has `{}`; the later {} rule wins for this path family",
            conflict.path_family,
            conflict.manifest_rule,
            ignore_label,
            conflict.ignore_rule,
            ignore_label
        );
    }
    if analysis.conflicts.len() > MAX_REPORTED_PUBLISH_IGNORE_CONFLICTS {
        eprintln!(
            "warning: {context}... and {} more publish-ignore conflict(s)",
            analysis.conflicts.len() - MAX_REPORTED_PUBLISH_IGNORE_CONFLICTS
        );
    }
    true
}

fn warn_publish_ignore_sources(project: &Path, manifest: &Manifest) -> Result<()> {
    if !manifest.is_polyglot() {
        let ignore_rules = read_zedignore_rules(project)?;
        warn_publish_ignore_pair(None, IGNORE_FILE, &manifest.publish.exclude, &ignore_rules);
        return Ok(());
    }

    const MAX_REPORTED_SOURCES: usize = 20;
    let mut active_sources = 0usize;
    for (target, section) in &manifest.targets {
        let derived = manifest.manifest_for_target(target).ok_or_else(|| {
            anyhow::anyhow!("target `{target}` disappeared during ignore diagnostics")
        })?;
        let source = project.join(&section.dir);
        let ignore_rules = read_zedignore_rules(&source)?;
        if derived.publish.exclude.is_empty() || ignore_rules.is_empty() {
            continue;
        }
        active_sources += 1;
        if active_sources > MAX_REPORTED_SOURCES {
            continue;
        }
        let ignore_label = if section.dir == "." {
            IGNORE_FILE.to_string()
        } else {
            Path::new(&section.dir)
                .join(IGNORE_FILE)
                .to_string_lossy()
                .replace('\\', "/")
        };
        warn_publish_ignore_pair(
            Some(&format!("target `{target}`")),
            &ignore_label,
            &derived.publish.exclude,
            &ignore_rules,
        );
    }
    if active_sources > MAX_REPORTED_SOURCES {
        eprintln!(
            "warning: ... and {} more polyglot target ignore source(s)",
            active_sources - MAX_REPORTED_SOURCES
        );
    }
    Ok(())
}

fn with_pack_guard<T>(project: &Path, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let manifest = config::read_publish_manifest(project)?;
    let namespaces = crate::atto_manifest::public_namespaces(project)?;
    if !namespaces.is_empty() {
        println!("public namespaces: {}", namespaces.join(", "));
    }
    warn_publish_ignore_sources(project, &manifest)?;
    let manifest = crate::pack_guard::harden_manifest(manifest);
    let manifest = crate::pack_inputs::harden_manifest(manifest);
    crate::pack_guard::preflight_submodules(project, &manifest)?;
    crate::pack_inputs::preflight_git_ignored(project, &manifest)?;
    let manifest_text = manifest.to_toml_string()?;
    config::with_manifest_override(project, manifest_text, action)
}

pub fn init(
    project: &Path,
    org: Option<String>,
    name: Option<String>,
    interactive_mode: bool,
) -> Result<()> {
    crate::project_lock::with_lock(project, "initialize Zed package", || {
        implementation::init(project, org, name, interactive_mode)
    })
}

pub(crate) fn pack_cmd(
    project: &Path,
    out: Option<&Path>,
) -> Result<Vec<crate::pack::PackagedTarget>> {
    with_pack_guard(project, || implementation::pack_cmd(project, out))
}

pub(crate) fn publish(
    project: &Path,
    cfg: &Config,
    dry_run: bool,
    allow_dirty: bool,
    skip_vcs_checks: bool,
) -> Result<()> {
    with_pack_guard(project, || {
        implementation::publish(project, cfg, dry_run, allow_dirty, skip_vcs_checks)
    })
}

pub(crate) fn add(project: &Path, cfg: &Config, spec: &str) -> Result<()> {
    crate::project_lock::with_lock(project, "add Zed dependency", || {
        crate::git_submodules::preflight_gitmodules_metadata(project)?;
        crate::git_submodules::preflight_mutation(project)?;
        crate::config::with_install_prefetch(cfg, || implementation::add(project, cfg, spec))?;
        crate::git_submodules::refresh_lock_extensions(project)
    })
}

pub(crate) fn remove(project: &Path, cfg: &Config, spec: &str) -> Result<()> {
    crate::project_lock::with_lock(project, "remove Zed dependency", || {
        crate::git_submodules::preflight_gitmodules_metadata(project)?;
        crate::git_submodules::preflight_mutation(project)?;
        crate::config::with_install_prefetch(cfg, || implementation::remove(project, cfg, spec))?;
        crate::git_submodules::refresh_lock_extensions(project)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn install(
    project: &Path,
    cfg: &Config,
    frozen: bool,
    mode: InstallMode,
    adapter: Adapter,
    allow_build: bool,
    target: Option<&str>,
    allow_ecosystem_mismatch: bool,
) -> Result<InstallOutcome> {
    let permissions = InstallPermissions {
        allow_build,
        ..InstallPermissions::default()
    };
    install_with_permissions(
        project,
        cfg,
        frozen,
        mode,
        adapter,
        &permissions,
        target,
        allow_ecosystem_mismatch,
    )
}

/// Reports a finished step at once, because the next one can fail.
fn say(lines: impl IntoIterator<Item = String>) {
    lines.into_iter().for_each(|line| println!("{line}"));
}

/// Change one Atto dependency and install the result, with the foreign packages
/// that the new graph needs. The caller holds the project lock.
pub(crate) fn edit_atto(
    project: &Path,
    cfg: &Config,
    kind: &str,
    spec: &str,
    add: bool,
) -> Result<()> {
    implementation::edit_atto(project, cfg, kind, spec, add)?;
    say(crate::foreign::refresh(project, &cfg.home, false)
        .context("the Atto packages were changed, but not the foreign ones; run `zed install`")?);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn install_with_permissions(
    project: &Path,
    cfg: &Config,
    frozen: bool,
    mode: InstallMode,
    adapter: Adapter,
    permissions: &InstallPermissions,
    target: Option<&str>,
    allow_ecosystem_mismatch: bool,
) -> Result<InstallOutcome> {
    let operation = if frozen {
        "restore frozen Zed dependency graph"
    } else {
        "install recursive Zed dependency graph"
    };
    crate::project_lock::with_lock(project, operation, || {
        crate::git_submodules::preflight_gitmodules_metadata(project)?;
        let git_lock = crate::git_submodules::prepare_install(project, frozen)?;
        if implementation::RECEIPT_REQUIRED && !frozen {
            anyhow::bail!("Atto receipt profile requires --frozen");
        }
        let outcome = if frozen {
            if !implementation::RECEIPT_REQUIRED {
                crate::install_graph::prefetch_with_mode(
                    project,
                    cfg,
                    true,
                    permissions.local_registry,
                )?;
            }
            implementation::install_with_permissions(
                project,
                cfg,
                true,
                mode,
                adapter,
                permissions,
                target,
                allow_ecosystem_mismatch,
            )?
        } else {
            let prepared = crate::install_graph::prepare(project, cfg, permissions.local_registry)?;
            config::with_resolved_requirements(project, prepared.exact_requirements(), || {
                implementation::install_with_permissions(
                    project,
                    cfg,
                    false,
                    mode,
                    adapter,
                    permissions,
                    target,
                    allow_ecosystem_mismatch,
                )
            })?
        };
        crate::dart_wiring::rewrite_if_present(project)
            .context("finalizing Dart package-manager wiring")?;
        git_lock.finish(project).context(GitLockFinalizeError)?;
        say(crate::atto_lock::refresh(project, frozen).context("writing .atto.lock")?);
        say(crate::foreign::refresh(project, &cfg.home, frozen)?);
        Ok(outcome)
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn install_frozen_lock_only_with_permissions(
    project: &Path,
    cfg: &Config,
    mode: InstallMode,
    adapter: Adapter,
    permissions: &InstallPermissions,
    target: Option<&str>,
    allow_ecosystem_mismatch: bool,
) -> Result<InstallOutcome> {
    crate::project_lock::with_lock(project, "restore manifestless frozen Zed graph", || {
        crate::git_submodules::preflight_gitmodules_metadata(project)?;
        let git_lock = crate::git_submodules::prepare_install(project, true)?;
        if implementation::RECEIPT_REQUIRED {
            anyhow::bail!("Atto receipt profile requires a project manifest");
        }
        crate::install_graph::prefetch_with_mode(project, cfg, true, permissions.local_registry)?;
        let outcome = implementation::install_frozen_lock_only_with_permissions(
            project,
            cfg,
            mode,
            adapter,
            permissions,
            target,
            allow_ecosystem_mismatch,
        )?;
        crate::dart_wiring::rewrite_if_present(project)
            .context("finalizing Dart package-manager wiring")?;
        git_lock.finish(project).context(GitLockFinalizeError)?;
        Ok(outcome)
    })
}

pub(crate) fn uninstall(project: &Path, cfg: &Config, specs: &[String]) -> Result<()> {
    crate::project_lock::with_lock(project, "uninstall Zed dependency graph", || {
        implementation::uninstall(project, cfg, specs)?;
        if specs.is_empty() {
            crate::foreign::remove(project)?;
        }
        crate::atto_lock::remove_uninstalled(project)
    })
}

#[cfg(test)]
mod publish_ignore_tests {
    use zed_interfaces::excludes::effective_excludes;

    use super::*;

    fn rules(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn ordered_union_keeps_manifest_rules_before_zedignore_rules() {
        let analysis = analyze_publish_ignore_rules(
            &rules(&[".env*", ".idea/**"]),
            &rules(&[".cache/**", ".local/**"]),
        );

        assert_eq!(
            analysis.ordered_rules,
            rules(&[".env*", ".idea/**", ".cache/**", ".local/**"])
        );
        assert!(analysis.conflicts.is_empty());
    }

    #[test]
    fn later_zedignore_negation_is_reported_and_wins() {
        let analysis = analyze_publish_ignore_rules(&rules(&["target/**"]), &rules(&["!target"]));

        assert_eq!(
            analysis.conflicts,
            vec![PublishIgnoreConflict {
                path_family: "target".to_owned(),
                manifest_rule: "target/**".to_owned(),
                ignore_rule: "!target".to_owned(),
            }]
        );
        let effective = effective_excludes(&analysis.ordered_rules, false);
        assert!(!effective.iter().any(|pattern| pattern == "target/**"));
        assert!(!effective.iter().any(|pattern| pattern == "**/target/**"));
    }

    #[test]
    fn later_zedignore_exclusion_can_reapply_after_manifest_negation() {
        let analysis = analyze_publish_ignore_rules(&rules(&["!target"]), &rules(&["target/**"]));

        assert_eq!(analysis.conflicts.len(), 1);
        let effective = effective_excludes(&analysis.ordered_rules, false);
        assert!(effective.iter().any(|pattern| pattern == "target/**"));
    }

    #[test]
    fn same_polarity_duplicates_are_not_contradictions() {
        let analysis = analyze_publish_ignore_rules(
            &rules(&[".cache/**", ".idea/**"]),
            &rules(&["**/.CACHE/**", ".idea/"]),
        );

        assert!(analysis.conflicts.is_empty());
        assert_eq!(analysis.ordered_rules.len(), 4);
    }

    #[test]
    fn parser_ignores_comments_blank_lines_and_surrounding_whitespace() {
        assert_eq!(
            parse_zedignore_rules("\n# local-only files\n  .env*  \n\r\n.idea/**\r\n"),
            rules(&[".env*", ".idea/**"])
        );
    }
}
