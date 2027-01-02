use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use zed_interfaces::vcs::Vcs;

fn run(dir: &Path, program: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(program)
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("HGPLAIN", "1")
        .env("PAGER", "cat")
        .output()
        .with_context(|| format!("failed to run `{program}` (is it installed?)"))?;
    if !output.status.success() {
        bail!(
            "`{program} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

// In jj a normal checkout has an empty working-copy commit above the
// revision to release. Snapshot once before testing emptiness. Never resolve a
// tag through a bookmark, a change ID, a remote or a user-supplied revset.
fn jj_clean(dir: &Path) -> Result<bool> {
    let value = run(
        dir,
        "jj",
        &[
            "log",
            "--no-graph",
            "-r",
            "@",
            "-T",
            "empty && parents.len() == 1 && !conflict && !parents.any(|p| p.conflict())",
        ],
    )?;
    Ok(value == "true")
}

fn jj_tag_commit(dir: &Path, tag: &str) -> Result<Option<String>> {
    let name = format!("exact:{tag}");
    let value = run(
        dir,
        "jj",
        &[
            "tag",
            "list",
            "-T",
            r#"if(!remote && normal_target, normal_target.commit_id() ++ "\n")"#,
            "--",
            &name,
        ],
    )?;
    if value.is_empty() {
        return Ok(None);
    }
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        bail!("expected a single immutable jj tag target");
    }
    Ok(Some(value))
}

pub fn ensure_clean(vcs: Vcs, dir: &Path) -> Result<()> {
    let dirty = match vcs {
        Vcs::Jj => !jj_clean(dir)?,
        v if v.uses_git_tags() => !run(dir, "git", &["status", "--porcelain"])?.is_empty(),
        Vcs::Hg => !run(dir, "hg", &["status", "-mardu"])?.is_empty(),
        Vcs::Fossil => !run(dir, "fossil", &["changes"])?.is_empty(),
        Vcs::Pijul => bail!("pijul worktree checks are not supported yet; use --skip-vcs-checks"),
        other => bail!("worktree checks for {other} are not supported yet; use --skip-vcs-checks"),
    };
    if dirty {
        bail!("worktree has uncommitted changes (use --allow-dirty to override)");
    }
    Ok(())
}

fn hg_tag_commit(dir: &Path, tag: &str) -> Result<Option<String>> {
    if tag.is_empty() || tag.chars().any(char::is_control) {
        bail!("Mercurial tag must be non-empty and contain no control characters");
    }
    let tags = run(dir, "hg", &["tags", "-T", "{tag}\t{node}\n"])?;
    Ok(tags.lines().find_map(|line| {
        let (name, node) = line.split_once('\t')?;
        (name == tag && !node.is_empty()).then(|| node.to_string())
    }))
}

/// Commit id the tag points at, if the tag exists.
pub fn tag_commit(vcs: Vcs, dir: &Path, tag: &str) -> Result<Option<String>> {
    if tag.is_empty() || tag.chars().any(char::is_control) {
        bail!("a tag must be non-empty and contain no control characters");
    }
    match vcs {
        Vcs::Jj => jj_tag_commit(dir, tag),
        v if v.uses_git_tags() => {
            run(
                dir,
                "git",
                &["check-ref-format", &format!("refs/tags/{tag}")],
            )?;
            let spec = format!("refs/tags/{tag}^{{commit}}");
            match run(dir, "git", &["rev-parse", "-q", "--verify", &spec]) {
                Ok(commit) if !commit.is_empty() => Ok(Some(commit)),
                _ => Ok(None),
            }
        }
        Vcs::Hg if tag == "tip" => bail!("Mercurial tip is not a release tag"),
        Vcs::Hg => hg_tag_commit(dir, tag),
        Vcs::Fossil | Vcs::Pijul => {
            bail!("tag verification for {vcs} is not supported yet; use --skip-vcs-checks")
        }
        other => bail!("tag verification for {other} is not supported yet; use --skip-vcs-checks"),
    }
}

pub fn head_commit(vcs: Vcs, dir: &Path) -> Result<String> {
    match vcs {
        Vcs::Jj => run(
            dir,
            "jj",
            &[
                "log",
                "--no-graph",
                "-r",
                "@",
                "-T",
                r#"if(empty && parents.len() == 1 && !conflict, parents.map(|p| p.commit_id()).join(""), commit_id)"#,
            ],
        ),
        v if v.uses_git_tags() => run(dir, "git", &["rev-parse", "HEAD"]),
        Vcs::Hg => {
            let value = run(dir, "hg", &["parents", "-T", "{node}\n"])?;
            if value.lines().count() != 1 {
                bail!("publish from one Mercurial parent");
            }
            Ok(value)
        }
        Vcs::Fossil | Vcs::Pijul => {
            bail!("head lookup for {vcs} is not supported yet; use --skip-vcs-checks")
        }
        other => bail!("head lookup for {other} is not supported yet; use --skip-vcs-checks"),
    }
}

/// Full provenance gate for `zed publish`: clean tree, tag exists, tag
/// points at HEAD. Returns the commit the tag points at.
pub fn verify_publish_provenance(
    vcs: Vcs,
    dir: &Path,
    tag: &str,
    allow_dirty: bool,
) -> Result<String> {
    if !allow_dirty {
        ensure_clean(vcs, dir)?;
    }
    let Some(tag_commit) = tag_commit(vcs, dir, tag)? else {
        bail!(
            "required {vcs} tag `{tag}` not found; create it first (authors must \
             tag the backing repo before publishing)"
        );
    };
    let head = head_commit(vcs, dir)?;
    if tag_commit != head {
        bail!(
            "tag `{tag}` points at {tag_commit}, but HEAD is {head}; \
             publish from the tagged commit"
        );
    }
    Ok(tag_commit)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::hg_tag_commit;

    #[test]
    fn mercurial_tag_lookup_rejects_control_characters_before_spawning() {
        let error = hg_tag_commit(Path::new("."), "bad\ntag");
        assert!(error.is_err());
    }
}
