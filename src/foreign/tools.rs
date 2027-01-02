//! Runs the package manager of each ecosystem. It chooses the versions, because
//! only it knows the rules there: npm installs two versions of one package side
//! by side, Python picks a wheel for the platform, Go takes the lowest version.
//!
//! Zed decides what goes in and what comes out. Nothing that was downloaded
//! runs: npm skips install scripts, Python packages come only as wheels, and
//! Cargo, Go and Maven only download. Every file is checked against the hashes
//! in the lock.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::manifest::{Ecosystem, Foreign, Package};
use crate::pack::sha256_file;

pub(super) type Files = BTreeMap<String, String>;
type Packages = BTreeMap<String, Package>;

const MAVEN_COPY: &str = "org.apache.maven.plugins:maven-dependency-plugin:3.8.1:copy-dependencies";

/// The work of one ecosystem, in a folder outside the project.
pub(super) struct Job<'a> {
    pub(super) ecosystem: Ecosystem,
    pub(super) python: Option<&'a str>,
    source: Option<&'a str>,
    inputs: Files,
}

impl<'a> Job<'a> {
    pub(super) fn all(foreign: &'a Foreign) -> Result<Vec<Self>> {
        foreign
            .packages
            .iter()
            .filter(|(_, packages)| !packages.is_empty())
            .map(|(ecosystem, packages)| {
                let source = foreign.sources.get(ecosystem).map(String::as_str);
                Ok(Self {
                    ecosystem: *ecosystem,
                    python: foreign
                        .python
                        .as_deref()
                        .filter(|_| *ecosystem == Ecosystem::PyPi),
                    source,
                    inputs: inputs(*ecosystem, packages, source)?,
                })
            })
            .collect()
    }

    /// Changes when a new lock is needed.
    pub(super) fn digest(&self) -> String {
        let asked = [
            self.ecosystem.id(),
            self.source.unwrap_or_default(),
            self.python.unwrap_or_default(),
        ];
        let inputs = self.inputs.iter().flat_map(|(name, text)| [name, text]);
        let hasher = asked.into_iter().chain(inputs.map(String::as_str)).fold(
            Sha256::new(),
            |hasher, text| {
                hasher
                    .chain_update((text.len() as u64).to_le_bytes())
                    .chain_update(text)
            },
        );
        hex::encode(hasher.finalize())
    }

