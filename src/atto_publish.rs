//! Checks the Atto manifest inside a finished package archive before `zed pack`
//! and `zed publish` let it out.
//!
//! A library, command or daemon names exact versions, because what it uses must
//! not change without a new release of it. An app is the end of the chain and is
//! not a package for others. The rules are in atto-spec,
//! `package-dependencies-v1`. The registry checks them again, since an archive
//! can also reach it without this program. `atto-published-manifests-v1.json`
//! has the cases that both are tested with.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};
use zed_interfaces::artifact::ArtifactFormat;

use crate::atto_manifest::{APP_FILES, MAX_MANIFEST_BYTES, is_exact, kind_of, split_full};
use crate::pack::PackagedTarget;

/// Fail, and remove the archives, if one of them cannot be published.
pub(crate) fn check_packages(packages: &[PackagedTarget]) -> Result<()> {
    let checked = packages.iter().try_for_each(|package| {
        let packed = &package.packed;
        ensure!(
            packed.format == ArtifactFormat::TarGz,
            "{} is not a tar.gz archive",
            packed.path.display()
        );
        let version = &package.manifest.package.version;
        check_archive(&packed.path, &package.manifest.full_name(), version)
    });
    if checked.is_err() {
        for package in packages {
            fs::remove_file(&package.packed.path)
                .with_context(|| format!("removing {}", package.packed.path.display()))?;
        }
    }
    checked
}

fn check_archive(path: &Path, name: &str, version: &str) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    tar::Archive::new(flate2::read::GzDecoder::new(file))
        .entries()?
        .try_fold(
            None,
            |found: Option<String>, entry| -> Result<Option<String>> {
                let entry = entry?;
                let Some(file) = at_root(&entry.path()?) else {
                    return Ok(found);
                };
                refuse_app(&file)?;
                if kind_of(&file).is_none() {
                    return Ok(found);
                }
                if let Some(other) = found {
                    bail!(
                        "the package has both {other} and {file}; publish each from its own folder"
                    );
                }
                ensure!(
                    entry.header().entry_type().is_file(),
                    "{file} must be a regular file"
                );
                ensure!(
                    entry.size() <= MAX_MANIFEST_BYTES,
                    "{file} is larger than 1 MiB"
                );
                let text =
                    std::io::read_to_string(entry).with_context(|| format!("reading {file}"))?;
                check(&file, &text, name, version)?;
                Ok(Some(file))
            },
        )?;
    Ok(())
}

/// The name of a file at the package root, in lower case, because some systems
/// read `.Atto.toml` as the same file.
fn at_root(path: &Path) -> Option<String> {
    let parts: Vec<_> = path.iter().collect();
    let [_, file] = parts.as_slice() else {
        return None;
    };
    Some(file.to_str()?.to_ascii_lowercase())
}

pub(crate) fn refuse_app(file: &str) -> Result<()> {
    ensure!(
        !APP_FILES.contains(&file),
        "an app cannot be published, and this package has {file}; only a library (.atto.pkg.toml), command or daemon can"
    );
    Ok(())
}

/// `name` and `version` are what the package is published as.
fn check(file: &str, text: &str, name: &str, version: &str) -> Result<()> {
    let document: Table =
        toml::from_str(text).with_context(|| format!("{file} is not valid TOML"))?;
    let about = document
        .get("package")
        .or_else(|| document.get("project"))
        .and_then(Value::as_table)
        .with_context(|| format!("{file} has no [package] table"))?;
    let own = about
        .get("name")
        .with_context(|| format!("{file} needs a name under [package]"))?;
    // Older two-level packages have a plain name there.
    let plain = name.contains('/')
        && own
            .as_str()
            .is_some_and(|own| !own.is_empty() && !own.contains(['@', '.', '/', '\'', '"']));
    ensure!(
        plain || own.as_str() == Some(name),
        "{file} has the name of another package, {own}, and not {name}"
    );
    if let Some(own) = about.get("version") {
        let own = own
            .as_str()
            .with_context(|| format!("{file}: the version has to be a string"))?;
        ensure!(
            own == version,
            "{file} has the version {own}, not {version}"
        );
    }
    let kind = kind_of(file).context("not an Atto package manifest")?;
    ensure!(
        about
            .get("kind")
            .is_none_or(|own| own.as_str() == Some(kind)),
        "{file} has to be of the kind \"{kind}\", or not name a kind"
    );
    let overrides = document.get("overrides");
    ensure!(
        kind != "library"
            || overrides.is_none_or(|value| value.as_table().is_some_and(Table::is_empty)),
        "{file} cannot have [overrides]; only the app, command or daemon that uses it decides"
    );
    let Some(dependencies) = document.get("dependencies") else {
        return Ok(());
    };
    dependencies
        .as_table()
        .with_context(|| format!("{file}: [dependencies] has to be a table"))?
        .iter()
        .try_for_each(|(key, value)| {
            ensure!(key != name, "{file}: a package cannot depend on itself");
            check_dependency(file, key, value)
        })
}

