//! Ask before a project gets code from a new owner.
//!
//! An organization can change hands, and then the same package name leads to
//! code from somebody else. The registry gives each holder of an organization
//! an id and writes it on every version they publish. The lockfile keeps the
//! one of the locked version, so a change shows at the next update.
//!
//! A frozen install never asks, because it takes only what is locked.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use anyhow::{Result, bail};
use zed_interfaces::lockfile::{LockedPackage, Lockfile};
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::registry::VersionMetadata;

/// A package whose chosen version is from another owner than the locked one.
#[derive(Debug, PartialEq, Eq)]
struct Change {
    package: String,
    locked: String,
    chosen: String,
}

fn changes(lock: &Lockfile, resolved: &BTreeMap<String, VersionMetadata>) -> Vec<Change> {
    resolved
        .iter()
        .filter_map(|(package, chosen)| {
            let locked = lock.find_by_name(package)?;
            let (before, now) = (locked.owner_id.as_ref()?, chosen.owner_id.as_ref()?);
            (before != now).then(|| Change {
                package: package.clone(),
                locked: locked.version.clone(),
                chosen: chosen.version.clone(),
            })
        })
        .collect()
}

/// The owner to write into the lockfile. A mirror may not know it. Then the
/// one from before stays, so that the next update still has something to compare.
pub(crate) fn owner_to_lock(
    chosen: &VersionMetadata,
    locked: Option<&LockedPackage>,
) -> Option<String> {
    let before = || locked.and_then(|package| package.owner_id.clone());
    chosen.owner_id.clone().or_else(before)
}

fn notice(found: &[Change]) -> String {
    let lines: String = found
        .iter()
        .map(|change| {
            format!(
                "  {}: you have {}, and {} was published by the new owner\n",
                change.package, change.locked, change.chosen
            )
        })
        .collect();
    format!(
        "warning: these packages have a new owner:\n{lines}\
         Their organization now belongs to somebody else. Look at who that is before you run their code.\n"
    )
}

fn is_yes(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Ask about every package that would come from a new owner. Without a terminal
/// this refuses, because nobody is there to look. Call it before anything of
/// the package runs and before the project changes.
pub(crate) fn confirm(lock: &Lockfile, resolved: &BTreeMap<String, VersionMetadata>) -> Result<()> {
    let found = changes(lock, resolved);
    if found.is_empty() {
        return Ok(());
    }
    io::stderr().write_all(notice(&found).as_bytes())?;
    if !crate::terminal_context::current().can_prompt {
        bail!(
            "nothing was installed, because some packages have a new owner. To accept them, run the \
             same command in a terminal, or delete the `owner_id` lines of these packages from \
             {LOCKFILE_FILE}. To keep the versions that you have, run `zed install --frozen`"
        );
    }
    io::stderr().write_all(b"Install from the new owner? [y/N] ")?;
    let answer = io::stdin().lock().lines().next().transpose()?;
    if answer.is_some_and(|answer| is_yes(&answer)) {
        return Ok(());
    }
    bail!("nothing was installed. To keep the versions that you have, run `zed install --frozen`")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(owner: Option<&str>) -> Result<Lockfile> {
        let owner = owner.map_or(String::new(), |id| format!("owner_id = \"{id}\"\n"));
        Ok(Lockfile::parse(&format!(
            "version = 1\n\n[[package]]\norg = \"acme\"\nname = \"http\"\nversion = \"1.0.0\"\n\
             sha256 = \"{}\"\nsize = 1\nformat = \"tar.gz\"\nvcs_tag = \"v1\"\n\
             vcs_commit = \"{}\"\nsource = \"file:///x\"\n{owner}",
            "a".repeat(64),
            "c".repeat(40)
        ))?)
    }

    fn resolved(owner: Option<&str>) -> Result<BTreeMap<String, VersionMetadata>> {
        let version: VersionMetadata = serde_json::from_value(serde_json::json!({
            "org": "acme", "name": "http", "version": "1.1.0", "sha256": "b".repeat(64),
            "size": 1, "format": "tar.gz", "vcs_tag": "v1.1", "download_url": "",
            "published_at": "2027-01-01T00:00:00Z", "owner_id": owner,
        }))?;
        Ok(BTreeMap::from([("acme/http".to_owned(), version)]))
    }

    #[test]
    fn only_another_known_owner_is_a_change() -> Result<()> {
        let count = |before, now| anyhow::Ok(changes(&lock(before)?, &resolved(now)?).len());
        assert_eq!(count(Some("one"), Some("two"))?, 1);
        assert_eq!(count(Some("one"), Some("one"))?, 0);
        assert_eq!(count(None, Some("two"))?, 0);
        assert_eq!(count(Some("one"), None)?, 0);
        assert!(changes(&Lockfile::default(), &resolved(Some("two"))?).is_empty());
        Ok(())
    }

    #[test]
    fn an_unknown_owner_does_not_erase_the_known_one() -> Result<()> {
        let lock = lock(Some("one"))?;
        let owner = |now| {
            let versions = resolved(now)?;
            anyhow::Ok(owner_to_lock(
                &versions["acme/http"],
                lock.find_by_name("acme/http"),
            ))
        };
        assert_eq!(owner(None)?.as_deref(), Some("one"));
        assert_eq!(owner(Some("two"))?.as_deref(), Some("two"));
        Ok(())
    }

    #[test]
    fn only_a_clear_yes_accepts() {
        assert!(["y", "Y\n", " yes "].into_iter().all(is_yes));
        assert!(!["", "\n", "n", "no", "yy"].into_iter().any(is_yes));
    }
}
