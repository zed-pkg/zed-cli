use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
mod archive;
mod cache;
mod graph;
mod resolve;
mod workspace;
pub use resolve::generate_lock;

use serde_json::Value;

use std::{fs, io::Read, path::Path, time::Duration};

fn bounded(input: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "input too large");
    Ok(data)
}

fn manifest(path: &Path) -> Result<Value> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, open};
        fs::File::from(open(
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
    };
    #[cfg(not(unix))]
    let file = fs::File::open(path)?;
    ensure!(file.metadata()?.is_file(), "nonregular manifest");
    let v: Value = serde_json::from_slice(&bounded(file, 1 << 20)?)?;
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

fn check_root(v: &Value) -> Result<()> {
    ensure!(
        v.get("peerDependencies").is_none(),
        "unsupported root peerDependencies"
    );
    check_shape(v)
}

fn check_shape(v: &Value) -> Result<()> {
    for field in [
        "peerDependenciesMeta",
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
    let mut lock = manifest(Path::new("package-lock.json"))?;
    let workspace = workspace::load(&project)?;
    let shared = workspace
        .as_ref()
        .map(|w| w.project(&mut lock))
        .transpose()?;
    let registry = if workspace
        .as_ref()
        .is_some_and(workspace::Workspace::local_only)
    {
        Default::default()
    } else {
        graph::plan(shared.as_ref().unwrap_or(&project), &lock)?
    };
    let plan = registry
        .into_iter()
        .map(|(slot, pkg)| {
            let source = verified_source(&pkg)?;
            Ok((slot, pkg, source))
        })
        .collect::<Result<Vec<_>>>()?;
    let stage = tempfile::Builder::new()
        .prefix(".zed-npm-")
        .tempdir_in(".")?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    plan.into_iter()
        .try_fold(128 << 20, |remaining, (slot, pkg, source)| {
            let path = slot.strip_prefix("node_modules/").context("invalid slot")?;
            stage_package(&client, &stage.path().join(path), remaining, pkg, source)
        })?;
    if let Some(ws) = &workspace {
        ensure!(
            workspace::load(&manifest(Path::new("package.json"))?)?.as_ref() == Some(ws),
            "workspace changed during install"
        );
        ws.links(stage.path())?;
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
fn stage_package(
    client: &reqwest::blocking::Client,
    dest: &Path,
    remaining: u64,
    pkg: graph::Package<'_>,
    (url, digest): (String, Vec<u8>),
) -> Result<u64> {
    let graph::Package {
        name,
        version,
        item,
    } = pkg;
    let data = cache::acquire(&url, &digest, client)?;
    let left = archive::extract(&data, dest, remaining)?;
    let installed = manifest(&dest.join("package.json"))?;
    check_shape(&installed)?;
    ensure!(
        installed.get("dependencies") == item.get("dependencies"),
        "artifact dependency drift"
    );
    ensure!(
        installed.get("peerDependencies") == item.get("peerDependencies"),
        "artifact peer dependency drift"
    );
    ensure!(
        installed["name"] == name && installed["version"] == version,
        "artifact identity mismatch"
    );
    Ok(left)
}

fn verified_source(pkg: &graph::Package<'_>) -> Result<(String, Vec<u8>)> {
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
    Ok((url, digest))
}

// Extension is allowed only when the previous graph matched the project and
// no existing package entry, including source and integrity, would change.
pub(crate) fn extend_lock(
    original: &Value,
    project: &mut Value,
    old: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let auto = match std::env::var_os("ZED_NPM_AUTO_PEERS") {
        None => false,
        Some(value) if value == "1" => true,
        Some(value) if value == "0" => false,
        Some(_) => anyhow::bail!("expected ZED_NPM_AUTO_PEERS=0 or 1"),
    };
    let Some(bytes) = old else {
        return resolve::verify(project, auto);
    };
    let previous: Value = serde_json::from_slice(bytes)?;
    graph::plan(original, &previous)?;
    let pins = resolve::verify(project, auto)?;
    let next: Value = serde_json::from_slice(&pins)?;
    let mut projected = next.clone();
    let entries = projected["packages"]
        .as_object_mut()
        .context("missing packages")?;
    entries.retain(|key, _| previous["packages"].get(key).is_some());
    let root = entries
        .get_mut("")
        .context("missing root")?
        .as_object_mut()
        .context("invalid root")?;
    match original.get("dependencies") {
        Some(deps) => {
            root.insert("dependencies".into(), deps.clone());
        }
        None => {
            root.remove("dependencies");
        }
    }
    ensure!(
        previous == projected,
        "refusing to change existing npm pins or metadata"
    );
    Ok(pins)
}
