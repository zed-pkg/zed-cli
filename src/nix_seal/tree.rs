//! The files of a package and the rules for them: every name is portable, and
//! every link stays inside.
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use walkdir::WalkDir;
use zed_interfaces::manifest::is_safe_relative_path;
use zed_interfaces::nix::is_nix_store_path;

const STORE: &str = "/nix/store/";
/// The shortest store path: the folder, 32 characters, a dash and a name.
const STORE_PATH_MIN: usize = STORE.len() + 34;
/// How many links one path may pass through, as in Linux.
const LINK_LIMIT: u32 = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    Dir,
    File { executable: bool },
    Link(String),
}

/// Every entry by its path, in the order of the archive.
pub(super) type Tree = BTreeMap<String, Entry>;

pub(super) fn read(root: &Path) -> Result<Tree> {
    WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .map(|item| {
            let item = item?;
            let path = item.path();
            let name = path
                .strip_prefix(root)?
                .to_str()
                .with_context(|| format!("{} is not valid UTF-8", path.display()))?
                .to_owned();
            let kind = item.file_type();
            let entry = if kind.is_dir() {
                Entry::Dir
            } else if kind.is_file() {
                Entry::File {
                    executable: item.metadata()?.permissions().mode() & 0o111 != 0,
                }
            } else if kind.is_symlink() {
                let target = fs::read_link(path)?;
                Entry::Link(
                    target
                        .to_str()
                        .with_context(|| format!("the target of {name} is not valid UTF-8"))?
                        .to_owned(),
                )
            } else {
                bail!("{name} is not a file, a folder or a link");
            };
            Ok((name, entry))
        })
        .collect()
}

pub(super) fn check(tree: &Tree) -> Result<()> {
    tree.iter().try_for_each(|(path, entry)| {
        ensure!(
            is_safe_relative_path(path)
                && !path.contains('\\')
                && path.split('/').all(|part| part != "."),
            "{path:?} is not a portable path inside the package"
        );
        if let Entry::Link(target) = entry {
            ensure!(
                !target.starts_with('/') && !target.contains(STORE),
                "the link {path} -> {target} does not stay inside the package"
            );
            ensure!(
                follow(tree, path).is_some(),
                "the link {path} -> {target} leaves the package or leads back to itself"
            );
        }
        Ok(())
    })
}

pub(super) fn check_binary(tree: &Tree, name: &str, path: &str) -> Result<()> {
    let found = follow(tree, path).and_then(|at| tree.get(&at));
    ensure!(
        is_safe_relative_path(path) && found == Some(&Entry::File { executable: true }),
        "the binary {name} is not an executable file of the output: {path}"
    );
    Ok(())
}

/// Where a path leads after every link, or `None` if it leaves the tree. A
/// circle uses up the links that one path may pass.
fn follow(tree: &Tree, path: &str) -> Option<String> {
    follow_from(tree, (String::new(), LINK_LIMIT), path).map(|(at, _)| at)
}

fn follow_from(tree: &Tree, start: (String, u32), path: &str) -> Option<(String, u32)> {
    path.split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .try_fold(start, |(at, links), part| {
            if part == ".." {
                return (!at.is_empty()).then(|| (parent(&at).to_owned(), links));
            }
            let next = if at.is_empty() {
                part.to_owned()
            } else {
                format!("{at}/{part}")
            };
            match tree.get(&next) {
                Some(Entry::Link(target)) => follow_from(tree, (at, links.checked_sub(1)?), target),
                Some(Entry::Dir | Entry::File { .. }) | None => Some((next, links)),
            }
        })
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// A file that names a store path needs Nix to run.
pub(super) fn check_contents(name: &str, bytes: &[u8]) -> Result<()> {
    let found = bytes.windows(STORE_PATH_MIN).position(|window| {
        window.starts_with(STORE.as_bytes())
            && std::str::from_utf8(window).is_ok_and(is_nix_store_path)
    });
    if let Some(at) = found {
        let word = bytes[at..].split(|byte| !byte.is_ascii_graphic()).next();
        let shown = word.map(|text| &text[..text.len().min(120)]);
        bail!(
            "{name} needs a file of the Nix store: {}",
            String::from_utf8_lossy(shown.unwrap_or_default())
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(links: &[(&str, &str)]) -> Tree {
        let fixed = [
            ("bin", Entry::Dir),
            ("lib", Entry::Dir),
            ("lib/deep", Entry::Dir),
            ("lib/tool", Entry::File { executable: true }),
            ("lib/text", Entry::File { executable: false }),
        ];
        fixed
            .into_iter()
            .map(|(path, entry)| (path.to_owned(), entry))
            .chain(
                links
                    .iter()
                    .map(|(path, target)| (path.to_string(), Entry::Link(target.to_string()))),
            )
            .collect()
    }

    #[test]
    fn links_inside_the_package_are_allowed() {
        for links in [
            [("bin/tool", "../lib/tool"), ("lib/here", ".")],
            [("bin/tool", "./../lib//deep/../tool"), ("top", "bin/..")],
            [("bin/tool", "missing"), ("lib/deep/up", "../..")],
            [("bin/tool", "../also/tool"), ("also", "lib")],
        ] {
            assert!(check(&tree(&links)).is_ok(), "{links:?}");
        }
    }

    #[test]
    fn links_that_leave_the_package_are_refused() {
        for links in [
            [("bin/tool", "../../outside"), ("lib/a", ".")],
            [("bin/tool", "/bin/sh"), ("lib/a", ".")],
            [("bin/tool", "../lib/../../lib/tool"), ("lib/a", ".")],
            // Each target looks harmless until the first link is followed.
            [
                ("lib/deep/top", "../.."),
                ("bin/tool", "../lib/deep/top/../x"),
            ],
            [("a", "b"), ("b", "a")],
            [("a", "a/x"), ("b", "lib")],
        ] {
            assert!(check(&tree(&links)).is_err(), "{links:?}");
        }
    }

    #[test]
    fn many_links_in_one_path_end_early() {
        let links = (0..60).map(|i| {
            let target = format!("l{0}/../l{0}/../l{0}", i + 1);
            (format!("l{i}"), Entry::Link(target))
        });
        assert!(check(&links.collect()).is_err());
    }

    #[test]
    fn names_are_portable() {
        for name in ["../a", "a\\b", "./a", "a//b", "/a"] {
            assert!(check(&Tree::from([(name.to_owned(), Entry::Dir)])).is_err());
        }
    }

    #[test]
    fn a_binary_is_an_executable_file() {
        let tree = tree(&[("bin/tool", "../lib/tool"), ("bin/gone", "x")]);
        assert!(check_binary(&tree, "tool", "bin/tool").is_ok());
        for path in ["lib/text", "lib", "bin/gone", "missing", "../lib/tool", ""] {
            assert!(check_binary(&tree, "tool", path).is_err(), "{path}");
        }
    }

    #[test]
    fn a_store_path_is_found_anywhere() {
        let path = "/nix/store/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-glibc";
        for text in [
            path.to_owned(),
            format!("\0{path}/lib\0"),
            format!("/nix/store/{path}"),
        ] {
            assert!(check_contents("x", text.as_bytes()).is_err(), "{text:?}");
        }
        for text in [
            "",
            "/nix/store/",
            "/nix/store/tool",
            &path[..44],
            &path.replace('a', "e"),
        ] {
            assert!(check_contents("x", text.as_bytes()).is_ok(), "{text:?}");
        }
    }
}
