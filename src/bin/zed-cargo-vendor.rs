//! Materialize Cargo.lock v3/v4 registry entries for an offline Cargo build.
//! Linux. Only explicit --install-bin invokes Cargo on a trusted workspace.
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Read},
    path::Path,
    time::Duration,
};

const REGISTRY: &str = "registry+https://github.com/rust-lang/crates.io-index";
const LIMIT: u64 = 16 << 20;

fn regular(path: &Path) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32);
    }
    let f = opts.open(path)?;
    ensure!(f.metadata()?.is_file(), "regular input required");
    Ok(f)
}

fn bounded(input: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "size limit");
    Ok(bytes)
}

fn text<'a>(v: &'a toml::Value, key: &str) -> Result<&'a str> {
    v.get(key)
        .and_then(toml::Value::as_str)
        .with_context(|| format!("missing {key}"))
}

fn plan(lock: &str) -> Result<BTreeMap<String, (String, String, String)>> {
    let doc = lock.parse::<toml::Table>()?;
    ensure!(
        matches!(
            doc.get("version").and_then(toml::Value::as_integer),
            Some(3 | 4)
        ),
        "expected Cargo.lock v3/v4"
    );
    let packages = doc
        .get("package")
        .and_then(toml::Value::as_array)
        .context("missing packages")?;
    let mut plan = BTreeMap::new();
    for p in packages {
        let name = text(p, "name")?;
        let version = text(p, "version")?;
        if p.get("source").is_none() {
            ensure!(p.get("checksum").is_none(), "unexpected local checksum");
            continue;
        }
        ensure!(text(p, "source")? == REGISTRY, "unsupported source");
        ensure!(
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "invalid crate name"
        );
        ensure!(version.len() <= 128, "version too long");
        semver::Version::parse(version)?;
        let checksum = text(p, "checksum")?;
        ensure!(
            checksum.len() == 64
                && checksum
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid checksum"
        );
        ensure!(
            plan.insert(
                format!("{name}-{version}"),
                (name.to_owned(), version.to_owned(), checksum.to_owned())
            )
            .is_none(),
            "duplicate package"
        );
    }
    ensure!((1..=512).contains(&plan.len()), "unsupported package count");
    Ok(plan)
}

fn unpack(
    bytes: &[u8],
    root: &Path,
    slot: &str,
    budget: &mut u64,
) -> Result<BTreeMap<String, String>> {
    let raw = bounded(GzDecoder::new(bytes), (*budget).min(64 << 20))?;
    *budget -= raw.len() as u64;
    let mut files = BTreeMap::new();
    let prefix = format!("{slot}/");
    for (i, entry) in tar::Archive::new(Cursor::new(raw)).entries()?.enumerate() {
        ensure!(i < 8192, "too many entries");
        let mut entry = entry?;
        ensure!(
            entry.header().entry_type().is_file(),
            "expected regular file"
        );
        let raw_path = entry.path_bytes();
        let path = std::str::from_utf8(&raw_path)?
            .strip_prefix(&prefix)
            .context("bad prefix")?
            .to_owned();
        ensure!(
            path.len() <= 1024
                && !path.contains('\\')
                && !path.chars().any(char::is_control)
                && path
                    .split('/')
                    .all(|s| !matches!(s, "" | "." | ".." | ".git" | ".cargo-checksum.json")),
            "invalid archive path"
        );
        let dest = root.join(&path);
        fs::create_dir_all(dest.parent().context("missing directory")?)?;
        let data = bounded(&mut entry, 64 << 20)?;
        std::io::Write::write_all(&mut fs::File::create_new(dest)?, &data)?;
        files.insert(path, hex::encode(Sha256::digest(data)));
    }
    Ok(files)
}

