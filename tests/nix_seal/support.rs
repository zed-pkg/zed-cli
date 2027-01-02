//! A small Nix output and ways to change it.
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use zed_cli::nix_seal::{Bridge, Request, parse_bins, parse_package, seal};

pub(crate) const REVISION: &str = "0123456789abcdef0123456789abcdef01234567";
pub(crate) const STORE_PATH: &str = "/nix/store/00000000000000000000000000000000-portable-1.0.0";
pub(crate) const OTHER_PATH: &str = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-glibc";
pub(crate) const ARCHIVE: &str = "nix-portable-1.0.0.tar.gz";

pub(crate) fn info(changes: Value) -> Result<Vec<u8>> {
    let record = json!({
        "path": STORE_PATH,
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "narSize": 123,
        "references": [STORE_PATH],
        "signatures": ["cache-2:b", "cache-1:a"],
    });
    let fields = [&record, &changes]
        .into_iter()
        .filter_map(Value::as_object)
        .flatten()
        .map(|(name, value)| (name.clone(), value.clone()));
    Ok(serde_json::to_vec(&json!([Value::Object(
        fields.collect()
    )]))?)
}

/// An output with a program, a link to it, a text, a linked folder and a path
/// longer than the name field of a tar header.
pub(crate) fn request(root: &Path) -> Result<Request> {
    let files = root.join("output");
    let deep = format!("share/{}/{}", "a".repeat(90), "b".repeat(90));
    fs::create_dir_all(files.join("bin"))?;
    fs::create_dir_all(files.join("libexec"))?;
    fs::create_dir_all(files.join(&deep))?;
    fs::write(files.join("libexec/portable"), "#!/bin/sh\necho portable\n")?;
    fs::set_permissions(
        files.join("libexec/portable"),
        fs::Permissions::from_mode(0o555),
    )?;
    symlink("../libexec/portable", files.join("bin/portable"))?;
    fs::write(files.join("share/message.txt"), "sealed bytes\n")?;
    symlink("share", files.join("doc"))?;
    fs::write(files.join(deep).join("deep.txt"), "deep\n")?;
    Ok(Request {
        files,
        store_path: STORE_PATH.to_owned(),
        path_info: info(json!({}))?,
        derivation_json: br#"{"drv":{"outputs":{"out":{}}}}"#.to_vec(),
        flake_lock: br#"{"nodes":{"root":{}},"root":"root","version":7}"#.to_vec(),
        locked_ref: format!("github:acme/portable/{REVISION}"),
        attribute: "packages.x86_64-linux.portable".to_owned(),
        system: "x86_64-linux".to_owned(),
        output: "out".to_owned(),
        nix_version: "nix (Nix) 2.31.0".to_owned(),
        store_info_json_version: 1,
        package: parse_package("acme/nix-portable@1.0.0", None)?,
        bins: parse_bins(&["portable=bin/portable".to_owned()])?,
        repository: "https://github.com/acme/portable".to_owned(),
        source_revision: REVISION.to_owned(),
        license: "MIT".to_owned(),
        description: "A \"portable\" fixture \\ é".to_owned(),
        out_dir: root.join("sealed"),
        force: false,
    })
}

pub(crate) fn sealed(root: &Path) -> Result<(Request, Bridge)> {
    let request = request(root)?;
    let bridge = seal(&request)?;
    Ok((request, bridge))
}

pub(crate) fn refused<T>(result: Result<T>, reason: &str) -> Result<()> {
    let error = result
        .err()
        .with_context(|| format!("accepted: {reason}"))?;
    let text = format!("{error:#}");
    ensure!(text.contains(reason), "expected {reason:?}, got {text:?}");
    Ok(())
}

/// Seal a changed request or output, which has to be refused.
pub(crate) fn seal_refused(
    change: impl Fn(Request) -> Result<Request>,
    reason: &str,
) -> Result<()> {
    let root = tempfile::tempdir()?;
    let request = change(request(root.path())?)?;
    refused(seal(&request), reason)?;
    ensure!(!request.out_dir.exists(), "wrote files: {reason}");
    Ok(())
}

pub(crate) fn extract(archive: &Path, to: &Path) -> Result<()> {
    fs::create_dir(to)?;
    zed_cli::store::extract_archive_for_update(archive, to)
}
