//! Library core of the `zed` CLI. The binary in `main.rs` is a thin
//! dispatcher over these modules; integration tests drive them directly.

pub mod asdf_environment;
mod atto_lock;
pub use atto_lock::project_dependencies as project_atto_dependencies;
mod atto_manifest;
mod atto_pack;
mod atto_publish;
pub mod attolang;
pub mod auth;
pub mod binary_archive;
pub mod cargo_vendor;
pub mod child_env;
pub mod cli;
pub mod cli_model;
pub mod cli_oci;
pub mod cli_tools;
mod companion_program;
pub mod completion;
pub mod config;
mod dart_wiring;
pub mod dev;
pub mod env_map;
pub mod environment;
pub mod environment_export_cli;
pub mod external_subcommands;
pub mod fetch;
pub mod flags;
pub mod foreign;
pub mod forge_publish;
pub mod git_submodules;
pub mod global;
pub(crate) mod global_flags;
pub mod graph_export;
pub mod host_downloads;
pub mod inspect;
pub mod install_graph;
pub mod interactive;
pub mod lifecycle;
pub mod local_cli;
pub(crate) mod local_overrides;
pub mod local_registry;
pub mod lock_waiter;
pub mod managed_install;
pub mod manifestless;
pub(crate) mod materialize;
pub mod mirror;
pub mod mirror_cmd;
pub mod mirrored_registry;
#[path = "mise_export.rs"]
mod mise_export_impl;
pub mod mise_export {
    use std::path::{Component, Path};

    use anyhow::{Context, Result, ensure};

    pub use super::mise_export_impl::{
        MiseExportAction, MiseExportMode, MiseExportReport, print_export,
    };

    const EXPORT_STATE_PATH: &str = ".zed/mise-export-state.json";

    /// Render, verify, or write one project-local mise projection.
    ///
    /// The ownership sidecar is never accepted as an input plan, including
    /// through portable case aliases or an in-project symlink. Mutating writes
    /// are serialized with every other checkout operation so transaction
    /// recovery cannot observe another writer's active staging directory.
    pub fn export_mise(
        cwd: &Path,
        plan_arg: &Path,
        output_arg: &Path,
        mode: MiseExportMode,
    ) -> Result<MiseExportReport> {
        reject_reserved_state_plan(cwd, plan_arg)?;
        if mode == MiseExportMode::Write {
            return super::project_lock::with_lock(cwd, "export mise environment", || {
                super::mise_export_impl::export_mise(cwd, plan_arg, output_arg, mode)
            });
        }
        super::mise_export_impl::export_mise(cwd, plan_arg, output_arg, mode)
    }

    fn reject_reserved_state_plan(cwd: &Path, plan_arg: &Path) -> Result<()> {
        let root = cwd
            .canonicalize()
            .with_context(|| format!("failed to resolve project root {}", cwd.display()))?;

        let lexical_relative = if plan_arg.is_absolute() {
            plan_arg.strip_prefix(&root).ok()
        } else {
            Some(plan_arg)
        };
        if let Some(relative) = lexical_relative {
            ensure_not_reserved(relative)?;
        }

        let candidate = if plan_arg.is_absolute() {
            plan_arg.to_path_buf()
        } else {
            root.join(plan_arg)
        };
        if let Ok(canonical) = candidate.canonicalize()
            && let Ok(relative) = canonical.strip_prefix(&root)
        {
            ensure_not_reserved(relative)?;
        }
        Ok(())
    }

    fn ensure_not_reserved(relative: &Path) -> Result<()> {
        let mut parts = Vec::new();
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => parts.push(part.to_string_lossy()),
                Component::ParentDir => parts.push("..".into()),
                Component::RootDir | Component::Prefix(_) => return Ok(()),
            }
        }
        let folded = parts.join("/").to_ascii_lowercase();
        ensure!(
            folded != EXPORT_STATE_PATH,
            "environment plan cannot target reserved export state `{EXPORT_STATE_PATH}`"
        );
        Ok(())
    }
}
pub mod github_mirror;
pub mod github_packages;
pub mod mise_lock;
pub mod names;
pub mod native;
pub mod native_add;
pub mod native_artifact_source;
pub mod native_artifact_store;
pub mod native_exec;
pub mod native_host_client;
pub mod native_install;
mod new_owner;
pub mod nix_bundle_write;
pub mod nix_environment_export;
pub mod nix_export_bundle;
pub mod nix_export_plan;
#[cfg(unix)]
pub mod nix_seal;
pub mod npm_ci;
pub mod oci;
pub mod oci_command;
pub mod oci_layout;
pub mod oci_push;
#[path = "ops_lifecycle_entry.rs"]
pub mod ops;
pub mod pack;
pub(crate) mod pack_guard;
pub(crate) mod pack_inputs;
pub mod preflight;
mod previous_binary;
mod private_files;
pub mod project_boundary;
pub mod project_code;
pub mod project_lock;
pub mod provider_admission;
pub(crate) mod publish_ignore;
pub mod publisher_keys;
pub mod r2g;
pub mod registry;
pub mod release;
mod release_program;
mod signature_check;
pub mod source_fallback;
pub mod store;
pub mod task_cli;
pub mod task_runtime;
pub mod terminal_context;
pub mod tool_profile;
pub mod transaction;
pub mod tree;
pub mod update;
pub mod validation;
pub mod vcs;
mod versions;
pub mod web_login;
mod zip_entry;

pub mod tool_versions;
