//! Chooses the files of a published Atto package, by `ignore-files-v1` in
//! atto-spec, and gives the package the `.zpkg.toml` that registries read.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use ignore::Match;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use walkdir::WalkDir;
use zed_interfaces::paths::{IGNORE_FILE, MANIFEST_FILE};

const IGNORE_FILES: [&str; 2] = [".atto.ignore", ".atto.ignore.txt"];
const NEVER_FOLDERS: [&str; 7] = [
    ".git",
    ".hg",
    ".svn",
    ".zpkg",
    ".zed",
    "zed_modules",
    "node_modules",
];
const NEVER_FILES: [&str; 8] = [
    ".env",
    ".netrc",
    ".npmrc",
    ".pypirc",
    "id_rsa",
    "id_ecdsa",
    "id_ed25519",
    IGNORE_FILE,
];

/// Which files of an Atto package root are published. Zed's own exclusions,
/// such as test folders and `[publish].exclude`, come on top.
pub(crate) struct Filter {
    rules: Gitignore,
    manifest: &'static str,
}

impl Filter {
    /// None when the folder is not described by an Atto manifest.
    pub(crate) fn read(root: &Path) -> Result<Option<Self>> {
        let Some(manifest) = crate::atto_manifest::authority(root) else {
            return Ok(None);
        };
        let mut present = IGNORE_FILES
            .into_iter()
            .chain([IGNORE_FILE])
            .filter(|file| fs::symlink_metadata(root.join(file)).is_ok());
        let file = present.next();
        if let (Some(first), Some(second)) = (file, present.next()) {
            bail!("{} has both {first} and {second}; keep one", root.display());
        }
        ensure!(
            file != Some(IGNORE_FILE),
            "an Atto package does not use {IGNORE_FILE}; rename it to {}",
            IGNORE_FILES[0]
        );
        let mut rules = GitignoreBuilder::new("");
        if let Some(file) = file {
            let path = root.join(file);
            ensure!(
                fs::symlink_metadata(&path)?.is_file(),
                "{} must be a regular file, not a link or a folder",
                path.display()
            );
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            for (index, line) in text.lines().enumerate() {
                let line = line.trim_start_matches('\u{feff}');
                rules
                    .add_line(None, line)
                    .with_context(|| format!("{} line {}", path.display(), index + 1))?;
            }
        }
        Ok(Some(Self {
            rules: rules.build()?,
            manifest,
        }))
    }

    /// Whether the file at this path below the root is published.
    pub(crate) fn keeps(&self, file: &Path) -> bool {
        let Some(name) = file.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        let in_folder = |folders: &[&str]| {
            file.parent().is_some_and(|parent| {
                parent.iter().any(|part| {
                    folders
                        .iter()
                        .any(|folder| part.eq_ignore_ascii_case(folder))
                })
            })
        };
        // A worktree's `.git` is a file.
        if in_folder(&NEVER_FOLDERS)
            || NEVER_FOLDERS.contains(&lower.as_str())
            || NEVER_FILES.contains(&lower.as_str())
            || IGNORE_FILES.contains(&lower.as_str())
            || lower.starts_with(".env.") && lower != ".env.example"
            || lower.ends_with(".p12")
            || lower.ends_with(".pfx")
        {
            return false;
        }
        let at_root = file
            .parent()
            .is_none_or(|parent| parent.as_os_str().is_empty());
        let sensitive = lower.ends_with(".pem") || lower.ends_with(".key");
        if at_root && (name == self.manifest || (!sensitive && is_legal(&lower))) {
            return true;
        }
        // A file cannot be taken back in while a folder above it is ignored.
        let below_ignored = file
            .ancestors()
            .skip(1)
            .filter(|folder| !folder.as_os_str().is_empty())
            .any(|folder| self.rules.matched(folder, true).is_ignore());
        if below_ignored {
            return false;
        }
        match self.rules.matched(file, false) {
            Match::Ignore(_) => false,
            Match::Whitelist(rule) if sensitive => {
                // Require an exact root-relative exception even for legal-looking names.
                let pattern = rule
                    .original()
                    .trim_start_matches('!')
                    .trim_start_matches('/');
                !pattern.contains(['*', '?', '[', ']', '{', '}', '\\'])
                    && file == Path::new(pattern)
            }
            Match::Whitelist(_) => true,
            Match::None => !sensitive,
        }
    }
}

