//! Reads `.atto.foreign.toml`: the packages of other package managers, and the
//! files from the web, that a project and its Atto packages use.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use zed_interfaces::manifest::is_slug;
use zed_interfaces::other_registry::{is_other_registry_name, other_registry_spelling};
use zed_interfaces::other_version::validate_other_registry_requirement;

pub(super) const FILE: &str = ".atto.foreign.toml";
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Ecosystem {
    Crates,
    Go,
    Maven,
    Npm,
    PyPi,
}

impl Ecosystem {
    pub(super) const ALL: [Self; 5] = [Self::Crates, Self::Go, Self::Maven, Self::Npm, Self::PyPi];

    /// The name of its registry, as in `npm/express`. Also its folder.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Crates => "crates-io",
            Self::Go => "go-proxy",
            Self::Maven => "maven",
            Self::Npm => "npm",
            Self::PyPi => "pypi",
        }
    }

    fn find(id: &str) -> Result<Self> {
        if let Some(found) = Self::ALL.into_iter().find(|ecosystem| ecosystem.id() == id) {
            return Ok(found);
        }
        let meant = match id {
            "cargo" | "crates.io" | "crates" | "rust" => Some(Self::Crates),
            "go" | "golang" => Some(Self::Go),
            "maven-central" | "gradle" | "java" => Some(Self::Maven),
            "node" | "npmjs" => Some(Self::Npm),
            "pip" | "python" | "uv" => Some(Self::PyPi),
            _ => None,
        };
        match meant {
            Some(meant) => bail!("write `{}`, not `{id}`", meant.id()),
            None => bail!(
                "`{id}` is not one of {}",
                Self::ALL.map(Self::id).join(", ")
            ),
        }
    }

    /// A requirement in the words of its own package manager. A version alone
    /// means exactly that version, as in an Atto manifest.
    fn requirement(self, text: &str) -> Result<String> {
        let text = text.trim();
        ensure!(
            !text.is_empty()
                && text.len() <= 128
                && text
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || " .,<>=~^*|!+-_[]()".contains(c)),
            "`{text}` is not a version or a range"
        );
        let alone = text.starts_with(|c: char| c.is_ascii_digit())
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || ".+-_".contains(c));
        match self {
            Self::Npm | Self::Crates if alone => {
                ensure!(
                    semver::Version::parse(text).is_ok(),
                    "`{text}` is not a whole version; write all three numbers, or a range such as ^{text}"
                );
                // For Cargo, a bare version is a range.
                let exactly = if self == Self::Crates { "=" } else { "" };
                Ok(format!("{exactly}{text}"))
            }
            Self::Crates => {
                semver::VersionReq::parse(text).with_context(|| format!("`{text}`"))?;
                Ok(text.to_owned())
            }
            Self::Npm => {
                // A word is a tag, such as `latest`, which moves.
                ensure!(
                    text == "*" || text.starts_with(|c: char| "^~<>=".contains(c)),
                    "`{text}` is not a version or a range"
                );
                Ok(text.to_owned())
            }
            Self::PyPi if alone => Ok(format!("=={text}")),
            Self::PyPi => {
                ensure!(
                    text.starts_with(|c: char| "<>=~!".contains(c)),
                    "`{text}` is not a Python version specifier, such as >=2.1,<3"
                );
                Ok(text.to_owned())
            }
            Self::Go => {
                validate_other_registry_requirement(self.id(), text).map_err(anyhow::Error::msg)?;
                Ok(text.trim_start_matches('=').trim().to_owned())
            }
            Self::Maven => {
                ensure!(
                    alone || text.starts_with(['[', '(']),
                    "`{text}` is not a Maven version or a range such as [1.2,2)"
                );
                ensure!(
                    !text.contains(['<', '>']),
                    "`{text}` is not a Maven version"
                );
                Ok(text.to_owned())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Package {
    pub(super) requirement: String,
    /// Cargo features.
    pub(super) features: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Download {
    pub(super) url: String,
    pub(super) sha256: String,
    /// Unpack a .tar.gz or a .zip.
    #[serde(default)]
    pub(super) unpack: bool,
    /// Make a single file executable.
    #[serde(default)]
    pub(super) executable: bool,
}

/// By platform, such as `linux-x86_64`, or `any`.
pub(super) type Downloads = BTreeMap<String, Download>;

/// Everything that one project needs.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Foreign {
    /// The Python version that the packages are for.
    pub(super) python: Option<String>,
    pub(super) packages: BTreeMap<Ecosystem, BTreeMap<String, Package>>,
    pub(super) sources: BTreeMap<Ecosystem, String>,
    pub(super) files: BTreeMap<String, Downloads>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    python: Option<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, Entry>,
    #[serde(default)]
    sources: BTreeMap<String, String>,
    #[serde(default)]
    files: BTreeMap<String, Downloads>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Version(String),
    Table(Table),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Table {
    version: String,
    #[serde(default)]
    features: BTreeSet<String>,
}

/// The file in this folder, if there is one.
pub(super) fn read(folder: &Path) -> Result<Option<Foreign>> {
    let path = folder.join(FILE);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_BYTES,
        "{} must be a regular file of at most 1 MiB",
        path.display()
    );
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    parse(&text)
        .with_context(|| format!("invalid {}", path.display()))
        .map(Some)
}

fn parse(text: &str) -> Result<Foreign> {
    let document: Document = toml::from_str(text)?;
    if let Some(python) = &document.python {
        ensure!(
            python.split('.').count() >= 2
                && python
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())),
            "python = \"{python}\" is not a version such as 3.12"
        );
    }
    let mut foreign = Foreign {
        python: document.python,
        ..Foreign::default()
    };
    for (key, entry) in document.dependencies {
        let (ecosystem, name, package) =
            package(&key, entry).with_context(|| format!("[dependencies].\"{key}\""))?;
        foreign
            .packages
            .entry(ecosystem)
            .or_default()
            .insert(name, package);
    }
    for (id, url) in document.sources {
        let ecosystem = Ecosystem::find(&id).context("[sources]")?;
        check_url(&url).with_context(|| format!("[sources].{id}"))?;
        foreign.sources.insert(ecosystem, url);
    }
    for (name, downloads) in &document.files {
        ensure!(
            is_slug(name),
            "[files].{name}: use lower-case letters, digits and hyphens"
        );
        ensure!(!downloads.is_empty(), "[files].{name} names no platform");
        for (platform, download) in downloads {
            check_download(platform, download)
                .with_context(|| format!("[files].{name}.{platform}"))?;
        }
    }
    foreign.files = document.files;
    Ok(foreign)
}

