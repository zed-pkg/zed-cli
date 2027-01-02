//! `@acme.net.http` and `acme/http` are two packages. Publish both, use both in
//! one project, and check that neither is ever served as the other.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use zed_interfaces::Lockfile;

struct World {
    root: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn zed(&self, dir: &str, args: &[&str]) -> Output {
        let home = self.root.path().join("home");
        let registry = self.root.path().join("registry");
        fs::create_dir_all(&registry).unwrap();
        Command::new(env!("CARGO_BIN_EXE_zed"))
            .current_dir(self.root.path().join(dir))
            .args(args)
            .env("HOME", &home)
            .env("ZED_PKG_HOME", home.join(".zpkg"))
            .env("ZED_PKG_REGISTRY", format!("file://{}", registry.display()))
            .env("ZED_PKG_SOURCE_FALLBACK", "false")
            .env_remove("ZED_PKG_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .output()
            .unwrap()
    }

    fn ok(&self, dir: &str, args: &[&str]) -> String {
        let output = self.zed(dir, args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "zed {args:?}: {stderr}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn project(&self, dir: &str, package: &str, dependencies: &str) {
        let path = self.root.path().join(dir);
        fs::create_dir_all(&path).unwrap();
        let url = format!("https://localhost/acme/{dir}");
        fs::write(
            path.join(".zpkg.toml"),
            format!(
                "[package]\n{package}\nversion = \"1.0.0\"\n\n[package.repository]\n\
                 vcs = \"git\"\nurl = \"{url}\"\n\n[dependencies]\n{dependencies}\n"
            ),
        )
        .unwrap();
        fs::write(path.join("which.txt"), dir).unwrap();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", &url],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "x",
            ],
            &["-c", "tag.gpgsign=false", "tag", "v1.0.0"],
        ] {
            let status = Command::new("git")
                .current_dir(&path)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.root.path().join(path)).unwrap()
    }
}

const THREE: &str = "org = \"acme\"\nproject = \"net\"\nname = \"http\"";
const TWO: &str = "org = \"acme\"\nname = \"http\"";

fn published() -> World {
    let world = World::new();
    world.project("three", THREE, "");
    world.project("two", TWO, "");
    let said = world.ok("three", &["publish"]);
    assert!(said.contains("@acme.net.http@1.0.0"), "{said}");
    world.ok("two", &["publish"]);
    world
}

#[test]
fn both_kinds_install_side_by_side() {
    let world = published();
    world.project(
        "app",
        "org = \"acme\"\nname = \"app\"",
        "\"@acme.net.http\" = \"^1\"\n\"acme/http\" = \"^1\"",
    );
    world.ok("app", &["install", "--adapter", "node"]);
    for modules in ["app/zed_modules/acme", "app/node_modules/@acme"] {
        assert_eq!(
            world.read(&format!("{modules}/net.http/which.txt")),
            "three"
        );
        assert_eq!(world.read(&format!("{modules}/http/which.txt")), "two");
    }

    let lock = Lockfile::parse(&world.read("app/.zpkg.lock")).unwrap();
    let three = lock.find_by_name("@acme.net.http").unwrap();
    let two = lock.find_by_name("acme/http").unwrap();
    assert_ne!(three.sha256, two.sha256);

    // A second install reads the lockfile and changes nothing.
    let before = world.read("app/.zpkg.lock");
    world.ok("app", &["install", "--frozen"]);
    assert_eq!(world.read("app/.zpkg.lock"), before);

    let tree = world.ok("app", &["tree"]);
    assert!(tree.contains("@acme.net.http"), "{tree}");

    world.ok("app", &["uninstall", "@acme.net.http"]);
    let gone = |path: &str| fs::symlink_metadata(world.root.path().join(path)).is_err();
    assert!(gone("app/zed_modules/acme/net.http"));
    assert_eq!(world.read("app/zed_modules/acme/http/which.txt"), "two");
}

