use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
mod archive;
mod cache;
mod graph;
use serde_json::Value;

use std::{fs, io::Read, path::Path, time::Duration};

fn bounded(input: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "input too large");
    Ok(data)
}

fn manifest(path: &Path) -> Result<Value> {
    let v: Value = serde_json::from_slice(&bounded(fs::File::open(path)?, 1 << 20)?)?;
    ensure!(v.is_object(), "expected JSON object");
    Ok(v)
}

fn component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && !s.eq_ignore_ascii_case("node_modules")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn check_shape(v: &Value) -> Result<()> {
    for field in [
        "peerDependencies",
        "optionalDependencies",
        "bundledDependencies",
        "bundleDependencies",
        "workspaces",
        "overrides",
        "bin",
        "os",
        "cpu",
        "libc",
        "engines",
        "link",
        "inBundle",
        "optional",
        "peer",
        "hasInstallScript",
    ] {
        ensure!(v.get(field).is_none(), "unsupported {field}");
    }
    Ok(())
}

pub fn install() -> Result<()> {
    ensure!(cfg!(unix), "currently Unix only");
    let output = Path::new("node_modules");
    ensure!(
        output
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "node_modules already exists"
    );
    let project = manifest(Path::new("package.json"))?;
    let lock = manifest(Path::new("package-lock.json"))?;
    let plan = graph::plan(&project, &lock)?;
    let stage = tempfile::Builder::new()
        .prefix(".zed-npm-")
        .tempdir_in(".")?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    plan.into_iter()
        .try_fold(128 << 20, |remaining, (slot, pkg)| {
            let path = slot.strip_prefix("node_modules/").context("invalid slot")?;
            stage_package(&client, &stage.path().join(path), remaining, pkg)
        })?;
    ensure!(
        output
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "destination appeared during install"
    );
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        stage.path(),
        rustix::fs::CWD,
        output,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    #[cfg(not(target_os = "linux"))]
    fs::rename(stage.path(), output)?;
    Ok(())
}
fn stage_package(
    client: &reqwest::blocking::Client,
    dest: &Path,
    remaining: u64,
    pkg: graph::Package<'_>,
) -> Result<u64> {
    let graph::Package {
        name,
        version,
        item,
    } = pkg;
    let base = name.rsplit('/').next().context("package name")?;
    let url = format!("https://registry.npmjs.org/{name}/-/{base}-{version}.tgz");
    ensure!(item["resolved"] == url, "unsupported source");
    let sri = item["integrity"]
        .as_str()
        .and_then(|s| s.strip_prefix("sha512-"))
        .context("requires SHA512 integrity")?;
    let digest = STANDARD.decode(sri)?;
    ensure!(digest.len() == 64, "invalid digest");
    let data = cache::acquire(&url, &digest, client)?;
    let left = archive::extract(&data, dest, remaining)?;
    let installed = manifest(&dest.join("package.json"))?;
    check_shape(&installed)?;
    ensure!(
        installed.get("dependencies") == item.get("dependencies"),
        "artifact dependency drift"
    );
    ensure!(
        installed["name"] == name && installed["version"] == version,
        "artifact identity mismatch"
    );
    Ok(left)
}
