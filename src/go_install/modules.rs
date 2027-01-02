//! Get the modules, verify them, and lay them out as a file proxy for Go.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

use super::cache::Cache;
use super::checksum::{archive_sum, manifest_sum, verify_archive, verify_manifest};
use super::files::bounded;
use super::manifest::parse_manifest;
use super::selection::{MainModules, select_versions};
use super::version::Pin;
use super::{Inputs, MIB, contains_package};

const PROXY: &str = "https://proxy.golang.org/";
const MAX_TOTAL: u64 = 64 * MIB;
const MAX_ARCHIVE: u64 = 16 * MIB;

pub(super) struct Modules {
    /// The folder with the verified modules, in the layout of a Go proxy.
    pub(super) proxy: PathBuf,
    pub(super) selected: BTreeMap<String, Pin>,
}

pub(super) fn restore(
    directory: &Path,
    inputs: &Inputs,
    cache: Cache,
    offline: bool,
    command: Option<&str>,
    output: &mut dyn Write,
) -> Result<Modules> {
    let proxy = directory.join("proxy");
    with_source(Source::new(cache, offline)?, |source| {
        let main = MainModules {
            name: &inputs.name,
            members: &inputs.members,
            excluded: &inputs.excluded,
        };
        let selected = select_versions(&main, &inputs.requirements, |path, pin| {
            load_manifest(source, &proxy, inputs, path, pin)
        })?;
        if let Some(command) = command {
            ensure_owner(&selected, &inputs.direct, command)?;
        }
        ensure!(
            selected
                .iter()
                .all(|(path, pin)| archive_sum(&inputs.sums, path, pin).is_some()),
            "missing selected archive pin"
        );
        for (path, pin) in &selected {
            load_archive(source, &proxy, inputs, path, pin)?;
            writeln!(output, "verified {path}@{pin}")?;
        }
        Ok(selected)
    })
    .map(|selected| Modules { proxy, selected })
}

fn with_source<T>(mut source: Source, run: impl FnOnce(&mut Source) -> Result<T>) -> Result<T> {
    run(&mut source)
}

/// The command has to come from the version that the project itself requires.
fn ensure_owner(
    selected: &BTreeMap<String, Pin>,
    direct: &BTreeMap<String, Pin>,
    command: &str,
) -> Result<()> {
    let owners = selected
        .iter()
        .filter(|(path, _)| contains_package(path, command))
        .collect::<Vec<_>>();
    ensure!(
        matches!(owners[..], [(path, pin)] if direct.get(path) == Some(pin)),
        "ambiguous or upgraded command owner"
    );
    Ok(())
}

fn load_manifest(
    source: &mut Source,
    proxy: &Path,
    inputs: &Inputs,
    path: &str,
    pin: &Pin,
) -> Result<BTreeMap<String, Pin>> {
    // Before a download, which would be useless without the hash.
    ensure!(
        manifest_sum(&inputs.sums, path, pin).is_some(),
        "missing transitive go.mod pin"
    );
    let found = source.get(path, pin, ".mod", MIB)?;
    verify_manifest(path, pin, &found.data, &inputs.sums)?;
    let manifest = parse_manifest(&found.data)?;
    ensure!(manifest.name == path, "mismatched module identity");
    write_proxy_file(proxy, path, pin, ".mod", &found.data)?;
    let info = serde_json::json!({ "Version": pin.to_string() });
    write_proxy_file(proxy, path, pin, ".info", info.to_string().as_bytes())?;
    source.keep(&found)?;
    Ok(manifest.requirements)
}

fn load_archive(
    source: &mut Source,
    proxy: &Path,
    inputs: &Inputs,
    path: &str,
    pin: &Pin,
) -> Result<()> {
    let found = source.get(path, pin, ".zip", MAX_ARCHIVE)?;
    let manifest = std::fs::read(proxy.join(proxy_path(path, pin, ".mod")))?;
    verify_archive(path, pin, &manifest, &found.data, &inputs.sums)
        .with_context(|| format!("{path}@{pin}"))?;
    source.keep(&found)?;
    write_proxy_file(proxy, path, pin, ".zip", &found.data)
}

fn write_proxy_file(
    proxy: &Path,
    path: &str,
    pin: &Pin,
    extension: &str,
    data: &[u8],
) -> Result<()> {
    let file = proxy.join(proxy_path(path, pin, extension));
    let folder = file.parent().context("proxy file without a folder")?;
    std::fs::create_dir_all(folder)?;
    std::fs::write(&file, data).with_context(|| format!("writing {}", file.display()))
}

/// Go writes an upper-case letter as `!` and the lower-case one, for file
/// systems that don't tell them apart.
fn proxy_path(path: &str, pin: &Pin, extension: &str) -> String {
    let escaped = path
        .chars()
        .flat_map(|character| {
            character
                .is_ascii_uppercase()
                .then_some('!')
                .into_iter()
                .chain([character.to_ascii_lowercase()])
        })
        .collect::<String>();
    format!("{escaped}/@v/{pin}{extension}")
}

struct Found {
    key: String,
    data: Vec<u8>,
    downloaded: bool,
}

/// The cache, and the public proxy unless working offline.
struct Source {
    cache: Cache,
    client: Option<Client>,
    remaining: u64,
}

impl Source {
    fn new(cache: Cache, offline: bool) -> Result<Self> {
        let client = (!offline)
            .then(|| {
                Client::builder()
                    .user_agent(concat!("zed-cli/", env!("CARGO_PKG_VERSION")))
                    .redirect(reqwest::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(30))
                    .timeout(Duration::from_secs(5 * 60))
                    .build()
            })
            .transpose()?;
        Ok(Self {
            cache,
            client,
            remaining: MAX_TOTAL,
        })
    }

    /// Not verified yet.
    fn get(&mut self, path: &str, pin: &Pin, extension: &str, limit: u64) -> Result<Found> {
        let url = format!("{PROXY}{}", proxy_path(path, pin, extension));
        let key = hex::encode(Sha256::digest(&url));
        let limit = limit.min(self.remaining);
        let cached = if self.client.is_none() || self.cache.is_shared() {
            self.cache.read(&key, limit)?
        } else {
            None
        };
        let downloaded = cached.is_none();
        let data = match (cached, &self.client) {
            (Some(data), _) => data,
            (None, Some(client)) => download(client, &url, limit)?,
            (None, None) => bail!("offline cache miss: {path}@{pin}{extension}"),
        };
        self.remaining -= data.len() as u64;
        Ok(Found {
            key,
            data,
            downloaded,
        })
    }

    /// Keep a verified download.
    fn keep(&self, found: &Found) -> Result<()> {
        if found.downloaded {
            self.cache.publish(&found.key, &found.data)?;
        }
        Ok(())
    }
}

fn download(client: &Client, url: &str, limit: u64) -> Result<Vec<u8>> {
    let response = client
        .get(url)
        .send()
        .with_context(|| format!("downloading {url}"))?;
    let status = response.status();
    ensure!(!status.is_redirection(), "proxy redirect unsupported");
    ensure!(status.as_u16() == 200, "proxy error: {status} for {url}");
    bounded(response, limit).with_context(|| format!("downloading {url}"))
}
