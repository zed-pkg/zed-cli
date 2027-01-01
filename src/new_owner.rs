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
use zed_interfaces::lockfile::Lockfile;
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::registry::VersionMetadata;

use crate::names::Named;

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
pub(crate) fn owner_to_lock(previous: &Lockfile, chosen: &VersionMetadata) -> Option<String> {
    chosen.owner_id.clone().or_else(|| {
        previous
            .find_by_name(&chosen.key())
            .and_then(|locked| locked.owner_id.clone())
    })
}

/// Ask about every package that would come from a new owner. Without a terminal
/// this refuses, because nobody is there to look. Call it before anything of
/// the package runs and before the project changes.
pub(crate) fn confirm(lock: &Lockfile, resolved: &BTreeMap<String, VersionMetadata>) -> Result<()> {
    let found = changes(lock, resolved);
    if found.is_empty() {
        return Ok(());
    }
    confirm_with(
        &found,
        crate::terminal_context::current().can_prompt,
        &mut io::stdin().lock(),
        &mut io::stderr(),
    )
}

fn confirm_with(
    found: &[Change],
    can_prompt: bool,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<()> {
    writeln!(output, "warning: these packages have a new owner:")?;
    for change in found {
        writeln!(
            output,
            "  {}: you have {}, and {} was published by the new owner",
            change.package, change.locked, change.chosen
        )?;
    }
    writeln!(
        output,
        "Their organization now belongs to somebody else. Look at who that is before you run their code."
    )?;
    if !can_prompt {
        bail!(
            "nothing was installed, because some packages have a new owner. To accept them, run the \
             same command in a terminal, or delete the `owner_id` lines of these packages from \
             {LOCKFILE_FILE}. To keep the versions that you have, run `zed install --frozen`"
        );
    }
    write!(output, "Install from the new owner? [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        return Ok(());
    }
    bail!("nothing was installed. To keep the versions that you have, run `zed install --frozen`")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(owner: Option<&str>) -> Lockfile {
        let owner = owner.map_or(String::new(), |id| format!("owner_id = \"{id}\"\n"));
        Lockfile::parse(&format!(
            "version = 1\n\n[[package]]\norg = \"acme\"\nname = \"http\"\nversion = \"1.0.0\"\n\
             sha256 = \"{}\"\nsize = 1\nformat = \"tar.gz\"\nvcs_tag = \"v1\"\nvcs_commit = \"{}\"\nsource = \"file:///x\"\n{owner}",
            "a".repeat(64),
            "c".repeat(40)
        ))
        .unwrap()
    }

    fn resolved(owner: Option<&str>) -> BTreeMap<String, VersionMetadata> {
        let version: VersionMetadata = serde_json::from_value(serde_json::json!({
            "org": "acme", "name": "http", "version": "1.1.0", "sha256": "b".repeat(64),
            "size": 1, "format": "tar.gz", "vcs_tag": "v1.1", "download_url": "",
            "published_at": "2027-01-01T00:00:00Z", "owner_id": owner,
        }))
        .unwrap();
        BTreeMap::from([(version.key(), version)])
    }

    #[test]
    fn only_another_known_owner_is_a_change() {
        let count = |before, now| changes(&lock(before), &resolved(now)).len();
        assert_eq!(count(Some("one"), Some("two")), 1);
        assert_eq!(count(Some("one"), Some("one")), 0);
        assert_eq!(count(None, Some("two")), 0);
        assert_eq!(count(Some("one"), None), 0);
        assert!(changes(&Lockfile::default(), &resolved(Some("two"))).is_empty());
    }

    #[test]
    fn an_unknown_owner_does_not_erase_the_known_one() {
        let owner = |now| owner_to_lock(&lock(Some("one")), &resolved(now)["acme/http"]);
        assert_eq!(owner(None).as_deref(), Some("one"));
        assert_eq!(owner(Some("two")).as_deref(), Some("two"));
    }

    #[test]
    fn only_a_yes_in_a_terminal_accepts() {
        let found = changes(&lock(Some("one")), &resolved(Some("two")));
        let ask = |can_prompt, answer: &str| {
            let mut output = Vec::new();
            let result = confirm_with(&found, can_prompt, &mut answer.as_bytes(), &mut output);
            (result.is_ok(), String::from_utf8(output).unwrap())
        };
        let (accepted, shown) = ask(true, "y\n");
        assert!(accepted);
        assert!(
            shown.contains("acme/http: you have 1.0.0, and 1.1.0"),
            "{shown}"
        );
        for (can_prompt, answer) in [(true, "\n"), (true, "no\n"), (true, ""), (false, "y\n")] {
            assert!(!ask(can_prompt, answer).0, "{can_prompt} {answer:?}");
        }
    }
}
