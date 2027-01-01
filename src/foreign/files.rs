//! Files from the web: GitHub releases, CDNs, Artifactory and the like. Each is
//! one that the manifest names by its SHA-256.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};

use super::manifest::{Download, Downloads, platform_here};
use crate::pack::sha256_file;
use crate::store::Store;

const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Put the file for this platform into `folder`, which must be new.
pub(super) fn install(
    store: &Store,
    name: &str,
    downloads: &Downloads,
    folder: &Path,
) -> Result<()> {
    let here = platform_here();
    let download = downloads
        .get(&here)
        .or_else(|| downloads.get("any"))
        .with_context(|| {
            let known: Vec<_> = downloads.keys().map(String::as_str).collect();
            format!(
                "[files].{name} has nothing for {here}, only for {}",
                known.join(", ")
            )
        })?;
    let cached = fetch(store, download).with_context(|| format!("[files].{name}"))?;
    fs::create_dir_all(folder)?;
    if download.unpack {
        return crate::native_artifact_store::extract_native_archive(&cached, folder)
            .map(drop)
            .with_context(|| format!("unpacking [files].{name}"));
    }
    let target = folder.join(file_name(&download.url)?);
    fs::copy(&cached, &target)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if download.executable { 0o755 } else { 0o644 };
        fs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

/// The last part of the address. Loaders find a library by this name.
fn file_name(url: &str) -> Result<String> {
    let url = reqwest::Url::parse(url)?;
    let name = url.path().rsplit('/').next().unwrap_or_default();
    ensure!(
        !name.is_empty()
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c)),
        "the address must end in a plain file name"
    );
    Ok(name.to_owned())
}

fn fetch(store: &Store, download: &Download) -> Result<PathBuf> {
    let cached = store.cached_artifact(&download.sha256);
    if cached.is_file() && sha256_file(&cached)?.0 == download.sha256 {
        return Ok(cached);
    }
    let folder = cached.parent().context("the cache has a folder")?;
    fs::create_dir_all(folder)?;
    let url = reqwest::Url::parse(&download.url)?;
    let local = url.scheme() == "http";
    let client = reqwest::blocking::Client::builder()
        // Also for redirects.
        .https_only(!local)
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(30 * 60))
        .user_agent("zed-cli")
        .build()?;
    let request = client.get(url.clone());
    let request = match login(url.host_str().unwrap_or_default()) {
        Some((user, password)) => request.basic_auth(user, Some(password)),
        None => request,
    };
    let response = request
        .send()
        .with_context(|| format!("downloading {url}"))?;
    ensure!(
        response.status().is_success(),
        "{url} answered {}",
        response.status()
    );
    let staged = tempfile::NamedTempFile::new_in(folder)?;
    let size = std::io::copy(&mut response.take(MAX_BYTES + 1), &mut staged.as_file())
        .with_context(|| format!("downloading {url}"))?;
    ensure!(size <= MAX_BYTES, "{url} is larger than 2 GiB");
    let (actual, _) = sha256_file(staged.path())?;
    if actual != download.sha256 {
        bail!(
            "{url} has the SHA-256 {actual}, not {}; nothing was installed",
            download.sha256
        );
    }
    staged.persist(&cached)?;
    Ok(cached)
}

/// The login for a private host, from the file that curl, pip and Go use too.
fn login(host: &str) -> Option<(String, String)> {
    let path = match std::env::var_os("NETRC") {
        Some(path) => PathBuf::from(path),
        None => dirs::home_dir()?.join(".netrc"),
    };
    netrc_login(&fs::read_to_string(path).ok()?, host)
}

fn netrc_login(text: &str, host: &str) -> Option<(String, String)> {
    let words: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace)
        .collect();
    let entry: Vec<(&str, Option<&str>)> = netrc_fields(&words)
        .skip_while(|field| *field != ("machine", Some(host)))
        .skip(1)
        .take_while(|(name, _)| !["machine", "default"].contains(name))
        .collect();
    let value = |wanted: &str| {
        let (_, value) = entry.iter().find(|(name, _)| *name == wanted)?;
        value.map(str::to_owned)
    };
    Some((value("login")?, value("password")?))
}

/// Each word that names something, with its value, so that a password such as
/// `machine` is not taken for a name.
fn netrc_fields<'a>(words: &'a [&'a str]) -> impl Iterator<Item = (&'a str, Option<&'a str>)> {
    std::iter::successors(Some(words), |rest| {
        let has_value = rest
            .first()
            .is_some_and(|name| ["machine", "login", "password", "account"].contains(name));
        rest.get(if has_value { 2 } else { 1 }..)
    })
    .filter_map(|rest| Some((*rest.first()?, rest.get(1).copied())))
}

#[cfg(test)]
mod tests;
