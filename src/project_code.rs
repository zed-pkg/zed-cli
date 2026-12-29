//! Consent for code a checked-out project runs by itself.
//!
//! `zed install` and the other project commands run the project's lifecycle
//! hooks and its `conformance/` checker. In a fresh clone that is somebody
//! else's code, so zed asks once per project folder and again when any of it
//! changes. The answer is a digest in the zed home, never in the project.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::terminal_context;

const APPROVALS_FILE: &str = "project-code-approvals.json";
const ALLOW_ENV: &str = "ZED_PKG_ALLOW_PROJECT_CODE";

#[derive(Debug, Clone, Default)]
struct Policy {
    home: Option<PathBuf>,
    /// `Some` is an explicit answer for every project; `None` means ask.
    allow: Option<bool>,
}

static POLICY: Mutex<Option<Policy>> = Mutex::new(None);

/// Apply the zed home and `--allow-project-code` for this process.
pub fn configure(home: &Path, allow: Option<bool>) {
    if let Ok(mut policy) = POLICY.lock() {
        *policy = Some(Policy {
            home: Some(home.to_path_buf()),
            allow,
        });
    }
}

fn policy() -> Policy {
    let configured = POLICY.lock().ok().and_then(|policy| policy.clone());
    configured.unwrap_or_else(|| Policy {
        home: None,
        allow: std::env::var(ALLOW_ENV).ok().and_then(|value| {
            match value.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" => Some(false),
                _ => None,
            }
        }),
    })
}

/// Everything a project would run, described for a person and hashed for zed.
#[derive(Debug, Default)]
pub struct ProjectCode {
    items: Vec<String>,
    hasher: Sha256,
}

impl ProjectCode {
    /// Add one item. `label` is shown; every field decides the digest.
    pub fn add(&mut self, label: String, fields: &[&[u8]]) {
        self.hash(&label, fields);
        self.items.push(label);
    }

    /// Hash a file without listing it, for a helper of an item that is listed.
    pub fn add_hidden(&mut self, name: &str, contents: &[u8]) {
        self.hash(name, &[contents]);
    }

    fn hash(&mut self, label: &str, fields: &[&[u8]]) {
        self.hasher.update((fields.len() as u64).to_le_bytes());
        for field in std::iter::once(label.as_bytes()).chain(fields.iter().copied()) {
            self.hasher.update((field.len() as u64).to_le_bytes());
            self.hasher.update(field);
        }
    }

    fn digest(&self) -> String {
        hex::encode(self.hasher.clone().finalize())
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Approvals {
    /// Canonical project folder to the digest that was approved there.
    #[serde(default)]
    projects: BTreeMap<String, String>,
}

impl Approvals {
    /// A missing file is no approvals; an unreadable one is an error.
    fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}; delete it to start over", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("approvals file has no folder")?;
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, self)?;
        file.persist(path)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }
}

/// Return only if this project's code may run.
pub fn ensure_approved(project: &Path, code: &ProjectCode) -> Result<()> {
    if code.items.is_empty() {
        return Ok(());
    }
    let context = terminal_context::current();
    let stdin = io::stdin();
    decide(
        &policy(),
        context.ci,
        context.can_prompt,
        project,
        code,
        &mut stdin.lock(),
        &mut io::stderr(),
    )
}

fn decide<R: BufRead, W: Write>(
    policy: &Policy,
    ci: bool,
    can_prompt: bool,
    project: &Path,
    code: &ProjectCode,
    input: &mut R,
    output: &mut W,
) -> Result<()> {
    match policy.allow {
        Some(true) => return Ok(()),
        Some(false) => bail!(
            "this project runs its own code and --allow-project-code=false forbids it:\n{}",
            listing(code)
        ),
        // A CI job already runs what the checkout tells it to.
        None if ci => return Ok(()),
        None => {}
    }

    let root = project
        .canonicalize()
        .with_context(|| format!("resolving project root {}", project.display()))?;
    let key = root.to_string_lossy().into_owned();
    let digest = code.digest();
    let home = match &policy.home {
        Some(home) => home.clone(),
        None => crate::config::default_zed_home()?,
    };
    let path = home.join(APPROVALS_FILE);
    let mut approvals = Approvals::load(&path)?;
    let changed = match approvals.projects.get(&key) {
        Some(approved) if *approved == digest => return Ok(()),
        approved => approved.is_some(),
    };

    let reason = if changed {
        "This project's own code changed since you allowed it"
    } else {
        "This project runs its own code when you use zed"
    };
    if !can_prompt {
        bail!(
            "{reason}:\n{}\nRead it, then run zed in a terminal to answer, or pass \
             --allow-project-code ({ALLOW_ENV}=true)",
            listing(code)
        );
    }
    write!(
        output,
        "{reason}:\n{}\nIt can do anything you can. Allow it in {}? [y/N] ",
        listing(code),
        printable(&key)
    )?;
    output.flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!("the project's own code was not allowed, so zed stopped");
    }
    approvals.projects.insert(key, digest);
    approvals.save(&path)
}

