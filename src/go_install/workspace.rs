//! `go.work` with direct child folders as members.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;

use anyhow::{Context, Result, bail, ensure};

use super::checksum::{Sums, manifest_sum, parse_sums};
use super::manifest::{GoVersion, Manifest, is_segment, parse_manifest, rows};
use super::version::Pin;
use super::{Inputs, MIB, files};

const MAX_MEMBERS: usize = 32;
const MAX_SUMS: usize = 16_384;
const MAX_SUMS_SIZE: u64 = 4 * MIB;
/// The first Go version with workspaces.
const OLDEST: [u32; 3] = [1, 18, 0];

pub(super) fn read(directory: &File) -> Result<Inputs> {
    let raw = files::read(directory, "go.work", MIB)?.context("missing go.work")?;
    let workspace = parse_workspace(&raw)?;
    let start = merge_sums(Sums::new(), directory, "go.work.sum")?;
    let (members, sums) = workspace.folders.iter().try_fold(
        (BTreeMap::new(), start),
        |(members, sums), folder| {
            let member = files::open_directory(directory, folder)?;
            let raw = files::read(&member, "go.mod", MIB)?
                .with_context(|| format!("missing {folder}/go.mod"))?;
            let manifest = parse_manifest(&raw).with_context(|| format!("{folder}/go.mod"))?;
            ensure!(
                manifest.go.numbers <= workspace.go.numbers,
                "workspace go version too low"
            );
            Ok((
                with_member(members, manifest)?,
                merge_sums(sums, &member, "go.sum")?,
            ))
        },
    )?;

    let requirements = members
        .values()
        .flatten()
        .map(|(path, pin)| (path.clone(), pin.clone()))
        .collect::<BTreeSet<_>>();
    // In ascending order, so the highest version of each module stays.
    let direct = requirements.iter().cloned().collect::<BTreeMap<_, _>>();
    ensure!(
        members.keys().all(|name| !direct.contains_key(name)),
        "local workspace dependency unsupported"
    );
    ensure!(
        requirements
            .iter()
            .all(|(path, pin)| manifest_sum(&sums, path, pin).is_some()),
        "missing workspace go.mod pin"
    );
    let raw_sums = sums
        .iter()
        .map(|((path, version), hash)| format!("{path} {version} {hash}\n"))
        .collect::<String>()
        .into_bytes();
    ensure!(
        raw_sums.len() as u64 <= MAX_SUMS_SIZE,
        "workspace sums too large"
    );
    Ok(Inputs {
        excluded: Default::default(),
        name: members.keys().next().context("invalid go.work")?.clone(),
        go: workspace.go,
        direct,
        sums,
        raw_sums,
        members: members.into_keys().collect(),
        requirements,
    })
}

type MemberRequirements = BTreeMap<String, BTreeMap<String, Pin>>;

fn with_member(mut members: MemberRequirements, manifest: Manifest) -> Result<MemberRequirements> {
    ensure!(
        members
            .insert(manifest.name, manifest.requirements)
            .is_none(),
        "duplicate workspace module"
    );
    Ok(members)
}

fn merge_sums(sums: Sums, directory: &File, name: &str) -> Result<Sums> {
    let Some(raw) = files::read(directory, name, MIB)? else {
        return Ok(sums);
    };
    let merged = parse_sums(&raw)?
        .into_iter()
        .try_fold(sums, |mut sums, (key, hash)| {
            let known = sums.entry(key).or_insert_with(|| hash.clone());
            ensure!(*known == hash, "conflicting workspace checksums");
            Ok(sums)
        })?;
    ensure!(merged.len() <= MAX_SUMS, "too many workspace checksums");
    Ok(merged)
}

struct Workspace {
    go: GoVersion,
    folders: BTreeSet<String>,
}

fn parse_workspace(raw: &[u8]) -> Result<Workspace> {
    let text = std::str::from_utf8(raw).context("invalid go.work")?;
    let parsed = rows(text).try_fold(Partial::default(), |partial, row| partial.with(&row))?;
    match parsed {
        Partial {
            go: Some(go),
            folders,
            in_block: false,
        } if !folders.is_empty() => {
            ensure!(go.numbers >= OLDEST, "unsupported workspace version");
            Ok(Workspace { go, folders })
        }
        Partial { .. } => bail!("invalid go.work"),
    }
}

#[derive(Default)]
struct Partial {
    go: Option<GoVersion>,
    folders: BTreeSet<String>,
    in_block: bool,
}

impl Partial {
    fn with(self, row: &[&str]) -> Result<Self> {
        match (self.in_block, row) {
            (false, ["go", rest @ ..]) => match rest {
                [version] if self.go.is_none() => Ok(Self {
                    go: Some(GoVersion::parse(version).context("bad workspace go version")?),
                    ..self
                }),
                [..] => bail!("bad workspace go version"),
            },
            (false, ["use", "("]) => Ok(Self {
                in_block: true,
                ..self
            }),
            (true, [")"]) => Ok(Self {
                in_block: false,
                ..self
            }),
            (false, ["use", folder]) | (true, [folder]) => self.using(folder),
            (false, ["use", ..]) | (true, [..]) => bail!("unsupported workspace path"),
            (false, [..]) => bail!("unsupported go.work directive"),
        }
    }

    fn using(mut self, folder: &str) -> Result<Self> {
        let name = folder
            .strip_prefix("./")
            .filter(|name| name.len() <= 128 && is_segment(name))
            .context("unsupported workspace path")?;
        ensure!(
            self.folders.len() < MAX_MEMBERS && self.folders.insert(name.to_owned()),
            "duplicate or excessive workspace members"
        );
        Ok(self)
    }
}
