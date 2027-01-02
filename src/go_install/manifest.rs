//! The part of `go.mod` that is supported: `module`, `go` `require`, and root `exclude`.

use super::Requirement;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use super::version::Pin;

const MAX_REQUIREMENTS: usize = 32;

#[derive(Debug)]
pub(super) struct Manifest {
    pub(super) name: String,
    pub(super) go: GoVersion,
    pub(super) requirements: BTreeMap<String, Pin>,
}

/// The version in a `go` directive, as written and as numbers.
#[derive(Debug, Clone)]
pub(super) struct GoVersion {
    pub(super) text: String,
    pub(super) numbers: [u32; 3],
}

impl GoVersion {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let number = |part: Option<&str>| {
            part.filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|digits| digits.parse::<u32>().ok())
        };
        let parts = text.split('.').collect::<Vec<_>>();
        if parts[0] != "1" || parts.len() > 3 {
            return None;
        }
        let minor = number(parts.get(1).copied())?;
        let patch = match parts.get(2) {
            Some(digits) => number(Some(digits))?,
            None => 0,
        };
        Some(Self {
            text: text.to_owned(),
            numbers: [1, minor, patch],
        })
    }
}

/// The words of each line that has any, without comments.
pub(super) fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
    text.lines()
        .map(|line| line.split_once("//").map_or(line, |(before, _)| before))
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|row| !row.is_empty())
}

/// `example.com/name`: a host with a dot, then at least one more segment.
pub(super) fn is_module_path(path: &str) -> bool {
    let Some((host, rest)) = path.split_once('/') else {
        return false;
    };
    let is_label = |label: &str| {
        !label.is_empty()
            && label
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    };
    host.contains('.') && host.split('.').all(is_label) && rest.split('/').all(is_segment)
}

pub(super) fn is_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.starts_with(['.', '-'])
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

pub(super) fn parse_manifest(raw: &[u8]) -> Result<Manifest> {
    let (manifest, excluded) = parse_main_manifest(raw)?;
    ensure!(
        excluded.is_empty(),
        "exclude only supported in standalone main module"
    );
    Ok(manifest)
}

pub(super) fn parse_main_manifest(raw: &[u8]) -> Result<(Manifest, BTreeSet<Requirement>)> {
    let text = std::str::from_utf8(raw).context("invalid go.mod")?;
    let parsed = rows(text).try_fold(Partial::default(), |partial, row| partial.with(&row))?;
    match parsed {
        Partial {
            name: Some(name),
            go: Some(go),
            requirements,
            excluded,
            block: None,
        } if !requirements.contains_key(&name) => {
            ensure!(
                excluded.is_empty() || go.numbers >= [1, 16, 0],
                "exclude requires Go 1.16 or newer"
            );
            ensure!(
                !excluded
                    .iter()
                    .any(|(path, pin)| requirements.get(path) == Some(pin)),
                "excluded direct requirement"
            );
            Ok((
                Manifest {
                    name,
                    go,
                    requirements,
                },
                excluded,
            ))
        }
        Partial { .. } => bail!("invalid go.mod"),
    }
}

#[derive(Clone, Copy)]
enum Block {
    Require,
    Exclude,
}

#[derive(Default)]
struct Partial {
    name: Option<String>,
    go: Option<GoVersion>,
    requirements: BTreeMap<String, Pin>,
    excluded: BTreeSet<Requirement>,
    block: Option<Block>,
}

impl Partial {
    fn with(self, row: &[&str]) -> Result<Self> {
        match (self.block, row) {
            (None, ["require", "("]) => Ok(Self {
                block: Some(Block::Require),
                ..self
            }),
            (None, ["exclude", "("]) => Ok(Self {
                block: Some(Block::Exclude),
                ..self
            }),
            (Some(_), [")"]) => Ok(Self {
                block: None,
                ..self
            }),
            (None, ["module", rest @ ..]) => match rest {
                [name] if self.name.is_none() && is_module_path(name) => Ok(Self {
                    name: Some((*name).to_owned()),
                    ..self
                }),
                [..] => bail!("bad module"),
            },
            (None, ["go", rest @ ..]) => match rest {
                [version] if self.go.is_none() => Ok(Self {
                    go: Some(GoVersion::parse(version).context("bad go directive")?),
                    ..self
                }),
                [..] => bail!("bad go directive"),
            },
            (None, ["require", path, pin]) | (Some(Block::Require), [path, pin]) => {
                self.requiring(path, pin)
            }
            (None, ["exclude", path, pin]) | (Some(Block::Exclude), [path, pin]) => {
                self.excluding(path, pin)
            }
            (None, ["exclude", ..]) | (Some(Block::Exclude), [..]) => bail!("bad exclude"),
            (None, ["require", ..]) | (Some(Block::Require), [..]) => bail!("bad require"),
            (None, [..]) => bail!("unsupported go.mod directive"),
        }
    }

    fn excluding(mut self, path: &str, pin: &str) -> Result<Self> {
        let pin = Pin::parse(pin)?;
        ensure!(
            is_module_path(path) && has_matching_major(path, pin.major()),
            "invalid excluded module"
        );
        ensure!(
            self.excluded.len() < MAX_REQUIREMENTS && self.excluded.insert((path.to_owned(), pin)),
            "duplicate or excessive exclusions"
        );
        Ok(self)
    }

    fn requiring(mut self, path: &str, pin: &str) -> Result<Self> {
        ensure!(is_module_path(path), "bad require");
        let pin = Pin::parse(pin)?;
        ensure!(
            has_matching_major(path, pin.major()),
            "major suffix mismatch"
        );
        ensure!(
            self.requirements.len() < MAX_REQUIREMENTS
                && self.requirements.insert(path.to_owned(), pin).is_none(),
            "invalid pin"
        );
        Ok(self)
    }
}

/// From version 2 on, a module path ends with its major version.
fn has_matching_major(path: &str, major: u64) -> bool {
    let suffix = path
        .rsplit_once("/v")
        .map(|(_, digits)| digits)
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()));
    match suffix {
        Some(digits) => major > 1 && digits == major.to_string(),
        None => major <= 1,
    }
}