fn listing(code: &ProjectCode) -> String {
    code.items
        .iter()
        .map(|item| format!("  {}", printable(item)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Project text must not be able to move the cursor or hide a line.
fn printable(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for character in text.chars() {
        let hidden = character.is_control()
            || matches!(
                character,
                '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'
            );
        if hidden {
            shown.extend(character.escape_unicode());
        } else {
            shown.push(character);
        }
    }
    shown
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn code(contents: &str) -> ProjectCode {
        let mut code = ProjectCode::default();
        code.add(".zpkg/pre-install.sh".into(), &[contents.as_bytes()]);
        code
    }

    struct Case {
        home: tempfile::TempDir,
        project: tempfile::TempDir,
        allow: Option<bool>,
    }

    impl Case {
        fn new() -> Self {
            Self {
                home: tempfile::tempdir().unwrap(),
                project: tempfile::tempdir().unwrap(),
                allow: None,
            }
        }

        /// The question shown, or the refusal.
        fn ask(&self, ci: bool, prompt: bool, code: &ProjectCode, answer: &str) -> Result<String> {
            let mut output = Vec::new();
            decide(
                &Policy {
                    home: Some(self.home.path().join("new")),
                    allow: self.allow,
                },
                ci,
                prompt,
                self.project.path(),
                code,
                &mut answer.as_bytes(),
                &mut output,
            )?;
            Ok(String::from_utf8(output)?)
        }
    }

    #[test]
    fn asks_once_and_again_after_a_change() {
        let mut case = Case::new();
        assert!(case.ask(false, true, &code("a"), "\n").is_err());
        assert!(case.ask(false, true, &code("a"), "").is_err());
        let question = case.ask(false, true, &code("a"), "y\n").unwrap();
        assert!(question.contains(".zpkg/pre-install.sh"), "{question}");
        // Remembered, so neither a question nor a terminal is needed.
        assert_eq!(case.ask(false, false, &code("a"), "").unwrap(), "");
        let changed = case.ask(false, false, &code("b"), "").unwrap_err();
        assert!(changed.to_string().contains("changed"), "{changed}");
        // Another folder is another project.
        case.project = tempfile::tempdir().unwrap();
        assert!(case.ask(false, false, &code("a"), "").is_err());
    }

    #[test]
    fn ci_and_the_flag_answer_for_automation() {
        let mut case = Case::new();
        let refused = case.ask(false, false, &code("a"), "y\n").unwrap_err();
        assert!(refused.to_string().contains("--allow-project-code"));
        assert!(case.ask(true, false, &code("a"), "").is_ok());
        case.allow = Some(false);
        assert!(case.ask(true, true, &code("a"), "y\n").is_err());
        case.allow = Some(true);
        assert!(case.ask(false, false, &code("a"), "").is_ok());
    }

    #[test]
    fn a_damaged_approvals_file_is_not_an_approval() {
        let case = Case::new();
        let home = case.home.path().join("new");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join(APPROVALS_FILE), "{").unwrap();
        assert!(case.ask(false, true, &code("a"), "y\n").is_err());
    }

    #[test]
    fn the_question_cannot_be_disguised() {
        let mut code = ProjectCode::default();
        code.add("rm -rf x\u{1b}[2K\rharmless\u{202e}".into(), &[]);
        assert_eq!(
            listing(&code),
            "  rm -rf x\\u{1b}[2K\\u{d}harmless\\u{202e}"
        );
    }

    #[test]
    fn fields_cannot_be_shifted_between_items() {
        let mut one = ProjectCode::default();
        one.add("ab".into(), &[b"c"]);
        let mut two = ProjectCode::default();
        two.add("a".into(), &[b"bc"]);
        assert_ne!(one.digest(), two.digest());
    }
}
