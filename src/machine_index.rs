//! `zed where`: which projects on this computer use a package.
//!
//! The answer is already on disk, in the `.zpkg.lock` of every project that zed
//! has installed or that is registered with `zed local`. Reading all of them on
//! every question is slow, so what they say is kept in a SQLite database,
//! `<zed home>/index.sqlite3`.
//!
//! The lockfiles stay the source of truth. Every question first re-reads the
//! ones that changed, and a database that is missing, damaged or written by a
//! newer zed is replaced or left alone without changing the answer. Nothing
//! that installs or deletes packages reads this database.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zed_interfaces::lockfile::Lockfile;
use zed_interfaces::paths::LOCKFILE_FILE;
use zed_interfaces::version::{Requirement, parse_version};

use crate::config::Config;
use crate::names::Named;

const DATABASE: &str = "index.sqlite3";
/// Raise this whenever [`TABLES`] or the meaning of a column changes. An older
/// database is then built again from the lockfiles.
const FORMAT: i64 = 1;
const TABLES: &str = "
    CREATE TABLE project (
        id INTEGER PRIMARY KEY,
        path TEXT NOT NULL UNIQUE,
        stamp TEXT
    );
    CREATE TABLE package (
        project INTEGER NOT NULL REFERENCES project (id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        version TEXT NOT NULL,
        sha256 TEXT NOT NULL,
        tool INTEGER NOT NULL
    );
    CREATE INDEX package_name ON package (name);
    CREATE INDEX package_project ON package (project);
";
/// A file changed this recently could change again without its time moving, on
/// filesystems with coarse clocks, so it is read again next time.
const SETTLED: Duration = Duration::from_secs(3);
const JSON_SCHEMA: &str = "zed.where.v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Use {
    pub project: String,
    pub version: String,
    pub sha256: String,
    /// A command-line tool of the project, not one of its dependencies.
    pub tool: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unread {
    pub project: String,
    pub reason: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Answer {
    pub schema: &'static str,
    pub package: String,
    pub requirement: Option<String>,
    pub uses: Vec<Use>,
    /// Uses whose version cannot be compared with the requirement. They may or
    /// may not match it, so they are never dropped silently.
    pub not_compared: Vec<Use>,
    /// Projects whose lockfile exists but could not be read.
    pub unread: Vec<Unread>,
}

/// Print where a package is used.
pub fn print_where(cfg: &Config, spec: &str, json: bool) -> Result<()> {
    let answer = find(&cfg.home, &known_projects(cfg)?, spec)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let wanted = match &answer.requirement {
        Some(requirement) => format!("{} {requirement}", answer.package),
        None => answer.package.clone(),
    };
    if answer.uses.is_empty() {
        println!("no project zed knows on this computer uses {wanted}");
    } else {
        print_uses(&answer.uses);
    }
    if !answer.not_compared.is_empty() {
        println!("\nthese versions cannot be compared with the range, so check them yourself:");
        print_uses(&answer.not_compared);
    }
    for unread in &answer.unread {
        eprintln!("warning: skipped {}: {}", unread.project, unread.reason);
    }
    Ok(())
}

fn print_uses(uses: &[Use]) {
    let width = uses
        .iter()
        .map(|used| used.version.len())
        .max()
        .unwrap_or(0);
    for used in uses {
        let kind = if used.tool { "  (tool)" } else { "" };
        println!("{:width$}  {}{kind}", used.version, used.project);
    }
}

/// Projects that zed has installed packages into, and registered checkouts.
fn known_projects(cfg: &Config) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    struct Refs {
        #[serde(default)]
        projects: BTreeMap<String, serde::de::IgnoredAny>,
    }
    let path = cfg.home.join("refs.json");
    let mut projects: BTreeSet<String> = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Refs>(&bytes)
            .with_context(|| format!("{} is damaged", path.display()))?
            .projects
            .into_keys()
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    projects.extend(
        crate::local_registry::load(cfg)?
            .entries
            .into_iter()
            .map(|entry| entry.path),
    );
    Ok(projects)
}

fn find(home: &Path, projects: &BTreeSet<String>, spec: &str) -> Result<Answer> {
    let (package, requirement) = crate::names::parse_spec(spec)?;
    if let Some(requirement) = requirement {
        Requirement::validate(requirement).map_err(|error| anyhow!(error))?;
    }
    // Without projects there is nothing to index, and a question should not
    // create zed's home directory.
    let (found, unread) = if projects.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        with_database(home, |database| {
            let unread = refresh(database, projects)?;
            Ok((select(database, package)?, unread))
        })?
    };
    let (uses, not_compared) = compare(found, requirement);
    Ok(Answer {
        schema: JSON_SCHEMA,
        package: package.to_owned(),
        requirement: requirement.map(str::to_owned),
        uses,
        not_compared,
        unread,
    })
}

