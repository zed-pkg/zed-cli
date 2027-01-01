//! Opt-in, registry-only pseudonym. Never reuse publishing or account keys.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, ensure};
use ed25519_dalek::{Signer, SigningKey};
use rand_core::{OsRng, RngCore};
use reqwest::Url;

fn load_or_create(dir: &Path) -> Result<SigningKey> {
    fs::create_dir_all(dir)?;
    let path = dir.join("download-v1.key");
    if !path.try_exists()? {
        let mut seed = [0u8; 32];
        OsRng
            .try_fill_bytes(&mut seed)
            .map_err(|_| anyhow::anyhow!("no entropy"))?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&seed)?;
        file.as_file().sync_all()?;
        if let Err(error) = file.persist_noclobber(&path) {
            ensure!(error.error.kind() == std::io::ErrorKind::AlreadyExists);
        }
    }
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() == 32);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(meta.permissions().mode() & 0o077 == 0);
    }
    let seed: [u8; 32] = fs::read(path)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid key"))?;
    Ok(SigningKey::from_bytes(&seed))
}

fn eligible(url: &Url) -> bool {
    matches!(
        url.origin().ascii_serialization().as_str(),
        "https://registry.zpkg.net" | "https://cdn.zpkg.net" | "https://zpkg.net"
    ) && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.path().starts_with("/v1/artifacts/") || url.path().starts_with("/artifacts/"))
}

fn signed(key: &SigningKey, url: &Url, time: u64) -> String {
    let origin = url.origin().ascii_serialization();
    let message = format!("zpkg-download-v1\n{time}\nGET\n{origin}\n{}", url.path());
    let public = hex::encode(key.verifying_key().as_bytes());
    let signature = hex::encode(key.sign(message.as_bytes()).to_bytes());
    format!("v1.{time}.{public}.{signature}")
}

pub(crate) fn proof(url: &Url) -> Option<String> {
    if !eligible(url) || std::env::var("ZPKG_DOWNLOAD_IDENTITY").as_deref() != Ok("1") {
        return None;
    }
    let dir = crate::config::default_zed_home().ok()?.join("identity");
    let key = load_or_create(&dir).ok()?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(signed(&key, url, time))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_and_origin_scoped() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let key = load_or_create(dir.path())?;
        assert_eq!(
            key.verifying_key(),
            load_or_create(dir.path())?.verifying_key()
        );
        for url in [
            "https://cdn.zpkg.net.evil.test/artifacts/a",
            "http://cdn.zpkg.net/artifacts/a",
            "https://cdn.zpkg.net:8080/artifacts/a",
            "https://cdn.zpkg.net/artifacts/a?secret=value",
        ] {
            assert!(!eligible(&Url::parse(url)?));
        }
        let url = Url::parse("https://registry.zpkg.net/v1/artifacts/a")?;
        assert!(eligible(&url));
        assert_eq!(
            signed(&SigningKey::from_bytes(&[7; 32]), &url, 1800000000),
            "v1.1800000000.ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c.9644f3c066f3644a1af5a8917aa21be23ebdd14580f2c66b8b347ba48974f26493a45a518a0e24ad9eb7938ae0a9cb7ace8005c1d3f4bc61b29d22b9f1d1a008"
        );
        Ok(())
    }
}
