//! npm version ranges and dependency requirements, by the rules of node-semver.
use anyhow::{Context, Result, bail, ensure};
use semver::{BuildMetadata, Prerelease, Version};

const MAX_INTEGER: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Less,
    LessEq,
    Greater,
    GreaterEq,
    Equal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Comparator {
    op: Op,
    version: Version,
}

/// Alternatives, each a list of comparators that must all hold. An empty list
/// accepts every version that is not a prerelease.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Range(Vec<Vec<Comparator>>);

/// What a dependency's value in `package.json` asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Spec {
    /// From the registry, under another name when it is an `npm:` alias.
    Registry { name: Option<String>, want: Want },
    /// Git, a URL, a folder or a workspace protocol.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Want {
    Range(Range),
    Tag(String),
}

impl Spec {
    pub(super) fn parse(text: &str) -> Result<Self> {
        let text = text.trim();
        if let Some(alias) = text.strip_prefix("npm:") {
            let at = alias.rfind('@').filter(|at| *at > 0);
            let (name, want) = at.map_or((alias, ""), |at| (&alias[..at], &alias[at + 1..]));
            ensure!(super::valid_name(name), "invalid alias `{text}`");
            return Ok(Self::Registry {
                name: Some(name.to_owned()),
                want: Want::parse(want)?,
            });
        }
        if text.contains([':', '/', '#']) {
            return Ok(Self::Other);
        }
        Ok(Self::Registry {
            name: None,
            want: Want::parse(text)?,
        })
    }
}

impl Want {
    /// `*`, which also accepts a folder without a version.
    pub(super) fn any() -> Self {
        Self::Range(Range(vec![Vec::new()]))
    }

    fn parse(text: &str) -> Result<Self> {
        if let Ok(range) = Range::parse(text) {
            return Ok(Self::Range(range));
        }
        let tag = text.starts_with(|c: char| c.is_ascii_alphabetic())
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        ensure!(tag, "invalid version range `{text}`");
        Ok(Self::Tag(text.to_owned()))
    }

    /// Whether a locked version is acceptable. A lock does not record what a
    /// tag meant, so any version is.
    pub(super) fn accepts(&self, version: &str) -> bool {
        match self {
            Self::Range(range) => parse_version(version).is_ok_and(|v| range.accepts(&v)),
            Self::Tag(_) => true,
        }
    }
}

/// A version as npm reads it: a leading `v` or `=` does not count.
pub(super) fn parse_version(text: &str) -> Result<Version> {
    let text = text.trim().trim_start_matches(['=', 'v', ' ']);
    let version =
        Version::parse(text).with_context(|| format!("`{text}` is not a version number"))?;
    ensure!(
        version.major.max(version.minor).max(version.patch) <= MAX_INTEGER,
        "`{text}` has too large a number"
    );
    Ok(version)
}

impl Range {
    pub(super) fn parse(text: &str) -> Result<Self> {
        ensure!(text.len() <= 1024, "version range is too long");
        text.split("||")
            .map(|part| comparators(part.trim()))
            .collect::<Result<_>>()
            .map(Self)
    }

    pub(super) fn is_any(&self) -> bool {
        self.0.iter().any(Vec::is_empty)
    }

    pub(super) fn accepts(&self, version: &Version) -> bool {
        self.0.iter().any(|all| {
            let holds = all.iter().all(|c| c.accepts(version));
            // A prerelease counts only for a range that names a prerelease of
            // the same version.
            let admitted = version.pre.is_empty()
                || all.iter().any(|c| {
                    !c.version.pre.is_empty()
                        && (c.version.major, c.version.minor, c.version.patch)
                            == (version.major, version.minor, version.patch)
                });
            holds && admitted
        })
    }
}

impl Comparator {
    fn accepts(&self, version: &Version) -> bool {
        let order = version.cmp_precedence(&self.version);
        match self.op {
            Op::Less => order.is_lt(),
            Op::LessEq => order.is_le(),
            Op::Greater => order.is_gt(),
            Op::GreaterEq => order.is_ge(),
            Op::Equal => order.is_eq(),
        }
    }
}

/// `1`, `1.2`, `1.2.x` or a full version. Missing numbers are None.
struct Partial {
    major: Option<u64>,
    minor: Option<u64>,
    patch: Option<u64>,
    pre: Prerelease,
}

fn version(major: u64, minor: u64, patch: u64, pre: Prerelease) -> Version {
    Version {
        major,
        minor,
        patch,
        pre,
        build: BuildMetadata::EMPTY,
    }
}

/// The lowest prerelease, so `<2.0.0-0` also refuses `2.0.0-alpha`.
fn lowest() -> Prerelease {
    Prerelease::new("0").unwrap_or(Prerelease::EMPTY)
}