    /// The folder that [`Job::run`] makes.
    pub(super) fn output(&self) -> &'static str {
        output(self.ecosystem)
    }

    /// Install into `work`, from `locked` if there is one, and return the lock.
    pub(super) fn run(&self, work: &Path, locked: Option<&Files>) -> Result<Files> {
        for (name, text) in &self.inputs {
            write(work, name, text)?;
        }
        if let Some(locked) = locked {
            check_lock(self.ecosystem, locked)?;
            // The JARs are compared with Maven's lock after the download.
            if self.ecosystem != Ecosystem::Maven {
                for (name, text) in locked {
                    write(work, name, text)?;
                }
            }
        }
        match self.ecosystem {
            Ecosystem::Npm => self.npm(work, locked.is_some())?,
            Ecosystem::PyPi => self.python(work, locked.is_some())?,
            Ecosystem::Crates => cargo(work, locked.is_some())?,
            Ecosystem::Go => self.go(work, locked.is_some())?,
            Ecosystem::Maven => maven(work)?,
        }
        let lock = match self.ecosystem {
            Ecosystem::Maven => {
                let found =
                    Files::from([("jars.sha256".to_owned(), hashes(&work.join(self.output()))?)]);
                if let Some(locked) = locked {
                    ensure!(
                        *locked == found,
                        "Maven downloaded other files than the lock names"
                    );
                }
                found
            }
            ecosystem => lock_names(ecosystem)
                .iter()
                .map(|name| {
                    let text = fs::read_to_string(work.join(name))
                        .with_context(|| format!("there is no {name}"))?;
                    Ok(((*name).to_owned(), text))
                })
                .collect::<Result<_>>()?,
        };
        check_lock(self.ecosystem, &lock)?;
        // An ecosystem can be locked and still bring nothing for this platform.
        fs::create_dir_all(work.join(self.output()))?;
        Ok(lock)
    }

    fn npm(&self, work: &Path, locked: bool) -> Result<()> {
        let npm = |args: &[&str]| {
            let program = if cfg!(windows) { "npm.cmd" } else { "npm" };
            finish(
                tool(&mut Command::new(program), work)
                    .args(args)
                    .args([
                        "--ignore-scripts",
                        "--no-audit",
                        "--no-fund",
                        "--no-update-notifier",
                        "--loglevel=error",
                    ])
                    .args(self.source.map(|source| format!("--registry={source}"))),
                "npm",
                "install Node.js from https://nodejs.org",
            )
            .map(drop)
        };
        if !locked {
            npm(&["install", "--package-lock-only"])?;
            let lock = fs::read_to_string(work.join("package-lock.json"))?;
            check_npm_lock(&lock)?;
        }
        npm(&["ci"])
    }

    fn python(&self, work: &Path, locked: bool) -> Result<()> {
        let interpreter = match self.python {
            Some(version) => version.to_owned(),
            None => python_on_path(work)?,
        };
        let uv = |args: &[&str]| {
            finish(
                tool(&mut Command::new("uv"), work)
                    .arg("pip")
                    .args(args)
                    .args(["--only-binary", ":all:", "--quiet"])
                    .args(["--python", &interpreter])
                    .args(self.source.map(|source| format!("--default-index={source}")))
                    // The environment of the shell is not where these belong.
                    .env_remove("VIRTUAL_ENV")
                    .env("UV_PYTHON_DOWNLOADS", "never"),
                "uv",
                "install it from https://docs.astral.sh/uv",
            )
            .map_err(|error| {
                if error.to_string().contains("wheel") {
                    error.context(format!(
                        "a package has no wheel for the Python at {interpreter}. Zed does not build packages, because that runs their code. Choose another version of the package, or of Python with `python = \"3.12\"`"
                    ))
                } else {
                    error
                }
            })
            .map(drop)
        };
        if !locked {
            uv(&[
                "compile",
                "requirements.in",
                "--universal",
                "--generate-hashes",
                "--no-header",
                "--no-annotate",
                "--output-file",
                "requirements.txt",
            ])?;
        }
        uv(&[
            "install",
            "--target",
            output(Ecosystem::PyPi),
            "--require-hashes",
            "--no-deps",
            // A hard link would let a change here reach uv's cache.
            "--link-mode",
            "copy",
            "--requirement",
            "requirements.txt",
        ])
    }

    fn go(&self, work: &Path, locked: bool) -> Result<()> {
        let mode = if locked { "readonly" } else { "mod" };
        finish(
            tool(&mut Command::new("go"), work)
                .args(["mod", "download", "all"])
                .env("GOMODCACHE", work.join(output(Ecosystem::Go)))
                .env("GOFLAGS", format!("-mod={mode} -modcacherw"))
                .env("GOWORK", "off")
                // A package must not choose a compiler to download.
                .env("GOTOOLCHAIN", "local")
                .envs(self.source.map(|source| ("GOPROXY", source))),
            "go",
            "install it from https://go.dev/dl",
        )
        .map(drop)
    }
}

/// The Python that `python3` starts here. uv takes `python3` to mean any Python
/// 3 that it can find, and wheels fit only one version.
fn python_on_path(work: &Path) -> Result<String> {
    let name = if cfg!(windows) { "python" } else { "python3" };
    finish(
        tool(&mut Command::new(name), work).args(["-I", "-c", "import sys; print(sys.executable)"]),
        name,
        "install Python from https://python.org",
    )
}

/// The folder with the installed packages, below the one of the ecosystem.
pub(super) fn output(ecosystem: Ecosystem) -> &'static str {
    match ecosystem {
        Ecosystem::Crates => "vendor",
        Ecosystem::Go => "mod",
        Ecosystem::Maven => "jars",
        Ecosystem::Npm => "node_modules",
        Ecosystem::PyPi => "site-packages",
    }
}

fn lock_names(ecosystem: Ecosystem) -> &'static [&'static str] {
    match ecosystem {
        Ecosystem::Crates => &["Cargo.lock"],
        Ecosystem::Go => &["go.mod", "go.sum"],
        Ecosystem::Maven => &["jars.sha256"],
        Ecosystem::Npm => &["package-lock.json"],
        Ecosystem::PyPi => &["requirements.txt"],
    }
}