#[test]
fn add_and_remove_touch_only_the_named_package() {
    let world = published();
    world.project("app", "org = \"acme\"\nname = \"app\"", "");
    world.ok("app", &["add", "@acme.net.http@^1"]);
    world.ok("app", &["add", "acme/http"]);
    let manifest = world.read("app/.zpkg.toml");
    assert!(
        manifest.contains("\"@acme.net.http\" = \"^1\""),
        "{manifest}"
    );
    world.ok("app", &["remove", "acme/http"]);
    let manifest = world.read("app/.zpkg.toml");
    assert!(manifest.contains("@acme.net.http"), "{manifest}");
    assert!(!manifest.contains("acme/http"), "{manifest}");
    assert_eq!(
        world.read("app/zed_modules/acme/net.http/which.txt"),
        "three"
    );
}

#[test]
fn a_missing_package_is_never_replaced_by_its_namesake() {
    let world = World::new();
    world.project("two", TWO, "");
    world.ok("two", &["publish"]);
    world.project(
        "app",
        "org = \"acme\"\nname = \"app\"",
        "\"@acme.net.http\" = \"^1\"",
    );
    let output = world.zed("app", &["install"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("@acme.net.http"), "{stderr}");
    assert!(!Path::new(&world.root.path().join("app/zed_modules/acme")).exists());
}

#[test]
fn packages_that_need_each_other_do_not_loop() {
    let world = World::new();
    world.project("a", &THREE.replace("http", "a"), "\"@acme.net.b\" = \"^1\"");
    world.project("b", &THREE.replace("http", "b"), "\"@acme.net.a\" = \"^1\"");
    world.ok("a", &["publish"]);
    let refused = world.zed("b", &["publish"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("depend on each other"), "{stderr}");

    // A registry can have both from before they were refused.
    let (registry, first) = (
        world.root.path().join("registry"),
        world.root.path().join("first"),
    );
    fs::rename(&registry, &first).unwrap();
    world.ok("b", &["publish", "--allow-dirty"]);
    for entry in walkdir::WalkDir::new(&first) {
        let entry = entry.unwrap();
        let to = registry.join(entry.path().strip_prefix(&first).unwrap());
        if entry.file_type().is_dir() {
            fs::create_dir_all(to).unwrap();
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
    world.project(
        "app",
        "org = \"acme\"\nname = \"app\"",
        "\"@acme.net.a\" = \"^1\"",
    );
    world.ok("app", &["install"]);
    let lock = Lockfile::parse(&world.read("app/.zpkg.lock")).unwrap();
    assert_eq!(lock.packages.len(), 2);
}

#[test]
fn formats_without_a_project_refuse_the_package() {
    let world = World::new();
    world.project("three", THREE, "");
    let output = world.zed("three", &["graph", "local"]);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("three-level names"), "{stderr}");
}

/// `com.acme.net.http` of acme.com's owner is not `@acme.net.http`, and both can
/// be used together, also from an Atto manifest.
#[test]
fn a_domain_owns_packages_next_to_the_short_name() {
    let world = published();
    let domain = "org = \"com.acme\"\nproject = \"net\"\nname = \"http\"";
    world.project("domain", domain, "");
    let said = world.ok("domain", &["publish"]);
    assert!(said.contains("com.acme.net.http@1.0.0"), "{said}");
    assert!(!said.contains("@com.acme"), "{said}");

    world.project("app", "org = \"acme\"\nname = \"app\"", "");
    world.ok("app", &["add", "com.acme.net.http@^1"]);
    world.ok("app", &["add", "@acme.net.http@^1"]);
    world.ok("app", &["install", "--adapter", "node"]);
    for (modules, which) in [
        ("zed_modules/com.acme", "domain"),
        ("node_modules/@com.acme", "domain"),
        ("zed_modules/acme", "three"),
        ("node_modules/@acme", "three"),
    ] {
        let file = format!("app/{modules}/net.http/which.txt");
        assert_eq!(world.read(&file), which, "{file}");
    }
    let lock = Lockfile::parse(&world.read("app/.zpkg.lock")).unwrap();
    let locked = lock.find_by_name("com.acme.net.http").unwrap();
    assert_eq!(locked.org, "com.acme");
    world.ok("app", &["validate", "--require-lock"]);
    world.ok("app", &["install", "--frozen", "--adapter", "node"]);

    let wrong = world.zed("app", &["add", "@com.acme.net.http@^1"]);
    assert!(!wrong.status.success());
}
