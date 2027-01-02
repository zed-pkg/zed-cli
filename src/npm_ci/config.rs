//! The npm settings that decide where packages come from. zed reads them so
//! that it never asks the public registry for a package that the project gets
//! from somewhere else.
use anyhow::{Context, Result, ensure};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const PUBLIC: &str = "https://registry.npmjs.org";

#[derive(Default)]
pub(super) struct Config(BTreeMap<String, String>);

fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with(['#', ';', '[']) && !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once('=').unwrap_or((line, "true"));
            let clean = |text: &str| text.trim().trim_matches(['"', '\'']).to_owned();
            (clean(key), clean(value))
        })
        .collect()
}

fn read(path: &Path) -> Result<BTreeMap<String, String>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(parse(&String::from_utf8_lossy(&bytes))),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(BTreeMap::new())
        }
        // The path only: the file may hold tokens.
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// `npm_config_legacy_peer_deps=true` sets `legacy-peer-deps`.
fn from_environment(
    variables: impl Iterator<Item = (OsString, OsString)>,
) -> BTreeMap<String, String> {
    variables
        .filter_map(|(key, value)| {
            let key = key.to_str()?.to_ascii_lowercase();
            let key = key.strip_prefix("npm_config_")?;
            let value = value.to_str()?;
            (!value.is_empty()).then(|| (key.replace('_', "-"), value.to_owned()))
        })
        .collect()
}

impl Config {
    pub(super) fn load() -> Result<Self> {
        let environment = from_environment(std::env::vars_os());
        let project = read(Path::new(".npmrc"))?;
        let user = environment
            .get("userconfig")
            .map(PathBuf::from)
            .or_else(|| dirs::home_dir().map(|home| home.join(".npmrc")));
        let user = user.map_or_else(|| Ok(BTreeMap::new()), |path| read(&path))?;
        let system = read(Path::new("/etc/npmrc"))?;
        let all = system
            .into_iter()
            .chain(user)
            .chain(project)
            .chain(environment)
            .collect();
        Ok(Self(all))
    }

    pub(super) fn legacy_peers(&self) -> bool {
        let on = |key| self.0.get(key).is_some_and(|value| value == "true");
        on("legacy-peer-deps") || on("force")
    }

    /// Refuse settings that zed would otherwise silently break.
    pub(super) fn check(&self) -> Result<()> {
        for key in ["before", "min-release-age"] {
            ensure!(
                self.0
                    .get(key)
                    .is_none_or(|value| matches!(value.as_str(), "" | "0" | "null")),
                "the npm setting `{key}` limits which versions may be used, and zed cannot follow it yet. Make the lock with `npm install --package-lock-only`"
            );
        }
        self.public("registry")
    }

    /// Refuse a package that the project gets from another registry.
    pub(super) fn check_package(&self, name: &str) -> Result<()> {
        match name.split_once('/') {
            Some((scope, _)) => self.public(&format!("{scope}:registry")),
            None => Ok(()),
        }
    }

    fn public(&self, key: &str) -> Result<()> {
        ensure!(
            self.0
                .get(key)
                .is_none_or(|value| value.trim_end_matches('/') == PUBLIC),
            "the npm setting `{key}` names another registry, and zed can only look up versions on registry.npmjs.org. Make the lock with `npm install --package-lock-only`"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_registries_are_refused() {
        let config = |text| Config(parse(text));
        let public = config(
            "registry = \"https://registry.npmjs.org/\"\n; note\n@a:registry=https://registry.npmjs.org\n",
        );
        assert!(public.check().is_ok() && public.check_package("@a/b").is_ok());
        assert!(config("registry=https://npm.corp/").check().is_err());
        assert!(config("registry=${REGISTRY}").check().is_err());
        let scoped = config("@corp:registry=https://npm.corp/");
        assert!(scoped.check().is_ok() && scoped.check_package("a").is_ok());
        assert!(scoped.check_package("@corp/a").is_err());
        assert!(config("min-release-age=3").check().is_err());
        assert!(config("legacy-peer-deps=true").legacy_peers());
        let environment = [("NPM_CONFIG_REGISTRY".into(), "https://npm.corp".into())];
        assert!(
            Config(from_environment(environment.into_iter()))
                .check()
                .is_err()
        );
    }
}
