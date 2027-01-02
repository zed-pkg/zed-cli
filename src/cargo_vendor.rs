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

// Hold directory descriptors across downloads so path replacement cannot
// redirect publication. The vendor command already requires Linux.
#[cfg(target_os = "linux")]
struct SharedCache(fs::File);

#[cfg(target_os = "linux")]
impl SharedCache {
    fn open(path: &Path) -> Result<Self> {
        use rustix::fs::{Mode, OFlags, mkdirat, openat};
        use std::{os::unix::fs::MetadataExt, path::Component};
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        ensure!(
            path.is_absolute(),
            "ZED_NATIVE_CACHE requires an absolute path"
        );
        let mut dir = fs::File::open("/")?;
        for part in path.components() {
            match part {
                Component::RootDir => continue,
                Component::Normal(name) => {
                    dir = fs::File::from(openat(&dir, name, flags, Mode::empty())?)
                }
                _ => anyhow::bail!("invalid cache directory"),
            }
        }
        // Compare with the kernel-owned current process directory.
        let owner = fs::metadata("/proc/self")?.uid();
        let private = |dir: &fs::File| -> Result<()> {
            let meta = dir.metadata()?;
            ensure!(
                meta.uid() == owner && meta.mode() & 0o077 == 0,
                "cache directory must be private and user-owned"
            );
            Ok(())
        };
        private(&dir)?;
        match mkdirat(&dir, "cargo", Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => (),
            Err(e) => return Err(e.into()),
        }
        let child = fs::File::from(openat(&dir, "cargo", flags, Mode::empty())?);
        private(&child)?;
        Ok(Self(child))
    }

    fn directory(&self) -> std::path::PathBuf {
        use std::os::fd::AsRawFd;
        format!("/proc/self/fd/{}", self.0.as_raw_fd()).into()
    }

    fn read(&self, checksum: &str) -> Result<Option<Vec<u8>>> {
        let path = self.directory().join(format!("{checksum}.crate"));
        match path.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_file(), "invalid cache entry"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let bytes = bounded(regular(&path)?, LIMIT)?;
        ensure!(
            hex::encode(Sha256::digest(&bytes)) == checksum,
            "cache checksum mismatch"
        );
        Ok(Some(bytes))
    }

    fn publish(&self, checksum: &str, bytes: &[u8]) -> Result<()> {
        use std::io::Write;
        let dir = self.directory();
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(bytes)?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(dir.join(format!("{checksum}.crate"))) {
            Ok(_) => self.0.sync_all()?,
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.read(checksum)?.context("cache winner disappeared")?;
            }
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}

pub fn install(bin: Option<&str>) -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "Linux only");
    if let Some(name) = bin {
        ensure!(
            !name.is_empty()
                && name.len() <= 128
                && !name.starts_with('-')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "invalid binary name"
        );
    }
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
    #[cfg(target_os = "linux")]
    let shared = std::env::var_os("ZED_NATIVE_CACHE")
        .map(|p| SharedCache::open(Path::new(&p)))
        .transpose()?;
    let mut budget = 512 << 20;
    for (slot, (name, version, checksum)) in plan {
        #[cfg(target_os = "linux")]
        let hit = shared
            .as_ref()
            .map(|c| c.read(&checksum))
            .transpose()?
            .flatten();
        #[cfg(not(target_os = "linux"))]
        let hit: Option<Vec<u8>> = None;
        #[cfg(target_os = "linux")]
        let miss = hit.is_none();
        let bytes = if let Some(data) = hit {
            data
        } else if let Some(cache) = std::env::var_os("ZED_CRATE_DIR") {
            let path = Path::new(&cache).join(format!("{slot}.crate"));
            ensure!(path.symlink_metadata()?.is_file(), "invalid local archive");
            bounded(regular(&path)?, LIMIT)?
        } else {
            ensure!(
                std::env::var_os("ZED_CRATE_OFFLINE").is_none(),
                "offline crate cache miss"
            );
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
        #[cfg(target_os = "linux")]
        if miss && let Some(cache) = &shared {
            cache.publish(&checksum, &bytes)?;
        }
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
    let mut cargo = std::process::Command::new("cargo");
    let status = crate::child_env::without_zed_secrets(&mut cargo)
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
