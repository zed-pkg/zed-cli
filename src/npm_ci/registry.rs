//! The public npm registry: package lists and archives.
use super::config::Config;
use super::plan::Package;
use super::{bounded, cache, parallel};
use anyhow::{Context, Result, bail, ensure};
use reqwest::blocking::{Client, ClientBuilder, Response};
use reqwest::{Certificate, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

const LISTING_LIMIT: u64 = 256 << 20;
const TRIES: u32 = 4;

/// What the registry knows about all versions of a package.
#[derive(Deserialize)]
pub(super) struct Listing {
    name: String,
    #[serde(default, rename = "dist-tags")]
    pub tags: BTreeMap<String, String>,
    #[serde(default)]
    pub versions: BTreeMap<String, Box<RawValue>>,
}

impl Listing {
    pub(super) fn version(&self, version: &str) -> Result<Value> {
        let raw = self.versions.get(version).context("missing version")?;
        let item: Value = serde_json::from_str(raw.get())?;
        ensure!(
            item["name"] == self.name.as_str() && item["version"] == version,
            "the registry describes another package as {} {version}",
            self.name
        );
        Ok(item)
    }
}

/// Package lists by name. None when the registry has no such package.
pub(super) trait Listings {
    fn get(&self, name: &str) -> Result<Option<Arc<Listing>>>;
    /// Get several at once, so that later calls are quick.
    fn prepare(&self, names: &[String]);
    fn archive(&self, package: &Package) -> Result<Vec<u8>>;
    fn legacy_peers(&self) -> bool;
}

pub(super) struct Registry {
    client: Client,
    config: Config,
    listings: Mutex<BTreeMap<String, Option<Arc<Listing>>>>,
}

/// Networks that inspect traffic need their own certificate. npm users name it
/// in `NODE_EXTRA_CA_CERTS`, because Node reads it from there.
fn extra_certificates() -> Result<Vec<Certificate>> {
    let Some(path) = std::env::var_os("NODE_EXTRA_CA_CERTS").filter(|path| !path.is_empty()) else {
        return Ok(Vec::new());
    };
    let read = || -> Result<Vec<Certificate>> {
        let data = std::fs::read(&path)?;
        Ok(Certificate::from_pem_bundle(&data)?)
    };
    read().with_context(|| format!("NODE_EXTRA_CA_CERTS: {}", path.display()))
}

fn client() -> Result<Client> {
    let builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(600));
    let builder = extra_certificates()?
        .into_iter()
        .fold(builder, ClientBuilder::add_root_certificate);
    Ok(builder.build()?)
}

/// Try again when the connection or the server fails, but not when the answer
/// is no.
pub(super) fn get(client: &Client, url: &str, accept: &str, max: u64) -> Result<Option<Vec<u8>>> {
    let attempt = || -> Result<Result<Response, StatusCode>> {
        let response = client.get(url).header("Accept", accept).send()?;
        let status = response.status();
        Ok(if status == StatusCode::OK {
            Ok(response)
        } else {
            Err(status)
        })
    };
    let mut last = anyhow::anyhow!("no answer");
    for try_number in 0..TRIES {
        if try_number > 0 {
            std::thread::sleep(Duration::from_millis(500 << try_number));
        }
        match attempt() {
            Ok(Ok(response)) => match bounded(response, max) {
                Ok(data) => return Ok(Some(data)),
                Err(error) => last = error,
            },
            Ok(Err(StatusCode::NOT_FOUND)) => return Ok(None),
            Ok(Err(status)) if status.is_server_error() || status.as_u16() == 429 => {
                last = anyhow::anyhow!("the registry answered {status}");
            }
            Ok(Err(status)) => bail!("the registry answered {status} for {url}"),
            Err(error) => last = error,
        }
    }
    Err(last.context(format!("getting {url}")))
}

impl Registry {
    /// For archives that a lock names.
    pub(super) fn for_downloads() -> Result<Self> {
        Ok(Self {
            client: client()?,
            config: Config::default(),
            listings: Mutex::default(),
        })
    }

    /// For looking up versions, which follows the user's npm settings.
    pub(super) fn online() -> Result<Self> {
        ensure!(
            std::env::var_os("ZED_NPM_OFFLINE").is_none(),
            "lock generation requires registry access"
        );
        let config = Config::load()?;
        config.check()?;
        Ok(Self {
            client: client()?,
            config,
            listings: Mutex::default(),
        })
    }

    fn fetch(&self, name: &str) -> Result<Option<Listing>> {
        ensure!(super::valid_name(name), "invalid package name");
        self.config.check_package(name)?;
        let url = format!("https://registry.npmjs.org/{}", name.replace('/', "%2F"));
        let accept = "application/vnd.npm.install-v1+json";
        let Some(data) = get(&self.client, &url, accept, LISTING_LIMIT)? else {
            return Ok(None);
        };
        let listing: Listing = serde_json::from_slice(&data)
            .with_context(|| format!("reading the versions of {name}"))?;
        ensure!(
            listing.name == name,
            "the registry answered with another package than {name}"
        );
        Ok(Some(listing))
    }

    fn known(&self, name: &str) -> Option<Option<Arc<Listing>>> {
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }
}

impl Listings for Registry {
    fn get(&self, name: &str) -> Result<Option<Arc<Listing>>> {
        if let Some(known) = self.known(name) {
            return Ok(known);
        }
        let listing = self.fetch(name)?.map(Arc::new);
        self.listings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), listing.clone());
        Ok(listing)
    }

    fn prepare(&self, names: &[String]) {
        // `get` reports the error of a package that is really needed.
        let _ = parallel(names, |name| {
            let _ = self.get(name);
            Ok(())
        });
    }

    fn archive(&self, package: &Package) -> Result<Vec<u8>> {
        cache::acquire(&package.source, &self.client)
    }

    fn legacy_peers(&self) -> bool {
        self.config.legacy_peers()
    }
}
