//! Resolve only project-local installed commands. The workspace is trusted.
use anyhow::{Context, Result, ensure};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, ExitStatus};

pub fn run(
    root: &Path,
    ecosystem: Option<&str>,
    name: &str,
    args: &[OsString],
) -> Result<ExitStatus> {
    ensure!(cfg!(target_os = "linux"), "native exec requires Linux");
    ensure!(
        !name.is_empty()
            && !name.starts_with(['.', '-'])
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid executable name"
    );
    let mut selected = None;
    for (kind, directory) in [("rust", "zed-rust-bin"), ("go", "zed-go-bin")] {
        if ecosystem.is_some_and(|value| value != kind) {
            continue;
        }
        let dir = root.join(directory);
        let meta = match dir.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(meta.is_dir(), "invalid executable directory {directory}");
        let file = dir.join(name);
        let meta = match file.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            result => result?,
        };
        ensure!(meta.is_file(), "expected regular executable");
        ensure!(selected.is_none(), "duplicate command, specify --ecosystem");
        selected = Some(file);
    }
    let file = selected.context("command not installed in current project")?;
    Command::new(file)
        .args(args)
        .env_remove("ZED_PKG_TOKEN")
        .env_remove("ZED_PKG_SUPABASE_KEY")
        .status()
        .context("running installed command")
}
