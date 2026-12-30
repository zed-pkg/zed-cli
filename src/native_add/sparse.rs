//! Opt-in exact crates.io resolution for standalone projects with independent leaves.
use super::{LIMIT, read};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io::Read, path::Path, time::Duration};

const SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";

fn sparse_path(name: &str) -> Result<String> {
    ensure!(
        (1..=64).contains(&name.len())
            && name.as_bytes()[0].is_ascii_alphabetic()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)),
        "invalid native crate name"
    );
    Ok(match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    })
}

fn checksum(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn select(body: &str, name: &str, version: &str) -> Result<String> {
    let mut found = None;
    for line in body.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["vers"] != version {
            continue;
        }
        ensure!(
            found.is_none() && row["name"] == name,
            "ambiguous sparse identity"
        );
        ensure!(row["yanked"] == false, "yanked or incomplete sparse record");
        ensure!(
            row.get("v").is_none_or(|v| v == 1 || v == 2),
            "unsupported sparse schema"
        );
        for field in ["features", "features2"] {
            if field == "features2" && row.get(field).is_none() {
                continue;
            }
            let features = row[field].as_object().context("invalid feature map")?;
            ensure!(
                features
                    .get("default")
                    .is_none_or(|d| d.as_array().is_some_and(Vec::is_empty)),
                "unsupported default features"
            );
        }
        for dep in row["deps"].as_array().context("missing dependency list")? {
            ensure!(
                dep["kind"] == "dev"
                    || (dep["optional"] == true
                        && matches!(dep["kind"].as_str(), Some("normal" | "build"))),
                "requires transitive resolution"
            );
        }
        let sum = row["cksum"].as_str().context("missing checksum")?;
        ensure!(checksum(sum), "invalid sparse checksum");
        found = Some(sum.to_owned());
    }
    found.context("exact crate version not found")
}

fn fetch(name: &str, version: &str) -> Result<String> {
    ensure!(
        std::env::var_os("ZED_CRATE_OFFLINE").is_none(),
        "native sparse resolution needs index access"
    );
    let path = sparse_path(name)?;
    let response = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?
        .get(format!("https://index.crates.io/{path}"))
        .send()?;
    ensure!(
        response.status().as_u16() == 200,
        "sparse index returned {}",
        response.status()
    );
    let mut body = String::new();
    response.take(LIMIT + 1).read_to_string(&mut body)?;
    ensure!(body.len() as u64 <= LIMIT, "sparse response too large");
    select(&body, name, version)
}

type Pins = BTreeMap<String, (String, String)>;

fn render(root: &str, version: &str, format: i64, pins: &Pins) -> Result<String> {
    let mut entries = BTreeMap::new();
    let mut local = format!("[[package]]\nname = \"{root}\"\nversion = \"{version}\"\n");
    if !pins.is_empty() {
        local.push_str(&format!(
            "dependencies = {}\n",
            serde_json::to_string(&pins.keys().collect::<Vec<_>>())?
        ));
    }
    entries.insert(root, local);
    for (name, (v, sum)) in pins {
        entries.insert(name.as_str(),format!("[[package]]\nname = \"{name}\"\nversion = \"{v}\"\nsource = \"{SOURCE}\"\nchecksum = \"{sum}\"\n"));
    }
    Ok(format!(
        "version = {format}\n\n{}",
        entries.into_values().collect::<Vec<_>>().join("\n")
    ))
}