fn cargo(work: &Path, locked: bool) -> Result<()> {
    let cargo = |args: &[&str]| {
        finish(
            tool(&mut Command::new("cargo"), work).args(args),
            "cargo",
            "install Rust from https://rustup.rs",
        )
        .map(drop)
    };
    if !locked {
        cargo(&["generate-lockfile", "--quiet"])?;
    }
    cargo(&[
        "vendor",
        "--quiet",
        "--locked",
        "--versioned-dirs",
        output(Ecosystem::Crates),
    ])
}

fn maven(work: &Path) -> Result<()> {
    let program = if cfg!(windows) { "mvn.cmd" } else { "mvn" };
    finish(
        tool(&mut Command::new(program), work).args([
            "--batch-mode",
            "--quiet",
            MAVEN_COPY,
            "-DincludeScope=runtime",
            // Two groups can have a JAR of the same name.
            "-Dmdep.prependGroupId=true",
            "-DoutputDirectory=jars",
        ]),
        "mvn",
        "install Maven from https://maven.apache.org",
    )
    .map(drop)
}

fn tool<'a>(command: &'a mut Command, work: &Path) -> &'a mut Command {
    crate::child_env::without_zed_secrets(command)
        .current_dir(work)
        .stdin(Stdio::null())
}

/// What the program wrote to standard output.
fn finish(command: &mut Command, name: &str, missing: &str) -> Result<String> {
    let output = match command.output() {
        Ok(output) => output,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("these packages need `{name}`, which is not on the PATH; {missing}")
        }
        Err(error) => return Err(error).with_context(|| format!("starting {name}")),
    };
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
    }
    // Maven writes its errors to standard output.
    let said = [output.stderr, output.stdout]
        .into_iter()
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned())
        .find(|text| !text.is_empty())
        .unwrap_or_default();
    let shown: Vec<_> = said.lines().take(30).collect();
    bail!("{name} failed ({}):\n{}", output.status, shown.join("\n"))
}

fn write(work: &Path, name: &str, text: &str) -> Result<()> {
    let path = work.join(name);
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
}

/// The project that the package manager sees.
fn inputs(ecosystem: Ecosystem, packages: &Packages, source: Option<&str>) -> Result<Files> {
    let files: Vec<(&str, String)> = match ecosystem {
        Ecosystem::Npm => {
            let dependencies: BTreeMap<_, _> = packages
                .iter()
                .map(|(name, package)| (name, &package.requirement))
                .collect();
            let project = json!({
                "name": "zed-foreign", "version": "0.0.0", "private": true,
                "dependencies": dependencies,
            });
            vec![("package.json", serde_json::to_string_pretty(&project)?)]
        }
        Ecosystem::PyPi => {
            let lines = packages
                .iter()
                .map(|(name, package)| format!("{name}{}\n", package.requirement));
            vec![("requirements.in", lines.collect())]
        }
        Ecosystem::Crates => cargo_project(packages, source)?,
        Ecosystem::Go => {
            let lines = packages
                .iter()
                .map(|(name, package)| format!("require {name} {}\n", package.requirement));
            vec![(
                "go.mod",
                format!(
                    "module zed.local/foreign\n\ngo 1.21\n\n{}",
                    lines.collect::<String>()
                ),
            )]
        }
        Ecosystem::Maven => vec![("pom.xml", pom(packages, source)?)],
    };
    Ok(files
        .into_iter()
        .map(|(name, text)| (name.to_owned(), text))
        .collect())
}

fn cargo_project(packages: &Packages, source: Option<&str>) -> Result<Vec<(&'static str, String)>> {
    let dependencies: BTreeMap<_, _> = packages
        .iter()
        .map(|(name, package)| {
            (
                name,
                json!({ "version": package.requirement, "features": package.features }),
            )
        })
        .collect();
    let project = json!({
        "package": { "name": "zed-foreign", "version": "0.0.0", "edition": "2021" },
        "lib": { "path": "lib.rs" },
        "workspace": {},
        "dependencies": dependencies,
    });
    let config = source
        .map(|source| {
            let config = json!({ "source": {
                "crates-io": { "replace-with": "zed-source" },
                "zed-source": { "registry": format!("sparse+{source}") },
            }});
            anyhow::Ok((".cargo/config.toml", toml::to_string(&config)?))
        })
        .transpose()?;
    Ok([
        ("Cargo.toml", toml::to_string(&project)?),
        ("lib.rs", String::new()),
    ]
    .into_iter()
    .chain(config)
    .collect())
}

