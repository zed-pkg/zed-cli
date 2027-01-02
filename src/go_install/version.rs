//! Stable versions and pinned pseudo-versions.

use std::fmt;

use anyhow::{Context, Result, ensure};
use semver::Version;

/// `vX.Y.Z`, `vX.0.0-<time>-<revision>` or `vX.Y.Z-0.<time>-<revision>`. The
/// order is the one of semantic versions, which sorts a pseudo-version before
/// the release it leads to, and two pseudo-versions by their time.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Pin(Version);

impl Pin {
    pub(super) fn parse(text: &str) -> Result<Self> {
        ensure!(text.len() < 64, "invalid pin");
        let version = text
            .strip_prefix('v')
            .and_then(|version| Version::parse(version).ok())
            .filter(|version| version.build.is_empty())
            .context("invalid pin")?;
        if !version.pre.is_empty() {
            ensure_pseudo_version(&version)?;
        }
        Ok(Self(version))
    }

    pub(super) fn major(&self) -> u64 {
        self.0.major
    }
}

impl fmt::Display for Pin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "v{}", self.0)
    }
}

fn ensure_pseudo_version(version: &Version) -> Result<()> {
    let pre = version.pre.as_str();
    let after_release = pre.strip_prefix("0.");
    let (time, revision) = after_release
        .unwrap_or(pre)
        .split_once('-')
        .context("invalid pin")?;
    ensure!(
        time.len() == 14
            && time.bytes().all(|byte| byte.is_ascii_digit())
            && revision.len() == 12
            && revision
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "invalid pin"
    );
    ensure!(
        if after_release.is_some() {
            version.patch != 0
        } else {
            version.minor == 0 && version.patch == 0
        },
        "invalid pseudo-version base"
    );
    ensure!(is_time(time), "invalid pseudo-version time");
    Ok(())
}

/// Is this `YYYYMMDDhhmmss` a time that exists?
fn is_time(digits: &str) -> bool {
    let number = |from: usize, to: usize| digits[from..to].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (number(0, 4), number(4, 6), number(6, 8));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        0 | 13.. => 0,
    };
    year > 0
        && (1..=days).contains(&day)
        && number(8, 10) < 24
        && number(10, 12) < 60
        && number(12, 14) < 60
}
