//! Stage a direct native dependency in a private workspace before publication.
mod sparse;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

const LIMIT: u64 = 4 << 20;

pub fn edit_atto(spec: &str, add: bool) -> Result<()> {
    crate::atto_manifest::edit(spec, add)
}

pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    ensure!(meta.is_file(), "expected regular file {}", path.display());
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "oversize native input");
    Ok(Some(bytes))
}

pub(crate) fn prepare(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::NamedTempFile::new_in(".")?;
    file.write_all(bytes)?;
    if let Ok(meta) = path.symlink_metadata() {
        file.as_file().set_permissions(meta.permissions())?;
    }
    file.as_file().sync_all()?;
    Ok(file)
}

fn npm(raw: &[u8], old: Option<&[u8]>, name: &str, version: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    semver::Version::parse(version).context("expected an exact version, such as npm:ms@2.1.3")?;
    let mut doc: Value = serde_json::from_slice(raw)?;
    let original = doc.clone();
    let root = doc.as_object_mut().context("expected package object")?;
    ensure!(
        root.get("devDependencies")
            .and_then(|d| d.get(name))
            .is_none(),
        "already a development dependency"
    );
    let deps = root
        .entry("dependencies")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("invalid dependencies")?;
    ensure!(!deps.contains_key(name), "dependency already declared");
    deps.insert(name.into(), json!(version));
    let pins = crate::npm_ci::extend_lock(&original, &doc, old)?;
    let mut bytes = serde_json::to_vec_pretty(&doc)?;
    bytes.push(b'\n');
    ensure!(bytes.len() <= 1 << 20, "package.json too large");
    Ok((bytes, pins))
}

fn resolve(dir: &Path, kind: &str, raw: &[u8], name: &str, version: &str) -> Result<()> {
    let mut cmd = Command::new(if kind == "rust" { "cargo" } else { "go" });
    cmd.current_dir(dir)
        .env_remove("ZED_PKG_TOKEN")
        .env_remove("ZED_PKG_SUPABASE_KEY");
    let text = std::str::from_utf8(raw)?;
    if kind == "rust" {
        if let Some(mode) = std::env::var_os("ZED_CARGO_RESOLVER") {
            ensure!(
                mode == "native" || mode == "cargo",
                "unknown Cargo resolver"
            );
            if mode == "native" {
                return sparse::add(dir, text, name, version);
            }
        }
        ensure!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
                && !name.starts_with('-'),
            "invalid crate name"
        );
        let doc = text.parse::<toml::Table>()?;
        ensure!(
            doc.contains_key("package") && !doc.contains_key("workspace"),
            "expected standalone crate"
        );
        ensure!(
            doc.get("dependencies").and_then(|d| d.get(name)).is_none(),
            "dependency already declared"
        );
        fs::create_dir(dir.join("src"))?;
        fs::write(dir.join("src/main.rs"), "fn main() {}")?;
        cmd.arg("add").arg(format!("{name}@={version}"));
    } else {
        ensure!(
            name.contains('/')
                && name.split('/').all(|part| !part.is_empty()
                    && !part.starts_with(['.', '-'])
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
            "invalid module path"
        );
        ensure!(
            !text.split_whitespace().any(|word| word == name),
            "module already declared"
        );
        for line in text.lines() {
            let directive = line.split_whitespace().next().unwrap_or("");
            ensure!(
                !matches!(directive, "replace" | "exclude" | "retract" | "toolchain"),
                "unsupported Go directive"
            );
        }
        fs::write(
            dir.join("go.mod"),
            format!("{text}\nrequire {name} {version}\n"),
        )?;
        cmd.env("GOWORK", "off")
            .env("GOTOOLCHAIN", "local")
            .env("GOENV", "off")
            .env("GOFLAGS", "")
            .env("GOPROXY", "https://proxy.golang.org")
            .env("GONOPROXY", "none")
            .env("GOSUMDB", "sum.golang.org")
            .env("GONOSUMDB", "none")
            .args(["mod", "download"])
            .arg(format!("{name}@{version}"));
    }
    ensure!(cmd.status()?.success(), "native resolution failed");
    Ok(())
}

pub fn add(kind: &str, spec: &str) -> Result<()> {
    ensure!(cfg!(target_os = "linux"), "native add requires Linux");
    let (name, version) = spec.rsplit_once('@').context("expected name@version")?;
    ensure!(
        !name.is_empty() && name.len() <= 214,
        "invalid dependency name"
    );
    let (manifest, lock) = match kind {
        "npm" => ("package.json", "package-lock.json"),
        "rust" => ("Cargo.toml", "Cargo.lock"),
        "go" => ("go.mod", "go.sum"),
        _ => bail!("unknown native ecosystem"),
    };
    let manifest = Path::new(manifest);
    let lock = Path::new(lock);
    let original = read(manifest)?.context("missing native manifest")?;
    let old_lock = read(lock)?;
    let (updated, pins) = if kind == "npm" {
        npm(&original, old_lock.as_deref(), name, version)?
    } else {
        let triple = if kind == "go" {
            version.strip_prefix('v').context("expected Go vVERSION")?
        } else {
            version
        };
        let v = semver::Version::parse(triple)?;
        ensure!(
            v.pre.is_empty() && v.build.is_empty(),
            "expected stable version"
        );
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        fs::write(dir.join(manifest), &original)?;
        if let Some(bytes) = &old_lock {
            fs::write(dir.join(lock), bytes)?;
        }
        resolve(dir, kind, &original, name, version)?;
        (
            read(&dir.join(manifest))?.context("missing resolved manifest")?,
            read(&dir.join(lock))?.context("missing resolved pins")?,
        )
    };
    if kind == "go" {
        let sums = std::str::from_utf8(&pins)?;
        for suffix in ["", "/go.mod"] {
            let prefix = format!("{name} {version}{suffix} h1:");
            ensure!(
                sums.lines().any(|line| line.starts_with(&prefix)),
                "missing Go checksum"
            );
        }
    }
    ensure!(!pins.is_empty(), "empty native lock");
    let next = prepare(manifest, &updated)?;
    let pinned = prepare(lock, &pins)?;
    let backup = prepare(manifest, &original)?;
    ensure!(
        read(manifest)?.as_ref() == Some(&original) && read(lock)? == old_lock,
        "inputs changed during resolution"
    );
    next.persist(manifest)?;
    let result = if old_lock.is_some() {
        pinned.persist(lock)
    } else {
        pinned.persist_noclobber(lock)
    };
    if let Err(err) = result {
        backup.persist(manifest)?;
        return Err(err.into());
    }
    Ok(())
}