fn main() -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "Linux only");
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let bin = match args.as_slice() {
        [] => None,
        [flag, name] if flag == "--install-bin" => {
            let name = name.to_str().context("invalid binary name")?;
            ensure!(
                !name.is_empty()
                    && name.len() <= 128
                    && !name.starts_with('-')
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "invalid binary name"
            );
            Some(name)
        }
        _ => anyhow::bail!("usage: zed-cargo-vendor [--install-bin NAME]"),
    };
    let output = Path::new(if bin.is_some() {
        "zed-rust-bin"
    } else {
        "zed-vendor"
    });
    ensure!(
        output
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound),
        "destination exists"
    );
    let lock = bounded(regular(Path::new("Cargo.lock"))?, 4 << 20)?;
    let plan = plan(std::str::from_utf8(&lock)?)?;
    let stage = tempfile::Builder::new()
        .prefix(".zed-crates-")
        .tempdir_in(".")?;
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut budget = 512 << 20;
    for (slot, (name, version, checksum)) in plan {
        let bytes = if let Some(cache) = std::env::var_os("ZED_CRATE_DIR") {
            let path = Path::new(&cache).join(format!("{slot}.crate"));
            ensure!(path.symlink_metadata()?.is_file(), "invalid local archive");
            bounded(regular(&path)?, LIMIT)?
        } else {
            let url = format!("https://static.crates.io/crates/{name}/{slot}.crate");
            let response = client.get(url).send()?;
            ensure!(response.status().as_u16() == 200, "crate download failed");
            bounded(response, LIMIT)?
        };
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == checksum,
            "checksum mismatch"
        );
        let root = stage.path().join(&slot);
        let files = unpack(&bytes, &root, &slot, &mut budget)?;
        let manifest = fs::read_to_string(root.join("Cargo.toml"))?.parse::<toml::Table>()?;
        let p = manifest.get("package").context("missing package")?;
        ensure!(
            text(p, "name")? == name && text(p, "version")? == version,
            "identity mismatch"
        );
        fs::write(
            root.join(".cargo-checksum.json"),
            serde_json::to_vec(&serde_json::json!({"files":files,"package":checksum}))?,
        )?;
    }
    ensure!(
        bounded(regular(Path::new("Cargo.lock"))?, 4 << 20)? == lock,
        "lock changed"
    );
    let stage = if let Some(name) = bin {
        let installed = install_bin(name, stage.path())?;
        ensure!(
            bounded(regular(Path::new("Cargo.lock"))?, 4 << 20)? == lock,
            "lock changed during build"
        );
        installed
    } else {
        stage
    };
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        stage.path(),
        rustix::fs::CWD,
        output,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    Ok(())
}

// Cargo's frozen mode controls dependency acquisition. The workspace,
// compiler, Cargo configuration and build scripts must still be trusted.
fn install_bin(name: &str, vendor: &Path) -> Result<tempfile::TempDir> {
    let work = tempfile::tempdir()?;
    let target = work.path().join("target");
    let vendor = vendor.canonicalize()?;
    let directory = toml::Value::String(vendor.to_str().context("non-UTF8 vendor path")?.into());
    let status = std::process::Command::new("cargo")
        .env("CARGO_HOME", work.path().join("cargo"))
        .env("CARGO_NET_OFFLINE", "true")
        .arg("--config")
        .arg("source.crates-io.replace-with='zed'")
        .arg("--config")
        .arg(format!("source.zed.directory={directory}"))
        .args([
            "build",
            "--frozen",
            "--release",
            "--bin",
            name,
            "--target-dir",
        ])
        .arg(&target)
        .status()?;
    ensure!(status.success(), "offline Cargo build failed");
    let path = target.join("release").join(name);
    let mut binary = regular(&path)?;
    let stage = tempfile::Builder::new()
        .prefix(".zed-install-")
        .tempdir_in(".")?;
    let mut dest = fs::File::create_new(stage.path().join(name))?;
    std::io::copy(&mut binary, &mut dest)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        dest.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    Ok(stage)
}