pub(super) fn add(dir: &Path, raw: &str, name: &str, version: &str) -> Result<()> {
    sparse_path(name)?;
    let mut doc = raw.parse::<toml::Table>()?;
    ensure!(
        doc.keys().all(|s| matches!(
            s.as_str(),
            "package" | "dependencies" | "lib" | "bin" | "profile" | "lints"
        )),
        "unsupported Cargo project layout"
    );
    let package = doc
        .get("package")
        .and_then(|v| v.as_table())
        .context("standalone package required")?;
    ensure!(!package.contains_key("workspace"), "unsupported workspace");
    let root = package
        .get("name")
        .and_then(|v| v.as_str())
        .context("missing package name")?
        .to_owned();
    sparse_path(&root)?;
    ensure!(root != name, "self dependency");
    let root_version = semver::Version::parse(
        package
            .get("version")
            .and_then(|v| v.as_str())
            .context("missing package version")?,
    )?
    .to_string();
    let deps = doc
        .entry("dependencies")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
        .as_table_mut()
        .context("invalid dependencies")?;
    ensure!(!deps.contains_key(name), "dependency already declared");
    ensure!(deps.len() < 128, "too many native crates");
    let mut pins = Pins::new();
    let lock = dir.join("Cargo.lock");
    let mut format = 4;
    if let Some(bytes) = read(&lock)? {
        let old = std::str::from_utf8(&bytes)?.parse::<toml::Table>()?;
        format = old
            .get("version")
            .and_then(|v| v.as_integer())
            .context("missing lock version")?;
        ensure!(matches!(format, 3 | 4), "unsupported lock");
        for p in old
            .get("package")
            .and_then(|v| v.as_array())
            .context("missing locked packages")?
        {
            let id = p
                .get("name")
                .and_then(|s| s.as_str())
                .context("invalid locked name")?;
            if id == root {
                continue;
            }
            sparse_path(id)?;
            let v = p
                .get("version")
                .and_then(|s| s.as_str())
                .context("invalid locked version")?;
            semver::Version::parse(v)?;
            let sum = p
                .get("checksum")
                .and_then(|s| s.as_str())
                .context("missing checksum")?;
            ensure!(
                checksum(sum)
                    && deps.get(id).and_then(|s| s.as_str()) == Some(format!("={v}").as_str()),
                "dependency pin drift"
            );
            pins.insert(id.to_owned(), (v.to_owned(), sum.to_owned()));
        }
        ensure!(
            old == render(&root, &root_version, format, &pins)?.parse::<toml::Table>()?,
            "unsupported or stale lock"
        );
    }
    ensure!(
        pins.len() == deps.len(),
        "requires exact locked dependencies"
    );
    deps.insert(name.to_owned(), toml::Value::String(format!("={version}")));
    let mut edited = raw.to_owned();
    if let Some(index) = raw.lines().position(|l| l.trim() == "[dependencies]") {
        let offset = raw
            .split_inclusive('\n')
            .take(index + 1)
            .map(str::len)
            .sum();
        edited.insert_str(offset, &format!("\n{name} = \"={version}\"\n"));
    } else {
        edited.push_str(&format!("\n[dependencies]\n{name} = \"={version}\"\n"));
    }
    ensure!(
        edited.parse::<toml::Table>()? == doc,
        "unsupported manifest edit"
    );
    pins.insert(name.into(), (version.into(), fetch(name, version)?));
    fs::write(dir.join("Cargo.toml"), edited)?;
    fs::write(lock, render(&root, &root_version, format, &pins)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn path_layout() -> Result<()> {
        for (name, expected) in [
            ("a", "1/a"),
            ("ab", "2/ab"),
            ("abc", "3/a/abc"),
            ("itoa", "it/oa/itoa"),
        ] {
            assert_eq!(sparse_path(name)?, expected);
        }
        for name in ["", "../itoa", "_a", "A", "a/b", "🍏"] {
            assert!(sparse_path(name).is_err());
        }
        Ok(())
    }
    #[test]
    fn exact_record() -> Result<()> {
        let sum = "a".repeat(64);
        let row = json!({"name":"itoa","vers":"1.0.18","yanked":false,"cksum":sum,"features":{},"deps":[{"kind":"dev"},{"kind":"normal","optional":true}]});
        let run = |s: &str| select(s, "itoa", "1.0.18");
        assert_eq!(run(&row.to_string())?, sum);
        assert!(run(&format!("{row}\n{row}")).is_err());
        for (key, value) in [
            ("v", json!(3)),
            ("name", json!("other")),
            ("vers", json!("1.0.17")),
            ("yanked", json!(true)),
            ("cksum", json!("bad")),
            ("features2", json!({"default":["activate"]})),
            ("deps", json!([{"kind":"build","optional":false}])),
        ] {
            let mut invalid = row.clone();
            invalid[key] = value;
            assert!(run(&invalid.to_string()).is_err(), "{key}");
        }
        Ok(())
    }
}