fn compare(found: Vec<Use>, requirement: Option<&str>) -> (Vec<Use>, Vec<Use>) {
    let Some(requirement) = requirement.map(Requirement::parse) else {
        return (found, Vec::new());
    };
    let (matching, others): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|used| requirement.matches(&used.version));
    if matches!(requirement, Requirement::Exact(_)) {
        return (matching, Vec::new());
    }
    // A range never matches most pre-releases, which would hide 1.4.2-rc.1
    // from someone looking for everything below 1.4.2.
    let not_compared = others
        .into_iter()
        .filter(|used| parse_version(&used.version).is_none_or(|version| !version.pre.is_empty()))
        .collect();
    (matching, not_compared)
}

// ---------------------------------------------------------------------------
// the database

/// Run `work` on the stored index, or on an empty one in memory when the stored
/// one cannot be used. `work` reads whatever is missing from the lockfiles, so
/// both give the same answer.
fn with_database<T>(home: &Path, work: impl Fn(&mut Connection) -> Result<T>) -> Result<T> {
    let path = home.join(DATABASE);
    for attempt in 0..2 {
        match open(&path).and_then(|database| {
            let Some(mut database) = database else {
                return Ok(None);
            };
            work(&mut database).map(Some)
        }) {
            Ok(Some(value)) => return Ok(value),
            Ok(None) => break,
            Err(error) if attempt == 0 && is_damaged(&error) => {
                // A journal that outlives its database would be applied to the
                // next one.
                let _ = fs::remove_file(home.join(format!("{DATABASE}-journal")));
                if fs::remove_file(&path).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let mut database = Connection::open_in_memory()?;
    database.execute_batch(TABLES)?;
    work(&mut database)
}

fn is_damaged(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
        .is_some_and(|code| matches!(code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt))
}

/// `None` when a newer zed wrote the database.
fn open(path: &Path) -> Result<Option<Connection>> {
    create_private(path)?;
    let mut database = Connection::open(path)?;
    database.busy_timeout(Duration::from_secs(5))?;
    database.pragma_update(None, "foreign_keys", true)?;

    // Immediate, so two zed processes never both build the tables.
    let transaction =
        database.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let format: i64 = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if format > FORMAT {
        return Ok(None);
    }
    if format < FORMAT {
        transaction.execute_batch(
            "DROP TABLE IF EXISTS package;
             DROP TABLE IF EXISTS project;",
        )?;
        transaction.execute_batch(TABLES)?;
        transaction.pragma_update(None, "user_version", FORMAT)?;
    }
    transaction.commit()?;
    Ok(Some(database))
}

/// The index lists project folders, which are nobody else's business.
fn create_private(path: &Path) -> Result<()> {
    let mut options = fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    Ok(())
}

/// Bring the index up to date with the lockfiles.
fn refresh(database: &mut Connection, projects: &BTreeSet<String>) -> Result<Vec<Unread>> {
    let transaction =
        database.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let mut indexed = transaction
        .prepare("SELECT path FROM project")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<BTreeSet<_>>>()?;
    let mut unread = Vec::new();
    for project in projects {
        let lockfile = PathBuf::from(project).join(LOCKFILE_FILE);
        let stamp = match stamp(&lockfile) {
            Ok(Some(stamp)) => stamp,
            // No lockfile, or no project any more: nothing is used there.
            Ok(None) => continue,
            Err(error) => {
                unread.push(Unread {
                    project: project.clone(),
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let known: Option<Option<String>> = transaction
            .query_row(
                "SELECT stamp FROM project WHERE path = ?1",
                [project],
                |row| row.get(0),
            )
            .optional()?;
        if stamp.is_some() && known.flatten() == stamp {
            indexed.remove(project);
            continue;
        }
        match read_lockfile(&lockfile) {
            Ok(lock) => {
                store(&transaction, project, stamp.as_deref(), &lock)?;
                indexed.remove(project);
            }
            Err(error) => unread.push(Unread {
                project: project.clone(),
                reason: format!("{error:#}"),
            }),
        }
    }
    // Whatever is left was not confirmed by a lockfile this time.
    for gone in indexed {
        transaction.execute("DELETE FROM project WHERE path = ?1", [gone])?;
    }
    transaction.commit()?;
    Ok(unread)
}

/// Changes whenever the file does. The outer `None` means that there is no
/// file, the inner one that it changed too recently to rely on its time.
fn stamp(path: &Path) -> std::io::Result<Option<Option<String>>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let modified = metadata.modified()?;
    let settled = SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > SETTLED);
    let since_epoch = modified.duration_since(UNIX_EPOCH).ok();
    Ok(Some(since_epoch.filter(|_| settled).map(|time| {
        format!("{}:{}", time.as_nanos(), metadata.len())
    })))
}

fn read_lockfile(path: &Path) -> Result<Lockfile> {
    let text = fs::read_to_string(path)?;
    Lockfile::parse(&text).with_context(|| format!("invalid {LOCKFILE_FILE}"))
}

fn store(database: &Connection, project: &str, stamp: Option<&str>, lock: &Lockfile) -> Result<()> {
    database.execute("DELETE FROM project WHERE path = ?1", [project])?;
    database.execute(
        "INSERT INTO project (path, stamp) VALUES (?1, ?2)",
        params![project, stamp],
    )?;
    let id = database.last_insert_rowid();
    let mut insert = database.prepare(
        "INSERT INTO package (project, name, version, sha256, tool) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let dependencies = lock.packages.iter().map(|package| (package, false));
    let tools = lock.tools.iter().map(|package| (package, true));
    for (package, tool) in dependencies.chain(tools) {
        insert.execute(params![
            id,
            package.key(),
            package.version,
            package.sha256,
            tool
        ])?;
    }
    Ok(())
}

fn select(database: &Connection, package: &str) -> Result<Vec<Use>> {
    let uses = database
        .prepare(
            "SELECT project.path, package.version, package.sha256, package.tool
             FROM package JOIN project ON project.id = package.project
             WHERE package.name = ?1
             ORDER BY project.path, package.version, package.tool",
        )?
        .query_map([package], |row| {
            Ok(Use {
                project: row.get(0)?,
                version: row.get(1)?,
                sha256: row.get(2)?,
                tool: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(uses)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Computer {
        root: tempfile::TempDir,
        projects: BTreeSet<String>,
    }

    impl Computer {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("home")).unwrap();
            Self {
                root,
                projects: BTreeSet::new(),
            }
        }

        fn home(&self) -> PathBuf {
            self.root.path().join("home")
        }

        /// Write a lockfile that has not changed for `age` seconds.
        fn project(&mut self, name: &str, packages: &[(&str, &str)], age: u64) -> PathBuf {
            let folder = self.root.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            let mut text = String::from("version = 1\n");
            for (package, version) in packages {
                let (org, name) = package.split_once('/').unwrap();
                let hash = "a".repeat(64);
                text.push_str(&format!(
                    "\n[[package]]\norg = \"{org}\"\nname = \"{name}\"\nversion = \"{version}\"\n\
                     sha256 = \"{hash}\"\nsize = 1\nformat = \"tar.gz\"\nvcs_tag = \"v{version}\"\n\
                     vcs_commit = \"artifact-sha256:{hash}\"\nsource = \"file:///dev/null\"\n"
                ));
            }
            let lockfile = folder.join(LOCKFILE_FILE);
            fs::write(&lockfile, text).unwrap();
            fs::File::options()
                .write(true)
                .open(&lockfile)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
            self.projects.insert(folder.to_str().unwrap().to_owned());
            lockfile
        }

        fn ask(&self, spec: &str) -> Answer {
            find(&self.home(), &self.projects, spec).unwrap()
        }

        fn versions(&self, spec: &str) -> Vec<(String, String)> {
            pairs(&self.ask(spec).uses)
        }
    }

    fn pairs(uses: &[Use]) -> Vec<(String, String)> {
        uses.iter()
            .map(|used| {
                let project = Path::new(&used.project).file_name().unwrap();
                (project.to_str().unwrap().to_owned(), used.version.clone())
            })
            .collect()
    }

    fn pair(project: &str, version: &str) -> (String, String) {
        (project.to_owned(), version.to_owned())
    }

    #[test]
    fn every_project_that_uses_a_package_is_found() {
        let mut computer = Computer::new();
        computer.project(
            "one",
            &[("acme/widget", "1.2.0"), ("acme/other", "1.0.0")],
            60,
        );
        computer.project("two", &[("acme/widget", "2.0.0")], 60);
        computer.project("three", &[("acme/other", "1.0.0")], 60);
        for _ in 0..2 {
            assert_eq!(
                computer.versions("acme/widget"),
                [pair("one", "1.2.0"), pair("two", "2.0.0")]
            );
        }
        assert_eq!(computer.versions("acme/widget@^1"), [pair("one", "1.2.0")]);
        assert!(computer.versions("acme/missing").is_empty());
        assert_eq!(
            computer.ask("npm/@types/node").package,
            "npm/@types/node",
            "a scope is not a version"
        );
    }

    #[test]
    fn a_changed_lockfile_is_read_again() {
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.2.0")], 60);
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.2.0")]);
        // Same length, so only the time tells them apart.
        computer.project("one", &[("acme/widget", "1.3.0")], 30);
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.3.0")]);
    }

    #[test]
    fn an_unchanged_lockfile_is_answered_from_the_index() {
        let mut computer = Computer::new();
        let lockfile = computer.project("one", &[("acme/widget", "1.2.0")], 60);
        computer.versions("acme/widget");
        let time = fs::metadata(&lockfile).unwrap().modified().unwrap();
        let text = fs::read_to_string(&lockfile).unwrap();
        fs::write(&lockfile, text.replace("1.2.0", "9.9.9")).unwrap();
        let file = fs::File::options().write(true).open(&lockfile).unwrap();
        file.set_modified(time).unwrap();
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.2.0")]);
    }

    #[test]
    fn a_lockfile_written_just_now_is_never_trusted_to_stay_the_same() {
        let mut computer = Computer::new();
        let lockfile = computer.project("one", &[("acme/widget", "1.2.0")], 0);
        computer.versions("acme/widget");
        let time = fs::metadata(&lockfile).unwrap().modified().unwrap();
        let text = fs::read_to_string(&lockfile).unwrap();
        fs::write(&lockfile, text.replace("1.2.0", "1.3.0")).unwrap();
        let file = fs::File::options().write(true).open(&lockfile).unwrap();
        file.set_modified(time).unwrap();
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.3.0")]);
    }

    #[test]
    fn deleted_projects_and_lockfiles_disappear() {
        let mut computer = Computer::new();
        let first = computer.project("one", &[("acme/widget", "1.0.0")], 60);
        computer.project("two", &[("acme/widget", "1.0.0")], 60);
        let third = computer.project("three", &[("acme/widget", "1.0.0")], 60);
        assert_eq!(computer.versions("acme/widget").len(), 3);
        fs::remove_file(first).unwrap();
        fs::remove_dir_all(third.parent().unwrap()).unwrap();
        assert_eq!(computer.versions("acme/widget"), [pair("two", "1.0.0")]);
    }

    #[test]
    fn an_unreadable_lockfile_is_reported_and_its_old_contents_are_not() {
        let mut computer = Computer::new();
        let lockfile = computer.project("one", &[("acme/widget", "1.0.0")], 60);
        computer.project("two", &[("acme/widget", "1.0.0")], 60);
        assert_eq!(computer.versions("acme/widget").len(), 2);
        fs::write(lockfile, "not a lockfile").unwrap();
        for _ in 0..2 {
            let answer = computer.ask("acme/widget");
            assert_eq!(pairs(&answer.uses), [pair("two", "1.0.0")]);
            assert_eq!(answer.unread.len(), 1);
            assert!(answer.unread[0].project.ends_with("one"));
        }
    }

    #[test]
    fn a_damaged_database_is_built_again() {
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.0.0")], 60);
        let database = computer.home().join(DATABASE);
        let journal = computer.home().join(format!("{DATABASE}-journal"));
        fs::write(&database, "this is not a database, but it is long enough").unwrap();
        fs::write(&journal, "left behind").unwrap();
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.0.0")]);
        assert!(!journal.exists());
        assert!(fs::read(&database).unwrap().starts_with(b"SQLite format 3"));
    }

    #[test]
    fn an_older_database_is_replaced_and_a_newer_one_is_left_alone() {
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.0.0")], 60);
        let path = computer.home().join(DATABASE);
        let format = |path: &Path| -> i64 {
            Connection::open(path)
                .unwrap()
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap()
        };

        let older = Connection::open(&path).unwrap();
        older
            .execute_batch("CREATE TABLE project (old TEXT)")
            .unwrap();
        drop(older);
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.0.0")]);
        assert_eq!(format(&path), FORMAT);

        let newer = Connection::open(&path).unwrap();
        newer
            .execute_batch(
                "DROP TABLE package; DROP TABLE project;
                 CREATE TABLE future (x TEXT); PRAGMA user_version = 99;",
            )
            .unwrap();
        drop(newer);
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.0.0")]);
        assert_eq!(format(&path), 99);
    }

    #[test]
    fn an_index_that_cannot_be_written_does_not_prevent_an_answer() {
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.0.0")], 60);
        fs::create_dir(computer.home().join(DATABASE)).unwrap();
        assert_eq!(computer.versions("acme/widget"), [pair("one", "1.0.0")]);
    }

    #[test]
    fn versions_a_range_cannot_judge_are_shown_separately() {
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.4.1")], 60);
        computer.project("rc", &[("acme/widget", "1.4.2-rc.1")], 60);
        computer.project("named", &[("acme/widget", "bookworm")], 60);
        computer.project("new", &[("acme/widget", "1.5.0")], 60);
        let answer = computer.ask("acme/widget@<1.4.2");
        assert_eq!(pairs(&answer.uses), [pair("one", "1.4.1")]);
        assert_eq!(
            pairs(&answer.not_compared),
            [pair("named", "bookworm"), pair("rc", "1.4.2-rc.1")]
        );
        assert!(find(&computer.home(), &computer.projects, "acme/widget@^1.x.y").is_err());
    }

    #[test]
    fn asking_without_projects_creates_nothing() {
        let computer = Computer::new();
        assert!(computer.versions("acme/widget").is_empty());
        assert_eq!(fs::read_dir(computer.home()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_index() {
        use std::os::unix::fs::PermissionsExt;
        let mut computer = Computer::new();
        computer.project("one", &[("acme/widget", "1.0.0")], 60);
        computer.versions("acme/widget");
        let metadata = fs::metadata(computer.home().join(DATABASE)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    }
}