fn pom(packages: &Packages, source: Option<&str>) -> Result<String> {
    // The name `central` takes the place of Maven Central.
    let repositories = source.map_or_else(String::new, |source| {
        let url = source.replace('&', "&amp;");
        [
            ("repositories", "repository"),
            ("pluginRepositories", "pluginRepository"),
        ]
        .map(|(list, item)| {
            format!("<{list}><{item}><id>central</id><url>{url}</url></{item}></{list}>\n")
        })
        .concat()
    });
    let dependencies = packages
        .iter()
        .map(|(name, package)| {
            let (group, artifact) = name.split_once(':').context("expected group:artifact")?;
            Ok(format!(
                "<dependency><groupId>{group}</groupId><artifactId>{artifact}</artifactId><version>{}</version></dependency>\n",
                package.requirement
            ))
        })
        .collect::<Result<String>>()?;
    Ok(format!(
        "<project xmlns=\"http://maven.apache.org/POM/4.0.0\">\n<modelVersion>4.0.0</modelVersion>\n<groupId>zed.local</groupId>\n<artifactId>foreign</artifactId>\n<version>0</version>\n<packaging>pom</packaging>\n{repositories}<dependencies>\n{dependencies}</dependencies>\n</project>\n"
    ))
}

/// One line for each file, in the form that `sha256sum` reads.
fn hashes(folder: &Path) -> Result<String> {
    if !folder.is_dir() {
        return Ok(String::new());
    }
    let files = fs::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Ok((name, sha256_file(&entry.path())?.0))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    Ok(files
        .iter()
        .map(|(name, hash)| format!("{hash}  {name}\n"))
        .collect())
}

/// Refuse a lock that could make a package manager do more than install the
/// named versions with their hashes.
fn check_lock(ecosystem: Ecosystem, lock: &Files) -> Result<()> {
    ensure!(
        lock.keys()
            .map(String::as_str)
            .eq(lock_names(ecosystem).iter().copied()),
        "the lock for {} must hold exactly {}",
        ecosystem.id(),
        lock_names(ecosystem).join(", ")
    );
    match ecosystem {
        Ecosystem::Npm => lock.values().try_for_each(|text| check_npm_lock(text)),
        Ecosystem::PyPi => lock.values().try_for_each(|text| check_requirements(text)),
        Ecosystem::Crates | Ecosystem::Go | Ecosystem::Maven => Ok(()),
    }
}

/// Every package comes from a registry with a hash. A package from Git has
/// none, and npm would run its scripts to build it.
fn check_npm_lock(text: &str) -> Result<()> {
    let lock: Value = serde_json::from_str(text).context("package-lock.json")?;
    let packages = lock
        .get("packages")
        .and_then(Value::as_object)
        .context("package-lock.json lists no packages")?;
    for (place, package) in packages.iter().filter(|(place, _)| !place.is_empty()) {
        let field = |name: &str| {
            package
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        // It is part of the archive of the package around it.
        let bundled = package.get("inBundle") == Some(&Value::Bool(true));
        let source = field("resolved");
        let from_registry = source.starts_with("https://")
            || source.starts_with("http://127.0.0.1:")
            || source.starts_with("http://localhost:");
        ensure!(
            bundled || (from_registry && !field("integrity").is_empty()),
            "{place} does not come from a registry with a hash{}",
            if source.is_empty() {
                String::new()
            } else {
                format!(", but from {source}")
            }
        );
    }
    Ok(())
}

/// Only `name==version` with hashes. Other lines can name folders, addresses
/// and options.
fn check_requirements(text: &str) -> Result<()> {
    for line in text.lines() {
        let words = line.trim().trim_end_matches('\\').trim_end();
        let known = match words.strip_prefix("--hash=sha256:") {
            Some(hash) => hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            None => {
                words.is_empty()
                    || (words.contains("==")
                        && words.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && !words.contains(['@', '/', '\\'])
                        && !words.contains("--"))
            }
        };
        ensure!(known, "requirements.txt has the unexpected line `{line}`");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
