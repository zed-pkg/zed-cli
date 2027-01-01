//! Files from the web: GitHub releases, CDNs, Artifactory and the like. Each is
//! one that the manifest names by its SHA-256.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use super::manifest::{Download, Downloads, platform_here};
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
    if cached.is_file() && sha256(fs::File::open(&cached)?)? == download.sha256 {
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
    let mut request = client.get(url.clone());
    if let Some((user, password)) = login(url.host_str().unwrap_or_default()) {
        request = request.basic_auth(user, Some(password));
    }
    let response = request
        .send()
        .with_context(|| format!("downloading {url}"))?;
    ensure!(
        response.status().is_success(),
        "{url} answered {}",
        response.status()
    );
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    let size = std::io::copy(&mut response.take(MAX_BYTES + 1), &mut staged)
        .with_context(|| format!("downloading {url}"))?;
    ensure!(size <= MAX_BYTES, "{url} is larger than 2 GiB");
    staged.flush()?;
    let actual = sha256(fs::File::open(staged.path())?)?;
    if actual != download.sha256 {
        bail!(
            "{url} has the SHA-256 {actual}, not {}; nothing was installed",
            download.sha256
        );
    }
    staged.persist(&cached)?;
    Ok(cached)
}

fn sha256(mut file: impl Read) -> Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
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
    let mut words = text
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .flat_map(str::split_whitespace);
    let (mut here, mut user, mut password) = (false, None, None);
    while let Some(word) = words.next() {
        match word {
            "machine" | "default" => {
                if here {
                    break;
                }
                here = word == "machine" && words.next() == Some(host);
            }
            "login" => {
                let value = words.next();
                user = if here { value } else { user };
            }
            "password" => {
                let value = words.next();
                password = if here { value } else { password };
            }
            _ => {}
        }
    }
    Some((user?.to_owned(), password?.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_goes_only_to_its_own_host() {
        let text = "# work\nmachine a.example login me password one\nmachine b.example\n  login you\n  password two\ndefault login any password three\n";
        let found = |host| netrc_login(text, host);
        assert_eq!(found("a.example"), Some(("me".into(), "one".into())));
        assert_eq!(found("b.example"), Some(("you".into(), "two".into())));
        assert_eq!(found("c.example"), None);
        assert_eq!(found("example"), None);
    }

    #[test]
    fn a_file_keeps_a_plain_name() {
        assert_eq!(
            file_name("https://x.example/v1/libfoo.so.2?download=1").unwrap(),
            "libfoo.so.2"
        );
        for url in [
            "https://x.example/",
            "https://x.example/.bashrc",
            "https://x.example/a%2Fb",
        ] {
            assert!(file_name(url).is_err(), "{url}");
        }
    }
}