impl Partial {
    fn parse(text: &str) -> Result<Self> {
        let text = text.trim_start_matches(['=', 'v']);
        let text = text.split_once('+').map_or(text, |(main, _)| main);
        let (numbers, pre) = text.split_once('-').unwrap_or((text, ""));
        let part = |number: Option<&str>| -> Result<Option<u64>> {
            match number {
                None | Some("" | "x" | "X" | "*") => Ok(None),
                Some(number) => {
                    ensure!(
                        number.bytes().all(|b| b.is_ascii_digit())
                            && (number == "0" || !number.starts_with('0')),
                        "invalid version `{text}`"
                    );
                    let number = number.parse::<u64>()?;
                    ensure!(number <= MAX_INTEGER, "too large a number in `{text}`");
                    Ok(Some(number))
                }
            }
        };
        let parts: Vec<_> = numbers.split('.').take(4).collect();
        ensure!(parts.len() <= 3, "invalid version `{text}`");
        let major = part(parts.first().copied())?;
        let minor = part(parts.get(1).copied())?;
        let patch = part(parts.get(2).copied())?;
        let minor = major.and(minor);
        let patch = minor.and(patch);
        let pre = if patch.is_some() {
            Prerelease::new(pre)?
        } else {
            Prerelease::EMPTY
        };
        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// With zeros for what is missing.
    fn floor(&self) -> Version {
        version(
            self.major.unwrap_or(0),
            self.minor.unwrap_or(0),
            self.patch.unwrap_or(0),
            self.pre.clone(),
        )
    }

    /// The first version after all that `1` or `1.2` stands for. None for a
    /// full version and for `*`.
    fn after(&self, pre: Prerelease) -> Option<Version> {
        match (self.major, self.minor, self.patch) {
            (Some(major), None, _) => Some(version(major + 1, 0, 0, pre)),
            (Some(major), Some(minor), None) => Some(version(major, minor + 1, 0, pre)),
            (None, _, _) | (Some(_), Some(_), Some(_)) => None,
        }
    }
}

fn comparators(text: &str) -> Result<Vec<Comparator>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if let [from, "-", to] = words[..] {
        let (from, to) = (Partial::parse(from)?, Partial::parse(to)?);
        let lower = from.major.map(|_| Comparator {
            op: Op::GreaterEq,
            version: from.floor(),
        });
        let upper = match to.after(lowest()) {
            Some(version) => Some(Comparator {
                op: Op::Less,
                version,
            }),
            None => to.major.map(|_| Comparator {
                op: Op::LessEq,
                version: to.floor(),
            }),
        };
        return Ok(lower.into_iter().chain(upper).collect());
    }
    // An operator may be separated from its version by spaces.
    let (all, pending) = words.into_iter().try_fold(
        (Vec::new(), String::new()),
        |(mut all, mut pending), word| -> Result<_> {
            pending.push_str(word);
            if !pending.bytes().all(|b| b"<>=~^".contains(&b)) {
                all.extend(comparator(&pending)?);
                pending.clear();
            }
            Ok((all, pending))
        },
    )?;
    ensure!(pending.is_empty(), "invalid version range `{text}`");
    Ok(all)
}

fn comparator(text: &str) -> Result<Vec<Comparator>> {
    let split = text
        .find(|c: char| !"<>=~^".contains(c))
        .unwrap_or(text.len());
    let (op, rest) = text.split_at(split);
    let partial = Partial::parse(rest)?;
    let one = |op, version| vec![Comparator { op, version }];
    let from_to = |to: Version| {
        vec![
            Comparator {
                op: Op::GreaterEq,
                version: partial.floor(),
            },
            Comparator {
                op: Op::Less,
                version: to,
            },
        ]
    };
    let Some(major) = partial.major else {
        // `>*` and `<*` accept nothing.
        return match op {
            "" | "=" | "^" | "~" | "~>" | ">=" | "<=" => Ok(Vec::new()),
            ">" | "<" => Ok(one(Op::Less, version(0, 0, 0, lowest()))),
            unknown => bail!("invalid version range `{text}` (operator `{unknown}`)"),
        };
    };
    let after = partial.after(lowest());
    Ok(match op {
        "" | "=" => after.map_or_else(|| one(Op::Equal, partial.floor()), from_to),
        "^" => from_to(match (major, partial.minor, partial.patch) {
            (0, Some(0), Some(patch)) => version(0, 0, patch + 1, lowest()),
            (0, Some(minor), _) => version(0, minor + 1, 0, lowest()),
            (0, None, _) | (1.., _, _) => version(major + 1, 0, 0, lowest()),
        }),
        "~" | "~>" => from_to(match partial.minor {
            Some(minor) => version(major, minor + 1, 0, lowest()),
            None => version(major + 1, 0, 0, lowest()),
        }),
        ">" => match partial.after(Prerelease::EMPTY) {
            Some(next) => one(Op::GreaterEq, next),
            None => one(Op::Greater, partial.floor()),
        },
        ">=" => one(Op::GreaterEq, partial.floor()),
        "<" if after.is_some() => one(
            Op::Less,
            version(major, partial.minor.unwrap_or(0), 0, lowest()),
        ),
        "<" => one(Op::Less, partial.floor()),
        "<=" => after.map_or_else(
            || one(Op::LessEq, partial.floor()),
            |next| one(Op::Less, next),
        ),
        unknown => bail!("invalid version range `{text}` (operator `{unknown}`)"),
    })
}

#[cfg(test)]
mod tests;