fn package(key: &str, entry: Entry) -> Result<(Ecosystem, String, Package)> {
    let (id, name) = key
        .split_once('/')
        .context("write the registry and the name, such as npm/express")?;
    let ecosystem = Ecosystem::find(id)?;
    if !is_other_registry_name(ecosystem.id(), name) {
        let spelled = other_registry_spelling(ecosystem.id(), name);
        ensure!(
            spelled == name,
            "the name of this package is written `{}/{spelled}`",
            ecosystem.id()
        );
        bail!("`{name}` is not a package name on {}", ecosystem.id());
    }
    let (version, features) = match entry {
        Entry::Version(version) => (version, BTreeSet::new()),
        Entry::Table(table) => (table.version, table.features),
    };
    ensure!(
        features.is_empty() || ecosystem == Ecosystem::Crates,
        "only packages of crates-io have features"
    );
    ensure!(
        features.iter().all(|feature| !feature.is_empty()
            && feature
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-+./?:".contains(c))),
        "a feature has a name that Cargo does not allow"
    );
    let package = Package {
        requirement: ecosystem.requirement(&version)?,
        features,
    };
    Ok((ecosystem, name.to_owned(), package))
}

/// HTTPS without a user name or password, so that none ends up in Git. Plain
/// HTTP only for a server on this computer.
fn check_url(text: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(text).with_context(|| format!("`{text}` is not an address"))?;
    let here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && here),
        "`{text}` must start with https://"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "leave the user name and password out of the address, and put them in ~/.netrc"
    );
    ensure!(
        url.fragment().is_none() && !text.contains(['"', '\'', '<', '>', '\\', ' ']),
        "`{text}` is not a plain address"
    );
    Ok(url)
}