fn check_dependency(file: &str, key: &str, value: &Value) -> Result<()> {
    let table = value.as_table();
    for (field, value) in table.into_iter().flatten() {
        ensure!(
            ["version", "path", "source", "npm"].contains(&field.as_str()),
            "{file}: the dependency {key} has the unknown field {field}"
        );
        ensure!(
            field == "version" || value.is_str(),
            "{file}: {field} of the dependency {key} has to be a string"
        );
    }
    let field = |name: &str| table.and_then(|table| table.get(name));
    let from_zed = field("source").is_none_or(|source| source.as_str() == Some("zed"));
    ensure!(
        split_full(key).is_ok() || (!from_zed && is_foreign_name(key)),
        "{file}: {key} is not a package name; write @org.project.package"
    );
    let version = table.map_or(Some(value), |_| field("version"));
    ensure!(
        version.and_then(Value::as_str).is_some_and(is_exact),
        "{file}: {key} needs an exact version such as \"1.4.2\"; only an app may use a range or a path alone"
    );
    Ok(())
}

/// Other registries may have dots in a name. Such a part is in single quotes:
/// `@org.'project.1'.package`.
fn is_foreign_name(text: &str) -> bool {
    let Some(text) = text.strip_prefix('@') else {
        return false;
    };
    // Outside quotes are the even pieces, and inside them the odd ones.
    let pieces: Vec<&str> = text.split('\'').collect();
    let quoted_well = pieces.len() % 2 == 1
        && pieces.iter().skip(1).step_by(2).all(|piece| {
            piece.len() <= 128 && piece.contains('.') && piece.split('.').all(is_part)
        });
    let plain: String = pieces
        .iter()
        .enumerate()
        .map(|(at, piece)| if at % 2 == 1 { "q" } else { piece })
        .collect();
    let closed = pieces.iter().enumerate().step_by(2).all(|(at, piece)| {
        (at == 0 || piece.is_empty() && at + 1 == pieces.len() || piece.starts_with('.'))
            && (at + 1 == pieces.len() || piece.is_empty() && at == 0 || piece.ends_with('.'))
    });
    quoted_well && closed && split_full(&format!("@{plain}")).is_ok()
}

fn is_part(text: &str) -> bool {
    split_full(&format!("@a.b.{text}")).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_and_this_program_agree() -> Result<()> {
        #[derive(serde::Deserialize)]
        struct Case {
            id: String,
            file: String,
            text: String,
            says: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Cases {
            cases: Vec<Case>,
        }
        let Cases { cases } = serde_json::from_str(include_str!(
            "../tests/fixtures/atto-published-manifests-v1.json"
        ))?;
        assert!(cases.len() > 30);
        for case in cases {
            let file = at_root(&Path::new("pkg").join(&case.file))
                .context("test fixture must describe a root entry")?;
            let result = refuse_app(&file)
                .and_then(|()| check(&file, &case.text, "@acme.net.http", "1.4.2"));
            match (result, case.says) {
                (Ok(()), None) => {}
                (Err(error), Some(says)) => {
                    let error = format!("{error:#}");
                    assert!(error.contains(&says), "{}: {error}", case.id);
                }
                (result, says) => bail!("{}: {result:?}, expected {says:?}", case.id),
            }
        }
        Ok(())
    }

    #[test]
    fn a_domain_publishes_under_its_own_name_only() -> Result<()> {
        let publish = |own: &str| {
            let text = format!("[package]\nname = \"{own}\"\n");
            check(".atto.pkg.toml", &text, "com.acme.net.http", "1.4.2")
        };
        publish("com.acme.net.http")?;
        for other in ["@acme.net.http", "http"] {
            let error = format!("{:#}", publish(other).unwrap_err());
            assert!(error.contains("the name of another package"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn a_name_from_another_registry_may_have_a_quoted_part() {
        for good in ["@a.b.c", "@org.'project.1'.foo", "@'a.b'.c.'d.e'"] {
            assert!(is_foreign_name(good), "{good}");
        }
        for bad in [
            "a.b.c",
            "@a.b",
            "@a.'b'.c",
            "@a.'b.c.d",
            "@a.x'b.c'.d",
            "@a.'b.c'x.d",
            "@a.'b..c'.d",
            "@a.'B.c'.d",
            "@a.'b.c''d.e'.f",
        ] {
            assert!(!is_foreign_name(bad), "{bad}");
        }
    }
}