fn is_legal(lower: &str) -> bool {
    ["license", "licence", "copying", "notice"]
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// A copy of the files to publish, with the generated `.zpkg.toml`. None when
/// the folder is not described by an Atto manifest.
pub(crate) fn stage(root: &Path, output: &Path) -> Result<Option<tempfile::TempDir>> {
    let Some(filter) = Filter::read(root)? else {
        return Ok(None);
    };
    let manifest = crate::atto_manifest::publish_text(root)?
        .context("the Atto manifest disappeared during packing")?;
    let staging = tempfile::tempdir().context("create packing directory")?;
    let files = WalkDir::new(root)
        .min_depth(1)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| {
            let tool_folder = entry.file_type().is_dir()
                && NEVER_FOLDERS
                    .iter()
                    .any(|folder| entry.file_name() == *folder);
            entry.path() != output && !tool_folder
        });
    for entry in files {
        let entry = entry.with_context(|| format!("reading {}", root.display()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let file: PathBuf = entry.path().strip_prefix(root)?.to_path_buf();
        let is_nested_ignore_file = file.components().count() > 1
            && IGNORE_FILES.iter().any(|name| entry.file_name() == *name);
        if is_nested_ignore_file {
            eprintln!(
                "warning: {} has no effect; only the one next to the manifest counts",
                file.display()
            );
        }
        if !filter.keeps(&file) {
            continue;
        }
        let copy = staging.path().join(&file);
        if let Some(parent) = copy.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(entry.path(), &copy)
            .with_context(|| format!("copying {}", entry.path().display()))?;
    }
    let own = staging.path().join(filter.manifest);
    if let Some(text) = crate::atto_manifest::without_paths(&fs::read_to_string(&own)?)? {
        fs::write(&own, text)?;
    }
    fs::write(staging.path().join(MANIFEST_FILE), manifest)?;
    Ok(Some(staging))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(rules: &str) -> Filter {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join(".atto.pkg.toml"),
            "[package]\nname = \"@a.b.c\"\n",
        )
        .unwrap();
        fs::write(root.path().join(".atto.ignore"), rules).unwrap();
        Filter::read(root.path()).unwrap().unwrap()
    }

    /// The cases of atto-spec's `conformance/ignore-files-v1.json`.
    #[test]
    fn patterns_mean_what_the_specification_says() {
        let text = include_str!("../tests/fixtures/atto-ignore-files-v1.json");
        let cases: serde_json::Value = serde_json::from_str(text).unwrap();
        let strings = |value: &serde_json::Value| -> Vec<String> {
            serde_json::from_value(value.clone()).unwrap()
        };
        let cases = cases["cases"].as_array().unwrap();
        assert!(cases.len() >= 19);
        for case in cases {
            let filter = filter(&strings(&case["lines"]).join("\n"));
            for (key, kept) in [("ignored", false), ("kept", true)] {
                for path in strings(&case[key]) {
                    assert_eq!(
                        filter.keeps(Path::new(&path)),
                        kept,
                        "{}: {path}",
                        case["id"]
                    );
                }
            }
        }
    }

    #[test]
    fn secrets_and_tool_folders_are_never_published() {
        let filter = filter("!*\n!.env\n!.git/\n!node_modules/\n");
        for path in [
            ".env",
            "src/.env.production",
            ".ENV",
            ".git/config",
            "sub/.git",
            ".zpkg/x",
            "a/node_modules/b/c.js",
            "zed_modules/a",
            "keys/id_ed25519",
            "cert.p12",
            "cert.PFX",
            ".npmrc",
            ".atto.ignore",
            "src/.atto.ignore.txt",
        ] {
            assert!(!filter.keeps(Path::new(path)), "{path}");
        }
        assert!(filter.keeps(Path::new(".env.example")));
    }

    #[test]
    fn keys_need_a_pattern_and_licenses_always_stay() {
        let none = filter("");
        assert!(!none.keeps(Path::new("certs/ca.pem")));
        assert!(!none.keeps(Path::new("server.key")));
        assert!(!none.keeps(Path::new("LICENSE.key")));
        let broad = filter("!*\n!**/*.pem\n!*.key\n");
        assert!(!broad.keeps(Path::new("server.key")));
        assert!(!broad.keeps(Path::new("certs/ca.pem")));
        let exact = filter("!/certs/ca.pem\n!server.key\n");
        assert!(exact.keeps(Path::new("certs/ca.pem")));
        assert!(exact.keeps(Path::new("server.key")));
        assert!(!exact.keeps(Path::new("other/server.key")));
        let some = filter("!certs/ca.pem\n*\n!src/\n!certs/\n!certs/ca.pem\n");
        assert!(some.keeps(Path::new("certs/ca.pem")));
        assert!(!some.keeps(Path::new("server.key")));
        for path in [".atto.pkg.toml", "LICENSE", "License-MIT", "NOTICE.txt"] {
            assert!(some.keeps(Path::new(path)), "{path}");
        }
        assert!(!some.keeps(Path::new("docs/LICENSE")));
    }

    #[test]
    fn two_ignore_files_are_an_error() {
        let root = tempfile::tempdir().unwrap();
        let write = |file: &str| fs::write(root.path().join(file), "").unwrap();
        write(".zedignore");
        assert!(Filter::read(root.path()).unwrap().is_none());
        fs::write(root.path().join(".atto.toml"), "[package]\nname = \"a\"\n").unwrap();
        let error = |root: &Path| format!("{:#}", Filter::read(root).err().unwrap());
        assert!(error(root.path()).contains("rename it to .atto.ignore"));
        write(".atto.ignore.txt");
        assert!(error(root.path()).contains("keep one"));
        fs::remove_file(root.path().join(".zedignore")).unwrap();
        assert!(Filter::read(root.path()).unwrap().is_some());
        write(".atto.ignore");
        assert!(error(root.path()).contains("keep one"));
    }
}
