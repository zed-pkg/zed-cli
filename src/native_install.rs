//! Explicit native install dispatch before the mutable Zed lifecycle.
use anyhow::{Context, Result, bail, ensure};
use std::{io::ErrorKind, path::Path, process::Command};

const INPUTS: [(&str, [&str; 2]); 3] = [
    ("npm", ["package.json", "package-lock.json"]),
    ("rust", ["Cargo.toml", "Cargo.lock"]),
    ("go", ["go.mod", "go.sum"]),
];

fn present(root: &Path, file: &str) -> Result<bool> {
    match root.join(file).symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_file(), "expected regular file {file}");
            Ok(true)
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn detect(root: &Path) -> Result<&'static str> {
    for ancestor in root.ancestors() {
        for file in [
            ".zpkg.toml",
            ".zpkg.lock",
            ".ores.pkg.toml",
            ".atto.lock",
            ".atto.foreign.toml",
            ".atto.foreign.lock",
            "go.work",
        ]
        .into_iter()
        .chain(crate::atto_manifest::FILES)
        {
            ensure!(
                !present(ancestor, file)?,
                "ambiguous project ({file}), choose an explicit ecosystem"
            );
        }
    }
    let mut selected = None;
    for (kind, [manifest, lock]) in INPUTS {
        if present(root, manifest)? || present(root, lock)? {
            ensure!(
                selected.is_none(),
                "mixed native project, choose an explicit ecosystem"
            );
            selected = Some(kind);
        }
    }
    selected.context("no native manifest in the current directory")
}

/// Classify before consulting native registry settings. Atto and Zed
/// consumers can have a different registry alongside package.json.
pub fn is_plain_npm(root: &Path) -> bool {
    present(root, "package.json").unwrap_or(false) && matches!(detect(root), Ok("npm"))
}

/// `zed install` without anything else, in a project that only npm knows.
/// False leaves the folder to the rest of zed.
pub fn plain(root: &Path, frozen: bool) -> Result<bool> {
    if !is_plain_npm(root) {
        return Ok(false);
    }
    crate::npm_ci::install_project(frozen)?;
    Ok(true)
}

pub fn run(root: &Path, mode: &str, bin: Option<&str>, offline: bool) -> Result<()> {
    let kind = if mode == "auto" {
        ensure!(bin.is_none(), "building requires an explicit ecosystem");
        detect(root)?
    } else {
        mode
    };
    ensure!(!offline || kind == "go", "--go-offline requires Go");
    let (_, files) = INPUTS
        .into_iter()
        .find(|(name, _)| *name == kind)
        .context("unknown ecosystem")?;
    // npm reads the project's lock itself, which may have another name.
    if kind != "npm" && (kind != "go" || !present(root, "go.work")?) {
        for file in files {
            ensure!(present(root, file)?, "missing required {file}");
        }
    }
    match kind {
        "npm" => {
            ensure!(bin.is_none(), "npm does not support --install-bin");
            ensure!(
                present(root, "package.json")?,
                "missing required package.json"
            );
            crate::npm_ci::install()
        }
        "rust" => crate::cargo_vendor::install(bin),
        "go" => {
            ensure!(cfg!(target_os = "linux"), "Go install requires Linux");
            let mut cmd = Command::new("python3");
            crate::child_env::without_zed_secrets(&mut cmd);
            cmd.args(["-I", "-c", include_str!("../scripts/zed-go.py")]);
            if offline {
                cmd.arg("--offline");
            }
            if let Some(name) = bin {
                cmd.arg("--install").arg(name);
            }
            let status = cmd.status().context("Go install requires Python 3")?;
            ensure!(status.success(), "Go installer failed with {status}");
            Ok(())
        }
        _ => bail!("unsupported ecosystem"),
    }
}
