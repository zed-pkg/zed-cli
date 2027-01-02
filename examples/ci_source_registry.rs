//! Materialize source snapshots for a CI install test. FileRegistry is the
//! only transport here. No external release, tag creation, or release hooks.
use std::path::PathBuf;

use anyhow::{Context, Result};
use zed_cli::config::read_manifest;
use zed_cli::ops::build_publish_meta;
use zed_cli::pack::pack_all;
use zed_cli::registry::{FileRegistry, Registry};
use zed_interfaces::manifest::Manifest;

fn main() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("CI_SOURCE_ROOT").context("missing source root")?);
    let commit = std::env::var("CI_SOURCE_COMMIT")?;
    let index = FileRegistry::new(root.join("registry"));
    let source = std::env::current_dir()?;
    let manifest = read_manifest(&source)?;
    // Resolve repository packages plus the logger's Rust SDK. Its sibling
    // adapters have separate release boundaries and are outside this graph.
    let logger = manifest.package.name == "next-loggers";
    let targets = manifest
        .targets
        .into_iter()
        .filter(|(name, spec)| {
            if logger {
                name == "rust"
            } else {
                spec.dir == "."
            }
        })
        .collect();
    let manifest = Manifest {
        targets,
        ..manifest
    };
    let out = root.join("artifacts").join(&commit);
    std::fs::create_dir_all(&out)?;
    for package in pack_all(&source, &manifest, Some(&out))? {
        let meta = build_publish_meta(&package.manifest, &package.packed, Some(commit.clone()));
        index.publish(&meta, &package.packed.path, None)?;
    }
    Ok(())
}
