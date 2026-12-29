//! Experimental frozen npm v3 subset. Clean projects, exact direct leaves only.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
    time::Duration,
};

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

fn extract(bytes: &[u8], root: &Path, remaining: &mut u64) -> Result<()> {
    fs::create_dir_all(root)?;
    let unpacked = bounded(GzDecoder::new(bytes), (*remaining).min(32 << 20))?;
    *remaining -= unpacked.len() as u64;
    let mut archive = tar::Archive::new(Cursor::new(unpacked));
    for (i, entry) in archive.entries()?.enumerate() {
        ensure!(i < 4096, "too many archive entries");
        let mut entry = entry?;
        let path = entry.path_bytes();
        let raw = std::str::from_utf8(&path)?;
        let relative = raw
            .strip_prefix("package/")
            .context("invalid archive prefix")?;
        let kind = entry.header().entry_type();
        if kind.is_dir() && relative.is_empty() {
            continue;
        }
        let relative = if kind.is_dir() {
            relative.trim_end_matches('/')
        } else {
            relative
        };
        ensure!(
            relative.split('/').all(component),
            "unsupported archive path"
        );
        let dest = root.join(relative);
        if kind.is_dir() {
            fs::create_dir_all(dest)?;
            continue;
        }
        ensure!(kind.is_file(), "unsupported archive entry");
        fs::create_dir_all(dest.parent().context("missing parent")?)?;
        let mut out = fs::File::create_new(dest)?;
        std::io::copy(&mut entry, &mut out)?;
    }
    Ok(())
}

fn check_shape(v: &Value, leaf: bool) -> Result<()> {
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
        "dev",
        "peer",
        "hasInstallScript",
    ] {
        ensure!(v.get(field).is_none(), "unsupported {field}");
    }
    ensure!(
        v.get(if leaf {
            "dependencies"
        } else {
            "devDependencies"
        })
        .is_none(),
        "unsupported dependency graph"
    );
    Ok(())
}

fn main() -> Result<()> {
    ensure!(cfg!(unix), "currently Unix only");
    ensure!(std::env::args_os().len() == 1, "usage: zed-npm-ci");
    let output = Path::new("node_modules");
    ensure!(
        output
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "node_modules already exists"
    );
    let project = manifest(Path::new("package.json"))?;
    let lock = manifest(Path::new("package-lock.json"))?;
    ensure!(lock["lockfileVersion"] == 3, "requires npm lock v3");
    let packages = lock["packages"].as_object().context("missing packages")?;
    let root = packages.get("").context("missing lock root")?;
    check_shape(&project, false)?;
    check_shape(root, false)?;
    let deps = project["dependencies"]
        .as_object()
        .context("missing dependencies")?;
    ensure!(
        (1..=64).contains(&deps.len())
            && packages.len() == deps.len() + 1
            && project["dependencies"] == root["dependencies"],
        "lock drift or unsupported graph"
    );
    let stage = tempfile::Builder::new()
        .prefix(".zed-npm-")
        .tempdir_in(".")?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut remaining = 128 << 20;
    for (name, expected) in deps {
        let base = name.rsplit('/').next().context("package name")?;
        ensure!(
            component(base)
                && (name == base
                    || name
                        .strip_prefix('@')
                        .and_then(|s| s.split_once('/'))
                        .is_some_and(|(scope, n)| component(scope) && n == base)),
            "invalid package name"
        );
        let item = packages
            .get(&format!("node_modules/{name}"))
            .context("missing locked package")?;
        check_shape(item, true)?;
        ensure!(
            item.get("name").is_none_or(|n| n == name.as_str()),
            "lock identity mismatch"
        );
        let version = expected.as_str().context("expected version")?;
        let parsed = semver::Version::parse(version)?;
        ensure!(
            parsed.build.is_empty() && parsed.pre.is_empty() && item["version"] == version,
            "requires exact stable version"
        );
        let url = format!("https://registry.npmjs.org/{name}/-/{base}-{version}.tgz");
        ensure!(item["resolved"] == url, "unsupported source");
        let sri = item["integrity"]
            .as_str()
            .and_then(|s| s.strip_prefix("sha512-"))
            .context("requires SHA512 integrity")?;
        let digest = STANDARD.decode(sri)?;
        ensure!(digest.len() == 64, "invalid digest");
        let cache = Path::new(".zed/npm").join(format!("{}.tgz", hex::encode(&digest)));
        let data = if cache.try_exists()? {
            bounded(fs::File::open(cache)?, 8 << 20)?
        } else {
            ensure!(
                std::env::var_os("ZED_NPM_OFFLINE").is_none(),
                "offline cache miss"
            );
            let response = client.get(url).send()?;
            ensure!(
                response.status().as_u16() == 200,
                "registry download failed"
            );
            bounded(response, 8 << 20)?
        };
        ensure!(
            Sha512::digest(&data)[..] == digest[..],
            "integrity mismatch"
        );
        let dest = stage.path().join(name);
        extract(&data, &dest, &mut remaining)?;
        let installed = manifest(&dest.join("package.json"))?;
        check_shape(&installed, true)?;
        ensure!(
            installed["name"] == name.as_str() && installed["version"] == version,
            "artifact identity mismatch"
        );
    }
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