fn check_download(platform: &str, download: &Download) -> Result<()> {
    let known = platform == "any"
        || platform.split_once('-').is_some_and(|(os, arch)| {
            ["linux", "macos", "windows", "freebsd"].contains(&os)
                && ["x86_64", "aarch64", "riscv64", "arm", "x86"].contains(&arch)
        });
    ensure!(
        known,
        "`{platform}` is not a platform; write `any`, or for this computer `{}`",
        platform_here()
    );
    check_url(&download.url)?;
    ensure!(
        download.sha256.len() == 64
            && download
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "sha256 must be 64 lower-case hex digits"
    );
    ensure!(
        !(download.unpack && download.executable),
        "an archive says itself which of its files are executable"
    );
    Ok(())
}

pub(super) fn platform_here() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// What the project and the Atto packages it uses need together. What the
/// project itself asks for wins, and it alone chooses sources and the Python
/// version. Two packages that disagree are an error.
pub(super) fn merge(own: Foreign, others: Vec<(String, Foreign)>) -> Result<Foreign> {
    let decided: BTreeSet<(Ecosystem, String)> = own
        .packages
        .iter()
        .flat_map(|(ecosystem, packages)| packages.keys().map(|name| (*ecosystem, name.clone())))
        .collect();
    let own_files: BTreeSet<String> = own.files.keys().cloned().collect();
    let mut merged = own;
    let mut asked: BTreeMap<(Ecosystem, String), String> = BTreeMap::new();
    let mut brought: BTreeMap<String, String> = BTreeMap::new();
    for (owner, other) in others {
        for (ecosystem, packages) in other.packages {
            for (name, package) in packages {
                let key = (ecosystem, name);
                let found = merged.packages.entry(ecosystem).or_default();
                match found.get_mut(&key.1) {
                    Some(present) => {
                        ensure!(
                            decided.contains(&key) || present.requirement == package.requirement,
                            "{} needs {id}/{name} {}, and {owner} needs {}; choose one in {FILE}:\n\n[dependencies]\n\"{id}/{name}\" = \"...\"\n",
                            asked.get(&key).map_or("the project", String::as_str),
                            present.requirement,
                            package.requirement,
                            id = ecosystem.id(),
                            name = key.1,
                        );
                        present.features.extend(package.features);
                    }
                    None => {
                        found.insert(key.1.clone(), package);
                        asked.insert(key, owner.clone());
                    }
                }
            }
        }
        for (name, downloads) in other.files {
            if own_files.contains(&name) {
                continue;
            }
            if let Some(present) = merged.files.get(&name) {
                ensure!(
                    *present == downloads,
                    "{} and {owner} both bring [files].{name}, and they differ; choose one in {FILE}",
                    brought.get(&name).map_or("the project", String::as_str)
                );
                continue;
            }
            brought.insert(name.clone(), owner.clone());
            merged.files.insert(name, downloads);
        }
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requirement(text: &str) -> Result<String> {
        let foreign = parse(&format!("[dependencies]\n{text}\n"))?;
        let package = foreign.packages.into_values().flatten().next();
        Ok(package.context("no package")?.1.requirement)
    }

    #[test]
    fn a_version_alone_is_exact_in_every_ecosystem() {
        for (entry, expected) in [
            ("\"npm/@types/node\" = \"22.1.0\"", "22.1.0"),
            ("\"npm/express\" = \"^4.21\"", "^4.21"),
            ("\"pypi/requests\" = \"2.32.5\"", "==2.32.5"),
            ("\"pypi/numpy\" = \">=2,<3\"", ">=2,<3"),
            ("\"crates-io/serde\" = \"1.0.230\"", "=1.0.230"),
            ("\"crates-io/serde\" = \"^1\"", "^1"),
            (
                "\"go-proxy/github.com/BurntSushi/toml\" = \"v1.4.0\"",
                "v1.4.0",
            ),
            (
                "\"maven/com.google.guava:guava\" = \"33.0.0-jre\"",
                "33.0.0-jre",
            ),
            ("\"maven/a:b\" = \"[1.2,2)\"", "[1.2,2)"),
        ] {
            assert_eq!(requirement(entry).unwrap(), expected, "{entry}");
        }
    }

    /// Package managers also accept addresses, folders and tags in these places.
    #[test]
    fn nothing_but_versions_reaches_a_package_manager() {
        for entry in [
            "\"npm/express\" = \"latest\"",
            "\"npm/express\" = \"git+ssh://git@example.com/x\"",
            "\"npm/express\" = \"file:../x\"",
            "\"npm/express\" = \"npm:other@1.0.0\"",
            "\"npm/express\" = \"4.21\"",
            "\"npm/--registry=x\" = \"1.0.0\"",
            "\"pypi/requests\" = \"@ https://example.com/x.whl\"",
            "\"pypi/requests\" = \"==1 ; python_version > '3'\"",
            "\"pypi/requests\" = \"==1\\n-e .\"",
            "\"pypi/requests\" = \"^2\"",
            "\"crates-io/serde\" = \"1.0\"",
            "\"go-proxy/github.com/a/b\" = \"^1.2.0\"",
            "\"maven/a:b\" = \"</version>\"",
            "\"npm/express\" = { version = \"1.0.0\", features = [\"x\"] }",
            "\"npm/express\" = { version = \"1.0.0\", url = \"x\" }",
        ] {
            assert!(requirement(entry).is_err(), "{entry}");
        }
    }

    #[test]
    fn errors_say_what_to_write() {
        for (entry, expected) in [
            ("\"pip/requests\" = \"1\"", "write `pypi`, not `pip`"),
            ("\"cargo/serde\" = \"1\"", "write `crates-io`, not `cargo`"),
            ("\"pypi/Flask_Cors\" = \"1\"", "written `pypi/flask-cors`"),
            ("\"hex/jason\" = \"1\"", "is not one of"),
            ("\"npm/express\" = \"4.21\"", "such as ^4.21"),
        ] {
            let error = format!("{:#}", requirement(entry).unwrap_err());
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn files_need_a_hash_a_platform_and_https() {
        let hash = "a".repeat(64);
        let file = |platform: &str, url: &str, hash: &str| {
            parse(&format!(
                "[files.tool]\n{platform} = {{ url = \"{url}\", sha256 = \"{hash}\" }}\n"
            ))
        };
        assert!(file("any", "https://cdn.example.com/a.so", &hash).is_ok());
        assert!(file("linux-x86_64", "https://cdn.example.com/a.so", &hash).is_ok());
        for (platform, url, hash) in [
            ("darwin", "https://cdn.example.com/a", hash.as_str()),
            ("any", "http://cdn.example.com/a", hash.as_str()),
            ("any", "file:///etc/passwd", hash.as_str()),
            ("any", "https://me:secret@example.com/a", hash.as_str()),
            ("any", "https://cdn.example.com/a", "abc"),
        ] {
            assert!(file(platform, url, hash).is_err(), "{platform} {url}");
        }
    }

    #[test]
    fn the_project_decides_when_its_packages_disagree() {
        let needs = |version: &str| {
            parse(&format!("[dependencies]\n\"npm/ms\" = \"{version}\"\n")).unwrap()
        };
        let others = || {
            vec![
                ("@a.b.c".to_owned(), needs("2.0.0")),
                ("@a.b.d".to_owned(), needs("2.1.3")),
            ]
        };
        let error = merge(Foreign::default(), others()).unwrap_err().to_string();
        assert!(
            error.contains("@a.b.c needs npm/ms 2.0.0, and @a.b.d needs 2.1.3"),
            "{error}"
        );
        let merged = merge(needs("^2"), others()).unwrap();
        let package = merged.packages.get(&Ecosystem::Npm).unwrap().get("ms");
        assert_eq!(package.unwrap().requirement, "^2");
    }

    #[test]
    fn a_package_cannot_choose_where_others_come_from() {
        let other = parse("[sources]\nnpm = \"https://elsewhere.example/\"\n").unwrap();
        let merged = merge(Foreign::default(), vec![("@a.b.c".to_owned(), other)]).unwrap();
        assert!(merged.sources.is_empty());
    }
}
